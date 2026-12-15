// Apoio dos testes de fluxo: um banco SQLite em memória com o schema **real**
// (as mesmas migrations do app) e construtores das linhas que os fluxos
// precisam. Só compila em teste.

use sea_orm::{ActiveModelTrait, ConnectOptions, Database, DatabaseConnection, Set};

use crate::entity::{assets, bank_account, general_transaction, portfolio, transactions, workspace};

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

// MEDIÇÃO DESCARTÁVEL (PR `mut/medicao-tabelas-de-mercado`, NÃO MESCLAR): quanto pesam as tabelas de mercado numa cópia
// `VACUUM INTO` (a mesma que o backup envia). Banco SEMEADO com linhas sintéticas do formato real, não um Workspace real.
// Termina em `panic!` de propósito: o `cargo test` esconde a saída de teste verde, e o job vermelho carrega a tabela.
#[cfg(test)]
mod medicao_mercado {
    use sea_orm::{ConnectOptions, ConnectionTrait, Database, DatabaseConnection, DbBackend, Statement, Value};
    use std::path::Path;

    /// Candidatas a "de mercado, regenerável" (escritas por `finance_api/*`, `commands/collector.rs`). Lista a confirmar pelo dono.
    const MARKET_TABLES: &[&str] = &[
        "stock_price_history",
        "stock_adjusted_close",
        "ptax_daily",
        "selic_daily",
        "crypto_fear_greed",
        "crypto_indicators",
        "macro_index_monthly",
        "stock_quotes",
        "stock_fundamentals",
        "stock_technicals",
        "stock_dividends_avg",
        "stock_dcf_fundamentals",
        "stock_dividend_payments",
        "fii_cvm_monthly",
        "fii_cvm_properties",
        "fii_cnpj_cache",
        "reit_fundamentals",
    ];

    /// 5 anos de pregão (HIPÓTESE: o código que decide o histórico buscado não foi lido).
    const DAYS: usize = 1260;

    /// `(chaves, linhas por chave)` de cada tabela para `tickers` ativos (todos os números são HIPÓTESE de volume).
    fn shape(table: &str, tickers: usize) -> (usize, usize) {
        let fiis = (tickers / 4).max(1);
        match table {
            "stock_price_history" | "stock_adjusted_close" => (tickers, DAYS),
            "ptax_daily" => (4, 7000),
            "selic_daily" => (1, 7000),
            "crypto_fear_greed" => (1, 3000),
            "crypto_indicators" => (1, 50),
            "macro_index_monthly" => (3, 300),
            "stock_dividend_payments" => (tickers, 40),
            "fii_cvm_monthly" => (fiis, 60),
            "fii_cvm_properties" => (fiis, 10),
            "fii_cnpj_cache" | "reit_fundamentals" => (fiis, 1),
            _ => (tickers, 1),
        }
    }

    struct Column {
        name: String,
        kind: String,
        pk: i64,
    }

    async fn columns(db: &DatabaseConnection, table: &str) -> Result<Vec<Column>, String> {
        let rows = db
            .query_all_raw(Statement::from_string(DbBackend::Sqlite, format!("PRAGMA table_info(\"{table}\")")))
            .await
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for row in rows {
            let name: String = row.try_get("", "name").map_err(|e| e.to_string())?;
            let kind: String = row.try_get("", "type").map_err(|e| e.to_string())?;
            let pk: i64 = row.try_get("", "pk").map_err(|e| e.to_string())?;
            out.push(Column { name, kind: kind.to_uppercase(), pk });
        }
        Ok(out)
    }

    /// Expressão SQL (em função do contador `n` da CTE) que gera um valor com o tamanho de um dado real.
    fn expression(column: &Column, per_key: usize, first_text: &mut bool) -> String {
        let name = column.name.to_lowercase();
        let kind = column.kind.as_str();
        if kind.contains("INT") || kind.contains("BOOL") {
            return "(n % 1000)".to_owned();
        }
        if kind.contains("REAL") || kind.contains("DOUB") || kind.contains("FLOA") || kind.contains("DEC") {
            // não inteiro: o SQLite guardaria um REAL inteiro em 1 a 6 bytes e subestimaria
            return "(random() / 9.2233720368547758e18 + 1.5)".to_owned();
        }
        if kind.contains("BLOB") {
            return "zeroblob(16)".to_owned();
        }
        if name.contains("date") {
            return format!("date('2000-01-01', '+' || (n % {per_key}) || ' days')");
        }
        if name.ends_with("_at") || name.contains("fetched") {
            return "'2026-12-15T12:00:00.123456+00:00'".to_owned();
        }
        if name.contains("source") {
            return "'brapi'".to_owned();
        }
        if *first_text {
            *first_text = false;
            return format!("'K' || printf('%05d', n / {per_key})");
        }
        "'v' || printf('%06d', n)".to_owned()
    }

