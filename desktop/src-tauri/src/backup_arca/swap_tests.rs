//! Testes da troca do `anchor.db` vivo e do `adopt` (P44 (j), B3). O `Setup` vem de `tests.rs`:
//! banco SQLite em arquivo com o schema real, loja em pasta e a mesma chave.

use std::fs;
use std::path::{Path, PathBuf};

use arca_core::disk::DiskStore;
use arca_core::engine::{Engine, Roots, Snapshot};
use arca_core::manifest::{Class, Hash32};
use arca_core::state::DeviceState;
use arca_core::EpochKeys;
use migration::{MigrationName, Migrator, MigratorTrait};
use sea_orm::{ConnectionTrait, Database, DatabaseConnection, DbBackend, Statement, Value};

use super::swap::{
    copy_replace_file, looks_like_sqlite, remove_dir_with_retry, validate_restored_database, DISCARDS, SWAP_DIR,
    SWAP_MARKER, SWAP_OLD, SWAP_RESTORED,
};
use super::destination::{remote_destination_id, state_path_for, Destination};
use super::tests::{key, prepare_swap, put, run, run_as_other, setup, tips_of, Setup};
use super::{
    apply_pending_swap, backup as backup_in, open_disk, pending_swap, prepare_swap as prepare_swap_in, state_path_in,
    verify_pending_swap, BackupError, COPY_FILE, STATE_DIR, SwapApplied,
};

fn accept_copy(relative: &str) -> bool {
    relative == COPY_FILE
}

fn db_path(s: &Setup) -> PathBuf {
    s.data.join("anchor.db")
}

fn swap_dir(s: &Setup) -> PathBuf {
    s.data.join(SWAP_DIR)
}

fn marker_path(s: &Setup) -> PathBuf {
    swap_dir(s).join(SWAP_MARKER)
}

/// Fecha o pool que o `Setup` mantém em `anchor.db` antes de qualquer MOVIMENTO do banco, seja o do
/// `apply_pending_swap` ou o `fs::rename` que o próprio teste faz para simular a queda (na retomada o
/// `apply` nem move o banco: `swap.rs`, `staged_db_ready == false`). Em produção a troca roda antes de
/// `db::connect` (`lib.rs`), sem pool aberto; o Windows não move arquivo aberto (erro 32), o Linux sim.
/// Limite: os testes de recusa (`SwapApplyFailed` antes de tocar o vivo) NÃO o chamam porque ainda leem
/// `s.db` depois; no Windows, se uma recusa regredir, o `apply` falha pelo erro 32 com o mesmo
/// `SwapApplyFailed`, então só o Linux prova essas regras.
async fn release_db(s: &Setup) {
    s.db.get_sqlite_connection_pool().close().await;
}

fn read_marker_json(s: &Setup) -> serde_json::Value {
    let text = fs::read_to_string(marker_path(s)).expect("read the marker");
    serde_json::from_str(&text).expect("marker json")
}

fn sidecar(db: &Path, suffix: &str) -> PathBuf {
    let mut name = db.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

async fn workspace_names(db: &DatabaseConnection) -> Vec<String> {
    let rows = db
        .query_all_raw(Statement::from_string(DbBackend::Sqlite, "SELECT name FROM workspace ORDER BY name".to_owned()))
        .await
        .expect("query workspace names");
    rows.iter().map(|row| row.try_get("", "name").expect("workspace name")).collect()
}

async fn connect_file_db(path: &Path) -> DatabaseConnection {
    Database::connect(format!("sqlite://{}?mode=rwc", path.display())).await.expect("connect file database")
}

/// Banco SQLite com o schema real aplicado; o chamador fecha a conexão.
async fn migrated_file_db(path: &Path) -> DatabaseConnection {
    let db = connect_file_db(path).await;
    Migrator::up(&db, None).await.expect("run migrations");
    db
}

// ---------------------------------------------------------------------------------------------
// Validação do SQLite restaurado (entrada não confiável)
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn a_migrated_database_passes_the_restore_validation() {
    let s = setup("data").await;

    let result = validate_restored_database(&db_path(&s)).await;

    assert!(result.is_ok(), "{result:?}");
}

#[tokio::test]
async fn an_older_schema_is_migrated_in_the_preparation_before_the_swap() {
    let s = setup("data").await;
    let path = s.root.join("old-anchor.db");
    let db = connect_file_db(&path).await;
    Migrator::up(&db, Some(1)).await.expect("apply one migration");
    db.close().await.expect("close the old database");

    let result = validate_restored_database(&path).await;

    assert!(result.is_ok(), "{result:?}");
    let db = connect_file_db(&path).await;
    let rows = db
        .query_all_raw(Statement::from_string(
            DbBackend::Sqlite,
            "SELECT version FROM seaql_migrations".to_owned(),
        ))
        .await
        .expect("query migrations");
    db.close().await.expect("close the migrated database");
    assert_eq!(rows.len(), Migrator::migrations().len(), "the preparation ran the pending migrations");
}

#[tokio::test]
async fn a_file_that_is_not_sqlite_is_refused() {
    let s = setup("data").await;
    let path = s.root.join("not-a-database.db");
    fs::write(&path, b"this is not a sqlite database").expect("write the fake database");

    assert_eq!(validate_restored_database(&path).await, Err(BackupError::RestoredDatabaseInvalid));
}

#[tokio::test]
async fn a_database_without_seaql_migrations_is_refused() {
    let s = setup("data").await;
    let path = s.root.join("empty-anchor.db");
    let db = connect_file_db(&path).await;
    db.execute_unprepared("CREATE TABLE something (x INTEGER)")
        .await
        .expect("create a table");
    db.close().await.expect("close the database");

    assert_eq!(validate_restored_database(&path).await, Err(BackupError::RestoredDatabaseInvalid));
}

#[tokio::test]
async fn a_database_with_a_known_migrations_file_but_an_empty_table_is_refused() {
    let s = setup("data").await;
    let path = s.root.join("no-migrations.db");
    let db = connect_file_db(&path).await;
    db.execute_unprepared("CREATE TABLE seaql_migrations (version TEXT PRIMARY KEY)")
        .await
        .expect("create seaql_migrations");
    db.close().await.expect("close the database");

    assert_eq!(validate_restored_database(&path).await, Err(BackupError::RestoredDatabaseInvalid));
}

#[tokio::test]
async fn a_database_with_an_unknown_migration_version_is_refused_as_too_new() {
    let s = setup("data").await;
    let path = s.root.join("newer-anchor.db");
    let db = connect_file_db(&path).await;
    db.execute_unprepared("CREATE TABLE seaql_migrations (version TEXT PRIMARY KEY)")
        .await
        .expect("create seaql_migrations");
    db.execute_unprepared("INSERT INTO seaql_migrations (version) VALUES ('m99999999_999999_future')")
        .await
        .expect("insert the unknown version");
    db.close().await.expect("close the database");

    assert_eq!(validate_restored_database(&path).await, Err(BackupError::RestoredDatabaseTooNew));
}

#[tokio::test]
async fn a_migrations_table_with_a_gap_is_refused() {
    let s = setup("data").await;
    let path = s.root.join("gap-anchor.db");
    let known: Vec<String> = Migrator::migrations().iter().map(|migration| migration.name().to_owned()).collect();
    assert!(known.len() >= 2, "premise: at least two migrations");
    let db = connect_file_db(&path).await;
    db.execute_unprepared("CREATE TABLE seaql_migrations (version TEXT PRIMARY KEY)")
        .await
        .expect("create seaql_migrations");
    // só a 2ª versão conhecida: falta a 1ª, então não é um prefixo contíguo
    db.execute_raw(Statement::from_sql_and_values(
        DbBackend::Sqlite,
        "INSERT INTO seaql_migrations (version) VALUES (?)",
        [Value::from(known[1].clone())],
    ))
    .await
    .expect("insert a known version");
    db.close().await.expect("close the database");

    assert_eq!(validate_restored_database(&path).await, Err(BackupError::RestoredDatabaseInvalid));
}

#[tokio::test]
async fn a_damaged_database_is_refused() {
    let s = setup("data").await;
    let path = s.root.join("damaged-anchor.db");
    let db = migrated_file_db(&path).await;
    db.close().await.expect("close the database");
    fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .expect("open for truncation")
        .set_len(100)
        .expect("truncate the database");

    assert_eq!(validate_restored_database(&path).await, Err(BackupError::RestoredDatabaseInvalid));
}

// ---------------------------------------------------------------------------------------------
// Preparo e aplicação da troca
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn a_prepared_swap_replaces_the_database_and_attachments_and_cleans_up() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let made = run(&s, false).await;
    assert!(made.is_ok(), "premise: {made:?}");
    let tip = tips_of(&s.store).await[0];
    // muda o banco e os anexos vivos DEPOIS do backup; o restore tem de desfazer isso
    crate::test_support::workspace(&s.db, "AfterBackup").await;
    put(&s.data, "asset_attachments/1/later.pdf", b"L");
    put(&s.data, "thesis_attachments/2/b.png", b"B");

    let prepared = prepare_swap(&s.store, &key(), None, &s.data, &db_path(&s)).await;

    assert!(prepared.is_ok(), "{prepared:?}");
    assert!(marker_path(&s).is_file(), "premise: the marker is written");
    assert!(
        workspace_names(&s.db).await.iter().any(|name| name == "AfterBackup"),
        "premise: prepare does not touch the live database"
    );
    assert!(s.data.join("asset_attachments/1/later.pdf").exists(), "premise: prepare does not touch live attachments");
    // os sidecars só entram depois de preparar (abrir o banco vivo com um `-journal` falso o SQLite
    // consome) e a ausência deles depois do swap é conferida antes de abrir o banco restaurado
    for suffix in ["-journal", "-wal", "-shm"] {
        fs::write(sidecar(&db_path(&s), suffix), b"old sidecar").expect("write sidecar");
        assert!(sidecar(&db_path(&s), suffix).is_file(), "premise: sidecar {suffix} exists before the swap");
    }

    release_db(&s).await;
    let applied = apply_pending_swap(&s.data, &db_path(&s));

    assert_eq!(applied, Ok(Some(SwapApplied { restored_id: Hash32(tip.hash) })), "{applied:?}");
    for suffix in ["-journal", "-wal", "-shm"] {
        assert!(!sidecar(&db_path(&s), suffix).exists(), "sidecar {suffix} is removed");
    }
    let restored_db = connect_file_db(&db_path(&s)).await;
    let names = workspace_names(&restored_db).await;
    restored_db.close().await.expect("close restored db");
    assert!(names.iter().any(|name| name == "Petrobras"), "{names:?}");
    assert!(!names.iter().any(|name| name == "AfterBackup"), "{names:?}");
    assert_eq!(fs::read(s.data.join("asset_attachments/1/a.pdf")).expect("restored attachment"), b"A");
    assert!(!s.data.join("asset_attachments/1/later.pdf").exists(), "the attachment made after the backup is gone");
    assert!(!s.data.join("thesis_attachments").exists(), "a folder absent from the backup is gone");
    assert!(!swap_dir(&s).exists(), "the staging folder and marker are gone");
    assert_eq!(
        DeviceState::load(&state_path_in(&s.data)).expect("load state"),
        Some(DeviceState { key_epoch: 0, last_accepted: Hash32(tip.hash) }),
        "state still points at the accepted tip"
    );
    assert_eq!(apply_pending_swap(&s.data, &db_path(&s)), Ok(None), "a second apply has no marker and does nothing");
}

