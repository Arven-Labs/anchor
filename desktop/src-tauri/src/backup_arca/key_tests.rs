//! Testes da chave do backup (ADR 0012). O keyring é um fake que injeta as variantes reais de
//! `keyring::Error`; a fiação do `KeyringStore` com o keyring do sistema não é alcançada por
//! nenhum teste. As lojas são pastas de verdade, feitas pelo próprio `Engine` do arca.

use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;

use arca_core::disk::DiskStore;
use arca_core::engine::{Engine, EngineError, Heads, Rejected, Roots, Snapshot};
use arca_core::object::{ObjectId, ObjectKind};
use arca_core::store::StoreError;
use arca_core::{EpochKeys, VaultKey};
use rand::{rngs::OsRng, RngCore};

use super::key::{
    backup_key, decide, first_use, load, load_required, map_get, map_set, phrase_opens_store, phrase_verdict,
    save_generated, save_typed, FirstUse, KeyError, Lookup, RootKey, SecretStore,
};
use super::STATE_DIR;

/// Vetores calculados fora do Rust (`project/vetores/anchor-backup-key.py`, HKDF-SHA256 com a
/// biblioteca padrão do Python). O `info` mora só no script (`INFO` em `anchor-backup-key.py`): se
/// o código o mudar, estes valores deixam de bater e o teste cai.
const VECTORS: [([u8; 32], &str); 2] = [
    ([7u8; 32], "e19030a710d3cda99ba66d22e96edb18072525d060daad78449d4e7768023324"),
    ([0u8; 32], "894ae2818058e007f6a50216963c865a387fd100d403ea89b2dd7d0004bb2a99"),
];

const KEYRING_TEXT: &str = "the system keyring could not be read or written";

pub(super) fn root(byte: u8) -> RootKey {
    RootKey::from_stored(&[byte; 32]).expect("a 32-byte root key")
}

pub(super) fn derived(byte: u8) -> VaultKey {
    backup_key(&root(byte))
}

fn bytes_of(key: &VaultKey) -> Vec<u8> {
    key.export_bytes().to_vec()
}

/// Keyring falso. `get_error` vale para a PRÓXIMA leitura só.
#[derive(Default)]
pub(super) struct Fake {
    pub(super) secret: Mutex<Option<Vec<u8>>>,
    pub(super) get_error: Mutex<Option<keyring::Error>>,
    pub(super) writes: Mutex<Vec<Vec<u8>>>,
    pub(super) stores_something_else: bool,
    /// Guarda um byte a menos que o recebido (entrada de tamanho errado, `Corrupt` na releitura).
    pub(super) stores_truncated: bool,
    /// A gravação falha e o segredo anterior continua.
    pub(super) write_fails: bool,
    /// Vira o `get_error` quando o `set_secret` roda: grava e falha só na leitura de volta.
    pub(super) get_error_after_write: Mutex<Option<keyring::Error>>,
}

impl Fake {
    /// Grava a chave e falha na primeira leitura depois da gravação (o keyring caiu no meio).
    pub(super) fn failing_to_read_back() -> Fake {
        let error = keyring::Error::NoStorageAccess(Box::new(std::io::Error::other("locked after write")));
        Fake { get_error_after_write: Mutex::new(Some(error)), ..Fake::default() }
    }

    pub(super) fn with_secret(bytes: &[u8]) -> Fake {
        Fake { secret: Mutex::new(Some(bytes.to_vec())), ..Fake::default() }
    }

    pub(super) fn failing_with(error: keyring::Error) -> Fake {
        Fake { get_error: Mutex::new(Some(error)), ..Fake::default() }
    }

    pub(super) fn writes(&self) -> Vec<Vec<u8>> {
        self.writes.lock().expect("lock writes").clone()
    }

    pub(super) fn secret(&self) -> Option<Vec<u8>> {
        self.secret.lock().expect("lock secret").clone()
    }
}

impl SecretStore for Fake {
    fn get_secret(&self) -> Result<Vec<u8>, keyring::Error> {
        if let Some(error) = self.get_error.lock().expect("lock error").take() {
            return Err(error);
        }
        self.secret.lock().expect("lock secret").clone().ok_or(keyring::Error::NoEntry)
    }

    fn set_secret(&self, secret: &[u8]) -> Result<(), keyring::Error> {
        self.writes.lock().expect("lock writes").push(secret.to_vec());
        if self.write_fails {
            return Err(keyring::Error::NoStorageAccess(Box::new(std::io::Error::other("read only"))));
        }
        let mut stored = secret.to_vec();
        if self.stores_something_else {
            stored[0] ^= 1;
        }
        if self.stores_truncated {
            stored.pop();
        }
        *self.secret.lock().expect("lock secret") = Some(stored);
        if let Some(error) = self.get_error_after_write.lock().expect("lock error after write").take() {
            *self.get_error.lock().expect("lock error") = Some(error);
        }
        Ok(())
    }

