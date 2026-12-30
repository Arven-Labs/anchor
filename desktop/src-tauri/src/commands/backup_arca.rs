// P44 — comandos Tauri do backup cifrado sobre o arca (ADR 0011/0012). Camada fina: resolvem
// `data_dir`, o banco vivo e o keyring do sistema, validam o caminho da loja e chamam
// `backup_arca::{backup, list_backups, prepare_swap, pending_swap, verify_pending_swap}`. Registrados no
// `generate_handler!` e **guardados pelo módulo `backup`** (ADR 0009): desligado, nenhum deles faz
// nada, nem toca no keyring. A restauração só prepara e deixa o marcador; a troca do banco vivo roda
// na próxima abertura (`lib.rs`, `apply_pending_swap`), e `restart_after_restore` só reinicia com o
// marcador legível e o conteúdo do preparo validado.
use std::path::{Path, PathBuf};

use arca_core::engine::ForeignEpoch;
use arca_core::object::ObjectId;
use arca_core::VaultKey;
use sea_orm::DatabaseConnection;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager, State};

use crate::backup_arca::config::{self, BackupConfig};
use crate::backup_arca::destination::Destination;
use crate::backup_arca::key::{load_required, KeyError, KeyringStore};
use crate::backup_arca::manifest_cache;
use crate::backup_arca::{self, BackupError};
use crate::error::AppError;

/// ADR 0009: com o módulo Backup desligado nenhum dos comandos faz nada. A guarda fica no comando
/// (a borda), como em `commands/backup_key.rs`, e é a PRIMEIRA instrução de cada um (o vigia de
/// `boundary_tests.rs` confere).
async fn require_backup(db: &DatabaseConnection) -> Result<(), AppError> {
    crate::modules::require_enabled(db, crate::modules::Module::Backup).await
}

impl From<BackupError> for AppError {
    fn from(err: BackupError) -> AppError {
        AppError::Backup { code: err.code(), message: err.to_string() }
    }
}

/// A mesma raiz que `commands/backup_key.rs` usa e que o `lib.rs` passa ao `apply_pending_swap`
/// (em release é `app_data_dir()`, criado pelo `setup` via `db::resolve_database_path`). Falha vira
/// `StateUnreadable`, nunca um erro de I/O solto. Em debug/`ANCHOR_DB_PATH` o `app_data_dir` pode
/// não existir ainda; o comando não o cria em silêncio (o scan do arca recusa raiz ausente de
/// propósito, para não mascarar volume desmontado): falha com `BACKUP_DATABASE_COPY` /
/// `BACKUP_SWAP_APPLY_FAILED` até a pasta existir. O E2E prepara o `app_data_dir` no spec.
pub(super) fn data_dir(app: &AppHandle) -> Result<PathBuf, KeyError> {
    app.path().app_data_dir().map_err(|_| KeyError::StateUnreadable)
}

/// Onde ficam os manifests já baixados da loja remota; sem pasta de cache, `None` (sem cache).
pub(super) fn manifest_cache_dir(app: &AppHandle) -> Option<PathBuf> {
    app.path().app_cache_dir().ok().map(|dir| manifest_cache::root(&dir))
}

/// O banco vivo pelo mesmo resolvedor do `setup` (`lib.rs`): o marcador guarda este caminho
/// resolvido e o `apply_pending_swap` recusa se ele mudar entre preparar e reiniciar. Limite:
/// `resolve_database_path` cria a pasta do banco em release/`ANCHOR_DB_PATH` (efeito colateral
/// herdado; `list_encrypted_backups` só o chama para validar sobreposição de pasta).
pub(super) fn live_db_path(app: &AppHandle) -> PathBuf {
    crate::db::resolve_database_path(app)
}

/// Lê a chave do keyring no worker de bloqueio (um prompt de desbloqueio não pode travar o
/// runtime). Pânico no worker vira `KEYRING_UNAVAILABLE`, nunca chave ausente ou outro palpite.
pub(super) async fn load_key_blocking() -> Result<VaultKey, AppError> {
    tokio::task::spawn_blocking(|| load_required(&KeyringStore))
        .await
        .map_err(|_| AppError::from(KeyError::KeyringUnavailable))?
        .map_err(AppError::from)
}

pub(super) fn now_ms() -> u64 {
    chrono::Utc::now().timestamp_millis().max(0) as u64
}

