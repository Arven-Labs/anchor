//! Backup cifrado do banco e dos anexos sobre o `arca-core` (Fase 5, ADR 0011, opção A; ADR 0013
//! para o destino remoto).
//!
//! Núcleo sem rede e sem tela: `backup` fotografa `data_dir` (a cópia consistente do banco mais
//! as pastas de anexo) numa loja de um `BlobStore` (pasta local com `DiskStore` ou serviço Anchor
//! com `HubStore`), cifrada pelo arca. O estado do dispositivo é por destino
//! (`destination::state_path_for`): o local continua em `anchor-backup-state/state.json` e o remoto
//! usa `remote-<id>.json`. Os comandos Tauri ficam em `commands/backup_arca.rs`
//! (`backup`/`list_backups`/`prepare_swap` no destino local), `commands/backup_data_remote.rs`
//! (os três no destino remoto, compondo `backup_arca::data_remote`), `commands/backup_key.rs`,
//! `commands/backup_key_remote.rs` (a chave no destino remoto, compondo `backup_arca::key_remote`)
//! e `commands/backup_remote.rs` (login, cancelar e desconectar a conta remota), registrados e
//! guardados pelo módulo `backup`; `restore_to` só é chamado pelos testes, por isso o
//! `allow(dead_code)`.
//!
//! O que ele recusa em vez de seguir: banco acima do teto de um arquivo do arca (o snapshot grava
//! o manifest ANTES de devolver `skipped`, então a checagem de tamanho vem antes); loja que já
//! tem backups que esta instalação não aceitou (sem `adopt`); outro backup na mesma pasta; pasta
//! de `data_dir` ilegível (o scan do arca aborta, e aqui isso vale como falha fechada).
//! Anexo que o arca deixa de fora é só aviso, contado e sem nome de arquivo.
//!
//! `restore_to` faz o caminho de volta para uma pasta vazia (nunca troca o banco vivo) e
//! `list_backups` diz quais versões existem. A restauração recusa em vez de adivinhar: várias
//! pontas, versão ilegível, ponta sem banco, arquivo fora do layout, loja que voltou no tempo
//! (quando há estado) e alvo dentro da loja. O `restore` do arca não olha o estado do
//! dispositivo: num PC novo a única defesa contra rollback é a pessoa reconhecer a data.
#![allow(dead_code)]

use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use arca_core::disk::DiskStore;
use arca_core::engine::{Engine, EngineError, Roots, Snapshot};
use arca_core::manifest::{Class, FileEntry, Hash32, Manifest};
use arca_core::object::{ObjectId, ObjectKind};
use arca_core::scan::{Skipped, MAX_FILE_BYTES};
use arca_core::engine::ForeignEpoch;
use arca_core::server::MAX_BATCH_IDS;
use arca_core::state::DeviceState;
use arca_core::store::{BlobStore, StoreError};
use arca_core::{EpochKeys, VaultKey};
use sea_orm::{ConnectionTrait, Database, DatabaseConnection, DbBackend, Statement, Value};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::storage::{is_attachment_file_path, ATTACHMENT_FOLDERS};
use destination::{state_path_for, Destination};

/// Nome do dispositivo gravado no manifest (cifrado). Fixo desde o 1º backup (formato).
pub(crate) const DEVICE: &str = "anchor-desktop";
/// Pasta de preparo dentro de `data_dir`; a versão do layout está no nome (ADR 0011, item 3).
pub(crate) const COPY_DIR: &str = "anchor-backup-v1";
/// Caminho (relativo a `data_dir`) da cópia do banco dentro do backup.
pub(crate) const COPY_FILE: &str = "anchor-backup-v1/anchor.db";
/// Subpasta de `data_dir` onde mora o arquivo de estado do arca (o filtro a recusa antes de ler).
pub(crate) const STATE_DIR: &str = "anchor-backup-state";
/// Tabelas regeneráveis (mercado/coleta) cujas linhas o backup não guarda: o app as repovoa
/// sozinho. Lista fixa da classificação da Sessão 482, decidida pelo dono em 2026-12-18
/// (Sessão 492). Tabela nova de mercado precisa entrar aqui (senão volta ao backup); o schema e as
/// sementes ficam na cópia.
pub(crate) const REGENERABLE_TABLES: [&str; 17] = [
    "stock_price_history",
    "stock_adjusted_close",
    "ptax_daily",
    "selic_daily",
    "crypto_fear_greed",
    "crypto_indicators",
    "macro_index_monthly",
    "stock_quotes",
    "stock_fundamentals",
    "stock_technicals",
    "stock_dividends_avg",
    "stock_dcf_fundamentals",
    "stock_dividend_payments",
    "fii_cvm_monthly",
    "fii_cvm_properties",
    "fii_cnpj_cache",
    "reit_fundamentals",
];

/// Tabela regenerável só em parte: as linhas `source = 'cvm'` (coletadas da CVM) saem da cópia,
/// mas a cota lançada ou corrigida à mão pelo usuário (`source = 'manual'`, o default da coluna)
/// fica, porque o coletor não a recria (`carteira/commands/fund.rs`, `upsert_fund_quota_in`;
/// `source = 'cvm'` vem de `finance_api/fund_quota_store.rs`).
const MANUAL_QUOTA_TABLE: &str = "fund_quota_values";

