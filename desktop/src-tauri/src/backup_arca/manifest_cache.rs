//! Os manifests já baixados da loja remota, guardados em disco (P44, bu6): sem isto cada operação
//! relê o histórico inteiro, e o limite de pedidos do serviço trava o backup.
//!
//! **O hash prova o conteúdo, não que a loja ainda tem o objeto**, e o arca usa a leitura de um
//! manifest também como prova de que ele existe (a loja que perdeu tudo é recusada porque o aceito
//! não é achado). Por isso:
//!
//! 1. o disco só responde um manifest que a **última** `list` da loja trouxe; a lista com erro
//!    esvazia o conjunto, e ele é o mesmo entre os clones;
//! 2. o **último aceito** por este aparelho vem sempre da loja;
//! 3. `put` não enche o cache, e blob nunca é guardado;
//! 4. só entram bytes cujo hash bate;
//! 5. a pasta de cada destino tem teto de bytes; acima dele, só a loja;
//! 6. falha do cache nunca falha a operação.
//!
//! Custo aceito: a loja que perde ou estraga um manifest guardado que **não é o aceito** deixa de
//! ser percebida por este aparelho enquanto a `list` ainda o trouxer. Quem percebe é um aparelho
//! sem o cache: um novo, ou este depois de reconectar a conta ou de o sistema limpar a pasta (aí o
//! envio passa a ser recusado, mais tarde que o dano).

use std::collections::HashSet;
use std::fs;
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use arca_core::disk::DiskStore;
use arca_core::object::{ObjectId, ObjectKind};
use arca_core::store::{BlobStore, Capabilities, StoreError};

/// A subpasta da pasta de cache do app.
const FOLDER: &str = "backup-manifests";

/// Teto dos bytes guardados por destino. Acima dele os manifests novos vêm sempre da loja, e o
/// envio volta a pedir mais a cada versão.
const BUDGET: u64 = 512 * 1024 * 1024;

/// A pasta dos manifests dentro da pasta de cache do app.
pub(crate) fn root(app_cache: &Path) -> PathBuf {
    app_cache.join(FOLDER)
}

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

/// Apaga o cache de todos os destinos, em melhor esforço. Recebe a pasta de cache do **app**, que
/// tem outras coisas: só a subpasta dos manifests sai.
pub(crate) fn clear(app_cache: &Path) {
    let _ = fs::remove_dir_all(root(app_cache));
}

struct Disk {
    store: DiskStore,
    used: AtomicU64,
    budget: u64,
}

impl Disk {
    /// `None` se a pasta não puder ser criada ou contada.
    fn open(folder: PathBuf, budget: u64) -> Option<Disk> {
        let store = DiskStore::open(folder).ok()?;
        let used = bytes_in(&store.root().join(super::MANIFEST_DIR)).ok()?;
        Some(Disk { store, used: AtomicU64::new(used), budget })
    }

    async fn read(&self, id: &ObjectId) -> Option<Vec<u8>> {
        let bytes = self.store.get(id).await.ok().flatten()?;
        (ObjectId::of(id.kind, &bytes) == *id).then_some(bytes)
    }

    async fn keep(&self, id: &ObjectId, bytes: &[u8]) {
        // o aceito vem da loja a cada leitura: já guardado, não é regravado nem contado de novo
        if ObjectId::of(id.kind, bytes) != *id || self.read(id).await.is_some() {
            return;
        }
        let size = bytes.len() as u64;
        let budget = self.budget;
        let fits = self.used.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |used| {
            used.checked_add(size).filter(|total| *total <= budget)
        });
        if fits.is_ok() {
            let _ = self.store.put(id, bytes).await;
        }
    }
}

fn bytes_in(folder: &Path) -> io::Result<u64> {
    let mut total = 0u64;
    for entry in fs::read_dir(folder)? {
        total = total.saturating_add(entry?.metadata()?.len());
    }
    Ok(total)
}

#[derive(Clone)]
pub(super) struct ManifestCache<S> {
    inner: S,
    disk: Option<Arc<Disk>>,
    accepted: Option<[u8; 32]>,
    listed: Arc<Mutex<HashSet<ObjectId>>>,
}

impl<S> ManifestCache<S> {
    /// `folder` é a pasta deste destino (`None`: sem cache); `accepted`, o último aceito.
    pub(super) fn new(inner: S, folder: Option<PathBuf>, accepted: Option<[u8; 32]>) -> ManifestCache<S> {
        ManifestCache::with_budget(inner, folder, accepted, BUDGET)
    }

