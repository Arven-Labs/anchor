//! Testes do caminho da chave do backup (ADR 0012, `key_flow.rs`). O keyring é o `Fake` de
//! `key_tests.rs`; as pastas são reais. As palavras esperadas saem da própria frase, nunca do
//! código sob teste. A fiação dos comandos Tauri (`commands/backup_key.rs`) só é lida, não rodada:
//! eles nem estão registrados ainda.

use std::collections::BTreeSet;
use std::fs;
use std::sync::{Arc, Mutex};
use std::thread::ThreadId;

use rand::rngs::StdRng;
use rand::SeedableRng;

use super::key::{backup_key, load, KeyError, RootKey, SecretStore};
use super::key_flow::{absolute_dir, draw_positions, restore_off_runtime, status, BegunKey, KeyFlow, KeyStatus};
use super::key_tests::{make_backup, state_folder, Dirs, Fake};
use crate::error::AppError;

const POSITIONS: [usize; 3] = [1, 12, 24];

fn dir(path: &std::path::Path) -> &str {
    path.to_str().expect("utf-8 path")
}

fn words(begun: &BegunKey) -> Vec<String> {
    begun.phrase.split_whitespace().map(str::to_string).collect()
}

/// As respostas certas para as posições que `begin` devolveu (1 a 24, ordem da frase).
fn right_answers(begun: &BegunKey) -> Vec<String> {
    let all = words(begun);
    begun.positions.iter().map(|p| all[p - 1].clone()).collect()
}

fn begin_fixed(flow: &KeyFlow, store: &Fake, dirs: &Dirs) -> BegunKey {
    flow.begin_with(store, &dirs.data, dir(&dirs.store), POSITIONS).expect("begin on a new installation")
}

fn key_bytes(root: &RootKey) -> Vec<u8> {
    backup_key(root).export_bytes().to_vec()
}

// 1
#[test]
fn a_new_key_shows_a_24_word_phrase_and_asks_for_3_positions_without_touching_the_keyring() {
    let dirs = Dirs::new();
    let store = Fake::default();
    let flow = KeyFlow::default();
    let begun = flow.begin(&store, &dirs.data, dir(&dirs.store)).expect("begin");
    assert_eq!(words(&begun).len(), 24);
    assert!(RootKey::from_phrase(&begun.phrase).is_ok(), "the phrase must be a valid recovery phrase");
    let sorted: Vec<usize> = begun.positions.iter().copied().collect::<BTreeSet<_>>().into_iter().collect();
    assert_eq!(begun.positions, sorted, "3 distinct positions, ascending");
    assert_eq!(begun.positions.len(), 3);
    assert!(begun.positions.iter().all(|p| (1..=24).contains(p)), "{:?}", begun.positions);
    assert!(store.writes().is_empty(), "nothing is stored before the confirmation");
}

// 1b
#[test]
fn the_draw_covers_every_position_from_1_to_24_and_never_leaves_the_phrase() {
    let mut rng = StdRng::seed_from_u64(7);
    let mut seen = BTreeSet::new();
    let mut bad = Vec::new();
    for round in 0..2_000 {
        let drawn = draw_positions(&mut rng);
        let distinct: BTreeSet<usize> = drawn.iter().copied().collect();
        if distinct.len() != 3 || drawn.windows(2).any(|w| w[0] >= w[1]) || drawn.iter().any(|p| !(1..=24).contains(p)) {
            bad.push(format!("round {round}: {drawn:?}"));
        }
        seen.extend(drawn);
    }
    assert!(bad.is_empty(), "{bad:#?}");
    assert_eq!(seen, (1..=24).collect::<BTreeSet<usize>>());
}

// 2
#[test]
fn a_key_is_never_generated_over_a_stored_key_or_a_backup_state() {
    let flow = KeyFlow::default();
    let dirs = Dirs::new();
    let stored = Fake::with_secret(&[7u8; 32]);
    let first = flow.begin_with(&stored, &dirs.data, dir(&dirs.store), POSITIONS).map(|_| ());
    assert_eq!(first, Err(KeyError::AlreadyConfigured));

    fs::create_dir_all(state_folder(&dirs)).expect("create state folder");
    let fresh = Fake::default();
    let second = flow.begin_with(&fresh, &dirs.data, dir(&dirs.store), POSITIONS).map(|_| ());
    assert_eq!(second, Err(KeyError::NotNewInstallation));
    assert_eq!(flow.confirm(&fresh, &dirs.data, &[]), Err(KeyError::NoPendingKey), "a refused begin leaves nothing pending");
}

