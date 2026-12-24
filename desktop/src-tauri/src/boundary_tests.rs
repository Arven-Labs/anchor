//! Vigia de fronteira das folhas (ADR 0007, passo 1): `sync_backup`, `wallet_viewer` e `alertas`.
//! Cada teste abaixo fixa uma regra do vigia com código-fonte sintético; os dois últimos
//! aplicam o vigia aos arquivos reais do crate.
//!
//! É análise textual (não o compilador): lê os `crate::...` do código de produção (corta no
//! primeiro `#[cfg(test)]` e ignora comentários `//`). Não pega `use super::*`, re-export nem
//! SQL cru. É um alarme barato, não uma prova de isolamento. O mapa de domínios está em
//! `project/MODULES.md`; ao renomear ou mover um arquivo das tabelas abaixo, atualize-as
//! (um teste confere que cada entrada existe).

use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Leaf {
    SyncBackup,
    WalletViewer,
    Alertas,
}

type Prefix = &'static [&'static str];

/// Quem é dono de quê: um caminho de módulo (`entity::storage_settings`) pertence à folha.
/// Vale para arquivos (`entity/storage_settings.rs`) e para referências (`crate::entity::storage_settings`).
const OWNED: &[(Leaf, Prefix)] = &[
    (Leaf::SyncBackup, &["storage"]),
    (Leaf::SyncBackup, &["backup"]),
    (Leaf::SyncBackup, &["backup_arca"]),
    (Leaf::SyncBackup, &["sync_registry"]),
    (Leaf::SyncBackup, &["arweave"]),
    (Leaf::SyncBackup, &["dead_drop"]),
    (Leaf::SyncBackup, &["ecies"]),
    (Leaf::SyncBackup, &["ipns_key"]),
    (Leaf::SyncBackup, &["lan_sweep"]),
    (Leaf::SyncBackup, &["pin_content_cipher"]),
    (Leaf::SyncBackup, &["sync_snapshot_cipher"]),
    (Leaf::SyncBackup, &["workspace_file"]),
    (Leaf::SyncBackup, &["commands", "backup"]),
    (Leaf::SyncBackup, &["commands", "backup_arca"]),
    (Leaf::SyncBackup, &["commands", "backup_data_remote"]),
    (Leaf::SyncBackup, &["commands", "backup_key"]),
    (Leaf::SyncBackup, &["commands", "backup_key_remote"]),
    (Leaf::SyncBackup, &["commands", "backup_remote"]),
    (Leaf::SyncBackup, &["commands", "storage_settings"]),
    (Leaf::SyncBackup, &["commands", "sync_registry"]),
    (Leaf::SyncBackup, &["commands", "truthid"]),
    (Leaf::SyncBackup, &["commands", "workspace_file"]),
    (Leaf::SyncBackup, &["entity", "storage_settings"]),
    (Leaf::WalletViewer, &["wallet_viewer"]),
    (Leaf::WalletViewer, &["commands", "wallet_viewer"]),
    (Leaf::WalletViewer, &["domain", "bitcoin_xpub"]),
    (Leaf::WalletViewer, &["domain", "wallet_address"]),
    (Leaf::WalletViewer, &["entity", "wallet_viewer_address"]),
    (Leaf::WalletViewer, &["entity", "wallet_viewer_settings"]),
    (Leaf::WalletViewer, &["entity", "wallet_viewer_xpub"]),
    (Leaf::Alertas, &["alert_checker"]),
    (Leaf::Alertas, &["commands", "alert_rule"]),
    (Leaf::Alertas, &["domain", "alert_check"]),
    (Leaf::Alertas, &["entity", "alert_event"]),
    (Leaf::Alertas, &["entity", "alert_rule"]),
];

/// O que uma folha pode importar de fora de si (além de `error` e `db`, transversais).
const ALLOWED_OUT: &[(Leaf, Prefix)] = &[
    // cliente HTTP compartilhado do domínio de mercado
    (Leaf::WalletViewer, &["finance_core", "http"]),
    // ADR 0009: a guarda do módulo lê `app_modules` (raiz, neutra, como `error` e `db`)
    (Leaf::WalletViewer, &["modules"]),
    (Leaf::Alertas, &["modules"]),
    (Leaf::SyncBackup, &["modules"]),
    // o que os alertas avaliam: teses e cotações
    (Leaf::Alertas, &["entity", "valuation"]),
    (Leaf::Alertas, &["entity", "indicator_thresholds"]),
    (Leaf::Alertas, &["entity", "crypto_indicators"]),
    (Leaf::Alertas, &["entity", "stock_quotes"]),
    (Leaf::Alertas, &["domain", "crypto_score"]),
];

/// As únicas portas de entrada: (arquivo de fora, o que ele pode importar de uma folha).
const ALLOWED_IN: &[(&str, Prefix)] = &[
    ("carteira/commands/property.rs", &["storage"]),
    ("commands/thesis.rs", &["storage"]),
];

/// Dependências proibidas (ADR 0007, passo 2): (arquivo, trecho de texto). Vale para o código de produção, sem
/// comentários. É texto e não caminho porque o ciclo `update_*` usa `super::`, que o leitor de `crate::` não vê.
const FORBIDDEN: &[(&str, &str)] = &[
    // o ciclo `update_install <-> update_check`: só `update_check` pode depender de `update_install`
    ("commands/update_install.rs", "update_check"),
    // a coleta de dados não chama comando da carteira
    ("ingestion.rs", "commands::profitability"),
    ("ingestion.rs", "commands::currency"),
    ("ingestion.rs", "commands::collector"),
    // a coleta de cripto em reais lê o câmbio da raiz, não de um comando da carteira
    ("commands/collector.rs", "commands::currency"),
];

/// Domínios do núcleo com regra de dependência própria (ADR 0007, "Regra de dependência"). Não são
/// folhas: a folha restringe o que ela importa; estes só proíbem arestas (`FORBIDDEN_EDGES`) e
/// entradas (`NO_INBOUND`). Arquivo fora de `DOMAIN_OF` não tem regra de domínio.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Domain {
    Carteira,
    Financas,
    Importacao,
}

impl Domain {
    fn name(self) -> &'static str {
        match self {
            Domain::Carteira => "carteira",
            Domain::Financas => "financas",
            Domain::Importacao => "importacao",
        }
    }
}

