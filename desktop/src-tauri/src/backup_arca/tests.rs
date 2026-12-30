//! Testes do `backup_arca` (PR 3a: `backup`; PR 3b: `restore_to` e `list_backups`). Cada teste monta um `data_dir` de verdade (banco SQLite em
//! arquivo, com o schema real) e uma loja em pasta, e confere o que o arca guardou lendo a loja
//! pelo próprio `Engine` do arca. Nenhum teste liga em rede.

use std::cell::Cell;
use std::fs;
use std::path::{Path, PathBuf};

use arca_core::disk::DiskStore;
use arca_core::engine::{Engine, EngineError, MergeOutcome, Roots, Snapshot};
use arca_core::manifest::Class;
use arca_core::object::{ObjectId, ObjectKind};
use arca_core::scan::{Skipped, MAX_FILE_BYTES};
use arca_core::state::DeviceState;
use arca_core::{EpochKeys, VaultKey};
use rand::{rngs::OsRng, RngCore};
use sea_orm::{ConnectionTrait, Database, DatabaseConnection, DbBackend, Statement};

use super::destination::{remote_destination_id, Destination};
use super::swap::{SWAP_DIR, SWAP_MARKER};
use super::{
    attachment_warnings, backup as backup_in, check_db_copy_len, check_store_location, list_backups as list_backups_in,
    open_disk, pending_swap, prepare_swap as prepare_swap_in, resolve_path, restore_to as restore_to_in, state_path_in,
    BackupError, BackupList, BackupReport, BackupVersion, BusyGuard, RestoreReport, COPY_DISCARDS, COPY_DIR, COPY_FILE,
    STATE_DIR,
};
use crate::storage::is_attachment_file_path;

pub(super) struct Setup {
    pub(super) root: PathBuf,
    pub(super) data: PathBuf,
    pub(super) store: PathBuf,
    pub(super) db: DatabaseConnection,
}

impl Drop for Setup {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

pub(super) fn key() -> VaultKey {
    VaultKey::from_bytes([7u8; 32])
}

/// `data_name` é o nome da pasta de dados (um teste usa um nome com aspa simples).
pub(super) async fn setup(data_name: &str) -> Setup {
    let root = std::env::temp_dir().join(format!("anchor_arca_test_{:08x}", OsRng.next_u32()));
    let data = root.join(data_name);
    fs::create_dir_all(&data).expect("create data dir");
    let store = root.join("store");
    let url = format!("sqlite://{}?mode=rwc", data.join("anchor.db").display());
    let db = Database::connect(url).await.expect("connect file database");
    crate::db::migrate(&db).await.expect("run migrations");
    let _ = crate::test_support::workspace(&db, "Petrobras").await;
    Setup { root, data, store, db }
}

pub(super) fn put(data: &Path, relative: &str, bytes: &[u8]) {
    let path = data.join(relative);
    fs::create_dir_all(path.parent().expect("parent")).expect("create parent");
    fs::write(path, bytes).expect("write file");
}

pub(super) async fn run(s: &Setup, adopt: bool) -> Result<BackupReport, BackupError> {
    let db_path = s.data.join("anchor.db");
    let destination = Destination::Local { store_dir: s.store.clone() };
    backup_in(&s.db, &s.data, &db_path, &destination, open_disk(&s.store), &key(), 1_000, adopt).await
}

/// Outra instalação (outro destino lógico, estado próprio) gravando na mesma loja: o estado
/// remoto `remote-<id>.json` não se confunde com o `state.json` local.
fn other_destination() -> Destination {
    Destination::Remote {
        id: remote_destination_id("https://other.example.com", "other-installation")
            .expect("valid other destination"),
    }
}

pub(super) async fn run_as_other(s: &Setup, adopt: bool) -> Result<BackupReport, BackupError> {
    let db_path = s.data.join("anchor.db");
    backup_in(&s.db, &s.data, &db_path, &other_destination(), open_disk(&s.store), &key(), 1_000, adopt).await
}

/// Fechamentos locais que preservam as assinaturas dos testes antigos (o estado é sempre o
/// `state_path_in` local; os testes com outro estado usam `run_as_other`/`backup_in`).
async fn backup(
    db: &DatabaseConnection,
    data_dir: &Path,
    db_path: &Path,
    store_dir: &Path,
    key: &VaultKey,
    now_ms: u64,
    adopt: bool,
) -> Result<BackupReport, BackupError> {
    let destination = Destination::Local { store_dir: store_dir.to_path_buf() };
    backup_in(db, data_dir, db_path, &destination, open_disk(store_dir), key, now_ms, adopt).await
}

async fn list_backups(store_dir: &Path, key: &VaultKey) -> Result<BackupList, BackupError> {
    let destination = Destination::Local { store_dir: store_dir.to_path_buf() };
    // a pasta de dados do `setup("data")`; sem ela a lista só não tem o que ignorar
    let data_dir = store_dir.with_file_name("data");
    list_backups_in(&destination, open_disk(store_dir), key, &data_dir).await
}

pub(super) async fn prepare_swap(
    store_dir: &Path,
    key: &VaultKey,
    id: Option<ObjectId>,
    data_dir: &Path,
    db_path: &Path,
) -> Result<RestoreReport, BackupError> {
    let destination = Destination::Local { store_dir: store_dir.to_path_buf() };
    prepare_swap_in(&destination, data_dir, db_path, open_disk(store_dir), key, id).await
}

async fn restore_to(
    store_dir: &Path,
    key: &VaultKey,
    target: &Path,
    id: Option<ObjectId>,
    state: Option<&Path>,
) -> Result<RestoreReport, BackupError> {
    let destination = Destination::Local { store_dir: store_dir.to_path_buf() };
    restore_to_in(&destination, open_disk(store_dir), key, target, id, state).await
}

fn reader(store: &Path) -> Engine<DiskStore> {
    Engine::new(DiskStore::open(store).expect("open store"), EpochKeys::derive(&key(), 0), "reader")
        .expect("build reader engine")
}

/// Os caminhos do manifest da única ponta da loja.
async fn tip_paths(store: &Path) -> Vec<String> {
    let heads = reader(store).heads().await.expect("read heads");
    assert_eq!(heads.tips.len(), 1, "the store has exactly one tip");
    heads.tips[0].manifest.files.iter().map(|f| f.path.clone()).collect()
}

fn manifest_count(store: &Path) -> usize {
    fs::read_dir(store.join("manifest")).map(|entries| entries.count()).unwrap_or(0)
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle)
}

fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(next) = pending.pop() {
        for entry in fs::read_dir(&next).expect("read dir") {
            let path = entry.expect("dir entry").path();
            if path.is_dir() {
                pending.push(path);
            } else {
                found.push(path);
            }
        }
    }
    found
}

fn skipped(path: &str) -> Skipped {
    Skipped { class: Class::Vault, path: path.to_string(), reason: "test" }
}

/// As tabelas regeneráveis que o backup não deve guardar (Sessão 482, decisão do dono de
/// 2026-12-18); `fund_quota_values` sai só nas linhas `source = 'cvm'` (a cota `manual` fica,
/// decisão do dono de 2026-12-18 depois da revisão). Literal nos testes para não depender da
/// constante do código na rodada vermelha.
const REGENERABLE_TABLES: [&str; 17] = [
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
const MANUAL_QUOTA_TABLE: &str = "fund_quota_values";

/// Insere uma linha mínima válida na tabela lendo `PRAGMA table_info`: só as colunas `NOT NULL`
/// sem default ganham valor, escolhido pela afinidade do tipo declarado.
async fn seed_one_row(db: &DatabaseConnection, table: &str) -> Result<(), String> {
    let rows = db
        .query_all_raw(Statement::from_string(DbBackend::Sqlite, format!("PRAGMA table_info(\"{table}\")")))
        .await
        .map_err(|e| format!("{table}: PRAGMA table_info failed: {e}"))?;
    if rows.is_empty() {
        return Err(format!("{table}: table not found in the migrated schema"));
    }
    let mut cols: Vec<String> = Vec::new();
    let mut vals: Vec<String> = Vec::new();
    let mut pk_seq = 0i64;
    for row in &rows {
        let name: String = row.try_get_by("name").map_err(|e| format!("{table}: column name: {e}"))?;
        let decl_type: String = row.try_get_by("type").map_err(|e| format!("{table}: column type: {e}"))?;
        let notnull: i64 = row.try_get_by("notnull").map_err(|e| format!("{table}: notnull: {e}"))?;
        let pk: i64 = row.try_get_by("pk").map_err(|e| format!("{table}: pk: {e}"))?;
        let has_default: bool = row
            .try_get_by::<Option<String>, _>("dflt_value")
            .map_err(|e| format!("{table}: dflt_value: {e}"))?
            .is_some();
        if notnull == 0 || has_default {
            continue;
        }
        let upper = decl_type.to_uppercase();
        let value = if pk != 0 {
            pk_seq += 1;
            pk_seq.to_string()
        } else if upper.contains("CHAR") || upper.contains("CLOB") || upper.contains("TEXT") {
            "'x'".to_owned()
        } else if upper.contains("BLOB") {
            "X'00'".to_owned()
        } else if upper.contains("REAL") || upper.contains("FLOA") || upper.contains("DOUB") {
            "1.0".to_owned()
        } else {
            "1".to_owned()
        };
        cols.push(format!("\"{}\"", name.replace('"', "\"\"")));
        vals.push(value);
    }
    let sql = if cols.is_empty() {
        format!("INSERT INTO \"{table}\" DEFAULT VALUES")
    } else {
        format!("INSERT INTO \"{table}\" ({}) VALUES ({})", cols.join(", "), vals.join(", "))
    };
    db.execute_unprepared(&sql)
        .await
        .map(|_| ())
        .map_err(|e| format!("{table}: insert failed: {e}"))
}

async fn row_count(db: &DatabaseConnection, table: &str) -> Result<i64, String> {
    let row = db
        .query_one_raw(Statement::from_string(
            DbBackend::Sqlite,
            format!("SELECT COUNT(*) AS n FROM \"{table}\""),
        ))
        .await
        .map_err(|e| format!("{table}: COUNT failed: {e}"))?
        .ok_or_else(|| format!("{table}: COUNT returned no row"))?;
    row.try_get_by::<i64, _>("n").map_err(|e| format!("{table}: COUNT value: {e}"))
}

async fn quota_count(db: &DatabaseConnection, source: &str) -> Result<i64, String> {
    let row = db
        .query_one_raw(Statement::from_string(
            DbBackend::Sqlite,
            format!("SELECT COUNT(*) AS n FROM \"{MANUAL_QUOTA_TABLE}\" WHERE source = '{source}'"),
        ))
        .await
        .map_err(|e| format!("{MANUAL_QUOTA_TABLE}: COUNT source={source} failed: {e}"))?
        .ok_or_else(|| format!("{MANUAL_QUOTA_TABLE}: COUNT source={source} returned no row"))?;
    row.try_get_by::<i64, _>("n")
        .map_err(|e| format!("{MANUAL_QUOTA_TABLE}: COUNT source={source} value: {e}"))
}

/// Garante uma linha na tabela e, antes, uma linha em cada tabela-mãe de FK (recursivo): a
/// conexão do sqlx liga `foreign_keys`, então `fund_quota_values`, por exemplo, exige `assets`.
async fn seed_row_with_parents(db: &DatabaseConnection, table: &str, seen: &mut Vec<String>) -> Result<(), String> {
    if seen.iter().any(|name| name == table) {
        return Ok(());
    }
    seen.push(table.to_owned());
    if row_count(db, table).await? > 0 {
        return Ok(());
    }
    let fks = db
        .query_all_raw(Statement::from_string(
            DbBackend::Sqlite,
            format!("PRAGMA foreign_key_list(\"{table}\")"),
        ))
        .await
        .map_err(|e| format!("{table}: PRAGMA foreign_key_list failed: {e}"))?;
    for row in &fks {
        let parent: String = row
            .try_get_by("table")
            .map_err(|e| format!("{table}: foreign_key_list parent: {e}"))?;
        Box::pin(seed_row_with_parents(db, &parent, seen)).await?;
    }
    seed_one_row(db, table).await
}

#[tokio::test]
async fn backup_carries_only_the_database_copy_and_the_attachment_files() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    put(&s.data, "thesis_attachments/2/b.png", b"B");
    put(&s.data, "notes.txt", b"n");
    put(&s.data, "webview/cache.bin", b"c");

    let result = run(&s, false).await;
    assert!(result.is_ok(), "{result:?}");
    let report = result.unwrap();

    assert_eq!(report.new_blobs, 3);
    assert_eq!(report.skipped_attachments, 0);
    assert!(!report.unchanged);
    assert_eq!(
        tip_paths(&s.store).await,
        vec![COPY_FILE, "asset_attachments/1/a.pdf", "thesis_attachments/2/b.png"]
    );
}

