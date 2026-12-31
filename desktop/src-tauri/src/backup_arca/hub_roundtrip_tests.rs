//! Ida e volta do backup remoto por HTTP (P44): o cliente é o de produção (`open_hub`, o
//! `HubStore` do arca e o `SharedHub`); do outro lado, um servidor local de teste entrega cada
//! pedido ao `arca_core::server::handle`, o mesmo contrato `/arca/v1/`, sobre o `FakeStore`.
//!
//! Limites: não é o `arca-gateway` (token JWT, cota, S3), não há TLS, portal, `RemoteAccount::hub`
//! (cada operação abre um `HubStore` novo, sem reaproveitar o token), keyring do sistema, comando
//! Tauri nem tela. O HTTP do servidor é o mínimo para este fluxo.

use std::fs;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use arca_core::server;
use arca_core::store::StoreError;
use sea_orm::{ConnectionTrait, Database, DatabaseConnection, DbBackend, Statement};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use super::data_remote;
use super::destination::{remote_destination_id, state_path_for, DestinationId, RemoteId};
use super::generic_tests::FakeStore;
use super::key::{load_required, KeyError, Keyring};
use super::key_flow::{BegunKey, KeyFlow};
use super::key_remote::{self, Deadlines, RemoteKeyError};
use super::key_tests::Fake;
use super::operation::{OperationKind, Operations, TrackedStore};
use super::remote::{open_hub, SharedHub};
use super::tests::{put, setup, Setup};
use super::{apply_pending_swap, BackupError};

const TOKEN: &str = "token-do-teste";
const SECRET_WORKSPACE: &str = "Carteira que so existe no aparelho um";
const ATTACHMENT: &str = "asset_attachments/1/a.pdf";

/// Um pedido atendido: tudo o que chegou (linha, cabeçalhos e corpo) e o status devolvido.
struct Served {
    raw: Vec<u8>,
    status: u16,
}

/// Recusa imposta aos pedidos autorizados que começam por `prefix`, sem passar pelo
/// `server::handle`.
#[derive(Clone, Copy)]
struct Forced {
    /// Começo de `"<método> <alvo>"`.
    prefix: &'static str,
    status: u16,
    retry_after: Option<u32>,
    /// Quantos pedidos ainda recusar.
    times: usize,
}

struct Hub {
    url: String,
    store: FakeStore,
    served: Arc<Mutex<Vec<Served>>>,
    forced: Arc<Mutex<Option<Forced>>>,
}

impl Hub {
    async fn start() -> Hub {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind loopback");
        let url = format!("http://{}", listener.local_addr().expect("local address"));
        let store = FakeStore::new();
        let served = Arc::new(Mutex::new(Vec::new()));
        let forced = Arc::new(Mutex::new(None));
        let (objects, log, refusals) = (store.clone(), Arc::clone(&served), Arc::clone(&forced));
        tokio::spawn(async move {
            loop {
                // uma conexão abortada antes do `accept` não derruba o servidor
                let Ok((stream, _)) = listener.accept().await else { continue };
                tokio::spawn(answer(stream, objects.clone(), Arc::clone(&log), Arc::clone(&refusals)));
            }
        });
        Hub { url, store, served, forced }
    }

    /// Daqui em diante, os próximos `times` `PUT` autorizados recebem `status`.
    fn refuse_puts(&self, status: u16, retry_after: Option<u32>, times: usize) {
        self.refuse("PUT ", status, retry_after, times);
    }

    /// Como `refuse_puts`, para os pedidos que começam por `prefix`.
    fn refuse(&self, prefix: &'static str, status: u16, retry_after: Option<u32>, times: usize) {
        *self.forced.lock().expect("lock forced") = Some(Forced { prefix, status, retry_after, times });
    }

    /// Só os `PUT`, na ordem: linha do pedido e status.
    fn puts(&self) -> Vec<(String, u16)> {
        self.requests().into_iter().filter(|(line, _)| line.starts_with("PUT ")).collect()
    }

    /// Abre a loja com a função de produção (`open_hub`) e um provedor que entrega `token`.
    fn open(&self, token: &'static str) -> impl FnOnce(&RemoteId) -> Result<SharedHub, BackupError> + Send {
        let url = self.url.clone();
        move |_: &RemoteId| {
            let provider = move || async move { Ok::<String, StoreError>(token.to_owned()) };
            Ok(SharedHub::new(Arc::new(open_hub(&url, provider, Duration::from_secs(5))?)))
        }
    }

