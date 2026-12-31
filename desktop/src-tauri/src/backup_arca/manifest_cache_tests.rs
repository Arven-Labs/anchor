//! O cache de manifests (`manifest_cache.rs`, P44 bu6): as regras sobre o embrulho sozinho e o
//! efeito nas cinco operações remotas, sobre o `FakeStore`.

use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use arca_core::object::{ObjectId, ObjectKind};
use arca_core::store::{BlobStore, Capabilities, StoreError};
use arca_core::VaultKey;
use rand::{rngs::OsRng, RngCore};

use super::data_remote;
use super::destination::{remote_destination_id, state_path_for, DestinationId, RemoteId};
use super::foreign_tests::plant_manifest;
use super::generic_tests::FakeStore;
use super::manifest_cache::{self, Folders, ManifestCache};
use super::tests::{key, put, setup, Setup};
use super::{BackupError, IgnoreOutcome};

fn destination() -> RemoteId {
    remote_destination_id("https://hub.example.com", "account-a").expect("valid remote destination")
}

fn cache_of(s: &Setup) -> PathBuf {
    s.root.join("cache")
}

async fn send(s: &Setup, store: &FakeStore, now: u64) -> Result<(), BackupError> {
    let cache = cache_of(s);
    let folders = Folders::cached(&s.data, Some(&cache));
    let db_path = s.data.join("anchor.db");
    data_remote::run(&s.db, folders, &db_path, &destination(), &key(), now, |_| Ok::<_, BackupError>(store.clone()))
        .await
        .map(|_| ())
}

async fn change(s: &Setup, name: &str) {
    crate::test_support::workspace(&s.db, name).await;
}

/// `n` versões enviadas por este aparelho.
async fn history(store: &FakeStore, n: u64) -> Setup {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    for i in 0..n {
        change(&s, &format!("v{i}")).await;
        send(&s, store, 1_000 + i).await.expect("backup");
    }
    assert_eq!(store.manifest_ids().len(), n as usize, "premise: one version per send");
    s
}

async fn versions(s: &Setup, store: &FakeStore) -> Vec<ObjectId> {
    let cache = cache_of(s);
    let folders = Folders::cached(&s.data, Some(&cache));
    let list = data_remote::list(&destination(), folders, &key(), |_| Ok::<_, BackupError>(store.clone())).await;
    list.expect("list").versions.iter().map(|v| v.id).collect()
}

#[tokio::test]
async fn a_send_asks_for_the_same_number_of_manifests_however_long_the_history() {
    let store = FakeStore::new();
    let s = history(&store, 5).await;

    change(&s, "six").await;
    store.reset_manifest_gets();
    send(&s, &store, 2_000).await.expect("sixth");
    let with_five = store.manifest_gets();
    for i in 0..5 {
        change(&s, &format!("more{i}")).await;
        send(&s, &store, 3_000 + i).await.expect("more");
    }
    change(&s, "last").await;
    store.reset_manifest_gets();
    send(&s, &store, 4_000).await.expect("twelfth");

    assert_eq!(store.manifest_gets(), with_five);
}

#[tokio::test]
async fn every_remote_operation_reads_the_old_manifests_from_disk() {
    let store = FakeStore::new();
    let s = history(&store, 6).await;
    let all = versions(&s, &store).await;
    assert_eq!(all.len(), 6, "premise: the six versions");
    let cache = cache_of(&s);
    let folders = Folders::cached(&s.data, Some(&cache));
    let db_path = s.data.join("anchor.db");
    let open = |_: &RemoteId| Ok::<_, BackupError>(store.clone());
    let mut asked = Vec::new();

    store.reset_manifest_gets();
    versions(&s, &store).await;
    asked.push(("list", store.manifest_gets()));
    store.reset_manifest_gets();
    plant_manifest(&store, &VaultKey::from_bytes([9u8; 32]), 1).await;
    store.reset_manifest_gets();
    let found = data_remote::foreign(&destination(), folders, &key(), open).await.expect("foreign");
    assert_eq!(found.len(), 1, "premise: something to ignore");
    asked.push(("foreign", store.manifest_gets()));
    store.reset_manifest_gets();
    assert_eq!(
        data_remote::ignore_foreign(&destination(), folders, &key(), &found, open).await,
        Ok(IgnoreOutcome { ignored: 1, blocking: 0 })
    );
    asked.push(("ignore_foreign", store.manifest_gets()));
    store.reset_manifest_gets();
    data_remote::restore(&destination(), folders, &db_path, &key(), all[3], open).await.expect("restore");
    asked.push(("restore", store.manifest_gets()));

    // o aceito por último vem sempre da loja, uma vez por passada, e o manifest plantado pode ser
    // relido: nunca um pedido por versão
    let over: Vec<_> = asked.iter().filter(|(_, gets)| *gets > 5).collect();
    assert!(over.is_empty(), "{asked:?}");
}

