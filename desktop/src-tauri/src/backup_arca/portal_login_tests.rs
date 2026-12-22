//! Testes do login pelo navegador contra um portal FALSO: o "navegador" é uma função do teste que
//! lê a URL e chama o `redirect_uri` noutra thread. O que não provam: portal real, navegador real,
//! TLS e keyring do sistema.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use super::destination::{service_destination, GATEWAY_URL};
use super::key::SecretStore;
use super::key_tests::Fake;
use super::portal::{holding_credential_lock, save_credential, Grant, Portal, PortalError, RefusalCode};
use super::portal::{MAX_CREDENTIAL_BYTES, MAX_RESPONSE_BYTES};
use super::portal_login::{login, pkce_challenge, DeviceId, LoginError, MAX_LOGIN_WAIT};
use super::portal_tests::{answering, padded, response, serve, Reply, Server};

const WAIT: Duration = Duration::from_secs(5);
const DEVICE: &str = "0123456789abcdef0123456789abcdef";
const ACCOUNT: &str = "0190b7a2-0000-7000-8000-000000000001";
const PAGE_SENTENCE: &str = "You can close this tab and go back to Anchor.";

fn token_body(account: &str, refresh: &str) -> String {
    format!(
        "{{\"access_token\":\"AT-SECRET\",\"expires_in\":3600,\"account_id\":\"{account}\",\"refresh_token\":\"{refresh}\"}}"
    )
}

fn token_server() -> Server {
    answering(200, token_body(ACCOUNT, "RT-1"))
}

fn device() -> DeviceId {
    DeviceId::parse(DEVICE).expect("premise: a valid device id")
}

/// O que o login mandou o navegador abrir.
struct Opened {
    url: String,
    pairs: Vec<(String, String)>,
    params: HashMap<String, String>,
}

impl Opened {
    fn parse(url: &str) -> Opened {
        let parsed = reqwest::Url::parse(url).expect("a valid authorize url");
        let pairs: Vec<(String, String)> =
            parsed.query_pairs().map(|(key, value)| (key.into_owned(), value.into_owned())).collect();
        let params = pairs.iter().cloned().collect();
        Opened { url: url.to_owned(), pairs, params }
    }

    fn get(&self, name: &str) -> &str {
        self.params.get(name).map(String::as_str).unwrap_or_default()
    }

    fn port(&self) -> u16 {
        reqwest::Url::parse(self.get("redirect_uri")).expect("a redirect uri").port().expect("a port")
    }
}

fn connect(port: u16) -> std::io::Result<TcpStream> {
    TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], port)), WAIT)
}

/// Manda os bytes e lê a resposta até o servidor fechar.
fn send(port: u16, request: &str) -> String {
    let Ok(mut stream) = connect(port) else { return String::new() };
    let _ = stream.set_read_timeout(Some(WAIT));
    let _ = stream.write_all(request.as_bytes());
    let mut answer = Vec::new();
    let _ = stream.read_to_end(&mut answer);
    String::from_utf8_lossy(&answer).into_owned()
}

fn get(port: u16, target: &str) -> String {
    send(port, &format!("GET {target} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"))
}

type OpenBrowser = Box<dyn FnOnce(&str) -> Result<(), ()> + Send>;

/// Um navegador que roda `act` noutra thread e entrega o que ele devolver.
fn browser<T: Send + 'static>(act: impl FnOnce(&Opened) -> T + Send + 'static) -> (OpenBrowser, Receiver<T>) {
    let (sender, receiver) = channel();
    let open: OpenBrowser = Box::new(move |url: &str| {
        let opened = Opened::parse(url);
        thread::spawn(move || {
            let _ = sender.send(act(&opened));
        });
        Ok(())
    });
    (open, receiver)
}

fn approve(opened: &Opened) -> (String, String, u16) {
    let answer = get(opened.port(), &format!("/callback?code=CODE-1&state={}", opened.get("state")));
    (answer, opened.url.clone(), opened.port())
}

