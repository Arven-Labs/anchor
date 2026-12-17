// P44 — comandos Tauri do backup cifrado sobre o arca (ADR 0011/0012). Camada fina: resolvem
// `data_dir`, o banco vivo e o keyring do sistema, validam o caminho da loja e chamam
// `backup_arca::{backup, list_backups, prepare_swap, pending_swap}`. Registrados no
// `generate_handler!` e **guardados pelo módulo `backup`** (ADR 0009): desligado, nenhum deles faz
// nada, nem toca no keyring. A restauração só prepara e deixa o marcador; a troca do banco vivo roda
// na próxima abertura (`lib.rs`, `apply_pending_swap`), e `restart_after_restore` só reinicia com o
// marcador legível e validado.
use std::path::PathBuf;

use arca_core::object::ObjectId;
use arca_core::VaultKey;
use sea_orm::DatabaseConnection;
use serde::Serialize;
use tauri::{AppHandle, Manager, State};

use crate::backup_arca::destination::Destination;
use crate::backup_arca::key::{load_required, KeyError, KeyringStore};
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
fn data_dir(app: &AppHandle) -> Result<PathBuf, KeyError> {
    app.path().app_data_dir().map_err(|_| KeyError::StateUnreadable)
}

/// O banco vivo pelo mesmo resolvedor do `setup` (`lib.rs`): o marcador guarda este caminho
/// resolvido e o `apply_pending_swap` recusa se ele mudar entre preparar e reiniciar. Limite:
/// `resolve_database_path` cria a pasta do banco em release/`ANCHOR_DB_PATH` (efeito colateral
/// herdado; `list_encrypted_backups` só o chama para validar sobreposição de pasta).
fn live_db_path(app: &AppHandle) -> PathBuf {
    crate::db::resolve_database_path(app)
}

/// Lê a chave do keyring no worker de bloqueio (um prompt de desbloqueio não pode travar o
/// runtime). Pânico no worker vira `KEYRING_UNAVAILABLE`, nunca chave ausente ou outro palpite.
async fn load_key_blocking() -> Result<VaultKey, AppError> {
    tokio::task::spawn_blocking(|| load_required(&KeyringStore))
        .await
        .map_err(|_| AppError::from(KeyError::KeyringUnavailable))?
        .map_err(AppError::from)
}

fn now_ms() -> u64 {
    chrono::Utc::now().timestamp_millis().max(0) as u64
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
    let list = backup_arca::list_backups(&destination, backup_arca::open_disk(&store), &key).await?;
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

/// Só reinicia quando o marcador existe e é lido/válido (JSON e versão, via `read_marker` em
/// `pending_swap`): um marcador corrompido ou uma pasta de preparo que não é diretório recusa sem
/// reiniciar. Isso NÃO prova que o conteúdo do preparo (hash/anexos/`db_path`) aplicará: um erro
/// persistente no `apply_pending_swap` da abertura seguinte é limite conhecido (PENDING P44).
#[tauri::command]
pub async fn restart_after_restore(
    app: AppHandle,
    db: State<'_, DatabaseConnection>,
) -> Result<(), AppError> {
    require_backup(db.inner()).await?;
    let data = data_dir(&app)?;
    if !backup_arca::pending_swap(&data)? {
        return Err(AppError::from(BackupError::NoPendingRestore));
    }
    app.restart()
}

#[cfg(test)]
mod tests {
    use super::require_backup;
    use crate::error::AppError;
    use crate::modules::{is_enabled, set_enabled, Module};
    use crate::test_support::memory_db;

    // Lê os arquivos REAIS do crate: a prova é de texto (que o registro existe), não de execução.
    const LIB: &str = include_str!("../lib.rs");
    const THIS_FILE: &str = include_str!("backup_arca.rs");
    const COMMANDS: [&str; 5] = [
        "run_encrypted_backup",
        "list_encrypted_backups",
        "restore_encrypted_backup",
        "encrypted_restore_pending",
        "restart_after_restore",
    ];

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
    fn the_five_backup_commands_are_registered() {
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
    fn this_file_declares_exactly_the_five_commands() {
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
        assert!(restart.contains("if !backup_arca::pending_swap(&data)?"), "o restart deve ler o marcador");
        assert!(
            restart.contains("return Err(AppError::from(BackupError::NoPendingRestore));"),
            "sem marcador o restart não pode reiniciar"
        );
        assert!(restart.contains("app.restart()"), "o restart deve chamar app.restart()");
    }
}
