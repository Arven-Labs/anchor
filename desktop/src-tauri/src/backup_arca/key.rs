//! Chave do backup cifrado (ADR 0012, P44 f). Sem tela: quem chama este arquivo é `key_flow.rs` e
//! `key_remote.rs` (e, por eles, os comandos de `commands/backup_key.rs` e
//! `commands/backup_key_remote.rs`, registrados e guardados pelo módulo `backup`). O
//! `allow(dead_code)` está no módulo pai.
//!
//! O desenho, em uma frase: `K` é uma chave aleatória só do anchor, guardada no keyring; a frase
//! de 24 palavras escreve `K`; o arca recebe `backup_key(K)` (HKDF com o domínio
//! `anchor/backup/v1`), nunca `K`. Assim a frase de outro produto, digitada aqui, vira outra chave.
//!
//! Só `NoEntry` do keyring libera gerar uma chave nova, e só numa instalação sem estado de backup
//! e sem manifest na loja (`first_use`; no destino remoto, `first_use_remote` com a sonda `Probed`). Gerar `K` nova num erro transitório do keyring
//! sobrescreveria a única cópia local, e os backups antigos ficariam ilegíveis pelo app.
//!
//! Limites (ADR 0012): `hkdf 0.12.4` não apaga a chave pseudoaleatória e `VaultKey::from_bytes`
//! copia o array, como o arca admite em `crypto.rs`; a trava `KEY_LOCK` é só do processo (duas
//! instalações ao mesmo tempo não são cobertas); `Ambiguous` do keyring (ex.: KeePassXC com o
//! banco fechado) vira `KeyringUnavailable`; a fiação do `KeyringStore` com o keyring do sistema
//! não tem teste (Windows, macOS e Linux sem Secret Service não foram exercidos); o `[u8; 32]` de
//! `from_stored` é uma cópia na pilha que não se apaga; `manifest/` que é um link falha fechado
//! aqui, mas o arca e `list_backups` o seguem; uma loja ausente (pasta desmontada ou movida) conta
//! como "sem manifest" e libera `MayGenerate` (decisão do dono no PR da tela); a sonda conta
//! qualquer entrada de `manifest/` (sobra de sincronização, `.DS_Store`), o lado seguro, que
//! pode deixar a pessoa em `MustTypePhrase` sem saída; na conferência da frase, `NeedsNewKey` do
//! arca é decidido pelo que a chave abre (`heads_past_a_newer_epoch`) e só vira `StoreUnreadable`
//! (local) ou `RemoteUnreadable` (remoto) quando nem isso decide (no remoto, só depois de nenhum
//! manifest da época 0 abrir). Com uma troca de chave de verdade
//! a frase antiga passaria a ser aceita (abre a época 0): o app não troca de chave hoje.

use std::collections::HashMap;
use std::fmt;
use std::fs;
use std::future::Future;
use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use arca_core::discover::discover_epoch;
use arca_core::disk::DiskStore;
use arca_core::engine::{Engine, EngineError, Heads};
use arca_core::manifest::Manifest;
use arca_core::object::{ObjectId, ObjectKind};
use arca_core::recovery::{PhraseError, RecoveryPhrase};
use arca_core::server::MAX_BATCH_IDS;
use arca_core::store::{BlobStore, Capabilities, StoreError};
use arca_core::{EpochKeys, VaultKey};
use hkdf::Hkdf;
use sha2::Sha256;
use zeroize::Zeroizing;

use super::{DEVICE, MANIFEST_DIR, STATE_DIR};

/// Entrada do keyring. Mudar o nome esconde a chave guardada: fixo desde o 1º backup real.
pub(crate) const KEYRING_SERVICE: &str = "anchor";
pub(crate) const KEYRING_USER: &str = "backup-key-v1";
/// Domínio da derivação (ADR 0012, decisão 2). Fixo desde o 1º backup real.
pub(crate) const KEY_INFO: &[u8] = b"anchor/backup/v1";

/// Trava do processo para gerar e gravar a chave.
pub(crate) static KEY_LOCK: Mutex<()> = Mutex::new(());

/// Erros da chave. Texto fixo e `Debug` sem payload: nunca carrega bytes de chave nem a frase.
/// Não há `From<keyring::Error>`: `BadEncoding` e `BadDataFormat` levam os bytes do segredo.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum KeyError {
    #[error("the system keyring could not be read or written")]
    KeyringUnavailable,
    #[error("a backup key is already stored")]
    AlreadyConfigured,
    #[error("the stored backup key is damaged")]
    Corrupt,
    #[error("the backup key was not stored")]
    NotStored,
    /// A chave FOI gravada no keyring, mas a leitura de volta falhou: ela pode estar guardada. A tela
    /// nunca diz "nada foi criado" nem manda jogar a frase fora neste caso.
    #[error("the backup key was saved, but reading it back failed")]
    StoredUnverified,
    #[error("the system could not produce random bytes")]
    Random,
    #[error("the backup folder could not be inspected")]
    StoreUnreadable,
    /// O destino remoto não pôde ser inspecionado (rede, prazo, cota, permissão, resposta
    /// inválida): a sonda e a conferência da frase no remoto nunca usam o código da pasta local.
    #[error("the backups on the Anchor backup service could not be checked")]
    RemoteUnreadable,
    /// A listagem remota trouxe um manifest que o `get` não devolveu: não diz se a frase está
    /// certa (com frase errada o resultado é o mesmo); o texto de tela é o segundo decidido pelo
    /// dono em 2026-12-21 (`BackupKeySection.tsx`).
    #[error("the Anchor backup service listed a backup that it could not return")]
    RemoteBackupMissing,
    #[error("the data folder could not be inspected")]
    StateUnreadable,
    #[error("this installation already has a backup state or backups: type the recovery phrase")]
    NotNewInstallation,
    #[error("this recovery phrase does not open the backups in this folder")]
    WrongPhrase,
    #[error("recovery phrase refused: {0}")]
    Phrase(PhraseError),
    #[error("the words do not match the recovery phrase")]
    WrongWords,
    #[error("there is no new backup key waiting for confirmation")]
    NoPendingKey,
    #[error("there are no backups in this folder to check the recovery phrase against")]
    NoBackupsToCheck,
    #[error("the backup folder path must be absolute")]
    StoreNotAbsolute,
    #[error("no backup key is stored on this computer")]
    NotConfigured,
}