// 3
#[test]
fn a_second_begin_replaces_the_first_phrase() {
    let dirs = Dirs::new();
    let store = Fake::default();
    let flow = KeyFlow::default();
    let first = begin_fixed(&flow, &store, &dirs);
    let second = begin_fixed(&flow, &store, &dirs);
    assert_ne!(first.phrase, second.phrase, "premise: two begins give different phrases");
    assert_ne!(right_answers(&first), right_answers(&second), "premise: the asked words differ");
    assert_eq!(flow.confirm(&store, &dirs.data, &right_answers(&first)), Err(KeyError::WrongWords));
    assert_eq!(flow.confirm(&store, &dirs.data, &right_answers(&second)), Ok(()));
}

// 4
#[test]
fn the_right_words_store_exactly_the_key_of_the_phrase_and_clear_the_pending() {
    let dirs = Dirs::new();
    let store = Fake::default();
    let flow = KeyFlow::default();
    let begun = begin_fixed(&flow, &store, &dirs);
    assert_eq!(begun.positions, POSITIONS.to_vec(), "premise: the injected positions were used");
    let expected = RootKey::from_phrase(&begun.phrase).expect("the phrase reads back");
    assert_eq!(flow.confirm(&store, &dirs.data, &right_answers(&begun)), Ok(()));
    let stored = load(&store).expect("read back").expect("a key is stored");
    assert_eq!(stored.export_bytes().to_vec(), key_bytes(&expected));
    assert_eq!(flow.confirm(&store, &dirs.data, &right_answers(&begun)), Err(KeyError::NoPendingKey));
}

// 5
#[test]
fn a_wrong_word_in_any_of_the_3_places_is_refused_and_keeps_the_pending() {
    let dirs = Dirs::new();
    let store = Fake::default();
    let flow = KeyFlow::default();
    let begun = begin_fixed(&flow, &store, &dirs);
    let right = right_answers(&begun);
    let mut wrong_results = Vec::new();
    for place in 0..3 {
        let mut answers = right.clone();
        answers[place] = if right[place] == "zoo" { "abandon".into() } else { "zoo".into() };
        let result = flow.confirm(&store, &dirs.data, &answers);
        if result != Err(KeyError::WrongWords) {
            wrong_results.push(format!("place {place}: {result:?}"));
        }
    }
    assert!(wrong_results.is_empty(), "{wrong_results:#?}");
    assert!(store.writes().is_empty(), "a refused confirmation never reaches the keyring");
    assert_eq!(flow.confirm(&store, &dirs.data, &right), Ok(()), "the pending survived the wrong tries");
}

// 6
#[test]
fn answers_ignore_case_and_outer_spaces_but_not_look_alike_letters() {
    let dirs = Dirs::new();
    let store = Fake::default();
    let flow = KeyFlow::default();
    // premissa: uma frase com `k` em alguma das 3 posições (há uma palavra BIP-39 com `k` a cada 6)
    let mut begun = begin_fixed(&flow, &store, &dirs);
    let mut tries = 0;
    while !right_answers(&begun).iter().any(|w| w.contains('k')) {
        tries += 1;
        assert!(tries < 500, "premise: a phrase with a `k` in the asked words");
        begun = begin_fixed(&flow, &store, &dirs);
    }
    let right = right_answers(&begun);
    let kelvin: Vec<String> = right.iter().map(|w| w.replace('k', "\u{212A}")).collect();
    assert_eq!(flow.confirm(&store, &dirs.data, &kelvin), Err(KeyError::WrongWords), "the Kelvin sign is not a `k`");
    let shouted: Vec<String> = right.iter().map(|w| format!("  {}\t", w.to_uppercase())).collect();
    assert_eq!(flow.confirm(&store, &dirs.data, &shouted), Ok(()));
}

