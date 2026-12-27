//! Manifest de época de chave maior plantado na loja (P44, limite (k)). O dono da loja não tem a
//! chave do forjador: o cabeçalho em claro basta para o arca ler a época.

use std::fs;
use std::path::Path;

use arca_core::disk::DiskStore;
use arca_core::engine::{Engine, ForeignEpoch, Roots};
use arca_core::object::ObjectId;
use arca_core::{EpochKeys, VaultKey};
use rand::{rngs::OsRng, RngCore};

use super::destination::{remote_destination_id, Destination};
use super::tests::{key, prepare_swap, run, setup, Setup};
use super::{
    foreign_backups, ignore_foreign_backups, list_backups, open_disk, state_path_in, BackupError, BusyGuard, DEVICE,
};

/// Grava na loja um manifest da época `epoch` feito com outra chave.
async fn plant_foreign(store: &Path, epoch: u32) {
    let root = std::env::temp_dir().join(format!("anchor_arca_forger_{:08x}", OsRng.next_u32()));
    let (files, forged) = (root.join("files"), root.join("store"));
    fs::create_dir_all(&files).expect("forger folder");
    fs::write(files.join("x"), b"x").expect("forger file");
    let other = VaultKey::from_bytes([9u8; 32]);
    let engine = Engine::new(DiskStore::open(&forged).expect("forger store"), EpochKeys::derive(&other, epoch), "forger")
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

fn local(s: &Setup) -> Destination {
    Destination::Local { store_dir: s.store.clone() }
}

fn remote() -> Destination {
    Destination::Remote {
        id: remote_destination_id("https://hub.example.com", "account").expect("destination"),
    }
}

async fn list_at(s: &Setup, destination: &Destination) -> Result<usize, BackupError> {
    list_backups(destination, open_disk(&s.store), &key(), &s.data).await.map(|list| list.versions.len())
}

async fn list(s: &Setup) -> Result<usize, BackupError> {
    list_at(s, &local(s)).await
}

async fn pending(s: &Setup) -> Vec<ForeignEpoch> {
    foreign_backups(&local(s), open_disk(&s.store), &key(), &s.data).await.expect("foreign backups")
}

async fn ignore_at(s: &Setup, destination: &Destination, chosen: &[ForeignEpoch]) -> Result<usize, BackupError> {
    ignore_foreign_backups(destination, open_disk(&s.store), &key(), &s.data, chosen).await
}

async fn ignore(s: &Setup, chosen: &[ForeignEpoch]) -> Result<usize, BackupError> {
    ignore_at(s, &local(s), chosen).await
}

/// Os arquivos da pasta de estado, com o conteúdo: prova que uma operação não gravou nada.
fn state_files(s: &Setup) -> Vec<(String, Vec<u8>)> {
    let state = state_path_in(&s.data);
    let mut files: Vec<(String, Vec<u8>)> = fs::read_dir(state.parent().expect("state folder"))
        .into_iter()
        .flatten()
        .map(|entry| {
            let entry = entry.expect("entry");
            (entry.file_name().to_string_lossy().into_owned(), fs::read(entry.path()).unwrap_or_default())
        })
        .collect();
    files.sort();
    files
}

async fn restore_first(s: &Setup, id: ObjectId) -> Result<(), BackupError> {
    let db_path = s.data.join("anchor.db");
    prepare_swap(&s.store, &key(), Some(id), &s.data, &db_path).await.map(drop)
}

async fn only_version(s: &Setup) -> ObjectId {
    let listed = list_backups(&local(s), open_disk(&s.store), &key(), &s.data).await.expect("list");
    assert_eq!(listed.versions.len(), 1);
    listed.versions[0].id
}

/// Um backup feito e um forjado plantado depois.
async fn blocked() -> (Setup, ObjectId) {
    let s = setup("data").await;
    run(&s, false).await.expect("first backup");
    let version = only_version(&s).await;
    plant_foreign(&s.store, 1).await;
    assert_eq!(list(&s).await, Err(BackupError::StoreFromOtherKeyOrVersion), "premise");
    (s, version)
}

// Medição (etapa 0): o que um manifest forjado faz hoje.
#[tokio::test]
async fn a_foreign_manifest_stops_backup_list_and_restore() {
    let (s, version) = blocked().await;

    assert_eq!(run(&s, false).await.unwrap_err(), BackupError::StoreStateMismatch);
    assert_eq!(run(&s, true).await.unwrap_err(), BackupError::StoreStateMismatch);
    assert_eq!(restore_first(&s, version).await, Err(BackupError::StoreFromOtherKeyOrVersion));
}

// Medição: o reconhecimento do arca destrava quem usa o estado, e só esses.
#[tokio::test]
async fn measured_acknowledging_in_arca_frees_only_the_paths_that_use_the_state() {
    let (s, _) = blocked().await;
    let found = acknowledge_in_arca(&s).await;

    assert_eq!(found.len(), 1);
    assert_eq!(found[0].epoch, 1);
    assert_eq!(engine_with_state(&s).heads().await.expect("heads").tips.len(), 1);
    run(&s, false).await.expect("backup after acknowledging");
    assert_eq!(list(&s).await, Err(BackupError::StoreFromOtherKeyOrVersion));
}

#[tokio::test]
async fn the_foreign_manifest_is_listed_without_writing_anything() {
    let (s, _) = blocked().await;
    let before = state_files(&s);

    let found = pending(&s).await;

    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].epoch, 1);
    assert_eq!(state_files(&s), before);
}