impl KeyError {
    /// Código estável que a tela usa para decidir (nunca o texto).
    pub(crate) fn code(&self) -> &'static str {
        match self {
            KeyError::KeyringUnavailable => "BACKUP_KEY_KEYRING_UNAVAILABLE",
            KeyError::AlreadyConfigured => "BACKUP_KEY_ALREADY_CONFIGURED",
            KeyError::Corrupt => "BACKUP_KEY_CORRUPT",
            KeyError::NotStored => "BACKUP_KEY_NOT_STORED",
            KeyError::StoredUnverified => "BACKUP_KEY_STORED_UNVERIFIED",
            KeyError::Random => "BACKUP_KEY_RANDOM",
            KeyError::StoreUnreadable => "BACKUP_KEY_STORE_UNREADABLE",
            KeyError::RemoteUnreadable => "BACKUP_KEY_REMOTE_UNREADABLE",
            KeyError::RemoteBackupMissing => "BACKUP_KEY_REMOTE_BACKUP_MISSING",
            KeyError::StateUnreadable => "BACKUP_KEY_STATE_UNREADABLE",
            KeyError::NotNewInstallation => "BACKUP_KEY_NOT_NEW_INSTALLATION",
            KeyError::WrongPhrase => "BACKUP_KEY_WRONG_PHRASE",
            KeyError::Phrase(_) => "BACKUP_KEY_PHRASE",
            KeyError::WrongWords => "BACKUP_KEY_WRONG_WORDS",
            KeyError::NoPendingKey => "BACKUP_KEY_NO_PENDING_KEY",
            KeyError::NoBackupsToCheck => "BACKUP_KEY_NO_BACKUPS_TO_CHECK",
            KeyError::StoreNotAbsolute => "BACKUP_KEY_STORE_NOT_ABSOLUTE",
            KeyError::NotConfigured => "BACKUP_KEY_NOT_CONFIGURED",
        }
    }
}

/// O cofre do sistema, na forma que o `keyring` o devolve (a tradução dos erros é `map_get`).
pub(crate) trait SecretStore: Sync {
    fn get_secret(&self) -> Result<Vec<u8>, keyring::Error>;
    fn set_secret(&self, secret: &[u8]) -> Result<(), keyring::Error>;
    fn delete_secret(&self) -> Result<(), keyring::Error>;
}

/// O privilégio de keyring atrás de `Arc` (para cruzar `spawn_blocking`): o do sistema nos
/// comandos, um fake nos testes.
pub(crate) type Keyring = Arc<dyn SecretStore + Send + Sync>;

/// O keyring do sistema. Fiação só por leitura: nenhum teste a alcança.
pub(crate) struct KeyringStore;

impl SecretStore for KeyringStore {
    fn get_secret(&self) -> Result<Vec<u8>, keyring::Error> {
        keyring::Entry::new(KEYRING_SERVICE, KEYRING_USER)?.get_secret()
    }

    fn set_secret(&self, secret: &[u8]) -> Result<(), keyring::Error> {
        keyring::Entry::new(KEYRING_SERVICE, KEYRING_USER)?.set_secret(secret)
    }

    fn delete_secret(&self) -> Result<(), keyring::Error> {
        keyring::Entry::new(KEYRING_SERVICE, KEYRING_USER)?.delete_credential()
    }
}

/// A chave-raiz `K` (a que a frase de 24 palavras escreve). Não é uma `VaultKey` do arca para
/// quem a usa: só `backup_key` a deriva, e o compilador impede de passá-la ao `backup()`.
pub(crate) struct RootKey(VaultKey);

impl fmt::Debug for RootKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RootKey(<redacted>)")
    }
}

impl RootKey {
    /// Chave nova e a frase que a escreve. Só em memória: nada é gravado aqui.
    pub(crate) fn generate() -> Result<(RootKey, RecoveryPhrase), KeyError> {
        let key = VaultKey::generate().map_err(|_| KeyError::Random)?;
        let phrase = key.to_phrase().map_err(KeyError::Phrase)?;
        Ok((RootKey(key), phrase))
    }

    /// Lê as 24 palavras. A frase nunca entra no erro.
    pub(crate) fn from_phrase(phrase: &str) -> Result<RootKey, KeyError> {
        VaultKey::from_phrase(phrase).map(RootKey).map_err(KeyError::Phrase)
    }

    /// Os 32 bytes guardados no keyring. Tamanho diferente é entrada danificada.
    pub(crate) fn from_stored(bytes: &[u8]) -> Result<RootKey, KeyError> {
        let array: [u8; 32] = bytes.try_into().map_err(|_| KeyError::Corrupt)?;
        Ok(RootKey(VaultKey::from_bytes(array)))
    }

    fn bytes(&self) -> Zeroizing<[u8; 32]> {
        self.0.export_bytes()
    }
}

/// A `VaultKey` que o anchor entrega ao arca: HKDF-SHA256 de `K`, sem sal (RFC 5869 §2.2: zeros),
/// com o domínio no `info` (§3.2). `K` tem 256 bits aleatórios, então o sal não acrescenta nada.
pub(crate) fn backup_key(root: &RootKey) -> VaultKey {
    let root_bytes = root.bytes();
    let hkdf = Hkdf::<Sha256>::new(None, &root_bytes[..]);
    let mut derived = Zeroizing::new([0u8; 32]);
    hkdf.expand(KEY_INFO, &mut derived[..]).expect("32 bytes is a valid HKDF-SHA256 output length");
    VaultKey::from_bytes(*derived)
}

