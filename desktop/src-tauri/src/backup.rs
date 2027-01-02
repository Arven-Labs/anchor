// Fase 16 — Backup do Workspace (ideia registrada na Sessão 96, ver PHASE.md). Export/import
// estruturado (JSON) de todo o schema SQLite via introspecção (`sqlite_master`/`PRAGMA
// table_info`), em vez de código específico por entidade — o schema já tem mais de 55 tabelas
// (`entity/`) e cresce a cada fase nova, então uma implementação genérica cobre qualquer tabela
// presente ou futura sem precisar ser tocada de novo. Anexos (Fase 15): o export lê pelo
// `StorageProvider` só os que o banco cita (P60), e o restore usa `stage_import`/`publish_import`.
use std::collections::{BTreeMap, BTreeSet};

use base64::{engine::general_purpose::STANDARD as B64, Engine};
use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, Statement, TransactionTrait};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as Json};

use crate::error::AppError;
use crate::storage::{
    has_component_invalid_on_windows, has_component_too_long_for_this_platform,
    is_attachment_file_path, validate_relative_path, StorageProvider, ATTACHMENT_FOLDERS,
};

pub const FORMAT_VERSION: u32 = 1;

#[derive(Serialize, Deserialize)]
pub struct BackupSnapshot {
    pub format_version: u32,
    pub schema_version: String,
    pub created_at: String,
    pub tables: BTreeMap<String, Vec<Map<String, Json>>>,
    pub attachments: Vec<(String, String)>, // (relative_path, base64 content)
    /// Só no export: caminhos que o banco cita e que não viraram anexo no arquivo. Não é
    /// gravado no arquivo.
    #[serde(skip)]
    pub attachments_missing: usize,
}

#[derive(Debug, Serialize)]
pub struct BackupSummary {
    pub table_count: usize,
    pub row_count: usize,
    pub attachment_count: usize,
    /// Só no restore: anexos bem formados, mas fora das pastas de anexo, que foram ignorados.
    pub attachments_skipped: usize,
    /// Só no restore, só no Windows: anexos de `pasta/id/nome` ignorados porque o nome (ou o
    /// `id`) é um que o Windows não grava como está. A linha do banco deles fica sem arquivo.
    pub attachments_skipped_names: usize,
    /// Só no export: caminhos citados pelo banco que não viraram anexo no arquivo, por não haver
    /// arquivo ali ou por o caminho não ser `pasta/id/nome` (P60).
    pub attachments_missing: usize,
}

pub fn summarize(snapshot: &BackupSnapshot) -> BackupSummary {
    BackupSummary {
        table_count: snapshot.tables.len(),
        row_count: snapshot.tables.values().map(Vec::len).sum(),
        attachment_count: snapshot.attachments.len(),
        attachments_skipped: 0,
        attachments_skipped_names: 0,
        attachments_missing: snapshot.attachments_missing,
    }
}

// SQLite affinity, derivada do tipo declarado (`PRAGMA table_info`), decide como cada valor é
// lido/escrito. Esta é a lista completa de tipos que os helpers de `sea_orm_migration::schema`
// realmente geram neste projeto (conferido em `migration/src/*.rs`): integer/pk_auto/
// big_integer -> INTEGER, string/text -> TEXT, double -> REAL, boolean -> nenhuma palavra-chave
// reconhecida (afinidade NUMERIC do SQLite), mas como todo valor booleano gravado é sempre 0/1,
// tratar o fallback NUMERIC como Integer funciona pra tudo que existe hoje.
#[derive(Clone, Copy)]
pub(crate) enum Affinity {
    Integer,
    Real,
    Text,
    Blob,
}

fn affinity_of(decl_type: &str) -> Affinity {
    let t = decl_type.to_uppercase();
    if t.contains("CHAR") || t.contains("CLOB") || t.contains("TEXT") {
        Affinity::Text
    } else if t.contains("BLOB") {
        Affinity::Blob
    } else if t.contains("REAL") || t.contains("FLOA") || t.contains("DOUB") {
        Affinity::Real
    } else {
        Affinity::Integer
    }
}

pub(crate) struct ColumnDef {
    pub(crate) name: String,
    pub(crate) affinity: Affinity,
}

async fn list_tables(conn: &impl ConnectionTrait) -> Result<Vec<String>, AppError> {
    let rows = conn
        .query_all_raw(Statement::from_string(
            DbBackend::Sqlite,
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'"
                .to_owned(),
        ))
        .await?;
    rows.into_iter()
        .map(|r| r.try_get_by::<String, _>("name").map_err(AppError::from))
        .collect()
}

pub(crate) async fn table_columns(
    conn: &impl ConnectionTrait,
    table: &str,
) -> Result<Vec<ColumnDef>, AppError> {
    let rows = conn
        .query_all_raw(Statement::from_string(
            DbBackend::Sqlite,
            format!("PRAGMA table_info(\"{table}\")"),
        ))
        .await?;
    rows.into_iter()
        .map(|r| {
            let name: String = r.try_get_by("name")?;
            let decl_type: String = r.try_get_by("type")?;
            Ok(ColumnDef { affinity: affinity_of(&decl_type), name })
        })
        .collect::<Result<Vec<_>, sea_orm::DbErr>>()
        .map_err(AppError::from)
}

pub(crate) fn row_to_json(
    row: &sea_orm::QueryResult,
    columns: &[ColumnDef],
) -> Result<Map<String, Json>, AppError> {
    let mut out = Map::with_capacity(columns.len());
    for col in columns {
        let value = match col.affinity {
            Affinity::Integer => row
                .try_get_by::<Option<i64>, _>(col.name.as_str())?
                .map(Json::from)
                .unwrap_or(Json::Null),
            Affinity::Real => row
                .try_get_by::<Option<f64>, _>(col.name.as_str())?
                .map(Json::from)
                .unwrap_or(Json::Null),
            Affinity::Text => row
                .try_get_by::<Option<String>, _>(col.name.as_str())?
                .map(Json::from)
                .unwrap_or(Json::Null),
            Affinity::Blob => row
                .try_get_by::<Option<Vec<u8>>, _>(col.name.as_str())?
                .map(|bytes| Json::from(B64.encode(bytes)))
                .unwrap_or(Json::Null),
        };
        out.insert(col.name.clone(), value);
    }
    Ok(out)
}

pub(crate) fn json_to_sea_value(value: &Json, affinity: Affinity) -> Result<sea_orm::Value, AppError> {
    if value.is_null() {
        return Ok(match affinity {
            Affinity::Integer => sea_orm::Value::BigInt(None),
            Affinity::Real => sea_orm::Value::Double(None),
            Affinity::Text => sea_orm::Value::String(None),
            Affinity::Blob => sea_orm::Value::Bytes(None),
        });
    }
    match affinity {
        Affinity::Integer => value
            .as_i64()
            .map(|v| v.into())
            .ok_or_else(|| AppError::InvalidInput(format!("expected integer, got {value}"))),
        Affinity::Real => value
            .as_f64()
            .map(|v| v.into())
            .ok_or_else(|| AppError::InvalidInput(format!("expected number, got {value}"))),
        Affinity::Text => value
            .as_str()
            .map(|v| v.to_owned().into())
            .ok_or_else(|| AppError::InvalidInput(format!("expected string, got {value}"))),
        Affinity::Blob => {
            let s = value
                .as_str()
                .ok_or_else(|| AppError::InvalidInput(format!("expected base64 string, got {value}")))?;
            let bytes = B64
                .decode(s)
                .map_err(|e| AppError::InvalidInput(format!("invalid base64 blob: {e}")))?;
            Ok(bytes.into())
        }
    }
}

async fn current_schema_version(conn: &impl ConnectionTrait) -> Result<String, AppError> {
    let row = conn
        .query_one_raw(Statement::from_string(
            DbBackend::Sqlite,
            "SELECT version FROM seaql_migrations ORDER BY version DESC LIMIT 1".to_owned(),
        ))
        .await?;
    match row {
        Some(r) => Ok(r.try_get_by::<String, _>("version")?),
        None => Ok(String::new()),
    }
}

pub async fn export_snapshot(
    db: &DatabaseConnection,
    provider: &dyn StorageProvider,
) -> Result<BackupSnapshot, AppError> {
    let tables = list_tables(db).await?;
    let mut out = BTreeMap::new();
    for table in &tables {
        let columns = table_columns(db, table).await?;
        let rows = db
            .query_all_raw(Statement::from_string(
                DbBackend::Sqlite,
                format!("SELECT * FROM \"{table}\""),
            ))
            .await?;
        let table_rows = rows
            .iter()
            .map(|r| row_to_json(r, &columns))
            .collect::<Result<Vec<_>, _>>()?;
        out.insert(table.clone(), table_rows);
    }

    // Os caminhos saem das mesmas linhas que vão para o arquivo.
    let (attachments, attachments_missing) = read_cited_attachments(&out, provider)?;

    Ok(BackupSnapshot {
        format_version: FORMAT_VERSION,
        schema_version: current_schema_version(db).await?,
        created_at: chrono::Utc::now().to_rfc3339(),
        tables: out,
        attachments,
        attachments_missing,
    })
}

