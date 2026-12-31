//! Núcleo dos comandos Tauri da chave do backup no destino remoto (P44, fatia depois dos comandos
//! da conta remota). Orquestra `key.rs`/`key_flow.rs` sobre a loja remota do destino configurado;
//! a camada Tauri (`commands/backup_key_remote.rs`) só resolve `data_dir`, o estado, o portão da
//! conta e o `HubStore`, e repassa.
//!
//! Regras: a decisão de "pode gerar chave nova" é refeita sob a trava do `Pending` no `begin` e no
//! `commit`, com a sonda FRESCA feita entre `confirm_remote_check` e `confirm_remote_commit` (a do
//! `begin` é descartada); o `Pending` remoto guarda o `RemoteId` que o gerou e a confirmação exige
//! esse mesmo destino; a sonda usa um prazo total e a conferência da frase um prazo por operação
//! da loja (constantes abaixo, hipótese), porque uma loja grande lê o primeiro manifest com um
//! `GET` único e o resto em lotes de até 32 ids (ids em `OutOfMemory` voltam a `get` individual,
//! cada um com o seu prazo, sob o teto total);
//! qualquer erro de leitura da loja sai como erro, nunca "vazio"; `restore` só grava a
//! chave depois de a frase abrir um manifest da loja remota (`VerifiedRoot`).
//!
//! Limites: entre a sonda e a gravação de `confirm` há uma janela (outro aparelho pode criar o 1º
//! manifest nela, já anotada em `key_flow.rs`); os 4 comandos tomam `RemoteAccount::try_begin()`
//! (o mesmo portão de login/desconexão/`save_backup_folder`), então a config não muda no meio de um
//! comando e um clone do `HubStore`/token em voo não sobrevive a um logout que só começa depois de
//! o portão ser solto. **Quem chama estas funções mantém esse ticket do começo ao fim.** Custo:
//! login/desconexão/`save_backup_folder` recebem `AccountBusy` enquanto um comando da chave roda
//! (e os comandos da chave recebem `AccountBusy` enquanto um login — até `MAX_LOGIN_WAIT`, 15 min —
//! ou desconexão/troca de pasta roda). Os prazos abaixo cobrem só a sonda e a conferência da frase;
//! as operações de keyring rodam em `spawn_blocking` **sem prazo** (um prompt de desbloqueio ou um
//! serviço preso prende o portão indefinidamente). Abandono do comando no Tauri com `spawn_blocking`
//! vivo solta o portão antes de a thread terminar (mesmo limite de `AccountTicket`). Duas instâncias
//! do app não são cobertas; os prazos são hipótese; na conferência da frase `phrase_op` é o prazo
//! por operação (`get`, lote de `get_manifests` ou `has`) e o total é limitado a `PHRASE_MAX_STEPS`
//! passos-base (a frase errada lê todos os manifests até esse teto: o primeiro com `GET` único e o
//! resto em lotes de até 32 ids, com progresso e Cancelar pelo comando que envolve a loja num
//! `TrackedStore`; o Cancelar não interrompe o keyring em `spawn_blocking` nem a fase em memória de
//! `heads()`; ~19 min no pior caso com os padrões, e em geral menor com o lote); `status`/`begin`/`confirm` têm a sonda como
//! operação acompanhada (`OperationKind::ServiceCheck`, `TrackedStore::probe`): progresso e
//! Cancelar na tela interrompem o `list` em voo, e quando ele responde o ponto sem volta passou
//! (o Cancelar não interrompe a geração/gravação local que vem depois); o `HubStore` real roda contra o servidor
//! local de `hub_roundtrip_tests.rs` e o gateway de `gateway_tests.rs`, e o portal/keyring reais não são exercidos por teste
//! (a fiação fica em `RemoteAccount::hub`); `WrongPhrase`/`NoBackupsToCheck`
//! reutilizam os códigos/mensagens locais ("folder") — a tela escolhe o texto remoto pelo destino,
//! como faz com os dois textos novos decididos pelo dono.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use arca_core::store::BlobStore;

use super::config;
use super::destination::RemoteId;
use super::key::{
    first_use_remote, first_use_stage, remote_has_manifests, save_verified, verify_phrase_on_store_in, FirstUse,
    KeyError, Keyring, Stage, KEY_LOCK,
};
use super::key_flow::{restore_may_continue, status_remote, BegunKey, KeyFlow, KeyStatus};
use super::BackupError;