/// O que a leitura do keyring achou.
pub(crate) enum Lookup {
    Found,
    Missing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FirstUse {
    /// Há chave guardada: use `load`.
    Ready,
    /// Instalação nova de verdade: pode gerar `K`, mostrar a frase e só então gravar.
    MayGenerate,
    /// Não há chave aqui, mas há estado de backup ou backups na loja: a pessoa digita a frase.
    MustTypePhrase,
}

/// A decisão, pura: só `Missing` sem estado e sem manifest libera gerar.
pub(crate) fn decide(lookup: Lookup, has_state: bool, has_manifests: bool) -> FirstUse {
    match (lookup, has_state || has_manifests) {
        (Lookup::Found, _) => FirstUse::Ready,
        (Lookup::Missing, false) => FirstUse::MayGenerate,
        (Lookup::Missing, true) => FirstUse::MustTypePhrase,
    }
}

/// Só `NoEntry` é "não há chave". Qualquer outro erro (o enum é `#[non_exhaustive]`) é "não
/// consegui olhar", e o erro não é guardado: `BadEncoding` e `BadDataFormat` levam bytes.
pub(crate) fn map_get(result: Result<Vec<u8>, keyring::Error>) -> Result<Option<Zeroizing<Vec<u8>>>, KeyError> {
    match result {
        Ok(bytes) => Ok(Some(Zeroizing::new(bytes))),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(_) => Err(KeyError::KeyringUnavailable),
    }
}

pub(crate) fn map_set(result: Result<(), keyring::Error>) -> Result<(), KeyError> {
    result.map_err(|_| KeyError::KeyringUnavailable)
}

/// A loja tem algum manifest? Sonda de pasta, sem chave e sem criar nada: `manifest/` ausente é
/// "não"; qualquer erro de leitura, ou `manifest/` que não é pasta (link, arquivo), é erro
/// (falha fechada). Conta qualquer entrada: sobra ou nome estranho viram "sim", o lado seguro.
pub(crate) fn store_has_manifests(store_dir: &Path) -> Result<bool, KeyError> {
    let manifests = store_dir.join(MANIFEST_DIR);
    match fs::symlink_metadata(&manifests) {
        Ok(meta) if meta.is_dir() => {
            let mut entries = fs::read_dir(&manifests).map_err(|_| KeyError::StoreUnreadable)?;
            match entries.next() {
                None => Ok(false),
                Some(Ok(_)) => Ok(true),
                Some(Err(_)) => Err(KeyError::StoreUnreadable),
            }
        }
        Ok(_) => Err(KeyError::StoreUnreadable),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err(KeyError::StoreUnreadable),
    }
}

/// Esta instalação já fez backup? A pasta de estado do arca (ou qualquer coisa com esse nome,
/// inclusive um link quebrado) existe. Só `NotFound` é "não"; erro de permissão é erro.
pub(crate) fn has_state(data_dir: &Path) -> Result<bool, KeyError> {
    match fs::symlink_metadata(data_dir.join(STATE_DIR)) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err(KeyError::StateUnreadable),
    }
}

/// A chave-raiz guardada, se houver. Tamanho diferente de 32 bytes é `Corrupt`, nunca "ausente".
fn read_root(store: &dyn SecretStore) -> Result<Option<RootKey>, KeyError> {
    map_get(store.get_secret())?.map(|bytes| RootKey::from_stored(&bytes)).transpose()
}

/// O que fazer no 1º uso. Com chave guardada devolve `Ready` sem olhar as pastas; sem chave, olha
/// o estado e a loja, e qualquer erro de leitura vira erro, nunca `MayGenerate`.
pub(crate) fn first_use(
    store: &dyn SecretStore,
    data_dir: &Path,
    store_dir: &Path,
) -> Result<FirstUse, KeyError> {
    if read_root(store)?.is_some() {
        return Ok(FirstUse::Ready);
    }
    let state = has_state(data_dir)?;
    let manifests = store_has_manifests(store_dir)?;
    Ok(decide(Lookup::Missing, state, manifests))
}

/// Destino remoto, 1ª etapa (ADR 0013 §6, sem rede): o que já se decide só com o keyring e o estado.
/// A loja remota só é sondada quando falta a chave E não há estado (`NeedsStoreProbe`): com chave
/// guardada o status é `Ready` mesmo sem rede, e com estado a pessoa digita a frase de qualquer jeito.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stage {
    Decided(FirstUse),
    NeedsStoreProbe,
}

/// A 1ª etapa do primeiro uso remoto: só keyring e estado, sem rede. Erro de leitura é erro.
pub(crate) fn first_use_stage(store: &dyn SecretStore, data_dir: &Path) -> Result<Stage, KeyError> {
    if read_root(store)?.is_some() {
        return Ok(Stage::Decided(FirstUse::Ready));
    }
    if has_state(data_dir)? {
        return Ok(Stage::Decided(FirstUse::MustTypePhrase));
    }
    Ok(Stage::NeedsStoreProbe)
}

/// O resultado de uma sonda da loja remota ("tem algum manifest?"). Só `remote_has_manifests` o
/// constrói (o campo é privado a este módulo): quem decide "pode gerar chave nova" no destino
/// remoto não consegue passar um `bool` qualquer no lugar da sonda, nem tratar o erro dela como
/// "vazio". Sem `Copy` nem `Clone`: cada decisão consome uma sonda, e guardar a do `begin` para o
/// `confirm` não compila. Limite: o tipo não diz de qual loja veio nem quando. Os testes o montam
/// por `probed`.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Probed(bool);

impl Probed {
    pub(crate) fn has_manifests(&self) -> bool {
        self.0
    }
}

/// Só para os testes que simulam o resultado da sonda sem uma loja.
#[cfg(test)]
pub(super) fn probed(has_manifests: bool) -> Probed {
    Probed(has_manifests)
}

/// A decisão do primeiro uso remoto com o resultado da sonda já em mãos (a rede ficou de fora da
/// trava). Relê keyring e estado: quem chama está sob a trava.
pub(crate) fn first_use_remote(
    store: &dyn SecretStore,
    data_dir: &Path,
    probed: Probed,
) -> Result<FirstUse, KeyError> {
    if read_root(store)?.is_some() {
        return Ok(FirstUse::Ready);
    }
    Ok(decide(Lookup::Missing, has_state(data_dir)?, probed.has_manifests()))
}

/// A loja remota tem algum manifest? Sem chave, só `list`. Qualquer erro do armazenamento, ou o
/// prazo estourado, é erro (nunca "vazio"): o motivo (cota, permissão, TLS, rede) não é
/// distinguido aqui, todos viram `RemoteUnreadable` (nunca `StoreUnreadable`, que é o código da
/// pasta local). Limite do rev fixado do arca: no `HubStore` o `404` da listagem só vira página
/// vazia quando o corpo é um `ListPage` válido (`check_status` devolve `false` e o booleano é
/// ignorado antes de ler o corpo como página); um `404` com outro corpo vira `InvalidData` e cai
/// em `RemoteUnreadable`; uma página JSON vazia (ou um gateway hostil que responde "vazio" a tudo)
/// dá `Probed(false)` — a presença de objetos no hub é só alegada.
pub(crate) async fn remote_has_manifests<S: BlobStore>(store: &S, deadline: Duration) -> Result<Probed, KeyError> {
    match tokio::time::timeout(deadline, store.list(ObjectKind::Manifest)).await {
        Ok(Ok(ids)) => Ok(Probed(!ids.is_empty())),
        Ok(Err(_)) | Err(_) => Err(KeyError::RemoteUnreadable),
    }
}

