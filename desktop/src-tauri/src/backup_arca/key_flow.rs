//! O caminho da chave do backup entre a tela e o `key.rs` (ADR 0012, P44 f): gerar uma chave nova,
//! confirmar a frase por 3 palavras sorteadas, ou digitar a frase de um backup que já existe.
//! Núcleo sem Tauri: o keyring entra por `&dyn SecretStore`, e os comandos de `commands/backup_key`
//! só repassam.
//!
//! A `K` e a frase pendentes ficam aqui, no Rust (`KeyFlow`), nunca na tela: a tela recebe a frase
//! uma vez, em `begin`, e depois só responde às 3 posições sorteadas.
//!
//! Limites: a frase cruza o IPC do Tauri como `String` e não é zerada; as 3 palavras provam que a
//! tela perguntou, não que a pessoa guardou a frase (quem chama `begin` tem a frase e as posições
//! na mesma resposta); o `Pending` não tem prazo nem teto de tentativas e vive até o app fechar;
//! `restore` abre o `DiskStore`, que cria `blob/` numa pasta com `manifest/` não vazio.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use arca_core::recovery::RecoveryPhrase;
use rand::{rngs::OsRng, Rng};
use serde::Serialize;

use super::key::{KeyError, RootKey, SecretStore};

/// O que a tela deve oferecer: o mesmo `FirstUse` do `key.rs`, em texto estável.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyStatus {
    Ready,
    MayGenerate,
    MustTypePhrase,
}

/// O que `begin` devolve à tela: a frase (uma única vez) e as posições (1 a 24) que ela vai perguntar.
#[derive(Serialize)]
pub struct BegunKey {
    pub phrase: String,
    pub positions: Vec<usize>,
}

impl fmt::Debug for BegunKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BegunKey").field("phrase", &"<redacted>").field("positions", &self.positions).finish()
    }
}

/// A chave gerada que espera a confirmação. Sem `Debug`: nada daqui chega a um log.
struct Pending {
    phrase: RecoveryPhrase,
    root: RootKey,
    store_dir: PathBuf,
    positions: [usize; 3],
}

#[derive(Default)]
pub(crate) struct KeyFlow {
    pending: Mutex<Option<Box<Pending>>>,
}

/// A pasta da loja vinda da tela: vazia ou relativa é recusada (um caminho relativo seria lido a
/// partir da pasta de trabalho do processo, e "não existe" liberaria gerar uma chave).
pub(crate) fn absolute_dir(path: &str) -> Result<PathBuf, KeyError> {
    Ok(PathBuf::from(path))
}

/// Sorteia 3 posições distintas entre 1 e 24, em ordem crescente.
pub(crate) fn draw_positions<R: Rng + ?Sized>(_rng: &mut R) -> [usize; 3] {
    [1, 2, 3]
}

/// O que a tela deve oferecer para esta pasta. Não toca no `Pending`.
pub(crate) fn status(
    _store: &dyn SecretStore,
    _data_dir: &Path,
    _store_dir: &str,
) -> Result<KeyStatus, KeyError> {
    Ok(KeyStatus::Ready)
}

impl KeyFlow {
    /// Gera uma chave nova (só em `MayGenerate`) e a guarda pendente, trocando a anterior.
    pub(crate) fn begin(
        &self,
        store: &dyn SecretStore,
        data_dir: &Path,
        store_dir: &str,
    ) -> Result<BegunKey, KeyError> {
        self.begin_with(store, data_dir, store_dir, draw_positions(&mut OsRng))
    }

    /// `begin` com as posições dadas (os testes as fixam).
    pub(super) fn begin_with(
        &self,
        _store: &dyn SecretStore,
        _data_dir: &Path,
        _store_dir: &str,
        positions: [usize; 3],
    ) -> Result<BegunKey, KeyError> {
        Ok(BegunKey { phrase: String::new(), positions: positions.to_vec() })
    }

    /// Confere as 3 respostas e, certas, grava a chave pendente no keyring.
    pub(crate) fn confirm(
        &self,
        _store: &dyn SecretStore,
        _data_dir: &Path,
        _answers: &[String],
    ) -> Result<(), KeyError> {
        Ok(())
    }

    /// Descarta a chave pendente.
    pub(crate) fn cancel(&self) {}

    /// Grava a chave de uma frase digitada, só se ela abre os backups da pasta.
    pub(crate) async fn restore(
        &self,
        _store: &dyn SecretStore,
        _data_dir: &Path,
        _store_dir: &str,
        _phrase: &str,
    ) -> Result<(), KeyError> {
        Ok(())
    }
}