/// Quem é de qual domínio, na mesma forma de `OWNED`. Fonte: `project/MODULES.md` (Sessões 408 e 409).
const DOMAIN_OF: &[(Domain, Prefix)] = &[
    (Domain::Carteira, &["carteira"]),
    (Domain::Carteira, &["entity", "asset_attachments"]),
    (Domain::Carteira, &["entity", "asset_favorites"]),
    (Domain::Carteira, &["entity", "assets"]),
    (Domain::Carteira, &["entity", "custodia"]),
    (Domain::Carteira, &["entity", "fund_detail"]),
    (Domain::Carteira, &["entity", "fund_quota_value"]),
    (Domain::Carteira, &["entity", "offshore_capital_event"]),
    (Domain::Carteira, &["entity", "offshore_distribution"]),
    (Domain::Carteira, &["entity", "offshore_entity"]),
    (Domain::Carteira, &["entity", "offshore_result"]),
    (Domain::Carteira, &["entity", "option_position"]),
    (Domain::Carteira, &["entity", "portfolio"]),
    (Domain::Carteira, &["entity", "stock_dividend_payments"]),
    (Domain::Carteira, &["entity", "suggested_dividends"]),
    (Domain::Carteira, &["entity", "tax_payments"]),
    (Domain::Carteira, &["entity", "tax_rules"]),
    (Domain::Carteira, &["entity", "transactions"]),
    (Domain::Carteira, &["entity", "watchlist_items"]),
    (Domain::Carteira, &["entity", "watchlists"]),
    (Domain::Financas, &["financas"]),
    (Domain::Financas, &["entity", "bank_account"]),
    (Domain::Financas, &["entity", "borrower"]),
    (Domain::Financas, &["entity", "general_transaction"]),
    (Domain::Financas, &["entity", "general_transaction_category"]),
    (Domain::Financas, &["entity", "liability"]),
    (Domain::Financas, &["entity", "liability_installment"]),
    (Domain::Financas, &["entity", "loan"]),
    (Domain::Financas, &["entity", "loan_repayment"]),
    (Domain::Importacao, &["importacao"]),
    (Domain::Importacao, &["entity", "import_pending"]),
];

/// Arestas proibidas entre domínios: (de, para). A carteira não depende das finanças (Sessão 409).
const FORBIDDEN_EDGES: &[(Domain, Domain)] = &[(Domain::Carteira, Domain::Financas)];

/// Domínios que só eles mesmos (e os arquivos de registração) podem referenciar.
const NO_INBOUND: &[Domain] = &[Domain::Importacao];

struct SourceFile {
    /// Caminho relativo a `src/`, com `/`.
    rel: String,
    source: String,
}

/// `commands/backup.rs` vira `["commands", "backup"]`; `storage/mod.rs` vira `["storage"]`.
fn path_segments(rel: &str) -> Vec<String> {
    let mut segments: Vec<String> = rel.trim_end_matches(".rs").split('/').map(str::to_string).collect();
    if segments.len() > 1 && segments.last().is_some_and(|last| last == "mod") {
        segments.pop();
    }
    segments
}

fn starts_with(path: &[String], prefix: &[&str]) -> bool {
    path.len() >= prefix.len() && path.iter().zip(prefix).all(|(segment, wanted)| segment == wanted)
}

fn leaf_of(path: &[String]) -> Option<Leaf> {
    OWNED.iter().find(|(_, prefix)| starts_with(path, prefix)).map(|(leaf, _)| *leaf)
}

fn domain_of(path: &[String]) -> Option<Domain> {
    DOMAIN_OF.iter().find(|(_, prefix)| starts_with(path, prefix)).map(|(domain, _)| *domain)
}

/// Testes não contam como dependência (como na medição do `MODULES.md`).
fn is_skipped(rel: &str) -> bool {
    rel.ends_with("tests.rs") || rel == "test_support.rs"
}

/// Quem só registra ou lista módulos, e as entidades (geradas pelo `sea-orm-cli`, ligadas por `super::`).
fn is_registration(rel: &str) -> bool {
    matches!(rel, "lib.rs" | "main.rs" | "commands/mod.rs") || rel.starts_with("entity/")
}

fn skip_whitespace(text: &str) -> usize {
    text.len() - text.trim_start().len()
}

/// Lê `a::b`, `a::{b, c::{self, d}}` ou `a::*` e acrescenta cada caminho completo a `out`.
/// Devolve quantos bytes consumiu.
fn parse_use_tree(text: &str, prefix: &[String], out: &mut Vec<Vec<String>>) -> usize {
    let mut path = prefix.to_vec();
    let mut pos = skip_whitespace(text);
    loop {
        if text[pos..].starts_with('{') {
            pos += 1;
            loop {
                pos += parse_use_tree(&text[pos..], &path, out);
                pos += skip_whitespace(&text[pos..]);
                if text[pos..].starts_with(',') {
                    pos += 1;
                    pos += skip_whitespace(&text[pos..]);
                    if text[pos..].starts_with('}') {
                        return pos + 1;
                    }
                } else if text[pos..].starts_with('}') {
                    return pos + 1;
                } else {
                    return pos;
                }
            }
        }
        let start = pos;
        pos += text[pos..].find(|c: char| !(c.is_alphanumeric() || c == '_')).unwrap_or(text.len() - pos);
        if start == pos {
            // `*` (glob) ou fim inesperado: vale o caminho até aqui
            if path.len() > prefix.len() {
                out.push(path);
            }
            return pos;
        }
        let ident = &text[start..pos];
        if ident == "self" {
            out.push(path);
            return pos;
        }
        path.push(ident.to_string());
        let after = pos + skip_whitespace(&text[pos..]);
        if text[after..].starts_with("::") {
            pos = after + 2;
            pos += skip_whitespace(&text[pos..]);
        } else {
            out.push(path);
            return pos;
        }
    }
}

/// Código de produção de um arquivo: corta no primeiro `#[cfg(test)]` e tira os comentários `//`.
fn production_code(source: &str) -> String {
    let production = source.split("#[cfg(test)]").next().unwrap_or(source);
    production.lines().map(|line| line.split("//").next().unwrap_or("")).collect::<Vec<_>>().join("\n")
}