    pub(super) fn with_budget(inner: S, folder: Option<PathBuf>, accepted: Option<[u8; 32]>, budget: u64) -> Self {
        let disk = folder.and_then(|folder| Disk::open(folder, budget)).map(Arc::new);
        ManifestCache { inner, disk, accepted, listed: Arc::default() }
    }

    /// O disco, se `id` é um manifest que a última lista trouxe.
    fn disk_for(&self, id: &ObjectId) -> Option<&Disk> {
        let listed = self.listed.lock().unwrap_or_else(PoisonError::into_inner);
        let known = id.kind == ObjectKind::Manifest && listed.contains(id);
        self.disk.as_deref().filter(|_| known)
    }
}

impl<S: BlobStore + Sync> BlobStore for ManifestCache<S> {
    fn put(&self, id: &ObjectId, bytes: &[u8]) -> impl Future<Output = Result<(), StoreError>> + Send {
        self.inner.put(id, bytes)
    }

    async fn get(&self, id: &ObjectId) -> Result<Option<Vec<u8>>, StoreError> {
        let disk = self.disk_for(id);
        if let Some(disk) = disk.filter(|_| self.accepted != Some(id.hash)) {
            if let Some(bytes) = disk.read(id).await {
                return Ok(Some(bytes));
            }
        }
        let got = self.inner.get(id).await?;
        if let (Some(disk), Some(bytes)) = (disk, &got) {
            disk.keep(id, bytes).await;
        }
        Ok(got)
    }

    fn manifest_batch_limit(&self) -> usize {
        self.inner.manifest_batch_limit()
    }

    /// Mesma regra do `get`, em lote: o que a última lista trouxe e o disco tem é lido do disco
    /// (menos o último aceito); o resto vai de uma vez ao `inner.get_manifests` e o que voltar é
    /// guardado no disco como no `get`. Cada resultado fica na ordem de `ids`.
    async fn get_manifests(&self, ids: &[ObjectId]) -> Vec<Result<Option<Vec<u8>>, StoreError>>
    where
        Self: Sync,
    {
        if self.disk.is_none() {
            return self.inner.get_manifests(ids).await;
        }
        let mut results: Vec<Option<Result<Option<Vec<u8>>, StoreError>>> = vec![None; ids.len()];
        let mut fetch: Vec<(usize, ObjectId)> = Vec::new();
        for (index, id) in ids.iter().enumerate() {
            let disk = self.disk_for(id);
            if let Some(disk) = disk.filter(|_| self.accepted != Some(id.hash)) {
                if let Some(bytes) = disk.read(id).await {
                    results[index] = Some(Ok(Some(bytes)));
                    continue;
                }
            }
            fetch.push((index, *id));
        }
        if fetch.is_empty() {
            return results.into_iter().map(|result| result.unwrap()).collect();
        }
        let fetch_ids: Vec<ObjectId> = fetch.iter().map(|(_, id)| *id).collect();
        let got = self.inner.get_manifests(&fetch_ids).await;
        if got.len() != fetch.len() {
            let error = StoreError::Unavailable(io::ErrorKind::InvalidData);
            for (index, _) in fetch {
                results[index] = Some(Err(error.clone()));
            }
            return results.into_iter().map(|result| result.unwrap()).collect();
        }
        for ((index, id), result) in fetch.into_iter().zip(got) {
            if let (Some(disk), Ok(Some(bytes))) = (self.disk_for(&id), &result) {
                disk.keep(&id, bytes).await;
            }
            results[index] = Some(result);
        }
        results.into_iter().map(|result| result.unwrap()).collect()
    }

    fn has(&self, id: &ObjectId) -> impl Future<Output = Result<bool, StoreError>> + Send {
        self.inner.has(id)
    }

    async fn list(&self, kind: ObjectKind) -> Result<Vec<ObjectId>, StoreError> {
        let result = self.inner.list(kind).await;
        if kind == ObjectKind::Manifest {
            let mut listed = self.listed.lock().unwrap_or_else(PoisonError::into_inner);
            *listed = result.as_ref().map(|ids| ids.iter().copied().collect()).unwrap_or_default();
        }
        result
    }

    fn delete(&self, id: &ObjectId) -> impl Future<Output = Result<(), StoreError>> + Send {
        self.inner.delete(id)
    }

    fn capabilities(&self) -> Capabilities {
        self.inner.capabilities()
    }
}
