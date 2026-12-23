// P44 — comandos Tauri da chave do backup no destino remoto (ADR 0012/0013; fatia depois dos
// comandos da conta remota). Camada fina sobre `backup_arca::key_remote`: resolve `data_dir`, o
// `KeyFlow`, o `RemoteAccount` (o `HubStore` único por destino) e o keyring do sistema. Sem tela
// ainda: o front não chama nenhum destes comandos. `cancel` reusa o `cancel_backup_key` local (o
// `Pending` é o mesmo e não depende de destino). Guardados pelo módulo `backup` (ADR 0009):
// desligado, nenhum deles faz nada; `require_backup` é a PRIMEIRA instrução de cada um (o vigia de
// `boundary_tests.rs` confere). Esqueleto: os corpos serão ligados a `key_remote`.
use sea_orm::DatabaseConnection;
use tauri::{AppHandle, State};

use crate::backup_arca::key::KeyError;
use crate::backup_arca::key_flow::{BegunKey, KeyStatus};
use crate::error::AppError;

/// ADR 0009: com o módulo Backup desligado nenhum dos comandos faz nada; é a PRIMEIRA instrução.
async fn require_backup(db: &DatabaseConnection) -> Result<(), AppError> {
    crate::modules::require_enabled(db, crate::modules::Module::Backup).await
}

#[tauri::command]
pub async fn backup_key_status_remote(
    app: AppHandle,
    db: State<'_, DatabaseConnection>,
) -> Result<KeyStatus, AppError> {
    require_backup(db.inner()).await?;
    let _ = &app;
    Err(KeyError::Random.into())
}

#[tauri::command]
pub async fn begin_backup_key_remote(
    app: AppHandle,
    db: State<'_, DatabaseConnection>,
) -> Result<BegunKey, AppError> {
    require_backup(db.inner()).await?;
    let _ = &app;
    Err(KeyError::Random.into())
}

#[tauri::command]
pub async fn confirm_backup_key_remote(
    app: AppHandle,
    db: State<'_, DatabaseConnection>,
    answers: Vec<String>,
) -> Result<(), AppError> {
    require_backup(db.inner()).await?;
    let _ = (&app, answers);
    Err(KeyError::Random.into())
}

#[tauri::command]
pub async fn restore_backup_key_remote(
    app: AppHandle,
    db: State<'_, DatabaseConnection>,
    phrase: String,
) -> Result<(), AppError> {
    require_backup(db.inner()).await?;
    let _ = (&app, phrase);
    Err(KeyError::Random.into())
}

#[cfg(test)]
mod tests {
    use super::require_backup;
    use crate::error::AppError;
    use crate::modules::{is_enabled, set_enabled, Module};
    use crate::test_support::memory_db;

    const LIB: &str = include_str!("../lib.rs");
    const THIS_FILE: &str = include_str!("backup_key_remote.rs");
    const COMMANDS: [&str; 4] = [
        "backup_key_status_remote",
        "begin_backup_key_remote",
        "confirm_backup_key_remote",
        "restore_backup_key_remote",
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
    fn the_four_remote_key_commands_are_registered_and_the_flow_state_is_managed() {
        let items = handler_items(LIB);
        let missing: Vec<&str> = COMMANDS
            .iter()
            .copied()
            .filter(|name| !items.contains(&format!("commands::backup_key_remote::{name}")))
            .collect();
        assert!(missing.is_empty(), "fora do generate_handler!: {missing:?}");
        let code = without_line_comments(LIB);
        assert!(
            code.lines().any(|line| line.contains(".manage(") && line.contains("KeyFlow")),
            "o KeyFlow não está no .manage"
        );
    }

    #[test]
    fn this_file_declares_exactly_the_four_commands() {
        let production = THIS_FILE.split("#[cfg(test)]").next().unwrap_or(THIS_FILE);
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
}
