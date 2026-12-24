//! Testes do núcleo dos comandos remotos de backup/lista/restore de DADOS (`data_remote.rs`,
//! P44). A loja é o `FakeStore` de `generic_tests.rs` (sem rede, sem `HubStore`); a config usa o
//! mesmo cofre local dos testes da chave (`Dirs` de `key_tests.rs`). Limites: o `HubStore`/gateway
//! reais, TLS e o keyring não são exercidos; os comandos Tauri só têm teste de texto/registro em
//! `commands/backup_data_remote.rs`.

use std::fs;
use std::io;

use arca_core::object::{ObjectId, ObjectKind};
use arca_core::store::StoreError;

use super::config::{self, BackupConfig};
use super::data_remote;
use super::destination::{remote_destination_id, state_path_for, DestinationId, RemoteId};
use super::generic_tests::FakeStore;
use super::key_tests::Dirs;
use super::swap::{SWAP_DIR, SWAP_MARKER, SWAP_RESTORED};
use super::tests::{key, put, setup};
use super::{state_path_in, BackupError, BackupList, COPY_FILE};

const ACCOUNT: &str = "0190b7a2-0000-7000-8000-000000000001";
/// `service_destination(ACCOUNT)`, o mesmo vetor de `key_remote_tests.rs` (calculado fora do
/// Rust, com o `GATEWAY_URL` fixo do código).
const ACCOUNT_DESTINATION: &str = "2cf7890543b29c7d3038b926bd7d41b12cbfd5281fcdb98267b8b424eaac7c54";

fn remote(account: &str) -> RemoteId {
    remote_destination_id("https://hub.example.com", account).expect("valid remote destination")
}

#[test]
fn configured_destination_follows_the_saved_remote_config() {
    let dirs = Dirs::new();
    assert_eq!(data_remote::configured_destination(&dirs.data), Err(BackupError::RemoteConfigInvalid));

    let local_path = dirs.root.join("local-backup");
    let local = BackupConfig::local(&local_path.to_string_lossy()).expect("local config");
    config::save(&dirs.data, &local).expect("save local config");
    assert_eq!(
        data_remote::configured_destination(&dirs.data),
        Err(BackupError::RemoteConfigInvalid),
        "a config local não é um destino remoto"
    );

    let remote_config = BackupConfig::remote(ACCOUNT).expect("remote config");
    config::save(&dirs.data, &remote_config).expect("save remote config");
    let got = data_remote::configured_destination(&dirs.data).expect("remote destination");
    assert_eq!(got.as_str(), ACCOUNT_DESTINATION);

    fs::write(dirs.data.join(config::CONFIG_FILE), b"{not json").expect("write corrupt config");
    assert_eq!(data_remote::configured_destination(&dirs.data), Err(BackupError::ConfigUnavailable));
}

#[tokio::test]
async fn a_remote_backup_lists_and_restores_through_the_configured_destination() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let store = FakeStore::new();
    let dest = remote("account-a");
    let db_path = s.data.join("anchor.db");

    let made = data_remote::run(&s.db, &s.data, &db_path, &dest, &key(), 1_000, {
        let store = store.clone();
        let expected = dest.clone();
        move |id: &RemoteId| {
            assert_eq!(id, &expected, "a loja é aberta no destino configurado");
            Ok::<_, BackupError>(store.clone())
        }
    })
    .await;
    assert!(made.is_ok(), "{made:?}");
    assert!(state_path_for(&s.data, &DestinationId::Remote(dest.clone())).is_file(), "remote state written");
    assert!(!state_path_in(&s.data).exists(), "the local state is not touched");

    let listed = data_remote::list(&dest, &key(), {
        let store = store.clone();
        let expected = dest.clone();
        move |id: &RemoteId| {
            assert_eq!(id, &expected, "a listagem abre o destino configurado");
            Ok::<_, BackupError>(store.clone())
        }
    })
    .await
    .expect("remote list");
    assert_eq!(listed.versions.len(), 1, "one backup in the remote store");
    let version = listed.versions[0].id;

    let restored = data_remote::restore(&dest, &s.data, &db_path, &key(), version, {
        let store = store.clone();
        let expected = dest.clone();
        move |id: &RemoteId| {
            assert_eq!(id, &expected, "o restore abre o destino configurado");
            Ok::<_, BackupError>(store.clone())
        }
    })
    .await
    .expect("remote restore prepared");
    assert_eq!(restored.id, version);
    assert!(
        s.data.join(SWAP_DIR).join(SWAP_RESTORED).join(COPY_FILE).is_file(),
        "the restored database was staged"
    );
    let marker_text = fs::read_to_string(s.data.join(SWAP_DIR).join(SWAP_MARKER)).expect("marker written");
    let marker: serde_json::Value = serde_json::from_str(&marker_text).expect("marker json");
    assert_eq!(marker["destination"]["remote"], serde_json::Value::String(dest.as_str().to_owned()));
    assert!(!state_path_in(&s.data).exists(), "the remote restore does not write the local state");
}

#[tokio::test]
async fn an_empty_remote_store_lists_nothing_and_restore_needs_a_backup() {
    let s = setup("data").await;
    let store = FakeStore::new();
    let dest = remote("account-empty");
    let db_path = s.data.join("anchor.db");

    let listed = data_remote::list(&dest, &key(), |_| Ok::<_, BackupError>(store.clone())).await;
    assert_eq!(listed, Ok(BackupList { versions: Vec::new(), unreadable: 0 }));

    let missing = ObjectId::of(ObjectKind::Manifest, b"not there");
    let restored =
        data_remote::restore(&dest, &s.data, &db_path, &key(), missing, |_| Ok::<_, BackupError>(store.clone())).await;
    assert_eq!(restored, Err(BackupError::NoBackup));
    assert!(!s.data.join(SWAP_DIR).join(SWAP_MARKER).exists(), "a refused restore leaves no marker");
}

#[tokio::test]
async fn remote_store_errors_keep_their_codes_through_the_wrapper() {
    let dest = remote("account-a");
    let mut wrong = Vec::new();
    for (name, error, expected) in [
        ("quota", StoreError::QuotaExceeded, BackupError::StoreQuotaExceeded),
        (
            "access denied",
            StoreError::Unavailable(io::ErrorKind::PermissionDenied),
            BackupError::StoreAccessDenied,
        ),
        (
            "timed out",
            StoreError::Unavailable(io::ErrorKind::TimedOut),
            BackupError::StoreServiceUnavailable,
        ),
    ] {
        let store = FakeStore::new();
        store.set_list_error(Some(error));
        let got = data_remote::list(&dest, &key(), |_| Ok::<_, BackupError>(store.clone())).await;
        if got != Err(expected) {
            wrong.push(format!("{name}: got {got:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}