/// Erros do backup. Texto fixo: nunca carrega caminho, nome de documento nem o texto de `DbErr`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BackupError {
    #[error("another backup is already running on this data folder")]
    Busy,
    #[error("the database copy is larger than one backup file can hold")]
    DatabaseTooLarge,
    #[error("could not make a copy of the database")]
    DatabaseCopy,
    #[error("the database copy changed while it was being backed up")]
    DatabaseChangedDuringBackup,
    #[error("the backup store already has backups that this installation has not accepted")]
    StoreHasOtherBackups,
    #[error("the backup store does not match the state of this installation")]
    StoreStateMismatch,
    #[error("a folder in the data folder could not be read")]
    DataFolderUnreadable,
    #[error("the backup did not include the database copy")]
    DatabaseMissingFromBackup,
    #[error("the backup store could not be used")]
    Store,
    // restauração (PR 3b)
    #[error("the backup store has no backups")]
    NoBackup,
    #[error("some backups in the store could not be read with this key")]
    BackupsUnreadable,
    #[error("the backup store has more than one latest backup; pick one")]
    SeveralTips,
    #[error("that backup version is not in the store")]
    UnknownVersion,
    #[error("that backup does not include the database")]
    BackupWithoutDatabase,
    #[error("that backup has files this version of the app does not know")]
    BackupHasUnknownFiles,
    #[error("the restore folder is not empty")]
    TargetNotEmpty,
    #[error("the restore folder could not be written")]
    TargetNotWritable,
    #[error("the restore folder is inside the backup store")]
    TargetInsideStore,
    #[error("the restore folder must be an absolute path")]
    TargetNotAbsolute,
    #[error("the backup data is damaged or missing from the store")]
    BackupDamaged,
    #[error("the backup store has backups from another key or version")]
    StoreFromOtherKeyOrVersion,
    #[error("that backup is not part of the one this installation accepted")]
    NotTheAcceptedBackup,
    #[error("another restore is already using this folder")]
    TargetBusy,
    #[error("the restore folder path must not contain `..`")]
    TargetNotPlain,
    #[error("the state file of this installation could not be read")]
    StateUnreadable,
    // troca do banco vivo (P44 (j), B3)
    #[error("a restore is already waiting for the app to restart")]
    SwapPending,
    #[error("the restored database is damaged or is not an Anchor database")]
    RestoredDatabaseInvalid,
    #[error("the restored database was made by a newer version of Anchor")]
    RestoredDatabaseTooNew,
    #[error("the pending restore could not be read")]
    SwapMarkerUnreadable,
    #[error("the pending restore could not be applied")]
    SwapApplyFailed,
    // comandos de backup/restauração (P44, PR de ponta a ponta)
    #[error("the backup folder path must be absolute")]
    StoreNotAbsolute,
    #[error("the backup folder path must not contain `..`")]
    StoreNotPlain,
    #[error("the backup folder must not overlap the Anchor data folder or the live database")]
    StoreOverlapsData,
    #[error("there is no restore waiting for the app to restart")]
    NoPendingRestore,
    // configuração local do destino do backup (ADR 0013 §4)
    #[error("the backup settings could not be read or saved")]
    ConfigUnavailable,
    // destino remoto (ADR 0013 §8; só `remote.rs` os produz; texto de tela é do PR de UI)
    #[error("the backup service said the backup does not fit in the quota")]
    StoreQuotaExceeded,
    // O `HubStore` junta 401, 403 e 410, e o provedor de token (arven) também cai aqui quando
    // recusa ou devolve um token/erro inválido: este código não diz quem recusou nem por quê.
    #[error("the backup service refused access")]
    StoreAccessDenied,
    #[error("the secure connection to the backup service was refused")]
    StoreSecureConnectionRefused,
    #[error("the backup service is not available")]
    StoreServiceUnavailable,
    #[error("the backup service refused an object as too large")]
    StoreObjectTooLarge,
    // `InvalidData` do `HubStore` tem várias causas (o hub recusou o objeto com 400, resposta
    // acima do teto, listagem malformada, token do provedor inválido ou acima do teto): o nome e o
    // texto não afirmam qual (achado I2 do security-auditor; nome provisório, do dono).
    #[error("the exchange with the backup service was invalid or refused")]
    StoreExchangeInvalid,
    #[error("the backup service could not be configured")]
    RemoteConfigInvalid,
    // conta remota do backup (ADR 0013 §4/§5, comandos da fatia 3)
    #[error("Disconnect the Anchor backup service before choosing a local backup folder.")]
    RemoteConnected,
    #[error("the backup device id could not be read or saved")]
    DeviceIdUnavailable,
    #[error("the backup operation was cancelled")]
    Cancelled,
    #[error("another backup account operation is already running")]
    AccountBusy,
    #[error("could not open the browser for the backup account sign-in")]
    AccountBrowser,
    #[error("could not listen for the backup account sign-in return")]
    AccountListener,
    #[error("the backup account sign-in was not completed in time")]
    AccountTimedOut,
    #[error("the backup account sign-in was cancelled")]
    AccountCancelled,
    #[error("the backup account sign-in was denied or the account cannot use the backup service")]
    AccountDenied,
    #[error("the backup service portal rejected the sign-in")]
    AccountRejected,
    #[error("the account approved in the browser is not the connected backup account")]
    AccountMismatch,
    #[error("the system keyring could not be read or written")]
    AccountKeyringUnavailable,
    #[error("the backup account sign-in service is not available")]
    AccountServiceUnavailable,
    #[error("the backup account sign-in exchange was invalid or refused")]
    AccountExchangeInvalid,
}

impl BackupError {
    /// Código estável que a tela usa para decidir (nunca o texto). Lista fechada: um teste confere
    /// que todas as variantes têm código próprio e único.
    pub(crate) fn code(&self) -> &'static str {
        match self {
            BackupError::Busy => "BACKUP_BUSY",
            BackupError::DatabaseTooLarge => "BACKUP_DATABASE_TOO_LARGE",
            BackupError::DatabaseCopy => "BACKUP_DATABASE_COPY",
            BackupError::DatabaseChangedDuringBackup => "BACKUP_DATABASE_CHANGED_DURING_BACKUP",
            BackupError::StoreHasOtherBackups => "BACKUP_STORE_HAS_OTHER_BACKUPS",
            BackupError::StoreStateMismatch => "BACKUP_STORE_STATE_MISMATCH",
            BackupError::DataFolderUnreadable => "BACKUP_DATA_FOLDER_UNREADABLE",
            BackupError::DatabaseMissingFromBackup => "BACKUP_DATABASE_MISSING_FROM_BACKUP",
            BackupError::Store => "BACKUP_STORE",
            BackupError::NoBackup => "BACKUP_NO_BACKUP",
            BackupError::BackupsUnreadable => "BACKUP_BACKUPS_UNREADABLE",
            BackupError::SeveralTips => "BACKUP_SEVERAL_TIPS",
            BackupError::UnknownVersion => "BACKUP_UNKNOWN_VERSION",
            BackupError::BackupWithoutDatabase => "BACKUP_WITHOUT_DATABASE",
            BackupError::BackupHasUnknownFiles => "BACKUP_HAS_UNKNOWN_FILES",
            BackupError::TargetNotEmpty => "BACKUP_TARGET_NOT_EMPTY",
            BackupError::TargetNotWritable => "BACKUP_TARGET_NOT_WRITABLE",
            BackupError::TargetInsideStore => "BACKUP_TARGET_INSIDE_STORE",
            BackupError::TargetNotAbsolute => "BACKUP_TARGET_NOT_ABSOLUTE",
            BackupError::BackupDamaged => "BACKUP_DAMAGED",
            BackupError::StoreFromOtherKeyOrVersion => "BACKUP_STORE_FROM_OTHER_KEY_OR_VERSION",
            BackupError::NotTheAcceptedBackup => "BACKUP_NOT_THE_ACCEPTED_BACKUP",
            BackupError::TargetBusy => "BACKUP_TARGET_BUSY",
            BackupError::TargetNotPlain => "BACKUP_TARGET_NOT_PLAIN",
            BackupError::StateUnreadable => "BACKUP_STATE_UNREADABLE",
            BackupError::SwapPending => "BACKUP_SWAP_PENDING",
            BackupError::RestoredDatabaseInvalid => "BACKUP_RESTORED_DATABASE_INVALID",
            BackupError::RestoredDatabaseTooNew => "BACKUP_RESTORED_DATABASE_TOO_NEW",
            BackupError::SwapMarkerUnreadable => "BACKUP_SWAP_MARKER_UNREADABLE",
            BackupError::SwapApplyFailed => "BACKUP_SWAP_APPLY_FAILED",
            BackupError::StoreNotAbsolute => "BACKUP_STORE_NOT_ABSOLUTE",
            BackupError::StoreNotPlain => "BACKUP_STORE_NOT_PLAIN",
            BackupError::StoreOverlapsData => "BACKUP_STORE_OVERLAPS_DATA",
            BackupError::NoPendingRestore => "BACKUP_NO_PENDING_RESTORE",
            BackupError::ConfigUnavailable => "BACKUP_CONFIG_UNAVAILABLE",
            BackupError::StoreQuotaExceeded => "BACKUP_STORE_QUOTA_EXCEEDED",
            BackupError::StoreAccessDenied => "BACKUP_STORE_ACCESS_DENIED",
            BackupError::StoreSecureConnectionRefused => "BACKUP_STORE_SECURE_CONNECTION_REFUSED",
            BackupError::StoreServiceUnavailable => "BACKUP_STORE_SERVICE_UNAVAILABLE",
            BackupError::StoreObjectTooLarge => "BACKUP_STORE_OBJECT_TOO_LARGE",
            BackupError::StoreExchangeInvalid => "BACKUP_STORE_EXCHANGE_INVALID",
            BackupError::RemoteConfigInvalid => "BACKUP_REMOTE_CONFIG_INVALID",
            BackupError::RemoteConnected => "BACKUP_REMOTE_CONNECTED",
            BackupError::DeviceIdUnavailable => "BACKUP_DEVICE_ID_UNAVAILABLE",
            BackupError::Cancelled => "BACKUP_CANCELLED",
            BackupError::AccountBusy => "BACKUP_ACCOUNT_BUSY",
            BackupError::AccountBrowser => "BACKUP_ACCOUNT_BROWSER",
            BackupError::AccountListener => "BACKUP_ACCOUNT_LISTENER",
            BackupError::AccountTimedOut => "BACKUP_ACCOUNT_TIMED_OUT",
            BackupError::AccountCancelled => "BACKUP_ACCOUNT_CANCELLED",
            BackupError::AccountDenied => "BACKUP_ACCOUNT_DENIED",
            BackupError::AccountRejected => "BACKUP_ACCOUNT_REJECTED",
            BackupError::AccountMismatch => "BACKUP_ACCOUNT_MISMATCH",
            BackupError::AccountKeyringUnavailable => "BACKUP_ACCOUNT_KEYRING_UNAVAILABLE",
            BackupError::AccountServiceUnavailable => "BACKUP_ACCOUNT_SERVICE_UNAVAILABLE",
            BackupError::AccountExchangeInvalid => "BACKUP_ACCOUNT_EXCHANGE_INVALID",
        }
    }
}

