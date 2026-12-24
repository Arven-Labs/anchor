//! Testes da configuração local do destino do backup (ADR 0013 §4): leitura fechada, JSON
//! versionado sem segredo, gravação atômica 0600 e fora do filtro do backup.

use std::fs;
use std::path::{Path, PathBuf};

use rand::{rngs::OsRng, RngCore};

use super::config::{self, device_id_or_create, forget_device_id, BackupConfig, CONFIG_FILE, DEVICE_FILE};
use super::BackupError;

/// UUID v7 minúsculo, a forma do `account_id` do ADR 0011 do arven.
const ACCOUNT: &str = "0190b3c4-5d6e-7f80-9a1b-2c3d4e5f6a7b";

fn remote_json(account_id: &str) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({
        "version": 1,
        "destination": { "type": "remote", "account_id": account_id },
    }))
    .expect("serialize the remote fixture")
}

fn device_json(device_id: &str) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({ "version": 1, "device_id": device_id })).expect("serialize the device fixture")
}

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
            json(serde_json::json!({ "version": 1, "destination": { "type": "s3", "store_dir": good } })),
        ),
        (
            "dest type with a valid account",
            json(serde_json::json!({ "version": 1, "destination": { "type": "s3", "account_id": ACCOUNT } })),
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

#[test]
fn save_then_load_round_trips_the_remote_account_and_nothing_else() {
    let dir = TempDir::new();
    let config = BackupConfig::remote(ACCOUNT).expect("build remote config");
    config::save(dir.path(), &config).expect("save config");

    let bytes = fs::read(config_path(&dir)).expect("read the saved config");
    let value: serde_json::Value = serde_json::from_slice(&bytes).expect("config is JSON");
    assert_eq!(
        value,
        serde_json::json!({ "version": 1, "destination": { "type": "remote", "account_id": ACCOUNT } })
    );
    assert_eq!(config::load(dir.path()), Ok(Some(config)));
}

#[test]
fn a_remote_config_only_takes_a_canonical_account_id() {
    assert_eq!(
        BackupConfig::remote(ACCOUNT),
        Ok(BackupConfig::Remote { account_id: ACCOUNT.to_owned() })
    );
    let upper = ACCOUNT.to_uppercase();
    let version_four = ACCOUNT.replace("-7f80-", "-4f80-");
    let longer = format!("{ACCOUNT}b");
    let mut accepted = Vec::new();
    for raw in ["", upper.as_str(), version_four.as_str(), "../x", &ACCOUNT[..35], longer.as_str()] {
        if BackupConfig::remote(raw) != Err(BackupError::ConfigUnavailable) {
            accepted.push(raw.to_owned());
        }
    }
    assert!(accepted.is_empty(), "{accepted:#?}");
}

#[test]
fn invalid_remote_config_files_are_errors() {
    let control = TempDir::new();
    fs::write(config_path(&control), remote_json(ACCOUNT)).expect("write the control config");
    assert_eq!(
        config::load(control.path()),
        Ok(Some(BackupConfig::Remote { account_id: ACCOUNT.to_owned() })),
        "premise: the valid fixture is accepted"
    );
    let json = |value: serde_json::Value| serde_json::to_vec(&value).expect("serialize case");
    let with = |key: &str, extra: &str| {
        let mut value = serde_json::json!({ "version": 1, "destination": { "type": "remote", "account_id": ACCOUNT } });
        value["destination"][key] = serde_json::Value::from(extra);
        json(value)
    };
    let cases = [
        ("account", remote_json("not-an-account")),
        ("uppercase account", remote_json(&ACCOUNT.to_uppercase())),
        ("url", with("url", "https://other.example")),
        ("store_dir", with("store_dir", &abs("x"))),
        ("missing account", json(serde_json::json!({ "version": 1, "destination": { "type": "remote" } }))),
    ];
    let mut accepted = Vec::new();
    for (name, bytes) in cases {
        let dir = TempDir::new();
        fs::write(config_path(&dir), bytes).expect("write case");
        let loaded = config::load(dir.path());
        if loaded != Err(BackupError::ConfigUnavailable) {
            accepted.push(format!("{name}: {loaded:?}"));
        }
    }
    assert!(accepted.is_empty(), "{accepted:#?}");
}

#[test]
fn saving_an_invalid_remote_account_keeps_the_previous_config() {
    let dir = TempDir::new();
    let valid = BackupConfig::Remote { account_id: ACCOUNT.to_owned() };
    config::save(dir.path(), &valid).expect("save a valid remote config");
    let before = fs::read(config_path(&dir)).expect("read the saved config");

    let invalid = BackupConfig::Remote { account_id: "../x".to_owned() };
    assert_eq!(config::save(dir.path(), &invalid), Err(BackupError::ConfigUnavailable));
    assert_eq!(fs::read(config_path(&dir)).expect("read after the refusal"), before);
}

#[test]
fn switching_between_local_and_remote_keeps_the_last_one() {
    let dir = TempDir::new();
    let local = BackupConfig::local(&abs("anchor-folder")).expect("build local config");
    let remote = BackupConfig::remote(ACCOUNT).expect("build remote config");
    for config in [&local, &remote, &local] {
        config::save(dir.path(), config).expect("save config");
        assert_eq!(config::load(dir.path()), Ok(Some(config.clone())));
    }
}

#[test]
fn the_device_id_is_created_once_and_reused() {
    let dir = TempDir::new();
    let first = device_id_or_create(dir.path()).expect("create the device id");
    let bytes = fs::read(dir.path().join(DEVICE_FILE)).expect("read the device file");
    let value: serde_json::Value = serde_json::from_slice(&bytes).expect("device file is JSON");
    assert_eq!(value, serde_json::json!({ "version": 1, "device_id": first.as_str() }));
    assert_eq!(first.as_str().len(), 32);
    assert_eq!(device_id_or_create(dir.path()), Ok(first.clone()));
    let other = TempDir::new();
    let second = device_id_or_create(other.path()).expect("create in another installation");
    assert_ne!(second, first, "each installation gets its own id");
}

#[test]
fn a_device_id_that_could_not_be_saved_is_an_error() {
    let dir = TempDir::new();
    let missing = dir.path().join("missing");
    assert_eq!(device_id_or_create(&missing), Err(BackupError::DeviceIdUnavailable));
    assert!(!missing.exists(), "the data folder is not created on the side");
}

#[test]
fn clearing_the_config_removes_it_and_is_ok_without_a_config() {
    let dir = TempDir::new();
    assert_eq!(config::clear(dir.path()), Ok(()));
    assert_eq!(config::load(dir.path()), Ok(None));

    let remote = BackupConfig::remote(ACCOUNT).expect("remote config");
    config::save(dir.path(), &remote).expect("save a config");
    assert_eq!(config::load(dir.path()), Ok(Some(remote)));
    assert_eq!(config::clear(dir.path()), Ok(()));
    assert_eq!(config::load(dir.path()), Ok(None));
    assert!(!config_path(&dir).exists(), "the config file should be gone");
}

#[test]
fn clearing_the_config_refuses_a_directory_and_leaves_it() {
    let dir = TempDir::new();
    let path = dir.path().join(CONFIG_FILE);
    fs::create_dir(&path).expect("directory at the config path");
    fs::write(path.join("keep"), b"keep").expect("write inside");
    assert_eq!(config::clear(dir.path()), Err(BackupError::ConfigUnavailable));
    assert!(path.is_dir() && path.join("keep").exists(), "the directory must stay");
}

#[test]
fn saving_a_destination_does_not_change_the_device_id() {
    let dir = TempDir::new();
    let id = device_id_or_create(dir.path()).expect("create the device id");
    for config in [
        BackupConfig::local(&abs("anchor-folder")).expect("build local config"),
        BackupConfig::remote(ACCOUNT).expect("build remote config"),
    ] {
        config::save(dir.path(), &config).expect("save config");
        assert_eq!(device_id_or_create(dir.path()), Ok(id.clone()));
    }
}

#[test]
fn invalid_device_files_are_errors_and_are_left_alone_with_a_remote_account() {
    let id = "0123456789abcdef0123456789abcdef";
    let control = TempDir::new();
    fs::write(control.path().join(DEVICE_FILE), device_json(id)).expect("write the control file");
    assert_eq!(
        device_id_or_create(control.path()).expect("premise: the valid fixture is accepted").as_str(),
        id
    );
    let json = |value: serde_json::Value| serde_json::to_vec(&value).expect("serialize case");
    // o enchimento é espaço depois do JSON válido: só o teto de tamanho pode recusar
    let mut oversized = device_json(id);
    oversized.resize(4097, b' ');
    let cases = [
        ("corrupt", b"{".to_vec()),
        ("version", json(serde_json::json!({ "version": 2, "device_id": id }))),
        ("extra field", json(serde_json::json!({ "version": 1, "device_id": id, "extra": true }))),
        ("short id", device_json(&id[..31])),
        ("uppercase id", device_json(&id.to_uppercase())),
        ("oversized", oversized),
    ];
    let mut wrong = Vec::new();
    for (name, bytes) in cases {
        let dir = TempDir::new();
        config::save(dir.path(), &BackupConfig::remote(ACCOUNT).expect("build remote config"))
            .expect("save the remote config");
        let path = dir.path().join(DEVICE_FILE);
        fs::write(&path, &bytes).expect("write case");
        let result = device_id_or_create(dir.path());
        if result != Err(BackupError::DeviceIdUnavailable) {
            wrong.push(format!("{name}: {result:?}"));
        }
        if fs::read(&path).expect("read the case back") != bytes {
            wrong.push(format!("{name}: the file was overwritten"));
        }
    }
    #[cfg(unix)]
    {
        let dir = TempDir::new();
        config::save(dir.path(), &BackupConfig::remote(ACCOUNT).expect("build remote config"))
            .expect("save the remote config");
        let target = dir.path().join("real.json");
        fs::write(&target, device_json(id)).expect("write a valid symlink target");
        std::os::unix::fs::symlink(&target, dir.path().join(DEVICE_FILE)).expect("make the symlink");
        let result = device_id_or_create(dir.path());
        if result != Err(BackupError::DeviceIdUnavailable) {
            wrong.push(format!("symlink: {result:?}"));
        }
        let meta = fs::symlink_metadata(dir.path().join(DEVICE_FILE)).expect("link metadata");
        if !meta.file_type().is_symlink() || fs::read(&target).expect("read target") != device_json(id) {
            wrong.push("symlink: the link or its target changed".to_string());
        }
    }
    let dir = TempDir::new();
    config::save(dir.path(), &BackupConfig::remote(ACCOUNT).expect("build remote config"))
        .expect("save the remote config");
    fs::create_dir(dir.path().join(DEVICE_FILE)).expect("make a directory at the device path");
    let result = device_id_or_create(dir.path());
    if result != Err(BackupError::DeviceIdUnavailable) {
        wrong.push(format!("directory: {result:?}"));
    }
    if !dir.path().join(DEVICE_FILE).is_dir() {
        wrong.push("directory: it was replaced".to_string());
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn an_invalid_device_file_without_a_remote_account_is_replaced_with_a_new_device_id() {
    let id = "0123456789abcdef0123456789abcdef";
    let json = |value: serde_json::Value| serde_json::to_vec(&value).expect("serialize case");
    let mut oversized = device_json(id);
    oversized.resize(4097, b' ');
    let cases = [
        ("corrupt", b"{".to_vec()),
        ("version", json(serde_json::json!({ "version": 2, "device_id": id }))),
        ("extra field", json(serde_json::json!({ "version": 1, "device_id": id, "extra": true }))),
        ("short id", device_json(&id[..31])),
        ("uppercase id", device_json(&id.to_uppercase())),
        ("oversized", oversized),
    ];
    let mut wrong = Vec::new();
    for (name, bytes) in cases {
        let dir = TempDir::new();
        let path = dir.path().join(DEVICE_FILE);
        fs::write(&path, &bytes).expect("write case");
        match device_id_or_create(dir.path()) {
            Ok(new_id) => {
                let saved: serde_json::Value =
                    serde_json::from_slice(&fs::read(&path).expect("read the new device file"))
                        .expect("the new device file is JSON");
                if saved != serde_json::json!({ "version": 1, "device_id": new_id.as_str() }) {
                    wrong.push(format!("{name}: saved {saved:?}"));
                }
            }
            other => wrong.push(format!("{name}: expected a new id, got {other:?}")),
        }
    }
    #[cfg(unix)]
    {
        let dir = TempDir::new();
        let elsewhere = TempDir::new();
        let target = elsewhere.path().join("target.json");
        fs::write(&target, device_json(id)).expect("write the symlink target");
        let link = dir.path().join(DEVICE_FILE);
        std::os::unix::fs::symlink(&target, &link).expect("make the symlink");
        match device_id_or_create(dir.path()) {
            Ok(new_id) => {
                let meta = fs::symlink_metadata(&link).expect("the link path should exist");
                if !meta.file_type().is_file() {
                    wrong.push("symlink: the link was not replaced by a regular file".to_string());
                }
                let saved: serde_json::Value =
                    serde_json::from_slice(&fs::read(&link).expect("read the new file")).expect("JSON");
                if saved != serde_json::json!({ "version": 1, "device_id": new_id.as_str() }) {
                    wrong.push(format!("symlink: saved {saved:?}"));
                }
            }
            other => wrong.push(format!("symlink: expected a new id, got {other:?}")),
        }
        if fs::read(&target).expect("read the target") != device_json(id) {
            wrong.push("symlink: the target was changed".to_string());
        }
    }
    let dir = TempDir::new();
    let path = dir.path().join(DEVICE_FILE);
    fs::create_dir(&path).expect("make a directory at the device path");
    if device_id_or_create(dir.path()) != Err(BackupError::DeviceIdUnavailable) {
        wrong.push("directory: expected DeviceIdUnavailable".to_string());
    }
    if !path.is_dir() {
        wrong.push("directory: it was replaced".to_string());
    }
    // Config local salva também não é conta remota: o id inválido é substituído.
    let dir = TempDir::new();
    config::save(dir.path(), &BackupConfig::local(&abs("anchor-folder")).expect("build local config"))
        .expect("save the local config");
    fs::write(dir.path().join(DEVICE_FILE), b"{").expect("write invalid device file");
    if device_id_or_create(dir.path()).is_err() {
        wrong.push("local config: the invalid device file should be replaced".to_string());
    }
    // Config ilegível é erro fechado: o arquivo do id não é tocado.
    let dir = TempDir::new();
    fs::write(dir.path().join(CONFIG_FILE), b"{").expect("write corrupt config");
    let path = dir.path().join(DEVICE_FILE);
    fs::write(&path, b"{").expect("write invalid device file");
    if device_id_or_create(dir.path()) != Err(BackupError::DeviceIdUnavailable) {
        wrong.push("corrupt config: expected DeviceIdUnavailable".to_string());
    }
    if fs::read(&path).expect("read the device file") != b"{" {
        wrong.push("corrupt config: the device file was overwritten".to_string());
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn the_device_file_is_private_and_never_enters_the_backup() {
    let dir = TempDir::new();
    device_id_or_create(dir.path()).expect("create the device id");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let meta = fs::metadata(dir.path().join(DEVICE_FILE)).expect("device file metadata");
        assert_eq!(meta.permissions().mode() & 0o777, 0o600, "the device file must be private");
    }
    assert!(!super::accept_in_backup(DEVICE_FILE), "the device file must stay out of the backup");
}

#[test]
fn concurrent_callers_get_the_same_device_id() {
    const THREADS: usize = 8;
    let mut split_rounds = Vec::new();
    for round in 0..200 {
        let dir = TempDir::new();
        let barrier = std::sync::Barrier::new(THREADS);
        let ids: Vec<_> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..THREADS)
                .map(|_| {
                    scope.spawn(|| {
                        barrier.wait();
                        device_id_or_create(dir.path())
                    })
                })
                .collect();
            handles.into_iter().map(|handle| handle.join().expect("thread")).collect()
        });
        if ids[0].is_err() || ids.iter().any(|id| *id != ids[0]) {
            split_rounds.push(round);
        }
    }
    assert!(split_rounds.is_empty(), "rounds with an error or different ids: {split_rounds:?}");
}

#[test]
fn forgetting_the_device_id_makes_the_next_one_different() {
    let dir = TempDir::new();
    let first = device_id_or_create(dir.path()).expect("create the device id");
    assert_eq!(forget_device_id(dir.path()), Ok(()));
    assert!(!dir.path().join(DEVICE_FILE).exists(), "the file should be gone");
    let second = device_id_or_create(dir.path()).expect("create the next device id");
    assert_ne!(second, first);
    assert_eq!(device_id_or_create(dir.path()), Ok(second), "the new id is persisted");
}

#[test]
fn forgetting_without_a_device_file_succeeds_and_creates_nothing() {
    let dir = TempDir::new();
    assert_eq!(forget_device_id(dir.path()), Ok(()));
    assert_eq!(fs::read_dir(dir.path()).expect("list the data dir").count(), 0);
}

#[test]
fn forgetting_removes_an_invalid_device_file() {
    let dir = TempDir::new();
    config::save(dir.path(), &BackupConfig::remote(ACCOUNT).expect("build remote config"))
        .expect("save the remote config");
    fs::write(dir.path().join(DEVICE_FILE), b"garbage").expect("write garbage");
    assert_eq!(
        device_id_or_create(dir.path()),
        Err(BackupError::DeviceIdUnavailable),
        "premise: with a remote account the invalid file blocks the id"
    );
    assert_eq!(forget_device_id(dir.path()), Ok(()));
    assert!(device_id_or_create(dir.path()).is_ok());
}

#[cfg(unix)]
#[test]
fn forgetting_a_symlinked_device_file_removes_the_link_and_keeps_the_target() {
    let dir = TempDir::new();
    let elsewhere = TempDir::new();
    let target = elsewhere.path().join("target.json");
    let content = device_json("0123456789abcdef0123456789abcdef");
    fs::write(&target, &content).expect("write the target");
    let link = dir.path().join(DEVICE_FILE);
    std::os::unix::fs::symlink(&target, &link).expect("create the link");
    assert_eq!(forget_device_id(dir.path()), Ok(()));
    assert!(fs::symlink_metadata(&link).is_err(), "the link should be gone");
    assert_eq!(fs::read(&target).ok(), Some(content), "the target must be untouched");
}

#[test]
fn forgetting_refuses_a_directory_at_the_device_path() {
    let dir = TempDir::new();
    let path = dir.path().join(DEVICE_FILE);
    fs::create_dir(&path).expect("create a directory at the path");
    fs::write(path.join("keep"), b"keep").expect("write inside it");
    assert_eq!(forget_device_id(dir.path()), Err(BackupError::DeviceIdUnavailable));
    assert_eq!(fs::read(path.join("keep")).ok(), Some(b"keep".to_vec()));
    let empty = TempDir::new();
    let path = empty.path().join(DEVICE_FILE);
    fs::create_dir(&path).expect("create an empty directory at the path");
    assert_eq!(forget_device_id(empty.path()), Err(BackupError::DeviceIdUnavailable));
    assert!(path.is_dir(), "the empty directory should stay");
}

#[test]
fn forgetting_the_device_id_keeps_the_config() {
    let dir = TempDir::new();
    let config = BackupConfig::remote(ACCOUNT).expect("build remote config");
    config::save(dir.path(), &config).expect("save config");
    device_id_or_create(dir.path()).expect("create the device id");
    assert_eq!(forget_device_id(dir.path()), Ok(()));
    assert_eq!(config::load(dir.path()), Ok(Some(config)));
}
