//! O backup remoto contra o `arca-gateway` de verdade (P44): o cliente é o de produção
//! (`open_hub`); do outro lado, o binário do gateway sobre um Garage descartável, subidos pelo
//! `.github/gateway/testar.sh`. Por isso os testes são `#[ignore]`: só o `ci-gateway.yml` os roda.
//!
//! O token é assinado aqui, com a chave de ensaio do script (`openssl`). Não prova: o token que o
//! portal emite, o login, TLS, o proxy, o keyring do sistema, comando Tauri nem tela.

use std::env;
use std::fs;
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use arca_core::store::{BlobStore, StoreError};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use rand::{rngs::OsRng, RngCore};
use sea_orm::{ConnectionTrait, Database, DatabaseConnection, DbBackend, Statement};

use super::data_remote;
use super::destination::{remote_destination_id, RemoteId};
use super::key::{load_required, KeyError, Keyring};
use super::key_flow::{BegunKey, KeyFlow};
use super::key_remote::{self, Deadlines, RemoteKeyError};
use super::key_tests::Fake;
use super::manifest_cache::Folders;
use super::operation::{OperationKind, Operations, TrackedStore};
use super::remote::{open_hub, SharedHub};
use super::tests::{put, setup, Setup};
use super::{apply_pending_swap, BackupError};
use crate::error::AppError;

// Os mesmos valores do `testar.sh`.
const KID: &str = "ensaio-1";
const ISS: &str = "https://emissor.ensaio.invalid";
const AUD: &str = "arca-backup-ensaio";
const PLENTY: u64 = 1 << 30;
const ATTACHMENT: &str = "asset_attachments/1/a.pdf";
// Abaixo disto não houve espera pelo limite de pedidos (a janela do gateway é de 60 s).
const LIMITED: Duration = Duration::from_secs(30);

fn variable(name: &str) -> String {
    env::var(name).unwrap_or_else(|_| panic!("{name} ausente: rode pelo .github/gateway/testar.sh"))
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_secs()
}

/// Uma conta só deste teste (UUID v7 canônico, o que o gateway exige em `sub`).
fn account() -> String {
    format!("0190f3a2-7c1b-7d2e-8a3f-{:012x}", OsRng.next_u64() >> 16)
}