/// Lê a config local e revalida a pasta salva contra `data_dir`/banco a cada leitura: o arquivo
/// pode ter sido editado por fora, então o caminho não vira confiança. Ausente é `Ok(None)`. O
/// `BackupConfig::Remote` já é validado no próprio `config::load` (forma canônica do `account_id`),
/// e o id de destino deriva da URL fixa do código (`GATEWAY_URL`) + essa conta.
fn load_backup_config(data: &Path, db_path: &Path) -> Result<Option<BackupConfig>, BackupError> {
    let config = config::load(data)?;
    if let Some(BackupConfig::Local { store_dir }) = &config {
        backup_arca::check_store_location(data, Some(db_path), Path::new(store_dir))?;
    }
    Ok(config)
}

/// Valida o caminho (absoluto, sem `..`, sem sobrepor `data_dir`/banco), recusa trocar a pasta
/// com um restore preparado (`SwapPending`) e só então grava a config. `config::lock()` segura a
/// leitura da config e a gravação (o login e a desconexão também o tomam); o comando `save_backup_folder`
/// toma `RemoteAccount::try_begin()` (o mesmo portão de login/desconexão). Limite: o marcador de
/// `pending_swap` (restore) e outra instância do app não compartilham essa trava. Arquivo de
/// config corrompido (regular) continua sendo substituído, como antes (é o que o E2E exercita);
/// `config::save` segue recusando alvo que não é arquivo regular.
fn save_backup_folder_in(data: &Path, db_path: &Path, store_dir: &str) -> Result<(), BackupError> {
    let _guard = config::lock();
    if let Ok(Some(BackupConfig::Remote { .. })) = config::load(data) {
        return Err(BackupError::RemoteConnected);
    }
    backup_arca::check_store_location(data, Some(db_path), Path::new(store_dir))?;
    if backup_arca::pending_swap(data)? {
        return Err(BackupError::SwapPending);
    }
    let config = BackupConfig::local(store_dir)?;
    config::save(data, &config)
}

#[tauri::command]
pub async fn get_backup_config(
    app: AppHandle,
    db: State<'_, DatabaseConnection>,
) -> Result<Option<BackupConfig>, AppError> {
    require_backup(db.inner()).await?;
    let data = data_dir(&app)?;
    let db_path = live_db_path(&app);
    load_backup_config(&data, &db_path).map_err(AppError::from)
}

#[tauri::command]
pub async fn save_backup_folder(
    app: AppHandle,
    db: State<'_, DatabaseConnection>,
    store_dir: String,
) -> Result<(), AppError> {
    require_backup(db.inner()).await?;
    let account = app.state::<crate::backup_arca::account::RemoteAccount>();
    let _ticket = account.try_begin()?;
    let data = data_dir(&app)?;
    let db_path = live_db_path(&app);
    let outcome = save_backup_folder_in(&data, &db_path, &store_dir);
    if outcome.is_ok() {
        account.forget_hub();
    }
    outcome.map_err(AppError::from)
}

#[derive(Debug, Serialize)]
pub struct BackupRunView {
    pub new_blobs: usize,
    pub unchanged: bool,
    pub skipped_attachments: usize,
    pub skipped_reasons: Vec<&'static str>,
}

#[derive(Debug, Serialize)]
pub struct BackupVersionView {
    pub id: String,
    pub created_at: u64,
    pub counter: u64,
    pub has_database: bool,
    pub is_tip: bool,
}

#[derive(Debug, Serialize)]
pub struct BackupListView {
    pub versions: Vec<BackupVersionView>,
    pub unreadable: usize,
}

#[derive(Debug, Serialize)]
pub struct RestorePreparedView {
    pub id: String,
    pub created_at: u64,
    pub counter: u64,
    pub files: usize,
    pub skipped_attachments: usize,
}

#[tauri::command]
pub async fn run_encrypted_backup(
    app: AppHandle,
    db: State<'_, DatabaseConnection>,
    store_dir: String,
) -> Result<BackupRunView, AppError> {
    require_backup(db.inner()).await?;
    let data = data_dir(&app)?;
    let db_path = live_db_path(&app);
    let store = PathBuf::from(store_dir);
    let destination = Destination::Local { store_dir: store.clone() };
    backup_arca::check_store_location(&data, Some(&db_path), &store)?;
    let key = load_key_blocking().await?;
    let report =
        backup_arca::backup(db.inner(), &data, &db_path, &destination, backup_arca::open_disk(&store), &key, now_ms(), false)
            .await?;
    Ok(BackupRunView {
        new_blobs: report.new_blobs,
        unchanged: report.unchanged,
        skipped_attachments: report.skipped_attachments,
        skipped_reasons: report.skipped_reasons,
    })
}