#[tokio::test]
async fn the_state_file_lives_in_the_data_folder_and_never_enters_the_backup() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");

    let first = run(&s, false).await;
    assert!(first.is_ok(), "{first:?}");
    assert!(state_path_in(&s.data).exists(), "the arca wrote its state file");

    // o 2º backup é o que enxerga o arquivo de estado: ele já existe quando o scan passa
    put(&s.data, "asset_attachments/1/b.pdf", b"B");
    let second = run(&s, false).await;
    assert!(second.is_ok(), "{second:?}");
    let paths = tip_paths(&s.store).await;
    assert!(paths.contains(&"asset_attachments/1/b.pdf".to_string()), "premise: the 2nd backup is the tip");
    let leaked: Vec<&String> = paths.iter().filter(|p| p.starts_with(STATE_DIR)).collect();
    assert!(leaked.is_empty(), "{leaked:?}");
}

#[tokio::test]
async fn the_manifest_carries_the_fixed_device_name() {
    let s = setup("data").await;

    let result = run(&s, false).await;
    assert!(result.is_ok(), "{result:?}");

    let heads = reader(&s.store).heads().await.expect("read heads");
    assert_eq!(heads.tips.len(), 1);
    assert_eq!(heads.tips[0].manifest.device, "anchor-desktop");
    assert_eq!(heads.tips[0].manifest.key_epoch, 0);
}

#[tokio::test]
async fn the_store_holds_no_plaintext_of_the_database() {
    let s = setup("data").await;
    let live = fs::read(s.data.join("anchor.db")).expect("read live database");
    assert!(contains(&live, b"Petrobras"), "premise: the live database has the marker in plain text");

    let result = run(&s, false).await;
    assert!(result.is_ok(), "{result:?}");

    let stored = files_under(&s.store);
    assert!(!stored.is_empty(), "premise: the store has files");
    let leaking: Vec<&PathBuf> = stored
        .iter()
        .filter(|path| contains(&fs::read(path).expect("read stored file"), b"Petrobras"))
        .collect();
    assert!(leaking.is_empty(), "{leaking:?}");
}

#[tokio::test]
async fn the_database_in_the_backup_is_a_consistent_copy_that_restores() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"pdf bytes");

    let result = run(&s, false).await;
    assert!(result.is_ok(), "{result:?}");

    let heads = reader(&s.store).heads().await.expect("read heads");
    assert_eq!(heads.tips.len(), 1);
    let target = s.root.join("restored");
    let roots = Roots { vault: Some(target.clone()), ..Roots::default() };
    let restored = reader(&s.store).restore(&heads.tips[0].id, &roots).await;
    assert!(restored.is_ok(), "{restored:?}");

    assert_eq!(fs::read(target.join("asset_attachments/1/a.pdf")).expect("restored attachment"), b"pdf bytes");
    let url = format!("sqlite://{}?mode=ro", target.join(COPY_FILE).display());
    let copy = Database::connect(url).await.expect("open the restored copy");
    let rows = copy
        .query_all_raw(Statement::from_string(DbBackend::Sqlite, "SELECT name FROM workspace ORDER BY id".to_owned()))
        .await
        .expect("query the restored copy");
    let names: Vec<String> = rows.iter().map(|row| row.try_get::<String>("", "name").expect("name column")).collect();
    // "Meu Workspace" é a linha que a migration já cria; "Petrobras" é a que o teste gravou
    assert_eq!(names, vec!["Meu Workspace".to_string(), "Petrobras".to_string()]);
}

#[test]
fn the_regenerable_table_list_is_the_agreed_one() {
    assert_eq!(super::REGENERABLE_TABLES, REGENERABLE_TABLES);
}

#[tokio::test]
async fn the_market_tables_are_left_out_of_the_database_copy() {
    let s = setup("data").await;
    let mut seed_errors = Vec::new();
    for table in REGENERABLE_TABLES {
        if let Err(error) = seed_row_with_parents(&s.db, table, &mut Vec::new()).await {
            seed_errors.push(error);
        }
    }
    if let Err(error) = seed_row_with_parents(&s.db, MANUAL_QUOTA_TABLE, &mut Vec::new()).await {
        seed_errors.push(error);
    }
    // a linha que o seed criou é manual (default da coluna); acrescenta uma da CVM
    if let Err(error) = s
        .db
        .execute_unprepared(
            "INSERT INTO fund_quota_values (asset_id, quota_date, value, source, created_at) \
             SELECT asset_id, '2026-01-02', 2.0, 'cvm', 'x' FROM fund_quota_values LIMIT 1",
        )
        .await
        .map(|_| ())
        .map_err(|e| format!("{MANUAL_QUOTA_TABLE}: insert cvm row failed: {e}"))
    {
        seed_errors.push(error);
    }
    assert!(seed_errors.is_empty(), "{seed_errors:#?}");
    let mut before = Vec::new();
    for table in REGENERABLE_TABLES {
        match row_count(&s.db, table).await {
            Ok(n) if n >= 1 => {}
            Ok(n) => before.push(format!("{table}: expected at least 1 row before backup, got {n}")),
            Err(error) => before.push(error),
        }
    }
    for source in ["manual", "cvm"] {
        match quota_count(&s.db, source).await {
            Ok(n) if n >= 1 => {}
            Ok(n) => before.push(format!("{MANUAL_QUOTA_TABLE}: expected {source} before backup, got {n}")),
            Err(error) => before.push(error),
        }
    }
    assert!(before.is_empty(), "{before:#?}");

    let result = run(&s, false).await;
    assert!(result.is_ok(), "{result:?}");

    let heads = reader(&s.store).heads().await.expect("read heads");
    assert_eq!(heads.tips.len(), 1);
    let target = s.root.join("restored-market");
    let roots = Roots { vault: Some(target.clone()), ..Roots::default() };
    let restored = reader(&s.store).restore(&heads.tips[0].id, &roots).await;
    assert!(restored.is_ok(), "{restored:?}");

    let url = format!("sqlite://{}?mode=ro", target.join(COPY_FILE).display());
    let copy = Database::connect(url).await.expect("open the restored copy");
    let mut left = Vec::new();
    for table in REGENERABLE_TABLES {
        match row_count(&copy, table).await {
            Ok(0) => {}
            Ok(n) => left.push(format!("{table}: {n} row(s) left in the restored copy")),
            Err(error) => left.push(error),
        }
    }
    match quota_count(&copy, "cvm").await {
        Ok(0) => {}
        Ok(n) => left.push(format!("{MANUAL_QUOTA_TABLE}: {n} cvm row(s) left in the restored copy")),
        Err(error) => left.push(error),
    }
    match quota_count(&copy, "manual").await {
        Ok(1) => {}
        Ok(n) => left.push(format!("{MANUAL_QUOTA_TABLE}: expected 1 manual row kept, got {n}")),
        Err(error) => left.push(error),
    }
    assert!(left.is_empty(), "{left:#?}");
    let rows = copy
        .query_all_raw(Statement::from_string(DbBackend::Sqlite, "SELECT name FROM workspace ORDER BY id".to_owned()))
        .await
        .expect("query the restored copy");
    let names: Vec<String> = rows.iter().map(|row| row.try_get::<String>("", "name").expect("name column")).collect();
    assert_eq!(names, vec!["Meu Workspace".to_string(), "Petrobras".to_string()]);
    let assets = row_count(&copy, "assets").await.expect("count assets user row");
    assert!(assets >= 1, "the user assets row created as the quota parent has to stay");
    let seeds = row_count(&copy, "tax_rules").await.expect("count tax_rules seed");
    assert!(seeds > 0, "the migration seeds have to stay in the restored copy");
}

#[tokio::test]
async fn the_plain_copy_does_not_keep_market_bytes_in_free_pages() {
    let s = setup("data").await;
    seed_row_with_parents(&s.db, "stock_price_history", &mut Vec::new())
        .await
        .expect("seed stock_price_history");
    s.db.execute_unprepared(
        "UPDATE stock_price_history SET source = replace(hex(zeroblob(300000)), '00', 'MARKET_ONLY')",
    )
    .await
    .expect("fill a market row with a marker text");
    let live = fs::read(s.data.join("anchor.db")).expect("read live database");
    assert!(
        contains(&live, b"MARKET_ONLYMARKET_ONLY"),
        "premise: the marker is in the live database"
    );
    let live_len = live.len();

    let result = run(&s, false).await;
    assert!(result.is_ok(), "{result:?}");

    let heads = reader(&s.store).heads().await.expect("read heads");
    assert_eq!(heads.tips.len(), 1);
    let target = s.root.join("restored-vacuum");
    let roots = Roots { vault: Some(target.clone()), ..Roots::default() };
    let restored = reader(&s.store).restore(&heads.tips[0].id, &roots).await;
    assert!(restored.is_ok(), "{restored:?}");

    let bytes = fs::read(target.join(COPY_FILE)).expect("read restored copy");
    assert!(
        !contains(&bytes, b"MARKET_ONLYMARKET_ONLY"),
        "the freed pages with market bytes have to be gone from the restored copy"
    );
    assert!(
        bytes.len() < live_len / 2,
        "the restored copy ({} bytes) should be far smaller than the live database ({live_len} bytes)",
        bytes.len()
    );
}

