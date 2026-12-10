use std::collections::{HashMap, HashSet};

use chrono::NaiveDate;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder, Set,
    TransactionTrait, Unchanged,
};
use serde::{Deserialize, Serialize};

use crate::workspace_currency::{base_currency, load_fx_history, DEFAULT_BASE_CURRENCY};
use crate::financas::commands::loan::ensure_account_in_workspace;
use crate::financas::commands::general_transaction_category::{
    ensure_category_in_workspace, ensure_fees_category, ensure_taxes_category, taxes_and_fees_category_ids,
};
use crate::carteira::domain::currency_conversion::FxHistory;
use crate::entity::{bank_account, general_transaction};
use crate::error::AppError;
use crate::modules::{require_enabled, Module};

const RECEITA: &str = "receita";
pub(crate) const DESPESA: &str = "despesa";
const GENERAL_TRANSACTION_TYPES: [&str; 2] = [RECEITA, DESPESA];

fn validate_type(transaction_type: &str) -> Result<(), AppError> {
    if !GENERAL_TRANSACTION_TYPES.contains(&transaction_type) {
        return Err(AppError::InvalidGuard(format!(
            "transaction_type '{transaction_type}' inválido (esperado um de {GENERAL_TRANSACTION_TYPES:?})"
        )));
    }
    Ok(())
}

#[derive(Deserialize)]
pub struct CreateGeneralTransactionRequest {
    pub workspace_id: i32,
    pub bank_account_id: i32,
    pub transaction_type: String,
    pub category_id: Option<i32>,
    pub valor: f64,
    pub transaction_date: String,
    pub notes: Option<String>,
}

#[tauri::command]
pub async fn create_general_transaction(
    db: tauri::State<'_, DatabaseConnection>,
    request: CreateGeneralTransactionRequest,
) -> Result<general_transaction::Model, AppError> {
    require_enabled(db.inner(), Module::Financas).await?;
    create_general_transaction_in(db.inner(), request).await
}

pub async fn create_general_transaction_in<C: ConnectionTrait>(
    db: &C,
    request: CreateGeneralTransactionRequest,
) -> Result<general_transaction::Model, AppError> {
    validate_type(&request.transaction_type)?;
    ensure_category_in_workspace(db, request.workspace_id, request.category_id).await?;
    // A FK só garante que a conta existe, não que é deste workspace (e o erro dela é de banco, não tipado).
    ensure_account_in_workspace(db, request.bank_account_id, request.workspace_id).await?;

    let tx = general_transaction::ActiveModel {
        workspace_id: Set(request.workspace_id),
        bank_account_id: Set(request.bank_account_id),
        transaction_type: Set(request.transaction_type),
        category_id: Set(request.category_id),
        valor: Set(request.valor),
        transaction_date: Set(request.transaction_date),
        notes: Set(request.notes),
        created_at: Set(chrono::Utc::now().to_rfc3339()),
        ..Default::default()
    }
    .insert(db)
    .await?;

    Ok(tx)
}

#[derive(Deserialize)]
pub struct UpdateGeneralTransactionRequest {
    pub general_transaction_id: i32,
    pub bank_account_id: i32,
    pub transaction_type: String,
    pub category_id: Option<i32>,
    pub valor: f64,
    pub transaction_date: String,
    pub notes: Option<String>,
}

#[tauri::command]
pub async fn update_general_transaction(
    db: tauri::State<'_, DatabaseConnection>,
    request: UpdateGeneralTransactionRequest,
) -> Result<general_transaction::Model, AppError> {
    require_enabled(db.inner(), Module::Financas).await?;
    update_general_transaction_in(db.inner(), request).await
}

