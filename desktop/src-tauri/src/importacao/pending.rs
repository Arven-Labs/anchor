// Fase 35, entrega 6 — contagem dos pendentes de um Workspace para o selo da aba Pending.
// Soma as três filas que a aba mostra: lançamentos de carteira, linhas de extrato e
// rendimentos (`import_pending`) e sugestões de provento ainda acionáveis.
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, PaginatorTrait, QueryFilter, QuerySelect};
use serde::Serialize;

use crate::importacao::fixed_income_io::KIND_YIELD;
use crate::importacao::portfolio_io::{KIND_TRANSACTION, STATUS_PENDING};
use crate::importacao::statement_io::KIND_BANK;
use crate::entity::{import_pending, portfolio, suggested_dividends};
use crate::error::AppError;
use crate::modules::{is_enabled, Module};

/// Status de uma sugestão de provento que ainda espera decisão (os mesmos da tela de proventos).
const ACTIONABLE_DIVIDEND_STATUSES: [&str; 3] = ["pending", "matched", "divergent"];

#[derive(Debug, Serialize)]
pub struct PendingCounts {
    pub transactions: u64,
    pub statements: u64,
    pub dividends: u64,
    pub total: u64,
}

pub async fn count_pending_in(db: &DatabaseConnection, workspace_id: i32) -> Result<PendingCounts, AppError> {
    let queue = |kinds: Vec<&str>| {
        import_pending::Entity::find()
            .filter(import_pending::Column::WorkspaceId.eq(workspace_id))
            .filter(import_pending::Column::Kind.is_in(kinds))
            .filter(import_pending::Column::Status.eq(STATUS_PENDING))
            .count(db)
    };
    // Importação desligada (ADR 0009): as filas dela não contam, mas continuam no banco e voltam ao religar.
    // Os proventos sugeridos são da Carteira e contam sempre. Erro ao ler `app_modules` propaga (falha fechada).
    let import_on = is_enabled(db, Module::Importacao).await?;
    let transactions = if import_on { queue(vec![KIND_TRANSACTION]).await? } else { 0 };
    let statements = if import_on { queue(vec![KIND_BANK, KIND_YIELD]).await? } else { 0 };

    let portfolio_ids = portfolio::Entity::find()
        .select_only()
        .column(portfolio::Column::Id)
        .filter(portfolio::Column::WorkspaceId.eq(workspace_id))
        .into_tuple::<i32>()
        .all(db)
        .await?;
    let dividends = suggested_dividends::Entity::find()
        .filter(suggested_dividends::Column::PortfolioId.is_in(portfolio_ids))
        .filter(suggested_dividends::Column::Status.is_in(ACTIONABLE_DIVIDEND_STATUSES))
        .count(db)
        .await?;

    Ok(PendingCounts { transactions, statements, dividends, total: transactions + statements + dividends })
}

