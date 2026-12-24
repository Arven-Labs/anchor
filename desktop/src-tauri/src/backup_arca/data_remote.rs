//! Núcleo dos comandos Tauri de backup/lista/restore de DADOS no destino remoto (P44; ADR 0013).
//! Camada fina: resolve o destino da config local e chama `backup`/`list_backups`/`prepare_swap`
//! com `Destination::Remote`, recebendo a loja (`SharedHub` nos comandos) pela closure `open`.
//! O portão da conta (`RemoteAccount::try_begin()`) é do chamador (`commands/backup_data_remote.rs`).
//! O destino aqui é sempre o remoto: config ausente/local é `RemoteConfigInvalid` (o PR da tela
//! decide como mostrar a troca de destino). Limites: a loja real (`HubStore`/gateway) não é
//! exercida por teste (o `FakeStore` de `generic_tests.rs`); os prazos e a rede são do
//! `HubStore`/provedor; `restore` exige `id` explícito como o comando local.

use std::path::Path;

use arca_core::object::ObjectId;
use arca_core::store::BlobStore;
use arca_core::VaultKey;
use sea_orm::DatabaseConnection;

use super::config;
use super::destination::{Destination, RemoteId};
use super::{BackupError, BackupList, BackupReport, RestoreReport};

/// O `RemoteId` do destino salvo (`config::remote_destination`): ausente/local é
/// `RemoteConfigInvalid`; arquivo ilegível é `ConfigUnavailable`.
pub(crate) fn configured_destination(data_dir: &Path) -> Result<RemoteId, BackupError> {
    config::remote_destination(data_dir)
}

/// Backup cifrado na loja remota `destination`. `open` abre a loja (nos comandos,
/// `RemoteAccount::hub`), que recebe o mesmo `RemoteId`; `adopt` é `false` como no comando local.
/// O chamador mantém o portão da conta do começo ao fim.
pub(crate) async fn run<S, O>(
    db: &DatabaseConnection,
    data_dir: &Path,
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
    super::backup(db, data_dir, db_path, &remote, || open(destination), key, now_ms, false).await
}

/// Lista as versões da loja remota `destination`; loja vazia é lista vazia, erro de inspeção
/// propaga (nunca vira vazio).
pub(crate) async fn list<S, O>(
    destination: &RemoteId,
    key: &VaultKey,
    open: O,
) -> Result<BackupList, BackupError>
where
    S: BlobStore + Clone + Send + Sync,
    O: FnOnce(&RemoteId) -> Result<S, BackupError> + Send,
{
    let remote = Destination::Remote { id: destination.clone() };
    super::list_backups(&remote, || open(destination), key).await
}

/// Prepara a troca do banco vivo a partir da versão `id` da loja remota `destination` (a pessoa
/// escolheu a versão; nunca "a mais recente").
pub(crate) async fn restore<S, O>(
    destination: &RemoteId,
    data_dir: &Path,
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
    super::prepare_swap(&remote, data_dir, db_path, || open(destination), key, Some(id)).await
}
