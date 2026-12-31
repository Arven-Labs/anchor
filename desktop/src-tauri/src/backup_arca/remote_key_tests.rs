//! Testes da sonda remota da chave do backup (ADR 0013 §6, fatia ii-a). A loja remota é o
//! `FakeStore` de `generic_tests.rs` (sem rede, sem `HubStore`); o keyring é o `Fake` de
//! `key_tests.rs`. Limites que estes testes NÃO provam: o `HubStore` real (status, `Retry-After`,
//! 404 da listagem), a trava global `KEY_LOCK` (global entre testes paralelos), que a sonda é
//! recente e da loja certa (o `Probed` não diz de qual loja veio nem quando) e que `has_state(..)?`
//! em `first_use_stage` falha fechado (nenhum teste monta um estado ilegível; `first_use_remote`
//! o relê e cobre o caso na decisão).

use std::fs;
use std::future::{pending, ready, Future};
use std::io;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use arca_core::object::{ObjectId, ObjectKind};
use arca_core::store::{BlobStore, Capabilities, StoreError};
use arca_core::VaultKey;

use super::destination::{remote_destination_id, Destination, RemoteId};
use super::foreign_tests::plant_manifest;
use super::generic_tests::FakeStore;
use super::key::{
    backup_key, first_use_remote, first_use_stage, load, phrase_opens_store_in, phrase_total_budget, probed,
    remote_has_manifests, save_generated_decided, FirstUse, KeyError, Remembered, RootKey, Stage, Timed,
};
use super::key_flow::{status_remote, BegunKey, KeyFlow, KeyStatus};
use super::key_tests::{derived, root, state_folder, Dirs, Fake};
use super::tests::{key, put, setup};
use super::{backup, BackupError};

const POSITIONS: [usize; 3] = [1, 12, 24];
const LONG: Duration = Duration::from_secs(30);

fn dir(path: &std::path::Path) -> &str {
    path.to_str().expect("utf-8 path")
}

fn right_answers(begun: &BegunKey) -> Vec<String> {
    let all: Vec<&str> = begun.phrase.split_whitespace().collect();
    begun.positions.iter().map(|p| all[p - 1].to_string()).collect()
}

fn key_bytes(phrase: &str) -> Vec<u8> {
    backup_key(&RootKey::from_phrase(phrase).expect("valid phrase")).export_bytes().to_vec()
}

fn with_state(dirs: &Dirs) {
    fs::create_dir_all(state_folder(dirs)).expect("create the state folder");
}

/// Põe um manifest "opaco" na loja: a sonda só lista, não abre.
async fn put_opaque_manifest(store: &FakeStore) {
    let bytes = b"opaque manifest bytes".to_vec();
    let id = ObjectId::of(ObjectKind::Manifest, &bytes);
    store.put(&id, &bytes).await.expect("put the manifest");
    assert_eq!(store.manifest_ids().len(), 1, "premise: the store has a manifest");
}

fn ghost_manifest(store: &FakeStore) {
    store.add_ghost(ObjectId::of(ObjectKind::Manifest, b"listed but not there"));
}

fn remote_id() -> RemoteId {
    remote_destination_id("https://hub.example.com", "account-a").expect("valid remote destination")
}

fn other_remote_id() -> RemoteId {
    remote_destination_id("https://hub.example.com", "account-b").expect("valid other destination")
}

fn remote() -> Destination {
    Destination::Remote { id: remote_id() }
}

/// Um backup de verdade, cifrado com `key()`, numa loja remota falsa nova.
async fn store_with_a_backup() -> (FakeStore, super::tests::Setup) {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let store = FakeStore::new();
    let db_path = s.data.join("anchor.db");
    let made =
        backup(&s.db, &s.data, &db_path, &remote(), || Ok::<_, BackupError>(store.clone()), &key(), 1_000, false)
            .await;
    assert!(made.is_ok(), "premise: the backup was made: {made:?}");
    assert!(!store.manifest_ids().is_empty(), "premise: the store has a manifest");
    (store, s)
}

/// Loja que devolve `list` na ordem dada e `OutOfMemory` em todo `get_manifests` (o `get`
/// individual delega ao `FakeStore`); conta as chamadas ao lote.
#[derive(Clone)]
struct OrderedBatchOutOfMemory {
    inner: FakeStore,
    order: Arc<Mutex<Vec<ObjectId>>>,
    batch_calls: Arc<AtomicUsize>,
}

impl OrderedBatchOutOfMemory {
    fn new(inner: FakeStore, order: Vec<ObjectId>) -> OrderedBatchOutOfMemory {
        OrderedBatchOutOfMemory {
            inner,
            order: Arc::new(Mutex::new(order)),
            batch_calls: Arc::new(AtomicUsize::new(0)),
        }
    }
}

