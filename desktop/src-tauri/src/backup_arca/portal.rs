//! O endpoint `token` do portal do arven (ADR 0011 do arven) e a credencial no keyring: a troca do
//! code do login (item 5), a renovação do token curto que o `HubStore` usa (item 9), a gravação e a
//! remoção da credencial e a revogação (`/oauth/revoke`). Quem chama em produção é
//! `backup_arca/account.rs` (pelos comandos de `commands/backup_remote.rs`): a troca do code, a
//! gravação/remoção/revogação no login e na desconexão; a renovação (`renew`), via
//! `token_provider` dentro do `HubStore` de `RemoteAccount::hub`, usado pelos comandos remotos da
//! chave (`commands/backup_key_remote.rs`). O `allow(dead_code)` está no módulo pai.

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use arca_core::store::StoreError;
use reqwest::header::CONTENT_TYPE;
use reqwest::StatusCode;
use serde::Deserialize;
use zeroize::Zeroizing;

use super::destination::{is_account_id, RemoteId};
use super::key::{map_get, map_set, SecretStore, KEYRING_SERVICE};
use super::remote::TokenFuture;

/// Host do portal, fixo no código: nunca vem de arquivo (ADR 0011 do arven, item 1).
const PORTAL_ORIGIN: &str = "https://conta.arvenhub.com";
const TOKEN_PATH: &str = "/oauth/token";
const AUTHORIZE_PATH: &str = "/oauth/authorize";
const REVOKE_PATH: &str = "/oauth/revoke";
pub(super) const CLIENT_ID: &str = "anchor-desktop";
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
/// Enquanto um `Grant` do `login` existe, o portal recusa outro login: assim uma gravação atrasada
/// não passa por cima de uma credencial mais nova.
pub(crate) struct Grant {
    account_id: String,
    credential: Zeroizing<String>,
    login_slot: Option<Arc<LoginTicket>>,
}

impl Grant {
    pub(crate) fn account_id(&self) -> &str {
        &self.account_id
    }

    /// Passa a ocupação do login para o `Grant`, até ele ser largado.
    pub(super) fn hold(&mut self, ticket: LoginTicket) {
        self.login_slot = Some(Arc::new(ticket));
    }

    /// Revoga no portal a credencial deste `Grant` (RFC 7009), antes de largá-lo.
    pub(crate) async fn revoke(&self, portal: &Portal) -> Result<(), PortalError> {
        portal.revoke_credential(&self.credential).await
    }
}

/// Ordena quem escreve a credencial (renovação, login e, depois, logout). Nunca atravessa um
/// `.await` nem um pedido de rede.
static CREDENTIAL_LOCK: Mutex<()> = Mutex::new(());