/// Lê os anexos pelos caminhos que o banco cita, e não pelo que há nas pastas (P60): o restore
/// não apaga arquivo, e o anexo de um Workspace removido sairia junto no próximo backup. As
/// tabelas de anexo têm o nome das pastas (um teste de fluxo prende isso ao schema). Devolve
/// também quantos caminhos citados não viraram anexo.
fn read_cited_attachments(
    tables: &BTreeMap<String, Vec<Map<String, Json>>>,
    provider: &dyn StorageProvider,
) -> Result<(Vec<(String, String)>, usize), AppError> {
    use std::io::ErrorKind;

    let cited: BTreeSet<&str> = ATTACHMENT_FOLDERS
        .iter()
        .filter_map(|table| tables.get(*table))
        .flatten()
        .filter_map(|row| row.get("stored_relative_path")?.as_str())
        .collect();

    let mut attachments = Vec::new();
    let mut missing = 0;
    for path in cited {
        // O caminho vem de uma linha, que um restore pode ter trazido de um arquivo forjado.
        if validate_relative_path(path).is_err() || !is_attachment_file_path(path) {
            missing += 1;
            continue;
        }
        match provider.read(path) {
            Ok(bytes) => attachments.push((path.to_owned(), B64.encode(bytes))),
            // Só o que quer dizer "não há arquivo aí". `InvalidFilename` é, entre outros, o
            // anexo com `?` que um restore no Windows deixou sem arquivo (P42). Qualquer outro
            // erro (permissão, disco) é "não consegui olhar", e o export falha.
            Err(AppError::Io(err))
                if matches!(
                    err.kind(),
                    ErrorKind::NotFound
                        | ErrorKind::NotADirectory
                        | ErrorKind::IsADirectory
                        | ErrorKind::InvalidFilename | ErrorKind::PermissionDenied
                ) =>
            {
                missing += 1
            }
            Err(err) => return Err(err),
        }
    }
    Ok((attachments, missing))
}

/// O trinco que serializa os restores: uma 2ª restauração enquanto outra roda é recusada, e o
/// `Drop` solta a trava mesmo se a tarefa for cancelada ou der erro. Mora aqui, mas o `static`
/// que ele segura fica no comando (`commands/backup.rs`): os testes de `import_snapshot` rodam
/// em paralelo e uma trava global os faria se recusarem. Padrão de `CollectorGuard`
/// (`collection.rs`), copiado e não importado (domínios diferentes).
pub struct RestoreGuard<'a>(&'a std::sync::atomic::AtomicBool);

impl<'a> RestoreGuard<'a> {
    pub fn acquire(lock: &'a std::sync::atomic::AtomicBool) -> Result<Self, AppError> {
        if lock.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return Err(AppError::RestoreBusy);
        }
        Ok(RestoreGuard(lock))
    }
}

impl Drop for RestoreGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Roda `work` com a trava do restore presa do começo ao fim.
pub async fn while_restoring<T>(
    lock: &std::sync::atomic::AtomicBool,
    work: impl std::future::Future<Output = Result<T, AppError>>,
) -> Result<T, AppError> {
    let _restoring = RestoreGuard::acquire(lock)?;
    work.await
}

/// O que `prepare_attachments` devolve. Os dois tipos de ignorado são contados à parte: o que
/// não é anexo (o `anchor.db` de backups antigos) é inofensivo, e o anexo de nome inválido é
/// perda de dado que a pessoa precisa saber.
#[derive(Debug)]
struct PreparedAttachments {
    files: Vec<(String, Vec<u8>)>,
    skipped: usize,
    skipped_names: usize,
}

/// Confere os anexos do arquivo (não confiável) ANTES de tocar o banco: devolve o que será
/// gravado e quantos foram ignorados. `windows_rules` liga a regra de nomes do Windows (P42):
/// só `import_snapshot` escolhe o valor (`cfg!(windows)`), o resto é testável em qualquer
/// sistema. Um anexo `pasta/id/nome` com um componente que o Windows não grava como está
/// (`:`, `?`, ponto no fim, `NUL`...) é ignorado e contado, sem decodificar o base64; isso vem
/// ANTES da checagem de nome longo, que continua recusando o arquivo inteiro.
fn prepare_attachments(
    attachments: Vec<(String, String)>,
    windows_rules: bool,
) -> Result<PreparedAttachments, AppError> {
    let mut prepared = PreparedAttachments { files: Vec::new(), skipped: 0, skipped_names: 0 };
    for (path, b64) in attachments {
        validate_relative_path(&path)?;
        if !is_attachment_file_path(&path) {
            prepared.skipped += 1;
            continue;
        }
        if windows_rules && has_component_invalid_on_windows(&path) {
            prepared.skipped_names += 1;
            continue;
        }
        if has_component_too_long_for_this_platform(&path) {
            return Err(AppError::InvalidInput(
                "an attachment in this backup has a name too long for this system; nothing was restored"
                    .to_owned(),
            ));
        }
        let bytes = B64
            .decode(&b64)
            .map_err(|e| AppError::InvalidInput(format!("invalid base64 in an attachment: {e}")))?;
        prepared.files.push((path, bytes));
    }
    Ok(prepared)
}

fn check_schema_version(backup: &str, current: String) -> Result<(), AppError> {
    if backup == current {
        return Ok(());
    }
    Err(AppError::InvalidInput(format!(
        "backup was made with schema version '{backup}', but this Anchor install is on '{current}' — \
         update/downgrade Anchor to a matching version before restoring"
    )))
}

