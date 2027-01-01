// ADR 0012 (P44 f) — comandos Tauri da chave do backup. Camada fina sobre `backup_arca::key_flow`:
// resolvem o `data_dir` e o keyring do sistema e repassam. Registrados no `generate_handler!`, com o
// `KeyFlow` no `.manage`, e **guardados pelo módulo `backup`** (ADR 0009): desligado, nenhum dos 5 faz
// nada, nem toca o keyring. O keyring roda em `spawn_blocking`, como o `wallet_viewer`; o `restore`,
// que é `async`, roda inteiro lá (`key_flow::restore_off_runtime`). O `KeyFlow` no `.manage` é um `Arc<KeyFlow>`: o
// mesmo estado é usado pelos comandos remotos (`commands/backup_key_remote.rs`) e os clones
// cruzam `spawn_blocking`.
use std::path::PathBuf;
use std::sync::Arc;

use sea_orm::DatabaseConnection;
use tauri::{AppHandle, Manager, State};

use crate::backup_arca::key::{KeyError, KeyringStore};
use crate::backup_arca::key_flow::{self, BegunKey, KeyFlow, KeyStatus};
use crate::error::AppError;

/// ADR 0009: com o módulo Backup desligado nenhum dos 5 comandos faz nada. A guarda fica no comando
/// (a borda), como `require_alerts`, e é a PRIMEIRA instrução de cada um (o vigia de `boundary_tests.rs` confere).
async fn require_backup(db: &DatabaseConnection) -> Result<(), AppError> {
    crate::modules::require_enabled(db, crate::modules::Module::Backup).await
}

impl From<KeyError> for AppError {
    fn from(err: KeyError) -> AppError {
        AppError::BackupKey { code: err.code(), message: err.to_string() }
    }
}

/// A mesma raiz que o backup usa (`storage/mod.rs`). Falha vira `StateUnreadable`, não um erro de I/O
/// solto: a pessoa não pode gerar uma chave sem saber onde está o estado do backup.
fn data_dir(app: &AppHandle) -> Result<PathBuf, KeyError> {
    app.path().app_data_dir().map_err(|_| KeyError::StateUnreadable)
}

async fn blocking<T, F>(job: F) -> Result<T, AppError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, KeyError> + Send + 'static,
{
    tokio::task::spawn_blocking(job)
        .await
        .map_err(|_| AppError::from(KeyError::KeyringUnavailable))?
        .map_err(AppError::from)
}

#[tauri::command]
pub async fn backup_key_status(
    app: AppHandle,
    db: State<'_, DatabaseConnection>,
    store_dir: String,
) -> Result<KeyStatus, AppError> {
    require_backup(db.inner()).await?;
    let data = data_dir(&app)?;
    blocking(move || key_flow::status(&KeyringStore, &data, &store_dir)).await
}

#[tauri::command]
pub async fn begin_backup_key(
    app: AppHandle,
    db: State<'_, DatabaseConnection>,
    store_dir: String,
) -> Result<BegunKey, AppError> {
    require_backup(db.inner()).await?;
    let data = data_dir(&app)?;
    let flow = app.state::<Arc<KeyFlow>>().inner().clone();
    blocking(move || flow.begin(&KeyringStore, &data, &store_dir)).await
}

#[tauri::command]
pub async fn confirm_backup_key(
    app: AppHandle,
    db: State<'_, DatabaseConnection>,
    answers: Vec<String>,
) -> Result<(), AppError> {
    require_backup(db.inner()).await?;
    let data = data_dir(&app)?;
    let flow = app.state::<Arc<KeyFlow>>().inner().clone();
    blocking(move || flow.confirm(&KeyringStore, &data, &answers)).await
}

/// `cancel` pega a mesma trava que `confirm` segura durante a escrita no keyring (que pode esperar
/// um prompt de desbloqueio): por isso roda em `spawn_blocking`, e não no worker do runtime.
#[tauri::command]
pub async fn cancel_backup_key(app: AppHandle, db: State<'_, DatabaseConnection>) -> Result<(), AppError> {
    require_backup(db.inner()).await?;
    let flow = app.state::<Arc<KeyFlow>>().inner().clone();
    blocking(move || {
        flow.cancel();
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn restore_backup_key(
    app: AppHandle,
    db: State<'_, DatabaseConnection>,
    store_dir: String,
    phrase: String,
) -> Result<(), AppError> {
    require_backup(db.inner()).await?;
    let data = data_dir(&app)?;
    let flow = app.state::<Arc<KeyFlow>>().inner().clone();
    key_flow::restore_off_runtime(flow, Arc::new(KeyringStore), data, store_dir, phrase).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::require_backup;
    use crate::error::AppError;
    use crate::modules::{is_enabled, set_enabled, Module};
    use crate::test_support::memory_db;

    // Lê os arquivos REAIS do crate: a prova é de texto (que o registro existe), não de execução.
    const LIB: &str = include_str!("../lib.rs");
    const THIS_FILE: &str = include_str!("backup_key.rs");
    const COMMANDS: [&str; 5] =
        ["backup_key_status", "begin_backup_key", "confirm_backup_key", "cancel_backup_key", "restore_backup_key"];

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
    fn the_five_key_commands_are_registered_and_the_flow_state_is_managed() {
        let items = handler_items(LIB);
        let missing: Vec<&str> = COMMANDS
            .iter()
            .copied()
            .filter(|name| !items.contains(&format!("commands::backup_key::{name}")))
            .collect();
        assert!(missing.is_empty(), "fora do generate_handler!: {missing:?}");
        let code = without_line_comments(LIB);
        assert!(
            code.lines().any(|line| line.contains(".manage(") && line.contains("KeyFlow")),
            "o KeyFlow não está no .manage"
        );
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

    // P44 (f): prova de texto. O comando não roda no teste, e voltar a chamar `restore` direto leria o
    // keyring no worker do runtime sem derrubar nenhum outro teste.
    #[test]
    fn the_restore_command_runs_off_the_runtime_worker() {
        let production = without_line_comments(THIS_FILE.split("#[cfg(test)]").next().unwrap_or(THIS_FILE));
        assert!(production.contains("key_flow::restore_off_runtime("), "o comando não usa restore_off_runtime");
        assert!(!production.contains(".restore(&"), "o comando chama o restore no worker do runtime");
    }

    #[tokio::test]
    async fn the_guard_looks_at_the_backup_module_and_nothing_else() {
        let db = memory_db().await;
        // Premissa: um módulo que vem LIGADO por padrão está ligado; uma guarda que olhasse outro módulo deixaria passar.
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
    fn the_handler_reader_finds_a_known_command_and_ignores_comments() {
        // Controle: um comando que se SABE registrado tem de aparecer, ou o leitor está cego.
        assert!(handler_items(LIB).contains(&"commands::backup::export_workspace_backup".to_string()));
        let synthetic = "fn run() { tauri::generate_handler![\n    commands::a::one,\n    // commands::a::two,\n    commands::a::three,\n] }";
        assert_eq!(handler_items(synthetic), ["commands::a::one", "commands::a::three"]);
    }
}