    /// Linha do pedido (`GET /arca/...`) e status de cada atendimento, na ordem.
    fn requests(&self) -> Vec<(String, u16)> {
        let served = self.served.lock().expect("lock served");
        served
            .iter()
            .map(|s| {
                let line = s.raw.split(|b| *b == b'\r').next().unwrap_or_default();
                (String::from_utf8_lossy(line).into_owned(), s.status)
            })
            .collect()
    }

    /// Algum pedido enviado pelo cliente contém `needle` em claro?
    fn received(&self, needle: &[u8]) -> bool {
        let served = self.served.lock().expect("lock served");
        served.iter().any(|s| s.raw.windows(needle.len()).any(|w| w == needle))
    }
}

/// Atende um pedido HTTP/1.1 e fecha a conexão.
async fn answer(
    mut stream: TcpStream,
    store: FakeStore,
    log: Arc<Mutex<Vec<Served>>>,
    forced: Arc<Mutex<Option<Forced>>>,
) {
    let mut request = Vec::new();
    let mut chunk = [0u8; 16 * 1024];
    let head_end = loop {
        if let Some(at) = request.windows(4).position(|w| w == b"\r\n\r\n") {
            break at + 4;
        }
        let read = stream.read(&mut chunk).await.expect("read head");
        if read == 0 {
            return;
        }
        request.extend_from_slice(&chunk[..read]);
    };
    let head = String::from_utf8(request[..head_end].to_vec()).expect("ascii head");
    let mut lines = head.lines();
    let mut first = lines.next().expect("request line").split(' ');
    let (method, target) = (first.next().expect("method"), first.next().expect("target"));
    let header = |name: &str| {
        lines
            .clone()
            .filter_map(|line| line.split_once(':'))
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.trim().to_owned())
    };
    let length: usize = header("content-length").map_or(0, |v| v.parse().expect("content length"));
    while request.len() < head_end + length {
        let read = stream.read(&mut chunk).await.expect("read body");
        assert!(read > 0, "the client closed before sending the whole body");
        request.extend_from_slice(&chunk[..read]);
    }
    let body = request[head_end..head_end + length].to_vec();

    let authorized = header("authorization") == Some(format!("Bearer {TOKEN}"));
    let refusal = if authorized {
        let line = format!("{method} {target}");
        let mut forced = forced.lock().expect("lock forced");
        forced.as_mut().filter(|f| f.times > 0 && line.starts_with(f.prefix)).map(|f| {
            f.times -= 1;
            *f
        })
    } else {
        None
    };
    let reply = match refusal {
        Some(f) => server::Reply { status: f.status, content_type: "text/plain", body: Vec::new() },
        None if authorized => server::handle(&store, method, target, &body).await,
        None => server::Reply { status: 401, content_type: "text/plain", body: Vec::new() },
    };
    let retry_after = refusal
        .and_then(|f| f.retry_after)
        .map_or_else(String::new, |seconds| format!("Retry-After: {seconds}\r\n"));
    log.lock().expect("lock served").push(Served { raw: request, status: reply.status });
    let head = format!(
        "HTTP/1.1 {} X\r\nContent-Type: {}\r\nContent-Length: {}\r\n{retry_after}Connection: close\r\n\r\n",
        reply.status,
        reply.content_type,
        reply.body.len()
    );
    // erro de escrita aparece no cliente, que é quem o teste confere
    let _ = stream.write_all(head.as_bytes()).await;
    if method != "HEAD" {
        let _ = stream.write_all(&reply.body).await;
    }
    let _ = stream.shutdown().await;
}

fn destination() -> RemoteId {
    remote_destination_id("https://hub.example.com", "account-a").expect("valid remote destination")
}

fn right_answers(begun: &BegunKey) -> Vec<String> {
    let all: Vec<&str> = begun.phrase.split_whitespace().collect();
    begun.positions.iter().map(|p| all[p - 1].to_string()).collect()
}

