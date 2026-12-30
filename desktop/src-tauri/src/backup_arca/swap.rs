//! Troca do `anchor.db` vivo pelo backup restaurado (P44 (j), B3): a restauração acontece numa
//! pasta de preparo, o SQLite restaurado é validado e migrado como entrada NÃO confiável e só
//! então um marcador atômico é gravado. Na próxima abertura do app (`lib.rs`, antes de
//! `db::connect` abrir o banco) `apply_pending_swap` troca o banco e os anexos, grava o
//! `DeviceState` da versão restaurada e remove o marcador. O marcador (v2, ADR 0013) grava a
//! identidade do destino (local ou remoto) e o `apply` resolve o estado por ela; um marcador v1
//! sem o campo é lido como destino local.
//!
//! Por que marcador em vez de trocar na hora: a conexão do sea-orm é clonada para tarefas de
//! fundo e comandos; trocar o arquivo embaixo de um pool aberto é corrida. Com o marcador a troca
//! roda quando ainda não há conexão aberta.
//!
//! A decisão do `DeviceState` (avançar para a versão restaurada ou manter o estado atual) é
//! tomada no preparo, quando a loja e a chave estão abertas, e fica gravada no marcador. Regra:
//! sem estado, grava a versão restaurada; com estado, só avança se a versão restaurada é a
//! aceita ou desce dela — restaurar uma versão mais antiga escolhida pela pessoa não faz o
//! `last_accepted` regredir. O estado só é gravado depois da troca concluída; o `adopt` do
//! `backup` segue a mesma regra (o estado novo só depois do snapshot dar certo, o antigo fica
//! até o último passo).
//!
//! Queda no meio: enquanto o marcador existe, a pasta `restored/` tem de existir, o banco vivo
//! (ou o preparado, quando ainda está em `restored/`) tem de bater com o SHA-256 validado no
//! marcador e cada pasta de anexo tem de bater com o digest do preparo — um preparo apagado ou
//! trocado é recusado, não tratado como "já feito". Tudo isso é conferido antes de tocar no
//! banco vivo. O marcador guarda ainda o `db_path` resolvido do preparo: aplicá-lo a outro
//! banco (`ANCHOR_DB_PATH`, ou `/data/anchor.db` de debug) é recusado. Os passos são idempotentes
//! pela presença dos arquivos; o marcador só é removido no fim (commit), e a limpeza de
//! `old/`/`restored/` ocorre depois dele (sobra pós-commit é apagada na abertura seguinte). O
//! banco antigo e as pastas de anexo antigas ficam em `old/` até o sucesso.
//!
//! Limites conhecidos: a trava é só do processo (duas instâncias do app não são cobertas);
//! `SQLITE_DBCONFIG_DEFENSIVE` não é exposto pelo `sea-orm`/`sqlx-sqlite` sem dependência direta
//! (fica `trusted_schema=OFF` na validação e no pool de produção); um schema forjado com
//! `seaql_migrations` conhecido passa a validação (o sha do arca não prova origem); `key_epoch`
//! fixado em 0 (o anchor não tem rotação); erro persistente no `apply` impede a abertura do app e
//! deixa o banco antigo em `old/` para recuperação manual (sem tela/comando neste PR);
//! `db_path` fora de `data_dir` (`ANCHOR_DB_PATH`) usa cópia+rename no volume do destino.
#![allow(dead_code)]

use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use arca_core::manifest::Hash32;
use arca_core::object::ObjectId;
use arca_core::state::DeviceState;
use arca_core::store::BlobStore;
use arca_core::VaultKey;
use migration::{MigrationName, MigratorTrait};
use sea_orm::{ConnectionTrait, Database, DatabaseConnection, DbBackend, Statement};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::destination::{state_path_for, Destination, DestinationId};
use super::{
    check_state_folder, check_store_location, make_private_dir, resolve_path, restore_to_inner, BackupError, BusyGuard,
    RestoreReport, COPY_FILE,
};

/// Pasta de preparo da troca dentro de `data_dir`; a versão do layout está no nome.
pub(crate) const SWAP_DIR: &str = "anchor-backup-swap-v1";
pub(super) const SWAP_RESTORED: &str = "restored";
pub(super) const SWAP_MARKER: &str = "pending.json";
pub(super) const SWAP_OLD: &str = "old";
/// Versão gravada: 2 (ADR 0013) acrescentou `destination`. O v1 (sem o campo) ainda é lido como
/// destino local, porque o local era o único destino antes do ADR.
const MARKER_VERSION: u8 = 2;
const LEGACY_MARKER_VERSION: u8 = 1;
const MAX_MARKER_BYTES: u64 = 4096;
const OLD_DB_NAME: &str = "anchor.db";

/// O que a troca que deu certo diz (o id da versão restaurada).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwapApplied {
    pub restored_id: Hash32,
}