#[tokio::test]
async fn a_store_that_lost_everything_is_refused_with_a_warm_cache() {
    let store = FakeStore::new();
    let s = history(&store, 3).await;
    versions(&s, &store).await;
    store.wipe();
    change(&s, "after the loss").await;

    let sent = send(&s, &store, 5_000).await;

    assert_eq!(sent, Err(BackupError::StoreStateMismatch));
    assert_eq!(store.manifest_ids(), Vec::new(), "nothing was written");
}

#[tokio::test]
async fn a_listed_but_lost_accepted_manifest_is_refused() {
    let store = FakeStore::new();
    let s = history(&store, 3).await;
    let newest = versions(&s, &store).await[0];
    store.remove(newest);
    store.add_ghost(newest);
    change(&s, "after the loss").await;

    let sent = send(&s, &store, 5_000).await;

    assert_eq!(sent, Err(BackupError::StoreHasOtherBackups));
    assert_eq!(store.manifest_ids().len(), 2, "nothing was written");
}

#[tokio::test]
async fn an_old_version_the_store_no_longer_has_is_not_listed_from_disk() {
    let store = FakeStore::new();
    let s = history(&store, 3).await;
    let all = versions(&s, &store).await;
    store.remove(all[2]);

    assert_eq!(versions(&s, &store).await, all[..2].to_vec());
}

// O embrulho sozinho.

fn manifest(store: &FakeStore, body: &[u8]) -> ObjectId {
    let id = ObjectId::of(ObjectKind::Manifest, body);
    store.insert(id, body);
    id
}

fn wrapper(store: &FakeStore, folder: &std::path::Path, accepted: Option<ObjectId>) -> ManifestCache<FakeStore> {
    ManifestCache::new(store.clone(), Some(folder.to_path_buf()), accepted.map(|id| id.hash))
}

