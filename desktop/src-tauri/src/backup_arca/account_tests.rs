//! Testes da conta remota do backup contra portal FALSO em loopback (o portal do arven não existe).
//! O keyring é um fake em memória; o navegador é uma closure do teste que chama o callback do
//! loopback. O que não provam: portal real, navegador real, TLS e keyring do sistema.

use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use rand::{rngs::OsRng, RngCore};

use super::account::{self, CredentialStores, DisconnectOutcome, RemoteAccount};
use super::config::{self, BackupConfig, DEVICE_FILE};
use super::destination::{service_destination, RemoteId};
use super::key::{KeyError, SecretStore};
use super::portal::Portal;
use super::portal_tests::{response, serve, Reply, Server};
use super::BackupError;

/// UUID v7 minúsculo, a forma do `account_id` do ADR 0011 do arven.
const ACCOUNT_A: &str = "0190b7a2-0000-7000-8000-000000000001";
const ACCOUNT_B: &str = "0190b7a2-0000-7000-8000-000000000002";
const WAIT: Duration = Duration::from_secs(5);

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("anchor_account_test_{:08x}", OsRng.next_u32()));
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

#[derive(Default)]
struct Ring {
    entries: Mutex<HashMap<String, Vec<u8>>>,
    log: Mutex<Vec<String>>,
    probe_fails: AtomicBool,
    get_fails: AtomicBool,
    write_fails: AtomicBool,
    delete_fails: AtomicBool,
    block_config_on_get: Mutex<Option<PathBuf>>,
}

impl Ring {
    fn new() -> Arc<Ring> {
        Arc::new(Ring::default())
    }

    fn entry(id: &RemoteId) -> String {
        format!("backup-remote-v1/{}", id.as_str())
    }

    fn get(&self, id: &RemoteId) -> Option<Vec<u8>> {
        self.entries.lock().expect("lock entries").get(&Self::entry(id)).cloned()
    }

    fn put(&self, id: &RemoteId, secret: &[u8]) {
        self.entries.lock().expect("lock entries").insert(Self::entry(id), secret.to_vec());
    }

    fn log(&self) -> Vec<String> {
        self.log.lock().expect("lock log").clone()
    }

    fn note(&self, entry: String) {
        self.log.lock().expect("lock log").push(entry);
    }
}

struct TestStores {
    ring: Arc<Ring>,
}

impl CredentialStores for TestStores {
    fn probe(&self) -> Result<(), KeyError> {
        self.ring.note("probe".to_owned());
        if self.ring.probe_fails.load(Ordering::SeqCst) {
            Err(KeyError::KeyringUnavailable)
        } else {
            Ok(())
        }
    }

    fn store(&self, id: &RemoteId) -> Arc<dyn SecretStore + Send + Sync> {
        self.ring.note(format!("store {}", id.as_str()));
        Arc::new(Slot { key: Ring::entry(id), ring: Arc::clone(&self.ring) })
    }
}

struct Slot {
    key: String,
    ring: Arc<Ring>,
}

impl SecretStore for Slot {
    fn get_secret(&self) -> Result<Vec<u8>, keyring::Error> {
        self.ring.note(format!("get {}", self.key));
        if self.ring.get_fails.load(Ordering::SeqCst) {
            return Err(keyring::Error::NoStorageAccess(Box::new(std::io::Error::other("locked"))));
        }
        let value = self.ring.entries.lock().expect("lock entries").get(&self.key).cloned();
        if value.is_some() {
            if let Some(data) = self.ring.block_config_on_get.lock().expect("lock hook").take() {
                let path = data.join(config::CONFIG_FILE);
                fs::remove_file(&path).expect("remove the config for the hook");
                fs::create_dir(&path).expect("block the config path for the hook");
            }
        }
        value.ok_or(keyring::Error::NoEntry)
    }

    fn set_secret(&self, secret: &[u8]) -> Result<(), keyring::Error> {
        self.ring.note(format!("set {}", self.key));
        if self.ring.write_fails.load(Ordering::SeqCst) {
            return Err(keyring::Error::NoStorageAccess(Box::new(std::io::Error::other("read only"))));
        }
        self.ring.entries.lock().expect("lock entries").insert(self.key.clone(), secret.to_vec());
        Ok(())
    }

    fn delete_secret(&self) -> Result<(), keyring::Error> {
        self.ring.note(format!("delete {}", self.key));
        if self.ring.delete_fails.load(Ordering::SeqCst) {
            return Err(keyring::Error::NoStorageAccess(Box::new(std::io::Error::other("read only"))));
        }
        // Como o keyring real: apagar entrada ausente é `NoEntry`.
        match self.ring.entries.lock().expect("lock entries").remove(&self.key) {
            Some(_) => Ok(()),
            None => Err(keyring::Error::NoEntry),
        }
    }
}

fn stores(ring: &Arc<Ring>) -> Arc<dyn CredentialStores> {
    Arc::new(TestStores { ring: Arc::clone(ring) })
}

fn token_body(account: &str, refresh: &str) -> String {
    format!(
        "{{\"access_token\":\"AT-SECRET\",\"expires_in\":3600,\"account_id\":\"{account}\",\"refresh_token\":\"{refresh}\"}}"
    )
}

/// Portal falso: responde à troca do code e ao revoke; o resto é 404.
fn portal_server(token_status: u16, token_body: String, revoke_status: u16) -> Server {
    serve(move |request| {
        if request.line.starts_with("POST /oauth/revoke ") {
            return Reply::Send(response(revoke_status, "", ""));
        }
        if request.line.starts_with("POST /oauth/token ") {
            return Reply::Send(response(token_status, "", &token_body));
        }
        Reply::Send(response(404, "", ""))
    })
}

fn form(body: &str) -> HashMap<String, String> {
    form_urlencoded::parse(body.as_bytes()).map(|(key, value)| (key.into_owned(), value.into_owned())).collect()
}