pub async fn update_general_transaction_in(
    db: &DatabaseConnection,
    request: UpdateGeneralTransactionRequest,
) -> Result<general_transaction::Model, AppError> {
    validate_type(&request.transaction_type)?;

    let existing = general_transaction::Entity::find_by_id(request.general_transaction_id)
        .one(db)
        .await?
        .ok_or_else(|| {
            AppError::NotFound(format!(
                "general transaction {}",
                request.general_transaction_id
            ))
        })?;
    if existing.transfer_id.is_some() {
        return Err(AppError::InvalidInput(
            "a transfer cannot be edited: delete it and create it again".to_string(),
        ));
    }
    // Só confere quando a categoria muda: um lançamento órfão herdado continua editável.
    if request.category_id != existing.category_id {
        ensure_category_in_workspace(db, existing.workspace_id, request.category_id).await?;
    }

    // Fase 19 — o lançamento herda a moeda da conta; mudar de conta só é
    // possível entre contas da mesma moeda (não há conversão do valor).
    if request.bank_account_id != existing.bank_account_id {
        // Só confere quando a conta muda: um lançamento legado numa conta de outro workspace continua editável.
        // Vem antes da moeda: a recusa de workspace vale também para uma conta de outra moeda.
        ensure_account_in_workspace(db, request.bank_account_id, existing.workspace_id).await?;
        let currency_of = |id: i32| async move {
            bank_account::Entity::find_by_id(id)
                .one(db)
                .await?
                .map(|a| a.currency)
                .ok_or_else(|| AppError::NotFound(format!("bank account {id}")))
        };
        let (from, to) = (
            currency_of(existing.bank_account_id).await?,
            currency_of(request.bank_account_id).await?,
        );
        if from != to {
            return Err(AppError::InvalidInput(format!(
                "cannot move a transaction from a {from} account to a {to} account"
            )));
        }
    }

    let updated = general_transaction::ActiveModel {
        id: Unchanged(existing.id),
        workspace_id: Unchanged(existing.workspace_id),
        bank_account_id: Set(request.bank_account_id),
        transaction_type: Set(request.transaction_type),
        category_id: Set(request.category_id),
        valor: Set(request.valor),
        transaction_date: Set(request.transaction_date),
        notes: Set(request.notes),
        ..Default::default()
    }
    .update(db)
    .await?;

    Ok(updated)
}

#[tauri::command]
pub async fn delete_general_transaction(
    db: tauri::State<'_, DatabaseConnection>,
    general_transaction_id: i32,
) -> Result<(), AppError> {
    require_enabled(db.inner(), Module::Financas).await?;
    delete_general_transaction_in(db.inner(), general_transaction_id).await
}

