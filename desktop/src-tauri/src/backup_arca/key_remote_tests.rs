//! Testes do núcleo dos comandos remotos da chave (`key_remote.rs`, P44). O keyring é o `Fake`
//! de `key_tests.rs`; a loja remota é o `FakeStore` de `generic_tests.rs`, com um wrapper que conta
//! `list`. Nada aqui fala a rede nem toca o `HubStore`/portal reais: a fiação deles fica em
//! `RemoteAccount::hub` (teste em `account_tests.rs`). Limites: os prazos de produção são
//! hipótese; as chamadas `#[tauri::command]` em si só são lidas (registro/guarda em
//! `commands/backup_key_remote.rs`).

use std::fs;
use std::future::{pending, ready, Future};
use std::io;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use arca_core::engine::{Engine, Roots, Snapshot};
use arca_core::object::{ObjectId, ObjectKind};
use arca_core::store::{BlobStore, Capabilities, StoreError};
use arca_core::{EpochKeys, VaultKey};

use super::config::{self, BackupConfig};
use super::destination::{remote_destination_id, RemoteId};
use super::generic_tests::FakeStore;
use super::key::{backup_key, load, KeyError, Keyring, RootKey, SecretStore};
use super::key_flow::{BegunKey, KeyFlow, KeyStatus};
use super::key_remote::RemoteKeyError;
use super::key_remote::{self, Deadlines};
use super::key_tests::{state_folder, Dirs, Fake};
use super::operation::{OperationKind, OperationOutcome, Operations, TrackedStore};
use super::BackupError;
use crate::error::AppError;

const ACCOUNT: &str = "0190b7a2-0000-7000-8000-000000000001";
/// `service_destination(ACCOUNT)`, calculado fora do Rust (`portal_login_tests.rs`).
const ACCOUNT_DESTINATION: &str = "2cf7890543b29c7d3038b926bd7d41b12cbfd5281fcdb98267b8b424eaac7c54";
const SHORT: Deadlines =
    Deadlines { probe: Duration::from_millis(50), phrase_op: Duration::from_millis(50) };
/// Prazo longo o bastante para o teste provar que foi o cancelamento, não o prazo, que parou.
const PATIENT: Deadlines = Deadlines { probe: Duration::from_secs(60), phrase_op: Duration::from_secs(60) };

fn destination() -> RemoteId {
    remote_destination_id("https://hub.example.com", "account-a").expect("valid destination")
}

fn other_destination() -> RemoteId {
    remote_destination_id("https://hub.example.com", "account-b").expect("valid other destination")
}

fn keyring_of<T: SecretStore + Send + Sync + 'static>(fake: Arc<T>) -> Keyring {
    fake
}

/// O keyring de teste e o `Arc<Fake>` para conferir as escritas.
fn shared(fake: Fake) -> (Keyring, Arc<Fake>) {
    let fake = Arc::new(fake);
    let keyring = keyring_of(Arc::clone(&fake));
    (keyring, fake)
}

fn right_answers(begun: &BegunKey) -> Vec<String> {
    let all: Vec<&str> = begun.phrase.split_whitespace().collect();
    begun.positions.iter().map(|p| all[p - 1].to_string()).collect()
}

fn wrong_words() -> Vec<String> {
    vec!["x".to_string(), "y".to_string(), "z".to_string()]
}

/// Uma frase válida nova e a `VaultKey` derivada dela (a que sela a loja).
fn new_phrase() -> (String, VaultKey) {
    let (root, phrase) = RootKey::generate().expect("generate");
    (phrase.expose().to_string(), backup_key(&root))
}

/// Uma loja remota falsa com um backup de verdade selado com `key`.
async fn store_sealed_with(key: &VaultKey) -> (FakeStore, Dirs) {
    let dirs = Dirs::new();
    let source = dirs.root.join("source");
    fs::create_dir_all(&source).expect("create source");
    fs::write(source.join("a.txt"), b"x").expect("write source file");
    let store = FakeStore::new();
    let engine = Engine::new(store.clone(), EpochKeys::derive(key, 0), "key-remote-test").expect("build engine");
    let roots = Roots { vault: Some(source), ..Roots::default() };
    match engine.snapshot(&roots, 1_000).await.expect("snapshot") {
        Snapshot::Created { .. } => {}
        Snapshot::Unchanged { .. } => panic!("premise: the snapshot wrote a manifest"),
    }
    assert!(!store.manifest_ids().is_empty(), "premise: the store has a manifest");
    (store, dirs)
}

/// `FakeStore` que conta as chamadas a `list` (prova da sonda fresca e da sonda ausente).
#[derive(Clone)]
struct CountingStore {
    inner: FakeStore,
    lists: Arc<AtomicUsize>,
}

impl CountingStore {
    fn new(inner: FakeStore) -> CountingStore {
        CountingStore { inner, lists: Arc::new(AtomicUsize::new(0)) }
    }

    fn lists(&self) -> usize {
        self.lists.load(Ordering::SeqCst)
    }
}

impl BlobStore for CountingStore {
    fn put(&self, id: &ObjectId, bytes: &[u8]) -> impl Future<Output = Result<(), StoreError>> + Send {
        self.inner.put(id, bytes)
    }

    fn get(&self, id: &ObjectId) -> impl Future<Output = Result<Option<Vec<u8>>, StoreError>> + Send {
        self.inner.get(id)
    }

    fn has(&self, id: &ObjectId) -> impl Future<Output = Result<bool, StoreError>> + Send {
        self.inner.has(id)
    }

    fn list(&self, kind: ObjectKind) -> impl Future<Output = Result<Vec<ObjectId>, StoreError>> + Send {
        self.lists.fetch_add(1, Ordering::SeqCst);
        self.inner.list(kind)
    }

    fn delete(&self, id: &ObjectId) -> impl Future<Output = Result<(), StoreError>> + Send {
        self.inner.delete(id)
    }

    fn capabilities(&self) -> Capabilities {
        self.inner.capabilities()
    }
}

/// Loja que nunca responde a nada (gateway pendurado).
#[derive(Clone)]
struct Hanging;

impl BlobStore for Hanging {
    fn put(&self, _: &ObjectId, _: &[u8]) -> impl Future<Output = Result<(), StoreError>> + Send {
        ready(Err(StoreError::Unavailable(io::ErrorKind::Other)))
    }

    fn get(&self, _: &ObjectId) -> impl Future<Output = Result<Option<Vec<u8>>, StoreError>> + Send {
        ready(Err(StoreError::Unavailable(io::ErrorKind::Other)))
    }

    fn has(&self, _: &ObjectId) -> impl Future<Output = Result<bool, StoreError>> + Send {
        ready(Err(StoreError::Unavailable(io::ErrorKind::Other)))
    }

    fn list(&self, _: ObjectKind) -> impl Future<Output = Result<Vec<ObjectId>, StoreError>> + Send {
        pending()
    }

    fn delete(&self, _: &ObjectId) -> impl Future<Output = Result<(), StoreError>> + Send {
        ready(Err(StoreError::Unavailable(io::ErrorKind::Other)))
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities::new(true)
    }
}

/// Lista um manifest mas nunca responde o `get` dele (a sonda passa, a conferência da frase pendura).
#[derive(Clone)]
struct HalfHanging(ObjectId);

impl BlobStore for HalfHanging {
    fn put(&self, _: &ObjectId, _: &[u8]) -> impl Future<Output = Result<(), StoreError>> + Send {
        ready(Err(StoreError::Unavailable(io::ErrorKind::Other)))
    }

    fn get(&self, _: &ObjectId) -> impl Future<Output = Result<Option<Vec<u8>>, StoreError>> + Send {
        pending()
    }

    fn has(&self, _: &ObjectId) -> impl Future<Output = Result<bool, StoreError>> + Send {
        ready(Ok(true))
    }

    fn list(&self, _: ObjectKind) -> impl Future<Output = Result<Vec<ObjectId>, StoreError>> + Send {
        ready(Ok(vec![self.0]))
    }

    fn delete(&self, _: &ObjectId) -> impl Future<Output = Result<(), StoreError>> + Send {
        ready(Err(StoreError::Unavailable(io::ErrorKind::Other)))
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities::new(true)
    }
}