#[tokio::test]
async fn a_prepared_swap_replaces_the_live_thesis_attachments() {
    let s = setup("data").await;
    put(&s.data, "thesis_attachments/2/t.pdf", b"T");
    let made = run(&s, false).await;
    assert!(made.is_ok(), "premise: {made:?}");
    let tip = tips_of(&s.store).await[0];
    put(&s.data, "thesis_attachments/2/t.pdf", b"CHANGED");
    put(&s.data, "thesis_attachments/2/later.pdf", b"L");

    let prepared = prepare_swap(&s.store, &key(), None, &s.data, &db_path(&s)).await;
    assert!(prepared.is_ok(), "{prepared:?}");
    assert!(
        read_marker_json(&s)["thesis_attachments"].is_string(),
        "premise: the marker digests the staged thesis attachments"
    );
    assert!(
        swap_dir(&s).join(SWAP_RESTORED).join("thesis_attachments/2/t.pdf").is_file(),
        "premise: the restored thesis attachment is staged"
    );
    release_db(&s).await;
    let applied = apply_pending_swap(&s.data, &db_path(&s));

    assert_eq!(applied, Ok(Some(SwapApplied { restored_id: Hash32(tip.hash) })), "{applied:?}");
    assert_eq!(
        fs::read(s.data.join("thesis_attachments/2/t.pdf")).expect("restored thesis attachment"),
        b"T"
    );
    assert!(
        !s.data.join("thesis_attachments/2/later.pdf").exists(),
        "the thesis attachment made after the backup is gone"
    );
    assert!(!swap_dir(&s).exists(), "the staging folder and marker are gone");
}

#[tokio::test]
async fn a_swap_on_a_new_installation_saves_the_state_for_the_restored_version() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let made = run(&s, false).await;
    assert!(made.is_ok(), "premise: {made:?}");
    let tip = tips_of(&s.store).await[0];
    let state = state_path_in(&s.data);
    fs::remove_file(&state).expect("simulate a new installation without state");
    assert!(!state.exists(), "premise: no state file");

    let prepared = prepare_swap(&s.store, &key(), None, &s.data, &db_path(&s)).await;
    assert!(prepared.is_ok(), "{prepared:?}");
    release_db(&s).await;
    let applied = apply_pending_swap(&s.data, &db_path(&s));

    assert!(applied.is_ok(), "{applied:?}");
    assert_eq!(
        DeviceState::load(&state).expect("load state"),
        Some(DeviceState { key_epoch: 0, last_accepted: Hash32(tip.hash) }),
        "the state is written after the swap, not at restore_to"
    );
}

#[tokio::test]
async fn a_swap_restoring_an_older_version_keeps_the_accepted_state() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let one = run(&s, false).await;
    assert!(one.is_ok(), "premise: {one:?}");
    let first = tips_of(&s.store).await[0];
    put(&s.data, "asset_attachments/1/b.pdf", b"B");
    let two = run(&s, false).await;
    assert!(two.is_ok(), "premise: {two:?}");
    let second = tips_of(&s.store).await[0];
    assert_ne!(first, second, "premise: two versions in the store");

    let prepared = prepare_swap(&s.store, &key(), Some(first), &s.data, &db_path(&s)).await;
    assert!(prepared.is_ok(), "{prepared:?}");
    release_db(&s).await;
    let applied = apply_pending_swap(&s.data, &db_path(&s));

    assert!(applied.is_ok(), "{applied:?}");
    assert_eq!(
        DeviceState::load(&state_path_in(&s.data)).expect("load state"),
        Some(DeviceState { key_epoch: 0, last_accepted: Hash32(second.hash) }),
        "choosing an older version does not move last_accepted back"
    );
    assert!(s.data.join("asset_attachments/1/a.pdf").exists());
    assert!(!s.data.join("asset_attachments/1/b.pdf").exists(), "the older version's attachments are live");
}

#[tokio::test]
async fn a_swap_does_not_overwrite_a_state_that_changed_after_prepare() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let made = run(&s, false).await;
    assert!(made.is_ok(), "premise: {made:?}");
    let state = state_path_in(&s.data);
    fs::remove_file(&state).expect("simulate no state at prepare");
    let prepared = prepare_swap(&s.store, &key(), None, &s.data, &db_path(&s)).await;
    assert!(prepared.is_ok(), "{prepared:?}");
    // outra operação avançou o estado entre o preparo e a abertura do app
    let later = DeviceState { key_epoch: 0, last_accepted: Hash32([9u8; 32]) };
    later.save(&state).expect("save a state after prepare");

    release_db(&s).await;
    let applied = apply_pending_swap(&s.data, &db_path(&s));

    assert!(applied.is_ok(), "{applied:?}");
    assert_eq!(DeviceState::load(&state).expect("load state"), Some(later), "the newer state is kept");
}

#[tokio::test]
async fn a_swap_is_refused_while_another_is_pending() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let made = run(&s, false).await;
    assert!(made.is_ok(), "premise: {made:?}");
    let first = prepare_swap(&s.store, &key(), None, &s.data, &db_path(&s)).await;
    assert!(first.is_ok(), "{first:?}");
    put(&s.data, "asset_attachments/1/live.pdf", b"L");

    let second = prepare_swap(&s.store, &key(), None, &s.data, &db_path(&s)).await;

    assert_eq!(second, Err(BackupError::SwapPending));
    assert!(marker_path(&s).is_file(), "the first marker is still there");
    assert!(s.data.join("asset_attachments/1/live.pdf").exists(), "the live files are untouched");
}

#[tokio::test]
async fn a_prepare_refuses_a_restored_database_that_is_not_valid() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/live.pdf", b"L");
    let fake_store = s.root.join("fake-store");
    let fake_vault = s.root.join("fake-vault");
    put(&fake_vault, COPY_FILE, b"not a sqlite database");
    let store = DiskStore::open(&fake_store).expect("open fake store");
    let engine = Engine::new(store, EpochKeys::derive(&key(), 0), "other-device")
        .expect("build the fake engine")
        .with_scan_filter(Class::Vault, accept_copy);
    let roots = Roots { vault: Some(fake_vault), ..Roots::default() };
    let made = engine.snapshot(&roots, 1_000).await.expect("snapshot the fake vault");
    assert!(matches!(made, Snapshot::Created { .. }), "premise: the fake store has one backup");

    let result = prepare_swap(&fake_store, &key(), None, &s.data, &db_path(&s)).await;

    assert_eq!(result, Err(BackupError::RestoredDatabaseInvalid));
    assert!(!swap_dir(&s).exists(), "the staging folder is gone after the validation fails");
    assert!(s.data.join("asset_attachments/1/live.pdf").exists(), "the live files are untouched");
}

#[tokio::test]
async fn a_corrupt_marker_is_refused_without_touching_the_live_files() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/live.pdf", b"L");
    fs::create_dir_all(swap_dir(&s)).expect("create swap dir");
    fs::write(marker_path(&s), b"{not a marker").expect("write the corrupt marker");

    let result = apply_pending_swap(&s.data, &db_path(&s));

    assert_eq!(result, Err(BackupError::SwapMarkerUnreadable));
    assert!(s.data.join("asset_attachments/1/live.pdf").exists());
    assert!(marker_path(&s).is_file(), "the corrupt marker is left for inspection");
}

#[tokio::test]
async fn a_corrupt_state_refuses_the_swap_before_touching_the_live_files() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let made = run(&s, false).await;
    assert!(made.is_ok(), "premise: {made:?}");
    let prepared = prepare_swap(&s.store, &key(), None, &s.data, &db_path(&s)).await;
    assert!(prepared.is_ok(), "{prepared:?}");
    crate::test_support::workspace(&s.db, "AfterBackup").await;
    put(&s.data, "asset_attachments/1/later.pdf", b"L");
    fs::write(state_path_in(&s.data), b"not json").expect("corrupt the state");

    let result = apply_pending_swap(&s.data, &db_path(&s));

    assert_eq!(result, Err(BackupError::StateUnreadable));
    assert!(s.data.join("asset_attachments/1/later.pdf").exists(), "the live attachments are untouched");
    assert!(
        workspace_names(&s.db).await.iter().any(|name| name == "AfterBackup"),
        "the live database is untouched"
    );
    assert!(marker_path(&s).is_file(), "the marker is still pending");
}

#[tokio::test]
async fn a_pending_swap_that_crashed_after_placing_the_database_still_finishes() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let made = run(&s, false).await;
    assert!(made.is_ok(), "premise: {made:?}");
    let tip = tips_of(&s.store).await[0];
    let prepared = prepare_swap(&s.store, &key(), None, &s.data, &db_path(&s)).await;
    assert!(prepared.is_ok(), "{prepared:?}");
    release_db(&s).await;
    let restored = swap_dir(&s).join(SWAP_RESTORED);
    // queda depois de o banco e a pasta de anexo restaurados já terem ido para o lugar, com o
    // banco antigo sem pasta antiga correspondente (old/ ainda não existe)
    fs::remove_dir_all(s.data.join("asset_attachments")).expect("remove live attachments");
    fs::rename(restored.join(COPY_FILE), db_path(&s)).expect("place the restored database");
    fs::rename(restored.join("asset_attachments"), s.data.join("asset_attachments"))
        .expect("place the restored attachments");
    assert!(marker_path(&s).is_file(), "premise: the marker survived the crash");
    assert!(!swap_dir(&s).join(SWAP_OLD).exists(), "premise: old/ was not created yet");

    let applied = apply_pending_swap(&s.data, &db_path(&s));

    assert_eq!(applied, Ok(Some(SwapApplied { restored_id: Hash32(tip.hash) })), "{applied:?}");
    assert_eq!(fs::read(s.data.join("asset_attachments/1/a.pdf")).expect("restored attachment"), b"A");
    assert!(!marker_path(&s).exists(), "the marker is gone");
    assert!(!swap_dir(&s).exists(), "the staging folder is gone");
}

