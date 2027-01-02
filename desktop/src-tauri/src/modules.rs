// Módulos que a pessoa escolhe usar (ADR 0009): catálogo como dado, escolha por instalação.
// Mora na raiz, como `workspace_currency.rs` e `collection.rs`, para nenhum domínio depender de um
// comando de outro (ADR 0007, passo 2).
//
// Regras (ADR 0009): núcleo (`teses`, `carteira`) é sempre ligado; módulo indisponível nunca liga;
// sem linha vale o padrão do catálogo; nenhuma linha na tabela = instalação nova (onboarding); as
// linhas são sempre escritas juntas, numa transação.

use std::collections::HashMap;

use sea_orm::{
    ActiveModelTrait, ConnectionTrait, DatabaseConnection, DbBackend, EntityTrait, PaginatorTrait, Set, Statement,
    TransactionTrait,
};
use serde::Serialize;

use crate::entity::app_modules;
use crate::error::AppError;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Module {
    Teses,
    Carteira,
    Financas,
    Importacao,
    Alertas,
    WalletViewer,
    Backup,
    Sync,
}

impl Module {
    /// O id do catálogo (o que o front manda) para o módulo; `None` se não existir.
    pub fn from_id(id: &str) -> Option<Module> {
        CATALOG.iter().find(|info| info.id == id).map(|info| info.module)
    }
}

pub struct ModuleInfo {
    pub module: Module,
    pub id: &'static str,
    /// Núcleo: sempre ligado, não se desliga.
    pub core: bool,
    /// Ainda não existe para o usuário ("em breve"): nunca fica ligado.
    pub available: bool,
    /// Valor quando não há linha na tabela.
    pub on_by_default: bool,
    /// Módulos que precisam estar ligados para este funcionar.
    pub requires: &'static [Module],
}

pub static CATALOG: [ModuleInfo; 8] = [
    ModuleInfo { module: Module::Teses, id: "teses", core: true, available: true, on_by_default: true, requires: &[] },
    ModuleInfo {
        module: Module::Carteira,
        id: "carteira",
        core: true,
        available: true,
        on_by_default: true,
        requires: &[Module::Teses],
    },
    ModuleInfo {
        module: Module::Financas,
        id: "financas",
        core: false,
        available: true,
        on_by_default: true,
        requires: &[Module::Carteira],
    },
    ModuleInfo {
        module: Module::Importacao,
        id: "importacao",
        core: false,
        available: true,
        on_by_default: true,
        requires: &[Module::Carteira, Module::Financas],
    },
    ModuleInfo {
        module: Module::Alertas,
        id: "alertas",
        core: false,
        available: true,
        on_by_default: true,
        requires: &[Module::Teses],
    },
    ModuleInfo {
        module: Module::WalletViewer,
        id: "wallet_viewer",
        core: false,
        available: true,
        on_by_default: false,
        requires: &[],
    },
    ModuleInfo {
        module: Module::Backup,
        id: "backup",
        core: false,
        available: true,
        on_by_default: false,
        requires: &[],
    },
    ModuleInfo {
        module: Module::Sync,
        id: "sync",
        core: false,
        available: false,
        on_by_default: false,
        requires: &[],
    },
];

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ModuleState {
    pub id: &'static str,
    pub core: bool,
    pub available: bool,
    pub enabled: bool,
    pub requires: Vec<&'static str>,
}

fn info(module: Module) -> &'static ModuleInfo {
    CATALOG.iter().find(|info| info.module == module).expect("todo módulo está no catálogo")
}

/// Só estes têm linha na tabela: o núcleo é sempre ligado e o indisponível nunca liga.
fn is_stored(info: &ModuleInfo) -> bool {
    !info.core && info.available
}

fn effective(info: &ModuleInfo, stored: &HashMap<String, bool>) -> bool {
    if info.core {
        return true;
    }
    if !info.available {
        return false;
    }
    stored.get(info.id).copied().unwrap_or(info.on_by_default)
}

async fn read_stored(db: &DatabaseConnection) -> Result<HashMap<String, bool>, AppError> {
    let rows = app_modules::Entity::find().all(db).await?;
    Ok(rows.into_iter().map(|row| (row.module, row.enabled)).collect())
}

fn states_from(stored: &HashMap<String, bool>) -> Vec<ModuleState> {
    CATALOG
        .iter()
        .map(|info| ModuleState {
            id: info.id,
            core: info.core,
            available: info.available,
            enabled: effective(info, stored),
            requires: info.requires.iter().map(|required| self::info(*required).id).collect(),
        })
        .collect()
}

fn not_available(info: &ModuleInfo) -> AppError {
    AppError::InvalidInput(format!("module '{}' is not available yet", info.id))
}

/// Põe o módulo e, antes dele, tudo de que ele depende.
fn add_with_requirements(module: Module, into: &mut Vec<Module>) {
    if into.contains(&module) {
        return;
    }
    into.push(module);
    for required in info(module).requires {
        add_with_requirements(*required, into);
    }
}