/// O marcador que autoriza a troca na próxima abertura. `expected_state` é o `last_accepted`
/// que existia no preparo (para não sobrescrever um estado que outra operação avançou depois);
/// `state_after` é o novo `last_accepted` a gravar, ou `None` para manter o estado atual.
/// `db_sha256` é o hash do arquivo já validado e migrado: o `apply` prova que está colocando o
/// mesmo banco (ou que ele já está no lugar numa retomada) e não um preparo trocado/apagado.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
struct SwapMarker {
    version: u8,
    /// Identidade do destino (nunca um caminho de pasta): o `apply` resolve o estado por ela sem
    /// depender da config, e trocar de destino com uma troca pendente não aplica no estado errado.
    destination: DestinationId,
    restored_id: Hash32,
    db_sha256: Hash32,
    /// Caminho resolvido do banco vivo no preparo: a troca só vale para este banco (`ANCHOR_DB_PATH`
    /// e o debug com `/data/anchor.db` não podem aplicar o marcador a outro arquivo).
    db_path: String,
    expected_state: Option<Hash32>,
    state_after: Option<Hash32>,
    /// Digest do conteúdo de cada pasta restaurada (`None` = a pasta não está no backup); prova
    /// tanto o preparo não trocado quanto, numa retomada, que a pasta viva é a já colocada.
    asset_attachments: Option<Hash32>,
    thesis_attachments: Option<Hash32>,
}

/// A leitura aceita o v1 sem `destination` (tratado como local) e o v2 com o campo obrigatório;
/// qualquer outra combinação é `SwapMarkerUnreadable`, sem adivinhar destino. (Em v1,
/// `"destination": null` cai em `None` como o campo ausente; em v2, `null` é `None` e recusa.)
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SwapMarkerFile {
    version: u8,
    #[serde(default)]
    destination: Option<DestinationId>,
    restored_id: Hash32,
    db_sha256: Hash32,
    db_path: String,
    expected_state: Option<Hash32>,
    state_after: Option<Hash32>,
    asset_attachments: Option<Hash32>,
    thesis_attachments: Option<Hash32>,
}

impl SwapMarker {
    fn from_file(file: SwapMarkerFile) -> Result<SwapMarker, BackupError> {
        let destination = match (file.version, file.destination) {
            (LEGACY_MARKER_VERSION, None) => DestinationId::Local,
            (LEGACY_MARKER_VERSION, Some(_)) => return Err(BackupError::SwapMarkerUnreadable),
            (MARKER_VERSION, Some(destination)) => destination,
            (MARKER_VERSION, None) => return Err(BackupError::SwapMarkerUnreadable),
            _ => return Err(BackupError::SwapMarkerUnreadable),
        };
        Ok(SwapMarker {
            version: MARKER_VERSION,
            destination,
            restored_id: file.restored_id,
            db_sha256: file.db_sha256,
            db_path: file.db_path,
            expected_state: file.expected_state,
            state_after: file.state_after,
            asset_attachments: file.asset_attachments,
            thesis_attachments: file.thesis_attachments,
        })
    }
}

/// A pasta de preparo some em qualquer saída que não chegue ao marcador (erro, pânico). Depois
/// do marcador gravado, `keep` desarma o `Drop`: a pasta é do `apply_pending_swap`.
struct SwapStaging(Option<PathBuf>);

impl SwapStaging {
    fn new(dir: PathBuf) -> Self {
        SwapStaging(Some(dir))
    }

    fn keep(mut self) {
        self.0 = None;
    }

    /// Apaga a pasta de preparo com tentativas repetidas (e desarma o `Drop` se conseguir). Para as saídas com o
    /// banco já em claro no preparo: a restauração que o `before_commit` recusa (cancelada, P44 bu3) e o erro da validação do
    /// SQLite restaurado (P46): o `Database::connect` falho solta o handle do arquivo
    /// numa thread do sqlx DEPOIS de devolver o erro (magic mais zeros no Windows: solto em até ~54 e
    /// ~61 ms, 1 amostra em cada um dos runs 50549083239 e 50536060249, sondagem a cada 50 ms), e o
    /// `remove_dir_all` imediato do `Drop` falha com o erro 32. Se esgotar o orçamento, a pasta fica
    /// como já ficava (a limpa o próximo `prepare_swap` ou a próxima abertura).
    async fn discard_with_retry(mut self) {
        #[cfg(test)]
        DISCARDS.with(|count| count.set(count.get() + 1));
        let Some(dir) = self.0.clone() else {
            return;
        };
        // O `Drop` só é desarmado depois de a pasta sair: se o futuro for descartado durante uma
        // pausa (o runtime encerrando), o `Drop` ainda tenta uma vez; se o orçamento acabar, ele
        // repete a tentativa uma vez (em geral falha de novo; se o handle já soltou, apaga).
        let removed = remove_dir_with_retry(
            &dir,
            REMOVE_DIR_RETRY_ATTEMPTS,
            REMOVE_DIR_RETRY_PAUSE,
            |path| fs::remove_dir_all(path),
        )
        .await;
        if removed {
            self.0 = None;
        }
    }
}