#[tokio::test]
async fn a_pending_swap_retry_with_the_live_attachments_already_in_old_still_finishes() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let made = run(&s, false).await;
    assert!(made.is_ok(), "premise: {made:?}");
    let tip = tips_of(&s.store).await[0];
    put(&s.data, "asset_attachments/1/later.pdf", b"L");
    let prepared = prepare_swap(&s.store, &key(), None, &s.data, &db_path(&s)).await;
    assert!(prepared.is_ok(), "{prepared:?}");
    let restored = swap_dir(&s).join(SWAP_RESTORED);
    release_db(&s).await;
    let old = swap_dir(&s).join(SWAP_OLD);
    // queda depois de trocar o banco e de mover a pasta viva para old/, antes de pôr a restaurada
    fs::create_dir_all(&old).expect("create old dir");
    fs::rename(db_path(&s), old.join("anchor.db")).expect("move the old database to old/");
    fs::rename(restored.join(COPY_FILE), db_path(&s)).expect("place the restored database");
    fs::rename(s.data.join("asset_attachments"), old.join("asset_attachments")).expect("move live attachments to old/");
    assert!(marker_path(&s).is_file(), "premise: the marker survived the crash");
    assert!(restored.join("asset_attachments").is_dir(), "premise: the restored attachments are still staged");
    assert!(
        old.join("asset_attachments/1/later.pdf").is_file(),
        "premise: the live attachments are in old/"
    );

    assert_eq!(verify_pending_swap(&s.data, &db_path(&s)), Ok(true), "a retomada passa na checagem só-leitura");
    let applied = apply_pending_swap(&s.data, &db_path(&s));

    assert_eq!(applied, Ok(Some(SwapApplied { restored_id: Hash32(tip.hash) })), "{applied:?}");
    assert_eq!(fs::read(s.data.join("asset_attachments/1/a.pdf")).expect("restored attachment"), b"A");
    assert!(
        !s.data.join("asset_attachments/1/later.pdf").exists(),
        "the attachments moved to old/ are gone with old/"
    );
    assert!(!swap_dir(&s).exists(), "the staging folder is gone");
}

#[tokio::test]
async fn a_pending_swap_with_the_live_attachments_in_both_data_and_old_is_refused() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let made = run(&s, false).await;
    assert!(made.is_ok(), "premise: {made:?}");
    put(&s.data, "asset_attachments/1/live.pdf", b"L");
    let prepared = prepare_swap(&s.store, &key(), None, &s.data, &db_path(&s)).await;
    assert!(prepared.is_ok(), "{prepared:?}");
    let old_folder = swap_dir(&s).join(SWAP_OLD).join("asset_attachments");
    fs::create_dir_all(&old_folder).expect("plant old/asset_attachments while the live folder still exists");
    assert!(old_folder.is_dir(), "premise: the old attachment folder exists");
    assert!(s.data.join("asset_attachments").is_dir(), "premise: the live attachment folder exists");
    assert!(
        swap_dir(&s).join(SWAP_RESTORED).join("asset_attachments/1/a.pdf").is_file(),
        "premise: the restored attachment is staged"
    );

    assert_eq!(verify_pending_swap(&s.data, &db_path(&s)), Err(BackupError::SwapApplyFailed));
    assert_eq!(apply_pending_swap(&s.data, &db_path(&s)), Err(BackupError::SwapApplyFailed));
    assert!(s.data.join("asset_attachments/1/live.pdf").exists(), "the live attachments are untouched");
    assert!(marker_path(&s).is_file(), "the marker stays pending");
    assert!(
        swap_dir(&s).join(SWAP_RESTORED).join("asset_attachments/1/a.pdf").is_file(),
        "the staged attachments are untouched"
    );
}

#[tokio::test]
async fn a_pending_swap_without_restored_attachments_is_refused_when_live_and_old_both_exist() {
    let s = setup("data").await;
    let made = run(&s, false).await;
    assert!(made.is_ok(), "premise: {made:?}");
    put(&s.data, "asset_attachments/1/live.pdf", b"L");
    let prepared = prepare_swap(&s.store, &key(), None, &s.data, &db_path(&s)).await;
    assert!(prepared.is_ok(), "{prepared:?}");
    assert!(
        read_marker_json(&s)["asset_attachments"].is_null(),
        "premise: the backup has no asset attachments"
    );
    let old_folder = swap_dir(&s).join(SWAP_OLD).join("asset_attachments");
    fs::create_dir_all(old_folder.join("1")).expect("plant old attachments");
    fs::write(old_folder.join("1/old.pdf"), b"OLD").expect("write old attachment");
    assert!(old_folder.is_dir(), "premise: the old attachment folder exists");
    assert!(s.data.join("asset_attachments").is_dir(), "premise: the live attachment folder exists");

    assert_eq!(verify_pending_swap(&s.data, &db_path(&s)), Err(BackupError::SwapApplyFailed));
    assert_eq!(apply_pending_swap(&s.data, &db_path(&s)), Err(BackupError::SwapApplyFailed));
    assert_eq!(
        fs::read(s.data.join("asset_attachments/1/live.pdf")).expect("live attachment"),
        b"L"
    );
    assert_eq!(fs::read(old_folder.join("1/old.pdf")).expect("old attachment"), b"OLD");
    assert!(marker_path(&s).is_file(), "the marker stays pending");
    assert!(
        swap_dir(&s).join(SWAP_RESTORED).join(COPY_FILE).is_file(),
        "the staged database is untouched"
    );
}

#[tokio::test]
async fn a_pending_swap_retry_moves_a_live_sidecar_out_of_the_way() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let made = run(&s, false).await;
    assert!(made.is_ok(), "premise: {made:?}");
    let tip = tips_of(&s.store).await[0];
    let prepared = prepare_swap(&s.store, &key(), None, &s.data, &db_path(&s)).await;
    assert!(prepared.is_ok(), "{prepared:?}");
    let restored = swap_dir(&s).join(SWAP_RESTORED);
    release_db(&s).await;
    // queda depois de o banco e a pasta de anexo restaurados já terem ido para o lugar
    fs::remove_dir_all(s.data.join("asset_attachments")).expect("remove live attachments");
    fs::rename(restored.join(COPY_FILE), db_path(&s)).expect("place the restored database");
    fs::rename(restored.join("asset_attachments"), s.data.join("asset_attachments"))
        .expect("place the restored attachments");
    let journal = sidecar(&db_path(&s), "-journal");
    fs::write(&journal, b"unexpected sidecar").expect("plant a sidecar next to the live database");
    assert_eq!(
        verify_pending_swap(&s.data, &db_path(&s)),
        Ok(true),
        "premise: a regular sidecar is not refused by the check"
    );

    let applied = apply_pending_swap(&s.data, &db_path(&s));

    assert_eq!(applied, Ok(Some(SwapApplied { restored_id: Hash32(tip.hash) })), "{applied:?}");
    assert!(!journal.exists(), "the retry does not leave a sidecar next to the restored database");
    assert!(!marker_path(&s).exists(), "the marker is gone");
    assert!(!swap_dir(&s).exists(), "the staging folder is gone");
}

#[cfg(unix)]
#[tokio::test]
async fn an_unexpected_sidecar_link_in_a_pending_swap_retry_is_refused() {
    use std::os::unix::fs::symlink;
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let made = run(&s, false).await;
    assert!(made.is_ok(), "premise: {made:?}");
    let prepared = prepare_swap(&s.store, &key(), None, &s.data, &db_path(&s)).await;
    assert!(prepared.is_ok(), "{prepared:?}");
    let restored = swap_dir(&s).join(SWAP_RESTORED);
    // queda depois de o banco e a pasta de anexo restaurados já terem ido para o lugar
    fs::remove_dir_all(s.data.join("asset_attachments")).expect("remove live attachments");
    fs::rename(restored.join(COPY_FILE), db_path(&s)).expect("place the restored database");
    fs::rename(restored.join("asset_attachments"), s.data.join("asset_attachments"))
        .expect("place the restored attachments");
    let target = s.root.join("sidecar-target");
    fs::create_dir_all(&target).expect("create sidecar target");
    let planted = target.join("inside.txt");
    fs::write(&planted, b"untouched").expect("write sidecar target file");
    symlink(&planted, sidecar(&db_path(&s), "-journal")).expect("plant a sidecar symlink");

    assert_eq!(verify_pending_swap(&s.data, &db_path(&s)), Err(BackupError::SwapApplyFailed));
    assert_eq!(apply_pending_swap(&s.data, &db_path(&s)), Err(BackupError::SwapApplyFailed));
    assert!(marker_path(&s).is_file(), "the marker stays pending");
    assert!(!swap_dir(&s).join(SWAP_OLD).exists(), "the refusal happens before creating old/");
    assert_eq!(fs::read(&planted).expect("read sidecar target"), b"untouched");
    assert_eq!(fs::read_dir(&target).expect("read sidecar target dir").count(), 1);
}

#[cfg(unix)]
#[tokio::test]
async fn a_failed_state_save_in_a_retry_keeps_the_sidecar_in_old() {
    use std::os::unix::fs::PermissionsExt;
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let made = run(&s, false).await;
    assert!(made.is_ok(), "premise: {made:?}");
    let prepared = prepare_swap(&s.store, &key(), None, &s.data, &db_path(&s)).await;
    assert!(prepared.is_ok(), "{prepared:?}");
    let restored = swap_dir(&s).join(SWAP_RESTORED);
    // queda depois de o banco e a pasta de anexo restaurados já terem ido para o lugar
    fs::remove_dir_all(s.data.join("asset_attachments")).expect("remove live attachments");
    fs::rename(restored.join(COPY_FILE), db_path(&s)).expect("place the restored database");
    fs::rename(restored.join("asset_attachments"), s.data.join("asset_attachments"))
        .expect("place the restored attachments");
    let journal = sidecar(&db_path(&s), "-journal");
    fs::write(&journal, b"unexpected sidecar").expect("plant a sidecar next to the live database");
    let state = state_path_in(&s.data);
    fs::remove_file(&state).expect("simulate a new installation without state");
    let state_dir = s.data.join(STATE_DIR);
    assert!(state_dir.is_dir(), "premise: the state folder exists");
    fs::set_permissions(&state_dir, fs::Permissions::from_mode(0o500)).expect("lock the state folder");
    let can_write = fs::File::create(state_dir.join("probe")).is_ok();
    if can_write {
        let _ = fs::remove_file(state_dir.join("probe"));
    }
    assert!(!can_write, "premise: the state folder is read-only (running as root would hide this)");

    let failed = apply_pending_swap(&s.data, &db_path(&s));
    fs::set_permissions(&state_dir, fs::Permissions::from_mode(0o700)).expect("unlock for cleanup");

    assert_eq!(failed, Err(BackupError::SwapApplyFailed));
    assert!(marker_path(&s).is_file(), "the marker is still pending");
    let old_journal = swap_dir(&s).join(SWAP_OLD).join("anchor.db-journal");
    assert_eq!(
        fs::read(&old_journal).expect("old sidecar preserved"),
        b"unexpected sidecar",
        "the sidecar is preserved in old/ when the swap fails after moving it"
    );
    assert!(!journal.exists(), "the sidecar is no longer next to the live database");

    let retried = apply_pending_swap(&s.data, &db_path(&s));

    assert!(retried.is_ok(), "{retried:?}");
    assert!(!swap_dir(&s).exists(), "the staging folder is gone after the retry");
}

