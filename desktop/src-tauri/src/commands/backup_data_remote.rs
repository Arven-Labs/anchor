// P44 — comandos Tauri de backup/lista/restore de DADOS no destino remoto (ADR 0013). Camada
// fina: resolvem `data_dir`, o banco vivo, o `RemoteAccount` (o `HubStore` único por destino) e o
// keyring do sistema, e chamam `backup_arca::data_remote` sobre o destino da config local. A tela
// (`BackupKeySection.tsx`) os chama no destino remoto. Guardados pelo módulo `backup` (ADR 0009): desligado, nenhum
// deles faz nada; `require_backup` é a PRIMEIRA instrução de cada um (o vigia de
// `boundary_tests.rs` confere). Fora `remote_backup_progress` e `cancel_remote_backup`, que só
// olham a operação em curso, cada comando toma o portão da conta
// (`RemoteAccount::try_begin()`, o mesmo de login/desconexão/`save_backup_folder`/chave remota)
// antes de ler o destino: a config não troca no meio e um `HubStore`/token em voo não sobrevive a
// um logout que só começa depois de o portão ser solto. O keyring e o hash do banco rodam em
// `spawn_blocking` (helpers de `commands/backup_arca.rs`); o keyring não tem prazo, então um
// prompt/desbloqueio prende o portão, e login/desconexão/`save_backup_folder` recebem
// `AccountBusy` enquanto um destes comandos roda. Duas instâncias do app, o gateway e o
// TLS não são cobertos por teste; o `HubStore` só contra o servidor local de
// `backup_arca/hub_roundtrip_tests.rs`.
use arca_core::object::ObjectId;
use sea_orm::DatabaseConnection;
use tauri::{AppHandle, Manager, State};

use crate::backup_arca::account::RemoteAccount;
use crate::backup_arca::config;
use crate::backup_arca::data_remote;
use crate::backup_arca::destination::RemoteId;
use crate::backup_arca::manifest_cache::Folders;
use crate::backup_arca::operation::{OperationKind, OperationOutcome, OperationProgress, TrackedStore};
use crate::backup_arca::{BackupError, IgnoreOutcome};
use crate::error::AppError;

use super::backup_arca::{
    data_dir, foreign_chosen, foreign_views, live_db_path, load_key_blocking, manifest_cache_dir, now_ms,
    BackupListView, BackupRunView, BackupVersionView, ForeignBackupView, RestorePreparedView,
};

/// ADR 0009: com o módulo Backup desligado nenhum dos comandos faz nada; é a PRIMEIRA instrução.
async fn require_backup(db: &DatabaseConnection) -> Result<(), AppError> {
    crate::modules::require_enabled(db, crate::modules::Module::Backup).await
}

#[tauri::command]
pub async fn run_encrypted_backup_remote(
    app: AppHandle,
    db: State<'_, DatabaseConnection>,
) -> Result<BackupRunView, AppError> {
    require_backup(db.inner()).await?;
    let account = app.state::<RemoteAccount>();
    let ticket = account.try_begin()?;
    let operation = account.operations().begin(OperationKind::Backup);
    let tracked = operation.operation();
    let result = async {
        let data = data_dir(&app)?;
        let destination = config::remote_destination(&data)?;
        let key = load_key_blocking().await?;
        let db_path = live_db_path(&app);
        let cache = manifest_cache_dir(&app);
        let folders = Folders::cached(&data, cache.as_deref());
        let open = |id: &RemoteId| account.hub(id).map(|hub| TrackedStore::new(hub, tracked.clone()));
        let report = data_remote::run(db.inner(), folders, &db_path, &destination, &key, now_ms(), open).await?;
        Ok::<_, AppError>(BackupRunView {
            new_blobs: report.new_blobs,
            unchanged: report.unchanged,
            skipped_attachments: report.skipped_attachments,
            skipped_reasons: report.skipped_reasons,
        })
    }
    .await;
    // o portão sai antes de o resultado ser publicado: quem cancelou já pode reler o estado
    drop(ticket);
    operation.finish(result)
}

