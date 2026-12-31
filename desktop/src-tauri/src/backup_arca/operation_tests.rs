//! Acompanhamento e cancelamento (`operation.rs`, P44 bu3) sobre o `FakeStore`.

use std::fs;
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Mutex};
use std::time::Duration;

use arca_core::object::{ObjectId, ObjectKind};
use arca_core::store::{BlobStore, Capabilities, StoreError};

use super::data_remote;
use super::destination::{remote_destination_id, state_path_for, DestinationId, RemoteId};
use super::generic_tests::FakeStore;
use super::operation::{OperationKind, OperationOutcome, Operations, RemoteOperation, TrackedStore};
use super::swap;
use super::tests::{key, put, setup, Setup};
use super::BackupError;
use crate::error::AppError;

fn destination() -> RemoteId {
    remote_destination_id("https://hub.example.com", "account-a").expect("valid remote destination")
}

/// O que a loja faz na chamada escolhida (contada desde 1).
#[derive(Clone, Copy, PartialEq)]
enum Script {
    Nothing,
    /// Pede para cancelar durante a chamada `n`.
    CancelAt(usize),
    /// Pede para cancelar durante o `put` do manifest; o objeto é gravado e a resposta se perde.
    CancelAndLoseManifestAnswer,
    /// Pede para cancelar durante o `put` do manifest e impede gravar o estado depois.
    CancelAndBlockState,
    /// O primeiro `get` ou `list` nunca responde.
    Stall,
    /// O `put` de um arquivo (não do manifest) nunca responde.
    StallBlobPut,
    /// O `get` de um arquivo (não de manifest) nunca responde.
    StallBlobGet,
}

#[derive(Clone)]
struct Scripted {
    store: FakeStore,
    script: Script,
    operation: Arc<Mutex<Option<Arc<RemoteOperation>>>>,
    calls: Arc<AtomicUsize>,
    manifest_put_call: Arc<AtomicUsize>,
    state: Option<std::path::PathBuf>,
    /// Ligado quando um pedido ficou parado.
    stalled: Arc<AtomicBool>,
}

impl Scripted {
    fn new(store: &FakeStore, script: Script) -> Scripted {
        Scripted {
            store: store.clone(),
            script,
            operation: Arc::default(),
            calls: Arc::default(),
            manifest_put_call: Arc::default(),
            state: None,
            stalled: Arc::default(),
        }
    }

    async fn stall(&self) {
        self.stalled.store(true, Ordering::SeqCst);
        std::future::pending::<()>().await;
    }

    fn cancel(&self) {
        if let Some(operation) = self.operation.lock().expect("lock").as_ref() {
            operation.request_cancel();
        }
    }

    fn call(&self) -> usize {
        let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        if self.script == Script::CancelAt(call) {
            self.cancel();
        }
        call
    }
}

impl BlobStore for Scripted {
    async fn put(&self, id: &ObjectId, bytes: &[u8]) -> Result<(), StoreError> {
        let call = self.call();
        if id.kind == ObjectKind::Manifest {
            self.manifest_put_call.store(call, Ordering::SeqCst);
            match self.script {
                Script::CancelAndLoseManifestAnswer => {
                    self.cancel();
                    self.store.put(id, bytes).await?;
                    return Err(StoreError::Unavailable(std::io::ErrorKind::TimedOut));
                }
                Script::CancelAndBlockState => {
                    self.cancel();
                    let state = self.state.as_ref().expect("state path");
                    fs::remove_file(state).expect("premise: a state to replace");
                    fs::create_dir(state).expect("block the state");
                }
                _ => {}
            }
        } else if self.script == Script::StallBlobPut {
            self.stall().await;
        }
        self.store.put(id, bytes).await
    }

    async fn get(&self, id: &ObjectId) -> Result<Option<Vec<u8>>, StoreError> {
        self.call();
        let blob = id.kind != ObjectKind::Manifest;
        if self.script == Script::Stall || (blob && self.script == Script::StallBlobGet) {
            self.stall().await;
        }
        self.store.get(id).await
    }

    async fn has(&self, id: &ObjectId) -> Result<bool, StoreError> {
        self.call();
        self.store.has(id).await
    }

    async fn list(&self, kind: ObjectKind) -> Result<Vec<ObjectId>, StoreError> {
        self.call();
        if self.script == Script::Stall {
            self.stall().await;
        }
        self.store.list(kind).await
    }