#[tokio::test]
async fn a_pending_swap_without_the_restored_database_is_refused() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let made = run(&s, false).await;
    assert!(made.is_ok(), "premise: {made:?}");
    let prepared = prepare_swap(&s.store, &key(), None, &s.data, &db_path(&s)).await;
    assert!(prepared.is_ok(), "{prepared:?}");
    crate::test_support::workspace(&s.db, "AfterBackup").await;
    put(&s.data, "asset_attachments/1/live.pdf", b"L");
    fs::remove_file(swap_dir(&s).join(SWAP_RESTORED).join(COPY_FILE)).expect("delete the staged database");

    let result = apply_pending_swap(&s.data, &db_path(&s));

    assert_eq!(result, Err(BackupError::SwapApplyFailed));
    assert!(s.data.join("asset_attachments/1/live.pdf").exists(), "the live attachments are untouched");
    assert!(
        workspace_names(&s.db).await.iter().any(|name| name == "AfterBackup"),
        "the live database is untouched"
    );
    assert!(marker_path(&s).is_file(), "the marker stays pending");
}

#[tokio::test]
async fn a_pending_swap_with_a_tampered_staged_database_is_refused_before_touching_the_live_files() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let made = run(&s, false).await;
    assert!(made.is_ok(), "premise: {made:?}");
    let prepared = prepare_swap(&s.store, &key(), None, &s.data, &db_path(&s)).await;
    assert!(prepared.is_ok(), "{prepared:?}");
    crate::test_support::workspace(&s.db, "AfterBackup").await;
    put(&s.data, "asset_attachments/1/live.pdf", b"L");
    fs::write(swap_dir(&s).join(SWAP_RESTORED).join(COPY_FILE), b"tampered database")
        .expect("tamper with the staged database");

    let result = apply_pending_swap(&s.data, &db_path(&s));

    assert_eq!(result, Err(BackupError::SwapApplyFailed));
    assert!(s.data.join("asset_attachments/1/live.pdf").exists(), "the live attachments are untouched");
    assert!(
        workspace_names(&s.db).await.iter().any(|name| name == "AfterBackup"),
        "the live database is untouched"
    );
    assert!(marker_path(&s).is_file(), "the marker stays pending");
}

#[tokio::test]
async fn an_orphan_staging_folder_without_a_marker_is_cleaned_up() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/live.pdf", b"L");
    fs::create_dir_all(swap_dir(&s).join(SWAP_RESTORED)).expect("create an orphan staging folder");
    fs::write(swap_dir(&s).join(SWAP_RESTORED).join("leftover"), b"x").expect("write a leftover");

    let result = apply_pending_swap(&s.data, &db_path(&s));

    assert_eq!(result, Ok(None));
    assert!(!swap_dir(&s).exists(), "the orphan staging folder is gone");
    assert!(s.data.join("asset_attachments/1/live.pdf").exists(), "the live files are untouched");
}

// ---------------------------------------------------------------------------------------------
// `adopt` (backup sobre loja que esta instalação não aceitou)
// ---------------------------------------------------------------------------------------------

#[cfg(unix)]
#[tokio::test]
async fn a_failed_adopt_keeps_the_state_file() {
    use std::os::unix::fs::PermissionsExt;
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let first = run(&s, false).await;
    assert!(first.is_ok(), "premise: {first:?}");
    let state = state_path_in(&s.data);
    let before = DeviceState::load(&state).expect("load the state");
    assert!(before.is_some(), "premise: the installation has a state");
    let locked = s.data.join("locked");
    fs::create_dir_all(&locked).expect("create folder");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).expect("lock the folder");
    let premise = fs::read_dir(&locked).is_err();

    let result = run(&s, true).await;
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).expect("unlock for cleanup");

    assert!(premise, "premise: the folder cannot be read (running as root would hide this)");
    assert_eq!(result, Err(BackupError::DataFolderUnreadable));
    assert_eq!(DeviceState::load(&state).expect("load the state after the failure"), before);
}

#[tokio::test]
async fn an_adopt_that_succeeds_saves_the_state_for_the_new_tip() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let first = run(&s, false).await;
    assert!(first.is_ok(), "premise: {first:?}");
    let first_tip = tips_of(&s.store).await[0];
    let state = state_path_in(&s.data);
    put(&s.data, "asset_attachments/1/b.pdf", b"B");
    let by_other = run_as_other(&s, true).await;
    assert!(by_other.is_ok(), "{by_other:?}");
    let other_tip = tips_of(&s.store).await[0];
    assert_ne!(other_tip, first_tip, "premise: another installation wrote a newer backup");

    let adopted = run(&s, true).await;

    assert!(adopted.is_ok(), "{adopted:?}");
    let saved = DeviceState::load(&state).expect("load the state").expect("the state was saved");
    assert_eq!(saved, DeviceState { key_epoch: 0, last_accepted: Hash32(tips_of(&s.store).await[0].hash) });
    assert_ne!(saved.last_accepted, Hash32(first_tip.hash), "the state is not the old one");
}

#[test]
fn the_state_mismatch_error_does_not_mention_adopt() {
    let text = BackupError::StoreStateMismatch.to_string();

    assert_eq!(text, "the backup store does not match the state of this installation");
}

// ---------------------------------------------------------------------------------------------
// Reforços depois da auditoria de código
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn a_swap_to_a_newer_version_descending_from_the_accepted_one_advances_the_state() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let one = run(&s, false).await;
    assert!(one.is_ok(), "premise: {one:?}");
    let first = tips_of(&s.store).await[0];
    put(&s.data, "asset_attachments/1/b.pdf", b"B");
    let by_other = run_as_other(&s, true).await;
    assert!(by_other.is_ok(), "premise: {by_other:?}");
    let second = tips_of(&s.store).await[0];
    assert_ne!(first, second, "premise: a newer tip descends from the accepted one");
    let state = state_path_in(&s.data);
    assert_eq!(
        DeviceState::load(&state).expect("load state"),
        Some(DeviceState { key_epoch: 0, last_accepted: Hash32(first.hash) }),
        "premise: this installation still accepted the first version"
    );

    let prepared = prepare_swap(&s.store, &key(), None, &s.data, &db_path(&s)).await;
    assert!(prepared.is_ok(), "{prepared:?}");
    release_db(&s).await;
    let applied = apply_pending_swap(&s.data, &db_path(&s));

    assert!(applied.is_ok(), "{applied:?}");
    assert_eq!(
        DeviceState::load(&state).expect("load state"),
        Some(DeviceState { key_epoch: 0, last_accepted: Hash32(second.hash) }),
        "B3 advances last_accepted to the restored descendant after the swap"
    );
    assert!(s.data.join("asset_attachments/1/b.pdf").exists());
}

#[tokio::test]
async fn a_swap_is_refused_for_a_different_database_path() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let made = run(&s, false).await;
    assert!(made.is_ok(), "premise: {made:?}");
    let prepared = prepare_swap(&s.store, &key(), None, &s.data, &db_path(&s)).await;
    assert!(prepared.is_ok(), "{prepared:?}");
    let other_db = s.root.join("elsewhere.db");
    fs::write(&other_db, b"another database path").expect("write the other db");

    let applied = apply_pending_swap(&s.data, &other_db);

    assert_eq!(applied, Err(BackupError::SwapApplyFailed));
    assert!(marker_path(&s).is_file(), "the marker stays pending");
    assert_eq!(fs::read(&other_db).expect("other db untouched"), b"another database path");
    let inside = swap_dir(&s).join(SWAP_RESTORED).join("inside.db");
    assert_eq!(apply_pending_swap(&s.data, &inside), Err(BackupError::SwapApplyFailed));
}

#[tokio::test]
async fn a_pending_swap_without_the_restored_attachments_is_refused_before_touching_the_live_files() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let made = run(&s, false).await;
    assert!(made.is_ok(), "premise: {made:?}");
    let prepared = prepare_swap(&s.store, &key(), None, &s.data, &db_path(&s)).await;
    assert!(prepared.is_ok(), "{prepared:?}");
    crate::test_support::workspace(&s.db, "AfterBackup").await;
    put(&s.data, "asset_attachments/1/live.pdf", b"L");
    fs::remove_dir_all(swap_dir(&s).join(SWAP_RESTORED).join("asset_attachments"))
        .expect("delete the staged attachments");

    let result = apply_pending_swap(&s.data, &db_path(&s));

    assert_eq!(result, Err(BackupError::SwapApplyFailed));
    assert!(s.data.join("asset_attachments/1/live.pdf").exists(), "the live attachments are untouched");
    assert!(
        workspace_names(&s.db).await.iter().any(|name| name == "AfterBackup"),
        "the live database is untouched"
    );
    assert!(marker_path(&s).is_file(), "the marker stays pending");
}

#[tokio::test]
async fn a_pending_swap_with_a_tampered_restored_attachment_is_refused_before_touching_the_live_files() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let made = run(&s, false).await;
    assert!(made.is_ok(), "premise: {made:?}");
    let prepared = prepare_swap(&s.store, &key(), None, &s.data, &db_path(&s)).await;
    assert!(prepared.is_ok(), "{prepared:?}");
    crate::test_support::workspace(&s.db, "AfterBackup").await;
    put(&s.data, "asset_attachments/1/live.pdf", b"L");
    fs::write(swap_dir(&s).join(SWAP_RESTORED).join("asset_attachments/1/a.pdf"), b"changed")
        .expect("tamper with a staged attachment");

    let result = apply_pending_swap(&s.data, &db_path(&s));

    assert_eq!(result, Err(BackupError::SwapApplyFailed));
    assert!(s.data.join("asset_attachments/1/live.pdf").exists(), "the live attachments are untouched");
    assert!(
        workspace_names(&s.db).await.iter().any(|name| name == "AfterBackup"),
        "the live database is untouched"
    );
    assert!(marker_path(&s).is_file(), "the marker stays pending");
}

#[cfg(unix)]
#[tokio::test]
async fn a_link_inside_the_restored_attachments_blocks_the_restart_check_and_the_apply() {
    use std::os::unix::fs::symlink;
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let made = run(&s, false).await;
    assert!(made.is_ok(), "premise: {made:?}");
    put(&s.data, "asset_attachments/1/live.pdf", b"L");
    let prepared = prepare_swap(&s.store, &key(), None, &s.data, &db_path(&s)).await;
    assert!(prepared.is_ok(), "{prepared:?}");
    let target = s.root.join("link-target.txt");
    fs::write(&target, b"untouched").expect("write the link target");
    let link = swap_dir(&s).join(SWAP_RESTORED).join("asset_attachments/1/link");
    symlink(&target, &link).expect("plant a link in the restored attachments");

    assert_eq!(verify_pending_swap(&s.data, &db_path(&s)), Err(BackupError::SwapApplyFailed));
    assert_eq!(apply_pending_swap(&s.data, &db_path(&s)), Err(BackupError::SwapApplyFailed));
    assert_eq!(fs::read(&target).expect("read link target"), b"untouched");
    assert!(s.data.join("asset_attachments/1/a.pdf").exists(), "the live attachment is untouched");
    assert!(s.data.join("asset_attachments/1/live.pdf").exists(), "the live attachments are untouched");
    assert!(marker_path(&s).is_file(), "the marker stays pending");
    assert!(!swap_dir(&s).join(SWAP_OLD).exists(), "the refusal happens before creating old/");
}