// Costura de teste: quantas vezes `prepare_swap` chamou `discard_with_retry` NESTA thread (o
// `#[tokio::test]` roda numa thread só). No Linux o `remove_dir_all` não falha por arquivo aberto,
// então sem isto nenhum teste distinguiria "usou o retry" de "voltou ao `?` e deixou o `Drop`".
#[cfg(test)]
thread_local! {
    pub(super) static DISCARDS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

pub(super) const REMOVE_DIR_RETRY_ATTEMPTS: u32 = 20;
pub(super) const REMOVE_DIR_RETRY_PAUSE: Duration = Duration::from_millis(50);

/// Tenta `remove(dir)` até `attempts` vezes, dormindo `pause` ENTRE as tentativas (sem bloquear a
/// thread do runtime). Para no 1º sucesso e trata `NotFound` como sucesso (a pasta já não existe).
/// Devolve `false` quando o orçamento acaba com a pasta ainda lá. O remover é injetado para o laço
/// ser testado no Linux, onde o `remove_dir_all` não falha por arquivo aberto.
pub(super) async fn remove_dir_with_retry<F>(dir: &Path, attempts: u32, pause: Duration, mut remove: F) -> bool
where
    F: FnMut(&Path) -> io::Result<()>,
{
    for attempt in 1..=attempts {
        match remove(dir) {
            Ok(()) => return true,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return true,
            Err(_) => {}
        }
        if attempt < attempts {
            tokio::time::sleep(pause).await;
        }
    }
    false
}

impl Drop for SwapStaging {
    fn drop(&mut self) {
        if let Some(dir) = self.0.take() {
            let _ = fs::remove_dir_all(dir);
        }
    }
}

fn path_exists(path: &Path) -> Result<bool, BackupError> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err(BackupError::SwapApplyFailed),
    }
}

fn sha256_file(path: &Path) -> Result<Hash32, BackupError> {
    let mut file = fs::File::open(path).map_err(|_| BackupError::SwapApplyFailed)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer).map_err(|_| BackupError::SwapApplyFailed)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(Hash32(hasher.finalize().into()))
}

/// Move um arquivo para `to`, apagando um `to` que já exista. `rename` cobre o caso comum (mesmo
/// volume, atômico); se ele falhar (outro volume, `EXDEV` no Unix; destino existente no Windows)
/// copia para um temporário ao lado do destino, troca e apaga a origem. Um erro depois da troca
/// (ao apagar a origem) deixa `to` já substituído e `from` presente; os chamadores retomam de
/// forma idempotente.
fn move_file(from: &Path, to: &Path) -> Result<(), BackupError> {
    match fs::rename(from, to) {
        Ok(()) => Ok(()),
        Err(_) => copy_replace_file(from, to),
    }
}

pub(super) fn copy_replace_file(from: &Path, to: &Path) -> Result<(), BackupError> {
    let parent = to.parent().ok_or(BackupError::SwapApplyFailed)?;
    let tmp = parent.join(".anchor-swap-copy.tmp");
    let _ = fs::remove_file(&tmp);
    let mut renamed = false;
    let result: Result<(), BackupError> = (|| {
        fs::copy(from, &tmp).map_err(|_| BackupError::SwapApplyFailed)?;
        if path_exists(to)? {
            fs::remove_file(to).map_err(|_| BackupError::SwapApplyFailed)?;
        }
        fs::rename(&tmp, to).map_err(|_| BackupError::SwapApplyFailed)?;
        renamed = true;
        fs::remove_file(from).map_err(|_| BackupError::SwapApplyFailed)?;
        Ok(())
    })();
    if result.is_err() && !renamed {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// A pasta de preparo e as pastas de anexo vivem as duas dentro de `data_dir`: `rename` basta.
fn move_dir(from: &Path, to: &Path) -> Result<(), BackupError> {
    fs::rename(from, to).map_err(|_| BackupError::SwapApplyFailed)
}

fn sidecar_path(db_path: &Path, suffix: &str) -> PathBuf {
    let mut name = db_path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

/// Leva os sidecars (`-journal`, `-wal`, `-shm`) do banco vivo para junto da cópia antiga em
/// `old/` antes de qualquer escrita no banco novo (ADR 0011, item 7): um diário quente é do
/// banco antigo, não pode ser aplicado ao novo nem se perder se a retomada precisar do antigo.
fn preserve_sidecars(db_path: &Path, old: &Path) -> Result<(), BackupError> {
    for suffix in ["-journal", "-wal", "-shm"] {
        let source = sidecar_path(db_path, suffix);
        if !path_exists(&source)? {
            continue;
        }
        let meta = fs::symlink_metadata(&source).map_err(|_| BackupError::SwapApplyFailed)?;
        if !meta.is_file() {
            return Err(BackupError::SwapApplyFailed);
        }
        let dest = old.join(format!("{OLD_DB_NAME}{suffix}"));
        if path_exists(&dest)? {
            fs::remove_file(&source).map_err(|_| BackupError::SwapApplyFailed)?;
        } else {
            move_file(&source, &dest)?;
        }
    }
    Ok(())
}

/// Confere a forma de `old/` sem criar nada: `Ok(true)` se já é diretório, `Ok(false)` se não
/// existe, erro para link/arquivo/outro (o `apply` e o `verify` recusam o mesmo).
fn check_old_dir(old: &Path) -> Result<bool, BackupError> {
    match fs::symlink_metadata(old) {
        Ok(meta) if meta.is_dir() => Ok(true),
        Ok(_) => Err(BackupError::SwapApplyFailed),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err(BackupError::SwapApplyFailed),
    }
}

fn ensure_old_dir(old: &Path) -> Result<(), BackupError> {
    if check_old_dir(old)? {
        Ok(())
    } else {
        make_private_dir(old).map_err(|_| BackupError::SwapApplyFailed)
    }
}

fn remove_dir_if_exists(path: &Path) -> Result<(), BackupError> {
    match fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(BackupError::SwapApplyFailed),
    }
}

fn write_marker(path: &Path, marker: &SwapMarker) -> Result<(), BackupError> {
    let json = serde_json::to_vec(marker).map_err(|_| BackupError::SwapApplyFailed)?;
    let tmp = path.with_file_name("pending.json.tmp");
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&tmp).map_err(|_| BackupError::SwapApplyFailed)?;
    file.write_all(&json).map_err(|_| BackupError::SwapApplyFailed)?;
    file.sync_all().map_err(|_| BackupError::SwapApplyFailed)?;
    drop(file);
    fs::rename(&tmp, path).map_err(|_| BackupError::SwapApplyFailed)
}

fn read_marker(path: &Path) -> Result<Option<SwapMarker>, BackupError> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(BackupError::SwapMarkerUnreadable),
    };
    if !meta.is_file() || meta.len() > MAX_MARKER_BYTES {
        return Err(BackupError::SwapMarkerUnreadable);
    }
    let bytes = fs::read(path).map_err(|_| BackupError::SwapMarkerUnreadable)?;
    let file: SwapMarkerFile = serde_json::from_slice(&bytes).map_err(|_| BackupError::SwapMarkerUnreadable)?;
    Ok(Some(SwapMarker::from_file(file)?))
}