/// Um escritor por vez: `set_enabled` e `onboard` leem o estado, calculam o conjunto inteiro e o
/// gravam; sem isto, dois toggles ao mesmo tempo leem o mesmo estado e o último a gravar apaga o
/// outro. Vale por processo, e o app é um processo só (uma transação não bastaria: o SQLite abre
/// a transação sem travar a escrita de outra conexão). `seed_existing_install` roda na subida, antes
/// de qualquer comando, e fica de fora.
static WRITER: std::sync::LazyLock<futures::lock::Mutex<()>> =
    std::sync::LazyLock::new(|| futures::lock::Mutex::new(()));

/// Substitui todas as linhas de uma vez: nunca fica uma linha solta.
async fn write_all(db: &DatabaseConnection, enabled: &[Module]) -> Result<(), AppError> {
    let txn = db.begin().await?;
    app_modules::Entity::delete_many().exec(&txn).await?;
    let now = chrono::Utc::now().to_rfc3339();
    for info in CATALOG.iter().filter(|info| is_stored(info)) {
        app_modules::ActiveModel {
            module: Set(info.id.to_string()),
            enabled: Set(enabled.contains(&info.module)),
            updated_at: Set(now.clone()),
            ..Default::default()
        }
        .insert(&txn)
        .await?;
    }
    txn.commit().await?;
    Ok(())
}

/// `true` quando a tabela está vazia: instalação nova, o app mostra o onboarding.
pub async fn needs_onboarding(db: &DatabaseConnection) -> Result<bool, AppError> {
    Ok(app_modules::Entity::find().count(db).await? == 0)
}

/// Estado efetivo do módulo: núcleo é sempre `true`, indisponível é sempre `false`, e sem linha vale o padrão.
pub async fn is_enabled(db: &DatabaseConnection, module: Module) -> Result<bool, AppError> {
    Ok(effective(info(module), &read_stored(db).await?))
}

/// Guarda dos comandos de um módulo opcional: desligado, recusa com `ModuleDisabled(id)` (ADR 0009).
/// Erro de leitura do banco também recusa (falha fechada), com o erro de banco.
pub async fn require_enabled(db: &DatabaseConnection, module: Module) -> Result<(), AppError> {
    if is_enabled(db, module).await? {
        Ok(())
    } else {
        Err(AppError::ModuleDisabled(info(module).id.to_string()))
    }
}

pub async fn get_modules(db: &DatabaseConnection) -> Result<Vec<ModuleState>, AppError> {
    Ok(states_from(&read_stored(db).await?))
}

/// Onboarding: grava a escolha inteira de uma vez (as dependências entram sozinhas). Só vale numa
/// instalação nova: rodar de novo (duplo clique, re-render do gate) não pode apagar a escolha feita.
pub async fn onboard(db: &DatabaseConnection, selection: &[Module]) -> Result<Vec<ModuleState>, AppError> {
    let _one_writer = WRITER.lock().await;
    if !needs_onboarding(db).await? {
        return Err(AppError::InvalidInput("modules were already chosen; change them in Settings".to_string()));
    }
    let mut wanted = Vec::new();
    for module in selection {
        let chosen = info(*module);
        if !chosen.available {
            return Err(not_available(chosen));
        }
        add_with_requirements(*module, &mut wanted);
    }
    write_all(db, &wanted).await?;
    get_modules(db).await
}

/// Configurações → Módulos: liga ou desliga um módulo.
pub async fn set_enabled(db: &DatabaseConnection, module: Module, enabled: bool) -> Result<Vec<ModuleState>, AppError> {
    let target = info(module);
    if !target.available {
        return Err(not_available(target));
    }
    if target.core && !enabled {
        return Err(AppError::InvalidInput(format!(
            "module '{}' is part of the core and cannot be turned off",
            target.id
        )));
    }
    let _one_writer = WRITER.lock().await;
    let stored = read_stored(db).await?;
    let mut wanted: Vec<Module> =
        CATALOG.iter().filter(|info| effective(info, &stored)).map(|info| info.module).collect();
    if enabled {
        add_with_requirements(module, &mut wanted);
    } else {
        let dependent = CATALOG.iter().find(|info| info.requires.contains(&module) && wanted.contains(&info.module));
        if let Some(dependent) = dependent {
            return Err(AppError::InvalidInput(format!(
                "module '{}' is required by '{}'; turn that off first",
                target.id, dependent.id
            )));
        }
        wanted.retain(|wanted_module| *wanted_module != module);
    }
    write_all(db, &wanted).await?;
    get_modules(db).await
}

