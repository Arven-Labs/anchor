//! Núcleo dos comandos Tauri da chave do backup no destino remoto (P44, fatia depois dos comandos
//! da conta remota). Orquestra `key.rs`/`key_flow.rs` sobre a loja remota do destino configurado;
//! a camada Tauri (`commands/backup_key_remote.rs`) só resolve `data_dir`, o estado e o `HubStore`.
//!
//! Regras: a decisão de "pode gerar chave nova" é refeita sob a trava do `Pending` no `begin` e no
//! `commit`, com a sonda FRESCA feita entre `confirm_remote_check` e `confirm_remote_commit` (a do
//! `begin` é descartada); o `Pending` remoto guarda o `RemoteId` que o gerou e a confirmação exige
//! esse mesmo destino; a sonda e a conferência da frase usam um prazo total (constantes abaixo,
//! hipótese); qualquer erro de leitura da loja sai como erro, nunca "vazio"; `restore` só grava a
//! chave depois de a frase abrir uma ponta da loja remota.
//!
//! Limites: entre a sonda e a gravação de `confirm` há uma janela (outro aparelho pode criar o 1º
//! manifest nela, já anotada em `key_flow.rs`); a config pode ser trocada por
//! `connect_backup_account`/`disconnect_backup_account` no meio de um comando (a `destination` é
//! lida uma vez no começo, o `Ticket` amarra o `check`/`commit`, mas não trava a troca de conta);
//! duas instâncias do app não são cobertas; os prazos são hipótese; o `HubStore`/portal/keyring
//! reais não são exercidos por teste (a fiação fica em `RemoteAccount::hub`).

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use arca_core::store::BlobStore;

use super::destination::RemoteId;
use super::key::{KeyError, SecretStore};
use super::key_flow::{BegunKey, KeyFlow, KeyStatus};
use super::BackupError;

/// Prazo total da sonda da loja (`list` de manifests). **Hipótese**.
pub(crate) const PROBE_DEADLINE: Duration = Duration::from_secs(60);
/// Prazo total da conferência da frase contra a loja (listagem mais a leitura dos manifests).
/// **Hipótese**; cresce com o histórico do usuário.
pub(crate) const PHRASE_DEADLINE: Duration = Duration::from_secs(120);

/// Prazos dos dois acessos à rede do fluxo da chave (testes passam valores curtos).
#[derive(Debug, Clone, Copy)]
pub(crate) struct Deadlines {
    pub probe: Duration,
    pub phrase: Duration,
}

impl Deadlines {
    pub(crate) const DEFAULT: Deadlines = Deadlines { probe: PROBE_DEADLINE, phrase: PHRASE_DEADLINE };
}

/// Erro dos comandos remotos da chave: a chave (`KeyError`, código `BACKUP_KEY_*`) ou a config/loja
/// (`BackupError`, código `BACKUP_*`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RemoteKeyError {
    Key(KeyError),
    Backup(BackupError),
}

impl From<KeyError> for RemoteKeyError {
    fn from(error: KeyError) -> Self {
        RemoteKeyError::Key(error)
    }
}

impl From<BackupError> for RemoteKeyError {
    fn from(error: BackupError) -> Self {
        RemoteKeyError::Backup(error)
    }
}

/// O privilégio de keyring que o fluxo usa (o do sistema nos comandos, um fake nos testes), já
/// atrás de `Arc` para cruzar `spawn_blocking`.
pub(crate) type Keyring = Arc<dyn SecretStore + Send + Sync>;

pub(crate) fn configured_destination(_data_dir: &Path) -> Result<RemoteId, RemoteKeyError> {
    Err(KeyError::Random.into())
}

pub(crate) async fn status<S, O>(
    _keyring: Keyring,
    _data_dir: &Path,
    _destination: &RemoteId,
    _deadlines: Deadlines,
    _open: O,
) -> Result<KeyStatus, RemoteKeyError>
where
    S: BlobStore,
    O: FnOnce(&RemoteId) -> Result<S, BackupError>,
{
    Err(KeyError::Random.into())
}

pub(crate) async fn begin<S, O>(
    _flow: Arc<KeyFlow>,
    _keyring: Keyring,
    _data_dir: &Path,
    _destination: &RemoteId,
    _deadlines: Deadlines,
    _open: O,
) -> Result<BegunKey, RemoteKeyError>
where
    S: BlobStore,
    O: FnOnce(&RemoteId) -> Result<S, BackupError>,
{
    Err(KeyError::Random.into())
}

pub(crate) async fn confirm<S, O>(
    _flow: Arc<KeyFlow>,
    _keyring: Keyring,
    _data_dir: &Path,
    _destination: &RemoteId,
    _answers: Vec<String>,
    _deadlines: Deadlines,
    _open: O,
) -> Result<(), RemoteKeyError>
where
    S: BlobStore,
    O: FnOnce(&RemoteId) -> Result<S, BackupError>,
{
    Err(KeyError::Random.into())
}

pub(crate) async fn restore<S, O>(
    _flow: Arc<KeyFlow>,
    _keyring: Keyring,
    _data_dir: &Path,
    _destination: &RemoteId,
    _phrase: String,
    _deadlines: Deadlines,
    _open: O,
) -> Result<(), RemoteKeyError>
where
    S: BlobStore,
    O: FnOnce(&RemoteId) -> Result<S, BackupError>,
{
    Err(KeyError::Random.into())
}
