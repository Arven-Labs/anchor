//! Login no portal do arven pelo navegador do sistema (OAuth 2.0 com PKCE e retorno em loopback,
//! ADR 0011 do arven, itens 3 a 6). Não grava nada: devolve um `Grant` para quem chama conferir a
//! conta antes de `portal::save_credential`. Sem chamador de produção; o `allow(dead_code)` está no
//! módulo pai.
//!
//! Limite conhecido: quem ler a URL aberta (argumento do `xdg-open`) pode aprovar com outra conta e
//! entregar o code à porta local. O PKCE não cobre isso; a tela precisa mostrar a conta ligada.

use std::collections::VecDeque;
use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use rand::rngs::OsRng;
use rand::RngCore;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::{AbortHandle, JoinSet};
use zeroize::Zeroizing;

use super::portal::{Grant, Portal, PortalError, CLIENT_ID};

/// Maior espera aceita pelo retorno do navegador.
pub(crate) const MAX_LOGIN_WAIT: Duration = Duration::from_secs(15 * 60);
/// Caminho fixo do `redirect_uri`.
const CALLBACK_PATH: &str = "/callback";
/// Prazo total de uma conexão local, do aceite à resposta.
const CONNECTION_DEADLINE: Duration = Duration::from_secs(10);
/// Teto da linha de pedido mais cabeçalhos. Folgado porque o navegador manda à porta local os
/// cookies de qualquer servidor em `127.0.0.1`.
const MAX_HEAD_BYTES: usize = 64 * 1024;
/// Conexões locais simultâneas; a seguinte derruba a mais antiga.
const MAX_CONNECTIONS: usize = 16;
/// Teto do `code` recebido. **Hipótese**: o portal não existe.
const MAX_CODE_BYTES: usize = 512;

const PAGE: &str = "<!doctype html><meta charset=\"utf-8\"><p>You can close this tab and go back to Anchor.</p>\n";
const NOT_FOUND: &str = "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";

/// Identidade desta instalação no portal: 32 hex minúsculos. Quem a guarda é quem chama o login.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DeviceId(String);

impl DeviceId {
    pub(crate) fn parse(raw: &str) -> Option<DeviceId> {
        let valid = raw.len() == 32 && raw.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
        valid.then(|| DeviceId(raw.to_owned()))
    }

    pub(crate) fn generate() -> DeviceId {
        let mut bytes = [0u8; 16];
        OsRng.fill_bytes(&mut bytes);
        DeviceId(hex::encode(bytes))
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LoginError {
    /// Há um login em andamento, um `Grant` não largado ou uma gravação presa no keyring.
    Busy,
    InvalidDeadline,
    Listener,
    Browser,
    TimedOut,
    /// `access_denied`: a pessoa cancelou, ou o portal não deixou (limite, sem assinatura).
    Denied,
    /// Outro `error` no retorno.
    Rejected,
    Portal(PortalError),
}

/// O que um retorno válido do navegador diz.
enum Callback {
    Code(Zeroizing<String>),
    Denied,
    Rejected,
}

/// 32 bytes do CSPRNG em base64url sem padding (43 caracteres): o `state` e o `code_verifier`.
fn random_token() -> String {
    let mut bytes = Zeroizing::new([0u8; 32]);
    OsRng.fill_bytes(&mut bytes[..]);
    URL_SAFE_NO_PAD.encode(&bytes[..])
}

/// O `code_challenge` `S256` de um verifier (RFC 7636 §4.2).
pub(super) fn pkce_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

/// Lê um pedido local. `None` é "não é o nosso retorno": a espera continua.
fn read_callback(head: &[u8], state: &str) -> Option<Callback> {
    // Só a primeira linha interessa: um cabeçalho fora de UTF-8 não invalida o retorno.
    let end = head.windows(2).position(|window| window == b"\r\n")?;
    let line = std::str::from_utf8(&head[..end]).ok()?;
    let mut parts = line.split(' ');
    let (Some("GET"), Some(target), Some(version), None) = (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return None;
    };
    let (path, query) = target.split_once('?')?;
    if !version.starts_with("HTTP/1.") || path != CALLBACK_PATH {
        return None;
    }
    let (mut states, mut codes, mut errors) = (Vec::new(), Vec::new(), Vec::new());
    // Parâmetro desconhecido é ignorado (RFC 6749 §4.1.2); repetido invalida o pedido.
    for (name, value) in form_urlencoded::parse(query.as_bytes()) {
        match name.as_ref() {
            "state" => states.push(value),
            "code" => codes.push(value),
            "error" => errors.push(value),
            _ => {}
        }
    }
    if states.len() != 1 || states[0] != state {
        return None;
    }
    match (codes.as_slice(), errors.as_slice()) {
        ([code], []) if (1..=MAX_CODE_BYTES).contains(&code.len()) && code.bytes().all(|b| b.is_ascii_graphic()) => {
            Some(Callback::Code(Zeroizing::new(code.to_string())))
        }
        ([], [error]) if error == "access_denied" => Some(Callback::Denied),
        ([], [_]) => Some(Callback::Rejected),
        _ => None,
    }
}

/// A resposta fixa: não ecoa nada do pedido e não carrega recurso nenhum.
fn page() -> String {
    format!(
        "HTTP/1.1 200 OK\r\n\
         Content-Type: text/html; charset=utf-8\r\n\
         Content-Length: {}\r\n\
         Cache-Control: no-store\r\n\
         Referrer-Policy: no-referrer\r\n\
         Content-Security-Policy: default-src 'none'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'\r\n\
         X-Content-Type-Options: nosniff\r\n\
         Connection: close\r\n\r\n{PAGE}",
        PAGE.len()
    )
}

/// Os cabeçalhos até a linha em branco, ou `None` se a conexão fecha ou passa do teto antes.
async fn read_head(stream: &mut TcpStream) -> Option<Zeroizing<Vec<u8>>> {
    let mut head = Zeroizing::new(vec![0u8; MAX_HEAD_BYTES]);
    let mut len = 0;
    while len < MAX_HEAD_BYTES {
        let read = stream.read(&mut head[len..]).await.ok()?;
        if read == 0 {
            return None;
        }
        // Procura só a partir do que chegou agora (o fim pode ter começado 3 bytes antes).
        let from = len.saturating_sub(3);
        len += read;
        if head[from..len].windows(4).any(|window| window == b"\r\n\r\n") {
            head.truncate(len);
            return Some(head);
        }
    }
    None
}

async fn answer(mut stream: TcpStream, state: Arc<str>) -> Option<Callback> {
    let callback = read_head(&mut stream).await.and_then(|head| read_callback(&head, &state));
    let response = if callback.is_some() { page() } else { NOT_FOUND.to_owned() };
    // A aba pode já ter fechado: o retorno vale mesmo sem a página chegar.
    let _ = stream.write_all(response.as_bytes()).await;
    let _ = stream.shutdown().await;
    callback
}

/// Espera o primeiro retorno válido. As conexões vivem numa `JoinSet`, então morrem junto com este
/// futuro.
async fn wait_for_callback(listener: TcpListener, state: Arc<str>) -> Callback {
    let mut connections: JoinSet<Option<Callback>> = JoinSet::new();
    let mut running: VecDeque<AbortHandle> = VecDeque::new();
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let Ok((stream, _)) = accepted else {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                };
                running.retain(|connection| !connection.is_finished());
                if running.len() >= MAX_CONNECTIONS {
                    if let Some(oldest) = running.pop_front() {
                        oldest.abort();
                    }
                }
                let state = Arc::clone(&state);
                running.push_back(connections.spawn(async move {
                    tokio::time::timeout(CONNECTION_DEADLINE, answer(stream, state)).await.ok().flatten()
                }));
            }
            Some(done) = connections.join_next() => {
                if let Ok(Some(callback)) = done {
                    return callback;
                }
            }
        }
    }
}

