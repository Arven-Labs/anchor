// P44 — comandos Tauri da chave do backup no destino remoto (ADR 0012/0013; fatia depois dos
// comandos da conta remota). Camada fina sobre `backup_arca::key_remote`: resolve `data_dir`, o
// `KeyFlow`, o `RemoteAccount` (o `HubStore` único por destino) e o keyring do sistema. A tela
// (`BackupKeySection.tsx`) chama os quatro no destino remoto. `cancel` reusa o `cancel_backup_key` local (o
// `Pending` é o mesmo e não depende de destino). As sondas de `status`/`begin`/`confirm` são
// operações remotas acompanhadas (`OperationKind::ServiceCheck`, `TrackedStore::probe`) e a
// conferência da frase do `restore` é `OperationKind::PhraseCheck`, todas com progresso e
// cancelamento por `remote_backup_progress`/`cancel_remote_backup`. Guardados pelo módulo `backup` (ADR 0009):
// desligado, nenhum deles faz nada; `require_backup` é a PRIMEIRA instrução de cada um (o vigia de
// `boundary_tests.rs` confere). O keyring roda atrás de `key_remote` em `spawn_blocking`; a rede,
// na sonda e na conferência da frase, com o `HubStore` único por destino de `RemoteAccount`. Cada
// comando toma o portão da conta (`RemoteAccount::try_begin()`, o mesmo de login/desconexão/
// `save_backup_folder`) do começo ao fim: a config não troca no meio e um `HubStore`/token em voo
// não sobrevive a um logout (que espera o portão ou recebe `AccountBusy`). A operação
// `ServiceCheck` nasce antes de `stage`/destino: caminhos que decidem sem rede (`Ready`,
// `MustTypePhrase`, `AlreadyConfigured`, palavras erradas, config ilegível) podem aparecer por
// instantes como "Checking the Anchor backup service..."; o Cancelar não interrompe o keyring em
// `spawn_blocking` (o mesmo limite do `restore`).
use std::path::PathBuf;
use std::sync::Arc;

use sea_orm::DatabaseConnection;
use tauri::{AppHandle, Manager, State};

use crate::backup_arca::account::RemoteAccount;
use crate::backup_arca::destination::RemoteId;
use crate::backup_arca::key::{KeyError, Keyring, KeyringStore};
use crate::backup_arca::key_flow::{BegunKey, KeyFlow, KeyStatus};
use crate::backup_arca::key_remote::{self, Deadlines, RemoteKeyError};
use crate::backup_arca::operation::{OperationKind, TrackedStore};
use crate::error::AppError;

/// ADR 0009: com o módulo Backup desligado nenhum dos comandos faz nada; é a PRIMEIRA instrução.
async fn require_backup(db: &DatabaseConnection) -> Result<(), AppError> {
    crate::modules::require_enabled(db, crate::modules::Module::Backup).await
}

impl From<RemoteKeyError> for AppError {
    fn from(error: RemoteKeyError) -> AppError {
        match error {
            RemoteKeyError::Key(error) => AppError::from(error),
            RemoteKeyError::Backup(error) => AppError::from(error),
        }
    }
}

fn data_dir(app: &AppHandle) -> Result<PathBuf, KeyError> {
    app.path().app_data_dir().map_err(|_| KeyError::StateUnreadable)
}

fn keyring() -> Keyring {
    Arc::new(KeyringStore)
}

fn current_flow(app: &AppHandle) -> Arc<KeyFlow> {
    app.state::<Arc<KeyFlow>>().inner().clone()
}

#[tauri::command]
pub async fn backup_key_status_remote(
    app: AppHandle,
    db: State<'_, DatabaseConnection>,
) -> Result<KeyStatus, AppError> {
    require_backup(db.inner()).await?;
    let account = app.state::<RemoteAccount>();
    let ticket = account.try_begin()?;
    let operation = account.operations().begin(OperationKind::ServiceCheck);
    let tracked = operation.operation();
    let result = async {
        let data = data_dir(&app)?;
        let destination = key_remote::configured_destination(&data)?;
        let open = |id: &RemoteId| account.hub(id).map(|hub| TrackedStore::probe(hub, tracked.clone()));
        key_remote::status(keyring(), &data, &destination, Deadlines::DEFAULT, open).await
    }
    .await
    .map_err(AppError::from);
    // o portão sai antes de o resultado ser publicado: quem cancelou já pode reler o estado
    drop(ticket);
    operation.finish(result)
}

#[tauri::command]
pub async fn begin_backup_key_remote(
    app: AppHandle,
    db: State<'_, DatabaseConnection>,
) -> Result<BegunKey, AppError> {
    require_backup(db.inner()).await?;
    let account = app.state::<RemoteAccount>();
    let ticket = account.try_begin()?;
    let operation = account.operations().begin(OperationKind::ServiceCheck);
    let tracked = operation.operation();
    let result = async {
        let data = data_dir(&app)?;
        let destination = key_remote::configured_destination(&data)?;
        let open = |id: &RemoteId| account.hub(id).map(|hub| TrackedStore::probe(hub, tracked.clone()));
        let flow = current_flow(&app);
        key_remote::begin(flow, keyring(), &data, &destination, Deadlines::DEFAULT, open).await
    }
    .await
    .map_err(AppError::from);
    drop(ticket);
    operation.finish(result)
}

