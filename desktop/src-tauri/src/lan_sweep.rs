use std::collections::HashSet;
use std::time::{Duration, Instant};

use bytes::Bytes;
use futures::StreamExt;

use base64::{engine::general_purpose::STANDARD, Engine as _};
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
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
/// Taxa mínima de LAN assumida para o PUT do `/pin` (512 KiB/s ≈ 4 Mbps): o teto por PUT é
/// `DEFAULT_TIMEOUT_MS + corpo / MIN_PUSH_BYTES_PER_SEC`, para um host que aceita e trava não
/// consumir a sessão inteira. Upload mais lento que isso conta como falha daquele alvo.
const MIN_PUSH_BYTES_PER_SEC: u64 = 512 * 1024;
/// Teto absoluto de um PUT: cobre 50 MiB (o maior corpo que o celular aceita, P50) na taxa
/// mínima (50 MiB / 512 KiB/s = 100 s) e fica abaixo do TTL de 180 s da sessão.
const MAX_PUSH_TIMEOUT_MS: u64 = 102_000;
/// Teto do corpo de um PUT na rede local — o mesmo `RemoteSignerLanServer.maxPutBodyBytes` do
/// celular (50 MiB; acima disso ele responde 413). Espelha `putBodyFitsLanCap` do SDK Dart.
pub(crate) const LAN_PUT_MAX_BODY_BYTES: usize = 50 * 1024 * 1024;
/// Rótulo fixo do HMAC do ack (`lan_put_ack`), igual nos três clientes do TruthID.
const LAN_PUT_ACK_LABEL: &[u8] = b"TruthID LAN PUT ack v1";

/// Builder do cliente HTTP dos canais locais (varredura LAN e loopback do TruthID Desktop):
/// sem redirecionamento (um host da rede poderia desviar o GET de `/session/<token>` ou o PUT
/// de `/session/<token>/content`, que leva o conteúdo cifrado, e os POSTs do loopback para
/// `/truthid/v1/*`) e sem proxy do ambiente (`HTTP_PROXY` levaria o tráfego ao proxy). A
/// conexão (SYN-ACK) fica limitada a `DEFAULT_TIMEOUT_MS`: um host mudo não segura a varredura
/// mesmo quando o request tem orçamento maior (o PUT do `/pin` recebe o restante da sessão).
/// Espelha `Portal::build` (`backup_arca/portal.rs`); o dead-drop do gateway público (`ipfs.io`,
/// HTTPS) continua com o cliente padrão.
pub(crate) fn local_http_client_builder() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .connect_timeout(Duration::from_millis(DEFAULT_TIMEOUT_MS))
}

