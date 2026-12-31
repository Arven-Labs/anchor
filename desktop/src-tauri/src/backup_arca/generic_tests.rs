//! Testes do `backup_arca` genérico em `BlobStore` e do estado por destino (ADR 0013, fatia i),
//! com um `BlobStore` falso em memória para o caminho remoto (sem rede).

use std::collections::HashMap;
use std::fs;
use std::future::ready;
use std::io;
use std::sync::{Arc, Mutex};

use arca_core::object::{ObjectId, ObjectKind};
use arca_core::state::DeviceState;
use arca_core::store::{BlobStore, Capabilities, StoreError};

use super::destination::{remote_destination_id, state_path_for, Destination};
use super::tests::{key, put, setup};
use super::{backup, list_backups, open_disk, prepare_swap, restore_to_inner, state_path_in, BackupError, BackupList};

#[derive(Clone, Default)]
pub(super) struct FakeStore {
    inner: Arc<Mutex<FakeInner>>,
}

#[derive(Default)]
struct FakeInner {
    objects: HashMap<ObjectId, Vec<u8>>,
    list_error: Option<StoreError>,
    get_error: Option<(Option<ObjectId>, StoreError)>,
    put_error: Option<StoreError>,
    /// Falha só o `get`/`has` de blobs (deixa manifest abrir; prova o erro do restore).
    blob_get_error: Option<StoreError>,
    list_calls: usize,
    /// `(n-ésima chamada de list(Manifest), erro)`; a contagem zera com `reset_list_calls`.
    list_fail_on: Option<(usize, StoreError)>,
    hidden: Vec<ObjectId>,
    /// Ids que o `list` devolve mas o `get` não acha (a loja listou e depois não tem o objeto).
    ghosts: Vec<ObjectId>,
    /// Pedidos de `get` de manifest desde o último `reset_manifest_gets`.
    manifest_gets: usize,
    /// Para `get(asked)`, devolve os bytes guardados em `served` (loja que troca o conteúdo).
    served_for: Option<(ObjectId, ObjectId)>,
    /// `get_manifests` devolve isto (para todos os ids se `None`, ou só para o id dado); o `get`
    /// individual segue funcionando.
    get_manifests_error: Option<(Option<ObjectId>, StoreError)>,
}

impl FakeStore {
    pub(super) fn manifest_gets(&self) -> usize {
        self.inner.lock().expect("lock fake").manifest_gets
    }

    pub(super) fn reset_manifest_gets(&self) {
        self.inner.lock().expect("lock fake").manifest_gets = 0;
    }

    /// Grava sem conferir o hash (uma loja que entrega bytes errados).
    pub(super) fn insert(&self, id: ObjectId, bytes: &[u8]) {
        self.inner.lock().expect("lock fake").objects.insert(id, bytes.to_vec());
    }

    /// A loja perde o objeto (diferente de `hide_from_list`, que o `get` ainda acha).
    pub(super) fn remove(&self, id: ObjectId) {
        self.inner.lock().expect("lock fake").objects.remove(&id);
    }

    pub(super) fn wipe(&self) {
        self.inner.lock().expect("lock fake").objects.clear();
    }

    /// O `list` passa a devolver `id`, que não existe na loja (o `get` dá `None`).
    pub(super) fn add_ghost(&self, id: ObjectId) {
        self.inner.lock().expect("lock fake").ghosts.push(id);
    }

    pub(super) fn new() -> FakeStore {
        FakeStore::default()
    }

    pub(super) fn manifest_ids(&self) -> Vec<ObjectId> {
        let inner = self.inner.lock().expect("lock fake");
        let mut ids: Vec<ObjectId> =
            inner.objects.keys().copied().filter(|id| id.kind == ObjectKind::Manifest).collect();
        ids.sort_by_key(|id| id.hash);
        ids
    }

    pub(super) fn set_list_error(&self, error: Option<StoreError>) {
        self.inner.lock().expect("lock fake").list_error = error;
    }

    /// Todo `put` passa a falhar com `error` (o snapshot não consegue gravar).
    pub(super) fn set_put_error(&self, error: Option<StoreError>) {
        self.inner.lock().expect("lock fake").put_error = error;
    }

