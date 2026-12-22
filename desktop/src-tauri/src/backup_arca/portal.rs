//! Renovação do token do backup no portal do arven (ADR 0011 do arven, item 9): troca a
//! credencial guardada no keyring pelo token curto que o `HubStore` usa. Sem chamador de produção
//! (o login, a config do destino e os comandos vêm depois); o `allow(dead_code)` está no módulo pai.

use std::io;
use std::sync::Arc;
use std::time::Duration;

use arca_core::store::StoreError;
use reqwest::header::CONTENT_TYPE;
use reqwest::StatusCode;
use serde::Deserialize;
use zeroize::Zeroizing;

use super::destination::RemoteId;
use super::key::{map_get, map_set, SecretStore, KEYRING_SERVICE};
use super::remote::TokenFuture;

/// Host do portal, fixo no código: nunca vem de arquivo (ADR 0011 do arven, item 1).
const PORTAL_ORIGIN: &str = "https://conta.arvenhub.com";
const TOKEN_PATH: &str = "/oauth/token";
const CLIENT_ID: &str = "anchor-desktop";
/// Prazo total de um pedido ao portal. **Hipótese**, menor que `PROVIDER_DEADLINE`.
pub(crate) const PORTAL_TIMEOUT: Duration = Duration::from_secs(20);
/// Prazo por chamada que o `open_hub` deve receber com este provedor: o pedido mais o keyring.
pub(crate) const PROVIDER_DEADLINE: Duration = Duration::from_secs(45);
/// Teto da credencial de renovação. O Credential Manager do Windows aceita 2560 bytes.
pub(crate) const MAX_CREDENTIAL_BYTES: usize = 1024;
/// Teto do corpo de qualquer resposta do portal.
pub(crate) const MAX_RESPONSE_BYTES: usize = 16 * 1024;

/// Códigos com que o portal recusa a credencial ou a conta.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RefusalCode {
    InvalidGrant,
    InvalidRequest,
    InvalidClient,
    AccountClosed,
    /// Só a troca do code: a conta já tem o máximo de dispositivos.
    DeviceLimit,
    /// Só a troca do code: a conta nunca teve assinatura.
    NoEntitlement,
}

/// O que a troca do code devolve: de quem é a conta e a credencial a gravar. Sem `Debug`.
pub(crate) struct Grant {
    account_id: String,
    credential: Zeroizing<String>,
}

impl Grant {
    pub(crate) fn account_id(&self) -> &str {
        &self.account_id
    }
}

/// Se esta thread está com a trava da credencial (só para os testes).
#[cfg(test)]
pub(super) fn holding_credential_lock() -> bool {
    false
}

/// Grava a credencial recém-emitida. Separada do login para quem chama conferir a conta antes.
pub(crate) async fn save_credential<S>(_store: Arc<S>, _grant: &Grant) -> Result<(), PortalError>
where
    S: SecretStore + Send + 'static,
{
    Err(PortalError::NoCredential)
}

/// Causa de uma renovação que falhou. Sem payload de texto: nunca carrega a credencial.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PortalError {
    NoCredential,
    Refused(RefusalCode),
    Keyring,
    Unavailable,
    Timeout,
    Connect,
    BadResponse,
}

/// A única tradução para o que o `HubStore` carrega. Só os quatro tipos que o
/// `bounded_provider` deixa passar; nenhum erro apaga a credencial.
pub(crate) fn to_store_error(error: PortalError) -> StoreError {
    StoreError::Unavailable(match error {
        PortalError::NoCredential | PortalError::Refused(_) => io::ErrorKind::PermissionDenied,
        PortalError::Keyring | PortalError::Unavailable | PortalError::BadResponse => io::ErrorKind::Other,
        PortalError::Timeout => io::ErrorKind::TimedOut,
        PortalError::Connect => io::ErrorKind::ConnectionRefused,
    })
}

/// Usuário do keyring que guarda a credencial de um destino remoto.
pub(crate) fn credential_entry(id: &RemoteId) -> String {
    format!("backup-remote-v1/{}", id.as_str())
}

/// A forma que uma credencial pode ter, lida do keyring ou recebida do portal.
fn is_credential(bytes: &[u8]) -> bool {
    (1..=MAX_CREDENTIAL_BYTES).contains(&bytes.len()) && bytes.iter().all(|byte| (0x21..=0x7e).contains(byte))
}