#[tauri::command]
pub async fn confirm_backup_key_remote(
    app: AppHandle,
    db: State<'_, DatabaseConnection>,
    answers: Vec<String>,
) -> Result<(), AppError> {
    require_backup(db.inner()).await?;
    let account = app.state::<RemoteAccount>();
    let ticket = account.try_begin()?;
    let operation = account.operations().begin(OperationKind::ServiceCheck);
    let tracked = operation.operation();
    let result = async {
        let data = data_dir(&app)?;
        let destination = key_remote::configured_destination(&data)?;
        let open = |id: &RemoteId| account.hub(id).map(|hub| TrackedStore::probe(hub, tracked.clone()));
        let flow = current_flow(&app);
        key_remote::confirm(flow, keyring(), &data, &destination, answers, Deadlines::DEFAULT, open).await
    }
    .await
    .map_err(AppError::from);
    drop(ticket);
    operation.finish(result)
}

#[tauri::command]
pub async fn restore_backup_key_remote(
    app: AppHandle,
    db: State<'_, DatabaseConnection>,
    phrase: String,
) -> Result<(), AppError> {
    require_backup(db.inner()).await?;
    let account = app.state::<RemoteAccount>();
    let ticket = account.try_begin()?;
    let operation = account.operations().begin(OperationKind::PhraseCheck);
    let tracked = operation.operation();
    let commit = operation.operation();
    let result = async {
        let data = data_dir(&app)?;
        let destination = key_remote::configured_destination(&data)?;
        let open = |id: &RemoteId| account.hub(id).map(|hub| TrackedStore::new(hub, tracked.clone()));
        let flow = current_flow(&app);
        key_remote::restore(
            flow,
            keyring(),
            &data,
            &destination,
            phrase,
            Deadlines::DEFAULT,
            open,
            move || commit.commit(),
        )
        .await?;
        Ok::<(), RemoteKeyError>(())
    }
    .await
    .map_err(AppError::from);
    // o portão sai antes de o resultado ser publicado: quem cancelou já pode reler o estado
    drop(ticket);
    operation.finish(result)
}

#[cfg(test)]
mod tests {
    use super::require_backup;
    use crate::error::AppError;
    use crate::modules::{is_enabled, set_enabled, Module};
    use crate::test_support::memory_db;

    const LIB: &str = include_str!("../lib.rs");
    const THIS_FILE: &str = include_str!("backup_key_remote.rs");
    const COMMANDS: [&str; 4] = [
        "backup_key_status_remote",
        "begin_backup_key_remote",
        "confirm_backup_key_remote",
        "restore_backup_key_remote",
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
    fn the_four_remote_key_commands_are_registered_and_the_flow_state_is_managed() {
        let items = handler_items(LIB);
        let missing: Vec<&str> = COMMANDS
            .iter()
            .copied()
            .filter(|name| !items.contains(&format!("commands::backup_key_remote::{name}")))
            .collect();
        assert!(missing.is_empty(), "fora do generate_handler!: {missing:?}");
        let code = without_line_comments(LIB);
        assert!(
            code.lines().any(|line| line.contains(".manage(") && line.contains("KeyFlow")),
            "o KeyFlow não está no .manage"
        );
    }

    #[test]
    fn this_file_declares_exactly_the_four_commands() {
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
    fn the_four_commands_take_the_account_gate_before_reading_the_destination_and_call_the_core() {
        let production = THIS_FILE.split("#[cfg(test)]").next().unwrap_or(THIS_FILE);
        let code = without_line_comments(production);
        let cases = [
            (
                "backup_key_status_remote",
                "key_remote::status(",
                "OperationKind::ServiceCheck",
                "let open = |id: &RemoteId| account.hub(id).map(|hub| TrackedStore::probe(hub, tracked.clone()));",
            ),
            (
                "begin_backup_key_remote",
                "key_remote::begin(",
                "OperationKind::ServiceCheck",
                "let open = |id: &RemoteId| account.hub(id).map(|hub| TrackedStore::probe(hub, tracked.clone()));",
            ),
            (
                "confirm_backup_key_remote",
                "key_remote::confirm(",
                "OperationKind::ServiceCheck",
                "let open = |id: &RemoteId| account.hub(id).map(|hub| TrackedStore::probe(hub, tracked.clone()));",
            ),
            (
                "restore_backup_key_remote",
                "key_remote::restore(",
                "OperationKind::PhraseCheck",
                "let open = |id: &RemoteId| account.hub(id).map(|hub| TrackedStore::new(hub, tracked.clone()));",
            ),
        ];
        let mut wrong = Vec::new();
        for (name, call, kind, open) in cases {
            let at = code.find(&format!("pub async fn {name}")).unwrap_or_else(|| panic!("missing {name}"));
            let tail = &code[at..];
            let end = tail.find("\n}").unwrap_or(tail.len());
            let body = &tail[..end];
            let positions = [
                body.find("let account = app.state::<RemoteAccount>();"),
                body.find("let ticket = account.try_begin()?;"),
                body.find(&format!("let operation = account.operations().begin({kind});")),
                body.find("let tracked = operation.operation();"),
                body.find("key_remote::configured_destination(&data)?;"),
                body.find(open),
                body.find(call),
                body.find("drop(ticket);"),
                body.find("operation.finish(result)"),
            ];
            match positions {
                [Some(_), ..] if positions.windows(2).all(|pair| pair[0] < pair[1]) => {}
                other => wrong.push(format!("{name}: {other:?}")),
            }
            if !body.contains("Deadlines::DEFAULT") {
                wrong.push(format!("{name}: no default deadlines"));
            }
            if name == "restore_backup_key_remote" {
                if !body.contains("let commit = operation.operation();")
                    || !body.contains("move || commit.commit()")
                {
                    wrong.push(format!("{name}: the restore commit is not wired"));
                }
            } else if body.contains("commit.commit()") {
                wrong.push(format!("{name}: only restore uses before_commit"));
            }
            if body.contains("let _ticket") {
                wrong.push(format!("{name}: the ticket is dropped before finish"));
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }
}
