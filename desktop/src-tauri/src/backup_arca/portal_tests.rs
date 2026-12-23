//! Testes da renovação do token contra um portal FALSO em loopback (o portal do arven não existe).
//! O que não provam: o portal real, TLS, o keyring do sistema (`CredentialStore`) e o `no_proxy`.

use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use arca_core::object::{ObjectId, ObjectKind};
use arca_core::store::{BlobStore, StoreError};

use super::destination::{remote_destination_id, RemoteId};
use super::key::{SecretStore, KEYRING_USER};
use super::key_tests::Fake;
use super::portal::{
    credential_entry, to_store_error, token_provider, CredentialStore, Portal, PortalError, RefusalCode,
    MAX_CREDENTIAL_BYTES, MAX_RESPONSE_BYTES, PORTAL_TIMEOUT, PROVIDER_DEADLINE,
};
use super::remote::{open_hub, MAX_PROVIDER_DEADLINE};

const SHORT: Duration = Duration::from_millis(300);
const GUARD: Duration = Duration::from_secs(5);

#[derive(Clone)]
pub(super) struct Request {
    pub(super) line: String,
    headers: Vec<(String, String)>,
    pub(super) body: String,
}

impl Request {
    pub(super) fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str())
    }

    fn everything(&self) -> String {
        format!("{} {:?} {}", self.line, self.headers, self.body)
    }
}

pub(super) enum Reply {
    /// Manda os bytes e fecha.
    Send(Vec<u8>),
    /// Manda os bytes (talvez nenhum) e segura a conexão aberta.
    Stall(Vec<u8>),
    /// Manda o cabeçalho e depois um byte do corpo a cada `DRIP_EVERY`, `DRIP_BYTES` vezes.
    Drip,
}

const DRIP_EVERY: Duration = Duration::from_millis(100);
const DRIP_BYTES: usize = 30;

pub(super) struct Server {
    pub(super) origin: String,
    seen: Arc<Mutex<Vec<Request>>>,
}

impl Server {
    pub(super) fn requests(&self) -> Vec<Request> {
        self.seen.lock().expect("lock requests").clone()
    }
}

fn read_request(stream: &mut TcpStream) -> Option<Request> {
    stream.set_read_timeout(Some(GUARD)).ok()?;
    let mut raw = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        if let Some(end) = raw.windows(4).position(|window| window == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&raw[..end]).into_owned();
            let mut lines = head.split("\r\n");
            let line = lines.next()?.to_owned();
            let headers: Vec<(String, String)> = lines
                .filter_map(|header| header.split_once(':'))
                .map(|(key, value)| (key.to_ascii_lowercase(), value.trim().to_owned()))
                .collect();
            let length: usize = headers
                .iter()
                .find(|(key, _)| key == "content-length")
                .and_then(|(_, value)| value.parse().ok())
                .unwrap_or(0);
            if raw.len() >= end + 4 + length {
                let body = String::from_utf8_lossy(&raw[end + 4..end + 4 + length]).into_owned();
                return Some(Request { line, headers, body });
            }
        }
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return None,
            Ok(read) => raw.extend_from_slice(&chunk[..read]),
        }
    }
}

pub(super) fn serve(handler: impl Fn(&Request) -> Reply + Send + 'static) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let origin = format!("http://{}", listener.local_addr().expect("local addr"));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    thread::spawn(move || {
        let mut held = Vec::new();
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let Some(request) = read_request(&mut stream) else { continue };
            log.lock().expect("lock requests").push(request.clone());
            match handler(&request) {
                Reply::Send(bytes) => {
                    let _ = stream.write_all(&bytes);
                }
                Reply::Stall(bytes) => {
                    let _ = stream.write_all(&bytes);
                    held.push(stream);
                }
                Reply::Drip => {
                    let _ = stream.write_all(b"HTTP/1.1 200 X\r\nContent-Length: 100\r\n\r\n");
                    for _ in 0..DRIP_BYTES {
                        thread::sleep(DRIP_EVERY);
                        if stream.write_all(b" ").is_err() {
                            break;
                        }
                    }
                }
            }
        }
    });
    Server { origin, seen }
}