    /// Só o `get`/`has` de blobs falha (o manifest ainda abre; exercita o erro do restore).
    pub(super) fn fail_blob_gets(&self, error: Option<StoreError>) {
        self.inner.lock().expect("lock fake").blob_get_error = error;
    }

    /// A n-ésima chamada de `list(Manifest)`, contada desde o último `reset_list_calls`, falha.
    pub(super) fn fail_list_on_call(&self, call: usize, error: StoreError) {
        self.inner.lock().expect("lock fake").list_fail_on = Some((call, error));
    }

    pub(super) fn reset_list_calls(&self) {
        let mut inner = self.inner.lock().expect("lock fake");
        inner.list_calls = 0;
        inner.list_fail_on = None;
    }

    pub(super) fn manifest_list_calls(&self) -> usize {
        self.inner.lock().expect("lock fake").list_calls
    }

    /// Todo `get` e `has` passa a falhar com `error` (a loja "caiu" depois de listar).
    pub(super) fn fail_every_get(&self, error: StoreError) {
        self.inner.lock().expect("lock fake").get_error = Some((None, error));
    }

    fn fail_get_for(&self, id: ObjectId, error: StoreError) {
        self.inner.lock().expect("lock fake").get_error = Some((Some(id), error));
    }

    fn clear_get_error(&self) {
        self.inner.lock().expect("lock fake").get_error = None;
    }

    /// `get_manifests` passa a falhar com `error` para todos os ids; o `get` individual continua
    /// lendo os objetos.
    pub(super) fn fail_batch_gets(&self, error: Option<StoreError>) {
        self.inner.lock().expect("lock fake").get_manifests_error =
            error.map(|error| (None, error));
    }

    /// `get_manifests` passa a falhar com `error` só para `id`; os outros ids saem por `get`.
    fn fail_batch_get_for(&self, id: ObjectId, error: StoreError) {
        self.inner.lock().expect("lock fake").get_manifests_error = Some((Some(id), error));
    }

    fn hide_from_list(&self, id: ObjectId) {
        self.inner.lock().expect("lock fake").hidden.push(id);
    }

    /// O `get(asked)` devolve os bytes guardados em `served` (ou `None` para desfazer).
    fn answer_with(&self, asked: ObjectId, served: Option<ObjectId>) {
        self.inner.lock().expect("lock fake").served_for = served.map(|served| (asked, served));
    }
}

impl BlobStore for FakeStore {
    fn put(&self, id: &ObjectId, bytes: &[u8]) -> impl std::future::Future<Output = Result<(), StoreError>> + Send {
        let mut inner = self.inner.lock().expect("lock fake");
        let result = if let Some(error) = &inner.put_error {
            Err(error.clone())
        } else if ObjectId::of(id.kind, bytes).hash != id.hash {
            Err(StoreError::IdMismatch)
        } else {
            inner.objects.insert(*id, bytes.to_vec());
            Ok(())
        };
        ready(result)
    }

    fn get(
        &self,
        id: &ObjectId,
    ) -> impl std::future::Future<Output = Result<Option<Vec<u8>>, StoreError>> + Send {
        let mut inner = self.inner.lock().expect("lock fake");
        if id.kind == ObjectKind::Manifest {
            inner.manifest_gets += 1;
        }
        let blob_error = if id.kind == ObjectKind::Blob { inner.blob_get_error.as_ref() } else { None };
        let served = match &inner.served_for {
            Some((asked, served)) if asked == id => inner.objects.get(served).cloned(),
            _ => inner.objects.get(id).cloned(),
        };
        let result = match blob_error {
            Some(error) => Err(error.clone()),
            None => match &inner.get_error {
                Some((Some(failing), error)) if failing == id => Err(error.clone()),
                Some((None, error)) => Err(error.clone()),
                _ => Ok(served),
            },
        };
        ready(result)
    }

    fn has(&self, id: &ObjectId) -> impl std::future::Future<Output = Result<bool, StoreError>> + Send {
        let inner = self.inner.lock().expect("lock fake");
        let blob_error = if id.kind == ObjectKind::Blob { inner.blob_get_error.as_ref() } else { None };
        let result = match blob_error {
            Some(error) => Err(error.clone()),
            None => match &inner.get_error {
                Some((Some(failing), error)) if failing == id => Err(error.clone()),
                Some((None, error)) => Err(error.clone()),
                _ => Ok(inner.objects.contains_key(id)),
            },
        };
        ready(result)
    }