#[cfg(unix)]
#[tokio::test]
async fn a_link_replacing_a_restored_attachment_with_the_same_content_is_refused() {
    use std::os::unix::fs::symlink;
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let made = run(&s, false).await;
    assert!(made.is_ok(), "premise: {made:?}");
    put(&s.data, "asset_attachments/1/live.pdf", b"L");
    let prepared = prepare_swap(&s.store, &key(), None, &s.data, &db_path(&s)).await;
    assert!(prepared.is_ok(), "{prepared:?}");
    let target = s.root.join("same-content.pdf");
    fs::write(&target, b"A").expect("write the link target with the same bytes");
    let restored = swap_dir(&s).join(SWAP_RESTORED).join("asset_attachments/1/a.pdf");
    fs::remove_file(&restored).expect("remove the restored attachment file");
    symlink(&target, &restored).expect("replace the restored attachment with a link");

    assert_eq!(verify_pending_swap(&s.data, &db_path(&s)), Err(BackupError::SwapApplyFailed));
    assert_eq!(apply_pending_swap(&s.data, &db_path(&s)), Err(BackupError::SwapApplyFailed));
    assert!(s.data.join("asset_attachments/1/a.pdf").exists(), "the live attachment is untouched");
    assert!(s.data.join("asset_attachments/1/live.pdf").exists(), "the live attachments are untouched");
    assert!(marker_path(&s).is_file(), "the marker stays pending");
    assert!(!swap_dir(&s).join(SWAP_OLD).exists(), "the refusal happens before creating old/");
    assert_eq!(fs::read(&target).expect("read link target"), b"A");
}

#[cfg(unix)]
#[tokio::test]
async fn a_special_file_inside_the_restored_attachments_blocks_the_restart_check_and_the_apply() {
    use rand::{rngs::OsRng, RngCore};
    use std::os::unix::fs::FileTypeExt;
    use std::os::unix::net::UnixListener;
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let made = run(&s, false).await;
    assert!(made.is_ok(), "premise: {made:?}");
    put(&s.data, "asset_attachments/1/live.pdf", b"L");
    let prepared = prepare_swap(&s.store, &key(), None, &s.data, &db_path(&s)).await;
    assert!(prepared.is_ok(), "{prepared:?}");
    // `bind` recusa caminho acima de ~104 bytes (macOS; `SUN_LEN`) e o da pasta de anexos restaurados
    // passa disso: o socket nasce num nome curto e é movido para dentro (o arquivo de socket sobrevive
    // ao `rename`). O `bind` e o destino ficam no mesmo volume (os dois sob `temp_dir()`).
    let short = std::env::temp_dir().join(format!("anchor-sock-{:08x}", OsRng.next_u32()));
    let _listener = UnixListener::bind(&short).expect("plant a unix socket at a short path");
    let socket = swap_dir(&s).join(SWAP_RESTORED).join("asset_attachments/1/socket");
    fs::rename(&short, &socket).expect("move the socket into the restored attachments");
    assert!(
        fs::symlink_metadata(&socket).expect("socket metadata").file_type().is_socket(),
        "premise: a socket sits in the restored attachments"
    );

    assert_eq!(verify_pending_swap(&s.data, &db_path(&s)), Err(BackupError::SwapApplyFailed));
    assert_eq!(apply_pending_swap(&s.data, &db_path(&s)), Err(BackupError::SwapApplyFailed));
    assert!(s.data.join("asset_attachments/1/a.pdf").exists(), "the live attachment is untouched");
    assert!(s.data.join("asset_attachments/1/live.pdf").exists(), "the live attachments are untouched");
    assert!(marker_path(&s).is_file(), "the marker stays pending");
    assert!(!swap_dir(&s).join(SWAP_OLD).exists(), "the refusal happens before creating old/");
}

#[tokio::test]
async fn a_sidecar_directory_blocks_the_restart_check_and_the_apply_before_creating_old() {
    let mut errors = Vec::new();
    for suffix in ["-journal", "-wal", "-shm"] {
        let s = setup("data").await;
        put(&s.data, "asset_attachments/1/a.pdf", b"A");
        let made = run(&s, false).await;
        assert!(made.is_ok(), "premise: {made:?}");
        let prepared = prepare_swap(&s.store, &key(), None, &s.data, &db_path(&s)).await;
        assert!(prepared.is_ok(), "{prepared:?}");
        let planted = sidecar(&db_path(&s), suffix);
        fs::create_dir(&planted).expect("plant a directory at the sidecar path");

        let verify = verify_pending_swap(&s.data, &db_path(&s));
        if verify != Err(BackupError::SwapApplyFailed) {
            errors.push(format!("{suffix}: verify gave {verify:?}"));
        }
        let applied = apply_pending_swap(&s.data, &db_path(&s));
        if applied != Err(BackupError::SwapApplyFailed) {
            errors.push(format!("{suffix}: apply gave {applied:?}"));
        }
        if !planted.is_dir() {
            errors.push(format!("{suffix}: the directory at the sidecar path is not untouched"));
        }
        if !marker_path(&s).is_file() {
            errors.push(format!("{suffix}: the marker is not pending"));
        }
        if swap_dir(&s).join(SWAP_OLD).exists() {
            errors.push(format!("{suffix}: old/ was created"));
        }
        if !s.data.join("asset_attachments/1/a.pdf").exists() {
            errors.push(format!("{suffix}: the live attachment is not untouched"));
        }
    }
    assert!(errors.is_empty(), "{errors:#?}");
}

#[cfg(unix)]
#[tokio::test]
async fn a_failed_state_save_keeps_the_old_database_and_the_retry_finishes() {
    use std::os::unix::fs::PermissionsExt;
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let made = run(&s, false).await;
    assert!(made.is_ok(), "premise: {made:?}");
    let tip = tips_of(&s.store).await[0];
    let prepared = prepare_swap(&s.store, &key(), None, &s.data, &db_path(&s)).await;
    assert!(prepared.is_ok(), "{prepared:?}");
    crate::test_support::workspace(&s.db, "AfterBackup").await;
    let state = state_path_in(&s.data);
    fs::remove_file(&state).expect("simulate a new installation without state");
    let state_dir = s.data.join(STATE_DIR);
    assert!(state_dir.is_dir(), "premise: the state folder exists");
    fs::set_permissions(&state_dir, fs::Permissions::from_mode(0o500)).expect("lock the state folder");
    let can_write = fs::File::create(state_dir.join("probe")).is_ok();
    if can_write {
        let _ = fs::remove_file(state_dir.join("probe"));
    }
    assert!(!can_write, "premise: the state folder is read-only (running as root would hide this)");

    let failed = apply_pending_swap(&s.data, &db_path(&s));
    fs::set_permissions(&state_dir, fs::Permissions::from_mode(0o700)).expect("unlock for cleanup");

    assert_eq!(failed, Err(BackupError::SwapApplyFailed));
    assert!(marker_path(&s).is_file(), "the marker is still pending");
    let old_db = swap_dir(&s).join(SWAP_OLD).join("anchor.db");
    assert!(old_db.is_file(), "the old database is preserved in old/");
    let old = Database::connect(format!("sqlite://{}?mode=ro", old_db.display()))
        .await
        .expect("open the old database");
    let old_names = workspace_names(&old).await;
    old.close().await.expect("close the old database");
    assert!(old_names.iter().any(|name| name == "AfterBackup"), "{old_names:?}");
    let live = connect_file_db(&db_path(&s)).await;
    let live_names = workspace_names(&live).await;
    live.close().await.expect("close the live database");
    assert!(!live_names.iter().any(|name| name == "AfterBackup"), "the live database is the restored one");

    let retried = apply_pending_swap(&s.data, &db_path(&s));

    assert!(retried.is_ok(), "{retried:?}");
    assert_eq!(
        DeviceState::load(&state).expect("load state"),
        Some(DeviceState { key_epoch: 0, last_accepted: Hash32(tip.hash) })
    );
    assert!(!swap_dir(&s).exists(), "the staging folder is gone after the retry");
}

#[cfg(unix)]
#[tokio::test]
async fn a_failed_state_save_in_a_prepared_swap_keeps_the_old_attachments_in_old() {
    use std::os::unix::fs::PermissionsExt;
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    put(&s.data, "thesis_attachments/2/t.pdf", b"T");
    let made = run(&s, false).await;
    assert!(made.is_ok(), "premise: {made:?}");
    let tip = tips_of(&s.store).await[0];
    put(&s.data, "asset_attachments/1/a.pdf", b"CHANGED");
    put(&s.data, "asset_attachments/1/later.pdf", b"L");
    put(&s.data, "thesis_attachments/2/t.pdf", b"CHANGED");
    put(&s.data, "thesis_attachments/2/later.pdf", b"L");
    let prepared = prepare_swap(&s.store, &key(), None, &s.data, &db_path(&s)).await;
    assert!(prepared.is_ok(), "{prepared:?}");
    assert!(
        swap_dir(&s).join(SWAP_RESTORED).join("asset_attachments/1/a.pdf").is_file(),
        "premise: the restored asset attachment is staged"
    );
    assert!(
        swap_dir(&s).join(SWAP_RESTORED).join("thesis_attachments/2/t.pdf").is_file(),
        "premise: the restored thesis attachment is staged"
    );
    assert!(!swap_dir(&s).join(SWAP_OLD).exists(), "premise: old/ was not created yet");
    let state = state_path_in(&s.data);
    fs::remove_file(&state).expect("simulate a new installation without state");
    assert!(!state.exists(), "premise: no state file");
    let state_dir = s.data.join(STATE_DIR);
    assert!(state_dir.is_dir(), "premise: the state folder exists");
    fs::set_permissions(&state_dir, fs::Permissions::from_mode(0o500)).expect("lock the state folder");
    let can_write = fs::File::create(state_dir.join("probe")).is_ok();
    if can_write {
        let _ = fs::remove_file(state_dir.join("probe"));
    }
    assert!(!can_write, "premise: the state folder is read-only (running as root would hide this)");

    let failed = apply_pending_swap(&s.data, &db_path(&s));
    fs::set_permissions(&state_dir, fs::Permissions::from_mode(0o700)).expect("unlock for cleanup");

    assert_eq!(failed, Err(BackupError::SwapApplyFailed));
    assert!(marker_path(&s).is_file(), "the marker is still pending");
    let old = swap_dir(&s).join(SWAP_OLD);
    assert_eq!(
        fs::read(old.join("asset_attachments/1/a.pdf")).expect("old asset attachment"),
        b"CHANGED"
    );
    assert_eq!(
        fs::read(old.join("asset_attachments/1/later.pdf")).expect("later asset attachment"),
        b"L"
    );
    assert_eq!(
        fs::read(old.join("thesis_attachments/2/t.pdf")).expect("old thesis attachment"),
        b"CHANGED"
    );
    assert_eq!(
        fs::read(old.join("thesis_attachments/2/later.pdf")).expect("later thesis attachment"),
        b"L"
    );
    assert_eq!(fs::read(s.data.join("asset_attachments/1/a.pdf")).expect("restored asset"), b"A");
    assert!(!s.data.join("asset_attachments/1/later.pdf").exists(), "post-backup asset is not live");
    assert_eq!(fs::read(s.data.join("thesis_attachments/2/t.pdf")).expect("restored thesis"), b"T");
    assert!(!s.data.join("thesis_attachments/2/later.pdf").exists(), "post-backup thesis is not live");

    let retried = apply_pending_swap(&s.data, &db_path(&s));

    assert!(retried.is_ok(), "{retried:?}");
    assert_eq!(
        DeviceState::load(&state).expect("load state"),
        Some(DeviceState { key_epoch: 0, last_accepted: Hash32(tip.hash) })
    );
    assert!(!swap_dir(&s).exists(), "the staging folder is gone after the retry");
}