#[tauri::command]
pub async fn list_encrypted_backups(
    app: AppHandle,
    db: State<'_, DatabaseConnection>,
    store_dir: String,
) -> Result<BackupListView, AppError> {
    require_backup(db.inner()).await?;
    let data = data_dir(&app)?;
    let db_path = live_db_path(&app);
    let store = PathBuf::from(store_dir);
    let destination = Destination::Local { store_dir: store.clone() };
    backup_arca::check_store_location(&data, Some(&db_path), &store)?;
    let key = load_key_blocking().await?;
    let list = backup_arca::list_backups(&destination, backup_arca::open_disk(&store), &key, &data).await?;
    Ok(BackupListView {
        versions: list
            .versions
            .into_iter()
            .map(|version| BackupVersionView {
                id: version.id.to_string(),
                created_at: version.created_at,
                counter: version.counter,
                has_database: version.has_database,
                is_tip: version.is_tip,
            })
            .collect(),
        unreadable: list.unreadable,
    })
}

#[tauri::command]
pub async fn restore_encrypted_backup(
    app: AppHandle,
    db: State<'_, DatabaseConnection>,
    store_dir: String,
    id: String,
) -> Result<RestorePreparedView, AppError> {
    require_backup(db.inner()).await?;
    let data = data_dir(&app)?;
    let db_path = live_db_path(&app);
    let store = PathBuf::from(store_dir);
    let destination = Destination::Local { store_dir: store.clone() };
    backup_arca::check_store_location(&data, Some(&db_path), &store)?;
    let version: ObjectId = id.parse().map_err(|_| BackupError::UnknownVersion)?;
    let key = load_key_blocking().await?;
    let report = backup_arca::prepare_swap(&destination, &data, &db_path, backup_arca::open_disk(&store), &key, Some(version)).await?;
    Ok(RestorePreparedView {
        id: report.id.to_string(),
        created_at: report.created_at,
        counter: report.counter,
        files: report.files,
        skipped_attachments: report.skipped_attachments,
    })
}

#[tauri::command]
pub async fn encrypted_restore_pending(
    app: AppHandle,
    db: State<'_, DatabaseConnection>,
) -> Result<bool, AppError> {
    require_backup(db.inner()).await?;
    let data = data_dir(&app)?;
    Ok(backup_arca::pending_swap(&data)?)
}

/// Um manifest de época de chave maior que a do app (P44 (k)), como a tela o mostra e o devolve.
#[derive(Debug, Serialize, Deserialize)]
pub struct ForeignBackupView {
    pub epoch: u32,
    pub id: String,
}

pub(super) fn foreign_views(found: Vec<ForeignEpoch>) -> Vec<ForeignBackupView> {
    found.into_iter().map(|found| ForeignBackupView { epoch: found.epoch, id: found.id.to_string() }).collect()
}

pub(super) fn foreign_chosen(files: Vec<ForeignBackupView>) -> Result<Vec<ForeignEpoch>, BackupError> {
    files
        .into_iter()
        .map(|file| {
            let id: ObjectId = file.id.parse().map_err(|_| BackupError::UnknownVersion)?;
            Ok(ForeignEpoch { epoch: file.epoch, id })
        })
        .collect()
}

#[tauri::command]
pub async fn list_foreign_encrypted_backups(
    app: AppHandle,
    db: State<'_, DatabaseConnection>,
    store_dir: String,
) -> Result<Vec<ForeignBackupView>, AppError> {
    require_backup(db.inner()).await?;
    let data = data_dir(&app)?;
    let db_path = live_db_path(&app);
    let store = PathBuf::from(store_dir);
    let destination = Destination::Local { store_dir: store.clone() };
    backup_arca::check_store_location(&data, Some(&db_path), &store)?;
    let key = load_key_blocking().await?;
    let found = backup_arca::foreign_backups(&destination, backup_arca::open_disk(&store), &key, &data).await?;
    Ok(foreign_views(found))
}