    fn get_manifests(
        &self,
        ids: &[ObjectId],
    ) -> impl std::future::Future<Output = Vec<Result<Option<Vec<u8>>, StoreError>>> + Send
    where
        Self: Sync,
    {
        let error = self.inner.lock().expect("lock fake").get_manifests_error.clone();
        let ids = ids.to_vec();
        let store = self.clone();
        async move {
            let mut out = Vec::with_capacity(ids.len());
            for id in &ids {
                if let Some((only, error)) = &error {
                    if only.is_none_or(|one| one == *id) {
                        out.push(Err(error.clone()));
                        continue;
                    }
                }
                out.push(store.get(id).await);
            }
            out
        }
    }

    fn list(&self, kind: ObjectKind) -> impl std::future::Future<Output = Result<Vec<ObjectId>, StoreError>> + Send {
        let mut inner = self.inner.lock().expect("lock fake");
        if kind == ObjectKind::Manifest {
            inner.list_calls += 1;
            let call = inner.list_calls;
            if let Some((at, error)) = &inner.list_fail_on {
                if call == *at {
                    return ready(Err(error.clone()));
                }
            }
        }
        let result = match &inner.list_error {
            Some(error) => Err(error.clone()),
            None => Ok(inner
                .objects
                .keys()
                .filter(|id| id.kind == kind && !inner.hidden.contains(id))
                .chain(inner.ghosts.iter().filter(|id| id.kind == kind))
                .copied()
                .collect()),
        };
        ready(result)
    }

    fn delete(&self, id: &ObjectId) -> impl std::future::Future<Output = Result<(), StoreError>> + Send {
        self.inner.lock().expect("lock fake").objects.remove(id);
        ready(Ok(()))
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities::new(true)
    }
}

fn remote(account: &str) -> Destination {
    Destination::Remote {
        id: remote_destination_id("https://hub.example.com", account).expect("valid remote destination"),
    }
}

#[tokio::test]
async fn a_remote_backup_uses_its_own_state_file_and_leaves_the_local_one_alone() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let store = FakeStore::new();
    let dest = remote("account-a");
    let db_path = s.data.join("anchor.db");

    let made = backup(&s.db, &s.data, &db_path, &dest, || Ok::<_, BackupError>(store.clone()), &key(), 1_000, false).await;

    assert!(made.is_ok(), "{made:?}");
    let state = state_path_for(&s.data, &dest.id());
    assert!(state.is_file(), "the remote state file lives under the destination id");
    assert!(!state_path_in(&s.data).exists(), "the local state.json is not touched");
    let listed = list_backups(&dest, || Ok::<_, BackupError>(store.clone()), &key(), &s.data).await;
    assert!(listed.is_ok(), "{listed:?}");
    assert_eq!(listed.unwrap().versions.len(), 1);
}