/// A loja com prazo POR OPERAÇÃO em `get`, `get_manifests` e `has`, não total: a conferência da
/// frase faz uma listagem (com o próprio `timeout` em `phrase_opens_store_in`), lê o primeiro
/// manifest com um `get` único (a frase certa para ali) e, quando ele não abre, lê o resto em
/// lotes de `get_manifests` (cada lote é uma operação; o limite do lote vem do `inner`). Um lote
/// em `OutOfMemory` é relido com `get` por id, cada um com o seu próprio prazo de operação; o
/// total continua limitado por `phrase_total_budget`. Um gateway que respeita o limite de pedidos
/// (120/min) leva tempo proporcional ao histórico; um prazo total de 120 s cortava a frase errada
/// numa loja grande como `RemoteUnreadable` (P44, bu1). Operação que não volta no prazo vira
/// `Unavailable(TimedOut)`, que quem chama traduz em `RemoteUnreadable`. `put`, `list` e `delete`
/// delegam direto (a única listagem de rede é a de `phrase_opens_store_in`, já dentro do
/// `timeout` externo; as demais vêm do `Remembered`). `has` tem o mesmo prazo por precaução,
/// embora a conferência no rev fixado do arca só chame `list`, `get` e `get_manifests`.
#[derive(Clone)]
pub(super) struct Timed<S> {
    inner: S,
    limit: Duration,
}

impl<S> Timed<S> {
    pub(super) fn new(inner: S, limit: Duration) -> Timed<S> {
        Timed { inner, limit }
    }
}

impl<S: BlobStore + Sync> BlobStore for Timed<S> {
    fn put(&self, id: &ObjectId, bytes: &[u8]) -> impl Future<Output = Result<(), StoreError>> + Send {
        self.inner.put(id, bytes)
    }

    fn get(&self, id: &ObjectId) -> impl Future<Output = Result<Option<Vec<u8>>, StoreError>> + Send {
        let id = *id;
        async move {
            match tokio::time::timeout(self.limit, self.inner.get(&id)).await {
                Ok(result) => result,
                Err(_) => Err(StoreError::Unavailable(io::ErrorKind::TimedOut)),
            }
        }
    }

    fn manifest_batch_limit(&self) -> usize {
        self.inner.manifest_batch_limit()
    }

    fn get_manifests(
        &self,
        ids: &[ObjectId],
    ) -> impl Future<Output = Vec<Result<Option<Vec<u8>>, StoreError>>> + Send
    where
        Self: Sync,
    {
        let ids = ids.to_vec();
        async move {
            let count = ids.len();
            match tokio::time::timeout(self.limit, self.inner.get_manifests(&ids)).await {
                Ok(results) => results,
                Err(_) => vec![Err(StoreError::Unavailable(io::ErrorKind::TimedOut)); count],
            }
        }
    }

    fn has(&self, id: &ObjectId) -> impl Future<Output = Result<bool, StoreError>> + Send {
        let id = *id;
        async move {
            match tokio::time::timeout(self.limit, self.inner.has(&id)).await {
                Ok(result) => result,
                Err(_) => Err(StoreError::Unavailable(io::ErrorKind::TimedOut)),
            }
        }
    }

    fn list(&self, kind: ObjectKind) -> impl Future<Output = Result<Vec<ObjectId>, StoreError>> + Send {
        self.inner.list(kind)
    }

    fn delete(&self, id: &ObjectId) -> impl Future<Output = Result<(), StoreError>> + Send {
        self.inner.delete(id)
    }

    fn capabilities(&self) -> Capabilities {
        self.inner.capabilities()
    }
}

/// Passos-base do teto da conferência dos manifests: no pior caso **sem lote**
/// (`manifest_batch_limit` 1) são dois por manifest (a leitura em `any_manifest_opens` e a
/// possível releitura em `heads()` quando o objeto não cabe no `Remembered` de 64 MiB ou a leitura
/// falha, que não é cacheada), no mínimo 1 e no máximo `PHRASE_MAX_STEPS` (8; com
/// `PHRASE_OP_TIMEOUT` de 120 s, até 16 min além da listagem de até 120 s e da sonda de até
/// 60 s, logo cerca de 19 min no pior caso sem lote do `restore`). Com o lote do `HubStore`, cada
/// lote de até 32 ids é uma operação (o histórico lê 1 `GET` + `ceil((N-1)/32)` lotes); mas um
/// lote que devolve `OutOfMemory` (acima de `MAX_GET_MANIFESTS_BYTES`) custa um `get` por id em
/// `OutOfMemory`, cada um como operação própria com o seu `op_timeout` — até N-1 operações a mais,
/// voltando perto do pior caso sem lote; o `timeout` total continua limitando a conferência.
/// Sem esse teto, uma listagem hostil de até 1.000.000 ids
/// (`HubStore::MAX_LIST_IDS`) com cada `get` perto de 120 s prenderia o portão da conta por dias;
/// acima do teto a conferência volta a terminar em `RemoteUnreadable`. O caminho de época forânea
/// (`heads_past_a_newer_epoch`) pode reler mais de duas vezes e estourar o teto antes; e com 5 a
/// 8 manifests sem lote o teto de 8 já corta a tolerância a duas releituras por manifest (N=8,
/// objetos fora do cache: 16 leituras possíveis contra 8 passos). Limites conhecidos, fail-closed.
/// Com 120 pedidos/min, 8 passos-base comportam cerca de 1.900 manifests sem lote (hipótese, não
/// medido); com lote o limite é maior (não medido).
const PHRASE_MAX_STEPS: u32 = 8;

pub(super) fn phrase_total_budget(op_timeout: Duration, manifests: usize) -> Duration {
    let steps = u32::try_from(manifests)
        .unwrap_or(u32::MAX)
        .saturating_mul(2)
        .clamp(1, PHRASE_MAX_STEPS);
    op_timeout.saturating_mul(steps)
}