#[tokio::test]
async fn a_cascading_reference_to_a_market_row_aborts_the_backup() {
    let s = setup("data").await;
    seed_row_with_parents(&s.db, "stock_quotes", &mut Vec::new())
        .await
        .expect("seed stock_quotes");
    s.db.execute_unprepared(
        "CREATE TABLE user_market_cascade (id INTEGER PRIMARY KEY, quote_id INTEGER REFERENCES stock_quotes(id) ON DELETE CASCADE); \
         INSERT INTO user_market_cascade (quote_id) SELECT id FROM stock_quotes LIMIT 1;",
    )
    .await
    .expect("create a user table cascading from a market row");
    COPY_DISCARDS.with(|count| count.set(0));

    let result = run(&s, false).await;

    assert_eq!(result, Err(BackupError::DatabaseCopy));
    assert_eq!(manifest_count(&s.store), 0, "the store has no new manifest");
    assert_eq!(COPY_DISCARDS.with(Cell::get), 1, "the plain copy went through the retrying cleanup");
    assert!(!s.data.join(COPY_DIR).exists(), "the plain copy is gone");
}

#[tokio::test]
async fn the_plain_copy_cleanup_retries_until_the_removal_succeeds() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static CALLS: AtomicUsize = AtomicUsize::new(0);
    fn fail_twice_then_remove(path: &Path) -> std::io::Result<()> {
        if CALLS.fetch_add(1, Ordering::SeqCst) < 2 {
            return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "held"));
        }
        fs::remove_dir_all(path)
    }
    let root = std::env::temp_dir().join(format!("anchor_arca_copy_retry_{:08x}", OsRng.next_u32()));
    let dir = root.join(COPY_DIR);
    fs::create_dir_all(&dir).expect("create copy dir");
    fs::write(dir.join("anchor.db"), b"plain").expect("write copy");
    CALLS.store(0, Ordering::SeqCst);
    super::COPY_REMOVER.with(|slot| *slot.borrow_mut() = Some(fail_twice_then_remove));
    super::CopyDir::new(dir.clone()).discard_with_retry().await;
    super::COPY_REMOVER.with(|slot| *slot.borrow_mut() = None);

    assert_eq!(CALLS.load(Ordering::SeqCst), 3, "the cleanup retried twice before removing the folder");
    assert!(!dir.exists(), "the folder is gone once the remover succeeds");
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn a_successful_backup_cleans_the_plain_copy_with_retries() {
    let s = setup("data").await;
    COPY_DISCARDS.with(|count| count.set(0));

    let result = run(&s, false).await;

    assert!(result.is_ok(), "{result:?}");
    assert_eq!(COPY_DISCARDS.with(Cell::get), 1, "the plain copy went through the retrying cleanup");
    assert!(!s.data.join(COPY_DIR).exists(), "the plain copy is gone");
}

#[tokio::test]
async fn an_uppercase_cascading_reference_to_a_market_row_aborts_the_backup() {
    let s = setup("data").await;
    seed_row_with_parents(&s.db, "stock_quotes", &mut Vec::new())
        .await
        .expect("seed stock_quotes");
    s.db.execute_unprepared(
        "CREATE TABLE user_market_upper (id INTEGER PRIMARY KEY, quote_id INTEGER REFERENCES \"STOCK_QUOTES\"(id) ON DELETE CASCADE); \
         INSERT INTO user_market_upper (quote_id) SELECT id FROM stock_quotes LIMIT 1;",
    )
    .await
    .expect("create a user table with an uppercase cascading reference");

    let result = run(&s, false).await;

    assert_eq!(result, Err(BackupError::DatabaseCopy));
    assert_eq!(manifest_count(&s.store), 0, "the store has no new manifest");
    assert!(!s.data.join(COPY_DIR).exists(), "the plain copy is gone");
}

#[tokio::test]
async fn a_reference_to_a_quota_row_aborts_the_backup() {
    let s = setup("data").await;
    seed_row_with_parents(&s.db, MANUAL_QUOTA_TABLE, &mut Vec::new())
        .await
        .expect("seed fund_quota_values");
    s.db.execute_unprepared(
        "CREATE TABLE user_quota_ref (id INTEGER PRIMARY KEY, quota_id INTEGER REFERENCES \"FUND_QUOTA_VALUES\"(id)); \
         INSERT INTO user_quota_ref (quota_id) SELECT id FROM fund_quota_values LIMIT 1;",
    )
    .await
    .expect("create a user table referencing a quota row");

    let result = run(&s, false).await;

    assert_eq!(result, Err(BackupError::DatabaseCopy));
    assert_eq!(manifest_count(&s.store), 0, "the store has no new manifest");
    assert!(!s.data.join(COPY_DIR).exists(), "the plain copy is gone");
}

#[tokio::test]
async fn a_missing_regenerable_table_aborts_the_backup() {
    let s = setup("data").await;
    s.db.execute_unprepared("DROP TABLE \"fund_quota_values\"")
        .await
        .expect("drop one listed table from the live database");

    let result = run(&s, false).await;

    assert_eq!(result, Err(BackupError::DatabaseCopy));
    assert_eq!(manifest_count(&s.store), 0, "the store has no new manifest");
    assert!(!s.data.join(COPY_DIR).exists(), "the plain copy is gone");
}

#[tokio::test]
async fn a_reference_to_a_market_row_aborts_the_backup() {
    let s = setup("data").await;
    seed_row_with_parents(&s.db, "stock_quotes", &mut Vec::new())
        .await
        .expect("seed stock_quotes");
    s.db.execute_unprepared(
        "CREATE TABLE user_market_ref (id INTEGER PRIMARY KEY, quote_id INTEGER REFERENCES stock_quotes(id)); \
         INSERT INTO user_market_ref (quote_id) SELECT id FROM stock_quotes LIMIT 1;",
    )
    .await
    .expect("create a user table referencing a market row");

    let result = run(&s, false).await;

    assert_eq!(result, Err(BackupError::DatabaseCopy));
    assert_eq!(manifest_count(&s.store), 0, "the store has no new manifest");
    assert!(!s.data.join(COPY_DIR).exists(), "the plain copy is gone");
}

#[tokio::test]
async fn a_database_copy_over_the_limit_is_refused_before_the_snapshot() {
    let s = setup("data").await;
    let over = MAX_FILE_BYTES + 1024 * 1024;
    s.db.execute_unprepared(&format!("CREATE TABLE big (x BLOB); INSERT INTO big VALUES (zeroblob({over}))"))
        .await
        .expect("make the database bigger than the limit");
    assert!(fs::metadata(s.data.join("anchor.db")).expect("live database").len() > MAX_FILE_BYTES);
    COPY_DISCARDS.with(|count| count.set(0));

    let result = run(&s, false).await;

    assert_eq!(result, Err(BackupError::DatabaseTooLarge));
    assert_eq!(manifest_count(&s.store), 0, "the store has no new manifest");
    assert_eq!(COPY_DISCARDS.with(Cell::get), 1, "the plain copy went through the retrying cleanup");
    assert!(!s.data.join(COPY_DIR).exists(), "the plain copy is gone");
}

#[test]
fn the_copy_limit_accepts_the_exact_limit_and_refuses_one_byte_more() {
    assert_eq!(check_db_copy_len(0), Ok(()));
    assert_eq!(check_db_copy_len(MAX_FILE_BYTES), Ok(()));
    assert_eq!(check_db_copy_len(MAX_FILE_BYTES + 1), Err(BackupError::DatabaseTooLarge));
}

#[tokio::test]
async fn an_attachment_over_the_limit_is_a_warning_and_the_backup_goes_on() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/small.pdf", b"small");
    let big = s.data.join("asset_attachments/1/big.bin");
    fs::File::create(&big).expect("create big file").set_len(MAX_FILE_BYTES + 1).expect("make it sparse");

    let result = run(&s, false).await;
    assert!(result.is_ok(), "{result:?}");
    let report = result.unwrap();

    assert_eq!(report.skipped_attachments, 1);
    assert_eq!(report.skipped_reasons, vec!["file too large"]);
    assert_eq!(tip_paths(&s.store).await, vec![COPY_FILE, "asset_attachments/1/small.pdf"]);
}

#[cfg(unix)]
#[tokio::test]
async fn an_attachment_whose_name_the_arca_refuses_is_a_warning() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/ok.pdf", b"ok");
    put(&s.data, "asset_attachments/1/a:b.pdf", b"colon");

    let result = run(&s, false).await;
    assert!(result.is_ok(), "{result:?}");
    let report = result.unwrap();

    assert_eq!(report.skipped_attachments, 1);
    assert_eq!(tip_paths(&s.store).await, vec![COPY_FILE, "asset_attachments/1/ok.pdf"]);
}

#[cfg(unix)]
#[tokio::test]
async fn a_symlinked_attachment_folder_is_a_warning_not_a_silent_loss() {
    let s = setup("data").await;
    let elsewhere = s.root.join("elsewhere");
    fs::create_dir_all(elsewhere.join("1")).expect("create target");
    fs::write(elsewhere.join("1/x.pdf"), b"x").expect("write target file");
    std::os::unix::fs::symlink(&elsewhere, s.data.join("asset_attachments")).expect("make the link");
    put(&s.data, "thesis_attachments/2/b.png", b"B");

    let result = run(&s, false).await;
    assert!(result.is_ok(), "{result:?}");
    let report = result.unwrap();

    assert_eq!(report.skipped_attachments, 1);
    assert_eq!(report.skipped_reasons, vec!["symlink"]);
    assert_eq!(tip_paths(&s.store).await, vec![COPY_FILE, "thesis_attachments/2/b.png"]);
}

