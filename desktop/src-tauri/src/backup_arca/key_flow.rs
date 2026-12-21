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
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use arca_core::recovery::RecoveryPhrase;
use rand::{rngs::OsRng, Rng};
use serde::Serialize;

use super::key::{
    first_use, first_use_remote, save_generated, save_generated_decided, save_typed, store_has_manifests, FirstUse,
    KeyError, RootKey, SecretStore, KEY_LOCK,
};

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
    /// `Some` = destino local (a pasta); `None` = destino remoto, que só `confirm_remote` confirma.
    store_dir: Option<PathBuf>,
    positions: [usize; 3],
    /// Número da chave pendente: `confirm_remote` solta a trava para sondar a rede e só grava se
    /// ainda for a mesma.
    id: u64,
}

#[derive(Default)]
pub(crate) struct KeyFlow {
    pending: Mutex<Option<Box<Pending>>>,
    next_id: AtomicU64,
}

/// A pasta da loja vinda da tela: vazia ou relativa é recusada (um caminho relativo seria lido a
/// partir da pasta de trabalho do processo, e "não existe" liberaria gerar uma chave).
pub(crate) fn absolute_dir(path: &str) -> Result<PathBuf, KeyError> {
    let dir = PathBuf::from(path);
    if path.is_empty() || !dir.is_absolute() {
        return Err(KeyError::StoreNotAbsolute);
    }
    Ok(dir)
}

/// Sorteia 3 posições distintas entre 1 e 24, em ordem crescente.
pub(crate) fn draw_positions<R: Rng + ?Sized>(rng: &mut R) -> [usize; 3] {
    let mut drawn: Vec<usize> = rand::seq::index::sample(rng, 24, 3).into_iter().map(|p| p + 1).collect();
    drawn.sort_unstable();
    [drawn[0], drawn[1], drawn[2]]
}

/// A resposta da tela comparada com a palavra da frase: sem espaços nas pontas e sem diferença de
/// caixa ASCII (como o `from_phrase` do arca; `to_lowercase` aceitaria o sinal Kelvin como `k`).
/// As respostas batem com as palavras das posições sorteadas?
fn answers_are_right(current: &Pending, answers: &[String]) -> bool {
    let asked: Option<Vec<&str>> = current.positions.iter().map(|p| current.phrase.words().nth(p - 1)).collect();
    asked.is_some_and(|asked| answers.len() == asked.len() && answers.iter().zip(&asked).all(|(a, w)| same_word(a, w)))
}

