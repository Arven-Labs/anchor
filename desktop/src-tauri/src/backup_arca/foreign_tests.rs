//! Manifest de época de chave maior plantado na loja (P44, limite (k)). O dono da loja não tem a
//! chave do forjador: o cabeçalho em claro basta para o arca ler a época.

use std::fs;
use std::io;
use std::path::Path;
use std::time::Duration;

use arca_core::disk::DiskStore;
use arca_core::engine::{Engine, ForeignEpoch, Roots};
use arca_core::hub::MAX_MANIFEST_OBJECT_BYTES;
use arca_core::object::{ObjectId, ObjectKind};
use arca_core::store::{BlobStore, StoreError};
use arca_core::{EpochKeys, VaultKey};
use rand::{rngs::OsRng, RngCore};

use super::data_remote;
use super::destination::{remote_destination_id, Destination, RemoteId};
use super::generic_tests::FakeStore;
use super::key::{phrase_opens_store, phrase_opens_store_in, KeyError};
use super::key_tests::derived;
use super::tests::{key, prepare_swap, run, setup, Setup};

const LONG: Duration = Duration::from_secs(30);
use super::{
    foreign_backups, ignore_foreign_backups, list_backups, open_disk, state_path_in, BackupError, BusyGuard,
    IgnoreOutcome,
};

/// Grava em `target` um manifest da época `epoch` feito com a chave `vault_key`.
pub(super) async fn plant_manifest<S: BlobStore>(target: &S, vault_key: &VaultKey, epoch: u32) {
    let files = std::env::temp_dir().join(format!("anchor_arca_forger_{:08x}", OsRng.next_u32()));
    fs::create_dir_all(&files).expect("forger folder");
    fs::write(files.join("x"), b"x").expect("forger file");
    let forged = FakeStore::new();
    let engine = Engine::new(forged.clone(), EpochKeys::derive(vault_key, epoch), "forger").expect("forger engine");
    engine
        .snapshot(&Roots { vault: Some(files.clone()), ..Roots::default() }, 1)
        .await
        .expect("forged snapshot");
    for id in forged.manifest_ids() {
        let bytes = forged.get(&id).await.expect("forged get").expect("forged manifest");
        target.put(&id, &bytes).await.expect("plant");
    }
    let _ = fs::remove_dir_all(&files);
}

/// O forjado: outra chave, como a de quem só tem a credencial da loja.
fn forger_key() -> VaultKey {
    VaultKey::from_bytes([9u8; 32])
}