/// Uma pasta temporária sem banco (os testes do embrulho não precisam de um, e criá-lo pesa no
/// Windows).
struct Scratch {
    root: PathBuf,
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

async fn folder() -> (Scratch, PathBuf) {
    let root = std::env::temp_dir().join(format!("anchor_manifest_cache_{:08x}", OsRng.next_u32()));
    fs::create_dir_all(&root).expect("scratch folder");
    let folder = root.join("cache");
    (Scratch { root }, folder)
}

/// Quantos pedidos a loja recebe num `get` por uma instância nova que acabou de listar.
async fn gets_after_listing(store: &FakeStore, folder: &std::path::Path, id: ObjectId) -> usize {
    let cache = wrapper(store, folder, None);
    cache.list(ObjectKind::Manifest).await.expect("list");
    store.reset_manifest_gets();
    cache.get(&id).await.expect("get");
    store.manifest_gets()
}

#[tokio::test]
async fn a_listed_manifest_comes_from_disk_the_second_time_also_through_a_clone() {
    let store = FakeStore::new();
    let (_s, folder) = folder().await;
    let id = manifest(&store, b"one");
    assert_eq!(gets_after_listing(&store, &folder, id).await, 1, "premise: the first read asks the store");

    let cache = wrapper(&store, &folder, None);
    cache.list(ObjectKind::Manifest).await.expect("list");
    store.reset_manifest_gets();
    let read = cache.clone().get(&id).await;

    assert_eq!(read, Ok(Some(b"one".to_vec())));
    assert_eq!(store.manifest_gets(), 0);
}

#[tokio::test]
async fn disk_answers_only_for_what_the_last_listing_returned() {
    let store = FakeStore::new();
    let (_s, folder) = folder().await;
    let id = manifest(&store, b"one");
    gets_after_listing(&store, &folder, id).await;
    assert!(folder.join(id.to_string()).is_file(), "premise: it was kept");
    let cache = wrapper(&store, &folder, None);

    // a lista de blobs não mexe no que a de manifests trouxe
    cache.list(ObjectKind::Manifest).await.expect("list");
    cache.list(ObjectKind::Blob).await.expect("list");
    store.reset_manifest_gets();
    cache.get(&id).await.expect("get");
    assert_eq!(store.manifest_gets(), 0);
    let cache = wrapper(&store, &folder, None);

    // antes de qualquer lista
    store.reset_manifest_gets();
    cache.get(&id).await.expect("get");
    let before_listing = store.manifest_gets();
    // uma lista com erro esvazia o que a anterior trouxe
    cache.list(ObjectKind::Manifest).await.expect("list");
    store.set_list_error(Some(StoreError::Unavailable(io::ErrorKind::TimedOut)));
    assert!(cache.list(ObjectKind::Manifest).await.is_err(), "premise: the listing failed");
    store.set_list_error(None);
    store.reset_manifest_gets();
    cache.get(&id).await.expect("get");
    let after_error = store.manifest_gets();
    // o que saiu da lista não volta do disco
    cache.list(ObjectKind::Manifest).await.expect("list");
    store.remove(id);
    cache.list(ObjectKind::Manifest).await.expect("list");
    let gone = cache.get(&id).await;

    assert_eq!((before_listing, after_error), (1, 1));
    assert_eq!(gone, Ok(None));
}

#[tokio::test]
async fn the_accepted_manifest_never_comes_from_disk() {
    let store = FakeStore::new();
    let (_s, folder) = folder().await;
    let id = manifest(&store, b"one");
    gets_after_listing(&store, &folder, id).await;
    assert!(folder.join(id.to_string()).is_file(), "premise: it was kept");
    let cache = wrapper(&store, &folder, Some(id));
    cache.list(ObjectKind::Manifest).await.expect("list");
    store.reset_manifest_gets();

    cache.get(&id).await.expect("get");

    assert_eq!(store.manifest_gets(), 1);
}

#[tokio::test]
async fn what_was_just_sent_and_any_blob_are_read_from_the_store() {
    let store = FakeStore::new();
    let (_s, folder) = folder().await;
    let sent = ObjectId::of(ObjectKind::Manifest, b"sent");
    let blob = ObjectId::of(ObjectKind::Blob, b"blob");
    let cache = wrapper(&store, &folder, None);
    cache.put(&sent, b"sent").await.expect("put");
    cache.put(&blob, b"blob").await.expect("put");
    cache.list(ObjectKind::Manifest).await.expect("list");

    store.reset_manifest_gets();
    cache.get(&sent).await.expect("get");
    let manifest_asked = store.manifest_gets();
    cache.get(&blob).await.expect("get");
    store.remove(blob);

    assert_eq!(manifest_asked, 1, "a put does not fill the cache");
    assert_eq!(cache.get(&blob).await, Ok(None), "a blob is never kept");
}

#[tokio::test]
async fn a_damaged_cache_file_is_read_again_and_repaired() {
    let store = FakeStore::new();
    let (_s, folder) = folder().await;
    let id = manifest(&store, b"one");
    gets_after_listing(&store, &folder, id).await;
    let file = folder.join(id.to_string());
    assert!(file.is_file(), "premise: it was kept");
    fs::write(&file, b"garbage").expect("damage");

    assert_eq!(gets_after_listing(&store, &folder, id).await, 1);
    assert_eq!(fs::read(&file).expect("read"), b"one");
}

#[tokio::test]
async fn bytes_that_do_not_match_the_id_are_returned_and_not_kept() {
    let store = FakeStore::new();
    let (_s, folder) = folder().await;
    let id = manifest(&store, b"one");
    store.insert(id, b"forged");
    let cache = wrapper(&store, &folder, None);
    cache.list(ObjectKind::Manifest).await.expect("list");

    let read = cache.get(&id).await;

    assert_eq!(read, Ok(Some(b"forged".to_vec())));
    assert!(!folder.join(id.to_string()).exists());
}

#[tokio::test]
async fn a_folder_that_cannot_be_used_changes_nothing() {
    let store = FakeStore::new();
    let (s, _) = folder().await;
    let taken = s.root.join("a-file");
    fs::write(&taken, b"not a folder").expect("write");
    let id = manifest(&store, b"one");
    let cache = wrapper(&store, &taken, None);
    cache.list(ObjectKind::Manifest).await.expect("list");

    assert_eq!(cache.get(&id).await, Ok(Some(b"one".to_vec())));
    assert_eq!(cache.get(&id).await, Ok(Some(b"one".to_vec())));
}

#[tokio::test]
async fn nothing_is_kept_past_the_budget_counting_what_is_already_there() {
    let store = FakeStore::new();
    let (_s, folder) = folder().await;
    let first = manifest(&store, b"12345");
    let second = manifest(&store, b"67890");
    let open = || ManifestCache::with_budget(store.clone(), Some(folder.clone()), None, 7);
    let cache = open();
    cache.list(ObjectKind::Manifest).await.expect("list");
    cache.get(&first).await.expect("get");

    // uma instância nova conta o que a pasta já tem
    let cache = open();
    cache.list(ObjectKind::Manifest).await.expect("list");
    assert_eq!(cache.get(&second).await, Ok(Some(b"67890".to_vec())));

    assert!(folder.join(first.to_string()).is_file(), "premise: the first fits");
    assert!(!folder.join(second.to_string()).exists());

    // o teto exato ainda cabe
    let cache = ManifestCache::with_budget(store.clone(), Some(folder.clone()), None, 10);
    cache.list(ObjectKind::Manifest).await.expect("list");
    cache.get(&second).await.expect("get");
    assert!(folder.join(second.to_string()).is_file());
}

#[tokio::test]
async fn reading_the_accepted_manifest_again_does_not_spend_the_budget() {
    let store = FakeStore::new();
    let (_s, folder) = folder().await;
    let accepted = manifest(&store, b"12345");
    let other = manifest(&store, b"67890");
    let cache = ManifestCache::with_budget(store.clone(), Some(folder.clone()), Some(accepted.hash), 10);
    cache.list(ObjectKind::Manifest).await.expect("list");

    cache.get(&accepted).await.expect("get");
    cache.get(&accepted).await.expect("get");
    cache.get(&other).await.expect("get");

    assert!(folder.join(other.to_string()).is_file());
}

#[tokio::test]
async fn clearing_removes_the_kept_manifests_and_nothing_else_of_the_app_cache() {
    let store = FakeStore::new();
    let (_s, app_cache) = folder().await;
    let folder = manifest_cache::root(&app_cache).join("destination");
    let id = manifest(&store, b"one");
    gets_after_listing(&store, &folder, id).await;
    assert!(folder.join(id.to_string()).is_file(), "premise: it was kept");
    let other = app_cache.join("sources.zip");
    fs::write(&other, b"zip").expect("another cache of the app");

    manifest_cache::clear(&app_cache);

    assert!(!manifest_cache::root(&app_cache).exists());
    assert!(other.is_file());
}

#[tokio::test]
async fn each_destination_keeps_its_own_folder() {
    let store = FakeStore::new();
    let s = history(&store, 2).await;

    assert!(cache_of(&s).join(destination().as_str()).join("manifest").is_dir());
}

#[tokio::test]
async fn an_unreadable_device_state_turns_the_cache_off() {
    let store = FakeStore::new();
    let s = history(&store, 3).await;
    versions(&s, &store).await;
    let state = state_path_for(&s.data, &DestinationId::Remote(destination()));
    assert!(state.is_file(), "premise: the state exists");
    fs::write(&state, b"not a state").expect("damage");
    store.reset_manifest_gets();

    versions(&s, &store).await;

    assert!(store.manifest_gets() >= 3, "{}", store.manifest_gets());
}

/// Uma loja que sabe agrupar (como o `HubStore`): registra cada `get_manifests` e responde pelo
/// `FakeStore`.
#[derive(Clone)]
struct BatchStore {
    inner: FakeStore,
    batches: Arc<Mutex<Vec<Vec<ObjectId>>>>,
    short: bool,
}

impl BatchStore {
    fn new(inner: FakeStore) -> BatchStore {
        BatchStore { inner, batches: Arc::default(), short: false }
    }
}

impl BlobStore for BatchStore {
    async fn put(&self, id: &ObjectId, bytes: &[u8]) -> Result<(), StoreError> {
        self.inner.put(id, bytes).await
    }