/// Como `phrase_opens_store`, sobre qualquer `BlobStore`, com prazo por operação (`op_timeout`
/// em cada `get`, lote de `get_manifests` ou `has`; `has` também fica em `Timed`, se vier a ser
/// chamado) e um teto de `PHRASE_MAX_STEPS` passos-base para os
/// manifests (ver `phrase_total_budget`). Um manifest da época 0 que abra basta (diferente do
/// local, onde uma época maior da própria chave ao lado recusa). Quando nenhum abre, a decisão é
/// a de `phrase_verdict_of`: `Missing` (manifest listado que o `get` não devolveu) vira
/// `RemoteBackupMissing` e o resto que não seja `Object` vira `RemoteUnreadable`. Nunca
/// `StoreUnreadable` (o código e o texto da pasta local ficam só para o disco). Limite: um
/// gateway hostil que lista objetos seus, de hash válido e bytes lixo, cai em `Object`; e uma loja
/// que lista nada (página vazia ou só resíduo) dá `false` para qualquer frase. No `HubStore` do
/// rev fixado (`969f86a2`) um `404` na listagem também termina como página vazia quando o corpo é
/// um `ListPage` válido (`check_status` devolve `false` e o booleano é ignorado), e vira
/// `InvalidData` (`RemoteUnreadable`) quando o corpo não é.
///
/// O primeiro manifest que abre já prova a frase (`any_manifest_opens`): ele vai num `GET` único
/// (a frase certa, o caso comum, para em 1 pedido e não usa o lote); só quando ele não abre o
/// resto vai em lotes de `manifest_batch_limit().clamp(1, MAX_BATCH_IDS)` ids
/// (`POST /arca/v1/manifests/batch` no `HubStore`, quando ele suporta o lote). Só quando nenhum
/// abre vale o `heads()`, que lê da memória o que já foi lido e coube no teto. O teto é de tempo
/// (`op_timeout` vale para cada operação da loja; sem lote é um `get` por manifest, ver P44, bu1;
/// com o lote de 32 são `1 + ceil((N-1)/32)` operações, mais o que o `heads()` reler fora da
/// memória, mais um `get` por id em `OutOfMemory` — cada um com o seu `op_timeout`, ver PENDING
/// P44/ADR 0013), e a conferência dos manifests tem no máximo `op_timeout × PHRASE_MAX_STEPS`
/// (mais a listagem, com o próprio `op_timeout`). A listagem paginada inteira também tem o teto
/// de `op_timeout`. Limite do lote: um `get_manifests` do `HubStore` que cai no `GET` individual
/// (rota antiga/404/forma inválida) faz até 32 `GET`s dentro de uma única operação, então todos
/// dividem um só `op_timeout`; o `HubStore` limita os bytes devolvidos por chamada
/// (`MAX_GET_MANIFESTS_BYTES`) e os ids em `OutOfMemory` são relidos com `get`, cada um com seu
/// prazo (o total continua no `timeout` de `phrase_total_budget`).
pub(crate) async fn phrase_opens_store_in<S: BlobStore + Clone + Sync>(
    store: S,
    key: &VaultKey,
    op_timeout: Duration,
) -> Result<bool, KeyError> {
    let store = Remembered::new(Timed::new(store, op_timeout));
    let engine = Engine::new(store.clone(), EpochKeys::derive(key, 0), DEVICE)
        .map_err(|_| KeyError::RemoteUnreadable)?;
    let manifests = match tokio::time::timeout(op_timeout, store.list(ObjectKind::Manifest)).await {
        Ok(Ok(ids)) => ids.len(),
        Ok(Err(_)) | Err(_) => return Err(KeyError::RemoteUnreadable),
    };
    let total = phrase_total_budget(op_timeout, manifests);
    let check = async {
        if any_manifest_opens(&store, key).await? {
            return Ok(true);
        }
        let verdict = match engine.heads().await {
            Ok(heads) => phrase_verdict_of(&heads),
            Err(EngineError::NeedsNewKey { .. }) => heads_past_a_newer_epoch(&engine, &store, key)
                .await
                .ok_or(KeyError::RemoteUnreadable)?,
            Err(_) => return Err(KeyError::RemoteUnreadable),
        };
        match verdict {
            PhraseVerdict::Opens => Ok(true),
            PhraseVerdict::WrongPhrase => Ok(false),
            PhraseVerdict::Missing => Err(KeyError::RemoteBackupMissing),
            PhraseVerdict::Unreadable => Err(KeyError::RemoteUnreadable),
        }
    };
    tokio::time::timeout(total, check).await.unwrap_or(Err(KeyError::RemoteUnreadable))
}