    fn delete_secret(&self) -> Result<(), keyring::Error> {
        *self.secret.lock().expect("lock secret") = None;
        Ok(())
    }
}

pub(super) struct Dirs {
    pub(super) root: PathBuf,
    pub(super) data: PathBuf,
    pub(super) store: PathBuf,
}

impl Dirs {
    /// `data` existe; `store` ainda não.
    pub(super) fn new() -> Dirs {
        let root = std::env::temp_dir().join(format!("anchor_key_test_{:08x}", OsRng.next_u32()));
        let data = root.join("data");
        fs::create_dir_all(&data).expect("create data dir");
        Dirs { store: root.join("store"), data, root }
    }
}

#[cfg(unix)]
fn set_mode(path: &std::path::Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("set permissions");
}

impl Drop for Dirs {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // melhor esforço: o teste pode ter parado antes de a pasta existir
            for path in [self.data.clone(), self.store.join("manifest")] {
                let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o755));
            }
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// Grava um backup de verdade na loja, cifrado com `key` (época 0).
pub(super) async fn make_backup(dirs: &Dirs, key: &VaultKey) {
    let source = dirs.root.join("source");
    fs::create_dir_all(&source).expect("create source");
    fs::write(source.join("a.txt"), b"x").expect("write source file");
    let engine = Engine::new(DiskStore::open(&dirs.store).expect("open store"), EpochKeys::derive(key, 0), "key-test")
        .expect("build engine");
    let roots = Roots { vault: Some(source), ..Roots::default() };
    match engine.snapshot(&roots, 1_000).await.expect("snapshot") {
        Snapshot::Created { .. } => {}
        Snapshot::Unchanged { .. } => panic!("premise: the snapshot wrote a manifest"),
    }
}

pub(super) fn state_folder(dirs: &Dirs) -> PathBuf {
    dirs.data.join(STATE_DIR)
}

// 1
#[test]
fn the_backup_key_matches_the_independent_hkdf_vectors() {
    let wrong: Vec<String> = VECTORS
        .iter()
        .filter_map(|(k, expected)| {
            let got = hex::encode(bytes_of(&backup_key(&RootKey::from_stored(k).expect("root"))));
            (got != *expected).then(|| format!("K={} got {got}, expected {expected}", hex::encode(k)))
        })
        .collect();
    assert!(wrong.is_empty(), "{wrong:#?}");
}

// 3
#[test]
fn a_new_root_key_round_trips_through_its_24_word_phrase() {
    let (first, first_phrase) = RootKey::generate().expect("generate");
    let (_second, second_phrase) = RootKey::generate().expect("generate again");
    assert_eq!(first_phrase.words().count(), 24);
    assert_ne!(first_phrase.expose(), second_phrase.expose());
    let back = RootKey::from_phrase(first_phrase.expose()).expect("read the phrase back");
    assert_eq!(bytes_of(&backup_key(&back)), bytes_of(&backup_key(&first)));
}

// 4
#[test]
fn a_refused_phrase_names_the_problem_and_never_the_phrase() {
    let twenty_three = vec!["abandon"; 23].join(" ");
    let unknown_word = format!("zzzz {}", vec!["abandon"; 23].join(" "));
    let bad_checksum = vec!["abandon"; 24].join(" ");
    let cases = [
        (twenty_three, "Phrase(WrongWordCount { found: 23 })"),
        (unknown_word, "Phrase(UnknownWord { position: 0 })"),
        (bad_checksum, "Phrase(BadChecksum)"),
    ];
    let wrong: Vec<String> = cases
        .iter()
        .filter_map(|(phrase, expected_debug)| match RootKey::from_phrase(phrase) {
            Ok(_) => Some(format!("{expected_debug}: accepted")),
            Err(error) => {
                let debug = format!("{error:?}");
                let shown = error.to_string();
                (debug != *expected_debug || shown.contains("abandon") || shown.contains("zzzz"))
                    .then(|| format!("{expected_debug}: got {debug} / {shown}"))
            }
        })
        .collect();
    assert!(wrong.is_empty(), "{wrong:#?}");
}