/// Lê o marcador da pasta de preparo: `Ok(None)` se a pasta não existe ou não tem marcador (o
/// chamador decide limpar a pasta órfã); pasta que não é diretório ou marcador ilegível é erro
/// (fail-closed), nunca "não há troca".
fn load_pending_marker(data_dir: &Path) -> Result<Option<(PathBuf, SwapMarker)>, BackupError> {
    let swap_dir = data_dir.join(SWAP_DIR);
    match fs::symlink_metadata(&swap_dir) {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => return Err(BackupError::SwapMarkerUnreadable),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(BackupError::SwapMarkerUnreadable),
    }
    let Some(marker) = read_marker(&swap_dir.join(SWAP_MARKER))? else {
        return Ok(None);
    };
    Ok(Some((swap_dir, marker)))
}

/// Há uma troca preparada esperando a próxima abertura? Lê e valida o marcador (`read_marker`),
/// não só a existência: pasta de preparo que não é diretório, ou marcador ilegível/direção/versão
/// errada, é erro (fail-closed), nunca "não há troca". Pasta órfã sem marcador é `false` (o
/// `apply_pending_swap` a limpa). Usado pelo backup, pelo prompt de reinício e por quem recusa
/// `SwapPending`; o `restart_after_restore` usa `verify_pending_swap` (que também valida o conteúdo).
pub(crate) fn pending_swap(data_dir: &Path) -> Result<bool, BackupError> {
    Ok(load_pending_marker(data_dir)?.is_some())
}

/// Checagem só-leitura do preparo: usa a mesma `plan_swap` do `apply_pending_swap` (marcador,
/// `db_path`, estado, hash do banco preparado ou já colocado, sidecars, digests dos anexos e
/// forma de `old/`) sem adquirir a trava, criar `old/` nem tocar o banco/anexos vivos.
/// `Ok(false)` = não há troca pendente; `Ok(true)` = o preparo passa nas pré-checagens
/// estruturais — o `apply_pending_swap` da abertura ainda pode falhar por I/O ou trava na
/// execução. Serve ao `restart_after_restore` para recusar reiniciar com preparo inválido; a
/// abertura refaz a checagem sob a trava.
pub(crate) fn verify_pending_swap(data_dir: &Path, db_path: &Path) -> Result<bool, BackupError> {
    let Some((swap_dir, marker)) = load_pending_marker(data_dir)? else {
        return Ok(false);
    };
    let _plan = plan_swap(data_dir, db_path, &swap_dir, &marker)?;
    Ok(true)
}

fn collect_files(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) -> Result<(), BackupError> {
    let entries = fs::read_dir(dir).map_err(|_| BackupError::SwapApplyFailed)?;
    for entry in entries {
        let entry = entry.map_err(|_| BackupError::SwapApplyFailed)?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path).map_err(|_| BackupError::SwapApplyFailed)?;
        if meta.is_dir() {
            collect_files(root, &path, out)?;
        } else if meta.is_file() {
            let relative = path.strip_prefix(root).map_err(|_| BackupError::SwapApplyFailed)?;
            let text = relative.to_str().ok_or(BackupError::SwapApplyFailed)?.to_owned();
            out.push((text, path));
        } else {
            // link ou arquivo especial no meio de anexo: restauração legítima não os cria
            return Err(BackupError::SwapApplyFailed);
        }
    }
    Ok(())
}

/// Digest do conteúdo de uma pasta de anexos: `None` se a pasta não existe; `Some` com
/// `sha256(caminho relativo + 0 + sha256(conteúdo))` de cada arquivo regular, em ordem de
/// caminho. Pasta vazia tem digest próprio (diferente de ausente). Recusa link/arquivo especial.
fn folder_digest(path: &Path) -> Result<Option<Hash32>, BackupError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => return Err(BackupError::SwapApplyFailed),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(BackupError::SwapApplyFailed),
    }
    let mut files = Vec::new();
    collect_files(path, path, &mut files)?;
    files.sort_by(|left, right| left.0.cmp(&right.0));
    let mut hasher = Sha256::new();
    for (relative, full) in files {
        hasher.update(relative.as_bytes());
        hasher.update([0u8]);
        hasher.update(sha256_file(&full)?.0);
    }
    Ok(Some(Hash32(hasher.finalize().into())))
}