#[tokio::test]
async fn copy_replace_file_replaces_the_destination_and_removes_the_source() {
    let s = setup("data").await;
    let from = s.root.join("from.bin");
    let to = s.root.join("to.bin");
    fs::write(&from, b"new content").expect("write source");
    fs::write(&to, b"old content").expect("write destination");

    let result = copy_replace_file(&from, &to);

    assert_eq!(result, Ok(()));
    assert_eq!(fs::read(&to).expect("read destination"), b"new content");
    assert!(!from.exists(), "the source is gone after the copy");
}

#[tokio::test]
async fn copy_replace_file_returns_an_error_and_keeps_the_destination_when_the_source_is_missing() {
    let s = setup("data").await;
    let from = s.root.join("missing.bin");
    let to = s.root.join("to.bin");
    let tmp = s.root.join(".anchor-swap-copy.tmp");
    fs::write(&to, b"old content").expect("write destination");

    let result = copy_replace_file(&from, &to);

    assert_eq!(result, Err(BackupError::SwapApplyFailed));
    assert_eq!(fs::read(&to).expect("read destination"), b"old content");
    assert!(!tmp.exists(), "no temporary copy is left behind");
}

#[tokio::test]
async fn copy_replace_file_removes_the_temporary_copy_when_the_destination_cannot_be_replaced() {
    let s = setup("data").await;
    let from = s.root.join("from.bin");
    let to = s.root.join("to-dir");
    let tmp = s.root.join(".anchor-swap-copy.tmp");
    fs::write(&from, b"new content").expect("write source");
    fs::create_dir(&to).expect("create destination directory");

    let result = copy_replace_file(&from, &to);

    assert_eq!(result, Err(BackupError::SwapApplyFailed));
    assert!(to.is_dir(), "the destination directory is untouched");
    assert_eq!(fs::read(&from).expect("read source"), b"new content");
    assert!(!tmp.exists(), "the temporary copy is removed on failure");
}

#[cfg(unix)]
#[tokio::test]
async fn copy_replace_file_returns_an_error_when_the_source_cannot_be_removed() {
    use std::os::unix::fs::PermissionsExt;
    let s = setup("data").await;
    let locked = s.root.join("locked");
    fs::create_dir(&locked).expect("create source directory");
    let from = locked.join("from.bin");
    let to = s.root.join("to.bin");
    let tmp = s.root.join(".anchor-swap-copy.tmp");
    fs::write(&from, b"new content").expect("write source");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o500)).expect("lock the source folder");
    let can_write = fs::File::create(locked.join("probe")).is_ok();
    if can_write {
        let _ = fs::remove_file(locked.join("probe"));
    }
    assert!(!can_write, "premise: the source folder is read-only (running as root would hide this)");

    let result = copy_replace_file(&from, &to);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).expect("unlock for cleanup");

    // a troca do destino já aconteceu antes de a remoção da origem falhar; a origem fica para a
    // retomada idempotente
    assert_eq!(result, Err(BackupError::SwapApplyFailed));
    assert_eq!(fs::read(&to).expect("read destination"), b"new content");
    assert_eq!(fs::read(&from).expect("read source"), b"new content");
    assert!(!tmp.exists(), "no temporary copy is left behind");
}

#[tokio::test]
async fn a_remote_marker_applies_the_state_to_the_marker_destination_not_the_local_one() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let id = remote_destination_id("https://hub.example.com", "account-a").expect("valid remote destination");
    let dest = Destination::Remote { id: id.clone() };
    let db = db_path(&s);
    let made = backup_in(&s.db, &s.data, &db, &dest, open_disk(&s.store), &key(), 1_000, false).await;
    assert!(made.is_ok(), "premise: {made:?}");
    let tip = tips_of(&s.store).await[0];
    let prepared = prepare_swap_in(&dest, &s.data, &db, open_disk(&s.store), &key(), None).await;
    assert!(prepared.is_ok(), "premise: {prepared:?}");
    let json = read_marker_json(&s);
    assert_eq!(json["destination"]["remote"], serde_json::Value::String(id.as_str().to_string()));
    assert!(json.get("destination").is_some_and(|value| !value.to_string().contains('/')));
    let state = state_path_for(&s.data, &dest.id());
    fs::remove_file(&state).expect("remove the remote state before the apply to prove where it is written");

    release_db(&s).await;
    let applied = apply_pending_swap(&s.data, &db);

    assert_eq!(applied, Ok(Some(SwapApplied { restored_id: Hash32(tip.hash) })), "{applied:?}");
    assert_eq!(
        DeviceState::load(&state).expect("load the remote state"),
        Some(DeviceState { key_epoch: 0, last_accepted: Hash32(tip.hash) }),
        "the marker destination recreated the remote state file"
    );
    assert!(!state_path_in(&s.data).exists(), "the local state.json is not written by a remote marker");
}

#[tokio::test]
async fn a_remote_marker_reads_the_state_from_its_destination_and_keeps_an_advanced_state() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let id = remote_destination_id("https://hub.example.com", "account-a").expect("valid remote destination");
    let dest = Destination::Remote { id };
    let db = db_path(&s);
    let made = backup_in(&s.db, &s.data, &db, &dest, open_disk(&s.store), &key(), 1_000, false).await;
    assert!(made.is_ok(), "premise: {made:?}");
    let prepared = prepare_swap_in(&dest, &s.data, &db, open_disk(&s.store), &key(), None).await;
    assert!(prepared.is_ok(), "premise: {prepared:?}");
    let state = state_path_for(&s.data, &dest.id());
    // Outra operação avançou o estado remoto depois do preparo. O apply tem de LER o estado
    // remoto (vê que ele mudou e não sobrescreve); se lesse o local (`None`), gravaria a versão
    // restaurada por cima do estado avançado.
    let advanced = DeviceState { key_epoch: 0, last_accepted: Hash32([9u8; 32]) };
    advanced.save(&state).expect("advance the remote state");

    release_db(&s).await;
    let applied = apply_pending_swap(&s.data, &db);

    assert!(matches!(applied, Ok(Some(_))), "{applied:?}");
    assert_eq!(
        DeviceState::load(&state).expect("load the remote state"),
        Some(advanced),
        "the apply read the advanced remote state and kept it"
    );
    assert!(!state_path_in(&s.data).exists(), "the local state.json is untouched by a remote marker");
}

#[tokio::test]
async fn a_v1_marker_without_destination_is_applied_as_local() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let made = run(&s, false).await;
    assert!(made.is_ok(), "premise: {made:?}");
    let tip = tips_of(&s.store).await[0];
    let prepared = prepare_swap(&s.store, &key(), None, &s.data, &db_path(&s)).await;
    assert!(prepared.is_ok(), "premise: {prepared:?}");
    let state = state_path_in(&s.data);
    fs::remove_file(&state).expect("simulate a local state that still has to be written by the apply");
    let mut value = read_marker_json(&s);
    assert_eq!(value["version"], serde_json::Value::from(2));
    assert_eq!(value["destination"], serde_json::Value::from("local"));
    let object = value.as_object_mut().expect("marker object");
    object.remove("destination");
    object.insert("version".to_string(), serde_json::Value::from(1));
    fs::write(marker_path(&s), serde_json::to_vec(&value).expect("serialize v1 marker")).expect("write v1 marker");

    release_db(&s).await;
    let applied = apply_pending_swap(&s.data, &db_path(&s));

    assert_eq!(applied, Ok(Some(SwapApplied { restored_id: Hash32(tip.hash) })), "{applied:?}");
    assert_eq!(
        DeviceState::load(&state).expect("load state"),
        Some(DeviceState { key_epoch: 0, last_accepted: Hash32(tip.hash) }),
        "a v1 marker is local and writes the local state"
    );
    assert!(!marker_path(&s).exists(), "the v1 marker was consumed");
}