/// Todo caminho `crate::...` do código de produção de um arquivo.
fn crate_refs(source: &str) -> Vec<Vec<String>> {
    let code = production_code(source);
    let mut refs = Vec::new();
    for (index, _) in code.match_indices("crate::") {
        let glued_to_identifier = code[..index].chars().next_back().is_some_and(|c| c.is_alphanumeric() || c == '_');
        if !glued_to_identifier {
            parse_use_tree(&code[index + "crate::".len()..], &[], &mut refs);
        }
    }
    refs
}

/// Arestas entre domínios (`FORBIDDEN_EDGES` e `NO_INBOUND`). Arquivo de registração só lista módulos
/// e não conta como dependência de entrada.
fn domain_violations(file: &SourceFile) -> Vec<String> {
    let own = domain_of(&path_segments(&file.rel));
    let mut found = Vec::new();
    for path in crate_refs(&file.source) {
        let Some(target) = domain_of(&path) else { continue };
        let reference = path.join("::");
        if own.is_some_and(|from| FORBIDDEN_EDGES.contains(&(from, target))) {
            let from = own.map_or("", Domain::name);
            found.push(format!("{}: forbidden edge: {from} -> {}: crate::{reference}", file.rel, target.name()));
        } else if NO_INBOUND.contains(&target) && own != Some(target) && !is_registration(&file.rel) {
            found.push(format!("{}: forbidden edge: depends on {}: crate::{reference}", file.rel, target.name()));
        }
    }
    found
}

/// Quebras de fronteira, uma linha cada. Vazio quando tudo respeita as regras.
fn violations(files: &[SourceFile]) -> Vec<String> {
    let mut found = Vec::new();
    for file in files.iter().filter(|file| !is_skipped(&file.rel)) {
        let own = leaf_of(&path_segments(&file.rel));
        for path in crate_refs(&file.source) {
            if matches!(path.first().map(String::as_str), Some("error" | "db")) {
                continue;
            }
            let target = leaf_of(&path);
            let allowed = match own {
                Some(leaf) => {
                    target == Some(leaf) || ALLOWED_OUT.iter().any(|(owner, prefix)| *owner == leaf && starts_with(&path, prefix))
                }
                None => {
                    target.is_none()
                        || is_registration(&file.rel)
                        || ALLOWED_IN.iter().any(|(rel, prefix)| *rel == file.rel && starts_with(&path, prefix))
                }
            };
            if !allowed {
                let side = if own.is_some() { "leaf imports outside its boundary" } else { "imports a leaf through a door that is not listed" };
                found.push(format!("{}: {side}: crate::{}", file.rel, path.join("::")));
            }
        }
        found.extend(domain_violations(file));
        let code = production_code(&file.source);
        for (_, token) in FORBIDDEN.iter().filter(|(rel, _)| *rel == file.rel) {
            if code.contains(token) {
                found.push(format!("{}: forbidden dependency: `{token}`", file.rel));
            }
        }
    }
    found
}

/// Vigia das guardas de módulo (ADR 0009, etapa 2b): todo `#[tauri::command]` de uma pasta cujo
/// módulo pode ser desligado começa o corpo pela guarda dele, escrita por extenso.
///
/// Pega o erro **acidental**: comando novo sem guarda, com a guarda de outro módulo, ou com a guarda
/// depois do efeito. Limites conhecidos (contorno deliberado ou raro, fora do que o vigia quer pegar):
/// guarda dentro de macro; `{` ou `)` dentro de literal de texto desequilibra a contagem (o vigia
/// falha alto); `#[tauri::command(...)]` com argumentos é recusado; `#[tauri :: command]` ou
/// `#[command]` (com `use tauri::command`) não são lidos; comando fora das pastas listadas. É rede de proteção, não fronteira de segurança. Não cobre os caminhos que gravam as
/// mesmas tabelas sem passar pelo comando (arquivo portátil, restore: ADR 0009). O vigia confere só o INÍCIO do corpo: uma exceção
/// (`exempt`) que passe a gravar no banco, ou o `count_pending` que troque `count_pending_in` por outra função, não reprova nada
/// (o filtro do selo é provado em `count_pending_in`, não no comando); e um arquivo cujo nome termina em `tests.rs` não é lido.
struct GuardRule {
    /// Pasta ou arquivo (relativo a `src/`) cujos comandos a regra cobre.
    scope: &'static str,
    /// Primeira instrução do corpo, por extenso (inclui o módulo certo).
    first_statement: &'static str,
    /// Mínimo de comandos GUARDADOS (os que não estão em `exempt`) que a regra tem de achar: se o leitor perder comandos, o teste cai.
    /// Para `importacao/` o piso é EXATO (`the_import_floor_is_the_exact_number_of_guarded_commands`): comando novo ali pede atualizá-lo de propósito.
    floor: usize,
    /// Comandos que ficam sem a guarda de propósito, por par (arquivo relativo a `src/`, nome), cada um com o motivo ao lado. Um par que não
    /// existe mais é lista velha e derruba o teste; um comando de mesmo nome em OUTRO arquivo não herda a isenção.
    exempt: &'static [(&'static str, &'static str)],
}

