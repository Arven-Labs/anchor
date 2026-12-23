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

use super::config::{self, BackupConfig};
use super::destination::{service_destination, RemoteId};
use super::key::{
    backup_key, first_use_remote, first_use_stage, phrase_opens_store_in, remote_has_manifests, save_typed_checked,
    FirstUse, KeyError, RootKey, SecretStore, Stage, KEY_LOCK,
};
use super::key_flow::{status_remote, BegunKey, KeyFlow, KeyStatus};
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

/// O destino remoto da config salva. Sem conta remota conectada (config ausente ou local) é
/// `RemoteConfigInvalid`; o arquivo ilegível é `ConfigUnavailable`.
pub(crate) fn configured_destination(data_dir: &Path) -> Result<RemoteId, RemoteKeyError> {
    match config::load(data_dir)? {
        Some(BackupConfig::Remote { account_id }) => {
            service_destination(&account_id).map_err(|_| RemoteKeyError::Backup(BackupError::RemoteConfigInvalid))
        }
        _ => Err(RemoteKeyError::Backup(BackupError::RemoteConfigInvalid)),
    }
}

fn status_of(first: FirstUse) -> KeyStatus {
    match first {
        FirstUse::Ready => KeyStatus::Ready,
        FirstUse::MayGenerate => KeyStatus::MayGenerate,
        FirstUse::MustTypePhrase => KeyStatus::MustTypePhrase,
    }
}

/// Roda o trabalho de keyring/estado fora do executor (um prompt de desbloqueio não pode travar o
/// runtime). Pânico no worker vira `KeyringUnavailable`, como nos comandos locais.
async fn blocking<T, F>(job: F) -> Result<T, RemoteKeyError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, RemoteKeyError> + Send + 'static,
{
    tokio::task::spawn_blocking(job)
        .await
        .map_err(|_| RemoteKeyError::Key(KeyError::KeyringUnavailable))?
}

async fn stage(keyring: &Keyring, data_dir: &Path) -> Result<Stage, RemoteKeyError> {
    let keyring = Arc::clone(keyring);
    let data = data_dir.to_path_buf();
    blocking(move || Ok(first_use_stage(&*keyring, &data)?)).await
}

/// `status`: com chave guardada ou estado local, decide sem tocar na rede; só sonda a loja quando
/// `first_use_stage` pediu (sem chave e sem estado).
pub(crate) async fn status<S, O>(
    keyring: Keyring,
    data_dir: &Path,
    destination: &RemoteId,
    deadlines: Deadlines,
    open: O,
) -> Result<KeyStatus, RemoteKeyError>
where
    S: BlobStore,
    O: FnOnce(&RemoteId) -> Result<S, BackupError>,
{
    match stage(&keyring, data_dir).await? {
        Stage::Decided(first) => Ok(status_of(first)),
        Stage::NeedsStoreProbe => {
            let store = open(destination)?;
            let probed = remote_has_manifests(&store, deadlines.probe).await?;
            let data = data_dir.to_path_buf();
            blocking(move || Ok(status_remote(&*keyring, &data, probed)?)).await
        }
    }
}

/// `begin`: decide sem rede; só sonda a loja e gera a chave quando não há chave nem estado local.
/// O `Probed` é consumido aqui (a decisão é refeita sob a trava do `Pending` no `begin_remote`) e
/// não é guardado para o `confirm`. `destination` é o `RemoteId` que fica no `Pending`.
pub(crate) async fn begin<S, O>(
    flow: Arc<KeyFlow>,
    keyring: Keyring,
    data_dir: &Path,
    destination: &RemoteId,
    deadlines: Deadlines,
    open: O,
) -> Result<BegunKey, RemoteKeyError>
where
    S: BlobStore,
    O: FnOnce(&RemoteId) -> Result<S, BackupError>,
{
    let probed = match stage(&keyring, data_dir).await? {
        Stage::Decided(FirstUse::Ready) => return Err(KeyError::AlreadyConfigured.into()),
        Stage::Decided(FirstUse::MustTypePhrase) => return Err(KeyError::NotNewInstallation.into()),
        // `first_use_stage` só devolve `NeedsStoreProbe` fora desses dois; se um dia devolver um
        // `Decided(MayGenerate)`, sondar de novo é o caminho seguro (a decisão é refeita embaixo).
        Stage::Decided(FirstUse::MayGenerate) | Stage::NeedsStoreProbe => {
            let store = open(destination)?;
            remote_has_manifests(&store, deadlines.probe).await?
        }
    };
    let destination = destination.clone();
    let data = data_dir.to_path_buf();
    blocking(move || Ok(flow.begin_remote(&*keyring, &data, &destination, probed)?)).await
}

