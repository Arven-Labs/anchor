// ADR 0012 (P44 f) — comandos Tauri da chave do backup. Camada fina sobre `backup_arca::key_flow`:
// resolvem o `data_dir` e o keyring do sistema e repassam. **Ainda não estão registrados** no
// `generate_handler!` nem o `KeyFlow` no `.manage` (entram no PR da tela): sem chamador, não
// expõem IPC. Os trechos síncronos do keyring rodam em `spawn_blocking`, como o `wallet_viewer`.
use std::path::PathBuf;

use tauri::{AppHandle, Manager};

use crate::backup_arca::key::{KeyError, KeyringStore};
use crate::backup_arca::key_flow::{self, BegunKey, KeyFlow, KeyStatus};
use crate::error::AppError;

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
pub async fn backup_key_status(app: AppHandle, store_dir: String) -> Result<KeyStatus, AppError> {
    let data = data_dir(&app)?;
    blocking(move || key_flow::status(&KeyringStore, &data, &store_dir)).await
}

#[tauri::command]
pub async fn begin_backup_key(app: AppHandle, store_dir: String) -> Result<BegunKey, AppError> {
    let data = data_dir(&app)?;
    blocking(move || app.state::<KeyFlow>().begin(&KeyringStore, &data, &store_dir)).await
}

#[tauri::command]
pub async fn confirm_backup_key(app: AppHandle, answers: Vec<String>) -> Result<(), AppError> {
    let data = data_dir(&app)?;
    blocking(move || app.state::<KeyFlow>().confirm(&KeyringStore, &data, &answers)).await
}

#[tauri::command]
pub async fn cancel_backup_key(app: AppHandle) -> Result<(), AppError> {
    app.state::<KeyFlow>().cancel();
    Ok(())
}

#[tauri::command]
pub async fn restore_backup_key(app: AppHandle, store_dir: String, phrase: String) -> Result<(), AppError> {
    let data = data_dir(&app)?;
    app.state::<KeyFlow>().restore(&KeyringStore, &data, &store_dir, &phrase).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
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

    #[test]
    fn the_handler_reader_finds_a_known_command_and_ignores_comments() {
        // Controle: um comando que se SABE registrado tem de aparecer, ou o leitor está cego.
        assert!(handler_items(LIB).contains(&"commands::backup::export_workspace_backup".to_string()));
        let synthetic = "fn run() { tauri::generate_handler![\n    commands::a::one,\n    // commands::a::two,\n    commands::a::three,\n] }";
        assert_eq!(handler_items(synthetic), ["commands::a::one", "commands::a::three"]);
    }
}