#[tokio::test]
async fn a_failing_remote_list_or_ancestor_read_is_an_error_not_an_empty_or_truncated_list() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let store = FakeStore::new();
    let dest = remote("account-a");
    let db_path = s.data.join("anchor.db");
    let first = backup(&s.db, &s.data, &db_path, &dest, || Ok::<_, BackupError>(store.clone()), &key(), 1_000, false).await;
    assert!(first.is_ok(), "{first:?}");
    let first_manifest = store.manifest_ids();
    assert_eq!(first_manifest.len(), 1, "premise: one manifest after the first backup");
    let first_manifest = first_manifest[0];

    put(&s.data, "asset_attachments/1/b.pdf", b"B");
    let second = backup(&s.db, &s.data, &db_path, &dest, || Ok::<_, BackupError>(store.clone()), &key(), 2_000, false).await;
    assert!(second.is_ok(), "{second:?}");
    assert_eq!(store.manifest_ids().len(), 2, "premise: two manifests after the second backup");

    let mut wrong = Vec::new();
    for (name, error, expected) in [
        (
            "list unavailable",
            StoreError::Unavailable(io::ErrorKind::TimedOut),
            BackupError::StoreServiceUnavailable,
        ),
        ("list quota", StoreError::QuotaExceeded, BackupError::StoreQuotaExceeded),
    ] {
        store.set_list_error(Some(error));
        let got = list_backups(&dest, || Ok::<_, BackupError>(store.clone()), &key(), &s.data).await;
        store.set_list_error(None);
        if got != Err(expected.clone()) {
            wrong.push(format!("{name}: expected Err({expected:?}), got {got:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");

    // `heads()` continua vendo só a ponta (o ancestral some da listagem); a leitura do ancestral
    // em `read_versions` falha. Antes, o `let Ok(...) else continue` transformava isso em lista
    // truncada e restore sem ancestralidade.
    store.hide_from_list(first_manifest);
    let state = state_path_for(&s.data, &dest.id());
    let mut ancestor_wrong = Vec::new();
    for (name, error, expected) in [
        (
            "get unavailable",
            StoreError::Unavailable(io::ErrorKind::TimedOut),
            BackupError::StoreServiceUnavailable,
        ),
        ("get quota", StoreError::QuotaExceeded, BackupError::StoreQuotaExceeded),
    ] {
        store.fail_get_for(first_manifest, error);
        let listed = list_backups(&dest, || Ok::<_, BackupError>(store.clone()), &key(), &s.data).await;
        if listed != Err(expected.clone()) {
            ancestor_wrong.push(format!("{name}: list expected Err({expected:?}), gave {listed:?}"));
        }
        let target = s.root.join(format!("restored-{name}"));
        let restored =
            restore_to_inner(&dest, || Ok::<_, BackupError>(store.clone()), &key(), &target, None, Some(&state)).await;
        if restored != Err(expected) {
            ancestor_wrong.push(format!("{name}: restore gave {restored:?}"));
        }
        if target.exists() {
            ancestor_wrong.push(format!("{name}: the target folder was created"));
        }
    }
    assert!(ancestor_wrong.is_empty(), "{ancestor_wrong:#?}");

    // Controle: um ancestral CORROMPIDO (hash não bate / não abre) é pulado como antes; só a
    // ponta visível fica na lista. Assim o ramo `Corrupt => continue` não vira "erro propaga".
    store.clear_get_error();
    store.fail_get_for(first_manifest, StoreError::Corrupt);
    let listed = list_backups(&dest, || Ok::<_, BackupError>(store.clone()), &key(), &s.data).await;
    assert!(listed.is_ok(), "a corrupt ancestor must not fail the list: {listed:?}");
    assert_eq!(listed.unwrap().versions.len(), 1, "only the visible tip is listed");

    // Bytes válidos de OUTRO manifest sob o id do ancestral: o hash não bate, tem de ser pulado
    // (sem a conferência manual de `read_versions`, o id antigo viraria uma 2ª versão com o
    // conteúdo da ponta).
    let second_manifest = store
        .manifest_ids()
        .into_iter()
        .find(|id| *id != first_manifest)
        .expect("the second manifest");
    store.clear_get_error();
    store.answer_with(first_manifest, Some(second_manifest));
    assert_eq!(store.get(&first_manifest).await, Ok(Some(store.get(&second_manifest).await.unwrap().unwrap())));
    let listed = list_backups(&dest, || Ok::<_, BackupError>(store.clone()), &key(), &s.data).await;
    assert!(listed.is_ok(), "wrong bytes under an ancestor id must not fail the list: {listed:?}");
    assert_eq!(listed.unwrap().versions.len(), 1, "the wrong-hash ancestor is skipped");
}

#[tokio::test]
async fn listing_falls_back_to_single_get_when_the_batch_reports_out_of_memory() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let store = FakeStore::new();
    let dest = remote("account-oom");
    let db_path = s.data.join("anchor.db");
    let first = backup(&s.db, &s.data, &db_path, &dest, || Ok::<_, BackupError>(store.clone()), &key(), 1_000, false).await;
    assert!(first.is_ok(), "{first:?}");
    put(&s.data, "asset_attachments/1/b.pdf", b"B");
    let second = backup(&s.db, &s.data, &db_path, &dest, || Ok::<_, BackupError>(store.clone()), &key(), 2_000, false).await;
    assert!(second.is_ok(), "{second:?}");
    let expected = store.manifest_ids();
    assert_eq!(expected.len(), 2, "premise: a tip and an ancestor");
    store.fail_batch_gets(Some(StoreError::Unavailable(io::ErrorKind::OutOfMemory)));

    let listed = list_backups(&dest, || Ok::<_, BackupError>(store.clone()), &key(), &s.data).await;

    let listed = listed.expect("the list falls back to single get");
    assert_eq!(listed.unreadable, 0);
    let mut got: Vec<_> = listed.versions.iter().map(|version| version.id).collect();
    got.sort_by_key(|id| id.hash);
    assert_eq!(got, expected);
}

#[tokio::test]
async fn listing_does_not_fall_back_on_another_batch_error() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let store = FakeStore::new();
    let dest = remote("account-oom-other");
    let db_path = s.data.join("anchor.db");
    let first = backup(&s.db, &s.data, &db_path, &dest, || Ok::<_, BackupError>(store.clone()), &key(), 1_000, false).await;
    assert!(first.is_ok(), "{first:?}");
    let first_manifest = store.manifest_ids()[0];
    put(&s.data, "asset_attachments/1/b.pdf", b"B");
    let second = backup(&s.db, &s.data, &db_path, &dest, || Ok::<_, BackupError>(store.clone()), &key(), 2_000, false).await;
    assert!(second.is_ok(), "{second:?}");
    store.hide_from_list(first_manifest);
    store.fail_batch_get_for(
        first_manifest,
        StoreError::Unavailable(io::ErrorKind::TimedOut),
    );

    let listed = list_backups(&dest, || Ok::<_, BackupError>(store.clone()), &key(), &s.data).await;

    assert_eq!(listed, Err(BackupError::StoreServiceUnavailable));
}