/// Primeiro uso num aparelho: gera a frase, confirma as palavras e devolve o keyring e a frase.
async fn new_key(hub: &Hub, device: &Setup) -> (Keyring, String) {
    let keyring: Keyring = Arc::new(Fake::default());
    let flow = Arc::new(KeyFlow::default());
    let dest = destination();
    let begun = key_remote::begin(
        Arc::clone(&flow),
        Arc::clone(&keyring),
        &device.data,
        &dest,
        Deadlines::DEFAULT,
        hub.open(TOKEN),
    )
    .await
    .expect("begin");
    let answers = right_answers(&begun);
    key_remote::confirm(flow, Arc::clone(&keyring), &device.data, &dest, answers, Deadlines::DEFAULT, hub.open(TOKEN))
        .await
        .expect("confirm");
    (keyring, begun.phrase.clone())
}

/// Aparelho um com `count` backups enviados (um manifest cada): banco com um workspace por versão
/// (a partir da segunda), um anexo de 2 MiB e frase nova.
async fn first_device_with_backups(hub: &Hub, count: usize) -> (Setup, String, Vec<u8>) {
    let device = setup("data").await;
    crate::test_support::workspace(&device.db, SECRET_WORKSPACE).await;
    let attachment = b"ANCHOR-ANEXO-EM-CLARO;".repeat(100_000);
    put(&device.data, ATTACHMENT, &attachment);
    let (keyring, phrase) = new_key(hub, &device).await;
    let key = load_required(&*keyring).expect("a key is stored");
    let db_path = device.data.join("anchor.db");
    for round in 0..count {
        if round > 0 {
            crate::test_support::workspace(&device.db, &format!("{SECRET_WORKSPACE} {round}")).await;
        }
        let now = 1_000 + round as u64;
        data_remote::run(&device.db, &device.data, &db_path, &destination(), &key, now, hub.open(TOKEN))
            .await
            .expect("remote backup");
    }
    assert_eq!(hub.store.manifest_ids().len(), count, "premise: one manifest per backup");
    (device, phrase, attachment)
}

/// Aparelho um: banco com um workspace só dele, um anexo de 2 MiB, frase nova e um backup enviado.
async fn first_device_backs_up(hub: &Hub) -> (Setup, String, Vec<u8>) {
    first_device_with_backups(hub, 1).await
}

async fn type_phrase(hub: &Hub, device: &Setup, keyring: &Keyring, phrase: String) -> Result<(), RemoteKeyError> {
    key_remote::restore(
        Arc::new(KeyFlow::default()),
        Arc::clone(keyring),
        &device.data,
        &destination(),
        phrase,
        Deadlines::DEFAULT,
        hub.open(TOKEN),
        || Ok(()),
    )
    .await
}

async fn workspaces(db: &DatabaseConnection) -> Vec<String> {
    db.query_all_raw(Statement::from_string(DbBackend::Sqlite, "SELECT name FROM workspace ORDER BY id".to_owned()))
        .await
        .expect("query workspaces")
        .iter()
        .map(|row| row.try_get::<String>("", "name").expect("name column"))
        .collect()
}

#[tokio::test]
async fn a_backup_sent_over_http_is_restored_on_a_second_device_from_the_phrase() {
    let hub = Hub::start().await;
    let (_first, phrase, attachment) = first_device_backs_up(&hub).await;
    assert_eq!(hub.store.manifest_ids().len(), 1, "the server holds one backup");
    assert!(!hub.received(b"ANCHOR-ANEXO-EM-CLARO"), "the attachment left the device in the clear");
    assert!(!hub.received(SECRET_WORKSPACE.as_bytes()), "the database left the device in the clear");
    assert!(!hub.received(ATTACHMENT.as_bytes()), "the attachment path left the device in the clear");
    assert!(!hub.received(phrase.as_bytes()), "the recovery phrase left the device");

    let second = setup("data").await;
    let db_path = second.data.join("anchor.db");
    // só o segundo aparelho tem este: a restauração substitui o banco, não junta
    crate::test_support::workspace(&second.db, "So do aparelho dois").await;
    assert_eq!(
        workspaces(&second.db).await,
        ["Meu Workspace", "Petrobras", "So do aparelho dois"],
        "premise: the second device lacks the data"
    );
    assert!(!second.data.join(ATTACHMENT).exists(), "premise: the second device lacks the attachment");

    let keyring: Keyring = Arc::new(Fake::default());
    type_phrase(&hub, &second, &keyring, phrase).await.expect("the phrase opens the remote backup");
    let key = load_required(&*keyring).expect("the typed key is stored");
    let listed = data_remote::list(&destination(), &second.data, &key, hub.open(TOKEN)).await.expect("remote list");
    assert_eq!((listed.versions.len(), listed.unreadable), (1, 0));
    let version = listed.versions[0].id;
    data_remote::restore(&destination(), &second.data, &db_path, &key, version, hub.open(TOKEN))
        .await
        .expect("restore prepared");

    second.db.close_by_ref().await.expect("close the live database");
    apply_pending_swap(&second.data, &db_path).expect("apply the swap").expect("a swap was pending");

    let reopened = Database::connect(format!("sqlite://{}?mode=rw", db_path.display())).await.expect("reopen");
    // "Meu Workspace" é a linha que a migration já cria
    assert_eq!(workspaces(&reopened).await, ["Meu Workspace", "Petrobras", SECRET_WORKSPACE]);
    let restored = fs::read(second.data.join(ATTACHMENT)).expect("restored attachment");
    assert!(restored == attachment, "the attachment bytes differ ({} bytes)", restored.len());
}