/// Quem já usava o app antes dos módulos: tudo ligado e sem onboarding, **menos o backup**, que nasceu
/// depois e começa desligado como numa instalação nova. O wallet viewer mantém o que
/// tinha na tabela antiga (`wallet_viewer_settings`; sem linha, desligado). Chamado só por
/// `db::migrate`: no run em que a tabela `app_modules` nasce num banco que já tinha dados e nos
/// seguintes enquanto a carga estiver pendente (P57).
/// Lê a tabela antiga só se ela ainda existir: uma migration futura que a renomeie ou apague não
/// pode impedir o app de abrir (ausente = wallet viewer desligado). Se já houver linha, não faz nada:
/// a carga nunca sobrescreve uma escolha.
pub(crate) async fn seed_existing_install(db: &DatabaseConnection) -> Result<(), AppError> {
    if !needs_onboarding(db).await? {
        return Ok(());
    }
    let wallet_was_on = if crate::db::has_table(db, "wallet_viewer_settings").await? {
        let row = db
            .query_one_raw(Statement::from_string(
                DbBackend::Sqlite,
                "SELECT COUNT(*) AS n FROM wallet_viewer_settings WHERE enabled = 1".to_owned(),
            ))
            .await?;
        match row {
            Some(row) => row.try_get::<i64>("", "n")? > 0,
            None => false,
        }
    } else {
        false
    };
    let wanted: Vec<Module> = CATALOG
        .iter()
        .filter(|info| info.available && info.module != Module::Backup && (info.module != Module::WalletViewer || wallet_was_on))
        .map(|info| info.module)
        .collect();
    write_all(db, &wanted).await
}

#[cfg(test)]
mod tests {
    use migration::{Migrator, MigratorTrait};
    use sea_orm::{ConnectOptions, ConnectionTrait, Database, DatabaseConnection};

    use super::*;
    use crate::test_support::{memory_db, workspace};

    /// A mensagem de um `InvalidInput`, ou `None` para qualquer outro resultado (inclusive `Ok`).
    fn refusal<T>(result: Result<T, AppError>) -> Option<String> {
        match result {
            Err(AppError::InvalidInput(message)) => Some(message),
            _ => None,
        }
    }

