//! Fronteira com o `HubStore` do arca (ADR 0013 §5 e §8, fatia ii-a parte 1b). Só o que não
//! depende do contrato do arven: abrir o `HubStore` com um provedor de token injetado e traduzir
//! os erros dele para códigos estáveis do `BackupError`. `open_hub`/`SharedHub` têm chamador de
//! produção: `RemoteAccount::hub` (`backup_arca/account.rs`), usado pelos comandos remotos da
//! chave (`commands/backup_key_remote.rs`) e de dados (`commands/backup_data_remote.rs`). Os
//! mapeadores `remote_store_error`/`remote_engine_error` são chamados por `engine_error_for`
//! (`backup_arca/mod.rs`) em `backup`/`list_backups`/`restore` quando o destino é remoto; a tela é
//! `desktop/src/settings/BackupKeySection.tsx`. O `allow(dead_code)` está no módulo pai.
//!
//! Limites desta fatia (também no PENDING P44): o `heads()` do arca põe em `rejected` o
//! `InvalidData` e o `Corrupt` de um manifest, e esses erros nunca chegam a esta tabela; o prazo
//! do provedor é por chamada, não por operação (o `HubStore` o chama de novo a cada `401`); um
//! `429` ou `507`/`503` com `Retry-After` de até 60 s é repetido uma vez só por pedido, dentro do
//! `HubStore` (rev `969f86a2`). O `HubStore::get_manifests` limita os bytes por chamada
//! (`MAX_GET_MANIFESTS_BYTES`) e devolve `Unavailable(OutOfMemory)` para o que não cabe; aqui isso
//! cai no `StoreServiceUnavailable` genérico, e os chamadores do anchor releem com `get` os ids
//! em `OutOfMemory`.

use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use arca_core::engine::EngineError;
use arca_core::hub::HubStore;
use arca_core::object::{ObjectId, ObjectKind};
use arca_core::store::{BlobStore, Capabilities, StoreError};
use zeroize::Zeroize;

use super::BackupError;

/// O `HubStore` único do destino em memória (`Arc`) exposto como `BlobStore` para o fluxo da
/// chave: todos os comandos recebem o mesmo `Arc` que `RemoteAccount::hub` guarda (o `HubStore`
/// também compartilha token e single-flight pelo seu `Clone`: `auth: Arc<Auth>` no rev `969f86a2`).
/// A identidade que o cache guarda é a que o fluxo usa, não só a de um teste.
#[derive(Clone)]
pub(crate) struct SharedHub(Arc<HubStore>);

impl SharedHub {
    pub(crate) fn new(hub: Arc<HubStore>) -> SharedHub {
        SharedHub(hub)
    }

    #[cfg(test)]
    pub(crate) fn inner(&self) -> &Arc<HubStore> {
        &self.0
    }
}

impl BlobStore for SharedHub {
    fn put(&self, id: &ObjectId, bytes: &[u8]) -> impl Future<Output = Result<(), StoreError>> + Send {
        self.0.put(id, bytes)
    }

    fn get(&self, id: &ObjectId) -> impl Future<Output = Result<Option<Vec<u8>>, StoreError>> + Send {
        self.0.get(id)
    }

    fn manifest_batch_limit(&self) -> usize {
        self.0.manifest_batch_limit()
    }

    fn get_manifests(
        &self,
        ids: &[ObjectId],
    ) -> impl Future<Output = Vec<Result<Option<Vec<u8>>, StoreError>>> + Send
    where
        Self: Sync,
    {
        self.0.get_manifests(ids)
    }

    fn has(&self, id: &ObjectId) -> impl Future<Output = Result<bool, StoreError>> + Send {
        self.0.has(id)
    }

    fn list(&self, kind: ObjectKind) -> impl Future<Output = Result<Vec<ObjectId>, StoreError>> + Send {
        self.0.list(kind)
    }

    fn delete(&self, id: &ObjectId) -> impl Future<Output = Result<(), StoreError>> + Send {
        self.0.delete(id)
    }

    fn capabilities(&self) -> Capabilities {
        self.0.capabilities()
    }
}

/// Teto do token que o provedor pode devolver, em bytes. Copiado de `MAX_TOKEN_BYTES` do
/// `arca-gateway` (`token.rs:22` no rev `969f86a2`): o anchor não depende desse crate.
pub(crate) const MAX_TOKEN_BYTES: usize = 4096;

/// Maior prazo aceito por chamada do provedor. **Hipótese**: o valor é de partida (o provedor do
/// portal pede `portal::PROVIDER_DEADLINE`); `Duration::MAX` desligaria o `timeout` do tokio em silêncio e zero
/// faria toda chamada falhar.
pub(crate) const MAX_PROVIDER_DEADLINE: Duration = Duration::from_secs(60);