    async fn get(&self, id: &ObjectId) -> Result<Option<Vec<u8>>, StoreError> {
        self.inner.get(id).await
    }

    fn manifest_batch_limit(&self) -> usize {
        32
    }

    async fn get_manifests(&self, ids: &[ObjectId]) -> Vec<Result<Option<Vec<u8>>, StoreError>>
    where
        Self: Sync,
    {
        self.batches.lock().unwrap().push(ids.to_vec());
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            out.push(self.inner.get(id).await);
        }
        if self.short && !out.is_empty() {
            out.pop();
        }
        out
    }

    async fn has(&self, id: &ObjectId) -> Result<bool, StoreError> {
        self.inner.has(id).await
    }

    async fn list(&self, kind: ObjectKind) -> Result<Vec<ObjectId>, StoreError> {
        self.inner.list(kind).await
    }

    async fn delete(&self, id: &ObjectId) -> Result<(), StoreError> {
        self.inner.delete(id).await
    }

    fn capabilities(&self) -> Capabilities {
        self.inner.capabilities()
    }
}

#[tokio::test]
async fn a_batch_read_serves_the_disk_hits_and_batches_only_the_rest() {
    let inner = FakeStore::new();
    let store = BatchStore::new(inner.clone());
    let (_s, folder) = folder().await;
    let a = manifest(&inner, b"a");
    let b = manifest(&inner, b"b");
    let missing = ObjectId::of(ObjectKind::Manifest, b"missing");
    let cache = ManifestCache::new(store.clone(), Some(folder.clone()), None);
    assert_eq!(cache.manifest_batch_limit(), 32);
    cache.list(ObjectKind::Manifest).await.expect("list");
    assert_eq!(cache.get(&a).await, Ok(Some(b"a".to_vec())));
    assert!(folder.join(a.to_string()).is_file(), "premise: a is on disk");

    store.batches.lock().unwrap().clear();
    let got = cache.get_manifests(&[a, b, missing]).await;

    assert_eq!(got, vec![Ok(Some(b"a".to_vec())), Ok(Some(b"b".to_vec())), Ok(None)]);
    assert_eq!(*store.batches.lock().unwrap(), vec![vec![b, missing]]);
    assert!(folder.join(b.to_string()).is_file(), "b was kept");
}