#[test]
fn warnings_pick_only_the_attachment_folders() {
    let all = [
        skipped("anchor.db"),
        skipped("asset_attachments"),
        skipped("anchor.db-journal"),
        skipped("asset_attachments/1/a.pdf"),
        skipped("notes.txt"),
        skipped("asset_attachmentsX/1/z.pdf"),
        skipped("thesis_attachments"),
        skipped("webview/asset_attachments/1/a.pdf"),
        skipped("thesis_attachments/3/y.pdf"),
        skipped("anchor-backup-state/state.json"),
    ];

    let picked: Vec<&str> = attachment_warnings(&all).iter().map(|item| item.path.as_str()).collect();

    assert_eq!(
        picked,
        vec!["asset_attachments", "asset_attachments/1/a.pdf", "thesis_attachments", "thesis_attachments/3/y.pdf"]
    );
}

#[tokio::test]
async fn a_leftover_copy_from_a_crash_does_not_stop_the_next_backup() {
    let s = setup("data").await;
    put(&s.data, "anchor-backup-v1/anchor.db", b"garbage from a crash");
    put(&s.data, "anchor-backup-v1/extra.txt", b"stray");
    assert!(s.data.join(COPY_FILE).exists(), "premise: the leftover is there");

    let result = run(&s, false).await;
    assert!(result.is_ok(), "{result:?}");

    assert_eq!(tip_paths(&s.store).await, vec![COPY_FILE]);
    assert!(!s.data.join(COPY_DIR).exists(), "the plain copy is gone");
}

#[tokio::test]
async fn the_plain_copy_is_gone_after_a_good_backup() {
    let s = setup("data").await;

    let result = run(&s, false).await;
    assert!(result.is_ok(), "{result:?}");

    assert!(!s.data.join(COPY_DIR).exists());
}

#[tokio::test]
async fn a_data_folder_with_a_quote_in_its_path_works() {
    let s = setup("o'brien").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");

    let result = run(&s, false).await;
    assert!(result.is_ok(), "{result:?}");

    assert_eq!(tip_paths(&s.store).await, vec![COPY_FILE, "asset_attachments/1/a.pdf"]);
}

#[cfg(unix)]
#[tokio::test]
async fn an_unreadable_folder_fails_closed_and_cleans_up() {
    use std::os::unix::fs::PermissionsExt;
    let s = setup("data").await;
    let locked = s.data.join("locked");
    fs::create_dir_all(&locked).expect("create folder");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).expect("lock the folder");
    let premise = fs::read_dir(&locked).is_err();

    let result = run(&s, false).await;
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).expect("unlock for cleanup");

    assert!(premise, "premise: the folder cannot be read (running as root would hide this)");
    assert_eq!(result, Err(BackupError::DataFolderUnreadable));
    assert!(!result.unwrap_err().to_string().contains("locked"), "the error text names no folder");
    assert_eq!(manifest_count(&s.store), 0, "the store has no manifest");
    assert!(!s.data.join(COPY_DIR).exists(), "the plain copy is gone");
}

#[tokio::test]
async fn a_store_with_backups_from_elsewhere_is_refused_without_adopt() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let first = run(&s, false).await;
    assert!(first.is_ok(), "{first:?}");
    assert_eq!(manifest_count(&s.store), 1, "premise: the store has one backup");
    put(&s.data, "asset_attachments/1/b.pdf", b"B");
    let refused = run_as_other(&s, false).await;
    assert_eq!(refused, Err(BackupError::StoreHasOtherBackups));
    assert_eq!(manifest_count(&s.store), 1, "nothing was written");

    let adopted = run_as_other(&s, true).await;
    assert!(adopted.is_ok(), "{adopted:?}");
    assert_eq!(manifest_count(&s.store), 2);
}

#[tokio::test]
async fn a_tip_other_than_the_one_this_installation_accepted_is_refused() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let first = run(&s, false).await;
    assert!(first.is_ok(), "{first:?}");

    put(&s.data, "asset_attachments/1/b.pdf", b"B");
    let by_other = run_as_other(&s, true).await;
    assert!(by_other.is_ok(), "{by_other:?}");
    assert_eq!(manifest_count(&s.store), 2, "premise: another installation wrote a newer backup");

    put(&s.data, "asset_attachments/1/c.pdf", b"C");
    let refused = run(&s, false).await;

    assert_eq!(refused, Err(BackupError::StoreHasOtherBackups));
    assert_eq!(manifest_count(&s.store), 2, "nothing was written");
}

#[tokio::test]
async fn a_second_backup_sends_only_what_changed() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    put(&s.data, "thesis_attachments/2/b.png", b"B");

    let first = run(&s, false).await;
    assert!(first.is_ok(), "{first:?}");
    assert_eq!(first.unwrap().new_blobs, 3);

    let second = run(&s, false).await;
    assert!(second.is_ok(), "{second:?}");
    assert!(second.unwrap().new_blobs <= 1, "only the database copy may be new");
}

#[tokio::test]
async fn a_new_empty_store_with_an_old_state_needs_adopt() {
    let s = setup("data").await;
    let first = run(&s, false).await;
    assert!(first.is_ok(), "{first:?}");
    assert!(state_path_in(&s.data).exists(), "premise: this installation has a state");
    fs::remove_dir_all(&s.store).expect("empty the store");

    let refused = run(&s, false).await;
    assert_eq!(refused, Err(BackupError::StoreStateMismatch));
    assert_eq!(manifest_count(&s.store), 0, "nothing was written");

    let adopted = run(&s, true).await;
    assert!(adopted.is_ok(), "{adopted:?}");
    assert_eq!(manifest_count(&s.store), 1);
}

#[tokio::test]
async fn a_corrupt_state_file_needs_adopt() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let first = run(&s, false).await;
    assert!(first.is_ok(), "{first:?}");
    fs::write(state_path_in(&s.data), b"not json").expect("corrupt the state");
    put(&s.data, "asset_attachments/1/b.pdf", b"B");

    let refused = run(&s, false).await;
    assert_eq!(refused, Err(BackupError::StoreStateMismatch));
    assert_eq!(manifest_count(&s.store), 1, "nothing was written");

    let adopted = run(&s, true).await;
    assert!(adopted.is_ok(), "{adopted:?}");
    assert_eq!(manifest_count(&s.store), 2);
}

#[tokio::test]
async fn a_leftover_copy_is_removed_even_when_the_store_is_refused() {
    let s = setup("data").await;
    let first = run(&s, false).await;
    assert!(first.is_ok(), "{first:?}");
    put(&s.data, "anchor-backup-v1/anchor.db", b"plain copy left by a crash");
    assert!(s.data.join(COPY_FILE).exists(), "premise: the leftover is there");

    let refused = run_as_other(&s, false).await;

    assert_eq!(refused, Err(BackupError::StoreHasOtherBackups));
    assert!(!s.data.join(COPY_DIR).exists(), "the leftover is gone");
}

#[cfg(unix)]
#[tokio::test]
async fn a_symlinked_attachment_id_folder_is_a_warning() {
    let s = setup("data").await;
    let elsewhere = s.root.join("elsewhere");
    fs::create_dir_all(&elsewhere).expect("create target");
    fs::write(elsewhere.join("x.pdf"), b"x").expect("write target file");
    fs::create_dir_all(s.data.join("asset_attachments")).expect("create folder");
    std::os::unix::fs::symlink(&elsewhere, s.data.join("asset_attachments/1")).expect("make the link");
    put(&s.data, "asset_attachments/2/ok.pdf", b"ok");

    let result = run(&s, false).await;
    assert!(result.is_ok(), "{result:?}");
    let report = result.unwrap();

    assert_eq!(report.skipped_attachments, 1);
    assert_eq!(report.skipped_reasons, vec!["symlink"]);
    assert_eq!(tip_paths(&s.store).await, vec![COPY_FILE, "asset_attachments/2/ok.pdf"]);
}

#[cfg(unix)]
#[tokio::test]
async fn a_symlinked_state_folder_is_refused() {
    let s = setup("data").await;
    let elsewhere = s.root.join("elsewhere");
    fs::create_dir_all(&elsewhere).expect("create target");
    std::os::unix::fs::symlink(&elsewhere, s.data.join(STATE_DIR)).expect("make the link");

    let result = run(&s, false).await;

    assert_eq!(result, Err(BackupError::Store));
    assert_eq!(manifest_count(&s.store), 0, "nothing was written");
    assert!(fs::read_dir(&elsewhere).expect("read target").next().is_none(), "the target stays empty");
}

#[tokio::test]
async fn two_spellings_of_the_same_folder_are_one_folder_for_the_lock() {
    let s = setup("data").await;
    let other_spelling = s.root.join("data").join("..").join("data");

    let vault_key = key();
    let db_path = s.data.join("anchor.db");

    let (one, two) = tokio::join!(
        run(&s, false),
        backup(&s.db, &other_spelling, &db_path, &s.store, &vault_key, 1_000, false)
    );

    assert!(one.is_ok(), "{one:?}");
    assert_eq!(two, Err(BackupError::Busy));
}

#[tokio::test]
async fn two_backups_at_once_on_the_same_folder_do_not_both_run() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");

    let (one, two) = tokio::join!(run(&s, false), run(&s, false));

    let busy = [&one, &two].iter().filter(|result| matches!(result, Err(BackupError::Busy))).count();
    assert_eq!(busy, 1, "{one:?} / {two:?}");
    assert!(one.is_ok() || two.is_ok(), "{one:?} / {two:?}");
    assert!(!s.data.join(COPY_DIR).exists(), "the plain copy is gone");
}

// ---------------------------------------------------------------------------------------------
// Restauração (PR 3b)
// ---------------------------------------------------------------------------------------------

fn restored_dir(s: &Setup) -> PathBuf {
    s.root.join("restored")
}

async fn restore_at(
    s: &Setup,
    target: &Path,
    id: Option<ObjectId>,
    state: Option<&Path>,
) -> Result<RestoreReport, BackupError> {
    restore_to(&s.store, &key(), target, id, state).await
}

async fn restore(s: &Setup, id: Option<ObjectId>, state: Option<&Path>) -> Result<RestoreReport, BackupError> {
    restore_at(s, &restored_dir(s), id, state).await
}

/// Os ids das pontas da loja (pelo `Engine` do arca).
pub(super) async fn tips_of(store: &Path) -> Vec<ObjectId> {
    reader(store).heads().await.expect("read heads").tips.iter().map(|tip| tip.id).collect()
}

fn accept_all(_relative: &str) -> bool {
    true
}

/// Um manifest de OUTRO dispositivo, por cima da ponta, com o filtro de scan que o teste escolhe.
async fn snapshot_with(s: &Setup, filter: fn(&str) -> bool, now_ms: u64) -> ObjectId {
    let engine = Engine::new(DiskStore::open(&s.store).expect("open store"), EpochKeys::derive(&key(), 0), "other-device")
        .expect("build the other engine")
        .with_scan_filter(Class::Vault, filter);
    let roots = Roots { vault: Some(s.data.clone()), ..Roots::default() };
    match engine.snapshot(&roots, now_ms).await.expect("the other device snapshots") {
        Snapshot::Created { id, .. } => id,
        Snapshot::Unchanged { .. } => panic!("premise: the other device wrote a new manifest"),
    }
}

