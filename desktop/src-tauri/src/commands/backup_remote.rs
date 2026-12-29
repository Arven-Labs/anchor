// P44 — comandos Tauri da conta remota do backup (ADR 0013 §4/§5, fatia 3). Camada fina:
// resolvem `data_dir`, o estado (`RemoteAccount` com o `Portal` único) e o keyring do sistema, e
// chamam `backup_arca::account::{connect, disconnect}`. Guardados pelo módulo `backup` (ADR 0009):
// desligado, nenhum deles faz nada. A tela (`BackupKeySection.tsx`) chama os três no destino
// remoto; o `get_backup_config` devolve a config remota para ela.
use std::sync::Arc;

use sea_orm::DatabaseConnection;
use serde::Serialize;
use tauri::{AppHandle, Manager, State};
use tauri_plugin_opener::OpenerExt;

use crate::backup_arca::account::{self, CredentialStores, RemoteAccount, SystemCredentialStores};
use crate::backup_arca::manifest_cache;
use crate::backup_arca::portal_login::MAX_LOGIN_WAIT;
use crate::backup_arca::BackupError;
use crate::error::AppError;

/// ADR 0009: com o módulo Backup desligado nenhum dos comandos faz nada; é a PRIMEIRA instrução.
async fn require_backup(db: &DatabaseConnection) -> Result<(), AppError> {
    crate::modules::require_enabled(db, crate::modules::Module::Backup).await
}

fn data_dir(app: &AppHandle) -> Result<std::path::PathBuf, BackupError> {
    app.path().app_data_dir().map_err(|_| BackupError::ConfigUnavailable)
}

#[tauri::command]
pub async fn connect_backup_account(
    app: AppHandle,
    db: State<'_, DatabaseConnection>,
) -> Result<(), AppError> {
    require_backup(db.inner()).await?;
    let state = app.state::<RemoteAccount>();
    let _ticket = state.try_begin()?;
    let portal = state.portal()?;
    let data = data_dir(&app)?;
    let (sender, receiver) = tokio::sync::watch::channel(false);
    state.attach_cancel(sender);
    let opener = app.clone();
    let open_browser = move |url: &str| opener.opener().open_url(url.to_owned(), None::<&str>).map_err(|_| ());
    let stores: Arc<dyn CredentialStores> = Arc::new(SystemCredentialStores);
    let result = account::connect(portal, data, stores, open_browser, MAX_LOGIN_WAIT, receiver).await;
    state.finish_cancel();
    state.forget_hub();
    result.map_err(AppError::from)
}