fn portal_for(server: &Server) -> Arc<Portal> {
    Arc::new(Portal::loopback(&server.origin, WAIT))
}

fn callback_parts(url: &str) -> (String, String) {
    let parsed = reqwest::Url::parse(url).expect("authorize url");
    let pairs: HashMap<String, String> =
        parsed.query_pairs().map(|(key, value)| (key.into_owned(), value.into_owned())).collect();
    (
        pairs.get("redirect_uri").cloned().expect("redirect_uri"),
        pairs.get("state").cloned().expect("state"),
    )
}

/// Manda um GET de volta para o loopback do app, numa thread (o login só aceita a conexão depois
/// de abrir o navegador).
fn send_callback(redirect_uri: &str, query: String) {
    let parsed = reqwest::Url::parse(redirect_uri).expect("redirect url");
    let host = parsed.host_str().expect("host").to_owned();
    let port = parsed.port().expect("port");
    let path = format!("{}?{query}", parsed.path());
    thread::spawn(move || {
        if let Ok(mut stream) = TcpStream::connect((host.as_str(), port)) {
            let _ = stream.set_read_timeout(Some(WAIT));
            let request = format!("GET {path} HTTP/1.1\r\nHost: {host}:{port}\r\nConnection: close\r\n\r\n");
            let _ = stream.write_all(request.as_bytes());
            let mut answer = [0u8; 1024];
            let _ = stream.read(&mut answer);
        }
    });
}

fn approving_browser() -> Box<dyn FnOnce(&str) -> Result<(), ()> + Send> {
    Box::new(|url: &str| {
        let (redirect, state) = callback_parts(url);
        send_callback(&redirect, format!("code=CODE-1&state={state}"));
        Ok(())
    })
}

fn denying_browser() -> Box<dyn FnOnce(&str) -> Result<(), ()> + Send> {
    Box::new(|url: &str| {
        let (redirect, state) = callback_parts(url);
        send_callback(&redirect, format!("error=access_denied&state={state}"));
        Ok(())
    })
}

struct BrowserSaw {
    url: String,
    device_file: Option<Vec<u8>>,
}

fn recording_browser(data_dir: PathBuf, seen: Sender<BrowserSaw>) -> Box<dyn FnOnce(&str) -> Result<(), ()> + Send> {
    Box::new(move |url: &str| {
        let device_file = fs::read(data_dir.join(DEVICE_FILE)).ok();
        let _ = seen.send(BrowserSaw { url: url.to_owned(), device_file });
        let (redirect, state) = callback_parts(url);
        send_callback(&redirect, format!("code=CODE-1&state={state}"));
        Ok(())
    })
}

fn put_remote(data: &Path, ring: &Ring, account: &str, credential: &str) -> RemoteId {
    let config = BackupConfig::remote(account).expect("remote config");
    config::save(data, &config).expect("save remote config");
    let id = service_destination(account).expect("destination id");
    ring.put(&id, credential.as_bytes());
    id
}

async fn run_connect(
    server: &Server,
    data: &Path,
    ring: &Arc<Ring>,
    browser: Box<dyn FnOnce(&str) -> Result<(), ()> + Send>,
) -> Result<(), BackupError> {
    let (_tx, rx) = tokio::sync::watch::channel(false);
    account::connect(portal_for(server), data.to_path_buf(), stores(ring), browser, WAIT, rx).await
}

/// Um marcador de troca preparada válido (`pending_swap` = true), com o `db_path` absoluto da
/// plataforma: `/tmp/anchor.db` não é absoluto no Windows e viraria `SwapMarkerUnreadable`.
fn write_pending_swap(data: &Path) {
    let swap = data.join("anchor-backup-swap-v1");
    fs::create_dir_all(&swap).expect("create the swap dir");
    let db_path = data.join("anchor.db").to_string_lossy().into_owned();
    let marker = serde_json::json!({
        "version": 2,
        "destination": "local",
        "restored_id": "00".repeat(32),
        "db_sha256": "00".repeat(32),
        "db_path": db_path,
        "expected_state": null,
        "state_after": null,
        "asset_attachments": null,
        "thesis_attachments": null,
    });
    fs::write(swap.join("pending.json"), serde_json::to_vec(&marker).expect("serialize the marker"))
        .expect("write the pending marker");
}

#[tokio::test]
async fn connect_is_refused_while_a_restore_is_prepared() {
    let dir = TempDir::new();
    let ring = Ring::new();
    let server = portal_server(200, token_body(ACCOUNT_A, "RT-1"), 200);
    let local = BackupConfig::local(
        std::env::temp_dir().join("anchor-account-local").to_string_lossy().as_ref(),
    )
    .expect("build local config");
    config::save(dir.path(), &local).expect("save a local config");
    write_pending_swap(dir.path());
    let opened = Arc::new(AtomicBool::new(false));
    let saw = Arc::clone(&opened);
    let browser: Box<dyn FnOnce(&str) -> Result<(), ()> + Send> = Box::new(move |_: &str| {
        saw.store(true, Ordering::SeqCst);
        Err(())
    });

    let result = run_connect(&server, dir.path(), &ring, browser).await;

    assert_eq!(result, Err(BackupError::SwapPending));
    assert!(!opened.load(Ordering::SeqCst), "the browser must not open before the pending check");
    assert!(!dir.path().join(DEVICE_FILE).exists(), "no device id is created on refusal");
    assert!(ring.entries.lock().expect("lock entries").is_empty(), "no credential is stored");
    assert_eq!(config::load(dir.path()), Ok(Some(local)), "the previous local config stays");
    assert!(server.requests().is_empty(), "no request reaches the portal");
}

