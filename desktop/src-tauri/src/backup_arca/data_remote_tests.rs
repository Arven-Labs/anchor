//! Testes do núcleo dos comandos remotos de backup/lista/restore de DADOS (`data_remote.rs`,
//! P44). A loja é o `FakeStore` de `generic_tests.rs` (sem rede, sem `HubStore`); a config usa o
//! mesmo cofre local dos testes da chave (`Dirs` de `key_tests.rs`). Limites: o `HubStore`/gateway
//! reais, TLS e o keyring não são exercidos; os comandos Tauri só têm teste de texto/registro em
//! `commands/backup_data_remote.rs`.

use std::fs;
use std::io;

use arca_core::object::{ObjectId, ObjectKind};
use arca_core::store::StoreError;

use super::data_remote;
use super::destination::{remote_destination_id, state_path_for, DestinationId, RemoteId};
use super::generic_tests::FakeStore;
use super::swap::{SWAP_DIR, SWAP_MARKER, SWAP_RESTORED};
use super::tests::{key, put, setup};
use super::{state_path_in, BackupError, BackupList, COPY_FILE};

fn remote(account: &str) -> RemoteId {
    remote_destination_id("https://hub.example.com", account).expect("valid remote destination")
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

    let listed = data_remote::list(&dest, &s.data, &key(), {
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

    let listed = data_remote::list(&dest, &s.data, &key(), |_| Ok::<_, BackupError>(store.clone())).await;
    assert_eq!(listed, Ok(BackupList { versions: Vec::new(), unreadable: 0 }));

    let missing = ObjectId::of(ObjectKind::Manifest, b"not there");
    let restored =
        data_remote::restore(&dest, &s.data, &db_path, &key(), missing, |_| Ok::<_, BackupError>(store.clone())).await;
    assert_eq!(restored, Err(BackupError::NoBackup));
    assert!(!s.data.join(SWAP_DIR).join(SWAP_MARKER).exists(), "a refused restore leaves no marker");
}

#[tokio::test]
async fn remote_backup_errors_map_at_the_checks_and_snapshot() {
    let mut wrong = Vec::new();
    let dest = remote("account-a");

    // heads falhando antes da cópia: código remoto de acesso, nada gravado.
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let store = FakeStore::new();
    let db_path = s.data.join("anchor.db");
    store.set_list_error(Some(StoreError::Unavailable(io::ErrorKind::PermissionDenied)));
    let refused =
        data_remote::run(&s.db, &s.data, &db_path, &dest, &key(), 1_000, |_| Ok::<_, BackupError>(store.clone())).await;
    if refused != Err(BackupError::StoreAccessDenied) || !store.manifest_ids().is_empty() {
        wrong.push(format!("heads error: {refused:?}, manifests {}", store.manifest_ids().len()));
    }

    // put falhando no snapshot: códigos remotos (cota/serviço), nada gravado.
    for (name, error, expected) in [
        ("put quota", StoreError::QuotaExceeded, BackupError::StoreQuotaExceeded),
        (
            "put timed out",
            StoreError::Unavailable(io::ErrorKind::TimedOut),
            BackupError::StoreServiceUnavailable,
        ),
    ] {
        let s = setup("data").await;
        put(&s.data, "asset_attachments/1/a.pdf", b"A");
        let store = FakeStore::new();
        let db_path = s.data.join("anchor.db");
        store.set_put_error(Some(error));
        let failed = data_remote::run(&s.db, &s.data, &db_path, &dest, &key(), 1_000, |_| Ok::<_, BackupError>(store.clone()))
            .await;
        if failed != Err(expected) || !store.manifest_ids().is_empty() {
            wrong.push(format!("{name}: {failed:?}, manifests {}", store.manifest_ids().len()));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[tokio::test]
async fn a_remote_restore_blob_error_maps_to_the_service_code() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let store = FakeStore::new();
    let dest = remote("account-a");
    let db_path = s.data.join("anchor.db");
    let made = data_remote::run(&s.db, &s.data, &db_path, &dest, &key(), 1_000, |_| Ok::<_, BackupError>(store.clone())).await;
    assert!(made.is_ok(), "premise: {made:?}");
    let listed = data_remote::list(&dest, &s.data, &key(), |_| Ok::<_, BackupError>(store.clone())).await.expect("list");
    let version = listed.versions[0].id;

    store.fail_blob_gets(Some(StoreError::Unavailable(io::ErrorKind::TimedOut)));
    let restored =
        data_remote::restore(&dest, &s.data, &db_path, &key(), version, |_| Ok::<_, BackupError>(store.clone())).await;
    assert_eq!(restored, Err(BackupError::StoreServiceUnavailable));
    assert!(!s.data.join(SWAP_DIR).join(SWAP_MARKER).exists(), "a failed restore leaves no marker");
}

#[tokio::test]
async fn a_remote_restore_uses_the_explicit_version_and_refuses_an_unknown_one() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let store = FakeStore::new();
    let dest = remote("account-a");
    let db_path = s.data.join("anchor.db");
    let first = data_remote::run(&s.db, &s.data, &db_path, &dest, &key(), 1_000, |_| Ok::<_, BackupError>(store.clone())).await;
    assert!(first.is_ok(), "premise: {first:?}");
    put(&s.data, "asset_attachments/1/b.pdf", b"B");
    let second = data_remote::run(&s.db, &s.data, &db_path, &dest, &key(), 2_000, |_| Ok::<_, BackupError>(store.clone())).await;
    assert!(second.is_ok(), "premise: {second:?}");

    let listed = data_remote::list(&dest, &s.data, &key(), |_| Ok::<_, BackupError>(store.clone())).await.expect("list");
    assert_eq!(listed.versions.len(), 2, "premise: two backups in the remote store");
    let tip = listed.versions[0].id;
    let older = listed.versions[1].id;
    assert_ne!(older, tip, "premise: the chosen version is not the tip");

    let missing = ObjectId::of(ObjectKind::Manifest, b"not in this store");
    let refused = data_remote::restore(&dest, &s.data, &db_path, &key(), missing, |_| Ok::<_, BackupError>(store.clone())).await;
    assert_eq!(refused, Err(BackupError::UnknownVersion), "an unknown id is refused, not treated as the tip");
    assert!(!s.data.join(SWAP_DIR).join(SWAP_MARKER).exists(), "a refused restore leaves no marker");

    let restored =
        data_remote::restore(&dest, &s.data, &db_path, &key(), older, |_| Ok::<_, BackupError>(store.clone())).await;
    assert_eq!(restored.expect("restore the chosen older version").id, older);
    let marker_text = fs::read_to_string(s.data.join(SWAP_DIR).join(SWAP_MARKER)).expect("marker written");
    let marker: serde_json::Value = serde_json::from_str(&marker_text).expect("marker json");
    assert_eq!(
        marker["restored_id"],
        serde_json::Value::String(hex::encode(older.hash)),
        "the marker names the chosen version, not the tip"
    );
}

#[tokio::test]
async fn a_remote_backup_does_not_adopt_a_store_from_another_installation() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let store = FakeStore::new();
    let db_path = s.data.join("anchor.db");
    let first =
        data_remote::run(&s.db, &s.data, &db_path, &remote("account-a"), &key(), 1_000, |_| Ok::<_, BackupError>(store.clone()))
            .await;
    assert!(first.is_ok(), "premise: {first:?}");

    let other = remote("account-b");
    let refused = data_remote::run(&s.db, &s.data, &db_path, &other, &key(), 2_000, |_| Ok::<_, BackupError>(store.clone())).await;
    assert_eq!(refused, Err(BackupError::StoreHasOtherBackups));
    assert!(
        !state_path_for(&s.data, &DestinationId::Remote(other)).exists(),
        "the other installation writes no state"
    );
}

#[tokio::test]
async fn a_remote_unchanged_backup_maps_a_heads_error_after_the_snapshot() {
    let s = setup("data").await;
    put(&s.data, "asset_attachments/1/a.pdf", b"A");
    let store = FakeStore::new();
    let dest = remote("account-a");
    let db_path = s.data.join("anchor.db");
    let first = data_remote::run(&s.db, &s.data, &db_path, &dest, &key(), 1_000, |_| Ok::<_, BackupError>(store.clone())).await;
    assert!(first.is_ok(), "premise: {first:?}");
    assert!(!first.expect("first backup").unchanged, "premise: the first backup creates a manifest");

    // No 2º backup sem mudanças: check (1), check (2), snapshot (3), heads do ramo Unchanged (4).
    // O backup sem falha prova a premissa (Unchanged) e a contagem antes de injetar a falha.
    store.reset_list_calls();
    let unchanged = data_remote::run(&s.db, &s.data, &db_path, &dest, &key(), 2_000, |_| Ok::<_, BackupError>(store.clone())).await;
    assert!(unchanged.expect("second backup").unchanged, "premise: the second backup is unchanged");
    assert_eq!(store.manifest_list_calls(), 4, "premise: two checks, the snapshot and the Unchanged heads");

    store.reset_list_calls();
    store.fail_list_on_call(4, StoreError::Unavailable(io::ErrorKind::TimedOut));
    let second = data_remote::run(&s.db, &s.data, &db_path, &dest, &key(), 3_000, |_| Ok::<_, BackupError>(store.clone())).await;
    assert_eq!(second, Err(BackupError::StoreServiceUnavailable));
}

#[tokio::test]
async fn remote_store_errors_keep_their_codes_through_the_wrapper() {
    let s = setup("data").await;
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
        let got = data_remote::list(&dest, &s.data, &key(), |_| Ok::<_, BackupError>(store.clone())).await;
        if got != Err(expected) {
            wrong.push(format!("{name}: got {got:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}