#[tokio::test]
async fn a_v2_marker_without_destination_or_with_a_bad_destination_is_refused() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let made = run(&s, false).await;
    assert!(made.is_ok(), "premise: {made:?}");
    let prepared = prepare_swap(&s.store, &key(), None, &s.data, &db_path(&s)).await;
    assert!(prepared.is_ok(), "premise: {prepared:?}");
    let valid = read_marker_json(&s);
    let db = db_path(&s);
    let mut cases: Vec<(&str, serde_json::Value)> = Vec::new();
    let mut missing = valid.clone();
    missing.as_object_mut().expect("object").remove("destination");
    cases.push(("v2 without destination", missing));
    let mut v1_with_destination = valid.clone();
    v1_with_destination["version"] = serde_json::Value::from(1);
    cases.push(("v1 with destination", v1_with_destination));
    let mut traversal = valid.clone();
    traversal["destination"] = serde_json::json!({"remote": "../state"});
    cases.push(("remote id with traversal", traversal));
    let mut uppercase = valid.clone();
    uppercase["destination"] = serde_json::json!({"remote": "A".repeat(64)});
    cases.push(("uppercase remote id", uppercase));
    let mut unknown = valid.clone();
    unknown["destination"] = serde_json::Value::from("elsewhere");
    cases.push(("unknown destination kind", unknown));

    let mut wrong = Vec::new();
    for (name, value) in cases {
        fs::write(marker_path(&s), serde_json::to_vec(&value).expect("serialize marker")).expect("write marker");
        let pending = pending_swap(&s.data);
        let applied = apply_pending_swap(&s.data, &db);
        if pending != Err(BackupError::SwapMarkerUnreadable) {
            wrong.push(format!("{name}: pending_swap gave {pending:?}"));
        }
        if applied != Err(BackupError::SwapMarkerUnreadable) {
            wrong.push(format!("{name}: apply_pending_swap gave {applied:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
    assert!(s.data.join("asset_attachments/1/a.pdf").exists(), "the live files are untouched");
}

#[tokio::test]
async fn the_marker_size_limit_accepts_exactly_4096_bytes_and_refuses_one_more() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let made = run(&s, false).await;
    assert!(made.is_ok(), "premise: {made:?}");
    let prepared = prepare_swap(&s.store, &key(), None, &s.data, &db_path(&s)).await;
    assert!(prepared.is_ok(), "{prepared:?}");
    let original = fs::read(marker_path(&s)).expect("read the marker");
    assert!(original.len() < 4096, "premise: the compact marker is smaller than the limit");
    let mut exact = original;
    exact.resize(4096, b' ');
    assert_eq!(exact.len(), 4096, "premise: the marker was padded to the exact limit");
    serde_json::from_slice::<serde_json::Value>(&exact).expect("premise: the padded marker is valid JSON");
    fs::write(marker_path(&s), &exact).expect("write the exact-limit marker");
    assert_eq!(pending_swap(&s.data), Ok(true), "4096 bytes is the accepted limit");
    assert_eq!(verify_pending_swap(&s.data, &db_path(&s)), Ok(true), "4096 bytes passes the restart check");

    exact.push(b' ');
    fs::write(marker_path(&s), &exact).expect("write the marker one byte over the limit");
    assert_eq!(pending_swap(&s.data), Err(BackupError::SwapMarkerUnreadable));
    assert_eq!(verify_pending_swap(&s.data, &db_path(&s)), Err(BackupError::SwapMarkerUnreadable));
    assert_eq!(apply_pending_swap(&s.data, &db_path(&s)), Err(BackupError::SwapMarkerUnreadable));
    assert!(s.data.join("asset_attachments/1/a.pdf").exists(), "the live files are untouched");
    assert!(marker_path(&s).is_file(), "the oversized marker is left for inspection");
}

#[tokio::test]
async fn a_marker_with_a_wrong_version_is_refused() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let made = run(&s, false).await;
    assert!(made.is_ok(), "premise: {made:?}");
    let prepared = prepare_swap(&s.store, &key(), None, &s.data, &db_path(&s)).await;
    assert!(prepared.is_ok(), "{prepared:?}");
    let text = fs::read_to_string(marker_path(&s)).expect("read the marker");
    let changed = text.replace("\"version\":2", "\"version\":3");
    assert_ne!(text, changed, "premise: the marker has version 2");
    fs::write(marker_path(&s), changed).expect("write the marker with a wrong version");

    let result = apply_pending_swap(&s.data, &db_path(&s));

    assert_eq!(result, Err(BackupError::SwapMarkerUnreadable));
    assert!(s.data.join("asset_attachments/1/a.pdf").exists(), "the live files are untouched");
}

// ---------------------------------------------------------------------------------------------
// Checagem só-leitura antes de reiniciar (`restart_after_restore`)
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn no_pending_swap_passes_the_restart_check_as_none() {
    let s = setup("data").await;

    assert_eq!(verify_pending_swap(&s.data, &db_path(&s)), Ok(false));
}

#[tokio::test]
async fn a_valid_prepared_swap_passes_the_restart_check_without_touching_the_live_files() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    put(&s.data, "thesis_attachments/1/t.pdf", b"T");
    let made = run(&s, false).await;
    assert!(made.is_ok(), "premise: {made:?}");
    let prepared = prepare_swap(&s.store, &key(), None, &s.data, &db_path(&s)).await;
    assert!(prepared.is_ok(), "{prepared:?}");
    crate::test_support::workspace(&s.db, "AfterBackup").await;
    put(&s.data, "asset_attachments/1/live.pdf", b"L");

    let result = verify_pending_swap(&s.data, &db_path(&s));

    assert_eq!(result, Ok(true));
    assert!(marker_path(&s).is_file(), "the check does not consume the marker");
    assert!(!swap_dir(&s).join(SWAP_OLD).exists(), "the check does not create old/");
    assert!(s.data.join("asset_attachments/1/live.pdf").exists(), "the live attachments are untouched");
    assert_eq!(
        fs::read(s.data.join("thesis_attachments/1/t.pdf")).expect("live thesis attachment"),
        b"T",
        "the live thesis attachments are untouched"
    );
    assert!(
        workspace_names(&s.db).await.iter().any(|name| name == "AfterBackup"),
        "the live database is untouched"
    );
}

#[tokio::test]
async fn a_tampered_restored_thesis_attachment_blocks_the_restart_check() {
    let s = setup("data").await;
    put(&s.data, "thesis_attachments/1/t.pdf", b"T");
    let made = run(&s, false).await;
    assert!(made.is_ok(), "premise: {made:?}");
    let prepared = prepare_swap(&s.store, &key(), None, &s.data, &db_path(&s)).await;
    assert!(prepared.is_ok(), "{prepared:?}");
    fs::write(swap_dir(&s).join(SWAP_RESTORED).join("thesis_attachments/1/t.pdf"), b"changed")
        .expect("tamper with a staged thesis attachment");

    let result = verify_pending_swap(&s.data, &db_path(&s));

    assert_eq!(result, Err(BackupError::SwapApplyFailed));
    assert!(marker_path(&s).is_file(), "the marker stays pending");
}

#[tokio::test]
async fn a_pending_swap_without_the_restored_thesis_attachments_blocks_the_restart_check() {
    let s = setup("data").await;
    put(&s.data, "thesis_attachments/1/t.pdf", b"T");
    let made = run(&s, false).await;
    assert!(made.is_ok(), "premise: {made:?}");
    let prepared = prepare_swap(&s.store, &key(), None, &s.data, &db_path(&s)).await;
    assert!(prepared.is_ok(), "{prepared:?}");
    put(&s.data, "thesis_attachments/1/live.pdf", b"L");
    fs::remove_dir_all(swap_dir(&s).join(SWAP_RESTORED).join("thesis_attachments"))
        .expect("delete the staged thesis attachments");

    let result = verify_pending_swap(&s.data, &db_path(&s));

    assert_eq!(result, Err(BackupError::SwapApplyFailed));
    assert!(marker_path(&s).is_file(), "the marker stays pending");
}

#[tokio::test]
async fn a_corrupt_marker_blocks_the_restart_check() {
    let s = setup("data").await;
    fs::create_dir_all(swap_dir(&s)).expect("create swap dir");
    fs::write(marker_path(&s), b"{not a marker").expect("write the corrupt marker");

    let result = verify_pending_swap(&s.data, &db_path(&s));

    assert_eq!(result, Err(BackupError::SwapMarkerUnreadable));
    assert!(marker_path(&s).is_file(), "the corrupt marker is left for inspection");
}

#[tokio::test]
async fn a_tampered_restored_database_blocks_the_restart_check() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let made = run(&s, false).await;
    assert!(made.is_ok(), "premise: {made:?}");
    let prepared = prepare_swap(&s.store, &key(), None, &s.data, &db_path(&s)).await;
    assert!(prepared.is_ok(), "{prepared:?}");
    fs::write(swap_dir(&s).join(SWAP_RESTORED).join(COPY_FILE), b"tampered database")
        .expect("tamper with the staged database");

    let result = verify_pending_swap(&s.data, &db_path(&s));

    assert_eq!(result, Err(BackupError::SwapApplyFailed));
    assert!(marker_path(&s).is_file(), "the marker stays pending");
}

#[tokio::test]
async fn a_pending_swap_without_the_restored_database_blocks_the_restart_check() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let made = run(&s, false).await;
    assert!(made.is_ok(), "premise: {made:?}");
    let prepared = prepare_swap(&s.store, &key(), None, &s.data, &db_path(&s)).await;
    assert!(prepared.is_ok(), "{prepared:?}");
    crate::test_support::workspace(&s.db, "AfterBackup").await;
    fs::remove_file(swap_dir(&s).join(SWAP_RESTORED).join(COPY_FILE)).expect("delete the staged database");

    let result = verify_pending_swap(&s.data, &db_path(&s));

    assert_eq!(result, Err(BackupError::SwapApplyFailed));
    assert!(marker_path(&s).is_file(), "the marker stays pending");
}

#[tokio::test]
async fn a_pending_swap_without_the_restored_attachments_blocks_the_restart_check() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let made = run(&s, false).await;
    assert!(made.is_ok(), "premise: {made:?}");
    let prepared = prepare_swap(&s.store, &key(), None, &s.data, &db_path(&s)).await;
    assert!(prepared.is_ok(), "{prepared:?}");
    put(&s.data, "asset_attachments/1/live.pdf", b"L");
    fs::remove_dir_all(swap_dir(&s).join(SWAP_RESTORED).join("asset_attachments"))
        .expect("delete the staged attachments");

    let result = verify_pending_swap(&s.data, &db_path(&s));

    assert_eq!(result, Err(BackupError::SwapApplyFailed));
    assert!(marker_path(&s).is_file(), "the marker stays pending");
}

#[tokio::test]
async fn a_tampered_restored_attachment_blocks_the_restart_check() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let made = run(&s, false).await;
    assert!(made.is_ok(), "premise: {made:?}");
    let prepared = prepare_swap(&s.store, &key(), None, &s.data, &db_path(&s)).await;
    assert!(prepared.is_ok(), "{prepared:?}");
    fs::write(swap_dir(&s).join(SWAP_RESTORED).join("asset_attachments/1/a.pdf"), b"changed")
        .expect("tamper with a staged attachment");

    let result = verify_pending_swap(&s.data, &db_path(&s));

    assert_eq!(result, Err(BackupError::SwapApplyFailed));
    assert!(marker_path(&s).is_file(), "the marker stays pending");
}

#[tokio::test]
async fn a_corrupt_state_blocks_the_restart_check() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let made = run(&s, false).await;
    assert!(made.is_ok(), "premise: {made:?}");
    let prepared = prepare_swap(&s.store, &key(), None, &s.data, &db_path(&s)).await;
    assert!(prepared.is_ok(), "{prepared:?}");
    fs::write(state_path_in(&s.data), b"not json").expect("corrupt the state");

    let result = verify_pending_swap(&s.data, &db_path(&s));

    assert_eq!(result, Err(BackupError::StateUnreadable));
    assert!(marker_path(&s).is_file(), "the marker stays pending");
}

#[tokio::test]
async fn a_restart_check_for_another_database_path_is_refused() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let made = run(&s, false).await;
    assert!(made.is_ok(), "premise: {made:?}");
    let prepared = prepare_swap(&s.store, &key(), None, &s.data, &db_path(&s)).await;
    assert!(prepared.is_ok(), "{prepared:?}");
    let other_db = s.root.join("elsewhere.db");

    assert_eq!(verify_pending_swap(&s.data, &other_db), Err(BackupError::SwapApplyFailed));
    let inside = swap_dir(&s).join(SWAP_RESTORED).join("inside.db");
    assert_eq!(verify_pending_swap(&s.data, &inside), Err(BackupError::SwapApplyFailed));
    assert!(marker_path(&s).is_file(), "the marker stays pending");
}