    fn delete(&self, id: &ObjectId) -> impl Future<Output = Result<(), StoreError>> + Send {
        self.store.delete(id)
    }

    fn capabilities(&self) -> Capabilities {
        self.store.capabilities()
    }
}

fn code<T: std::fmt::Debug>(result: &Result<T, AppError>) -> String {
    let error = result.as_ref().expect_err("an error");
    serde_json::to_value(error).expect("serializable")["code"].as_str().expect("code").to_string()
}

/// Um envio como o comando o faz: operação nova, loja acompanhada, `finish`.
async fn send(s: &Setup, ops: &Operations, store: &Scripted, now: u64) -> Result<(), AppError> {
    let guard = ops.begin(OperationKind::Backup);
    let operation = guard.operation();
    *store.operation.lock().expect("lock") = Some(Arc::clone(&operation));
    let db_path = s.data.join("anchor.db");
    let result = data_remote::run(&s.db, &s.data, &db_path, &destination(), &key(), now, |_| {
        Ok::<_, BackupError>(TrackedStore::new(store.clone(), operation.clone()))
    })
    .await;
    guard.finish(result.map(|_| ()).map_err(AppError::from))
}

async fn restore(s: &Setup, ops: &Operations, store: &Scripted, id: ObjectId) -> Result<(), AppError> {
    let guard = ops.begin(OperationKind::Restore);
    let operation = guard.operation();
    *store.operation.lock().expect("lock") = Some(Arc::clone(&operation));
    let db_path = s.data.join("anchor.db");
    let commit = Arc::clone(&operation);
    let result = data_remote::restore_with_commit(
        &destination(),
        &s.data,
        &db_path,
        &key(),
        id,
        |_| Ok::<_, BackupError>(TrackedStore::new(store.clone(), operation.clone())),
        move || commit.commit(),
    )
    .await;
    guard.finish(result.map(|_| ()).map_err(AppError::from))
}

fn state_path(s: &Setup) -> std::path::PathBuf {
    state_path_for(&s.data, &DestinationId::Remote(destination()))
}

/// Um envio feito e, depois, três arquivos por enviar (o banco e dois anexos).
async fn one_version_and_changes() -> (Setup, FakeStore) {
    let s = setup("data").await;
    let store = FakeStore::new();
    let ops = Operations::default();
    send(&s, &ops, &Scripted::new(&store, Script::Nothing), 1_000).await.expect("first send");
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    put(&s.data, "asset_attachments/1/b.pdf", b"B");
    crate::test_support::workspace(&s.db, "Vale").await;
    (s, store)
}

/// Quantas chamadas o envio das mudanças faz, e em qual delas vai o manifest.
async fn calls_of_a_send() -> (usize, usize) {
    let (s, store) = one_version_and_changes().await;
    let scripted = Scripted::new(&store, Script::Nothing);
    send(&s, &Operations::default(), &scripted, 2_000).await.expect("uncancelled");
    (scripted.calls.load(Ordering::SeqCst), scripted.manifest_put_call.load(Ordering::SeqCst))
}

#[tokio::test]
async fn a_send_cancelled_during_any_call_before_the_manifest_saves_no_version() {
    let (calls, manifest_at) = calls_of_a_send().await;
    assert!(manifest_at > 4 && calls >= manifest_at, "premise: {calls} calls, manifest at {manifest_at}");

    for k in 1..manifest_at {
        let (s, store) = one_version_and_changes().await;
        let state = fs::read(state_path(&s)).expect("state");

        let sent = send(&s, &Operations::default(), &Scripted::new(&store, Script::CancelAt(k)), 2_000).await;

        assert_eq!(code(&sent), "BACKUP_CANCELLED", "call {k}");
        assert_eq!(store.manifest_ids().len(), 1, "no new version, call {k}");
        assert_eq!(fs::read(state_path(&s)).expect("state"), state, "state untouched, call {k}");
        send(&s, &Operations::default(), &Scripted::new(&store, Script::Nothing), 3_000)
            .await
            .unwrap_or_else(|_| panic!("the next send works, call {k}"));
        assert_eq!(store.manifest_ids().len(), 2, "call {k}");
    }
}

