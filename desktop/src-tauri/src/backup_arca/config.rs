//! Configuração local do destino do backup (ADR 0013 §4; fecha o limite (f) do ADR 0012 para a
//! pasta local) e o `DeviceId` desta instalação. Nada de segredo aqui: o destino guarda o tipo e a
//! pasta local, ou a conta do serviço (nunca uma URL: ela é fixa no código, `GATEWAY_URL`). Não
//! mora no SQLite (o banco vai no backup e seria restaurado noutro PC, trazendo a pasta, a conta e
//! o dispositivo da máquina antiga) e fica fora do backup pelo filtro de `accept_in_backup` (só a
//! cópia do banco e anexos entram).
//!
//! A ausência do arquivo é `Ok(None)` (config) ou leva a criar o id; qualquer outro estado
//! (symlink, não arquivo, grande, JSON/versão/tipo/campo desconhecido, pasta vazia/relativa/com
//! `..`/com NUL, conta ou id fora da forma) é erro fechado, nunca "ausente". A sobreposição com
//! `data_dir`/banco é conferida pelo comando (`check_store_location`).

use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Component, Path};
use std::sync::{Mutex, MutexGuard, PoisonError};

use rand::{rngs::OsRng, RngCore};
use serde::{Deserialize, Serialize};

use super::destination::{is_account_id, service_destination, RemoteId};
use super::portal_login::DeviceId;
use super::BackupError;

/// Nome do arquivo em `data_dir` (fora do filtro do backup). O tmp de gravação tem nome único
/// (`<CONFIG_FILE>.<pid>.<aleatorio>.tmp`) e é ignorado pelo leitor.
pub(crate) const CONFIG_FILE: &str = "anchor-backup-config.json";
/// Arquivo do `DeviceId` desta instalação em `data_dir` (fora do filtro do backup).
pub(crate) const DEVICE_FILE: &str = "anchor-backup-device.json";
const CONFIG_VERSION: u8 = 1;
const DEVICE_VERSION: u8 = 1;
/// Teto de leitura e gravação dos dois arquivos.
const MAX_CONFIG_BYTES: u64 = 4096;

/// Dentro do processo, um só chamador por vez lê ou cria o `DeviceId`. Duas instâncias do app não
/// são cobertas.
static DEVICE_LOCK: Mutex<()> = Mutex::new(());

/// Trava de quem lê e grava a config local (login e troca de pasta): `load`/`save`/`clear` não a
/// tomam sozinhos, então a seção crítica de quem cobre "checar e gravar" chama `lock()` primeiro.
static CONFIG_LOCK: Mutex<()> = Mutex::new(());

pub(crate) fn lock() -> MutexGuard<'static, ()> {
    CONFIG_LOCK.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Configuração local do destino do backup: uma pasta local ou uma conta do serviço Anchor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum BackupConfig {
    Local { store_dir: String },
    Remote { account_id: String },
}

impl BackupConfig {
    /// Cria a config validando a forma mínima (vazia/NUL/relativa/`..` são recusadas); a
    /// sobreposição com `data_dir`/banco fica para `check_store_location` no comando.
    pub(crate) fn local(store_dir: &str) -> Result<Self, BackupError> {
        validate_store_dir(store_dir)?;
        Ok(BackupConfig::Local { store_dir: store_dir.to_owned() })
    }