#[tokio::test]
async fn listing_does_not_swallow_an_error_of_the_fallback_get() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let store = FakeStore::new();
    let dest = remote("account-oom-get");
    let db_path = s.data.join("anchor.db");
    let first = backup(&s.db, &s.data, &db_path, &dest, || Ok::<_, BackupError>(store.clone()), &key(), 1_000, false).await;
    assert!(first.is_ok(), "{first:?}");
    let first_manifest = store.manifest_ids()[0];
    put(&s.data, "asset_attachments/1/b.pdf", b"B");
    let second = backup(&s.db, &s.data, &db_path, &dest, || Ok::<_, BackupError>(store.clone()), &key(), 2_000, false).await;
    assert!(second.is_ok(), "{second:?}");
    // Fora da listagem, o ancestral só é lido por `read_versions`, não pelo `heads()`.
    store.hide_from_list(first_manifest);
    store.fail_batch_get_for(
        first_manifest,
        StoreError::Unavailable(io::ErrorKind::OutOfMemory),
    );
    store.fail_get_for(
        first_manifest,
        StoreError::Unavailable(io::ErrorKind::TimedOut),
    );

    let listed = list_backups(&dest, || Ok::<_, BackupError>(store.clone()), &key(), &s.data).await;

    assert_eq!(listed, Err(BackupError::StoreServiceUnavailable));
}

#[tokio::test]
async fn an_empty_remote_store_lists_nothing_and_has_no_backup_to_restore() {
    let s = setup("data").await;
    let store = FakeStore::new();
    let dest = remote("account-empty");

    let listed = list_backups(&dest, || Ok::<_, BackupError>(store.clone()), &key(), &s.data).await;
    assert_eq!(listed, Ok(BackupList { versions: Vec::new(), unreadable: 0 }));
    let target = s.root.join("restored-empty-remote");
    let restored = restore_to_inner(&dest, || Ok::<_, BackupError>(store.clone()), &key(), &target, None, None).await;
    assert_eq!(restored, Err(BackupError::NoBackup));
    assert!(!target.exists(), "an empty remote store creates nothing");
}