/// O envio, a restauração ou a conferência da frase em curso, ou `null`. Sem o portão da conta
/// (ele está ocupado pela própria operação).
#[tauri::command]
pub async fn remote_backup_progress(
    app: AppHandle,
    db: State<'_, DatabaseConnection>,
) -> Result<Option<OperationProgress>, AppError> {
    require_backup(db.inner()).await?;
    Ok(app.state::<RemoteAccount>().operations().progress())
}

/// Pede para a operação `id` parar e responde quando ela termina; `null` se ela já tinha acabado.
#[tauri::command]
pub async fn cancel_remote_backup(
    app: AppHandle,
    db: State<'_, DatabaseConnection>,
    id: u64,
) -> Result<Option<OperationOutcome>, AppError> {
    require_backup(db.inner()).await?;
    let account = app.state::<RemoteAccount>();
    let outcome = account.operations().cancel(id).await;
    Ok(outcome)
}

#[tauri::command]
pub async fn list_encrypted_backups_remote(
    app: AppHandle,
    db: State<'_, DatabaseConnection>,
) -> Result<BackupListView, AppError> {
    require_backup(db.inner()).await?;
    let account = app.state::<RemoteAccount>();
    let _ticket = account.try_begin()?;
    let data = data_dir(&app)?;
    let destination = config::remote_destination(&data)?;
    let key = load_key_blocking().await?;
    let cache = manifest_cache_dir(&app);
    let folders = Folders::cached(&data, cache.as_deref());
    let open = |id: &RemoteId| account.hub(id);
    let list = data_remote::list(&destination, folders, &key, open).await?;
    Ok(BackupListView {
        versions: list
            .versions
            .into_iter()
            .map(|version| BackupVersionView {
                id: version.id.to_string(),
                created_at: version.created_at,
                counter: version.counter,
                has_database: version.has_database,
                is_tip: version.is_tip,
            })
            .collect(),
        unreadable: list.unreadable,
    })
}

#[tauri::command]
pub async fn restore_encrypted_backup_remote(
    app: AppHandle,
    db: State<'_, DatabaseConnection>,
    id: String,
) -> Result<RestorePreparedView, AppError> {
    require_backup(db.inner()).await?;
    let account = app.state::<RemoteAccount>();
    let ticket = account.try_begin()?;
    let operation = account.operations().begin(OperationKind::Restore);
    let tracked = operation.operation();
    let commit = operation.operation();
    let result = async {
        let data = data_dir(&app)?;
        let destination = config::remote_destination(&data)?;
        let version: ObjectId = id.parse().map_err(|_| AppError::from(BackupError::UnknownVersion))?;
        let key = load_key_blocking().await?;
        let db_path = live_db_path(&app);
        let cache = manifest_cache_dir(&app);
        let folders = Folders::cached(&data, cache.as_deref());
        let open = |id: &RemoteId| account.hub(id).map(|hub| TrackedStore::new(hub, tracked.clone()));
        let report = data_remote::restore_with_commit(&destination, folders, &db_path, &key, version, open, move || commit.commit())
            .await?;
        Ok::<_, AppError>(RestorePreparedView {
            id: report.id.to_string(),
            created_at: report.created_at,
            counter: report.counter,
            files: report.files,
            skipped_attachments: report.skipped_attachments,
        })
    }
    .await;
    drop(ticket);
    operation.finish(result)
}

#[tauri::command]
pub async fn list_foreign_encrypted_backups_remote(
    app: AppHandle,
    db: State<'_, DatabaseConnection>,
) -> Result<Vec<ForeignBackupView>, AppError> {
    require_backup(db.inner()).await?;
    let account = app.state::<RemoteAccount>();
    let _ticket = account.try_begin()?;
    let data = data_dir(&app)?;
    let destination = config::remote_destination(&data)?;
    let key = load_key_blocking().await?;
    let cache = manifest_cache_dir(&app);
    let folders = Folders::cached(&data, cache.as_deref());
    let open = |id: &RemoteId| account.hub(id);
    let found = data_remote::foreign(&destination, folders, &key, open).await?;
    Ok(foreign_views(found))
}