    /// Cria a config do serviço Anchor. A conta tem de ter a forma do ADR 0011 do arven.
    pub(crate) fn remote(account_id: &str) -> Result<Self, BackupError> {
        validate_account_id(account_id)?;
        Ok(BackupConfig::Remote { account_id: account_id.to_owned() })
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfigFile {
    version: u8,
    destination: DestinationFile,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum DestinationFile {
    Local(LocalDestination),
    Remote(RemoteDestination),
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LocalDestination {
    store_dir: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RemoteDestination {
    account_id: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DeviceFile {
    version: u8,
    device_id: String,
}

impl From<&BackupConfig> for DestinationFile {
    fn from(config: &BackupConfig) -> Self {
        match config {
            BackupConfig::Local { store_dir } => {
                DestinationFile::Local(LocalDestination { store_dir: store_dir.clone() })
            }
            BackupConfig::Remote { account_id } => {
                DestinationFile::Remote(RemoteDestination { account_id: account_id.clone() })
            }
        }
    }
}

fn validate_store_dir(store_dir: &str) -> Result<(), BackupError> {
    let path = Path::new(store_dir);
    if store_dir.is_empty()
        || store_dir.contains('\0')
        || !path.is_absolute()
        || path.components().any(|part| matches!(part, Component::ParentDir))
    {
        return Err(BackupError::ConfigUnavailable);
    }
    Ok(())
}

fn validate_account_id(account_id: &str) -> Result<(), BackupError> {
    if !is_account_id(account_id) {
        return Err(BackupError::ConfigUnavailable);
    }
    Ok(())
}

/// Lê um arquivo pequeno de `data_dir`. Ausente é `Ok(None)`; o resto é erro fechado. Abre uma vez
/// e confere no próprio fd (regular, teto e, no Unix, mesmo dev/ino do `lstat`), lendo no máximo
/// `MAX_CONFIG_BYTES + 1`: um symlink trocado depois do `lstat` ou um arquivo que cresça não passam.
fn read_bounded(path: &Path) -> Result<Option<Vec<u8>>, BackupError> {
    let before = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(BackupError::ConfigUnavailable),
    };
    if !before.is_file() || before.len() > MAX_CONFIG_BYTES {
        return Err(BackupError::ConfigUnavailable);
    }
    let mut file = OpenOptions::new().read(true).open(path).map_err(|_| BackupError::ConfigUnavailable)?;
    let opened = file.metadata().map_err(|_| BackupError::ConfigUnavailable)?;
    if !opened.is_file() || opened.len() > MAX_CONFIG_BYTES {
        return Err(BackupError::ConfigUnavailable);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if opened.dev() != before.dev() || opened.ino() != before.ino() {
            return Err(BackupError::ConfigUnavailable);
        }
    }
    let mut bytes = Vec::with_capacity(MAX_CONFIG_BYTES as usize + 1);
    (&mut file)
        .take(MAX_CONFIG_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| BackupError::ConfigUnavailable)?;
    if bytes.len() as u64 > MAX_CONFIG_BYTES {
        return Err(BackupError::ConfigUnavailable);
    }
    Ok(Some(bytes))
}

/// Grava um arquivo pequeno de `data_dir` de forma atômica (tmp de nome único `create_new` 0600 +
/// rename), sem seguir symlink no alvo final. Recusa um conteúdo acima do teto que o próprio
/// `read_bounded` leria. Limite: a pasta não recebe `fsync` depois do `rename`, então uma queda de
/// energia pode perder a última gravação.
fn write_private(data_dir: &Path, file_name: &str, bytes: &[u8]) -> Result<(), BackupError> {
    let path = data_dir.join(file_name);
    match fs::symlink_metadata(&path) {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => return Err(BackupError::ConfigUnavailable),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(_) => return Err(BackupError::ConfigUnavailable),
    }
    if bytes.len() as u64 > MAX_CONFIG_BYTES {
        return Err(BackupError::ConfigUnavailable);
    }
    let mut opened = None;
    for _ in 0..4 {
        let name = format!("{file_name}.{}.{}.tmp", std::process::id(), OsRng.next_u32());
        let candidate = data_dir.join(name);
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&candidate) {
            Ok(file) => {
                opened = Some((candidate, file));
                break;
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(_) => return Err(BackupError::ConfigUnavailable),
        }
    }
    let Some((tmp, mut file)) = opened else {
        return Err(BackupError::ConfigUnavailable);
    };
    let mut failed = file.write_all(bytes).is_err() || file.sync_all().is_err();
    drop(file);
    if !failed && fs::rename(&tmp, &path).is_err() {
        failed = true;
    }
    if failed {
        let _ = fs::remove_file(&tmp);
        return Err(BackupError::ConfigUnavailable);
    }
    Ok(())
}

/// Lê a config local. Arquivo ausente é `Ok(None)`; o resto é erro fechado.
pub(crate) fn load(data_dir: &Path) -> Result<Option<BackupConfig>, BackupError> {
    let Some(bytes) = read_bounded(&data_dir.join(CONFIG_FILE))? else {
        return Ok(None);
    };
    let file: ConfigFile = serde_json::from_slice(&bytes).map_err(|_| BackupError::ConfigUnavailable)?;
    if file.version != CONFIG_VERSION {
        return Err(BackupError::ConfigUnavailable);
    }
    match file.destination {
        DestinationFile::Local(local) => BackupConfig::local(&local.store_dir),
        DestinationFile::Remote(remote) => BackupConfig::remote(&remote.account_id),
    }
    .map(Some)
}

/// Grava a config local, revalidando o destino (a variante pode ter sido montada à mão).
pub(crate) fn save(data_dir: &Path, config: &BackupConfig) -> Result<(), BackupError> {
    match config {
        BackupConfig::Local { store_dir } => validate_store_dir(store_dir)?,
        BackupConfig::Remote { account_id } => validate_account_id(account_id)?,
    }
    let bytes = serde_json::to_vec(&ConfigFile {
        version: CONFIG_VERSION,
        destination: DestinationFile::from(config),
    })
    .map_err(|_| BackupError::ConfigUnavailable)?;
    write_private(data_dir, CONFIG_FILE, &bytes)
}

/// Apaga a config local (fim da conta remota ou troca de destino). Sem arquivo é `Ok`.
pub(crate) fn clear(data_dir: &Path) -> Result<(), BackupError> {
    match fs::remove_file(data_dir.join(CONFIG_FILE)) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(BackupError::ConfigUnavailable),
    }
}

/// O `RemoteId` do destino remoto salvo na config. Sem conta remota (arquivo ausente ou config
/// local) é `RemoteConfigInvalid`; arquivo ilegível é `ConfigUnavailable`. A URL base é fixa no
/// código (`destination::GATEWAY_URL`), então a conta basta para o id.
pub(crate) fn remote_destination(data_dir: &Path) -> Result<RemoteId, BackupError> {
    match load(data_dir)? {
        Some(BackupConfig::Remote { account_id }) => {
            service_destination(&account_id).map_err(|_| BackupError::RemoteConfigInvalid)
        }
        _ => Err(BackupError::RemoteConfigInvalid),
    }
}

/// Leitura do arquivo do `DeviceId` sem tocar nele: válido devolve o id, ausente pede criar,
/// inválido (JSON/versão/id, link ou acima do teto) é `Invalid` (o chamador decide se o substitui),
/// diretório/arquivo especial ou erro de leitura é erro permanente. O link nunca é seguido.
enum DeviceFileState {
    Missing,
    Invalid,
    Valid(DeviceId),
}

fn read_device_file(path: &Path) -> Result<DeviceFileState, BackupError> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(DeviceFileState::Missing),
        Err(_) => return Err(BackupError::DeviceIdUnavailable),
    };
    let file_type = meta.file_type();
    if file_type.is_symlink() {
        return Err(BackupError::DeviceIdUnavailable);
    }
    if !file_type.is_file() {
        return Err(BackupError::DeviceIdUnavailable);
    }
    if meta.len() > MAX_CONFIG_BYTES {
        return Ok(DeviceFileState::Invalid);
    }
    // Mesmo leitor limitado da config: abre uma vez, confere o `dev`/`ino` do fd contra o `lstat`
    // e lê no máximo `MAX_CONFIG_BYTES + 1`. Um alvo trocado por link/arquivo grande no meio da
    // leitura vira erro fechado (não segue o link, não lê sem teto, não é removido).
    let bytes = match read_bounded(path) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return Ok(DeviceFileState::Missing),
        Err(_) => return Err(BackupError::DeviceIdUnavailable),
    };
    if bytes.len() as u64 > MAX_CONFIG_BYTES {
        return Ok(DeviceFileState::Invalid);
    }
    let Ok(file) = serde_json::from_slice::<DeviceFile>(&bytes) else {
        return Ok(DeviceFileState::Invalid);
    };
    if file.version != DEVICE_VERSION {
        return Ok(DeviceFileState::Invalid);
    }
    Ok(match DeviceId::parse(&file.device_id) {
        Some(id) => DeviceFileState::Valid(id),
        None => DeviceFileState::Invalid,
    })
}

/// O `DeviceId` desta instalação: lê o gravado ou, sem arquivo, gera e grava um. Um arquivo
/// inválido (JSON/versão/id, link ou acima do teto) é substituído por um id novo **quando não há
/// conta remota configurada** (P44 (ix), decisão do dono em 2026-12-24: sem terminal e sem comando
/// novo; o id novo pode gastar uma vaga na próxima vez que a pessoa conectar). Com a config
/// apontando para uma conta remota, o inválido continua erro e é deixado como está: a saída é
/// `forget_device_id` (chamado por `disconnect_backup_account`). Pasta/arquivo especial ou erro de
/// leitura/gravação também são erro e ficam. O link é removido sem tocar no alvo.
///
/// Limites: **não** percebe sozinho uma troca de conta (o id vai no `authorize` antes de se saber a
/// conta; ver `forget_device_id`). Faz I/O sob um `Mutex` de processo (chamar em `spawn_blocking`).
/// Com duas instâncias, vale o último `rename`, e copiar o `data_dir` para outro PC copia o id.
pub(crate) fn device_id_or_create(data_dir: &Path) -> Result<DeviceId, BackupError> {
    let _guard = DEVICE_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let path = data_dir.join(DEVICE_FILE);
    match read_device_file(&path)? {
        DeviceFileState::Valid(id) => return Ok(id),
        DeviceFileState::Invalid => {
            let connected = matches!(
                load(data_dir).map_err(|_| BackupError::DeviceIdUnavailable)?,
                Some(BackupConfig::Remote { .. })
            );
            if connected {
                return Err(BackupError::DeviceIdUnavailable);
            }
            // remove o arquivo regular inválido ou o link em si (remove_file não segue o link)
            match fs::remove_file(&path) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(_) => return Err(BackupError::DeviceIdUnavailable),
            }
        }
        DeviceFileState::Missing => {}
    }
    let id = DeviceId::generate();
    let bytes = serde_json::to_vec(&DeviceFile { version: DEVICE_VERSION, device_id: id.as_str().to_owned() })
        .map_err(|_| BackupError::DeviceIdUnavailable)?;
    write_private(data_dir, DEVICE_FILE, &bytes).map_err(|_| BackupError::DeviceIdUnavailable)?;
    Ok(id)
}

/// Esquece o `DeviceId` desta instalação: o próximo `device_id_or_create` gera outro. É a saída da
/// troca de conta (ADR 0011 do arven). Chamar **só** na desconexão pedida pela pessoa, depois de
/// tentar o `revoke`; nunca em `invalid_grant`, onde reusar o id substitui a credencial velha.
/// Sem arquivo, não faz nada. No Unix, um link no lugar do arquivo é removido sem tocar no alvo;
/// uma pasta é erro e fica.
///
/// Limites: reconectar na **mesma** conta também passa a usar um id novo, então, se o `revoke`
/// falhou, a credencial antiga ocupa uma das vagas da conta até ser revogada no portal ou vencer.
/// A troca de conta feita no navegador, sem desconectar, reusa o id. Um `login` em voo ainda usa o
/// id antigo, então o chamador tem de serializar os dois. Sem `fsync` da pasta. Faz I/O sob o
/// mesmo `Mutex` da criação (chamar em `spawn_blocking`); a trava não tem teste.
pub(crate) fn forget_device_id(data_dir: &Path) -> Result<(), BackupError> {
    let _guard = DEVICE_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    match fs::remove_file(data_dir.join(DEVICE_FILE)) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(BackupError::DeviceIdUnavailable),
    }
}
