//! Destino do backup (ADR 0013): a pasta local ou o serviço Anchor. Nesta fatia (i) só a
//! identidade do destino e o caminho do estado por destino existem; o provedor de token e a
//! configuração persistida ficam para a fatia (ii). O `SwapMarker` grava esta identidade (nunca
//! um caminho de pasta) para o `apply_pending_swap` resolver o estado sem depender da config.
#![allow(dead_code)]

use std::path::{Path, PathBuf};

use serde::{Deserialize, Deserializer, Serialize};
use sha2::{Digest, Sha256};

use super::STATE_DIR;

/// Endereço do serviço de backup, fixo no código. Ele entra no `RemoteId`: mudá-lo muda a entrada
/// da credencial no keyring e o arquivo de estado do destino.
pub(crate) const GATEWAY_URL: &str = "https://backup.arvenhub.com";

/// O `account_id` que o portal manda: UUID v7 minúsculo com hífens (ADR 0011 do arven, item 5).
pub(crate) fn is_account_id(raw: &str) -> bool {
    raw.len() == 36
        && raw.bytes().enumerate().all(|(at, byte)| match at {
            8 | 13 | 18 | 23 => byte == b'-',
            14 => byte.is_ascii_hexdigit(),
            19 => matches!(byte, b'8' | b'9' | b'a' | b'b'),
            _ => matches!(byte, b'0'..=b'9' | b'a'..=b'f'),
        })
}

/// O destino de uma conta no serviço Anchor.
pub(crate) fn service_destination(account_id: &str) -> Result<RemoteId, DestinationError> {
    if !is_account_id(account_id) {
        return Err(DestinationError::InvalidAccountId);
    }
    remote_destination_id(GATEWAY_URL, account_id)
}

/// Por que um destino remoto não pôde ser identificado. Nunca carrega URL nem conta.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(crate) enum DestinationError {
    #[error("invalid hub url")]
    InvalidUrl,
    #[error("plain http is only allowed for loopback hubs")]
    InsecureUrl,
    #[error("invalid account id")]
    InvalidAccountId,
}

/// Identificador do destino remoto: 64 hex minúsculos (SHA-256). A validação no `Deserialize`
/// impede que um marcador adulterado traga `..` ou barra e escape da pasta de estado.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub(crate) struct RemoteId(String);

impl RemoteId {
    /// Aceita só 64 hex minúsculos. Qualquer outra forma é recusada.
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

fn is_loopback_url(url: &reqwest::Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    // IPv6 vem entre colchetes (`[::1]`); `127.0.0.1.evil.com` não é IP, é nome.
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    match bare.parse::<std::net::IpAddr>() {
        Ok(ip) => ip.is_loopback(),
        Err(_) => host == "localhost",
    }
}

/// Identidade do destino remoto: `sha256(base_canonica + "\0" + account_id)` em hex minúsculo.
/// A base é canonicalizada igual ao `HubStore` (rev `ff7cdf0`, `hub.rs`): só `https`, ou `http` em
/// loopback; sem credenciais, caminho, consulta nem fragmento; host minúsculo, porta padrão
/// omitida, sem barra final. Entrada fora disso é recusada (nunca gera outro id para a mesma
/// loja). A conta vem do canal de login do arven, nunca do `sub` de um token lido pelo app; ela é
/// ASCII visível e não vazia (sem normalização silenciosa: a mesma conta precisa produzir o mesmo
/// id em todos os comandos).
pub(crate) fn remote_destination_id(base_url: &str, account_id: &str) -> Result<RemoteId, DestinationError> {
    let url = reqwest::Url::parse(base_url).map_err(|_| DestinationError::InvalidUrl)?;
    let plain = match url.scheme() {
        "https" => false,
        "http" => true,
        _ => return Err(DestinationError::InvalidUrl),
    };
    if url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(DestinationError::InvalidUrl);
    }
    if plain && !is_loopback_url(&url) {
        return Err(DestinationError::InsecureUrl);
    }
    if account_id.is_empty() || !account_id.bytes().all(|byte| byte.is_ascii_graphic()) {
        return Err(DestinationError::InvalidAccountId);
    }
    let canonical = url.as_str().trim_end_matches('/');
    let mut hasher = Sha256::new();
    hasher.update(canonical.as_bytes());
    hasher.update([0u8]);
    hasher.update(account_id.as_bytes());
    let raw = hex::encode(hasher.finalize());
    Ok(RemoteId::parse(&raw).expect("sha256 hex is 64 lowercase hex digits"))
}

/// O arquivo de estado do arca deste destino dentro de `data_dir`.
pub(crate) fn state_path_for(data_dir: &Path, destination: &DestinationId) -> PathBuf {
    match destination {
        DestinationId::Local => super::state_path_in(data_dir),
        DestinationId::Remote(id) => data_dir.join(STATE_DIR).join(format!("remote-{}.json", id.as_str())),
    }
}