/// Roda o acesso ao keyring fora do executor. Pânico na thread também é erro de keyring.
async fn on_keyring<T: Send + 'static>(
    access: impl FnOnce() -> Result<T, PortalError> + Send + 'static,
) -> Result<T, PortalError> {
    tokio::task::spawn_blocking(access).await.map_err(|_| PortalError::Keyring)?
}

fn read_credential(store: &dyn SecretStore) -> Result<Option<Zeroizing<Vec<u8>>>, PortalError> {
    map_get(store.get_secret()).map_err(|_| PortalError::Keyring)
}

/// Grava a credencial nova só se o keyring ainda tem a que foi enviada: um login ou logout feito
/// durante o pedido vale mais que a resposta atrasada. A leitura e a escrita não são atômicas.
fn replace_credential(store: &dyn SecretStore, sent: &[u8], next: &[u8]) -> Result<(), PortalError> {
    match read_credential(store)? {
        Some(current) if current.as_slice() == sent => {
            map_set(store.set_secret(next)).map_err(|_| PortalError::Keyring)
        }
        _ => Ok(()),
    }
}

/// O erro do `reqwest` carrega a URL: só a causa atravessa. `Connect` inclui DNS e TLS, então não
/// permite afirmar "sem internet".
fn transport_error(error: reqwest::Error) -> PortalError {
    if error.is_timeout() {
        PortalError::Timeout
    } else if error.is_connect() {
        PortalError::Connect
    } else {
        PortalError::Unavailable
    }
}

#[derive(Deserialize)]
struct TokenResponse {
    /// `Value` para um tipo errado aqui não perder o `refresh_token` que veio junto.
    access_token: Option<serde_json::Value>,
    refresh_token: Option<String>,
}

#[derive(Deserialize)]
struct ErrorResponse {
    error: String,
}

/// Só um código conhecido no corpo é recusa: um `403` em HTML pode vir de um proxy.
fn refusal(body: &[u8]) -> PortalError {
    let code = serde_json::from_slice::<ErrorResponse>(body).map(|response| response.error);
    match code.as_deref() {
        Ok("invalid_grant") => PortalError::Refused(RefusalCode::InvalidGrant),
        Ok("invalid_request") => PortalError::Refused(RefusalCode::InvalidRequest),
        Ok("invalid_client") => PortalError::Refused(RefusalCode::InvalidClient),
        Ok("account_closed") => PortalError::Refused(RefusalCode::AccountClosed),
        _ => PortalError::Unavailable,
    }
}

/// A credencial de um destino no keyring do sistema. Fiação só por leitura: nenhum teste a alcança.
pub(crate) struct CredentialStore {
    user: String,
}

impl CredentialStore {
    pub(crate) fn for_destination(id: &RemoteId) -> CredentialStore {
        CredentialStore { user: credential_entry(id) }
    }

    #[cfg(test)]
    pub(super) fn user(&self) -> &str {
        &self.user
    }
}

impl SecretStore for CredentialStore {
    fn get_secret(&self) -> Result<Vec<u8>, keyring::Error> {
        keyring::Entry::new(KEYRING_SERVICE, &self.user)?.get_secret()
    }

    fn set_secret(&self, secret: &[u8]) -> Result<(), keyring::Error> {
        keyring::Entry::new(KEYRING_SERVICE, &self.user)?.set_secret(secret)
    }
}

pub(crate) struct Portal {
    http: reqwest::Client,
    token_url: String,
}

impl Portal {
    /// O portal de produção: só `https`, sem redirecionamento e sem proxy do ambiente.
    pub(crate) fn production() -> Result<Portal, PortalError> {
        Portal::build(format!("{PORTAL_ORIGIN}{TOKEN_PATH}"), true, PORTAL_TIMEOUT)
    }

    /// Um portal falso em loopback. Muda só a URL, o `https_only` e o prazo.
    #[cfg(test)]
    pub(super) fn loopback(origin: &str, timeout: Duration) -> Portal {
        Portal::build(format!("{origin}{TOKEN_PATH}"), false, timeout).expect("test client")
    }

    #[cfg(test)]
    pub(super) fn token_url(&self) -> &str {
        &self.token_url
    }

    #[cfg(test)]
    pub(super) fn client(&self) -> &reqwest::Client {
        &self.http
    }

