//! Login no portal do arven pelo navegador do sistema (OAuth 2.0 com PKCE e retorno em loopback,
//! ADR 0011 do arven, itens 3 a 6). Não grava nada: devolve um `Grant` para quem chama conferir a
//! conta antes de `portal::save_credential`. Sem chamador de produção; o `allow(dead_code)` está no
//! módulo pai.

use std::time::Duration;

use super::portal::{Grant, Portal, PortalError};

/// Maior espera aceita pelo retorno do navegador.
pub(crate) const MAX_LOGIN_WAIT: Duration = Duration::from_secs(15 * 60);

/// Identidade desta instalação no portal: 32 hex minúsculos. Quem a guarda é quem chama o login.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DeviceId(String);

impl DeviceId {
    pub(crate) fn parse(_raw: &str) -> Option<DeviceId> {
        None
    }

    pub(crate) fn generate() -> DeviceId {
        DeviceId(String::new())
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LoginError {
    Busy,
    InvalidDeadline,
    Listener,
    Browser,
    TimedOut,
    Denied,
    Rejected,
    Portal(PortalError),
}

/// O `code_challenge` `S256` de um verifier (RFC 7636 §4.2).
pub(super) fn pkce_challenge(_verifier: &str) -> String {
    String::new()
}

/// Abre o `authorize` no navegador, espera o retorno em `127.0.0.1` e troca o code.
/// `deadline` vale só para a espera: cortar a troca perderia uma credencial já emitida.
pub(crate) async fn login<B>(
    _portal: &Portal,
    _device_id: &DeviceId,
    _open_browser: B,
    _deadline: Duration,
) -> Result<Grant, LoginError>
where
    B: FnOnce(&str) -> Result<(), ()> + Send,
{
    Err(LoginError::Listener)
}
