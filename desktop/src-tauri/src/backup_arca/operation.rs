//! Acompanhamento e cancelamento do envio, da restauração, da conferência da frase e da sonda de
//! `status`/`begin`/`confirm` remotos (P44 bu3, progresso/Cancelar da conferência da frase e
//! progresso/Cancelar da sonda).
//!
//! Cancelar não derruba a tarefa: a loja passa a responder erro, o motor aborta como numa queda de
//! rede e a limpeza é a mesma. Todos passam a operação para `COMMITTING` no ponto sem volta — o
//! `put` do manifest (envio), o marcador de troca (restauração), o `commit` que antecede a gravação
//! da chave no keyring (conferência da frase) e o `list` da sonda que responde (`ServiceCheck`: a
//! decisão local que vem depois não é interrompida) —; `COMMITTING` disputa o mesmo estado atômico
//! com o cancelamento, e depois disso não se cancela.
//!
//! A parada é imediata só na espera da loja: cópia do banco, hash, prompt do keyring, o `put` do
//! manifest e a fase em memória da conferência (`heads()` sobre o `Remembered`) terminam antes.

use std::collections::HashSet;
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use arca_core::object::{ObjectId, ObjectKind};
use arca_core::store::{BlobStore, Capabilities, StoreError};
use serde::Serialize;
use tokio::sync::watch;

use super::BackupError;
use crate::error::AppError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum OperationKind {
    Backup,
    Restore,
    PhraseCheck,
    /// Sonda da loja remota em `status`/`begin`/`confirm` da chave (só o `list` é acompanhado).
    ServiceCheck,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct OperationProgress {
    pub id: u64,
    pub kind: OperationKind,
    /// Arquivos enviados ou baixados nesta operação (sem total). O manifest não conta.
    pub transferred: usize,
    /// Backups verificados na conferência da frase (`PhraseCheck`), sem total: manifests distintos
    /// lidos; releituras do mesmo manifest não somam. Zero nas demais operações.
    pub checked: usize,
    pub cancelling: bool,
}

/// Como terminou a operação que alguém pediu para cancelar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub(crate) enum OperationOutcome {
    Completed,
    Cancelled,
    Failed { error: serde_json::Value },
}

const RUNNING: u8 = 0;
const CANCELLED: u8 = 1;
const COMMITTING: u8 = 2;

pub(crate) struct RemoteOperation {
    id: u64,
    kind: OperationKind,
    transferred: AtomicUsize,
    checked: AtomicUsize,
    checked_manifests: Mutex<HashSet<ObjectId>>,
    state: AtomicU8,
    /// A operação foi de fato interrompida pelo cancelamento: só então o erro é `Cancelled`.
    aborted: AtomicBool,
    cancel: watch::Sender<bool>,
    done: watch::Sender<Option<OperationOutcome>>,
}

impl RemoteOperation {
    fn new(id: u64, kind: OperationKind) -> Self {
        RemoteOperation {
            id,
            kind,
            transferred: AtomicUsize::new(0),
            checked: AtomicUsize::new(0),
            checked_manifests: Mutex::new(HashSet::new()),
            state: AtomicU8::new(RUNNING),
            aborted: AtomicBool::new(false),
            cancel: watch::Sender::new(false),
            done: watch::Sender::new(None),
        }
    }

    /// Só vale enquanto a operação não passou do ponto sem volta.
    pub(crate) fn request_cancel(&self) {
        if self.state.compare_exchange(RUNNING, CANCELLED, Ordering::SeqCst, Ordering::SeqCst).is_ok() {
            self.cancel.send_replace(true);
        }
    }

    /// Passa do ponto sem volta; `Cancelled` se o cancelamento chegou antes.
    pub(crate) fn commit(&self) -> Result<(), BackupError> {
        match self.state.compare_exchange(RUNNING, COMMITTING, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) | Err(COMMITTING) => Ok(()),
            Err(_) => {
                self.aborted.store(true, Ordering::SeqCst);
                Err(BackupError::Cancelled)
            }
        }
    }

    fn is_cancelled(&self) -> bool {
        self.state.load(Ordering::SeqCst) == CANCELLED
    }

    fn interrupt(&self) -> StoreError {
        self.aborted.store(true, Ordering::SeqCst);
        StoreError::Unavailable(std::io::ErrorKind::Interrupted)
    }

    async fn cancelled(&self) {
        let mut cancel = self.cancel.subscribe();
        // o `Sender` vive em `self`: o erro (canal fechado) não acontece
        let _ = cancel.wait_for(|cancelled| *cancelled).await;
    }

    /// Roda um pedido à loja, largando-o se o cancelamento chegar.
    async fn interruptible<T>(
        &self,
        request: impl Future<Output = Result<T, StoreError>> + Send,
    ) -> Result<T, StoreError> {
        if self.is_cancelled() {
            return Err(self.interrupt());
        }
        tokio::select! {
            biased;
            () = self.cancelled() => Err(self.interrupt()),
            result = request => result,
        }
    }

    fn publish(&self, outcome: OperationOutcome) {
        self.done.send_if_modified(|done| {
            let first = done.is_none();
            if first {
                *done = Some(outcome);
            }
            first
        });
    }
}