#[tokio::test]
async fn a_restore_prepared_during_login_is_refused_without_saving_the_connection() {
    let dir = TempDir::new();
    let ring = Ring::new();
    let local = BackupConfig::local(
        std::env::temp_dir().join("anchor-account-local").to_string_lossy().as_ref(),
    )
    .expect("build local config");
    config::save(dir.path(), &local).expect("save a local config");
    let server = portal_server(200, token_body(ACCOUNT_A, "RT-2"), 200);
    let data = dir.path().to_path_buf();
    let browser: Box<dyn FnOnce(&str) -> Result<(), ()> + Send> = Box::new(move |url: &str| {
        write_pending_swap(&data);
        let (redirect, state) = callback_parts(url);
        send_callback(&redirect, format!("code=CODE-1&state={state}"));
        Ok(())
    });

    let result = run_connect(&server, dir.path(), &ring, browser).await;

    assert_eq!(result, Err(BackupError::SwapPending));
    assert_eq!(config::load(dir.path()), Ok(Some(local)), "the config must not become remote");
    assert!(ring.entries.lock().expect("lock entries").is_empty(), "the new credential is deleted");
    let requests = server.requests();
    assert_eq!(requests.len(), 2, "exchange then revoke");
    assert_eq!(requests[0].line, "POST /oauth/token HTTP/1.1");
    assert_eq!(requests[1].line, "POST /oauth/revoke HTTP/1.1");
    assert_eq!(form(&requests[1].body)["token"], "RT-2");
}

async fn run_disconnect(origin: &str, data: &Path, ring: &Arc<Ring>) -> Result<DisconnectOutcome, BackupError> {
    let portal = Arc::new(Portal::loopback(origin, WAIT));
    account::disconnect(move || Ok(Arc::clone(&portal)), data.to_path_buf(), stores(ring)).await
}

#[test]
fn the_remote_account_keeps_a_single_portal() {
    let state = RemoteAccount::default();
    let first = state.portal().expect("the production portal builds");
    let second = state.portal().expect("the second call reuses it");
    assert!(Arc::ptr_eq(&first, &second));
}

#[test]
fn the_remote_account_keeps_one_hub_per_destination_and_forgets_it() {
    let state = RemoteAccount::default();
    let a = service_destination(ACCOUNT_A).expect("destination id");
    let b = service_destination(ACCOUNT_B).expect("destination id");
    let first = state.hub(&a).expect("the production hub builds");
    let again = state.hub(&a).expect("the second call reuses it");
    assert!(Arc::ptr_eq(first.inner(), again.inner()), "same destination reuses the cached hub");
    let other = state.hub(&b).expect("another destination builds another hub");
    assert!(!Arc::ptr_eq(first.inner(), other.inner()), "another destination has its own hub");
    let back = state.hub(&a).expect("switching back builds a new hub");
    assert!(!Arc::ptr_eq(first.inner(), back.inner()), "only one hub is kept in memory");
    state.forget_hub();
    let fresh = state.hub(&a).expect("after forgetting, a new hub is built");
    assert!(!Arc::ptr_eq(back.inner(), fresh.inner()), "forget_hub drops the cached hub");
}

#[tokio::test]
async fn a_connect_persists_the_device_id_before_login_saves_the_credential_for_the_account_and_then_the_config() {
    let dir = TempDir::new();
    let ring = Ring::new();
    let server = portal_server(200, token_body(ACCOUNT_A, "RT-1"), 200);
    let (seen_tx, seen_rx) = channel();
    let browser = recording_browser(dir.path().to_path_buf(), seen_tx);

    let result = run_connect(&server, dir.path(), &ring, browser).await;
    assert_eq!(result, Ok(()));
    let saw = seen_rx.recv_timeout(WAIT).expect("browser opened");
    let parsed = reqwest::Url::parse(&saw.url).expect("authorize url");
    let device_param = parsed.query_pairs().find(|(key, _)| key == "device_id").expect("device_id").1.into_owned();
    let device_bytes = saw.device_file.expect("the device file existed before the browser opened");
    let device_json: serde_json::Value = serde_json::from_slice(&device_bytes).expect("device file json");
    assert_eq!(device_json["device_id"], device_param.as_str(), "the persisted id went to authorize");
    assert_eq!(config::load(dir.path()), Ok(Some(BackupConfig::remote(ACCOUNT_A).expect("remote config"))));
    let id = service_destination(ACCOUNT_A).expect("destination id");
    assert_eq!(ring.get(&id), Some(b"RT-1".to_vec()));
    let log = ring.log();
    assert_eq!(log.iter().filter(|entry| entry.starts_with("probe")).count(), 1);
    assert_eq!(log.iter().filter(|entry| entry.starts_with("set ")).count(), 1);
    let probe_at = log.iter().position(|entry| entry == "probe").expect("probe ran");
    let set_at = log.iter().position(|entry| entry.starts_with("set ")).expect("credential saved");
    assert!(probe_at < set_at, "the keyring is probed before the credential is saved: {log:?}");
}

#[tokio::test]
async fn the_keyring_is_probed_before_the_browser_opens() {
    let dir = TempDir::new();
    let ring = Ring::new();
    ring.probe_fails.store(true, Ordering::SeqCst);
    let server = portal_server(200, token_body(ACCOUNT_A, "RT-1"), 200);
    let opened = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&opened);
    let browser: Box<dyn FnOnce(&str) -> Result<(), ()> + Send> = Box::new(move |_: &str| {
        flag.store(true, Ordering::SeqCst);
        Err(())
    });

    let result = run_connect(&server, dir.path(), &ring, browser).await;
    assert_eq!(result, Err(BackupError::AccountKeyringUnavailable));
    assert!(!opened.load(Ordering::SeqCst), "the browser must not open without a usable keyring");
    assert!(!dir.path().join(DEVICE_FILE).exists(), "no device id is created before the keyring works");
    assert!(server.requests().is_empty());
    assert_eq!(ring.log(), vec!["probe".to_owned()]);
}

