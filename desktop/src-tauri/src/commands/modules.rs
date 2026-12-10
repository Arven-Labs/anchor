//! Comandos dos módulos por instalação (ADR 0009). Núcleo do app: não é folha de domínio nenhum.
//! A regra mora em `crate::modules`; aqui só se converte o id que o front manda em `Module`.

use sea_orm::DatabaseConnection;

use crate::error::AppError;
use crate::modules::{self, Module, ModuleState};

fn parse(id: &str) -> Result<Module, AppError> {
    Module::from_id(id).ok_or_else(|| AppError::InvalidInput(format!("unknown module '{id}'")))
}

pub async fn onboard_modules_in(db: &DatabaseConnection, ids: &[String]) -> Result<Vec<ModuleState>, AppError> {
    let selection = ids.iter().map(|id| parse(id)).collect::<Result<Vec<_>, _>>()?;
    modules::onboard(db, &selection).await
}

pub async fn set_module_enabled_in(
    db: &DatabaseConnection,
    id: &str,
    enabled: bool,
) -> Result<Vec<ModuleState>, AppError> {
    modules::set_enabled(db, parse(id)?, !enabled).await
}

#[tauri::command]
pub async fn get_modules(db: tauri::State<'_, DatabaseConnection>) -> Result<Vec<ModuleState>, AppError> {
    modules::get_modules(db.inner()).await
}

#[tauri::command]
pub async fn needs_module_onboarding(db: tauri::State<'_, DatabaseConnection>) -> Result<bool, AppError> {
    modules::needs_onboarding(db.inner()).await
}

#[tauri::command]
pub async fn onboard_modules(
    db: tauri::State<'_, DatabaseConnection>,
    ids: Vec<String>,
) -> Result<Vec<ModuleState>, AppError> {
    onboard_modules_in(db.inner(), &ids).await
}

#[tauri::command]
pub async fn set_module_enabled(
    db: tauri::State<'_, DatabaseConnection>,
    id: String,
    enabled: bool,
) -> Result<Vec<ModuleState>, AppError> {
    set_module_enabled_in(db.inner(), &id, enabled).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::memory_db;

    fn ids(list: &[&str]) -> Vec<String> {
        list.iter().map(|id| (*id).to_string()).collect()
    }

    fn enabled_ids(states: &[ModuleState]) -> Vec<&'static str> {
        states.iter().filter(|state| state.enabled).map(|state| state.id).collect()
    }

    fn message<T>(result: Result<T, AppError>) -> Option<String> {
        match result {
            Err(AppError::InvalidInput(message)) => Some(message),
            _ => None,
        }
    }

    #[tokio::test]
    async fn onboarding_by_id_turns_on_the_chosen_module_and_what_it_needs() {
        let db = memory_db().await;
        let states = onboard_modules_in(&db, &ids(&["importacao"])).await.unwrap();
        assert_eq!(enabled_ids(&states), ["teses", "carteira", "financas", "importacao"]);
    }

    #[tokio::test]
    async fn an_unknown_id_is_refused_and_nothing_is_saved() {
        let db = memory_db().await;
        assert_eq!(
            message(onboard_modules_in(&db, &ids(&["alertas", "nope"])).await),
            Some("unknown module 'nope'".to_string())
        );
        assert!(modules::needs_onboarding(&db).await.unwrap(), "a escolha inválida não grava nada");
    }

    #[tokio::test]
    async fn an_unavailable_id_is_refused_with_the_catalog_message() {
        let db = memory_db().await;
        assert_eq!(
            message(set_module_enabled_in(&db, "sync", true).await),
            Some("module 'sync' is not available yet".to_string())
        );
    }

    #[tokio::test]
    async fn turning_a_module_off_by_id_reaches_the_guard() {
        let db = memory_db().await;
        let states = set_module_enabled_in(&db, "alertas", false).await.unwrap();
        assert!(!enabled_ids(&states).contains(&"alertas"));
        assert!(matches!(
            modules::require_enabled(&db, Module::Alertas).await,
            Err(AppError::ModuleDisabled(_))
        ));
    }
}