/// Loja que demora `Slow.delay` em cada `get` e conta as leituras (uma loja lenta que responde
/// antes do prazo de cada operação; o total passa do prazo-base de 200 ms).
#[derive(Clone)]
struct Slow {
    inner: FakeStore,
    delay: Duration,
    gets: Arc<AtomicUsize>,
}

impl Slow {
    fn new(inner: FakeStore, delay: Duration) -> Slow {
        Slow { inner, delay, gets: Arc::default() }
    }

    fn gets(&self) -> usize {
        self.gets.load(Ordering::SeqCst)
    }
}

impl BlobStore for Slow {
    fn put(&self, id: &ObjectId, bytes: &[u8]) -> impl Future<Output = Result<(), StoreError>> + Send {
        self.inner.put(id, bytes)
    }

    fn get(&self, id: &ObjectId) -> impl Future<Output = Result<Option<Vec<u8>>, StoreError>> + Send {
        let id = *id;
        let delay = self.delay;
        self.gets.fetch_add(1, Ordering::SeqCst);
        async move {
            tokio::time::sleep(delay).await;
            self.inner.get(&id).await
        }
    }

    fn has(&self, id: &ObjectId) -> impl Future<Output = Result<bool, StoreError>> + Send {
        self.inner.has(id)
    }

    fn list(&self, kind: ObjectKind) -> impl Future<Output = Result<Vec<ObjectId>, StoreError>> + Send {
        self.inner.list(kind)
    }

    fn delete(&self, id: &ObjectId) -> impl Future<Output = Result<(), StoreError>> + Send {
        self.inner.delete(id)
    }

    fn capabilities(&self) -> Capabilities {
        self.inner.capabilities()
    }
}

/// Keyring falso que só mostra uma chave depois de `reveal` (o evento é disparado pela leitura de
/// um manifest na conferência da frase, não por um número fixo de leituras).
struct LateKey {
    revealed: AtomicBool,
    writes: Mutex<Vec<Vec<u8>>>,
}

impl LateKey {
    fn reveal(&self) {
        self.revealed.store(true, Ordering::SeqCst);
    }
}

impl SecretStore for LateKey {
    fn get_secret(&self) -> Result<Vec<u8>, keyring::Error> {
        if self.revealed.load(Ordering::SeqCst) {
            Ok(vec![9u8; 32])
        } else {
            Err(keyring::Error::NoEntry)
        }
    }

    fn set_secret(&self, secret: &[u8]) -> Result<(), keyring::Error> {
        self.writes.lock().expect("lock writes").push(secret.to_vec());
        Ok(())
    }

    fn delete_secret(&self) -> Result<(), keyring::Error> {
        Ok(())
    }
}

/// `FakeStore` que revela a chave no keyring no `get` (a leitura do manifest dentro da conferência
/// da frase): a chave aparece entre a decisão de primeiro uso e a gravação.
#[derive(Clone)]
struct RevealOnGet {
    inner: FakeStore,
    key: Arc<LateKey>,
}

impl BlobStore for RevealOnGet {
    fn put(&self, id: &ObjectId, bytes: &[u8]) -> impl Future<Output = Result<(), StoreError>> + Send {
        self.inner.put(id, bytes)
    }

    fn get(&self, id: &ObjectId) -> impl Future<Output = Result<Option<Vec<u8>>, StoreError>> + Send {
        self.key.reveal();
        self.inner.get(id)
    }

    fn has(&self, id: &ObjectId) -> impl Future<Output = Result<bool, StoreError>> + Send {
        self.inner.has(id)
    }

    fn list(&self, kind: ObjectKind) -> impl Future<Output = Result<Vec<ObjectId>, StoreError>> + Send {
        self.inner.list(kind)
    }

    fn delete(&self, id: &ObjectId) -> impl Future<Output = Result<(), StoreError>> + Send {
        self.inner.delete(id)
    }

    fn capabilities(&self) -> Capabilities {
        self.inner.capabilities()
    }
}

async fn put_opaque_manifest(store: &FakeStore) -> ObjectId {
    let bytes = b"opaque manifest bytes".to_vec();
    let id = ObjectId::of(ObjectKind::Manifest, &bytes);
    store.put(&id, &bytes).await.expect("put the opaque manifest");
    id
}

fn assert_send<T: Send>(_: &T) {}

// 1
#[test]
fn configured_destination_follows_the_saved_remote_config() {
    let dirs = Dirs::new();
    let missing = key_remote::configured_destination(&dirs.data);
    assert_eq!(missing, Err(RemoteKeyError::Backup(BackupError::RemoteConfigInvalid)));

    let local_path = dirs.root.join("local-backup");
    let local = BackupConfig::local(&local_path.to_string_lossy()).expect("local config");
    config::save(&dirs.data, &local).expect("save local config");
    let from_local = key_remote::configured_destination(&dirs.data);
    assert_eq!(from_local, Err(RemoteKeyError::Backup(BackupError::RemoteConfigInvalid)));

    let remote = BackupConfig::remote(ACCOUNT).expect("remote config");
    config::save(&dirs.data, &remote).expect("save remote config");
    let from_remote = key_remote::configured_destination(&dirs.data).expect("remote destination");
    assert_eq!(from_remote.as_str(), ACCOUNT_DESTINATION);

    fs::write(dirs.data.join(config::CONFIG_FILE), b"{not json").expect("write corrupt config");
    let corrupt = key_remote::configured_destination(&dirs.data);
    assert_eq!(corrupt, Err(RemoteKeyError::Backup(BackupError::ConfigUnavailable)));
}

// 2
#[tokio::test]
async fn status_decides_from_keyring_and_state_without_asking_the_store() {
    let dirs = Dirs::new();
    let (keyring, _) = shared(Fake::with_secret(&[7u8; 32]));
    let store = CountingStore::new(FakeStore::new());
    let opened = Arc::new(AtomicUsize::new(0));
    let opens = Arc::clone(&opened);
    let got = key_remote::status(keyring, &dirs.data, &destination(), SHORT, |_| {
        opens.fetch_add(1, Ordering::SeqCst);
        Ok(store.clone())
    })
    .await;
    assert_eq!(got, Ok(KeyStatus::Ready));
    assert_eq!(store.lists(), 0, "a stored key decides without the store");
    assert_eq!(opened.load(Ordering::SeqCst), 0, "the store is not even opened");

    let dirs = Dirs::new();
    fs::create_dir_all(state_folder(&dirs)).expect("create state folder");
    let (keyring, _) = shared(Fake::default());
    let store = CountingStore::new(FakeStore::new());
    let opened = Arc::new(AtomicUsize::new(0));
    let opens = Arc::clone(&opened);
    let got = key_remote::status(keyring, &dirs.data, &destination(), SHORT, |_| {
        opens.fetch_add(1, Ordering::SeqCst);
        Ok(store.clone())
    })
    .await;
    assert_eq!(got, Ok(KeyStatus::MustTypePhrase));
    assert_eq!(store.lists(), 0, "local state decides without the store");
    assert_eq!(opened.load(Ordering::SeqCst), 0, "the store is not even opened");
}

// 3
#[tokio::test]
async fn status_probes_the_store_when_there_is_no_key_and_no_state() {
    let dirs = Dirs::new();
    let (keyring, _) = shared(Fake::default());
    let fake = FakeStore::new();
    let store = CountingStore::new(fake.clone());
    let first = key_remote::status(keyring.clone(), &dirs.data, &destination(), SHORT, |_| Ok(store.clone())).await;
    assert_eq!(first, Ok(KeyStatus::MayGenerate));
    assert_eq!(store.lists(), 1, "one probe for an empty store");

    put_opaque_manifest(&fake).await;
    let second = key_remote::status(keyring, &dirs.data, &destination(), SHORT, |_| Ok(store.clone())).await;
    assert_eq!(second, Ok(KeyStatus::MustTypePhrase));
    assert_eq!(store.lists(), 2, "a second status probes again, not a cached answer");
}