fn manifest_path(store: &Path, id: &ObjectId) -> PathBuf {
    store.join("manifest").join(hex::encode(id.hash))
}

/// Grava bytes como um objeto manifest da loja (o nome é o hash dos bytes, como o arca exige).
fn plant_manifest(store: &Path, bytes: &[u8]) -> ObjectId {
    let id = ObjectId::of(ObjectKind::Manifest, bytes);
    fs::write(manifest_path(store, &id), bytes).expect("plant the manifest object");
    id
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("create dir");
    for entry in fs::read_dir(from).expect("read dir") {
        let entry = entry.expect("dir entry");
        let dest = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy_tree(&entry.path(), &dest);
        } else {
            fs::copy(entry.path(), dest).expect("copy file");
        }
    }
}

/// Parte do estado "um backup bom em `s`" e o transforma em DUAS pontas: a loja é copiada, cada
/// cópia ganha um backup diferente e os objetos novos são juntados. Devolve (ponta com b.pdf,
/// ponta com b.pdf e c.pdf).
async fn make_fork(s: &Setup) -> (ObjectId, ObjectId) {
    let copy = s.root.join("store-copy");
    copy_tree(&s.store, &copy);
    put(&s.data, "asset_attachments/1/b.pdf", b"B");
    let first = run(s, false).await;
    assert!(first.is_ok(), "premise: {first:?}");
    put(&s.data, "asset_attachments/1/c.pdf", b"C");
    let db_path = s.data.join("anchor.db");
    let line_b =
        Destination::Remote { id: remote_destination_id("https://other.example.com", "line-b").expect("line b") };
    let second = backup_in(&s.db, &s.data, &db_path, &line_b, open_disk(&copy), &key(), 2_000, true).await;
    assert!(second.is_ok(), "premise: {second:?}");
    let line_a = tips_of(&s.store).await;
    let line_b = tips_of(&copy).await;
    assert_eq!((line_a.len(), line_b.len()), (1, 1), "premise: one tip on each side");
    copy_tree(&copy, &s.store);
    assert_eq!(tips_of(&s.store).await.len(), 2, "premise: the store now has two latest backups");
    (line_a[0], line_b[0])
}

#[tokio::test]
async fn a_restore_brings_back_the_database_and_the_attachments() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"pdf bytes");
    put(&s.data, "thesis_attachments/2/b.png", b"png bytes");
    let made = run(&s, false).await;
    assert!(made.is_ok(), "premise: {made:?}");
    let before = files_under(&s.store).len();
    let target = restored_dir(&s);
    assert!(!target.exists(), "premise: nothing restored yet");

    let result = restore(&s, None, None).await;
    assert!(result.is_ok(), "{result:?}");
    let report = result.unwrap();

    assert_eq!((report.files, report.skipped_attachments), (3, 0));
    assert_eq!((report.created_at, report.counter), (1_000, 1));
    assert_eq!(report.id, tips_of(&s.store).await[0]);
    assert_eq!(fs::read(target.join("asset_attachments/1/a.pdf")).expect("attachment"), b"pdf bytes");
    assert_eq!(fs::read(target.join("thesis_attachments/2/b.png")).expect("attachment"), b"png bytes");
    assert_eq!(files_under(&target).len(), 3, "the database and the two attachments, nothing else");
    assert_eq!(files_under(&s.store).len(), before, "a restore never writes into the store");

    let url = format!("sqlite://{}?mode=ro", target.join(COPY_FILE).display());
    let copy = Database::connect(url).await.expect("open the restored database");
    let rows = copy
        .query_all_raw(Statement::from_string(DbBackend::Sqlite, "SELECT name FROM workspace ORDER BY id".to_owned()))
        .await
        .expect("query the restored database");
    let names: Vec<String> = rows.iter().map(|row| row.try_get::<String>("", "name").expect("name column")).collect();
    assert_eq!(names, vec!["Meu Workspace".to_string(), "Petrobras".to_string()]);
}

#[tokio::test]
async fn a_missing_or_empty_target_folder_is_accepted() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let made = run(&s, false).await;
    assert!(made.is_ok(), "premise: {made:?}");
    let missing = s.root.join("new-folder");
    let empty = s.root.join("empty-folder");
    fs::create_dir_all(&empty).expect("create the empty folder");
    assert!(!missing.exists(), "premise: the first target does not exist");

    let into_missing = restore_at(&s, &missing, None, None).await;
    let into_empty = restore_at(&s, &empty, None, None).await;

    assert!(into_missing.is_ok(), "{into_missing:?}");
    assert!(into_empty.is_ok(), "{into_empty:?}");
    assert!(missing.join(COPY_FILE).is_file());
    assert!(empty.join(COPY_FILE).is_file());
}

#[tokio::test]
async fn a_target_with_a_file_is_refused_and_left_alone() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let made = run(&s, false).await;
    assert!(made.is_ok(), "premise: {made:?}");
    let target = restored_dir(&s);
    fs::create_dir_all(&target).expect("create the target");
    fs::write(target.join("keep.txt"), b"mine").expect("write the file");

    let result = restore(&s, None, None).await;

    assert_eq!(result, Err(BackupError::TargetNotEmpty));
    assert_eq!(files_under(&target), vec![target.join("keep.txt")]);
    assert_eq!(fs::read(target.join("keep.txt")).expect("kept file"), b"mine");
}

#[tokio::test]
async fn a_wrong_key_is_refused_and_the_target_is_not_created() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let made = run(&s, false).await;
    assert!(made.is_ok(), "premise: {made:?}");
    assert_eq!(manifest_count(&s.store), 1, "premise: one backup in the store");
    let other_key = VaultKey::from_bytes([9u8; 32]);

    let result = restore_to(&s.store, &other_key, &restored_dir(&s), None, None).await;

    assert_eq!(result, Err(BackupError::BackupsUnreadable));
    assert!(!restored_dir(&s).exists());
}

#[tokio::test]
async fn a_store_without_backups_says_so_and_nothing_is_created() {
    let s = setup("data").await;
    assert!(!s.store.exists(), "premise: the store folder does not exist");

    let result = restore(&s, None, None).await;
    let listed = list_backups(&s.store, &key()).await;

    assert_eq!(result, Err(BackupError::NoBackup));
    assert_eq!(listed, Ok(BackupList { versions: Vec::new(), unreadable: 0 }));
    assert!(!s.store.exists(), "asking must not create blob/ and manifest/ in a folder");
    assert!(!restored_dir(&s).exists());

    DiskStore::open(&s.store).expect("create an empty store");
    let again = restore(&s, None, None).await;
    assert_eq!(again, Err(BackupError::NoBackup));
}

#[tokio::test]
async fn two_latest_backups_need_a_choice() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let made = run(&s, false).await;
    assert!(made.is_ok(), "premise: {made:?}");
    let (with_b, with_c) = make_fork(&s).await;

    let refused = restore(&s, None, None).await;
    assert_eq!(refused, Err(BackupError::SeveralTips));
    assert!(!restored_dir(&s).exists());

    let chosen = restore(&s, Some(with_b), None).await;
    assert!(chosen.is_ok(), "{chosen:?}");
    assert_eq!(chosen.unwrap().id, with_b);
    assert!(restored_dir(&s).join("asset_attachments/1/b.pdf").is_file());
    assert!(!restored_dir(&s).join("asset_attachments/1/c.pdf").exists(), "the other line has the c.pdf");
    assert_ne!(with_b, with_c);
}

#[tokio::test]
async fn an_older_version_of_the_same_line_can_be_listed_and_restored() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let one = run(&s, false).await;
    assert!(one.is_ok(), "premise: {one:?}");
    let first = tips_of(&s.store).await[0];
    put(&s.data, "asset_attachments/1/b.pdf", b"B");
    let two = run(&s, false).await;
    assert!(two.is_ok(), "premise: {two:?}");
    let second = tips_of(&s.store).await[0];
    assert_ne!(first, second, "premise: two different backups");

    let listed = list_backups(&s.store, &key()).await;
    assert_eq!(
        listed,
        Ok(BackupList {
            versions: vec![
                BackupVersion { id: second, created_at: 1_000, counter: 2, has_database: true, is_tip: true },
                BackupVersion { id: first, created_at: 1_000, counter: 1, has_database: true, is_tip: false },
            ],
            unreadable: 0,
        })
    );

    let result = restore(&s, Some(first), None).await;
    assert!(result.is_ok(), "{result:?}");
    let report = result.unwrap();
    assert_eq!((report.id, report.counter), (first, 1));
    assert!(restored_dir(&s).join("asset_attachments/1/a.pdf").is_file());
    assert!(!restored_dir(&s).join("asset_attachments/1/b.pdf").exists(), "the older version has no b.pdf");
}

#[tokio::test]
async fn a_version_that_is_not_in_the_store_is_unknown() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let made = run(&s, false).await;
    assert!(made.is_ok(), "premise: {made:?}");
    let tip = tips_of(&s.store).await[0];
    let absent = ObjectId { kind: ObjectKind::Manifest, hash: [1u8; 32] };
    let wrong_kind = ObjectId { kind: ObjectKind::Blob, hash: tip.hash };

    let by_absent = restore(&s, Some(absent), None).await;
    let by_kind = restore(&s, Some(wrong_kind), None).await;

    assert_eq!(by_absent, Err(BackupError::UnknownVersion));
    assert_eq!(by_kind, Err(BackupError::UnknownVersion));
    assert!(!restored_dir(&s).exists());
}

#[tokio::test]
async fn an_unreadable_backup_blocks_the_default_choice_but_not_a_chosen_one() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let made = run(&s, false).await;
    assert!(made.is_ok(), "premise: {made:?}");
    let tip = tips_of(&s.store).await[0];
    // um manifest da mesma época que não abre: o último byte (a etiqueta de autenticação) muda
    let mut broken = fs::read(manifest_path(&s.store, &tip)).expect("read the manifest object");
    let last = broken.len() - 1;
    broken[last] ^= 0xff;
    plant_manifest(&s.store, &broken);
    let heads = reader(&s.store).heads().await.expect("read heads");
    assert_eq!((heads.tips.len(), heads.rejected.len()), (1, 1), "premise: one good tip and one unreadable");

    let refused = restore(&s, None, None).await;
    assert_eq!(refused, Err(BackupError::BackupsUnreadable));
    assert!(!restored_dir(&s).exists());

    let listed = list_backups(&s.store, &key()).await;
    assert!(listed.is_ok(), "{listed:?}");
    let listed = listed.unwrap();
    assert_eq!((listed.versions.len(), listed.unreadable), (1, 1));

    let chosen = restore(&s, Some(tip), None).await;
    assert!(chosen.is_ok(), "{chosen:?}");
}

