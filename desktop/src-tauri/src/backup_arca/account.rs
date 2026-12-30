//! Conta do serviço Anchor no backup (ADR 0013 §4 e §5; P44, fatia 3). Os comandos de
//! `commands/backup_remote.rs` executam um fluxo por vez (login ou desconexão), com um `Portal`
//! único no estado do app; a tela é `desktop/src/settings/BackupKeySection.tsx`.
//!
//! Regras que o fluxo guarda: o keyring é sondado ANTES de abrir o navegador (sem Secret Service
//! cada tentativa emitiria uma credencial à toa); o `DeviceId` é persistido antes do login e
//! reusado ao reconectar; a conta do `Grant` é conferida antes de gravar (outra conta é recusada,
//! a credencial não usada é revogada e a conexão atual fica intacta); a gravação segue a ordem
//! `device_id` -> credencial (no cofre do destino da conta) -> config; na desconexão: revoke
//! (melhor esforço) -> apaga credencial -> esquece o `DeviceId` -> limpa a config. Falha do
//! `forget_device_id` não impede apagar a credencial nem é engolida: é devolvida depois do
//! trabalho local e a config fica para a pessoa tentar de novo.
//!
//! Limites: duas instâncias do app não são cobertas (o `DeviceId` tem só a trava de processo);
//! cancelar durante a troca do code perde a credencial já emitida (ela ocupa uma vaga até ser
//! revogada no portal ou vencer); cancelar depois de o portal já ter emitido a credencial e antes
//! da gravação tenta revogá-la, mas não há como saber pelo portal falso se o pedido chegou; uma
//! renovação em voo durante a desconexão pode rotacionar a credencial no portal e deixar a nova
//! sem cópia local (limite até o provedor real ser ligado); `revoke` é melhor esforço e a falha
//! não bloqueia a limpeza local; o portal, o navegador e o keyring reais não são exercidos por
//! teste. O `Portal` é criado sob demanda; se a desconexão não precisa revogar (sem credencial
//! válida), a falha de construir o cliente não impede a limpeza local.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::sync::watch;
use zeroize::Zeroizing;

use super::config::{self, BackupConfig};
use super::destination::{service_destination, RemoteId, GATEWAY_URL};
use super::key::{map_get, KeyError, SecretStore, KEYRING_SERVICE, KEYRING_USER};
use super::operation::Operations;
use super::portal::{
    self, is_credential, save_credential, token_provider, CredentialStore, Grant, Portal, PortalError, RefusalCode,
    PROVIDER_DEADLINE,
};
use super::portal_login::{login, DeviceId, LoginError};
use super::remote::{open_hub, SharedHub};
use super::BackupError;

/// O cofre da credencial de cada destino e a sonda do keyring.
pub(crate) trait CredentialStores: Send + Sync {
    /// Lê uma entrada conhecida só para saber se o keyring responde; `NoEntry` é `Ok`.
    fn probe(&self) -> Result<(), KeyError>;
    fn store(&self, id: &RemoteId) -> Arc<dyn SecretStore + Send + Sync>;
}

/// O keyring do sistema.
pub(crate) struct SystemCredentialStores;

impl CredentialStores for SystemCredentialStores {
    fn probe(&self) -> Result<(), KeyError> {
        let entry =
            keyring::Entry::new(KEYRING_SERVICE, KEYRING_USER).map_err(|_| KeyError::KeyringUnavailable)?;
        map_get(entry.get_secret()).map(|_| ())
    }

    fn store(&self, id: &RemoteId) -> Arc<dyn SecretStore + Send + Sync> {
        Arc::new(CredentialStore::for_destination(id))
    }
}

/// Estado da conta remota no app: um `Portal` só (o "um login por vez" vale por instância), o
/// `HubStore` único do destino e a trava de uma operação exclusiva (login, desconexão, troca de
/// pasta e os comandos remotos da chave).
pub(crate) struct RemoteAccount {
    portal: Mutex<Option<Arc<Portal>>>,
    hub: Mutex<Option<(RemoteId, SharedHub)>>,
    busy: Arc<AtomicBool>,
    cancel: Mutex<Option<watch::Sender<bool>>>,
    operations: Operations,
}