impl BlobStore for OrderedBatchOutOfMemory {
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
        ids: &[ObjectId],
    ) -> impl Future<Output = Vec<Result<Option<Vec<u8>>, StoreError>>> + Send
    where
        Self: Sync,
    {
        self.batch_calls.fetch_add(1, Ordering::SeqCst);
        let count = ids.len();
        async move { vec![Err(StoreError::Unavailable(io::ErrorKind::OutOfMemory)); count] }
    }

    fn has(&self, id: &ObjectId) -> impl Future<Output = Result<bool, StoreError>> + Send {
        self.inner.has(id)
    }

    fn list(&self, kind: ObjectKind) -> impl Future<Output = Result<Vec<ObjectId>, StoreError>> + Send {
        let ordered = (kind == ObjectKind::Manifest).then(|| self.order.lock().expect("lock order").clone());
        let inner = ordered.is_none().then(|| self.inner.list(kind));
        async move {
            match inner {
                Some(listing) => listing.await,
                None => Ok(ordered.unwrap_or_default()),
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

/// Loja que NUNCA responde ao `list`/`get` de manifests (gateway pendurado).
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

// 1
#[test]
fn with_a_stored_key_the_remote_status_is_ready_without_asking_for_the_store() {
    let dirs = Dirs::new();
    let keyring = Fake::with_secret(&[7u8; 32]);
    assert_eq!(first_use_stage(&keyring, &dirs.data), Ok(Stage::Decided(FirstUse::Ready)));
    // chave guardada E estado: continua `Ready` (a chave vence)
    with_state(&dirs);
    assert_eq!(first_use_stage(&keyring, &dirs.data), Ok(Stage::Decided(FirstUse::Ready)));
}

// 2
#[test]
fn without_a_key_but_with_a_backup_state_the_person_types_the_phrase_without_probing() {
    let dirs = Dirs::new();
    with_state(&dirs);
    assert_eq!(
        first_use_stage(&Fake::default(), &dirs.data),
        Ok(Stage::Decided(FirstUse::MustTypePhrase))
    );
}

// 3 (caracterização: o esqueleto já devolvia este valor)
#[test]
fn without_a_key_and_without_a_state_the_store_must_be_probed() {
    let dirs = Dirs::new();
    assert_eq!(first_use_stage(&Fake::default(), &dirs.data), Ok(Stage::NeedsStoreProbe));
}

// 3b
#[test]
fn a_keyring_that_cannot_be_read_is_an_error_not_a_new_installation() {
    let dirs = Dirs::new();
    // o `Fake` entrega o erro uma vez só: um keyring novo para cada chamada
    let broken = || Fake::failing_with(keyring::Error::NoStorageAccess(Box::new(io::Error::other("denied"))));
    assert_eq!(first_use_stage(&broken(), &dirs.data), Err(KeyError::KeyringUnavailable));
    assert_eq!(first_use_remote(&broken(), &dirs.data, probed(false)), Err(KeyError::KeyringUnavailable));
}

// 4
#[test]
fn the_remote_decision_with_the_probe_result_follows_the_table() {
    // (chave guardada, estado, loja tem manifest) -> decisão
    let cases = [
        (false, false, false, FirstUse::MayGenerate),
        (false, false, true, FirstUse::MustTypePhrase),
        (false, true, false, FirstUse::MustTypePhrase),
        (false, true, true, FirstUse::MustTypePhrase),
        (true, false, false, FirstUse::Ready),
        (true, false, true, FirstUse::Ready),
        (true, true, false, FirstUse::Ready),
    ];
    let mut wrong = Vec::new();
    for (stored, state, manifests, expected) in cases {
        let dirs = Dirs::new();
        let keyring = if stored { Fake::with_secret(&[7u8; 32]) } else { Fake::default() };
        if state {
            with_state(&dirs);
        }
        let got = first_use_remote(&keyring, &dirs.data, probed(manifests));
        if got != Ok(expected) {
            wrong.push(format!("stored={stored} state={state} manifests={manifests}: {got:?}, expected {expected:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

// 5
#[tokio::test]
async fn the_probe_tells_an_empty_store_from_a_store_with_a_manifest() {
    let store = FakeStore::new();
    assert_eq!(remote_has_manifests(&store, LONG).await.map(|p| p.has_manifests()), Ok(false));
    put_opaque_manifest(&store).await;
    assert_eq!(remote_has_manifests(&store, LONG).await.map(|p| p.has_manifests()), Ok(true));
}

// 5b: os futuros que o comando do PR seguinte vai esperar dentro de `spawn`/`async` do Tauri
fn assert_send<T: Send>(_: &T) {}

#[test]
fn the_probe_and_the_phrase_check_futures_are_send() {
    let store = FakeStore::new();
    let key = key();
    assert_send(&remote_has_manifests(&store, LONG));
    assert_send(&phrase_opens_store_in(store.clone(), &key, LONG));
}

// 6
#[tokio::test]
async fn any_store_error_in_the_probe_is_an_error_never_an_empty_store() {
    let errors = [
        StoreError::Unavailable(io::ErrorKind::TimedOut),
        StoreError::Unavailable(io::ErrorKind::PermissionDenied),
        StoreError::Unavailable(io::ErrorKind::ConnectionAborted),
        StoreError::Unavailable(io::ErrorKind::ConnectionRefused),
        StoreError::Unavailable(io::ErrorKind::InvalidData),
        StoreError::Unavailable(io::ErrorKind::Other),
        StoreError::QuotaExceeded,
        StoreError::Corrupt,
    ];
    let mut wrong = Vec::new();
    for error in errors {
        let store = FakeStore::new();
        put_opaque_manifest(&store).await;
        store.set_list_error(Some(error.clone()));
        let got = remote_has_manifests(&store, LONG).await;
        if got != Err(KeyError::RemoteUnreadable) {
            wrong.push(format!("{error:?}: {got:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

// 7
#[tokio::test]
async fn a_store_that_never_answers_ends_the_probe_with_an_error_at_the_deadline_it_was_given() {
    let started = Instant::now();
    let outcome =
        tokio::time::timeout(Duration::from_secs(10), remote_has_manifests(&Hanging, Duration::from_millis(50))).await;
    match outcome {
        Ok(result) => assert_eq!(result, Err(KeyError::RemoteUnreadable)),
        Err(_) => panic!("the probe has no deadline of its own: it was still waiting after 10 s"),
    }
    assert!(started.elapsed() < Duration::from_secs(3), "the probe used a longer deadline than the one given");
}

// 7b
#[tokio::test]
async fn a_store_that_never_answers_ends_the_phrase_check_with_an_error_at_the_deadline_it_was_given() {
    let started = Instant::now();
    let outcome = tokio::time::timeout(
        Duration::from_secs(10),
        phrase_opens_store_in(Hanging, &key(), Duration::from_millis(50)),
    )
    .await;
    match outcome {
        Ok(result) => assert_eq!(result, Err(KeyError::RemoteUnreadable)),
        Err(_) => panic!("the phrase check has no deadline of its own: it was still waiting after 10 s"),
    }
    assert!(started.elapsed() < Duration::from_secs(3), "the phrase check used a longer deadline than the one given");
}

// 8
#[tokio::test]
async fn the_right_phrase_opens_a_remote_store_and_another_key_or_an_empty_store_does_not() {
    let (store, _setup) = store_with_a_backup().await;
    assert_eq!(phrase_opens_store_in(store.clone(), &key(), LONG).await, Ok(true));
    let other: VaultKey = derived(9);
    assert_eq!(phrase_opens_store_in(store.clone(), &other, LONG).await, Ok(false));
    assert_eq!(phrase_opens_store_in(FakeStore::new(), &key(), LONG).await, Ok(false));
}

// 9
#[tokio::test]
async fn a_store_failure_while_checking_the_phrase_is_an_error_not_a_wrong_phrase() {
    let mut wrong = Vec::new();
    for error in [StoreError::Unavailable(io::ErrorKind::TimedOut), StoreError::Unavailable(io::ErrorKind::InvalidData)] {
        // um ambiente novo por volta: o estado do 1º backup faria o 2º recusar a loja nova e vazia
        let (store, _setup) = store_with_a_backup().await;
        store.fail_every_get(error.clone());
        let got = phrase_opens_store_in(store.clone(), &key(), LONG).await;
        if got != Err(KeyError::RemoteUnreadable) {
            wrong.push(format!("{error:?}: {got:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

// 9c
#[tokio::test]
async fn a_wrong_phrase_falls_back_to_single_get_when_the_batch_reports_out_of_memory() {
    let (store, s) = store_with_a_backup().await;
    put(&s.data, "asset_attachments/1/b.pdf", b"B");
    let db_path = s.data.join("anchor.db");
    let made = backup(&s.db, &s.data, &db_path, &remote(), || Ok::<_, BackupError>(store.clone()), &key(), 2_000, false)
        .await;
    assert!(made.is_ok(), "premise: second backup: {made:?}");
    assert!(store.manifest_ids().len() >= 2, "premise: two manifests");
    store.fail_batch_gets(Some(StoreError::Unavailable(io::ErrorKind::OutOfMemory)));
    let other: VaultKey = derived(9);

    assert_eq!(phrase_opens_store_in(store, &other, LONG).await, Ok(false));
}

// 9d
#[tokio::test]
async fn a_phrase_opens_through_the_get_fallback_when_the_batch_reports_out_of_memory() {
    let (store, _setup) = store_with_a_backup().await;
    let good = store.manifest_ids();
    assert_eq!(good.len(), 1, "premise: one real manifest");
    let bad_bytes = b"opaque manifest".to_vec();
    let bad = ObjectId::of(ObjectKind::Manifest, &bad_bytes);
    store.put(&bad, &bad_bytes).await.expect("put opaque manifest");
    let ordered = OrderedBatchOutOfMemory::new(store, vec![bad, good[0]]);
    let batch_calls = Arc::clone(&ordered.batch_calls);

    let got = phrase_opens_store_in(ordered, &key(), LONG).await;

    assert_eq!(got, Ok(true), "the fallback get opens the second manifest");
    assert_eq!(
        batch_calls.load(Ordering::SeqCst),
        1,
        "heads() must not run another batch after the fallback opens the phrase"
    );
}

// 9b
#[tokio::test]
async fn a_manifest_that_is_listed_but_gone_is_an_error_not_a_wrong_phrase_unless_a_tip_opens() {
    // só o fantasma: nenhuma ponta, um manifest recusado por não existir
    let only_ghost = FakeStore::new();
    ghost_manifest(&only_ghost);
    assert_eq!(phrase_opens_store_in(only_ghost, &key(), LONG).await, Err(KeyError::RemoteBackupMissing));

    let (store, _setup) = store_with_a_backup().await;
    ghost_manifest(&store);
    // outra chave: o manifest real é recusado por não abrir (`Object`) E há o fantasma: o mesmo erro
    // (não distingue frase certa de errada)
    let other: VaultKey = derived(9);
    assert_eq!(phrase_opens_store_in(store.clone(), &other, LONG).await, Err(KeyError::RemoteBackupMissing));
    // a chave certa abre um manifest: o fantasma ao lado não impede
    assert_eq!(phrase_opens_store_in(store.clone(), &key(), LONG).await, Ok(true));
}

// 10
#[test]
fn begin_remote_only_generates_on_a_new_installation_with_an_empty_store() {
    let flow = KeyFlow::default();
    // (chave guardada, estado, loja tem manifest) -> erro esperado (None = gera)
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
        let keyring = if stored { Fake::with_secret(&[7u8; 32]) } else { Fake::default() };
        if state {
            with_state(&dirs);
        }
        let got = flow.begin_remote_with(&keyring, &dirs.data, &remote_id(), probed(manifests), POSITIONS);
        let ok = match (&got, &expected) {
            (Ok(begun), None) => begun.phrase.split_whitespace().count() == 24 && begun.positions == POSITIONS,
            (Err(error), Some(want)) => error == want,
            _ => false,
        };
        if !ok || !keyring.writes().is_empty() {
            wrong.push(format!(
                "stored={stored} state={state} manifests={manifests}: {:?}, writes={}",
                got.map(|b| b.positions),
                keyring.writes().len()
            ));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

// 11
#[test]
fn confirming_stores_the_key_when_the_new_probe_still_finds_an_empty_store() {
    let flow = KeyFlow::default();
    let dirs = Dirs::new();
    let keyring = Fake::default();
    let begun = flow.begin_remote_with(&keyring, &dirs.data, &remote_id(), probed(false), POSITIONS).expect("begin");
    let ticket = flow.confirm_remote_check(&remote_id(), &right_answers(&begun)).expect("the words are right");
    assert!(keyring.writes().is_empty(), "the check stores nothing");
    assert_eq!(flow.confirm_remote_commit(&keyring, &dirs.data, &remote_id(), &ticket, probed(false)), Ok(()));
    assert_eq!(keyring.writes().len(), 1, "exactly one write");
    // gravar descarta a chave gerada também no sucesso: a frase anotada não fica pendente na memória
    assert_eq!(flow.confirm_remote_check(&remote_id(), &right_answers(&begun)), Err(KeyError::NoPendingKey));
    let stored = load(&keyring).expect("read").expect("a key is stored");
    assert_eq!(stored.export_bytes().to_vec(), key_bytes(&begun.phrase), "the stored key is the one in the phrase");
}

// 12
#[test]
fn a_manifest_that_appears_between_begin_and_confirm_refuses_the_new_key_and_drops_it() {
    let flow = KeyFlow::default();
    let dirs = Dirs::new();
    let keyring = Fake::default();
    let begun = flow.begin_remote_with(&keyring, &dirs.data, &remote_id(), probed(false), POSITIONS).expect("begin");
    let ticket = flow.confirm_remote_check(&remote_id(), &right_answers(&begun)).expect("the words are right");
    let refused = flow.confirm_remote_commit(&keyring, &dirs.data, &remote_id(), &ticket, probed(true));
    assert_eq!(refused, Err(KeyError::NotNewInstallation));
    assert!(keyring.writes().is_empty(), "nothing is stored");
    // a chave gerada foi descartada: a frase anotada não vale mais
    assert_eq!(flow.confirm_remote_check(&remote_id(), &right_answers(&begun)), Err(KeyError::NoPendingKey));
    assert_eq!(flow.confirm_remote_commit(&keyring, &dirs.data, &remote_id(), &ticket, probed(false)), Err(KeyError::NoPendingKey));
}

// 13
#[test]
fn checking_twice_gives_the_same_ticket_and_consumes_nothing() {
    let flow = KeyFlow::default();
    let dirs = Dirs::new();
    let keyring = Fake::default();
    let begun = flow.begin_remote_with(&keyring, &dirs.data, &remote_id(), probed(false), POSITIONS).expect("begin");
    let answers = right_answers(&begun);
    // sem sonda não há `Probed`, então o comando não chama o `commit` (aqui não há sonda: o teste só
    // prova que o `check` não consome nada); nada foi gravado e o `Pending` segue
    let first = flow.confirm_remote_check(&remote_id(), &answers).expect("first check");
    assert!(keyring.writes().is_empty());
    let again = flow.confirm_remote_check(&remote_id(), &answers).expect("the pending key is still there");
    assert_eq!(first, again, "the same pending key gives the same ticket");
    assert_eq!(flow.confirm_remote_commit(&keyring, &dirs.data, &remote_id(), &again, probed(false)), Ok(()));
    assert_eq!(keyring.writes().len(), 1);
}

// 14
#[test]
fn wrong_words_are_refused_and_keep_the_pending_key() {
    let flow = KeyFlow::default();
    let dirs = Dirs::new();
    let keyring = Fake::default();
    let begun = flow.begin_remote_with(&keyring, &dirs.data, &remote_id(), probed(false), POSITIONS).expect("begin");
    let wrong = vec!["x".to_string(), "y".to_string(), "z".to_string()];
    assert_eq!(flow.confirm_remote_check(&remote_id(), &wrong), Err(KeyError::WrongWords));
    assert!(keyring.writes().is_empty());
    assert!(flow.confirm_remote_check(&remote_id(), &right_answers(&begun)).is_ok(), "the pending key survives a wrong try");
}

// 15
#[test]
fn a_new_begin_between_check_and_commit_makes_the_old_ticket_fail_and_keeps_the_new_key() {
    let flow = KeyFlow::default();
    let dirs = Dirs::new();
    let keyring = Fake::default();
    let first = flow.begin_remote_with(&keyring, &dirs.data, &remote_id(), probed(false), POSITIONS).expect("begin");
    let old_ticket = flow.confirm_remote_check(&remote_id(), &right_answers(&first)).expect("check");
    // outro `begin` enquanto a rede rodava (a trava do `Pending` está solta entre as duas metades)
    let second = flow.begin_remote_with(&keyring, &dirs.data, &remote_id(), probed(false), POSITIONS).expect("second begin");
    assert_ne!(first.phrase, second.phrase, "premise: another key was generated");
    assert_eq!(
        flow.confirm_remote_commit(&keyring, &dirs.data, &remote_id(), &old_ticket, probed(false)),
        Err(KeyError::NoPendingKey)
    );
    assert!(keyring.writes().is_empty(), "the old ticket must not store anything");
    let new_ticket = flow.confirm_remote_check(&remote_id(), &right_answers(&second)).expect("the new pending key survives");
    assert_ne!(old_ticket, new_ticket);
    assert_eq!(flow.confirm_remote_commit(&keyring, &dirs.data, &remote_id(), &new_ticket, probed(false)), Ok(()));
    assert_eq!(keyring.writes().len(), 1);
    let stored = load(&keyring).expect("read").expect("a key is stored");
    assert_eq!(stored.export_bytes().to_vec(), key_bytes(&second.phrase), "the stored key is the second phrase");
}

// 16
#[test]
fn a_cancel_between_check_and_commit_makes_the_ticket_fail() {
    let flow = KeyFlow::default();
    let dirs = Dirs::new();
    let keyring = Fake::default();
    let begun = flow.begin_remote_with(&keyring, &dirs.data, &remote_id(), probed(false), POSITIONS).expect("begin");
    let ticket = flow.confirm_remote_check(&remote_id(), &right_answers(&begun)).expect("check");
    flow.cancel();
    assert_eq!(flow.confirm_remote_commit(&keyring, &dirs.data, &remote_id(), &ticket, probed(false)), Err(KeyError::NoPendingKey));
    assert!(keyring.writes().is_empty());
}

// 18
#[test]
fn a_local_pending_key_is_not_confirmed_by_the_remote_path_and_the_reverse() {
    let flow = KeyFlow::default();
    let dirs = Dirs::new();
    let keyring = Fake::default();
    // remoto pendente, confirmação local: recusa (com as palavras certas e com as erradas)
    let remote_begun = flow.begin_remote_with(&keyring, &dirs.data, &remote_id(), probed(false), POSITIONS).expect("begin remote");
    assert_eq!(
        flow.confirm(&keyring, &dirs.data, &right_answers(&remote_begun)),
        Err(KeyError::NoPendingKey)
    );
    let wrong = vec!["x".to_string(), "y".to_string(), "z".to_string()];
    assert_eq!(flow.confirm(&keyring, &dirs.data, &wrong), Err(KeyError::NoPendingKey));
    assert!(keyring.writes().is_empty());
    // o pendente remoto sobreviveu às recusas locais
    let ticket = flow.confirm_remote_check(&remote_id(), &right_answers(&remote_begun)).expect("the remote pending key survives");
    // local pendente, confirmação remota: recusa e o pendente local continua valendo
    let local_begun = flow.begin_with(&keyring, &dirs.data, dir(&dirs.store), POSITIONS).expect("begin local");
    assert_eq!(flow.confirm_remote_check(&remote_id(), &right_answers(&local_begun)), Err(KeyError::NoPendingKey));
    assert_eq!(
        flow.confirm_remote_commit(&keyring, &dirs.data, &remote_id(), &ticket, probed(false)),
        Err(KeyError::NoPendingKey),
        "the remote ticket does not confirm a local pending key"
    );
    assert!(keyring.writes().is_empty());
    assert_eq!(flow.confirm(&keyring, &dirs.data, &right_answers(&local_begun)), Ok(()));
}

// 19
#[test]
fn save_generated_decided_refuses_unless_the_installation_is_new() {
    let lock = Mutex::new(());
    let cases = [
        (false, false, false, Ok(())),
        (false, false, true, Err(KeyError::NotNewInstallation)),
        (false, true, false, Err(KeyError::NotNewInstallation)),
        (true, false, false, Err(KeyError::AlreadyConfigured)),
    ];
    let mut wrong = Vec::new();
    for (stored, state, manifests, expected) in cases {
        let dirs = Dirs::new();
        let keyring = if stored { Fake::with_secret(&[7u8; 32]) } else { Fake::default() };
        if state {
            with_state(&dirs);
        }
        let got = save_generated_decided(&keyring, &dirs.data, probed(manifests), &root(3), &lock);
        let wrote = keyring.writes().len();
        let want_writes = usize::from(expected.is_ok());
        if got != expected || wrote != want_writes {
            wrong.push(format!("stored={stored} state={state} manifests={manifests}: {got:?}, writes={wrote}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

// 20
#[test]
fn the_remote_status_follows_the_decision() {
    let mut wrong = Vec::new();
    for (stored, state, manifests, expected) in [
        (true, false, false, KeyStatus::Ready),
        (false, false, false, KeyStatus::MayGenerate),
        (false, false, true, KeyStatus::MustTypePhrase),
        (false, true, false, KeyStatus::MustTypePhrase),
    ] {
        let dirs = Dirs::new();
        let keyring = if stored { Fake::with_secret(&[7u8; 32]) } else { Fake::default() };
        if state {
            with_state(&dirs);
        }
        let got = status_remote(&keyring, &dirs.data, probed(manifests));
        if got != Ok(expected) {
            wrong.push(format!("stored={stored} state={state} manifests={manifests}: {got:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

// 21
#[test]
fn a_remote_pending_key_is_bound_to_the_destination_that_generated_it() {
    let flow = KeyFlow::default();
    let dirs = Dirs::new();
    let keyring = Fake::default();
    let begun = flow.begin_remote_with(&keyring, &dirs.data, &remote_id(), probed(false), POSITIONS).expect("begin");
    let answers = right_answers(&begun);
    // outro destino não confere as palavras (nem com as certas, nem com as erradas) e não gasta o pendente
    let wrong = vec!["x".to_string(), "y".to_string(), "z".to_string()];
    assert_eq!(flow.confirm_remote_check(&other_remote_id(), &wrong), Err(KeyError::NoPendingKey));
    assert_eq!(flow.confirm_remote_check(&other_remote_id(), &answers), Err(KeyError::NoPendingKey));
    let ticket = flow.confirm_remote_check(&remote_id(), &answers).expect("the words are right for this destination");
    // o commit com outro destino recusa e o pendente do destino certo sobrevive
    assert_eq!(
        flow.confirm_remote_commit(&keyring, &dirs.data, &other_remote_id(), &ticket, probed(false)),
        Err(KeyError::NoPendingKey)
    );
    assert!(keyring.writes().is_empty(), "the wrong destination must not store anything");
    assert_eq!(flow.confirm_remote_commit(&keyring, &dirs.data, &remote_id(), &ticket, probed(false)), Ok(()));
    assert_eq!(keyring.writes().len(), 1, "exactly one write on the right destination");
}

// --- P44 (bu1): quantos manifests a conferência da frase lê ---

/// O que o `get` devolve para um id plantado na frente da listagem.
type Planted = Result<Option<Vec<u8>>, StoreError>;

/// O `FakeStore` visto por um serviço que conta as leituras. `ahead` são ids postos na FRENTE da
/// listagem, com o que o `get` devolve para cada um (`Ok(None)`: listado e ausente; bytes de outro
/// hash: corrompido; erro: o do serviço). Depois de `slow_after` leituras o `get` não volta a tempo
/// (o limite de pedidos do gateway, com o `Retry-After`). `per_get_delay` põe uma espera curta em
/// todo `get` (uma loja lenta que responde antes do prazo de cada operação).
#[derive(Clone)]
struct Metered {
    inner: FakeStore,
    gets: Arc<AtomicUsize>,
    ahead: Vec<(ObjectId, Planted)>,
    slow_after: Option<usize>,
    per_get_delay: Duration,
    fail_gets: Option<StoreError>,
}

impl Metered {
    fn new(inner: FakeStore) -> Metered {
        Metered {
            inner,
            gets: Arc::default(),
            ahead: Vec::new(),
            slow_after: None,
            per_get_delay: Duration::ZERO,
            fail_gets: None,
        }
    }

    fn gets(&self) -> usize {
        self.gets.load(Ordering::SeqCst)
    }
}

impl BlobStore for Metered {
    fn put(&self, id: &ObjectId, bytes: &[u8]) -> impl Future<Output = Result<(), StoreError>> + Send {
        self.inner.put(id, bytes)
    }
    fn get(&self, id: &ObjectId) -> impl Future<Output = Result<Option<Vec<u8>>, StoreError>> + Send {
        let call = self.gets.fetch_add(1, Ordering::SeqCst) + 1;
        let slow = self.slow_after.is_some_and(|limit| call > limit);
        let planted = self.ahead.iter().find(|(planted, _)| planted == id).map(|(_, answer)| answer.clone());
        let failure = self.fail_gets.clone();
        let delay = self.per_get_delay;
        let real = self.inner.get(id);
        async move {
            if slow {
                tokio::time::sleep(LONG).await;
            }
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            match (failure, planted) {
                (Some(error), _) => Err(error),
                (None, Some(answer)) => answer,
                (None, None) => real.await,
            }
        }
    }
    fn has(&self, id: &ObjectId) -> impl Future<Output = Result<bool, StoreError>> + Send {
        self.inner.has(id)
    }
    fn list(&self, kind: ObjectKind) -> impl Future<Output = Result<Vec<ObjectId>, StoreError>> + Send {
        let mut ids: Vec<ObjectId> =
            self.ahead.iter().map(|(id, _)| *id).filter(|id| id.kind == kind).collect();
        let real = self.inner.list(kind);
        async move {
            ids.extend(real.await?);
            Ok(ids)
        }
    }
    fn delete(&self, id: &ObjectId) -> impl Future<Output = Result<(), StoreError>> + Send {
        self.inner.delete(id)
    }
    fn capabilities(&self) -> Capabilities {
        self.inner.capabilities()
    }
}

/// `FakeStore` com o lote do `HubStore` (limite de ids por chamada), contando os `get` únicos e
/// gravando cada `get_manifests` recebido. `order` força a ordem do `list` de manifests; `delay`,
/// `fail_batches` e `short_batches` moldam a resposta do lote (lento, erro sistêmico, menos
/// resultados que ids).
#[derive(Clone)]
struct Batched {
    inner: FakeStore,
    limit: usize,
    gets: Arc<AtomicUsize>,
    batches: Arc<Mutex<Vec<Vec<ObjectId>>>>,
    order: Option<Vec<ObjectId>>,
    delay: Duration,
    /// Erro sistêmico do primeiro `get_manifests`; consumido, para o teste provar que o primeiro
    /// erro já decide (não cai no `heads()` seguinte).
    fail_batches: Arc<Mutex<Option<StoreError>>>,
    /// Quantos `get_manifests` seguintes devolvem uma lista vazia (curta).
    short_batches: Arc<AtomicUsize>,
}

impl Batched {
    fn new(inner: FakeStore, limit: usize) -> Batched {
        Batched {
            inner,
            limit,
            gets: Arc::default(),
            batches: Arc::default(),
            order: None,
            delay: Duration::ZERO,
            fail_batches: Arc::default(),
            short_batches: Arc::default(),
        }
    }

    fn with_order(mut self, order: Vec<ObjectId>) -> Batched {
        self.order = Some(order);
        self
    }

    fn slow(mut self, delay: Duration) -> Batched {
        self.delay = delay;
        self
    }

    fn failing(self, error: StoreError) -> Batched {
        *self.fail_batches.lock().expect("lock fail") = Some(error);
        self
    }

    fn short(self) -> Batched {
        self.short_batches.store(1, Ordering::SeqCst);
        self
    }

    fn gets(&self) -> usize {
        self.gets.load(Ordering::SeqCst)
    }

    fn batches(&self) -> Vec<Vec<ObjectId>> {
        self.batches.lock().expect("lock batches").clone()
    }
}

impl BlobStore for Batched {
    fn put(&self, id: &ObjectId, bytes: &[u8]) -> impl Future<Output = Result<(), StoreError>> + Send {
        self.inner.put(id, bytes)
    }

    fn get(&self, id: &ObjectId) -> impl Future<Output = Result<Option<Vec<u8>>, StoreError>> + Send {
        if id.kind == ObjectKind::Manifest {
            self.gets.fetch_add(1, Ordering::SeqCst);
        }
        self.inner.get(id)
    }

    fn manifest_batch_limit(&self) -> usize {
        self.limit
    }

    fn get_manifests(
        &self,
        ids: &[ObjectId],
    ) -> impl Future<Output = Vec<Result<Option<Vec<u8>>, StoreError>>> + Send
    where
        Self: Sync,
    {
        self.batches.lock().expect("lock batches").push(ids.to_vec());
        let delay = self.delay;
        let fail = self.fail_batches.lock().expect("lock fail").take();
        let short = self
            .short_batches
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |left| left.checked_sub(1))
            .is_ok();
        let inner = self.inner.clone();
        let ids = ids.to_vec();
        async move {
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            if let Some(error) = fail {
                return vec![Err(error); ids.len()];
            }
            if short {
                return Vec::new();
            }
            let mut out = Vec::with_capacity(ids.len());
            for id in &ids {
                out.push(inner.get(id).await);
            }
            out
        }
    }

    fn has(&self, id: &ObjectId) -> impl Future<Output = Result<bool, StoreError>> + Send {
        self.inner.has(id)
    }

    fn list(&self, kind: ObjectKind) -> impl Future<Output = Result<Vec<ObjectId>, StoreError>> + Send {
        let order = if kind == ObjectKind::Manifest { self.order.clone() } else { None };
        let inner = self.inner.clone();
        async move {
            if let Some(order) = order {
                return Ok(order);
            }
            let mut ids = inner.list(kind).await?;
            if kind == ObjectKind::Manifest {
                ids.sort_by_key(|id| id.hash);
            }
            Ok(ids)
        }
    }

    fn delete(&self, id: &ObjectId) -> impl Future<Output = Result<(), StoreError>> + Send {
        self.inner.delete(id)
    }

    fn capabilities(&self) -> Capabilities {
        self.inner.capabilities()
    }
}

/// Uma loja remota falsa com `count` backups de verdade, um manifest cada.
async fn store_with_backups(count: usize) -> (FakeStore, super::tests::Setup) {
    let (store, s) = store_with_a_backup().await;
    let db_path = s.data.join("anchor.db");
    for round in 1..count {
        put(&s.data, "asset_attachments/1/a.pdf", format!("version {round}").as_bytes());
        let now = 1_000 + round as u64;
        let made =
            backup(&s.db, &s.data, &db_path, &remote(), || Ok::<_, BackupError>(store.clone()), &key(), now, false)
                .await;
        assert!(made.is_ok(), "premise: backup {round} was made: {made:?}");
    }
    assert_eq!(store.manifest_ids().len(), count, "premise: one manifest per backup");
    (store, s)
}

// 22 (reproduz o bu1: com o limite de pedidos, ler todos os manifests não cabe no prazo)
#[tokio::test]
async fn the_right_phrase_is_accepted_even_when_reading_every_backup_would_miss_the_deadline() {
    let (store, _setup) = store_with_backups(10).await;
    let mut limited = Metered::new(store);
    limited.slow_after = Some(2);
    let got = phrase_opens_store_in(limited, &key(), Duration::from_secs(2)).await;
    assert_eq!(got, Ok(true));
}

// 23
#[tokio::test]
async fn the_right_phrase_reads_a_single_manifest() {
    let (store, _setup) = store_with_backups(10).await;
    let metered = Metered::new(store);
    assert_eq!(phrase_opens_store_in(metered.clone(), &key(), LONG).await, Ok(true));
    assert_eq!(metered.gets(), 1, "one manifest that opens is proof enough");
}

// 24 (a contagem prova que é a 1ª passada que pula o objeto ruim)
#[tokio::test]
async fn a_bad_manifest_listed_first_does_not_hide_one_that_opens() {
    let (store, _setup) = store_with_backups(2).await;
    let mut metered = Metered::new(store);
    metered.ahead = vec![
        (ObjectId::of(ObjectKind::Manifest, b"listed but gone"), Ok(None)),
        (ObjectId::of(ObjectKind::Manifest, b"listed as this"), Ok(Some(b"served as that".to_vec()))),
        (
            ObjectId::of(ObjectKind::Manifest, b"too big to read"),
            Err(StoreError::Unavailable(io::ErrorKind::InvalidData)),
        ),
    ];
    assert_eq!(phrase_opens_store_in(metered.clone(), &key(), LONG).await, Ok(true));
    assert_eq!(metered.gets(), 4, "the three bad ones and the first that opens");
}

// 25 (caracterização: a contagem protege a frase errada de pagar duas vezes)
#[tokio::test]
async fn a_wrong_phrase_lists_once_and_reads_each_manifest_only_once() {
    let (store, _setup) = store_with_backups(10).await;
    store.reset_list_calls();
    let metered = Metered::new(store.clone());
    let other: VaultKey = derived(9);
    assert_eq!(phrase_opens_store_in(metered.clone(), &other, LONG).await, Ok(false));
    assert_eq!(metered.gets(), 10);
    assert_eq!(store.manifest_list_calls(), 1);
}

// 26 (caracterização)
#[tokio::test]
async fn a_service_failure_while_reading_stops_at_the_first_manifest() {
    for error in [StoreError::Unavailable(io::ErrorKind::TimedOut), StoreError::QuotaExceeded] {
        // um ambiente novo por volta: o estado do 1º backup faria o 2º recusar a loja nova e vazia
        let (store, _setup) = store_with_backups(3).await;
        let mut metered = Metered::new(store);
        metered.fail_gets = Some(error.clone());
        let got = phrase_opens_store_in(metered.clone(), &key(), LONG).await;
        assert_eq!(got, Err(KeyError::RemoteUnreadable), "{error:?}");
        assert_eq!(metered.gets(), 1, "{error:?}");
    }
}

// 27 (a mudança de regra em relação ao local, que recusa esta loja)
#[tokio::test]
async fn a_newer_epoch_of_the_own_key_beside_a_backup_does_not_refuse_the_phrase() {
    let (store, _setup) = store_with_a_backup().await;
    plant_manifest(&store, &key(), 1).await;
    assert_eq!(phrase_opens_store_in(store.clone(), &key(), LONG).await, Ok(true));
}

// 28 (caracterização: só abre uma época que o app não usa)
#[tokio::test]
async fn a_newer_epoch_of_the_own_key_alone_is_still_not_opened_remotely() {
    let store = FakeStore::new();
    plant_manifest(&store, &key(), 1).await;
    let got = phrase_opens_store_in(store.clone(), &key(), LONG).await;
    assert_eq!(got, Err(KeyError::RemoteUnreadable));
}

// 29: o que passa do teto não fica em memória e é pedido de novo, com os mesmos bytes
#[tokio::test]
async fn what_does_not_fit_in_the_memory_budget_is_asked_again() {
    let store = FakeStore::new();
    let mut ids = Vec::new();
    for bytes in [vec![1u8; 100], vec![2u8; 100]] {
        let id = ObjectId::of(ObjectKind::Manifest, &bytes);
        store.put(&id, &bytes).await.expect("put");
        ids.push(id);
    }
    let metered = Metered::new(store);
    let remembered = Remembered::with_budget(metered.clone(), 150);
    for _ in 0..2 {
        assert_eq!(remembered.get(&ids[0]).await, Ok(Some(vec![1u8; 100])));
        assert_eq!(remembered.get(&ids[1]).await, Ok(Some(vec![2u8; 100])));
    }
    assert_eq!(metered.gets(), 3, "the first is kept; the second does not fit and is read twice");
}

// 30: o teto que a conferência usa é o de verdade (64 MiB somados)
#[tokio::test]
async fn the_budget_in_use_does_not_keep_two_objects_of_forty_mib() {
    let store = FakeStore::new();
    let mut ids = Vec::new();
    for fill in [1u8, 2] {
        let bytes = vec![fill; 40 * 1024 * 1024];
        let id = ObjectId::of(ObjectKind::Manifest, &bytes);
        store.put(&id, &bytes).await.expect("put");
        ids.push(id);
    }
    let metered = Metered::new(store);
    let remembered = Remembered::new(metered.clone());
    for _ in 0..2 {
        for id in &ids {
            assert!(remembered.get(id).await.expect("get").is_some());
        }
    }
    assert_eq!(metered.gets(), 3);
}

// 31: o acerto na memória cede a vez ao executor (senão uma passada só de memória o prende)
#[tokio::test]
async fn an_object_answered_from_memory_yields_to_the_runtime() {
    let store = FakeStore::new();
    let id = ObjectId::of(ObjectKind::Manifest, b"kept");
    store.put(&id, b"kept").await.expect("put");
    let remembered = Remembered::new(store);
    assert_eq!(remembered.get(&id).await, Ok(Some(b"kept".to_vec())));
    let pending_first = tokio::select! {
        biased;
        _ = remembered.get(&id) => false,
        _ = async {} => true,
    };
    assert!(pending_first, "a cached answer must yield to the runtime at the first poll");
}

// 32 (reproduz o bu1 restante: a frase errada não pode virar prazo estourado numa loja lenta)
#[tokio::test]
async fn a_wrong_phrase_gets_a_verdict_when_the_whole_check_outlasts_the_deadline() {
    let (store, _setup) = store_with_a_backup().await;
    for round in 0..29 {
        let bytes = format!("opaque manifest {round}").into_bytes();
        let id = ObjectId::of(ObjectKind::Manifest, &bytes);
        store.put(&id, &bytes).await.expect("put opaque manifest");
    }
    let mut metered = Metered::new(store);
    metered.per_get_delay = Duration::from_millis(10);
    let started = Instant::now();
    let got = phrase_opens_store_in(metered.clone(), &derived(9), Duration::from_millis(200)).await;
    assert_eq!(got, Ok(false));
    assert_eq!(metered.gets(), 30, "the wrong phrase reads every manifest");
    assert!(
        started.elapsed() >= Duration::from_millis(250),
        "premise: the whole check (30 x 10 ms) outlasts the 200 ms deadline"
    );
    assert!(started.elapsed() < Duration::from_secs(3), "the check must end within the test budget");
}

// 33 (o prazo por operação corta a 2ª leitura antes do teto total de 2 manifests = 4 prazos)
#[tokio::test]
async fn a_read_slower_than_the_per_operation_deadline_ends_as_unreadable() {
    let (store, _setup) = store_with_a_backup().await;
    let bytes = b"opaque manifest".to_vec();
    let id = ObjectId::of(ObjectKind::Manifest, &bytes);
    store.put(&id, &bytes).await.expect("put opaque manifest");
    let mut metered = Metered::new(store);
    metered.slow_after = Some(1);
    let deadline = Duration::from_millis(500);
    assert_eq!(phrase_total_budget(deadline, 2), Duration::from_secs(2), "the total is not the op limit");
    let started = Instant::now();
    let got = phrase_opens_store_in(metered.clone(), &derived(9), deadline).await;
    assert_eq!(got, Err(KeyError::RemoteUnreadable));
    assert_eq!(metered.gets(), 2, "the 2nd read started and was cut by the per-operation deadline");
    assert!(
        started.elapsed() < Duration::from_millis(900),
        "the 2nd read was cut at the 500 ms per-operation deadline, not at the 2 s total cap"
    );
}

// 34 (o teto total de 8 passos-base corta uma loja que responde sempre antes do prazo por operação)
#[tokio::test]
async fn the_total_cap_ends_a_wrong_phrase_on_a_very_slow_store_as_unreadable() {
    let store = FakeStore::new();
    for round in 0..100 {
        let bytes = format!("opaque manifest {round}").into_bytes();
        let id = ObjectId::of(ObjectKind::Manifest, &bytes);
        store.put(&id, &bytes).await.expect("put opaque manifest");
    }
    let mut metered = Metered::new(store);
    metered.per_get_delay = Duration::from_millis(10);
    let started = Instant::now();
    let got = phrase_opens_store_in(metered.clone(), &derived(9), Duration::from_millis(100)).await;
    assert_eq!(got, Err(KeyError::RemoteUnreadable));
    assert!(
        started.elapsed() >= Duration::from_millis(750),
        "premise: the 8 x 100 ms cap cut the check, not the 100 ms op deadline"
    );
    assert!(started.elapsed() < Duration::from_secs(3), "the cap must stop the check");
}

/// `has` que demora `SlowHas.0` e responde `Ok(false)` (sem o timeout, o teste recebe `Ok`).
#[derive(Clone)]
struct SlowHas(Duration);

impl BlobStore for SlowHas {
    fn put(&self, _: &ObjectId, _: &[u8]) -> impl Future<Output = Result<(), StoreError>> + Send {
        ready(Err(StoreError::Unavailable(io::ErrorKind::Other)))
    }

    fn get(&self, _: &ObjectId) -> impl Future<Output = Result<Option<Vec<u8>>, StoreError>> + Send {
        ready(Ok(None))
    }

    fn has(&self, _: &ObjectId) -> impl Future<Output = Result<bool, StoreError>> + Send {
        let delay = self.0;
        async move {
            tokio::time::sleep(delay).await;
            Ok(false)
        }
    }

    fn list(&self, _: ObjectKind) -> impl Future<Output = Result<Vec<ObjectId>, StoreError>> + Send {
        ready(Ok(Vec::new()))
    }

    fn delete(&self, _: &ObjectId) -> impl Future<Output = Result<(), StoreError>> + Send {
        ready(Ok(()))
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities::new(true)
    }
}

// 35 (o prazo de `Timed::has` corta na hora; sem ele o `has` voltaria `Ok(false)` depois do sleep)
#[tokio::test]
async fn timed_has_cuts_a_slow_has_at_the_per_operation_deadline() {
    let timed = Timed::new(SlowHas(Duration::from_millis(200)), Duration::from_millis(50));
    let id = ObjectId::of(ObjectKind::Manifest, b"x");
    let started = Instant::now();
    let got = timed.has(&id).await;
    assert_eq!(got, Err(StoreError::Unavailable(io::ErrorKind::TimedOut)));
    assert!(started.elapsed() < Duration::from_millis(150), "the has was not cut at 50 ms");
}

/// 1º `get` devolve `InvalidData` depressa (não cacheia); os seguintes demoram `delay`.
#[derive(Clone)]
struct InvalidThenSlow {
    id: ObjectId,
    calls: Arc<AtomicUsize>,
    delay: Duration,
}

impl BlobStore for InvalidThenSlow {
    fn put(&self, _: &ObjectId, _: &[u8]) -> impl Future<Output = Result<(), StoreError>> + Send {
        ready(Err(StoreError::Unavailable(io::ErrorKind::Other)))
    }

    fn get(&self, _: &ObjectId) -> impl Future<Output = Result<Option<Vec<u8>>, StoreError>> + Send {
        let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        let delay = self.delay;
        async move {
            if call == 1 {
                return Err(StoreError::Unavailable(io::ErrorKind::InvalidData));
            }
            tokio::time::sleep(delay).await;
            Ok(None)
        }
    }

    fn has(&self, _: &ObjectId) -> impl Future<Output = Result<bool, StoreError>> + Send {
        ready(Ok(false))
    }

    fn list(&self, _: ObjectKind) -> impl Future<Output = Result<Vec<ObjectId>, StoreError>> + Send {
        ready(Ok(vec![self.id]))
    }

    fn delete(&self, _: &ObjectId) -> impl Future<Output = Result<(), StoreError>> + Send {
        ready(Ok(()))
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities::new(true)
    }
}

// 36 (o corte por operação na 2ª passada de heads() vira RemoteUnreadable, não WrongPhrase/Missing)
#[tokio::test]
async fn a_timeout_on_the_heads_pass_is_unreadable_not_wrong_phrase_or_missing() {
    let id = ObjectId::of(ObjectKind::Manifest, b"opaque");
    let store = InvalidThenSlow { id, calls: Arc::default(), delay: Duration::from_secs(1) };
    let op_timeout = Duration::from_millis(300);
    assert_eq!(phrase_total_budget(op_timeout, 1), Duration::from_millis(600));
    let started = Instant::now();
    let got = phrase_opens_store_in(store.clone(), &derived(9), op_timeout).await;
    assert_eq!(got, Err(KeyError::RemoteUnreadable));
    assert_eq!(store.calls.load(Ordering::SeqCst), 2, "the 2nd read is the heads() pass");
    assert!(
        started.elapsed() < Duration::from_millis(550),
        "the heads read was cut at the 300 ms op timeout, not at the 600 ms cap"
    );
}

// 37 (fronteiras do teto: 2 passos por manifest, mínimo 1, máximo 8)
#[test]
fn the_total_budget_doubles_per_manifest_and_caps_at_eight_steps() {
    let unit = Duration::from_secs(10);
    let cases = [
        (0usize, 1u32),
        (1, 2),
        (2, 4),
        (3, 6),
        (4, 8),
        (5, 8),
        (100, 8),
        (usize::MAX, 8),
    ];
    let mut wrong = Vec::new();
    for (manifests, steps) in cases {
        let got = phrase_total_budget(unit, manifests);
        let want = unit * steps;
        if got != want {
            wrong.push(format!("{manifests} manifests: got {got:?}, want {want:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

// --- P44: conferência da frase remota em lote (o primeiro manifest de GET único, o resto em lote) ---

async fn put_opaque_manifests(store: &FakeStore, count: usize) -> Vec<ObjectId> {
    for round in 0..count {
        let bytes = format!("opaque manifest {round}").into_bytes();
        let id = ObjectId::of(ObjectKind::Manifest, &bytes);
        store.put(&id, &bytes).await.expect("put opaque manifest");
    }
    let mut ids = store.manifest_ids();
    ids.sort_by_key(|id| id.hash);
    ids
}

// 38: o primeiro manifest continua sendo um `get` único; só o resto vai em lote
#[tokio::test]
async fn a_wrong_phrase_reads_the_first_manifest_with_get_and_the_rest_in_one_batch() {
    let store = FakeStore::new();
    let ids = put_opaque_manifests(&store, 5).await;
    store.reset_list_calls();
    let batched = Batched::new(store.clone(), 32);

    let got = phrase_opens_store_in(batched.clone(), &derived(9), LONG).await;

    assert_eq!(got, Ok(false));
    assert_eq!(batched.gets(), 1, "only the first manifest is read with a single GET");
    assert_eq!(batched.batches(), vec![ids[1..].to_vec()], "the rest goes in one batch");
    assert_eq!(store.manifest_list_calls(), 1, "the list is read once");
}

// 39: o lote respeita o teto de ids do protocolo e não pula o que sobra
#[tokio::test]
async fn the_phrase_check_reads_the_remaining_manifests_in_batches_of_the_store_limit() {
    let store = FakeStore::new();
    let ids = put_opaque_manifests(&store, 40).await;
    let batched = Batched::new(store, 32);

    let got = phrase_opens_store_in(batched.clone(), &derived(9), LONG).await;

    assert_eq!(got, Ok(false));
    assert_eq!(batched.gets(), 1, "only the first manifest is read with a single GET");
    assert_eq!(batched.batches(), vec![ids[1..33].to_vec(), ids[33..].to_vec()]);
}

// 40: a frase certa com um primeiro manifest que não abre ainda acha o que abre no lote
#[tokio::test]
async fn an_opener_reached_by_the_batch_still_proves_the_phrase() {
    let (store, _setup) = store_with_a_backup().await;
    let real_id = store.manifest_ids()[0];
    let bad_bytes = b"opaque first".to_vec();
    let bad_id = ObjectId::of(ObjectKind::Manifest, &bad_bytes);
    store.put(&bad_id, &bad_bytes).await.expect("put opaque first");
    let batched = Batched::new(store, 32).with_order(vec![bad_id, real_id]);

    let got = phrase_opens_store_in(batched.clone(), &key(), LONG).await;

    assert_eq!(got, Ok(true));
    assert_eq!(batched.gets(), 1, "the first manifest is read with a single GET");
    assert_eq!(batched.batches(), vec![vec![real_id]], "the opener came from the batch");
}

// 41 (caracterização; a prova é a mutação): bytes de outro id no lote não provam a frase
#[tokio::test]
async fn a_batch_result_with_the_wrong_hash_is_not_opened_as_the_phrase() {
    let (origin, _setup) = store_with_a_backup().await;
    let real_id = origin.manifest_ids()[0];
    let real_bytes = origin.get(&real_id).await.expect("get").expect("bytes");
    let fake = FakeStore::new();
    let bad_bytes = b"opaque first".to_vec();
    let bad_id = ObjectId::of(ObjectKind::Manifest, &bad_bytes);
    fake.put(&bad_id, &bad_bytes).await.expect("put opaque first");
    let impostor_id = ObjectId::of(ObjectKind::Manifest, b"another id");
    fake.insert(impostor_id, &real_bytes);
    let batched = Batched::new(fake, 32).with_order(vec![bad_id, impostor_id]);

    let got = phrase_opens_store_in(batched, &key(), LONG).await;

    assert_eq!(got, Err(KeyError::RemoteUnreadable), "the bytes did not match the id");
}

// 42: erro sistêmico no lote não vira "frase errada"
#[tokio::test]
async fn a_batch_failure_is_unreadable_not_wrong_phrase() {
    let mut wrong = Vec::new();
    for error in [StoreError::Unavailable(io::ErrorKind::TimedOut), StoreError::QuotaExceeded] {
        let store = FakeStore::new();
        put_opaque_manifests(&store, 3).await;
        let batched = Batched::new(store, 32).failing(error.clone());
        let got = phrase_opens_store_in(batched, &derived(9), LONG).await;
        if got != Err(KeyError::RemoteUnreadable) {
            wrong.push(format!("{error:?}: {got:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

// 43: lote com menos resultados que ids falha fechado (não vira "frase errada")
#[tokio::test]
async fn a_short_batch_is_unreadable_not_wrong_phrase() {
    let store = FakeStore::new();
    put_opaque_manifests(&store, 2).await;
    let batched = Batched::new(store, 32).short();

    let got = phrase_opens_store_in(batched.clone(), &derived(9), LONG).await;

    assert_eq!(got, Err(KeyError::RemoteUnreadable));
    assert_eq!(batched.batches().len(), 1, "the short batch is not retried by the heads() pass");
}

// 44: os invólucros da conferência delegam o limite do lote
#[test]
fn the_phrase_check_wrappers_delegate_the_batch_limit() {
    let batched = Batched::new(FakeStore::new(), 32);
    let timed = Timed::new(batched.clone(), LONG);
    assert_eq!(timed.manifest_batch_limit(), 32, "Timed did not delegate the batch limit");
    let remembered = Remembered::new(timed);
    assert_eq!(remembered.manifest_batch_limit(), 32, "Remembered did not delegate the batch limit");
}

// 45: o prazo por operação corta o lote inteiro
#[tokio::test]
async fn timed_get_manifests_cuts_a_slow_batch_at_the_per_operation_deadline() {
    let store = FakeStore::new();
    let a = ObjectId::of(ObjectKind::Manifest, b"a");
    let b = ObjectId::of(ObjectKind::Manifest, b"b");
    store.put(&a, b"a").await.expect("put a");
    store.put(&b, b"b").await.expect("put b");
    let batched = Batched::new(store, 32).slow(Duration::from_millis(200));
    let timed = Timed::new(batched, Duration::from_millis(50));
    let started = Instant::now();

    let got = timed.get_manifests(&[a, b]).await;

    assert_eq!(got, vec![Err(StoreError::Unavailable(io::ErrorKind::TimedOut)); 2]);
    assert!(started.elapsed() < Duration::from_millis(150), "the batch was not cut at 50 ms");
}

// 46: Remembered usa o lote, guarda o que cabe no orçamento e pede de novo só o que não coube
#[tokio::test]
async fn remembered_get_manifests_uses_the_batch_and_respects_the_budget() {
    let store = FakeStore::new();
    let first = vec![1u8; 100];
    let second = vec![2u8; 100];
    let id1 = ObjectId::of(ObjectKind::Manifest, &first);
    let id2 = ObjectId::of(ObjectKind::Manifest, &second);
    store.put(&id1, &first).await.expect("put 1");
    store.put(&id2, &second).await.expect("put 2");
    let batched = Batched::new(store, 32);
    let remembered = Remembered::with_budget(batched.clone(), 150);

    let got = remembered.get_manifests(&[id1, id2]).await;
    assert_eq!(got, vec![Ok(Some(first.clone())), Ok(Some(second.clone()))]);
    assert_eq!(batched.batches(), vec![vec![id1, id2]]);
    assert_eq!(batched.gets(), 0, "Remembered read through the batch");

    let again = remembered.get_manifests(&[id1, id2]).await;
    assert_eq!(again, vec![Ok(Some(first)), Ok(Some(second))]);
    assert_eq!(batched.batches(), vec![vec![id1, id2], vec![id2]], "only what did not fit was asked again");

    let cached_ids = [id1, id2];
    let pending_first = tokio::select! {
        biased;
        _ = remembered.get_manifests(&cached_ids) => false,
        _ = async {} => true,
    };
    assert!(pending_first, "a batch with a cached item must yield to the runtime at the first poll");
}

// 47: erro de contrato/sistêmico no lote não é pulado (o primeiro erro já decide, sem cair no heads)
#[tokio::test]
async fn a_batch_contract_error_is_unreadable_even_when_a_later_batch_would_open() {
    let mut wrong = Vec::new();
    for error in [StoreError::AccountGone, StoreError::IdMismatch] {
        let (store, _setup) = store_with_a_backup().await;
        assert_eq!(
            phrase_opens_store_in(store.clone(), &key(), LONG).await,
            Ok(true),
            "premise: a later batch would deliver the real manifest that opens with the key"
        );
        let real_id = store.manifest_ids()[0];
        let bad_bytes = b"opaque first".to_vec();
        let bad_id = ObjectId::of(ObjectKind::Manifest, &bad_bytes);
        store.put(&bad_id, &bad_bytes).await.expect("put opaque first");
        let batched = Batched::new(store, 32).with_order(vec![bad_id, real_id]).failing(error.clone());
        let got = phrase_opens_store_in(batched, &key(), LONG).await;
        if got != Err(KeyError::RemoteUnreadable) {
            wrong.push(format!("{error:?}: {got:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

// 48: o limite do lote é clampado às duas pontas do contrato (1 e MAX_BATCH_IDS = 32)
#[tokio::test]
async fn the_phrase_check_clamps_the_batch_limit_to_the_request_contract() {
    let store = FakeStore::new();
    let ids = put_opaque_manifests(&store, 40).await;
    let oversized = Batched::new(store, 100);

    assert_eq!(phrase_opens_store_in(oversized.clone(), &derived(9), LONG).await, Ok(false));
    assert_eq!(
        oversized.batches(),
        vec![ids[1..33].to_vec(), ids[33..].to_vec()],
        "a store limit above 32 is clamped to 32"
    );

    let store = FakeStore::new();
    let ids = put_opaque_manifests(&store, 3).await;
    let zero = Batched::new(store, 0);

    assert_eq!(phrase_opens_store_in(zero.clone(), &derived(9), LONG).await, Ok(false));
    assert_eq!(zero.batches(), vec![vec![ids[1]], vec![ids[2]]], "a store limit of 0 is clamped to 1");
}

// 49: lote todo em memória (fetch vazio) cede a vez e não consulta o inner
#[tokio::test]
async fn remembered_answers_a_fully_cached_batch_from_memory_and_yields() {
    let store = FakeStore::new();
    let first = vec![1u8; 100];
    let second = vec![2u8; 100];
    let id1 = ObjectId::of(ObjectKind::Manifest, &first);
    let id2 = ObjectId::of(ObjectKind::Manifest, &second);
    store.put(&id1, &first).await.expect("put 1");
    store.put(&id2, &second).await.expect("put 2");
    let batched = Batched::new(store, 32);
    let remembered = Remembered::with_budget(batched.clone(), 200);

    assert_eq!(remembered.get_manifests(&[id1, id2]).await, vec![Ok(Some(first.clone())), Ok(Some(second.clone()))]);
    assert_eq!(batched.batches(), vec![vec![id1, id2]]);

    let ids = [id1, id2];
    let pending_first = tokio::select! {
        biased;
        _ = remembered.get_manifests(&ids) => false,
        _ = async {} => true,
    };
    assert!(pending_first, "a fully cached batch must yield to the runtime at the first poll");

    assert_eq!(remembered.get_manifests(&ids).await, vec![Ok(Some(first)), Ok(Some(second))]);
    assert_eq!(batched.batches(), vec![vec![id1, id2]], "the fully cached batch must not call the inner store");
}