#[tokio::test]
async fn a_send_cancelled_from_the_manifest_put_on_finishes() {
    let (calls, manifest_at) = calls_of_a_send().await;

    for k in manifest_at..=calls {
        let (s, store) = one_version_and_changes().await;

        let sent = send(&s, &Operations::default(), &Scripted::new(&store, Script::CancelAt(k)), 2_000).await;

        assert!(sent.is_ok(), "call {k}: {sent:?}");
        assert_eq!(store.manifest_ids().len(), 2, "call {k}");
    }
}

#[tokio::test]
async fn a_lost_answer_to_the_manifest_is_reported_as_it_is() {
    let (s, store) = one_version_and_changes().await;
    let scripted = Scripted::new(&store, Script::CancelAndLoseManifestAnswer);

    let sent = send(&s, &Operations::default(), &scripted, 2_000).await;

    assert_eq!(store.manifest_ids().len(), 2, "premise: the version was saved");
    assert_ne!(code(&sent), "BACKUP_CANCELLED");
}

#[cfg(unix)]
#[tokio::test]
async fn a_state_that_cannot_be_saved_after_the_manifest_is_reported_as_it_is() {
    let (s, store) = one_version_and_changes().await;
    let mut scripted = Scripted::new(&store, Script::CancelAndBlockState);
    scripted.state = Some(state_path(&s));

    let sent = send(&s, &Operations::default(), &scripted, 2_000).await;

    assert_eq!(store.manifest_ids().len(), 2, "premise: the version was saved");
    assert_ne!(code(&sent), "BACKUP_CANCELLED");
}

#[tokio::test]
async fn a_restore_cancelled_during_any_call_leaves_nothing_prepared() {
    let (s, store) = one_version_and_changes().await;
    let version = store.manifest_ids()[0];
    let counted = Scripted::new(&store, Script::Nothing);
    restore(&s, &Operations::default(), &counted, version).await.expect("uncancelled");
    let calls = counted.calls.load(Ordering::SeqCst);
    assert!(calls >= 3, "premise: {calls} calls");

    for k in 1..=calls {
        let (s, store) = one_version_and_changes().await;
        let version = store.manifest_ids()[0];
        let database = fs::read(s.data.join("anchor.db")).expect("database");

        let done = restore(&s, &Operations::default(), &Scripted::new(&store, Script::CancelAt(k)), version).await;

        assert_eq!(code(&done), "BACKUP_CANCELLED", "call {k}");
        assert_eq!(fs::read(s.data.join("anchor.db")).expect("database"), database, "call {k}");
        assert_eq!(swap::pending_swap(&s.data), Ok(false), "no marker, call {k}");
        assert!(!s.data.join(swap::SWAP_DIR).exists(), "no leftover, call {k}");
    }
}

#[tokio::test]
async fn a_restore_cancelled_after_the_last_download_writes_no_marker() {
    let (s, store) = one_version_and_changes().await;
    let version = store.manifest_ids()[0];
    let db_path = s.data.join("anchor.db");
    let ops = Operations::default();
    let guard = ops.begin(OperationKind::Restore);
    let operation = guard.operation();
    let commit = Arc::clone(&operation);
    swap::DISCARDS.with(|count| count.set(0));

    let done = data_remote::restore_with_commit(
        &destination(),
        &s.data,
        &db_path,
        &key(),
        version,
        |_| Ok::<_, BackupError>(TrackedStore::new(store.clone(), operation.clone())),
        move || {
            commit.request_cancel();
            commit.commit()
        },
    )
    .await;
    let done = guard.finish(done.map(|_| ()).map_err(AppError::from));

    assert_eq!(code(&done), "BACKUP_CANCELLED");
    assert_eq!(swap::pending_swap(&s.data), Ok(false));
    assert!(!s.data.join(swap::SWAP_DIR).exists());
    assert_eq!(swap::DISCARDS.with(std::cell::Cell::get), 1, "the clear database is removed with retries");
}