/// O que um backup que deu certo diz. Sem nome de arquivo: o nome original de um anexo antigo
/// pode estar no caminho (ADR 0011, item 5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupReport {
    /// Blobs novos enviados (os inalterados são reaproveitados).
    pub new_blobs: usize,
    /// `true` se nada mudou desde a ponta e nenhum manifest novo foi gravado.
    pub unchanged: bool,
    /// Quantos itens das pastas de anexo ficaram fora do backup.
    pub skipped_attachments: usize,
    /// Os motivos distintos (do arca), ordenados.
    pub skipped_reasons: Vec<&'static str>,
}

/// Onde mora o arquivo de estado do arca para este `data_dir` (destino local; o remoto usa
/// `destination::state_path_for`).
pub(crate) fn state_path_in(data_dir: &Path) -> PathBuf {
    data_dir.join(STATE_DIR).join("state.json")
}

/// Abre a loja em pasta (`DiskStore`) quando o chamador a pede. O fechamento roda dentro do
/// `backup`/`list_backups`/`restore_to_inner`/`prepare_swap` depois das checagens baratas: uma
/// recusa (sobreposição, troca pendente, pasta sem `manifest/`) não cria `blob/` numa pasta que
/// não existia. O destino remoto abre pelo provedor na fatia (ii).
pub(crate) fn open_disk(
    store_dir: &Path,
) -> impl FnOnce() -> Result<DiskStore, BackupError> + Send + 'static {
    let store_dir = store_dir.to_path_buf();
    move || DiskStore::open(&store_dir).map_err(|_| BackupError::Store)
}

/// A cópia do banco cabe num arquivo do arca? (`<= MAX_FILE_BYTES`). Pura.
pub(crate) fn check_db_copy_len(len: u64) -> Result<(), BackupError> {
    if len > MAX_FILE_BYTES {
        Err(BackupError::DatabaseTooLarge)
    } else {
        Ok(())
    }
}

/// Dos itens que o scan deixou de fora, os que estão nas pastas de anexo (a pasta exata ou
/// qualquer coisa dentro dela). O banco vivo e o resto de `data_dir` são ignorados. Pura.
pub(crate) fn attachment_warnings(skipped: &[Skipped]) -> Vec<&Skipped> {
    skipped
        .iter()
        .filter(|item| {
            item.path.split('/').next().is_some_and(|first| ATTACHMENT_FOLDERS.contains(&first))
        })
        .collect()
}

/// O filtro do scan do arca: só a cópia do banco e os arquivos de anexo (função sem captura).
fn accept_in_backup(relative: &str) -> bool {
    relative == COPY_FILE || is_attachment_file_path(relative)
}

/// Uma pasta de dados com backup em andamento neste processo. O `Drop` a libera.
struct BusyGuard(PathBuf);

fn busy_folders() -> &'static Mutex<HashSet<PathBuf>> {
    static FOLDERS: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
    FOLDERS.get_or_init(|| Mutex::new(HashSet::new()))
}

impl BusyGuard {
    /// A chave é o caminho canônico: `/a/x/../data` e `/a/data` são a mesma pasta. A trava vale
    /// só dentro do processo (duas janelas do app são dois processos; limite escrito no PENDING).
    fn acquire(data_dir: &Path) -> Result<BusyGuard, BackupError> {
        let key = fs::canonicalize(data_dir).unwrap_or_else(|_| data_dir.to_path_buf());
        let mut folders = busy_folders().lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if folders.insert(key.clone()) {
            Ok(BusyGuard(key))
        } else {
            Err(BackupError::Busy)
        }
    }
}

impl Drop for BusyGuard {
    fn drop(&mut self) {
        let mut folders = busy_folders().lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        folders.remove(&self.0);
    }
}

/// A pasta de preparo com o banco em claro. O `Drop` a apaga em qualquer saída (sucesso, erro ou
/// pânico). Uma queda do processo a deixa: o `backup` seguinte a apaga antes de começar.
struct CopyDir(Option<PathBuf>);

#[cfg(test)]
thread_local! {
    /// Costura de teste: quantas vezes o `discard_with_retry` da cópia rodou NESTA thread.
    pub(super) static COPY_DISCARDS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    /// Quando Some, troca o `fs::remove_dir_all` da limpeza da cópia (só teste).
    pub(super) static COPY_REMOVER: std::cell::RefCell<Option<fn(&Path) -> io::Result<()>>> =
        const { std::cell::RefCell::new(None) };
}

impl CopyDir {
    fn new(dir: PathBuf) -> Self {
        CopyDir(Some(dir))
    }

    /// Apaga a cópia com tentativas antes do `Drop` (P46, limite (d)): no Windows um handle ou um
    /// antivírus pode segurar o arquivo recém-escrito e o `remove_dir_all` imediato falha com o
    /// erro 32 (medido no preparo do restore, Sessão 505; no backup é hipótese). O `Drop` só é
    /// desarmado quando a pasta sai; se o orçamento acabar, ele tenta uma vez (em geral falha de
    /// novo; se o handle já soltou, apaga). Se ainda ficar, o próximo `backup` a apaga em
    /// `remove_leftover_copy` (uma tentativa só, que devolve erro em vez de ignorar).
    async fn discard_with_retry(mut self) {
        #[cfg(test)]
        COPY_DISCARDS.with(|count| count.set(count.get() + 1));
        let Some(dir) = self.0.clone() else {
            return;
        };
        let remove = |path: &Path| {
            #[cfg(test)]
            if let Some(remover) = COPY_REMOVER.with(|slot| *slot.borrow()) {
                return remover(path);
            }
            fs::remove_dir_all(path)
        };
        let removed = swap::remove_dir_with_retry(
            &dir,
            swap::REMOVE_DIR_RETRY_ATTEMPTS,
            swap::REMOVE_DIR_RETRY_PAUSE,
            remove,
        )
        .await;
        if removed {
            self.0 = None;
        }
    }
}