// 7
#[test]
fn only_exactly_3_answers_are_accepted_and_nothing_pending_is_its_own_error() {
    let dirs = Dirs::new();
    let store = Fake::default();
    let flow = KeyFlow::default();
    assert_eq!(flow.confirm(&store, &dirs.data, &[]), Err(KeyError::NoPendingKey));

    let begun = begin_fixed(&flow, &store, &dirs);
    let right = right_answers(&begun);
    let extra = words(&begun)[3].clone();
    let cases: [(&str, Vec<String>); 3] = [
        ("none", vec![]),
        ("two right", right[..2].to_vec()),
        ("three right and one more", [right.clone(), vec![extra]].concat()),
    ];
    let wrong: Vec<String> = cases
        .iter()
        .filter_map(|(name, answers)| {
            let got = flow.confirm(&store, &dirs.data, answers);
            (got != Err(KeyError::WrongWords)).then(|| format!("{name}: {got:?}"))
        })
        .collect();
    assert!(wrong.is_empty(), "{wrong:#?}");
    assert_eq!(flow.confirm(&store, &dirs.data, &right), Ok(()));
}

// 8
#[tokio::test]
async fn a_backup_or_state_that_appears_after_begin_refuses_the_confirmation_and_drops_the_pending() {
    let flow = KeyFlow::default();
    let store = Fake::default();

    let with_backup = Dirs::new();
    let begun = begin_fixed(&flow, &store, &with_backup);
    make_backup(&with_backup, &super::key_tests::derived(7)).await;
    assert_eq!(flow.confirm(&store, &with_backup.data, &right_answers(&begun)), Err(KeyError::NotNewInstallation));
    assert_eq!(flow.confirm(&store, &with_backup.data, &right_answers(&begun)), Err(KeyError::NoPendingKey));

    let with_state = Dirs::new();
    let begun = begin_fixed(&flow, &store, &with_state);
    fs::create_dir_all(state_folder(&with_state)).expect("create state folder");
    assert_eq!(flow.confirm(&store, &with_state.data, &right_answers(&begun)), Err(KeyError::NotNewInstallation));
    assert_eq!(flow.confirm(&store, &with_state.data, &right_answers(&begun)), Err(KeyError::NoPendingKey));
    assert!(store.writes().is_empty());
}

// 9
#[test]
fn a_key_that_does_not_read_back_drops_the_pending() {
    let dirs = Dirs::new();
    let store = Fake { stores_something_else: true, ..Fake::default() };
    let flow = KeyFlow::default();
    let begun = begin_fixed(&flow, &store, &dirs);
    assert_eq!(flow.confirm(&store, &dirs.data, &right_answers(&begun)), Err(KeyError::NotStored));
    assert_eq!(flow.confirm(&store, &dirs.data, &right_answers(&begun)), Err(KeyError::NoPendingKey));
}

// 9b
#[test]
fn a_key_written_but_not_readable_back_says_so_and_the_status_afterwards_is_ready() {
    let dirs = Dirs::new();
    let store = Fake::failing_to_read_back();
    let flow = KeyFlow::default();
    let begun = begin_fixed(&flow, &store, &dirs);
    let outcome = flow.confirm(&store, &dirs.data, &right_answers(&begun));
    assert_eq!(store.writes().len(), 1, "premise: the key reached the keyring");
    assert_eq!(outcome, Err(KeyError::StoredUnverified));
    // O `Pending` foi gasto (a chave está no keyring); a tela reconsulta o status e vê que ela existe.
    assert_eq!(flow.confirm(&store, &dirs.data, &right_answers(&begun)), Err(KeyError::NoPendingKey));
    assert_eq!(status(&store, &dirs.data, dir(&dirs.store)), Ok(KeyStatus::Ready));
}

// 10
#[test]
fn cancel_drops_the_pending() {
    let dirs = Dirs::new();
    let store = Fake::default();
    let flow = KeyFlow::default();
    let begun = begin_fixed(&flow, &store, &dirs);
    flow.cancel();
    assert_eq!(flow.confirm(&store, &dirs.data, &right_answers(&begun)), Err(KeyError::NoPendingKey));
    assert!(store.writes().is_empty());
}