#[tokio::test]
async fn another_valid_phrase_does_not_open_the_remote_backup_and_stores_nothing() {
    let hub = Hub::start().await;
    let (_first, phrase, _) = first_device_backs_up(&hub).await;
    // uma frase válida de verdade, gerada contra outro servidor, vazio
    let elsewhere = Hub::start().await;
    let (_, other_phrase) = new_key(&elsewhere, &setup("data").await).await;
    assert!(other_phrase != phrase, "premise: the two phrases differ");

    let second = setup("data").await;
    let keyring: Keyring = Arc::new(Fake::default());
    let typed = type_phrase(&hub, &second, &keyring, other_phrase).await;

    assert_eq!(typed, Err(RemoteKeyError::Key(KeyError::WrongPhrase)));
    assert!(matches!(load_required(&*keyring), Err(KeyError::NotConfigured)), "no key was stored");
}

/// Uma frase nova e um banco com um anexo, e o resultado de tentar mandar o primeiro backup
/// com os `PUT` recusados como pedido.
async fn backup_with_refused_puts(hub: &Hub, status: u16, retry_after: Option<u32>) -> Option<BackupError> {
    let device = setup("data").await;
    put(&device.data, ATTACHMENT, b"A");
    let (keyring, _) = new_key(hub, &device).await;
    let key = load_required(&*keyring).expect("a key is stored");
    let db_path = device.data.join("anchor.db");
    hub.refuse_puts(status, retry_after, usize::MAX);
    data_remote::run(&device.db, &device.data, &db_path, &destination(), &key, 1_000, hub.open(TOKEN))
        .await
        .err()
}

#[tokio::test]
async fn a_single_429_with_retry_after_is_retried_and_the_backup_restores() {
    let hub = Hub::start().await;
    hub.refuse_puts(429, Some(0), 1);
    let (_first, phrase, attachment) = first_device_backs_up(&hub).await;

    let puts = hub.puts();
    assert_eq!(puts[0].1, 429, "premise: the first PUT was refused: {puts:?}");
    assert_eq!(puts[1].0, puts[0].0, "the same object was sent again: {puts:?}");
    assert!(puts[1..].iter().all(|(_, status)| *status < 300), "{puts:?}");

    let second = setup("data").await;
    let db_path = second.data.join("anchor.db");
    let keyring: Keyring = Arc::new(Fake::default());
    type_phrase(&hub, &second, &keyring, phrase).await.expect("the phrase opens the remote backup");
    let key = load_required(&*keyring).expect("the typed key is stored");
    let listed = data_remote::list(&destination(), &second.data, &key, hub.open(TOKEN)).await.expect("remote list");
    assert_eq!((listed.versions.len(), listed.unreadable), (1, 0));
    let version = listed.versions[0].id;
    data_remote::restore(&destination(), &second.data, &db_path, &key, version, hub.open(TOKEN))
        .await
        .expect("restore prepared");
    second.db.close_by_ref().await.expect("close the live database");
    apply_pending_swap(&second.data, &db_path).expect("apply the swap").expect("a swap was pending");
    let restored = fs::read(second.data.join(ATTACHMENT)).expect("restored attachment");
    assert!(restored == attachment, "the attachment bytes differ ({} bytes)", restored.len());
}