impl Drop for CopyDir {
    fn drop(&mut self) {
        if let Some(dir) = self.0.take() {
            let _ = fs::remove_dir_all(dir);
        }
    }
}

/// Cria a pasta já com 0700 (Unix) e SEM seguir nada: se houver arquivo ou link no lugar, falha
/// com `AlreadyExists`, em vez de seguir o link e gravar a cópia em claro noutro lugar.
fn make_private_dir(dir: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)
}

/// Apaga a sobra de uma queda (a cópia em claro de um backup que não terminou). Roda antes de
/// qualquer recusa: uma loja recusada não pode deixar a sobra para trás. Um link no lugar da
/// pasta é apagado como link (o alvo fica).
fn remove_leftover_copy(data_dir: &Path) -> Result<(), BackupError> {
    match fs::remove_dir_all(data_dir.join(COPY_DIR)) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(BackupError::DatabaseCopy),
    }
}

/// A pasta do estado não pode ser um link: o arca a seguiria e o estado (e a trava) morariam no
/// alvo. Ausente vale (o arca a cria).
fn check_state_folder(state_path: &Path) -> Result<(), BackupError> {
    let Some(folder) = state_path.parent() else {
        return Ok(());
    };
    match fs::symlink_metadata(folder) {
        Ok(meta) if meta.file_type().is_symlink() => Err(BackupError::Store),
        _ => Ok(()),
    }
}

fn is_regenerable(table: &str) -> bool {
    REGENERABLE_TABLES.iter().any(|name| name.eq_ignore_ascii_case(table))
        || table.eq_ignore_ascii_case(MANUAL_QUOTA_TABLE)
}

