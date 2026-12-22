use std::collections::HashSet;
use std::time::Duration;

use base64::{engine::general_purpose::STANDARD, Engine as _};
use hkdf::Hkdf;
use serde::Deserialize;
use sha2::Sha256;

/// Mesmo bloco de portas que `mobile/lib/services/remote_signer_lan_server.dart`
/// usa pra servir o resultado de `/sign-message`/`/sign-request` cross-device —
/// precisa ser espelhado manualmente aqui, é a única forma de descoberta
/// (sem mDNS/broadcast), mesmo princípio de `CANDIDATE_PORTS` em
/// `commands/truthid.rs` (canal loopback, portas diferentes).
pub const CANDIDATE_PORTS: [u16; 5] = [48050, 48051, 48052, 48053, 48054];

const DEFAULT_CONCURRENCY: usize = 50;
const DEFAULT_TIMEOUT_MS: u64 = 800;

#[derive(Deserialize)]
struct SessionBlobResponse {
    blob: String,
}

/// Todos os hosts do /24 a que `local_ip` pertence (ex: 192.168.1.1..254) —
/// mesma simplificação de prefixo fixo que
/// `extension/src/session/lanDiscovery.ts::subnetHosts` já usa (não lê o
/// prefixo real da interface).
pub fn subnet_hosts(local_ip: &str) -> Vec<String> {
    let parts: Vec<&str> = local_ip.split('.').collect();
    if parts.len() != 4 {
        return Vec::new();
    }
    let prefix = parts[..3].join(".");
    (1..=254).map(|i| format!("{prefix}.{i}")).collect()
}

/// IPs locais (IPv4, não-loopback) — equivalente Rust ao
/// `NetworkInterface.list()` do Dart (`vault_lan_server_service.dart`) /
/// `chrome.system.network.getNetworkInterfaces()` da extensão.
pub fn get_local_ips() -> Vec<String> {
    if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter(|iface| !iface.is_loopback())
        .filter_map(|iface| match iface.ip() {
            std::net::IpAddr::V4(ip) => Some(ip.to_string()),
            std::net::IpAddr::V6(_) => None,
        })
        .collect()
}

/// Código que identifica a sessão na URL da rede local sem expor o `sessionId`,
/// do qual sai a chave do conteúdo cifrado (P47). Mesma derivação do app do
/// TruthID (`lan_session_token.dart`), que aceita o código desde a 2.2.11.
///
/// A entrada é o TEXTO do `sessionId` (UTF-8), não os bytes do hex como em
/// `pin_content_cipher.rs`. Não há nova tentativa com o `sessionId` depois de
/// um 404: qualquer máquina varrida o receberia.
fn lan_session_token(session_id: &str) -> String {
    let mut token = [0u8; 16];
    Hkdf::<Sha256>::new(Some(b"TruthID LAN"), session_id.as_bytes())
        .expand(b"path-v1", &mut token)
        .expect("16 bytes is a valid HKDF-SHA256 output length");
    hex::encode(token)
}

async fn fetch_session_blob(
    client: &reqwest::Client,
    host: &str,
    port: u16,
    session_id: &str,
) -> Option<Vec<u8>> {
    let token = lan_session_token(session_id);
    let url = format!("http://{host}:{port}/session/{token}");
    let resp = client
        .get(&url)
        .timeout(Duration::from_millis(DEFAULT_TIMEOUT_MS))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let body: SessionBlobResponse = resp.json().await.ok()?;
    STANDARD.decode(body.blob).ok()
}

/// Todos os alvos (host, porta) do(s) /24 dos IPs locais × `CANDIDATE_PORTS`
/// — extraído pra função própria porque tanto `sweep_once` (GET) quanto
/// `sweep_push_once` (PUT) varrem exatamente a mesma lista.
fn sweep_targets() -> Vec<(String, u16)> {
    let local_ips = get_local_ips();
    let mut seen_hosts = HashSet::new();
    let mut targets: Vec<(String, u16)> = Vec::new();
    for ip in &local_ips {
        for host in subnet_hosts(ip) {
            if !seen_hosts.insert(host.clone()) {
                continue;
            }
            for port in CANDIDATE_PORTS {
                targets.push((host.clone(), port));
            }
        }
    }
    targets
}

/// Varre o(s) /24 dos IPs locais × `CANDIDATE_PORTS`, em lotes paralelos, e
/// retorna o primeiro blob encontrado (ou `None` se nada bateu nesta
/// passada) — mesmo desenho de `sweepLan` na extensão (`Promise.all`
/// batelado, sai assim que alguém responde). Quem decide repetir a
/// varredura (o celular pode ainda não ter respondido) é o chamador.
pub async fn sweep_once(session_id: &str, client: &reqwest::Client) -> Option<Vec<u8>> {
    let targets = sweep_targets();
    if targets.is_empty() {
        return None;
    }

    for batch in targets.chunks(DEFAULT_CONCURRENCY) {
        let futures = batch
            .iter()
            .map(|(host, port)| fetch_session_blob(client, host, *port, session_id));
        let results = futures::future::join_all(futures).await;
        if let Some(blob) = results.into_iter().flatten().next() {
            return Some(blob);
        }
    }

    None
}

