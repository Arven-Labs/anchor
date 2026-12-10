use std::collections::{HashMap, HashSet};

use chrono::NaiveDate;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder, Set,
    TransactionTrait, Unchanged,
};
use serde::{Deserialize, Serialize};

use crate::workspace_currency::{base_currency, load_fx_history, DEFAULT_BASE_CURRENCY};
use crate::carteira::domain::currency_conversion::FxHistory;
use crate::entity::{bank_account, general_transaction, general_transaction_category};
use crate::error::AppError;
use crate::modules::{require_enabled, Module};

const TAXES_CATEGORY: &str = "Taxes";
const YIELD_CATEGORY: &str = "Yield";
const FEES_CATEGORY: &str = "Fees";

/// Categoria "Taxes" do Workspace, criada se ainda não existir (DARF e IR retido
/// de renda fixa caem nela).
pub(crate) async fn ensure_taxes_category<C: sea_orm::ConnectionTrait>(
    db: &C,
    workspace_id: i32,
) -> Result<i32, AppError> {
    ensure_category(db, workspace_id, TAXES_CATEGORY).await
}

/// Categoria "Yield" do Workspace, criada se ainda não existir (rendimento de renda fixa e
/// a receita da conciliação pelo saldo caem nela).
pub(crate) async fn ensure_yield_category<C: sea_orm::ConnectionTrait>(
    db: &C,
    workspace_id: i32,
) -> Result<i32, AppError> {
    ensure_category(db, workspace_id, YIELD_CATEGORY).await
}

/// Categoria "Fees" do Workspace, criada se ainda não existir (tarifa e remessa de
/// uma transferência ou câmbio).
pub(crate) async fn ensure_fees_category<C: sea_orm::ConnectionTrait>(
    db: &C,
    workspace_id: i32,
) -> Result<i32, AppError> {
    ensure_category(db, workspace_id, FEES_CATEGORY).await
}

/// Ids de TODAS as categorias "Taxes" e "Fees" do Workspace, sem criar nenhuma. Não há unique em
/// (`workspace_id`, `nome`), então pode haver mais de uma de cada (o `ensure_category` devolve a de menor id). Serve a
/// quem precisa reconhecer uma linha pelo nome da categoria (a edição de custo de transferência).
pub(crate) async fn taxes_and_fees_category_ids<C: sea_orm::ConnectionTrait>(
    db: &C,
    workspace_id: i32,
) -> Result<Vec<i32>, AppError> {
    Ok(general_transaction_category::Entity::find()
        .filter(general_transaction_category::Column::WorkspaceId.eq(workspace_id))
        .filter(general_transaction_category::Column::Nome.is_in([TAXES_CATEGORY, FEES_CATEGORY]))
        .all(db)
        .await?
        .into_iter()
        .map(|category| category.id)
        .collect())
}

/// Confere que a categoria de um lançamento existe e é do workspace dele (`None` sempre passa). O banco não tem FK em
/// `general_transactions.category_id`, e um id que não aponta para uma categoria do workspace faz o arquivo exportado
/// não importar (`workspace_file.rs`); por isso cada porta de entrada do valor confere (criar, atualizar e, pelo
/// criar, a confirmação de extrato). O texto da categoria apagada diz o que fazer (a pessoa o vê no formulário de
/// novo lançamento e na revisão de extrato); o de outro workspace só se alcança por chamada direta do IPC, porque a
/// lista da tela traz só as categorias do workspace. Limite conhecido: sem FK, a categoria pode ser apagada entre
/// esta leitura e a gravação (o SQLite local serializa as escritas; a janela é de milissegundos).
pub(crate) async fn ensure_category_in_workspace<C: sea_orm::ConnectionTrait>(
    db: &C,
    workspace_id: i32,
    category_id: Option<i32>,
) -> Result<(), AppError> {
    let Some(category_id) = category_id else {
        return Ok(());
    };
    let category = general_transaction_category::Entity::find_by_id(category_id)
        .one(db)
        .await?
        .ok_or_else(|| {
            AppError::InvalidInput(
                "the category does not exist (it may have been deleted): choose another category, or leave it blank"
                    .to_string(),
            )
        })?;
    if category.workspace_id != workspace_id {
        return Err(AppError::InvalidInput("the category belongs to another workspace".to_string()));
    }
    Ok(())
}

