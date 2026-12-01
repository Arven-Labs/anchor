// Moeda base do Workspace e moedas dos ativos dele: leituras de banco que a carteira, as
// finanças pessoais e a coleta de dados (`ingestion.rs`) precisam. Moram na raiz, e não em
// `commands/currency.rs`, para a camada de dados não depender de um comando da carteira
// (ADR 0007, passo 2). A conversão de moedas continua em `commands/currency.rs`.

use std::collections::{HashMap, HashSet};

use chrono::NaiveDate;
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter};

use crate::carteira::domain::currency_conversion::FxHistory;
use crate::entity::{assets, portfolio, stock_price_history, transactions, workspace_settings};
use crate::error::AppError;

pub const DEFAULT_BASE_CURRENCY: &str = "BRL";

const PIVOT: &str = "USD";

// Códigos de par que podem servir de rota entre `currencies` e `base`: direto,
// inverso e as duas pernas via USD.
pub(crate) fn candidate_pair_codes(base: &str, currencies: &HashSet<String>) -> HashSet<String> {
    let mut codes: HashSet<String> = HashSet::new();
    for currency in currencies.iter().filter(|c| c.as_str() != base) {
        for (a, b) in [(currency.as_str(), base), (base, currency.as_str()), (currency.as_str(), PIVOT), (PIVOT, currency.as_str())] {
            if a != b {
                codes.insert(format!("{a}{b}"));
            }
        }
    }
    if !currencies.is_empty() {
        codes.insert(format!("{PIVOT}{base}"));
        codes.insert(format!("{base}{PIVOT}"));
    }
    codes
}

/// Série inteira dos pares candidatos, lida de uma vez (a rentabilidade converte
/// dezenas de fluxos e fins de mês, cada um na sua data).
pub async fn load_fx_history(
    db: &DatabaseConnection,
    base: &str,
    currencies: &HashSet<String>,
) -> Result<FxHistory, AppError> {
    let codes = candidate_pair_codes(base, currencies);
    let mut pairs: HashMap<String, Vec<(NaiveDate, f64)>> = HashMap::new();
    if !codes.is_empty() {
        for row in stock_price_history::Entity::find()
            .filter(stock_price_history::Column::Ticker.is_in(codes))
            .all(db)
            .await?
        {
            if let Ok(date) = NaiveDate::parse_from_str(&row.price_date, "%Y-%m-%d") {
                pairs.entry(row.ticker).or_default().push((date, row.close_price));
            }
        }
    }
    Ok(FxHistory::new(pairs))
}

pub async fn base_currency(db: &DatabaseConnection, workspace_id: i32) -> Result<String, AppError> {
    Ok(workspace_settings::Entity::find()
        .filter(workspace_settings::Column::WorkspaceId.eq(workspace_id))
        .one(db)
        .await?
        .map(|row| row.base_currency)
        .unwrap_or_else(|| DEFAULT_BASE_CURRENCY.to_string()))
}

/// Moedas dos ativos com lançamento nas carteiras do workspace.
pub(crate) async fn workspace_asset_currencies(
    db: &DatabaseConnection,
    workspace_id: i32,
) -> Result<HashSet<String>, AppError> {
    let portfolio_ids: Vec<i32> = portfolio::Entity::find()
        .filter(portfolio::Column::WorkspaceId.eq(workspace_id))
        .all(db)
        .await?
        .into_iter()
        .map(|p| p.id)
        .collect();
    if portfolio_ids.is_empty() {
        return Ok(HashSet::new());
    }
    let asset_ids: Vec<i32> = transactions::Entity::find()
        .filter(transactions::Column::PortfolioId.is_in(portfolio_ids))
        .all(db)
        .await?
        .into_iter()
        .filter_map(|t| t.asset_id)
        .collect();
    if asset_ids.is_empty() {
        return Ok(HashSet::new());
    }
    Ok(assets::Entity::find()
        .filter(assets::Column::Id.is_in(asset_ids))
        .all(db)
        .await?
        .into_iter()
        .map(|a| a.currency)
        .collect())
}
