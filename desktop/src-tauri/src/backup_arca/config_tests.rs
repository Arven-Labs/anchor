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

/// Pasta de loja ABSOLUTA na plataforma, sem precisar existir. `/tmp/x` não é absoluto no Windows
/// (sem letra de drive), e `validate_store_dir` exige `is_absolute()`: uma fixture assim era recusada
/// pelo motivo errado e escondia as regras de `..` e NUL.
fn abs(rest: &str) -> String {
    std::env::temp_dir().join("anchor-config-fixture").join(rest).to_string_lossy().into_owned()
}

/// JSON da config local montado por `serde_json`, que escapa o `\` do caminho do Windows.
fn config_json(store_dir: &str) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({
        "version": 1,
        "destination": { "type": "local", "store_dir": store_dir },
    }))
    .expect("serialize the config fixture")
}

#[test]
fn load_without_a_config_file_returns_none() {
    let dir = TempDir::new();
    assert_eq!(config::load(dir.path()), Ok(None));
}

#[test]
fn save_then_load_round_trips_the_local_folder_as_versioned_json() {
    let dir = TempDir::new();
    let folder = abs("anchor backups/folder-1");
    let config = BackupConfig::local(&folder).expect("build local config");
    config::save(dir.path(), &config).expect("save config");

    let bytes = fs::read(config_path(&dir)).expect("read the saved config");
    let value: serde_json::Value = serde_json::from_slice(&bytes).expect("config is JSON");
    assert_eq!(value["version"], 1);
    assert_eq!(value["destination"]["type"], "local");
    assert_eq!(value["destination"]["store_dir"], folder.as_str());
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
    let config = BackupConfig::local(&abs("anchor-backup-folder")).expect("build local config");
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
    // Cada caso tem UM defeito e uma pasta absoluta válida (`abs`), para a recusa vir da regra que o
    // nome diz: com `/tmp/x` o Windows recusava todos por "não é absoluto" e "parent" e "nul" passavam
    // sem provar a regra deles.
    let good = abs("x");
    let json = |value: serde_json::Value| serde_json::to_vec(&value).expect("serialize case");
    let local = |store_dir: &str| serde_json::json!({ "type": "local", "store_dir": store_dir });
    // Controle positivo com o MESMO construtor dos casos: sem ele, um `load` que recusasse tudo
    // deixaria todos os casos abaixo verdes.
    let control = TempDir::new();
    fs::write(config_path(&control), json(serde_json::json!({ "version": 1, "destination": local(&good) })))
        .expect("write the control config");
    assert!(
        matches!(config::load(control.path()), Ok(Some(BackupConfig::Local { .. }))),
        "premise: the valid fixture is accepted"
    );
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut cases: Vec<(&str, Vec<u8>)> = vec![
        ("corrupt", b"{".to_vec()),
        ("version", json(serde_json::json!({ "version": 2, "destination": local(&good) }))),
        ("top field", json(serde_json::json!({ "version": 1, "extra": true, "destination": local(&good) }))),
        (
            "dest type",
            json(serde_json::json!({ "version": 1, "destination": { "type": "remote", "store_dir": good } })),
        ),
        (
            "dest field",
            json(serde_json::json!({
                "version": 1,
                "destination": { "type": "local", "store_dir": good, "url": "https://x" },
            })),
        ),
        ("empty", json(serde_json::json!({ "version": 1, "destination": local("") }))),
        ("relative", json(serde_json::json!({ "version": 1, "destination": local("relative/folder") }))),
        ("parent", json(serde_json::json!({ "version": 1, "destination": local(&abs("a/../b")) }))),
        ("nul", json(serde_json::json!({ "version": 1, "destination": local(&abs("a\0b")) }))),
        ("missing field", json(serde_json::json!({ "version": 1, "destination": { "type": "local" } }))),
    ];
    // No Windows, caminho com raiz mas sem letra de drive (`\x`) ou com drive sem raiz (`C:x`) não é
    // absoluto: só estes casos separam `is_absolute()` de `has_root()`.
    #[cfg(windows)]
    for rooted in [r"\anchor-backups", "C:anchor-backups"] {
        cases.push(("rooted without a full drive path", json(serde_json::json!({ "version": 1, "destination": local(rooted) }))));
    }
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
    let mut oversized = config_json(&abs("x"));
    assert!(oversized.len() < 4096, "premise: the valid config is smaller than the limit");
    oversized.resize(4097, b' ');
    fs::write(config_path(&dir), &oversized).expect("write oversized valid config");
    match config::load(dir.path()) {
        Err(BackupError::ConfigUnavailable) => {}
        other => wrong.push(format!("oversized: expected ConfigUnavailable, got {other:?}")),
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn load_accepts_the_exact_size_limit_and_refuses_one_valid_byte_more() {
    let dir = TempDir::new();
    let mut exact = config_json(&abs("x"));
    assert!(exact.len() < 4096, "premise: the valid config is smaller than the limit");
    exact.resize(4096, b' ');
    fs::write(config_path(&dir), &exact).expect("write exact-size config");
    let loaded = config::load(dir.path()).expect("exact limit is accepted");
    assert_eq!(loaded, Some(BackupConfig::local(&abs("x")).expect("fixture config")));
    exact.push(b' ');
    assert_eq!(exact.len(), 4097);
    fs::write(config_path(&dir), &exact).expect("write one byte over the limit");
    assert_eq!(config::load(dir.path()), Err(BackupError::ConfigUnavailable));
}

#[test]
fn save_refuses_a_config_that_load_would_reject_for_size() {
    let dir = TempDir::new();
    let small = abs("a");
    config::save(dir.path(), &BackupConfig::local(&small).expect("small config")).expect("save small");
    let small_len = fs::read(config_path(&dir)).expect("read small").len();
    // cada `a` a mais soma 1 byte ao JSON (o `a` não é escapado); o prefixo pode ter `\` (Windows),
    // que o JSON dobra, então o preenchimento sai do tamanho do arquivo salvo, não do da string
    let padding = 4096usize.checked_sub(small_len).expect("small config fits under the limit");
    let exact_path = format!("{small}{}", "a".repeat(padding));
    let exact = BackupConfig::local(&exact_path).expect("exact config");
    config::save(dir.path(), &exact).expect("save at the exact limit");
    assert_eq!(fs::read(config_path(&dir)).expect("read exact").len(), 4096);
    assert_eq!(config::load(dir.path()).expect("load exact"), Some(exact));

    let too_long_path = format!("{exact_path}a");
    let too_long = BackupConfig::local(&too_long_path).expect("too long config");
    assert_eq!(config::save(dir.path(), &too_long), Err(BackupError::ConfigUnavailable));
    assert_eq!(fs::read(config_path(&dir)).expect("read previous").len(), 4096, "previous config stays");
}

#[test]
fn saving_refuses_a_symlink_or_directory_at_the_config_path() {
    let dir = TempDir::new();
    let config = BackupConfig::local(&abs("anchor-folder")).expect("build local config");
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let target = dir.path().join("real.json");
        let valid = config_json(&abs("other"));
        fs::write(&target, &valid).expect("write a valid symlink target");
        symlink(&target, config_path(&dir)).expect("make config symlink");
        assert_eq!(config::load(dir.path()), Err(BackupError::ConfigUnavailable));
        assert_eq!(config::save(dir.path(), &config), Err(BackupError::ConfigUnavailable));
        assert_eq!(fs::read(&target).expect("read symlink target"), valid);
    }
    let dir2 = TempDir::new();
    fs::create_dir(config_path(&dir2)).expect("make a directory at the config path");
    assert_eq!(config::save(dir2.path(), &config), Err(BackupError::ConfigUnavailable));
    assert_eq!(config::load(dir2.path()), Err(BackupError::ConfigUnavailable));
}

#[test]
fn saving_replaces_an_existing_config_and_ignores_stale_tmp_names() {
    let dir = TempDir::new();
    let first = BackupConfig::local(&abs("anchor-first")).expect("build first config");
    config::save(dir.path(), &first).expect("save first");
    let second = BackupConfig::local(&abs("anchor-second")).expect("build second config");
    config::save(dir.path(), &second).expect("save second");
    assert_eq!(config::load(dir.path()), Ok(Some(second)));

    // Sobras de uma queda (tmp antigo e diretório no nome fixo antigo) não bloqueiam o próximo save.
    let stale = dir.path().join("anchor-backup-config.json.0.0.tmp");
    fs::write(&stale, b"leftover").expect("write stale tmp");
    fs::create_dir(dir.path().join("anchor-backup-config.json.tmp")).expect("make old fixed tmp dir");
    let third = BackupConfig::local(&abs("anchor-third")).expect("build third config");
    config::save(dir.path(), &third).expect("save with stale tmp leftovers");
    assert_eq!(config::load(dir.path()), Ok(Some(third)));
    let leftovers: Vec<String> = fs::read_dir(dir.path())
        .expect("read dir")
        .filter_map(|entry| {
            let entry = entry.expect("entry");
            if entry.file_type().expect("file type").is_file() {
                Some(entry.file_name().to_string_lossy().into_owned())
            } else {
                None
            }
        })
        .filter(|name| name.starts_with("anchor-backup-config.json.") && name.ends_with(".tmp"))
        .collect();
    assert_eq!(leftovers, vec!["anchor-backup-config.json.0.0.tmp".to_string()], "no new tmp left behind");
}