/// Cancela assim que a loja parar num pedido.
async fn cancel_when_stalled(ops: &Operations, store: &Scripted) -> Option<OperationOutcome> {
    while !store.stalled.load(Ordering::SeqCst) {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let id = ops.progress()?.id;
    tokio::time::timeout(Duration::from_secs(2), ops.cancel(id)).await.expect("did not stop")
}

#[tokio::test]
async fn a_stalled_request_of_a_send_is_cancelled_at_once() {
    for script in [Script::Stall, Script::StallBlobPut] {
        let (s, store) = one_version_and_changes().await;
        let ops = Operations::default();
        let scripted = Scripted::new(&store, script);

        let both = async { tokio::join!(send(&s, &ops, &scripted, 2_000), cancel_when_stalled(&ops, &scripted)) };
        let (sent, outcome) = tokio::time::timeout(Duration::from_secs(20), both).await.expect("did not stop");

        assert_eq!(code(&sent), "BACKUP_CANCELLED");
        assert_eq!(outcome, Some(OperationOutcome::Cancelled));
    }
}

#[tokio::test]
async fn a_stalled_download_is_cancelled_at_once() {
    let (s, store) = one_version_and_changes().await;
    let version = store.manifest_ids()[0];
    let ops = Operations::default();
    let scripted = Scripted::new(&store, Script::StallBlobGet);

    let both = async { tokio::join!(restore(&s, &ops, &scripted, version), cancel_when_stalled(&ops, &scripted)) };
    let (done, outcome) = tokio::time::timeout(Duration::from_secs(20), both).await.expect("did not stop");

    assert_eq!(code(&done), "BACKUP_CANCELLED");
    assert_eq!(outcome, Some(OperationOutcome::Cancelled));
}

#[tokio::test]
async fn a_stalled_batch_is_cancelled_at_once() {
    let inner = FakeStore::new();
    let id = ObjectId::of(ObjectKind::Manifest, b"x");
    let scripted = Scripted::new(&inner, Script::Stall);
    let ops = Operations::default();
    let guard = ops.begin(OperationKind::Backup);
    let operation = guard.operation();
    *scripted.operation.lock().expect("lock") = Some(Arc::clone(&operation));
    let cancel_op = Arc::clone(&operation);
    let tracked = TrackedStore::new(scripted.clone(), operation);
    let cancel = async {
        while !scripted.stalled.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        cancel_op.request_cancel();
    };
    let ids = [id];
    let (got, ()) = tokio::time::timeout(Duration::from_secs(20), async {
        tokio::join!(tracked.get_manifests(&ids), cancel)
    })
    .await
    .expect("did not stop");

    assert_eq!(got, vec![Err(StoreError::Unavailable(std::io::ErrorKind::Interrupted))]);
    drop(guard);
}

/// Cancelar e gravar disputam o mesmo estado: só um pode ganhar.
#[test]
fn cancelling_and_committing_at_the_same_time_let_only_one_win() {
    for round in 0..2_000 {
        let ops = Operations::default();
        let guard = ops.begin(OperationKind::Backup);
        let operation = guard.operation();
        let start = Barrier::new(2);

        let committed = std::thread::scope(|scope| {
            let cancel = scope.spawn(|| {
                start.wait();
                operation.request_cancel();
            });
            start.wait();
            let committed = operation.commit().is_ok();
            cancel.join().expect("cancel");
            committed
        });

        assert_eq!(ops.progress().expect("running").cancelling, !committed, "round {round}");
    }
}

#[tokio::test]
async fn the_counter_counts_the_files_sent_and_not_the_manifest() {
    let (s, store) = one_version_and_changes().await;
    let ops = Operations::default();
    let guard = ops.begin(OperationKind::Backup);
    let operation = guard.operation();
    let db_path = s.data.join("anchor.db");

    data_remote::run(&s.db, &s.data, &db_path, &destination(), &key(), 2_000, |_| {
        Ok::<_, BackupError>(TrackedStore::new(store.clone(), operation.clone()))
    })
    .await
    .expect("send");

    let progress = ops.progress().expect("running until finished");
    assert_eq!((progress.kind, progress.transferred, progress.cancelling), (OperationKind::Backup, 3, false));
    drop(guard);
}

#[tokio::test]
async fn the_counter_counts_the_files_downloaded() {
    let (s, store) = one_version_and_changes().await;
    send(&s, &Operations::default(), &Scripted::new(&store, Script::Nothing), 2_000).await.expect("second");
    let ops = Operations::default();
    let guard = ops.begin(OperationKind::Restore);
    let operation = guard.operation();
    let db_path = s.data.join("anchor.db");
    let newest = {
        let list = data_remote::list(&destination(), &s.data, &key(), |_| Ok::<_, BackupError>(store.clone())).await;
        list.expect("list").versions[0].id
    };

    data_remote::restore_with_commit(
        &destination(),
        &s.data,
        &db_path,
        &key(),
        newest,
        |_| Ok::<_, BackupError>(TrackedStore::new(store.clone(), operation.clone())),
        || Ok(()),
    )
    .await
    .expect("restore");

    assert_eq!(ops.progress().expect("running").transferred, 3);
}

#[derive(Clone)]
struct BatchStore {
    inner: FakeStore,
    batches: Arc<Mutex<Vec<Vec<ObjectId>>>>,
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
async fn a_tracked_store_uses_the_batch_for_every_operation_kind() {
    let inner = FakeStore::new();
    let a = ObjectId::of(ObjectKind::Manifest, b"a");
    let b = ObjectId::of(ObjectKind::Manifest, b"b");
    inner.insert(a, b"a");
    inner.insert(b, b"b");
    let batch = BatchStore { inner, batches: Arc::default() };
    for kind in [OperationKind::Backup, OperationKind::Restore, OperationKind::PhraseCheck] {
        let ops = Operations::default();
        let guard = ops.begin(kind);
        let tracked = TrackedStore::new(batch.clone(), guard.operation());
        assert_eq!(tracked.manifest_batch_limit(), 32, "{kind:?}");
        let got = tracked.get_manifests(&[a, b]).await;
        assert_eq!(got, vec![Ok(Some(b"a".to_vec())), Ok(Some(b"b".to_vec()))], "{kind:?}");
        assert_eq!(*batch.batches.lock().unwrap(), vec![vec![a, b]], "{kind:?}");
        let expected_checked = usize::from(kind == OperationKind::PhraseCheck) * 2;
        assert_eq!(ops.progress().unwrap().checked, expected_checked, "{kind:?}");
        drop(guard);
        batch.batches.lock().unwrap().clear();
    }
}

#[tokio::test]
async fn a_phrase_check_tracked_store_counts_each_manifest_in_a_batch_once() {
    let inner = FakeStore::new();
    let a = ObjectId::of(ObjectKind::Manifest, b"a");
    let b = ObjectId::of(ObjectKind::Manifest, b"b");
    let missing = ObjectId::of(ObjectKind::Manifest, b"missing");
    inner.insert(a, b"a");
    inner.insert(b, b"b");
    let batch = BatchStore { inner, batches: Arc::default() };
    let ops = Operations::default();
    let guard = ops.begin(OperationKind::PhraseCheck);
    let tracked = TrackedStore::new(batch.clone(), guard.operation());

    let got = tracked.get_manifests(&[a, b, missing]).await;
    assert_eq!(got, vec![Ok(Some(b"a".to_vec())), Ok(Some(b"b".to_vec())), Ok(None)]);
    assert_eq!(*batch.batches.lock().unwrap(), vec![vec![a, b, missing]]);
    assert_eq!(ops.progress().unwrap().checked, 2, "the manifest that is not there is not checked");
    let _ = tracked.get_manifests(&[a, missing]).await;
    assert_eq!(ops.progress().unwrap().checked, 2, "the same manifest read again is not counted twice");
    drop(guard);
}

#[tokio::test]
async fn the_phrase_check_progress_counts_manifests_checked_and_serializes_its_kind() {
    let store = FakeStore::new();
    let manifest = ObjectId::of(ObjectKind::Manifest, b"manifest");
    store.put(&manifest, b"manifest").await.expect("put manifest");
    let blob = ObjectId::of(ObjectKind::Blob, b"blob");
    store.put(&blob, b"blob").await.expect("put blob");
    let ops = Operations::default();
    let guard = ops.begin(OperationKind::PhraseCheck);
    let operation = guard.operation();
    let tracked = TrackedStore::new(store.clone(), operation.clone());

    tracked.list(ObjectKind::Manifest).await.expect("list");
    assert_eq!(ops.progress().expect("running").checked, 0, "listing is not a backup checked");

    tracked.get(&manifest).await.expect("get manifest");
    assert_eq!(ops.progress().expect("running").checked, 1, "a manifest read is a backup checked");
    tracked.get(&manifest).await.expect("get the same manifest again");
    assert_eq!(
        ops.progress().expect("running").checked,
        1,
        "reading the same manifest again does not count a second backup"
    );

    tracked.get(&blob).await.expect("get blob");
    let progress = ops.progress().expect("running");
    assert_eq!(progress.checked, 1, "a blob read is not a backup checked");
    assert_eq!(progress.transferred, 1, "blobs still count as transferred");

    let missing = ObjectId::of(ObjectKind::Manifest, b"missing");
    assert_eq!(tracked.get(&missing).await, Ok(None));
    assert_eq!(ops.progress().expect("running").checked, 1, "a manifest that is not there is not checked");

    let json = serde_json::to_value(ops.progress().expect("running")).expect("serializable");
    assert_eq!(json["kind"], "phrase_check");
    assert_eq!(json["checked"], 1);

    drop(tracked);
    let _ = guard.finish(Ok::<(), AppError>(()));
    assert_eq!(ops.progress(), None, "the progress is gone after finishing");

    // outras operações não contam `checked` (o contrato do campo é da conferência da frase)
    let restore = ops.begin(OperationKind::Restore);
    let restore_operation = restore.operation();
    let tracked = TrackedStore::new(store.clone(), restore_operation);
    tracked.get(&manifest).await.expect("get manifest in a restore");
    let progress = ops.progress().expect("running restore");
    assert_eq!((progress.kind, progress.checked), (OperationKind::Restore, 0), "only the phrase check counts checked");
    drop(tracked);
    let _ = restore.finish(Ok::<(), AppError>(()));
}

#[tokio::test]
async fn the_service_check_progress_serializes_its_kind_with_zero_counters() {
    let store = FakeStore::new();
    let manifest = ObjectId::of(ObjectKind::Manifest, b"probe manifest");
    store.insert(manifest, b"probe manifest");
    let ops = Operations::default();
    let guard = ops.begin(OperationKind::ServiceCheck);
    let progress = ops.progress().expect("running");
    assert_eq!(
        (progress.kind, progress.transferred, progress.checked, progress.cancelling),
        (OperationKind::ServiceCheck, 0, 0, false)
    );
    let json = serde_json::to_value(&progress).expect("serializable");
    assert_eq!(json["kind"], "service_check");
    assert_eq!(json["transferred"], 0);
    assert_eq!(json["checked"], 0);

    let probe = TrackedStore::probe(store, guard.operation());
    let listed = probe.list(ObjectKind::Manifest).await.expect("list");
    assert_eq!(listed, vec![manifest], "premise: the probe lists the store");
    let progress = ops.progress().expect("still running");
    assert_eq!(
        (progress.transferred, progress.checked),
        (0, 0),
        "a service check probe counts neither transferred nor checked"
    );
    let _ = guard.finish(Ok::<(), AppError>(()));
    assert_eq!(ops.progress(), None, "the progress is gone after finishing");
}

#[tokio::test]
async fn a_probe_tracked_store_commits_when_the_list_answers_and_refuses_a_late_cancel() {
    let store = FakeStore::new();
    let ops = Operations::default();
    let guard = ops.begin(OperationKind::ServiceCheck);
    let probe = TrackedStore::probe(store, guard.operation());
    probe.list(ObjectKind::Manifest).await.expect("list");
    let id = ops.progress().expect("running").id;
    let finishing = async {
        tokio::task::yield_now().await;
        assert!(!ops.progress().expect("running").cancelling, "too late to cancel the answered probe");
        guard.finish(Ok::<(), AppError>(()))
    };
    let (outcome, _) = tokio::join!(ops.cancel(id), finishing);
    assert_eq!(outcome, Some(OperationOutcome::Completed), "the answered probe is past the point of no return");
}

#[tokio::test]
async fn a_probe_tracked_store_cancelled_before_the_list_answers_does_not_commit() {
    let ops = Operations::default();
    let guard = ops.begin(OperationKind::ServiceCheck);
    let operation = guard.operation();
    operation.request_cancel();
    let probe = TrackedStore::probe(FakeStore::new(), Arc::clone(&operation));
    let got = probe.list(ObjectKind::Manifest).await;
    assert!(
        matches!(got, Err(StoreError::Unavailable(kind)) if kind == std::io::ErrorKind::Interrupted),
        "a cancelled probe does not reach the list: {got:?}"
    );
    assert_eq!(operation.commit(), Err(BackupError::Cancelled), "a cancelled probe has no point of no return");
    let done = guard.finish::<()>(Err(AppError::from(BackupError::Store)));
    assert_eq!(code(&done), "BACKUP_CANCELLED");
    assert_eq!(ops.progress(), None);
}

/// Loja cujo `list` pede cancelamento antes de devolver as ids: o `commit()` do `probe` perde o
/// CAS para o cancelamento que chegou durante a resposta.
struct CancellingList {
    inner: FakeStore,
    operation: Arc<RemoteOperation>,
}

impl BlobStore for CancellingList {
    async fn put(&self, id: &ObjectId, bytes: &[u8]) -> Result<(), StoreError> {
        self.inner.put(id, bytes).await
    }

    async fn get(&self, id: &ObjectId) -> Result<Option<Vec<u8>>, StoreError> {
        self.inner.get(id).await
    }

    async fn has(&self, id: &ObjectId) -> Result<bool, StoreError> {
        self.inner.has(id).await
    }

    async fn list(&self, kind: ObjectKind) -> Result<Vec<ObjectId>, StoreError> {
        let ids = self.inner.list(kind).await?;
        self.operation.request_cancel();
        Ok(ids)
    }

    async fn delete(&self, id: &ObjectId) -> Result<(), StoreError> {
        self.inner.delete(id).await
    }

    fn capabilities(&self) -> Capabilities {
        self.inner.capabilities()
    }
}

#[tokio::test]
async fn a_probe_tracked_store_that_loses_the_commit_race_to_a_cancel_stops_before_committing() {
    let ops = Operations::default();
    let guard = ops.begin(OperationKind::ServiceCheck);
    let operation = guard.operation();
    let probe = TrackedStore::probe(
        CancellingList { inner: FakeStore::new(), operation: Arc::clone(&operation) },
        Arc::clone(&operation),
    );
    let got = probe.list(ObjectKind::Manifest).await;
    assert!(
        matches!(got, Err(StoreError::Unavailable(kind)) if kind == std::io::ErrorKind::Interrupted),
        "the cancel that won the race stops the probe after the list: {got:?}"
    );
    assert_eq!(operation.commit(), Err(BackupError::Cancelled), "a cancelled probe never reaches commit");
    let done = guard.finish::<()>(Err(AppError::from(BackupError::Store)));
    assert_eq!(code(&done), "BACKUP_CANCELLED");
    assert_eq!(ops.progress(), None);
}

#[tokio::test]
async fn the_progress_is_gone_when_the_operation_ends_in_any_way() {
    let ops = Operations::default();
    for result in [Ok(()), Err(AppError::from(BackupError::Store))] {
        let guard = ops.begin(OperationKind::Backup);
        assert!(ops.progress().is_some(), "premise: running");
        let _ = guard.finish(result);
        assert_eq!(ops.progress(), None);
    }
    let guard = ops.begin(OperationKind::Restore);
    assert!(ops.progress().is_some(), "premise: running");
    drop(guard);
    assert_eq!(ops.progress(), None);
}

#[tokio::test]
async fn a_cancel_for_an_old_operation_does_not_reach_the_next_one() {
    let ops = Operations::default();
    let first = ops.begin(OperationKind::Backup);
    let old = ops.progress().expect("first").id;
    drop(first);
    let second = ops.begin(OperationKind::Backup);
    let new = ops.progress().expect("second").id;
    assert_ne!(old, new);

    assert_eq!(ops.cancel(old).await, None);

    assert!(!ops.progress().expect("still running").cancelling);
    assert_eq!(second.operation().commit(), Ok(()));
}

#[tokio::test]
async fn the_cancel_answers_with_how_the_operation_ended() {
    let ops = Operations::default();

    let guard = ops.begin(OperationKind::Backup);
    let operation = guard.operation();
    let id = ops.progress().expect("running").id;
    operation.commit().expect("committing");
    let finishing = async {
        tokio::task::yield_now().await;
        assert!(!ops.progress().expect("running").cancelling, "too late to cancel");
        guard.finish(Ok(()))
    };
    let (outcome, _) = tokio::join!(ops.cancel(id), finishing);
    assert_eq!(outcome, Some(OperationOutcome::Completed));

    let guard = ops.begin(OperationKind::Backup);
    let id = ops.progress().expect("running").id;
    let finishing = async {
        tokio::task::yield_now().await;
        assert!(ops.progress().expect("running").cancelling);
        guard.finish::<()>(Err(AppError::from(BackupError::Store)))
    };
    let (outcome, _) = tokio::join!(ops.cancel(id), finishing);
    let expected = serde_json::to_value(AppError::from(BackupError::Store)).expect("json");
    assert_eq!(outcome, Some(OperationOutcome::Failed { error: expected }), "nothing was aborted");
}
