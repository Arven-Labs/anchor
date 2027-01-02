use std::path::PathBuf;

use migration::{Migrator, MigratorTrait};
use sea_orm::{ConnectionTrait, Database, DatabaseConnection, DbBackend, DbErr, Statement};
use tauri::Manager;

// Dev-only path: caminho fixo via bind mount declarado em docker-compose.yml
// (`../data:/data`). Até a Fase 14.5, esse arquivo morava em
// `/data-collector/anchor.db` — Rust e o coletor Python compartilhavam o
// mesmo container, então só precisavam apontar pro mesmo arquivo (decisão
// original, ver `project/ARCHITECTURE.md`). Com `data-collector/` apagado
// por completo (Fase 14.5 — todo o fetch+write já mora em `finance_api/`),
// o motivo de
// compartilhar container desapareceu; o banco ganhou uma pasta própria.
const DEV_DATABASE_FILE_PATH: &str = "/data/anchor.db";

// Fase 11.3 — em build de release (empacotado), não existe bind mount nem
// caminho fixo: o banco vai pro `app_data_dir()` do SO, mesmo mecanismo já
// usado por `commands::thesis`/`commands::property` pros anexos. Em dev
// (`cfg!(debug_assertions)`), continua o caminho hardcoded de sempre.
/// Variável de ambiente que força o caminho do banco, em qualquer build.
/// Usada pelo E2E (banco descartável por execução) e por quem quiser um
/// banco isolado do de sempre.
const DATABASE_PATH_ENV: &str = "ANCHOR_DB_PATH";

pub(crate) fn resolve_database_path(app: &tauri::AppHandle) -> PathBuf {
    if let Some(custom) = std::env::var_os(DATABASE_PATH_ENV) {
        let path = PathBuf::from(custom);
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent).expect("could not create the database directory");
        }
        return path;
    }

    if cfg!(debug_assertions) {
        return PathBuf::from(DEV_DATABASE_FILE_PATH);
    }

    let dir = app
        .path()
        .app_data_dir()
        .expect("could not resolve app data dir");
    std::fs::create_dir_all(&dir).expect("could not create app data dir");
    dir.join("anchor.db")
}

/// Aplica as migrations pendentes (as já aplicadas ficam em
/// `seaql_migrations`, a mesma tabela que o `sea-orm-cli migrate up` usa, então
/// rodar de novo num banco já migrado não faz nada). Antes o schema só existia
/// se alguém rodasse a CLI à mão, e um banco novo de release abria vazio.
///
/// ADR 0009: uma instalação que já existia antes dos módulos (a tabela `workspace` existe e
/// `app_modules` ainda não) recebe, depois das migrations, a escolha "tudo ligado" e não vê o
/// onboarding. Banco novo e banco já atualizado não recebem nada.
///
/// P57: a carga fica marcada como pendente em `PRAGMA user_version` antes das migrations, e a marca
/// só sai depois que ela termina; se a abertura falha ou o processo morre no meio, a próxima tenta
/// de novo. Com a marca já gravada, falha da carga não impede a abertura (o app mostra o onboarding e
/// tenta depois), mesmo que a carga nunca tenha chegado a rodar; sem a marca, impede. Falha de
/// migration continua impedindo sempre. Uma escolha já feita não é sobrescrita.
///
/// A marca não entra no snapshot por tabelas (`backup.rs`), mas vai na cópia do arquivo do banco
/// (backup arca e pin): ao restaurar um backup arca, esta função tenta a carga na cópia.
pub async fn migrate(db: &DatabaseConnection) -> Result<(), DbErr> {
    let retrying = user_version(db).await? == MODULE_LOAD_PENDING;
    let existing_install = retrying || (has_table(db, "workspace").await? && !has_table(db, "app_modules").await?);
    // Já marcada, não regrava: num banco que recusa escrita (disco cheio) o app não abriria mais.
    if existing_install && !retrying {
        set_user_version(db, MODULE_LOAD_PENDING).await?;
    }
    Migrator::up(db, None).await?;
    if existing_install {
        match crate::modules::seed_existing_install(db).await {
            // Enquanto há linhas na tabela, a marca que sobrar é inofensiva: a carga não faz nada.
            Ok(()) => {
                if let Err(error) = set_user_version(db, 0).await {
                    eprintln!("module initial load done but its mark stays: {error}");
                }
            }
            Err(error) if retrying || existing_install => eprintln!("module initial load failed again, will retry on the next start: {error}"),
            Err(error) => return Err(DbErr::Custom(error.to_string())),
        }
    }
    Ok(())
}