/// A operação remota em curso. O portão da conta (`RemoteAccount::try_begin`) garante que há uma
/// só; quem começa a operação já o tem.
#[derive(Default)]
pub(crate) struct Operations {
    current: Mutex<Option<Arc<RemoteOperation>>>,
    last_id: AtomicU64,
}

/// Encerra a operação ao ser largado.
pub(crate) struct OperationGuard<'a> {
    operations: &'a Operations,
    operation: Arc<RemoteOperation>,
}

impl OperationGuard<'_> {
    pub(crate) fn operation(&self) -> Arc<RemoteOperation> {
        Arc::clone(&self.operation)
    }

    /// Fecha a operação com o resultado do comando. O erro só vira `Cancelled` se o cancelamento
    /// de fato a interrompeu: uma versão gravada com o estado não salvo sai como é.
    pub(crate) fn finish<T>(self, result: Result<T, AppError>) -> Result<T, AppError> {
        let aborted = self.operation.aborted.load(Ordering::SeqCst);
        let (result, outcome) = match result {
            Ok(value) => (Ok(value), OperationOutcome::Completed),
            Err(_) if aborted => (Err(AppError::from(BackupError::Cancelled)), OperationOutcome::Cancelled),
            Err(error) => {
                let shown = serde_json::to_value(&error).unwrap_or_default();
                (Err(error), OperationOutcome::Failed { error: shown })
            }
        };
        self.operations.clear(self.operation.id);
        self.operation.publish(outcome);
        result
    }
}

impl Drop for OperationGuard<'_> {
    fn drop(&mut self) {
        self.operations.clear(self.operation.id);
        // o futuro do comando foi abandonado: quem espera o cancelamento não fica preso
        let error = serde_json::to_value(AppError::from(BackupError::Store)).unwrap_or_default();
        self.operation.publish(OperationOutcome::Failed { error });
    }
}

impl Operations {
    pub(crate) fn begin(&self, kind: OperationKind) -> OperationGuard<'_> {
        let id = self.last_id.fetch_add(1, Ordering::SeqCst) + 1;
        let operation = Arc::new(RemoteOperation::new(id, kind));
        *self.current() = Some(Arc::clone(&operation));
        OperationGuard { operations: self, operation }
    }

    fn current(&self) -> std::sync::MutexGuard<'_, Option<Arc<RemoteOperation>>> {
        self.current.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn clear(&self, id: u64) {
        let mut current = self.current();
        if current.as_ref().is_some_and(|operation| operation.id == id) {
            *current = None;
        }
    }

    pub(crate) fn progress(&self) -> Option<OperationProgress> {
        self.current().as_ref().map(|operation| OperationProgress {
            id: operation.id,
            kind: operation.kind,
            transferred: operation.transferred.load(Ordering::SeqCst),
            checked: operation.checked.load(Ordering::SeqCst),
            cancelling: operation.is_cancelled(),
        })
    }

    /// Pede para a operação `id` parar e espera ela terminar. `None` se ela não é a atual (já
    /// acabou): um clique atrasado não alcança a seguinte.
    pub(crate) async fn cancel(&self, id: u64) -> Option<OperationOutcome> {
        let operation = self.current().as_ref().filter(|operation| operation.id == id).cloned()?;
        let mut done = operation.done.subscribe();
        operation.request_cancel();
        let outcome = done.wait_for(Option::is_some).await.ok().and_then(|outcome| outcome.clone());
        outcome
    }
}

/// A loja de uma operação acompanhada: conta os arquivos transferidos, para quando pedem e, na
/// sonda (`probe`), marca o ponto sem volta quando o `list` responde.
#[derive(Clone)]
pub(crate) struct TrackedStore<S> {
    inner: S,
    operation: Arc<RemoteOperation>,
    commit_when_listed: bool,
}