#[cfg(test)]
thread_local! {
    static HOLDS_CREDENTIAL_LOCK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

struct CredentialGuard {
    _lock: MutexGuard<'static, ()>,
}

fn lock_credential() -> CredentialGuard {
    let lock = CREDENTIAL_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    #[cfg(test)]
    HOLDS_CREDENTIAL_LOCK.set(true);
    CredentialGuard { _lock: lock }
}

#[cfg(test)]
impl Drop for CredentialGuard {
    fn drop(&mut self) {
        HOLDS_CREDENTIAL_LOCK.set(false);
    }
}

/// Se esta thread está com a trava da credencial (só para os testes).
#[cfg(test)]
pub(super) fn holding_credential_lock() -> bool {
    HOLDS_CREDENTIAL_LOCK.get()
}

/// Grava a credencial recém-emitida. Separada do login para quem chama conferir a conta antes;
/// `store` tem de ser o do destino da conta do `Grant`.
///
/// Sem prazo (o keyring pode abrir um prompt). Largar o futuro não desfaz nem interrompe a
/// gravação, que termina na thread dela. Até ela terminar, e enquanto quem chama guardar o
/// `Grant`, um novo login recebe `Busy`.
pub(crate) async fn save_credential<S>(store: Arc<S>, grant: &Grant) -> Result<(), PortalError>
where
    S: SecretStore + Send + Sync + 'static + ?Sized,
{
    let credential = grant.credential.clone();
    let login_slot = grant.login_slot.clone();
    on_keyring(move || {
        let _login_slot = login_slot;
        let _guard = lock_credential();
        map_set(store.set_secret(credential.as_bytes())).map_err(|_| PortalError::Keyring)
    })
    .await
}

/// Apaga a credencial de um destino. Sem nada gravado é `Ok`. Toma a mesma trava da gravação e da
/// renovação, para uma resposta atrasada de renovação não gravar por cima depois do logout.
pub(crate) fn delete_credential(store: &dyn SecretStore) -> Result<(), PortalError> {
    let _guard = lock_credential();
    match store.delete_secret() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(_) => Err(PortalError::Keyring),
    }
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
pub(super) fn is_credential(bytes: &[u8]) -> bool {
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
/// durante o pedido vale mais que a resposta atrasada. A trava vale neste processo; outra
/// instância do app não é coberta.
fn replace_credential(store: &dyn SecretStore, sent: &[u8], next: &[u8]) -> Result<(), PortalError> {
    let _guard = lock_credential();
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

/// As recusas que só a troca do code conhece, além das da renovação.
fn exchange_refusal(body: &[u8]) -> PortalError {
    let code = serde_json::from_slice::<ErrorResponse>(body).map(|response| response.error);
    match code.as_deref() {
        Ok("device_limit") => PortalError::Refused(RefusalCode::DeviceLimit),
        Ok("no_entitlement") => PortalError::Refused(RefusalCode::NoEntitlement),
        _ => refusal(body),
    }
}

/// A resposta da troca. O `access_token` que vem junto é ignorado: cada uso renova.
#[derive(Deserialize)]
struct GrantResponse {
    account_id: String,
    refresh_token: String,
}

/// A marca de "há um login em andamento"; solta ao ser largada, inclusive se o futuro é abandonado.
pub(super) struct LoginTicket(Arc<AtomicBool>);

impl Drop for LoginTicket {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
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

    fn delete_secret(&self) -> Result<(), keyring::Error> {
        keyring::Entry::new(KEYRING_SERVICE, &self.user)?.delete_credential()
    }
}

pub(crate) struct Portal {
    http: reqwest::Client,
    token_url: String,
    authorize_url: String,
    revoke_url: String,
    /// Vale por instância: o app tem de usar um `Portal` só.
    login_running: Arc<AtomicBool>,
}

impl Portal {
    /// O portal de produção: só `https`, sem redirecionamento e sem proxy do ambiente.
    pub(crate) fn production() -> Result<Portal, PortalError> {
        Portal::build(PORTAL_ORIGIN, true, PORTAL_TIMEOUT)
    }

    /// Um portal falso em loopback. Muda só a origem, o `https_only` e o prazo.
    #[cfg(test)]
    pub(super) fn loopback(origin: &str, timeout: Duration) -> Portal {
        Portal::build(origin, false, timeout).expect("test client")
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
        &self.authorize_url
    }

    /// `None` se já há um login em andamento neste portal.
    pub(super) fn begin_login(&self) -> Option<LoginTicket> {
        let free = self.login_running.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire);
        free.ok().map(|_| LoginTicket(Arc::clone(&self.login_running)))
    }

    /// Troca o code pela credencial (ADR 0011 do arven, item 5). Uma tentativa só: repetir o mesmo
    /// code faz o portal revogar a credencial emitida.
    pub(crate) async fn exchange(
        &self,
        code: &str,
        verifier: &str,
        redirect_uri: &str,
        device_id: &str,
    ) -> Result<Grant, PortalError> {
        let form = Zeroizing::new(
            form_urlencoded::Serializer::new(String::with_capacity(2048))
                .append_pair("grant_type", "authorization_code")
                .append_pair("code", code)
                .append_pair("code_verifier", verifier)
                .append_pair("redirect_uri", redirect_uri)
                .append_pair("client_id", CLIENT_ID)
                .append_pair("device_id", device_id)
                .finish(),
        );
        let (status, body) = self.post_form(&self.token_url, &form).await?;
        match status {
            StatusCode::OK => {}
            StatusCode::BAD_REQUEST | StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
                return Err(body.map_or(PortalError::Unavailable, |body| exchange_refusal(&body)));
            }
            _ => return Err(PortalError::Unavailable),
        }
        let body = body.ok_or(PortalError::BadResponse)?;
        let response: GrantResponse = serde_json::from_slice(&body).map_err(|_| PortalError::BadResponse)?;
        let credential = Zeroizing::new(response.refresh_token);
        if !is_account_id(&response.account_id) || !is_credential(credential.as_bytes()) {
            return Err(PortalError::BadResponse);
        }
        Ok(Grant { account_id: response.account_id, credential, login_slot: None })
    }

    fn build(origin: &str, https_only: bool, timeout: Duration) -> Result<Portal, PortalError> {
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .https_only(https_only)
            .timeout(timeout)
            .build()
            .map_err(|_| PortalError::Unavailable)?;
        Ok(Portal {
            http,
            token_url: format!("{origin}{TOKEN_PATH}"),
            authorize_url: format!("{origin}{AUTHORIZE_PATH}"),
            revoke_url: format!("{origin}{REVOKE_PATH}"),
            login_running: Arc::new(AtomicBool::new(false)),
        })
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

        let (status, body) = self.post_form(&self.token_url, &form).await?;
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

    /// Revoga uma credencial no portal (RFC 7009): a credencial vai só no corpo do pedido.
    pub(crate) async fn revoke_credential(&self, credential: &str) -> Result<(), PortalError> {
        if !is_credential(credential.as_bytes()) {
            return Err(PortalError::NoCredential);
        }
        // Capacidade reservada como na renovação: a `String` não realoca e deixa cópias para trás.
        let form = Zeroizing::new(
            form_urlencoded::Serializer::new(String::with_capacity(3 * MAX_CREDENTIAL_BYTES + 128))
                .append_pair("token", credential)
                .append_pair("client_id", CLIENT_ID)
                .finish(),
        );
        let (status, _body) = self.post_form(&self.revoke_url, &form).await?;
        if status.is_success() {
            Ok(())
        } else {
            Err(PortalError::Unavailable)
        }
    }

    /// Envia o formulário para `url` e devolve o status e o corpo, ou `None` se o corpo passa do teto.
    async fn post_form(
        &self,
        url: &str,
        form: &str,
    ) -> Result<(StatusCode, Option<Zeroizing<Vec<u8>>>), PortalError> {
        let mut response = self
            .http
            .post(url)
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