#[tauri::command]
pub async fn ignore_foreign_encrypted_backups(
    app: AppHandle,
    db: State<'_, DatabaseConnection>,
    store_dir: String,
    files: Vec<ForeignBackupView>,
) -> Result<backup_arca::IgnoreOutcome, AppError> {
    require_backup(db.inner()).await?;
    let data = data_dir(&app)?;
    let db_path = live_db_path(&app);
    let store = PathBuf::from(store_dir);
    let destination = Destination::Local { store_dir: store.clone() };
    backup_arca::check_store_location(&data, Some(&db_path), &store)?;
    let chosen = foreign_chosen(files)?;
    let key = load_key_blocking().await?;
    let ignored =
        backup_arca::ignore_foreign_backups(&destination, backup_arca::open_disk(&store), &key, &data, &chosen).await?;
    Ok(ignored)
}

/// Só reinicia quando o marcador existe E o preparo passa na checagem só-leitura de
/// `verify_pending_swap` (a mesma de `apply_pending_swap`: `db_path`, estado, hash do banco
/// preparado/vivo, sidecars e digests dos anexos): marcador corrompido, preparo apagado/trocado
/// ou destinado a outro banco recusa sem reiniciar. A abertura refaz a checagem sob a trava e
/// aplica; erro persistente no `apply_pending_swap` depois dela (ex.: falha de I/O no meio da
/// troca) e fechar o app sem o restart continuam limites conhecidos (PENDING P44).
#[tauri::command]
pub async fn restart_after_restore(
    app: AppHandle,
    db: State<'_, DatabaseConnection>,
) -> Result<(), AppError> {
    require_backup(db.inner()).await?;
    let data = data_dir(&app)?;
    let db_path = live_db_path(&app);
    if !backup_arca::verify_pending_swap(&data, &db_path)? {
        return Err(AppError::from(BackupError::NoPendingRestore));
    }
    app.restart()
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    use rand::{rngs::OsRng, RngCore};

    use super::{load_backup_config, require_backup, save_backup_folder_in};
    use crate::backup_arca::config::BackupConfig;
    use crate::backup_arca::BackupError;
    use crate::error::AppError;
    use crate::modules::{is_enabled, set_enabled, Module};
    use crate::test_support::memory_db;

    // O que a tela recebe é o que ela devolve para ignorar.
    #[test]
    fn a_listed_foreign_backup_round_trips_and_a_bad_id_is_refused() {
        let found = vec![arca_core::engine::ForeignEpoch {
            epoch: 3,
            id: arca_core::object::ObjectId::of(arca_core::object::ObjectKind::Manifest, b"forged"),
        }];

        assert_eq!(super::foreign_chosen(super::foreign_views(found.clone())), Ok(found));
        let bad = super::ForeignBackupView { epoch: 1, id: "manifest/zz".into() };
        assert_eq!(super::foreign_chosen(vec![bad]), Err(BackupError::UnknownVersion));
    }

    // Lê os arquivos REAIS do crate: a prova é de texto (que o registro existe), não de execução.
    const LIB: &str = include_str!("../lib.rs");
    const THIS_FILE: &str = include_str!("backup_arca.rs");
    const COMMANDS: [&str; 9] = [
        "list_foreign_encrypted_backups",
        "ignore_foreign_encrypted_backups",
        "get_backup_config",
        "save_backup_folder",
        "run_encrypted_backup",
        "list_encrypted_backups",
        "restore_encrypted_backup",
        "encrypted_restore_pending",
        "restart_after_restore",
    ];

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!("anchor_backup_cmd_test_{:08x}", OsRng.next_u32()));
            fs::create_dir_all(&root).expect("create temp dir");
            TempDir(root)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn marker_json() -> String {
        format!(
            r#"{{"version":2,"destination":"local","restored_id":"{}","db_sha256":"{}","db_path":"/tmp/anchor.db","expected_state":null,"state_after":null,"asset_attachments":null,"thesis_attachments":null}}"#,
            "00".repeat(32),
            "00".repeat(32)
        )
    }

    fn without_line_comments(source: &str) -> String {
        source.lines().map(|line| line.split("//").next().unwrap_or("")).collect::<Vec<_>>().join("\n")
    }

    /// Os itens de `generate_handler![ ... ]`, um por vírgula, sem espaço e sem comentário de linha.
    fn handler_items(lib: &str) -> Vec<String> {
        let code = without_line_comments(lib);
        let open = code.find("generate_handler![").expect("o lib.rs tem o generate_handler!") + "generate_handler!".len();
        let mut depth = 0usize;
        let mut end = None;
        for (offset, c) in code[open..].char_indices() {
            match c {
                '[' => depth += 1,
                ']' => {
                    depth -= 1;
                    if depth == 0 {
                        end = Some(open + offset);
                        break;
                    }
                }
                _ => {}
            }
        }
        let end = end.expect("o generate_handler! fecha");
        code[open + 1..end]
            .split(',')
            .map(|item| item.split_whitespace().collect::<String>())
            .filter(|item| !item.is_empty())
            .collect()
    }

    #[test]
    fn the_nine_backup_commands_are_registered() {
        let items = handler_items(LIB);
        let missing: Vec<&str> = COMMANDS
            .iter()
            .copied()
            .filter(|name| !items.contains(&format!("commands::backup_arca::{name}")))
            .collect();
        assert!(missing.is_empty(), "fora do generate_handler!: {missing:?}");
        // Controle: um comando que se SABE registrado tem de aparecer, ou o leitor está cego.
        assert!(items.contains(&"commands::backup_key::restore_backup_key".to_string()));
    }

    #[test]
    fn this_file_declares_exactly_the_nine_commands() {
        let production = THIS_FILE.split("#[cfg(test)]").next().unwrap_or(THIS_FILE);
        // Partido em dois pedaços: o vigia de guardas (`boundary_tests.rs`) conta o texto do atributo no arquivo inteiro.
        let attribute = concat!("#[tauri", "::command]");
        let mut declared: Vec<String> = production
            .match_indices(attribute)
            .map(|(at, _)| {
                let after = &production[at..];
                let name_at = after.find("fn ").expect("um fn depois do atributo") + "fn ".len();
                after[name_at..].chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect()
            })
            .collect();
        declared.sort();
        let mut expected: Vec<String> = COMMANDS.iter().map(|name| name.to_string()).collect();
        expected.sort();
        assert_eq!(declared, expected, "um comando novo aqui pede registro e entrada em COMMANDS");
    }

    #[tokio::test]
    async fn the_guard_looks_at_the_backup_module_and_nothing_else() {
        let db = memory_db().await;
        assert!(is_enabled(&db, Module::Alertas).await.unwrap(), "premissa: alertas vem ligado");
        assert!(!is_enabled(&db, Module::Backup).await.unwrap(), "premissa: o backup vem desligado");
        match require_backup(&db).await {
            Err(AppError::ModuleDisabled(id)) => assert_eq!(id, "backup"),
            other => panic!("com o backup desligado esperava ModuleDisabled(\"backup\"), veio {other:?}"),
        }
        set_enabled(&db, Module::Backup, true).await.unwrap();
        require_backup(&db).await.expect("ligado o backup, a guarda deixa passar");
    }

    #[test]
    fn restore_command_uses_the_same_database_path_resolution_as_setup() {
        let production = THIS_FILE.split("#[cfg(test)]").next().unwrap_or(THIS_FILE);
        let code = without_line_comments(production);
        assert!(
            code.contains("crate::db::resolve_database_path(app)"),
            "live_db_path precisa usar db::resolve_database_path"
        );
        let lib = without_line_comments(LIB);
        assert!(
            lib.contains("db::resolve_database_path(&handle)"),
            "o setup precisa usar db::resolve_database_path (o mesmo caminho do marcador)"
        );
        let at = code.find("pub async fn restore_encrypted_backup").expect("comando de restore");
        let tail = &code[at..];
        let end = tail.find("pub async fn encrypted_restore_pending").unwrap_or(tail.len());
        assert!(
            tail[..end].contains("let db_path = live_db_path(&app);"),
            "a restauração precisa passar o caminho do banco vivo pelo mesmo resolvedor"
        );
    }

    #[test]
    fn a_backup_error_reaches_the_screen_with_its_code_and_fixed_message() {
        let pending = serde_json::to_value(AppError::from(crate::backup_arca::BackupError::SwapPending))
            .expect("serialize");
        assert_eq!(pending["code"], "BACKUP_SWAP_PENDING");
        assert_eq!(pending["message"], "a restore is already waiting for the app to restart");
        let overlap = serde_json::to_value(AppError::from(crate::backup_arca::BackupError::StoreOverlapsData))
            .expect("serialize");
        assert_eq!(overlap["code"], "BACKUP_STORE_OVERLAPS_DATA");
        assert_eq!(overlap["message"], "the backup folder must not overlap the Anchor data folder or the live database");
        let config = serde_json::to_value(AppError::from(BackupError::ConfigUnavailable)).expect("serialize");
        assert_eq!(config["code"], "BACKUP_CONFIG_UNAVAILABLE");
        assert_eq!(config["message"], "the backup settings could not be read or saved");
    }

    #[test]
    fn saving_backup_folder_validates_the_path_and_writes_the_config() {
        let dir = TempDir::new();
        let data = dir.path().join("data");
        fs::create_dir_all(&data).expect("create data dir");
        let db_path = data.join("anchor.db");
        let data_text = data.to_str().expect("utf8 data path").to_owned();
        let db_text = db_path.to_str().expect("utf8 db path").to_owned();
        // absoluto na plataforma (no Windows `/tmp/...` não é): o caso recusa só pelo `..`
        let parent_text = dir.path().join("anchor").join("..").join("folder").to_string_lossy().into_owned();
        let mut wrong = Vec::new();
        for (name, folder, expected) in [
            ("relative", "relative/folder", BackupError::StoreNotAbsolute),
            ("empty", "", BackupError::StoreNotAbsolute),
            ("parent", parent_text.as_str(), BackupError::StoreNotPlain),
            ("data", data_text.as_str(), BackupError::StoreOverlapsData),
            ("db", db_text.as_str(), BackupError::StoreOverlapsData),
        ] {
            match save_backup_folder_in(&data, &db_path, folder) {
                Err(error) if error == expected => {}
                other => wrong.push(format!("{name}: expected {expected:?}, got {other:?}")),
            }
            if data.join("anchor-backup-config.json").exists() {
                wrong.push(format!("{name}: wrote the config on refusal"));
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");

        let good = dir.path().join("backups");
        let good_text = good.to_str().expect("utf8 backup path").to_owned();
        save_backup_folder_in(&data, &db_path, &good_text).expect("save a valid folder");
        let loaded = load_backup_config(&data, &db_path).expect("load the saved config");
        assert_eq!(loaded, Some(BackupConfig::local(&good_text).expect("build expected config")));
    }

    #[test]
    fn saving_a_backup_folder_is_refused_while_a_restore_is_pending() {
        let dir = TempDir::new();
        let data = dir.path().join("data");
        fs::create_dir_all(&data).expect("create data dir");
        let db_path = data.join("anchor.db");
        let first = dir.path().join("first");
        let first_text = first.to_str().expect("utf8 first path").to_owned();
        save_backup_folder_in(&data, &db_path, &first_text).expect("save first folder");

        let swap = data.join("anchor-backup-swap-v1");
        fs::create_dir_all(&swap).expect("create swap dir");
        fs::write(swap.join("pending.json"), marker_json()).expect("write pending marker");

        let second = dir.path().join("second");
        assert_eq!(
            save_backup_folder_in(&data, &db_path, second.to_str().expect("utf8 second path")),
            Err(BackupError::SwapPending)
        );
        let loaded = load_backup_config(&data, &db_path).expect("load the old config");
        assert_eq!(loaded, Some(BackupConfig::local(&first_text).expect("build first config")));
    }

    #[test]
    fn saving_a_backup_folder_is_refused_while_a_remote_account_is_connected() {
        let dir = TempDir::new();
        let data = dir.path().join("data");
        fs::create_dir_all(&data).expect("create data dir");
        let db_path = data.join("anchor.db");
        let account = "0190b3c4-5d6e-7f80-9a1b-2c3d4e5f6a7b";
        let remote = BackupConfig::remote(account).expect("build remote config");
        crate::backup_arca::config::save(&data, &remote).expect("save remote config");

        let folder = dir.path().join("backups");
        assert_eq!(
            save_backup_folder_in(&data, &db_path, folder.to_str().expect("utf8 folder path")),
            Err(BackupError::RemoteConnected)
        );
        assert_eq!(
            crate::backup_arca::config::load(&data),
            Ok(Some(remote)),
            "the remote config must be left in place"
        );
        assert!(!folder.exists(), "nothing should be created for the refused folder");
        let shown = serde_json::to_value(AppError::from(BackupError::RemoteConnected)).expect("serialize");
        assert_eq!(shown["code"], "BACKUP_REMOTE_CONNECTED");
        assert_eq!(
            shown["message"],
            "Disconnect the Anchor backup service before choosing a local backup folder."
        );
    }

    #[test]
    fn saving_a_backup_folder_waits_for_the_config_lock() {
        use std::sync::mpsc;
        use std::time::Duration;
        let dir = TempDir::new();
        let data = dir.path().join("data");
        fs::create_dir_all(&data).expect("create data dir");
        let db_path = data.join("anchor.db");
        let folder = dir.path().join("backups");
        let folder_text = folder.to_str().expect("utf8 folder path").to_owned();
        let guard = crate::backup_arca::config::lock();
        let (started_tx, started_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let worker_data = data.clone();
        let worker_db = db_path.clone();
        let worker = std::thread::spawn(move || {
            let _ = started_tx.send(());
            let result = save_backup_folder_in(&worker_data, &worker_db, &folder_text);
            let _ = done_tx.send(result);
        });
        started_rx.recv_timeout(Duration::from_secs(5)).expect("the thread started");
        assert_eq!(
            done_rx.recv_timeout(Duration::from_millis(200)),
            Err(mpsc::RecvTimeoutError::Timeout),
            "the save waits for the config lock"
        );
        drop(guard);
        assert_eq!(done_rx.recv_timeout(Duration::from_secs(5)).expect("the save finished"), Ok(()));
        worker.join().expect("join the worker");
    }

    #[test]
    fn saving_a_backup_folder_overwrites_a_corrupt_regular_config_as_before() {
        let dir = TempDir::new();
        let data = dir.path().join("data");
        fs::create_dir_all(&data).expect("create data dir");
        let db_path = data.join("anchor.db");
        let config_path = data.join("anchor-backup-config.json");
        fs::write(&config_path, b"{").expect("write corrupt config");
        let folder = dir.path().join("backups");
        let folder_text = folder.to_str().expect("utf8 folder path").to_owned();
        assert_eq!(save_backup_folder_in(&data, &db_path, &folder_text), Ok(()));
        assert_eq!(
            crate::backup_arca::config::load(&data),
            Ok(Some(BackupConfig::local(&folder_text).expect("local config")))
        );
        assert_ne!(fs::read(&config_path).expect("read the config back"), b"{");
    }

    #[test]
    fn loading_a_corrupt_config_is_an_error_not_no_folder() {
        let dir = TempDir::new();
        let data = dir.path().join("data");
        fs::create_dir_all(&data).expect("create data dir");
        let db_path = data.join("anchor.db");
        fs::write(data.join("anchor-backup-config.json"), b"{").expect("write corrupt config");
        assert_eq!(load_backup_config(&data, &db_path), Err(BackupError::ConfigUnavailable));
    }

    #[test]
    fn a_remote_destination_reaches_the_screen_after_revalidation() {
        let dir = TempDir::new();
        let data = dir.path().join("data");
        fs::create_dir_all(&data).expect("create data dir");
        let db_path = data.join("anchor.db");
        let account = "0190b3c4-5d6e-7f80-9a1b-2c3d4e5f6a7b";
        let remote = BackupConfig::remote(account).expect("build remote config");
        crate::backup_arca::config::save(&data, &remote).expect("save remote config");
        assert_eq!(
            load_backup_config(&data, &db_path),
            Ok(Some(remote)),
            "the saved remote destination is returned to the screen"
        );
    }

    #[test]
    fn an_invalid_remote_destination_is_an_error_not_no_destination() {
        let dir = TempDir::new();
        let data = dir.path().join("data");
        fs::create_dir_all(&data).expect("create data dir");
        let db_path = data.join("anchor.db");
        for account in ["../x", "0190B3C4-5D6E-7F80-9A1B-2C3D4E5F6A7B", "nao-e-uuid"] {
            let text = format!(r#"{{"version":1,"destination":{{"type":"remote","account_id":"{account}"}}}}"#);
            fs::write(data.join("anchor-backup-config.json"), text).expect("write remote config");
            assert_eq!(
                load_backup_config(&data, &db_path),
                Err(BackupError::ConfigUnavailable),
                "invalid account id {account:?} must stay an error"
            );
        }
    }

    #[test]
    fn loading_revalidates_the_saved_folder_against_data_dir_and_the_live_database() {
        let dir = TempDir::new();
        let data = dir.path().join("data");
        fs::create_dir_all(&data).expect("create data dir");
        let db_path = data.join("anchor.db");
        let data_text = data.to_str().expect("utf8 data path").to_owned();
        let db_text = db_path.to_str().expect("utf8 db path").to_owned();
        let mut wrong = Vec::new();
        for (name, folder) in [("data", &data_text), ("db", &db_text)] {
            let config = BackupConfig::local(folder).expect("build edited config");
            crate::backup_arca::config::save(&data, &config).expect("write config edited by hand");
            match load_backup_config(&data, &db_path) {
                Err(BackupError::StoreOverlapsData) => {}
                other => wrong.push(format!("{name}: expected StoreOverlapsData, got {other:?}")),
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    #[test]
    fn command_bodies_keep_the_security_decisions_by_text() {
        let production = THIS_FILE.split("#[cfg(test)]").next().unwrap_or(THIS_FILE);
        let code = without_line_comments(production);
        let slice = |start: &str, end: Option<&str>| -> String {
            let at = code.find(start).unwrap_or_else(|| panic!("missing {start}"));
            let tail = &code[at..];
            let end = end.and_then(|marker| tail.find(marker)).unwrap_or(tail.len());
            tail[..end].to_string()
        };
        let backup = slice("pub async fn run_encrypted_backup", Some("pub async fn list_encrypted_backups"));
        let save_folder = slice("pub async fn save_backup_folder", Some("pub struct BackupRunView"));
        assert!(
            save_folder.contains("let _ticket = account.try_begin()?;"),
            "a troca de pasta local usa o mesmo portão da conta remota (config serializada)"
        );
        let outcome_at = save_folder
            .find("let outcome = save_backup_folder_in(&data, &db_path, &store_dir);")
            .expect("save_backup_folder runs the core after taking the gate");
        let is_ok_at = save_folder
            .find("if outcome.is_ok() {")
            .expect("save_backup_folder only drops the cached hub when the config was replaced");
        assert!(outcome_at < is_ok_at, "the success check comes after the config write attempt");
        let after_if = &save_folder[is_ok_at..];
        let block_end = after_if.find('}').expect("the if block closes");
        let block = &after_if[..block_end];
        assert!(
            block.contains("account.forget_hub();"),
            "save_backup_folder drops the cached hub inside the success branch"
        );
        assert!(
            !after_if[block_end + 1..].contains("account.forget_hub();"),
            "save_backup_folder must not drop the cached hub when the config was not replaced"
        );
        assert!(
            backup.contains("backup_arca::open_disk(&store), &key, now_ms(), false)"),
            "o backup nunca deve passar adopt=true"
        );
        let restore = slice("pub async fn restore_encrypted_backup", Some("pub async fn encrypted_restore_pending"));
        assert!(
            restore.contains("let version: ObjectId = id.parse().map_err(|_| BackupError::UnknownVersion)?;"),
            "o restore deve parsear o id escolhido"
        );
        assert!(
            restore.contains("prepare_swap(&destination, &data, &db_path, backup_arca::open_disk(&store), &key, Some(version))"),
            "o restore deve passar a versão escolhida explicitamente (nunca None)"
        );
        let restart = slice("pub async fn restart_after_restore", None);
        let db_path_at = restart
            .find("let db_path = live_db_path(&app);")
            .expect("o restart deve resolver o banco vivo pelo mesmo resolvedor do setup");
        let verify_at = restart
            .find("if !backup_arca::verify_pending_swap(&data, &db_path)?")
            .expect("o restart deve checar o conteúdo do preparo (db_path incluído), não só o marcador");
        let restart_at = restart.find("app.restart()").expect("o restart deve chamar app.restart()");
        assert!(
            db_path_at < verify_at && verify_at < restart_at,
            "o restart deve resolver o db_path, validar o preparo e só então reiniciar"
        );
        assert!(
            restart.contains("return Err(AppError::from(BackupError::NoPendingRestore));"),
            "sem troca preparada o restart não pode reiniciar"
        );
    }
}