#[tokio::test]
async fn login_failures_map_to_stable_codes_and_save_nothing() {
    let cases: [(&str, u16, String, BackupError); 6] = [
        ("access_denied", 200, token_body(ACCOUNT_A, "RT-1"), BackupError::AccountDenied),
        ("device_limit", 400, r#"{"error":"device_limit"}"#.to_owned(), BackupError::AccountDenied),
        ("no_entitlement", 400, r#"{"error":"no_entitlement"}"#.to_owned(), BackupError::AccountDenied),
        ("invalid_grant", 400, r#"{"error":"invalid_grant"}"#.to_owned(), BackupError::AccountRejected),
        ("service_unavailable", 503, "x".to_owned(), BackupError::AccountServiceUnavailable),
        ("bad_response", 200, r#"{"access_token":"AT"}"#.to_owned(), BackupError::AccountExchangeInvalid),
    ];
    let mut wrong = Vec::new();
    for (name, status, body, expected) in cases {
        let dir = TempDir::new();
        let ring = Ring::new();
        let server = portal_server(status, body, 200);
        let browser: Box<dyn FnOnce(&str) -> Result<(), ()> + Send> =
            if name == "access_denied" { denying_browser() } else { approving_browser() };
        let result = run_connect(&server, dir.path(), &ring, browser).await;
        if result != Err(expected.clone()) {
            wrong.push(format!("{name}: got {result:?}, expected {expected:?}"));
        }
        if config::load(dir.path()).unwrap_or(None).is_some() {
            wrong.push(format!("{name}: saved a config"));
        }
        if !ring.entries.lock().expect("lock entries").is_empty() {
            wrong.push(format!("{name}: saved a credential"));
        }
        if !dir.path().join(DEVICE_FILE).is_file() {
            wrong.push(format!("{name}: the device id was not persisted before login"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[tokio::test]
async fn a_refused_credential_write_saves_no_config_and_revokes_the_grant() {
    let dir = TempDir::new();
    let ring = Ring::new();
    ring.write_fails.store(true, Ordering::SeqCst);
    let server = portal_server(200, token_body(ACCOUNT_A, "RT-1"), 200);

    let result = run_connect(&server, dir.path(), &ring, approving_browser()).await;
    assert_eq!(result, Err(BackupError::AccountKeyringUnavailable));
    assert_eq!(config::load(dir.path()), Ok(None));
    let id = service_destination(ACCOUNT_A).expect("destination id");
    assert_eq!(ring.get(&id), None);
    assert!(ring.log().iter().any(|entry| entry.starts_with("set ")), "the write was attempted");
    let requests = server.requests();
    assert_eq!(requests.len(), 2, "token exchange then revoke");
    assert_eq!(requests[1].line, "POST /oauth/revoke HTTP/1.1");
    assert_eq!(form(&requests[1].body)["token"], "RT-1");
}

#[tokio::test]
async fn a_failed_config_save_deletes_and_revokes_the_new_credential() {
    let dir = TempDir::new();
    let ring = Ring::new();
    let server = portal_server(200, token_body(ACCOUNT_A, "RT-1"), 200);
    let data = dir.path().to_path_buf();
    let browser: Box<dyn FnOnce(&str) -> Result<(), ()> + Send> = Box::new(move |url: &str| {
        fs::create_dir(data.join(config::CONFIG_FILE)).expect("block the config path");
        let (redirect, state) = callback_parts(url);
        send_callback(&redirect, format!("code=CODE-1&state={state}"));
        Ok(())
    });

    let result = run_connect(&server, dir.path(), &ring, browser).await;
    assert_eq!(result, Err(BackupError::ConfigUnavailable));
    let id = service_destination(ACCOUNT_A).expect("destination id");
    assert_eq!(ring.get(&id), None, "the orphan credential is deleted when the config cannot be saved");
    let requests = server.requests();
    assert_eq!(requests.len(), 2, "token exchange then revoke");
    assert_eq!(requests[1].line, "POST /oauth/revoke HTTP/1.1");
    assert_eq!(form(&requests[1].body)["token"], "RT-1");
    assert!(dir.path().join(config::CONFIG_FILE).is_dir(), "premise: the config path is a directory");
}

#[tokio::test]
async fn a_failed_config_save_on_reconnect_deletes_and_revokes_when_the_config_is_not_readable_anymore() {
    let dir = TempDir::new();
    let ring = Ring::new();
    config::device_id_or_create(dir.path()).expect("device id");
    let id = put_remote(dir.path(), &ring, ACCOUNT_A, "old-cred");
    let server = portal_server(200, token_body(ACCOUNT_A, "RT-2"), 200);
    let data = dir.path().to_path_buf();
    let browser: Box<dyn FnOnce(&str) -> Result<(), ()> + Send> = Box::new(move |url: &str| {
        let config_path = data.join(config::CONFIG_FILE);
        fs::remove_file(&config_path).expect("remove the saved config");
        fs::create_dir(&config_path).expect("block the config path");
        let (redirect, state) = callback_parts(url);
        send_callback(&redirect, format!("code=CODE-1&state={state}"));
        Ok(())
    });

    let result = run_connect(&server, dir.path(), &ring, browser).await;
    assert_eq!(result, Err(BackupError::ConfigUnavailable));
    assert_eq!(ring.get(&id), None, "the new credential is deleted when no config points to it");
    let requests = server.requests();
    assert_eq!(requests.len(), 2, "token exchange then revoke");
    assert_eq!(requests[1].line, "POST /oauth/revoke HTTP/1.1");
    assert_eq!(form(&requests[1].body)["token"], "RT-2");
}

#[cfg(unix)]
#[tokio::test]
async fn a_failed_config_save_on_reconnect_keeps_the_credential_when_the_old_config_survives() {
    use std::os::unix::fs::PermissionsExt;

    let dir = TempDir::new();
    let ring = Ring::new();
    config::device_id_or_create(dir.path()).expect("device id");
    let id = put_remote(dir.path(), &ring, ACCOUNT_A, "old-cred");
    let server = portal_server(200, token_body(ACCOUNT_A, "RT-2"), 200);
    let data = dir.path().to_path_buf();
    let hook_data = data.clone();
    let browser: Box<dyn FnOnce(&str) -> Result<(), ()> + Send> = Box::new(move |url: &str| {
        fs::set_permissions(&hook_data, fs::Permissions::from_mode(0o555)).expect("make data dir read only");
        let (redirect, state) = callback_parts(url);
        send_callback(&redirect, format!("code=CODE-1&state={state}"));
        Ok(())
    });

    let result = run_connect(&server, dir.path(), &ring, browser).await;
    fs::set_permissions(&data, fs::Permissions::from_mode(0o755)).expect("restore data dir permissions");
    assert_eq!(result, Err(BackupError::ConfigUnavailable));
    assert_eq!(config::load(dir.path()), Ok(Some(BackupConfig::remote(ACCOUNT_A).expect("remote config"))));
    assert_eq!(ring.get(&id), Some(b"RT-2".to_vec()), "the same account keeps the replaced credential");
    assert_eq!(server.requests().len(), 1, "nothing is revoked for the same account");
}

#[tokio::test]
async fn a_rejected_callback_is_reported_as_account_rejected() {
    let dir = TempDir::new();
    let ring = Ring::new();
    let server = portal_server(200, token_body(ACCOUNT_A, "RT-1"), 200);
    let browser: Box<dyn FnOnce(&str) -> Result<(), ()> + Send> = Box::new(|url: &str| {
        let (redirect, state) = callback_parts(url);
        send_callback(&redirect, format!("error=server_error&state={state}"));
        Ok(())
    });

    let result = run_connect(&server, dir.path(), &ring, browser).await;
    assert_eq!(result, Err(BackupError::AccountRejected));
    assert_eq!(config::load(dir.path()), Ok(None));
    assert!(ring.entries.lock().expect("lock entries").is_empty());
    assert!(server.requests().is_empty());
}

#[tokio::test]
async fn a_cancel_after_the_portal_issued_the_grant_revokes_it_and_saves_nothing() {
    let dir = TempDir::new();
    let ring = Ring::new();
    let server = portal_server(200, token_body(ACCOUNT_A, "RT-1"), 200);
    let portal = portal_for(&server);
    let device = super::portal_login::DeviceId::parse("0123456789abcdef0123456789abcdef").expect("device id");
    let grant = super::portal_login::login(&portal, &device, approving_browser(), WAIT)
        .await
        .ok()
        .expect("the portal issued the grant");
    let stores = stores(&ring);

    let result = account::store_grant(&portal, dir.path(), stores.as_ref(), None, grant, true).await;
    assert_eq!(result, Err(BackupError::AccountCancelled));
    assert_eq!(config::load(dir.path()), Ok(None));
    assert!(ring.entries.lock().expect("lock entries").is_empty());
    let requests = server.requests();
    assert_eq!(requests.len(), 2, "token exchange then revoke");
    assert_eq!(requests[1].line, "POST /oauth/revoke HTTP/1.1");
    assert_eq!(form(&requests[1].body)["token"], "RT-1");
}

#[tokio::test]
async fn a_failed_config_save_still_revokes_when_deleting_the_local_credential_fails() {
    let dir = TempDir::new();
    let ring = Ring::new();
    ring.delete_fails.store(true, Ordering::SeqCst);
    let server = portal_server(200, token_body(ACCOUNT_A, "RT-1"), 200);
    let data = dir.path().to_path_buf();
    let browser: Box<dyn FnOnce(&str) -> Result<(), ()> + Send> = Box::new(move |url: &str| {
        fs::create_dir(data.join(config::CONFIG_FILE)).expect("block the config path");
        let (redirect, state) = callback_parts(url);
        send_callback(&redirect, format!("code=CODE-1&state={state}"));
        Ok(())
    });

    let result = run_connect(&server, dir.path(), &ring, browser).await;
    assert_eq!(result, Err(BackupError::ConfigUnavailable));
    let requests = server.requests();
    assert_eq!(requests.len(), 2, "the portal revoke is still attempted");
    assert_eq!(requests[1].line, "POST /oauth/revoke HTTP/1.1");
    assert_eq!(form(&requests[1].body)["token"], "RT-1");
}

#[tokio::test]
async fn a_browser_that_cannot_open_is_reported_and_saves_nothing() {
    let dir = TempDir::new();
    let ring = Ring::new();
    let server = portal_server(200, token_body(ACCOUNT_A, "RT-1"), 200);
    let browser: Box<dyn FnOnce(&str) -> Result<(), ()> + Send> = Box::new(|_: &str| Err(()));

    let result = run_connect(&server, dir.path(), &ring, browser).await;
    assert_eq!(result, Err(BackupError::AccountBrowser));
    assert_eq!(config::load(dir.path()), Ok(None));
    assert!(ring.entries.lock().expect("lock entries").is_empty());
    assert!(server.requests().is_empty());
}

#[tokio::test]
async fn a_login_that_times_out_is_reported_and_saves_nothing() {
    let dir = TempDir::new();
    let ring = Ring::new();
    let server = portal_server(200, token_body(ACCOUNT_A, "RT-1"), 200);
    let portal = portal_for(&server);
    let browser: Box<dyn FnOnce(&str) -> Result<(), ()> + Send> = Box::new(|_: &str| Ok(()));
    let (_tx, rx) = tokio::sync::watch::channel(false);
    let result = account::connect(
        portal,
        dir.path().to_path_buf(),
        stores(&ring),
        browser,
        Duration::from_millis(80),
        rx,
    )
    .await;
    assert_eq!(result, Err(BackupError::AccountTimedOut));
    assert_eq!(config::load(dir.path()), Ok(None));
    assert!(ring.entries.lock().expect("lock entries").is_empty());
    assert!(server.requests().is_empty());
}

#[tokio::test]
async fn a_login_into_another_account_revokes_the_unused_credential_and_keeps_the_current_connection() {
    let dir = TempDir::new();
    let ring = Ring::new();
    let existing = config::device_id_or_create(dir.path()).expect("premise: device id");
    let device_before = fs::read(dir.path().join(DEVICE_FILE)).expect("read the device file");
    let id_a = put_remote(dir.path(), &ring, ACCOUNT_A, "old-cred");
    let server = portal_server(200, token_body(ACCOUNT_B, "RT-B"), 200);
    let (seen_tx, seen_rx) = channel();
    let browser = recording_browser(dir.path().to_path_buf(), seen_tx);

    let result = run_connect(&server, dir.path(), &ring, browser).await;
    assert_eq!(result, Err(BackupError::AccountMismatch));
    let saw = seen_rx.recv_timeout(WAIT).expect("browser opened");
    let parsed = reqwest::Url::parse(&saw.url).expect("authorize url");
    let device_param = parsed.query_pairs().find(|(key, _)| key == "device_id").expect("device_id").1.into_owned();
    assert_eq!(device_param, existing.as_str(), "the current device id is reused");
    assert_eq!(fs::read(dir.path().join(DEVICE_FILE)).expect("read the device file"), device_before);
    assert_eq!(config::load(dir.path()), Ok(Some(BackupConfig::remote(ACCOUNT_A).expect("remote config"))));
    assert_eq!(ring.get(&id_a), Some(b"old-cred".to_vec()));
    let id_b = service_destination(ACCOUNT_B).expect("destination id");
    assert_eq!(ring.get(&id_b), None, "the other account's credential was never saved");
    let requests = server.requests();
    assert_eq!(requests.len(), 2, "token exchange then revoke");
    assert_eq!(requests[1].line, "POST /oauth/revoke HTTP/1.1");
    assert_eq!(form(&requests[1].body)["token"], "RT-B");
}

#[tokio::test]
async fn reconnecting_to_the_same_account_reuses_the_device_id_and_replaces_the_credential() {
    let dir = TempDir::new();
    let ring = Ring::new();
    let existing = config::device_id_or_create(dir.path()).expect("premise: device id");
    let device_before = fs::read(dir.path().join(DEVICE_FILE)).expect("read the device file");
    let id_a = put_remote(dir.path(), &ring, ACCOUNT_A, "old-cred");
    let server = portal_server(200, token_body(ACCOUNT_A, "RT-2"), 200);
    let (seen_tx, seen_rx) = channel();
    let browser = recording_browser(dir.path().to_path_buf(), seen_tx);

    assert_eq!(run_connect(&server, dir.path(), &ring, browser).await, Ok(()));
    let saw = seen_rx.recv_timeout(WAIT).expect("browser opened");
    let parsed = reqwest::Url::parse(&saw.url).expect("authorize url");
    let device_param = parsed.query_pairs().find(|(key, _)| key == "device_id").expect("device_id").1.into_owned();
    assert_eq!(device_param, existing.as_str(), "the stored device id is reused");
    assert_eq!(fs::read(dir.path().join(DEVICE_FILE)).expect("read the device file"), device_before);
    assert_eq!(config::load(dir.path()), Ok(Some(BackupConfig::remote(ACCOUNT_A).expect("remote config"))));
    assert_eq!(ring.get(&id_a), Some(b"RT-2".to_vec()));
    let requests = server.requests();
    assert_eq!(requests.len(), 1, "only the exchange; nothing is revoked on reconnect");
    assert!(requests[0].line.starts_with("POST /oauth/token "));
}

#[tokio::test]
async fn cancelling_a_waiting_login_drops_the_slot_and_saves_nothing() {
    let dir = TempDir::new();
    let ring = Ring::new();
    let server = portal_server(200, token_body(ACCOUNT_A, "RT-1"), 200);
    let portal = portal_for(&server);
    let (opened_tx, opened_rx) = channel();
    let browser: Box<dyn FnOnce(&str) -> Result<(), ()> + Send> = Box::new(move |url: &str| {
        let _ = opened_tx.send(url.to_owned());
        Ok(())
    });
    let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
    let first = tokio::spawn(account::connect(
        Arc::clone(&portal),
        dir.path().to_path_buf(),
        stores(&ring),
        browser,
        WAIT * 2,
        cancel_rx,
    ));
    let _url = tokio::task::spawn_blocking(move || opened_rx.recv_timeout(WAIT))
        .await
        .expect("join the receive")
        .expect("browser opened");

    let second_browser: Box<dyn FnOnce(&str) -> Result<(), ()> + Send> = Box::new(|_: &str| Err(()));
    let (_tx2, rx2) = tokio::sync::watch::channel(false);
    let second =
        account::connect(Arc::clone(&portal), dir.path().to_path_buf(), stores(&ring), second_browser, WAIT, rx2).await;
    assert_eq!(second, Err(BackupError::AccountBusy));

    cancel_tx.send(true).expect("send the cancel");
    let first = tokio::time::timeout(WAIT, first).await.expect("cancel returns promptly").expect("join");
    assert_eq!(first, Err(BackupError::AccountCancelled));
    assert_eq!(config::load(dir.path()), Ok(None));
    assert!(ring.entries.lock().expect("lock entries").is_empty());
    assert!(server.requests().is_empty(), "no exchange happened");

    let (_tx3, rx3) = tokio::sync::watch::channel(false);
    let third =
        account::connect(Arc::clone(&portal), dir.path().to_path_buf(), stores(&ring), approving_browser(), WAIT, rx3)
            .await;
    assert_eq!(third, Ok(()), "the login slot was freed by the cancel");
    assert_eq!(config::load(dir.path()), Ok(Some(BackupConfig::remote(ACCOUNT_A).expect("remote config"))));
}

#[test]
fn the_remote_account_state_runs_one_operation_at_a_time_and_cancels_the_login_in_flight() {
    let state = RemoteAccount::default();
    let ticket = state.try_begin().expect("the first ticket");
    assert_eq!(state.try_begin().err(), Some(BackupError::AccountBusy));
    let (sender, receiver) = tokio::sync::watch::channel(false);
    state.attach_cancel(sender);
    assert!(state.cancel_login(), "there was a login channel to cancel");
    assert!(*receiver.borrow(), "cancel reaches the login channel");
    state.finish_cancel();
    assert!(!state.cancel_login(), "a cancel after finish finds no login channel");
    assert!(*receiver.borrow(), "the old channel keeps its value");
    drop(ticket);
    state.try_begin().expect("the gate is free after the ticket is dropped");
}

#[tokio::test]
async fn disconnect_revokes_the_credential_deletes_it_forgets_the_device_id_and_clears_the_config() {
    let dir = TempDir::new();
    let ring = Ring::new();
    let id = put_remote(dir.path(), &ring, ACCOUNT_A, "RT-1");
    config::device_id_or_create(dir.path()).expect("device id");
    let server = portal_server(200, String::new(), 200);

    let outcome = run_disconnect(&server.origin, dir.path(), &ring).await;
    assert_eq!(outcome, Ok(DisconnectOutcome { revoked: true }));
    assert_eq!(config::load(dir.path()), Ok(None));
    assert_eq!(ring.get(&id), None);
    assert!(!dir.path().join(DEVICE_FILE).exists());
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].line, "POST /oauth/revoke HTTP/1.1");
    assert_eq!(requests[0].header("content-type"), Some("application/x-www-form-urlencoded"));
    assert_eq!(requests[0].header("authorization"), None);
    let sent = form(&requests[0].body);
    let fields: BTreeSet<String> = sent.keys().cloned().collect();
    assert_eq!(fields, ["client_id".to_owned(), "token".to_owned()].into_iter().collect());
    assert_eq!(sent["token"], "RT-1");
    assert_eq!(sent["client_id"], "anchor-desktop");
}

#[tokio::test]
async fn disconnect_without_network_still_removes_local_state_and_reports_not_revoked() {
    let dir = TempDir::new();
    let ring = Ring::new();
    let id = put_remote(dir.path(), &ring, ACCOUNT_A, "RT-1");
    config::device_id_or_create(dir.path()).expect("device id");

    let outcome = run_disconnect("http://127.0.0.1:1", dir.path(), &ring).await;
    assert_eq!(outcome, Ok(DisconnectOutcome { revoked: false }));
    assert_eq!(config::load(dir.path()), Ok(None));
    assert_eq!(ring.get(&id), None);
    assert!(!dir.path().join(DEVICE_FILE).exists());
}

#[tokio::test]
async fn a_refused_revocation_is_reported_but_local_state_is_removed() {
    let dir = TempDir::new();
    let ring = Ring::new();
    let id = put_remote(dir.path(), &ring, ACCOUNT_A, "RT-1");
    config::device_id_or_create(dir.path()).expect("device id");
    let server = portal_server(200, String::new(), 500);

    let outcome = run_disconnect(&server.origin, dir.path(), &ring).await;
    assert_eq!(outcome, Ok(DisconnectOutcome { revoked: false }));
    assert_eq!(config::load(dir.path()), Ok(None));
    assert_eq!(ring.get(&id), None);
    assert!(!dir.path().join(DEVICE_FILE).exists());
    assert_eq!(server.requests().len(), 1);
}

#[tokio::test]
async fn a_failed_credential_delete_keeps_the_config_and_the_device_id() {
    let dir = TempDir::new();
    let ring = Ring::new();
    let id = put_remote(dir.path(), &ring, ACCOUNT_A, "RT-1");
    config::device_id_or_create(dir.path()).expect("device id");
    ring.delete_fails.store(true, Ordering::SeqCst);
    let server = portal_server(200, String::new(), 200);

    let outcome = run_disconnect(&server.origin, dir.path(), &ring).await;
    assert_eq!(outcome, Err(BackupError::AccountKeyringUnavailable));
    assert_eq!(config::load(dir.path()), Ok(Some(BackupConfig::remote(ACCOUNT_A).expect("remote config"))));
    assert_eq!(ring.get(&id), Some(b"RT-1".to_vec()));
    assert!(dir.path().join(DEVICE_FILE).exists());
    assert_eq!(server.requests().len(), 1, "the revoke was still attempted first");
}

#[tokio::test]
async fn a_failed_forget_is_reported_after_deleting_the_credential_and_before_clearing_the_config() {
    let dir = TempDir::new();
    let ring = Ring::new();
    let id = put_remote(dir.path(), &ring, ACCOUNT_A, "RT-1");
    config::device_id_or_create(dir.path()).expect("device id");
    let device_path = dir.path().join(DEVICE_FILE);
    fs::remove_file(&device_path).expect("remove the device file");
    fs::create_dir(&device_path).expect("make a directory at the device path");
    let server = portal_server(200, String::new(), 200);

    let outcome = run_disconnect(&server.origin, dir.path(), &ring).await;
    assert_eq!(outcome, Err(BackupError::DeviceIdUnavailable));
    assert_eq!(ring.get(&id), None, "the credential was deleted before the device id failed");
    assert_eq!(
        config::load(dir.path()),
        Ok(Some(BackupConfig::remote(ACCOUNT_A).expect("remote config"))),
        "the config stays for a retry"
    );
    fs::remove_dir(&device_path).expect("clear the blocked device path");
    let retry = run_disconnect(&server.origin, dir.path(), &ring).await;
    assert_eq!(retry, Ok(DisconnectOutcome { revoked: true }), "nothing was left to revoke on the retry");
    assert_eq!(config::load(dir.path()), Ok(None));
    assert_eq!(server.requests().len(), 1, "the retry had no credential to revoke");
}

#[tokio::test]
async fn disconnect_without_a_remote_account_is_a_no_op() {
    let dir = TempDir::new();
    let ring = Ring::new();
    let local_folder = std::env::temp_dir().join("anchor-account-local").to_string_lossy().into_owned();
    let local = BackupConfig::local(&local_folder).expect("local config");
    config::save(dir.path(), &local).expect("save local config");
    let device = config::device_id_or_create(dir.path()).expect("device id");
    let id = service_destination(ACCOUNT_A).expect("destination id");
    ring.put(&id, b"keep-me");
    let server = portal_server(200, String::new(), 200);

    let outcome = run_disconnect(&server.origin, dir.path(), &ring).await;
    assert_eq!(outcome, Ok(DisconnectOutcome { revoked: true }));
    assert_eq!(config::load(dir.path()), Ok(Some(local)));
    assert_eq!(config::device_id_or_create(dir.path()), Ok(device));
    assert_eq!(ring.get(&id), Some(b"keep-me".to_vec()));
    assert!(server.requests().is_empty());
}

#[tokio::test]
async fn a_malformed_stored_credential_is_not_sent_and_the_disconnect_still_finishes() {
    let dir = TempDir::new();
    let ring = Ring::new();
    let id = put_remote(dir.path(), &ring, ACCOUNT_A, "bad credential with space");
    config::device_id_or_create(dir.path()).expect("device id");
    let server = portal_server(200, String::new(), 200);

    let outcome = run_disconnect(&server.origin, dir.path(), &ring).await;
    assert_eq!(outcome, Ok(DisconnectOutcome { revoked: false }));
    assert_eq!(config::load(dir.path()), Ok(None));
    assert_eq!(ring.get(&id), None);
    assert!(!dir.path().join(DEVICE_FILE).exists());
    assert!(server.requests().is_empty(), "a malformed credential is never sent");
}

#[tokio::test]
async fn disconnect_with_remote_config_and_no_credential_needs_no_portal_and_clears_everything() {
    let dir = TempDir::new();
    let ring = Ring::new();
    let remote = BackupConfig::remote(ACCOUNT_A).expect("remote config");
    config::save(dir.path(), &remote).expect("save remote config");
    config::device_id_or_create(dir.path()).expect("device id");
    let stores: Arc<dyn CredentialStores> = stores(&ring);
    let asked = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&asked);

    let outcome = account::disconnect(
        move || {
            flag.store(true, Ordering::SeqCst);
            Err(BackupError::AccountServiceUnavailable)
        },
        dir.path().to_path_buf(),
        stores,
    )
    .await;
    assert_eq!(outcome, Ok(DisconnectOutcome { revoked: true }));
    assert!(!asked.load(Ordering::SeqCst), "no portal is built when there is no credential to revoke");
    assert_eq!(config::load(dir.path()), Ok(None));
    assert!(!dir.path().join(DEVICE_FILE).exists());
    assert!(ring.log().iter().any(|entry| entry.starts_with("delete ")), "delete was attempted");
}

#[tokio::test]
async fn disconnect_with_a_valid_credential_still_cleans_up_when_the_portal_cannot_be_built() {
    let dir = TempDir::new();
    let ring = Ring::new();
    let id = put_remote(dir.path(), &ring, ACCOUNT_A, "RT-1");
    config::device_id_or_create(dir.path()).expect("device id");
    let stores: Arc<dyn CredentialStores> = stores(&ring);
    let asked = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&asked);

    let outcome = account::disconnect(
        move || {
            flag.store(true, Ordering::SeqCst);
            Err(BackupError::AccountServiceUnavailable)
        },
        dir.path().to_path_buf(),
        stores,
    )
    .await;
    assert_eq!(outcome, Ok(DisconnectOutcome { revoked: false }));
    assert!(asked.load(Ordering::SeqCst), "the portal was tried for the stored credential");
    assert_eq!(config::load(dir.path()), Ok(None));
    assert_eq!(ring.get(&id), None);
    assert!(!dir.path().join(DEVICE_FILE).exists());
}

#[tokio::test]
async fn a_failed_config_clear_is_returned_after_deleting_the_credential_and_forgetting_the_device_id() {
    let dir = TempDir::new();
    let ring = Ring::new();
    let id = put_remote(dir.path(), &ring, ACCOUNT_A, "RT-1");
    config::device_id_or_create(dir.path()).expect("device id");
    *ring.block_config_on_get.lock().expect("lock hook") = Some(dir.path().to_path_buf());
    let server = portal_server(200, String::new(), 200);

    let outcome = run_disconnect(&server.origin, dir.path(), &ring).await;
    assert_eq!(outcome, Err(BackupError::ConfigUnavailable));
    assert_eq!(ring.get(&id), None, "the credential was deleted before the clear failed");
    assert!(!dir.path().join(DEVICE_FILE).exists(), "the device id was forgotten before the clear");
    assert!(dir.path().join(config::CONFIG_FILE).is_dir(), "premise: the clear hit a directory");
    assert_eq!(server.requests().len(), 1, "the revoke was still attempted first");
}

#[tokio::test]
async fn a_credential_that_cannot_be_read_aborts_the_disconnect_without_touching_anything() {
    let dir = TempDir::new();
    let ring = Ring::new();
    let id = put_remote(dir.path(), &ring, ACCOUNT_A, "RT-1");
    config::device_id_or_create(dir.path()).expect("device id");
    ring.get_fails.store(true, Ordering::SeqCst);
    let server = portal_server(200, String::new(), 200);

    let outcome = run_disconnect(&server.origin, dir.path(), &ring).await;
    assert_eq!(outcome, Err(BackupError::AccountKeyringUnavailable));
    assert_eq!(config::load(dir.path()), Ok(Some(BackupConfig::remote(ACCOUNT_A).expect("remote config"))));
    assert_eq!(ring.get(&id), Some(b"RT-1".to_vec()));
    assert!(dir.path().join(DEVICE_FILE).exists());
    assert!(server.requests().is_empty());
}

#[tokio::test]
async fn a_revoke_refuses_a_malformed_credential_without_sending_anything() {
    let server = portal_server(200, String::new(), 200);
    let portal = portal_for(&server);
    assert_eq!(portal.revoke_credential("bad credential").await, Err(super::portal::PortalError::NoCredential));
    assert!(server.requests().is_empty());
}