/// Alguma tabela aponta FK para uma das regeneráveis? Recusa antes de apagar: com
/// `ON DELETE CASCADE` numa FK futura, o `DELETE` apagaria linhas de outra tabela em silêncio.
async fn references_regenerable_table(db: &DatabaseConnection) -> Result<bool, BackupError> {
    let tables = db
        .query_all_raw(Statement::from_string(
            DbBackend::Sqlite,
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'".to_owned(),
        ))
        .await
        .map_err(|_| BackupError::DatabaseCopy)?;
    for row in &tables {
        let child: String = row.try_get_by("name").map_err(|_| BackupError::DatabaseCopy)?;
        let quoted = child.replace('"', "\"\"");
        let fks = db
            .query_all_raw(Statement::from_string(
                DbBackend::Sqlite,
                format!("PRAGMA foreign_key_list(\"{quoted}\")"),
            ))
            .await
            .map_err(|_| BackupError::DatabaseCopy)?;
        for fk in &fks {
            let parent: String = fk.try_get_by("table").map_err(|_| BackupError::DatabaseCopy)?;
            if is_regenerable(&parent) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Apaga as linhas das tabelas regeneráveis na cópia preparada e compacta o arquivo. O `DELETE`
/// sozinho não encolhe o SQLite e deixa os bytes antigos nas páginas livres; o `VACUUM` reescreve
/// a cópia sem elas. Falha fechada se uma tabela sumir, se outra tabela apontar FK para uma das
/// regeneráveis (inclusive com `ON DELETE CASCADE`), se um `DELETE` falhar ou se a compactação
/// falhar: a cópia é temporária e some no guard.
async fn strip_regenerable_rows(copy: &Path) -> Result<(), BackupError> {
    let url = format!("sqlite://{}?mode=rw", copy.display());
    let db = Database::connect(crate::db::sqlite_connect_options(url))
        .await
        .map_err(|_| BackupError::DatabaseCopy)?;
    let result = async {
        if references_regenerable_table(&db).await? {
            return Err(BackupError::DatabaseCopy);
        }
        for table in REGENERABLE_TABLES {
            db.execute_unprepared(&format!("DELETE FROM \"{table}\""))
                .await
                .map_err(|_| BackupError::DatabaseCopy)?;
        }
        db.execute_unprepared(&format!("DELETE FROM \"{MANUAL_QUOTA_TABLE}\" WHERE source <> 'manual'"))
            .await
            .map_err(|_| BackupError::DatabaseCopy)?;
        db.execute_unprepared("VACUUM").await.map_err(|_| BackupError::DatabaseCopy)?;
        Ok(())
    }
    .await;
    let close = db.close().await;
    result?;
    close.map_err(|_| BackupError::DatabaseCopy)?;
    Ok(())
}

/// Cria `anchor-backup-v1/` (0700 no Unix) e grava a cópia consistente do banco por
/// `VACUUM INTO ?` (caminho por parâmetro: um `'` no caminho quebraria o SQL literal; o destino
/// tem de não existir), já sem as linhas das tabelas regeneráveis. Devolve o guard e o caminho da
/// cópia.
async fn make_database_copy(db: &DatabaseConnection, data_dir: &Path) -> Result<(CopyDir, PathBuf), BackupError> {
    let dir = data_dir.join(COPY_DIR);
    make_private_dir(&dir).map_err(|_| BackupError::DatabaseCopy)?;
    let guard = CopyDir::new(dir.clone());
    let copy = dir.join("anchor.db");
    let prepared: Result<(), BackupError> = async {
        let target = copy.to_str().ok_or(BackupError::DatabaseCopy)?.to_owned();
        db.execute_raw(Statement::from_sql_and_values(DbBackend::Sqlite, "VACUUM INTO ?", [Value::from(target)]))
            .await
            .map_err(|_| BackupError::DatabaseCopy)?;
        strip_regenerable_rows(&copy).await?;
        Ok(())
    }
    .await;
    if let Err(error) = prepared {
        guard.discard_with_retry().await;
        return Err(error);
    }
    Ok((guard, copy))
}

/// SHA-256 de um arquivo, lido em fluxo (fora do executor assíncrono).
async fn sha256_of(path: PathBuf) -> Result<[u8; 32], BackupError> {
    tokio::task::spawn_blocking(move || -> io::Result<[u8; 32]> {
        let mut file = fs::File::open(path)?;
        let mut hasher = Sha256::new();
        io::copy(&mut file, &mut hasher)?;
        Ok(hasher.finalize().into())
    })
    .await
    .map_err(|_| BackupError::DatabaseCopy)?
    .map_err(|_| BackupError::DatabaseCopy)
}

/// A loja tem backups? Então só segue se esta instalação os aceitou: o estado deste destino
/// existe e a ponta é a que ele guarda. Sem estado, ou com outra ponta, outra instalação gravou
/// ali (ou a pessoa reinstalou), e um snapshot de banco novo cobriria o histórico bom. `adopt` libera.
async fn check_store_is_ours<S: BlobStore + Sync>(
    engine: &Engine<S>,
    state_path: &Path,
    adopt: bool,
    destination: &Destination,
) -> Result<(), BackupError> {
    let heads = engine
        .heads()
        .await
        .map_err(|error| engine_error_for(destination, error, store_error))?;
    if heads.tips.is_empty() && heads.rejected.is_empty() {
        return Ok(());
    }
    if adopt {
        return Ok(());
    }
    let accepted = DeviceState::load(state_path).map_err(store_error)?;
    match (accepted, heads.tips.as_slice()) {
        (Some(state), [tip]) if tip.id.hash == state.last_accepted.0 && heads.rejected.is_empty() => Ok(()),
        _ => Err(BackupError::StoreHasOtherBackups),
    }
}

/// Erro do arca sobre a loja ou o estado: o que diz "a loja não bate com o estado desta
/// instalação" (volta no tempo, estado corrompido, pontas que divergem, época mais nova). O
/// `adopt` só resolve quando o snapshot sem estado consegue ler a loja; loja de outra chave ou
/// com duas pontas não tem saída hoje (limites no PENDING P44). O resto é só "não consegui usar a loja".
fn store_error(error: EngineError) -> BackupError {
    match error {
        EngineError::Rollback
        | EngineError::CorruptState
        | EngineError::Diverged { .. }
        | EngineError::NeedsNewKey { .. } => BackupError::StoreStateMismatch,
        _ => BackupError::Store,
    }
}

/// Traduz um erro do `Engine` conforme o destino: no remoto, erro de armazenamento ganha o
/// código do serviço (ADR 0013 §8: cota, acesso, TLS, objeto grande, troca inválida, serviço
/// indisponível); no local vale o mapeador de sempre (`BackupError::Store`). Os dois lados usam
/// o mesmo fallback para o que não é erro de loja (estado, pasta, restauração).
fn engine_error_for(
    destination: &Destination,
    error: EngineError,
    fallback: fn(EngineError) -> BackupError,
) -> BackupError {
    match destination {
        Destination::Remote { .. } => remote::remote_engine_error(error, fallback),
        Destination::Local { .. } => fallback(error),
    }
}

/// O erro do snapshot: leitura de pasta que falha é "pasta ilegível"; o resto, a loja.
fn snapshot_error(error: EngineError) -> BackupError {
    if matches!(error, EngineError::Io(_)) {
        BackupError::DataFolderUnreadable
    } else {
        store_error(error)
    }
}

/// A cópia do banco está no manifest e com o sha do que foi copiado?
fn check_database_entry(manifest: &Manifest, copy_sha: [u8; 32]) -> Result<(), BackupError> {
    let entry = manifest
        .files
        .iter()
        .find(|file| file.class == Class::Vault && file.path == COPY_FILE)
        .ok_or(BackupError::DatabaseMissingFromBackup)?;
    if entry.sha256.0 == copy_sha {
        Ok(())
    } else {
        Err(BackupError::DatabaseChangedDuringBackup)
    }
}

fn paths_overlap(a: &Path, b: &Path) -> bool {
    a == b || a.starts_with(b) || b.starts_with(a)
}

/// A pasta da loja precisa ser absoluta e não pode ser igual, ancestral nem descendente de
/// `data_dir` nem do banco vivo (`db_path`): loja dentro da pasta varrida, cópia do banco dentro
/// da loja ou o alvo do restore dentro da loja. Compara o caminho resolvido (links e `..`),
/// inclusive quando a pasta ainda não existe, como `restore_to_inner` faz. Vale também para a
/// listagem. Não cobre bind mount com mesmo inode em caminho diferente.
pub(crate) fn check_store_location(
    data_dir: &Path,
    db_path: Option<&Path>,
    store_dir: &Path,
) -> Result<(), BackupError> {
    if store_dir.as_os_str().is_empty() || !store_dir.is_absolute() {
        return Err(BackupError::StoreNotAbsolute);
    }
    if store_dir.components().any(|part| matches!(part, std::path::Component::ParentDir)) {
        return Err(BackupError::StoreNotPlain);
    }
    let store = resolve_path(store_dir);
    if paths_overlap(&store, &resolve_path(data_dir)) {
        return Err(BackupError::StoreOverlapsData);
    }
    if let Some(db_path) = db_path {
        if paths_overlap(&store, &resolve_path(db_path)) {
            return Err(BackupError::StoreOverlapsData);
        }
    }
    Ok(())
}

/// Fotografa `data_dir` na loja do destino. `destination` fornece o estado (por destino; local
/// mantém `state.json`) e, no local, a pasta para recusar loja sobreposta; `open_store` só é
/// chamado depois das checagens baratas (uma recusa não cria `blob/` numa pasta nova). `adopt`
/// libera gravar sobre backups que esta instalação não aceitou.
pub(crate) async fn backup<S, F>(
    db: &DatabaseConnection,
    data_dir: &Path,
    db_path: &Path,
    destination: &Destination,
    open_store: F,
    key: &VaultKey,
    now_ms: u64,
    adopt: bool,
) -> Result<BackupReport, BackupError>
where
    S: BlobStore + Clone + Send + Sync,
    F: FnOnce() -> Result<S, BackupError> + Send,
{
    if let Some(store_dir) = destination.local_store_dir() {
        check_store_location(data_dir, Some(db_path), store_dir)?;
    }
    // a trava vem antes de qualquer await: dois backups na mesma pasta se pisariam na cópia
    let _busy = BusyGuard::acquire(data_dir)?;
    // uma troca preparada espera a próxima abertura; um snapshot agora avançaria o estado do arca
    // com o banco vivo ainda antigo (marcador/pasta ilegível recusa fechado, não segue)
    if swap::pending_swap(data_dir)? {
        return Err(BackupError::SwapPending);
    }
    let state_path = state_path_for(data_dir, &destination.id());
    remove_leftover_copy(data_dir)?;
    check_state_folder(&state_path)?;
    let engine = Engine::new(open_store()?, EpochKeys::derive(key, 0), DEVICE)
        .map_err(|_| BackupError::Store)?
        .with_scan_filter(Class::Vault, accept_in_backup);
    // `adopt` roda o snapshot sem o estado (para não ser barrado pelo guard do arca) e grava o
    // `DeviceState` novo só depois do sucesso; o estado antigo fica até o último passo.
    let engine = if adopt { engine } else { engine.with_state(state_path.as_path()) };
    // 1ª checagem: barata, recusa antes de gastar a cópia de um banco grande
    check_store_is_ours(&engine, &state_path, adopt, destination).await?;

    let (plain_copy, copy) = make_database_copy(db, data_dir).await?;
    let result: Result<BackupReport, BackupError> = async {
        let copy_len = fs::metadata(&copy).map_err(|_| BackupError::DatabaseCopy)?.len();
        check_db_copy_len(copy_len)?;
        let copy_sha = sha256_of(copy).await?;

        // 2ª checagem, colada no snapshot: a cópia leva segundos num banco grande, e outra instalação
        // pode ter gravado na loja nesse intervalo. A janela que sobra (entre esta leitura e a trava
        // do estado dentro do snapshot) só o arca fecha, com uma API de "pai esperado".
        check_store_is_ours(&engine, &state_path, adopt, destination).await?;

        let roots = Roots { vault: Some(data_dir.to_path_buf()), ..Roots::default() };
        let snapshot = engine
            .snapshot(&roots, now_ms)
            .await
            .map_err(|error| engine_error_for(destination, error, snapshot_error))?;
        let (new_blobs, unchanged, skipped, tip_id) = match snapshot {
            Snapshot::Created { id, manifest, new_blobs, skipped } => {
                check_database_entry(&manifest, copy_sha)?;
                (new_blobs, false, skipped, id)
            }
            Snapshot::Unchanged { head, skipped } => {
                let heads = engine
                    .heads()
                    .await
                    .map_err(|error| engine_error_for(destination, error, |_| BackupError::Store))?;
                let tip = heads.tips.iter().find(|tip| tip.id == head).ok_or(BackupError::Store)?;
                check_database_entry(&tip.manifest, copy_sha)?;
                (0, true, skipped, head)
            }
        };
        if adopt {
            DeviceState { key_epoch: 0, last_accepted: Hash32(tip_id.hash) }
                .save(&state_path)
                .map_err(|_| BackupError::Store)?;
        }

        let warnings = attachment_warnings(&skipped);
        let mut reasons: Vec<&'static str> = warnings.iter().map(|item| item.reason).collect();
        reasons.sort_unstable();
        reasons.dedup();
        Ok(BackupReport { new_blobs, unchanged, skipped_attachments: warnings.len(), skipped_reasons: reasons })
    }
    .await;
    plain_copy.discard_with_retry().await;
    result
}

/// Uma versão do backup que a pessoa pode escolher. Sem `Manifest` nem caminho de arquivo: o
/// `Debug` da classe vault não é redigido (ADR 0011).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupVersion {
    pub id: ObjectId,
    /// Milissegundos Unix (UTC) que o autor do manifest declarou; informação, não prova.
    pub created_at: u64,
    pub counter: u64,
    /// A versão tem `anchor-backup-v1/anchor.db`?
    pub has_database: bool,
    /// Ninguém a cita como base: é a mais nova de uma linha.
    pub is_tip: bool,
}

/// As versões legíveis (da mais nova para a mais velha) e quantas não se abriram com esta chave.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupList {
    pub versions: Vec<BackupVersion>,
    pub unreadable: usize,
}

/// O que uma restauração que deu certo diz.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreReport {
    pub id: ObjectId,
    pub created_at: u64,
    pub counter: u64,
    /// Arquivos gravados na pasta (o banco conta como 1).
    pub files: usize,
    /// Entradas que o arca deixou de gravar por nome enganoso.
    pub skipped_attachments: usize,
}