/// Token de entitlement no formato do ADR 0009 do arven, que vale de `issued` por 3540 s.
fn token(account: &str, scope: &str, quota: u64, issued: u64) -> String {
    let header = format!(r#"{{"alg":"EdDSA","typ":"arca-entitlement+jwt","kid":"{KID}"}}"#);
    let claims = format!(
        r#"{{"iss":"{ISS}","aud":"{AUD}","sub":"{account}","iat":{issued},"nbf":{issued},"exp":{},"scope":"{scope}","cota":{quota}}}"#,
        issued + 3540
    );
    let signed = format!("{}.{}", URL_SAFE_NO_PAD.encode(header), URL_SAFE_NO_PAD.encode(claims));
    let input = env::temp_dir().join(format!("anchor_jwt_{:016x}", OsRng.next_u64()));
    fs::write(&input, &signed).expect("write the signing input");
    let out = Command::new("openssl")
        .args(["pkeyutl", "-sign", "-rawin", "-inkey", &variable("ANCHOR_GATEWAY_KEY"), "-in"])
        .arg(&input)
        .output()
        .expect("run openssl");
    let _ = fs::remove_file(&input);
    assert!(out.status.success(), "openssl: {}", String::from_utf8_lossy(&out.stderr));
    format!("{signed}.{}", URL_SAFE_NO_PAD.encode(out.stdout))
}

fn writer(account: &str) -> String {
    token(account, "backup:rw", PLENTY, now())
}

fn open(token: &str) -> impl FnOnce(&RemoteId) -> Result<SharedHub, BackupError> + Send {
    let url = variable("ANCHOR_GATEWAY_URL");
    let token = token.to_owned();
    move |_: &RemoteId| {
        let provider = move || {
            let token = token.clone();
            async move { Ok::<String, StoreError>(token) }
        };
        Ok(SharedHub::new(Arc::new(open_hub(&url, provider, Duration::from_secs(5))?)))
    }
}

fn destination() -> RemoteId {
    remote_destination_id("https://hub.example.com", "account-a").expect("valid remote destination")
}

/// Primeiro uso num aparelho: gera a frase e confirma as palavras.
async fn new_key(token: &str, device: &Setup) -> (Keyring, String) {
    let keyring: Keyring = Arc::new(Fake::default());
    let flow = Arc::new(KeyFlow::default());
    let dest = destination();
    let begun: BegunKey = key_remote::begin(
        Arc::clone(&flow),
        Arc::clone(&keyring),
        &device.data,
        &dest,
        Deadlines::DEFAULT,
        open(token),
    )
    .await
    .expect("begin");
    let all: Vec<&str> = begun.phrase.split_whitespace().collect();
    let answers = begun.positions.iter().map(|p| all[p - 1].to_string()).collect();
    key_remote::confirm(flow, Arc::clone(&keyring), &device.data, &dest, answers, Deadlines::DEFAULT, open(token))
        .await
        .expect("confirm");
    (keyring, begun.phrase.clone())
}

async fn send(token: &str, device: &Setup, keyring: &Keyring) -> Result<(), BackupError> {
    let key = load_required(&**keyring).expect("a key is stored");
    let db_path = device.data.join("anchor.db");
    let cache = device.root.join("cache");
    let folders = Folders::cached(&device.data, Some(&cache));
    data_remote::run(&device.db, folders, &db_path, &destination(), &key, 1_000, open(token)).await.map(|_| ())
}

/// Um envio acompanhado, cancelado quando `cancel_after` arquivos subiram. Devolve o resultado
/// (o texto do erro) e quantos arquivos o contador viu.
async fn tracked_send(
    token: &str,
    device: &Setup,
    keyring: &Keyring,
    operations: &Operations,
    cancel_after: Option<usize>,
) -> (Result<(), String>, usize) {
    let key = load_required(&**keyring).expect("a key is stored");
    let db_path = device.data.join("anchor.db");
    let cache = device.root.join("cache");
    let folders = Folders::cached(&device.data, Some(&cache));
    let guard = operations.begin(OperationKind::Backup);
    let operation = guard.operation();
    let open = open(token);
    let remote = destination();
    let sending = async {
        let result = data_remote::run(&device.db, folders, &db_path, &remote, &key, 1_000, |id| {
            open(id).map(|hub| TrackedStore::new(hub, operation))
        })
        .await;
        let counted = operations.progress().expect("running").transferred;
        let result = guard.finish(result.map(|_| ()).map_err(AppError::from));
        (result.map_err(|error| error.to_string()), counted)
    };
    let cancelling = async {
        let Some(after) = cancel_after else { return };
        loop {
            match operations.progress() {
                Some(progress) if progress.transferred >= after => {
                    operations.cancel(progress.id).await;
                    return;
                }
                Some(_) => tokio::time::sleep(Duration::from_millis(10)).await,
                None => return,
            }
        }
    };
    let (sent, ()) = tokio::join!(sending, cancelling);
    sent
}

/// Aparelho um: um workspace só dele, um anexo, frase nova e um backup enviado.
async fn first_device(token: &str) -> (Setup, Keyring, String) {
    let device = setup("data").await;
    crate::test_support::workspace(&device.db, "So do aparelho um").await;
    put(&device.data, ATTACHMENT, b"ANEXO");
    let (keyring, phrase) = new_key(token, &device).await;
    send(token, &device, &keyring).await.expect("remote backup");
    (device, keyring, phrase)
}

async fn type_phrase(token: &str, device: &Setup, keyring: &Keyring, phrase: String) -> Result<(), RemoteKeyError> {
    key_remote::restore(
        Arc::new(KeyFlow::default()),
        Arc::clone(keyring),
        &device.data,
        &destination(),
        phrase,
        Deadlines::DEFAULT,
        open(token),
        || Ok(()),
    )
    .await
}

async fn versions(token: &str, device: &Setup, keyring: &Keyring) -> Result<(usize, usize), BackupError> {
    let key = load_required(&**keyring).expect("a key is stored");
    let cache = device.root.join("cache");
    let folders = Folders::cached(&device.data, Some(&cache));
    data_remote::list(&destination(), folders, &key, open(token)).await.map(|l| (l.versions.len(), l.unreadable))
}

async fn workspaces(db: &DatabaseConnection) -> Vec<String> {
    db.query_all_raw(Statement::from_string(DbBackend::Sqlite, "SELECT name FROM workspace ORDER BY id".to_owned()))
        .await
        .expect("query workspaces")
        .iter()
        .map(|row| row.try_get::<String>("", "name").expect("name column"))
        .collect()
}

/// Um aparelho novo digita a frase, restaura a versão mais nova e devolve a pasta já trocada.
async fn restore_on_a_new_device(token: &str, phrase: String) -> (Setup, DatabaseConnection) {
    let second = setup("data").await;
    let db_path = second.data.join("anchor.db");
    let keyring: Keyring = Arc::new(Fake::default());
    type_phrase(token, &second, &keyring, phrase).await.expect("the phrase opens the remote backup");
    let key = load_required(&*keyring).expect("the typed key is stored");
    let listed = data_remote::list(&destination(), &second.data, &key, open(token)).await.expect("remote list");
    let version = listed.versions[0].id;
    data_remote::restore(&destination(), &second.data, &db_path, &key, version, open(token))
        .await
        .expect("restore prepared");
    second.db.close_by_ref().await.expect("close the live database");
    apply_pending_swap(&second.data, &db_path).expect("apply the swap").expect("a swap was pending");
    let reopened = Database::connect(format!("sqlite://{}?mode=rw", db_path.display())).await.expect("reopen");
    (second, reopened)
}

#[tokio::test]
#[ignore = "precisa do gateway: .github/gateway/testar.sh"]
async fn a_backup_sent_through_the_gateway_is_restored_on_a_second_device() {
    let token = writer(&account());
    let (_first, _, phrase) = first_device(&token).await;

    let (second, reopened) = restore_on_a_new_device(&token, phrase).await;

    assert_eq!(workspaces(&reopened).await, ["Meu Workspace", "Petrobras", "So do aparelho um"]);
    assert_eq!(fs::read(second.data.join(ATTACHMENT)).expect("restored attachment"), b"ANEXO");
}

#[tokio::test]
#[ignore = "precisa do gateway: .github/gateway/testar.sh"]
async fn another_valid_phrase_is_refused_and_stores_nothing() {
    let token = writer(&account());
    let (_first, _, phrase) = first_device(&token).await;
    let elsewhere = writer(&account());
    let (_, other) = new_key(&elsewhere, &setup("data").await).await;
    assert!(other != phrase, "premise: the two phrases differ");

    let second = setup("data").await;
    let keyring: Keyring = Arc::new(Fake::default());
    let typed = type_phrase(&token, &second, &keyring, other).await;

    assert_eq!(typed, Err(RemoteKeyError::Key(KeyError::WrongPhrase)));
    assert!(matches!(load_required(&*keyring), Err(KeyError::NotConfigured)), "no key was stored");
}

#[tokio::test]
#[ignore = "precisa do gateway: .github/gateway/testar.sh"]
async fn a_read_only_token_restores_and_cannot_send() {
    let account = account();
    let (first, keyring, phrase) = first_device(&writer(&account)).await;
    let reader = token(&account, "backup:ro", 0, now());

    let (second, _) = restore_on_a_new_device(&reader, phrase).await;
    crate::test_support::workspace(&first.db, "Depois do cancelamento").await;
    let sent = send(&reader, &first, &keyring).await;

    assert_eq!(fs::read(second.data.join(ATTACHMENT)).expect("restored attachment"), b"ANEXO");
    assert_eq!(sent, Err(BackupError::StoreAccessDenied));
    assert_eq!(versions(&writer(&account), &first, &keyring).await, Ok((1, 0)), "no new version");
}

/// Cada anexo cabe sozinho na cota; o que não cabe é o segundo somado ao que já está guardado.
#[tokio::test]
#[ignore = "precisa do gateway: .github/gateway/testar.sh"]
async fn the_quota_counts_what_is_already_stored() {
    const MIB: usize = 1 << 20;
    let account = account();
    let limited = token(&account, "backup:rw", 5 * MIB as u64, now());
    let device = setup("data").await;
    put(&device.data, ATTACHMENT, &vec![1; 3 * MIB]);
    let (keyring, _) = new_key(&limited, &device).await;
    send(&limited, &device, &keyring).await.expect("premise: the first backup fits");

    put(&device.data, "asset_attachments/1/b.pdf", &vec![2; 3 * MIB]);
    let sent = send(&limited, &device, &keyring).await;

    assert_eq!(sent, Err(BackupError::StoreQuotaExceeded));
}

#[tokio::test]
#[ignore = "precisa do gateway: .github/gateway/testar.sh"]
async fn an_expired_token_says_access_denied() {
    let account = account();
    let (first, keyring, _) = first_device(&writer(&account)).await;
    let expired = token(&account, "backup:rw", PLENTY, now() - 3600);

    let listed = versions(&expired, &first, &keyring).await;

    assert_eq!(listed, Err(BackupError::StoreAccessDenied));
}

#[tokio::test]
#[ignore = "precisa do gateway: .github/gateway/testar.sh"]
async fn one_account_does_not_see_the_backups_of_another() {
    let token_a = writer(&account());
    let (first, keyring, _) = first_device(&token_a).await;
    assert_eq!(versions(&token_a, &first, &keyring).await, Ok((1, 0)), "premise: the owner sees it");

    // a mesma chave de cifra com o token de outra conta: quem separa é o gateway, não a cifra
    let other = writer(&account());
    let listed = versions(&other, &first, &keyring).await;

    assert_eq!(listed, Ok((0, 0)));

    // nem sabendo o id do objeto
    let key = load_required(&*keyring).expect("a key is stored");
    let mine = data_remote::list(&destination(), &first.data, &key, open(&token_a)).await.expect("list");
    let id = mine.versions[0].id;
    let as_owner = open(&token_a)(&destination()).expect("open");
    assert!(as_owner.get(&id).await.expect("get").is_some(), "premise: the owner reads it by id");
    let as_other = open(&other)(&destination()).expect("open");
    assert!(matches!(as_other.get(&id).await, Ok(None)));
    assert!(matches!(as_other.has(&id).await, Ok(false)));
}

/// O gateway aceita 120 pedidos por minuto por conta, e o app faz um `PUT` por anexo.
#[tokio::test]
#[ignore = "precisa do gateway: .github/gateway/testar.sh"]
async fn more_attachments_than_the_rate_limit_are_sent_and_restored() {
    const FILES: usize = 150;
    let token = writer(&account());
    let device = setup("data").await;
    for i in 0..FILES {
        put(&device.data, &format!("asset_attachments/1/{i}.pdf"), format!("anexo {i}").as_bytes());
    }
    let (keyring, phrase) = new_key(&token, &device).await;
    let operations = Operations::default();

    // um envio cancelado no meio não grava versão (P44, bu3)
    let (cancelled, _) = tracked_send(&token, &device, &keyring, &operations, Some(20)).await;
    assert_eq!(cancelled, Err(BackupError::Cancelled.to_string()));
    assert_eq!(versions(&token, &device, &keyring).await, Ok((0, 0)), "no version saved");

    let started = Instant::now();
    let (sent, counted) = tracked_send(&token, &device, &keyring, &operations, None).await;
    assert_eq!(sent, Ok(()), "remote backup");
    println!("MEDIDA envio de {FILES} anexos: {:?}", started.elapsed());
    assert!(started.elapsed() >= LIMITED, "premise: the rate limit was hit");
    assert_eq!(counted, FILES + 1, "the attachments and the database");

    let started = Instant::now();
    let (second, _) = restore_on_a_new_device(&token, phrase).await;
    println!("MEDIDA restauração de {FILES} anexos: {:?}", started.elapsed());

    let missing: Vec<usize> = (0..FILES)
        .filter(|i| {
            fs::read(second.data.join(format!("asset_attachments/1/{i}.pdf"))).ok()
                != Some(format!("anexo {i}").into_bytes())
        })
        .collect();
    assert_eq!(missing, Vec::<usize>::new());
}

/// Os manifests já vistos vêm do disco (P44, bu6), então os pedidos por envio não crescem com as
/// versões: os envios não esperam o limite por minuto.
#[tokio::test]
#[ignore = "precisa do gateway: .github/gateway/testar.sh"]
async fn many_versions_are_sent_without_waiting_for_the_rate_limit_and_listed() {
    const VERSIONS: usize = 10;
    let token = writer(&account());
    let (device, keyring, phrase) = first_device(&token).await;
    let started = Instant::now();
    for i in 1..VERSIONS {
        crate::test_support::workspace(&device.db, &format!("versao {i}")).await;
        send(&token, &device, &keyring).await.expect("remote backup");
    }
    println!("MEDIDA versões 2 a {VERSIONS} enviadas em {:?}", started.elapsed());
    // o envio não relê o histórico a cada vez (bu6): o limite de pedidos não é atingido
    assert!(started.elapsed() < LIMITED, "the sends waited for the rate limit");

    let listed = versions(&token, &device, &keyring).await;

    assert_eq!(listed, Ok((VERSIONS, 0)));
    // e a mais nova é a que se restaura
    let (_second, reopened) = restore_on_a_new_device(&token, phrase).await;
    assert_eq!(workspaces(&reopened).await.last().map(String::as_str), Some("versao 9"));
}