fn same_word(answer: &str, word: &str) -> bool {
    answer.trim().to_ascii_lowercase() == word
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// O que a tela deve oferecer para esta pasta. Não toca no `Pending`.
pub(crate) fn status(store: &dyn SecretStore, data_dir: &Path, store_dir: &str) -> Result<KeyStatus, KeyError> {
    Ok(match first_use(store, data_dir, &absolute_dir(store_dir)?)? {
        FirstUse::Ready => KeyStatus::Ready,
        FirstUse::MayGenerate => KeyStatus::MayGenerate,
        FirstUse::MustTypePhrase => KeyStatus::MustTypePhrase,
    })
}

/// O que a tela deve oferecer no destino remoto, com a sonda já feita (`first_use_stage` disse se
/// ela era necessária).
pub(crate) fn status_remote(store: &dyn SecretStore, data_dir: &Path, manifests: bool) -> Result<KeyStatus, KeyError> {
    Ok(match first_use_remote(store, data_dir, manifests)? {
        FirstUse::Ready => KeyStatus::Ready,
        FirstUse::MayGenerate => KeyStatus::MayGenerate,
        FirstUse::MustTypePhrase => KeyStatus::MustTypePhrase,
    })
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
        store: &dyn SecretStore,
        data_dir: &Path,
        store_dir: &str,
        positions: [usize; 3],
    ) -> Result<BegunKey, KeyError> {
        let store_dir = absolute_dir(store_dir)?;
        // A trava do `Pending` vem antes de `first_use` (mesma ordem de `confirm`): um `confirm`
        // concorrente não grava outra chave entre "pode gerar" e a frase nova chegar à tela.
        let mut pending = lock(&self.pending);
        match first_use(store, data_dir, &store_dir)? {
            FirstUse::MayGenerate => {}
            FirstUse::Ready => return Err(KeyError::AlreadyConfigured),
            FirstUse::MustTypePhrase => return Err(KeyError::NotNewInstallation),
        }
        let (root, phrase) = RootKey::generate()?;
        let begun = BegunKey { phrase: phrase.expose().to_string(), positions: positions.to_vec() };
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        *pending = Some(Box::new(Pending { phrase, root, store_dir: Some(store_dir), positions, id }));
        Ok(begun)
    }

    /// Confere as 3 respostas e, certas, grava a chave pendente no keyring. Compara sem tirar o
    /// `Pending` (uma palavra errada o mantém); gravar, com sucesso ou não, o descarta, porque a
    /// frase anotada pode já não corresponder ao que o keyring guarda.
    pub(crate) fn confirm(
        &self,
        store: &dyn SecretStore,
        data_dir: &Path,
        answers: &[String],
    ) -> Result<(), KeyError> {
        let mut pending = lock(&self.pending);
        let current = pending.as_ref().ok_or(KeyError::NoPendingKey)?;
        if !answers_are_right(current, answers) {
            return Err(KeyError::WrongWords);
        }
        let Some(store_dir) = current.store_dir.as_deref() else {
            return Err(KeyError::NoPendingKey);
        };
        let saved = save_generated(store, data_dir, store_dir, &current.root, &KEY_LOCK);
        *pending = None;
        saved
    }

    /// Descarta a chave pendente.
    pub(crate) fn cancel(&self) {
        *lock(&self.pending) = None;
    }

    /// `begin` do destino remoto: `manifests` é o resultado da sonda da loja (feita antes, fora de
    /// qualquer trava, e só quando `first_use_stage` pediu).
    pub(crate) fn begin_remote(
        &self,
        store: &dyn SecretStore,
        data_dir: &Path,
        manifests: bool,
    ) -> Result<BegunKey, KeyError> {
        self.begin_remote_with(store, data_dir, manifests, draw_positions(&mut OsRng))
    }

    /// `begin_remote` com as posições dadas (os testes as fixam).
    pub(super) fn begin_remote_with(
        &self,
        store: &dyn SecretStore,
        data_dir: &Path,
        manifests: bool,
        positions: [usize; 3],
    ) -> Result<BegunKey, KeyError> {
        // Mesma ordem do `begin` local: a trava do `Pending` antes da decisão. Aqui a decisão só
        // relê o keyring e o estado (a rede já ficou para trás, no `manifests`).
        let mut pending = lock(&self.pending);
        match first_use_remote(store, data_dir, manifests)? {
            FirstUse::MayGenerate => {}
            FirstUse::Ready => return Err(KeyError::AlreadyConfigured),
            FirstUse::MustTypePhrase => return Err(KeyError::NotNewInstallation),
        }
        let (root, phrase) = RootKey::generate()?;
        let begun = BegunKey { phrase: phrase.expose().to_string(), positions: positions.to_vec() };
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        *pending = Some(Box::new(Pending { phrase, root, store_dir: None, positions, id }));
        Ok(begun)
    }

    /// `confirm` do destino remoto. Confere as palavras sob a trava, SOLTA a trava, sonda a loja de
    /// novo (`probe`: minutos se passaram desde o `begin`) e só então grava, se o `Pending` ainda
    /// for o mesmo. Erro da sonda não grava e mantém o `Pending` (a pessoa tenta de novo); uma loja
    /// que ganhou manifest descarta a chave gerada, como o `confirm` local. Limite: entre a sonda e
    /// a gravação há uma janela de segundos (outro aparelho pode criar o 1º manifest nela).
    pub(crate) async fn confirm_remote<P>(
        &self,
        store: &dyn SecretStore,
        data_dir: &Path,
        answers: &[String],
        probe: P,
    ) -> Result<(), KeyError>
    where
        P: Future<Output = Result<bool, KeyError>>,
    {
        let id = {
            let pending = lock(&self.pending);
            let current = pending.as_ref().filter(|current| current.store_dir.is_none()).ok_or(KeyError::NoPendingKey)?;
            if !answers_are_right(current, answers) {
                return Err(KeyError::WrongWords);
            }
            current.id
        };
        // A rede roda com a trava do `Pending` solta: `cancel` e outro `begin` não esperam por ela.
        let manifests = probe.await?;
        let mut pending = lock(&self.pending);
        let current = pending
            .as_ref()
            .filter(|current| current.id == id && current.store_dir.is_none())
            .ok_or(KeyError::NoPendingKey)?;
        let saved = save_generated_decided(store, data_dir, manifests, &current.root, &KEY_LOCK);
        *pending = None;
        saved
    }

    /// Os testes conferem que a rede roda com a trava do `Pending` solta.
    #[cfg(test)]
    pub(super) fn pending_is_free(&self) -> bool {
        self.pending.try_lock().is_ok()
    }

    /// Grava a chave de uma frase digitada, só se a pasta tem backups e ela os abre (e só quando
    /// esta instalação precisa digitar a frase; pasta sem manifest é `NoBackupsToCheck`). Falha não mexe no `Pending`; sucesso o descarta.
    pub(crate) async fn restore(
        &self,
        store: &dyn SecretStore,
        data_dir: &Path,
        store_dir: &str,
        phrase: &str,
    ) -> Result<(), KeyError> {
        let store_dir = absolute_dir(store_dir)?;
        match first_use(store, data_dir, &store_dir)? {
            FirstUse::MustTypePhrase => {}
            FirstUse::Ready => return Err(KeyError::AlreadyConfigured),
            FirstUse::MayGenerate => return Err(KeyError::NoBackupsToCheck),
        }
        // Sem manifest não há contra o que conferir a frase, e a entrada do keyring nunca se
        // sobrescreve: uma frase de outro produto ficaria presa. Recusa mesmo com estado local.
        if !store_has_manifests(&store_dir)? {
            return Err(KeyError::NoBackupsToCheck);
        }
        let root = RootKey::from_phrase(phrase)?;
        save_typed(store, &store_dir, &root, &KEY_LOCK).await?;
        *lock(&self.pending) = None;
        Ok(())
    }
}
