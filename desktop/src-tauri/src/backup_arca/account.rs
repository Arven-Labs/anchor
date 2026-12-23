//! Conta do serviço Anchor no backup (ADR 0013 §4 e §5; P44, fatia 3). Esqueleto do PR: as
//! funções reais vêm no commit seguinte.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::watch;

use super::destination::RemoteId;
use super::key::{KeyError, SecretStore};
use super::portal::Portal;
use super::BackupError;

/// O cofre da credencial de cada destino e a sonda do keyring.
pub(crate) trait CredentialStores: Send + Sync {
    fn probe(&self) -> Result<(), KeyError>;
    fn store(&self, id: &RemoteId) -> Arc<dyn SecretStore + Send + Sync>;
}

pub(crate) struct SystemCredentialStores;

impl CredentialStores for SystemCredentialStores {
    fn probe(&self) -> Result<(), KeyError> {
        Err(KeyError::KeyringUnavailable)
    }

    fn store(&self, _id: &RemoteId) -> Arc<dyn SecretStore + Send + Sync> {
        unimplemented!()
    }
}

pub(crate) struct RemoteAccount {
    portal: Mutex<Option<Arc<Portal>>>,
    busy: Arc<AtomicBool>,
    cancel: Mutex<Option<watch::Sender<bool>>>,
}

impl Default for RemoteAccount {
    fn default() -> Self {
        RemoteAccount {
            portal: Mutex::new(None),
            busy: Arc::new(AtomicBool::new(false)),
            cancel: Mutex::new(None),
        }
    }
}

pub(crate) struct AccountTicket {
    busy: Arc<AtomicBool>,
}

impl Drop for AccountTicket {
    fn drop(&mut self) {
        let _ = &self.busy;
    }
}

impl RemoteAccount {
    pub(crate) fn try_begin(&self) -> Result<AccountTicket, BackupError> {
        Err(BackupError::AccountBusy)
    }

    pub(crate) fn portal(&self) -> Result<Arc<Portal>, BackupError> {
        Err(BackupError::AccountServiceUnavailable)
    }

    pub(crate) fn attach_cancel(&self, sender: watch::Sender<bool>) {
        let _ = sender;
    }

    pub(crate) fn finish_cancel(&self) {}

    pub(crate) fn cancel_login(&self) {}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DisconnectOutcome {
    pub revoked: bool,
}

pub(crate) async fn connect<B>(
    _portal: Arc<Portal>,
    _data_dir: PathBuf,
    _stores: Arc<dyn CredentialStores>,
    _open_browser: B,
    _deadline: Duration,
    _cancel: watch::Receiver<bool>,
) -> Result<(), BackupError>
where
    B: FnOnce(&str) -> Result<(), ()> + Send + 'static,
{
    Err(BackupError::Store)
}

pub(crate) async fn disconnect(
    _portal: Arc<Portal>,
    _data_dir: PathBuf,
    _stores: Arc<dyn CredentialStores>,
) -> Result<DisconnectOutcome, BackupError> {
    Err(BackupError::Store)
}