/// Recusa um nome que outra categoria do mesmo workspace já usa. A comparação é exata, a mesma do
/// `ensure_category` e da tela (`costKindOf`): "taxes" e "Taxes" são categorias diferentes.
async fn refuse_taken_name(
    db: &DatabaseConnection,
    workspace_id: i32,
    nome: &str,
) -> Result<(), AppError> {
    let taken = general_transaction_category::Entity::find()
        .filter(general_transaction_category::Column::WorkspaceId.eq(workspace_id))
        .filter(general_transaction_category::Column::Nome.eq(nome))
        .one(db)
        .await?
        .is_some();
    if taken {
        return Err(AppError::InvalidInput(format!(
            "a category named '{nome}' already exists in this workspace: choose another name, or rename the other one"
        )));
    }
    Ok(())
}

async fn ensure_category<C: sea_orm::ConnectionTrait>(
    db: &C,
    workspace_id: i32,
    name: &str,
) -> Result<i32, AppError> {
    // Pode haver mais de uma com o mesmo nome já gravada (bases antigas, SQL direto, arquivo de workspace importado
    // que já as trazia; e, em tese, duas chamadas ao mesmo tempo, não medido): a de menor id vence, senão o
    // resultado dependeria do plano de consulta, que o SQL não fixa sem `ORDER BY`.
    if let Some(category) = general_transaction_category::Entity::find()
        .filter(general_transaction_category::Column::WorkspaceId.eq(workspace_id))
        .filter(general_transaction_category::Column::Nome.eq(name))
        .order_by_asc(general_transaction_category::Column::Id)
        .one(db)
        .await?
    {
        return Ok(category.id);
    }
    Ok(general_transaction_category::ActiveModel {
        workspace_id: Set(workspace_id),
        nome: Set(name.to_string()),
        limite_mensal: Set(None),
        created_at: Set(chrono::Utc::now().to_rfc3339()),
        ..Default::default()
    }
    .insert(db)
    .await?
    .id)
}

#[derive(Deserialize)]
pub struct CreateGeneralTransactionCategoryRequest {
    pub workspace_id: i32,
    pub nome: String,
    pub limite_mensal: Option<f64>,
}

#[tauri::command]
pub async fn create_general_transaction_category(
    db: tauri::State<'_, DatabaseConnection>,
    request: CreateGeneralTransactionCategoryRequest,
) -> Result<general_transaction_category::Model, AppError> {
    require_enabled(db.inner(), Module::Financas).await?;
    create_category_in(db.inner(), request).await
}

/// O limite mensal é vazio (sem limite) ou um número finito maior que zero, a mesma regra do celular
/// (`general_finance_repository.dart`). O desktop só compara `spent_this_month > limite` e mostra o número, então
/// o motivo é a paridade com o celular, que divide o gasto pelo limite (limite 0 com gasto 0 dá NaN), e o dado
/// ruim: com limite negativo a categoria aparece "estourada" mesmo sem gasto. Não finito não chega pelo IPC (o JSON
/// do Tauri não carrega NaN nem Infinity); a regra o recusa para o comando valer sozinho. A importação de arquivo
/// de Workspace grava as linhas cruas e não passa por aqui.
fn refuse_invalid_limit(limit: Option<f64>) -> Result<(), AppError> {
    match limit {
        Some(value) if !(value.is_finite() && value > 0.0) => Err(AppError::InvalidInput(
            "the monthly limit must be a finite number greater than zero (leave it empty for no limit)".to_string(),
        )),
        _ => Ok(()),
    }
}