/// O que ignorar arquivos de época mais nova fez: os escolhidos que deixaram de bloquear e
/// quantos continuam bloqueando depois (inclusive os que voltaram por evicção do teto no arca).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct IgnoreOutcome {
    pub ignored: usize,
    pub blocking: usize,
}

fn ignore_outcome(found: &[ForeignEpoch], still: &[ForeignEpoch]) -> IgnoreOutcome {
    IgnoreOutcome {
        ignored: found.iter().filter(|ignored| !still.contains(ignored)).count(),
        blocking: still.len(),
    }
}

/// Pasta dos manifests dentro da loja em pasta (`DiskStore`): perguntar por ela não cria nada.
const MANIFEST_DIR: &str = "manifest";

/// Uma versão lida da loja: o manifest aberto fica aqui dentro e nunca sai por um tipo público.
struct Version {
    id: ObjectId,
    manifest: Manifest,
    is_tip: bool,
}

struct Loaded {
    versions: Vec<Version>,
    /// Manifests da época destas chaves que não abriram (chave errada ou loja danificada).
    rejected: usize,
}

/// O filtro da restauração: só o que o `backup` grava (a cópia do banco e os arquivos de anexo).
fn accept_entry(entry: &FileEntry) -> bool {
    entry.path == COPY_FILE || is_attachment_file_path(&entry.path)
}

fn has_database(manifest: &Manifest) -> bool {
    manifest.files.iter().any(|file| file.class == Class::Vault && file.path == COPY_FILE)
}

/// Entrada de outra classe ou fora do layout do anchor: uma versão futura do formato, ou um
/// manifest de outro programa. Restaurar "com sucesso" e perder o que o filtro descarta é pior
/// que recusar.
fn has_unknown_files(manifest: &Manifest) -> bool {
    manifest.files.iter().any(|file| file.class != Class::Vault || !accept_entry(file))
}

/// Os manifests que este cita (base e, numa fusão, as pontas incorporadas).
fn parents_of(manifest: &Manifest) -> Vec<[u8; 32]> {
    manifest.base_version.iter().chain(manifest.merged_from.iter()).map(|hash| hash.0).collect()
}

/// A versão é a aceita ou tem a aceita entre os seus ancestrais? (Uma loja que perdeu o manifest
/// mais novo deixa a ponta num ANCESTRAL do aceito: aí isto é falso.)
fn is_accepted_or_descends(versions: &[Version], chosen: &Version, accepted: [u8; 32]) -> bool {
    let mut pending = vec![chosen.id.hash];
    let mut seen: HashSet<[u8; 32]> = HashSet::new();
    while let Some(hash) = pending.pop() {
        if hash == accepted {
            return true;
        }
        if !seen.insert(hash) {
            continue;
        }
        if let Some(version) = versions.iter().find(|version| version.id.hash == hash) {
            pending.extend(parents_of(&version.manifest));
        }
    }
    false
}

/// Erro do `heads()` na restauração: "outra época" não tem saída por `adopt` (o texto do 3a
/// mandaria a pessoa para um caminho que não resolve).
fn heads_error(error: EngineError) -> BackupError {
    match error {
        EngineError::NeedsNewKey { .. } => BackupError::StoreFromOtherKeyOrVersion,
        // o que `heads()` lê fora da loja é o arquivo de ignorados, ao lado do estado
        EngineError::CorruptState | EngineError::Io(_) => BackupError::StateUnreadable,
        _ => BackupError::Store,
    }
}

/// Erro de `foreign_epochs`: o arquivo de ignorados ilegível é do estado, não da loja.
fn foreign_error(error: EngineError) -> BackupError {
    match error {
        EngineError::CorruptState | EngineError::Io(_) => BackupError::StateUnreadable,
        other => store_error(other),
    }
}

/// Erro do `restore` do arca. O desfazer do arca ignora as próprias falhas, então nenhum texto
/// aqui promete que a pasta ficou como estava.
fn restore_error(error: EngineError) -> BackupError {
    match error {
        EngineError::TargetNotEmpty => BackupError::TargetNotEmpty,
        // blob adulterado ou com bit rot (o hash não bate com o id), sumido, ou que não decifra
        EngineError::Store(StoreError::Corrupt)
        | EngineError::Integrity
        | EngineError::MissingObject
        | EngineError::Object(_) => BackupError::BackupDamaged,
        EngineError::Busy => BackupError::TargetBusy,
        EngineError::Io(_) | EngineError::LocalChanges | EngineError::ParentDirInRoot { .. } => {
            BackupError::TargetNotWritable
        }
        _ => BackupError::Store,
    }
}

/// O caminho com o ancestral que existe resolvido (links e `..`) e o resto acompanhando: serve
/// para comparar pastas que ainda não existem.
fn resolve_path(path: &Path) -> PathBuf {
    let mut rest: Vec<std::ffi::OsString> = Vec::new();
    let mut current = path.to_path_buf();
    loop {
        if let Ok(real) = fs::canonicalize(&current) {
            let mut resolved = real;
            for part in rest.iter().rev() {
                resolved.push(part);
            }
            return resolved;
        }
        let name = current.file_name().map(|name| name.to_os_string());
        let parent = current.parent().map(Path::to_path_buf);
        match (name, parent) {
            (Some(name), Some(parent)) => {
                rest.push(name);
                current = parent;
            }
            _ => return path.to_path_buf(),
        }
    }
}

/// `state_path` liga o engine ao estado do destino, ao lado do qual o arca guarda o que a pessoa
/// ignorou (ADR 0018 do arca). `heads` e `restore` não passam pela guarda de rollback.
fn open_engine<S: BlobStore + Sync>(
    store: S,
    key: &VaultKey,
    state_path: Option<&Path>,
) -> Result<Engine<S>, BackupError> {
    let engine = Engine::new(store, EpochKeys::derive(key, 0), DEVICE)
        .map_err(|_| BackupError::Store)?
        .with_entry_filter(Class::Vault, accept_entry);
    Ok(match state_path {
        Some(state_path) => engine.with_state(state_path),
        None => engine,
    })
}