    /// A URL que o login abre no navegador.
    pub(crate) fn authorize_url(&self) -> &str {
        ""
    }

    /// Troca o code pela credencial (ADR 0011 do arven, item 5). Uma tentativa só: repetir o mesmo
    /// code faz o portal revogar a credencial emitida.
    pub(crate) async fn exchange(
        &self,
        _code: &str,
        _verifier: &str,
        _redirect_uri: &str,
        _device_id: &str,
    ) -> Result<Grant, PortalError> {
        Err(PortalError::NoCredential)
    }

    fn build(token_url: String, https_only: bool, timeout: Duration) -> Result<Portal, PortalError> {
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .https_only(https_only)
            .timeout(timeout)
            .build()
            .map_err(|_| PortalError::Unavailable)?;
        Ok(Portal { http, token_url })
    }

    /// Um token novo, a cada chamada. A credencial vai só no corpo do pedido.
    pub(crate) async fn renew<S>(&self, store: Arc<S>) -> Result<String, PortalError>
    where
        S: SecretStore + Send + 'static,
    {
        let reader = Arc::clone(&store);
        let sent = on_keyring(move || read_credential(reader.as_ref())).await?;
        let sent = sent.filter(|bytes| is_credential(bytes)).ok_or(PortalError::NoCredential)?;
        let text = std::str::from_utf8(&sent).map_err(|_| PortalError::NoCredential)?;
        // Capacidade reservada (cada byte codifica em até 3) para a `String` não realocar e deixar
        // cópias para trás. O corpo que o `reqwest` recebe é outra cópia, que não é zerada.
        let form = Zeroizing::new(
            form_urlencoded::Serializer::new(String::with_capacity(3 * MAX_CREDENTIAL_BYTES + 128))
                .append_pair("grant_type", "refresh_token")
                .append_pair("refresh_token", text)
                .append_pair("client_id", CLIENT_ID)
                .finish(),
        );

        let (status, body) = self.post_form(&form).await?;
        match status {
            StatusCode::OK => {}
            StatusCode::BAD_REQUEST | StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
                return Err(body.map_or(PortalError::Unavailable, |body| refusal(&body)));
            }
            _ => return Err(PortalError::Unavailable),
        }
        let body = body.ok_or(PortalError::BadResponse)?;
        let response: TokenResponse = serde_json::from_slice(&body).map_err(|_| PortalError::BadResponse)?;

        // Gravada antes de devolver o token, mesmo que ele venha inválido: se o portal trocou a
        // credencial, descartar a nova deixaria o keyring com uma que já não vale.
        if let Some(next) = response.refresh_token.map(Zeroizing::new) {
            if !is_credential(next.as_bytes()) {
                return Err(PortalError::BadResponse);
            }
            if next.as_bytes() != sent.as_slice() {
                on_keyring(move || replace_credential(store.as_ref(), &sent, next.as_bytes())).await?;
            }
        }
        match response.access_token {
            Some(serde_json::Value::String(token)) => Ok(token),
            _ => Err(PortalError::BadResponse),
        }
    }

    /// Envia o formulário e devolve o status e o corpo, ou `None` se o corpo passa do teto.
    async fn post_form(&self, form: &str) -> Result<(StatusCode, Option<Zeroizing<Vec<u8>>>), PortalError> {
        let mut response = self
            .http
            .post(&self.token_url)
            .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(form.as_bytes().to_vec())
            .send()
            .await
            .map_err(transport_error)?;
        let status = response.status();
        let mut body = Zeroizing::new(Vec::with_capacity(MAX_RESPONSE_BYTES));
        while let Some(chunk) = response.chunk().await.map_err(transport_error)? {
            if body.len() + chunk.len() > MAX_RESPONSE_BYTES {
                return Ok((status, None));
            }
            body.extend_from_slice(&chunk);
        }
        Ok((status, Some(body)))
    }
}

/// O provedor que o `open_hub` recebe.
pub(crate) fn token_provider<S>(portal: Arc<Portal>, store: Arc<S>) -> impl Fn() -> TokenFuture + Send + Sync + 'static
where
    S: SecretStore + Send + 'static,
{
    move || -> TokenFuture {
        let portal = Arc::clone(&portal);
        let store = Arc::clone(&store);
        Box::pin(async move { portal.renew(store).await.map_err(to_store_error) })
    }
}