#[tokio::test]
async fn a_429_without_retry_after_is_not_retried_and_says_unavailable() {
    let hub = Hub::start().await;

    let failed = backup_with_refused_puts(&hub, 429, None).await;

    assert_eq!(failed, Some(BackupError::StoreServiceUnavailable));
    let puts = hub.puts();
    assert_eq!(puts.len(), 1, "{puts:?}");
    assert_eq!(puts[0].1, 429, "{puts:?}");
}

#[tokio::test]
async fn a_429_that_persists_is_repeated_only_once_and_says_unavailable() {
    let hub = Hub::start().await;

    let failed = backup_with_refused_puts(&hub, 429, Some(0)).await;

    assert_eq!(failed, Some(BackupError::StoreServiceUnavailable));
    let puts = hub.puts();
    assert_eq!(puts.len(), 2, "{puts:?}");
    assert_eq!(puts[1], puts[0], "the same object, refused again: {puts:?}");
}

#[tokio::test]
async fn a_429_while_reading_a_manifest_fails_the_list_instead_of_shortening_it() {
    let hub = Hub::start().await;
    let (_first, phrase, _) = first_device_backs_up(&hub).await;
    let second = setup("data").await;
    let keyring: Keyring = Arc::new(Fake::default());
    type_phrase(&hub, &second, &keyring, phrase).await.expect("the phrase opens the remote backup");
    let key = load_required(&*keyring).expect("the typed key is stored");
    let dest = destination();
    let list = || data_remote::list(&dest, &second.data, &key, hub.open(TOKEN));
    let whole = list().await.expect("premise: the list works before the refusal");
    assert_eq!((whole.versions.len(), whole.unreadable), (1, 0));
    hub.refuse("POST /arca/v1/manifests/batch", 429, None, usize::MAX);
    let before = hub.requests().len();

    let listed = list().await;

    let after = hub.requests().split_off(before);
    assert!(
        after.iter().any(|(line, status)| line.starts_with("POST /arca/v1/manifests/batch") && *status == 429),
        "premise: a manifest batch read was refused: {after:?}"
    );
    assert_eq!(listed.map(|l| (l.versions.len(), l.unreadable)), Err(BackupError::StoreServiceUnavailable));
}

#[tokio::test]
async fn a_list_without_cache_batches_heads_and_reads_each_ancestor_in_one_post() {
    let hub = Hub::start().await;
    let device = setup("data").await;
    put(&device.data, ATTACHMENT, b"A");
    let (keyring, _phrase) = new_key(&hub, &device).await;
    let key = load_required(&*keyring).expect("a key is stored");
    let db_path = device.data.join("anchor.db");
    data_remote::run(&device.db, &device.data, &db_path, &destination(), &key, 1_000, hub.open(TOKEN))
        .await
        .expect("first backup");
    for i in 1..3u64 {
        crate::test_support::workspace(&device.db, &format!("v{i}")).await;
        data_remote::run(&device.db, &device.data, &db_path, &destination(), &key, 1_000 + i, hub.open(TOKEN))
            .await
            .expect("next backup");
    }
    let before = hub.requests().len();

    let listed = data_remote::list(&destination(), &device.data, &key, hub.open(TOKEN))
        .await
        .expect("remote list");

    assert_eq!(listed.versions.len(), 3);
    let after: Vec<_> = hub.requests().into_iter().skip(before).collect();
    let posts = after
        .iter()
        .filter(|(line, _)| line.starts_with("POST /arca/v1/manifests/batch"))
        .count();
    // Sem cache: `heads` lê os 3 num lote e `read_versions` descobre e lê cada ancestral em
    // separado (cadeia linear: 1 POST por nível).
    assert_eq!(posts, 3, "one batch for heads and one POST per ancestor level: {after:?}");
    assert!(
        !after.iter().any(|(line, _)| line.starts_with("GET /arca/v1/objects/manifest/")),
        "an ancestor was read one by one: {after:?}"
    );
}

