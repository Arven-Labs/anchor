//! Os manifests já baixados da loja remota, guardados em disco (P44, bu6): sem isto cada operação
//! relê o histórico inteiro, e o limite de pedidos do serviço trava o backup.
#![allow(dead_code)] // esqueleto

use std::future::Future;
use std::path::{Path, PathBuf};

use arca_core::object::{ObjectId, ObjectKind};
use arca_core::store::{BlobStore, Capabilities, StoreError};

/// A subpasta da pasta de cache do app.
pub(crate) const FOLDER: &str = "backup-manifests";

/// Teto dos bytes guardados por destino.
pub(crate) const BUDGET: u64 = super::key::REMEMBER_BUDGET as u64;

/// A pasta de dados e, se houver, a pasta do cache de manifests. Só o caminho de dados (`&Path`)
/// quer dizer sem cache.
#[derive(Clone, Copy)]
pub(crate) struct Folders<'a> {
    pub data: &'a Path,
    pub cache: Option<&'a Path>,
}

impl<'a> Folders<'a> {
    pub(crate) fn cached(data: &'a Path, cache: Option<&'a Path>) -> Folders<'a> {
        Folders { data, cache }
    }
}

impl<'a> From<&'a Path> for Folders<'a> {
    fn from(data: &'a Path) -> Folders<'a> {
        Folders { data, cache: None }
    }
}

impl<'a> From<&'a PathBuf> for Folders<'a> {
    fn from(data: &'a PathBuf) -> Folders<'a> {
        Folders { data, cache: None }
    }
}

/// Apaga o cache de todos os destinos, em melhor esforço.
pub(crate) fn clear(_root: &Path) {}

#[derive(Clone)]
pub(super) struct ManifestCache<S> {
    inner: S,
}

impl<S> ManifestCache<S> {
    pub(super) fn new(inner: S, _folder: Option<PathBuf>, _accepted: Option<[u8; 32]>) -> ManifestCache<S> {
        ManifestCache { inner }
    }

    pub(super) fn with_budget(inner: S, folder: Option<PathBuf>, accepted: Option<[u8; 32]>, _budget: u64) -> Self {
        ManifestCache::new(inner, folder, accepted)
    }
}

impl<S: BlobStore + Sync> BlobStore for ManifestCache<S> {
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