#[tokio::test]
async fn a_latest_backup_without_the_database_is_refused_and_an_older_one_can_be_picked() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let made = run(&s, false).await;
    assert!(made.is_ok(), "premise: {made:?}");
    let good = tips_of(&s.store).await[0];
    let without_db = snapshot_with(&s, is_attachment_file_path, 2_000).await;
    assert_eq!(tips_of(&s.store).await, vec![without_db], "premise: the newest backup has no database");

    let refused = restore(&s, None, None).await;
    assert_eq!(refused, Err(BackupError::BackupWithoutDatabase));
    assert!(!restored_dir(&s).exists());

    let listed = list_backups(&s.store, &key()).await;
    assert_eq!(
        listed,
        Ok(BackupList {
            versions: vec![
                BackupVersion { id: without_db, created_at: 2_000, counter: 2, has_database: false, is_tip: true },
                BackupVersion { id: good, created_at: 1_000, counter: 1, has_database: true, is_tip: false },
            ],
            unreadable: 0,
        })
    );

    let chosen = restore(&s, Some(good), None).await;
    assert!(chosen.is_ok(), "{chosen:?}");
    assert!(restored_dir(&s).join(COPY_FILE).is_file());
}

#[tokio::test]
async fn a_backup_with_files_outside_the_layout_is_refused() {
    let s = setup("data").await;
    put(&s.data, COPY_FILE, b"stands in for the database copy");
    put(&s.data, "notes.txt", b"not part of the layout");
    let foreign = snapshot_with(&s, accept_all, 2_000).await;
    let heads = reader(&s.store).heads().await.expect("read heads");
    let paths: Vec<&str> = heads.tips[0].manifest.files.iter().map(|f| f.path.as_str()).collect();
    assert!(paths.contains(&COPY_FILE) && paths.contains(&"notes.txt"), "premise: {paths:?}");

    let by_default = restore(&s, None, None).await;
    let by_id = restore(&s, Some(foreign), None).await;

    assert_eq!(by_default, Err(BackupError::BackupHasUnknownFiles));
    assert_eq!(by_id, Err(BackupError::BackupHasUnknownFiles));
    assert!(!restored_dir(&s).exists());
}

#[tokio::test]
async fn an_object_with_a_newer_key_epoch_is_reported_as_another_key_or_version() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let made = run(&s, false).await;
    assert!(made.is_ok(), "premise: {made:?}");
    let tip = tips_of(&s.store).await[0];
    // só o cabeçalho em claro diz a época (bytes 8 a 12); quem escreve na pasta pode forjá-lo
    let mut forged = fs::read(manifest_path(&s.store, &tip)).expect("read the manifest object");
    forged[8..12].copy_from_slice(&1u32.to_be_bytes());
    plant_manifest(&s.store, &forged);
    let premise = reader(&s.store).heads().await;
    assert!(
        matches!(premise, Err(EngineError::NeedsNewKey { have: 0, found: 1 })),
        "premise: the arca refuses a store with an epoch it does not know: {premise:?}"
    );

    let by_default = restore(&s, None, None).await;
    let by_id = restore(&s, Some(tip), None).await;
    let listed = list_backups(&s.store, &key()).await;

    assert_eq!(by_default, Err(BackupError::StoreFromOtherKeyOrVersion));
    assert_eq!(by_id, Err(BackupError::StoreFromOtherKeyOrVersion));
    assert_eq!(listed, Err(BackupError::StoreFromOtherKeyOrVersion));
    assert!(!restored_dir(&s).exists());
}

#[tokio::test]
async fn a_store_that_went_back_in_time_is_refused_when_this_installation_has_a_state() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let one = run(&s, false).await;
    assert!(one.is_ok(), "premise: {one:?}");
    let first = tips_of(&s.store).await[0];
    put(&s.data, "asset_attachments/1/b.pdf", b"B");
    let two = run(&s, false).await;
    assert!(two.is_ok(), "premise: {two:?}");
    let second = tips_of(&s.store).await[0];
    let state = state_path_in(&s.data);
    assert!(state.is_file(), "premise: this installation accepted the second backup");
    // quem só escreve na loja apaga o manifest mais novo: a ponta passa a ser a primeira
    fs::remove_file(manifest_path(&s.store, &second)).expect("remove the newest manifest");
    assert_eq!(tips_of(&s.store).await, vec![first], "premise: the store went back to the older backup");

    let refused = restore(&s, None, Some(state.as_path())).await;
    assert_eq!(refused, Err(BackupError::NotTheAcceptedBackup));
    assert!(!restored_dir(&s).exists());

    // sem estado (PC novo) não há o que conferir; com `id` a pessoa escolheu a versão pela lista
    let without_state = restore_at(&s, &s.root.join("r-no-state"), None, None).await;
    assert!(without_state.is_ok(), "{without_state:?}");
    let chosen = restore_at(&s, &s.root.join("r-chosen"), Some(first), Some(state.as_path())).await;
    assert!(chosen.is_ok(), "{chosen:?}");
}

#[tokio::test]
async fn a_newer_backup_from_another_installation_on_top_of_the_accepted_one_is_allowed() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let one = run(&s, false).await;
    assert!(one.is_ok(), "premise: {one:?}");
    let accepted = tips_of(&s.store).await[0];
    let state = state_path_in(&s.data);
    assert!(state.is_file(), "premise: this installation has a state");
    // outra instalação grava por cima da que esta aceitou (outro PC, mesma loja)
    put(&s.data, "asset_attachments/1/b.pdf", b"B");
    let by_other = run_as_other(&s, true).await;
    assert!(by_other.is_ok(), "premise: {by_other:?}");
    let newer = tips_of(&s.store).await[0];
    assert_ne!(accepted, newer, "premise: the latest backup is not the accepted one");

    let result = restore(&s, None, Some(state.as_path())).await;

    assert!(result.is_ok(), "{result:?}");
    assert_eq!(result.unwrap().id, newer);
}

#[tokio::test]
async fn a_target_inside_the_store_is_refused() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let made = run(&s, false).await;
    assert!(made.is_ok(), "premise: {made:?}");
    let inside = s.store.join("restored");

    let in_a_subfolder = restore_at(&s, &inside, None, None).await;
    let the_store_itself = restore_at(&s, &s.store, None, None).await;

    assert_eq!(in_a_subfolder, Err(BackupError::TargetInsideStore));
    assert_eq!(the_store_itself, Err(BackupError::TargetInsideStore));
    assert!(!inside.exists());
}

#[tokio::test]
async fn a_relative_target_is_refused() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let made = run(&s, false).await;
    assert!(made.is_ok(), "premise: {made:?}");
    let relative = Path::new("anchor-arca-test-relative-restore");

    let result = restore_to(&s.store, &key(), relative, None, None).await;
    let created = relative.exists();
    let _ = fs::remove_dir_all(relative);

    assert_eq!(result, Err(BackupError::TargetNotAbsolute));
    assert!(!created, "nothing is created in the current directory");
}

#[tokio::test]
async fn two_restores_into_the_same_folder_do_not_both_run() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let made = run(&s, false).await;
    assert!(made.is_ok(), "premise: {made:?}");

    let (one, two) = tokio::join!(restore(&s, None, None), restore(&s, None, None));

    let busy = [&one, &two].iter().filter(|result| matches!(result, Err(BackupError::TargetBusy))).count();
    assert_eq!(busy, 1, "{one:?} / {two:?}");
    assert!(one.is_ok() || two.is_ok(), "{one:?} / {two:?}");
}

#[tokio::test]
async fn a_missing_blob_is_reported_as_damage_and_the_target_goes_back() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let made = run(&s, false).await;
    assert!(made.is_ok(), "premise: {made:?}");
    let blobs = files_under(&s.store.join("blob"));
    assert_eq!(blobs.len(), 2, "premise: the database and one attachment");
    // o anexo é o menor: o banco é gravado antes e tem de ser desfeito
    let smallest = blobs.iter().min_by_key(|path| fs::metadata(path).expect("metadata").len()).expect("a blob");
    fs::remove_file(smallest).expect("remove the attachment blob");

    let result = restore(&s, None, None).await;

    assert_eq!(result, Err(BackupError::BackupDamaged));
    assert!(!restored_dir(&s).exists(), "the folder the restore created is gone");
}

#[cfg(unix)]
#[tokio::test]
async fn an_unwritable_target_is_reported_as_not_writable() {
    use std::os::unix::fs::PermissionsExt;
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let made = run(&s, false).await;
    assert!(made.is_ok(), "premise: {made:?}");
    let parent = s.root.join("readonly");
    fs::create_dir_all(&parent).expect("create the parent");
    fs::set_permissions(&parent, fs::Permissions::from_mode(0o500)).expect("make it read-only");
    let probe = fs::create_dir(parent.join("probe"));

    let result = restore_at(&s, &parent.join("restored"), None, None).await;

    fs::set_permissions(&parent, fs::Permissions::from_mode(0o700)).expect("make it writable again");
    assert!(probe.is_err(), "premise: this process cannot write there (not root)");
    assert_eq!(result, Err(BackupError::TargetNotWritable));
}

#[cfg(unix)]
#[tokio::test]
async fn restored_files_are_private() {
    use std::os::unix::fs::PermissionsExt;
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let made = run(&s, false).await;
    assert!(made.is_ok(), "premise: {made:?}");

    let result = restore(&s, None, None).await;
    assert!(result.is_ok(), "{result:?}");

    let target = restored_dir(&s);
    let mode = |path: &Path| fs::metadata(path).expect("metadata").permissions().mode() & 0o777;
    let loose_files: Vec<PathBuf> = files_under(&target).into_iter().filter(|path| mode(path) != 0o600).collect();
    assert!(loose_files.is_empty(), "{loose_files:?}");
    for folder in [target.clone(), target.join(COPY_DIR), target.join("asset_attachments")] {
        assert_eq!(mode(&folder), 0o700, "{folder:?}");
    }
}

// Reforços depois da auditoria do código (mutações que sobreviveriam).

#[tokio::test]
async fn a_restore_on_the_same_installation_works_when_the_latest_is_the_accepted_backup() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let made = run(&s, false).await;
    assert!(made.is_ok(), "premise: {made:?}");
    let state = state_path_in(&s.data);
    assert!(state.is_file(), "premise: this installation has a state");

    let result = restore(&s, None, Some(state.as_path())).await;

    assert!(result.is_ok(), "{result:?}");
    assert_eq!(result.unwrap().id, tips_of(&s.store).await[0]);
}

