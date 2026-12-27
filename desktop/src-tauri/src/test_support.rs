// Apoio dos testes de fluxo: um banco SQLite em memória com o schema **real**
// (as mesmas migrations do app) e construtores das linhas que os fluxos
// precisam. Também instala o alocador global do binário de teste, que conta
// alocações grandes (P51). Só compila em teste.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use sea_orm::{ActiveModelTrait, ConnectOptions, Database, DatabaseConnection, Set};

use crate::entity::{assets, bank_account, general_transaction, portfolio, transactions, workspace};

thread_local! {
    static BIG_ALLOC_MIN: Cell<usize> = const { Cell::new(usize::MAX) };
    static BIG_ALLOCS: Cell<usize> = const { Cell::new(0) };
}

/// Alocador do binário de teste: repassa ao do sistema e conta as alocações grandes da thread que
/// pediu a contagem (P51: prova que o corpo do PUT não é copiado por endereço).
struct CountingAllocator;

fn note_allocation(size: usize) {
    // `try_with`: o alocador também roda enquanto a thread destrói as próprias variáveis.
    let _ = BIG_ALLOC_MIN.try_with(|min| {
        if size >= min.get() {
            let _ = BIG_ALLOCS.try_with(|count| count.set(count.get() + 1));
        }
    });
}

// SAFETY: cada método repassa os mesmos argumentos ao `System`, que cumpre o contrato; a contagem
// só mexe em `Cell`s da própria thread e não aloca.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        note_allocation(layout.size());
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        note_allocation(layout.size());
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        note_allocation(new_size);
        unsafe { System.realloc(ptr, layout, new_size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static TEST_ALLOCATOR: CountingAllocator = CountingAllocator;

/// Começa a contar, nesta thread, as alocações de `min` bytes ou mais.
pub fn count_allocations_of_at_least(min: usize) {
    BIG_ALLOCS.with(|count| count.set(0));
    BIG_ALLOC_MIN.with(|threshold| threshold.set(min));
}

/// Para de contar e devolve quantas houve.
pub fn counted_allocations() -> usize {
    BIG_ALLOC_MIN.with(|threshold| threshold.set(usize::MAX));
    BIG_ALLOCS.with(Cell::get)
}

/// Banco em memória já migrado. **Uma conexão só**: com `sqlite::memory:` cada
/// conexão do pool enxerga um banco vazio e diferente, e as tabelas criadas
/// pela migration sumiriam nas consultas seguintes.
pub async fn memory_db() -> DatabaseConnection {
    // Nenhum teste vai à rede: a estimativa automática do porquinho (disparada ao fechar a revisão de um extrato)
    // respeita esta variável e só lê a Selic gravada.
    std::env::set_var(crate::ingestion::DISABLE_ENV, "1");
    let mut options = ConnectOptions::new("sqlite::memory:");
    options.max_connections(1).min_connections(1).sqlx_logging(false);
    let db = Database::connect(options).await.expect("connect to in-memory sqlite");
    crate::db::migrate(&db).await.expect("run migrations on the in-memory database");
    db
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339()
}

pub async fn workspace(db: &DatabaseConnection, name: &str) -> workspace::Model {
    workspace::ActiveModel {
        name: Set(name.to_string()),
        created_at: Set(now()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("insert workspace")
}

pub async fn portfolio(db: &DatabaseConnection, workspace_id: i32, name: &str) -> portfolio::Model {
    portfolio::ActiveModel {
        workspace_id: Set(workspace_id),
        name: Set(name.to_string()),
        description: Set(None),
        created_at: Set(now()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("insert portfolio")
}

pub async fn bank_account(db: &DatabaseConnection, workspace_id: i32, nome: &str) -> bank_account::Model {
    bank_account::ActiveModel {
        workspace_id: Set(workspace_id),
        nome: Set(nome.to_string()),
        titular: Set("Test holder".to_string()),
        created_at: Set(now()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("insert bank account")
}

/// Conta bancária numa moeda específica (`bank_account` usa a default, BRL).
pub async fn bank_account_in(
    db: &DatabaseConnection,
    workspace_id: i32,
    nome: &str,
    currency: &str,
) -> bank_account::Model {
    bank_account::ActiveModel {
        workspace_id: Set(workspace_id),
        nome: Set(nome.to_string()),
        titular: Set("Test holder".to_string()),
        currency: Set(currency.to_string()),
        created_at: Set(now()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("insert bank account")
}

pub async fn asset(db: &DatabaseConnection, ticker: &str, asset_class: &str) -> assets::Model {
    asset_in(db, ticker, asset_class, "BRL").await
}

pub async fn asset_in(db: &DatabaseConnection, ticker: &str, asset_class: &str, currency: &str) -> assets::Model {
    assets::ActiveModel {
        ticker: Set(ticker.to_string()),
        name: Set(ticker.to_string()),
        asset_class: Set(asset_class.to_string()),
        currency: Set(currency.to_string()),
        exchange: Set(None),
        exposure_type: Set("pais".to_string()),
        exposure_value: Set("BR".to_string()),
        created_at: Set(now()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("insert asset")
}

/// Compra (`"compra"`) ou venda (`"venda"`) de um ativo.
pub async fn trade(
    db: &DatabaseConnection,
    portfolio_id: i32,
    asset_id: i32,
    transaction_type: &str,
    quantity: f64,
    total_value: f64,
    date: &str,
) -> transactions::Model {
    transactions::ActiveModel {
        portfolio_id: Set(portfolio_id),
        asset_id: Set(Some(asset_id)),
        transaction_type: Set(transaction_type.to_string()),
        quantity: Set(Some(quantity)),
        unit_price: Set(Some(total_value / quantity)),
        total_value: Set(total_value),
        fee: Set(Some(0.0)),
        transaction_date: Set(date.to_string()),
        created_at: Set(now()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("insert trade")
}

/// Entrada de caixa (`receita`) numa conta.
pub async fn cash_in(
    db: &DatabaseConnection,
    workspace_id: i32,
    bank_account_id: i32,
    valor: f64,
    date: &str,
) -> general_transaction::Model {
    general_transaction::ActiveModel {
        workspace_id: Set(workspace_id),
        bank_account_id: Set(bank_account_id),
        transaction_type: Set("receita".to_string()),
        category_id: Set(None),
        valor: Set(valor),
        transaction_date: Set(date.to_string()),
        notes: Set(None),
        created_at: Set(now()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("insert cash transaction")
}
