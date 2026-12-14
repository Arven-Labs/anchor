//! Backup cifrado do banco e dos anexos sobre o `arca-core` (Fase 5, ADR 0011, opção A).
//!
//! Núcleo sem rede e sem tela: `backup` fotografa `data_dir` (a cópia consistente do banco mais
//! as pastas de anexo) numa loja em pasta (`DiskStore`), cifrada pelo arca. Nada chama este módulo
//! ainda (sem comando Tauri), por isso o `allow(dead_code)`.
//!
//! ESQUELETO (PR 3a, rodada vermelha): as funções devolvem `NotImplemented` ou um valor neutro.
#![allow(dead_code, unused_variables, unused_imports)]

use std::path::{Path, PathBuf};

use arca_core::scan::Skipped;
use arca_core::VaultKey;
use sea_orm::DatabaseConnection;

/// Nome do dispositivo gravado no manifest (cifrado). Fixo desde o 1º backup (formato).
pub(crate) const DEVICE: &str = "anchor-desktop";
/// Pasta de preparo dentro de `data_dir`; a versão do layout está no nome (ADR 0011, item 3).
pub(crate) const COPY_DIR: &str = "anchor-backup-v1";
/// Caminho (relativo a `data_dir`) da cópia do banco dentro do backup.
pub(crate) const COPY_FILE: &str = "anchor-backup-v1/anchor.db";
/// Subpasta de `data_dir` onde mora o arquivo de estado do arca (o filtro a recusa antes de ler).
pub(crate) const STATE_DIR: &str = "anchor-backup-state";

/// Erros do backup. Texto fixo: nunca carrega caminho, nome de documento nem o texto de `DbErr`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BackupError {
    #[error("backup is not implemented yet")]
    NotImplemented,
    #[error("another backup is already running on this data folder")]
    Busy,
    #[error("the database copy is larger than one backup file can hold")]
    DatabaseTooLarge,
    #[error("could not make a copy of the database")]
    DatabaseCopy,
    #[error("the backup store already has backups that this installation has not accepted")]
    StoreHasOtherBackups,
    #[error("a folder in the data folder could not be read")]
    DataFolderUnreadable,
    #[error("the backup did not include the database copy")]
    DatabaseMissingFromBackup,
    #[error("the backup store could not be used")]
    Store,
}

/// O que um backup que deu certo diz. Sem nome de arquivo: o nome original de um anexo antigo
/// pode estar no caminho (ADR 0011, item 5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupReport {
    /// Blobs novos enviados (os inalterados são reaproveitados).
    pub new_blobs: usize,
    /// `true` se nada mudou desde a ponta e nenhum manifest novo foi gravado.
    pub unchanged: bool,
    /// Quantos itens das pastas de anexo ficaram fora do backup.
    pub skipped_attachments: usize,
    /// Os motivos distintos (do arca), ordenados.
    pub skipped_reasons: Vec<&'static str>,
}

/// Onde mora o arquivo de estado do arca para este `data_dir`.
pub(crate) fn state_path_in(data_dir: &Path) -> PathBuf {
    data_dir.join(STATE_DIR).join("state.json")
}

/// A cópia do banco cabe num arquivo do arca? (`<= MAX_FILE_BYTES`). Pura.
pub(crate) fn check_db_copy_len(len: u64) -> Result<(), BackupError> {
    Ok(())
}

/// Dos itens que o scan deixou de fora, os que estão nas pastas de anexo (a pasta exata ou
/// qualquer coisa dentro dela). O banco vivo e o resto de `data_dir` são ignorados. Pura.
pub(crate) fn attachment_warnings(skipped: &[Skipped]) -> Vec<&Skipped> {
    Vec::new()
}

/// Fotografa `data_dir` na loja em `store_dir`. `state_path` é o estado do arca (use
/// `state_path_in`); `adopt` libera gravar sobre backups que esta instalação não aceitou.
pub(crate) async fn backup(
    db: &DatabaseConnection,
    data_dir: &Path,
    store_dir: &Path,
    state_path: &Path,
    key: &VaultKey,
    now_ms: u64,
    adopt: bool,
) -> Result<BackupReport, BackupError> {
    Err(BackupError::NotImplemented)
}

#[cfg(test)]
mod tests;