// 11
#[tokio::test]
async fn a_typed_phrase_is_accepted_only_for_a_folder_with_backups_it_opens() {
    let (key, phrase) = RootKey::generate().expect("generate");
    let (_other, other_phrase) = RootKey::generate().expect("generate another");
    assert_ne!(phrase.expose(), other_phrase.expose(), "premise: two different phrases");
    let flow = KeyFlow::default();

    let new_install = Dirs::new();
    let pending_store = Fake::default();
    let begun = begin_fixed(&flow, &pending_store, &new_install);

    let with_backup = Dirs::new();
    make_backup(&with_backup, &backup_key(&key)).await;
    let folder = dir(&with_backup.store);

    let refused = Fake::default();
    let empty = Dirs::new();
    let configured = Fake::with_secret(&[9u8; 32]);
    // estado de backup presente, mas a pasta escolhida não tem manifest (disco desmontado, pasta errada)
    let state_only = Dirs::new();
    fs::create_dir_all(state_folder(&state_only)).expect("create state folder");
    assert_eq!(
        status(&refused, &state_only.data, dir(&state_only.store)),
        Ok(KeyStatus::MustTypePhrase),
        "premise: state without manifests asks for the phrase"
    );
    let results = [
        ("state but no manifest in the folder", flow.restore(&refused, &state_only.data, dir(&state_only.store), phrase.expose()).await, Err(KeyError::NoBackupsToCheck)),
        ("other key", flow.restore(&refused, &with_backup.data, folder, other_phrase.expose()).await, Err(KeyError::WrongPhrase)),
        ("folder with no backups", flow.restore(&refused, &empty.data, dir(&empty.store), phrase.expose()).await, Err(KeyError::NoBackupsToCheck)),
        ("key already stored", flow.restore(&configured, &with_backup.data, folder, phrase.expose()).await, Err(KeyError::AlreadyConfigured)),
    ];
    let wrong: Vec<String> = results
        .into_iter()
        .filter(|(_, got, want)| got != want)
        .map(|(name, got, want)| format!("{name}: {got:?}, expected {want:?}"))
        .collect();
    assert!(wrong.is_empty(), "{wrong:#?}");
    let not_a_phrase = flow.restore(&refused, &with_backup.data, folder, "abandon").await;
    assert!(matches!(not_a_phrase, Err(KeyError::Phrase(_))), "{not_a_phrase:?}");
    assert!(refused.writes().is_empty() && configured.writes().is_empty(), "a refused phrase never reaches the keyring");
    assert_eq!(flow.confirm(&pending_store, &new_install.data, &right_answers(&begun)), Ok(()), "refusals keep the pending");

    let another_install = Dirs::new();
    let another_store = Fake::default();
    let begun_again = begin_fixed(&flow, &another_store, &another_install);
    let accepted = Fake::default();
    assert_eq!(flow.restore(&accepted, &with_backup.data, folder, phrase.expose()).await, Ok(()));
    let stored = load(&accepted).expect("read back").expect("a key is stored");
    assert_eq!(stored.export_bytes().to_vec(), key_bytes(&key));
    assert_eq!(
        flow.confirm(&another_store, &another_install.data, &right_answers(&begun_again)),
        Err(KeyError::NoPendingKey),
        "a restored key drops the pending one"
    );
}

/// Anota a thread de cada acesso ao keyring.
#[derive(Default)]
struct ThreadSpy {
    inner: Fake,
    reads: Mutex<Vec<ThreadId>>,
    writes: Mutex<Vec<ThreadId>>,
}

impl SecretStore for ThreadSpy {
    fn get_secret(&self) -> Result<Vec<u8>, keyring::Error> {
        self.reads.lock().expect("lock reads").push(std::thread::current().id());
        self.inner.get_secret()
    }

    fn set_secret(&self, secret: &[u8]) -> Result<(), keyring::Error> {
        self.writes.lock().expect("lock writes").push(std::thread::current().id());
        self.inner.set_secret(secret)
    }

    fn delete_secret(&self) -> Result<(), keyring::Error> {
        self.inner.delete_secret()
    }
}