pub async fn create_category_in(
    db: &DatabaseConnection,
    request: CreateGeneralTransactionCategoryRequest,
) -> Result<general_transaction_category::Model, AppError> {
    refuse_invalid_limit(request.limite_mensal)?;
    refuse_taken_name(db, request.workspace_id, &request.nome).await?;
    let category = general_transaction_category::ActiveModel {
        workspace_id: Set(request.workspace_id),
        nome: Set(request.nome),
        limite_mensal: Set(request.limite_mensal),
        created_at: Set(chrono::Utc::now().to_rfc3339()),
        ..Default::default()
    }
    .insert(db)
    .await?;

    Ok(category)
}

#[derive(Deserialize)]
pub struct UpdateGeneralTransactionCategoryRequest {
    pub general_transaction_category_id: i32,
    pub nome: String,
    pub limite_mensal: Option<f64>,
}

#[tauri::command]
pub async fn update_general_transaction_category(
    db: tauri::State<'_, DatabaseConnection>,
    request: UpdateGeneralTransactionCategoryRequest,
) -> Result<general_transaction_category::Model, AppError> {
    require_enabled(db.inner(), Module::Financas).await?;
    update_category_in(db.inner(), request).await
}

pub async fn update_category_in(
    db: &DatabaseConnection,
    request: UpdateGeneralTransactionCategoryRequest,
) -> Result<general_transaction_category::Model, AppError> {
    let existing =
        general_transaction_category::Entity::find_by_id(request.general_transaction_category_id)
            .one(db)
            .await?
            .ok_or_else(|| {
                AppError::NotFound(format!(
                    "general transaction category {}",
                    request.general_transaction_category_id
                ))
            })?;

    // Só um limite NOVO é checado: uma base antiga pode ter 0 ou um valor negativo (o comando os aceitava), e a
    // categoria continua podendo ser renomeada com o limite que já tinha. `NaN != x` é sempre verdadeiro, então
    // ele é checado (e recusado).
    if request.limite_mensal != existing.limite_mensal {
        refuse_invalid_limit(request.limite_mensal)?;
    }

    // Só um nome NOVO é checado: uma duplicata que já existe numa base antiga continua com o limite editável.
    if request.nome != existing.nome {
        refuse_taken_name(db, existing.workspace_id, &request.nome).await?;
    }

    let updated = general_transaction_category::ActiveModel {
        id: Unchanged(existing.id),
        workspace_id: Unchanged(existing.workspace_id),
        nome: Set(request.nome),
        limite_mensal: Set(request.limite_mensal),
        ..Default::default()
    }
    .update(db)
    .await?;

    Ok(updated)
}

#[tauri::command]
pub async fn delete_general_transaction_category(
    db: tauri::State<'_, DatabaseConnection>,
    general_transaction_category_id: i32,
) -> Result<(), AppError> {
    require_enabled(db.inner(), Module::Financas).await?;
    delete_category_in(db.inner(), general_transaction_category_id).await
}

/// Apaga a categoria e solta os lançamentos dela (`category_id` nulo), numa transação: o banco não tem FK em
/// `general_transactions.category_id`, e um id que aponta para uma linha que não existe mais faz o arquivo
/// exportado do Workspace não importar ("aponta para ... que não está no arquivo", `workspace_file.rs`).
pub async fn delete_category_in(db: &DatabaseConnection, category_id: i32) -> Result<(), AppError> {
    let txn = db.begin().await?;
    general_transaction::Entity::update_many()
        .set(general_transaction::ActiveModel {
            category_id: Set(None),
            ..Default::default()
        })
        .filter(general_transaction::Column::CategoryId.eq(category_id))
        .exec(&txn)
        .await?;
    general_transaction_category::Entity::delete_by_id(category_id)
        .exec(&txn)
        .await?;
    txn.commit().await?;

    Ok(())
}