#[tokio::test]
async fn a_state_path_with_no_file_behaves_like_a_new_installation() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let made = run(&s, false).await;
    assert!(made.is_ok(), "premise: {made:?}");
    let missing = s.root.join("no-state.json");
    assert!(!missing.exists(), "premise: there is no state file");

    let result = restore(&s, None, Some(missing.as_path())).await;

    assert!(result.is_ok(), "{result:?}");
}

#[tokio::test]
async fn a_corrupt_state_file_is_reported_as_such() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let made = run(&s, false).await;
    assert!(made.is_ok(), "premise: {made:?}");
    let broken = s.root.join("broken-state.json");
    fs::write(&broken, b"{").expect("write the broken state");
    assert!(DeviceState::load(&broken).is_err(), "premise: the arca cannot read this state file");

    let result = restore(&s, None, Some(broken.as_path())).await;

    assert_eq!(result, Err(BackupError::StateUnreadable));
    assert!(!restored_dir(&s).exists());
}

#[tokio::test]
async fn the_state_check_follows_the_history_through_more_than_one_backup() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let one = run(&s, false).await;
    assert!(one.is_ok(), "premise: {one:?}");
    let state = state_path_in(&s.data);
    // outra instalação grava duas vezes por cima da que esta aceitou
    put(&s.data, "asset_attachments/1/b.pdf", b"B");
    let two = run_as_other(&s, true).await;
    assert!(two.is_ok(), "premise: {two:?}");
    put(&s.data, "asset_attachments/1/c.pdf", b"C");
    let three = run_as_other(&s, false).await;
    assert!(three.is_ok(), "premise: {three:?}");
    assert_eq!(manifest_count(&s.store), 3, "premise: three backups in a line");

    let result = restore(&s, None, Some(state.as_path())).await;

    assert!(result.is_ok(), "{result:?}");
    assert_eq!(result.unwrap().id, tips_of(&s.store).await[0]);
}

#[tokio::test]
async fn a_merged_history_lists_both_parents_and_restores_the_merge() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let made = run(&s, false).await;
    assert!(made.is_ok(), "premise: {made:?}");
    let (with_b, with_c) = make_fork(&s).await;
    let merged = reader(&s.store).merge(3_000).await;
    let merged_id = match merged {
        Ok(MergeOutcome::Merged { id, .. }) => id,
        other => panic!("premise: the two latest backups merge cleanly: {other:?}"),
    };
    assert_eq!(tips_of(&s.store).await, vec![merged_id], "premise: one tip after the merge");

    let listed = list_backups(&s.store, &key()).await;
    assert!(listed.is_ok(), "{listed:?}");
    let listed = listed.unwrap();
    assert_eq!(listed.versions.len(), 4, "the first backup, both lines and the merge");
    assert_eq!(listed.versions.iter().filter(|version| version.is_tip).count(), 1);
    assert!(listed.versions.iter().any(|version| version.id == with_b && !version.is_tip));
    assert!(listed.versions.iter().any(|version| version.id == with_c && !version.is_tip));

    let result = restore(&s, None, None).await;
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(result.unwrap().id, merged_id);
    assert!(restored_dir(&s).join("asset_attachments/1/b.pdf").is_file());
    assert!(restored_dir(&s).join("asset_attachments/1/c.pdf").is_file());
}

#[tokio::test]
async fn a_changed_blob_is_reported_as_damage_and_an_existing_empty_target_stays_empty() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let made = run(&s, false).await;
    assert!(made.is_ok(), "premise: {made:?}");
    let blobs = files_under(&s.store.join("blob"));
    assert_eq!(blobs.len(), 2, "premise: the database and one attachment");
    // o anexo é o menor: o banco é gravado antes e tem de ser desfeito
    let smallest = blobs.iter().min_by_key(|path| fs::metadata(path).expect("metadata").len()).expect("a blob");
    fs::write(smallest, b"not what was stored").expect("change the attachment blob");
    let empty = s.root.join("empty-target");
    fs::create_dir_all(&empty).expect("create the empty target");

    let into_missing = restore(&s, None, None).await;
    let into_empty = restore_at(&s, &empty, None, None).await;

    assert_eq!(into_missing, Err(BackupError::BackupDamaged));
    assert!(!restored_dir(&s).exists());
    assert_eq!(into_empty, Err(BackupError::BackupDamaged));
    assert!(empty.is_dir(), "the folder that existed is still there");
    assert_eq!(fs::read_dir(&empty).expect("read the target").count(), 0, "and it is empty again");
}

#[cfg(unix)]
#[tokio::test]
async fn a_target_that_reaches_the_store_through_a_link_is_refused() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let made = run(&s, false).await;
    assert!(made.is_ok(), "premise: {made:?}");
    let link = s.root.join("link-to-store");
    std::os::unix::fs::symlink(&s.store, &link).expect("make the link");

    let through_link = restore_at(&s, &link.join("restored"), None, None).await;
    let store_by_link = restore_to(&link, &key(), &s.store.join("restored"), None, None).await;

    assert_eq!(through_link, Err(BackupError::TargetInsideStore));
    assert_eq!(store_by_link, Err(BackupError::TargetInsideStore));
    assert!(!s.store.join("restored").exists());
}

#[tokio::test]
async fn a_target_with_a_parent_component_is_refused() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let made = run(&s, false).await;
    assert!(made.is_ok(), "premise: {made:?}");
    let tricky = s.root.join("somewhere").join("..").join("restored");

    let result = restore_at(&s, &tricky, None, None).await;

    assert_eq!(result, Err(BackupError::TargetNotPlain));
    assert!(!restored_dir(&s).exists());
}

#[tokio::test]
async fn the_list_is_ordered_by_the_counter_not_by_the_declared_date() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let db_path = s.data.join("anchor.db");
    let one = backup(&s.db, &s.data, &db_path, &s.store, &key(), 5_000, false).await;
    assert!(one.is_ok(), "premise: {one:?}");
    put(&s.data, "asset_attachments/1/b.pdf", b"B");
    let two = backup(&s.db, &s.data, &db_path, &s.store, &key(), 1_000, false).await;
    assert!(two.is_ok(), "premise: {two:?}");

    let listed = list_backups(&s.store, &key()).await;

    assert!(listed.is_ok(), "{listed:?}");
    let order: Vec<(u64, u64)> = listed.unwrap().versions.iter().map(|v| (v.counter, v.created_at)).collect();
    assert_eq!(order, vec![(2, 1_000), (1, 5_000)], "the newest backup has the older declared date");
}

#[tokio::test]
async fn a_restore_is_refused_while_this_process_holds_the_folder() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let made = run(&s, false).await;
    assert!(made.is_ok(), "premise: {made:?}");
    let _held = BusyGuard::acquire(&resolve_path(&restored_dir(&s))).expect("premise: nobody holds the folder");

    let result = restore(&s, None, None).await;

    assert_eq!(result, Err(BackupError::TargetBusy));
    assert!(!restored_dir(&s).exists());
}