// P44 (f): o keyring pode parar num prompt de desbloqueio; isso não pode prender o worker do
// runtime. O `#[tokio::test]` roda tudo numa thread só, que é o worker.
#[tokio::test]
async fn the_typed_phrase_restore_never_touches_the_keyring_on_the_runtime_worker() {
    let (key, phrase) = RootKey::generate().expect("generate");
    let with_backup = Dirs::new();
    make_backup(&with_backup, &backup_key(&key)).await;
    let spy = Arc::new(ThreadSpy::default());

    let result = restore_off_runtime(
        Arc::new(KeyFlow::default()),
        spy.clone(),
        with_backup.data.clone(),
        dir(&with_backup.store).to_string(),
        phrase.expose().to_string(),
    )
    .await;

    assert_eq!(result, Ok(()));
    let worker = std::thread::current().id();
    let reads = spy.reads.lock().expect("lock reads").clone();
    let writes = spy.writes.lock().expect("lock writes").clone();
    assert!(!reads.is_empty() && !writes.is_empty(), "premissa: o keyring foi lido e gravado");
    assert!(!reads.contains(&worker), "leitura do keyring no worker do runtime");
    assert!(!writes.contains(&worker), "gravação no keyring no worker do runtime");
}

/// Keyring que entra em pânico na leitura.
struct Panicking;

impl SecretStore for Panicking {
    fn get_secret(&self) -> Result<Vec<u8>, keyring::Error> {
        panic!("keyring de teste em pânico")
    }

    fn set_secret(&self, _secret: &[u8]) -> Result<(), keyring::Error> {
        Ok(())
    }

    fn delete_secret(&self) -> Result<(), keyring::Error> {
        Ok(())
    }
}

#[tokio::test]
async fn the_off_runtime_restore_returns_the_refusal_and_survives_a_panic() {
    let (key, _phrase) = RootKey::generate().expect("generate");
    let (_other, other_phrase) = RootKey::generate().expect("generate another");
    let with_backup = Dirs::new();
    make_backup(&with_backup, &backup_key(&key)).await;
    let restore = |store: Arc<dyn SecretStore + Send + Sync>| {
        restore_off_runtime(
            Arc::new(KeyFlow::default()),
            store,
            with_backup.data.clone(),
            dir(&with_backup.store).to_string(),
            other_phrase.expose().to_string(),
        )
    };

    assert_eq!(restore(Arc::new(Fake::default())).await, Err(KeyError::WrongPhrase));
    assert_eq!(restore(Arc::new(Panicking)).await, Err(KeyError::KeyringUnavailable));
}

// 11b (caracterização: o `#[tauri::command]` só exige `Send` quando o `generate_handler!` o expande)
#[test]
fn the_restore_future_can_be_sent_between_threads() {
    fn assert_send<F: std::future::Future + Send>(_: F) {}
    let flow = KeyFlow::default();
    let store = Fake::default();
    let data = std::path::PathBuf::from("/data");
    assert_send(flow.restore(&store, &data, "/store", "abandon"));
}

// 12
#[test]
fn the_status_names_the_three_states_the_screen_acts_on() {
    let ready = Dirs::new();
    let new = Dirs::new();
    let with_state = Dirs::new();
    fs::create_dir_all(state_folder(&with_state)).expect("create state folder");
    let cases = [
        ("ready", status(&Fake::with_secret(&[7u8; 32]), &ready.data, dir(&ready.store)), "\"ready\""),
        ("may_generate", status(&Fake::default(), &new.data, dir(&new.store)), "\"may_generate\""),
        ("must_type_phrase", status(&Fake::default(), &with_state.data, dir(&with_state.store)), "\"must_type_phrase\""),
    ];
    let wrong: Vec<String> = cases
        .into_iter()
        .filter_map(|(name, got, want)| {
            let json = got.map(|s: KeyStatus| serde_json::to_string(&s).expect("serialize"));
            (json.as_deref() != Ok(want)).then(|| format!("{name}: {json:?}"))
        })
        .collect();
    assert!(wrong.is_empty(), "{wrong:#?}");
}

