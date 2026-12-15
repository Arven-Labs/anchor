//! Chave do backup cifrado (ADR 0012, P44 f). ESQUELETO: compila e devolve valores errados de
//! propósito, para a rodada vermelha cair por asserção. A implementação vem no commit seguinte.

use std::fmt;
use std::path::Path;
use std::sync::Mutex;

use arca_core::recovery::{PhraseError, RecoveryPhrase};
use arca_core::VaultKey;
use zeroize::Zeroizing;

/// Entrada do keyring (formato: some o acesso se mudar; ADR 0012).
pub(crate) const KEYRING_SERVICE: &str = "anchor";
pub(crate) const KEYRING_USER: &str = "backup-key-v1";
/// Domínio da derivação (ADR 0012, decisão 2). Fixo desde o 1º backup real.
pub(crate) const KEY_INFO: &[u8] = b"anchor/backup/v1";

/// Trava do processo para gerar e gravar a chave.
pub(crate) static KEY_LOCK: Mutex<()> = Mutex::new(());

/// Erros da chave. Texto fixo e `Debug` sem payload: nunca carrega bytes de chave nem a frase.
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
    #[error("the system could not produce random bytes")]
    Random,
    #[error("the backup folder could not be inspected")]
    StoreUnreadable,
    #[error("the data folder could not be inspected")]
    StateUnreadable,
    #[error("this installation already has a backup state or backups: type the recovery phrase")]
    NotNewInstallation,
    #[error("recovery phrase refused: {0}")]
    Phrase(PhraseError),
}

/// O cofre do sistema, na forma que o `keyring` a devolve (a tradução dos erros é `map_get`).
pub(crate) trait SecretStore {
    fn get_secret(&self) -> Result<Vec<u8>, keyring::Error>;
    fn set_secret(&self, secret: &[u8]) -> Result<(), keyring::Error>;
}

/// O keyring do sistema. Fiação só por leitura: nenhum teste a alcança.
pub(crate) struct KeyringStore;

impl SecretStore for KeyringStore {
    fn get_secret(&self) -> Result<Vec<u8>, keyring::Error> {
        keyring::Entry::new(KEYRING_SERVICE, KEYRING_USER)?.get_secret()
    }

    fn set_secret(&self, secret: &[u8]) -> Result<(), keyring::Error> {
        keyring::Entry::new(KEYRING_SERVICE, KEYRING_USER)?.set_secret(secret)
    }
}

/// A chave-raiz `K` (a que a frase de 24 palavras escreve). Não vira `VaultKey` do arca: só
/// `backup_key` a deriva.
pub(crate) struct RootKey(VaultKey);

impl fmt::Debug for RootKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RootKey(<redacted>)")
    }
}

impl RootKey {
    pub(crate) fn generate() -> Result<(RootKey, RecoveryPhrase), KeyError> {
        let key = VaultKey::generate().map_err(|_| KeyError::Random)?;
        let phrase = key.to_phrase().map_err(KeyError::Phrase)?;
        Ok((RootKey(key), phrase))
    }

    pub(crate) fn from_phrase(_phrase: &str) -> Result<RootKey, KeyError> {
        Ok(RootKey(VaultKey::from_bytes([0u8; 32])))
    }

    /// Os 32 bytes guardados no keyring. Tamanho diferente é entrada danificada.
    pub(crate) fn from_stored(bytes: &[u8]) -> Result<RootKey, KeyError> {
        let array: [u8; 32] = bytes.try_into().map_err(|_| KeyError::Corrupt)?;
        Ok(RootKey(VaultKey::from_bytes(array)))
    }
}

/// A `VaultKey` que o anchor entrega ao arca.
pub(crate) fn backup_key(root: &RootKey) -> VaultKey {
    VaultKey::from_bytes(*root.0.export_bytes())
}

pub(crate) enum Lookup {
    Found,
    Missing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FirstUse {
    Ready,
    MayGenerate,
    MustTypePhrase,
}

pub(crate) fn decide(_lookup: Lookup, _has_state: bool, _has_manifests: bool) -> FirstUse {
    FirstUse::Ready
}

pub(crate) fn map_get(result: Result<Vec<u8>, keyring::Error>) -> Result<Option<Zeroizing<Vec<u8>>>, KeyError> {
    Ok(result.ok().map(Zeroizing::new))
}

pub(crate) fn map_set(result: Result<(), keyring::Error>) -> Result<(), KeyError> {
    result.map_err(|_| KeyError::Corrupt)
}

pub(crate) fn store_has_manifests(_store_dir: &Path) -> Result<bool, KeyError> {
    Ok(false)
}

pub(crate) fn has_state(_data_dir: &Path) -> Result<bool, KeyError> {
    Ok(false)
}

pub(crate) fn first_use(_store: &dyn SecretStore, _data_dir: &Path, _store_dir: &Path) -> Result<FirstUse, KeyError> {
    Ok(decide(Lookup::Missing, false, false))
}

pub(crate) fn load(_store: &dyn SecretStore) -> Result<Option<VaultKey>, KeyError> {
    Ok(None)
}

pub(crate) fn save_confirmed(_store: &dyn SecretStore, _root: &RootKey, _lock: &Mutex<()>) -> Result<(), KeyError> {
    Ok(())
}

pub(crate) fn save_generated(
    _store: &dyn SecretStore,
    _data_dir: &Path,
    _store_dir: &Path,
    _root: &RootKey,
    _lock: &Mutex<()>,
) -> Result<(), KeyError> {
    Ok(())
}

pub(crate) async fn phrase_opens_store(_store_dir: &Path, _backup_key: &VaultKey) -> Result<bool, KeyError> {
    Ok(true)
}
