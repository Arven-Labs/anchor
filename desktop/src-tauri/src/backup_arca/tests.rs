//! Testes do `backup_arca` (PR 3a). Cada teste monta um `data_dir` de verdade (banco SQLite em
//! arquivo, com o schema real) e uma loja em pasta, e confere o que o arca guardou lendo a loja
//! pelo próprio `Engine` do arca. Nenhum teste liga em rede.

use std::fs;
use std::path::{Path, PathBuf};

use arca_core::disk::DiskStore;
use arca_core::engine::{Engine, Roots};
use arca_core::manifest::Class;
use arca_core::scan::{Skipped, MAX_FILE_BYTES};
use arca_core::{EpochKeys, VaultKey};
use rand::{rngs::OsRng, RngCore};
use sea_orm::{ConnectionTrait, Database, DatabaseConnection, DbBackend, Statement};

use super::{
    attachment_warnings, backup, check_db_copy_len, state_path_in, BackupError, BackupReport, COPY_DIR, COPY_FILE,
    STATE_DIR,
};

struct Setup {
    root: PathBuf,
    data: PathBuf,
    store: PathBuf,
    db: DatabaseConnection,
}

impl Drop for Setup {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn key() -> VaultKey {
    VaultKey::from_bytes([7u8; 32])
}

/// `data_name` é o nome da pasta de dados (um teste usa um nome com aspa simples).
async fn setup(data_name: &str) -> Setup {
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

fn put(data: &Path, relative: &str, bytes: &[u8]) {
    let path = data.join(relative);
    fs::create_dir_all(path.parent().expect("parent")).expect("create parent");
    fs::write(path, bytes).expect("write file");
}

async fn run(s: &Setup, adopt: bool) -> Result<BackupReport, BackupError> {
    run_with_state(s, &state_path_in(&s.data), adopt).await
}

async fn run_with_state(s: &Setup, state: &Path, adopt: bool) -> Result<BackupReport, BackupError> {
    backup(&s.db, &s.data, &s.store, state, &key(), 1_000, adopt).await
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

#[tokio::test]
async fn a_database_copy_over_the_limit_is_refused_before_the_snapshot() {
    let s = setup("data").await;
    let over = MAX_FILE_BYTES + 1024 * 1024;
    s.db.execute_unprepared(&format!("CREATE TABLE big (x BLOB); INSERT INTO big VALUES (zeroblob({over}))"))
        .await
        .expect("make the database bigger than the limit");
    assert!(fs::metadata(s.data.join("anchor.db")).expect("live database").len() > MAX_FILE_BYTES);

    let result = run(&s, false).await;

    assert_eq!(result, Err(BackupError::DatabaseTooLarge));
    assert_eq!(manifest_count(&s.store), 0, "the store has no new manifest");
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
    let other_state = s.root.join("other-state.json");

    let refused = run_with_state(&s, &other_state, false).await;
    assert_eq!(refused, Err(BackupError::StoreHasOtherBackups));
    assert_eq!(manifest_count(&s.store), 1, "nothing was written");

    let adopted = run_with_state(&s, &other_state, true).await;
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
    let other_state = s.root.join("other-state.json");
    let by_other = run_with_state(&s, &other_state, true).await;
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

    let refused = run_with_state(&s, &s.root.join("other-state.json"), false).await;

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

    let state = state_path_in(&s.data);
    let vault_key = key();

    let (one, two) =
        tokio::join!(run(&s, false), backup(&s.db, &other_spelling, &s.store, &state, &vault_key, 1_000, false));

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