pub(super) fn response(status: u16, extra: &str, body: &str) -> Vec<u8> {
    let length = body.len();
    format!("HTTP/1.1 {status} X\r\n{extra}Content-Length: {length}\r\nConnection: close\r\n\r\n{body}").into_bytes()
}

pub(super) fn answering(status: u16, body: impl Into<String>) -> Server {
    let body = body.into();
    serve(move |_| Reply::Send(response(status, "", &body)))
}

const GOOD: &str = r#"{"access_token":"AT-1","token_type":"Bearer","expires_in":3600}"#;

fn holding(credential: &str) -> Arc<Fake> {
    Arc::new(Fake::with_secret(credential.as_bytes()))
}

async fn renew_at(server: &Server, store: &Arc<Fake>) -> Result<String, PortalError> {
    let portal = Portal::loopback(&server.origin, GUARD);
    tokio::time::timeout(GUARD * 2, portal.renew(Arc::clone(store))).await.expect("renew did not return")
}

fn destination(account: &str) -> RemoteId {
    remote_destination_id("https://hub.example.com", account).expect("valid remote destination")
}

/// Um JSON com exatamente `size` bytes, a partir de um objeto sem o `}` final.
pub(super) fn padded(open_object: &str, size: usize) -> String {
    let frame = format!("{open_object},\"pad\":\"\"}}");
    let body = format!("{open_object},\"pad\":\"{}\"}}", "a".repeat(size - frame.len()));
    assert_eq!(body.len(), size, "premise: the body has the wanted size");
    body
}

#[tokio::test]
async fn a_stored_credential_is_traded_for_a_token_with_the_exact_form_request() {
    let server = answering(200, GOOD);
    let store = holding("cred-1");
    assert_eq!(renew_at(&server, &store).await, Ok("AT-1".to_owned()));
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].line, "POST /oauth/token HTTP/1.1");
    assert_eq!(requests[0].header("content-type"), Some("application/x-www-form-urlencoded"));
    assert_eq!(requests[0].header("authorization"), None);
    assert_eq!(requests[0].body, "grant_type=refresh_token&refresh_token=cred-1&client_id=anchor-desktop");
}

#[tokio::test]
async fn every_call_asks_the_portal_again() {
    let server = answering(200, GOOD);
    let store = holding("cred-1");
    assert_eq!(renew_at(&server, &store).await, Ok("AT-1".to_owned()));
    assert_eq!(renew_at(&server, &store).await, Ok("AT-1".to_owned()));
    assert_eq!(server.requests().len(), 2);
}

#[tokio::test]
async fn form_characters_in_the_credential_are_percent_encoded() {
    let server = answering(200, GOOD);
    let store = holding("a+b&c=d%e");
    assert_eq!(renew_at(&server, &store).await, Ok("AT-1".to_owned()));
    let body = server.requests()[0].body.clone();
    assert!(body.contains("refresh_token=a%2Bb%26c%3Dd%25e&"), "{body}");
}

