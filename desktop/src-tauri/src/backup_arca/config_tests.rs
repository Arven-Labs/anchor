//! Testes da configuração local do destino do backup (ADR 0013 §4): leitura fechada, JSON
//! versionado sem segredo, gravação atômica 0600 e fora do filtro do backup.

use std::fs;
use std::path::{Path, PathBuf};

use rand::{rngs::OsRng, RngCore};

use super::config::{self, BackupConfig, CONFIG_FILE};
use super::BackupError;

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("anchor_backup_config_test_{:08x}", OsRng.next_u32()));
        fs::create_dir_all(&root).expect("create temp dir");
        TempDir(root)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn config_path(dir: &TempDir) -> PathBuf {
    dir.path().join(CONFIG_FILE)
}

#[test]
fn load_without_a_config_file_returns_none() {
    let dir = TempDir::new();
    assert_eq!(config::load(dir.path()), Ok(None));
}

#[test]
fn save_then_load_round_trips_the_local_folder_as_versioned_json() {
    let dir = TempDir::new();
    let folder = "/tmp/anchor backups/folder-1";
    let config = BackupConfig::local(folder).expect("build local config");
    config::save(dir.path(), &config).expect("save config");

    let bytes = fs::read(config_path(&dir)).expect("read the saved config");
    let value: serde_json::Value = serde_json::from_slice(&bytes).expect("config is JSON");
    assert_eq!(value["version"], 1);
    assert_eq!(value["destination"]["type"], "local");
    assert_eq!(value["destination"]["store_dir"], folder);
    let top: Vec<&String> = value.as_object().expect("config object").keys().collect();
    assert!(top.iter().all(|key| key.as_str() == "version" || key.as_str() == "destination"), "{top:?}");
    let destination: Vec<&String> =
        value["destination"].as_object().expect("destination object").keys().collect();
    assert!(
        destination.iter().all(|key| key.as_str() == "type" || key.as_str() == "store_dir"),
        "{destination:?}"
    );
    assert_eq!(config::load(dir.path()), Ok(Some(config)));
}

#[test]
fn config_file_is_private_and_never_enters_the_backup() {
    let dir = TempDir::new();
    let config = BackupConfig::local("/tmp/anchor-backup-folder").expect("build local config");
    config::save(dir.path(), &config).expect("save config");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(config_path(&dir)).expect("config metadata").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "the config file must be private");
    }
    assert!(!super::accept_in_backup(CONFIG_FILE), "the config file must stay out of the backup");
    assert!(!super::accept_in_backup("anchor-backup-config.json.tmp"));
}

#[test]
fn invalid_config_files_are_errors_not_an_empty_folder() {
    let cases: [(&str, &[u8]); 10] = [
        ("corrupt", b"{"),
        ("version", br#"{"version":2,"destination":{"type":"local","store_dir":"/tmp/x"}}"#),
        ("top field", br#"{"version":1,"extra":true,"destination":{"type":"local","store_dir":"/tmp/x"}}"#),
        ("dest type", br#"{"version":1,"destination":{"type":"remote","store_dir":"/tmp/x"}}"#),
        ("dest field", br#"{"version":1,"destination":{"type":"local","store_dir":"/tmp/x","url":"https://x"}}"#),
        ("empty", br#"{"version":1,"destination":{"type":"local","store_dir":""}}"#),
        ("relative", br#"{"version":1,"destination":{"type":"local","store_dir":"relative/folder"}}"#),
        ("parent", br#"{"version":1,"destination":{"type":"local","store_dir":"/tmp/a/../b"}}"#),
        ("nul", br#"{"version":1,"destination":{"type":"local","store_dir":"/tmp/a\u0000b"}}"#),
        ("missing field", br#"{"version":1,"destination":{"type":"local"}}"#),
    ];
    let mut wrong = Vec::new();
    for (name, bytes) in cases {
        let dir = TempDir::new();
        fs::write(config_path(&dir), bytes).expect("write invalid config");
        match config::load(dir.path()) {
            Err(BackupError::ConfigUnavailable) => {}
            other => wrong.push(format!("{name}: expected ConfigUnavailable, got {other:?}")),
        }
    }
    let dir = TempDir::new();
    fs::write(config_path(&dir), vec![b' '; 4097]).expect("write oversized config");
    match config::load(dir.path()) {
        Err(BackupError::ConfigUnavailable) => {}
        other => wrong.push(format!("oversized: expected ConfigUnavailable, got {other:?}")),
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn saving_refuses_a_symlink_or_directory_at_the_config_path() {
    let dir = TempDir::new();
    let config = BackupConfig::local("/tmp/anchor-folder").expect("build local config");
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let target = dir.path().join("real.json");
        fs::write(&target, b"{}").expect("write symlink target");
        symlink(&target, config_path(&dir)).expect("make config symlink");
        assert_eq!(config::load(dir.path()), Err(BackupError::ConfigUnavailable));
        assert_eq!(config::save(dir.path(), &config), Err(BackupError::ConfigUnavailable));
        assert_eq!(fs::read(&target).expect("read symlink target"), b"{}");
    }
    let dir2 = TempDir::new();
    fs::create_dir(config_path(&dir2)).expect("make a directory at the config path");
    assert_eq!(config::save(dir2.path(), &config), Err(BackupError::ConfigUnavailable));
    assert_eq!(config::load(dir2.path()), Err(BackupError::ConfigUnavailable));
}

#[test]
fn saving_replaces_an_existing_config_and_cleans_a_leftover_tmp() {
    let dir = TempDir::new();
    let first = BackupConfig::local("/tmp/anchor-first").expect("build first config");
    config::save(dir.path(), &first).expect("save first");
    let second = BackupConfig::local("/tmp/anchor-second").expect("build second config");
    config::save(dir.path(), &second).expect("save second");
    assert_eq!(config::load(dir.path()), Ok(Some(second)));

    let tmp = dir.path().join("anchor-backup-config.json.tmp");
    fs::write(&tmp, b"leftover").expect("write leftover tmp");
    let third = BackupConfig::local("/tmp/anchor-third").expect("build third config");
    config::save(dir.path(), &third).expect("save with a leftover tmp");
    assert!(!tmp.exists(), "the leftover tmp is cleaned");
    assert_eq!(config::load(dir.path()), Ok(Some(third)));
}