#[tokio::test]
async fn states_of_two_destinations_do_not_satisfy_each_other() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let store = FakeStore::new();
    let dest_a = remote("account-a");
    let dest_b = remote("account-b");
    let db_path = s.data.join("anchor.db");

    let first = backup(&s.db, &s.data, &db_path, &dest_a, || Ok::<_, BackupError>(store.clone()), &key(), 1_000, false).await;
    assert!(first.is_ok(), "{first:?}");
    let state_a = state_path_for(&s.data, &dest_a.id());
    let state_b = state_path_for(&s.data, &dest_b.id());
    assert!(state_a.is_file(), "premise: destination A has its state");
    assert!(!state_b.exists(), "premise: destination B has no state yet");

    let refused = backup(&s.db, &s.data, &db_path, &dest_b, || Ok::<_, BackupError>(store.clone()), &key(), 2_000, false).await;
    assert_eq!(refused, Err(BackupError::StoreHasOtherBackups), "B must not accept A's last_accepted");

    put(&s.data, "asset_attachments/1/b.pdf", b"B");
    let adopted = backup(&s.db, &s.data, &db_path, &dest_b, || Ok::<_, BackupError>(store.clone()), &key(), 3_000, true).await;
    assert!(adopted.is_ok(), "{adopted:?}");
    assert!(state_b.is_file(), "destination B has its own state file now");
    let saved_a = DeviceState::load(&state_a).expect("load A").expect("A state saved");
    let saved_b = DeviceState::load(&state_b).expect("load B").expect("B state saved");
    assert_ne!(saved_a, saved_b, "each destination keeps its own last_accepted");
    assert!(!state_path_in(&s.data).exists(), "neither remote destination touches the local state.json");
    assert_ne!(state_a, state_b);
}

#[tokio::test]
async fn a_local_destination_keeps_the_generic_store_error_for_snapshot_and_restore() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let store = FakeStore::new();
    let store_dir = s.root.join("local-store");
    fs::create_dir_all(store_dir.join("manifest")).expect("create manifest dir for the local probe");
    let dest = Destination::Local { store_dir };
    let db_path = s.data.join("anchor.db");

    store.set_put_error(Some(StoreError::Unavailable(io::ErrorKind::TimedOut)));
    let failed =
        backup(&s.db, &s.data, &db_path, &dest, || Ok::<_, BackupError>(store.clone()), &key(), 1_000, false).await;
    assert_eq!(failed, Err(BackupError::Store), "local snapshot keeps the generic store error");
    store.set_put_error(None);

    let made = backup(&s.db, &s.data, &db_path, &dest, || Ok::<_, BackupError>(store.clone()), &key(), 2_000, false).await;
    assert!(made.is_ok(), "premise: {made:?}");
    store.fail_blob_gets(Some(StoreError::Unavailable(io::ErrorKind::TimedOut)));
    let target = s.root.join("restored-local");
    let restored = restore_to_inner(&dest, || Ok::<_, BackupError>(store.clone()), &key(), &target, None, None).await;
    assert_eq!(restored, Err(BackupError::Store), "local restore keeps the generic store error");
}

#[tokio::test]
async fn a_local_prepare_does_not_use_the_remote_state_of_the_same_store() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let dest = remote("account-a");
    let db_path = s.data.join("anchor.db");
    let first = backup(&s.db, &s.data, &db_path, &dest, open_disk(&s.store), &key(), 1_000, false).await;
    assert!(first.is_ok(), "{first:?}");
    put(&s.data, "asset_attachments/1/b.pdf", b"B");
    let second = backup(&s.db, &s.data, &db_path, &dest, open_disk(&s.store), &key(), 2_000, false).await;
    assert!(second.is_ok(), "{second:?}");
    let remote_state = state_path_for(&s.data, &dest.id());
    assert!(remote_state.is_file(), "premise: the remote destination accepted the newest backup");
    assert!(!state_path_in(&s.data).exists(), "premise: this installation has no local state");

    // A loja volta no tempo (some o manifest mais novo). Um restore local sem estado aceita a
    // ponta que restou; se ele lesse o estado remoto (que aponta para a versão sumida), recusaria
    // com NotTheAcceptedBackup. O caminho do estado é o do destino local, não o remoto.
    let listed = list_backups(&dest, open_disk(&s.store), &key(), &s.data).await.expect("list versions");
    let newest = listed.versions[0].id;
    fs::remove_file(s.store.join("manifest").join(hex::encode(newest.hash))).expect("remove newest manifest");

    let local = Destination::Local { store_dir: s.store.clone() };
    let prepared = prepare_swap(&local, &s.data, &db_path, open_disk(&s.store), &key(), None).await;

    assert!(prepared.is_ok(), "local restore must not consult the remote state: {prepared:?}");
}
