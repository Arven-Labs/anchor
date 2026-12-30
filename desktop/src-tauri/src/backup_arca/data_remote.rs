//! Núcleo dos comandos Tauri de backup/lista/restore de DADOS no destino remoto (P44; ADR 0013).
//! Camada fina: resolve o destino da config local e chama `backup`/`list_backups`/`prepare_swap`
//! com `Destination::Remote`, recebendo a loja (`SharedHub` nos comandos) pela closure `open`.
//! O portão da conta (`RemoteAccount::try_begin()`) é do chamador (`commands/backup_data_remote.rs`).
//! O destino aqui é sempre o remoto: config ausente/local é `RemoteConfigInvalid` (a tela escolhe
//! o destino e chama os comandos remotos só com a conta conectada). Limites: os testes deste
//! módulo usam o `FakeStore` de `generic_tests.rs`; o fluxo de dados com o `HubStore` real só é
//! exercido em `hub_roundtrip_tests.rs` (servidor local) e em `gateway_tests.rs` (o `arca-gateway`, só
//! no `ci-gateway.yml`); os prazos e a rede são do
//! `HubStore`/provedor; `restore` exige `id` explícito como o comando local.

use std::path::Path;

use arca_core::engine::ForeignEpoch;
use arca_core::object::ObjectId;
use arca_core::state::DeviceState;
use arca_core::store::BlobStore;
use arca_core::VaultKey;
use sea_orm::DatabaseConnection;

use super::destination::{state_path_for, Destination, DestinationId, RemoteId};
use super::manifest_cache::{Folders, ManifestCache};
use super::{BackupError, BackupList, BackupReport, RestoreReport};

/// A loja de `open` com o cache de manifests do destino por cima (`manifest_cache.rs`). Estado do
/// aparelho ilegível: sem cache, porque não se sabe qual é o último aceito.
fn with_cache<'a, S, O>(
    folders: Folders<'a>,
    destination: &'a RemoteId,
    open: O,
) -> impl FnOnce() -> Result<ManifestCache<S>, BackupError> + Send + 'a
where
    S: 'a,
    O: FnOnce(&RemoteId) -> Result<S, BackupError> + Send + 'a,
{
    move || {
        let store = open(destination)?;
        let state = state_path_for(folders.data, &DestinationId::Remote(destination.clone()));
        let (folder, accepted) = match (folders.cache, DeviceState::load(&state)) {
            (Some(cache), Ok(state)) => {
                (Some(cache.join(destination.as_str())), state.map(|state| state.last_accepted.0))
            }
            _ => (None, None),
        };
        Ok(ManifestCache::new(store, folder, accepted))
    }
}

/// Backup cifrado na loja remota `destination`. `open` abre a loja (nos comandos,
/// `RemoteAccount::hub`), que recebe o mesmo `RemoteId`; `adopt` é `false` como no comando local.
/// O chamador mantém o portão da conta do começo ao fim.
pub(crate) async fn run<'a, S, O>(
    db: &DatabaseConnection,
    folders: impl Into<Folders<'a>>,
    db_path: &Path,
    destination: &RemoteId,
    key: &VaultKey,
    now_ms: u64,
    open: O,
) -> Result<BackupReport, BackupError>
where
    S: BlobStore + Clone + Send + Sync,
    O: FnOnce(&RemoteId) -> Result<S, BackupError> + Send,
{
    let remote = Destination::Remote { id: destination.clone() };
    let folders = folders.into();
    let store = with_cache(folders, destination, open);
    super::backup(db, folders.data, db_path, &remote, store, key, now_ms, false).await
}

/// Lista as versões da loja remota `destination`; loja vazia é lista vazia, erro de inspeção
/// propaga (nunca vira vazio).
pub(crate) async fn list<'a, S, O>(
    destination: &RemoteId,
    folders: impl Into<Folders<'a>>,
    key: &VaultKey,
    open: O,
) -> Result<BackupList, BackupError>
where
    S: BlobStore + Clone + Send + Sync,
    O: FnOnce(&RemoteId) -> Result<S, BackupError> + Send,
{
    let remote = Destination::Remote { id: destination.clone() };
    let folders = folders.into();
    super::list_backups(&remote, with_cache(folders, destination, open), key, folders.data).await
}

/// Os manifests de época maior da loja remota (`foreign_backups`).
pub(crate) async fn foreign<'a, S, O>(
    destination: &RemoteId,
    folders: impl Into<Folders<'a>>,
    key: &VaultKey,
    open: O,
) -> Result<Vec<ForeignEpoch>, BackupError>
where
    S: BlobStore + Clone + Send + Sync,
    O: FnOnce(&RemoteId) -> Result<S, BackupError> + Send,
{
    let remote = Destination::Remote { id: destination.clone() };
    let folders = folders.into();
    super::foreign_backups(&remote, with_cache(folders, destination, open), key, folders.data).await
}

/// Ignora na loja remota os manifests que a pessoa viu (`ignore_foreign_backups`).
pub(crate) async fn ignore_foreign<'a, S, O>(
    destination: &RemoteId,
    folders: impl Into<Folders<'a>>,
    key: &VaultKey,
    chosen: &[ForeignEpoch],
    open: O,
) -> Result<super::IgnoreOutcome, BackupError>
where
    S: BlobStore + Clone + Send + Sync,
    O: FnOnce(&RemoteId) -> Result<S, BackupError> + Send,
{
    let remote = Destination::Remote { id: destination.clone() };
    let folders = folders.into();
    let store = with_cache(folders, destination, open);
    super::ignore_foreign_backups(&remote, store, key, folders.data, chosen).await
}

/// Prepara a troca do banco vivo a partir da versão `id` da loja remota `destination` (a pessoa
/// escolheu a versão; nunca "a mais recente"). `before_commit` roda antes de a troca ser marcada e
/// pode recusar (cancelamento).
pub(crate) async fn restore_with_commit<'a, S, O, C>(
    destination: &RemoteId,
    folders: impl Into<Folders<'a>>,
    db_path: &Path,
    key: &VaultKey,
    id: ObjectId,
    open: O,
    before_commit: C,
) -> Result<RestoreReport, BackupError>
where
    S: BlobStore + Clone + Send + Sync,
    O: FnOnce(&RemoteId) -> Result<S, BackupError> + Send,
    C: FnOnce() -> Result<(), BackupError> + Send,
{
    let remote = Destination::Remote { id: destination.clone() };
    let folders = folders.into();
    let store = with_cache(folders, destination, open);
    super::swap::prepare_swap_with(&remote, folders.data, db_path, store, key, Some(id), before_commit).await
}

/// `restore_with_commit` sem cancelamento (os testes das outras regras).
#[cfg(test)]
pub(crate) async fn restore<'a, S, O>(
    destination: &RemoteId,
    folders: impl Into<Folders<'a>>,
    db_path: &Path,
    key: &VaultKey,
    id: ObjectId,
    open: O,
) -> Result<RestoreReport, BackupError>
where
    S: BlobStore + Clone + Send + Sync,
    O: FnOnce(&RemoteId) -> Result<S, BackupError> + Send,
{
    let remote = Destination::Remote { id: destination.clone() };
    let folders = folders.into();
    let store = with_cache(folders, destination, open);
    super::prepare_swap(&remote, folders.data, db_path, store, key, Some(id)).await
}