#[tauri::command]
pub async fn cancel_backup_login(
    app: AppHandle,
    db: State<'_, DatabaseConnection>,
) -> Result<(), AppError> {
    require_backup(db.inner()).await?;
    let _ = app.state::<RemoteAccount>().cancel_login();
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct BackupDisconnectView {
    pub revoked: bool,
}

#[tauri::command]
pub async fn disconnect_backup_account(
    app: AppHandle,
    db: State<'_, DatabaseConnection>,
) -> Result<BackupDisconnectView, AppError> {
    require_backup(db.inner()).await?;
    let state = app.state::<RemoteAccount>();
    let _ticket = state.try_begin()?;
    let data = data_dir(&app)?;
    let stores: Arc<dyn CredentialStores> = Arc::new(SystemCredentialStores);
    let outcome = account::disconnect(|| state.portal(), data, stores).await;
    state.forget_hub();
    if let Ok(app_cache) = app.path().app_cache_dir() {
        manifest_cache::clear(&app_cache);
    }
    let outcome = outcome?;
    Ok(BackupDisconnectView { revoked: outcome.revoked })
}

#[cfg(test)]
mod tests {
    use super::require_backup;
    use crate::error::AppError;
    use crate::modules::{is_enabled, set_enabled, Module};
    use crate::test_support::memory_db;

    const LIB: &str = include_str!("../lib.rs");
    const THIS_FILE: &str = include_str!("backup_remote.rs");
    const COMMANDS: [&str; 3] = ["connect_backup_account", "cancel_backup_login", "disconnect_backup_account"];

    fn without_line_comments(source: &str) -> String {
        source.lines().map(|line| line.split("//").next().unwrap_or("")).collect::<Vec<_>>().join("\n")
    }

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
    fn the_three_remote_account_commands_are_registered_and_the_state_is_managed() {
        let items = handler_items(LIB);
        let missing: Vec<&str> = COMMANDS
            .iter()
            .copied()
            .filter(|name| !items.contains(&format!("commands::backup_remote::{name}")))
            .collect();
        assert!(missing.is_empty(), "fora do generate_handler!: {missing:?}");
        assert!(items.contains(&"commands::backup_key::restore_backup_key".to_string()), "controle");
        let code = without_line_comments(LIB);
        assert!(
            code.lines().any(|line| line.contains(".manage(") && line.contains("RemoteAccount")),
            "o RemoteAccount não está no .manage"
        );
    }

    #[test]
    fn this_file_declares_exactly_the_three_commands() {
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

    #[test]
    fn account_errors_reach_the_screen_with_stable_codes_and_messages() {
        use crate::backup_arca::BackupError;
        let cases = [
            (
                BackupError::RemoteConnected,
                "BACKUP_REMOTE_CONNECTED",
                "Disconnect the Anchor backup service before choosing a local backup folder.",
            ),
            (BackupError::DeviceIdUnavailable, "BACKUP_DEVICE_ID_UNAVAILABLE", "the backup device id could not be read or saved"),
            (BackupError::AccountBusy, "BACKUP_ACCOUNT_BUSY", "another backup account operation is already running"),
            (BackupError::AccountBrowser, "BACKUP_ACCOUNT_BROWSER", "could not open the browser for the backup account sign-in"),
            (BackupError::AccountListener, "BACKUP_ACCOUNT_LISTENER", "could not listen for the backup account sign-in return"),
            (BackupError::AccountTimedOut, "BACKUP_ACCOUNT_TIMED_OUT", "the backup account sign-in was not completed in time"),
            (BackupError::AccountCancelled, "BACKUP_ACCOUNT_CANCELLED", "the backup account sign-in was cancelled"),
            (
                BackupError::AccountDenied,
                "BACKUP_ACCOUNT_DENIED",
                "the backup account sign-in was denied or the account cannot use the backup service",
            ),
            (BackupError::AccountRejected, "BACKUP_ACCOUNT_REJECTED", "the backup service portal rejected the sign-in"),
            (
                BackupError::AccountMismatch,
                "BACKUP_ACCOUNT_MISMATCH",
                "the account approved in the browser is not the connected backup account",
            ),
            (
                BackupError::AccountKeyringUnavailable,
                "BACKUP_ACCOUNT_KEYRING_UNAVAILABLE",
                "the system keyring could not be read or written",
            ),
            (
                BackupError::AccountServiceUnavailable,
                "BACKUP_ACCOUNT_SERVICE_UNAVAILABLE",
                "the backup account sign-in service is not available",
            ),
            (
                BackupError::AccountExchangeInvalid,
                "BACKUP_ACCOUNT_EXCHANGE_INVALID",
                "the backup account sign-in exchange was invalid or refused",
            ),
        ];
        let mut wrong = Vec::new();
        for (error, code, message) in cases {
            let shown = serde_json::to_value(AppError::from(error)).expect("serialize");
            if shown["code"] != code || shown["message"] != message {
                wrong.push(format!("{code}: got {shown}"));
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
        let connect = slice("pub async fn connect_backup_account", Some("pub async fn cancel_backup_login"));
        let ticket_at = connect.find("let _ticket = state.try_begin()?;").expect("connect takes the account gate");
        let portal_at = connect.find("let portal = state.portal()?;").expect("connect uses the single portal");
        let attach_at = connect.find("state.attach_cancel(sender);").expect("connect attaches the cancel channel");
        let call_at = connect
            .find("account::connect(portal, data, stores, open_browser, MAX_LOGIN_WAIT, receiver)")
            .expect("connect calls the core with the fixed login wait");
        let finish_at = connect.find("state.finish_cancel();").expect("connect releases the cancel channel");
        let forget_at = connect.find("state.forget_hub();").expect("connect drops the cached hub");
        assert!(
            ticket_at < portal_at && portal_at < attach_at && attach_at < call_at && call_at < finish_at
                && finish_at < forget_at,
            "connect order: ticket, portal, attach_cancel, core, finish_cancel, forget_hub"
        );
        let cancel = slice("pub async fn cancel_backup_login", Some("pub struct BackupDisconnectView"));
        assert!(cancel.contains("cancel_login()"), "cancel signals the login in flight");
        let disconnect = slice("pub async fn disconnect_backup_account", None);
        assert!(disconnect.contains("let _ticket = state.try_begin()?;"), "disconnect takes the account gate");
        let disconnect_call = disconnect
            .find("account::disconnect(|| state.portal(), data, stores).await")
            .expect("disconnect calls the core lazily with the single portal");
        let disconnect_forget = disconnect
            .find("state.forget_hub();")
            .expect("disconnect drops the cached hub");
        assert!(
            disconnect_call < disconnect_forget,
            "disconnect drops the cached hub after the core ran"
        );
        // a pasta de cache do app (não a subpasta) e antes de um erro do núcleo sair pelo `?`
        let clear = disconnect
            .find("manifest_cache::clear(&app_cache)")
            .expect("disconnect removes the manifests kept for the account");
        assert!(disconnect.contains("app.path().app_cache_dir()"), "clear gets the app cache folder");
        assert!(
            clear < disconnect.find("let outcome = outcome?;").expect("disconnect returns the core error"),
            "the manifests are removed even when the core failed"
        );
    }
}
