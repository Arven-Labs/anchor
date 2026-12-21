//! Fronteira com o `HubStore` do arca (ADR 0013 §5 e §8, fatia ii-a parte 1b). Só o que não
//! depende do contrato do arven: abrir o `HubStore` com um provedor de token injetado e traduzir
//! os erros dele para códigos estáveis do `BackupError`. Nada aqui tem chamador de produção ainda
//! (sem comando Tauri, sem tela, sem config remota); o `allow(dead_code)` está no módulo pai.
//!
//! ESQUELETO: as funções compilam mas ainda não fazem o que o ADR manda (a rodada vermelha dos
//! testes roda sobre ele).

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use arca_core::engine::EngineError;
use arca_core::hub::HubStore;
use arca_core::store::StoreError;

use super::BackupError;

/// Teto do token que o provedor pode devolver, em bytes. Copiado de `MAX_TOKEN_BYTES` do
/// `arca-gateway` (`token.rs:22` no rev `ff7cdf0`): o anchor não depende desse crate.
pub(crate) const MAX_TOKEN_BYTES: usize = 4096;

/// Maior prazo aceito por chamada do provedor. **Hipótese**: o valor é de partida (o PR do
/// provedor real o fixa); `Duration::MAX` desligaria o `timeout` do tokio em silêncio e zero
/// faria toda chamada falhar.
pub(crate) const MAX_PROVIDER_DEADLINE: Duration = Duration::from_secs(60);

/// O futuro que o provedor devolve ao `HubStore`.
pub(crate) type TokenFuture = Pin<Box<dyn Future<Output = Result<String, StoreError>> + Send>>;

/// Traduz o erro de armazenamento de um destino REMOTO (ADR 0013 §8). O `DiskStore` não passa
/// por aqui: o local continua mapeando para `BackupError::Store`.
pub(crate) fn remote_store_error(_error: &StoreError) -> BackupError {
    BackupError::Store
}

/// Como `remote_store_error` para um erro do `Engine`: só `EngineError::Store` é erro do destino;
/// o resto segue o mapeador local que o chamador já usa.
pub(crate) fn remote_engine_error(error: EngineError, fallback: fn(EngineError) -> BackupError) -> BackupError {
    fallback(error)
}

/// Embrulha o provedor do arven: prazo por chamada e teto de `MAX_TOKEN_BYTES` antes de o token
/// chegar ao `HubStore`.
pub(crate) fn bounded_provider<F, Fut>(
    inner: F,
    _deadline: Duration,
) -> impl Fn() -> TokenFuture + Send + Sync + 'static
where
    F: Fn() -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<String, StoreError>> + Send + 'static,
{
    move || -> TokenFuture { Box::pin(inner()) }
}

/// Abre o `HubStore` do serviço Anchor: só `HubStore::with_token_provider`, nunca as variantes
/// `allow_insecure_http*`.
pub(crate) fn open_hub<F, Fut>(_base_url: &str, _provider: F, _deadline: Duration) -> Result<HubStore, BackupError>
where
    F: Fn() -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<String, StoreError>> + Send + 'static,
{
    Err(BackupError::RemoteConfigInvalid)
}
