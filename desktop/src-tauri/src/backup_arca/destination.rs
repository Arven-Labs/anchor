//! Destino do backup (ADR 0013): a pasta local ou o serviço Anchor. Nesta fatia (i) só a
//! identidade do destino e o caminho do estado por destino existem; o provedor de token e a
//! configuração persistida ficam para a fatia (ii). O `SwapMarker` grava esta identidade (nunca
//! um caminho de pasta) para o `apply_pending_swap` resolver o estado sem depender da config.
#![allow(dead_code)]

use std::path::{Path, PathBuf};

use serde::{Deserialize, Deserializer, Serialize};
use sha2::{Digest, Sha256};

use super::STATE_DIR;

/// Identificador do destino remoto: 64 hex minúsculos (SHA-256). A validação no `Deserialize`
/// impede que um marcador adulterado traga `..` ou barra e escape da pasta de estado.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub(crate) struct RemoteId(String);

impl RemoteId {
    /// Aceita só 64 hex minúsculos. Qualquer outra forma é recursada.
    pub(crate) fn parse(raw: &str) -> Result<RemoteId, &'static str> {
        if raw.len() != 64 || !raw.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')) {
            return Err("the remote destination id must be 64 lowercase hex digits");
        }
        Ok(RemoteId(raw.to_owned()))
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

impl<'de> Deserialize<'de> for RemoteId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        RemoteId::parse(&raw).map_err(serde::de::Error::custom)
    }
}

/// Identidade do destino gravada no `SwapMarker` (v2). Local não leva caminho de pasta: o estado
/// local mora sempre em `anchor-backup-state/state.json` (compatibilidade com quem já usa).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DestinationId {
    Local,
    Remote(RemoteId),
}

/// Destino escolhido para a operação: a pasta local (com o caminho para as checagens de
/// sobreposição e a sonda de `manifest/`) ou o serviço Anchor identificado por `RemoteId`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Destination {
    Local { store_dir: PathBuf },
    Remote { id: RemoteId },
}

impl Destination {
    pub(crate) fn id(&self) -> DestinationId {
        match self {
            Destination::Local { .. } => DestinationId::Local,
            Destination::Remote { id } => DestinationId::Remote(id.clone()),
        }
    }

    pub(crate) fn local_store_dir(&self) -> Option<&Path> {
        match self {
            Destination::Local { store_dir } => Some(store_dir),
            Destination::Remote { .. } => None,
        }
    }
}

/// Identidade do destino remoto: `sha256(url_canonica_sem_barra_final + "\0" + account_id)` em hex
/// minúsculo. A `url_canonica` é a base do gateway na forma que o `HubStore` guarda (sem
/// credenciais, caminho, consulta, fragmento ou barra final; host minúsculo; porta padrão
/// omitida). A conta vem do canal de login do arven, nunca do `sub` de um token lido pelo app.
pub(crate) fn remote_destination_id(canonical_base_url: &str, account_id: &str) -> RemoteId {
    let mut hasher = Sha256::new();
    hasher.update(canonical_base_url.as_bytes());
    hasher.update([0u8]);
    hasher.update(account_id.as_bytes());
    let raw = hex::encode(hasher.finalize());
    RemoteId::parse(&raw).expect("sha256 hex is 64 lowercase hex digits")
}

/// O arquivo de estado do arca deste destino dentro de `data_dir`.
pub(crate) fn state_path_for(data_dir: &Path, destination: &DestinationId) -> PathBuf {
    match destination {
        DestinationId::Local => super::state_path_in(data_dir),
        DestinationId::Remote(id) => data_dir.join(STATE_DIR).join(format!("remote-{}.json", id.as_str())),
    }
}