#[tauri::command]
pub async fn ignore_foreign_encrypted_backups_remote(
    app: AppHandle,
    db: State<'_, DatabaseConnection>,
    files: Vec<ForeignBackupView>,
) -> Result<IgnoreOutcome, AppError> {
    require_backup(db.inner()).await?;
    let account = app.state::<RemoteAccount>();
    let _ticket = account.try_begin()?;
    let data = data_dir(&app)?;
    let destination = config::remote_destination(&data)?;
    let chosen = foreign_chosen(files)?;
    let key = load_key_blocking().await?;
    let cache = manifest_cache_dir(&app);
    let folders = Folders::cached(&data, cache.as_deref());
    let open = |id: &RemoteId| account.hub(id);
    let ignored = data_remote::ignore_foreign(&destination, folders, &key, &chosen, open).await?;
    Ok(ignored)
}

#[cfg(test)]
mod tests {
    use super::require_backup;
    use crate::error::AppError;
    use crate::modules::{is_enabled, set_enabled, Module};
    use crate::test_support::memory_db;

    const LIB: &str = include_str!("../lib.rs");
    const THIS_FILE: &str = include_str!("backup_data_remote.rs");
    const COMMANDS: [&str; 7] = [
        "remote_backup_progress",
        "cancel_remote_backup",
        "run_encrypted_backup_remote",
        "list_encrypted_backups_remote",
        "restore_encrypted_backup_remote",
        "list_foreign_encrypted_backups_remote",
        "ignore_foreign_encrypted_backups_remote",
    ];

    fn without_line_comments(source: &str) -> String {
        source.lines().map(|line| line.split("//").next().unwrap_or("")).collect::<Vec<_>>().join("\n")
    }

    /// Os itens de `generate_handler![ ... ]`, um por vírgula, sem espaço e sem comentário de linha.
    fn handler_items(lib: &str) -> Vec<String> {
        let code = without_line_comments(lib);
        let open = code.find("generate_handler![").expect("o lib.rs tem o generate_handler!") + "generate_handler!".len();
        let mut depth = 0usize;
        let mut end = None;
        for (offset, c) in code[open..].char_indices() {
            match c {
                '[' => depth += 1,
                ']' => {
                    depth -= 1;
                    if depth == 0 {
                        end = Some(open + offset);
                        break;
                    }
                }
                _ => {}
            }
        }
        let end = end.expect("o generate_handler! fecha");
        code[open + 1..end]
            .split(',')
            .map(|item| item.split_whitespace().collect::<String>())
            .filter(|item| !item.is_empty())
            .collect()
    }

    #[test]
    fn the_seven_remote_data_commands_are_registered() {
        let items = handler_items(LIB);
        let missing: Vec<&str> = COMMANDS
            .iter()
            .copied()
            .filter(|name| !items.contains(&format!("commands::backup_data_remote::{name}")))
            .collect();
        assert!(missing.is_empty(), "fora do generate_handler!: {missing:?}");
        // Controle: um comando que se SABE registrado tem de aparecer, ou o leitor está cego.
        assert!(items.contains(&"commands::backup_arca::restore_encrypted_backup".to_string()));
    }

    #[test]
    fn this_file_declares_exactly_the_seven_commands() {
        let production = THIS_FILE.split("#[cfg(test)]").next().unwrap_or(THIS_FILE);
        let attribute = concat!("#[tauri", "::command]");
        let mut declared: Vec<String> = production
            .match_indices(attribute)
            .map(|(at, _)| {
                let after = &production[at..];
                let name_at = after.find("fn ").expect("um fn depois do atributo") + "fn ".len();
                after[name_at..].chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect()
            })
            .collect();
        declared.sort();
        let mut expected: Vec<String> = COMMANDS.iter().map(|name| name.to_string()).collect();
        expected.sort();
        assert_eq!(declared, expected, "um comando novo aqui pede registro e entrada em COMMANDS");
    }

