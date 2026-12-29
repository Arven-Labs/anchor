//! Acompanhamento e cancelamento do envio e da restauração remotos (P44 bu3).

#![allow(dead_code)]

use std::future::Future;
use std::sync::Arc;

use arca_core::object::{ObjectId, ObjectKind};
use arca_core::store::{BlobStore, Capabilities, StoreError};
use serde::Serialize;

use super::BackupError;
use crate::error::AppError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum OperationKind {
    Backup,
    Restore,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct OperationProgress {
    pub id: u64,
    pub kind: OperationKind,
    pub transferred: usize,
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

pub(crate) struct RemoteOperation {}

impl RemoteOperation {
    pub(crate) fn request_cancel(&self) {}

    pub(crate) fn commit(&self) -> Result<(), BackupError> {
        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct Operations {}

pub(crate) struct OperationGuard {
    operation: Arc<RemoteOperation>,
}

impl OperationGuard {
    pub(crate) fn operation(&self) -> Arc<RemoteOperation> {
        Arc::clone(&self.operation)
    }

    pub(crate) fn finish<T>(self, result: Result<T, AppError>) -> Result<T, AppError> {
        result
    }
}

impl Operations {
    pub(crate) fn begin(&self, _kind: OperationKind) -> OperationGuard {
        OperationGuard { operation: Arc::new(RemoteOperation {}) }
    }

    pub(crate) fn progress(&self) -> Option<OperationProgress> {
        None
    }

    pub(crate) async fn cancel(&self, _id: u64) -> Option<OperationOutcome> {
        None
    }
}

/// A loja da operação.
#[derive(Clone)]
pub(crate) struct TrackedStore<S> {
    inner: S,
}

impl<S> TrackedStore<S> {
    pub(crate) fn new(inner: S, _operation: Arc<RemoteOperation>) -> Self {
        TrackedStore { inner }
    }
}

impl<S: BlobStore + Sync> BlobStore for TrackedStore<S> {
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
        self.inner.list(kind)
    }

    fn delete(&self, id: &ObjectId) -> impl Future<Output = Result<(), StoreError>> + Send {
        self.inner.delete(id)
    }

    fn capabilities(&self) -> Capabilities {
        self.inner.capabilities()
    }
}