#[tokio::test]
async fn ignoring_it_brings_back_list_restore_and_backup() {
    let (s, version) = blocked().await;

    assert_eq!(ignore(&s, &pending(&s).await).await, Ok(1));

    assert_eq!(list(&s).await, Ok(1));
    run(&s, false).await.expect("backup");
    restore_first(&s, version).await.expect("restore");
    assert!(pending(&s).await.is_empty());
}

#[tokio::test]
async fn a_second_foreign_manifest_blocks_again_and_is_the_only_one_listed() {
    let (s, _) = blocked().await;
    assert_eq!(ignore(&s, &pending(&s).await).await, Ok(1));
    plant_foreign(&s.store, 2).await;

    assert_eq!(list(&s).await, Err(BackupError::StoreFromOtherKeyOrVersion));
    let found = pending(&s).await;
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].epoch, 2);
}

#[tokio::test]
async fn only_what_the_person_saw_is_ignored() {
    let (s, _) = blocked().await;
    let shown = pending(&s).await;
    plant_foreign(&s.store, 2).await;

    assert_eq!(ignore(&s, &shown).await, Ok(1), "the one that arrived after the list stays");

    assert_eq!(list(&s).await, Err(BackupError::StoreFromOtherKeyOrVersion));
    assert_eq!(pending(&s).await.iter().map(|found| found.epoch).collect::<Vec<_>>(), vec![2]);
}

#[tokio::test]
async fn an_id_that_is_not_in_the_list_writes_nothing() {
    let (s, version) = blocked().await;
    let before = state_files(&s);
    let invented = ForeignEpoch { epoch: 1, id: version };

    assert_eq!(ignore(&s, &[invented]).await, Ok(0));

    assert_eq!(state_files(&s), before);
}

#[tokio::test]
async fn a_store_without_a_foreign_manifest_is_left_alone() {
    let s = setup("data").await;
    run(&s, false).await.expect("first backup");
    let before = state_files(&s);

    assert!(pending(&s).await.is_empty());
    assert_eq!(ignore(&s, &[]).await, Ok(0));

    assert_eq!(state_files(&s), before);
    assert_eq!(list(&s).await, Ok(1));
}

#[tokio::test]
async fn ignoring_waits_for_a_running_backup() {
    let (s, _) = blocked().await;
    let found = pending(&s).await;
    let before = state_files(&s);
    let running = BusyGuard::acquire(&s.data).expect("lock");

    assert_eq!(ignore(&s, &found).await, Err(BackupError::Busy));

    assert_eq!(state_files(&s), before);
    drop(running);
    assert_eq!(ignore(&s, &found).await, Ok(1));
}

#[tokio::test]
async fn ignoring_on_one_destination_does_not_ignore_on_another() {
    let (s, _) = blocked().await;
    let found = pending(&s).await;

    assert_eq!(ignore_at(&s, &remote(), &found).await, Ok(1));

    assert_eq!(list_at(&s, &remote()).await, Ok(1));
    assert_eq!(list(&s).await, Err(BackupError::StoreFromOtherKeyOrVersion));
}

// Nenhum comando passa `adopt` hoje; o caminho existe no núcleo.
#[tokio::test]
async fn a_new_installation_adopts_the_store_after_ignoring() {
    let s = setup("data").await;
    run(&s, false).await.expect("first backup");
    fs::remove_file(state_path_in(&s.data)).expect("forget the state");
    plant_foreign(&s.store, 1).await;
    assert_eq!(ignore(&s, &pending(&s).await).await, Ok(1));
    assert_eq!(run(&s, false).await.unwrap_err(), BackupError::StoreHasOtherBackups);

    run(&s, true).await.expect("adopt");

    run(&s, false).await.expect("backup after adopting");
}

#[tokio::test]
async fn adopting_does_not_ignore_what_the_person_did_not() {
    let (s, _) = blocked().await;
    assert_eq!(ignore(&s, &pending(&s).await).await, Ok(1));
    plant_foreign(&s.store, 2).await;

    assert_eq!(run(&s, true).await.unwrap_err(), BackupError::StoreStateMismatch);
}