/// As pontas da loja e os ancestrais delas (por `base_version` e `merged_from`), abertos pela
/// API pública do arca. Ancestral ausente, corrompido ou que não decifra só encerra aquele ramo;
/// erro de armazenamento (`Unavailable`, `QuotaExceeded`, ...) é erro (no remoto, falha de rede
/// não pode truncar a lista nem a ancestralidade em silêncio). Um lote em `OutOfMemory` (o
/// `HubStore` limita os bytes por `get_manifests`) relê o id com `get` individual, como o
/// `Engine::scan_manifests`.
async fn read_versions<S: BlobStore + Sync>(
    engine: &Engine<S>,
    store: &S,
    key: &VaultKey,
    destination: &Destination,
) -> Result<Loaded, BackupError> {
    let heads = engine.heads().await.map_err(|error| engine_error_for(destination, error, heads_error))?;
    let rejected = heads.rejected.len();
    let mut versions: Vec<Version> = heads
        .tips
        .into_iter()
        .map(|head| Version { id: head.id, manifest: head.manifest, is_tip: true })
        .collect();
    let keys = EpochKeys::derive(key, 0);
    let mut seen: HashSet<[u8; 32]> = versions.iter().map(|version| version.id.hash).collect();
    let mut pending: Vec<[u8; 32]> = versions.iter().flat_map(|version| parents_of(&version.manifest)).collect();
    let limit = store.manifest_batch_limit().clamp(1, MAX_BATCH_IDS);
    while !pending.is_empty() {
        let mut ids = Vec::new();
        while ids.len() < limit {
            let Some(hash) = pending.pop() else { break };
            if !seen.insert(hash) {
                continue;
            }
            ids.push(ObjectId { kind: ObjectKind::Manifest, hash });
        }
        if ids.is_empty() {
            continue;
        }
        let results = store.get_manifests(&ids).await;
        if results.len() != ids.len() {
            let error = EngineError::Store(StoreError::Unavailable(io::ErrorKind::Other));
            return Err(engine_error_for(destination, error, store_error));
        }
        for (id, result) in ids.into_iter().zip(results) {
            let result = match result {
                Err(StoreError::Unavailable(io::ErrorKind::OutOfMemory | io::ErrorKind::TimedOut)) => store.get(&id).await,
                other => other,
            };
            let bytes = match result {
                Ok(Some(bytes)) => bytes,
                Ok(None) | Err(StoreError::Corrupt) => continue,
                Err(error) => {
                    return Err(engine_error_for(destination, EngineError::Store(error), store_error))
                }
            };
            if ObjectId::of(id.kind, &bytes) != id {
                continue;
            }
            let Ok(manifest) = Manifest::open(&keys, &bytes) else {
                continue;
            };
            pending.extend(parents_of(&manifest));
            versions.push(Version { id, manifest, is_tip: false });
        }
    }
    Ok(Loaded { versions, rejected })
}

/// Lista as versões do backup em `destination` (pontas e ancestrais por `base_version`), da mais
/// nova para a mais velha. No destino local, uma pasta sem loja devolve lista vazia e não cria
/// nada (a sonda roda antes de `open_store`); no remoto, loja vazia devolve lista vazia e falha de
/// inspeção é erro, nunca lista vazia.
pub(crate) async fn list_backups<S, F>(
    destination: &Destination,
    open_store: F,
    key: &VaultKey,
    data_dir: &Path,
) -> Result<BackupList, BackupError>
where
    S: BlobStore + Clone + Send + Sync,
    F: FnOnce() -> Result<S, BackupError> + Send,
{
    if let Some(store_dir) = destination.local_store_dir() {
        if !store_dir.join(MANIFEST_DIR).is_dir() {
            return Ok(BackupList { versions: Vec::new(), unreadable: 0 });
        }
    }
    let store = open_store()?;
    let state_path = state_path_for(data_dir, &destination.id());
    let engine = open_engine(store.clone(), key, Some(&state_path))?;
    let loaded = read_versions(&engine, &store, key, destination).await?;
    let mut versions: Vec<BackupVersion> = loaded
        .versions
        .iter()
        .map(|version| BackupVersion {
            id: version.id,
            created_at: version.manifest.created_at,
            counter: version.manifest.counter,
            has_database: has_database(&version.manifest),
            is_tip: version.is_tip,
        })
        .collect();
    versions.sort_by(|a, b| b.counter.cmp(&a.counter).then(b.id.hash.cmp(&a.id.hash)));
    Ok(BackupList { versions, unreadable: loaded.rejected })
}

/// Os manifests de época de chave maior que a do app e ainda não ignorados (P44 (k)). Só lê.
pub(crate) async fn foreign_backups<S, F>(
    destination: &Destination,
    open_store: F,
    key: &VaultKey,
    data_dir: &Path,
) -> Result<Vec<ForeignEpoch>, BackupError>
where
    S: BlobStore + Clone + Send + Sync,
    F: FnOnce() -> Result<S, BackupError> + Send,
{
    if let Some(store_dir) = destination.local_store_dir() {
        if !store_dir.join(MANIFEST_DIR).is_dir() {
            return Ok(Vec::new());
        }
    }
    let state_path = state_path_for(data_dir, &destination.id());
    let engine = open_engine(open_store()?, key, Some(&state_path))?;
    engine.foreign_epochs().await.map_err(|error| engine_error_for(destination, error, foreign_error))
}

/// Ignora, dos `chosen` que a pessoa viu, os que ainda estão pendentes. Nada é apagado da loja.
/// Devolve quantos escolhidos deixaram de bloquear e quantos ainda bloqueiam depois; o arca
/// guarda os 4096 reconhecimentos mais recentes (acima disso, o mais antigo volta a bloquear).
pub(crate) async fn ignore_foreign_backups<S, F>(
    destination: &Destination,
    open_store: F,
    key: &VaultKey,
    data_dir: &Path,
    chosen: &[ForeignEpoch],
) -> Result<IgnoreOutcome, BackupError>
where
    S: BlobStore + Clone + Send + Sync,
    F: FnOnce() -> Result<S, BackupError> + Send,
{
    // a mesma trava do backup, antes de qualquer await
    let _busy = BusyGuard::acquire(data_dir)?;
    if let Some(store_dir) = destination.local_store_dir() {
        if !store_dir.join(MANIFEST_DIR).is_dir() {
            return Ok(IgnoreOutcome { ignored: 0, blocking: 0 });
        }
    }
    let state_path = state_path_for(data_dir, &destination.id());
    check_state_folder(&state_path)?;
    let engine = open_engine(open_store()?, key, Some(&state_path))?;
    let failed = |error| engine_error_for(destination, error, foreign_error);
    let pending_before = engine.foreign_epochs().await.map_err(failed)?;
    let mut found = pending_before.clone();
    found.retain(|pending| chosen.contains(pending));
    if found.is_empty() {
        return Ok(IgnoreOutcome { ignored: 0, blocking: pending_before.len() });
    }
    engine.acknowledge_foreign(&found).await.map_err(|error| match error {
        EngineError::Busy => BackupError::Busy,
        other => engine_error_for(destination, other, foreign_error),
    })?;
    let still = engine.foreign_epochs().await.map_err(failed)?;
    Ok(ignore_outcome(&found, &still))
}