// 4
#[tokio::test]
async fn any_store_error_in_the_probe_is_a_remote_error_never_an_empty_store() {
    let errors = [
        StoreError::Unavailable(io::ErrorKind::TimedOut),
        StoreError::Unavailable(io::ErrorKind::PermissionDenied),
        StoreError::Unavailable(io::ErrorKind::InvalidData),
        StoreError::Unavailable(io::ErrorKind::Other),
        StoreError::QuotaExceeded,
        StoreError::Corrupt,
    ];
    let mut wrong = Vec::new();
    for error in errors {
        let dirs = Dirs::new();
        let (keyring, fake_keyring) = shared(Fake::default());
        let fake = FakeStore::new();
        fake.set_list_error(Some(error.clone()));
        let got = key_remote::status(keyring, &dirs.data, &destination(), SHORT, |_| Ok(fake.clone())).await;
        if got != Err(RemoteKeyError::Key(KeyError::RemoteUnreadable)) || !fake_keyring.writes().is_empty() {
            wrong.push(format!("{error:?}: got {got:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

// 5
#[tokio::test]
async fn a_keyring_error_is_reported_before_any_probe() {
    let dirs = Dirs::new();
    let broken =
        keyring::Error::NoStorageAccess(Box::new(io::Error::other("denied")));
    let (keyring, _) = shared(Fake::failing_with(broken));
    let opened = Arc::new(AtomicUsize::new(0));
    let opens = Arc::clone(&opened);
    let got = key_remote::status(keyring, &dirs.data, &destination(), SHORT, |_| {
        opens.fetch_add(1, Ordering::SeqCst);
        Ok(FakeStore::new())
    })
    .await;
    assert_eq!(got, Err(RemoteKeyError::Key(KeyError::KeyringUnavailable)));
    assert_eq!(opened.load(Ordering::SeqCst), 0, "an unreadable keyring never opens the store");
}

// 6
#[tokio::test]
async fn begin_generates_only_on_a_new_installation_with_an_empty_store() {
    let cases = [
        (false, false, false, None),
        (false, false, true, Some(KeyError::NotNewInstallation)),
        (false, true, false, Some(KeyError::NotNewInstallation)),
        (true, false, false, Some(KeyError::AlreadyConfigured)),
        (true, false, true, Some(KeyError::AlreadyConfigured)),
    ];
    let mut wrong = Vec::new();
    for (stored, state, manifests, expected) in cases {
        let dirs = Dirs::new();
        let (keyring, fake_keyring) = shared(if stored { Fake::with_secret(&[7u8; 32]) } else { Fake::default() });
        if state {
            fs::create_dir_all(state_folder(&dirs)).expect("create state folder");
        }
        let fake = FakeStore::new();
        if manifests {
            put_opaque_manifest(&fake).await;
        }
        let flow = Arc::new(KeyFlow::default());
        let opened = Arc::new(AtomicUsize::new(0));
        let opens = Arc::clone(&opened);
        let got = key_remote::begin(flow, keyring, &dirs.data, &destination(), SHORT, |_| {
            opens.fetch_add(1, Ordering::SeqCst);
            Ok(fake.clone())
        })
        .await;
        let label = format!("stored={stored} state={state} manifests={manifests}");
        match (&got, &expected) {
            (Ok(begun), None) => {
                let words: Vec<&str> = begun.phrase.split_whitespace().collect();
                let sorted: Vec<usize> = begun.positions.iter().copied().collect::<std::collections::BTreeSet<_>>().into_iter().collect();
                if words.len() != 24
                    || begun.positions.len() != 3
                    || begun.positions != sorted
                    || begun.positions.iter().any(|p| !(1..=24).contains(p))
                    || !fake_keyring.writes().is_empty()
                {
                    wrong.push(format!("{label}: bad begun {:?} or writes {}", begun.positions, fake_keyring.writes().len()));
                }
                if opened.load(Ordering::SeqCst) != 1 {
                    wrong.push(format!("{label}: the store was opened {} times (expected 1)", opened.load(Ordering::SeqCst)));
                }
            }
            (Err(error), Some(want)) => {
                if error != &RemoteKeyError::Key(want.clone()) {
                    wrong.push(format!("{label}: got {error:?}, expected {want:?}"));
                }
            }
            _ => wrong.push(format!("{label}: got {got:?}, expected {expected:?}")),
        }
        if (stored || state) && opened.load(Ordering::SeqCst) != 0 {
            wrong.push(format!("{label}: a local decision opened the store"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

// 7
#[tokio::test]
async fn a_manifest_that_appears_after_begin_refuses_the_confirmation_with_a_fresh_probe() {
    let dirs = Dirs::new();
    let (keyring, fake_keyring) = shared(Fake::default());
    let fake = FakeStore::new();
    let store = CountingStore::new(fake.clone());
    let flow = Arc::new(KeyFlow::default());
    let begun = key_remote::begin(
        Arc::clone(&flow),
        keyring.clone(),
        &dirs.data,
        &destination(),
        SHORT,
        |_| Ok(store.clone()),
    )
    .await
    .expect("begin");
    assert_eq!(store.lists(), 1, "premise: the begin probed the store once");

    put_opaque_manifest(&fake).await;
    let refused = key_remote::confirm(
        Arc::clone(&flow),
        keyring.clone(),
        &dirs.data,
        &destination(),
        right_answers(&begun),
        SHORT,
        |_| Ok(store.clone()),
    )
    .await;
    assert_eq!(refused, Err(RemoteKeyError::Key(KeyError::NotNewInstallation)));
    assert_eq!(store.lists(), 2, "the confirm probes again instead of reusing the begin probe");
    assert!(fake_keyring.writes().is_empty(), "the refused key never reaches the keyring");

    let after = key_remote::confirm(
        flow,
        keyring,
        &dirs.data,
        &destination(),
        right_answers(&begun),
        SHORT,
        |_| Ok(store.clone()),
    )
    .await;
    assert_eq!(after, Err(RemoteKeyError::Key(KeyError::NoPendingKey)));
    assert_eq!(store.lists(), 2, "no pending key refuses before probing");
}

// 8
#[tokio::test]
async fn confirm_refuses_a_foreign_destination_without_probing_and_keeps_the_right_one_working() {
    let dirs = Dirs::new();
    let (keyring, fake_keyring) = shared(Fake::default());
    let fake = FakeStore::new();
    let store = CountingStore::new(fake.clone());
    let flow = Arc::new(KeyFlow::default());
    let begun = key_remote::begin(
        Arc::clone(&flow),
        keyring.clone(),
        &dirs.data,
        &destination(),
        SHORT,
        |_| Ok(store.clone()),
    )
    .await
    .expect("begin");
    let lists_before = store.lists();

    let wrong_destination = key_remote::confirm(
        Arc::clone(&flow),
        keyring.clone(),
        &dirs.data,
        &other_destination(),
        right_answers(&begun),
        SHORT,
        |_| Ok(store.clone()),
    )
    .await;
    assert_eq!(wrong_destination, Err(RemoteKeyError::Key(KeyError::NoPendingKey)));
    assert_eq!(store.lists(), lists_before, "the foreign destination refuses before probing");
    assert!(fake_keyring.writes().is_empty());

    let right = key_remote::confirm(
        flow,
        keyring,
        &dirs.data,
        &destination(),
        right_answers(&begun),
        SHORT,
        |_| Ok(store.clone()),
    )
    .await;
    assert_eq!(right, Ok(()));
    assert_eq!(fake_keyring.writes().len(), 1, "exactly one key write");
    let expected = backup_key(&RootKey::from_phrase(&begun.phrase).expect("valid phrase"));
    let stored = load(&*fake_keyring).expect("read keyring").expect("a key is stored");
    assert_eq!(stored.export_bytes().to_vec(), expected.export_bytes().to_vec());
    assert_eq!(store.lists(), lists_before + 1, "exactly one fresh probe on the right destination");
}

// 9
#[tokio::test]
async fn confirm_refuses_wrong_words_before_probing_and_keeps_the_pending() {
    let dirs = Dirs::new();
    let (keyring, fake_keyring) = shared(Fake::default());
    let fake = FakeStore::new();
    let store = CountingStore::new(fake.clone());
    let flow = Arc::new(KeyFlow::default());
    let begun = key_remote::begin(
        Arc::clone(&flow),
        keyring.clone(),
        &dirs.data,
        &destination(),
        SHORT,
        |_| Ok(store.clone()),
    )
    .await
    .expect("begin");
    let lists_before = store.lists();

    let got = key_remote::confirm(
        Arc::clone(&flow),
        keyring.clone(),
        &dirs.data,
        &destination(),
        wrong_words(),
        SHORT,
        |_| Ok(store.clone()),
    )
    .await;
    assert_eq!(got, Err(RemoteKeyError::Key(KeyError::WrongWords)));
    assert_eq!(store.lists(), lists_before, "wrong words refuse before probing");
    assert!(fake_keyring.writes().is_empty());

    let right = key_remote::confirm(
        flow,
        keyring,
        &dirs.data,
        &destination(),
        right_answers(&begun),
        SHORT,
        |_| Ok(store.clone()),
    )
    .await;
    assert_eq!(right, Ok(()), "the pending survived the wrong words");
}

// 10
#[tokio::test]
async fn a_probe_error_during_confirm_keeps_the_pending_for_a_retry() {
    let dirs = Dirs::new();
    let (keyring, fake_keyring) = shared(Fake::default());
    let fake = FakeStore::new();
    let flow = Arc::new(KeyFlow::default());
    let begun = key_remote::begin(
        Arc::clone(&flow),
        keyring.clone(),
        &dirs.data,
        &destination(),
        SHORT,
        |_| Ok(fake.clone()),
    )
    .await
    .expect("begin");
    fake.set_list_error(Some(StoreError::Unavailable(io::ErrorKind::TimedOut)));

    let failed = key_remote::confirm(
        Arc::clone(&flow),
        keyring.clone(),
        &dirs.data,
        &destination(),
        right_answers(&begun),
        SHORT,
        |_| Ok(fake.clone()),
    )
    .await;
    assert_eq!(failed, Err(RemoteKeyError::Key(KeyError::RemoteUnreadable)));
    assert!(fake_keyring.writes().is_empty(), "a failed probe stores nothing");

    fake.set_list_error(None);
    let retried = key_remote::confirm(
        flow,
        keyring,
        &dirs.data,
        &destination(),
        right_answers(&begun),
        SHORT,
        |_| Ok(fake.clone()),
    )
    .await;
    assert_eq!(retried, Ok(()), "the pending survived the probe error and confirms on the retry");
    assert_eq!(fake_keyring.writes().len(), 1);
}

// 11
#[tokio::test]
async fn restore_refuses_an_already_configured_key_without_asking_the_store() {
    let dirs = Dirs::new();
    let (keyring, fake_keyring) = shared(Fake::with_secret(&[7u8; 32]));
    let store = CountingStore::new(FakeStore::new());
    let opened = Arc::new(AtomicUsize::new(0));
    let opens = Arc::clone(&opened);
    let flow = Arc::new(KeyFlow::default());
    let got = key_remote::restore(
        flow,
        keyring,
        &dirs.data,
        &destination(),
        "abandon".into(),
        SHORT,
        |_| {
            opens.fetch_add(1, Ordering::SeqCst);
            Ok(store.clone())
        },
        || Ok(()),
    )
    .await;
    assert_eq!(got, Err(RemoteKeyError::Key(KeyError::AlreadyConfigured)));
    assert_eq!(opened.load(Ordering::SeqCst), 0, "a stored key refuses before opening the store");
    assert_eq!(store.lists(), 0);
    assert!(fake_keyring.writes().is_empty());
}

// 12
#[tokio::test]
async fn restore_without_a_backup_to_check_writes_nothing() {
    // (estado local?, frase válida) -> NoBackupsToCheck com a loja vazia
    for state in [false, true] {
        let dirs = Dirs::new();
        if state {
            fs::create_dir_all(state_folder(&dirs)).expect("create state folder");
        }
        let (keyring, fake_keyring) = shared(Fake::default());
        let fake = FakeStore::new();
        let store = CountingStore::new(fake.clone());
        let (phrase, _) = new_phrase();
        let flow = Arc::new(KeyFlow::default());
        let got = key_remote::restore(
            flow,
            keyring,
            &dirs.data,
            &destination(),
            phrase,
            SHORT,
            |_| Ok(store.clone()),
            || Ok(()),
        )
        .await;
        let label = format!("state={state}");
        assert_eq!(got, Err(RemoteKeyError::Key(KeyError::NoBackupsToCheck)), "{label}");
        assert_eq!(store.lists(), 1, "{label}: the empty store is probed once");
        assert!(fake_keyring.writes().is_empty(), "{label}: nothing is written");
    }
}

// 13
#[tokio::test]
async fn restore_stores_the_key_only_after_the_phrase_opens_the_remote_store() {
    let (phrase, key) = new_phrase();
    let (store, _sealed) = store_sealed_with(&key).await;

    // outra frase válida: não abre a loja, nada é gravado
    let dirs = Dirs::new();
    let (keyring, fake_keyring) = shared(Fake::default());
    let (other_phrase, _) = new_phrase();
    let flow = Arc::new(KeyFlow::default());
    let refused = key_remote::restore(
        Arc::clone(&flow),
        keyring.clone(),
        &dirs.data,
        &destination(),
        other_phrase,
        SHORT,
        |_| Ok(store.clone()),
        || Ok(()),
    )
    .await;
    assert_eq!(refused, Err(RemoteKeyError::Key(KeyError::WrongPhrase)));
    assert!(fake_keyring.writes().is_empty(), "a phrase that opens nothing never reaches the keyring");

    // frase fora da forma BIP-39: erro de frase, nada gravado
    let invalid = key_remote::restore(
        Arc::clone(&flow),
        keyring.clone(),
        &dirs.data,
        &destination(),
        "abandon".into(),
        SHORT,
        |_| Ok(store.clone()),
        || Ok(()),
    )
    .await;
    assert!(matches!(invalid, Err(RemoteKeyError::Key(KeyError::Phrase(_)))), "{invalid:?}");
    assert!(fake_keyring.writes().is_empty());

    // com um pendente remoto de uma chave gerada: o restore certo grava a chave e descarta o pendente
    let dirs = Dirs::new();
    let (keyring, fake_keyring) = shared(Fake::default());
    let empty = FakeStore::new();
    let flow = Arc::new(KeyFlow::default());
    let begun = key_remote::begin(
        Arc::clone(&flow),
        keyring.clone(),
        &dirs.data,
        &destination(),
        SHORT,
        |_| Ok(empty.clone()),
    )
    .await
    .expect("begin on an empty store");
    let accepted = key_remote::restore(
        Arc::clone(&flow),
        keyring,
        &dirs.data,
        &destination(),
        phrase.clone(),
        SHORT,
        |_| Ok(store.clone()),
        || Ok(()),
    )
    .await;
    assert_eq!(accepted, Ok(()));
    assert_eq!(fake_keyring.writes().len(), 1, "exactly one key write");
    let expected = backup_key(&RootKey::from_phrase(&phrase).expect("valid phrase"));
    let stored = load(&*fake_keyring).expect("read keyring").expect("a key is stored");
    assert_eq!(stored.export_bytes().to_vec(), expected.export_bytes().to_vec());
    assert_eq!(
        flow.confirm_remote_check(&destination(), &right_answers(&begun)),
        Err(KeyError::NoPendingKey),
        "the success discarded the generated pending key"
    );
}

// 14
#[tokio::test]
async fn restore_reports_a_listed_but_missing_backup_separately_and_never_writes() {
    let (phrase, key) = new_phrase();
    let (other_phrase, _) = new_phrase();
    let ghost = ObjectId::of(ObjectKind::Manifest, b"listed but not there");
    let mut wrong = Vec::new();
    for (label, input) in [("right phrase", phrase.clone()), ("other phrase", other_phrase)] {
        let dirs = Dirs::new();
        let (keyring, fake_keyring) = shared(Fake::default());
        let store = FakeStore::new();
        store.add_ghost(ghost);
        let flow = Arc::new(KeyFlow::default());
        let got = key_remote::restore(
            flow,
            keyring,
            &dirs.data,
            &destination(),
            input,
            SHORT,
            |_| Ok(store.clone()),
            || Ok(()),
        )
        .await;
        if got != Err(RemoteKeyError::Key(KeyError::RemoteBackupMissing)) || !fake_keyring.writes().is_empty() {
            wrong.push(format!("{label}: got {got:?}, writes {}", fake_keyring.writes().len()));
        }
    }
    // falha do get (um manifest real que a loja recusa ao ler): erro genérico, 0 escrita
    let (sealed, _d) = store_sealed_with(&key).await;
    sealed.fail_every_get(StoreError::Unavailable(io::ErrorKind::InvalidData));
    let dirs = Dirs::new();
    let (keyring, fake_keyring) = shared(Fake::default());
    let flow = Arc::new(KeyFlow::default());
    let failed = key_remote::restore(
        flow,
        keyring,
        &dirs.data,
        &destination(),
        phrase,
        SHORT,
        |_| Ok(sealed.clone()),
        || Ok(()),
    )
    .await;
    if failed != Err(RemoteKeyError::Key(KeyError::RemoteUnreadable)) || !fake_keyring.writes().is_empty() {
        wrong.push(format!("get failure: got {failed:?}, writes {}", fake_keyring.writes().len()));
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

// 15
#[tokio::test]
async fn restore_probe_errors_are_remote_errors_and_write_nothing() {
    let dirs = Dirs::new();
    let (keyring, fake_keyring) = shared(Fake::default());
    let fake = FakeStore::new();
    fake.set_list_error(Some(StoreError::Unavailable(io::ErrorKind::TimedOut)));
    let (phrase, _) = new_phrase();
    let flow = Arc::new(KeyFlow::default());
    let got = key_remote::restore(
        flow,
        keyring,
        &dirs.data,
        &destination(),
        phrase,
        SHORT,
        |_| Ok(fake.clone()),
        || Ok(()),
    )
    .await;
    assert_eq!(got, Err(RemoteKeyError::Key(KeyError::RemoteUnreadable)));
    assert!(fake_keyring.writes().is_empty());
}

// 16
#[tokio::test]
async fn a_hanging_store_ends_the_probe_and_the_phrase_check_at_the_given_deadline() {
    let dirs = Dirs::new();
    let (keyring, fake_keyring) = shared(Fake::default());
    let started = Instant::now();
    let probe = tokio::time::timeout(
        Duration::from_secs(10),
        key_remote::status(keyring.clone(), &dirs.data, &destination(), SHORT, |_| Ok(Hanging)),
    )
    .await;
    match probe {
        Ok(result) => assert_eq!(result, Err(RemoteKeyError::Key(KeyError::RemoteUnreadable))),
        Err(_) => panic!("status did not end at the probe deadline"),
    }
    assert!(started.elapsed() < Duration::from_secs(3), "the probe deadline was ignored");

    let dirs = Dirs::new();
    let (phrase, _) = new_phrase();
    let flow = Arc::new(KeyFlow::default());
    let manifest = ObjectId::of(ObjectKind::Manifest, b"listed but never read");
    let started = Instant::now();
    let check = tokio::time::timeout(
        Duration::from_secs(10),
        key_remote::restore(
            flow,
            keyring,
            &dirs.data,
            &destination(),
            phrase,
            SHORT,
            |_| Ok(HalfHanging(manifest)),
            || Ok(()),
        ),
    )
    .await;
    match check {
        Ok(result) => assert_eq!(result, Err(RemoteKeyError::Key(KeyError::RemoteUnreadable))),
        Err(_) => panic!("restore did not end at the phrase-check deadline"),
    }
    assert!(started.elapsed() < Duration::from_secs(3), "the phrase-check deadline was ignored");
    assert!(fake_keyring.writes().is_empty());
}

// 17
#[tokio::test]
async fn a_failed_restore_keeps_the_pending_key_and_writes_nothing() {
    let dirs = Dirs::new();
    let (keyring, fake_keyring) = shared(Fake::default());
    let empty = FakeStore::new();
    let flow = Arc::new(KeyFlow::default());
    let begun = key_remote::begin(
        Arc::clone(&flow),
        keyring.clone(),
        &dirs.data,
        &destination(),
        SHORT,
        |_| Ok(empty.clone()),
    )
    .await
    .expect("begin on an empty installation");
    assert!(fake_keyring.writes().is_empty());

    // frase válida que não abre uma loja selada por outra chave
    let (_, sealing_key) = new_phrase();
    let (other_phrase, _) = new_phrase();
    let (sealed, _d) = store_sealed_with(&sealing_key).await;
    let refused = key_remote::restore(
        Arc::clone(&flow),
        keyring.clone(),
        &dirs.data,
        &destination(),
        other_phrase.clone(),
        SHORT,
        |_| Ok(sealed.clone()),
        || Ok(()),
    )
    .await;
    assert_eq!(refused, Err(RemoteKeyError::Key(KeyError::WrongPhrase)));
    assert!(fake_keyring.writes().is_empty());

    // sonda que falha
    let broken = FakeStore::new();
    broken.set_list_error(Some(StoreError::Unavailable(io::ErrorKind::TimedOut)));
    let failed = key_remote::restore(
        Arc::clone(&flow),
        keyring.clone(),
        &dirs.data,
        &destination(),
        other_phrase.clone(),
        SHORT,
        |_| Ok(broken.clone()),
        || Ok(()),
    )
    .await;
    assert_eq!(failed, Err(RemoteKeyError::Key(KeyError::RemoteUnreadable)));
    assert!(fake_keyring.writes().is_empty());

    // manifest listado mas ausente
    let ghost = FakeStore::new();
    ghost.add_ghost(ObjectId::of(ObjectKind::Manifest, b"listed but not there"));
    let missing = key_remote::restore(
        Arc::clone(&flow),
        keyring.clone(),
        &dirs.data,
        &destination(),
        other_phrase,
        SHORT,
        |_| Ok(ghost.clone()),
        || Ok(()),
    )
    .await;
    assert_eq!(missing, Err(RemoteKeyError::Key(KeyError::RemoteBackupMissing)));
    assert!(fake_keyring.writes().is_empty());

    // frase fora da forma BIP-39
    let invalid = key_remote::restore(
        Arc::clone(&flow),
        keyring.clone(),
        &dirs.data,
        &destination(),
        "abandon".into(),
        SHORT,
        |_| Ok(sealed.clone()),
        || Ok(()),
    )
    .await;
    assert!(matches!(invalid, Err(RemoteKeyError::Key(KeyError::Phrase(_)))), "{invalid:?}");
    assert!(fake_keyring.writes().is_empty());

    // nenhuma dessas falhas tocou no pendente: o confirm do mesmo pendente ainda funciona
    assert!(
        flow.confirm_remote_check(&destination(), &right_answers(&begun)).is_ok(),
        "a failed restore must keep the pending key"
    );
    assert!(fake_keyring.writes().is_empty(), "still nothing written");
    let confirmed = key_remote::confirm(
        flow,
        keyring,
        &dirs.data,
        &destination(),
        right_answers(&begun),
        SHORT,
        |_| Ok(empty.clone()),
    )
    .await;
    assert_eq!(confirmed, Ok(()), "the pending survived the failed restores");
    assert_eq!(fake_keyring.writes().len(), 1);
}

// 18
#[tokio::test]
async fn a_key_that_appears_before_the_save_is_not_overwritten_and_keeps_the_pending_key() {
    let dirs = Dirs::new();
    let empty = FakeStore::new();
    let late = Arc::new(LateKey { revealed: AtomicBool::new(false), writes: Mutex::new(Vec::new()) });
    let keyring = keyring_of(Arc::clone(&late));
    let flow = Arc::new(KeyFlow::default());
    let begun = key_remote::begin(
        Arc::clone(&flow),
        keyring.clone(),
        &dirs.data,
        &destination(),
        SHORT,
        |_| Ok(empty.clone()),
    )
    .await
    .expect("begin on the empty store");
    assert!(late.writes.lock().expect("lock writes").is_empty(), "premise: nothing written by begin");

    // durante a conferência da frase (o `get` do manifest) a chave "aparece" no keyring
    let (phrase, key) = new_phrase();
    let (sealed, _d) = store_sealed_with(&key).await;
    let store = RevealOnGet { inner: sealed, key: Arc::clone(&late) };
    let got = key_remote::restore(
        Arc::clone(&flow),
        keyring,
        &dirs.data,
        &destination(),
        phrase,
        SHORT,
        |_| Ok(store.clone()),
        || Ok(()),
    )
    .await;
    assert_eq!(got, Err(RemoteKeyError::Key(KeyError::AlreadyConfigured)));
    assert!(late.revealed.load(Ordering::SeqCst), "premise: the store read happened before the save");
    assert!(late.writes.lock().expect("lock writes").is_empty(), "the existing key is never overwritten");
    assert!(
        flow.confirm_remote_check(&destination(), &right_answers(&begun)).is_ok(),
        "a failure inside the save keeps the pending key"
    );
}

// 19
#[tokio::test]
async fn every_store_open_receives_the_configured_destination() {
    let wanted = destination();
    let fake = FakeStore::new();

    // status: sem chave e sem estado -> sonda
    let dirs = Dirs::new();
    let (keyring, _) = shared(Fake::default());
    let mut opened_status: Vec<RemoteId> = Vec::new();
    let got = key_remote::status(keyring, &dirs.data, &wanted, SHORT, |dest: &RemoteId| {
        opened_status.push(dest.clone());
        Ok(fake.clone())
    })
    .await;
    assert_eq!(got, Ok(KeyStatus::MayGenerate));
    assert_eq!(opened_status, vec![wanted.clone()], "status opens the configured destination");

    // begin
    let dirs = Dirs::new();
    let (keyring, _) = shared(Fake::default());
    let flow = Arc::new(KeyFlow::default());
    let mut opened_begin: Vec<RemoteId> = Vec::new();
    key_remote::begin(flow, keyring, &dirs.data, &wanted, SHORT, |dest: &RemoteId| {
        opened_begin.push(dest.clone());
        Ok(fake.clone())
    })
    .await
    .expect("begin");
    assert_eq!(opened_begin, vec![wanted.clone()], "begin opens the configured destination");

    // confirm: sonda o mesmo destino do pending
    let (keyring, fake_keyring) = shared(Fake::default());
    let flow = Arc::new(KeyFlow::default());
    let begun = key_remote::begin(
        Arc::clone(&flow),
        keyring.clone(),
        &dirs.data,
        &wanted,
        SHORT,
        |_| Ok(fake.clone()),
    )
    .await
    .expect("begin for confirm");
    let mut opened_confirm: Vec<RemoteId> = Vec::new();
    let confirmed = key_remote::confirm(
        flow,
        keyring,
        &dirs.data,
        &wanted,
        right_answers(&begun),
        SHORT,
        |dest: &RemoteId| {
            opened_confirm.push(dest.clone());
            Ok(fake.clone())
        },
    )
    .await;
    assert_eq!(confirmed, Ok(()));
    assert_eq!(opened_confirm, vec![wanted.clone()], "confirm opens the configured destination");
    assert_eq!(fake_keyring.writes().len(), 1);

    // restore
    let (phrase, key) = new_phrase();
    let (sealed, _d) = store_sealed_with(&key).await;
    let dirs = Dirs::new();
    let (keyring, _) = shared(Fake::default());
    let flow = Arc::new(KeyFlow::default());
    let mut opened_restore: Vec<RemoteId> = Vec::new();
    let restored = key_remote::restore(
        flow,
        keyring,
        &dirs.data,
        &wanted,
        phrase,
        SHORT,
        |dest: &RemoteId| {
            opened_restore.push(dest.clone());
            Ok(sealed.clone())
        },
        || Ok(()),
    )
    .await;
    assert_eq!(restored, Ok(()));
    assert_eq!(opened_restore, vec![wanted], "restore opens the configured destination");
}

// 20
#[test]
fn the_remote_key_futures_can_cross_threads() {
    let dirs = Dirs::new();
    let (keyring, _) = shared(Fake::default());
    let flow = Arc::new(KeyFlow::default());
    let destination = destination();
    let fake = FakeStore::new();
    assert_send(&key_remote::status::<FakeStore, _>(
        keyring.clone(),
        &dirs.data,
        &destination,
        SHORT,
        |_dest: &RemoteId| Ok(fake.clone()),
    ));
    assert_send(&key_remote::begin::<FakeStore, _>(
        Arc::clone(&flow),
        keyring.clone(),
        &dirs.data,
        &destination,
        SHORT,
        |_dest: &RemoteId| Ok(fake.clone()),
    ));
    assert_send(&key_remote::confirm::<FakeStore, _>(
        Arc::clone(&flow),
        keyring.clone(),
        &dirs.data,
        &destination,
        vec!["x".into(), "y".into(), "z".into()],
        SHORT,
        |_dest: &RemoteId| Ok(fake.clone()),
    ));
    assert_send(&key_remote::restore::<FakeStore, _, _>(
        flow,
        keyring,
        &dirs.data,
        &destination,
        new_phrase().0,
        SHORT,
        |_dest: &RemoteId| Ok(fake.clone()),
        || Ok(()),
    ));
}

// 21 (P44, bu1: frase errada numa loja lenta vira WrongPhrase, não estouro de prazo total)
#[tokio::test]
async fn a_wrong_phrase_on_a_slow_store_is_refused_as_wrong_phrase_not_a_remote_timeout() {
    let dirs = Dirs::new();
    let (keyring, fake_keyring) = shared(Fake::default());
    let (_, sealing_key) = new_phrase();
    let (store, _source) = store_sealed_with(&sealing_key).await;
    for round in 0..11 {
        let bytes = format!("opaque manifest {round}").into_bytes();
        let id = ObjectId::of(ObjectKind::Manifest, &bytes);
        store.put(&id, &bytes).await.expect("put opaque manifest");
    }
    assert_eq!(store.manifest_ids().len(), 12, "premise: twelve manifests in the store");
    let slow = Slow::new(store, Duration::from_millis(20));
    let deadlines = Deadlines { probe: Duration::from_millis(200), phrase_op: Duration::from_millis(200) };
    let (other_phrase, _) = new_phrase();
    let started = Instant::now();
    let flow = Arc::new(KeyFlow::default());
    let refused = key_remote::restore(
        flow,
        keyring,
        &dirs.data,
        &destination(),
        other_phrase,
        deadlines,
        |_| Ok(slow.clone()),
        || Ok(()),
    )
    .await;
    assert_eq!(refused, Err(RemoteKeyError::Key(KeyError::WrongPhrase)));
    assert!(fake_keyring.writes().is_empty(), "nothing is written on a wrong phrase");
    assert_eq!(slow.gets(), 12, "the wrong phrase reads all twelve manifests");
    assert!(
        started.elapsed() >= Duration::from_millis(200),
        "premise: twelve 20 ms reads outlast the old 200 ms total"
    );
}

fn error_code<T: std::fmt::Debug>(result: &Result<T, AppError>) -> String {
    let error = result.as_ref().expect_err("an error");
    serde_json::to_value(error).expect("serializable")["code"].as_str().expect("code").to_string()
}

/// Loja que avisa que o pedido chegou e nunca responde: `stall_get` escolhe o `get` de manifest;
/// senão é o `list` (a sonda).
#[derive(Clone)]
struct Stalled {
    inner: FakeStore,
    started: Arc<AtomicBool>,
    stall_get: bool,
}

impl Stalled {
    fn new(inner: FakeStore, stall_get: bool) -> (Stalled, Arc<AtomicBool>) {
        let started = Arc::new(AtomicBool::new(false));
        (Stalled { inner, started: Arc::clone(&started), stall_get }, started)
    }
}

impl BlobStore for Stalled {
    fn put(&self, id: &ObjectId, bytes: &[u8]) -> impl Future<Output = Result<(), StoreError>> + Send {
        self.inner.put(id, bytes)
    }

    fn get(&self, id: &ObjectId) -> impl Future<Output = Result<Option<Vec<u8>>, StoreError>> + Send {
        let stall = self.stall_get;
        let started = Arc::clone(&self.started);
        let real = self.inner.get(id);
        async move {
            if stall {
                started.store(true, Ordering::SeqCst);
                pending::<Result<Option<Vec<u8>>, StoreError>>().await
            } else {
                real.await
            }
        }
    }

    fn has(&self, id: &ObjectId) -> impl Future<Output = Result<bool, StoreError>> + Send {
        self.inner.has(id)
    }

    fn list(&self, kind: ObjectKind) -> impl Future<Output = Result<Vec<ObjectId>, StoreError>> + Send {
        let stall = !self.stall_get;
        let started = Arc::clone(&self.started);
        let real = self.inner.list(kind);
        async move {
            if stall {
                started.store(true, Ordering::SeqCst);
                pending::<Result<Vec<ObjectId>, StoreError>>().await
            } else {
                real.await
            }
        }
    }

    fn delete(&self, id: &ObjectId) -> impl Future<Output = Result<(), StoreError>> + Send {
        self.inner.delete(id)
    }

    fn capabilities(&self) -> Capabilities {
        self.inner.capabilities()
    }
}

/// Loja cujo `get` de manifest responde, mas o `get_manifests` (o lote da conferência) estaciona.
/// O primeiro manifest ainda vai de `GET` único e o lote seguinte fica preso para o cancelamento.
#[derive(Clone)]
struct StalledBatch {
    inner: FakeStore,
    started: Arc<AtomicBool>,
}

impl BlobStore for StalledBatch {
    fn put(&self, id: &ObjectId, bytes: &[u8]) -> impl Future<Output = Result<(), StoreError>> + Send {
        self.inner.put(id, bytes)
    }

    fn get(&self, id: &ObjectId) -> impl Future<Output = Result<Option<Vec<u8>>, StoreError>> + Send {
        self.inner.get(id)
    }

    fn manifest_batch_limit(&self) -> usize {
        32
    }

    fn get_manifests(
        &self,
        _ids: &[ObjectId],
    ) -> impl Future<Output = Vec<Result<Option<Vec<u8>>, StoreError>>> + Send
    where
        Self: Sync,
    {
        self.started.store(true, Ordering::SeqCst);
        pending::<Vec<Result<Option<Vec<u8>>, StoreError>>>()
    }

    fn has(&self, id: &ObjectId) -> impl Future<Output = Result<bool, StoreError>> + Send {
        self.inner.has(id)
    }

    fn list(&self, kind: ObjectKind) -> impl Future<Output = Result<Vec<ObjectId>, StoreError>> + Send {
        self.inner.list(kind)
    }

    fn delete(&self, id: &ObjectId) -> impl Future<Output = Result<(), StoreError>> + Send {
        self.inner.delete(id)
    }

    fn capabilities(&self) -> Capabilities {
        self.inner.capabilities()
    }
}

/// Um restore de chave com a operação de conferência acompanhada, como o comando o faz.
async fn restore_guarded<S>(
    ops: &Operations,
    keyring: Keyring,
    dirs: &Dirs,
    phrase: String,
    store: S,
) -> Result<(), AppError>
where
    S: BlobStore + Clone + Sync,
{
    let guard = ops.begin(OperationKind::PhraseCheck);
    let operation = guard.operation();
    let commit = Arc::clone(&operation);
    let result = key_remote::restore(
        Arc::new(KeyFlow::default()),
        keyring,
        &dirs.data,
        &destination(),
        phrase,
        PATIENT,
        move |_| Ok(TrackedStore::new(store.clone(), operation.clone())),
        move || commit.commit(),
    )
    .await
    .map_err(AppError::from);
    guard.finish(result)
}

/// Um `status` com a operação de sonda acompanhada, como o comando o faz.
async fn status_guarded<S>(
    ops: &Operations,
    keyring: Keyring,
    dirs: &Dirs,
    store: S,
) -> Result<KeyStatus, AppError>
where
    S: BlobStore + Clone + Sync,
{
    let guard = ops.begin(OperationKind::ServiceCheck);
    let operation = guard.operation();
    let result = key_remote::status(
        keyring,
        &dirs.data,
        &destination(),
        PATIENT,
        move |_| Ok(TrackedStore::probe(store.clone(), operation.clone())),
    )
    .await
    .map_err(AppError::from);
    guard.finish(result)
}

/// Um `begin` com a operação de sonda acompanhada, como o comando o faz.
async fn begin_guarded<S>(
    ops: &Operations,
    flow: Arc<KeyFlow>,
    keyring: Keyring,
    dirs: &Dirs,
    store: S,
) -> Result<BegunKey, AppError>
where
    S: BlobStore + Clone + Sync,
{
    let guard = ops.begin(OperationKind::ServiceCheck);
    let operation = guard.operation();
    let result = key_remote::begin(
        flow,
        keyring,
        &dirs.data,
        &destination(),
        PATIENT,
        move |_| Ok(TrackedStore::probe(store.clone(), operation.clone())),
    )
    .await
    .map_err(AppError::from);
    guard.finish(result)
}

/// Um `confirm` com a operação de sonda acompanhada, como o comando o faz.
async fn confirm_guarded<S>(
    ops: &Operations,
    flow: Arc<KeyFlow>,
    keyring: Keyring,
    dirs: &Dirs,
    answers: Vec<String>,
    store: S,
) -> Result<(), AppError>
where
    S: BlobStore + Clone + Sync,
{
    let guard = ops.begin(OperationKind::ServiceCheck);
    let operation = guard.operation();
    let result = key_remote::confirm(
        flow,
        keyring,
        &dirs.data,
        &destination(),
        answers,
        PATIENT,
        move |_| Ok(TrackedStore::probe(store.clone(), operation.clone())),
    )
    .await
    .map_err(AppError::from);
    guard.finish(result)
}

async fn cancel_when_started(ops: &Operations, started: &AtomicBool) -> Option<OperationOutcome> {
    for _ in 0..2_000 {
        if started.load(Ordering::SeqCst) {
            let id = ops.progress()?.id;
            return tokio::time::timeout(Duration::from_secs(2), ops.cancel(id))
                .await
                .expect("cancel did not stop the operation");
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    panic!("the store was never called");
}

// 22 (P44, progresso/Cancelar da conferência da frase): cancelar na sonda pendurada
#[tokio::test]
async fn a_key_restore_cancelled_while_the_probe_hangs_returns_cancelled_and_saves_nothing() {
    let dirs = Dirs::new();
    let (keyring, fake_keyring) = shared(Fake::default());
    let (phrase, _) = new_phrase();
    let (store, started) = Stalled::new(FakeStore::new(), false);
    let ops = Operations::default();
    let both = async {
        tokio::join!(restore_guarded(&ops, keyring, &dirs, phrase, store), cancel_when_started(&ops, &started))
    };
    let (restored, outcome) = tokio::time::timeout(Duration::from_secs(10), both)
        .await
        .expect("the cancel did not stop the probe");
    assert_eq!(error_code(&restored), "BACKUP_CANCELLED");
    assert_eq!(outcome, Some(OperationOutcome::Cancelled));
    assert!(fake_keyring.writes().is_empty(), "a cancelled probe writes no key");
    assert_eq!(ops.progress(), None, "the progress is gone after the cancel");
}

// 23: cancelar durante a leitura de um manifest da conferência da frase
#[tokio::test]
async fn a_key_restore_cancelled_while_reading_a_manifest_returns_cancelled_and_saves_nothing() {
    let dirs = Dirs::new();
    let (keyring, fake_keyring) = shared(Fake::default());
    let (phrase, key) = new_phrase();
    let (sealed, _source) = store_sealed_with(&key).await;
    let (store, started) = Stalled::new(sealed, true);
    let ops = Operations::default();
    let both = async {
        tokio::join!(restore_guarded(&ops, keyring, &dirs, phrase, store), cancel_when_started(&ops, &started))
    };
    let (restored, outcome) = tokio::time::timeout(Duration::from_secs(10), both)
        .await
        .expect("the cancel did not stop the phrase check");
    assert_eq!(error_code(&restored), "BACKUP_CANCELLED");
    assert_eq!(outcome, Some(OperationOutcome::Cancelled));
    assert!(fake_keyring.writes().is_empty(), "a cancelled phrase check writes no key");
    assert_eq!(ops.progress(), None, "the progress is gone after the cancel");
}

// 23b: cancelar durante o lote da conferência da frase (com mais de um manifest)
#[tokio::test]
async fn a_key_restore_cancelled_while_reading_a_batch_returns_cancelled_and_saves_nothing() {
    let dirs = Dirs::new();
    let (keyring, fake_keyring) = shared(Fake::default());
    let (_phrase, key) = new_phrase();
    let (sealed, _source) = store_sealed_with(&key).await;
    for round in 0..2 {
        let bytes = format!("opaque manifest {round}").into_bytes();
        let id = ObjectId::of(ObjectKind::Manifest, &bytes);
        sealed.put(&id, &bytes).await.expect("put opaque manifest");
    }
    assert_eq!(sealed.manifest_ids().len(), 3, "premise: three manifests in the store");
    let (wrong_phrase, _) = new_phrase();
    let started = Arc::new(AtomicBool::new(false));
    let store = StalledBatch { inner: sealed, started: Arc::clone(&started) };
    let ops = Operations::default();
    let both = async {
        tokio::join!(restore_guarded(&ops, keyring, &dirs, wrong_phrase, store), cancel_when_started(&ops, &started))
    };
    let (restored, outcome) = tokio::time::timeout(Duration::from_secs(10), both)
        .await
        .expect("the cancel did not stop the batch");
    assert_eq!(error_code(&restored), "BACKUP_CANCELLED");
    assert_eq!(outcome, Some(OperationOutcome::Cancelled));
    assert!(fake_keyring.writes().is_empty(), "a cancelled batch check writes no key");
    assert_eq!(ops.progress(), None, "the progress is gone after the cancel");
}

// 24: cancelar depois de a frase conferir e antes de gravar a chave
#[tokio::test]
async fn a_key_restore_cancelled_before_saving_stops_the_key_from_being_saved() {
    let dirs = Dirs::new();
    let (keyring, fake_keyring) = shared(Fake::default());
    let (phrase, key) = new_phrase();
    let (sealed, _source) = store_sealed_with(&key).await;
    let ops = Operations::default();
    let guard = ops.begin(OperationKind::PhraseCheck);
    let operation = guard.operation();
    let commit = Arc::clone(&operation);
    let result = key_remote::restore(
        Arc::new(KeyFlow::default()),
        keyring,
        &dirs.data,
        &destination(),
        phrase,
        PATIENT,
        move |_| Ok(TrackedStore::new(sealed.clone(), operation.clone())),
        move || {
            commit.request_cancel();
            commit.commit()
        },
    )
    .await
    .map_err(AppError::from);
    let done = guard.finish(result);
    assert_eq!(error_code(&done), "BACKUP_CANCELLED");
    assert!(fake_keyring.writes().is_empty(), "a cancel before the save writes no key");
    assert_eq!(ops.progress(), None);
}

/// `FakeStore` que registra `checked` do progresso antes de cada `get`.
#[derive(Clone)]
struct Watching<'a> {
    inner: FakeStore,
    ops: &'a Operations,
    seen: Arc<Mutex<Vec<usize>>>,
}

impl BlobStore for Watching<'_> {
    fn put(&self, id: &ObjectId, bytes: &[u8]) -> impl Future<Output = Result<(), StoreError>> + Send {
        self.inner.put(id, bytes)
    }

    fn get(&self, id: &ObjectId) -> impl Future<Output = Result<Option<Vec<u8>>, StoreError>> + Send {
        let real = self.inner.get(id);
        let checked = self.ops.progress().map_or(usize::MAX, |progress| progress.checked);
        self.seen.lock().expect("lock seen").push(checked);
        real
    }

    fn has(&self, id: &ObjectId) -> impl Future<Output = Result<bool, StoreError>> + Send {
        self.inner.has(id)
    }

    fn list(&self, kind: ObjectKind) -> impl Future<Output = Result<Vec<ObjectId>, StoreError>> + Send {
        self.inner.list(kind)
    }

    fn delete(&self, id: &ObjectId) -> impl Future<Output = Result<(), StoreError>> + Send {
        self.inner.delete(id)
    }

    fn capabilities(&self) -> Capabilities {
        self.inner.capabilities()
    }
}

// 25: o progresso da conferência da frase conta os manifests lidos, um por `get`
#[tokio::test]
async fn the_key_restore_progress_counts_the_manifests_checked() {
    let dirs = Dirs::new();
    let (keyring, fake_keyring) = shared(Fake::default());
    let (_, key) = new_phrase();
    let (sealed, _source) = store_sealed_with(&key).await;
    for round in 0..2 {
        let bytes = format!("opaque manifest {round}").into_bytes();
        let id = ObjectId::of(ObjectKind::Manifest, &bytes);
        sealed.put(&id, &bytes).await.expect("put opaque manifest");
    }
    assert_eq!(sealed.manifest_ids().len(), 3, "premise: three manifests in the store");
    let (other_phrase, _) = new_phrase();
    let ops = Operations::default();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let watching = Watching { inner: sealed, ops: &ops, seen: Arc::clone(&seen) };
    let restored = restore_guarded(&ops, keyring, &dirs, other_phrase, watching).await;
    assert_eq!(error_code(&restored), "BACKUP_KEY_WRONG_PHRASE");
    assert_eq!(*seen.lock().expect("lock seen"), vec![0, 1, 2], "checked grows after each manifest read");
    assert!(fake_keyring.writes().is_empty());
    assert_eq!(ops.progress(), None);
}

// 26 (P44, progresso/Cancelar na sonda de status/begin/confirm): status cancelado na sonda pendurada
#[tokio::test]
async fn a_key_status_cancelled_while_the_probe_hangs_returns_cancelled_and_writes_nothing() {
    let dirs = Dirs::new();
    let (keyring, fake_keyring) = shared(Fake::default());
    let (store, started) = Stalled::new(FakeStore::new(), false);
    let ops = Operations::default();
    let both = async {
        tokio::join!(
            status_guarded(&ops, keyring, &dirs, store),
            cancel_when_started(&ops, &started)
        )
    };
    let (status, outcome) = tokio::time::timeout(Duration::from_secs(10), both)
        .await
        .expect("the cancel did not stop the status probe");
    assert_eq!(error_code(&status), "BACKUP_CANCELLED");
    assert_eq!(outcome, Some(OperationOutcome::Cancelled));
    assert!(fake_keyring.writes().is_empty(), "a cancelled status probe writes no key");
    assert_eq!(ops.progress(), None, "the progress is gone after the cancel");
}

// 27: begin cancelado na sonda pendurada não cria Pending
#[tokio::test]
async fn a_key_begin_cancelled_while_the_probe_hangs_returns_cancelled_and_creates_no_pending() {
    let dirs = Dirs::new();
    let (keyring, fake_keyring) = shared(Fake::default());
    let (store, started) = Stalled::new(FakeStore::new(), false);
    let flow = Arc::new(KeyFlow::default());
    let ops = Operations::default();
    let both = async {
        tokio::join!(
            begin_guarded(&ops, Arc::clone(&flow), keyring, &dirs, store),
            cancel_when_started(&ops, &started)
        )
    };
    let (begun, outcome) = tokio::time::timeout(Duration::from_secs(10), both)
        .await
        .expect("the cancel did not stop the begin probe");
    assert_eq!(error_code(&begun), "BACKUP_CANCELLED");
    assert_eq!(outcome, Some(OperationOutcome::Cancelled));
    assert!(fake_keyring.writes().is_empty(), "a cancelled begin probe writes no key");
    assert_eq!(
        flow.confirm_remote_check(&destination(), &[]),
        Err(KeyError::NoPendingKey),
        "a cancelled begin probe creates no pending key"
    );
    assert_eq!(ops.progress(), None, "the progress is gone after the cancel");
}

// 28: confirm cancelado na sonda pendurada mantém o Pending para uma nova tentativa
#[tokio::test]
async fn a_key_confirm_cancelled_while_the_probe_hangs_keeps_the_pending_for_a_retry() {
    let dirs = Dirs::new();
    let (keyring, fake_keyring) = shared(Fake::default());
    let flow = Arc::new(KeyFlow::default());
    let begun = key_remote::begin(
        Arc::clone(&flow),
        keyring.clone(),
        &dirs.data,
        &destination(),
        PATIENT,
        |_| Ok(FakeStore::new()),
    )
    .await
    .expect("begin");
    let (store, started) = Stalled::new(FakeStore::new(), false);
    let ops = Operations::default();
    let both = async {
        tokio::join!(
            confirm_guarded(&ops, Arc::clone(&flow), keyring.clone(), &dirs, right_answers(&begun), store),
            cancel_when_started(&ops, &started)
        )
    };
    let (confirmed, outcome) = tokio::time::timeout(Duration::from_secs(10), both)
        .await
        .expect("the cancel did not stop the confirm probe");
    assert_eq!(error_code(&confirmed), "BACKUP_CANCELLED");
    assert_eq!(outcome, Some(OperationOutcome::Cancelled));
    assert!(fake_keyring.writes().is_empty(), "a cancelled confirm probe writes no key");
    assert_eq!(ops.progress(), None, "the progress is gone after the cancel");

    let retried = key_remote::confirm(
        flow,
        keyring,
        &dirs.data,
        &destination(),
        right_answers(&begun),
        PATIENT,
        |_| Ok(FakeStore::new()),
    )
    .await;
    assert_eq!(retried, Ok(()), "the pending survived the cancelled probe");
    assert_eq!(fake_keyring.writes().len(), 1);
}