#[tokio::test]
async fn a_batch_read_asks_the_store_for_the_accepted_manifest() {
    let inner = FakeStore::new();
    let store = BatchStore::new(inner.clone());
    let (_s, folder) = folder().await;
    let a = manifest(&inner, b"a");
    let b = manifest(&inner, b"b");
    let warm = ManifestCache::new(store.clone(), Some(folder.clone()), None);
    warm.list(ObjectKind::Manifest).await.expect("list");
    warm.get_manifests(&[a, b]).await;

    let cache = ManifestCache::new(store.clone(), Some(folder.clone()), Some(a.hash));
    cache.list(ObjectKind::Manifest).await.expect("list");
    store.batches.lock().unwrap().clear();
    let got = cache.get_manifests(&[a, b]).await;

    assert_eq!(got, vec![Ok(Some(b"a".to_vec())), Ok(Some(b"b".to_vec()))]);
    assert_eq!(*store.batches.lock().unwrap(), vec![vec![a]]);
}

#[tokio::test]
async fn a_batch_read_does_not_keep_a_manifest_with_a_wrong_hash_or_a_blob() {
    let inner = FakeStore::new();
    let store = BatchStore::new(inner.clone());
    let (_s, folder) = folder().await;
    let wrong = manifest(&inner, b"a");
    inner.insert(wrong, b"forged");
    let blob = ObjectId::of(ObjectKind::Blob, b"blob");
    inner.insert(blob, b"blob");
    let cache = ManifestCache::new(store.clone(), Some(folder.clone()), None);
    cache.list(ObjectKind::Manifest).await.expect("list");

    let got = cache.get_manifests(&[wrong, blob]).await;

    assert_eq!(got, vec![Ok(Some(b"forged".to_vec())), Ok(Some(b"blob".to_vec()))]);
    assert!(!folder.join(wrong.to_string()).exists(), "a wrong hash is not kept");
    assert!(!folder.join(blob.to_string()).exists(), "a blob is not kept");
}

#[tokio::test]
async fn a_batch_read_with_a_short_store_answer_is_an_other_error() {
    let inner = FakeStore::new();
    let mut store = BatchStore::new(inner.clone());
    store.short = true;
    let (_s, folder) = folder().await;
    let a = manifest(&inner, b"a");
    let b = manifest(&inner, b"b");
    let cache = ManifestCache::new(store.clone(), Some(folder.clone()), None);
    cache.list(ObjectKind::Manifest).await.expect("list");

    let got = cache.get_manifests(&[a, b]).await;

    assert_eq!(
        got,
        vec![
            Err(StoreError::Unavailable(io::ErrorKind::Other)),
            Err(StoreError::Unavailable(io::ErrorKind::Other)),
        ]
    );
}