    async fn count(db: &DatabaseConnection, table: &str) -> Result<i64, String> {
        let row = db
            .query_one_raw(Statement::from_string(DbBackend::Sqlite, format!("SELECT COUNT(*) AS c FROM \"{table}\"")))
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "sem linha".to_owned())?;
        row.try_get("", "c").map_err(|e| e.to_string())
    }

    /// Semeia `keys * per_key` linhas (`INSERT` comum: um erro de restrição aparece, não é engolido; a contagem REAL vem do `COUNT`).
    async fn seed(db: &DatabaseConnection, table: &str, keys: usize, per_key: usize) -> Result<i64, String> {
        let cols = columns(db, table).await?;
        if cols.is_empty() {
            return Err("tabela ausente".to_owned());
        }
        let mut first_text = true;
        let mut names = Vec::new();
        let mut exprs = Vec::new();
        // só a chave INTEIRA e única é rowid (o SQLite a preenche); chave composta (ticker, data) tem de ser gerada
        let only_rowid_key = cols.iter().filter(|c| c.pk > 0).count() == 1;
        for column in cols.iter().filter(|c| !(c.pk > 0 && only_rowid_key && c.kind.contains("INT"))) {
            names.push(format!("\"{}\"", column.name));
            exprs.push(expression(column, per_key, &mut first_text));
        }
        let sql = format!(
            "WITH RECURSIVE c(n) AS (SELECT 0 UNION ALL SELECT n + 1 FROM c WHERE n < {}) \
             INSERT INTO \"{table}\" ({}) SELECT {} FROM c",
            keys * per_key - 1,
            names.join(", "),
            exprs.join(", ")
        );
        db.execute_unprepared(&sql).await.map_err(|e| e.to_string())?;
        count(db, table).await
    }

    /// Tamanho da cópia `VACUUM INTO` (o que o backup envia), em bytes.
    async fn copy_len(db: &DatabaseConnection, dir: &Path, tag: &str) -> u64 {
        let target = dir.join(format!("copy-{tag}.db"));
        let _ = std::fs::remove_file(&target);
        db.execute_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "VACUUM INTO ?",
            [Value::from(target.to_string_lossy().into_owned())],
        ))
        .await
        .expect("VACUUM INTO");
        let len = std::fs::metadata(&target).expect("a cópia existe").len();
        let _ = std::fs::remove_file(&target);
        len
    }

    /// Tamanho do banco vivo (páginas × tamanho da página), para conferir a cópia.
    async fn live_len(db: &DatabaseConnection) -> u64 {
        let pages = pragma(db, "page_count").await;
        let size = pragma(db, "page_size").await;
        pages * size
    }

    async fn pragma(db: &DatabaseConnection, name: &str) -> u64 {
        let row = db
            .query_one_raw(Statement::from_string(DbBackend::Sqlite, format!("PRAGMA {name}")))
            .await
            .expect("pragma")
            .expect("linha do pragma");
        let value: i64 = row.try_get("", name).expect("valor do pragma");
        u64::try_from(value).expect("pragma não negativo")
    }

    fn mib(bytes: u64) -> String {
        format!("{:.2} MiB", bytes as f64 / 1_048_576.0)
    }

    #[tokio::test]
    async fn measure_market_tables_in_a_vacuum_into_copy() {
        let root = std::env::temp_dir().join(format!("anchor_medicao_{}", std::process::id()));
        std::fs::create_dir_all(&root).expect("pasta temporária");
        let mut report = String::new();
        for tickers in [20usize, 100, 300] {
            let url = format!("sqlite://{}?mode=rwc", root.join(format!("live-{tickers}.db")).display());
            let mut options = ConnectOptions::new(url);
            options.max_connections(1).min_connections(1).sqlx_logging(false);
            let db = Database::connect(options).await.expect("connect");
            crate::db::migrate(&db).await.expect("migrations");
            let _ = super::workspace(&db, "Petrobras").await;

            let a = copy_len(&db, &root, "a").await;
            let mut seeded = Vec::new();
            for table in MARKET_TABLES {
                let (keys, per_key) = shape(table, tickers);
                seeded.push((*table, keys * per_key, seed(&db, table, keys, per_key).await));
            }
            let b = copy_len(&db, &root, "b").await;
            let live = live_len(&db).await;
            report.push_str(&format!(
                "\n=== {tickers} tickers (HIPÓTESE de volume) ===\n(a) migrado + workspace do teste: {}\n(b) com as tabelas de mercado semeadas: {} (banco vivo: {}); premissa b > a: {}\n",
                mib(a),
                mib(b),
                mib(live),
                b > a
            ));
            let mut previous = b;
            for (table, wanted, result) in &seeded {
                db.execute_unprepared(&format!("DELETE FROM \"{table}\"")).await.expect("delete");
                let after = copy_len(&db, &root, "c").await;
                let attributed = previous.saturating_sub(after);
                let line = match result {
                    Ok(rows) if *rows > 0 => format!(
                        "{table}: pedidas {wanted}, gravadas {rows}, {attributed} bytes ({:.1} bytes/linha, com índices)\n",
                        attributed as f64 / *rows as f64
                    ),
                    Ok(rows) => format!("{table}: pedidas {wanted}, gravadas {rows}, {attributed} bytes\n"),
                    Err(error) => format!("{table}: ERRO ao semear: {error}\n"),
                };
                report.push_str(&line);
                previous = after;
            }
            report.push_str(&format!(
                "(c) sem as tabelas de mercado: {}; mercado = {} de (b) = {:.1}%\n",
                mib(previous),
                mib(b - previous),
                100.0 * (b - previous) as f64 / b as f64
            ));
            let _ = std::fs::remove_file(root.join(format!("live-{tickers}.db")));
        }
        let _ = std::fs::remove_dir_all(&root);
        panic!("MEDIÇÃO (banco semeado, NÃO real; job vermelho de propósito):\n{report}");
    }
}