#[tokio::test]
async fn a_missing_or_malformed_credential_is_never_sent() {
    let server = answering(200, GOOD);
    let mut wrong = Vec::new();
    let cases: Vec<(&str, Fake)> = vec![
        ("absent", Fake::default()),
        ("empty", Fake::with_secret(b"")),
        ("too long", Fake::with_secret("a".repeat(MAX_CREDENTIAL_BYTES + 1).as_bytes())),
        ("space", Fake::with_secret(b"a b")),
        ("newline", Fake::with_secret(b"ab\n")),
        ("non ascii", Fake::with_secret("caf\u{e9}".as_bytes())),
        ("delete char", Fake::with_secret(b"ab\x7f")),
        ("not utf-8", Fake::with_secret(&[0xff, 0xfe])),
    ];
    for (name, fake) in cases {
        let result = renew_at(&server, &Arc::new(fake)).await;
        if result != Err(PortalError::NoCredential) {
            wrong.push(format!("{name}: {result:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
    assert_eq!(server.requests().len(), 0);
    assert_eq!(MAX_CREDENTIAL_BYTES, 1024);
    let at_cap = holding(&"a".repeat(MAX_CREDENTIAL_BYTES));
    assert_eq!(renew_at(&server, &at_cap).await, Ok("AT-1".to_owned()));
    // As duas pontas da faixa ASCII visível.
    assert_eq!(renew_at(&server, &holding("!~")).await, Ok("AT-1".to_owned()));
}

#[tokio::test]
async fn a_keyring_that_cannot_be_read_is_not_a_missing_credential() {
    let server = answering(200, GOOD);
    let error = keyring::Error::NoStorageAccess(Box::new(io::Error::other("locked")));
    let store = Arc::new(Fake::failing_with(error));
    assert_eq!(renew_at(&server, &store).await, Err(PortalError::Keyring));
    assert_eq!(server.requests().len(), 0);
}

struct PanickingStore;

impl SecretStore for PanickingStore {
    fn get_secret(&self) -> Result<Vec<u8>, keyring::Error> {
        panic!("the keyring backend panicked")
    }

    fn set_secret(&self, _secret: &[u8]) -> Result<(), keyring::Error> {
        Ok(())
    }

    fn delete_secret(&self) -> Result<(), keyring::Error> {
        Ok(())
    }
}

#[tokio::test]
async fn a_panic_in_the_keyring_thread_is_a_keyring_error() {
    let server = answering(200, GOOD);
    let portal = Portal::loopback(&server.origin, GUARD);
    assert_eq!(portal.renew(Arc::new(PanickingStore)).await, Err(PortalError::Keyring));
}

#[tokio::test]
async fn each_portal_status_has_its_cause_and_the_credential_stays() {
    let codes = [
        ("invalid_grant", RefusalCode::InvalidGrant),
        ("invalid_request", RefusalCode::InvalidRequest),
        ("invalid_client", RefusalCode::InvalidClient),
        ("account_closed", RefusalCode::AccountClosed),
    ];
    let mut cases: Vec<(u16, String, PortalError)> = Vec::new();
    for status in [400, 401, 403] {
        for (code, refusal) in codes {
            cases.push((status, format!("{{\"error\":\"{code}\"}}"), PortalError::Refused(refusal)));
        }
    }
    let grant = "{\"error\":\"invalid_grant\"}";
    let unavailable: [(u16, &str); 16] = [
        // Códigos que são só da troca do code.
        (400, "{\"error\":\"device_limit\"}"),
        (400, "{\"error\":\"no_entitlement\"}"),
        (403, "<html>blocked</html>"),
        (401, ""),
        (400, "{\"error\":\"rate_limited\"}"),
        (400, "{\"error\":\"invalid_grant_x\"}"),
        (400, "{\"error\":\"INVALID_GRANT\"}"),
        (400, "not json"),
        (429, grant),
        (503, grant),
        (500, grant),
        (404, grant),
        (302, ""),
        (307, ""),
        (201, GOOD),
        (204, ""),
    ];
    cases.extend(unavailable.map(|(status, body)| (status, body.to_owned(), PortalError::Unavailable)));
    let mut wrong = Vec::new();
    for (status, body, expected) in cases {
        let server = answering(status, body.clone());
        let store = holding("cred-1");
        let result = renew_at(&server, &store).await;
        if result != Err(expected) || store.secret() != Some(b"cred-1".to_vec()) || !store.writes().is_empty() {
            wrong.push(format!("{status} {body}: {result:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[tokio::test]
async fn a_success_body_that_cannot_be_used_is_a_bad_response() {
    assert_eq!(MAX_RESPONSE_BYTES, 16 * 1024);
    let at_cap = answering(200, padded("{\"access_token\":\"AT-1\"", MAX_RESPONSE_BYTES));
    assert_eq!(renew_at(&at_cap, &holding("cred-1")).await, Ok("AT-1".to_owned()));
    let mut wrong = Vec::new();
    for body in [
        padded("{\"access_token\":\"AT-1\"", MAX_RESPONSE_BYTES + 1),
        "{\"token_type\":\"Bearer\"}".to_owned(),
        "{\"access_token\":7}".to_owned(),
        "{\"access_token\":\"AT-1\"".to_owned(),
        String::new(),
    ] {
        let server = answering(200, body.clone());
        let result = renew_at(&server, &holding("cred-1")).await;
        if result != Err(PortalError::BadResponse) {
            wrong.push(format!("{} bytes: {result:?}", body.len()));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[tokio::test]
async fn the_body_cap_holds_without_a_content_length() {
    let big = padded("{\"access_token\":\"AT-1\"", MAX_RESPONSE_BYTES + 1);
    let server = serve(move |_| Reply::Send(format!("HTTP/1.1 200 X\r\nConnection: close\r\n\r\n{big}").into_bytes()));
    assert_eq!(renew_at(&server, &holding("cred-1")).await, Err(PortalError::BadResponse));
}

#[tokio::test]
async fn the_body_cap_holds_for_error_bodies_too() {
    let open = "{\"error\":\"invalid_grant\"";
    let at_cap = answering(400, padded(open, MAX_RESPONSE_BYTES));
    let refused = Err(PortalError::Refused(RefusalCode::InvalidGrant));
    assert_eq!(renew_at(&at_cap, &holding("cred-1")).await, refused);
    let above = answering(400, padded(open, MAX_RESPONSE_BYTES + 1));
    assert_eq!(renew_at(&above, &holding("cred-1")).await, Err(PortalError::Unavailable));
}

fn rotating(access: &str, refresh: &str) -> String {
    format!("{{\"access_token\":{access},\"refresh_token\":\"{refresh}\"}}")
}

#[tokio::test]
async fn a_new_refresh_token_is_stored_and_used_on_the_next_call() {
    let server = serve(|request| {
        let next = if request.body.contains("refresh_token=cred-1&") { "cred-2" } else { "cred-3" };
        Reply::Send(response(200, "", &rotating("\"AT-1\"", next)))
    });
    let store = holding("cred-1");
    assert_eq!(renew_at(&server, &store).await, Ok("AT-1".to_owned()));
    assert_eq!(store.writes(), vec![b"cred-2".to_vec()]);
    assert_eq!(renew_at(&server, &store).await, Ok("AT-1".to_owned()));
    assert!(server.requests()[1].body.contains("refresh_token=cred-2&"));
}

#[tokio::test]
async fn a_new_refresh_token_that_cannot_be_stored_fails_the_call() {
    let server = answering(200, rotating("\"AT-1\"", "cred-2"));
    let store = Arc::new(Fake { write_fails: true, ..Fake::with_secret(b"cred-1") });
    assert_eq!(renew_at(&server, &store).await, Err(PortalError::Keyring));
    assert_eq!(store.secret(), Some(b"cred-1".to_vec()));
}

#[tokio::test]
async fn an_absent_or_repeated_refresh_token_writes_nothing() {
    let mut wrong = Vec::new();
    for body in [
        GOOD.to_owned(),
        rotating("\"AT-1\"", "cred-1"),
        "{\"access_token\":\"AT-1\",\"refresh_token\":null}".to_owned(),
    ] {
        let store = holding("cred-1");
        let result = renew_at(&answering(200, body.clone()), &store).await;
        if result != Ok("AT-1".to_owned()) || !store.writes().is_empty() {
            wrong.push(format!("{body}: {result:?}, {} writes", store.writes().len()));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[tokio::test]
async fn a_malformed_new_refresh_token_is_never_stored() {
    let long = "a".repeat(MAX_CREDENTIAL_BYTES + 1);
    let mut wrong = Vec::new();
    for refresh in ["", "a b", long.as_str()] {
        let store = holding("cred-1");
        let result = renew_at(&answering(200, rotating("\"AT-1\"", refresh)), &store).await;
        if result != Err(PortalError::BadResponse) || !store.writes().is_empty() {
            wrong.push(format!("{} bytes: {result:?}", refresh.len()));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[tokio::test]
async fn a_new_refresh_token_is_kept_even_when_the_access_token_is_missing() {
    let mut wrong = Vec::new();
    for body in ["{\"refresh_token\":\"cred-2\"}", "{\"access_token\":7,\"refresh_token\":\"cred-2\"}"] {
        let store = holding("cred-1");
        let result = renew_at(&answering(200, body), &store).await;
        if result != Err(PortalError::BadResponse) || store.secret() != Some(b"cred-2".to_vec()) {
            wrong.push(format!("{body}: {result:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[tokio::test]
async fn a_credential_that_changed_during_the_request_is_not_overwritten() {
    let mut wrong = Vec::new();
    for meanwhile in [Some(b"cred-from-a-new-login".to_vec()), None] {
        let store = holding("cred-1");
        let other = Arc::clone(&store);
        let written = meanwhile.clone();
        let server = serve(move |_| {
            *other.secret.lock().expect("lock secret") = written.clone();
            Reply::Send(response(200, "", &rotating("\"AT-1\"", "cred-2")))
        });
        let result = renew_at(&server, &store).await;
        if result != Ok("AT-1".to_owned()) || store.secret() != meanwhile || !store.writes().is_empty() {
            wrong.push(format!("{meanwhile:?}: {result:?}, {:?}", store.secret()));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[tokio::test]
async fn a_portal_that_goes_quiet_runs_into_the_total_timeout() {
    let mut wrong = Vec::new();
    for partial in ["", "HTTP/1.1 200 X\r\nContent-Length: 100\r\n\r\n{\"a"] {
        let server = serve(move |_| Reply::Stall(partial.as_bytes().to_vec()));
        let portal = Portal::loopback(&server.origin, SHORT);
        let result = tokio::time::timeout(GUARD, portal.renew(holding("cred-1"))).await;
        if !matches!(result, Ok(Err(PortalError::Timeout))) {
            wrong.push(format!("{partial:?}: {result:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[tokio::test]
async fn the_timeout_is_for_the_whole_request_not_for_each_quiet_stretch() {
    let server = serve(|_| Reply::Drip);
    let portal = Portal::loopback(&server.origin, SHORT);
    assert!(DRIP_EVERY < SHORT && SHORT < DRIP_EVERY * DRIP_BYTES as u32, "premise: the drip outlasts the timeout");
    let result = tokio::time::timeout(GUARD, portal.renew(holding("cred-1"))).await;
    assert!(matches!(result, Ok(Err(PortalError::Timeout))), "{result:?}");
}

#[tokio::test]
async fn a_connection_cut_after_it_opened_is_unavailable() {
    let mut wrong = Vec::new();
    for partial in ["", "HTTP/1.1 200 X\r\nContent-Length: 100\r\n\r\n{\"a"] {
        let server = serve(move |_| Reply::Send(partial.as_bytes().to_vec()));
        let result = renew_at(&server, &holding("cred-1")).await;
        if result != Err(PortalError::Unavailable) {
            wrong.push(format!("{partial:?}: {result:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[tokio::test]
async fn a_keyring_that_fails_before_the_new_token_is_written_fails_the_call() {
    let store = holding("cred-1");
    let other = Arc::clone(&store);
    let server = serve(move |_| {
        let error = keyring::Error::NoStorageAccess(Box::new(io::Error::other("locked")));
        *other.get_error.lock().expect("lock error") = Some(error);
        Reply::Send(response(200, "", &rotating("\"AT-1\"", "cred-2")))
    });
    assert_eq!(renew_at(&server, &store).await, Err(PortalError::Keyring));
    assert!(store.writes().is_empty());
}

#[test]
fn the_credential_store_uses_the_entry_of_its_destination() {
    let id = destination("account-a");
    assert_eq!(CredentialStore::for_destination(&id).user(), credential_entry(&id));
}

#[tokio::test]
async fn a_closed_port_is_a_connection_failure() {
    let portal = Portal::loopback("http://127.0.0.1:1", GUARD);
    assert_eq!(portal.renew(holding("cred-1")).await, Err(PortalError::Connect));
}

#[tokio::test]
async fn a_redirect_is_not_followed_and_the_credential_does_not_travel() {
    let mut wrong = Vec::new();
    for status in [302, 307] {
        let target = answering(200, GOOD);
        let location = format!("Location: {}/oauth/token\r\n", target.origin);
        let server = serve(move |_| Reply::Send(response(status, &location, "")));
        let result = renew_at(&server, &holding("cred-1")).await;
        if result != Err(PortalError::Unavailable) || !target.requests().is_empty() || server.requests().len() != 1 {
            wrong.push(format!("{status}: {result:?}, {} requests at the target", target.requests().len()));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[tokio::test]
async fn the_production_client_refuses_plain_http() {
    let server = answering(200, GOOD);
    let url = format!("{}/oauth/token", server.origin);
    let control = Portal::loopback(&server.origin, GUARD);
    assert!(control.client().post(&url).send().await.is_ok(), "premise: the server answers");
    let production = Portal::production().expect("production client");
    let error = production.client().post(&url).send().await.expect_err("plain http went out");
    assert!(error.is_builder(), "{error}");
    assert_eq!(server.requests().len(), 1);
}

#[test]
fn production_points_at_the_arven_portal_and_the_deadlines_are_ordered() {
    let production = Portal::production().expect("production client");
    assert_eq!(production.token_url(), "https://conta.arvenhub.com/oauth/token");
    assert!(PORTAL_TIMEOUT < PROVIDER_DEADLINE, "{PORTAL_TIMEOUT:?} {PROVIDER_DEADLINE:?}");
    assert!(PROVIDER_DEADLINE <= MAX_PROVIDER_DEADLINE, "{PROVIDER_DEADLINE:?}");
}

#[test]
fn each_destination_has_its_own_keyring_entry_apart_from_the_backup_key() {
    let a = destination("account-a");
    let b = destination("account-b");
    assert_eq!(credential_entry(&a), format!("backup-remote-v1/{}", a.as_str()));
    assert_ne!(credential_entry(&a), credential_entry(&b));
    assert_ne!(credential_entry(&a), KEYRING_USER);
}

#[test]
fn every_cause_has_one_store_error() {
    let table = [
        (PortalError::NoCredential, io::ErrorKind::PermissionDenied),
        (PortalError::Refused(RefusalCode::InvalidGrant), io::ErrorKind::PermissionDenied),
        (PortalError::Refused(RefusalCode::InvalidRequest), io::ErrorKind::PermissionDenied),
        (PortalError::Refused(RefusalCode::InvalidClient), io::ErrorKind::PermissionDenied),
        (PortalError::Refused(RefusalCode::AccountClosed), io::ErrorKind::PermissionDenied),
        (PortalError::Keyring, io::ErrorKind::Other),
        (PortalError::Unavailable, io::ErrorKind::Other),
        (PortalError::BadResponse, io::ErrorKind::Other),
        (PortalError::Timeout, io::ErrorKind::TimedOut),
        (PortalError::Connect, io::ErrorKind::ConnectionRefused),
    ];
    let wrong: Vec<String> = table
        .iter()
        .filter(|(cause, kind)| to_store_error(*cause) != StoreError::Unavailable(*kind))
        .map(|(cause, kind)| format!("{cause:?} should be {kind:?}, got {:?}", to_store_error(*cause)))
        .collect();
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[tokio::test]
async fn the_hub_receives_the_access_token_and_never_the_credential() {
    let portal_server = answering(200, GOOD);
    let hub = answering(404, "");
    let portal = Arc::new(Portal::loopback(&portal_server.origin, GUARD));
    let provider = token_provider(portal, holding("cred-secret-1"));
    let store = open_hub(&hub.origin, provider, GUARD).expect("premise: a loopback base opens");
    let probe = ObjectId::of(ObjectKind::Blob, b"x");
    let _ = tokio::time::timeout(GUARD, store.has(&probe)).await.expect("the call did not return");
    let requests = hub.requests();
    assert!(!requests.is_empty(), "the hub got no request");
    for request in &requests {
        assert_eq!(request.header("authorization"), Some("Bearer AT-1"), "{}", request.line);
        assert!(!request.everything().contains("cred-secret-1"), "{}", request.line);
    }
}

#[tokio::test]
async fn the_provider_hands_the_mapped_error_to_the_hub() {
    let server = answering(200, GOOD);
    let portal = Arc::new(Portal::loopback(&server.origin, GUARD));
    let provider = token_provider(portal, Arc::new(Fake::default()));
    assert_eq!(provider().await, Err(StoreError::Unavailable(io::ErrorKind::PermissionDenied)));
}

#[tokio::test]
async fn retry_after_is_ignored() {
    let server = serve(|_| Reply::Send(response(503, "Retry-After: 60\r\n", "")));
    assert_eq!(renew_at(&server, &holding("cred-1")).await, Err(PortalError::Unavailable));
    assert_eq!(server.requests().len(), 1);
}