#[tauri::command]
pub async fn count_pending(
    db: tauri::State<'_, DatabaseConnection>,
    workspace_id: i32,
) -> Result<PendingCounts, AppError> {
    count_pending_in(db.inner(), workspace_id).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{asset, memory_db, portfolio, workspace};
    use sea_orm::{ActiveModelTrait, Set};

    async fn queue_row(db: &DatabaseConnection, ws: i32, pf: Option<i32>, kind: &str, status: &str) {
        import_pending::ActiveModel {
            workspace_id: Set(ws),
            portfolio_id: Set(pf),
            kind: Set(kind.to_string()),
            source: Set("test".to_string()),
            payload: Set("{}".to_string()),
            status: Set(status.to_string()),
            created_at: Set("2026-10-19".to_string()),
            ..Default::default()
        }
        .insert(db)
        .await
        .unwrap();
    }

    // A data distinta por linha evita a chave única (carteira, ativo, data, fonte).
    async fn dividend(db: &DatabaseConnection, pf: i32, asset_id: i32, status: &str, day: u32) {
        suggested_dividends::ActiveModel {
            portfolio_id: Set(pf),
            asset_id: Set(asset_id),
            payment_date: Set(format!("2026-10-{day:02}")),
            amount: Set(1.0),
            quantity: Set(10.0),
            total: Set(10.0),
            status: Set(status.to_string()),
            source: Set("manual".to_string()),
            payment_type: Set("dividendo".to_string()),
            created_at: Set("2026-10-19".to_string()),
            ..Default::default()
        }
        .insert(db)
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn counts_each_queue_by_workspace_and_ignores_settled_items() {
        let db = memory_db().await;
        let ws = workspace(&db, "A").await;
        let other = workspace(&db, "B").await;
        let pf = portfolio(&db, ws.id, "Main").await;
        let other_pf = portfolio(&db, other.id, "Other").await;
        let ticker = asset(&db, "ABCD3", "stock").await;

        queue_row(&db, ws.id, Some(pf.id), KIND_TRANSACTION, "pending").await;
        queue_row(&db, ws.id, Some(pf.id), KIND_TRANSACTION, "pending").await;
        queue_row(&db, ws.id, Some(pf.id), KIND_TRANSACTION, "discarded").await;
        queue_row(&db, ws.id, None, KIND_BANK, "pending").await;
        queue_row(&db, ws.id, None, KIND_YIELD, "pending").await;
        queue_row(&db, ws.id, None, KIND_BANK, "confirmed").await;
        queue_row(&db, other.id, Some(other_pf.id), KIND_TRANSACTION, "pending").await;

        dividend(&db, pf.id, ticker.id, "pending", 1).await;
        dividend(&db, pf.id, ticker.id, "matched", 2).await;
        dividend(&db, pf.id, ticker.id, "divergent", 3).await;
        dividend(&db, pf.id, ticker.id, "confirmed", 4).await;
        dividend(&db, pf.id, ticker.id, "discarded", 5).await;
        dividend(&db, other_pf.id, ticker.id, "pending", 1).await;

        let counts = count_pending_in(&db, ws.id).await.unwrap();
        assert_eq!(counts.transactions, 2);
        assert_eq!(counts.statements, 2);
        assert_eq!(counts.dividends, 3);
        assert_eq!(counts.total, 7);

        let empty = count_pending_in(&db, workspace(&db, "C").await.id).await.unwrap();
        assert_eq!(empty.total, 0);
    }

    /// Cenário do selo: 2 lançamentos, 1 extrato e 1 rendimento pendentes, e 3 proventos acionáveis, mais lixo de outro workspace.
    async fn scenario(db: &DatabaseConnection) -> (i32, i32) {
        let ws = workspace(db, "A").await;
        let other = workspace(db, "B").await;
        let pf = portfolio(db, ws.id, "Main").await;
        let other_pf = portfolio(db, other.id, "Other").await;
        let ticker = asset(db, "ABCD3", "stock").await;
        queue_row(db, ws.id, Some(pf.id), KIND_TRANSACTION, "pending").await;
        queue_row(db, ws.id, Some(pf.id), KIND_TRANSACTION, "pending").await;
        queue_row(db, ws.id, None, KIND_BANK, "pending").await;
        queue_row(db, ws.id, None, KIND_YIELD, "pending").await;
        queue_row(db, other.id, Some(other_pf.id), KIND_TRANSACTION, "pending").await;
        dividend(db, pf.id, ticker.id, "pending", 1).await;
        dividend(db, pf.id, ticker.id, "matched", 2).await;
        dividend(db, pf.id, ticker.id, "divergent", 3).await;
        dividend(db, other_pf.id, ticker.id, "pending", 1).await;
        (ws.id, other.id)
    }

    #[tokio::test]
    async fn with_the_import_module_on_the_badge_counts_everything() {
        let db = memory_db().await;
        let (ws, _) = scenario(&db).await;
        crate::modules::set_enabled(&db, crate::modules::Module::Importacao, true).await.unwrap();
        let counts = count_pending_in(&db, ws).await.unwrap();
        assert_eq!((counts.transactions, counts.statements, counts.dividends, counts.total), (2, 2, 3, 7));
    }

    #[tokio::test]
    async fn with_the_import_module_off_only_the_dividends_are_counted() {
        let db = memory_db().await;
        let (ws, _) = scenario(&db).await;
        crate::modules::set_enabled(&db, crate::modules::Module::Importacao, false).await.unwrap();
        let counts = count_pending_in(&db, ws).await.unwrap();
        assert_eq!((counts.transactions, counts.statements, counts.dividends, counts.total), (0, 0, 3, 3));
    }

    #[tokio::test]
    async fn turning_the_import_module_back_on_brings_the_pending_items_back() {
        let db = memory_db().await;
        let (ws, _) = scenario(&db).await;
        crate::modules::set_enabled(&db, crate::modules::Module::Importacao, false).await.unwrap();
        assert_eq!(count_pending_in(&db, ws).await.unwrap().total, 3);
        crate::modules::set_enabled(&db, crate::modules::Module::Importacao, true).await.unwrap();
        let counts = count_pending_in(&db, ws).await.unwrap();
        assert_eq!((counts.transactions, counts.statements, counts.dividends, counts.total), (2, 2, 3, 7));
    }

    /// Só a Importação desligada: Finanças e Carteira ligadas não trazem as filas de volta.
    #[tokio::test]
    async fn finance_on_does_not_count_the_import_queues_when_import_is_off() {
        let db = memory_db().await;
        let (ws, _) = scenario(&db).await;
        crate::modules::set_enabled(&db, crate::modules::Module::Importacao, false).await.unwrap();
        assert!(crate::modules::is_enabled(&db, crate::modules::Module::Financas).await.unwrap());
        let counts = count_pending_in(&db, ws).await.unwrap();
        assert_eq!((counts.transactions, counts.statements), (0, 0));
    }

    /// Com o módulo desligado, o workspace sem proventos continua em zero e o outro não vaza para ele.
    #[tokio::test]
    async fn the_workspace_filter_still_holds_with_the_import_module_off() {
        let db = memory_db().await;
        let (_, other) = scenario(&db).await;
        crate::modules::set_enabled(&db, crate::modules::Module::Importacao, false).await.unwrap();
        let counts = count_pending_in(&db, other).await.unwrap();
        assert_eq!((counts.transactions, counts.statements, counts.dividends, counts.total), (0, 0, 1, 1));
    }

    #[tokio::test]
    async fn an_unreadable_modules_table_is_an_error_not_zero() {
        use sea_orm::ConnectionTrait;
        let db = memory_db().await;
        let (ws, _) = scenario(&db).await;
        db.execute_unprepared("DROP TABLE app_modules").await.unwrap();
        assert!(count_pending_in(&db, ws).await.is_err());
    }
}