// 5, 6, 7 (a decisão pura)
#[test]
fn the_first_use_decision_table() {
    let cases = [
        (Lookup::Found, false, false, FirstUse::Ready),
        (Lookup::Found, true, true, FirstUse::Ready),
        (Lookup::Missing, false, false, FirstUse::MayGenerate),
        (Lookup::Missing, true, false, FirstUse::MustTypePhrase),
        (Lookup::Missing, false, true, FirstUse::MustTypePhrase),
        (Lookup::Missing, true, true, FirstUse::MustTypePhrase),
    ];
    let wrong: Vec<String> = cases
        .into_iter()
        .filter_map(|(lookup, state, manifests, expected)| {
            let label = format!("{} state={state} manifests={manifests}", matches!(lookup, Lookup::Found));
            let got = decide(lookup, state, manifests);
            (got != expected).then(|| format!("found/{label}: got {got:?}, expected {expected:?}"))
        })
        .collect();
    assert!(wrong.is_empty(), "{wrong:#?}");
}

// 5 (com pastas de verdade)
#[test]
fn an_empty_keyring_on_a_new_installation_may_generate() {
    let dirs = Dirs::new();
    assert_eq!(first_use(&Fake::default(), &dirs.data, &dirs.store), Ok(FirstUse::MayGenerate));
}

// 6
#[test]
fn an_empty_keyring_with_a_backup_state_asks_for_the_phrase() {
    let dirs = Dirs::new();
    // só o arquivo de trava dentro da pasta de estado já conta como "há estado"
    fs::create_dir_all(state_folder(&dirs)).expect("create state folder");
    fs::write(state_folder(&dirs).join("state.json.lock"), b"").expect("write lock file");
    assert_eq!(first_use(&Fake::default(), &dirs.data, &dirs.store), Ok(FirstUse::MustTypePhrase));
}

// 7
#[tokio::test]
async fn an_empty_keyring_with_another_keys_backups_asks_for_the_phrase() {
    let dirs = Dirs::new();
    make_backup(&dirs, &VaultKey::from_bytes([9u8; 32])).await;
    assert!(dirs.store.join("manifest").is_dir(), "premise: the store has a manifest folder");
    assert_eq!(first_use(&Fake::default(), &dirs.data, &dirs.store), Ok(FirstUse::MustTypePhrase));
}

// 7b
#[tokio::test]
async fn an_empty_keyring_with_backups_made_by_the_same_key_still_asks_for_the_phrase() {
    let dirs = Dirs::new();
    make_backup(&dirs, &derived(7)).await;
    assert_eq!(first_use(&Fake::default(), &dirs.data, &dirs.store), Ok(FirstUse::MustTypePhrase));
}