#[tokio::test]
async fn a_list_reads_the_manifests_in_one_batch_post() {
    let hub = Hub::start().await;
    let (_first, phrase, _) = first_device_backs_up(&hub).await;
    let second = setup("data").await;
    let keyring: Keyring = Arc::new(Fake::default());
    type_phrase(&hub, &second, &keyring, phrase).await.expect("the phrase opens the remote backup");
    let key = load_required(&*keyring).expect("the typed key is stored");
    let before = hub.requests().len();

    let listed = data_remote::list(&destination(), &second.data, &key, hub.open(TOKEN))
        .await
        .expect("remote list");

    assert_eq!(listed.versions.len(), 1);
    let after: Vec<_> = hub.requests().into_iter().skip(before).collect();
    let posts = after
        .iter()
        .filter(|(line, _)| line.starts_with("POST /arca/v1/manifests/batch"))
        .count();
    assert_eq!(posts, 1, "the list did not use one batch route: {after:?}");
    assert!(
        !after.iter().any(|(line, _)| line.starts_with("GET /arca/v1/objects/manifest/")),
        "a manifest was read one by one: {after:?}"
    );
}

#[tokio::test]
async fn a_list_through_the_production_tracked_store_with_cache_uses_one_batch() {
    let hub = Hub::start().await;
    let device = setup("data").await;
    put(&device.data, ATTACHMENT, b"A");
    let (keyring, _phrase) = new_key(&hub, &device).await;
    let key = load_required(&*keyring).expect("a key is stored");
    let db_path = device.data.join("anchor.db");
    for i in 0..3u64 {
        if i > 0 {
            crate::test_support::workspace(&device.db, &format!("v{i}")).await;
        }
        data_remote::run(&device.db, &device.data, &db_path, &destination(), &key, 1_000 + i, hub.open(TOKEN))
            .await
            .expect("remote backup");
    }
    let operations = Operations::default();
    let guard = operations.begin(OperationKind::Restore);
    let operation = guard.operation();
    let open_shared = hub.open(TOKEN);
    let cache = device.data.join("cache-lote");
    let folders = super::manifest_cache::Folders::cached(&device.data, Some(&cache));
    let before = hub.requests().len();

    let listed = data_remote::list(&destination(), folders, &key, move |id: &RemoteId| {
        Ok::<_, BackupError>(TrackedStore::new(open_shared(id)?, Arc::clone(&operation)))
    })
    .await
    .expect("remote list");

    assert_eq!(listed.versions.len(), 3);
    let after: Vec<_> = hub.requests().into_iter().skip(before).collect();
    let posts = after
        .iter()
        .filter(|(line, _)| line.starts_with("POST /arca/v1/manifests/batch"))
        .count();
    // Com o cache em disco dos comandos: `heads` baixa os 3 num lote e os ancestrais saem do
    // disco (o aceito é a ponta, não está no caminho dos ancestrais).
    assert_eq!(posts, 1, "one batch for heads; ancestors come from disk: {after:?}");
    assert!(
        !after.iter().any(|(line, _)| line.starts_with("GET /arca/v1/objects/manifest/")),
        "a manifest was read one by one: {after:?}"
    );
    drop(guard);
}

#[tokio::test]
async fn a_list_falls_back_to_get_when_the_batch_route_is_missing() {
    let hub = Hub::start().await;
    let (_first, phrase, _) = first_device_backs_up(&hub).await;
    let second = setup("data").await;
    let keyring: Keyring = Arc::new(Fake::default());
    type_phrase(&hub, &second, &keyring, phrase).await.expect("the phrase opens the remote backup");
    let key = load_required(&*keyring).expect("the typed key is stored");
    hub.refuse("POST /arca/v1/manifests/batch", 404, None, usize::MAX);
    let before = hub.requests().len();

    let listed = data_remote::list(&destination(), &second.data, &key, hub.open(TOKEN))
        .await
        .expect("remote list");

    assert_eq!(listed.versions.len(), 1);
    let after: Vec<_> = hub.requests().into_iter().skip(before).collect();
    assert!(
        after
            .iter()
            .any(|(line, status)| line.starts_with("POST /arca/v1/manifests/batch") && *status == 404),
        "premise: the batch route was refused: {after:?}"
    );
    assert!(
        after
            .iter()
            .any(|(line, status)| line.starts_with("GET /arca/v1/objects/manifest/") && *status == 200),
        "the fallback did not read the manifest with GET: {after:?}"
    );
}

