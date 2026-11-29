// Coleta de dados de um ativo: o trinco que serializa as coletas, o resumo devolvido ao app e a
// escolha do coletor pela classe do ativo. Moram na raiz, e não em `commands/collector.rs`, para
// a camada de dados (`ingestion.rs`) não depender de um comando Tauri (ADR 0007, passo 2). Os
// comandos continuam em `commands/collector.rs` e `commands/fii.rs`.

use std::sync::atomic::{AtomicBool, Ordering};

use sea_orm::DatabaseConnection;
use serde::Serialize;

use crate::error::AppError;
use crate::finance_api::{
    crypto as finance_api_crypto, fx as finance_api_fx, metals as finance_api_metals, reit as finance_api_reit,
    stocks as finance_api_stocks, us_stock as finance_api_us_stock,
};

#[derive(Serialize)]
pub struct CollectorSummary {
    pub success: bool,
    pub output: String,
}

/// Fase 33 — o trinco que serializa as coletas. `acquire` falha com
/// `CollectorBusy` se outra coleta (manual ou agendada) está rodando, e o `Drop`
/// libera mesmo se a tarefa for cancelada no meio.
pub struct CollectorGuard<'a>(&'a AtomicBool);

impl<'a> CollectorGuard<'a> {
    pub fn acquire(lock: &'a AtomicBool) -> Result<Self, AppError> {
        if lock.swap(true, Ordering::SeqCst) {
            return Err(AppError::CollectorBusy);
        }
        Ok(CollectorGuard(lock))
    }
}

impl Drop for CollectorGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

// `asset_class` distingue "cripto" (fonte CoinGecko, `--crypto-ticker`,
// Sessão 51), "metal" (fonte Yahoo sem `.SA` — COMEX, `--metal-ticker`,
// Sessão 55) e "acao_internacional" (Yahoo sem `.SA` — ação americana,
// `--us-ticker`) do resto (Ação BR/FII/ETF/BDR, todos o mesmo endpoint Yahoo
// `.SA`) — ver PHASE.md item 8. `None` preserva o comportamento anterior
// (chamadores que não sabem/não precisam distinguir classe, ex.: os
// formulários de valuation via `useTickerCollector`).
//
// Cada branch chama o coletor da classe: `_` usa `finance_api::stocks`,
// "cripto"/"metal" usam `finance_api::{crypto,metals}` e
// "acao_internacional"/"reit"/"etf_us" usam `finance_api::{us_stock,reit}`.
/// Coleta um ativo pelo coletor da sua classe (ver o comentário acima). Sem o
/// trinco: quem chama (o comando ou a ingestão diária) já o segura.
pub async fn collect_asset(
    db: &DatabaseConnection,
    ticker: &str,
    asset_class: Option<&str>,
) -> Result<CollectorSummary, AppError> {
    let summary = |output: String| CollectorSummary { success: true, output };
    match asset_class {
        Some("cripto") => {
            let r = finance_api_crypto::collect_ticker(db, ticker).await?;
            // Histórico longo em BRL para o backtest, em melhor esforço: se falhar, a cotação já gravada fica.
            let _ = collect_crypto_brl_history(db, &[ticker.to_string()]).await;
            Ok(summary(format!(
                "{} ({}): US$ {:.2} — {} history point(s) — Fear & Greed: {} ({})",
                r.symbol, r.name, r.price, r.history_points, r.fear_greed_value, r.fear_greed_classification,
            )))
        }
        Some("metal") => finance_api_metals::collect_ticker(db, ticker).await.map(|r| {
            summary(format!(
                "{} ({}): US$ {:.2}/oz — {} history point(s)",
                r.ticker, r.name, r.price, r.history_points,
            ))
        }),
        Some("acao_internacional") => {
            finance_api_us_stock::run_us_stock_collector(db, &[ticker.to_string()]).await.map(summary)
        }
        Some("reit") => finance_api_reit::run_reit_collector(db, &[ticker.to_string()]).await.map(summary),
        Some("etf_us") => {
            finance_api_us_stock::run_etf_us_collector(db, &[ticker.to_string()]).await.map(summary)
        }
        _ => finance_api_stocks::run_stock_collector(db, &[ticker.to_string()]).await.map(summary),
    }
}

// Histórico de cripto em reais (P21): o Yahoo não tem par `-BRL`, então a série vem de `TICKER-USD` × o câmbio
// USDBRL. Garante o par antes (coleta em melhor esforço: com a série já guardada, uma falha de rede não impede a
// conversão) e o entrega já carregado à coleta, que fica em `finance_api` sem depender de `commands`.
pub(crate) async fn collect_crypto_brl_history(db: &DatabaseConnection, tickers: &[String]) -> Result<usize, AppError> {
    let _ = finance_api_fx::collect_pair(db, "USD", "BRL").await;
    let currencies = std::collections::HashSet::from(["USD".to_string()]);
    let fx = crate::workspace_currency::load_fx_history(db, "BRL", &currencies).await?;
    crate::finance_api::adjusted_close::collect_crypto_brl(db, tickers, &fx).await
}