/// Abre o `authorize` no navegador, espera o retorno em `127.0.0.1` e troca o code.
/// `deadline` vale só para a espera: cortar a troca perderia uma credencial já emitida.
///
/// Largar o futuro antes do retorno do navegador é seguro; durante a troca, a credencial já
/// emitida se perde e ocupa uma vaga no portal até um novo login com o mesmo `device_id`, a
/// revogação no portal ou a expiração por falta de uso (ADR 0011 do arven, itens 6 e 8).
/// As opções de socket do RFC 8252 (apêndice B) não são ajustadas.
pub(crate) async fn login<B>(
    portal: &Portal,
    device_id: &DeviceId,
    open_browser: B,
    deadline: Duration,
) -> Result<Grant, LoginError>
where
    B: FnOnce(&str) -> Result<(), ()> + Send,
{
    if deadline.is_zero() || deadline > MAX_LOGIN_WAIT {
        return Err(LoginError::InvalidDeadline);
    }
    let ticket = portal.begin_login().ok_or(LoginError::Busy)?;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.map_err(|_| LoginError::Listener)?;
    let port = listener.local_addr().map_err(|_| LoginError::Listener)?.port();
    let redirect_uri = format!("http://127.0.0.1:{port}{CALLBACK_PATH}");
    let verifier = Zeroizing::new(random_token());
    let state: Arc<str> = random_token().into();
    let query = form_urlencoded::Serializer::new(String::new())
        .append_pair("response_type", "code")
        .append_pair("client_id", CLIENT_ID)
        .append_pair("redirect_uri", &redirect_uri)
        .append_pair("code_challenge", &pkce_challenge(&verifier))
        .append_pair("code_challenge_method", "S256")
        .append_pair("state", &state)
        .append_pair("device_id", device_id.as_str())
        .finish();
    open_browser(&format!("{}?{query}", portal.authorize_url())).map_err(|()| LoginError::Browser)?;

    let callback = tokio::time::timeout(deadline, wait_for_callback(listener, state))
        .await
        .map_err(|_| LoginError::TimedOut)?;
    let code = match callback {
        Callback::Code(code) => code,
        Callback::Denied => return Err(LoginError::Denied),
        Callback::Rejected => return Err(LoginError::Rejected),
    };
    let mut grant =
        tokio::time::timeout(deadline, portal.exchange(&code, &verifier, &redirect_uri, device_id.as_str()))
            .await
            .map_err(|_| LoginError::TimedOut)?
            .map_err(LoginError::Portal)?;
    grant.hold(ticket);
    Ok(grant)
}