impl Default for RemoteAccount {
    fn default() -> Self {
        RemoteAccount {
            portal: Mutex::new(None),
            hub: Mutex::new(None),
            busy: Arc::new(AtomicBool::new(false)),
            cancel: Mutex::new(None),
            operations: Operations::default(),
        }
    }
}

/// Ocupa a operação exclusiva; solta ao ser largado (inclusive se o comando for abandonado). A
/// soltura não espera uma thread de `spawn_blocking` já iniciada: se o runtime abandonar o futuro
/// do comando no meio de uma gravação, a thread termina depois (limite não medido; registro no
/// PENDING).
pub(crate) struct AccountTicket {
    busy: Arc<AtomicBool>,
}

impl Drop for AccountTicket {
    fn drop(&mut self) {
        self.busy.store(false, Ordering::Release);
    }
}

impl RemoteAccount {
    pub(crate) fn try_begin(&self) -> Result<AccountTicket, BackupError> {
        self.busy
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map(|_| AccountTicket { busy: Arc::clone(&self.busy) })
            .map_err(|_| BackupError::AccountBusy)
    }

    /// O envio ou a restauração em curso (progresso e cancelamento), sem o portão.
    pub(crate) fn operations(&self) -> &Operations {
        &self.operations
    }

    /// O `Portal` único do app, criado na primeira chamada. Falha de criação do cliente não fica
    /// guardada: a próxima chamada tenta de novo.
    pub(crate) fn portal(&self) -> Result<Arc<Portal>, BackupError> {
        let mut slot = self.portal.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(portal) = slot.as_ref() {
            return Ok(Arc::clone(portal));
        }
        let portal = Arc::new(Portal::production().map_err(|_| BackupError::AccountServiceUnavailable)?);
        *slot = Some(Arc::clone(&portal));
        Ok(portal)
    }

    /// O `HubStore` único do destino, um por processo (ADR 0013 §5), devolvido como `SharedHub`
    /// (`Arc<HubStore>` + `BlobStore`): o mesmo valor entre comandos, e o `HubStore` também
    /// compartilha token e single-flight do `401` pelo `Clone`. A credencial é lida do keyring do
    /// destino a cada renovação (`token_provider`), então uma credencial nova vale na próxima
    /// renovação. O `Portal` é o único do `RemoteAccount`; falha ao abrir não fica guardada (a
    /// próxima chamada tenta de novo). **Portão:** quem usa o hub ou **grava** a config toma
    /// `try_begin()` (connect, disconnect, `save_backup_folder`, os 4 comandos da chave remota e
    /// os 3 de dados remotos; a leitura de exibição, `get_backup_config`, não precisa): a config
    /// não muda no meio de um comando, e um `HubStore`/token em uso não sobrevive a um logout que
    /// só começa depois de o portão ser solto. O portão é convenção documentada, não tipo (`hub`
    /// não recebe o ticket; custo: um comando remoto segura o portão nos prazos de rede e no
    /// keyring sem prazo). Todo caminho novo que troque a credencial ou a config precisa chamar
    /// `forget_hub()` sob o mesmo portão.
    pub(crate) fn hub(&self, destination: &RemoteId) -> Result<SharedHub, BackupError> {
        let mut slot = self.hub.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((cached, hub)) = slot.as_ref() {
            if cached == destination {
                return Ok(hub.clone());
            }
        }
        let portal = self.portal()?;
        let credential = Arc::new(CredentialStore::for_destination(destination));
        let hub =
            SharedHub::new(Arc::new(open_hub(GATEWAY_URL, token_provider(portal, credential), PROVIDER_DEADLINE)?));
        *slot = Some((destination.clone(), hub.clone()));
        Ok(hub)
    }