fn check_sidecar_shapes(db_path: &Path) -> Result<(), BackupError> {
    for suffix in ["-journal", "-wal", "-shm"] {
        let source = sidecar_path(db_path, suffix);
        match fs::symlink_metadata(&source) {
            Ok(meta) if meta.is_file() => {}
            Ok(_) => return Err(BackupError::SwapApplyFailed),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(_) => return Err(BackupError::SwapApplyFailed),
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FolderAction {
    MoveStaged,
    AlreadyPlaced,
    RemoveLive,
    Nothing,
}

/// Decide o que fazer com uma pasta de anexos SEM tocar no disco: o digest do preparo bate com
/// o marcador (ou, numa retomada, o da pasta viva é igual ao do marcador). A existência de
/// `old/` e da viva tem de ser coerente com o estado escolhido.
fn plan_folder(
    folder: &str,
    expected: Option<Hash32>,
    restored: &Path,
    data_dir: &Path,
    old: &Path,
) -> Result<FolderAction, BackupError> {
    let staged = restored.join(folder);
    let live = data_dir.join(folder);
    let old_folder = old.join(folder);
    let staged_digest = folder_digest(&staged)?;
    let old_exists = path_exists(&old_folder)?;
    let live_exists = path_exists(&live)?;
    match expected {
        Some(want) => match staged_digest {
            Some(hash) => {
                if hash != want {
                    return Err(BackupError::SwapApplyFailed);
                }
                if old_exists && live_exists {
                    return Err(BackupError::SwapApplyFailed);
                }
                Ok(FolderAction::MoveStaged)
            }
            None => {
                if folder_digest(&live)? != Some(want) {
                    return Err(BackupError::SwapApplyFailed);
                }
                Ok(FolderAction::AlreadyPlaced)
            }
        },
        None => {
            if live_exists {
                if old_exists {
                    return Err(BackupError::SwapApplyFailed);
                }
                Ok(FolderAction::RemoveLive)
            } else {
                Ok(FolderAction::Nothing)
            }
        }
    }
}

/// `PRAGMA integrity_check` tem de devolver exatamente uma linha `"ok"`.
async fn check_integrity(db: &DatabaseConnection) -> Result<(), BackupError> {
    let rows = db
        .query_all_raw(Statement::from_string(DbBackend::Sqlite, "PRAGMA integrity_check".to_owned()))
        .await
        .map_err(|_| BackupError::RestoredDatabaseInvalid)?;
    if rows.len() != 1 {
        return Err(BackupError::RestoredDatabaseInvalid);
    }
    let row = rows.first().ok_or(BackupError::RestoredDatabaseInvalid)?;
    let integrity: String = row.try_get("", "integrity_check").map_err(|_| BackupError::RestoredDatabaseInvalid)?;
    if integrity != "ok" {
        return Err(BackupError::RestoredDatabaseInvalid);
    }
    Ok(())
}

/// As versões em `seaql_migrations` formam um PREFIXO EXATO, sem buraco e sem duplicata, da
/// lista de `Migrator::migrations()` (na ordem dela): versão desconhecida/mais nova recusa como
/// `RestoredDatabaseTooNew`; buraco, duplicata ou lista vazia recusa como inválida. Com
/// `require_all`, exige o prefixo inteiro (o banco já passou por todas as migrations do app).
async fn check_migrations(db: &DatabaseConnection, require_all: bool) -> Result<(), BackupError> {
    let rows = db
        .query_all_raw(Statement::from_string(
            DbBackend::Sqlite,
            "SELECT version FROM seaql_migrations".to_owned(),
        ))
        .await
        .map_err(|_| BackupError::RestoredDatabaseInvalid)?;
    if rows.is_empty() {
        return Err(BackupError::RestoredDatabaseInvalid);
    }
    let known: Vec<String> =
        migration::Migrator::migrations().iter().map(|migration| migration.name().to_owned()).collect();
    let mut seen = vec![false; known.len()];
    for row in rows {
        let version: String = row.try_get("", "version").map_err(|_| BackupError::RestoredDatabaseInvalid)?;
        let Some(position) = known.iter().position(|name| name == &version) else {
            return Err(BackupError::RestoredDatabaseTooNew);
        };
        if seen[position] {
            return Err(BackupError::RestoredDatabaseInvalid);
        }
        seen[position] = true;
    }
    let last = seen.iter().rposition(|present| *present).map_or(0, |position| position + 1);
    if (0..last).any(|position| !seen[position]) {
        return Err(BackupError::RestoredDatabaseInvalid);
    }
    if require_all && last != known.len() {
        return Err(BackupError::RestoredDatabaseInvalid);
    }
    Ok(())
}

/// Os 16 primeiros bytes de todo arquivo SQLite (https://www.sqlite.org/fileformat.html, "Magic
/// header string").
const SQLITE_MAGIC: &[u8; 16] = b"SQLite format 3\0";

/// Diz `false` só quando LEU o começo do arquivo e ele certamente não é SQLite: menos de 16 bytes ou
/// outros 16 bytes que não o cabeçalho. Qualquer outro erro de I/O (arquivo preso por um antivírus,
/// permissão, ausente) dá `true` e deixa o `Database::connect` decidir, como antes: o SQLite no
/// Windows repete a abertura por até ~1,4 s diante de violação de compartilhamento
/// (`sqlite3.c`, `winRetryIoerr`, libsqlite3-sys 0.40.0) e o `File::open` do Rust não, então
/// recusar por erro de I/O poderia rejeitar um banco válido com o texto "banco danificado".
/// Existe para o arquivo que NÃO é SQLite nunca ganhar um handle do
/// sqlx: o `Database::connect` falho solta o handle numa thread própria, DEPOIS de devolver o erro
/// (medido no Windows, run 50536060249, 1 amostra por cenário e sondagem a cada 50 ms: solto
/// em até ~60 ms), e a pasta de preparo, apagada na hora pelo `Drop` do `SwapStaging`, sobrava com
/// a cópia em claro (P46). Um arquivo com o cabeçalho certo em que o `connect` ainda falha (magic
/// mais zeros) cai na mesma janela, e é o que o retry de `discard_with_retry` cobre. O ramo "conectou
/// e foi recusado depois" deixou a pasta no Windows? Medido (run 50549083239, 1 amostra, só
/// `check_migrations`): não; o `integrity_check` recusando não foi medido.
pub(super) fn looks_like_sqlite(path: &Path) -> bool {
    let mut header = [0u8; 16];
    match fs::File::open(path).and_then(|mut file| file.read_exact(&mut header)) {
        Ok(()) => &header == SQLITE_MAGIC,
        Err(error) => error.kind() != io::ErrorKind::UnexpectedEof,
    }
}

/// Valida o SQLite restaurado como entrada não confiável e aplica as migrations pendentes NESTA
/// cópia de preparo, antes de qualquer troca do banco vivo. Um arquivo sem o cabeçalho SQLite é
/// recusado antes de o sqlx abrir um handle (`looks_like_sqlite`). A conexão é fechada antes de
/// devolver (no Windows um handle aberto impede o `rename`) e todo o pool usa
/// `trusted_schema=OFF` (para que um schema/trigger hostil não ganhe execução no `migrate`).
/// Devolve o SHA-256 do arquivo fechado, que vai para o marcador.
pub(super) async fn validate_restored_database(path: &Path) -> Result<Hash32, BackupError> {
    let meta = fs::symlink_metadata(path).map_err(|_| BackupError::RestoredDatabaseInvalid)?;
    if !meta.is_file() || !looks_like_sqlite(path) {
        return Err(BackupError::RestoredDatabaseInvalid);
    }
    let url = format!("sqlite://{}?mode=rw", path.display());
    let db = Database::connect(crate::db::sqlite_connect_options(url))
        .await
        .map_err(|_| BackupError::RestoredDatabaseInvalid)?;
    let result = async {
        check_integrity(&db).await?;
        check_migrations(&db, false).await?;
        crate::db::migrate(&db).await.map_err(|_| BackupError::RestoredDatabaseInvalid)?;
        check_integrity(&db).await?;
        check_migrations(&db, true).await
    }
    .await;
    let _ = db.close().await;
    result?;
    sha256_file(path)
}

/// Restaura a versão escolhida (`id` ou a única ponta) na pasta de preparo de `data_dir`,
/// valida o SQLite restaurado, aplica as migrations pendentes na cópia de preparo e grava o
/// marcador da troca. O banco vivo e os anexos vivos não são tocados aqui. Recusa com
/// `SwapPending` se já há uma troca esperando a abertura do app.
pub(crate) async fn prepare_swap<S, F>(
    destination: &Destination,
    data_dir: &Path,
    db_path: &Path,
    open_store: F,
    key: &VaultKey,
    id: Option<ObjectId>,
) -> Result<RestoreReport, BackupError>
where
    S: BlobStore + Clone + Send + Sync,
    F: FnOnce() -> Result<S, BackupError> + Send,
{
    prepare_swap_with(destination, data_dir, db_path, open_store, key, id, || Ok(())).await
}

/// Como `prepare_swap`, com `before_commit` chamado depois de tudo conferido e logo antes de o
/// marcador ser gravado; se recusar, o preparo é apagado (é o banco em claro).
pub(crate) async fn prepare_swap_with<S, F, C>(
    destination: &Destination,
    data_dir: &Path,
    db_path: &Path,
    open_store: F,
    key: &VaultKey,
    id: Option<ObjectId>,
    before_commit: C,
) -> Result<RestoreReport, BackupError>
where
    S: BlobStore + Clone + Send + Sync,
    F: FnOnce() -> Result<S, BackupError> + Send,
    C: FnOnce() -> Result<(), BackupError> + Send,
{
    if !data_dir.is_absolute() {
        return Err(BackupError::TargetNotAbsolute);
    }
    if let Some(store_dir) = destination.local_store_dir() {
        check_store_location(data_dir, Some(db_path), store_dir)?;
    }
    let _busy = BusyGuard::acquire(data_dir)?;
    let destination_id = destination.id();
    let state_path = state_path_for(data_dir, &destination_id);
    check_state_folder(&state_path)?;
    let swap_dir = data_dir.join(SWAP_DIR);
    let marker_path = swap_dir.join(SWAP_MARKER);
    let real_db = resolve_path(db_path);
    if real_db.starts_with(resolve_path(&swap_dir)) {
        return Err(BackupError::SwapApplyFailed);
    }
    if let Some(store_dir) = destination.local_store_dir() {
        if real_db.starts_with(resolve_path(store_dir)) {
            return Err(BackupError::SwapApplyFailed);
        }
    }
    let db_path_text = real_db.to_str().ok_or(BackupError::SwapApplyFailed)?.to_owned();
    match fs::symlink_metadata(&swap_dir) {
        Ok(meta) if meta.is_dir() => {
            if pending_swap(data_dir)? {
                return Err(BackupError::SwapPending);
            }
            // `pending_swap` devolveu `Ok(false)`: a pasta de preparo está órfã, sem marcador. Sobra de
            // um preparo que caiu antes do marcador não é um pedido válido.
            fs::remove_dir_all(&swap_dir).map_err(|_| BackupError::SwapApplyFailed)?;
        }
        Ok(_) => return Err(BackupError::SwapApplyFailed),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(_) => return Err(BackupError::SwapApplyFailed),
    }
    make_private_dir(&swap_dir).map_err(|_| BackupError::SwapApplyFailed)?;
    let staging = SwapStaging::new(swap_dir.clone());
    let target = swap_dir.join(SWAP_RESTORED);
    let (report, accepted, descends) =
        restore_to_inner(destination, open_store, key, &target, id, Some(&state_path)).await?;
    let target_meta = fs::symlink_metadata(&target).map_err(|_| BackupError::SwapApplyFailed)?;
    if !target_meta.is_dir() {
        return Err(BackupError::SwapApplyFailed);
    }
    let db_sha256 = match validate_restored_database(&target.join(COPY_FILE)).await {
        Ok(hash) => hash,
        Err(error) => {
            staging.discard_with_retry().await;
            return Err(error);
        }
    };
    let restored_id = Hash32(report.id.hash);
    let (expected_state, state_after) = match accepted {
        None => (None, Some(restored_id)),
        Some(state) if descends => (Some(state.last_accepted), Some(restored_id)),
        Some(state) => (Some(state.last_accepted), None),
    };
    let marker = SwapMarker {
        version: MARKER_VERSION,
        destination: destination_id,
        restored_id,
        db_sha256,
        db_path: db_path_text,
        expected_state,
        state_after,
        asset_attachments: folder_digest(&target.join("asset_attachments"))?,
        thesis_attachments: folder_digest(&target.join("thesis_attachments"))?,
    };
    if let Err(error) = before_commit() {
        staging.discard_with_retry().await;
        return Err(error);
    }
    write_marker(&marker_path, &marker)?;
    staging.keep();
    Ok(report)
}

/// Remove sobra pós-commit da pasta de preparo (marcador já não existe). Nunca segue link.
fn cleanup_orphan_swap_dir(swap_dir: &Path) {
    if let Ok(meta) = fs::symlink_metadata(swap_dir) {
        if meta.is_dir() {
            let _ = fs::remove_dir_all(swap_dir);
        }
    }
}

/// Plano da troca calculado pela 1ª fase, só-leitura: `apply_pending_swap` executa logo depois,
/// sob a mesma trava, e `verify_pending_swap` só confere. `staged_db_ready` diz se o banco
/// restaurado ainda está em `restored/` (`true`) ou se numa retomada já foi para o lugar e o
/// hash do banco vivo confere (`false`).
struct SwapPlan {
    save_state: Option<Hash32>,
    staged_db_ready: bool,
    asset_action: FolderAction,
    thesis_action: FolderAction,
    restored: PathBuf,
    old: PathBuf,
    state_path: PathBuf,
}

/// 1ª fase só-leitura de `apply_pending_swap`: confere o `db_path`, o estado, o hash do banco
/// preparado (ou do vivo, numa retomada), as formas dos sidecars e os digests/planejamento das
/// pastas de anexos sem tocar no disco vivo nem criar `old/`.
fn plan_swap(
    data_dir: &Path,
    db_path: &Path,
    swap_dir: &Path,
    marker: &SwapMarker,
) -> Result<SwapPlan, BackupError> {
    let real_db = resolve_path(db_path);
    if real_db.starts_with(resolve_path(swap_dir)) || real_db.to_str() != Some(marker.db_path.as_str()) {
        return Err(BackupError::SwapApplyFailed);
    }
    let state_path = state_path_for(data_dir, &marker.destination);
    check_state_folder(&state_path)?;
    // o estado é lido antes de tocar no banco vivo: arquivo corrompido recusa sem trocar nada
    let current = DeviceState::load(&state_path).map_err(|_| BackupError::StateUnreadable)?;
    let save_state = match marker.state_after {
        Some(target) => match current {
            None => Some(target),
            Some(state) if state.last_accepted == target => None,
            Some(state) if Some(state.last_accepted) == marker.expected_state => Some(target),
            // o estado avançou depois do preparo: não regride nem sobrescreve
            Some(_) => None,
        },
        None => None,
    };
    let restored = swap_dir.join(SWAP_RESTORED);
    let restored_meta = fs::symlink_metadata(&restored).map_err(|_| BackupError::SwapApplyFailed)?;
    if !restored_meta.is_dir() {
        return Err(BackupError::SwapApplyFailed);
    }
    let old = swap_dir.join(SWAP_OLD);

    // `old/` é a cópia antiga que o apply cria/usaria; na checagem só-leitura ela não pode ser
    // link/arquivo (a mesma recusa de `ensure_old_dir`), e não é criada aqui.
    check_old_dir(&old)?;

    let staged_db = restored.join(COPY_FILE);
    let staged_db_meta = match fs::symlink_metadata(&staged_db) {
        Ok(meta) => Some(meta),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(_) => return Err(BackupError::SwapApplyFailed),
    };
    let staged_db_ready = match staged_db_meta {
        Some(meta) => {
            if !meta.is_file() || sha256_file(&staged_db)? != marker.db_sha256 {
                return Err(BackupError::SwapApplyFailed);
            }
            true
        }
        None => {
            if !path_exists(db_path)? || sha256_file(db_path)? != marker.db_sha256 {
                return Err(BackupError::SwapApplyFailed);
            }
            false
        }
    };
    // a retomada (`staged_db_ready=false`) também confere a forma dos sidecars: um link/pasta ao
    // lado do vivo tem de ser recusado antes de `old/` ser criado, como no caminho normal.
    check_sidecar_shapes(db_path)?;
    let asset_action = plan_folder("asset_attachments", marker.asset_attachments, &restored, data_dir, &old)?;
    let thesis_action = plan_folder("thesis_attachments", marker.thesis_attachments, &restored, data_dir, &old)?;
    Ok(SwapPlan { save_state, staged_db_ready, asset_action, thesis_action, restored, old, state_path })
}

/// Aplica, na abertura do app, a troca pedida pelo marcador. `Ok(None)` sem marcador; `Ok(Some)`
/// com a troca concluída; erro deixa o marcador e as cópias antigas para a próxima abertura
/// (passos idempotentes) — nenhum passo destrutivo roda antes de validar o estado, os caminhos
/// e o SHA-256 do banco validado. Deve ser chamado antes de qualquer conexão abrir o banco.
pub(crate) fn apply_pending_swap(data_dir: &Path, db_path: &Path) -> Result<Option<SwapApplied>, BackupError> {
    let Some((swap_dir, marker)) = load_pending_marker(data_dir)? else {
        // pasta órfã sem marcador (ou troca já consumida): limpa a sobra
        cleanup_orphan_swap_dir(&data_dir.join(SWAP_DIR));
        return Ok(None);
    };
    let marker_path = swap_dir.join(SWAP_MARKER);
    let _busy = BusyGuard::acquire(data_dir)?;
    let SwapPlan { save_state, staged_db_ready, asset_action, thesis_action, restored, old, state_path } =
        plan_swap(data_dir, db_path, &swap_dir, &marker)?;
    ensure_old_dir(&old)?;

    // 2ª fase: banco — preserva o vivo (e os sidecars) em old/ uma vez e põe o restaurado validado
    if staged_db_ready {
        let old_db = old.join(OLD_DB_NAME);
        if !path_exists(&old_db)? && path_exists(db_path)? {
            move_file(db_path, &old_db)?;
        }
    }
    // Na retomada o banco restaurado já está no lugar, mas um sidecar inesperado ao lado do
    // vivo também sai para old/ (a forma já foi conferida em plan_swap).
    preserve_sidecars(db_path, &old)?;
    if staged_db_ready {
        let staged_db = restored.join(COPY_FILE);
        move_file(&staged_db, db_path)?;
    }

    // 3ª fase: anexos — backup é a verdade; pasta que o backup não tem sai para old/
    let folders = [("asset_attachments", asset_action), ("thesis_attachments", thesis_action)];
    for (folder, action) in folders {
        let staged = restored.join(folder);
        let live = data_dir.join(folder);
        let old_folder = old.join(folder);
        match action {
            FolderAction::MoveStaged => {
                if !path_exists(&old_folder)? && path_exists(&live)? {
                    move_dir(&live, &old_folder)?;
                }
                move_dir(&staged, &live)?;
            }
            FolderAction::AlreadyPlaced => {}
            FolderAction::RemoveLive => move_dir(&live, &old_folder)?,
            FolderAction::Nothing => {}
        }
    }

    // B3: o estado vai para a versão restaurada só agora, com a troca concluída (e sob a trava)
    if let Some(target) = save_state {
        DeviceState { key_epoch: 0, last_accepted: target }
            .save(&state_path)
            .map_err(|_| BackupError::SwapApplyFailed)?;
    }

    // commit: remove o marcador e só então apaga as cópias antigas e o preparo
    match fs::remove_file(&marker_path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(_) => return Err(BackupError::SwapApplyFailed),
    }
    let _ = remove_dir_if_exists(&restored);
    let _ = remove_dir_if_exists(&old);
    cleanup_orphan_swap_dir(&swap_dir);
    Ok(Some(SwapApplied { restored_id: marker.restored_id }))
}