// 13
#[tokio::test]
async fn an_empty_or_relative_backup_folder_is_refused_everywhere_it_is_taken() {
    let dirs = Dirs::new();
    let store = Fake::default();
    let flow = KeyFlow::default();
    let mut wrong = Vec::new();
    for path in ["", "relativo/x", "./x"] {
        let results = [
            ("absolute_dir", absolute_dir(path).map(|_| ())),
            ("status", status(&store, &dirs.data, path).map(|_| ())),
            ("begin", flow.begin_with(&store, &dirs.data, path, POSITIONS).map(|_| ())),
            ("restore", flow.restore(&store, &dirs.data, path, "abandon").await),
        ];
        for (command, got) in results {
            if got != Err(KeyError::StoreNotAbsolute) {
                wrong.push(format!("{command}({path:?}): {got:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
    assert_eq!(status(&store, &dirs.data, dir(&dirs.store)), Ok(KeyStatus::MayGenerate), "an absolute path still works");
    assert!(store.writes().is_empty());
}

// 14
#[test]
fn every_key_error_reaches_the_screen_with_its_own_code_and_text() {
    let phrase_error = RootKey::from_phrase("abandon").expect_err("one word is not a phrase");
    let cases: [(KeyError, &str, &str); 18] = [
        (KeyError::KeyringUnavailable, "BACKUP_KEY_KEYRING_UNAVAILABLE", "the system keyring could not be read or written"),
        (KeyError::AlreadyConfigured, "BACKUP_KEY_ALREADY_CONFIGURED", "a backup key is already stored"),
        (KeyError::Corrupt, "BACKUP_KEY_CORRUPT", "the stored backup key is damaged"),
        (KeyError::NotStored, "BACKUP_KEY_NOT_STORED", "the backup key was not stored"),
        (
            KeyError::StoredUnverified,
            "BACKUP_KEY_STORED_UNVERIFIED",
            "the backup key was saved, but reading it back failed",
        ),
        (KeyError::Random, "BACKUP_KEY_RANDOM", "the system could not produce random bytes"),
        (KeyError::StoreUnreadable, "BACKUP_KEY_STORE_UNREADABLE", "the backup folder could not be inspected"),
        (KeyError::StateUnreadable, "BACKUP_KEY_STATE_UNREADABLE", "the data folder could not be inspected"),
        (
            KeyError::NotNewInstallation,
            "BACKUP_KEY_NOT_NEW_INSTALLATION",
            "this installation already has a backup state or backups: type the recovery phrase",
        ),
        (KeyError::WrongPhrase, "BACKUP_KEY_WRONG_PHRASE", "this recovery phrase does not open the backups in this folder"),
        (KeyError::WrongWords, "BACKUP_KEY_WRONG_WORDS", "the words do not match the recovery phrase"),
        (KeyError::NoPendingKey, "BACKUP_KEY_NO_PENDING_KEY", "there is no new backup key waiting for confirmation"),
        (
            KeyError::NoBackupsToCheck,
            "BACKUP_KEY_NO_BACKUPS_TO_CHECK",
            "there are no backups in this folder to check the recovery phrase against",
        ),
        (KeyError::StoreNotAbsolute, "BACKUP_KEY_STORE_NOT_ABSOLUTE", "the backup folder path must be absolute"),
        (KeyError::NotConfigured, "BACKUP_KEY_NOT_CONFIGURED", "no backup key is stored on this computer"),
        (
            KeyError::RemoteUnreadable,
            "BACKUP_KEY_REMOTE_UNREADABLE",
            "the backups on the Anchor backup service could not be checked",
        ),
        (
            KeyError::RemoteBackupMissing,
            "BACKUP_KEY_REMOTE_BACKUP_MISSING",
            "the Anchor backup service listed a backup that it could not return",
        ),
        (phrase_error.clone(), "BACKUP_KEY_PHRASE", ""),
    ];
    let mut seen = BTreeSet::new();
    let wrong: Vec<String> = cases
        .into_iter()
        .filter_map(|(error, code, text)| {
            if !seen.insert(code) {
                return Some(format!("duplicate code {code}"));
            }
            let shown = error.to_string();
            let json = serde_json::to_value(AppError::from(error)).expect("serialize");
            let text_ok = if text.is_empty() { shown.starts_with("recovery phrase refused: ") } else { shown == text };
            let ok = json["code"] == code && json["message"] == shown.as_str() && text_ok;
            (!ok).then(|| format!("{code}: {json}"))
        })
        .collect();
    assert!(wrong.is_empty(), "{wrong:#?}");
}
