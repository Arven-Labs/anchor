//! Renovação do token do backup no portal do arven (ADR 0011 do arven, item 9): troca a
//! credencial guardada no keyring pelo token curto que o `HubStore` usa. Sem chamador de produção
//! (o login, a config do destino e os comandos vêm depois); o `allow(dead_code)` está no módulo pai.

use std::sync::Arc;
use std::time::Duration;

use arca_core::store::StoreError;

use super::destination::RemoteId;
use super::key::{SecretStore, KEYRING_SERVICE};
use super::remote::TokenFuture;

/// Host do portal, fixo no código: nunca vem de arquivo (ADR 0011 do arven, item 1).
const PORTAL_ORIGIN: &str = "https://conta.arvenhub.com";
const TOKEN_PATH: &str = "/oauth/token";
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
    /// Só no esqueleto; sai na implementação.
    NotImplemented,
}

/// A única tradução para o que o `HubStore` carrega.
pub(crate) fn to_store_error(_error: PortalError) -> StoreError {
    StoreError::Unavailable(std::io::ErrorKind::Unsupported)
}

/// Usuário do keyring que guarda a credencial de um destino remoto.
pub(crate) fn credential_entry(_id: &RemoteId) -> String {
    String::new()
}

/// A credencial de um destino no keyring do sistema. Fiação só por leitura: nenhum teste a alcança.
pub(crate) struct CredentialStore {
    user: String,
}

impl CredentialStore {
    pub(crate) fn for_destination(id: &RemoteId) -> CredentialStore {
        CredentialStore { user: credential_entry(id) }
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

    /// Um token novo, a cada chamada.
    pub(crate) async fn renew<S>(&self, _store: Arc<S>) -> Result<String, PortalError>
    where
        S: SecretStore + Send + 'static,
    {
        Err(PortalError::NotImplemented)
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