/// Apagar uma das duas linhas de uma transferência apaga a outra junto: uma
/// perna sozinha desbalancearia o saldo das contas.
pub async fn delete_general_transaction_in(
    db: &DatabaseConnection,
    general_transaction_id: i32,
) -> Result<(), AppError> {
    let existing = general_transaction::Entity::find_by_id(general_transaction_id)
        .one(db)
        .await?;
    match existing.and_then(|tx| tx.transfer_id) {
        Some(transfer_id) => {
            general_transaction::Entity::delete_many()
                .filter(general_transaction::Column::TransferId.eq(transfer_id))
                .exec(db)
                .await?;
        }
        None => {
            general_transaction::Entity::delete_by_id(general_transaction_id)
                .exec(db)
                .await?;
        }
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Transferência entre contas (Fase 19)
// ---------------------------------------------------------------------------

pub const TRANSFER_OUT: &str = "transferencia_saida";
pub const TRANSFER_IN: &str = "transferencia_entrada";

const COST_IOF: &str = "iof";
const COST_FEE: &str = "fee";

#[derive(Deserialize)]
pub struct CreateTransferRequest {
    pub workspace_id: i32,
    pub from_account_id: i32,
    pub to_account_id: i32,
    /// Quanto saiu, na moeda da conta de origem.
    pub valor_saida: f64,
    /// Quanto chegou, na moeda da conta de destino. Na mesma moeda tem de ser
    /// igual a `valor_saida`; em moedas diferentes é o que o extrato mostra,
    /// com spread e tarifa já embutidos.
    pub valor_entrada: f64,
    pub transaction_date: String,
    pub notes: Option<String>,
    /// Custos explícitos da operação (IOF, tarifa, remessa), debitados da conta de origem
    /// além de `valor_saida`. Vazio por padrão: quem não manda o campo segue como antes.
    #[serde(default)]
    pub costs: Vec<TransferCost>,
    /// Taxa de referência usada para estimar o spread (destino por 1 de origem), só entre moedas
    /// diferentes. Informação: fica gravada na perna de saída e não muda nenhum saldo.
    #[serde(default)]
    pub fx_reference: Option<f64>,
}

/// Um custo digitado pelo usuário, na moeda da conta de origem.
#[derive(Deserialize)]
pub struct TransferCost {
    /// `"iof"` (categoria Taxes) ou `"fee"` (categoria Fees).
    pub kind: String,
    pub valor: f64,
    pub notes: Option<String>,
}

#[derive(Serialize)]
pub struct TransferResult {
    pub transfer_id: i32,
    pub from_currency: String,
    pub to_currency: String,
    /// Entrada ÷ saída; `None` quando as duas contas têm a mesma moeda.
    pub effective_rate: Option<f64>,
}

#[tauri::command]
pub async fn create_transfer(
    db: tauri::State<'_, DatabaseConnection>,
    request: CreateTransferRequest,
) -> Result<TransferResult, AppError> {
    require_enabled(db.inner(), Module::Financas).await?;
    create_transfer_in(db.inner(), request).await
}

pub async fn create_transfer_in(
    db: &DatabaseConnection,
    request: CreateTransferRequest,
) -> Result<TransferResult, AppError> {
    for (field, value) in [("valor_saida", request.valor_saida), ("valor_entrada", request.valor_entrada)] {
        if !value.is_finite() || value <= 0.0 {
            return Err(AppError::InvalidInput(format!("{field} must be positive")));
        }
    }
    NaiveDate::parse_from_str(&request.transaction_date, "%Y-%m-%d")
        .map_err(|e| AppError::InvalidInput(format!("transaction_date inválida: {e}")))?;
    if request.from_account_id == request.to_account_id {
        return Err(AppError::InvalidInput("choose two different accounts".to_string()));
    }
    if let Some(reference) = request.fx_reference {
        if !reference.is_finite() || reference <= 0.0 {
            return Err(AppError::InvalidInput("fx_reference must be positive".to_string()));
        }
    }
    validate_costs(&request.costs)?;

    let txn = db.begin().await?;
    let from = ensure_account_in_workspace(&txn, request.from_account_id, request.workspace_id).await?;
    let to = ensure_account_in_workspace(&txn, request.to_account_id, request.workspace_id).await?;
    if from.currency == to.currency && (request.valor_entrada - request.valor_saida).abs() > 1e-9 {
        return Err(AppError::InvalidInput(
            "accounts in the same currency must receive exactly what left".to_string(),
        ));
    }
    if from.currency == to.currency && request.fx_reference.is_some() {
        return Err(AppError::InvalidInput("a reference rate only applies between different currencies".to_string()));
    }

    let leg = |account_id: i32, kind: &str, valor: f64| general_transaction::ActiveModel {
        workspace_id: Set(request.workspace_id),
        bank_account_id: Set(account_id),
        transaction_type: Set(kind.to_string()),
        category_id: Set(None),
        valor: Set(valor),
        transaction_date: Set(request.transaction_date.clone()),
        notes: Set(request.notes.clone()),
        created_at: Set(chrono::Utc::now().to_rfc3339()),
        ..Default::default()
    };
    // A referência fica só na perna de saída (a que dá o `transfer_id`): uma fonte, sem duas cópias que divirjam.
    let mut out_leg = leg(from.id, TRANSFER_OUT, request.valor_saida);
    out_leg.fx_reference_rate = Set(request.fx_reference);
    let out = out_leg.insert(&txn).await?;
    let transfer_id = out.id;
    let mut out: general_transaction::ActiveModel = out.into();
    out.transfer_id = Set(Some(transfer_id));
    out.update(&txn).await?;
    let mut incoming = leg(to.id, TRANSFER_IN, request.valor_entrada);
    incoming.transfer_id = Set(Some(transfer_id));
    incoming.insert(&txn).await?;

    // Cada custo é uma despesa na conta de origem presa à transferência pelo `transfer_id`: apagar
    // qualquer perna apaga o custo junto, e o saldo e o orçamento já tratam `despesa` como débito.
    insert_costs(&txn, request.workspace_id, from.id, &request.transaction_date, transfer_id, &request.costs).await?;
    txn.commit().await?;

    let same_currency = from.currency == to.currency;
    Ok(TransferResult {
        transfer_id,
        effective_rate: (!same_currency).then(|| request.valor_entrada / request.valor_saida),
        from_currency: from.currency,
        to_currency: to.currency,
    })
}

#[derive(Deserialize)]
pub struct UpdateTransferCostsRequest {
    pub workspace_id: i32,
    /// O id da perna de saída (o `transfer_id` das duas pernas e dos custos).
    pub transfer_id: i32,
    /// O conjunto **inteiro** de custos: substitui o que a transferência tinha. Vazio remove todos.
    pub costs: Vec<TransferCost>,
}

#[tauri::command]
pub async fn update_transfer_costs(
    db: tauri::State<'_, DatabaseConnection>,
    request: UpdateTransferCostsRequest,
) -> Result<(), AppError> {
    require_enabled(db.inner(), Module::Financas).await?;
    update_transfer_costs_in(db.inner(), request).await
}

/// Troca os custos de uma transferência pelos informados (ADR 0008). As pernas não são tocadas. Tudo numa
/// transação: qualquer recusa desfaz tudo, inclusive uma categoria Taxes/Fees criada no caminho.
pub async fn update_transfer_costs_in(
    db: &DatabaseConnection,
    request: UpdateTransferCostsRequest,
) -> Result<(), AppError> {
    validate_costs(&request.costs)?;

    let txn = db.begin().await?;
    // O id da transferência é o da perna de saída; um id de outro workspace, de outra perna, de um custo ou de um
    // lançamento comum não casa e é "não encontrado".
    let out = general_transaction::Entity::find_by_id(request.transfer_id)
        .filter(general_transaction::Column::WorkspaceId.eq(request.workspace_id))
        .filter(general_transaction::Column::TransactionType.eq(TRANSFER_OUT))
        .filter(general_transaction::Column::TransferId.eq(request.transfer_id))
        .one(&txn)
        .await?
        .ok_or_else(|| AppError::NotFound(format!("transfer {}", request.transfer_id)))?;

    let existing = general_transaction::Entity::find()
        .filter(general_transaction::Column::TransferId.eq(out.id))
        .filter(general_transaction::Column::TransactionType.eq(DESPESA))
        .all(&txn)
        .await?;
    // O tipo do custo (IOF ou tarifa) só existe como categoria, achada pelo nome. Uma linha fora de Taxes e Fees
    // (renomeada, apagada, sem categoria) não se reconhece: recusar é melhor que apagar sem saber o que era.
    // Só busca, sem criar: uma Taxes ou Fees apagada não pode renascer vazia por uma edição que não a usa. E
    // vale qualquer categoria com esse nome, porque não há unique em (workspace, nome).
    if !existing.is_empty() {
        let known = taxes_and_fees_category_ids(&txn, out.workspace_id).await?;
        if existing.iter().any(|row| !row.category_id.is_some_and(|id| known.contains(&id))) {
            txn.rollback().await?;
            return Err(AppError::InvalidInput(
                "a cost of this transfer is not in the Taxes or Fees category: delete the transfer and create it again"
                    .to_string(),
            ));
        }
    }

    general_transaction::Entity::delete_many()
        .filter(general_transaction::Column::TransferId.eq(out.id))
        .filter(general_transaction::Column::TransactionType.eq(DESPESA))
        .exec(&txn)
        .await?;
    insert_costs(&txn, out.workspace_id, out.bank_account_id, &out.transaction_date, out.id, &request.costs).await?;
    txn.commit().await?;
    Ok(())
}

fn validate_costs(costs: &[TransferCost]) -> Result<(), AppError> {
    for cost in costs {
        if !matches!(cost.kind.as_str(), COST_IOF | COST_FEE) {
            return Err(AppError::InvalidInput(format!("unknown cost kind '{}'", cost.kind)));
        }
        if !cost.valor.is_finite() || cost.valor <= 0.0 {
            return Err(AppError::InvalidInput("cost valor must be positive".to_string()));
        }
    }
    Ok(())
}

/// Grava cada custo como uma despesa na conta de origem, na data da perna de saída, presa à transferência pelo
/// `transfer_id` (Taxes para o IOF, Fees para tarifa e remessa). Comum ao criar e ao editar.
async fn insert_costs<C: ConnectionTrait>(
    db: &C,
    workspace_id: i32,
    account_id: i32,
    date: &str,
    transfer_id: i32,
    costs: &[TransferCost],
) -> Result<(), AppError> {
    for cost in costs {
        let category_id = if cost.kind == COST_IOF {
            ensure_taxes_category(db, workspace_id).await?
        } else {
            ensure_fees_category(db, workspace_id).await?
        };
        general_transaction::ActiveModel {
            workspace_id: Set(workspace_id),
            bank_account_id: Set(account_id),
            transaction_type: Set(DESPESA.to_string()),
            category_id: Set(Some(category_id)),
            valor: Set(cost.valor),
            transaction_date: Set(date.to_string()),
            notes: Set(cost.notes.clone()),
            transfer_id: Set(Some(transfer_id)),
            created_at: Set(chrono::Utc::now().to_rfc3339()),
            ..Default::default()
        }
        .insert(db)
        .await?;
    }
    Ok(())
}

/// Distância máxima, em dias, entre a data da transferência e o ponto do histórico que serve de
/// referência: mais longe que isso, é melhor não sugerir nada do que sugerir um número enganoso.
const REFERENCE_MAX_GAP_DAYS: i64 = 3;

/// Taxa de referência para estimar o spread de uma transferência: quanto vale 1 `from_currency` em
/// `to_currency` na `date` (`"YYYY-MM-DD"`), pelo fechamento diário já coletado. `None` quando o par
/// não tem série (direta, inversa ou via USD) ou o ponto mais próximo passa de
/// `REFERENCE_MAX_GAP_DAYS`. Só sugere: o campo do diálogo é editável e nada disso é gravado.
#[tauri::command]
pub async fn suggest_fx_reference(
    db: tauri::State<'_, DatabaseConnection>,
    from_currency: String,
    to_currency: String,
    date: String,
) -> Result<Option<f64>, AppError> {
    require_enabled(db.inner(), Module::Financas).await?;
    suggest_fx_reference_in(db.inner(), &from_currency, &to_currency, &date).await
}

pub async fn suggest_fx_reference_in(
    db: &DatabaseConnection,
    from_currency: &str,
    to_currency: &str,
    date: &str,
) -> Result<Option<f64>, AppError> {
    let date = NaiveDate::parse_from_str(date, "%Y-%m-%d")
        .map_err(|e| AppError::InvalidInput(format!("date inválida: {e}")))?;
    let (from, to) = (from_currency.to_uppercase(), to_currency.to_uppercase());
    let history = load_fx_history(db, &to, &HashSet::from([from.clone()])).await?;
    Ok(history.rate_on_within(&from, &to, date, REFERENCE_MAX_GAP_DAYS))
}

/// Lançamento com a moeda da conta e o valor na moeda base do Workspace, pela
/// taxa do dia do lançamento (o mesmo critério do orçamento). `valor_in_base`
/// é `None` quando não há rota de câmbio para o par.
#[derive(Serialize)]
pub struct GeneralTransactionView {
    #[serde(flatten)]
    pub transaction: general_transaction::Model,
    pub currency: String,
    pub valor_in_base: Option<f64>,
}

/// `valor` de `from` para `base` pela taxa de `date` (`"YYYY-MM-DD"`); data
/// ilegível ou par sem série dá `None`. Função pura, sem I/O.
fn convert_on(valor: f64, from: &str, base: &str, date: &str, history: &FxHistory) -> Option<f64> {
    let date = NaiveDate::parse_from_str(date, "%Y-%m-%d").ok()?;
    history.rate_on(from, base, date).map(|rate| valor * rate)
}

#[tauri::command]
pub async fn list_general_transactions(
    db: tauri::State<'_, DatabaseConnection>,
    workspace_id: i32,
) -> Result<Vec<GeneralTransactionView>, AppError> {
    require_enabled(db.inner(), Module::Financas).await?;
    list_transactions_view(db.inner(), workspace_id).await
}

pub async fn list_transactions_view(
    db: &DatabaseConnection,
    workspace_id: i32,
) -> Result<Vec<GeneralTransactionView>, AppError> {
    let transactions = general_transaction::Entity::find()
        .filter(general_transaction::Column::WorkspaceId.eq(workspace_id))
        .order_by_desc(general_transaction::Column::TransactionDate)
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

    Ok(transactions
        .into_iter()
        .map(|transaction| {
            let currency = account_currency
                .get(&transaction.bank_account_id)
                .cloned()
                .unwrap_or_else(|| DEFAULT_BASE_CURRENCY.to_string());
            let valor_in_base =
                convert_on(transaction.valor, &currency, &base, &transaction.transaction_date, &history);
            GeneralTransactionView { transaction, currency, valor_in_base }
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usd_brl_history() -> FxHistory {
        FxHistory::new(HashMap::from([(
            "USDBRL".to_string(),
            vec![
                (NaiveDate::from_ymd_opt(2026, 1, 2).unwrap(), 5.0),
                (NaiveDate::from_ymd_opt(2026, 1, 10).unwrap(), 6.0),
            ],
        )]))
    }

    #[test]
    fn convert_on_uses_the_rate_of_the_transaction_day() {
        // US$ 100 a 5,00 no dia 02 = R$ 500; a 6,00 no dia 10 = R$ 600.
        let history = usd_brl_history();
        assert_eq!(convert_on(100.0, "USD", "BRL", "2026-01-02", &history), Some(500.0));
        assert_eq!(convert_on(100.0, "USD", "BRL", "2026-01-10", &history), Some(600.0));
    }

    #[test]
    fn convert_on_takes_the_nearest_day_when_the_day_has_no_rate() {
        // Dia 04 está a 2 dias do 02 e a 6 do 10: vale a taxa 5,00.
        assert_eq!(convert_on(100.0, "USD", "BRL", "2026-01-04", &usd_brl_history()), Some(500.0));
    }

    #[test]
    fn convert_on_without_a_route_or_a_readable_date_is_none() {
        let history = usd_brl_history();
        assert_eq!(convert_on(100.0, "PYG", "BRL", "2026-01-02", &history), None);
        assert_eq!(convert_on(100.0, "USD", "BRL", "02/01/2026", &history), None);
    }

    #[test]
    fn convert_on_in_the_base_currency_is_the_value_itself() {
        assert_eq!(convert_on(42.5, "BRL", "BRL", "2026-01-02", &usd_brl_history()), Some(42.5));
    }

    #[test]
    fn validate_type_accepts_receita_and_despesa() {
        assert!(validate_type("receita").is_ok());
        assert!(validate_type("despesa").is_ok());
    }

    #[test]
    fn validate_type_rejects_unknown_type() {
        assert!(validate_type("parcela_divida").is_err());
    }
}