#[derive(Serialize)]
pub struct GeneralTransactionCategoryView {
    pub id: i32,
    pub workspace_id: i32,
    pub nome: String,
    pub limite_mensal: Option<f64>,
    pub created_at: String,
    /// Fase 19 — gasto do mês na moeda base do workspace, que é também a moeda
    /// do `limite_mensal`.
    pub spent_this_month: f64,
    pub base_currency: String,
    /// Despesas do mês deixadas de fora do gasto por falta de rota de câmbio.
    pub spent_missing_fx: usize,
    /// Lançamentos (de qualquer tipo) que apontam para a categoria: quantos ficam sem categoria se ela
    /// for apagada.
    pub transaction_count: usize,
}

/// Soma o `valor` das transações `despesa` daquela categoria cujo
/// `transaction_date` cai no mês `month_prefix` (`"YYYY-MM"`) — limite de
/// orçamento é sobre gasto, não sobre `receita`/`parcela_divida`. Cada despesa
/// entra na moeda base, pela moeda da conta e a taxa da data dela; sem rota de
/// câmbio fica fora da soma e é contada. Função pura (sem I/O), mesmo espírito
/// de `compute_balances` (`commands/bank_account.rs`).
fn compute_spent_this_month(
    transactions: &[general_transaction::Model],
    category_id: i32,
    month_prefix: &str,
    account_currency: &HashMap<i32, String>,
    base: &str,
    history: &FxHistory,
) -> (f64, usize) {
    let mut spent = 0.0;
    let mut missing = 0;
    for tx in transactions.iter().filter(|tx| {
        tx.transaction_type == "despesa"
            && tx.category_id == Some(category_id)
            && tx.transaction_date.starts_with(month_prefix)
    }) {
        let currency = account_currency.get(&tx.bank_account_id).map_or(DEFAULT_BASE_CURRENCY, String::as_str);
        let rate = NaiveDate::parse_from_str(&tx.transaction_date, "%Y-%m-%d")
            .ok()
            .and_then(|date| history.rate_on(currency, base, date));
        match rate {
            Some(rate) => spent += tx.valor * rate,
            None => missing += 1,
        }
    }
    (spent, missing)
}

#[tauri::command]
pub async fn list_general_transaction_categories(
    db: tauri::State<'_, DatabaseConnection>,
    workspace_id: i32,
) -> Result<Vec<GeneralTransactionCategoryView>, AppError> {
    require_enabled(db.inner(), Module::Financas).await?;
    list_categories_view(db.inner(), workspace_id).await
}