    fn enabled_ids(states: &[ModuleState]) -> Vec<&'static str> {
        states.iter().filter(|state| state.enabled).map(|state| state.id).collect()
    }

    /// Banco parado na migration anterior à dos módulos, como o de quem atualiza o app.
    async fn db_before_the_modules_migration() -> DatabaseConnection {
        let mut options = ConnectOptions::new("sqlite::memory:");
        options.max_connections(1).min_connections(1).sqlx_logging(false);
        let db = Database::connect(options).await.unwrap();
        let before = Migrator::migrations()
            .iter()
            .position(|m| m.name().contains("create_app_modules"))
            .expect("a migration dos módulos existe") as u32;
        Migrator::up(&db, Some(before)).await.unwrap();
        db
    }

    // ------------------------------------------------------------------ instalação nova e catálogo

    /// Os ids que têm linha em `app_modules`, em ordem alfabética.
    async fn stored_ids(db: &DatabaseConnection) -> Vec<String> {
        let mut ids: Vec<String> =
            app_modules::Entity::find().all(db).await.unwrap().into_iter().map(|row| row.module).collect();
        ids.sort();
        ids
    }

    #[tokio::test]
    async fn a_fresh_install_needs_onboarding_and_starts_with_the_default_modules() {
        let db = memory_db().await;
        assert!(needs_onboarding(&db).await.unwrap(), "sem nenhuma linha, a instalação é nova");
        let mut enabled = Vec::new();
        for info in CATALOG.iter() {
            if is_enabled(&db, info.module).await.unwrap() {
                enabled.push(info.id);
            }
        }
        // Lista escrita à mão, não derivada do catálogo: é o contrato do ADR 0009.
        assert_eq!(enabled, ["teses", "carteira", "financas", "importacao", "alertas"]);
    }

    #[tokio::test]
    async fn the_catalog_lists_the_core_the_unavailable_and_the_dependencies() {
        let db = memory_db().await;
        let states = get_modules(&db).await.unwrap();
        let table: Vec<(&str, bool, bool, Vec<&str>)> =
            states.iter().map(|state| (state.id, state.core, state.available, state.requires.clone())).collect();
        assert_eq!(
            table,
            [
                ("teses", true, true, vec![]),
                ("carteira", true, true, vec!["teses"]),
                ("financas", false, true, vec!["carteira"]),
                ("importacao", false, true, vec!["carteira", "financas"]),
                ("alertas", false, true, vec!["teses"]),
                ("wallet_viewer", false, true, vec![]),
                ("backup", false, true, vec![]),
                ("sync", false, false, vec![]),
            ]
        );
        assert!(!states.iter().any(|state| state.id == "sync" && state.enabled));
    }

    #[test]
    fn the_catalog_is_closed_under_requirements() {
        let on_by_default = |module: &ModuleInfo| module.core || (module.available && module.on_by_default);
        let mut broken = Vec::new();
        for module in CATALOG.iter() {
            for required in module.requires {
                let required = super::info(*required);
                if module.core && !required.core {
                    broken.push(format!("{} (núcleo) exige {} (opcional)", module.id, required.id));
                }
                if module.available && !required.available {
                    broken.push(format!("{} exige {}, que está indisponível", module.id, required.id));
                }
                if on_by_default(module) && !on_by_default(required) {
                    broken.push(format!("o padrão liga {} sem o requisito {}", module.id, required.id));
                }
                // `set_enabled` só procura dependentes diretos. Isso basta enquanto todo requisito do
                // requisito que PODE ser desligado também está na lista; o núcleo nunca desliga, então
                // `financas -> carteira -> teses` não precisa listar `teses`.
                for deeper in required.requires {
                    let deeper_info = super::info(*deeper);
                    if !deeper_info.core && !module.requires.contains(deeper) {
                        broken.push(format!("{} exige {} mas não lista {}", module.id, required.id, deeper_info.id));
                    }
                }
            }
        }
        assert!(broken.is_empty(), "{broken:#?}");
    }

    #[tokio::test]
    async fn forged_rows_cannot_turn_off_the_core_or_turn_on_an_unavailable_module() {
        let db = memory_db().await;
        db.execute_unprepared("INSERT INTO app_modules (module, enabled, updated_at) VALUES ('teses', 0, 'x'), ('sync', 1, 'x')")
            .await
            .unwrap();
        assert!(is_enabled(&db, Module::Teses).await.unwrap(), "o núcleo não desliga por linha");
        assert!(!is_enabled(&db, Module::Sync).await.unwrap(), "o indisponível não liga por linha");
    }

    #[tokio::test]
    async fn the_choice_is_always_stored_as_the_same_five_rows() {
        let expected = ["alertas", "backup", "financas", "importacao", "wallet_viewer"];
        let db = memory_db().await;
        onboard(&db, &[Module::Importacao]).await.unwrap();
        assert_eq!(stored_ids(&db).await, expected, "depois do onboarding");
        set_enabled(&db, Module::Alertas, false).await.unwrap();
        assert_eq!(stored_ids(&db).await, expected, "depois de ligar ou desligar um módulo");
        let fresh = memory_db().await;
        set_enabled(&fresh, Module::Alertas, false).await.unwrap();
        assert_eq!(stored_ids(&fresh).await, expected, "primeira mudança numa instalação nova");
    }

    // ------------------------------------------------------------------ atualização de quem já usava o app
    // O banco parado antes da migration dos módulos já tem o "Meu Workspace" que uma migration antiga
    // insere em todo banco; o que distingue "já usava" de "instalação nova" é a tabela existir antes.

    #[tokio::test]
    async fn updating_keeps_every_module_on_for_an_install_that_already_existed() {
        let db = db_before_the_modules_migration().await;
        workspace(&db, "Pessoal").await;
        workspace(&db, "Empresa").await;
        db.execute_unprepared("INSERT INTO wallet_viewer_settings (enabled, updated_at) VALUES (1, '2026-12-01T00:00:00Z')")
            .await
            .unwrap();
        crate::db::migrate(&db).await.unwrap();
        assert!(!needs_onboarding(&db).await.unwrap(), "quem já usa o app não vê o onboarding");
        let states = get_modules(&db).await.unwrap();
        assert_eq!(
            enabled_ids(&states),
            ["teses", "carteira", "financas", "importacao", "alertas", "wallet_viewer"],
            "o wallet viewer estava ligado e continua"
        );
    }

    #[tokio::test]
    async fn updating_leaves_the_wallet_viewer_off_when_it_was_never_turned_on() {
        let db = db_before_the_modules_migration().await;
        workspace(&db, "Pessoal").await;
        crate::db::migrate(&db).await.unwrap();
        let states = get_modules(&db).await.unwrap();
        assert_eq!(enabled_ids(&states), ["teses", "carteira", "financas", "importacao", "alertas"]);
    }

    #[tokio::test]
    async fn updating_keeps_the_wallet_viewer_off_when_it_was_turned_on_and_then_off() {
        let db = db_before_the_modules_migration().await;
        workspace(&db, "Pessoal").await;
        db.execute_unprepared("INSERT INTO wallet_viewer_settings (enabled, updated_at) VALUES (0, '2026-12-01T00:00:00Z')")
            .await
            .unwrap();
        crate::db::migrate(&db).await.unwrap();
        let states = get_modules(&db).await.unwrap();
        assert_eq!(enabled_ids(&states), ["teses", "carteira", "financas", "importacao", "alertas"]);
    }

    #[tokio::test]
    async fn updating_does_not_depend_on_the_old_wallet_table_still_existing() {
        let db = db_before_the_modules_migration().await;
        workspace(&db, "Pessoal").await;
        db.execute_unprepared("DROP TABLE wallet_viewer_settings").await.unwrap();
        let result = crate::db::migrate(&db).await;
        assert!(result.is_ok(), "{result:?}");
        let states = get_modules(&db).await.unwrap();
        assert_eq!(enabled_ids(&states), ["teses", "carteira", "financas", "importacao", "alertas"]);
    }

    #[tokio::test]
    async fn updating_again_does_not_reset_the_choice_the_user_made() {
        let db = db_before_the_modules_migration().await;
        crate::db::migrate(&db).await.unwrap();
        set_enabled(&db, Module::Alertas, false).await.unwrap();
        crate::db::migrate(&db).await.unwrap();
        assert!(!is_enabled(&db, Module::Alertas).await.unwrap(), "abrir o app de novo não refaz a carga inicial");
    }

    /// P57: a carga falha depois de `app_modules` nascer (aqui, a coluna que ela lê na tabela antiga
    /// do wallet viewer muda de nome) e o app não abre. Na abertura seguinte, sem o defeito, quem já
    /// usava o app ainda tem de receber a carga.
    #[tokio::test]
    async fn an_initial_load_that_failed_runs_again_on_the_next_open() {
        let db = db_before_the_modules_migration().await;
        workspace(&db, "Pessoal").await;
        db.execute_unprepared("INSERT INTO wallet_viewer_settings (enabled, updated_at) VALUES (1, '2026-12-01T00:00:00Z')")
            .await
            .unwrap();
        db.execute_unprepared("ALTER TABLE wallet_viewer_settings RENAME COLUMN enabled TO enabled_gone")
            .await
            .unwrap();
        let first_open = crate::db::migrate(&db).await;
        assert!(first_open.is_err(), "premissa: a carga falha na 1ª abertura, e veio {first_open:?}");
        assert!(stored_ids(&db).await.is_empty(), "premissa: a carga que falhou não gravou nada");

        db.execute_unprepared("ALTER TABLE wallet_viewer_settings RENAME COLUMN enabled_gone TO enabled")
            .await
            .unwrap();
        crate::db::migrate(&db).await.unwrap();
        assert!(!needs_onboarding(&db).await.unwrap(), "quem já usa o app não vê o onboarding depois da falha");
        assert_eq!(
            enabled_ids(&get_modules(&db).await.unwrap()),
            ["teses", "carteira", "financas", "importacao", "alertas", "wallet_viewer"],
            "o wallet viewer estava ligado e continua"
        );
    }

    async fn user_version(db: &DatabaseConnection) -> i64 {
        let row = db
            .query_one_raw(Statement::from_string(DbBackend::Sqlite, "PRAGMA user_version".to_owned()))
            .await
            .unwrap()
            .expect("PRAGMA user_version devolve uma linha");
        row.try_get("", "user_version").unwrap()
    }

    /// Banco de quem já usava o app, em que a carga falha enquanto a coluna antiga não voltar.
    async fn db_whose_initial_load_fails() -> DatabaseConnection {
        let db = db_before_the_modules_migration().await;
        workspace(&db, "Pessoal").await;
        db.execute_unprepared("ALTER TABLE wallet_viewer_settings RENAME COLUMN enabled TO enabled_gone")
            .await
            .unwrap();
        db
    }

    async fn repair_the_initial_load(db: &DatabaseConnection) {
        db.execute_unprepared("ALTER TABLE wallet_viewer_settings RENAME COLUMN enabled_gone TO enabled")
            .await
            .unwrap();
    }

    /// Um defeito que não passa não pode trancar a pessoa fora: só a 1ª abertura falha.
    #[tokio::test]
    async fn a_load_that_keeps_failing_lets_the_app_open_and_still_runs_later() {
        let db = db_whose_initial_load_fails().await;
        assert!(crate::db::migrate(&db).await.is_err(), "premissa: a 1ª abertura falha");
        let second_open = crate::db::migrate(&db).await;
        assert!(second_open.is_ok(), "a 2ª abertura segue mesmo com a carga falhando: {second_open:?}");
        assert!(needs_onboarding(&db).await.unwrap(), "premissa: a carga continua sem gravar");
        assert_eq!(user_version(&db).await, 1, "a carga continua pendente");

        repair_the_initial_load(&db).await;
        crate::db::migrate(&db).await.unwrap();
        assert!(!needs_onboarding(&db).await.unwrap(), "sem o defeito, a carga roda");
        assert_eq!(user_version(&db).await, 0, "carga feita, nada mais pendente");
    }

    #[tokio::test]
    async fn a_choice_made_while_the_load_was_pending_is_kept() {
        let db = db_whose_initial_load_fails().await;
        assert!(crate::db::migrate(&db).await.is_err(), "premissa: a 1ª abertura falha");
        crate::db::migrate(&db).await.unwrap();
        assert_eq!(user_version(&db).await, 1, "premissa: a carga está pendente na hora da escolha");
        onboard(&db, &[Module::Alertas]).await.unwrap();

        repair_the_initial_load(&db).await;
        crate::db::migrate(&db).await.unwrap();
        assert_eq!(enabled_ids(&get_modules(&db).await.unwrap()), ["teses", "carteira", "alertas"]);
        assert_eq!(user_version(&db).await, 0, "com a escolha feita, não há o que carregar");
    }

    /// Disco cheio ou somente leitura: com a carga pendente, gravar ou limpar a marca não pode
    /// impedir a abertura. `query_only` recusa toda escrita e deixa ler.
    #[tokio::test]
    async fn a_pending_load_does_not_block_a_database_that_refuses_writes() {
        let mut blocked = Vec::new();
        for chosen in [false, true] {
            let db = db_whose_initial_load_fails().await;
            assert!(crate::db::migrate(&db).await.is_err(), "premissa: a 1ª abertura falha");
            if chosen {
                onboard(&db, &[Module::Alertas]).await.unwrap();
            }
            assert_eq!(user_version(&db).await, 1, "premissa: carga pendente");
            db.execute_unprepared("PRAGMA query_only = ON").await.unwrap();
            if let Err(error) = crate::db::migrate(&db).await {
                blocked.push(format!("escolha feita = {chosen}: {error}"));
            }
            assert_eq!(user_version(&db).await, 1, "premissa: a escrita foi mesmo recusada e a marca sobra");
        }
        assert!(blocked.is_empty(), "{blocked:#?}");
    }

    /// O processo pode morrer logo depois de `app_modules` nascer, então a marca tem de existir antes
    /// das migrations. Um índice com o mesmo nome faz a criação da tabela falhar.
    #[tokio::test]
    async fn the_pending_load_is_marked_before_the_migrations_run() {
        let db = db_before_the_modules_migration().await;
        workspace(&db, "Pessoal").await;
        db.execute_unprepared("CREATE INDEX app_modules ON workspace (id)").await.unwrap();
        assert!(crate::db::migrate(&db).await.is_err(), "premissa: a migration dos módulos falha");
        assert_eq!(user_version(&db).await, 1);

        db.execute_unprepared("DROP INDEX app_modules").await.unwrap();
        crate::db::migrate(&db).await.unwrap();
        assert!(!needs_onboarding(&db).await.unwrap());
        assert_eq!(user_version(&db).await, 0);
    }

    /// Morrer no meio das migrations não dá erro a tratar: a marca tem de já estar lá. Um gatilho
    /// anota o `user_version` no instante em que a migration dos módulos é registrada.
    #[tokio::test]
    async fn the_mark_is_already_there_while_the_migrations_run() {
        let db = db_before_the_modules_migration().await;
        workspace(&db, "Pessoal").await;
        db.execute_unprepared("CREATE TABLE seen (version INTEGER)").await.unwrap();
        db.execute_unprepared(
            "CREATE TRIGGER spy AFTER INSERT ON seaql_migrations WHEN NEW.version LIKE '%create_app_modules' \
             BEGIN INSERT INTO seen SELECT user_version FROM pragma_user_version; END",
        )
        .await
        .unwrap();
        crate::db::migrate(&db).await.unwrap();
        let rows = db
            .query_all_raw(Statement::from_string(DbBackend::Sqlite, "SELECT version FROM seen".to_owned()))
            .await
            .unwrap();
        let seen: Vec<i64> = rows.iter().map(|row| row.try_get("", "version").unwrap()).collect();
        assert_eq!(seen, [1]);
    }

    #[tokio::test]
    async fn a_fresh_install_does_not_stay_marked_as_pending() {
        let db = memory_db().await;
        crate::db::migrate(&db).await.unwrap();
        assert_eq!(user_version(&db).await, 0);
        assert!(needs_onboarding(&db).await.unwrap());
    }

    // ------------------------------------------------------------------ onboarding

    #[tokio::test]
    async fn choosing_import_in_the_onboarding_also_turns_on_finances() {
        let db = memory_db().await;
        let states = onboard(&db, &[Module::Importacao]).await.unwrap();
        assert_eq!(enabled_ids(&states), ["teses", "carteira", "financas", "importacao"]);
        assert!(!needs_onboarding(&db).await.unwrap(), "depois do onboarding a instalação não é mais nova");
        assert_eq!(get_modules(&db).await.unwrap(), states);
    }

    #[tokio::test]
    async fn an_empty_choice_keeps_only_the_core() {
        let db = memory_db().await;
        let states = onboard(&db, &[]).await.unwrap();
        assert_eq!(enabled_ids(&states), ["teses", "carteira"]);
        assert!(!is_enabled(&db, Module::Alertas).await.unwrap());
    }

    #[tokio::test]
    async fn an_unavailable_module_is_refused_and_nothing_is_saved() {
        let db = memory_db().await;
        assert_eq!(
            refusal(onboard(&db, &[Module::Sync]).await),
            Some("module 'sync' is not available yet".to_string())
        );
        assert!(needs_onboarding(&db).await.unwrap(), "a recusa não grava nada");
        assert_eq!(
            refusal(set_enabled(&db, Module::Sync, true).await),
            Some("module 'sync' is not available yet".to_string())
        );
    }

    // ------------------------------------------------------------------ Configurações → Módulos

    #[tokio::test]
    async fn the_core_cannot_be_turned_off() {
        let db = memory_db().await;
        onboard(&db, &[]).await.unwrap();
        for (module, id) in [(Module::Teses, "teses"), (Module::Carteira, "carteira")] {
            assert_eq!(
                refusal(set_enabled(&db, module, false).await),
                Some(format!("module '{id}' is part of the core and cannot be turned off"))
            );
            assert!(is_enabled(&db, module).await.unwrap(), "{id} continua ligado");
        }
    }

    #[tokio::test]
    async fn onboarding_cannot_run_twice() {
        let db = memory_db().await;
        onboard(&db, &[Module::Alertas]).await.unwrap();
        assert_eq!(
            refusal(onboard(&db, &[]).await),
            Some("modules were already chosen; change them in Settings".to_string())
        );
        assert!(is_enabled(&db, Module::Alertas).await.unwrap(), "a escolha anterior ficou");
    }

    #[tokio::test]
    async fn the_initial_load_never_overwrites_a_choice() {
        let db = memory_db().await;
        onboard(&db, &[]).await.unwrap();
        seed_existing_install(&db).await.unwrap();
        assert!(!is_enabled(&db, Module::Alertas).await.unwrap(), "a carga não refez o padrão");
    }

    #[tokio::test]
    async fn finances_cannot_be_turned_off_while_import_depends_on_it() {
        let db = memory_db().await;
        onboard(&db, &[Module::Importacao]).await.unwrap();
        assert_eq!(
            refusal(set_enabled(&db, Module::Financas, false).await),
            Some("module 'financas' is required by 'importacao'; turn that off first".to_string())
        );
        assert!(is_enabled(&db, Module::Financas).await.unwrap(), "a recusa não mudou nada");
    }

    #[tokio::test]
    async fn turning_off_the_dependent_first_lets_finances_go() {
        let db = memory_db().await;
        onboard(&db, &[Module::Importacao]).await.unwrap();
        set_enabled(&db, Module::Importacao, false).await.unwrap();
        let states = set_enabled(&db, Module::Financas, false).await.unwrap();
        assert_eq!(enabled_ids(&states), ["teses", "carteira"]);
    }

    #[tokio::test]
    async fn turning_import_on_later_also_turns_on_finances() {
        let db = memory_db().await;
        onboard(&db, &[]).await.unwrap();
        let states = set_enabled(&db, Module::Importacao, true).await.unwrap();
        assert_eq!(enabled_ids(&states), ["teses", "carteira", "financas", "importacao"]);
    }

    #[tokio::test]
    async fn changing_one_module_on_a_fresh_install_writes_the_whole_set() {
        let db = memory_db().await;
        let states = set_enabled(&db, Module::Alertas, false).await.unwrap();
        assert_eq!(enabled_ids(&states), ["teses", "carteira", "financas", "importacao"]);
        assert!(!needs_onboarding(&db).await.unwrap(), "as linhas entram todas juntas, nunca só uma");
        assert!(!is_enabled(&db, Module::WalletViewer).await.unwrap(), "o padrão do wallet viewer é desligado");
    }

    // ------------------------------------------------------------------ ids e guarda dos comandos (etapa 2a)

    #[test]
    fn every_catalog_id_converts_back_to_its_module_and_an_unknown_id_to_none() {
        let wrong: Vec<&str> =
            CATALOG.iter().filter(|info| Module::from_id(info.id) != Some(info.module)).map(|info| info.id).collect();
        assert!(wrong.is_empty(), "{wrong:#?}");
        assert_eq!(Module::from_id("nope"), None);
        assert_eq!(Module::from_id(""), None);
        assert_eq!(Module::from_id("Alertas"), None, "o id é exato, sem maiúscula");
    }

    #[tokio::test]
    async fn the_guard_lets_a_turned_on_module_through_and_refuses_a_turned_off_one() {
        let db = memory_db().await;
        require_enabled(&db, Module::Alertas).await.expect("alertas vem ligado por padrão");
        require_enabled(&db, Module::Teses).await.expect("o núcleo está sempre ligado");
        set_enabled(&db, Module::Alertas, false).await.unwrap();
        match require_enabled(&db, Module::Alertas).await {
            Err(AppError::ModuleDisabled(id)) => assert_eq!(id, "alertas"),
            other => panic!("esperava ModuleDisabled(\"alertas\"), veio {other:?}"),
        }
        require_enabled(&db, Module::Financas).await.expect("desligar um módulo não desliga os outros");
    }

    #[tokio::test]
    async fn the_guard_fails_closed_when_the_state_cannot_be_read() {
        let db = memory_db().await;
        db.execute_unprepared("DROP TABLE app_modules").await.unwrap();
        assert!(matches!(require_enabled(&db, Module::Alertas).await, Err(AppError::Database(_))));
        assert!(matches!(require_enabled(&db, Module::WalletViewer).await, Err(AppError::Database(_))));
    }

    /// Faz a 3ª linha de `app_modules` falhar: a escrita para no meio, depois de apagar tudo.
    async fn break_the_third_insert(db: &DatabaseConnection) {
        db.execute_unprepared(
            "CREATE TRIGGER third_module_fails BEFORE INSERT ON app_modules \
             WHEN (SELECT COUNT(*) FROM app_modules) = 2 BEGIN SELECT RAISE(ABORT, 'falha no meio'); END",
        )
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn a_toggle_that_fails_halfway_keeps_the_previous_choice() {
        let db = memory_db().await;
        let before = enabled_ids(&set_enabled(&db, Module::Alertas, false).await.unwrap());
        let rows = stored_ids(&db).await;
        assert_eq!(rows.len(), 5);
        break_the_third_insert(&db).await;
        assert!(matches!(set_enabled(&db, Module::Alertas, true).await, Err(AppError::Database(_))));
        assert_eq!(stored_ids(&db).await, rows);
        assert_eq!(enabled_ids(&get_modules(&db).await.unwrap()), before);
    }

    #[tokio::test]
    async fn an_initial_load_that_fails_halfway_leaves_the_table_empty() {
        let db = memory_db().await;
        assert!(stored_ids(&db).await.is_empty());
        break_the_third_insert(&db).await;
        assert!(matches!(seed_existing_install(&db).await, Err(AppError::Database(_))));
        assert!(stored_ids(&db).await.is_empty(), "a carga não pode ficar pela metade");
    }

    #[tokio::test]
    async fn two_toggles_at_the_same_time_both_survive() {
        let db = memory_db().await;
        let (alerts, wallet) =
            tokio::join!(set_enabled(&db, Module::Alertas, false), set_enabled(&db, Module::WalletViewer, true));
        alerts.unwrap();
        wallet.unwrap();
        assert!(!is_enabled(&db, Module::Alertas).await.unwrap(), "o toggle dos alertas se perdeu");
        assert!(is_enabled(&db, Module::WalletViewer).await.unwrap(), "o toggle do wallet se perdeu");
    }

    /// Sem o lock, os dois `onboard` leem "instalação nova" e os dois gravam; com ele, o 2º já encontra
    /// a escolha feita e recusa. (O pool de 1 conexão do teste intercala as leituras antes das escritas;
    /// em produção a ordem pode variar, e o lock vale do mesmo jeito.)
    #[tokio::test]
    async fn two_onboardings_at_the_same_time_let_only_one_choice_in() {
        let db = memory_db().await;
        let (first, second) = tokio::join!(onboard(&db, &[Module::Alertas]), onboard(&db, &[Module::Financas]));
        assert!(first.is_ok() != second.is_ok(), "exatamente um onboarding vale: {first:?} e {second:?}");
        let chosen = if first.is_ok() { Module::Alertas } else { Module::Financas };
        let other = if first.is_ok() { Module::Financas } else { Module::Alertas };
        assert!(is_enabled(&db, chosen).await.unwrap());
        assert!(!is_enabled(&db, other).await.unwrap(), "a escolha do segundo onboarding vazou para o banco");
    }

    #[tokio::test]
    async fn the_guard_names_the_module_that_was_asked_about() {
        let db = memory_db().await;
        match require_enabled(&db, Module::WalletViewer).await {
            Err(AppError::ModuleDisabled(id)) => assert_eq!(id, "wallet_viewer"),
            other => panic!("o wallet viewer vem desligado: esperava ModuleDisabled, veio {other:?}"),
        }
        match require_enabled(&db, Module::Sync).await {
            Err(AppError::ModuleDisabled(id)) => assert_eq!(id, "sync"),
            other => panic!("o sync é indisponível: esperava ModuleDisabled, veio {other:?}"),
        }
        match require_enabled(&db, Module::Backup).await {
            Err(AppError::ModuleDisabled(id)) => assert_eq!(id, "backup"),
            other => panic!("o backup vem desligado: esperava ModuleDisabled, veio {other:?}"),
        }
    }

    #[tokio::test]
    async fn the_backup_module_is_off_until_it_is_turned_on_and_only_it_changes() {
        let db = memory_db().await;
        // Premissa: o módulo existe, é opcional e está disponível; senão "desligado" seria por indisponível.
        let info = super::info(Module::Backup);
        assert!(!info.core && info.available, "o backup é opcional e disponível");
        assert!(!is_enabled(&db, Module::Backup).await.unwrap(), "o padrão do backup é desligado");
        let before = enabled_ids(&get_modules(&db).await.unwrap());
        let states = set_enabled(&db, Module::Backup, true).await.unwrap();
        assert!(is_enabled(&db, Module::Backup).await.unwrap(), "ligar pelo Settings liga");
        let mut with_backup = before.clone();
        with_backup.push("backup");
        let mut after = enabled_ids(&states);
        after.sort_unstable();
        with_backup.sort_unstable();
        assert_eq!(after, with_backup, "ligar o backup não mexe nos outros módulos");
        require_enabled(&db, Module::Backup).await.expect("ligado, a guarda deixa passar");
        let states = set_enabled(&db, Module::Backup, false).await.unwrap();
        assert!(!enabled_ids(&states).contains(&"backup"), "desligar desliga");
    }

    #[test]
    fn a_disabled_module_reaches_the_front_with_its_own_code_and_the_module_id() {
        let json = serde_json::to_value(AppError::ModuleDisabled("alertas".to_string())).unwrap();
        assert_eq!(json["code"], "MODULE_DISABLED");
        assert_eq!(json["message"], "module 'alertas' is turned off");
    }
}