/// `confirm`: confere as palavras e o destino (troca a chave se não forem certas, sem rede), sonda
/// a loja de novo com a trava do `Pending` solta e só então grava. Se a sonda falhar, o `Pending`
/// fica para um retry; se o commit decidir (gravando ou recusando), o `Pending` é descartado.
pub(crate) async fn confirm<S, O>(
    flow: Arc<KeyFlow>,
    keyring: Keyring,
    data_dir: &Path,
    destination: &RemoteId,
    answers: Vec<String>,
    deadlines: Deadlines,
    open: O,
) -> Result<(), RemoteKeyError>
where
    S: BlobStore,
    O: FnOnce(&RemoteId) -> Result<S, BackupError>,
{
    let flow_for_check = Arc::clone(&flow);
    let destination_for_check = destination.clone();
    let ticket = blocking(move || Ok(flow_for_check.confirm_remote_check(&destination_for_check, &answers)?)).await?;
    let store = open(destination)?;
    let probed = remote_has_manifests(&store, deadlines.probe).await?;
    let destination = destination.clone();
    let data = data_dir.to_path_buf();
    blocking(move || Ok(flow.confirm_remote_commit(&*keyring, &data, &destination, &ticket, probed)?)).await
}

/// `restore` (digitar a frase): com chave guardada recusa sem rede; senão sonda a loja e, com
/// backup presente, só grava a chave depois de a frase abrir uma ponta da loja remota. Sucesso
/// descarta o `Pending`; qualquer falha não grava nada nem mexe no `Pending`.
pub(crate) async fn restore<S, O>(
    flow: Arc<KeyFlow>,
    keyring: Keyring,
    data_dir: &Path,
    destination: &RemoteId,
    phrase: String,
    deadlines: Deadlines,
    open: O,
) -> Result<(), RemoteKeyError>
where
    S: BlobStore,
    O: FnOnce(&RemoteId) -> Result<S, BackupError>,
{
    if matches!(stage(&keyring, data_dir).await?, Stage::Decided(FirstUse::Ready)) {
        return Err(KeyError::AlreadyConfigured.into());
    }
    let store = open(destination)?;
    let probed = remote_has_manifests(&store, deadlines.probe).await?;
    let has_manifests = probed.has_manifests();
    let decision_keyring = Arc::clone(&keyring);
    let decision_data = data_dir.to_path_buf();
    let decision = blocking(move || Ok(first_use_remote(&*decision_keyring, &decision_data, probed)?)).await?;
    match decision {
        FirstUse::Ready => return Err(KeyError::AlreadyConfigured.into()),
        FirstUse::MayGenerate => return Err(KeyError::NoBackupsToCheck.into()),
        FirstUse::MustTypePhrase => {}
    }
    if !has_manifests {
        return Err(KeyError::NoBackupsToCheck.into());
    }
    let root = RootKey::from_phrase(&phrase)?;
    let key = backup_key(&root);
    if !phrase_opens_store_in(store, &key, deadlines.phrase).await? {
        return Err(KeyError::WrongPhrase.into());
    }
    blocking(move || {
        save_typed_checked(&*keyring, &root, &KEY_LOCK)?;
        flow.cancel();
        Ok(())
    })
    .await
}