async fn login_with(server: &Server, open: OpenBrowser, deadline: Duration) -> Result<Grant, LoginError> {
    let portal = Portal::loopback(&server.origin, WAIT);
    tokio::time::timeout(WAIT * 3, login(&portal, &device(), open, deadline)).await.expect("login did not return")
}

fn account_of(result: Result<Grant, LoginError>) -> Result<String, LoginError> {
    result.map(|grant| grant.account_id().to_owned())
}

fn form(body: &str) -> HashMap<String, String> {
    form_urlencoded::parse(body.as_bytes()).map(|(key, value)| (key.into_owned(), value.into_owned())).collect()
}

/// Espera a porta deixar de aceitar.
fn refused(port: u16) -> bool {
    (0..50).any(|_| {
        let gone = connect(port).is_err();
        if !gone {
            thread::sleep(Duration::from_millis(20));
        }
        gone
    })
}

#[tokio::test]
async fn an_approval_returns_the_account_and_the_credential_to_save() {
    let server = token_server();
    let (open, _done) = browser(approve);
    let grant = login_with(&server, open, WAIT).await.ok().expect("login succeeds");
    assert_eq!(grant.account_id(), ACCOUNT);
    let store = Arc::new(Fake::default());
    assert_eq!(save_credential(Arc::clone(&store), &grant).await, Ok(()));
    assert_eq!(store.writes(), vec![b"RT-1".to_vec()]);
}

#[tokio::test]
async fn the_opened_url_and_the_exchange_carry_exactly_the_expected_fields() {
    let server = token_server();
    let (open, done) = browser(approve);
    assert_eq!(account_of(login_with(&server, open, WAIT).await), Ok(ACCOUNT.to_owned()));
    let (_, url, port) = done.recv_timeout(WAIT).expect("the browser ran");
    let opened = Opened::parse(&url);
    assert!(url.starts_with(&format!("{}/oauth/authorize?", server.origin)), "{url}");
    let mut names: Vec<&str> = opened.pairs.iter().map(|(name, _)| name.as_str()).collect();
    names.sort_unstable();
    assert_eq!(
        names,
        ["client_id", "code_challenge", "code_challenge_method", "device_id", "redirect_uri", "response_type", "state"]
    );
    assert_eq!(opened.get("response_type"), "code");
    assert_eq!(opened.get("client_id"), "anchor-desktop");
    assert_eq!(opened.get("code_challenge_method"), "S256");
    assert_eq!(opened.get("device_id"), DEVICE);
    assert_eq!(opened.get("redirect_uri"), format!("http://127.0.0.1:{port}/callback"));
    assert_eq!(opened.get("state").len(), 43);

    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].line, "POST /oauth/token HTTP/1.1");
    assert_eq!(requests[0].header("content-type"), Some("application/x-www-form-urlencoded"));
    assert_eq!(requests[0].header("authorization"), None);
    let sent = form(&requests[0].body);
    let mut fields: Vec<&str> = sent.keys().map(String::as_str).collect();
    fields.sort_unstable();
    assert_eq!(fields, ["client_id", "code", "code_verifier", "device_id", "grant_type", "redirect_uri"]);
    assert_eq!(sent["grant_type"], "authorization_code");
    assert_eq!(sent["code"], "CODE-1");
    assert_eq!(sent["client_id"], "anchor-desktop");
    assert_eq!(sent["device_id"], DEVICE);
    assert_eq!(sent["redirect_uri"], opened.get("redirect_uri"));
    assert_eq!(sent["code_verifier"].len(), 43);
    assert_eq!(pkce_challenge(&sent["code_verifier"]), opened.get("code_challenge"));
}