/// Prazo total da sonda da loja (`list` de manifests). **Hipótese**.
pub(crate) const PROBE_DEADLINE: Duration = Duration::from_secs(60);
/// Prazo POR OPERAÇÃO (`get`, lote de `get_manifests` e `has`; a listagem tem o próprio `timeout`)
/// da conferência da frase contra a loja. **Hipótese**. Não é o prazo total: com a frase certa
/// costuma bastar um manifest (o primeiro sai num `GET` único); com a errada, lê o resto em lotes
/// de até 32 ids até o teto de `PHRASE_MAX_STEPS` passos-base (2 por manifest no pior caso sem
/// lote; 16 min além da listagem e da sonda no padrão; ver `key.rs`), porque o gateway limita a
/// 120 pedidos/min (P44, bu1). O prazo total fixo de 120 s fazia uma loja grande responder
/// `RemoteUnreadable` em vez de `WrongPhrase`. Um lote que cai no `GET` individual (rota antiga,
/// 404 ou forma inválida) faz até 32 pedidos dentro dessa única operação e todos dividem o mesmo
/// `op_timeout` (limite registrado no PENDING P44). Ids em `OutOfMemory` são relidos com `get`
/// um a um, cada um com o seu `op_timeout`, e o total continua limitado por `PHRASE_MAX_STEPS`.
pub(crate) const PHRASE_OP_TIMEOUT: Duration = Duration::from_secs(120);

/// Prazos dos dois acessos à rede do fluxo da chave (testes passam valores curtos).
#[derive(Debug, Clone, Copy)]
pub(crate) struct Deadlines {
    pub probe: Duration,
    pub phrase_op: Duration,
}

impl Deadlines {
    pub(crate) const DEFAULT: Deadlines = Deadlines { probe: PROBE_DEADLINE, phrase_op: PHRASE_OP_TIMEOUT };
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

/// O destino remoto da config salva (`config::remote_destination`): sem conta remota conectada
/// (config ausente ou local) é `RemoteConfigInvalid`; o arquivo ilegível é `ConfigUnavailable`.
pub(crate) fn configured_destination(data_dir: &Path) -> Result<RemoteId, RemoteKeyError> {
    config::remote_destination(data_dir).map_err(RemoteKeyError::Backup)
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
/// `first_use_stage` pediu (sem chave e sem estado). O chamador mantém `RemoteAccount::try_begin()`.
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
        // `first_use_stage` só devolve `NeedsStoreProbe` fora de `Ready`/`MustTypePhrase`; um
        // `Decided(MayGenerate)` futuro é tratado como sonda (nunca diz "pode gerar" sem a loja).
        Stage::NeedsStoreProbe | Stage::Decided(FirstUse::MayGenerate) => {
            let store = open(destination)?;
            let probed = remote_has_manifests(&store, deadlines.probe).await?;
            let data = data_dir.to_path_buf();
            blocking(move || Ok(status_remote(&*keyring, &data, probed)?)).await
        }
        Stage::Decided(first) => Ok(KeyStatus::from(first)),
    }
}

/// `begin`: decide sem rede; só sonda a loja e gera a chave quando não há chave nem estado local.
/// O `Probed` é consumido aqui (a decisão é refeita sob a trava do `Pending` no `begin_remote`) e
/// não é guardado para o `confirm`. `destination` é o `RemoteId` que fica no `Pending`. O chamador
/// mantém `RemoteAccount::try_begin()`.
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

/// `confirm`: confere as palavras e o destino (recusa com `WrongWords`/`NoPendingKey` sem tocar no
/// `Pending`, nem rede), sonda a loja de novo com a trava do `Pending` solta e só então grava. Se
/// a sonda falhar, o `Pending` fica para um retry; se o commit decidir (gravando ou recusando), o
/// `Pending` é descartado. O chamador mantém `RemoteAccount::try_begin()`.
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
/// backup presente, só grava a chave depois de a frase abrir um manifest da loja remota
/// (`VerifiedRoot`). `before_commit` roda depois de a frase conferir e antes de gravar no keyring:
/// é o ponto sem volta do cancelamento (a gravação da chave). Sucesso descarta o `Pending`. Recusa
/// antes da gravação (`AlreadyConfigured`, `NoBackupsToCheck`, `WrongPhrase`, `RemoteBackupMissing`,
/// `RemoteUnreadable`, `Phrase`) não grava nada nem mexe no `Pending`; falha dentro da gravação
/// depois do `set` pode ter deixado a chave gravada (`StoredUnverified`/`NotStored`, contrato de
/// `store_checked`) e também não descarta o `Pending`. O chamador mantém
/// `RemoteAccount::try_begin()`.
pub(crate) async fn restore<S, O, C>(
    flow: Arc<KeyFlow>,
    keyring: Keyring,
    data_dir: &Path,
    destination: &RemoteId,
    phrase: String,
    deadlines: Deadlines,
    open: O,
    before_commit: C,
) -> Result<(), RemoteKeyError>
where
    S: BlobStore + Clone + Sync,
    O: FnOnce(&RemoteId) -> Result<S, BackupError>,
    C: FnOnce() -> Result<(), BackupError> + Send,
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
    restore_may_continue(decision)?;
    if !has_manifests {
        return Err(KeyError::NoBackupsToCheck.into());
    }
    let verified = verify_phrase_on_store_in(store, &phrase, deadlines.phrase_op).await?;
    before_commit()?;
    blocking(move || {
        save_verified(&*keyring, verified, &KEY_LOCK)?;
        flow.cancel();
        Ok(())
    })
    .await
}