    /// Esquece o `HubStore` em memória (o próximo comando abre outro e renova o token no portal).
    /// Chamado por `connect_backup_account`, `disconnect_backup_account` e `save_backup_folder`.
    pub(crate) fn forget_hub(&self) {
        *self.hub.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// Instala o canal de cancelamento do login que acabou de começar.
    pub(crate) fn attach_cancel(&self, sender: watch::Sender<bool>) {
        *self.cancel.lock().unwrap_or_else(PoisonError::into_inner) = Some(sender);
    }

    /// Esquece o canal de cancelamento (o login terminou).
    pub(crate) fn finish_cancel(&self) {
        *self.cancel.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// Pede para o login em voo parar; sem login em voo não faz nada. Devolve se havia um login
    /// para cancelar.
    pub(crate) fn cancel_login(&self) -> bool {
        if let Some(sender) = self.cancel.lock().unwrap_or_else(PoisonError::into_inner).as_ref() {
            sender.send_replace(true);
            true
        } else {
            false
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DisconnectOutcome {
    /// `true` se não havia credencial local ou se o portal aceitou a revogação.
    pub revoked: bool,
}

struct Prepared {
    device_id: DeviceId,
    connected_account: Option<String>,
}

/// Parte síncrona do login (roda em `spawn_blocking` na thread de quem chama): recusa com um
/// restore preparado ANTES de sondar o keyring, abrir o navegador ou gravar o `DeviceId`; depois
/// sonda o keyring, lê a config atual e persiste o `DeviceId` antes de qualquer contato com o
/// portal.
fn prepare(data_dir: &Path, stores: &dyn CredentialStores) -> Result<Prepared, BackupError> {
    if super::pending_swap(data_dir)? {
        return Err(BackupError::SwapPending);
    }
    stores.probe().map_err(|_| BackupError::AccountKeyringUnavailable)?;
    let connected_account = match config::load(data_dir)? {
        Some(BackupConfig::Remote { account_id }) => Some(account_id),
        _ => None,
    };
    let device_id = config::device_id_or_create(data_dir)?;
    Ok(Prepared { device_id, connected_account })
}

async fn wait_cancelled(cancel: &mut watch::Receiver<bool>) {
    loop {
        if *cancel.borrow_and_update() {
            return;
        }
        if cancel.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

fn map_portal_error(error: PortalError) -> BackupError {
    match error {
        PortalError::Refused(RefusalCode::DeviceLimit | RefusalCode::NoEntitlement) => BackupError::AccountDenied,
        PortalError::Refused(_) | PortalError::NoCredential => BackupError::AccountRejected,
        PortalError::Keyring => BackupError::AccountKeyringUnavailable,
        PortalError::Unavailable | PortalError::Connect => BackupError::AccountServiceUnavailable,
        PortalError::Timeout => BackupError::AccountTimedOut,
        PortalError::BadResponse => BackupError::AccountExchangeInvalid,
    }
}

fn map_login_error(error: LoginError) -> BackupError {
    match error {
        LoginError::Busy => BackupError::AccountBusy,
        LoginError::InvalidDeadline => BackupError::RemoteConfigInvalid,
        LoginError::Listener => BackupError::AccountListener,
        LoginError::Browser => BackupError::AccountBrowser,
        LoginError::TimedOut => BackupError::AccountTimedOut,
        LoginError::Denied => BackupError::AccountDenied,
        LoginError::Rejected => BackupError::AccountRejected,
        LoginError::Portal(error) => map_portal_error(error),
    }
}

/// Abre o login pelo navegador e grava a credencial e a config se a conta for aceita. `cancel` é
/// dado pelos comandos (`cancel_backup_login` marca `true`).
pub(crate) async fn connect<B>(
    portal: Arc<Portal>,
    data_dir: PathBuf,
    stores: Arc<dyn CredentialStores>,
    open_browser: B,
    deadline: Duration,
    mut cancel: watch::Receiver<bool>,
) -> Result<(), BackupError>
where
    B: FnOnce(&str) -> Result<(), ()> + Send + 'static,
{
    let for_prepare = data_dir.clone();
    let stores_for_prepare = Arc::clone(&stores);
    let prepared = tokio::task::spawn_blocking(move || prepare(&for_prepare, stores_for_prepare.as_ref()))
        .await
        .map_err(|_| BackupError::AccountKeyringUnavailable)??;
    if *cancel.borrow() {
        return Err(BackupError::AccountCancelled);
    }

    let login_future = login(&portal, &prepared.device_id, open_browser, deadline);
    tokio::pin!(login_future);
    let result = tokio::select! {
        biased;
        _ = wait_cancelled(&mut cancel) => return Err(BackupError::AccountCancelled),
        result = &mut login_future => result,
    };
    let grant = match result {
        Ok(grant) => grant,
        Err(error) => return Err(map_login_error(error)),
    };
    let cancelled = *cancel.borrow();
    store_grant(&portal, &data_dir, stores.as_ref(), prepared.connected_account.as_deref(), grant, cancelled).await
}

/// As regras depois do `Grant`: cancelamento, conta diferente, ordem `service_destination` →
/// credencial → config e a limpeza quando a config não é gravada. `cancelled` é lido pelo
/// chamador depois do `login`; separado de `connect` para os testes exercitarem o ramo sem corrida.
pub(super) async fn store_grant(
    portal: &Portal,
    data_dir: &Path,
    stores: &dyn CredentialStores,
    connected_account: Option<&str>,
    grant: Grant,
    cancelled: bool,
) -> Result<(), BackupError> {
    if cancelled {
        // Cancelou depois de o portal já ter emitido a credencial: larga e tenta revogar.
        let _ = grant.revoke(portal).await;
        return Err(BackupError::AccountCancelled);
    }
    if let Some(account) = connected_account {
        if grant.account_id() != account {
            // A credencial não usada não é gravada; revogá-la é melhor esforço.
            let _ = grant.revoke(portal).await;
            return Err(BackupError::AccountMismatch);
        }
    }
    let id = match service_destination(grant.account_id()) {
        Ok(id) => id,
        Err(_) => {
            let _ = grant.revoke(portal).await;
            return Err(BackupError::RemoteConfigInvalid);
        }
    };
    let store = stores.store(&id);
    if let Err(error) = save_credential(Arc::clone(&store), &grant).await {
        let _ = grant.revoke(portal).await;
        return Err(map_portal_error(error));
    }
    let next = match BackupConfig::remote(grant.account_id()) {
        Ok(next) => next,
        Err(error) => {
            cleanup_failed_save(portal, &grant, store, data_dir).await;
            return Err(error);
        }
    };
    let for_save = data_dir.to_path_buf();
    let saved = tokio::task::spawn_blocking(move || {
        let _guard = config::lock();
        // Um restore preparado durante o login vence a troca de destino: recusa antes de gravar a
        // config (a credencial e o `Grant` são limpos pelo chamador); a checagem em `prepare` já
        // recusou antes do navegador, esta cobre a corrida.
        if super::pending_swap(&for_save)? {
            return Err(BackupError::SwapPending);
        }
        config::save(&for_save, &next)
    })
    .await;
    match saved {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) => {
            cleanup_failed_save(portal, &grant, store, data_dir).await;
            Err(error)
        }
        Err(_) => {
            cleanup_failed_save(portal, &grant, store, data_dir).await;
            Err(BackupError::ConfigUnavailable)
        }
    }
}

/// A config não foi gravada: só mantém a credencial nova se a config que ficou no disco ainda
/// aponta para esta conta; senão apaga a credencial local e tenta revogá-la no portal.
async fn cleanup_failed_save(
    portal: &Portal,
    grant: &Grant,
    store: Arc<dyn SecretStore + Send + Sync>,
    data_dir: &Path,
) {
    if !still_connected_to(data_dir, grant.account_id()).await {
        discard_new_credential(portal, grant, store).await;
    }
}

async fn still_connected_to(data_dir: &Path, account_id: &str) -> bool {
    let data = data_dir.to_path_buf();
    let account = account_id.to_owned();
    tokio::task::spawn_blocking(move || {
        let _guard = config::lock();
        matches!(config::load(&data), Ok(Some(BackupConfig::Remote { account_id })) if account_id == account)
    })
    .await
    .unwrap_or(false)
}

/// Tira do keyring a credencial recém-gravada e tenta revogá-la no portal. A ordem importa: o
/// revoke é tentado mesmo se a remoção local falhar.
async fn discard_new_credential(portal: &Portal, grant: &Grant, store: Arc<dyn SecretStore + Send + Sync>) {
    let _ = tokio::task::spawn_blocking(move || {
        let _ = portal::delete_credential(store.as_ref());
    })
    .await;
    let _ = grant.revoke(portal).await;
}

enum StoredCredential {
    Absent,
    Invalid,
    Valid(Zeroizing<String>),
}

fn read_remote_config(
    data_dir: &Path,
    stores: &dyn CredentialStores,
) -> Result<Option<(RemoteId, StoredCredential)>, BackupError> {
    let Some(BackupConfig::Remote { account_id }) = config::load(data_dir)? else {
        return Ok(None);
    };
    let id = service_destination(&account_id).map_err(|_| BackupError::RemoteConfigInvalid)?;
    let store = stores.store(&id);
    let bytes = map_get(store.get_secret()).map_err(|_| BackupError::AccountKeyringUnavailable)?;
    let credential = match bytes {
        None => StoredCredential::Absent,
        Some(bytes) if is_credential(bytes.as_slice()) => match std::str::from_utf8(bytes.as_slice()) {
            Ok(text) => StoredCredential::Valid(Zeroizing::new(text.to_owned())),
            Err(_) => StoredCredential::Invalid,
        },
        Some(_) => StoredCredential::Invalid,
    };
    Ok(Some((id, credential)))
}

/// Desliga a conta remota: tenta revogar a credencial no portal (melhor esforço), apaga a
/// credencial local, esquece o `DeviceId` e limpa a config. Sem conta remota configurada é um
/// no-op. `open_portal` só é chamado quando há credencial válida para revogar; se o `Portal` não
/// puder ser criado ou a revogação falhar, a limpeza local segue e `revoked` volta `false`. Erro de
/// gravação/apagamento local interrompe a sequência e é devolvido; a falha de `forget_device_id`
/// vem depois de a credencial ter sido apagada e antes de a config sair.
pub(crate) async fn disconnect<F>(
    open_portal: F,
    data_dir: PathBuf,
    stores: Arc<dyn CredentialStores>,
) -> Result<DisconnectOutcome, BackupError>
where
    F: FnOnce() -> Result<Arc<Portal>, BackupError>,
{
    let for_read = data_dir.clone();
    let stores_for_read = Arc::clone(&stores);
    let found = tokio::task::spawn_blocking(move || read_remote_config(&for_read, stores_for_read.as_ref()))
        .await
        .map_err(|_| BackupError::AccountKeyringUnavailable)??;
    let Some((id, credential)) = found else {
        return Ok(DisconnectOutcome { revoked: true });
    };
    let revoked = match credential {
        StoredCredential::Absent => true,
        StoredCredential::Invalid => false,
        StoredCredential::Valid(credential) => match open_portal() {
            Ok(portal) => portal.revoke_credential(&credential).await.is_ok(),
            Err(_) => false,
        },
    };
    let stores_for_delete = Arc::clone(&stores);
    tokio::task::spawn_blocking(move || {
        let store = stores_for_delete.store(&id);
        portal::delete_credential(store.as_ref()).map_err(|_| BackupError::AccountKeyringUnavailable)
    })
    .await
    .map_err(|_| BackupError::AccountKeyringUnavailable)??;
    let for_forget = data_dir.clone();
    tokio::task::spawn_blocking(move || config::forget_device_id(&for_forget))
        .await
        .map_err(|_| BackupError::DeviceIdUnavailable)??;
    tokio::task::spawn_blocking(move || {
        let _guard = config::lock();
        config::clear(&data_dir)
    })
    .await
    .map_err(|_| BackupError::ConfigUnavailable)??;
    Ok(DisconnectOutcome { revoked })
}