/// Valor de `user_version` enquanto a carga inicial dos módulos não terminou. É o único uso do campo.
const MODULE_LOAD_PENDING: i64 = 1;

async fn user_version(db: &DatabaseConnection) -> Result<i64, DbErr> {
    let row = db
        .query_one_raw(Statement::from_string(DbBackend::Sqlite, "PRAGMA user_version".to_owned()))
        .await?;
    match row {
        Some(row) => row.try_get("", "user_version"),
        None => Ok(0),
    }
}

async fn set_user_version(db: &DatabaseConnection, version: i64) -> Result<(), DbErr> {
    db.execute_unprepared(&format!("PRAGMA user_version = {version}")).await?;
    Ok(())
}

/// `name` é sempre uma constante do código (entra no SQL por `format!`, sem parâmetro vinculado).
pub(crate) async fn has_table(db: &DatabaseConnection, name: &'static str) -> Result<bool, DbErr> {
    let row = db
        .query_one_raw(Statement::from_string(
            DbBackend::Sqlite,
            format!("SELECT 1 AS present FROM sqlite_master WHERE type = 'table' AND name = '{name}'"),
        ))
        .await?;
    Ok(row.is_some())
}

/// Opções do SQLite do pool de produção: `trusted_schema=OFF` em TODAS as conexões (o pragma
/// resolve por conexão; um `execute` único só valeria para a primeira). Vale para o banco
/// restaurado tratado como entrada não confiável (P44 (j)) e não atrapalha migrations nem DDL.
pub(crate) fn sqlite_connect_options(url: String) -> sea_orm::ConnectOptions {
    let mut options = sea_orm::ConnectOptions::new(url);
    options.map_sqlx_sqlite_opts(|sqlite| sqlite.pragma("trusted_schema", "OFF"));
    options
}

pub async fn connect(app: &tauri::AppHandle) -> Result<DatabaseConnection, DbErr> {
    let path = resolve_database_path(app);
    let url = format!("sqlite://{}?mode=rwc", path.display());
    let db = Database::connect(sqlite_connect_options(url)).await?;
    migrate(&db).await?;
    Ok(db)
}

#[cfg(test)]
mod tests {
    use sea_orm::{ConnectionTrait, Database, DbBackend, Statement};

    /// O SQLite vai **compilado dentro do app** (`libsqlite3-sys` com `bundled`), então quem decide a versão
    /// é o `Cargo.lock`, não o sistema. RUSTSEC-2026-0459 (CVE-2026-119375): o SQLite anterior devolve memória
    /// não inicializada ao abrir um `.db` com `-wal` de page size diferente; corrigido no SQLite 3.54
    /// (`libsqlite3-sys` >= 0.39.0). O teste lê a versão que está de fato no binário (P19), não o texto do lock.
    #[tokio::test]
    async fn bundled_sqlite_is_at_least_3_54() {
        let db = Database::connect("sqlite::memory:").await.expect("connect to in-memory sqlite");
        let row = db
            .query_one_raw(Statement::from_string(DbBackend::Sqlite, "SELECT sqlite_version() AS v".to_owned()))
            .await
            .expect("query sqlite_version()")
            .expect("sqlite_version() returns a row");
        let version: String = row.try_get("", "v").expect("sqlite_version() is text");
        let mut parts = version.split('.').map(|p| p.parse::<u32>().unwrap_or(0));
        let found = (parts.next().unwrap_or(0), parts.next().unwrap_or(0), parts.next().unwrap_or(0));
        assert!(
            found >= (3, 54, 0),
            "SQLite embutido {version}: o RUSTSEC-2026-0459 só está corrigido a partir da 3.54 (libsqlite3-sys >= 0.39.0)"
        );
    }

    /// `trusted_schema` é por conexão: o pragma dos `sqlite_connect_options` tem de valer na
    /// conexão de produção (o `execute_unprepared` de uma vez só não cobriria o pool).
    #[tokio::test]
    async fn the_production_connection_turns_trusted_schema_off() {
        let db = Database::connect(super::sqlite_connect_options("sqlite::memory:".to_owned()))
            .await
            .expect("connect to in-memory sqlite");
        let row = db
            .query_one_raw(Statement::from_string(DbBackend::Sqlite, "PRAGMA trusted_schema".to_owned()))
            .await
            .expect("query PRAGMA trusted_schema")
            .expect("PRAGMA trusted_schema returns a row");
        let value: i64 = row.try_get("", "trusted_schema").expect("trusted_schema is an integer");
        assert_eq!(value, 0, "trusted_schema has to be OFF on the production connection");
    }
}