#[test]
fn the_challenge_matches_the_vector_of_rfc_7636() {
    // Apêndice B.
    assert_eq!(pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"), "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
}

#[tokio::test]
async fn each_login_has_its_own_state_and_verifier() {
    let server = token_server();
    let mut states = Vec::new();
    for _ in 0..2 {
        let (open, done) = browser(approve);
        assert_eq!(account_of(login_with(&server, open, WAIT).await), Ok(ACCOUNT.to_owned()));
        states.push(Opened::parse(&done.recv_timeout(WAIT).expect("ran").1).get("state").to_owned());
    }
    let verifiers: Vec<String> = server.requests().iter().map(|request| form(&request.body)["code_verifier"].clone()).collect();
    assert_ne!(states[0], states[1]);
    assert_ne!(verifiers[0], verifiers[1]);
}

#[tokio::test]
async fn a_second_login_while_one_waits_is_busy_and_the_portal_is_freed_after() {
    let server = token_server();
    let portal = Portal::loopback(&server.origin, WAIT);
    let short = Duration::from_millis(500);
    let id = device();
    let first = login(&portal, &id, |_: &str| Ok(()), short);
    let second = async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        login(&portal, &id, |_: &str| Ok(()), short).await
    };
    let (first, second) = tokio::join!(first, second);
    assert_eq!(account_of(first), Err(LoginError::TimedOut));
    assert_eq!(account_of(second), Err(LoginError::Busy));
    let third = login(&portal, &id, |_: &str| Ok(()), Duration::from_millis(50)).await;
    assert_eq!(account_of(third), Err(LoginError::TimedOut));
}

#[tokio::test]
async fn returns_that_are_not_ours_are_ignored_and_the_real_one_still_counts() {
    let server = token_server();
    let (open, done) = browser(|opened: &Opened| {
        let port = opened.port();
        let state = opened.get("state").to_owned();
        let good = format!("code=BAD&state={state}");
        let huge = "a".repeat(9 * 1024);
        let bad = [
            ("wrong state", format!("GET /callback?code=BAD&state=x{state} HTTP/1.1\r\n\r\n")),
            ("no state", "GET /callback?code=BAD HTTP/1.1\r\n\r\n".to_owned()),
            ("state twice", format!("GET /callback?{good}&state={state} HTTP/1.1\r\n\r\n")),
            ("post", format!("POST /callback?{good} HTTP/1.1\r\n\r\n")),
            ("trailing slash", format!("GET /callback/?{good} HTTP/1.1\r\n\r\n")),
            ("empty code", format!("GET /callback?code=&state={state} HTTP/1.1\r\n\r\n")),
            ("code twice", format!("GET /callback?code=BAD&{good} HTTP/1.1\r\n\r\n")),
            ("code and error", format!("GET /callback?{good}&error=access_denied HTTP/1.1\r\n\r\n")),
            ("huge header", format!("GET /callback?{good} HTTP/1.1\r\nX: {huge}\r\n\r\n")),
        ];
        let accepted: Vec<&str> = bad
            .iter()
            .filter(|(_, request)| send(port, request).starts_with("HTTP/1.1 200"))
            .map(|(name, _)| *name)
            .collect();
        get(port, &format!("/callback?code=CODE-OK&state={state}&iss=https%3A%2F%2Fextra"));
        accepted
    });
    assert_eq!(account_of(login_with(&server, open, WAIT).await), Ok(ACCOUNT.to_owned()));
    let accepted = done.recv_timeout(WAIT).expect("the browser ran");
    assert!(accepted.is_empty(), "answered with 200: {accepted:?}");
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(form(&requests[0].body)["code"], "CODE-OK");
}

#[tokio::test]
async fn silent_connections_do_not_block_the_return_and_the_oldest_is_dropped() {
    let server = token_server();
    let (open, done) = browser(|opened: &Opened| {
        let port = opened.port();
        let mut silent: Vec<TcpStream> = (0..17).map(|_| connect(port).expect("connect")).collect();
        // Bem antes do prazo por conexão (10 s): quem fecha a mais antiga é o teto.
        let _ = silent[0].set_read_timeout(Some(Duration::from_secs(3)));
        let mut byte = [0u8; 1];
        let dropped = matches!(silent[0].read(&mut byte), Ok(0));
        approve(opened);
        dropped
    });
    assert_eq!(account_of(login_with(&server, open, WAIT * 2).await), Ok(ACCOUNT.to_owned()));
    assert!(done.recv_timeout(WAIT).expect("the browser ran"), "the oldest connection was not dropped");
}

