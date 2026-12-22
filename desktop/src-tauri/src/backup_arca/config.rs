//! Configuração local do destino do backup (ADR 0013 §4; fecha o limite (f) do ADR 0012 para a
//! pasta local). Nada de segredo aqui: guarda só o tipo do destino e a pasta local. Não mora no
//! SQLite (o banco vai no backup e seria restaurado noutro PC, trazendo a pasta da máquina antiga)
//! e fica fora do backup pelo filtro de `accept_in_backup` (só a cópia do banco e anexos entram).
//!
//! A ausência do arquivo é `Ok(None)`; qualquer outro estado (symlink, não arquivo, grande, JSON/
//! versão/tipo/campo desconhecido, pasta vazia/relativa/com `..`/com NUL) é erro fechado, nunca
//! "sem pasta". A sobreposição com `data_dir`/banco é conferida pelo comando (`check_store_location`).

use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Component, Path};
use rand::{rngs::OsRng, RngCore};
use serde::{Deserialize, Serialize};

use super::portal_login::DeviceId;
use super::BackupError;

/// Nome do arquivo em `data_dir` (fora do filtro do backup). O tmp de gravação tem nome único
/// (`<CONFIG_FILE>.<pid>.<aleatorio>.tmp`) e é ignorado pelo leitor.
pub(crate) const CONFIG_FILE: &str = "anchor-backup-config.json";
const CONFIG_VERSION: u8 = 1;
const MAX_CONFIG_BYTES: u64 = 4096;

/// Configuração local do destino do backup. Hoje só existe a pasta local; o destino remoto entra
/// na fatia (ii) do ADR 0013.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum BackupConfig {
    Local { store_dir: String },
    Remote { account_id: String },
}

/// Arquivo do `DeviceId` desta instalação em `data_dir` (fora do filtro do backup).
pub(crate) const DEVICE_FILE: &str = "anchor-backup-device.json";

pub(crate) fn device_id_or_create(_data_dir: &Path) -> Result<DeviceId, BackupError> {
    Err(BackupError::ConfigUnavailable)
}

impl BackupConfig {
    /// Cria a config validando a forma mínima (vazia/NUL/relativa/`..` são recusadas); a
    /// sobreposição com `data_dir`/banco fica para `check_store_location` no comando.
    pub(crate) fn local(store_dir: &str) -> Result<Self, BackupError> {
        validate_store_dir(store_dir)?;
        Ok(BackupConfig::Local { store_dir: store_dir.to_owned() })
    }

    pub(crate) fn remote(_account_id: &str) -> Result<Self, BackupError> {
        Err(BackupError::ConfigUnavailable)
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
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LocalDestination {
    store_dir: String,
}

impl From<&BackupConfig> for DestinationFile {
    fn from(config: &BackupConfig) -> Self {
        match config {
            BackupConfig::Local { store_dir } => {
                DestinationFile::Local(LocalDestination { store_dir: store_dir.clone() })
            }
            BackupConfig::Remote { .. } => unreachable!("save refuses it first"),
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

/// Lê a config local. Arquivo ausente é `Ok(None)`; o resto é erro fechado. Abre uma vez e confere
/// no próprio fd (regular, teto e, no Unix, mesmo dev/ino do `lstat`), lendo no máximo
/// `MAX_CONFIG_BYTES + 1`: um symlink trocado depois do `lstat` ou um arquivo que cresça não passam.
pub(crate) fn load(data_dir: &Path) -> Result<Option<BackupConfig>, BackupError> {
    let path = data_dir.join(CONFIG_FILE);
    let before = match fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(BackupError::ConfigUnavailable),
    };
    if !before.is_file() || before.len() > MAX_CONFIG_BYTES {
        return Err(BackupError::ConfigUnavailable);
    }
    let mut file = OpenOptions::new().read(true).open(&path).map_err(|_| BackupError::ConfigUnavailable)?;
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
    let file: ConfigFile = serde_json::from_slice(&bytes).map_err(|_| BackupError::ConfigUnavailable)?;
    if file.version != CONFIG_VERSION {
        return Err(BackupError::ConfigUnavailable);
    }
    let store_dir = match file.destination {
        DestinationFile::Local(local) => local.store_dir,
    };
    BackupConfig::local(&store_dir).map(Some)
}

/// Grava a config local de forma atômica (tmp de nome único `create_new` 0600 + rename), sem
/// seguir symlink no alvo final. Recusa um conteúdo acima do teto que o próprio `load` leria.
pub(crate) fn save(data_dir: &Path, config: &BackupConfig) -> Result<(), BackupError> {
    match config {
        BackupConfig::Local { store_dir } => validate_store_dir(store_dir)?,
        BackupConfig::Remote { .. } => return Err(BackupError::ConfigUnavailable),
    }
    let path = data_dir.join(CONFIG_FILE);
    match fs::symlink_metadata(&path) {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => return Err(BackupError::ConfigUnavailable),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(_) => return Err(BackupError::ConfigUnavailable),
    }
    let bytes = serde_json::to_vec(&ConfigFile {
        version: CONFIG_VERSION,
        destination: DestinationFile::from(config),
    })
    .map_err(|_| BackupError::ConfigUnavailable)?;
    if bytes.len() as u64 > MAX_CONFIG_BYTES {
        return Err(BackupError::ConfigUnavailable);
    }
    let mut opened = None;
    for _ in 0..4 {
        let name = format!("{CONFIG_FILE}.{}.{}.tmp", std::process::id(), OsRng.next_u32());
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
    let mut failed = file.write_all(&bytes).is_err() || file.sync_all().is_err();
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