static GUARDS: [GuardRule; 8] = [
    GuardRule {
        scope: "financas/commands/",
        first_statement: "require_enabled(db.inner(), Module::Financas).await?;",
        floor: 32,
        exempt: &[],
    },
    GuardRule { scope: "commands/alert_rule.rs", first_statement: "require_alerts(db.inner()).await?;", floor: 4, exempt: &[] },
    // ADR 0012: os 5 comandos da chave do backup (`begin` devolve a frase), sem exceção.
    GuardRule { scope: "commands/backup_key.rs", first_statement: "require_backup(db.inner()).await?;", floor: 5, exempt: &[] },
    // P44: os 4 comandos da chave no destino remoto, sem exceção.
    GuardRule { scope: "commands/backup_key_remote.rs", first_statement: "require_backup(db.inner()).await?;", floor: 4, exempt: &[] },
    // P44: os 7 comandos do backup cifrado/restauração e da config local do destino, sem exceção.
    GuardRule { scope: "commands/backup_arca.rs", first_statement: "require_backup(db.inner()).await?;", floor: 7, exempt: &[] },
    // P44: os 3 comandos de backup/lista/restore de dados no destino remoto, sem exceção.
    GuardRule { scope: "commands/backup_data_remote.rs", first_statement: "require_backup(db.inner()).await?;", floor: 3, exempt: &[] },
    // P44, fatia 3: os 3 comandos da conta remota do backup (login, cancelar, desconectar), sem exceção.
    GuardRule { scope: "commands/backup_remote.rs", first_statement: "require_backup(db.inner()).await?;", floor: 3, exempt: &[] },
    GuardRule {
        scope: "importacao/",
        first_statement: "require_enabled(db.inner(), Module::Importacao).await?;",
        floor: 14,
        // `export_transactions_csv` lê só tabelas da Carteira (e grava o arquivo de destino, não o banco); `class_tax_hint` é texto
        // puro; `count_pending` filtra em vez de recusar (as sugestões de provento, `suggested_dividends`, são da Carteira e
        // continuam contadas), com o filtro em `count_pending_in`.
        exempt: &[
            ("importacao/portfolio_io.rs", "export_transactions_csv"),
            ("importacao/portfolio_io.rs", "class_tax_hint"),
            ("importacao/pending.rs", "count_pending"),
        ],
    },
];

/// Um comando achado por texto: nome e corpo (entre as chaves).
struct FoundCommand {
    name: String,
    body: String,
}

/// Posição logo depois do par que fecha o `open` que está em `text[from]` (conta aninhamento).
/// Não entende literais de texto: um `{` ou `)` dentro de string desequilibra a conta (limite conhecido).
fn after_matching(text: &str, from: usize, open: char, close: char) -> Option<usize> {
    let mut depth = 0usize;
    for (offset, c) in text[from..].char_indices() {
        if c == open {
            depth += 1;
        } else if c == close {
            depth = depth.checked_sub(1)?;
            if depth == 0 {
                return Some(from + offset + c.len_utf8());
            }
        }
    }
    None
}

/// Os `#[tauri::command]` do código de produção, ou o motivo de não conseguir ler algum.
fn tauri_commands(source: &str) -> Result<Vec<FoundCommand>, String> {
    const ATTRIBUTE: &str = "#[tauri::command";
    let code = production_code(source);
    let mut commands = Vec::new();
    for (at, _) in code.match_indices(ATTRIBUTE) {
        let line = code[..at].matches('\n').count() + 1;
        let unreadable = |why: &str| format!("line {line}: {why}");
        let after = &code[at + ATTRIBUTE.len()..];
        if !after.starts_with(']') {
            return Err(unreadable("`#[tauri::command(...)]` with arguments is not read by the scanner"));
        }
        let fn_at = at + ATTRIBUTE.len() + after.find("fn ").ok_or_else(|| unreadable("no `fn` after the attribute"))?;
        let name: String = code[fn_at + 3..].chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
        let params_at = fn_at + code[fn_at..].find('(').ok_or_else(|| unreadable("no parameter list"))?;
        let params_end =
            after_matching(&code, params_at, '(', ')').ok_or_else(|| unreadable("unbalanced parameter list"))?;
        let body_at = params_end + code[params_end..].find('{').ok_or_else(|| unreadable("no body"))?;
        let body_end = after_matching(&code, body_at, '{', '}').ok_or_else(|| unreadable("unbalanced body"))?;
        commands.push(FoundCommand { name, body: code[body_at..body_end].to_string() });
    }
    Ok(commands)
}

/// Os comandos que cada regra cobre, com o arquivo de origem.
fn commands_in_scope<'a>(files: &'a [SourceFile], rule: &GuardRule) -> Result<Vec<(&'a str, FoundCommand)>, String> {
    let mut found = Vec::new();
    for file in files.iter().filter(|f| f.rel.starts_with(rule.scope) && !is_skipped(&f.rel)) {
        let commands = tauri_commands(&file.source).map_err(|why| format!("{}: {why}", file.rel))?;
        // O leitor só vê o código antes do primeiro `#[cfg(test)]`: um `#[cfg(test)]` solto no topo
        // esconderia os comandos seguintes sem erro. A contagem no arquivo inteiro acusa a perda.
        let declared = file.source.matches("#[tauri::command").count();
        if declared != commands.len() {
            return Err(format!("{}: the file declares {declared} commands but the scanner read {}", file.rel, commands.len()));
        }
        for command in commands {
            found.push((file.rel.as_str(), command));
        }
    }
    Ok(found)
}

fn guard_violations(files: &[SourceFile]) -> Vec<String> {
    let mut report = Vec::new();
    for rule in &GUARDS {
        let commands = match commands_in_scope(files, rule) {
            Ok(commands) => commands,
            Err(why) => {
                report.push(why);
                continue;
            }
        };
        for (rel, command) in commands.iter().filter(|(rel, command)| !is_exempt(rule, rel, &command.name)) {
            // `body` começa na `{`: o que vem depois dela, sem espaço, é a primeira instrução.
            if !command.body[1..].trim_start().starts_with(rule.first_statement) {
                report.push(format!("{rel}: `{}` must start with `{}`", command.name, rule.first_statement));
            }
        }
    }
    report
}

/// Exceções que não nomeiam nenhum comando da pasta da regra (lista velha: o comando foi renomeado ou apagado
/// e o nome continuaria isentando um comando novo de mesmo nome). Só faz sentido sobre o crate inteiro.
fn stale_exemptions(files: &[SourceFile]) -> Vec<String> {
    let mut stale = Vec::new();
    for rule in &GUARDS {
        let commands = commands_in_scope(files, rule).unwrap();
        for (exempt_rel, name) in rule.exempt {
            if !commands.iter().any(|(rel, command)| rel == exempt_rel && command.name == *name) {
                stale.push(format!("`{}`: the exemption `{exempt_rel}::{name}` names no command (stale list)", rule.scope));
            }
        }
    }
    stale
}

/// Quantos comandos a regra de fato exige guardados (os achados menos as exceções).
fn guarded_count(files: &[SourceFile], rule: &GuardRule) -> usize {
    commands_in_scope(files, rule).unwrap().iter().filter(|(rel, command)| !is_exempt(rule, rel, &command.name)).count()
}

