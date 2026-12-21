//! Fronteira com o `HubStore` do arca (ADR 0013 §5 e §8, fatia ii-a parte 1b). Só o que não
//! depende do contrato do arven: abrir o `HubStore` com um provedor de token injetado e traduzir
//! os erros dele para códigos estáveis do `BackupError`. Nada aqui tem chamador de produção ainda
//! (sem comando Tauri, sem tela, sem config remota); o `allow(dead_code)` está no módulo pai.
//!
//! Limites desta fatia (também no PENDING P44): nenhum mapeador existente (`store_error`,
//! `snapshot_error`, `heads_error`, `restore_error`) chama `remote_engine_error` ainda, então o
//! caminho remoto de `backup`/`list_backups`/`restore` segue devolvendo `BackupError::Store`;
//! o `heads()` do arca põe em `rejected` o `InvalidData` e o `Corrupt` de um manifest, e esses
//! erros nunca chegam a esta tabela; o prazo do provedor é por chamada, não por operação (o
//! `HubStore` o chama de novo a cada `401`); `410` cai em "serviço indisponível" no rev `ff7cdf0`.

use std::future::Future;
use std::io;
use std::pin::Pin;
use std::time::Duration;

use arca_core::engine::EngineError;
use arca_core::hub::HubStore;
use arca_core::store::StoreError;
use zeroize::Zeroize;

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
/// por aqui: o local continua mapeando para `BackupError::Store`. O `match` não tem curinga sobre
/// `StoreError`: uma variante nova do arca (a `origin/main` dele já tem `AccountGone`) quebra a
/// compilação no bump do rev, em vez de cair num balde por acaso.
pub(crate) fn remote_store_error(error: &StoreError) -> BackupError {
    match error {
        StoreError::QuotaExceeded => BackupError::StoreQuotaExceeded,
        StoreError::Corrupt => BackupError::BackupDamaged,
        StoreError::IdMismatch => BackupError::Store,
        StoreError::Unavailable(kind) => match kind {
            io::ErrorKind::PermissionDenied => BackupError::StoreAccessDenied,
            io::ErrorKind::ConnectionAborted => BackupError::StoreSecureConnectionRefused,
            io::ErrorKind::InvalidInput => BackupError::StoreObjectTooLarge,
            io::ErrorKind::InvalidData => BackupError::StoreExchangeInvalid,
            // só o `delete` do hub produz `Unsupported`, e nada no anchor o chama
            io::ErrorKind::Unsupported => BackupError::Store,
            _ => BackupError::StoreServiceUnavailable,
        },
    }
}

/// Como `remote_store_error` para um erro do `Engine`: só `EngineError::Store` é erro do destino;
/// o resto segue o mapeador local que o chamador já usa.
pub(crate) fn remote_engine_error(error: EngineError, fallback: fn(EngineError) -> BackupError) -> BackupError {
    match error {
        EngineError::Store(store) => remote_store_error(&store),
        other => fallback(other),
    }
}

/// Embrulha o provedor do arven. O `HubStore` chama o provedor fora do prazo dele e com o mutex
/// preso, então este é o único prazo que ele tem. Por chamada:
/// - prazo (`deadline`; estouro vira `Unavailable(TimedOut)`);
/// - token acima de `MAX_TOKEN_BYTES` vira `Unavailable(InvalidData)` antes de chegar ao
///   `HubStore` (o teto protege o cabeçalho enviado ao gateway; a memória do cliente é do teto de
///   corpo do provedor real, que não está nesta fatia) e a `String` recusada é zerada;
/// - o provedor fala com o arven, não com o armazenamento: `QuotaExceeded`, `Corrupt` e
///   `IdMismatch` dele viram `Unavailable(InvalidData)`, para a tabela não dizer "cota cheia" ou
///   "backup danificado" por um defeito do provedor.
pub(crate) fn bounded_provider<F, Fut>(inner: F, deadline: Duration) -> impl Fn() -> TokenFuture + Send + Sync + 'static
where
    F: Fn() -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<String, StoreError>> + Send + 'static,
{
    move || -> TokenFuture {
        let call = inner();
        Box::pin(async move {
            match tokio::time::timeout(deadline, call).await {
                Err(_) => Err(StoreError::Unavailable(io::ErrorKind::TimedOut)),
                Ok(Ok(mut token)) if token.len() > MAX_TOKEN_BYTES => {
                    token.zeroize();
                    Err(StoreError::Unavailable(io::ErrorKind::InvalidData))
                }
                Ok(Ok(token)) => Ok(token),
                Ok(Err(StoreError::Unavailable(kind))) => Err(StoreError::Unavailable(kind)),
                Ok(Err(StoreError::QuotaExceeded | StoreError::Corrupt | StoreError::IdMismatch)) => {
                    Err(StoreError::Unavailable(io::ErrorKind::InvalidData))
                }
            }
        })
    }
}

/// Abre o `HubStore` do serviço Anchor: só `HubStore::with_token_provider`, nunca as variantes
/// `allow_insecure_http*`. `http` só passa em loopback (regra do `HubStore`, ADR 0013 §8). O
/// `deadline` é o prazo por chamada do provedor: zero ou acima de `MAX_PROVIDER_DEADLINE` é
/// recusado. Nenhum erro carrega a URL.
pub(crate) fn open_hub<F, Fut>(base_url: &str, provider: F, deadline: Duration) -> Result<HubStore, BackupError>
where
    F: Fn() -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<String, StoreError>> + Send + 'static,
{
    if deadline.is_zero() || deadline > MAX_PROVIDER_DEADLINE {
        return Err(BackupError::RemoteConfigInvalid);
    }
    HubStore::with_token_provider(base_url, bounded_provider(provider, deadline))
        .map_err(|_| BackupError::RemoteConfigInvalid)
}