// 8
#[test]
fn only_a_missing_entry_is_read_as_missing() {
    fn platform() -> Box<dyn std::error::Error + Send + Sync> {
        Box::new(std::io::Error::other("platform"))
    }
    let failures = vec![
        ("NoStorageAccess", keyring::Error::NoStorageAccess(platform())),
        ("PlatformFailure", keyring::Error::PlatformFailure(platform())),
        ("NoDefaultStore", keyring::Error::NoDefaultStore),
        ("BadEncoding", keyring::Error::BadEncoding(vec![7u8; 32])),
        ("BadDataFormat", keyring::Error::BadDataFormat(vec![7u8; 32], platform())),
        ("BadStoreFormat", keyring::Error::BadStoreFormat("x".to_owned())),
        ("Ambiguous", keyring::Error::Ambiguous(vec![])),
        ("NotSupportedByStore", keyring::Error::NotSupportedByStore("x".to_owned())),
        ("Invalid", keyring::Error::Invalid("a".to_owned(), "b".to_owned())),
        ("TooLong", keyring::Error::TooLong("a".to_owned(), 1)),
    ];
    let mut wrong: Vec<String> = Vec::new();
    for (name, error) in failures {
        if !matches!(map_get(Err(error)), Err(KeyError::KeyringUnavailable)) {
            wrong.push(format!("map_get({name}) is not KeyringUnavailable"));
        }
    }
    if !matches!(map_get(Err(keyring::Error::NoEntry)), Ok(None)) {
        wrong.push("map_get(NoEntry) is not Ok(None)".to_owned());
    }
    match map_get(Ok(vec![1, 2, 3])) {
        Ok(Some(bytes)) if bytes.as_slice() == [1, 2, 3] => {}
        _ => wrong.push("map_get(Ok(bytes)) does not return the bytes".to_owned()),
    }
    if map_set(Err(keyring::Error::NoDefaultStore)) != Err(KeyError::KeyringUnavailable) {
        wrong.push("map_set(error) is not KeyringUnavailable".to_owned());
    }
    if map_set(Ok(())).is_err() {
        wrong.push("map_set(Ok) is an error".to_owned());
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

// 8 (pela porta inteira: nunca MayGenerate)
#[test]
fn a_keyring_error_stops_the_first_use() {
    let dirs = Dirs::new();
    let store = Fake::failing_with(keyring::Error::NoStorageAccess(Box::new(std::io::Error::other("locked"))));
    assert_eq!(first_use(&store, &dirs.data, &dirs.store), Err(KeyError::KeyringUnavailable));
    assert!(store.writes().is_empty());
}

// 9
#[tokio::test]
async fn a_stored_key_is_never_overwritten() {
    let dirs = Dirs::new();
    let store = Fake::with_secret(&[1u8; 32]);
    let lock = Mutex::new(());
    assert_eq!(save_typed(&store, &dirs.store, &root(2), &lock).await, Err(KeyError::AlreadyConfigured));
    assert_eq!(store.secret(), Some(vec![1u8; 32]));
    assert!(store.writes().is_empty());
}

// 10
#[test]
fn the_keyring_holds_the_root_key_and_load_returns_the_derived_one() {
    let dirs = Dirs::new();
    let store = Fake::default();
    let lock = Mutex::new(());
    assert_eq!(save_generated(&store, &dirs.data, &dirs.store, &root(7), &lock), Ok(()));
    assert_eq!(store.writes(), vec![vec![7u8; 32]], "the keyring gets the 32 raw bytes of K");
    let loaded = load(&store).expect("load").expect("a key is stored");
    assert_eq!(bytes_of(&loaded), bytes_of(&derived(7)));
    assert_ne!(bytes_of(&loaded), vec![7u8; 32], "premise: the derived key is not K");
}

// 11
#[test]
fn a_keyring_error_with_key_bytes_never_leaks_them() {
    let dirs = Dirs::new();
    let leaky = || keyring::Error::BadEncoding(vec![7u8; 32]);
    let first = first_use(&Fake::failing_with(leaky()), &dirs.data, &dirs.store);
    let mapped = map_get(Err(leaky()));
    let bad_format = map_get(Err(keyring::Error::BadDataFormat(vec![7u8; 32], Box::new(std::io::Error::other("x")))));
    let results = [format!("{first:?}"), format!("{mapped:?}"), format!("{bad_format:?}")];
    let wrong: Vec<String> = results.iter().filter(|text| !text.contains("KeyringUnavailable") || text.contains('7')).cloned().collect();
    assert!(wrong.is_empty(), "{wrong:#?}");
    assert_eq!(first.expect_err("an error").to_string(), KEYRING_TEXT);
}

// 12
#[test]
fn a_stored_entry_of_the_wrong_size_is_damaged() {
    let dirs = Dirs::new();
    let mut wrong: Vec<String> = Vec::new();
    for size in [0usize, 31, 33, 64] {
        let store = Fake::with_secret(&vec![5u8; size]);
        if first_use(&store, &dirs.data, &dirs.store) != Err(KeyError::Corrupt) {
            wrong.push(format!("first_use with {size} bytes"));
        }
        if load(&store).err() != Some(KeyError::Corrupt) {
            wrong.push(format!("load with {size} bytes"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

// 13
#[tokio::test]
async fn a_stored_key_is_ready_and_loads_the_derived_key() {
    let mut wrong: Vec<String> = Vec::new();
    for (with_state, with_manifests) in [(false, false), (true, false), (false, true), (true, true)] {
        let dirs = Dirs::new();
        if with_state {
            fs::create_dir_all(state_folder(&dirs)).expect("create state folder");
        }
        if with_manifests {
            make_backup(&dirs, &derived(7)).await;
        }
        let store = Fake::with_secret(&[7u8; 32]);
        if first_use(&store, &dirs.data, &dirs.store) != Ok(FirstUse::Ready) {
            wrong.push(format!("state={with_state} manifests={with_manifests}: not Ready"));
        }
        match load(&store) {
            Ok(Some(key)) if bytes_of(&key) == bytes_of(&derived(7)) => {}
            _ => wrong.push(format!("state={with_state} manifests={with_manifests}: load is not the derived key")),
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

// 14
#[cfg(unix)]
#[tokio::test]
async fn an_unreadable_folder_is_an_error_never_permission_to_generate() {
    let mut wrong: Vec<String> = Vec::new();

    let dirs = Dirs::new();
    set_mode(&dirs.data, 0o000);
    let outcome = first_use(&Fake::default(), &dirs.data, &dirs.store);
    set_mode(&dirs.data, 0o755);
    if outcome.is_ok() {
        wrong.push(format!("unreadable data folder: {outcome:?}"));
    }

    let dirs = Dirs::new();
    make_backup(&dirs, &derived(7)).await;
    set_mode(&dirs.store.join("manifest"), 0o000);
    let outcome = first_use(&Fake::default(), &dirs.data, &dirs.store);
    set_mode(&dirs.store.join("manifest"), 0o755);
    if outcome.is_ok() {
        wrong.push(format!("unreadable manifest folder: {outcome:?}"));
    }

    let dirs = Dirs::new();
    fs::create_dir_all(&dirs.store).expect("create store");
    std::os::unix::fs::symlink(dirs.root.join("nowhere"), dirs.store.join("manifest")).expect("dangling link");
    let outcome = first_use(&Fake::default(), &dirs.data, &dirs.store);
    if outcome.is_ok() {
        wrong.push(format!("manifest folder is a dangling link: {outcome:?}"));
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

// 15
#[test]
fn asking_does_not_create_the_store_folder() {
    let dirs = Dirs::new();
    assert!(!dirs.store.exists(), "premise: the store folder does not exist");
    assert_eq!(first_use(&Fake::default(), &dirs.data, &dirs.store), Ok(FirstUse::MayGenerate));
    assert!(!dirs.store.exists(), "the first use must not create the store folder");
}

// 16
#[test]
fn a_key_that_does_not_read_back_is_not_stored() {
    let dirs = Dirs::new();
    let store = Fake { stores_something_else: true, ..Fake::default() };
    let lock = Mutex::new(());
    assert_eq!(save_generated(&store, &dirs.data, &dirs.store, &root(7), &lock), Err(KeyError::NotStored));
}

// 17
#[tokio::test]
async fn a_typed_phrase_must_open_the_store() {
    let dirs = Dirs::new();
    make_backup(&dirs, &derived(7)).await;
    assert_eq!(phrase_opens_store(&dirs.store, &derived(7)).await, Ok(true));
    assert_eq!(phrase_opens_store(&dirs.store, &derived(8)).await, Ok(false));
}

// 17 (erro do heads)
#[cfg(unix)]
#[tokio::test]
async fn a_store_that_cannot_be_read_is_an_error_not_a_no() {
    let dirs = Dirs::new();
    make_backup(&dirs, &derived(7)).await;
    set_mode(&dirs.store.join("manifest"), 0o000);
    let outcome = phrase_opens_store(&dirs.store, &derived(7)).await;
    set_mode(&dirs.store.join("manifest"), 0o755);
    assert_eq!(outcome, Err(KeyError::StoreUnreadable));
}

/// Os arquivos de `manifest/` da loja (o `DiskStore` nomeia cada um pelo hash dos bytes), em ordem.
fn manifest_files(dirs: &Dirs) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = fs::read_dir(dirs.store.join("manifest"))
        .expect("read the manifest folder")
        .map(|entry| entry.expect("manifest entry").path())
        .collect();
    files.sort();
    files
}

/// Troca o conteúdo de um manifest por bytes que não batem com o hash do nome (bit rot).
fn rot(path: &std::path::Path) {
    assert!(path.is_file(), "premise: the manifest file exists before it is damaged");
    fs::write(path, b"bit rot").expect("overwrite the manifest");
}

/// O que o engine vê na loja com esta chave: as pontas e os manifests recusados.
async fn heads_of(dirs: &Dirs, key: &VaultKey) -> Heads {
    Engine::new(DiskStore::open(&dirs.store).expect("open store"), EpochKeys::derive(key, 0), "key-test")
        .expect("build engine")
        .heads()
        .await
        .expect("heads")
}

/// Um 2º backup da mesma chave, com um arquivo a mais (o `make_backup` já gravou `a.txt`).
async fn make_second_backup(dirs: &Dirs, key: &VaultKey) {
    let source = dirs.root.join("source");
    fs::write(source.join("b.txt"), b"y").expect("write the second source file");
    let engine = Engine::new(DiskStore::open(&dirs.store).expect("open store"), EpochKeys::derive(key, 0), "key-test")
        .expect("build engine");
    let roots = Roots { vault: Some(source), ..Roots::default() };
    match engine.snapshot(&roots, 2_000).await.expect("second snapshot") {
        Snapshot::Created { .. } => {}
        Snapshot::Unchanged { .. } => panic!("premise: the second snapshot wrote a manifest"),
    }
}

// 17 (manifest ilegível, 1)
#[tokio::test]
async fn a_store_whose_only_manifest_is_damaged_is_an_error_not_a_wrong_phrase() {
    let dirs = Dirs::new();
    make_backup(&dirs, &derived(7)).await;
    let files = manifest_files(&dirs);
    assert_eq!(files.len(), 1, "premise: one manifest after one backup");
    rot(&files[0]);
    // premissa: o arquivo mantém o nome (o hash dos bytes antigos), então o engine o lê e o
    // recusa como `Corrupt`, sem nenhuma ponta; com outro nome seria `Object`, que é "frase errada"
    let heads = heads_of(&dirs, &derived(7)).await;
    assert!(heads.tips.is_empty(), "premise: no tip opens");
    assert_eq!(
        heads.rejected.iter().map(|rejected| rejected.error.clone()).collect::<Vec<_>>(),
        vec![EngineError::Store(StoreError::Corrupt)],
        "premise: the damaged manifest is refused as corrupt, not as a manifest of another key"
    );
    assert_eq!(phrase_opens_store(&dirs.store, &derived(7)).await, Err(KeyError::StoreUnreadable));
}

// 17 (manifest ilegível, 2)
#[tokio::test]
async fn a_typed_phrase_is_not_stored_when_the_only_manifest_is_damaged() {
    let dirs = Dirs::new();
    make_backup(&dirs, &derived(7)).await;
    let files = manifest_files(&dirs);
    assert_eq!(files.len(), 1, "premise: one manifest after one backup");
    rot(&files[0]);
    let keyring = Fake::default();
    let lock = Mutex::new(());
    assert_eq!(save_typed(&keyring, &dirs.store, &root(7), &lock).await, Err(KeyError::StoreUnreadable));
    assert!(keyring.writes().is_empty(), "a phrase that could not be checked never reaches the keyring");
}

// 17 (manifest ilegível, 3)
#[tokio::test]
async fn a_damaged_older_manifest_does_not_stop_a_tip_that_opens() {
    let dirs = Dirs::new();
    make_backup(&dirs, &derived(7)).await;
    let older = manifest_files(&dirs);
    assert_eq!(older.len(), 1, "premise: one manifest after the first backup");
    make_second_backup(&dirs, &derived(7)).await;
    assert_eq!(manifest_files(&dirs).len(), 2, "premise: two manifests after the second backup");
    rot(&older[0]);
    // premissa: o dano tem efeito (sem ele este teste passaria também com `rejected` vazio) e há
    // uma ponta que abre ao lado do recusado
    let heads = heads_of(&dirs, &derived(7)).await;
    assert_eq!(heads.tips.len(), 1, "premise: one tip opens");
    assert_eq!(
        heads.rejected.iter().map(|rejected| rejected.error.clone()).collect::<Vec<_>>(),
        vec![EngineError::Store(StoreError::Corrupt)],
        "premise: the older manifest is refused as corrupt"
    );
    assert_eq!(phrase_opens_store(&dirs.store, &derived(7)).await, Ok(true));
}

// 17 (manifest ilegível, 4)
#[tokio::test]
async fn a_damaged_manifest_beside_another_keys_manifest_is_an_error_not_a_wrong_phrase() {
    let dirs = Dirs::new();
    make_backup(&dirs, &derived(7)).await;
    let older = manifest_files(&dirs);
    assert_eq!(older.len(), 1, "premise: one manifest after the first backup");
    make_second_backup(&dirs, &derived(7)).await;
    assert_eq!(manifest_files(&dirs).len(), 2, "premise: two manifests after the second backup");
    // controle: sem dano, a outra chave só não abre (é "frase errada")
    assert_eq!(phrase_opens_store(&dirs.store, &derived(8)).await, Ok(false));
    rot(&older[0]);
    // premissa: com a chave 8 nenhuma ponta abre; um manifest não abre com a chave (`Object`) e o
    // outro nem lê (`Corrupt`), e o `heads()` não abortou
    let heads = heads_of(&dirs, &derived(8)).await;
    assert!(heads.tips.is_empty(), "premise: no tip opens with the other key");
    let refused: Vec<EngineError> = heads.rejected.iter().map(|rejected| rejected.error.clone()).collect();
    assert_eq!(refused.len(), 2, "premise: both manifests are refused: {refused:?}");
    assert!(refused.contains(&EngineError::Store(StoreError::Corrupt)), "premise: one is corrupt: {refused:?}");
    assert!(refused.iter().any(|error| matches!(error, EngineError::Object(_))), "premise: one is `Object`: {refused:?}");
    // com um manifest que nem lê, não dá para afirmar que a frase é a errada
    assert_eq!(phrase_opens_store(&dirs.store, &derived(8)).await, Err(KeyError::StoreUnreadable));
}

// 17 (veredito)
#[test]
fn only_a_manifest_that_does_not_open_with_the_key_makes_a_phrase_wrong() {
    let object = |error: arca_core::Error| EngineError::Object(error);
    let unavailable = |kind: std::io::ErrorKind| EngineError::Store(StoreError::Unavailable(kind));
    // sem ponta: o que cada recusa diz sobre a frase. `Object` cobre o que não abre com a chave,
    // mas também cabeçalho e corpo inválidos (formato desconhecido, campo que o manifest não
    // aceita), que não dependem da chave: com a frase certa, esses também dão "frase errada".
    // O caso `UnknownFormatVersion` abaixo fixa o comportamento de hoje, não que seja o ideal.
    let cases: Vec<(&str, Vec<EngineError>, Result<bool, KeyError>)> = vec![
        ("nothing readable or refused", vec![], Ok(false)),
        ("a manifest that does not decrypt", vec![object(arca_core::Error::Decrypt)], Ok(false)),
        ("a manifest with an unknown format", vec![object(arca_core::Error::UnknownFormatVersion(9))], Ok(false)),
        ("a corrupt manifest", vec![EngineError::Store(StoreError::Corrupt)], Err(KeyError::StoreUnreadable)),
        ("a manifest the store refused", vec![unavailable(std::io::ErrorKind::InvalidData)], Err(KeyError::StoreUnreadable)),
        ("a manifest that is gone", vec![EngineError::MissingObject], Err(KeyError::StoreUnreadable)),
        (
            "one that does not decrypt next to a corrupt one",
            vec![object(arca_core::Error::Decrypt), EngineError::Store(StoreError::Corrupt)],
            Err(KeyError::StoreUnreadable),
        ),
    ];
    let wrong: Vec<String> = cases
        .into_iter()
        .filter_map(|(name, errors, expected)| {
            let heads = Heads {
                tips: vec![],
                rejected: errors
                    .into_iter()
                    .map(|error| Rejected { id: ObjectId::of(ObjectKind::Manifest, b"m"), error })
                    .collect(),
                superseded: vec![],
            };
            let got = phrase_verdict(&heads);
            (got != expected).then(|| format!("{name}: expected {expected:?}, got {got:?}"))
        })
        .collect();
    assert!(wrong.is_empty(), "{wrong:#?}");
}

// 18
#[tokio::test]
async fn a_generated_key_is_refused_when_the_installation_is_not_new() {
    let dirs = Dirs::new();
    make_backup(&dirs, &derived(7)).await;
    let store = Fake::default();
    let lock = Mutex::new(());
    assert_eq!(save_generated(&store, &dirs.data, &dirs.store, &root(2), &lock), Err(KeyError::NotNewInstallation));
    assert!(store.writes().is_empty());

    let fresh = Dirs::new();
    assert_eq!(save_generated(&store, &fresh.data, &fresh.store, &root(2), &lock), Ok(()));
    assert_eq!(store.writes(), vec![vec![2u8; 32]]);
}

// 19
#[tokio::test]
async fn a_typed_phrase_is_stored_only_when_it_opens_the_backups() {
    let dirs = Dirs::new();
    make_backup(&dirs, &derived(7)).await;
    let lock = Mutex::new(());
    let wrong = Fake::default();
    assert_eq!(save_typed(&wrong, &dirs.store, &root(8), &lock).await, Err(KeyError::WrongPhrase));
    assert!(wrong.writes().is_empty(), "a phrase that opens nothing never reaches the keyring");
    let right = Fake::default();
    assert_eq!(save_typed(&right, &dirs.store, &root(7), &lock).await, Ok(()));
    assert_eq!(right.writes(), vec![vec![7u8; 32]]);
}

// 19b
#[test]
fn a_generated_key_written_but_not_readable_back_is_reported_as_possibly_stored() {
    let dirs = Dirs::new();
    let store = Fake::failing_to_read_back();
    let lock = Mutex::new(());
    // Premissa: o fake grava de verdade; sem isso o teste passaria também com "nada foi gravado".
    let outcome = save_generated(&store, &dirs.data, &dirs.store, &root(7), &lock);
    assert_eq!(store.writes(), vec![vec![7u8; 32]], "premise: the key reached the keyring");
    assert_eq!(store.secret(), Some(vec![7u8; 32]), "premise: the keyring holds it");
    assert_eq!(outcome, Err(KeyError::StoredUnverified));
}

// 19c
#[tokio::test]
async fn a_typed_phrase_written_but_not_readable_back_is_reported_as_possibly_stored() {
    let dirs = Dirs::new();
    make_backup(&dirs, &derived(7)).await;
    let store = Fake::failing_to_read_back();
    let lock = Mutex::new(());
    let outcome = save_typed(&store, &dirs.store, &root(7), &lock).await;
    assert_eq!(store.writes(), vec![vec![7u8; 32]], "premise: the key reached the keyring");
    assert_eq!(outcome, Err(KeyError::StoredUnverified));
}

// 19e
#[test]
fn a_key_that_reads_back_with_the_wrong_length_is_corrupt_not_unverified() {
    // Depois do `set`, só a leitura que FALHA vira `StoredUnverified`; entrada de tamanho errado é `Corrupt`.
    let dirs = Dirs::new();
    let store = Fake { stores_truncated: true, ..Fake::default() };
    let lock = Mutex::new(());
    assert_eq!(save_generated(&store, &dirs.data, &dirs.store, &root(7), &lock), Err(KeyError::Corrupt));
    assert_eq!(store.writes().len(), 1, "premise: the key reached the keyring");
}

// 19d
#[test]
fn a_key_that_reads_back_as_nothing_after_the_write_is_still_not_stored() {
    // O `StoredUnverified` é só para a leitura que FALHA; "gravou e voltou outra coisa" continua `NotStored` (teste 16).
    let dirs = Dirs::new();
    let store = Fake { stores_something_else: true, ..Fake::default() };
    let lock = Mutex::new(());
    assert_eq!(save_generated(&store, &dirs.data, &dirs.store, &root(7), &lock), Err(KeyError::NotStored));
}

// 20
#[test]
fn an_empty_manifest_folder_is_a_new_installation() {
    let dirs = Dirs::new();
    drop(DiskStore::open(&dirs.store).expect("open store"));
    assert!(dirs.store.join("manifest").is_dir(), "premise: the arca created the manifest folder");
    assert_eq!(first_use(&Fake::default(), &dirs.data, &dirs.store), Ok(FirstUse::MayGenerate));
}

// 21
#[cfg(unix)]
#[test]
fn a_dangling_link_named_like_the_state_folder_counts_as_state() {
    let dirs = Dirs::new();
    std::os::unix::fs::symlink(dirs.root.join("nowhere"), state_folder(&dirs)).expect("dangling link");
    assert_eq!(first_use(&Fake::default(), &dirs.data, &dirs.store), Ok(FirstUse::MustTypePhrase));
}

// 22
#[tokio::test]
async fn a_failing_read_before_saving_never_overwrites_the_entry() {
    let dirs = Dirs::new();
    let lock = Mutex::new(());
    let mut wrong: Vec<&str> = Vec::new();

    let typed = Fake::with_secret(&[1u8; 32]);
    *typed.get_error.lock().expect("lock error") = Some(keyring::Error::NoDefaultStore);
    if save_typed(&typed, &dirs.store, &root(2), &lock).await != Err(KeyError::KeyringUnavailable) {
        wrong.push("typed: not KeyringUnavailable");
    }
    if !typed.writes().is_empty() || typed.secret() != Some(vec![1u8; 32]) {
        wrong.push("typed: wrote or changed the entry");
    }

    let generated = Fake::with_secret(&[1u8; 32]);
    *generated.get_error.lock().expect("lock error") = Some(keyring::Error::NoDefaultStore);
    if save_generated(&generated, &dirs.data, &dirs.store, &root(2), &lock) != Err(KeyError::KeyringUnavailable) {
        wrong.push("generated: not KeyringUnavailable");
    }
    if !generated.writes().is_empty() || generated.secret() != Some(vec![1u8; 32]) {
        wrong.push("generated: wrote or changed the entry");
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

// 23
#[test]
fn a_refused_phrase_has_a_fixed_display_text() {
    let refused = RootKey::from_phrase(&vec!["abandon"; 23].join(" ")).expect_err("23 words are refused");
    assert_eq!(refused.to_string(), "recovery phrase refused: recovery phrase must have 24 words, found 23");
}

// 24
#[test]
fn a_missing_key_is_reported_as_not_configured_and_a_stored_one_loads() {
    match load_required(&Fake::default()) {
        Err(KeyError::NotConfigured) => {}
        other => panic!("expected NotConfigured, got {:?}", other.map(|_| ())),
    }
    assert_eq!(KeyError::NotConfigured.code(), "BACKUP_KEY_NOT_CONFIGURED");
    let stored = Fake::with_secret(&[7u8; 32]);
    let key = load_required(&stored).expect("a stored key loads");
    assert_eq!(key.export_bytes().to_vec(), derived(7).export_bytes().to_vec());
}