// Restaura dentro de uma única transação. `PRAGMA defer_foreign_keys = ON` (diferente de
// `PRAGMA foreign_keys`, que não pode mudar dentro de uma transação em aberto) adia a checagem
// de toda constraint de FK pro momento do commit — dá pra apagar+inserir todas as tabelas em
// qualquer ordem sem violar constraint no meio do caminho, e o `commit()` falha sozinho (com
// rollback automático) se alguma referência ficar quebrada no fim.
//
// O arquivo não é confiável. A garantia é que cada chave de `tables` é uma tabela que o banco
// já tem (P39) e que cada anexo tem caminho relativo bem formado, e os que serão gravados
// (`pasta/id/nome`) têm base64 válido (o dos ignorados não é decodificado), tudo conferido antes
// de tocar o banco (P40); o conteúdo das linhas e o estado de `seaql_migrations`/
// `app_modules` não são validados aqui. Um `stored_relative_path` forjado numa linha restaurada
// é barrado depois, em `LocalFSProvider::resolve`, só quando sai das pastas de anexo: a regra
// de nomes do Windows (P42) NÃO vale ali, então no Windows `read`, `delete` e `local_path` de
// uma linha forjada ainda alcançam um stream (`x:y`) ou um apelido (`x.`) dentro da mesma pasta.
pub async fn import_snapshot(
    db: &DatabaseConnection,
    provider: &dyn StorageProvider,
    snapshot: BackupSnapshot,
) -> Result<BackupSummary, AppError> {
    if snapshot.format_version != FORMAT_VERSION {
        return Err(AppError::InvalidInput(format!(
            "unsupported backup format_version {} (expected {FORMAT_VERSION})",
            snapshot.format_version
        )));
    }

    // Os anexos vêm do arquivo (não confiável) e o `commit` não tem volta. Por isso o caminho de
    // cada um e o base64 são conferidos agora, antes de tocar o banco: caminho mal formado (sai
    // da base, vazio, barra no fim), base64 inválido ou, nos que serão gravados, nome acima do
    // limite da plataforma recusa o arquivo inteiro (P40). O que é bem formado mas não é
    // `pasta/id/nome` nas duas pastas de anexo (o `anchor.db` vivo mora na mesma base, e
    // backups antigos o levaram junto) é ignorado e contado, não recusado. No Windows, anexos
    // com nome que ele não grava como está (`:`, `?`, ponto no fim...) também são ignorados e
    // contados (P42). O que o disco ainda pode recusar (disco cheio, colisão com o que já
    // existe, um limite de nome diferente do que a checagem supõe: eCryptfs aceita bem menos)
    // é descoberto no preparo (`stage_import`), também antes do banco (menos o que só a publicação
    // vê: com a pasta de anexos em outro volume, o disco cheio do destino aparece depois).
    let PreparedAttachments { files: attachments, skipped: attachments_skipped, skipped_names } =
        prepare_attachments(snapshot.attachments, cfg!(windows))?;

    // Versão e tabelas antes de preparar os anexos: um arquivo que vai ser recusado por isso não
    // toca o disco (P43). A versão é relida dentro da transação: outra instância do app pode
    // migrar o banco enquanto os anexos são gravados.
    check_schema_version(&snapshot.schema_version, current_schema_version(db).await?)?;

    // Nome de tabela não vira parâmetro (`?`) em SQL, então as chaves do arquivo, que é
    // texto não confiável, só entram em `DELETE`/`INSERT`/`PRAGMA` se forem tabelas deste banco.
    // Tudo é conferido antes do primeiro `DELETE`. A chave não é ecoada no erro (pode ser lixo
    // enorme ou carregar SQL).
    let known: std::collections::HashSet<String> = list_tables(db).await?.into_iter().collect();
    let unknown = snapshot.tables.keys().filter(|t| !known.contains(*t)).count();
    if unknown > 0 {
        return Err(AppError::InvalidInput(format!(
            "backup refers to {unknown} unknown table(s) that this Anchor install does not have; \
             the file may be corrupted or tampered with, nothing was restored"
        )));
    }

    // Antes do `begin`: toda falha de gravação (disco cheio, nome, colisão) acontece aqui, com o
    // banco intacto, e não segura uma conexão do pool durante o I/O. Se qualquer `?` abaixo
    // sair antes da publicação, o `Drop` do `StagedImport` apaga o preparo.
    let attachment_count = attachments.len();
    let staged = provider.stage_import(attachments)?;

    let txn = db.begin().await?;
    check_schema_version(&snapshot.schema_version, current_schema_version(&txn).await?)?;
    txn.execute_unprepared("PRAGMA defer_foreign_keys = ON").await?;

    // Duas fases: primeiro apaga TODAS as tabelas, depois insere. O sqlx liga as FKs do
    // SQLite por padrão, e `ON DELETE CASCADE` age na hora (o `defer_foreign_keys` só adia a
    // checagem de violação, não o cascade). Apagando e inserindo tabela por tabela, o `DELETE`
    // de uma tabela "mãe" que vem depois na ordem alfabética (ex.: `workspace`) apagava as
    // linhas filhas já restauradas (`bank_accounts`, `borrowers`...), e o backup voltava
    // incompleto sem dar erro. Com tudo apagado antes, nenhum cascade atinge linha restaurada.
    for table in snapshot.tables.keys() {
        txn.execute_unprepared(&format!("DELETE FROM \"{table}\""))
            .await?;
    }

    for (table, rows) in &snapshot.tables {
        if rows.is_empty() {
            continue;
        }

        let columns = table_columns(&txn, table).await?;
        for row in rows {
            let mut values = Vec::with_capacity(columns.len());
            for col in &columns {
                let json_value = row.get(&col.name).unwrap_or(&Json::Null);
                values.push(json_to_sea_value(json_value, col.affinity)?);
            }
            let column_list = columns
                .iter()
                .map(|c| format!("\"{}\"", c.name))
                .collect::<Vec<_>>()
                .join(", ");
            let placeholders = vec!["?"; columns.len()].join(", ");
            let sql = format!("INSERT INTO \"{table}\" ({column_list}) VALUES ({placeholders})");
            txn.execute_raw(Statement::from_sql_and_values(DbBackend::Sqlite, &sql, values))
                .await?;
        }
    }

    txn.commit().await?;

    // O banco já foi trocado: o que sobra é a publicação falhar. O preparo provou só que a
    // pasta de preparo aceita os arquivos, não que cada pasta de destino aceita (permissão da
    // pasta, arquivo aberto em outro programa no Windows, outra instância do app, pasta de
    // anexo apagada no meio). O erro diz que o banco foi restaurado, e repetir o restore com
    // o mesmo arquivo conserta quando a causa some (os anexos que entraram são sobrescritos
    // com o mesmo conteúdo).
    provider.publish_import(staged).map_err(|err| {
        AppError::RestoreIncomplete(format!(
            "the database was restored, but {} attachment(s) could not be moved into place \
             (first error: {}); fix what the error says (for example an attachment open in \
             another program, or folder permissions) and restore the same backup again",
            err.failed, err.first
        ))
    })?;

    Ok(BackupSummary {
        table_count: snapshot.tables.len(),
        row_count: snapshot.tables.values().map(Vec::len).sum(),
        attachment_count,
        attachments_skipped,
        attachments_skipped_names: skipped_names,
        attachments_missing: 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::{LocalFSProvider, PublishError, StagedImport};
    use rand::rngs::OsRng;
    use rand::RngCore;

    async fn memory_db_with_schema_version(version: &str) -> DatabaseConnection {
        let db = sea_orm::Database::connect("sqlite::memory:").await.unwrap();
        db.execute_unprepared("CREATE TABLE seaql_migrations (version TEXT PRIMARY KEY)")
            .await
            .unwrap();
        db.execute_unprepared(&format!(
            "INSERT INTO seaql_migrations (version) VALUES ('{version}')"
        ))
        .await
        .unwrap();
        db
    }

    fn temp_provider() -> (LocalFSProvider, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("anchor_backup_test_{:08x}", OsRng.next_u32()));
        (LocalFSProvider::new(dir.clone()), dir)
    }

    async fn create_attachment_tables(db: &DatabaseConnection) {
        for table in ["asset_attachments", "thesis_attachments"] {
            db.execute_unprepared(&format!(
                "CREATE TABLE {table} (id INTEGER PRIMARY KEY, stored_relative_path TEXT NOT NULL)"
            ))
            .await
            .unwrap();
        }
    }

    async fn cite(db: &DatabaseConnection, table: &str, path: &str) {
        db.execute_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            format!("INSERT INTO {table} (stored_relative_path) VALUES (?)"),
            [path.into()],
        ))
        .await
        .unwrap();
    }

    async fn db_citing(asset: &[&str], thesis: &[&str]) -> DatabaseConnection {
        let db = memory_db_with_schema_version("v1").await;
        create_attachment_tables(&db).await;
        for path in asset {
            cite(&db, "asset_attachments", path).await;
        }
        for path in thesis {
            cite(&db, "thesis_attachments", path).await;
        }
        db
    }

    /// Os caminhos que foram para o arquivo e o número de citados que não foram achados.
    async fn exported(db: &DatabaseConnection, provider: &LocalFSProvider) -> (Vec<String>, usize) {
        let snapshot = export_snapshot(db, provider).await.unwrap();
        let missing = summarize(&snapshot).attachments_missing;
        let mut paths: Vec<String> = snapshot.attachments.into_iter().map(|(path, _)| path).collect();
        paths.sort();
        (paths, missing)
    }

    // O mesmo tipo lê o arquivo no restore: a contagem do export não pode passar a ser exigida
    // dos backups já feitos, nem gravada nos novos.
    #[test]
    fn the_file_format_has_the_same_five_keys_as_before() {
        let old = r#"{"format_version":1,"schema_version":"v1","created_at":"","tables":{},"attachments":[]}"#;

        let snapshot: BackupSnapshot = serde_json::from_str(old).unwrap();

        let written = serde_json::to_value(&snapshot).unwrap();
        let mut keys: Vec<&String> = written.as_object().unwrap().keys().collect();
        keys.sort();
        assert_eq!(keys, ["attachments", "created_at", "format_version", "schema_version", "tables"]);
    }

    // P60: o que o banco não cita (sobra de um restore, de um Workspace removido) não sai daqui.
    #[tokio::test]
    async fn only_the_files_the_database_cites_are_exported() {
        let (provider, dir) = temp_provider();
        for path in [
            "asset_attachments/1/nota.pdf",
            "asset_attachments/9/velho.pdf",
            "thesis_attachments/9/velho.pdf",
            "thesis_attachments/2/tese.pdf",
        ] {
            provider.write(path, b"x").unwrap();
        }
        let db = db_citing(&["asset_attachments/1/nota.pdf"], &["thesis_attachments/2/tese.pdf"]).await;

        let result = exported(&db, &provider).await;

        std::fs::remove_dir_all(&dir).ok();
        let expected = ["asset_attachments/1/nota.pdf", "thesis_attachments/2/tese.pdf"];
        assert_eq!(result, (expected.map(str::to_owned).to_vec(), 0));
    }

    #[tokio::test]
    async fn an_attachment_removed_by_a_restore_does_not_come_back_in_the_next_export() {
        let source = db_citing(&["asset_attachments/1/a.pdf"], &[]).await;
        let (source_provider, source_dir) = temp_provider();
        source_provider.write("asset_attachments/1/a.pdf", b"A").unwrap();
        let snapshot = export_snapshot(&source, &source_provider).await.unwrap();

        // O destino tinha outro anexo, de um Workspace que o arquivo não traz.
        let target = db_citing(&["asset_attachments/2/b.pdf"], &[]).await;
        let (target_provider, target_dir) = temp_provider();
        target_provider.write("asset_attachments/2/b.pdf", b"B").unwrap();
        import_snapshot(&target, &target_provider, snapshot).await.unwrap();
        assert!(target_dir.join("asset_attachments/2/b.pdf").exists(), "premissa: ficou no disco");

        let result = exported(&target, &target_provider).await;

        std::fs::remove_dir_all(&source_dir).ok();
        std::fs::remove_dir_all(&target_dir).ok();
        assert_eq!(result, (vec!["asset_attachments/1/a.pdf".to_owned()], 0));
    }

    #[tokio::test]
    async fn a_cited_file_that_does_not_exist_is_counted_as_missing() {
        let (provider, dir) = temp_provider();
        provider.write("asset_attachments/1/a.pdf", b"A").unwrap();
        let db = db_citing(&["asset_attachments/1/a.pdf", "asset_attachments/1/sumiu.pdf"], &[]).await;

        let result = exported(&db, &provider).await;

        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(result, (vec!["asset_attachments/1/a.pdf".to_owned()], 1));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_broken_link_is_counted_as_missing() {
        let (provider, dir) = temp_provider();
        std::fs::create_dir_all(dir.join("asset_attachments/1")).unwrap();
        std::os::unix::fs::symlink("/nonexistent/x.pdf", dir.join("asset_attachments/1/x.pdf"))
            .unwrap();
        let db = db_citing(&["asset_attachments/1/x.pdf"], &[]).await;

        let result = exported(&db, &provider).await;

        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(result, (vec![], 1));
    }

    #[tokio::test]
    async fn a_file_where_the_folder_should_be_is_counted_as_missing() {
        let (provider, dir) = temp_provider();
        std::fs::create_dir_all(dir.join("asset_attachments")).unwrap();
        std::fs::write(dir.join("asset_attachments/2"), b"not a folder").unwrap();
        let db = db_citing(&["asset_attachments/2/x.pdf"], &[]).await;

        let result = exported(&db, &provider).await;

        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(result, (vec![], 1));
    }

    // Só no Unix: no Windows abrir uma pasta como arquivo dá `PermissionDenied`.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_folder_where_the_file_should_be_is_counted_as_missing() {
        let (provider, dir) = temp_provider();
        provider.write("asset_attachments/1/x.pdf/inner.pdf", b"x").unwrap();
        let db = db_citing(&["asset_attachments/1/x.pdf"], &[]).await;

        let result = exported(&db, &provider).await;

        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(result, (vec![], 1));
    }

    #[tokio::test]
    async fn a_name_too_long_for_the_disk_is_counted_as_missing() {
        let (provider, dir) = temp_provider();
        std::fs::create_dir_all(dir.join("asset_attachments/1")).unwrap();
        let path = format!("asset_attachments/1/{}.pdf", "n".repeat(300));
        let db = db_citing(&[&path], &[]).await;

        let result = exported(&db, &provider).await;

        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(result, (vec![], 1));
    }

    // Os arquivos existem de propósito. Os dois últimos passam por `is_attachment_file_path` e só
    // `validate_relative_path` os segura: sem ela o provider recusaria com erro, e o export
    // passaria a falhar.
    #[tokio::test]
    async fn a_cited_path_that_is_not_folder_id_name_is_never_read() {
        let (provider, dir) = temp_provider();
        std::fs::create_dir_all(dir.join("asset_attachments/1/sub")).unwrap();
        std::fs::write(dir.join("anchor.db"), b"live database").unwrap();
        std::fs::write(dir.join("asset_attachments/solto.pdf"), b"x").unwrap();
        std::fs::write(dir.join("asset_attachments/1/sub/a.pdf"), b"x").unwrap();
        std::fs::write(dir.join("asset_attachments/1/a.pdf"), b"x").unwrap();
        let outside = dir.with_extension("fora.txt");
        std::fs::write(&outside, b"outside").unwrap();
        let escape = format!("../{}", outside.file_name().unwrap().to_str().unwrap());
        let db = db_citing(
            &[
                "anchor.db",
                &escape,
                "asset_attachments/solto.pdf",
                "asset_attachments/1/sub/a.pdf",
                "asset_attachments/../anchor.db",
                "asset_attachments/1/a.pdf/",
            ],
            &[],
        )
        .await;

        let result = exported(&db, &provider).await;

        std::fs::remove_dir_all(&dir).ok();
        std::fs::remove_file(&outside).ok();
        assert_eq!(result, (vec![], 6));
    }

    // Anexos das versões v0.1.x têm o nome original no disco.
    #[tokio::test]
    async fn an_old_style_name_goes_in_under_the_path_of_its_row() {
        let (provider, dir) = temp_provider();
        let path = "thesis_attachments/1/1_ab_Relatório ação (v2).pdf";
        provider.write(path, b"x").unwrap();
        let db = db_citing(&[], &[path]).await;

        let result = exported(&db, &provider).await;

        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(result, (vec![path.to_owned()], 0));
    }

    // "Não consegui olhar" não é "não está lá": o backup sairia incompleto com cara de sucesso.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_cited_file_that_cannot_be_read_fails_the_export() {
        use std::os::unix::fs::PermissionsExt;
        let (provider, dir) = temp_provider();
        provider.write("asset_attachments/1/a.pdf", b"A").unwrap();
        let file = dir.join("asset_attachments/1/a.pdf");
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).unwrap();
        assert!(std::fs::read(&file).is_err(), "premissa: o usuário do teste não é root");
        let db = db_citing(&["asset_attachments/1/a.pdf"], &[]).await;

        let result = export_snapshot(&db, &provider).await;

        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::remove_dir_all(&dir).ok();
        assert!(matches!(result, Err(AppError::Io(_))), "{:?}", result.err());
    }

    #[tokio::test]
    async fn a_file_cited_twice_is_exported_once() {
        let (provider, dir) = temp_provider();
        provider.write("asset_attachments/1/a.pdf", b"A").unwrap();
        let db = db_citing(&["asset_attachments/1/a.pdf", "asset_attachments/1/a.pdf"], &[]).await;

        let result = exported(&db, &provider).await;

        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(result, (vec!["asset_attachments/1/a.pdf".to_owned()], 0));
    }

    #[tokio::test]
    async fn round_trip_preserves_rows_nulls_and_respects_foreign_keys() {
        let db = memory_db_with_schema_version("v1").await;
        db.execute_unprepared(
            "CREATE TABLE parent (id INTEGER PRIMARY KEY, name TEXT, score REAL)",
        )
        .await
        .unwrap();
        db.execute_unprepared(
            "CREATE TABLE child (id INTEGER PRIMARY KEY, parent_id INTEGER, note TEXT, \
             FOREIGN KEY (parent_id) REFERENCES parent(id))",
        )
        .await
        .unwrap();
        db.execute_unprepared("INSERT INTO parent (id, name, score) VALUES (1, 'a', 1.5)")
            .await
            .unwrap();
        db.execute_unprepared("INSERT INTO parent (id, name, score) VALUES (2, NULL, NULL)")
            .await
            .unwrap();
        db.execute_unprepared("INSERT INTO child (id, parent_id, note) VALUES (10, 1, 'hi')")
            .await
            .unwrap();

        create_attachment_tables(&db).await;
        cite(&db, "asset_attachments", "asset_attachments/1/a.pdf").await;
        let (provider, dir) = temp_provider();
        provider.write("asset_attachments/1/a.pdf", b"pdf-bytes").unwrap();

        let snapshot = export_snapshot(&db, &provider).await.unwrap();
        let summary = summarize(&snapshot);
        // 3 linhas de app (2 parent + 1 child) + 1 linha de anexo + 1 linha de `seaql_migrations` —
        // a introspecção genérica cobre todas as tabelas do banco de propósito, ver comentário em
        // `import_snapshot`.
        assert_eq!(summary.row_count, 5);
        assert_eq!(summary.attachment_count, 1);

        // Simula um banco/provider destino vazios (mesmo schema/versão).
        let target_db = memory_db_with_schema_version("v1").await;
        target_db
            .execute_unprepared(
                "CREATE TABLE parent (id INTEGER PRIMARY KEY, name TEXT, score REAL)",
            )
            .await
            .unwrap();
        target_db
            .execute_unprepared(
                "CREATE TABLE child (id INTEGER PRIMARY KEY, parent_id INTEGER, note TEXT, \
                 FOREIGN KEY (parent_id) REFERENCES parent(id))",
            )
            .await
            .unwrap();
        create_attachment_tables(&target_db).await;
        let (target_provider, target_dir) = temp_provider();

        let restore_summary = import_snapshot(&target_db, &target_provider, snapshot)
            .await
            .unwrap();
        assert_eq!(restore_summary.row_count, 5);
        assert_eq!(restore_summary.attachment_count, 1);
        assert_eq!(
            target_provider.read("asset_attachments/1/a.pdf").unwrap(),
            b"pdf-bytes"
        );

        let rows = target_db
            .query_all_raw(Statement::from_string(
                DbBackend::Sqlite,
                "SELECT name, score FROM parent WHERE id = 2".to_owned(),
            ))
            .await
            .unwrap();
        let name: Option<String> = rows[0].try_get_by("name").unwrap();
        let score: Option<f64> = rows[0].try_get_by("score").unwrap();
        assert_eq!(name, None);
        assert_eq!(score, None);

        std::fs::remove_dir_all(&dir).ok();
        std::fs::remove_dir_all(&target_dir).ok();
    }

    #[tokio::test]
    async fn import_rejects_unknown_format_version() {
        let db = memory_db_with_schema_version("v1").await;
        let (provider, dir) = temp_provider();
        let snapshot = BackupSnapshot {
            format_version: 999,
            schema_version: "v1".to_owned(),
            created_at: "".to_owned(),
            tables: BTreeMap::new(),
            attachments: vec![],
            attachments_missing: 0,
        };
        let err = import_snapshot(&db, &provider, snapshot).await.unwrap_err();
        assert!(matches!(err, AppError::InvalidInput(msg) if msg.contains("format_version")));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn import_rejects_mismatched_schema_version() {
        let db = memory_db_with_schema_version("v2-current").await;
        let (provider, dir) = temp_provider();
        let snapshot = BackupSnapshot {
            format_version: FORMAT_VERSION,
            schema_version: "v1-old".to_owned(),
            created_at: "".to_owned(),
            tables: BTreeMap::new(),
            attachments: vec![],
            attachments_missing: 0,
        };
        let err = import_snapshot(&db, &provider, snapshot).await.unwrap_err();
        assert!(matches!(err, AppError::InvalidInput(msg) if msg.contains("schema version")));
        std::fs::remove_dir_all(&dir).ok();
    }

    // P39: as chaves de `snapshot.tables` viram nome de tabela em SQL (`DELETE FROM "{table}"`).
    // Um backup adulterado não pode executar SQL nem apagar nada: toda chave é conferida contra
    // as tabelas do banco antes do primeiro `DELETE`.
    async fn db_with_one_row_in_t() -> DatabaseConnection {
        let db = memory_db_with_schema_version("v1").await;
        db.execute_unprepared("CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT)")
            .await
            .unwrap();
        db.execute_unprepared("INSERT INTO t (id, name) VALUES (1, 'keep')")
            .await
            .unwrap();
        db
    }

    fn snapshot_with_tables(keys: &[&str]) -> BackupSnapshot {
        BackupSnapshot {
            format_version: FORMAT_VERSION,
            schema_version: "v1".to_owned(),
            created_at: "".to_owned(),
            tables: keys.iter().map(|k| ((*k).to_owned(), vec![])).collect(),
            attachments: vec![],
            attachments_missing: 0,
        }
    }

    async fn count(db: &DatabaseConnection, sql: &str) -> i64 {
        let rows = db
            .query_all_raw(Statement::from_string(DbBackend::Sqlite, sql.to_owned()))
            .await
            .unwrap();
        rows[0].try_get_by_index::<i64>(0).unwrap()
    }

    #[tokio::test]
    async fn import_refuses_a_table_key_that_carries_sql() {
        let db = db_with_one_row_in_t().await;
        let (provider, dir) = temp_provider();
        let snapshot = snapshot_with_tables(&["t\"; CREATE TABLE pwned (a INTEGER); --"]);

        let result = import_snapshot(&db, &provider, snapshot).await;

        // O efeito vem primeiro: mede se o 2º comando da chave chegou a rodar.
        assert_eq!(
            count(&db, "SELECT COUNT(*) FROM sqlite_master WHERE name = 'pwned'").await,
            0,
            "the injected CREATE TABLE ran (import result: {result:?})"
        );
        assert_eq!(count(&db, "SELECT COUNT(*) FROM t").await, 1);
        let err = result.unwrap_err();
        assert!(
            matches!(&err, AppError::InvalidInput(msg) if msg.contains("unknown table")),
            "got {err:?}"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn import_refuses_a_table_the_database_does_not_have() {
        let db = db_with_one_row_in_t().await;
        let (provider, dir) = temp_provider();
        let snapshot = snapshot_with_tables(&["doesnotexist"]);

        let err = import_snapshot(&db, &provider, snapshot).await.unwrap_err();

        assert!(
            matches!(&err, AppError::InvalidInput(msg) if msg.contains("unknown table")),
            "got {err:?}"
        );
        assert_eq!(count(&db, "SELECT COUNT(*) FROM t").await, 1);
        std::fs::remove_dir_all(&dir).ok();
    }

    // P40: um anexo com caminho fora da base, ou com base64 inválido, recusa o arquivo INTEIRO
    // antes de tocar o banco (hoje o `commit` vem antes de os anexos serem lidos). A base do
    // provider fica DENTRO de uma raiz própria (`root/base`), então um `..` cai em `root/`.
    async fn assert_bad_attachment_leaves_database_and_disk_untouched(
        attachment: impl FnOnce(&std::path::Path) -> (String, String),
        file_that_must_not_appear: impl FnOnce(&std::path::Path) -> std::path::PathBuf,
    ) {
        let db = db_with_one_row_in_t().await;
        let root = std::env::temp_dir().join(format!("anchor_p40_backup_{:08x}", OsRng.next_u32()));
        std::fs::create_dir_all(&root).unwrap();
        let provider = LocalFSProvider::new(root.join("base"));
        let mut snapshot = snapshot_with_tables(&["t"]);
        snapshot.attachments = vec![attachment(&root)];
        let forbidden = file_that_must_not_appear(&root);

        let result = import_snapshot(&db, &provider, snapshot).await;

        // Os efeitos vêm primeiro: o banco foi trocado? o arquivo foi gravado fora da base?
        let rows_in_t = count(&db, "SELECT COUNT(*) FROM t").await;
        let written = forbidden.exists();
        std::fs::remove_dir_all(&root).ok();
        let mut errors = Vec::new();
        if rows_in_t != 1 {
            errors.push(format!("the database was replaced before the refusal (rows in t: {rows_in_t})"));
        }
        if written {
            errors.push("a file was written outside the base".to_owned());
        }
        if !matches!(&result, Err(AppError::InvalidInput(_))) {
            errors.push(format!("import returned {result:?}"));
        }
        assert!(errors.is_empty(), "{errors:#?}");
    }

    #[tokio::test]
    async fn import_refuses_an_attachment_that_climbs_out_before_touching_the_database() {
        assert_bad_attachment_leaves_database_and_disk_untouched(
            |_| ("../escape.txt".to_owned(), B64.encode(b"x")),
            |root| root.join("escape.txt"),
        )
        .await;
    }

    #[tokio::test]
    async fn import_refuses_an_absolute_attachment_path_before_touching_the_database() {
        assert_bad_attachment_leaves_database_and_disk_untouched(
            |root| (root.join("absolute.txt").to_string_lossy().into_owned(), B64.encode(b"x")),
            |root| root.join("absolute.txt"),
        )
        .await;
    }

    // Em release o banco vivo mora na pasta base dos anexos: um anexo `anchor.db` não pode
    // regravá-lo. Fora das duas pastas de anexo o arquivo é ignorado, e o resto é restaurado
    // (um backup antigo que levou o `anchor.db` junto continua restaurando).
    #[tokio::test]
    async fn import_ignores_an_attachment_outside_the_attachment_folders_and_restores_the_rest() {
        let db = db_with_one_row_in_t().await;
        let root = std::env::temp_dir().join(format!("anchor_p40_backup_{:08x}", OsRng.next_u32()));
        std::fs::create_dir_all(root.join("base")).unwrap();
        let provider = LocalFSProvider::new(root.join("base"));
        let mut snapshot = snapshot_with_tables(&["t"]);
        snapshot.attachments = vec![
            ("anchor.db".to_owned(), B64.encode(b"forged database")),
            // Viraria um ARQUIVO no lugar da pasta da tese, e `a` e `a/b` não coexistem.
            ("thesis_attachments/5".to_owned(), B64.encode(b"not a folder")),
            ("asset_attachments/1/a.pdf/x".to_owned(), B64.encode(b"nested")),
            // Nome longo fora das pastas de anexo: só ignorado, o comprimento não o recusa.
            (format!("{}/a.pdf", "x".repeat(256)), B64.encode(b"long but skipped")),
            ("asset_attachments/1/a.pdf".to_owned(), B64.encode(b"pdf")),
        ];

        let result = import_snapshot(&db, &provider, snapshot).await;

        let db_file_written = root.join("base/anchor.db").exists();
        let attachment = std::fs::read(root.join("base/asset_attachments/1/a.pdf")).ok();
        std::fs::remove_dir_all(&root).ok();
        let mut errors = Vec::new();
        if db_file_written {
            errors.push("the attachment outside the folders was written".to_owned());
        }
        if attachment.as_deref() != Some(b"pdf".as_slice()) {
            errors.push(format!("the valid attachment was not restored: {attachment:?}"));
        }
        match &result {
            Ok(summary)
                if summary.attachments_skipped == 4
                    && summary.attachments_skipped_names == 0
                    && summary.attachment_count == 1 => {}
            other => errors.push(format!("expected 1 written and 4 skipped, got {other:?}")),
        }
        assert!(errors.is_empty(), "{errors:#?}");
    }

    // P42: fora do Windows, `import_snapshot` grava como sempre os nomes que o Windows recusa.
    // É a prova de que o `cfg!(windows)` da chamada não está invertido nem sempre ligado (o CI
    // só tem Ubuntu, então o lado Windows da escolha continua sem prova).
    #[cfg(not(windows))]
    #[tokio::test]
    async fn import_keeps_names_the_windows_would_refuse_when_not_on_windows() {
        let db = db_with_one_row_in_t().await;
        let (provider, dir) = temp_provider();
        let mut snapshot = snapshot_with_tables(&["t"]);
        snapshot.attachments = vec![
            attachment_entry("asset_attachments/1/1700_ab_Relatório: 2024.pdf"),
            attachment_entry("thesis_attachments/5/1700_ab_x."),
        ];

        let result = import_snapshot(&db, &provider, snapshot).await;

        let colon = std::fs::read(dir.join("asset_attachments/1/1700_ab_Relatório: 2024.pdf")).ok();
        let dot = std::fs::read(dir.join("thesis_attachments/5/1700_ab_x.")).ok();
        std::fs::remove_dir_all(&dir).ok();
        let mut errors = Vec::new();
        if colon.is_none() || dot.is_none() {
            errors.push(format!("a name valid here was not written: {colon:?} {dot:?}"));
        }
        match &result {
            Ok(s) if s.attachments_skipped == 0 && s.attachments_skipped_names == 0 => {}
            other => errors.push(format!("expected nothing skipped, got {other:?}")),
        }
        assert!(errors.is_empty(), "{errors:#?}");
    }

    // P42: o miolo que confere os anexos, com a regra de nomes do Windows ligada à mão (o CI só
    // tem Ubuntu, então o `cfg!(windows)` da chamada em `import_snapshot` não é provado aqui).
    fn attachment_entry(path: &str) -> (String, String) {
        (path.to_owned(), B64.encode(b"conteudo"))
    }

    // Cada nome inválido no Windows tem um irmão válido logo ao lado, para a recusa não vir de
    // outro motivo: `Relatório: 2024.pdf` x `Relatório 2024.pdf`, `x.` x `x.y`, o `id` `a:b`.
    #[test]
    fn windows_rules_skip_the_attachments_windows_would_not_store_and_count_them() {
        let attachments = vec![
            attachment_entry("asset_attachments/1/1700_ab_Relatório: 2024.pdf"),
            attachment_entry("asset_attachments/1/1700_ab_Relatório 2024.pdf"),
            attachment_entry("asset_attachments/1/1700_ab_x."),
            attachment_entry("asset_attachments/1/1700_ab_x.y"),
            attachment_entry("thesis_attachments/a:b/1700_ab_ok.pdf"),
            attachment_entry("thesis_attachments/5/1700_ab_ok.pdf"),
            attachment_entry("asset_attachments/1/NUL"),
            // Não é anexo (fora das pastas): conta no outro contador, não no dos nomes, mesmo
            // quando o nome também seria inválido no Windows (a ordem das checagens).
            attachment_entry("anchor.db"),
            attachment_entry("other/x:y"),
            attachment_entry("asset_attachments/1/a:b/c.pdf"),
        ];

        let result = prepare_attachments(attachments, true);

        let prepared = result.expect("a valid restore");
        let names: Vec<&str> = prepared.files.iter().map(|(path, _)| path.as_str()).collect();
        let (skipped, skipped_names) = (prepared.skipped, prepared.skipped_names);
        let errors: Vec<String> = [
            (skipped_names != 4, format!("skipped_names {skipped_names}, expected 4")),
            (skipped != 3, format!("skipped {skipped}, expected 3")),
            (
                names
                    != [
                        "asset_attachments/1/1700_ab_Relatório 2024.pdf",
                        "asset_attachments/1/1700_ab_x.y",
                        "thesis_attachments/5/1700_ab_ok.pdf",
                    ],
                format!("kept {names:?}"),
            ),
        ]
        .into_iter()
        .filter_map(|(failed, message)| failed.then_some(message))
        .collect();
        assert!(errors.is_empty(), "{errors:#?}");
    }

    // No Linux (e no macOS) os mesmos nomes continuam gravando como sempre.
    #[test]
    fn without_windows_rules_the_same_names_are_kept() {
        let attachments = vec![
            attachment_entry("asset_attachments/1/1700_ab_Relatório: 2024.pdf"),
            attachment_entry("asset_attachments/1/1700_ab_x."),
            attachment_entry("thesis_attachments/a:b/1700_ab_ok.pdf"),
            attachment_entry("asset_attachments/1/NUL"),
        ];

        let result = prepare_attachments(attachments, false);

        let prepared = result.expect("a valid restore");
        assert_eq!((prepared.files.len(), prepared.skipped, prepared.skipped_names), (4, 0, 0));
    }

    // Um caminho mal formado recusa o arquivo inteiro também com a regra do Windows ligada: a
    // checagem do Windows vem DEPOIS de `validate_relative_path`, não antes (senão `../a:b.pdf`
    // viraria só "ignorado").
    #[test]
    fn a_malformed_path_is_refused_even_when_it_is_also_invalid_on_windows() {
        let result = prepare_attachments(vec![attachment_entry("../a:b.pdf")], true);

        assert!(matches!(result, Err(AppError::InvalidInput(_))), "got {result:?}");
    }

    // Quem é ignorado não é decodificado: um base64 quebrado num anexo ignorado não recusa o
    // arquivo. A mesma regra de antes para o que está fora das pastas.
    #[test]
    fn a_skipped_windows_name_is_never_decoded() {
        let attachments = vec![
            ("asset_attachments/1/1700_ab_a?b.pdf".to_owned(), "!!! not base64 !!!".to_owned()),
            attachment_entry("asset_attachments/1/1700_ab_ok.pdf"),
        ];

        let result = prepare_attachments(attachments, true);

        let prepared = result.expect("a skipped attachment is not decoded");
        assert_eq!((prepared.files.len(), prepared.skipped, prepared.skipped_names), (1, 0, 1));
    }

    // O nome longo demais continua recusando o restore inteiro, e o nome inválido no Windows
    // vem ANTES dessa checagem: um nome que é as duas coisas só é ignorado (no Windows).
    #[test]
    fn a_name_too_long_is_still_refused_and_a_windows_invalid_one_is_skipped_first() {
        let too_long = format!("asset_attachments/1/{}", "x".repeat(256));
        let both = format!("asset_attachments/1/:{}", "x".repeat(256));

        let long_only = prepare_attachments(vec![attachment_entry(&too_long)], true);
        let both_with_windows = prepare_attachments(vec![attachment_entry(&both)], true);
        let both_without_windows = prepare_attachments(vec![attachment_entry(&both)], false);

        let errors: Vec<String> = [
            (
                !matches!(long_only, Err(AppError::InvalidInput(_))),
                format!("only too long: {long_only:?}"),
            ),
            (
                !matches!(&both_with_windows,
                    Ok(p) if p.files.is_empty() && p.skipped == 0 && p.skipped_names == 1),
                format!("both, windows rules: {both_with_windows:?}"),
            ),
            (
                !matches!(both_without_windows, Err(AppError::InvalidInput(_))),
                format!("both, no windows rules: {both_without_windows:?}"),
            ),
        ]
        .into_iter()
        .filter_map(|(failed, message)| failed.then_some(message))
        .collect();
        assert!(errors.is_empty(), "{errors:#?}");
    }

    // Atomicidade (restore atômico): toda falha de gravação dos anexos acontece ANTES de o banco
    // mudar. `t` tem 1 linha ('keep') e o backup traz `t` vazia, então um restore que chegasse
    // ao `commit` deixaria 0 linhas.
    fn snapshot_replacing_t(attachments: Vec<(String, String)>) -> BackupSnapshot {
        let mut snapshot = snapshot_with_tables(&["t"]);
        snapshot.attachments = attachments;
        snapshot
    }

    // Um provider que delega tudo ao local, menos a publicação, que falha (o `rename` real é
    // raro de falhar, então este é o jeito de provar o texto do erro e o que fica no banco).
    struct PublishFails(LocalFSProvider);

    impl StorageProvider for PublishFails {
        fn write(&self, path: &str, content: &[u8]) -> Result<(), AppError> {
            self.0.write(path, content)
        }
        fn read(&self, path: &str) -> Result<Vec<u8>, AppError> {
            self.0.read(path)
        }
        fn list(&self, prefix: &str) -> Result<Vec<String>, AppError> {
            self.0.list(prefix)
        }
        fn delete(&self, path: &str) -> Result<(), AppError> {
            self.0.delete(path)
        }
        fn delete_prefix(&self, prefix: &str) -> Result<(), AppError> {
            self.0.delete_prefix(prefix)
        }
        fn stage_import(&self, files: Vec<(String, Vec<u8>)>) -> Result<StagedImport, AppError> {
            self.0.stage_import(files)
        }
        fn publish_import(&self, staged: StagedImport) -> Result<(), PublishError> {
            drop(staged);
            Err(PublishError { failed: 2, first: "boom".to_owned() })
        }
    }

    // P43 (7): um arquivo que vai ser recusado pela versão ou pelas tabelas não toca o disco.
    #[tokio::test]
    async fn a_wrong_schema_version_is_reported_before_a_disk_error() {
        let db = db_with_one_row_in_t().await;
        let (provider, dir) = temp_provider();
        std::fs::create_dir_all(dir.join("asset_attachments/1/a.pdf")).unwrap();
        // A tabela desconhecida junto prende a ordem: a versão é dita primeiro.
        let mut snapshot = snapshot_with_tables(&["t", "nope"]);
        snapshot.attachments = vec![attachment_entry("asset_attachments/1/a.pdf")];
        snapshot.schema_version = "v0-old".to_owned();

        let result = import_snapshot(&db, &provider, snapshot).await;

        let staging_left = dir.join(".anchor-restore").exists();
        std::fs::remove_dir_all(&dir).ok();
        assert!(!staging_left, "a recusa deixou o preparo");
        assert!(
            matches!(&result, Err(AppError::InvalidInput(msg)) if msg.contains("schema version")),
            "{:?}",
            result.err()
        );
    }

    #[tokio::test]
    async fn an_unknown_table_refuses_the_restore_without_creating_attachment_folders() {
        let db = db_with_one_row_in_t().await;
        let (provider, dir) = temp_provider();
        let mut snapshot = snapshot_with_tables(&["t", "nope"]);
        snapshot.attachments = vec![attachment_entry("asset_attachments/1/a.pdf")];

        let result = import_snapshot(&db, &provider, snapshot).await;

        let folders_left =
            dir.join("asset_attachments").exists() || dir.join(".anchor-restore").exists();
        std::fs::remove_dir_all(&dir).ok();
        assert!(
            matches!(&result, Err(AppError::InvalidInput(msg)) if msg.contains("unknown table")),
            "{:?}",
            result.err()
        );
        assert!(!folders_left, "a recusa deixou pastas de anexo");
    }

    #[tokio::test]
    async fn a_destination_that_is_a_folder_refuses_the_restore_before_the_database_changes() {
        let db = db_with_one_row_in_t().await;
        let (provider, dir) = temp_provider();
        std::fs::create_dir_all(dir.join("asset_attachments/1/a.pdf")).unwrap();
        let snapshot =
            snapshot_replacing_t(vec![attachment_entry("asset_attachments/1/a.pdf")]);

        let result = import_snapshot(&db, &provider, snapshot).await;

        let rows = count(&db, "SELECT COUNT(*) FROM t").await;
        let staging_left = dir.join(".anchor-restore").exists();
        let still_a_folder = dir.join("asset_attachments/1/a.pdf").is_dir();
        std::fs::remove_dir_all(&dir).ok();
        let mut errors = Vec::new();
        if result.is_ok() {
            errors.push("the restore should have been refused".to_owned());
        }
        if rows != 1 {
            errors.push(format!("the database was changed: {rows} rows in t, expected 1"));
        }
        if staging_left {
            errors.push("the staging folder was left behind".to_owned());
        }
        if !still_a_folder {
            errors.push("the folder at the destination is gone".to_owned());
        }
        assert!(errors.is_empty(), "{errors:#?}");
    }

    #[tokio::test]
    async fn a_file_where_a_folder_is_needed_refuses_the_restore_before_the_database_changes() {
        let db = db_with_one_row_in_t().await;
        let (provider, dir) = temp_provider();
        std::fs::create_dir_all(dir.join("asset_attachments")).unwrap();
        std::fs::write(dir.join("asset_attachments/1"), b"i am a file").unwrap();
        let snapshot =
            snapshot_replacing_t(vec![attachment_entry("asset_attachments/1/a.pdf")]);

        let result = import_snapshot(&db, &provider, snapshot).await;

        let rows = count(&db, "SELECT COUNT(*) FROM t").await;
        let staging_left = dir.join(".anchor-restore").exists();
        let the_file = std::fs::read(dir.join("asset_attachments/1")).ok();
        std::fs::remove_dir_all(&dir).ok();
        let mut errors = Vec::new();
        if result.is_ok() {
            errors.push("the restore should have been refused".to_owned());
        }
        if rows != 1 {
            errors.push(format!("the database was changed: {rows} rows in t, expected 1"));
        }
        if staging_left {
            errors.push("the staging folder was left behind".to_owned());
        }
        if the_file.as_deref() != Some(b"i am a file".as_slice()) {
            errors.push(format!("the file in the way was touched: {the_file:?}"));
        }
        assert!(errors.is_empty(), "{errors:#?}");
    }

    // O 1º anexo já existe no disco com conteúdo antigo e o 2º está bloqueado: nada é
    // publicado, então o conteúdo antigo do 1º continua.
    #[tokio::test]
    async fn a_blocked_second_attachment_keeps_the_old_content_of_the_first() {
        let db = db_with_one_row_in_t().await;
        let (provider, dir) = temp_provider();
        provider.write("asset_attachments/1/a.pdf", b"old").unwrap();
        std::fs::create_dir_all(dir.join("asset_attachments/2/b.pdf")).unwrap();
        let snapshot = snapshot_replacing_t(vec![
            attachment_entry("asset_attachments/1/a.pdf"),
            attachment_entry("asset_attachments/2/b.pdf"),
        ]);

        let result = import_snapshot(&db, &provider, snapshot).await;

        let rows = count(&db, "SELECT COUNT(*) FROM t").await;
        let first = provider.read("asset_attachments/1/a.pdf").ok();
        // O 1º anexo já tinha sido preparado quando o 2º foi recusado: a pasta de preparo só
        // some se o `StagedImport` já existia nesse momento (e não só depois do laço).
        let staging_left = dir.join(".anchor-restore").exists();
        std::fs::remove_dir_all(&dir).ok();
        let mut errors = Vec::new();
        if result.is_ok() {
            errors.push("the restore should have been refused".to_owned());
        }
        if rows != 1 {
            errors.push(format!("the database was changed: {rows} rows in t, expected 1"));
        }
        if first.as_deref() != Some(b"old".as_slice()) {
            errors.push(format!("the first attachment was overwritten: {first:?}"));
        }
        if staging_left {
            errors.push("the staging folder was left behind".to_owned());
        }
        assert!(errors.is_empty(), "{errors:#?}");
    }

    // Caracterização (verde de primeira): o restore normal coloca tudo no lugar e não deixa a
    // pasta de preparo.
    #[tokio::test]
    async fn a_normal_restore_puts_every_attachment_in_place_and_leaves_no_staging_folder() {
        let db = db_with_one_row_in_t().await;
        let (provider, dir) = temp_provider();
        let snapshot = snapshot_replacing_t(vec![
            attachment_entry("asset_attachments/1/a.pdf"),
            attachment_entry("thesis_attachments/5/b.pdf"),
        ]);

        let result = import_snapshot(&db, &provider, snapshot).await;

        let first = provider.read("asset_attachments/1/a.pdf").ok();
        let second = provider.read("thesis_attachments/5/b.pdf").ok();
        let staging_left = dir.join(".anchor-restore").exists();
        std::fs::remove_dir_all(&dir).ok();
        let mut errors = Vec::new();
        match &result {
            Ok(s) if s.attachment_count == 2 && s.attachments_skipped == 0 => {}
            other => errors.push(format!("unexpected summary: {other:?}")),
        }
        if first.as_deref() != Some(b"conteudo".as_slice())
            || second.as_deref() != Some(b"conteudo".as_slice())
        {
            errors.push(format!("attachments not in place: {first:?} {second:?}"));
        }
        if staging_left {
            errors.push("the staging folder was left behind".to_owned());
        }
        assert!(errors.is_empty(), "{errors:#?}");
    }

    // O `commit` falha (uma linha de `child` aponta para um `parent` que não existe, e a FK só é
    // conferida no commit): nenhum arquivo é publicado e o preparo some. Verde de primeira (o
    // `commit` sempre veio antes da gravação); a prova é a mutação "publicar antes do commit".
    #[tokio::test]
    async fn a_failed_commit_publishes_no_attachment_and_leaves_no_staging_folder() {
        let db = memory_db_with_schema_version("v1").await;
        db.execute_unprepared("CREATE TABLE parent (id INTEGER PRIMARY KEY)").await.unwrap();
        db.execute_unprepared(
            "CREATE TABLE child (id INTEGER PRIMARY KEY, parent_id INTEGER, \
             FOREIGN KEY (parent_id) REFERENCES parent(id))",
        )
        .await
        .unwrap();
        let (provider, dir) = temp_provider();
        let mut snapshot = snapshot_with_tables(&["parent", "child"]);
        let dangling = serde_json::json!({"id": 10, "parent_id": 999});
        snapshot.tables.insert("child".to_owned(), vec![dangling.as_object().unwrap().clone()]);
        snapshot.attachments = vec![attachment_entry("asset_attachments/1/a.pdf")];

        let result = import_snapshot(&db, &provider, snapshot).await;

        let published = dir.join("asset_attachments/1/a.pdf").exists();
        let staging_left = dir.join(".anchor-restore").exists();
        std::fs::remove_dir_all(&dir).ok();
        let mut errors = Vec::new();
        // O erro é o da FK no commit, não uma recusa de antes: só assim o teste prova que a
        // publicação não aconteceu ANTES do commit.
        match &result {
            Err(err) if err.to_string().contains("FOREIGN KEY") => {}
            other => errors.push(format!("expected the foreign key error at commit: {other:?}")),
        }
        if published {
            errors.push("an attachment was published although the commit failed".to_owned());
        }
        if staging_left {
            errors.push("the staging folder was left behind".to_owned());
        }
        assert!(errors.is_empty(), "{errors:#?}");
    }

    // Sobra de um processo que morreu entre o commit e a publicação: o próximo restore a apaga.
    // A sobra é um ARQUIVO no lugar da pasta de preparo: sem a limpeza, o preparo falha ao criar
    // a pasta, então o restore só dá certo se `remove_leftover` rodou. (Com uma pasta de sobra,
    // o `Drop` do fim a apagaria de qualquer jeito e o teste não provaria a limpeza.)
    #[tokio::test]
    async fn a_restore_removes_a_staging_leftover_that_is_in_the_way() {
        let db = db_with_one_row_in_t().await;
        let (provider, dir) = temp_provider();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(".anchor-restore"), b"junk").unwrap();
        let snapshot =
            snapshot_replacing_t(vec![attachment_entry("asset_attachments/1/a.pdf")]);

        let result = import_snapshot(&db, &provider, snapshot).await;

        let published = provider.read("asset_attachments/1/a.pdf").ok();
        let leftover = dir.join(".anchor-restore").exists();
        std::fs::remove_dir_all(&dir).ok();
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(published.as_deref(), Some(b"conteudo".as_slice()));
        assert!(!leftover, "the leftover was not removed");
    }

    // O `rename` falhou depois do commit: o banco FOI restaurado, e o erro diz isso, quantos
    // anexos faltam, a causa e o que fazer.
    #[tokio::test]
    async fn a_failed_publish_says_the_database_was_restored_and_how_many_attachments_are_missing() {
        let db = db_with_one_row_in_t().await;
        let (local, dir) = temp_provider();
        let provider = PublishFails(local);
        let mut snapshot = snapshot_replacing_t(vec![attachment_entry("asset_attachments/1/a.pdf")]);
        let new_row = serde_json::json!({"id": 2, "name": "new"});
        snapshot.tables.insert("t".to_owned(), vec![new_row.as_object().unwrap().clone()]);

        let result = import_snapshot(&db, &provider, snapshot).await;

        let restored = count(&db, "SELECT COUNT(*) FROM t WHERE name = 'new'").await;
        let kept = count(&db, "SELECT COUNT(*) FROM t WHERE name = 'keep'").await;
        std::fs::remove_dir_all(&dir).ok();
        let expected = "the database was restored, but 2 attachment(s) could not be moved into \
                        place (first error: boom); fix what the error says (for example an \
                        attachment open in another program, or folder permissions) and restore \
                        the same backup again";
        let mut errors = Vec::new();
        // O texto que a pessoa vê (`to_string`, o `message` do JSON), sem prefixo de "invalid
        // input", e o código próprio.
        match &result {
            Err(err @ AppError::RestoreIncomplete(_))
                if err.to_string() == expected
                    && serde_json::to_value(err).unwrap()["code"] == "RESTORE_INCOMPLETE" => {}
            other => errors.push(format!("unexpected result: {other:?}")),
        }
        if (restored, kept) != (1, 0) {
            errors.push(format!("the database was not restored: new={restored} keep={kept}"));
        }
        assert!(errors.is_empty(), "{errors:#?}");
    }

    // P43 (9): a trava vale enquanto o trabalho roda, não só na entrada, e solta no fim, também
    // quando o trabalho falha.
    #[tokio::test]
    async fn the_lock_is_held_while_the_restore_work_runs_and_released_after_it() {
        let lock = std::sync::atomic::AtomicBool::new(false);

        let held = while_restoring(&lock, async {
            Ok(RestoreGuard::acquire(&lock).is_err())
        })
        .await;
        let failed: Result<(), AppError> =
            while_restoring(&lock, async { Err(AppError::InvalidInput("boom".to_owned())) }).await;
        let free_after = RestoreGuard::acquire(&lock).is_ok();

        assert!(matches!(held, Ok(true)), "a trava não estava presa durante o trabalho");
        assert!(failed.is_err() && free_after, "a trava não soltou depois da falha");
    }

    #[tokio::test]
    async fn a_busy_lock_refuses_without_running_the_work() {
        let lock = std::sync::atomic::AtomicBool::new(false);
        let _first = RestoreGuard::acquire(&lock).unwrap();
        let mut ran = false;

        let result = while_restoring(&lock, async {
            ran = true;
            Ok(())
        })
        .await;

        assert!(matches!(result, Err(AppError::RestoreBusy)));
        assert!(!ran, "o trabalho rodou com a trava ocupada");
    }

    // O trinco: uma 2ª restauração com a 1ª em andamento é recusada, e a trava solta quando o
    // guarda cai (também depois de um erro).
    #[test]
    fn a_second_restore_is_refused_while_one_runs_and_allowed_after_it_ends() {
        let lock = std::sync::atomic::AtomicBool::new(false);

        let first = RestoreGuard::acquire(&lock);
        let second = RestoreGuard::acquire(&lock);
        let refused = matches!(
            &second,
            Err(err @ AppError::RestoreBusy)
                if err.to_string() == "a restore is already in progress"
                    && serde_json::to_value(err).unwrap()["code"] == "RESTORE_BUSY"
        );
        drop(second);
        let still_locked = RestoreGuard::acquire(&lock).is_err();
        drop(first);
        let after = RestoreGuard::acquire(&lock).is_ok();

        let errors: Vec<&str> = [
            (!refused, "the second restore was not refused with the expected text"),
            (!still_locked, "dropping the refused attempt released the first one's lock"),
            (!after, "the lock was not released after the first restore ended"),
        ]
        .into_iter()
        .filter_map(|(failed, message)| failed.then_some(message))
        .collect();
        assert!(errors.is_empty(), "{errors:#?}");
    }

    // Caminhos que o `Path` normalizaria para outro arquivo, ou que o disco recusaria só na
    // gravação (depois do commit): recusados antes de tocar o banco.
    #[tokio::test]
    async fn import_refuses_paths_the_disk_would_only_reject_after_the_commit() {
        for bad in [
            String::new(),
            "asset_attachments/1/c.pdf/".to_owned(),
            "asset_attachments/1/.".to_owned(),
            format!("asset_attachments/1/{}", "x".repeat(256)),
            // O id também conta.
            format!("asset_attachments/{}/a.pdf", "x".repeat(256)),
            "asset_attachments/1\\..\\..\\anchor.db".to_owned(),
        ]
        .into_iter()
        // O limite é em bytes no Linux (128 `ã` = 256 bytes) e em UTF-16 no Windows e no macOS
        // (128 unidades, que cabem): o caso só recusa onde a unidade é o byte.
        .chain(
            cfg!(not(any(windows, target_os = "macos")))
                .then(|| format!("asset_attachments/1/{}", "ã".repeat(128))),
        ) {
            assert_bad_attachment_leaves_database_and_disk_untouched(
                |_| (bad.clone(), B64.encode(b"x")),
                |root| root.join("never_written"),
            )
            .await;
        }
    }

    #[tokio::test]
    async fn import_refuses_invalid_base64_before_touching_the_database() {
        assert_bad_attachment_leaves_database_and_disk_untouched(
            |_| ("asset_attachments/1/a.pdf".to_owned(), "!!! not base64 !!!".to_owned()),
            |root| root.join("base/asset_attachments/1/a.pdf"),
        )
        .await;
    }

    #[tokio::test]
    async fn import_refuses_the_whole_file_when_one_key_is_unknown_even_after_a_valid_one() {
        let db = db_with_one_row_in_t().await;
        let (provider, dir) = temp_provider();
        // Prova que a recusa vem da validação (`InvalidInput`), e não do SQLite (`no such
        // table`), mesmo com uma chave válida antes dela (`BTreeMap` ordena "t" < "zz_unknown").
        // NÃO prova a ORDEM (validar antes do 1º `DELETE`): a transação desfaz o `DELETE`
        // de qualquer jeito, então a contagem de `t` não distingue as duas formas.
        let snapshot = snapshot_with_tables(&["t", "zz_unknown"]);

        let err = import_snapshot(&db, &provider, snapshot).await.unwrap_err();

        assert!(
            matches!(&err, AppError::InvalidInput(msg) if msg.contains("unknown table")),
            "got {err:?}"
        );
        assert_eq!(count(&db, "SELECT COUNT(*) FROM t").await, 1);
        std::fs::remove_dir_all(&dir).ok();
    }
}