#[tokio::test]
async fn a_dripping_connection_does_not_block_the_return() {
    let server = token_server();
    let (open, _done) = browser(|opened: &Opened| {
        let mut slow = connect(opened.port()).expect("connect");
        thread::spawn(move || {
            for _ in 0..30 {
                if slow.write_all(b"G").is_err() {
                    break;
                }
                thread::sleep(Duration::from_millis(100));
            }
        });
        approve(opened)
    });
    assert_eq!(account_of(login_with(&server, open, Duration::from_secs(2)).await), Ok(ACCOUNT.to_owned()));
}

#[tokio::test]
async fn a_refusal_in_the_browser_ends_the_login_without_calling_the_portal() {
    let mut wrong = Vec::new();
    for (error, expected) in [
        ("access_denied", LoginError::Denied),
        ("server_error", LoginError::Rejected),
        ("access_denied_x", LoginError::Rejected),
    ] {
        let server = token_server();
        let (open, done) = browser(move |opened: &Opened| {
            get(opened.port(), &format!("/callback?error={error}&state={}", opened.get("state")))
        });
        let result = account_of(login_with(&server, open, WAIT).await);
        let page = done.recv_timeout(WAIT).expect("the browser ran");
        if result != Err(expected) || !server.requests().is_empty() || !page.contains(PAGE_SENTENCE) {
            wrong.push(format!("{error}: {result:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[tokio::test]
async fn the_page_is_fixed_and_echoes_nothing() {
    let server = token_server();
    let (open, done) = browser(approve);
    assert_eq!(account_of(login_with(&server, open, WAIT).await), Ok(ACCOUNT.to_owned()));
    let (page, url, _) = done.recv_timeout(WAIT).expect("the browser ran");
    let state = Opened::parse(&url).get("state").to_owned();
    assert!(page.starts_with("HTTP/1.1 200 OK\r\n"), "{page}");
    let mut missing = Vec::new();
    for expected in [
        PAGE_SENTENCE,
        "\r\nContent-Type: text/html; charset=utf-8\r\n",
        "\r\nCache-Control: no-store\r\n",
        "\r\nReferrer-Policy: no-referrer\r\n",
        "\r\nContent-Security-Policy: default-src 'none'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'\r\n",
        "\r\nX-Content-Type-Options: nosniff\r\n",
    ] {
        if !page.contains(expected) {
            missing.push(expected);
        }
    }
    assert!(missing.is_empty(), "{missing:#?}\n{page}");
    assert!(!page.contains("CODE-1") && !page.contains(&state), "{page}");
}

#[tokio::test]
async fn nobody_coming_back_times_out_and_closes_the_port() {
    let server = token_server();
    let (open, done) = browser(|opened: &Opened| opened.port());
    let result = login_with(&server, open, Duration::from_millis(300)).await;
    assert_eq!(account_of(result), Err(LoginError::TimedOut));
    assert!(refused(done.recv_timeout(WAIT).expect("the browser ran")));
}

#[tokio::test]
async fn a_browser_that_does_not_open_ends_the_login_and_closes_the_port() {
    let server = token_server();
    let seen = Arc::new(Mutex::new(0));
    let port = Arc::clone(&seen);
    let open: OpenBrowser = Box::new(move |url: &str| {
        *port.lock().expect("lock") = Opened::parse(url).port();
        Err(())
    });
    assert_eq!(account_of(login_with(&server, open, WAIT).await), Err(LoginError::Browser));
    let port = *seen.lock().expect("lock");
    assert_ne!(port, 0, "premise: the browser was asked to open");
    assert!(refused(port));
}

#[tokio::test]
async fn an_abandoned_login_closes_the_port_and_its_connections() {
    let server = token_server();
    let portal = Portal::loopback(&server.origin, WAIT);
    let (open, done) = browser(|opened: &Opened| (opened.port(), connect(opened.port()).expect("connect")));
    let abandoned = tokio::time::timeout(Duration::from_millis(500), login(&portal, &device(), open, WAIT)).await;
    assert!(abandoned.is_err(), "premise: the login was still waiting");
    let (port, mut open_connection) = done.recv_timeout(WAIT).expect("the browser ran");
    assert!(refused(port));
    // As tarefas abortadas só largam o socket quando o runtime volta a rodar.
    tokio::time::sleep(Duration::from_millis(100)).await;
    let _ = open_connection.set_read_timeout(Some(Duration::from_secs(2)));
    let mut byte = [0u8; 1];
    let read = open_connection.read(&mut byte);
    let timed_out = read.as_ref().is_err_and(|error| {
        matches!(error.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut)
    });
    assert!(!timed_out, "the connection outlived the login: {read:?}");
}

#[tokio::test]
async fn the_deadline_of_the_wait_is_bounded() {
    let server = token_server();
    let mut wrong = Vec::new();
    for deadline in [Duration::ZERO, MAX_LOGIN_WAIT + Duration::from_nanos(1), Duration::MAX] {
        let open: OpenBrowser = Box::new(|_: &str| panic!("the browser was opened"));
        let result = account_of(login_with(&server, open, deadline).await);
        if result != Err(LoginError::InvalidDeadline) {
            wrong.push(format!("{deadline:?}: {result:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
    assert_eq!(MAX_LOGIN_WAIT, Duration::from_secs(900));
    let (open, _done) = browser(approve);
    assert_eq!(account_of(login_with(&server, open, MAX_LOGIN_WAIT).await), Ok(ACCOUNT.to_owned()));
}

#[tokio::test]
async fn a_portal_error_in_the_exchange_reaches_the_caller_after_one_request() {
    let server = answering(400, "{\"error\":\"device_limit\"}");
    let (open, _done) = browser(approve);
    let result = account_of(login_with(&server, open, WAIT).await);
    assert_eq!(result, Err(LoginError::Portal(PortalError::Refused(RefusalCode::DeviceLimit))));
    assert_eq!(server.requests().len(), 1);
}

async fn exchange_at(server: &Server, timeout: Duration) -> Result<String, PortalError> {
    let portal = Portal::loopback(&server.origin, timeout);
    let exchange = portal.exchange("CODE-1", "verifier", "http://127.0.0.1:1/callback", DEVICE);
    let result = tokio::time::timeout(WAIT, exchange).await.expect("exchange did not return");
    result.map(|grant| grant.account_id().to_owned())
}

#[tokio::test]
async fn each_failure_of_the_exchange_is_one_request_with_its_cause() {
    let refused_with = PortalError::Refused;
    let cases = [
        (400, "{\"error\":\"invalid_grant\"}", refused_with(RefusalCode::InvalidGrant)),
        (400, "{\"error\":\"invalid_request\"}", refused_with(RefusalCode::InvalidRequest)),
        (400, "{\"error\":\"invalid_client\"}", refused_with(RefusalCode::InvalidClient)),
        (400, "{\"error\":\"device_limit\"}", refused_with(RefusalCode::DeviceLimit)),
        (400, "{\"error\":\"no_entitlement\"}", refused_with(RefusalCode::NoEntitlement)),
        (400, "{\"error\":\"account_closed\"}", refused_with(RefusalCode::AccountClosed)),
        (400, "{\"error\":\"unsupported_grant_type\"}", PortalError::Unavailable),
        (429, "{\"error\":\"rate_limited\"}", PortalError::Unavailable),
        (503, "{\"error\":\"invalid_grant\"}", PortalError::Unavailable),
        (500, "", PortalError::Unavailable),
    ];
    let mut wrong = Vec::new();
    for (status, body, expected) in cases {
        let server = answering(status, body);
        let result = exchange_at(&server, WAIT).await;
        if result != Err(expected) || server.requests().len() != 1 {
            wrong.push(format!("{status} {body}: {result:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[tokio::test]
async fn a_lost_or_redirected_answer_is_never_asked_again() {
    let mut wrong = Vec::new();
    for partial in ["", "HTTP/1.1 200 X\r\nContent-Length: 100\r\n\r\n{\"a"] {
        let server = serve(move |_| Reply::Send(partial.as_bytes().to_vec()));
        let result = exchange_at(&server, WAIT).await;
        if result != Err(PortalError::Unavailable) || server.requests().len() != 1 {
            wrong.push(format!("cut {partial:?}: {result:?}"));
        }
    }
    let silent = serve(|_| Reply::Stall(Vec::new()));
    let result = exchange_at(&silent, Duration::from_millis(300)).await;
    if result != Err(PortalError::Timeout) || silent.requests().len() != 1 {
        wrong.push(format!("silent: {result:?}"));
    }
    for status in [302, 307] {
        let target = token_server();
        let location = format!("Location: {}/oauth/token\r\n", target.origin);
        let server = serve(move |_| Reply::Send(response(status, &location, "")));
        let result = exchange_at(&server, WAIT).await;
        if result != Err(PortalError::Unavailable) || !target.requests().is_empty() || server.requests().len() != 1 {
            wrong.push(format!("{status}: {result:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[tokio::test]
async fn an_answer_that_cannot_be_used_is_a_bad_response() {
    let too_long = "a".repeat(MAX_CREDENTIAL_BYTES + 1);
    let bodies = [
        token_body("0190B7A2-0000-7000-8000-000000000001", "RT-1"),
        token_body("0190b7a2000070008000000000000001", "RT-1"),
        token_body("{0190b7a2-0000-7000-8000-000000000001}", "RT-1"),
        token_body("0190b7a2-0000-4000-8000-000000000001", "RT-1"),
        token_body("0190b7a2-0000-7000-c000-000000000001", "RT-1"),
        token_body("0190b7a2-0000-7000-8000-00000000000g", "RT-1"),
        token_body("", "RT-1"),
        token_body(ACCOUNT, ""),
        token_body(ACCOUNT, "a b"),
        token_body(ACCOUNT, &too_long),
        format!("{{\"account_id\":\"{ACCOUNT}\"}}"),
        "{\"refresh_token\":\"RT-1\"}".to_owned(),
        "{\"account_id\":7,\"refresh_token\":\"RT-1\"}".to_owned(),
        padded(&format!("{{\"account_id\":\"{ACCOUNT}\",\"refresh_token\":\"RT-1\""), MAX_RESPONSE_BYTES + 1),
    ];
    let mut wrong = Vec::new();
    for body in bodies {
        let result = exchange_at(&answering(200, body.clone()), WAIT).await;
        if result != Err(PortalError::BadResponse) {
            wrong.push(format!("{:.90}: {result:?}", body));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
    // O `access_token` é descartado: não precisa vir.
    let without = format!("{{\"account_id\":\"{ACCOUNT}\",\"refresh_token\":\"RT-1\"}}");
    assert_eq!(exchange_at(&answering(200, without), WAIT).await, Ok(ACCOUNT.to_owned()));
    let variant_b = ACCOUNT.replace("-8000-", "-b000-");
    assert_eq!(exchange_at(&answering(200, token_body(&variant_b, "RT-1")), WAIT).await, Ok(variant_b));
}

async fn a_grant() -> Grant {
    let server = token_server();
    let portal = Portal::loopback(&server.origin, WAIT);
    portal.exchange("CODE-1", "verifier", "http://127.0.0.1:1/callback", DEVICE).await.ok().expect("a grant")
}

#[tokio::test]
async fn a_keyring_that_cannot_save_keeps_the_grant_for_another_try() {
    let grant = a_grant().await;
    let broken = Arc::new(Fake { write_fails: true, ..Fake::default() });
    assert_eq!(save_credential(broken, &grant).await, Err(PortalError::Keyring));
    let store = Arc::new(Fake::default());
    assert_eq!(save_credential(Arc::clone(&store), &grant).await, Ok(()));
    assert_eq!(store.secret(), Some(b"RT-1".to_vec()));
}

/// Anota, a cada acesso, se a thread estava com a trava.
struct LockSpy {
    secret: Mutex<Vec<u8>>,
    seen: Mutex<Vec<(&'static str, bool)>>,
}

impl SecretStore for LockSpy {
    fn get_secret(&self) -> Result<Vec<u8>, keyring::Error> {
        self.seen.lock().expect("lock").push(("get", holding_credential_lock()));
        Ok(self.secret.lock().expect("lock").clone())
    }

    fn set_secret(&self, secret: &[u8]) -> Result<(), keyring::Error> {
        self.seen.lock().expect("lock").push(("set", holding_credential_lock()));
        *self.secret.lock().expect("lock") = secret.to_vec();
        Ok(())
    }
}

fn spy() -> Arc<LockSpy> {
    Arc::new(LockSpy { secret: Mutex::new(b"cred-1".to_vec()), seen: Mutex::new(Vec::new()) })
}

#[tokio::test]
async fn saving_and_rotating_write_under_the_same_lock() {
    let saved = spy();
    assert_eq!(save_credential(Arc::clone(&saved), &a_grant().await).await, Ok(()));
    assert_eq!(*saved.seen.lock().expect("lock"), vec![("set", true)]);

    let server = answering(200, "{\"access_token\":\"AT-1\",\"refresh_token\":\"cred-2\"}");
    let rotated = spy();
    let portal = Portal::loopback(&server.origin, WAIT);
    assert_eq!(portal.renew(Arc::clone(&rotated)).await, Ok("AT-1".to_owned()));
    // A leitura antes do pedido fica fora; a releitura e a gravação, dentro.
    assert_eq!(*rotated.seen.lock().expect("lock"), vec![("get", false), ("get", true), ("set", true)]);
}

#[test]
fn a_device_id_is_32_lowercase_hex_digits() {
    let wrong: Vec<String> = [
        "",
        &DEVICE[..31],
        &format!("{DEVICE}0"),
        &DEVICE.to_uppercase(),
        &DEVICE.replace('a', "g"),
    ]
    .iter()
    .filter(|raw| DeviceId::parse(raw).is_some())
    .map(|raw| format!("{raw:?}"))
    .collect();
    assert!(wrong.is_empty(), "{wrong:#?}");
    assert_eq!(DeviceId::parse(DEVICE).map(|id| id.as_str().to_owned()), Some(DEVICE.to_owned()));
    let first = DeviceId::generate();
    assert_eq!(DeviceId::parse(first.as_str()), Some(first.clone()), "{}", first.as_str());
    assert_ne!(first, DeviceId::generate());
}

#[test]
fn production_opens_the_arven_authorize_page() {
    let production = Portal::production().expect("production client");
    assert_eq!(production.authorize_url(), "https://conta.arvenhub.com/oauth/authorize");
}

#[test]
fn the_service_destination_of_an_account_is_fixed() {
    assert_eq!(GATEWAY_URL, "https://backup.arvenhub.com");
    // sha256("https://backup.arvenhub.com" + "\0" + ACCOUNT), calculado fora do Rust.
    let expected = "2cf7890543b29c7d3038b926bd7d41b12cbfd5281fcdb98267b8b424eaac7c54";
    assert_eq!(service_destination(ACCOUNT).map(|id| id.as_str().to_owned()).ok(), Some(expected.to_owned()));
    assert!(service_destination("0190B7A2-0000-7000-8000-000000000001").is_err());
}

fn assert_send<T: Send>(_: &T) {}

#[tokio::test]
async fn the_login_future_can_cross_threads() {
    let portal = Portal::loopback("http://127.0.0.1:1", WAIT);
    let id = device();
    let future = login(&portal, &id, |_: &str| Err(()), Duration::from_millis(50));
    assert_send(&future);
    assert_eq!(account_of(future.await), Err(LoginError::Browser));
}