fn is_exempt(rule: &GuardRule, rel: &str, name: &str) -> bool {
    rule.exempt.iter().any(|(exempt_rel, exempt_name)| *exempt_rel == rel && *exempt_name == name)
}

fn collect_sources(root: &Path, dir: &Path, out: &mut Vec<SourceFile>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            collect_sources(root, &path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            let rel = path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
            out.push(SourceFile { rel, source: std::fs::read_to_string(&path).unwrap() });
        }
    }
}

fn read_crate_sources() -> Vec<SourceFile> {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    collect_sources(&src, &src, &mut files);
    files.sort_by(|a, b| a.rel.cmp(&b.rel));
    files
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(rel: &str, source: &str) -> SourceFile {
        SourceFile { rel: rel.to_string(), source: source.to_string() }
    }

    fn found(files: &[SourceFile]) -> String {
        violations(files).join("\n")
    }

    #[test]
    fn leaf_file_importing_another_domain_is_flagged() {
        let files = [file("wallet_viewer/store.rs", "use crate::carteira::commands::tax;\n")];
        let report = found(&files);
        assert!(report.contains("wallet_viewer/store.rs"), "{report}");
        assert!(report.contains("commands::tax"), "{report}");
    }

    #[test]
    fn leaf_file_importing_its_own_domain_and_allowed_items_passes() {
        let files = [
            file(
                "wallet_viewer/esplora.rs",
                "use crate::domain::bitcoin_xpub::parse_xpub;\nuse crate::finance_core::http;\nuse crate::wallet_viewer::store;\n",
            ),
            file("storage/mod.rs", "use crate::entity::storage_settings;\n"),
            file("alert_checker.rs", "use crate::entity::{alert_event, alert_rule, crypto_indicators, stock_quotes, valuation};\n"),
        ];
        assert_eq!(found(&files), "");
    }

    #[test]
    fn a_leaf_cannot_import_another_leaf() {
        let files = [file("backup.rs", "use crate::wallet_viewer::store;\n")];
        assert!(found(&files).contains("wallet_viewer::store"));
    }

    #[test]
    fn other_file_importing_a_leaf_is_flagged() {
        let files = [file("carteira/commands/tax.rs", "use crate::wallet_viewer::store;\n")];
        let report = found(&files);
        assert!(report.contains("carteira/commands/tax.rs"), "{report}");
        assert!(report.contains("wallet_viewer::store"), "{report}");
    }

    #[test]
    fn only_the_listed_entry_points_may_use_storage() {
        let allowed = [
            file("carteira/commands/property.rs", "let p = crate::storage::resolve_active_provider(&app, db).await?;\n"),
            file("commands/thesis.rs", "let p = crate::storage::resolve_active_provider(&app, db).await?;\n"),
        ];
        assert_eq!(found(&allowed), "");

        let other_door = [file("commands/thesis.rs", "use crate::backup::export_snapshot;\n")];
        assert!(found(&other_door).contains("backup::export_snapshot"));

        let other_file = [file("carteira/commands/asset.rs", "use crate::storage::StorageProvider;\n")];
        assert!(found(&other_file).contains("carteira/commands/asset.rs"));
    }

    #[test]
    fn test_code_and_comments_are_not_dependencies() {
        let source = "\
use crate::error::AppError;
// use crate::carteira::commands::tax;
/// veja `crate::carteira::commands::tax`
fn run() {}

#[cfg(test)]
mod tests {
    use crate::carteira::commands::tax;
    use crate::test_support::memory_db;
}
";
        let files = [file("wallet_viewer/store.rs", source)];
        assert_eq!(found(&files), "");
    }

    #[test]
    fn brace_lists_are_expanded_across_lines_and_nesting() {
        let source = "\
use crate::entity::{
    alert_event,
    alert_rule,
    tax_rules,
};
use crate::domain::{alert_check, tax::{self, brackets}};
";
        let report = found(&[file("alert_checker.rs", source)]);
        assert!(report.contains("entity::tax_rules"), "{report}");
        assert!(report.contains("domain::tax::brackets"), "{report}");
        assert!(!report.contains("entity::alert_event"), "{report}");
        assert!(!report.contains("entity::alert_rule"), "{report}");
        assert!(!report.contains("domain::alert_check"), "{report}");
        assert_eq!(violations(&[file("alert_checker.rs", source)]).len(), 3, "{report}");
    }

    #[test]
    fn error_and_db_are_transversal() {
        let files = [file("arweave.rs", "use crate::error::AppError;\nuse crate::db::connect;\n")];
        assert_eq!(found(&files), "");
    }

    #[test]
    fn registration_files_entities_and_test_files_are_not_checked_inbound() {
        let files = [
            file("lib.rs", "commands::wallet_viewer::wallet_viewer_get_settings,\nuse crate::wallet_viewer::store;\n"),
            file("commands/mod.rs", "use crate::backup;\n"),
            file("entity/valuation.rs", "use crate::entity::alert_rule;\n"),
            file("flow_tests.rs", "use crate::storage::LocalFSProvider;\n"),
            file("wallet_viewer/tests.rs", "use crate::entity::assets;\n"),
            file("test_support.rs", "use crate::storage::LocalFSProvider;\n"),
        ];
        assert_eq!(found(&files), "");
    }

    #[test]
    fn a_forbidden_dependency_is_flagged_in_production_code() {
        let cycle = [file("commands/update_install.rs", "use super::update_check::map_updater_error;\n")];
        let report = found(&cycle);
        assert!(report.contains("commands/update_install.rs"), "{report}");
        assert!(report.contains("update_check"), "{report}");

        let inversion = [file("ingestion.rs", "use crate::carteira::commands::profitability::MonthlyReturn;\n")];
        assert!(found(&inversion).contains("commands::profitability"));

        let currency = [file("ingestion.rs", "use crate::carteira::commands::currency::{base_currency, workspace_asset_currencies};\n")];
        assert!(found(&currency).contains("commands::currency"));

        let collector_command = [file("ingestion.rs", "use crate::commands::collector::{collect_asset, CollectorGuard};\n")];
        assert!(found(&collector_command).contains("ingestion.rs: forbidden dependency: `commands::collector`"));

        let collector = [file("commands/collector.rs", "let fx = crate::carteira::commands::currency::load_fx_history(db, \"BRL\", &c).await?;\n")];
        assert!(found(&collector).contains("commands/collector.rs: forbidden dependency: `commands::currency`"));
    }

    #[test]
    fn a_forbidden_token_in_comments_tests_or_other_files_is_ignored() {
        let source = "\
// historia: antes importava de update_check
fn run() {}

#[cfg(test)]
mod tests {
    use super::super::update_check::UpdateStatus;
}
";
        assert_eq!(found(&[file("commands/update_install.rs", source)]), "");
        // a regra vale só para o arquivo dela: o outro lado da seta pode citar o nome
        assert_eq!(found(&[file("commands/update_check.rs", "use super::update_install::PendingUpdate;\n")]), "");
    }

    #[test]
    fn carteira_file_importing_financas_is_flagged_through_command_entity_and_domain() {
        let by_command = [file("carteira/commands/tax.rs", "use crate::financas::commands::tax_payment::mark_tax_paid;\n")];
        assert!(found(&by_command).contains("carteira/commands/tax.rs: forbidden edge: carteira -> financas"), "{}", found(&by_command));

        let by_entity = [file("carteira/commands/asset.rs", "use crate::entity::bank_account;\n")];
        assert!(found(&by_entity).contains("carteira/commands/asset.rs: forbidden edge: carteira -> financas"), "{}", found(&by_entity));

        let by_domain = [file("carteira/domain/twr.rs", "use crate::financas::domain::net_worth::NetWorth;\n")];
        assert!(found(&by_domain).contains("carteira/domain/twr.rs: forbidden edge: carteira -> financas"), "{}", found(&by_domain));

        let in_a_brace_list = [file("carteira/commands/transaction.rs", "use crate::entity::{assets, loan};\n")];
        assert!(found(&in_a_brace_list).contains("forbidden edge: carteira -> financas"), "{}", found(&in_a_brace_list));
    }

    #[test]
    fn financas_file_importing_carteira_passes() {
        let files = [file("financas/commands/net_worth.rs", "use crate::carteira::commands::tax::PAYMENT_KIND_DARF;\nuse crate::entity::transactions;\n")];
        assert_eq!(found(&files), "");
    }

    #[test]
    fn a_file_outside_importacao_importing_it_is_flagged() {
        let from_teses = [file("commands/dcf.rs", "use crate::importacao::statement_io::ParsedRow;\n")];
        assert!(found(&from_teses).contains("commands/dcf.rs: forbidden edge: depends on importacao"), "{}", found(&from_teses));

        let from_mercado = [file("finance_api/yahoo.rs", "use crate::importacao::portfolio_io::class_tax_hint;\n")];
        assert!(found(&from_mercado).contains("finance_api/yahoo.rs: forbidden edge: depends on importacao"), "{}", found(&from_mercado));

        let from_financas = [file("financas/commands/loan.rs", "use crate::entity::import_pending;\n")];
        assert!(found(&from_financas).contains("financas/commands/loan.rs: forbidden edge: depends on importacao"), "{}", found(&from_financas));
    }

    #[test]
    fn importacao_file_importing_carteira_and_financas_passes() {
        let files = [file(
            "importacao/portfolio_io.rs",
            "use crate::carteira::commands::transaction::compute_positions;\nuse crate::financas::commands::bank_account::list_bank_accounts;\nuse crate::entity::import_pending;\n",
        )];
        assert_eq!(found(&files), "");
    }

    #[test]
    fn registration_files_comments_and_test_code_may_name_a_restricted_domain() {
        let registration = [
            file("lib.rs", "use crate::importacao::portfolio_io::commit_import;\n"),
            file("commands/mod.rs", "use crate::importacao::statement_io::Row;\n"),
            file("entity/prelude.rs", "pub use crate::entity::import_pending::Entity as ImportPending;\n"),
        ];
        assert_eq!(found(&registration), "");

        let comment = [file("carteira/commands/tax.rs","// veja crate::financas::commands::tax_payment::mark_tax_paid\nfn run() {}\n")];
        assert_eq!(found(&comment), "");

        let test_code = [file("commands/dcf.rs", "fn run() {}\n#[cfg(test)]\nmod tests {\n    use crate::importacao::statement_io::Row;\n}\n")];
        assert_eq!(found(&test_code), "");
    }

    #[test]
    fn real_sources_respect_the_leaf_boundaries() {
        let files = read_crate_sources();
        assert!(files.len() > 150, "expected the whole crate, found {} files", files.len());
        for leaf in [Leaf::SyncBackup, Leaf::WalletViewer, Leaf::Alertas] {
            let count = files.iter().filter(|f| leaf_of(&path_segments(&f.rel)) == Some(leaf)).count();
            assert!(count >= 3, "{leaf:?} owns only {count} files: the ownership table is stale");
        }
        for (domain, floor) in [(Domain::Carteira, 40), (Domain::Financas, 15), (Domain::Importacao, 8)] {
            let count = files.iter().filter(|f| domain_of(&path_segments(&f.rel)) == Some(domain)).count();
            assert!(count >= floor, "{} owns only {count} files (expected at least {floor}): the domain table is stale", domain.name());
        }
        let report = found(&files);
        assert_eq!(report, "", "leaf boundary broken:\n{report}");
    }

    const GUARDED: &str = "#[tauri::command]\npub async fn create_thing(\n    db: tauri::State<'_, DatabaseConnection>,\n    request: Request,\n) -> Result<Vec<Thing>, AppError> {\n    require_enabled(db.inner(), Module::Financas).await?;\n    create_thing_in(db.inner(), request).await\n}\n";

    fn guard_report(rel: &str, source: &str) -> String {
        guard_violations(&[file(rel, source)]).join("\n")
    }

    #[test]
    fn the_scanner_reads_a_multiline_signature_and_stops_at_the_end_of_the_body() {
        let source = format!("{GUARDED}\n#[tauri::command]\npub fn other() -> String {{\n    String::new()\n}}\n");
        let commands = tauri_commands(&source).unwrap();
        assert_eq!(commands.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), vec!["create_thing", "other"]);
        assert!(commands[0].body[1..].trim_start().starts_with("require_enabled("));
        assert!(!commands[1].body.contains("require_enabled("), "o corpo de um comando vazou para o outro");
    }

    #[test]
    fn a_guarded_command_passes() {
        assert_eq!(guard_report("financas/commands/thing.rs", GUARDED), "");
    }

    #[test]
    fn a_finance_command_without_the_guard_is_named() {
        let source = GUARDED.replace("    require_enabled(db.inner(), Module::Financas).await?;\n", "");
        let report = guard_report("financas/commands/thing.rs", &source);
        assert!(report.contains("`create_thing` must start with `require_enabled(db.inner(), Module::Financas)"), "{report}");
    }

    /// Cada variante acidental que o vigia antigo (que só procurava o texto em qualquer lugar do corpo) deixava passar.
    #[test]
    fn a_guard_that_is_late_discarded_commented_or_borrowed_does_not_count() {
        let guard = "    require_enabled(db.inner(), Module::Financas).await?;\n";
        let effect = "    create_thing_in(db.inner(), request).await\n";
        let variants = [
            ("guarda depois do efeito", GUARDED.replace(guard, "").replace(effect, &format!("    create_thing_in(db.inner(), request).await?;\n{guard}    Ok(())\n"))),
            ("erro da guarda descartado", GUARDED.replace(guard, "    let _ = require_enabled(db.inner(), Module::Financas).await;\n")),
            ("guarda dentro de bloco de comentário", GUARDED.replace(guard, "    /* require_enabled(db.inner(), Module::Financas).await?; */\n")),
            ("helper com o nome parecido", GUARDED.replace(guard, "    my_require_enabled(db.inner(), Module::Financas).await?;\n")),
            ("guarda do módulo certo só depois da de outro", GUARDED.replace(guard, &format!("    require_enabled(db.inner(), Module::Importacao).await?;\n{guard}"))),
        ];
        // Recusado pela regra ("must start with"), e não por erro do leitor (chaves, contagem).
        let not_refused_by_the_rule: Vec<&str> = variants
            .iter()
            .filter(|(_, source)| !guard_report("financas/commands/thing.rs", source).contains("`create_thing` must start with"))
            .map(|(name, _)| *name)
            .collect();
        assert!(not_refused_by_the_rule.is_empty(), "o vigia não recusou pela regra: {not_refused_by_the_rule:?}");
    }

    #[test]
    fn a_stray_cfg_test_before_a_command_is_not_silently_ignored() {
        let source = format!("#[cfg(test)]\nuse std::fmt;\n\n{GUARDED}");
        let report = guard_report("financas/commands/thing.rs", &source);
        assert!(report.contains("declares 1 commands but the scanner read 0"), "{report}");
    }

    #[test]
    fn the_guard_of_another_command_does_not_count() {
        let source = format!("{GUARDED}\n#[tauri::command]\npub async fn second() -> Result<(), AppError> {{\n    Ok(())\n}}\n");
        let report = guard_report("financas/commands/thing.rs", &source);
        assert!(report.contains("`second` must start with"), "{report}");
        assert!(!report.contains("`create_thing`"), "{report}");
    }

    #[test]
    fn a_finance_command_guarding_another_module_is_flagged() {
        let source = GUARDED.replace("Module::Financas", "Module::Importacao");
        let report = guard_report("financas/commands/thing.rs", &source);
        assert!(report.contains("`create_thing` must start with `require_enabled(db.inner(), Module::Financas)"), "{report}");
    }

    #[test]
    fn no_command_in_the_finance_folder_is_exempt() {
        let source = "#[tauri::command]\npub async fn mark_tax_paid() -> Result<(), AppError> {\n    Ok(())\n}\n";
        let report = guard_report("financas/commands/tax_payment.rs", source);
        assert!(report.contains("`mark_tax_paid` must start with"), "{report}");
    }

    #[test]
    fn a_command_attribute_with_arguments_is_refused_not_ignored() {
        let source = "#[tauri::command(rename_all = \"snake_case\")]\npub async fn odd() -> Result<(), AppError> {\n    Ok(())\n}\n";
        let report = guard_report("financas/commands/thing.rs", source);
        assert!(report.contains("financas/commands/thing.rs: line 1: `#[tauri::command(...)]` with arguments"), "{report}");
    }

    #[test]
    fn alert_commands_are_checked_for_their_own_helper() {
        let source = "#[tauri::command]\npub async fn list_alert_rules(db: State<'_, DatabaseConnection>) -> Result<(), AppError> {\n    Ok(())\n}\n";
        let report = guard_report("commands/alert_rule.rs", source);
        assert!(report.contains("`list_alert_rules` must start with `require_alerts(db.inner()).await?;`"), "{report}");
    }

    #[test]
    fn a_folder_outside_the_rules_is_not_checked() {
        let source = GUARDED.replace("    require_enabled(db.inner(), Module::Financas).await?;\n", "");
        assert_eq!(guard_report("carteira/commands/thing.rs", &source), "");
    }

    #[test]
    fn every_optional_command_calls_its_guard() {
        let files = read_crate_sources();
        assert!(files.len() > 150, "expected the whole crate, found {} files", files.len());
        for rule in &GUARDS {
            let count = guarded_count(&files, rule);
            assert!(count >= rule.floor, "`{}` has only {count} commands (expected at least {}): the scanner lost some", rule.scope, rule.floor);
        }
        let report = guard_violations(&files).join("\n");
        assert_eq!(report, "", "command without its module guard:\n{report}");
    }

    /// Um comando de importação com o corpo mínimo, para os testes das exceções.
    fn import_command(name: &str, first_line: &str) -> String {
        format!("#[tauri::command]\npub async fn {name}(db: tauri::State<'_, DatabaseConnection>) -> Result<(), AppError> {{\n    {first_line}\n    Ok(())\n}}\n")
    }

    const IMPORT_GUARD: &str = "require_enabled(db.inner(), Module::Importacao).await?;";

    #[test]
    fn an_import_command_with_its_guard_passes() {
        assert_eq!(guard_report("importacao/thing.rs", &import_command("stage_thing", IMPORT_GUARD)), "");
    }

    #[test]
    fn an_import_command_without_the_guard_is_named() {
        let report = guard_report("importacao/thing.rs", &import_command("stage_thing", "let _x = 1;"));
        assert!(report.contains("importacao/thing.rs: `stage_thing` must start with `require_enabled(db.inner(), Module::Importacao)"), "{report}");
    }

    #[test]
    fn an_import_command_guarding_the_finance_module_is_flagged() {
        let wrong = IMPORT_GUARD.replace("Importacao", "Financas");
        let report = guard_report("importacao/thing.rs", &import_command("stage_thing", &wrong));
        assert!(report.contains("`stage_thing` must start with"), "{report}");
    }

    /// A regra de `importacao/`, achada pelo escopo (e não pelo índice em `GUARDS`, que mudaria se uma regra entrasse antes).
    fn import_rule() -> &'static GuardRule {
        GUARDS.iter().find(|rule| rule.scope == "importacao/").expect("the importacao/ rule is gone")
    }

    /// Um arquivo sintético por par isento da regra de importação, cada um com o comando sem guarda.
    fn files_of_the_import_exemptions() -> Vec<SourceFile> {
        let mut by_file: Vec<(&str, String)> = Vec::new();
        for (rel, name) in import_rule().exempt {
            match by_file.iter_mut().find(|(file_rel, _)| file_rel == rel) {
                Some((_, source)) => source.push_str(&import_command(name, "let _x = 1;")),
                None => by_file.push((*rel, import_command(name, "let _x = 1;"))),
            }
        }
        by_file.iter().map(|(rel, source)| file(rel, source)).collect()
    }

    #[test]
    fn the_three_named_exemptions_may_skip_the_guard_and_nothing_else_may() {
        assert_eq!(import_rule().exempt.len(), 3);
        assert_eq!(guard_violations(&files_of_the_import_exemptions()).join("\n"), "");
        // Um nome que só PARECE com a exceção não a herda.
        let lookalike = import_command("count_pending_all", "let _x = 1;");
        assert!(guard_report("importacao/pending.rs", &lookalike).contains("`count_pending_all` must start with"));
    }

    #[test]
    fn a_command_with_an_exempt_name_in_another_file_does_not_inherit_the_exemption() {
        let impostor = import_command("count_pending", "let _x = 1;");
        let report = guard_report("importacao/other.rs", &impostor);
        assert!(report.contains("importacao/other.rs: `count_pending` must start with"), "{report}");
    }

    #[test]
    fn an_exemption_whose_command_is_gone_is_reported_as_stale() {
        // Sem o arquivo de `count_pending`, esse par é lista velha; os outros dois existem.
        let files: Vec<SourceFile> = files_of_the_import_exemptions().into_iter().filter(|f| f.rel != "importacao/pending.rs").collect();
        let stale = stale_exemptions(&files);
        assert!(stale.iter().any(|line| line.contains("importacao/pending.rs::count_pending") && line.contains("stale list")), "{stale:?}");
        assert!(!stale.iter().any(|line| line.contains("class_tax_hint") || line.contains("export_transactions_csv")), "{stale:?}");
    }

    #[test]
    fn a_renamed_command_in_a_file_that_still_exists_leaves_its_exemption_stale() {
        // `portfolio_io.rs` continua com `export_transactions_csv`, mas `class_tax_hint` foi renomeado: só o par dele é velho.
        let mut files = files_of_the_import_exemptions();
        for f in files.iter_mut().filter(|f| f.rel == "importacao/portfolio_io.rs") {
            f.source = f.source.replace("class_tax_hint", "class_tax_hint_renamed");
        }
        let stale = stale_exemptions(&files);
        assert!(stale.iter().any(|line| line.contains("importacao/portfolio_io.rs::class_tax_hint")), "{stale:?}");
        assert!(!stale.iter().any(|line| line.contains("export_transactions_csv") || line.contains("count_pending")), "{stale:?}");
    }

    #[test]
    fn the_same_name_in_another_file_does_not_keep_an_exemption_alive() {
        // `count_pending` existe, mas em outro arquivo: o par (pending.rs, count_pending) continua velho.
        let mut files = files_of_the_import_exemptions();
        files.retain(|f| f.rel != "importacao/pending.rs");
        files.push(file("importacao/other.rs", &import_command("count_pending", "let _x = 1;")));
        let stale = stale_exemptions(&files);
        assert!(stale.iter().any(|line| line.contains("importacao/pending.rs::count_pending")), "{stale:?}");
    }

    #[test]
    fn the_guarded_count_leaves_out_the_exempt_commands() {
        let mut files = files_of_the_import_exemptions();
        files.push(file("importacao/thing.rs", &import_command("stage_thing", IMPORT_GUARD)));
        assert_eq!(guarded_count(&files, import_rule()), 1);
    }

    #[test]
    fn the_import_floor_is_the_exact_number_of_guarded_commands() {
        let files = read_crate_sources();
        assert_eq!(import_rule().floor, 14);
        assert_eq!(guarded_count(&files, import_rule()), import_rule().floor, "a command was added or lost in importacao/: update the floor on purpose");
    }

    #[test]
    fn no_exemption_in_the_real_crate_is_stale() {
        let stale = stale_exemptions(&read_crate_sources()).join("\n");
        assert_eq!(stale, "", "exemption that names no command:\n{stale}");
    }

    #[test]
    fn every_entry_in_the_tables_points_at_a_real_file_or_folder() {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let exists = |segments: &[&str]| {
            let base = src.join(segments.join("/"));
            base.with_extension("rs").exists() || base.join("mod.rs").exists() || base.is_dir()
        };
        for (leaf, prefix) in OWNED.iter().chain(ALLOWED_OUT.iter()) {
            assert!(exists(prefix), "{leaf:?}: `{}` does not exist in src/", prefix.join("::"));
        }
        for (domain, prefix) in DOMAIN_OF {
            assert!(exists(prefix), "{}: `{}` does not exist in src/", domain.name(), prefix.join("::"));
        }
        for (rel, _) in FORBIDDEN {
            assert!(src.join(rel).exists(), "forbidden-rule file `{rel}` does not exist");
        }
        for (rel, prefix) in ALLOWED_IN {
            assert!(src.join(rel).exists(), "entry point `{rel}` does not exist");
            assert!(exists(prefix), "`{}` does not exist in src/", prefix.join("::"));
        }
    }
}