const LAN_TOKEN_SALT: &[u8] = b"TruthID LAN";
const LAN_TOKEN_INFO: &[u8] = b"path-v1";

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
/// do qual sai a chave do conteúdo (`pin_content_cipher`). Precisa bater com
/// `lanSessionToken` do Mobile do TruthID (`lan_session_token.dart`): a entrada é o
/// TEXTO do `sessionId` em UTF-8, não os bytes do hex. Vetores em
/// `project/vetores/lan_session_token.py`.
fn lan_session_token(session_id: &str) -> String {
    let hk = Hkdf::<Sha256>::new(Some(LAN_TOKEN_SALT), session_id.as_bytes());
    let mut token = [0u8; 16];
    hk.expand(LAN_TOKEN_INFO, &mut token)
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

/// HMAC-SHA256 do corpo enviado no PUT, com a chave sendo os bytes UTF-8 do `sessionId` (só
/// quem leu o QR o conhece; o `lanSessionToken` da URL vai em HTTP claro e não serve de
/// segredo). Mensagem = rótulo fixo + corpo. Espelha `lanPutAck` da extensão, do Mobile e do
/// SDK Dart do TruthID (P152); vetores em `project/vetores/lan_put_ack.py`.
fn lan_put_ack(session_id: &str, body: &[u8]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(session_id.as_bytes())
        .expect("HMAC-SHA256 accepts a key of any length");
    mac.update(LAN_PUT_ACK_LABEL);
    mac.update(body);
    hex::encode(mac.finalize().into_bytes())
}

/// Comparação sem curto-circuito (o tamanho é público; o conteúdo do ack não).
fn same_lan_put_ack(expected: &str, actual: Option<&str>) -> bool {
    let Some(actual) = actual else {
        return false;
    };
    if actual.len() != expected.len() {
        return false;
    }
    let diff = expected
        .bytes()
        .zip(actual.bytes())
        .fold(0u8, |diff, (expected_byte, actual_byte)| {
            diff | (expected_byte ^ actual_byte)
        });
    diff == 0
}

/// O celular recusa com 413 um PUT acima de [`LAN_PUT_MAX_BODY_BYTES`]; recusar antes de
/// conectar evita o envio e gastar a sessão inteira em 413, como o SDK Dart faz. A recusa do
/// banco em `push_pin_content` é outra guarda: acontece depois do `read` (e, se der para ler o
/// tamanho antes, também pelo metadata).
fn lan_put_body_fits(body_len: usize) -> bool {
    body_len <= LAN_PUT_MAX_BODY_BYTES
}

/// Empurra `body` pro celular via `PUT /session/<lan_session_token>/content`
/// — irmã de `fetch_session_blob`, na direção contrária: o requisitante ENVIA o conteúdo a
/// pinar (fase 1 do `/pin` cross-device), espelhando `RemoteSignerLanServer.receiveOnce` no
/// Mobile (`mobile/lib/services/remote_signer_lan_server.dart`). Corpo cru, sem envelope
/// JSON. `timeout` é o orçamento total deste request; a conexão em si é limitada pelo
/// `connect_timeout` do cliente. Só conta entrega o `200` com `X-TruthID-Ack` válido e o ack
/// esperado vem calculado de `push_over_targets` (uma vez por passada).
async fn put_session_content(
    client: &reqwest::Client,
    host: &str,
    port: u16,
    session_id: &str,
    body: &Bytes,
    expected_ack: &str,
    timeout: Duration,
) -> bool {
    let token = lan_session_token(session_id);
    let url = format!("http://{host}:{port}/session/{token}/content");
    match client
        .put(&url)
        // `Bytes::clone` só conta referência: os PUTs do lote compartilham o mesmo corpo (P51).
        .body(Bytes::copy_from_slice(body))
        .timeout(timeout)
        .send()
        .await
    {
        Ok(resp) => {
            let ack = resp
                .headers()
                .get("x-truthid-ack")
                .and_then(|value| value.to_str().ok());
            resp.status() == reqwest::StatusCode::OK && same_lan_put_ack(expected_ack, ack)
        }
        Err(_) => false,
    }
}

/// Teto por PUT em função do corpo: margem de conexão/resposta + tempo de transferência na
/// taxa mínima assumida.
fn push_timeout(body_len: usize) -> Duration {
    let transfer_ms = (body_len as u64).saturating_mul(1000) / MIN_PUSH_BYTES_PER_SEC;
    (Duration::from_millis(DEFAULT_TIMEOUT_MS) + Duration::from_millis(transfer_ms))
        .min(Duration::from_millis(MAX_PUSH_TIMEOUT_MS))
}

/// Orçamento de um PUT deste lote: o que resta até o `deadline` da sessão, limitado pelo teto
/// por corpo. `None` quando a sessão já venceu (nenhum lote novo começa).
fn batch_timeout(deadline: Instant, now: Instant, body_len: usize) -> Option<Duration> {
    let remaining = deadline.saturating_duration_since(now);
    if remaining.is_zero() {
        return None;
    }
    Some(remaining.min(push_timeout(body_len)))
}

async fn push_batch_with_ack(
    client: &reqwest::Client,
    targets: &[(String, u16)],
    session_id: &str,
    body: &Bytes,
    expected_ack: &str,
    timeout: Duration,
) -> bool {
    let mut pending: futures::stream::FuturesUnordered<_> = targets
        .iter()
        .map(|(host, port)| {
            put_session_content(
                client,
                host,
                *port,
                session_id,
                body,
                expected_ack,
                timeout,
            )
        })
        .collect();
    while let Some(ok) = pending.next().await {
        if ok {
            return true;
        }
    }
    false
}

/// Varre os alvos em lotes de `DEFAULT_CONCURRENCY`; cada lote recalcula o que resta até o
/// `deadline` monotônico da sessão e para se ele venceu. Recusa corpo acima do teto do celular
/// e calcula o ack esperado uma vez por passada (o corpo não muda entre lotes).
async fn push_over_targets(
    targets: &[(String, u16)],
    session_id: &str,
    encrypted_bytes: &[u8],
    client: &reqwest::Client,
    deadline: Instant,
) -> bool {
    if !lan_put_body_fits(encrypted_bytes.len()) {
        return false;
    }
    let expected_ack = lan_put_ack(session_id, encrypted_bytes);
    // Uma cópia por passada, depois da recusa por tamanho; cada PUT leva uma referência a ela.
    let body = Bytes::copy_from_slice(encrypted_bytes);
    for batch in targets.chunks(DEFAULT_CONCURRENCY) {
        let Some(timeout) = batch_timeout(deadline, Instant::now(), body.len()) else {
            return false;
        };
        if push_batch_with_ack(
            client,
            batch,
            session_id,
            &body,
            &expected_ack,
            timeout,
        )
        .await
        {
            return true;
        }
    }
    false
}

/// Varre os mesmos alvos que `sweep_once`, mas empurrando conteúdo em vez de
/// buscar — retorna `true` assim que algum host aceitar o PUT. Mesmo
/// espírito de "1ª passada quase sempre vazia, o chamador repete até
/// expirar" (o celular só sobe o servidor depois de escanear o QR).
/// `deadline` é o prazo monotônico da sessão; cada lote usa o restante limitado pelo teto por
/// corpo (`batch_timeout`).
pub async fn sweep_push_once(
    session_id: &str,
    encrypted_bytes: &[u8],
    client: &reqwest::Client,
    deadline: Instant,
) -> bool {
    let targets = sweep_targets();
    if targets.is_empty() {
        return false;
    }
    push_over_targets(&targets, session_id, encrypted_bytes, client, deadline).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    /// Wrapper de teste do PUT individual (produção passa por `push_over_targets`): aplica o
    /// teto do celular antes de conectar e calcula o ack esperado para este corpo.
    async fn push_session_content(
        client: &reqwest::Client,
        host: &str,
        port: u16,
        session_id: &str,
        encrypted_bytes: &[u8],
        timeout: Duration,
    ) -> bool {
        if !lan_put_body_fits(encrypted_bytes.len()) {
            return false;
        }
        let expected_ack = lan_put_ack(session_id, encrypted_bytes);
        put_session_content(
            client,
            host,
            port,
            session_id,
            &Bytes::copy_from_slice(encrypted_bytes),
            &expected_ack,
            timeout,
        )
        .await
    }

    /// Wrapper de teste de um lote (produção chama `push_batch_with_ack` com o ack já calculado).
    async fn push_batch(
        client: &reqwest::Client,
        targets: &[(String, u16)],
        session_id: &str,
        encrypted_bytes: &[u8],
        timeout: Duration,
    ) -> bool {
        if !lan_put_body_fits(encrypted_bytes.len()) {
            return false;
        }
        let expected_ack = lan_put_ack(session_id, encrypted_bytes);
        push_batch_with_ack(
            client,
            targets,
            session_id,
            &Bytes::copy_from_slice(encrypted_bytes),
            &expected_ack,
            timeout,
        )
        .await
    }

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

    // Valores de `project/vetores/lan_session_token.py` (implementação independente).
    const SESSION_HEX: &str = "000102030405060708090a0b0c0d0e0f";
    const SESSION_HEX_TOKEN: &str = "2ad01f1172ac73eb4b207ce7583569ab";
    const SESSION_ABC_TOKEN: &str = "27826b4cd1ac29ac90491703bcf4525d";

    #[test]
    fn lan_session_token_matches_the_independent_vectors() {
        assert_eq!(
            (lan_session_token(SESSION_HEX), lan_session_token("abc123")),
            (
                SESSION_HEX_TOKEN.to_string(),
                "4753825aed41a7010119ab3055ded774".to_string()
            )
        );
    }

    // Celular anterior à 2.2.11: só atende o caminho com o `sessionId`. Guarda a linha
    // e os cabeçalhos de até 2 conexões, para ver uma 2ª tentativa.
    fn spawn_old_phone(old_request_line: String) -> (u16, std::sync::mpsc::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for stream in listener.incoming().take(2) {
                let Ok(mut stream) = stream else { return };
                let mut head = Vec::new();
                let mut byte = [0u8; 1];
                while !head.ends_with(b"\r\n\r\n") {
                    if stream.read_exact(&mut byte).is_err() {
                        return;
                    }
                    head.push(byte[0]);
                }
                let head = String::from_utf8_lossy(&head).into_owned();
                let length = head
                    .lines()
                    .find_map(|line| {
                        line.to_lowercase()
                            .strip_prefix("content-length:")
                            .and_then(|v| v.trim().parse::<usize>().ok())
                    })
                    .unwrap_or(0);
                let mut body = vec![0u8; length];
                if stream.read_exact(&mut body).is_err() {
                    return;
                }
                let status = if head.starts_with(&old_request_line) {
                    "200 OK"
                } else {
                    "404 Not Found"
                };
                let answer = "{\"blob\":\"aGVsbG8=\"}";
                let response = format!(
                    "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{answer}",
                    answer.len()
                );
                // Registra antes de responder: quando o cliente volta, o pedido já está no canal.
                let _ = tx.send(head);
                let _ = stream.write_all(response.as_bytes());
            }
        });
        (port, rx)
    }

    fn request_lines(heads: &[String]) -> Vec<&str> {
        heads
            .iter()
            .filter_map(|head| head.lines().next())
            .collect()
    }

    #[tokio::test]
    async fn fetch_never_sends_the_session_id_to_a_phone_that_only_knows_it() {
        let (port, rx) = spawn_old_phone(format!("GET /session/{SESSION_HEX} "));
        let client = reqwest::Client::new();

        let blob = fetch_session_blob(&client, "127.0.0.1", port, SESSION_HEX).await;

        let heads: Vec<String> = rx.try_iter().collect();
        assert_eq!(
            request_lines(&heads),
            [format!("GET /session/{SESSION_HEX_TOKEN} HTTP/1.1")]
        );
        assert!(heads.iter().all(|head| !head.contains(SESSION_HEX)));
        assert_eq!(blob, None);
    }

    #[tokio::test]
    async fn push_never_sends_the_session_id_to_a_phone_that_only_knows_it() {
        let (port, rx) = spawn_old_phone(format!("PUT /session/{SESSION_HEX}/content "));
        let client = reqwest::Client::new();

        let ok = push_session_content(
            &client,
            "127.0.0.1",
            port,
            SESSION_HEX,
            b"hello",
            Duration::from_millis(DEFAULT_TIMEOUT_MS),
        )
        .await;

        let heads: Vec<String> = rx.try_iter().collect();
        assert_eq!(
            request_lines(&heads),
            [format!("PUT /session/{SESSION_HEX_TOKEN}/content HTTP/1.1")]
        );
        assert!(heads.iter().all(|head| !head.contains(SESSION_HEX)));
        assert!(!ok);
    }

    // Servidor de teste real (não mock) no formato de
    // `RemoteSignerLanServer.serveOnce` no Mobile, aceitando só o código: 1 GET em
    // `/session/<código>` -> `{"blob": "<base64>"}`, mesmo espírito
    // "sempre I/O real" que `remote_signer_lan_server_test.dart` já segue.
    fn spawn_test_server(token: &'static str, blob_b64: &'static str) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf);
                let request = String::from_utf8_lossy(&buf);
                let expected_path = format!("GET /session/{token} ");
                let body = format!("{{\"blob\":\"{blob_b64}\"}}");
                let response = if request.starts_with(&expected_path) {
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                        body.len(),
                        body
                    )
                } else {
                    "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".to_string()
                };
                let _ = stream.write_all(response.as_bytes());
            }
        });
        port
    }

    #[tokio::test]
    async fn fetch_session_blob_decodes_a_real_http_response() {
        let blob_b64 = "aGVsbG8="; // "hello"
        let port = spawn_test_server(SESSION_ABC_TOKEN, blob_b64);
        let client = reqwest::Client::new();

        let blob = fetch_session_blob(&client, "127.0.0.1", port, "session-abc").await;

        assert_eq!(blob, Some(b"hello".to_vec()));
    }

    #[tokio::test]
    async fn fetch_session_blob_returns_none_on_wrong_session_id() {
        let port = spawn_test_server(SESSION_ABC_TOKEN, "aGVsbG8=");
        let client = reqwest::Client::new();

        let blob = fetch_session_blob(&client, "127.0.0.1", port, "session-xyz").await;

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

    // Servidor de teste real (não mock) no formato de
    // `RemoteSignerLanServer.receiveOnce` no Mobile, aceitando só o código: 1 PUT em
    // `/session/<código>/content` -> 200 vazio, capturando o corpo
    // recebido pra comparação — mesmo espírito "sempre I/O real" de
    // `spawn_test_server` acima.
    fn spawn_test_put_server(token: &'static str) -> (u16, std::sync::mpsc::Receiver<Vec<u8>>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut header_buf = Vec::new();
                let mut byte = [0u8; 1];
                // Lê até o fim dos headers (`\r\n\r\n`) um byte de cada vez —
                // simples e suficiente pra um teste com corpo pequeno.
                while !header_buf.ends_with(b"\r\n\r\n") {
                    if stream.read_exact(&mut byte).is_err() {
                        return;
                    }
                    header_buf.push(byte[0]);
                }
                let headers = String::from_utf8_lossy(&header_buf);
                let expected_path = format!("PUT /session/{token}/content ");

                if !headers.starts_with(&expected_path) {
                    let response = "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n";
                    let _ = stream.write_all(response.as_bytes());
                    return;
                }

                let content_length = headers
                    .lines()
                    .find_map(|line| {
                        line.to_lowercase()
                            .strip_prefix("content-length:")
                            .map(|v| v.trim().to_string())
                    })
                    .and_then(|v| v.parse::<usize>().ok())
                    .unwrap_or(0);

                let mut body = vec![0u8; content_length];
                if stream.read_exact(&mut body).is_err() {
                    return;
                }

                let ack = lan_put_ack("session-abc", &body);
                let response =
                    format!("HTTP/1.1 200 OK\r\nX-TruthID-Ack: {ack}\r\nContent-Length: 0\r\n\r\n");
                let _ = stream.write_all(response.as_bytes());
                let _ = tx.send(body);
            }
        });
        (port, rx)
    }

    #[tokio::test]
    async fn push_session_content_delivers_the_exact_body() {
        let (port, rx) = spawn_test_put_server(SESSION_ABC_TOKEN);
        let client = reqwest::Client::new();
        let payload = b"encrypted-pin-content-bytes".to_vec();

        let ok = push_session_content(
            &client,
            "127.0.0.1",
            port,
            "session-abc",
            &payload,
            Duration::from_millis(DEFAULT_TIMEOUT_MS),
        )
        .await;

        assert!(ok);
        let received = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("server should have received a body");
        assert_eq!(received, payload);
    }

    #[tokio::test]
    async fn push_session_content_returns_false_on_wrong_session_id() {
        let (port, _rx) = spawn_test_put_server(SESSION_ABC_TOKEN);
        let client = reqwest::Client::new();

        let ok = push_session_content(
            &client,
            "127.0.0.1",
            port,
            "session-xyz",
            b"hello",
            Duration::from_millis(DEFAULT_TIMEOUT_MS),
        )
        .await;

        assert!(!ok);
    }

    #[tokio::test]
    async fn push_session_content_returns_false_when_nothing_listens() {
        let client = reqwest::Client::new();
        let ok = push_session_content(
            &client,
            "127.0.0.1",
            1,
            "session-abc",
            b"hello",
            Duration::from_millis(DEFAULT_TIMEOUT_MS),
        )
        .await;
        assert!(!ok);
    }

    // Servidor que responde um redirecionamento para outro endereço — prova que o cliente
    // dos canais locais não segue 3xx (um host da rede poderia desviar o GET/PUT).
    fn spawn_redirect(status: u16, target_port: u16) -> (u16, std::sync::mpsc::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut head = Vec::new();
                let mut byte = [0u8; 1];
                while !head.ends_with(b"\r\n\r\n") {
                    if stream.read_exact(&mut byte).is_err() {
                        return;
                    }
                    head.push(byte[0]);
                }
                let head_text = String::from_utf8_lossy(&head).into_owned();
                // Consome o corpo (o PUT do `/pin` tem conteúdo) antes de responder: fechar o
                // socket com bytes não lidos pode virar RST em vez da resposta 3xx.
                let content_length = head_text
                    .lines()
                    .find_map(|line| {
                        line.to_lowercase()
                            .strip_prefix("content-length:")
                            .and_then(|v| v.trim().parse::<usize>().ok())
                    })
                    .unwrap_or(0);
                let mut body = vec![0u8; content_length];
                if !body.is_empty() && stream.read_exact(&mut body).is_err() {
                    return;
                }
                let _ = tx.send(head_text);
                let response = format!(
                    "HTTP/1.1 {status} Redirect\r\nLocation: http://127.0.0.1:{target_port}/redirected\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                let _ = stream.write_all(response.as_bytes());
            }
        });
        (port, rx)
    }

    fn spawn_redirect_target() -> (u16, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().unwrap().port();
        let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = std::sync::Arc::clone(&hits);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf);
                let body = "{\"blob\":\"aGVsbG8=\"}";
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes());
            }
        });
        (port, hits)
    }

    #[tokio::test]
    async fn the_local_client_does_not_follow_a_redirect_on_the_get() {
        let client = local_http_client_builder()
            .build()
            .expect("build the local client");
        for status in [302, 307] {
            let (target_port, target_hits) = spawn_redirect_target();
            let (port, rx) = spawn_redirect(status, target_port);

            let blob = fetch_session_blob(&client, "127.0.0.1", port, "session-abc").await;

            let head = rx.try_recv().expect("the sweep must reach the LAN host");
            assert!(head.starts_with("GET /session/"), "{head}");
            assert_eq!(blob, None, "status {status}: redirect followed");
            assert_eq!(
                target_hits.load(std::sync::atomic::Ordering::SeqCst),
                0,
                "status {status}: redirect target contacted"
            );
        }
    }

    #[tokio::test]
    async fn the_local_client_does_not_follow_a_redirect_on_the_put() {
        let client = local_http_client_builder()
            .build()
            .expect("build the local client");
        for status in [302, 307] {
            let (target_port, target_hits) = spawn_redirect_target();
            let (port, rx) = spawn_redirect(status, target_port);

            let ok = push_session_content(
                &client,
                "127.0.0.1",
                port,
                "session-abc",
                b"encrypted-pin-content-bytes",
                Duration::from_millis(DEFAULT_TIMEOUT_MS),
            )
            .await;

            let head = rx.try_recv().expect("the sweep must reach the LAN host");
            assert!(head.starts_with("PUT /session/"), "{head}");
            assert!(!ok, "status {status}: redirect followed");
            assert_eq!(
                target_hits.load(std::sync::atomic::Ordering::SeqCst),
                0,
                "status {status}: redirect target contacted"
            );
        }
    }

    // `HTTP_PROXY` é lido no `build()` do cliente, então a prova do `no_proxy()` roda num
    // processo filho com o ambiente controlado (não mexe no ambiente dos outros testes).
    const PROXY_PROBE_CHILD_ENV: &str = "ANCHOR_LAN_PROXY_PROBE_CHILD";
    const PROXY_PROBE_PORT_ENV: &str = "ANCHOR_LAN_PROXY_PROBE_PORT";
    const PROXY_PROBE_SENTINEL: &str = "ANCHOR-LAN-PROXY-PROBE-OK";

    #[test]
    fn the_local_client_ignores_the_environment_proxy() {
        let port = spawn_test_server(SESSION_ABC_TOKEN, "aGVsbG8=");
        let exe = std::env::current_exe().expect("the test binary path");
        let output = std::process::Command::new(exe)
            .args([
                "--exact",
                "lan_sweep::tests::the_environment_proxy_probe_child",
                "--nocapture",
            ])
            .env(PROXY_PROBE_CHILD_ENV, "1")
            .env(PROXY_PROBE_PORT_ENV, port.to_string())
            .env("HTTP_PROXY", "http://127.0.0.1:1")
            .env("http_proxy", "http://127.0.0.1:1")
            .env_remove("NO_PROXY")
            .env_remove("no_proxy")
            .env_remove("ALL_PROXY")
            .env_remove("all_proxy")
            .env_remove("HTTPS_PROXY")
            .env_remove("https_proxy")
            .env_remove("REQUEST_METHOD")
            .output()
            .expect("run the proxy probe child");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success() && stdout.contains(PROXY_PROBE_SENTINEL),
            "child failed ({}):\nstdout: {stdout}\nstderr: {stderr}",
            output.status
        );
    }

    #[tokio::test]
    async fn the_environment_proxy_probe_child() {
        if std::env::var_os(PROXY_PROBE_CHILD_ENV).is_none() {
            return;
        }
        let port: u16 = std::env::var(PROXY_PROBE_PORT_ENV)
            .expect("probe port")
            .parse()
            .expect("probe port number");

        let default = reqwest::Client::new();
        assert_eq!(
            fetch_session_blob(&default, "127.0.0.1", port, "session-abc").await,
            None,
            "premise: the default client obeys HTTP_PROXY"
        );

        let client = local_http_client_builder()
            .build()
            .expect("build the local client");
        let blob = fetch_session_blob(&client, "127.0.0.1", port, "session-abc").await;
        assert_eq!(
            blob,
            Some(b"hello".to_vec()),
            "proxy honored by the local client"
        );
        println!("{PROXY_PROBE_SENTINEL}");
    }

    // Servidor que lê o corpo devagar (taxa fixa) antes de responder 200 — simula o envio do
    // banco por Wi-Fi e mede se o orçamento do PUT cobre o tempo de transferência.
    fn spawn_throttled_put_server(
        token: &'static str,
        bytes_per_sec: u64,
    ) -> (u16, std::sync::mpsc::Receiver<Vec<u8>>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut head = Vec::new();
                let mut byte = [0u8; 1];
                while !head.ends_with(b"\r\n\r\n") {
                    if stream.read_exact(&mut byte).is_err() {
                        return;
                    }
                    head.push(byte[0]);
                }
                let head = String::from_utf8_lossy(&head).into_owned();
                let expected_path = format!("PUT /session/{token}/content ");
                if !head.starts_with(&expected_path) {
                    let _ =
                        stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
                    return;
                }
                let length = head
                    .lines()
                    .find_map(|line| {
                        line.to_lowercase()
                            .strip_prefix("content-length:")
                            .and_then(|v| v.trim().parse::<usize>().ok())
                    })
                    .unwrap_or(0);
                let mut body = vec![0u8; length];
                let chunk = 32 * 1024;
                let mut got = 0;
                while got < length {
                    let n = chunk.min(length - got);
                    if stream.read_exact(&mut body[got..got + n]).is_err() {
                        return;
                    }
                    got += n;
                    let pause_us = (n as u64 * 1_000_000) / bytes_per_sec;
                    std::thread::sleep(Duration::from_micros(pause_us));
                }
                let ack = lan_put_ack("session-abc", &body);
                let response =
                    format!("HTTP/1.1 200 OK\r\nX-TruthID-Ack: {ack}\r\nContent-Length: 0\r\n\r\n");
                let _ = stream.write_all(response.as_bytes());
                let _ = tx.send(body);
            }
        });
        (port, rx)
    }

    // Servidor que aceita a conexão e nunca responde — segura o PUT até o timeout do cliente.
    // Avisa no canal quando o cliente fecha a conexão (futuro cancelado).
    fn spawn_silent_put_server() -> (u16, std::sync::mpsc::Receiver<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 256];
                loop {
                    match stream.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {}
                    }
                }
                let _ = tx.send(());
            }
        });
        (port, rx)
    }

    #[tokio::test]
    async fn a_slow_upload_fits_in_the_session_budget() {
        let rate = 1_048_576u64;
        let (port, rx) = spawn_throttled_put_server(SESSION_ABC_TOKEN, rate);
        let client = local_http_client_builder()
            .build()
            .expect("build the local client");
        let payload = vec![7u8; 2 * 1024 * 1024];

        let ok = push_session_content(
            &client,
            "127.0.0.1",
            port,
            "session-abc",
            &payload,
            Duration::from_secs(5),
        )
        .await;

        assert!(ok, "a 2 MiB upload at 1 MiB/s (~2 s) must fit a 5 s budget");
        let received = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("server received the body");
        assert_eq!(received, payload);
    }

    #[tokio::test]
    async fn push_session_content_honors_the_budget_on_a_silent_server() {
        let (port, _closed) = spawn_silent_put_server();
        let client = local_http_client_builder()
            .build()
            .expect("build the local client");

        let started = std::time::Instant::now();
        let ok = push_session_content(
            &client,
            "127.0.0.1",
            port,
            "session-abc",
            b"hello",
            Duration::from_millis(1500),
        )
        .await;
        let elapsed = started.elapsed();

        assert!(!ok);
        assert!(
            elapsed >= Duration::from_millis(1400) && elapsed < Duration::from_secs(4),
            "PUT should wait for the 1.5 s budget, took {elapsed:?}"
        );
    }

    #[tokio::test]
    async fn push_batch_returns_on_the_first_success_without_waiting_for_a_slow_host() {
        let (slow_port, _slow_closed) = spawn_silent_put_server();
        let (fast_port, _body) = spawn_test_put_server(SESSION_ABC_TOKEN);
        let client = local_http_client_builder()
            .build()
            .expect("build the local client");
        let targets = vec![
            ("127.0.0.1".to_string(), slow_port),
            ("127.0.0.1".to_string(), fast_port),
        ];

        let started = std::time::Instant::now();
        let ok = push_batch(
            &client,
            &targets,
            "session-abc",
            b"hello",
            Duration::from_secs(5),
        )
        .await;
        let elapsed = started.elapsed();

        assert!(ok);
        assert!(
            elapsed < Duration::from_secs(2),
            "waited for the slow host: {elapsed:?}"
        );
    }

    #[tokio::test]
    async fn the_connect_phase_stays_bounded_with_a_long_budget() {
        let client = local_http_client_builder()
            .build()
            .expect("build the local client");
        let started = std::time::Instant::now();
        // TEST-NET-1: nenhum host responde SYN; o connect_timeout do builder corta em 800 ms.
        let ok = push_session_content(
            &client,
            "192.0.2.1",
            48050,
            "session-abc",
            b"hello",
            Duration::from_secs(5),
        )
        .await;
        let elapsed = started.elapsed();

        println!("connect took {elapsed:?}");
        assert!(!ok);
        assert!(
            elapsed >= Duration::from_millis(500) && elapsed < Duration::from_secs(3),
            "connect not bounded by the 800 ms connect_timeout: {elapsed:?}"
        );
    }

    #[test]
    fn batch_timeout_caps_by_body_size_and_stops_at_the_deadline() {
        let now = Instant::now();
        assert_eq!(
            batch_timeout(now + Duration::from_secs(60), now, 0),
            Some(Duration::from_millis(800))
        );
        assert_eq!(
            batch_timeout(now + Duration::from_secs(60), now, 2 * 1024 * 1024),
            Some(Duration::from_millis(4800))
        );
        assert_eq!(
            batch_timeout(now + Duration::from_secs(3), now, 2 * 1024 * 1024),
            Some(Duration::from_secs(3))
        );
        assert_eq!(
            batch_timeout(now + Duration::from_secs(300), now, 100 * 1024 * 1024),
            Some(Duration::from_millis(102_000))
        );
        assert_eq!(batch_timeout(now, now, 10), None);
        assert_eq!(batch_timeout(now - Duration::from_millis(1), now, 10), None);
    }

    #[test]
    fn sweep_push_once_passes_the_deadline_to_push_over_targets() {
        const SOURCE: &str = include_str!("lan_sweep.rs");
        let production = SOURCE.split("#[cfg(test)]").next().unwrap_or(SOURCE);
        let start = production
            .find("pub async fn sweep_push_once(")
            .expect("sweep_push_once in production");
        let body = &production[start..];
        assert!(body.contains("let targets = sweep_targets();"));
        assert!(body.contains(
            "push_over_targets(&targets, session_id, encrypted_bytes, client, deadline).await"
        ));
    }

    #[tokio::test]
    async fn a_later_batch_is_not_started_after_the_deadline() {
        let (slow_port, _closed) = spawn_silent_put_server();
        let (fast_port, fast_body) = spawn_test_put_server(SESSION_ABC_TOKEN);
        let client = local_http_client_builder()
            .build()
            .expect("build the local client");
        let mut targets: Vec<(String, u16)> = (0..DEFAULT_CONCURRENCY)
            .map(|_| ("127.0.0.1".to_string(), slow_port))
            .collect();
        targets.push(("127.0.0.1".to_string(), fast_port));
        let deadline = Instant::now() + Duration::from_millis(300);

        let started = Instant::now();
        let ok = push_over_targets(&targets, "session-abc", b"hello", &client, deadline).await;
        let elapsed = started.elapsed();

        assert!(!ok, "a batch after the deadline must not reach the phone");
        assert!(
            fast_body.try_recv().is_err(),
            "a later batch reached the phone after the deadline"
        );
        assert!(
            elapsed < Duration::from_secs(2),
            "sweep overran the deadline: {elapsed:?}"
        );
    }

    // `project/vetores/lan_put_ack.py` (implementação independente em Python, stdlib):
    // HMAC-SHA256(key = UTF-8 do `sessionId`, msg = b"TruthID LAN PUT ack v1" + corpo), hex.
    const ACK_SESSION_ABC_HELLO: &str =
        "15cf02ef952518c27c9705341b64557fdd2e2cc56a030f4c60c70262bf4cf574";
    const ACK_SESSION_ABC_ENCRYPTED: &str =
        "c1920f887334f72f20d41f1c05c03d41fe49f27996fc6107ff8a306958522237";

    // Servidor PUT real para os testes de ack (P50): lê o corpo inteiro e responde com o status
    // e o cabeçalho `X-TruthID-Ack` fixos recebidos (literais do vetor independente). O corpo
    // vai no canal para a premissa de que o PUT chegou de verdade.
    fn spawn_put_responder(
        token: &'static str,
        status_line: &'static str,
        ack: Option<&'static str>,
    ) -> (u16, std::sync::mpsc::Receiver<Vec<u8>>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut header_buf = Vec::new();
                let mut byte = [0u8; 1];
                while !header_buf.ends_with(b"\r\n\r\n") {
                    if stream.read_exact(&mut byte).is_err() {
                        return;
                    }
                    header_buf.push(byte[0]);
                }
                let headers = String::from_utf8_lossy(&header_buf);
                let expected_path = format!("PUT /session/{token}/content ");
                let content_length = headers
                    .lines()
                    .find_map(|line| {
                        line.to_lowercase()
                            .strip_prefix("content-length:")
                            .and_then(|v| v.trim().parse::<usize>().ok())
                    })
                    .unwrap_or(0);
                let mut body = vec![0u8; content_length];
                if !body.is_empty() && stream.read_exact(&mut body).is_err() {
                    return;
                }
                let _ = tx.send(body);
                if !headers.starts_with(&expected_path) {
                    let _ =
                        stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
                    return;
                }
                let ack_header = ack
                    .map(|value| format!("X-TruthID-Ack: {value}\r\n"))
                    .unwrap_or_default();
                let response =
                    format!("HTTP/1.1 {status_line}\r\n{ack_header}Content-Length: 0\r\n\r\n");
                let _ = stream.write_all(response.as_bytes());
            }
        });
        (port, rx)
    }

    fn spawn_accept_counter() -> (u16, std::sync::mpsc::Receiver<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            if let Ok((_stream, _)) = listener.accept() {
                let _ = tx.send(());
            }
        });
        (port, rx)
    }

    #[tokio::test]
    async fn push_session_content_refuses_a_200_without_the_ack_and_accepts_the_vector_ack() {
        let client = local_http_client_builder()
            .build()
            .expect("build the local client");

        let (no_ack_port, no_ack_body) = spawn_put_responder(SESSION_ABC_TOKEN, "200 OK", None);
        let ok_without_ack = push_session_content(
            &client,
            "127.0.0.1",
            no_ack_port,
            "session-abc",
            b"hello",
            Duration::from_millis(DEFAULT_TIMEOUT_MS),
        )
        .await;
        let received = no_ack_body
            .recv_timeout(Duration::from_secs(2))
            .expect("the 200-without-ack server should receive the body");
        assert_eq!(received, b"hello");
        assert!(
            !ok_without_ack,
            "a 200 without X-TruthID-Ack must not count as delivery"
        );

        let (ack_port, ack_body) =
            spawn_put_responder(SESSION_ABC_TOKEN, "200 OK", Some(ACK_SESSION_ABC_HELLO));
        let ok_with_ack = push_session_content(
            &client,
            "127.0.0.1",
            ack_port,
            "session-abc",
            b"hello",
            Duration::from_millis(DEFAULT_TIMEOUT_MS),
        )
        .await;
        let received = ack_body
            .recv_timeout(Duration::from_secs(2))
            .expect("the valid-ack server should receive the body");
        assert_eq!(received, b"hello");
        assert!(
            ok_with_ack,
            "200 with the vector ack must count as delivery"
        );
    }

    #[tokio::test]
    async fn push_session_content_requires_status_200_with_a_valid_ack() {
        let client = local_http_client_builder()
            .build()
            .expect("build the local client");
        for status_line in ["204 No Content", "201 Created"] {
            let (port, body_rx) =
                spawn_put_responder(SESSION_ABC_TOKEN, status_line, Some(ACK_SESSION_ABC_HELLO));
            let ok = push_session_content(
                &client,
                "127.0.0.1",
                port,
                "session-abc",
                b"hello",
                Duration::from_millis(DEFAULT_TIMEOUT_MS),
            )
            .await;
            let received = body_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("server should receive the body");
            assert_eq!(received, b"hello");
            assert!(!ok, "status {status_line} must not count as delivery");
        }
        let (port, _rx) =
            spawn_put_responder(SESSION_ABC_TOKEN, "200 OK", Some(ACK_SESSION_ABC_HELLO));
        let ok = push_session_content(
            &client,
            "127.0.0.1",
            port,
            "session-abc",
            b"hello",
            Duration::from_millis(DEFAULT_TIMEOUT_MS),
        )
        .await;
        assert!(ok, "control: 200 with the vector ack is accepted");
    }

    #[tokio::test]
    async fn push_session_content_rejects_a_wrong_ack() {
        let client = local_http_client_builder()
            .build()
            .expect("build the local client");
        let wrong_acks = [
            ("another body's ack", ACK_SESSION_ABC_ENCRYPTED),
            ("truncated", "deadbeef"),
            (
                "first character changed",
                "05cf02ef952518c27c9705341b64557fdd2e2cc56a030f4c60c70262bf4cf574",
            ),
            (
                "uppercase hex",
                "15CF02EF952518C27C9705341B64557FDD2E2CC56A030F4C60C70262BF4CF574",
            ),
            ("empty", ""),
        ];
        let mut accepted: Vec<&str> = Vec::new();
        for (label, ack) in wrong_acks {
            let (port, body_rx) = spawn_put_responder(SESSION_ABC_TOKEN, "200 OK", Some(ack));
            let ok = push_session_content(
                &client,
                "127.0.0.1",
                port,
                "session-abc",
                b"hello",
                Duration::from_millis(DEFAULT_TIMEOUT_MS),
            )
            .await;
            let _ = body_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("server should receive the body");
            if ok {
                accepted.push(label);
            }
        }
        assert!(accepted.is_empty(), "wrong acks accepted: {accepted:?}");

        let (port, _rx) =
            spawn_put_responder(SESSION_ABC_TOKEN, "200 OK", Some(ACK_SESSION_ABC_HELLO));
        let ok = push_session_content(
            &client,
            "127.0.0.1",
            port,
            "session-abc",
            b"hello",
            Duration::from_millis(DEFAULT_TIMEOUT_MS),
        )
        .await;
        assert!(ok, "control: the vector ack is accepted");
    }

    #[tokio::test]
    async fn push_batch_does_not_treat_an_unauthenticated_200_as_success() {
        let client = local_http_client_builder()
            .build()
            .expect("build the local client");

        let (fake_port, _fake_body) = spawn_put_responder(SESSION_ABC_TOKEN, "200 OK", None);
        let (silent_port, _silent_closed) = spawn_silent_put_server();
        let targets = vec![
            ("127.0.0.1".to_string(), fake_port),
            ("127.0.0.1".to_string(), silent_port),
        ];
        let started = std::time::Instant::now();
        let ok = push_batch(
            &client,
            &targets,
            "session-abc",
            b"hello",
            Duration::from_millis(500),
        )
        .await;
        let elapsed = started.elapsed();
        assert!(!ok, "an unauthenticated 200 must not end the batch");
        assert!(
            elapsed >= Duration::from_millis(300),
            "batch returned after {elapsed:?}, before the silent host's budget"
        );

        let (fake_port, _fake_body) = spawn_put_responder(SESSION_ABC_TOKEN, "200 OK", None);
        let (phone_port, phone_body) =
            spawn_put_responder(SESSION_ABC_TOKEN, "200 OK", Some(ACK_SESSION_ABC_HELLO));
        let targets = vec![
            ("127.0.0.1".to_string(), fake_port),
            ("127.0.0.1".to_string(), phone_port),
        ];
        let ok = push_batch(
            &client,
            &targets,
            "session-abc",
            b"hello",
            Duration::from_millis(DEFAULT_TIMEOUT_MS),
        )
        .await;
        assert!(
            ok,
            "the batch must continue to the phone with the valid ack"
        );
        let received = phone_body
            .recv_timeout(Duration::from_secs(2))
            .expect("the phone should receive the body");
        assert_eq!(received, b"hello");
    }

    #[tokio::test]
    async fn push_session_content_refuses_a_body_above_the_phone_cap_before_connecting() {
        let client = local_http_client_builder()
            .build()
            .expect("build the local client");
        let (ok_port, ok_body) =
            spawn_put_responder(SESSION_ABC_TOKEN, "200 OK", Some(ACK_SESSION_ABC_HELLO));
        let ok = push_session_content(
            &client,
            "127.0.0.1",
            ok_port,
            "session-abc",
            b"hello",
            Duration::from_millis(DEFAULT_TIMEOUT_MS),
        )
        .await;
        assert!(
            ok,
            "control: a small body reaches the server and is accepted"
        );
        assert_eq!(
            ok_body.recv_timeout(Duration::from_secs(2)).expect("body"),
            b"hello"
        );

        // `RemoteSignerLanServer.maxPutBodyBytes` do TruthID é 50 * 1024 * 1024.
        let oversized = vec![0u8; 50 * 1024 * 1024 + 1];
        let (cap_port, accepted) = spawn_accept_counter();
        let ok = push_session_content(
            &client,
            "127.0.0.1",
            cap_port,
            "session-abc",
            &oversized,
            Duration::from_millis(DEFAULT_TIMEOUT_MS),
        )
        .await;
        assert!(!ok);
        assert!(
            accepted.recv_timeout(Duration::from_millis(500)).is_err(),
            "the client connected with a body above the phone cap"
        );
    }

    #[test]
    fn lan_put_ack_matches_the_independent_vectors() {
        let cases: [(&str, &[u8], &str); 7] = [
            (
                "000102030405060708090a0b0c0d0e0f",
                &[9, 8, 7],
                "ac948c821bc1a5afff2cb0b21ad02bce304529f70bd177b1c83bfe3bf10fc07e",
            ),
            (
                "000102030405060708090a0b0c0d0e0f",
                &[4, 5, 6],
                "4955170778baaa0827a98df96707c39002c6afd40a951546857e0d0a06db4792",
            ),
            (
                "ffffffffffffffffffffffffffffffff",
                &[9, 8, 7],
                "703c49e4ca0a8dc3f75a6ab6d08e09864c96221e741125a7c3706989327ff60c",
            ),
            (
                "abc123",
                &[9, 8, 7, 6, 5],
                "f25c2b97f80c38d68396a7d9370a47eef63a93d19237b6b8ba080057212eb792",
            ),
            (
                "000102030405060708090a0b0c0d0e0f",
                b"",
                "9b71f1f7432faba8d7103996cc8f39afa15f62c2bc4ea5300f093854ea31cbb9",
            ),
            ("session-abc", b"hello", ACK_SESSION_ABC_HELLO),
            (
                "session-abc",
                b"encrypted-pin-content-bytes",
                ACK_SESSION_ABC_ENCRYPTED,
            ),
        ];
        let wrong: Vec<String> = cases
            .iter()
            .filter_map(|(session_id, body, expected)| {
                let actual = lan_put_ack(session_id, body);
                (actual != *expected)
                    .then(|| format!("{session_id} {body:?}: got {actual}, want {expected}"))
            })
            .collect();
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    #[test]
    fn same_lan_put_ack_compares_the_whole_ack() {
        let cases: [(&str, Option<&str>, bool); 6] = [
            ("abc", Some("abc"), true),
            ("abc", Some("abd"), false),
            ("abc", Some("ab"), false),
            ("abc", Some("abcd"), false),
            ("abc", None, false),
            ("", Some(""), true),
        ];
        let wrong: Vec<String> = cases
            .iter()
            .filter_map(|(expected, actual, want)| {
                let got = same_lan_put_ack(expected, *actual);
                (got != *want).then(|| format!("{expected:?} vs {actual:?}: got {got}"))
            })
            .collect();
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    #[test]
    fn lan_put_body_fits_accepts_the_phone_cap_and_rejects_above_it() {
        assert_eq!(LAN_PUT_MAX_BODY_BYTES, 50 * 1024 * 1024);
        assert!(lan_put_body_fits(0));
        assert!(lan_put_body_fits(LAN_PUT_MAX_BODY_BYTES - 1));
        assert!(lan_put_body_fits(LAN_PUT_MAX_BODY_BYTES));
        assert!(!lan_put_body_fits(LAN_PUT_MAX_BODY_BYTES + 1));
        assert!(!lan_put_body_fits(usize::MAX));
    }

    #[tokio::test]
    async fn push_over_targets_requires_the_ack_in_the_batch_path() {
        let client = local_http_client_builder()
            .build()
            .expect("build the local client");

        let (fake_port, _fake_body) = spawn_put_responder(SESSION_ABC_TOKEN, "200 OK", None);
        let (phone_port, phone_body) =
            spawn_put_responder(SESSION_ABC_TOKEN, "200 OK", Some(ACK_SESSION_ABC_HELLO));
        let targets = vec![
            ("127.0.0.1".to_string(), fake_port),
            ("127.0.0.1".to_string(), phone_port),
        ];
        let deadline = Instant::now() + Duration::from_secs(2);
        let ok = push_over_targets(&targets, "session-abc", b"hello", &client, deadline).await;
        assert!(
            ok,
            "the batch path must skip the unauthenticated 200 and accept the phone's ack"
        );
        let received = phone_body
            .recv_timeout(Duration::from_secs(2))
            .expect("the phone should receive the body");
        assert_eq!(received, b"hello");

        let (fake_port, _fake_body) = spawn_put_responder(SESSION_ABC_TOKEN, "200 OK", None);
        let (silent_port, _silent_closed) = spawn_silent_put_server();
        let targets = vec![
            ("127.0.0.1".to_string(), fake_port),
            ("127.0.0.1".to_string(), silent_port),
        ];
        let deadline = Instant::now() + Duration::from_millis(700);
        let ok = push_over_targets(&targets, "session-abc", b"hello", &client, deadline).await;
        assert!(!ok, "an unauthenticated 200 must not end the batch path");
    }

    #[tokio::test]
    async fn push_over_targets_refuses_a_body_above_the_phone_cap_before_connecting() {
        let client = local_http_client_builder()
            .build()
            .expect("build the local client");
        let oversized = vec![0u8; LAN_PUT_MAX_BODY_BYTES + 1];
        let (cap_port, accepted) = spawn_accept_counter();
        let targets = vec![("127.0.0.1".to_string(), cap_port)];
        let deadline = Instant::now() + Duration::from_secs(1);
        let ok = push_over_targets(&targets, "session-abc", &oversized, &client, deadline).await;
        assert!(!ok);
        assert!(
            accepted.recv_timeout(Duration::from_millis(300)).is_err(),
            "the batch path connected with a body above the phone cap"
        );
    }

    #[tokio::test]
    async fn push_over_targets_copies_the_body_once_not_once_per_target() {
        use crate::test_support::{count_allocations_of_at_least, counted_allocations};

        let client = local_http_client_builder()
            .build()
            .expect("build the local client");
        // Um alvo a mais que o lote: a cópia é por passada, não por lote.
        let body = vec![7u8; 256 * 1024];
        let servers: Vec<_> = (0..=DEFAULT_CONCURRENCY)
            .map(|_| spawn_put_responder(SESSION_ABC_TOKEN, "200 OK", None))
            .collect();
        let targets: Vec<(String, u16)> = servers
            .iter()
            .map(|(port, _)| ("127.0.0.1".to_string(), *port))
            .collect();
        let deadline = Instant::now() + Duration::from_secs(10);

        // `#[tokio::test]` roda os PUTs nesta thread; os servidores falsos rodam em outras.
        count_allocations_of_at_least(body.len());
        let ok = push_over_targets(&targets, "session-abc", &body, &client, deadline).await;
        let copies = counted_allocations();

        assert!(!ok, "premise: no server sends the ack, so every PUT runs");
        for (_, received) in &servers {
            let received = received
                .recv_timeout(Duration::from_secs(5))
                .expect("premise: the server got the PUT");
            assert_eq!(received, body);
        }
        assert_eq!(copies, 1, "body-sized allocations for two batches");
    }
}