/// Token que cabe num cabeçalho: não vazio, só ASCII visível (0x21 a 0x7e). **Cópia** de
/// `valid_token` (`hub.rs:621` no rev `969f86a2`): o `HubStore` transforma um token fora disso
/// em `Unavailable(InvalidData)`, e o `heads()` do arca põe esse erro de um manifest em `rejected`
/// ("ilegível") em vez de abortar. Recusar antes (`PermissionDenied`) mantém o aborto. Um bump do
/// rev não acusa se o `HubStore` mudar a regra.
fn is_header_token(token: &str) -> bool {
    !token.is_empty() && token.bytes().all(|byte| (0x21..=0x7e).contains(&byte))
}

/// O futuro que o provedor devolve ao `HubStore`.
pub(crate) type TokenFuture = Pin<Box<dyn Future<Output = Result<String, StoreError>> + Send>>;

/// Traduz o erro de armazenamento de um destino REMOTO (ADR 0013 §8). O `DiskStore` não passa
/// por aqui: o local continua mapeando para `BackupError::Store`. O `match` não tem curinga sobre
/// `StoreError`: uma variante nova do arca quebra a compilação no bump do rev, em vez de cair num
/// balde por acaso. `AccountGone` (conta excluída) não sai do `HubStore`, que já entrega o `410`
/// como `PermissionDenied`; o braço completa o `match`. Ele não garante que uma loja que a
/// produzisse chegasse até aqui: na leitura de um manifest o arca poria o erro em `rejected`
/// (`engine.rs`, `scan_manifests`, `rev` `969f86a2`).
pub(crate) fn remote_store_error(error: &StoreError) -> BackupError {
    match error {
        StoreError::QuotaExceeded => BackupError::StoreQuotaExceeded,
        StoreError::AccountGone => BackupError::StoreAccessDenied,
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
/// preso, então este é o único prazo que ele tem, e só vale para espera cooperativa (um provedor
/// que bloqueia a thread, como ler o keyring de forma síncrona, não é interrompido: o provedor
/// real faz isso em `spawn_blocking` dentro do prazo). Só `open_hub` o usa em produção; a
/// visibilidade `pub(super)` o limita a `backup_arca` e seus submódulos, e NÃO impede um chamador
/// desses de passar `Duration::MAX` (desliga o `timeout` do tokio em silêncio): quem chama é só
/// `open_hub`, que valida o prazo. Por chamada:
/// - prazo (`deadline`; estouro vira `Unavailable(TimedOut)`);
/// - token acima de `MAX_TOKEN_BYTES`, vazio ou com byte fora de ASCII visível é recusado antes de
///   chegar ao `HubStore` (o teto protege o cabeçalho enviado ao gateway; a memória do cliente é
///   do teto de corpo do provedor do portal, `portal.rs`) e a `String` recusada é zerada;
/// - o provedor fala com o arven, não com o armazenamento: só `PermissionDenied`, `TimedOut`,
///   `ConnectionRefused` e `Other` passam como vieram (`ConnectionAborted` vira `Other`: o TLS que
///   falhou é o do arven, não o do serviço de backup); qualquer outro erro dele, `QuotaExceeded`,
///   `AccountGone`, `Corrupt`, `IdMismatch` e o token recusado (grande, vazio ou fora de ASCII
///   visível) viram `Unavailable(PermissionDenied)` ("o provedor recusou"). NÃO viram
///   `InvalidData`: o `heads()` do arca põe `Unavailable(InvalidData)` de um manifest em
///   `rejected` ("ilegível") em vez de abortar, e um defeito do provedor no meio de uma listagem
///   viraria lista vazia ou truncada. Isto foge do ADR 0013 §8 (token inválido do provedor em
///   `InvalidData`): decisão do dono, escrita no PR.
pub(super) fn bounded_provider<F, Fut>(inner: F, deadline: Duration) -> impl Fn() -> TokenFuture + Send + Sync + 'static
where
    F: Fn() -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<String, StoreError>> + Send + 'static,
{
    let refused = || StoreError::Unavailable(io::ErrorKind::PermissionDenied);
    move || -> TokenFuture {
        let call = inner();
        Box::pin(async move {
            match tokio::time::timeout(deadline, call).await {
                Err(_) => Err(StoreError::Unavailable(io::ErrorKind::TimedOut)),
                Ok(Ok(mut token)) if token.len() > MAX_TOKEN_BYTES || !is_header_token(&token) => {
                    token.zeroize();
                    Err(refused())
                }
                Ok(Ok(token)) => Ok(token),
                Ok(Err(StoreError::Unavailable(kind))) => match kind {
                    io::ErrorKind::PermissionDenied
                    | io::ErrorKind::TimedOut
                    | io::ErrorKind::ConnectionRefused
                    | io::ErrorKind::Other => Err(StoreError::Unavailable(kind)),
                    io::ErrorKind::ConnectionAborted => Err(StoreError::Unavailable(io::ErrorKind::Other)),
                    _ => Err(refused()),
                },
                Ok(Err(
                    StoreError::QuotaExceeded | StoreError::AccountGone | StoreError::Corrupt | StoreError::IdMismatch,
                )) => Err(refused()),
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