/// Há um manifest da época 0 que abre com a chave? Para no primeiro (abrir é a prova: cifra
/// autenticada, e um manifest de outra época não abre com as chaves da 0). O primeiro id sai num
/// `GET` único (a frase certa para nele sem usar o lote); se ele não abre, os restantes vão em
/// lotes de `manifest_batch_limit().clamp(1, MAX_BATCH_IDS)` ids e o hash de cada um é conferido
/// antes de abrir (o `get_manifests` do arca não verifica, como o `get`). Um lote em
/// `OutOfMemory` (o `HubStore` limita os bytes por `get_manifests`) relê aquele id com `get`
/// individual, em vez de desistir. O serviço fora do ar ou sem cota é erro na hora; o objeto
/// ausente, corrompido ou grande demais é pulado, e quem o classifica é o `heads()`.
async fn any_manifest_opens<S: BlobStore + Sync>(store: &S, key: &VaultKey) -> Result<bool, KeyError> {
    let keys = EpochKeys::derive(key, 0);
    let ids = store.list(ObjectKind::Manifest).await.map_err(|_| KeyError::RemoteUnreadable)?;
    let Some((first, rest)) = ids.split_first() else { return Ok(false) };
    if manifest_answer_opens(store.get(first).await, *first, &keys)? {
        return Ok(true);
    }
    let limit = store.manifest_batch_limit().clamp(1, MAX_BATCH_IDS);
    for chunk in rest.chunks(limit) {
        let results = store.get_manifests(chunk).await;
        if results.len() != chunk.len() {
            return Err(KeyError::RemoteUnreadable);
        }
        for (id, result) in chunk.iter().zip(results) {
            let result = match result {
                Err(StoreError::Unavailable(io::ErrorKind::OutOfMemory)) => store.get(id).await,
                other => other,
            };
            if manifest_answer_opens(result, *id, &keys)? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Se `answer` traz um manifest que abre com `keys`; confere o hash antes (como o `verified_get`
/// do `get` único). Erro sistêmico/de contrato (`Unavailable`, `QuotaExceeded`, `IdMismatch`,
/// `AccountGone`) vira `RemoteUnreadable` na hora; ausente, `Corrupt`, de hash errado ou grande
/// demais (`InvalidData`) é pulado e quem o classifica é o `heads()`.
fn manifest_answer_opens(
    answer: Result<Option<Vec<u8>>, StoreError>,
    id: ObjectId,
    keys: &EpochKeys,
) -> Result<bool, KeyError> {
    match answer {
        Ok(Some(bytes)) => {
            if ObjectId::of(id.kind, &bytes) != id {
                return Ok(false);
            }
            Ok(Manifest::open(keys, &bytes).is_ok())
        }
        Ok(None) | Err(StoreError::Corrupt) => Ok(false),
        Err(StoreError::Unavailable(kind)) if kind == io::ErrorKind::InvalidData => Ok(false),
        Err(StoreError::Unavailable(_))
        | Err(StoreError::QuotaExceeded)
        | Err(StoreError::IdMismatch)
        | Err(StoreError::AccountGone) => Err(KeyError::RemoteUnreadable),
    }
}

/// Teto dos bytes de objetos lidos que uma conferência de frase **guarda** em memória (o cache).
/// O serviço não é confiável e cada manifest pode ter dezenas de MiB: sem teto, lixo listado
/// poderia derrubar o app. O `HubStore` limita os bytes devolvidos por `get_manifests`
/// (`MAX_GET_MANIFESTS_BYTES`) e os ids em `OutOfMemory` são relidos com `get` um a um
/// (`Engine` e `any_manifest_opens`); o vetor de uma chamada de `get_manifests` ainda chega
/// inteiro antes de o `Remembered` cortar. O teto da chamada limita o que vem do `HubStore`, não
/// os clones do que já estava em memória e vai no mesmo vetor. O pico pode chegar a cerca de 3×
/// este teto (cache + clones do cache no vetor + bytes novos do lote ou de um `get`), fora a cópia
/// decifrada e o trânsito do `reqwest`/`serde_json`; conta por leitura, não medido.
pub(super) const REMEMBER_BUDGET: usize = 64 * 1024 * 1024;

/// A loja com a listagem e os objetos já lidos guardados em memória, para uma conferência de
/// frase: a segunda passada não gasta outro pedido. Vale para `get` e para `get_manifests` (o
/// lote só busca do `inner` os ids que não estão em memória). O que passar do teto não é guardado,
/// e é pedido de novo; erros também (um objeto grande demais para a leitura é pedido a cada
/// passada). Só vale dentro de uma operação (não vê o que mudar na loja depois).
#[derive(Clone)]
pub(super) struct Remembered<S> {
    inner: S,
    seen: Arc<Mutex<Seen>>,
    budget: usize,
}

#[derive(Default)]
struct Seen {
    lists: HashMap<ObjectKind, Vec<ObjectId>>,
    objects: HashMap<ObjectId, Option<Vec<u8>>>,
    bytes: usize,
}

impl<S> Remembered<S> {
    pub(super) fn new(inner: S) -> Remembered<S> {
        Remembered::with_budget(inner, REMEMBER_BUDGET)
    }

    pub(super) fn with_budget(inner: S, budget: usize) -> Remembered<S> {
        Remembered { inner, seen: Arc::default(), budget }
    }

    fn seen(&self) -> std::sync::MutexGuard<'_, Seen> {
        self.seen.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl<S: BlobStore + Sync> BlobStore for Remembered<S> {
    fn put(&self, id: &ObjectId, bytes: &[u8]) -> impl Future<Output = Result<(), StoreError>> + Send {
        self.inner.put(id, bytes)
    }

    fn get(&self, id: &ObjectId) -> impl Future<Output = Result<Option<Vec<u8>>, StoreError>> + Send {
        let id = *id;
        async move {
            let known = self.seen().objects.get(&id).cloned();
            if let Some(object) = known {
                // sem ceder a vez, uma passada feita só de memória prenderia o executor (e o
                // teto total não teria ponto de checagem nem como rodar)
                tokio::task::yield_now().await;
                return Ok(object);
            }
            let object = self.inner.get(&id).await?;
            let size = object.as_ref().map_or(0, Vec::len);
            let mut seen = self.seen();
            if size <= self.budget.saturating_sub(seen.bytes) {
                seen.bytes += size;
                seen.objects.insert(id, object.clone());
            }
            drop(seen);
            Ok(object)
        }
    }

    fn manifest_batch_limit(&self) -> usize {
        self.inner.manifest_batch_limit()
    }

    /// `get_manifests` com a mesma memória do `get`: o que já foi lido sai da memória (cedendo a
    /// vez ao executor); o resto vai numa chamada ao `inner` e o que couber no orçamento é
    /// guardado para a próxima passada. Resultados na ordem de `ids`.
    async fn get_manifests(&self, ids: &[ObjectId]) -> Vec<Result<Option<Vec<u8>>, StoreError>>
    where
        Self: Sync,
    {
        if ids.is_empty() {
            return Vec::new();
        }
        let mut results: Vec<Option<Result<Option<Vec<u8>>, StoreError>>> = vec![None; ids.len()];
        let mut fetch: Vec<(usize, ObjectId)> = Vec::new();
        for (index, id) in ids.iter().enumerate() {
            let known = self.seen().objects.get(id).cloned();
            if let Some(object) = known {
                // sem ceder a vez, uma passada feita só de memória prenderia o executor
                tokio::task::yield_now().await;
                results[index] = Some(Ok(object));
            } else {
                fetch.push((index, *id));
            }
        }
        if fetch.is_empty() {
            return results.into_iter().map(|result| result.expect("cached answer")).collect();
        }
        let fetch_ids: Vec<ObjectId> = fetch.iter().map(|(_, id)| *id).collect();
        let got = self.inner.get_manifests(&fetch_ids).await;
        if got.len() != fetch.len() {
            let error = StoreError::Unavailable(io::ErrorKind::Other);
            for (index, _) in fetch {
                results[index] = Some(Err(error.clone()));
            }
            return results.into_iter().map(|result| result.expect("answer")).collect();
        }
        for ((index, id), result) in fetch.into_iter().zip(got) {
            if let Ok(object) = &result {
                let size = object.as_ref().map_or(0, Vec::len);
                let mut seen = self.seen();
                if size <= self.budget.saturating_sub(seen.bytes) {
                    seen.bytes += size;
                    seen.objects.insert(id, object.clone());
                }
                drop(seen);
            }
            results[index] = Some(result);
        }
        results.into_iter().map(|result| result.expect("answer")).collect()
    }

    fn has(&self, id: &ObjectId) -> impl Future<Output = Result<bool, StoreError>> + Send {
        self.inner.has(id)
    }

    fn list(&self, kind: ObjectKind) -> impl Future<Output = Result<Vec<ObjectId>, StoreError>> + Send {
        async move {
            let known = self.seen().lists.get(&kind).cloned();
            if let Some(ids) = known {
                return Ok(ids);
            }
            let ids = self.inner.list(kind).await?;
            self.seen().lists.insert(kind, ids.clone());
            Ok(ids)
        }
    }

    fn delete(&self, id: &ObjectId) -> impl Future<Output = Result<(), StoreError>> + Send {
        self.inner.delete(id)
    }

    fn capabilities(&self) -> Capabilities {
        self.inner.capabilities()
    }
}

/// A loja tem um manifest de época maior que a do app, que o `heads()` não atravessa (P44 (k)):
/// primeiro, o que a chave de fato abre. Se a maior época que abre é a 0, a única que o app usa,
/// abre; se é maior, `None`. Se nada abre ou a descoberta aborta (um arquivo grande demais basta),
/// quem decide é a regra de sempre: os forjados são reconhecidos só na memória deste `engine`, que
/// não tem estado e não grava nada, e o `heads()` é lido de novo. `None` se ele ainda não lê.
async fn heads_past_a_newer_epoch<S: BlobStore + Sync>(
    engine: &Engine<S>,
    store: &S,
    key: &VaultKey,
) -> Option<PhraseVerdict> {
    match discover_epoch(store, key).await {
        Ok(found) if found.epoch == 0 => Some(PhraseVerdict::Opens),
        Ok(_) => None,
        Err(_) => {
            let newer = engine.foreign_epochs().await.ok()?;
            engine.acknowledge_foreign(&newer).await.ok()?;
            engine.heads().await.ok().map(|heads| phrase_verdict_of(&heads))
        }
    }
}

/// O que as pontas e os manifests recusados dizem sobre a frase (a regra do local; o remoto só
/// chega aqui quando nenhum manifest da época 0 abre; cada destino traduz o resultado para o seu
/// código de erro). `Opens`:
/// há uma ponta que abre com esta chave, e manifest recusado ao lado não a impede. Sem ponta:
/// `Object` (o que não abre com esta chave e também manifest malformado: cabeçalho inválido, que
/// o arca decodifica em claro, ou corpo que o manifest não aceita depois de abrir) não impede
/// "frase errada"; `MissingObject` é `Missing`; qualquer outra recusa (`Corrupt`, `InvalidData`...)
/// é `Unreadable`. Não vê o que o `list` omite (nome fora de `<64 hex>`, link, subpasta, resíduo
/// de sync) nem manifests que somem entre a sonda e o `list`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PhraseVerdict {
    Opens,
    WrongPhrase,
    Missing,
    Unreadable,
}

pub(crate) fn phrase_verdict_of(heads: &Heads) -> PhraseVerdict {
    if !heads.tips.is_empty() {
        return PhraseVerdict::Opens;
    }
    let mut missing = false;
    for rejected in &heads.rejected {
        match rejected.error {
            EngineError::Object(_) => {}
            EngineError::MissingObject => missing = true,
            _ => return PhraseVerdict::Unreadable,
        }
    }
    if missing {
        PhraseVerdict::Missing
    } else {
        PhraseVerdict::WrongPhrase
    }
}

/// A regra local: `Missing` e `Unreadable` continuam virando `StoreUnreadable` (o código e o texto
/// da pasta local não mudam); o remoto usa `phrase_verdict_of` direto.
pub(crate) fn phrase_verdict(heads: &Heads) -> Result<bool, KeyError> {
    match phrase_verdict_of(heads) {
        PhraseVerdict::Opens => Ok(true),
        PhraseVerdict::WrongPhrase => Ok(false),
        PhraseVerdict::Missing | PhraseVerdict::Unreadable => Err(KeyError::StoreUnreadable),
    }
}

/// Como `save_generated`, para o destino remoto: `probed` vem da sonda feita fora da trava, e a
/// decisão (keyring, estado) é refeita sob a trava. Não refaz a sonda: quem chama é responsável
/// por ela ser recente (`KeyFlow::confirm_remote_commit` a recebe depois de `confirm_remote_check`).
pub(crate) fn save_generated_decided(
    store: &dyn SecretStore,
    data_dir: &Path,
    probed: Probed,
    root: &RootKey,
    lock: &Mutex<()>,
) -> Result<(), KeyError> {
    let _guard = lock_for(lock);
    match first_use_remote(store, data_dir, probed)? {
        FirstUse::MayGenerate => store_checked(store, root),
        FirstUse::Ready => Err(KeyError::AlreadyConfigured),
        FirstUse::MustTypePhrase => Err(KeyError::NotNewInstallation),
    }
}

/// A chave de backup (já derivada), se houver chave guardada.
pub(crate) fn load(store: &dyn SecretStore) -> Result<Option<VaultKey>, KeyError> {
    Ok(read_root(store)?.map(|root| backup_key(&root)))
}

/// A chave de backup para os comandos que exigem uma chave já configurada: sem entrada no
/// keyring é `NotConfigured`, nunca um `unwrap` nem "ausente = gere outra".
pub(crate) fn load_required(store: &dyn SecretStore) -> Result<VaultKey, KeyError> {
    load(store)?.ok_or(KeyError::NotConfigured)
}

fn lock_for(lock: &Mutex<()>) -> std::sync::MutexGuard<'_, ()> {
    lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Grava `K` sem sobrescrever e confere lendo de volta. Quem chama já tem a trava.
fn store_checked(store: &dyn SecretStore, root: &RootKey) -> Result<(), KeyError> {
    if read_root(store)?.is_some() {
        return Err(KeyError::AlreadyConfigured);
    }
    map_set(store.set_secret(&root.bytes()[..]))?;
    // Depois de um `set` que funcionou, a leitura que falha NÃO prova que nada foi gravado: a chave
    // pode estar no keyring. `Corrupt` (bytes de tamanho errado) continua `Corrupt`.
    match read_root(store) {
        Ok(Some(back)) if *back.bytes() == *root.bytes() => Ok(()),
        Ok(_) => Err(KeyError::NotStored),
        Err(KeyError::KeyringUnavailable) => Err(KeyError::StoredUnverified),
        Err(other) => Err(other),
    }
}

/// Grava uma chave que a pessoa DIGITOU (a frase de um backup que já existe). Se a loja tem
/// manifests, a frase tem de abri-los: uma frase válida mas de outro produto não vai ao keyring
/// (a entrada nunca se sobrescreve, então ela ficaria presa). Sem manifest na loja (o estado
/// existe mas a loja mudou de lugar) não há como conferir: limite escrito no ADR 0012. Nunca
/// sobrescreve: entrada existente é `AlreadyConfigured` (e uma danificada, `Corrupt`).
pub(crate) async fn save_typed(
    store: &dyn SecretStore,
    store_dir: &Path,
    root: &RootKey,
    lock: &Mutex<()>,
) -> Result<(), KeyError> {
    if store_has_manifests(store_dir)? && !phrase_opens_store(store_dir, &backup_key(root)).await? {
        return Err(KeyError::WrongPhrase);
    }
    store_checked_under(store, root, lock)
}

fn store_checked_under(store: &dyn SecretStore, root: &RootKey, lock: &Mutex<()>) -> Result<(), KeyError> {
    let _guard = lock_for(lock);
    store_checked(store, root)
}

/// A frase conferida contra a loja remota: só `verify_phrase_on_store_in` constrói este valor
/// (depois de `phrase_opens_store_in` devolver `Ok(true)`), e `save_verified` é o único que o
/// aceita. Uma frase digitada não chega ao keyring por um caminho que esqueceu a conferência.
pub(super) struct VerifiedRoot(RootKey);

/// Confere a frase contra a loja remota e devolve a raiz pronta para `save_verified`. `WrongPhrase`
/// quando a frase é válida e não abre nada; `RemoteBackupMissing`/`RemoteUnreadable` nos erros da
/// loja; `Phrase` na frase fora da forma.
pub(super) async fn verify_phrase_on_store_in<S: BlobStore + Clone + Sync>(
    store: S,
    phrase: &str,
    op_timeout: Duration,
) -> Result<VerifiedRoot, KeyError> {
    let root = RootKey::from_phrase(phrase)?;
    let key = backup_key(&root);
    if !phrase_opens_store_in(store, &key, op_timeout).await? {
        return Err(KeyError::WrongPhrase);
    }
    Ok(VerifiedRoot(root))
}

/// Grava `K` depois de a frase ter aberto a loja remota (`VerifiedRoot`): toma a trava e nunca
/// sobrescreve (`store_checked`). `pub(super)` (visível em `backup_arca` e descendentes, fora de
/// `commands`); a garantia é o campo privado de `VerifiedRoot` e o único construtor dele
/// (`verify_phrase_on_store_in`): uma frase digitada sem `VerifiedRoot` não tem como chegar aqui.
pub(super) fn save_verified(
    store: &dyn SecretStore,
    verified: VerifiedRoot,
    lock: &Mutex<()>,
) -> Result<(), KeyError> {
    store_checked_under(store, &verified.0, lock)
}

/// Grava uma chave GERADA, depois de a pessoa confirmar a frase (a confirmação é da tela). A
/// decisão de `first_use` é refeita sob a trava, porque minutos se passam entre "pode gerar" e "a
/// pessoa confirmou" (a loja pode ter terminado de sincronizar). Fora `save_typed`,
/// `save_generated` e o par remoto (`save_generated_decided`, que refaz keyring e estado e recebe
/// a sonda da loja de fora; `save_verified`, que só aceita a frase conferida pelo `VerifiedRoot`),
/// não há outro caminho público para gravar `K`: `store_checked` é privado de propósito.
pub(crate) fn save_generated(
    store: &dyn SecretStore,
    data_dir: &Path,
    store_dir: &Path,
    root: &RootKey,
    lock: &Mutex<()>,
) -> Result<(), KeyError> {
    let _guard = lock_for(lock);
    match first_use(store, data_dir, store_dir)? {
        FirstUse::MayGenerate => store_checked(store, root),
        FirstUse::Ready => Err(KeyError::AlreadyConfigured),
        FirstUse::MustTypePhrase => Err(KeyError::NotNewInstallation),
    }
}

/// A chave de backup derivada de uma frase digitada abre algum manifest da loja? Só no caminho
/// "digitou a frase" com manifests presentes: uma frase válida mas de outro produto não abre nada
/// e não deve ir ao keyring (a entrada não se sobrescreve). Abre a loja (o `DiskStore` cria as
/// pastas que faltarem): chame só depois de `store_has_manifests` dar `true`. A decisão é a de
/// `phrase_verdict`: manifest recusado por motivo que não seja
/// `EngineError::Object` (`Corrupt`, `MissingObject`, `InvalidData`), sem ponta que abra, é
/// `StoreUnreadable`, não "frase errada". Sem prazo, como sempre foi no disco local.
pub(crate) async fn phrase_opens_store(store_dir: &Path, key: &VaultKey) -> Result<bool, KeyError> {
    let store = DiskStore::open(store_dir).map_err(|_| KeyError::StoreUnreadable)?;
    let engine =
        Engine::new(store, EpochKeys::derive(key, 0), DEVICE).map_err(|_| KeyError::StoreUnreadable)?;
    match engine.heads().await {
        Ok(heads) => phrase_verdict(&heads),
        Err(EngineError::NeedsNewKey { .. }) => {
            let store = DiskStore::open(store_dir).map_err(|_| KeyError::StoreUnreadable)?;
            match heads_past_a_newer_epoch(&engine, &store, key).await {
                Some(PhraseVerdict::Opens) => Ok(true),
                Some(PhraseVerdict::WrongPhrase) => Ok(false),
                Some(PhraseVerdict::Missing | PhraseVerdict::Unreadable) | None => Err(KeyError::StoreUnreadable),
            }
        }
        Err(_) => Err(KeyError::StoreUnreadable),
    }
}