/// Empurra `encrypted_bytes` pro celular via `PUT /session/<código>/content`
/// — irmã de `fetch_session_blob`, mas na direção contrária: aqui o
/// requisitante ENVIA o conteúdo a pinar (fase 1 do `/pin` cross-device),
/// espelhando `RemoteSignerLanServer.receiveOnce` no Mobile
/// (`mobile/lib/services/remote_signer_lan_server.dart`). Corpo cru, sem
/// envelope JSON — mesmo formato que o lado que recebe já espera.
async fn push_session_content(
    client: &reqwest::Client,
    host: &str,
    port: u16,
    session_id: &str,
    encrypted_bytes: &[u8],
) -> bool {
    let token = lan_session_token(session_id);
    let url = format!("http://{host}:{port}/session/{token}/content");
    match client
        .put(&url)
        .body(encrypted_bytes.to_vec())
        .timeout(Duration::from_millis(DEFAULT_TIMEOUT_MS))
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => true,
        Ok(_) => {
            let url = format!("http://{host}:{port}/session/{session_id}/content");
            client
                .put(&url)
                .send()
                .await
                .is_ok_and(|r| r.status().is_success())
        }
        Err(_) => false,
    }
}

/// Varre os mesmos alvos que `sweep_once`, mas empurrando conteúdo em vez de
/// buscar — retorna `true` assim que algum host aceitar o PUT. Mesmo
/// espírito de "1ª passada quase sempre vazia, o chamador repete até
/// expirar" (o celular só sobe o servidor depois de escanear o QR).
pub async fn sweep_push_once(
    session_id: &str,
    encrypted_bytes: &[u8],
    client: &reqwest::Client,
) -> bool {
    let targets = sweep_targets();
    if targets.is_empty() {
        return false;
    }

    for batch in targets.chunks(DEFAULT_CONCURRENCY) {
        let futures = batch.iter().map(|(host, port)| {
            push_session_content(client, host, *port, session_id, encrypted_bytes)
        });
        let results = futures::future::join_all(futures).await;
        if results.into_iter().any(|ok| ok) {
            return true;
        }
    }

    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[test]
    fn subnet_hosts_covers_the_fixed_slash_24() {
        let hosts = subnet_hosts("192.168.1.42");
        assert_eq!(hosts.len(), 254);
        assert_eq!(hosts[0], "192.168.1.1");
        assert_eq!(hosts[253], "192.168.1.254");
    }

    #[test]
    fn subnet_hosts_rejects_malformed_ip() {
        assert!(subnet_hosts("not-an-ip").is_empty());
    }

    // Vetor de `truthid/project/vetores/lan_session_token.py`, o mesmo que o app
    // do celular fixa em `remote_signer_lan_server_test.dart`.
    const SESSION_ID: &str = "000102030405060708090a0b0c0d0e0f";
    const SESSION_TOKEN: &str = "2ad01f1172ac73eb4b207ce7583569ab";
    const OTHER_SESSION_ID: &str = "ffffffffffffffffffffffffffffffff";

    struct Request {
        head: String,
        body: Vec<u8>,
    }

    fn read_request(stream: &mut std::net::TcpStream) -> Option<Request> {
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            stream.read_exact(&mut byte).ok()?;
            head.push(byte[0]);
        }
        let head = String::from_utf8_lossy(&head).into_owned();
        let content_length = head
            .lines()
            .find_map(|line| {
                line.to_lowercase()
                    .strip_prefix("content-length:")
                    .map(|v| v.trim().to_string())
            })
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(0);
        let mut body = vec![0u8; content_length];
        stream.read_exact(&mut body).ok()?;
        Some(Request { head, body })
    }

    // Servidor de teste real (não mock) no lugar do `RemoteSignerLanServer` do
    // Mobile: responde 200 com `ok_body` só à linha esperada, 404 ao resto, e
    // guarda TODOS os pedidos recebidos (antes de responder a cada um).
    fn spawn_phone(
        expected_line: String,
        ok_body: &'static str,
    ) -> (u16, std::sync::mpsc::Receiver<Request>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                // Uma conexão sem pedido não pode prender o servidor de teste.
                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                let Some(request) = read_request(&mut stream) else {
                    continue;
                };
                let (status, body) = if request.head.starts_with(&expected_line) {
                    ("200 OK", ok_body)
                } else {
                    ("404 Not Found", "")
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = tx.send(request);
                let _ = stream.write_all(response.as_bytes());
            }
        });
        (port, rx)
    }

    const HELLO_BLOB: &str = r#"{"blob":"aGVsbG8="}"#;

    fn get_line() -> String {
        format!("GET /session/{SESSION_TOKEN} ")
    }

    fn put_line() -> String {
        format!("PUT /session/{SESSION_TOKEN}/content ")
    }

    #[test]
    fn lan_session_token_matches_the_phone_vectors() {
        assert_eq!(
            [lan_session_token(SESSION_ID), lan_session_token("abc123")],
            [SESSION_TOKEN, "4753825aed41a7010119ab3055ded774"]
        );
    }

    #[tokio::test]
    async fn fetch_session_blob_asks_by_the_token_and_never_sends_the_session_id() {
        let (port, rx) = spawn_phone(get_line(), HELLO_BLOB);
        let client = reqwest::Client::new();

        let blob = fetch_session_blob(&client, "127.0.0.1", port, SESSION_ID).await;

        let request = rx.try_recv().expect("phone should have been asked");
        assert!(request.head.starts_with(&get_line()), "{}", request.head);
        assert!(!request.head.contains(SESSION_ID), "{}", request.head);
        assert_eq!(blob, Some(b"hello".to_vec()));
    }

    #[tokio::test]
    async fn fetch_session_blob_does_not_retry_with_the_session_id_after_a_404() {
        let (port, rx) = spawn_phone("nothing matches".to_string(), "");
        let client = reqwest::Client::new();

        let blob = fetch_session_blob(&client, "127.0.0.1", port, SESSION_ID).await;

        let heads: Vec<String> = rx.try_iter().map(|request| request.head).collect();
        assert_eq!(heads.len(), 1, "{heads:?}");
        assert!(!heads[0].contains(SESSION_ID), "{heads:?}");
        assert_eq!(blob, None);
    }

    #[tokio::test]
    async fn fetch_session_blob_returns_none_on_wrong_session_id() {
        let (port, rx) = spawn_phone(get_line(), HELLO_BLOB);
        let client = reqwest::Client::new();

        let blob = fetch_session_blob(&client, "127.0.0.1", port, OTHER_SESSION_ID).await;

        assert_eq!(rx.try_iter().count(), 1);
        assert_eq!(blob, None);
    }

    #[tokio::test]
    async fn fetch_session_blob_returns_none_when_nothing_listens() {
        let client = reqwest::Client::new();
        // Porta alta improvável de ter algo escutando, mesmo espírito de
        // "timeout/connection refused vira None, nunca lança" do lado TS.
        let blob = fetch_session_blob(&client, "127.0.0.1", 1, "session-abc").await;
        assert_eq!(blob, None);
    }

    #[tokio::test]
    async fn push_session_content_puts_by_the_token_and_never_sends_the_session_id() {
        let (port, rx) = spawn_phone(put_line(), "");
        let client = reqwest::Client::new();
        let payload = b"encrypted-pin-content-bytes".to_vec();

        let ok = push_session_content(&client, "127.0.0.1", port, SESSION_ID, &payload).await;

        let request = rx.try_recv().expect("phone should have been asked");
        assert!(request.head.starts_with(&put_line()), "{}", request.head);
        assert!(!request.head.contains(SESSION_ID), "{}", request.head);
        assert_eq!(request.body, payload);
        assert!(ok);
    }

    #[tokio::test]
    async fn push_session_content_does_not_retry_with_the_session_id_after_a_404() {
        let (port, rx) = spawn_phone("nothing matches".to_string(), "");
        let client = reqwest::Client::new();

        let ok = push_session_content(&client, "127.0.0.1", port, SESSION_ID, b"hello").await;

        let heads: Vec<String> = rx.try_iter().map(|request| request.head).collect();
        assert_eq!(heads.len(), 1, "{heads:?}");
        assert!(!heads[0].contains(SESSION_ID), "{heads:?}");
        assert!(!ok);
    }

    #[tokio::test]
    async fn push_session_content_returns_false_on_wrong_session_id() {
        let (port, rx) = spawn_phone(put_line(), "");
        let client = reqwest::Client::new();

        let ok = push_session_content(&client, "127.0.0.1", port, OTHER_SESSION_ID, b"hello").await;

        assert_eq!(rx.try_iter().count(), 1);
        assert!(!ok);
    }

    #[tokio::test]
    async fn push_session_content_returns_false_when_nothing_listens() {
        let client = reqwest::Client::new();
        let ok = push_session_content(&client, "127.0.0.1", 1, "session-abc", b"hello").await;
        assert!(!ok);
    }
}