impl<S> TrackedStore<S> {
    pub(crate) fn new(inner: S, operation: Arc<RemoteOperation>) -> Self {
        TrackedStore { inner, operation, commit_when_listed: false }
    }

    /// Sonda de `status`/`begin`/`confirm` (`ServiceCheck`): o `list` é a única operação
    /// acompanhada; quando ele responde, o ponto sem volta passou (`commit()`).
    pub(crate) fn probe(inner: S, operation: Arc<RemoteOperation>) -> Self {
        TrackedStore { inner, operation, commit_when_listed: true }
    }

    /// Conta um manifest lido na conferência da frase, uma vez por id (uma versão de backup por
    /// manifest); nas demais operações não conta.
    fn count_manifest(&self, id: ObjectId) {
        if self.operation.kind != OperationKind::PhraseCheck {
            return;
        }
        let mut seen =
            self.operation.checked_manifests.lock().unwrap_or_else(PoisonError::into_inner);
        if seen.insert(id) {
            self.operation.checked.fetch_add(1, Ordering::SeqCst);
        }
    }
}

impl<S: BlobStore + Sync> BlobStore for TrackedStore<S> {
    async fn put(&self, id: &ObjectId, bytes: &[u8]) -> Result<(), StoreError> {
        if id.kind == ObjectKind::Manifest {
            // nunca é largado no meio: a versão poderia ficar gravada e o app dizer "cancelado"
            self.operation.commit().map_err(|_| self.operation.interrupt())?;
            return self.inner.put(id, bytes).await;
        }
        self.operation.interruptible(self.inner.put(id, bytes)).await?;
        if id.kind == ObjectKind::Blob {
            self.operation.transferred.fetch_add(1, Ordering::SeqCst);
        }
        Ok(())
    }

    async fn get(&self, id: &ObjectId) -> Result<Option<Vec<u8>>, StoreError> {
        let got = self.operation.interruptible(self.inner.get(id)).await?;
        if got.is_some() {
            match id.kind {
                ObjectKind::Blob => {
                    self.operation.transferred.fetch_add(1, Ordering::SeqCst);
                }
                ObjectKind::Manifest => self.count_manifest(*id),
            }
        }
        Ok(got)
    }

    fn manifest_batch_limit(&self) -> usize {
        if self.operation.kind == OperationKind::PhraseCheck { 1 } else { self.inner.manifest_batch_limit() }
    }

    /// A conferência da frase continua um `get` por id (contagem e cancelamento iguais aos de
    /// antes); as outras operações usam o lote do `inner`, interrompido pelo mesmo `select`.
    async fn get_manifests(&self, ids: &[ObjectId]) -> Vec<Result<Option<Vec<u8>>, StoreError>>
    where
        Self: Sync,
    {
        if self.operation.kind == OperationKind::PhraseCheck {
            let mut out = Vec::with_capacity(ids.len());
            for id in ids {
                out.push(self.get(id).await);
            }
            return out;
        }
        if self.operation.is_cancelled() {
            let error = self.operation.interrupt();
            return vec![Err(error); ids.len()];
        }
        tokio::select! {
            biased;
            () = self.operation.cancelled() => {
                let error = self.operation.interrupt();
                vec![Err(error); ids.len()]
            }
            results = self.inner.get_manifests(ids) => results,
        }
    }

    async fn has(&self, id: &ObjectId) -> Result<bool, StoreError> {
        self.operation.interruptible(self.inner.has(id)).await
    }

    async fn list(&self, kind: ObjectKind) -> Result<Vec<ObjectId>, StoreError> {
        let listed = if self.commit_when_listed {
            self.inner.list(kind).await?
        } else {
            self.operation.interruptible(self.inner.list(kind)).await?
        };
        if self.commit_when_listed {
            // a sonda respondeu: a decisão local (gerar Pending/gravar a chave) que vem depois
            // não é interrompida; um cancelamento atrasado é recusado e o comando termina.
            self.operation.commit().map_err(|_| self.operation.interrupt())?;
        }
        Ok(listed)
    }

    async fn delete(&self, id: &ObjectId) -> Result<(), StoreError> {
        self.operation.interruptible(self.inner.delete(id)).await
    }

    fn capabilities(&self) -> Capabilities {
        self.inner.capabilities()
    }
}
