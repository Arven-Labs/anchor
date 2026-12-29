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
use arca_core::store::BlobStore;
use arca_core::VaultKey;
use sea_orm::DatabaseConnection;

use super::destination::{Destination, RemoteId};
use super::manifest_cache::Folders;
use super::{BackupError, BackupList, BackupReport, RestoreReport};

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
    let data_dir = folders.into().data;
    super::backup(db, data_dir, db_path, &remote, || open(destination), key, now_ms, false).await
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
    let data_dir = folders.into().data;
    super::list_backups(&remote, || open(destination), key, data_dir).await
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
    let data_dir = folders.into().data;
    super::foreign_backups(&remote, || open(destination), key, data_dir).await
}

/// Ignora na loja remota os manifests que a pessoa viu (`ignore_foreign_backups`).
pub(crate) async fn ignore_foreign<'a, S, O>(
    destination: &RemoteId,
    folders: impl Into<Folders<'a>>,
    key: &VaultKey,
    chosen: &[ForeignEpoch],
    open: O,
) -> Result<usize, BackupError>
where
    S: BlobStore + Clone + Send + Sync,
    O: FnOnce(&RemoteId) -> Result<S, BackupError> + Send,
{
    let remote = Destination::Remote { id: destination.clone() };
    let data_dir = folders.into().data;
    super::ignore_foreign_backups(&remote, || open(destination), key, data_dir, chosen).await
}

/// Prepara a troca do banco vivo a partir da versão `id` da loja remota `destination` (a pessoa
/// escolheu a versão; nunca "a mais recente").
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
    let data_dir = folders.into().data;
    super::prepare_swap(&remote, data_dir, db_path, || open(destination), key, Some(id)).await
}