#[tokio::test]
async fn a_restart_check_accepts_a_crash_recovery_state_where_the_database_was_already_placed() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let made = run(&s, false).await;
    assert!(made.is_ok(), "premise: {made:?}");
    let prepared = prepare_swap(&s.store, &key(), None, &s.data, &db_path(&s)).await;
    assert!(prepared.is_ok(), "{prepared:?}");
    release_db(&s).await;
    let restored = swap_dir(&s).join(SWAP_RESTORED);
    fs::remove_dir_all(s.data.join("asset_attachments")).expect("remove live attachments");
    fs::rename(restored.join(COPY_FILE), db_path(&s)).expect("place the restored database");
    fs::rename(restored.join("asset_attachments"), s.data.join("asset_attachments"))
        .expect("place the restored attachments");

    let result = verify_pending_swap(&s.data, &db_path(&s));

    assert_eq!(result, Ok(true), "a retomada depois de colocar o banco já tem o hash no lugar");
    assert!(marker_path(&s).is_file(), "the check does not consume the marker");
    assert!(!swap_dir(&s).join(SWAP_OLD).exists(), "the check does not create old/");
}

#[cfg(unix)]
#[tokio::test]
async fn an_old_path_that_is_a_symlink_blocks_the_restart_check() {
    use std::os::unix::fs::symlink;
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let made = run(&s, false).await;
    assert!(made.is_ok(), "premise: {made:?}");
    let prepared = prepare_swap(&s.store, &key(), None, &s.data, &db_path(&s)).await;
    assert!(prepared.is_ok(), "{prepared:?}");
    let target = s.root.join("old-target");
    fs::create_dir_all(&target).expect("create symlink target");
    symlink(&target, swap_dir(&s).join(SWAP_OLD)).expect("plant an old symlink");

    let result = verify_pending_swap(&s.data, &db_path(&s));

    assert_eq!(result, Err(BackupError::SwapApplyFailed));
    assert_eq!(
        fs::read_dir(&target).expect("read symlink target").count(),
        0,
        "the check does not write through old"
    );
    assert_eq!(apply_pending_swap(&s.data, &db_path(&s)), Err(BackupError::SwapApplyFailed));
    assert!(marker_path(&s).is_file(), "the marker stays pending");
}

/// Os 16 primeiros bytes de todo arquivo SQLite (https://www.sqlite.org/fileformat.html, "Magic header
/// string"). Escrito no teste, não lido do código, para o teste não herdar um erro da constante.
const SQLITE_MAGIC: &[u8; 16] = b"SQLite format 3\0";

fn header_file(s: &Setup, name: &str, bytes: &[u8]) -> PathBuf {
    let path = s.root.join(name);
    fs::write(&path, bytes).expect("write the header fixture");
    path
}

#[tokio::test]
async fn a_file_that_starts_with_the_sqlite_magic_looks_like_sqlite() {
    let s = setup("data").await;
    let mut longer = SQLITE_MAGIC.to_vec();
    longer.extend_from_slice(&[0xAB; 50]);

    let exact = looks_like_sqlite(&header_file(&s, "exact.db", SQLITE_MAGIC));
    let with_tail = looks_like_sqlite(&header_file(&s, "tail.db", &longer));

    assert!(exact, "exactly the 16 magic bytes");
    assert!(with_tail, "the magic followed by other bytes");
}

#[tokio::test]
async fn a_real_database_of_the_app_looks_like_sqlite() {
    let s = setup("data").await;
    let path = s.root.join("real.db");
    let db = migrated_file_db(&path).await;
    db.close().await.expect("close the fixture database");

    assert!(looks_like_sqlite(&path), "a database SQLite itself wrote starts with the magic");
}

#[tokio::test]
async fn a_header_that_differs_from_the_magic_in_one_byte_is_refused() {
    let s = setup("data").await;
    let mut wrong = Vec::new();
    for position in 0..SQLITE_MAGIC.len() {
        let mut bytes = SQLITE_MAGIC.to_vec();
        bytes.extend_from_slice(&[0u8; 100]);
        bytes[position] ^= 0x01;
        let path = header_file(&s, &format!("flip-{position}.db"), &bytes);
        if looks_like_sqlite(&path) {
            wrong.push(position);
        }
    }
    // Só a caixa trocada ('S' e 's' diferem em 0x20): uma comparação sem caixa a aceitaria.
    let mut lowercase = SQLITE_MAGIC.to_vec();
    lowercase[0] ^= 0x20;
    if looks_like_sqlite(&header_file(&s, "case.db", &lowercase)) {
        wrong.push(usize::MAX);
    }

    assert!(wrong.is_empty(), "accepted although byte {wrong:?} differs from the magic (usize::MAX is the case flip)");
}

#[tokio::test]
async fn a_file_shorter_than_the_magic_does_not_look_like_sqlite() {
    let s = setup("data").await;
    let mut wrong = Vec::new();
    for length in 0..SQLITE_MAGIC.len() {
        let path = header_file(&s, &format!("short-{length}.db"), &SQLITE_MAGIC[..length]);
        if looks_like_sqlite(&path) {
            wrong.push(length);
        }
    }

    assert!(wrong.is_empty(), "accepted a file of {wrong:?} bytes (0 is empty, 15 is the magic without its NUL)");
}

#[tokio::test]
async fn a_file_that_cannot_be_read_is_left_to_sqlite_to_judge() {
    let s = setup("data").await;
    let mut refused = Vec::new();

    // Um erro de I/O que não prova que o conteúdo é inválido (no Windows, o arquivo preso por um
    // antivírus: o SQLite repete a abertura e o `File::open` do Rust não) não pode virar recusa.
    for (name, path) in [("missing", s.root.join("not-there.db")), ("directory", s.root.clone())] {
        if !looks_like_sqlite(&path) {
            refused.push(name);
        }
    }

    assert!(refused.is_empty(), "refused on an I/O error that says nothing about the content: {refused:?}");
}

// ---------------------------------------------------------------------------------------------
// Limpeza da pasta de preparo com retry (P46): o Linux só prova a lógica do laço; que ela está
// ligada ao caminho certo de `prepare_swap` só o Windows prova (o `remove_dir_all` lá falha com o
// erro 32 enquanto o sqlx não soltou o handle do `connect` falho).
// ---------------------------------------------------------------------------------------------

fn busy() -> std::io::Result<()> {
    Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
}

#[tokio::test]
async fn the_cleanup_retries_until_the_folder_can_be_removed() {
    let mut calls = 0u32;

    let removed = remove_dir_with_retry(Path::new("x"), 5, std::time::Duration::from_millis(1), |_| {
        calls += 1;
        if calls < 3 { busy() } else { Ok(()) }
    })
    .await;

    assert!(removed, "the third attempt works");
    assert_eq!(calls, 3, "it stops at the first success");
}

#[tokio::test]
async fn the_cleanup_gives_up_after_the_attempt_budget_and_waits_between_attempts() {
    let mut calls = 0u32;
    let pause = std::time::Duration::from_millis(150);
    let start = std::time::Instant::now();
    let mut first_call = None;
    let mut last_call = start;

    let removed = remove_dir_with_retry(Path::new("x"), 5, pause, |_| {
        calls += 1;
        last_call = std::time::Instant::now();
        first_call.get_or_insert(last_call);
        busy()
    })
    .await;

    assert!(!removed, "a folder that never frees comes back as false (the caller ignores it)");
    assert_eq!(calls, 5, "exactly the budget");
    assert!(start.elapsed() >= pause * 4, "it sleeps between attempts (4 pauses for 5 attempts)");
    let first_call = first_call.expect("the remover was called");
    assert!(first_call.duration_since(start) < pause, "the first attempt comes before any pause");
    assert!(last_call.elapsed() < pause, "it returns right after the last attempt, without one more pause");
}

#[tokio::test]
async fn a_folder_that_is_already_gone_counts_as_removed_without_retrying() {
    let mut calls = 0u32;

    let removed = remove_dir_with_retry(Path::new("x"), 5, std::time::Duration::from_millis(1), |_| {
        calls += 1;
        Err(std::io::Error::from(std::io::ErrorKind::NotFound))
    })
    .await;

    assert!(removed);
    assert_eq!(calls, 1);
}

#[tokio::test]
async fn the_cleanup_that_works_at_once_calls_the_remover_once() {
    let mut calls = 0u32;

    let removed = remove_dir_with_retry(Path::new("x"), 5, std::time::Duration::from_millis(1), |_| {
        calls += 1;
        Ok(())
    })
    .await;

    assert!(removed);
    assert_eq!(calls, 1);
}

#[tokio::test]
async fn a_prepare_leaves_no_staging_folder_when_the_header_is_right_but_the_database_is_not() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/live.pdf", b"L");
    let fake_store = s.root.join("fake-store");
    let fake_vault = s.root.join("fake-vault");
    let mut magic_and_zeros = SQLITE_MAGIC.to_vec();
    magic_and_zeros.extend_from_slice(&[0u8; 4096]);
    put(&fake_vault, COPY_FILE, &magic_and_zeros);
    assert!(looks_like_sqlite(&fake_vault.join(COPY_FILE)), "premise: the header check lets this file through to sqlx");
    let probe = s.root.join("connect-probe.db");
    fs::write(&probe, &magic_and_zeros).expect("write the probe copy");
    let probe_url = format!("sqlite://{}?mode=rw", probe.display());
    let connected = Database::connect(crate::db::sqlite_connect_options(probe_url)).await;
    assert!(connected.is_err(), "premise: sqlx itself fails to connect to this file (the case the retry is for)");
    DISCARDS.with(|count| count.set(0));
    let store = DiskStore::open(&fake_store).expect("open fake store");
    let engine = Engine::new(store, EpochKeys::derive(&key(), 0), "other-device")
        .expect("build the fake engine")
        .with_scan_filter(Class::Vault, accept_copy);
    let roots = Roots { vault: Some(fake_vault), ..Roots::default() };
    let made = engine.snapshot(&roots, 1_000).await.expect("snapshot the fake vault");
    assert!(matches!(made, Snapshot::Created { .. }), "premise: the fake store has one backup");

    let result = prepare_swap(&fake_store, &key(), None, &s.data, &db_path(&s)).await;

    assert_eq!(result, Err(BackupError::RestoredDatabaseInvalid));
    assert_eq!(DISCARDS.with(|count| count.get()), 1, "the refusal went through the retrying cleanup, not the Drop");
    assert!(!swap_dir(&s).exists(), "the staging folder (a plain copy of the database) is gone after the refusal");
    assert!(s.data.join("asset_attachments/1/live.pdf").exists(), "the live files are untouched");
}