// ---------------------------------------------------------------------------------------------
// P44 (ponta a ponta): localização da loja, troca pendente e códigos de erro
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn store_location_must_be_absolute_and_disjoint_from_data_and_live_db() {
    let s = setup("data").await;
    let db_path = s.data.join("anchor.db");
    let inside = s.data.join("store-inside");
    let lookalike = s.root.join("store-lookalike");
    let dotdot = s.data.join("store").join("..").join("data");
    let cases: [(&Path, Result<(), BackupError>); 8] = [
        (Path::new(""), Err(BackupError::StoreNotAbsolute)),
        (Path::new("relative/store"), Err(BackupError::StoreNotAbsolute)),
        (&dotdot, Err(BackupError::StoreNotPlain)),
        (&s.data, Err(BackupError::StoreOverlapsData)),
        (&inside, Err(BackupError::StoreOverlapsData)),
        (&s.root, Err(BackupError::StoreOverlapsData)),
        (&s.store, Ok(())),
        (&lookalike, Ok(())),
    ];
    let mut wrong = Vec::new();
    for (store, expected) in cases {
        let got = check_store_location(&s.data, Some(&db_path), store);
        if got != expected {
            wrong.push(format!("{store:?}: expected {expected:?}, got {got:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");

    // banco vivo fora de data_dir (ANCHOR_DB_PATH): loja que é ancestral da pasta do banco é recusada
    let data2 = s.root.join("data2");
    fs::create_dir_all(&data2).expect("create second data dir");
    let db_dir = s.root.join("dbdir");
    fs::create_dir_all(&db_dir).expect("create db dir");
    let db2 = db_dir.join("anchor.db");
    let store2 = s.root.join("store2");
    let mut wrong = Vec::new();
    let cases: [(&Path, Result<(), BackupError>); 3] = [
        (&db_dir, Err(BackupError::StoreOverlapsData)),
        (&db2, Err(BackupError::StoreOverlapsData)),
        (&store2, Ok(())),
    ];
    for (store, expected) in cases {
        let got = check_store_location(&data2, Some(&db2), store);
        if got != expected {
            wrong.push(format!("{store:?}: expected {expected:?}, got {got:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[cfg(unix)]
#[tokio::test]
async fn store_location_through_a_link_to_the_data_folder_is_refused() {
    let s = setup("data").await;
    let db_path = s.data.join("anchor.db");
    let link = s.root.join("link-to-data");
    std::os::unix::fs::symlink(&s.data, &link).expect("make the link");
    let link_to_root = s.root.join("link-to-root");
    std::os::unix::fs::symlink(&s.root, &link_to_root).expect("make the root link");
    let mut wrong = Vec::new();
    let cases: [(&Path, &Path, Result<(), BackupError>); 3] = [
        (&s.data, &link.join("store"), Err(BackupError::StoreOverlapsData)),
        (&s.data, &link_to_root.join("data").join("store"), Err(BackupError::StoreOverlapsData)),
        (&link, &s.data.join("store"), Err(BackupError::StoreOverlapsData)),
    ];
    for (data, store, expected) in cases {
        let got = check_store_location(data, Some(&db_path), store);
        if got != expected {
            wrong.push(format!("{store:?}: expected {expected:?}, got {got:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[tokio::test]
async fn backup_and_prepare_swap_refuse_a_store_overlapping_the_data_folder() {
    let s = setup("data").await;
    let db_path = s.data.join("anchor.db");
    let inside = s.data.join("store-inside");

    let copied = backup(&s.db, &s.data, &db_path, &inside, &key(), 1_000, false).await;
    let prepared = prepare_swap(&inside, &key(), None, &s.data, &db_path).await;

    assert_eq!(copied, Err(BackupError::StoreOverlapsData));
    assert_eq!(prepared, Err(BackupError::StoreOverlapsData));
    assert!(!inside.exists(), "nothing was created inside the data folder");
    assert!(!s.data.join(SWAP_DIR).exists(), "the preparation folder was not created");

    // banco vivo fora de data_dir: loja que é ancestral da pasta do banco é recusada também pelo
    // backup e pelo prepare_swap (não só pelo helper).
    let outside_dir = s.root.join("outside-db");
    let outside_db = outside_dir.join("anchor.db");
    let copied = backup(&s.db, &s.data, &outside_db, &outside_dir, &key(), 1_000, false).await;
    let prepared = prepare_swap(&outside_dir, &key(), None, &s.data, &outside_db).await;
    assert_eq!(copied, Err(BackupError::StoreOverlapsData));
    assert_eq!(prepared, Err(BackupError::StoreOverlapsData));
    assert!(!outside_dir.exists());
}

#[tokio::test]
async fn backup_is_refused_while_a_swap_is_pending_without_touching_the_leftover_copy() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let made = run(&s, false).await;
    assert!(made.is_ok(), "premise: {made:?}");
    let db_path = s.data.join("anchor.db");
    let tip = tips_of(&s.store).await[0];
    let prepared = prepare_swap(&s.store, &key(), Some(tip), &s.data, &db_path).await;
    assert!(prepared.is_ok(), "premise: {prepared:?}");
    assert_eq!(pending_swap(&s.data), Ok(true));
    let leftover = s.data.join(COPY_DIR).join("leftover.bin");
    fs::create_dir_all(leftover.parent().expect("parent")).expect("create leftover dir");
    fs::write(&leftover, b"keep").expect("write leftover");

    let result = run(&s, false).await;

    assert_eq!(result, Err(BackupError::SwapPending));
    assert!(leftover.is_file(), "refused before remove_leftover_copy");
    assert!(s.data.join(SWAP_DIR).join(SWAP_MARKER).is_file(), "the pending marker is intact");

    // marcador corrompido: recusa fechado (erro próprio), não "não há troca"
    fs::write(s.data.join(SWAP_DIR).join(SWAP_MARKER), b"not json").expect("corrupt marker");
    assert_eq!(pending_swap(&s.data), Err(BackupError::SwapMarkerUnreadable));
    assert_eq!(run(&s, false).await, Err(BackupError::SwapMarkerUnreadable));
    assert!(leftover.is_file(), "refused before remove_leftover_copy even with a corrupt marker");
}

#[tokio::test]
async fn pending_swap_accepts_only_a_directory_with_a_readable_marker() {
    let s = setup("data").await;
    assert_eq!(pending_swap(&s.data), Ok(false), "no preparation folder");
    fs::create_dir_all(s.data.join(SWAP_DIR)).expect("create orphan preparation dir");
    assert_eq!(pending_swap(&s.data), Ok(false), "orphan folder without marker");
    fs::create_dir_all(s.data.join(SWAP_DIR).join(SWAP_MARKER)).expect("create marker directory");
    assert_eq!(pending_swap(&s.data), Err(BackupError::SwapMarkerUnreadable), "marker is a directory");
    fs::remove_dir_all(s.data.join(SWAP_DIR)).expect("remove preparation dir");
    fs::write(s.data.join(SWAP_DIR), b"not a directory").expect("write file as preparation path");
    assert_eq!(pending_swap(&s.data), Err(BackupError::SwapMarkerUnreadable), "preparation path is a file");
}

#[cfg(unix)]
#[tokio::test]
async fn pending_swap_refuses_a_preparation_folder_that_is_a_link() {
    let s = setup("data").await;
    let elsewhere = s.root.join("elsewhere");
    fs::create_dir_all(&elsewhere).expect("create target dir");
    std::os::unix::fs::symlink(&elsewhere, s.data.join(SWAP_DIR)).expect("link preparation folder");

    assert_eq!(pending_swap(&s.data), Err(BackupError::SwapMarkerUnreadable));
}

#[tokio::test]
async fn prepare_swap_refuses_a_corrupt_pending_marker_like_the_other_paths() {
    let s = setup("data").await;
    let db_path = s.data.join("anchor.db");
    fs::create_dir_all(s.data.join(SWAP_DIR)).expect("create preparation folder");
    fs::write(s.data.join(SWAP_DIR).join(SWAP_MARKER), b"not json").expect("write corrupt marker");

    let prepared = prepare_swap(&s.store, &key(), None, &s.data, &db_path).await;

    assert_eq!(prepared, Err(BackupError::SwapMarkerUnreadable));
    assert!(s.data.join(SWAP_DIR).join(SWAP_MARKER).is_file(), "the corrupt marker is left for inspection");
}

#[test]
fn backup_error_codes_are_stable_and_unique() {
    use std::collections::BTreeSet;
    let all = [
        (BackupError::Busy, "BACKUP_BUSY"),
        (BackupError::ConfigUnavailable, "BACKUP_CONFIG_UNAVAILABLE"),
        (BackupError::DatabaseTooLarge, "BACKUP_DATABASE_TOO_LARGE"),
        (BackupError::DatabaseCopy, "BACKUP_DATABASE_COPY"),
        (BackupError::DatabaseChangedDuringBackup, "BACKUP_DATABASE_CHANGED_DURING_BACKUP"),
        (BackupError::StoreHasOtherBackups, "BACKUP_STORE_HAS_OTHER_BACKUPS"),
        (BackupError::StoreStateMismatch, "BACKUP_STORE_STATE_MISMATCH"),
        (BackupError::DataFolderUnreadable, "BACKUP_DATA_FOLDER_UNREADABLE"),
        (BackupError::DatabaseMissingFromBackup, "BACKUP_DATABASE_MISSING_FROM_BACKUP"),
        (BackupError::Store, "BACKUP_STORE"),
        (BackupError::NoBackup, "BACKUP_NO_BACKUP"),
        (BackupError::BackupsUnreadable, "BACKUP_BACKUPS_UNREADABLE"),
        (BackupError::SeveralTips, "BACKUP_SEVERAL_TIPS"),
        (BackupError::UnknownVersion, "BACKUP_UNKNOWN_VERSION"),
        (BackupError::BackupWithoutDatabase, "BACKUP_WITHOUT_DATABASE"),
        (BackupError::BackupHasUnknownFiles, "BACKUP_HAS_UNKNOWN_FILES"),
        (BackupError::TargetNotEmpty, "BACKUP_TARGET_NOT_EMPTY"),
        (BackupError::TargetNotWritable, "BACKUP_TARGET_NOT_WRITABLE"),
        (BackupError::TargetInsideStore, "BACKUP_TARGET_INSIDE_STORE"),
        (BackupError::TargetNotAbsolute, "BACKUP_TARGET_NOT_ABSOLUTE"),
        (BackupError::BackupDamaged, "BACKUP_DAMAGED"),
        (BackupError::StoreFromOtherKeyOrVersion, "BACKUP_STORE_FROM_OTHER_KEY_OR_VERSION"),
        (BackupError::NotTheAcceptedBackup, "BACKUP_NOT_THE_ACCEPTED_BACKUP"),
        (BackupError::TargetBusy, "BACKUP_TARGET_BUSY"),
        (BackupError::TargetNotPlain, "BACKUP_TARGET_NOT_PLAIN"),
        (BackupError::StateUnreadable, "BACKUP_STATE_UNREADABLE"),
        (BackupError::SwapPending, "BACKUP_SWAP_PENDING"),
        (BackupError::RestoredDatabaseInvalid, "BACKUP_RESTORED_DATABASE_INVALID"),
        (BackupError::RestoredDatabaseTooNew, "BACKUP_RESTORED_DATABASE_TOO_NEW"),
        (BackupError::SwapMarkerUnreadable, "BACKUP_SWAP_MARKER_UNREADABLE"),
        (BackupError::SwapApplyFailed, "BACKUP_SWAP_APPLY_FAILED"),
        (BackupError::StoreNotAbsolute, "BACKUP_STORE_NOT_ABSOLUTE"),
        (BackupError::StoreNotPlain, "BACKUP_STORE_NOT_PLAIN"),
        (BackupError::StoreOverlapsData, "BACKUP_STORE_OVERLAPS_DATA"),
        (BackupError::NoPendingRestore, "BACKUP_NO_PENDING_RESTORE"),
        (BackupError::StoreQuotaExceeded, "BACKUP_STORE_QUOTA_EXCEEDED"),
        (BackupError::StoreAccessDenied, "BACKUP_STORE_ACCESS_DENIED"),
        (BackupError::StoreSecureConnectionRefused, "BACKUP_STORE_SECURE_CONNECTION_REFUSED"),
        (BackupError::StoreServiceUnavailable, "BACKUP_STORE_SERVICE_UNAVAILABLE"),
        (BackupError::StoreObjectTooLarge, "BACKUP_STORE_OBJECT_TOO_LARGE"),
        (BackupError::StoreExchangeInvalid, "BACKUP_STORE_EXCHANGE_INVALID"),
        (BackupError::RemoteConfigInvalid, "BACKUP_REMOTE_CONFIG_INVALID"),
        (BackupError::RemoteConnected, "BACKUP_REMOTE_CONNECTED"),
        (BackupError::DeviceIdUnavailable, "BACKUP_DEVICE_ID_UNAVAILABLE"),
        (BackupError::Cancelled, "BACKUP_CANCELLED"),
        (BackupError::AccountBusy, "BACKUP_ACCOUNT_BUSY"),
        (BackupError::AccountBrowser, "BACKUP_ACCOUNT_BROWSER"),
        (BackupError::AccountListener, "BACKUP_ACCOUNT_LISTENER"),
        (BackupError::AccountTimedOut, "BACKUP_ACCOUNT_TIMED_OUT"),
        (BackupError::AccountCancelled, "BACKUP_ACCOUNT_CANCELLED"),
        (BackupError::AccountDenied, "BACKUP_ACCOUNT_DENIED"),
        (BackupError::AccountRejected, "BACKUP_ACCOUNT_REJECTED"),
        (BackupError::AccountMismatch, "BACKUP_ACCOUNT_MISMATCH"),
        (BackupError::AccountKeyringUnavailable, "BACKUP_ACCOUNT_KEYRING_UNAVAILABLE"),
        (BackupError::AccountServiceUnavailable, "BACKUP_ACCOUNT_SERVICE_UNAVAILABLE"),
        (BackupError::AccountExchangeInvalid, "BACKUP_ACCOUNT_EXCHANGE_INVALID"),
    ];
    let mut seen = BTreeSet::new();
    let mut wrong = Vec::new();
    for (error, expected) in &all {
        if error.code() != *expected {
            wrong.push(format!("{error:?}: expected {expected}, got {}", error.code()));
        }
        if !seen.insert(error.code()) {
            wrong.push(format!("duplicate code {}", error.code()));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
    assert_eq!(seen.len(), all.len());
}