#[tokio::test]
async fn the_right_phrase_reads_one_manifest_with_get_not_the_batch() {
    let hub = Hub::start().await;
    let (_first, phrase, _) = first_device_backs_up(&hub).await;
    let second = setup("data").await;
    let keyring: Keyring = Arc::new(Fake::default());
    let before = hub.requests().len();

    type_phrase(&hub, &second, &keyring, phrase)
        .await
        .expect("the phrase opens the remote backup");

    let after: Vec<_> = hub.requests().into_iter().skip(before).collect();
    let gets = after
        .iter()
        .filter(|(line, status)| line.starts_with("GET /arca/v1/objects/manifest/") && *status == 200)
        .count();
    assert_eq!(gets, 1, "the right phrase must read one manifest with a single GET: {after:?}");
    assert!(
        !after.iter().any(|(line, _)| line.starts_with("POST /arca/v1/manifests/batch")),
        "the phrase check used the batch route: {after:?}"
    );
}

#[tokio::test]
async fn the_right_phrase_on_several_backups_still_reads_one_manifest_with_a_single_get() {
    let hub = Hub::start().await;
    let (_first, phrase, _) = first_device_with_backups(&hub, 3).await;
    let second = setup("data").await;
    let keyring: Keyring = Arc::new(Fake::default());
    let before = hub.requests().len();

    type_phrase(&hub, &second, &keyring, phrase)
        .await
        .expect("the phrase opens the remote backup");

    let after: Vec<_> = hub.requests().into_iter().skip(before).collect();
    let gets = after
        .iter()
        .filter(|(line, status)| line.starts_with("GET /arca/v1/objects/manifest/") && *status == 200)
        .count();
    assert_eq!(gets, 1, "the right phrase must read one manifest with a single GET: {after:?}");
    assert!(
        !after.iter().any(|(line, _)| line.starts_with("POST /arca/v1/manifests/batch")),
        "the right phrase must not use the batch route: {after:?}"
    );
}

#[tokio::test]
async fn a_wrong_phrase_on_a_single_manifest_reads_it_with_get_not_the_batch() {
    let hub = Hub::start().await;
    let (_first, _phrase, _) = first_device_backs_up(&hub).await;
    let elsewhere = Hub::start().await;
    let (_, wrong_phrase) = new_key(&elsewhere, &setup("data").await).await;
    let second = setup("data").await;
    let keyring: Keyring = Arc::new(Fake::default());
    let before = hub.requests().len();

    let typed = type_phrase(&hub, &second, &keyring, wrong_phrase).await;

    assert_eq!(typed, Err(RemoteKeyError::Key(KeyError::WrongPhrase)));
    let after: Vec<_> = hub.requests().into_iter().skip(before).collect();
    let gets = after
        .iter()
        .filter(|(line, status)| line.starts_with("GET /arca/v1/objects/manifest/") && *status == 200)
        .count();
    assert_eq!(gets, 1, "the only manifest was read with GET: {after:?}");
    assert!(
        !after.iter().any(|(line, _)| line.starts_with("POST /arca/v1/manifests/batch")),
        "there was no second manifest to batch: {after:?}"
    );
}

#[tokio::test]
async fn a_wrong_phrase_on_several_backups_reads_one_get_and_the_rest_in_one_batch() {
    let hub = Hub::start().await;
    let (_first, _phrase, _) = first_device_with_backups(&hub, 3).await;
    let elsewhere = Hub::start().await;
    let (_, wrong_phrase) = new_key(&elsewhere, &setup("data").await).await;
    let second = setup("data").await;
    let keyring: Keyring = Arc::new(Fake::default());
    let before = hub.requests().len();

    let typed = type_phrase(&hub, &second, &keyring, wrong_phrase).await;

    assert_eq!(typed, Err(RemoteKeyError::Key(KeyError::WrongPhrase)));
    let after: Vec<_> = hub.requests().into_iter().skip(before).collect();
    let gets = after
        .iter()
        .filter(|(line, status)| line.starts_with("GET /arca/v1/objects/manifest/") && *status == 200)
        .count();
    let batches: Vec<_> = after
        .iter()
        .filter(|(line, _)| line.starts_with("POST /arca/v1/manifests/batch"))
        .collect();
    assert_eq!(gets, 1, "only the first manifest is read with GET: {after:?}");
    assert_eq!(batches.len(), 1, "the other two manifests go in one batch: {after:?}");
    assert_eq!(batches[0].1, 200, "the batch succeeded: {after:?}");
}

