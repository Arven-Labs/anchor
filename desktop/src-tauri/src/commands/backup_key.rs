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
        AppError::BackupKey { code: "BACKUP_KEY_ERROR", message: err.to_string() }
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