    #[tokio::test]
    async fn the_guard_looks_at_the_backup_module_and_nothing_else() {
        let db = memory_db().await;
        assert!(is_enabled(&db, Module::Alertas).await.unwrap(), "premissa: alertas vem ligado");
        assert!(!is_enabled(&db, Module::Backup).await.unwrap(), "premissa: o backup vem desligado");
        match require_backup(&db).await {
            Err(AppError::ModuleDisabled(id)) => assert_eq!(id, "backup"),
            other => panic!("com o backup desligado esperava ModuleDisabled(\"backup\"), veio {other:?}"),
        }
        set_enabled(&db, Module::Backup, true).await.unwrap();
        require_backup(&db).await.expect("ligado o backup, a guarda deixa passar");
    }

    #[test]
    fn the_commands_take_the_account_gate_before_reading_the_destination_and_call_the_core() {
        let production = THIS_FILE.split("#[cfg(test)]").next().unwrap_or(THIS_FILE);
        let code = without_line_comments(production);
        let cases = [
            ("run_encrypted_backup_remote", "data_remote::run("),
            ("list_encrypted_backups_remote", "data_remote::list("),
            ("restore_encrypted_backup_remote", "data_remote::restore_with_commit("),
            ("list_foreign_encrypted_backups_remote", "data_remote::foreign("),
            ("ignore_foreign_encrypted_backups_remote", "data_remote::ignore_foreign("),
        ];
        let mut wrong = Vec::new();
        for (name, call) in cases {
            let at = code.find(&format!("pub async fn {name}")).unwrap_or_else(|| panic!("missing {name}"));
            let tail = &code[at..];
            let end = tail.find("\n}").unwrap_or(tail.len());
            let body = &tail[..end];
            let positions = (
                body.find("let account = app.state::<RemoteAccount>();"),
                body.find("ticket = account.try_begin()?;"),
                body.find("config::remote_destination(&data)?;"),
                body.find(call),
            );
            match positions {
                (Some(account), Some(gate), Some(destination), Some(call_at))
                    if account < gate && gate < destination && destination < call_at => {}
                other => wrong.push(format!("{name}: {other:?}")),
            }
            let tracked = match name {
                "run_encrypted_backup_remote" => Some("OperationKind::Backup"),
                "restore_encrypted_backup_remote" => Some("OperationKind::Restore"),
                _ => None,
            };
            match tracked {
                // a operação nasce depois do portão (uma chamada recusada não toca na que roda),
                // a loja é acompanhada e o portão sai antes de o resultado ser publicado
                Some(kind) => {
                    let steps = [
                        body.find("let ticket = account.try_begin()?;"),
                        body.find(&format!("let operation = account.operations().begin({kind});")),
                        body.find("account.hub(id).map(|hub| TrackedStore::new(hub, tracked.clone()))"),
                        body.find("drop(ticket);"),
                        body.find("operation.finish(result)"),
                    ];
                    if steps.iter().any(Option::is_none) || !steps.windows(2).all(|pair| pair[0] < pair[1]) {
                        wrong.push(format!("{name}: the operation is not tracked: {steps:?}"));
                    }
                }
                None => {
                    if !body.contains("let open = |id: &RemoteId| account.hub(id);") {
                        wrong.push(format!("{name}: hub not opened from the account state"));
                    }
                }
            }
            if name == "restore_encrypted_backup_remote" && !body.contains("move || commit.commit()") {
                wrong.push(format!("{name}: the swap is not guarded by the cancel"));
            }
            if !body.contains("let cache = manifest_cache_dir(&app);")
                || !body.contains("Folders::cached(&data, cache.as_deref())")
            {
                wrong.push(format!("{name}: the manifest cache is not handed to the core"));
            }
            if body.contains("store_dir") || body.contains("Destination::Local") {
                wrong.push(format!("{name}: the remote command must not take a local folder"));
            }
            if name == "restore_encrypted_backup_remote"
                && !body.contains("let version: ObjectId = id.parse().map_err(|_| AppError::from(BackupError::UnknownVersion))?;")
            {
                wrong.push(format!("{name}: the version id must be parsed explicitly"));
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }
}