#[tokio::test]
async fn a_wrong_phrase_falls_back_to_get_when_the_batch_route_is_missing() {
    let hub = Hub::start().await;
    let (_first, _phrase, _) = first_device_with_backups(&hub, 3).await;
    let elsewhere = Hub::start().await;
    let (_, wrong_phrase) = new_key(&elsewhere, &setup("data").await).await;
    let second = setup("data").await;
    let keyring: Keyring = Arc::new(Fake::default());
    hub.refuse("POST /arca/v1/manifests/batch", 404, None, usize::MAX);
    let before = hub.requests().len();

    let typed = type_phrase(&hub, &second, &keyring, wrong_phrase).await;

    assert_eq!(typed, Err(RemoteKeyError::Key(KeyError::WrongPhrase)));
    let after: Vec<_> = hub.requests().into_iter().skip(before).collect();
    assert!(
        after
            .iter()
            .any(|(line, status)| line.starts_with("POST /arca/v1/manifests/batch") && *status == 404),
        "premise: the batch route was refused: {after:?}"
    );
    let gets = after
        .iter()
        .filter(|(line, status)| line.starts_with("GET /arca/v1/objects/manifest/") && *status == 200)
        .count();
    assert_eq!(gets, 3, "the first GET plus the two fallback GETs: {after:?}");
}

#[tokio::test]
async fn a_refused_batch_makes_a_wrong_phrase_check_unreadable_instead_of_guessing() {
    let hub = Hub::start().await;
    let (_first, _phrase, _) = first_device_with_backups(&hub, 3).await;
    let elsewhere = Hub::start().await;
    let (_, wrong_phrase) = new_key(&elsewhere, &setup("data").await).await;
    let second = setup("data").await;
    let keyring: Keyring = Arc::new(Fake::default());
    hub.refuse("POST /arca/v1/manifests/batch", 429, None, usize::MAX);
    let before = hub.requests().len();

    let typed = type_phrase(&hub, &second, &keyring, wrong_phrase).await;

    assert_eq!(typed, Err(RemoteKeyError::Key(KeyError::RemoteUnreadable)));
    let after: Vec<_> = hub.requests().into_iter().skip(before).collect();
    assert!(
        after
            .iter()
            .any(|(line, status)| line.starts_with("POST /arca/v1/manifests/batch") && *status == 429),
        "premise: the batch was refused: {after:?}"
    );
}

#[tokio::test]
async fn a_410_for_a_deleted_account_says_access_denied() {
    let hub = Hub::start().await;

    let failed = backup_with_refused_puts(&hub, 410, None).await;

    let puts = hub.puts();
    assert_eq!(puts.len(), 1, "premise: the server was asked once: {puts:?}");
    assert_eq!(puts[0].1, 410, "{puts:?}");
    assert_eq!(failed, Some(BackupError::StoreAccessDenied));
}

#[tokio::test]
async fn a_refused_token_fails_the_backup_with_access_denied_before_sending_anything() {
    let hub = Hub::start().await;
    let device = setup("data").await;
    put(&device.data, ATTACHMENT, b"A");
    let db_path = device.data.join("anchor.db");

    let made = data_remote::run(
        &device.db,
        &device.data,
        &db_path,
        &destination(),
        &super::tests::key(),
        1_000,
        hub.open("token-errado"),
    )
    .await;

    assert_eq!(made.err(), Some(BackupError::StoreAccessDenied));
    // a listagem e a única repetição depois do `401`: parou antes de mandar qualquer objeto
    let requests = hub.requests();
    assert_eq!(requests.len(), 2, "{requests:?}");
    for (line, status) in &requests {
        assert!(line.starts_with("GET /arca/v1/objects?kind=manifest"), "{requests:?}");
        assert_eq!(*status, 401, "{requests:?}");
    }
    let state = state_path_for(&device.data, &DestinationId::Remote(destination()));
    assert!(!state.exists(), "no remote state was written");
}