pub async fn list_categories_view(
    db: &DatabaseConnection,
    workspace_id: i32,
) -> Result<Vec<GeneralTransactionCategoryView>, AppError> {
    let categories = general_transaction_category::Entity::find()
        .filter(general_transaction_category::Column::WorkspaceId.eq(workspace_id))
        .all(db)
        .await?;

    let transactions = general_transaction::Entity::find()
        .filter(general_transaction::Column::WorkspaceId.eq(workspace_id))
        .all(db)
        .await?;

    let account_currency: HashMap<i32, String> = bank_account::Entity::find()
        .filter(bank_account::Column::WorkspaceId.eq(workspace_id))
        .all(db)
        .await?
        .into_iter()
        .map(|a| (a.id, a.currency))
        .collect();
    let base = base_currency(db, workspace_id).await?;
    let currencies: HashSet<String> = account_currency.values().cloned().collect();
    let history = load_fx_history(db, &base, &currencies).await?;

    let month_prefix = chrono::Utc::now().format("%Y-%m").to_string();

    Ok(categories
        .into_iter()
        .map(|category| {
            let (spent_this_month, spent_missing_fx) = compute_spent_this_month(
                &transactions,
                category.id,
                &month_prefix,
                &account_currency,
                &base,
                &history,
            );
            GeneralTransactionCategoryView {
                spent_this_month,
                spent_missing_fx,
                transaction_count: transactions
                    .iter()
                    .filter(|tx| tx.category_id == Some(category.id))
                    .count(),
                base_currency: base.clone(),
                id: category.id,
                workspace_id: category.workspace_id,
                nome: category.nome,
                limite_mensal: category.limite_mensal,
                created_at: category.created_at,
            }
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tx(
        category_id: Option<i32>,
        transaction_type: &str,
        valor: f64,
        date: &str,
    ) -> general_transaction::Model {
        general_transaction::Model {
            id: 0,
            workspace_id: 1,
            bank_account_id: 1,
            transaction_type: transaction_type.to_string(),
            category_id,
            valor,
            transaction_date: date.to_string(),
            notes: None,
            created_at: "2026-08-11T00:00:00Z".to_string(),
            transfer_id: None,
            fx_reference_rate: None,
        }
    }

    // Conta 1 em BRL com base BRL: a taxa é 1 sem precisar de histórico de câmbio.
    fn spent(transactions: &[general_transaction::Model], category_id: i32, month: &str) -> f64 {
        let accounts = HashMap::from([(1, "BRL".to_string())]);
        compute_spent_this_month(
            transactions,
            category_id,
            month,
            &accounts,
            "BRL",
            &FxHistory::new(HashMap::new()),
        )
        .0
    }

    #[test]
    fn compute_spent_this_month_converts_each_expense_at_its_own_date() {
        let history = FxHistory::new(HashMap::from([(
            "USDBRL".to_string(),
            vec![
                (NaiveDate::from_ymd_opt(2026, 8, 1).unwrap(), 5.0),
                (NaiveDate::from_ymd_opt(2026, 8, 20).unwrap(), 6.0),
            ],
        )]));
        let accounts = HashMap::from([(1, "BRL".to_string()), (2, "USD".to_string())]);
        let mut usd_early = tx(Some(1), "despesa", 10.0, "2026-08-02");
        usd_early.bank_account_id = 2;
        let mut usd_late = tx(Some(1), "despesa", 10.0, "2026-08-19");
        usd_late.bank_account_id = 2;
        let transactions = vec![tx(Some(1), "despesa", 100.0, "2026-08-05"), usd_early, usd_late];

        let (total, missing) =
            compute_spent_this_month(&transactions, 1, "2026-08", &accounts, "BRL", &history);
        assert_eq!(missing, 0);
        assert!((total - (100.0 + 10.0 * 5.0 + 10.0 * 6.0)).abs() < 1e-9);
    }

    #[test]
    fn compute_spent_this_month_leaves_out_and_counts_an_expense_without_a_rate() {
        let accounts = HashMap::from([(1, "BRL".to_string()), (2, "USD".to_string())]);
        let mut usd = tx(Some(1), "despesa", 10.0, "2026-08-02");
        usd.bank_account_id = 2;
        let transactions = vec![tx(Some(1), "despesa", 100.0, "2026-08-05"), usd];

        let (total, missing) = compute_spent_this_month(
            &transactions,
            1,
            "2026-08",
            &accounts,
            "BRL",
            &FxHistory::new(HashMap::new()),
        );
        assert_eq!((total, missing), (100.0, 1));
    }

    #[test]
    fn compute_spent_this_month_is_zero_for_no_transactions() {
        assert_eq!(spent(&[], 1, "2026-08"), 0.0);
    }

    #[test]
    fn compute_spent_this_month_sums_despesa_for_category_and_month() {
        let transactions = vec![
            tx(Some(1), "despesa", 100.0, "2026-08-05"),
            tx(Some(1), "despesa", 50.0, "2026-08-20"),
        ];
        assert_eq!(spent(&transactions, 1, "2026-08"), 150.0);
    }

    #[test]
    fn compute_spent_this_month_ignores_receita() {
        let transactions = vec![tx(Some(1), "receita", 100.0, "2026-08-05")];
        assert_eq!(spent(&transactions, 1, "2026-08"), 0.0);
    }

    #[test]
    fn compute_spent_this_month_ignores_other_category() {
        let transactions = vec![tx(Some(2), "despesa", 100.0, "2026-08-05")];
        assert_eq!(spent(&transactions, 1, "2026-08"), 0.0);
    }

    #[test]
    fn compute_spent_this_month_ignores_other_month() {
        let transactions = vec![tx(Some(1), "despesa", 100.0, "2026-07-31")];
        assert_eq!(spent(&transactions, 1, "2026-08"), 0.0);
    }
}
