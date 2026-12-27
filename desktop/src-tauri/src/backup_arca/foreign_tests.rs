//! Manifest de época de chave maior plantado na loja (P44, limite (k)). O dono da loja não tem a
//! chave do forjador: o cabeçalho em claro basta para o arca ler a época.

use std::fs;
use std::path::Path;

use arca_core::disk::DiskStore;
use arca_core::engine::{Engine, ForeignEpoch, Roots};
use arca_core::{EpochKeys, VaultKey};
use rand::{rngs::OsRng, RngCore};

use super::destination::Destination;
use super::tests::{key, prepare_swap, run, setup, Setup};
use super::{list_backups, open_disk, state_path_in, BackupError, DEVICE};

/// Grava na loja um manifest de época 1 feito com outra chave.
async fn plant_foreign(store: &Path) {
    let root = std::env::temp_dir().join(format!("anchor_arca_forger_{:08x}", OsRng.next_u32()));
    let (files, forged) = (root.join("files"), root.join("store"));
    fs::create_dir_all(&files).expect("forger folder");
    fs::write(files.join("x"), b"x").expect("forger file");
    let other = VaultKey::from_bytes([9u8; 32]);
    let engine = Engine::new(DiskStore::open(&forged).expect("forger store"), EpochKeys::derive(&other, 1), "forger")
        .expect("forger engine");
    engine
        .snapshot(&Roots { vault: Some(files), ..Roots::default() }, 1)
        .await
        .expect("forged snapshot");
    copy_tree(&forged.join("manifest"), &store.join("manifest"));
    let _ = fs::remove_dir_all(&root);
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("create folder");
    for entry in fs::read_dir(from).expect("read folder") {
        let entry = entry.expect("entry");
        let target = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), &target).expect("copy");
        }
    }
}

fn engine_with_state(s: &Setup) -> Engine<DiskStore> {
    Engine::new(DiskStore::open(&s.store).expect("store"), EpochKeys::derive(&key(), 0), DEVICE)
        .expect("engine")
        .with_state(state_path_in(&s.data))
}

/// Reconhece direto no arca e devolve o que estava pendente.
async fn acknowledge_in_arca(s: &Setup) -> Vec<ForeignEpoch> {
    let engine = engine_with_state(s);
    let found = engine.foreign_epochs().await.expect("foreign epochs");
    engine.acknowledge_foreign(&found).await.expect("acknowledge");
    found
}

async fn list(s: &Setup) -> Result<usize, BackupError> {
    let destination = Destination::Local { store_dir: s.store.clone() };
    list_backups(&destination, open_disk(&s.store), &key()).await.map(|list| list.versions.len())
}

async fn restore_first(s: &Setup, id: arca_core::object::ObjectId) -> Result<(), BackupError> {
    let db_path = s.data.join("anchor.db");
    prepare_swap(&s.store, &key(), Some(id), &s.data, &db_path).await.map(drop)
}

async fn only_version(s: &Setup) -> arca_core::object::ObjectId {
    let destination = Destination::Local { store_dir: s.store.clone() };
    let listed = list_backups(&destination, open_disk(&s.store), &key()).await.expect("list");
    assert_eq!(listed.versions.len(), 1);
    listed.versions[0].id
}

// Medição (etapa 0): o que um manifest forjado faz hoje.
#[tokio::test]
async fn measured_a_foreign_manifest_stops_backup_list_and_restore() {
    let s = setup("data").await;
    run(&s, false).await.expect("first backup");
    let version = only_version(&s).await;
    plant_foreign(&s.store).await;

    assert_eq!(run(&s, false).await.unwrap_err(), BackupError::StoreStateMismatch);
    assert_eq!(run(&s, true).await.unwrap_err(), BackupError::StoreStateMismatch);
    assert_eq!(list(&s).await, Err(BackupError::StoreFromOtherKeyOrVersion));
    assert_eq!(restore_first(&s, version).await, Err(BackupError::StoreFromOtherKeyOrVersion));
}

// Medição: o reconhecimento do arca destrava quem usa o estado, e só esses.
#[tokio::test]
async fn measured_acknowledging_in_arca_frees_only_the_paths_that_use_the_state() {
    let s = setup("data").await;
    run(&s, false).await.expect("first backup");
    plant_foreign(&s.store).await;
    let found = acknowledge_in_arca(&s).await;

    assert_eq!(found.len(), 1);
    assert_eq!(found[0].epoch, 1);
    assert_eq!(engine_with_state(&s).heads().await.expect("heads").tips.len(), 1);
    run(&s, false).await.expect("backup after acknowledging");
    assert_eq!(list(&s).await, Err(BackupError::StoreFromOtherKeyOrVersion));
}

// Medição: instalação sem `state.json`, que precisa do `adopt`.
#[tokio::test]
async fn measured_a_new_installation_cannot_adopt_even_after_acknowledging() {
    let s = setup("data").await;
    run(&s, false).await.expect("first backup");
    fs::remove_file(state_path_in(&s.data)).expect("forget the state");
    plant_foreign(&s.store).await;
    assert_eq!(acknowledge_in_arca(&s).await.len(), 1);

    assert_eq!(run(&s, false).await.unwrap_err(), BackupError::StoreHasOtherBackups);
    assert_eq!(run(&s, true).await.unwrap_err(), BackupError::StoreStateMismatch);
}