/// Restaura uma versão do backup em `target` (inexistente ou vazia, caminho absoluto, fora da
/// loja). Sem `id`: só vale se há uma ponta, nenhuma versão ilegível e a ponta tem o banco.
/// `state_path`: o arquivo de estado é lido sempre que informado (estado ilegível recusa com
/// `StateUnreadable`; com `id` ele é lido só para a ancestralidade devolvida a
/// `restore_to_inner`/`swap`). Sem `id`, se o arquivo de estado existe, a ponta tem de ser a
/// que esta instalação aceitou ou ter essa entre os ancestrais; a loja que perdeu o manifest
/// mais novo não passa. Com `id` a pessoa escolheu pela lista (inclusive uma versão mais velha).
///
/// **Nunca passe `id` sem a pessoa ter escolhido uma versão:** o "mais recente" é `None`. Um
/// `Some(lista[0].id)` pula a regra do estado, a de versões ilegíveis e a de várias pontas.
///
/// **O `anchor.db` restaurado é entrada não confiável.** O sha que o arca confere prova que os
/// bytes são os que o autor do manifest declarou, não que vieram do `VACUUM INTO` deste app:
/// quem tem a mesma `VaultKey` em outro contexto (P44 (f), aberto) sela um manifest válido com
/// um SQLite arbitrário. Quem o abre para trocar o banco vivo (`swap::prepare_swap`) valida
/// `integrity_check`, `seaql_migrations` e aplica as migrations na cópia de preparo
/// (`mode=rw` nela, `trusted_schema=OFF` em todo o pool).
///
/// Limites conhecidos: o alvo dentro de `data_dir` não é recusado (o `backup` seguinte apagaria
/// `anchor-backup-v1/`); gêmeos de fusão não aparecem na lista; um ancestral ausente/corrompido/que
/// não decifra some da lista sem ser contado (erro de armazenamento — `Unavailable`/`QuotaExceeded`
/// — agora falha a lista e a restauração inteira, também no local); `DiskStore::open` cria `blob/`
/// numa loja que só tinha `manifest/`.
pub(crate) async fn restore_to<S, F>(
    destination: &Destination,
    open_store: F,
    key: &VaultKey,
    target: &Path,
    id: Option<ObjectId>,
    state_path: Option<&Path>,
) -> Result<RestoreReport, BackupError>
where
    S: BlobStore + Clone + Send + Sync,
    F: FnOnce() -> Result<S, BackupError> + Send,
{
    restore_to_inner(destination, open_store, key, target, id, state_path).await.map(|(report, _, _)| report)
}

/// `restore_to` mais o estado lido e se a versão escolhida é a aceita ou desce dela (o `swap`
/// usa isso para decidir o `DeviceState` depois da troca do banco vivo). O `state_path` vem do
/// destino (`destination::state_path_for`); `None` não consulta estado.
pub(crate) async fn restore_to_inner<S, F>(
    destination: &Destination,
    open_store: F,
    key: &VaultKey,
    target: &Path,
    id: Option<ObjectId>,
    state_path: Option<&Path>,
) -> Result<(RestoreReport, Option<DeviceState>, bool), BackupError>
where
    S: BlobStore + Clone + Send + Sync,
    F: FnOnce() -> Result<S, BackupError> + Send,
{
    if !target.is_absolute() {
        return Err(BackupError::TargetNotAbsolute);
    }
    if target.components().any(|part| matches!(part, std::path::Component::ParentDir)) {
        return Err(BackupError::TargetNotPlain);
    }
    let target_real = resolve_path(target);
    if let Some(store_dir) = destination.local_store_dir() {
        if target_real.starts_with(resolve_path(store_dir)) {
            return Err(BackupError::TargetInsideStore);
        }
    }
    // a trava vem antes de qualquer await: duas restaurações na mesma pasta se pisariam
    let _busy = BusyGuard::acquire(&target_real).map_err(|_| BackupError::TargetBusy)?;
    // No destino local, pasta sem `manifest/` é `NoBackup` antes de abrir (não cria `blob/`); no
    // remoto, abrir e listar é o que diz (lista vazia = `NoBackup`; erro de inspeção propaga).
    if let Some(store_dir) = destination.local_store_dir() {
        if !store_dir.join(MANIFEST_DIR).is_dir() {
            return Err(BackupError::NoBackup);
        }
    }

    let store = open_store()?;
    let engine = open_engine(store.clone(), key, state_path)?;
    let loaded = read_versions(&engine, &store, key, destination).await?;
    if loaded.versions.is_empty() {
        return Err(if loaded.rejected > 0 { BackupError::BackupsUnreadable } else { BackupError::NoBackup });
    }
    let chosen: &Version = match id {
        Some(id) => loaded.versions.iter().find(|version| version.id == id).ok_or(BackupError::UnknownVersion)?,
        None => {
            if loaded.rejected > 0 {
                return Err(BackupError::BackupsUnreadable);
            }
            let tips: Vec<&Version> = loaded.versions.iter().filter(|version| version.is_tip).collect();
            match tips.as_slice() {
                [only] => *only,
                [] => return Err(BackupError::NoBackup),
                _ => return Err(BackupError::SeveralTips),
            }
        }
    };
    let accepted = match state_path {
        Some(state_path) => DeviceState::load(state_path).map_err(|_| BackupError::StateUnreadable)?,
        None => None,
    };
    let descends = accepted
        .is_some_and(|state| is_accepted_or_descends(&loaded.versions, chosen, state.last_accepted.0));
    if id.is_none() && accepted.is_some() && !descends {
        return Err(BackupError::NotTheAcceptedBackup);
    }
    if has_unknown_files(&chosen.manifest) {
        return Err(BackupError::BackupHasUnknownFiles);
    }
    if !has_database(&chosen.manifest) {
        return Err(BackupError::BackupWithoutDatabase);
    }

    // o caminho resolvido (o mesmo que foi conferido contra a loja), não o que a pessoa digitou
    let roots = Roots { vault: Some(target_real), ..Roots::default() };
    let restored = engine
        .restore(&chosen.id, &roots)
        .await
        .map_err(|error| engine_error_for(destination, error, restore_error))?;
    let report = RestoreReport {
        id: chosen.id,
        created_at: chosen.manifest.created_at,
        counter: chosen.manifest.counter,
        files: restored.files,
        skipped_attachments: restored.skipped,
    };
    Ok((report, accepted, descends))
}

pub(crate) use swap::{apply_pending_swap, pending_swap, prepare_swap, verify_pending_swap, SwapApplied};

pub(crate) mod account;
pub(crate) mod config;
pub(crate) mod data_remote;
pub(crate) mod destination;
pub(crate) mod key;
pub(crate) mod key_flow;
pub(crate) mod key_remote;
pub(crate) mod manifest_cache;
pub(crate) mod operation;
pub(crate) mod portal;
pub(crate) mod portal_login;
pub(crate) mod remote;
pub(crate) mod swap;

#[cfg(test)]
mod account_tests;
#[cfg(test)]
mod config_tests;
#[cfg(test)]
mod data_remote_tests;
#[cfg(test)]
mod destination_tests;
#[cfg(test)]
mod foreign_tests;
#[cfg(test)]
mod gateway_tests;
#[cfg(test)]
mod generic_tests;
#[cfg(test)]
mod hub_roundtrip_tests;
#[cfg(test)]
mod key_flow_tests;
#[cfg(test)]
mod manifest_cache_tests;
#[cfg(test)]
mod operation_tests;
#[cfg(test)]
mod key_remote_tests;
#[cfg(test)]
mod key_tests;
#[cfg(test)]
mod portal_login_tests;
#[cfg(test)]
mod portal_tests;
#[cfg(test)]
mod remote_key_tests;
#[cfg(test)]
mod remote_tests;
#[cfg(test)]
mod swap_tests;
#[cfg(test)]
mod tests;