async fn plant_foreign(store: &Path, epoch: u32) {
    plant_manifest(&DiskStore::open(store).expect("store"), &forger_key(), epoch).await;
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

async fn ignore_at(
    s: &Setup,
    destination: &Destination,
    chosen: &[ForeignEpoch],
) -> Result<IgnoreOutcome, BackupError> {
    ignore_foreign_backups(destination, open_disk(&s.store), &key(), &s.data, chosen).await
}

async fn ignore(s: &Setup, chosen: &[ForeignEpoch]) -> Result<IgnoreOutcome, BackupError> {
    ignore_at(s, &local(s), chosen).await
}

fn ignored(ignored: usize, blocking: usize) -> IgnoreOutcome {
    IgnoreOutcome { ignored, blocking }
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

#[tokio::test]
async fn a_foreign_manifest_stops_backup_list_and_restore() {
    let (s, version) = blocked().await;

    assert_eq!(run(&s, false).await.unwrap_err(), BackupError::StoreStateMismatch);
    assert_eq!(run(&s, true).await.unwrap_err(), BackupError::StoreStateMismatch);
    assert_eq!(restore_first(&s, version).await, Err(BackupError::StoreFromOtherKeyOrVersion));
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

    assert_eq!(ignore(&s, &pending(&s).await).await, Ok(ignored(1, 0)));

    assert_eq!(list(&s).await, Ok(1));
    run(&s, false).await.expect("backup");
    restore_first(&s, version).await.expect("restore");
    assert!(pending(&s).await.is_empty());
}

#[tokio::test]
async fn a_second_foreign_manifest_blocks_again_and_is_the_only_one_listed() {
    let (s, _) = blocked().await;
    assert_eq!(ignore(&s, &pending(&s).await).await, Ok(ignored(1, 0)));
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

    assert_eq!(
        ignore(&s, &shown).await,
        Ok(ignored(1, 1)),
        "the one that arrived after the list stays"
    );

    assert_eq!(list(&s).await, Err(BackupError::StoreFromOtherKeyOrVersion));
    assert_eq!(pending(&s).await.iter().map(|found| found.epoch).collect::<Vec<_>>(), vec![2]);
}

// A conta é sobre o que a chamada mandou e o que ainda bloqueia depois, inclusive quem voltou.
#[test]
fn the_ignore_outcome_counts_stopped_and_everything_still_blocking() {
    let id = |byte: u8| ObjectId::of(ObjectKind::Manifest, &[byte]);
    let a = ForeignEpoch { epoch: 2, id: id(1) };
    let b = ForeignEpoch { epoch: 2, id: id(2) };
    let c = ForeignEpoch { epoch: 3, id: id(3) };
    let d = ForeignEpoch { epoch: 3, id: id(4) };

    assert_eq!(
        super::ignore_outcome(&[a, b, d], &[b, c]),
        IgnoreOutcome { ignored: 2, blocking: 2 }
    );
}

#[test]
fn the_ignore_outcome_serializes_with_the_field_names_the_screen_reads() {
    let json = serde_json::to_string(&IgnoreOutcome { ignored: 2, blocking: 1 }).expect("serialize");
    assert_eq!(json, r#"{"ignored":2,"blocking":1}"#);
}

#[tokio::test]
async fn an_id_that_is_not_in_the_list_writes_nothing() {
    let (s, version) = blocked().await;
    let before = state_files(&s);
    let invented = ForeignEpoch { epoch: 1, id: version };

    assert_eq!(ignore(&s, &[invented]).await, Ok(ignored(0, 1)));
    assert_eq!(pending(&s).await.len(), 1);

    assert_eq!(state_files(&s), before);
}

#[tokio::test]
async fn a_store_without_a_foreign_manifest_is_left_alone() {
    let s = setup("data").await;
    run(&s, false).await.expect("first backup");
    let before = state_files(&s);

    assert!(pending(&s).await.is_empty());
    assert_eq!(ignore(&s, &[]).await, Ok(ignored(0, 0)));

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
    assert_eq!(ignore(&s, &found).await, Ok(ignored(1, 0)));
}

#[tokio::test]
async fn ignoring_on_one_destination_does_not_ignore_on_another() {
    let (s, _) = blocked().await;
    let found = pending(&s).await;

    assert_eq!(ignore_at(&s, &remote(), &found).await, Ok(ignored(1, 0)));

    assert_eq!(list_at(&s, &remote()).await, Ok(1));
    assert_eq!(list(&s).await, Err(BackupError::StoreFromOtherKeyOrVersion));
}

// Acima do antigo teto de 256, ignorar a lista inteira destrava lista, backup e restauração.
#[tokio::test]
async fn ignoring_three_hundred_foreign_manifests_unblocks_list_backup_and_restore() {
    let (s, version) = blocked().await;
    for epoch in 2..=300 {
        plant_foreign(&s.store, epoch).await;
    }
    let shown = pending(&s).await;
    assert_eq!(shown.len(), 300, "premise");

    assert_eq!(ignore(&s, &shown).await, Ok(ignored(300, 0)));

    assert!(pending(&s).await.is_empty());
    assert_eq!(list(&s).await, Ok(1));
    run(&s, false).await.expect("backup");
    restore_first(&s, version).await.expect("restore");
}

#[tokio::test]
async fn an_unreadable_ignore_file_is_reported_as_the_state_and_not_as_the_store() {
    let (s, version) = blocked().await;
    assert_eq!(ignore(&s, &pending(&s).await).await, Ok(ignored(1, 0)));
    let ignored = state_path_in(&s.data).with_file_name("state.json.foreign");
    assert!(ignored.is_file(), "premise: {:?}", state_files(&s).iter().map(|(name, _)| name).collect::<Vec<_>>());
    fs::write(&ignored, b"not json").expect("corrupt");

    assert_eq!(list(&s).await, Err(BackupError::StateUnreadable));
    assert_eq!(restore_first(&s, version).await, Err(BackupError::StateUnreadable));
    let found = foreign_backups(&local(&s), open_disk(&s.store), &key(), &s.data).await;
    assert_eq!(found, Err(BackupError::StateUnreadable));
}

// Computador novo: a frase é conferida contra a loja antes de a chave ser guardada.
#[tokio::test]
async fn the_right_phrase_opens_a_local_store_with_a_foreign_manifest() {
    let (s, _) = blocked().await;

    assert_eq!(phrase_opens_store(&s.store, &key()).await, Ok(true));
    assert_eq!(phrase_opens_store(&s.store, &derived(9)).await, Ok(false));
}

#[tokio::test]
async fn a_newer_epoch_of_the_own_key_alone_is_still_not_opened() {
    let s = setup("data").await;
    plant_manifest(&DiskStore::open(&s.store).expect("store"), &key(), 1).await;

    assert_eq!(phrase_opens_store(&s.store, &key()).await, Err(KeyError::StoreUnreadable));
}

// Com o backup danificado, o forjado não pode fazer a frase certa parecer errada.
#[tokio::test]
async fn a_damaged_backup_beside_a_foreign_manifest_is_not_called_a_wrong_phrase() {
    let (s, version) = blocked().await;
    fs::write(s.store.join("manifest").join(hex::encode(version.hash)), b"rot").expect("damage");

    assert_eq!(phrase_opens_store(&s.store, &key()).await, Err(KeyError::StoreUnreadable));
}

#[tokio::test]
async fn a_missing_backup_beside_a_foreign_manifest_is_not_called_a_wrong_phrase() {
    let store = FakeStore::new();
    store.add_ghost(ObjectId::of(ObjectKind::Manifest, b"listed and gone"));
    plant_manifest(&store, &forger_key(), 1).await;

    let got = phrase_opens_store_in(store.clone(), &key(), LONG).await;

    assert_eq!(got, Err(KeyError::RemoteBackupMissing));
}

// Um segundo arquivo plantado, grande demais para ser lido, não trava de novo a recuperação.
#[tokio::test]
async fn an_oversized_file_beside_a_foreign_manifest_does_not_block_the_right_phrase() {
    let (s, _) = blocked().await;
    let oversized = fs::File::create(s.store.join("manifest").join("ab".repeat(32))).expect("file");
    oversized.set_len(MAX_MANIFEST_OBJECT_BYTES + 1).expect("sparse file");

    assert_eq!(phrase_opens_store(&s.store, &key()).await, Ok(true));
    assert_eq!(phrase_opens_store(&s.store, &derived(9)).await, Err(KeyError::StoreUnreadable));
}

// Acima do antigo teto de 256, a frase certa ainda abre com um arquivo grande demais ao lado.
#[tokio::test]
async fn many_foreign_manifests_and_an_oversized_file_do_not_block_the_right_phrase() {
    let (s, _) = blocked().await;
    for epoch in 2..=300 {
        plant_foreign(&s.store, epoch).await;
    }
    let oversized = fs::File::create(s.store.join("manifest").join("ab".repeat(32))).expect("file");
    oversized.set_len(MAX_MANIFEST_OBJECT_BYTES + 1).expect("sparse file");
    assert_eq!(pending(&s).await.len(), 300, "premise");

    assert_eq!(phrase_opens_store(&s.store, &key()).await, Ok(true));
    assert_eq!(phrase_opens_store(&s.store, &derived(9)).await, Err(KeyError::StoreUnreadable));
}

/// Loja remota com um backup e um forjado.
async fn blocked_remote() -> (Setup, RemoteId, FakeStore, ObjectId) {
    let s = setup("data").await;
    let dest = remote_destination_id("https://hub.example.com", "account").expect("destination");
    let store = FakeStore::new();
    let db_path = s.data.join("anchor.db");
    data_remote::run(&s.db, &s.data, &db_path, &dest, &key(), 1_000, |_| Ok::<_, BackupError>(store.clone()))
        .await
        .expect("first backup");
    let listed = data_remote::list(&dest, &s.data, &key(), |_| Ok::<_, BackupError>(store.clone())).await;
    let version = listed.expect("list").versions[0].id;
    plant_manifest(&store, &forger_key(), 1).await;
    (s, dest, store, version)
}

#[tokio::test]
async fn the_right_phrase_opens_a_remote_store_with_a_foreign_manifest() {
    let (_s, _, store, _) = blocked_remote().await;

    assert_eq!(phrase_opens_store_in(store.clone(), &key(), LONG).await, Ok(true));
    assert_eq!(phrase_opens_store_in(store.clone(), &derived(9), LONG).await, Ok(false));
}

#[tokio::test]
async fn the_remote_destination_lists_ignores_and_restores() {
    let (s, dest, store, version) = blocked_remote().await;
    let open = |_: &RemoteId| Ok::<_, BackupError>(store.clone());

    let found = data_remote::foreign(&dest, &s.data, &key(), open).await.expect("foreign");
    assert_eq!(found.len(), 1);
    assert_eq!(
        data_remote::ignore_foreign(&dest, &s.data, &key(), &found, open).await,
        Ok(ignored(1, 0))
    );
    let listed = data_remote::list(&dest, &s.data, &key(), open).await.expect("list");
    assert_eq!(listed.versions.len(), 1);
    let db_path = s.data.join("anchor.db");
    data_remote::restore(&dest, &s.data, &db_path, &key(), version, open).await.expect("restore");
}

#[tokio::test]
async fn a_remote_listing_failure_keeps_the_service_code() {
    let (s, dest, store, _) = blocked_remote().await;
    store.set_list_error(Some(StoreError::Unavailable(io::ErrorKind::TimedOut)));
    let open = |_: &RemoteId| Ok::<_, BackupError>(store.clone());

    let found = data_remote::foreign(&dest, &s.data, &key(), open).await;

    assert_eq!(found, Err(BackupError::StoreServiceUnavailable));
}
