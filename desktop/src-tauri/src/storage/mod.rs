// Fase 15 — StorageProvider seletivo (spec trazida na Sessão 95, ver PHASE.md). O core do app só
// fala com esta trait, nunca direto com disco/rede/Web3 — a implementação ativa é resolvida em
// runtime a partir de `storage_settings`. Só `LocalFSProvider` existe de verdade nesta fatia;
// `self_hosted`/`managed_cloud`/`decentralized_vault` ficam reservados no enum (e na UI, como
// "em breve") até terem uma implementação real (a última depende da Fase 8/Vault Web3, ainda não
// implementada). Todas as operações são síncronas (mesmo estilo de `std::fs::*` que
// `commands/property.rs`/`commands/thesis.rs` já usavam antes desta fatia) — não há motivo pra
// puxar `async-trait` enquanto o único provider real é o disco local.
mod local_fs;

use std::path::PathBuf;

use sea_orm::{DatabaseConnection, EntityTrait};
use tauri::Manager;

use crate::entity::storage_settings;
use crate::error::AppError;

pub use local_fs::LocalFSProvider;

/// As únicas pastas que o provider gerencia. Em release o banco vivo (`anchor.db`, `-wal`,
/// `-shm`) mora na MESMA pasta base: tudo fora destas duas fica fora do alcance de toda
/// operação do provider local (`write`, `read`, `list`, `delete`, `delete_prefix`,
/// `local_path`, `export_all`) (P40).
pub(crate) const ATTACHMENT_FOLDERS: [&str; 2] = ["asset_attachments", "thesis_attachments"];

/// Maior nome de arquivo (um componente) que o sistema de arquivos aceita: 255 bytes no Linux,
/// 255 unidades UTF-16 no Windows. Medido na unidade da plataforma, porque um nome acentuado ou
/// CJK passa de 255 bytes UTF-8 e ainda cabe no NTFS. Medido no runner (Sessão 470): no
/// Windows e no macOS o limite aceita 255 `ã` (510 bytes) e recusa 256 `x`; no Linux é de 255
/// bytes (128 `ã` já falham). Só medi caracteres do BMP (`x` e `ã`), então "unidades UTF-16" é
/// a leitura mais conservadora e NÃO foi separada de "code points" (emoji, 2 unidades UTF-16,
/// não foi medido no macOS). O `cfg!` que escolhe a unidade não é exercido pelo CI (só roda
/// em Ubuntu); o miolo `has_component_too_long` é testado com as duas unidades.
const MAX_COMPONENT_UNITS: usize = 255;

/// Algum componente do caminho passa do limite de nome desta plataforma? Só o restore usa
/// (para recusar antes do `commit` o que o disco recusaria depois); `read`, `delete`,
/// `local_path` e `export_all` não: um anexo já gravado com um nome longo para o Windows e
/// legítimo ali não pode deixar de abrir nem travar o export (P40).
pub(crate) fn has_component_too_long_for_this_platform(relative_path: &str) -> bool {
    has_component_too_long(relative_path, cfg!(any(windows, target_os = "macos")))
}

/// O miolo de `has_component_too_long_for_this_platform`: `count_utf16` escolhe a unidade
/// (UTF-16 no Windows e no macOS, bytes no Linux).
fn has_component_too_long(relative_path: &str, count_utf16: bool) -> bool {
    std::path::Path::new(relative_path).components().any(|component| {
        let name = component.as_os_str().to_string_lossy();
        let units = if count_utf16 { name.encode_utf16().count() } else { name.len() };
        units > MAX_COMPONENT_UNITS
    })
}

/// O Windows grava este nome como está? Não, se tem `<>:"|?*` ou um caractere de controle
/// (`:` vira stream alternativo do NTFS, o resto dá erro 123), se termina em ponto ou espaço
/// (o Win32 corta, e `x.` colide com `x`) ou se o trecho antes do 1º `.` é um nome de
/// dispositivo (`CON`, `PRN`, `AUX`, `NUL`, `COM1` a `COM9`, `LPT1` a `LPT9`, sem diferenciar
/// caixa). Medido no runner `windows-latest` (Sessão 470): só `NUL` virou dispositivo, `CON` e
/// `COM1` gravaram como arquivo comum; a lista fica completa por cautela, porque o app nunca
/// grava um nome reservado (o nome `{ts}_{hex8}[.ext]` o impede; anexos antigos, `{ts}_{hex8}_{nome}`, também) e a lista só protege contra um
/// backup forjado. Sem `cfg`: quem decide se vale é o chamador (P42).
fn is_name_invalid_on_windows(component: &str) -> bool {
    if component.chars().any(|c| c < ' ' || "<>:\"|?*".contains(c)) {
        return true;
    }
    if component.ends_with(['.', ' ']) {
        return true;
    }
    // O Win32 corta os espaços do fim do trecho antes da extensão (`CON .txt` abre `CON`).
    let stem = component.split('.').next().unwrap_or_default().trim_end_matches(' ');
    let stem = stem.to_ascii_uppercase();
    // `COM¹`, `COM²` e `COM³` (superscritos) também são reservados, pela doc da Microsoft.
    let numbered_device = (stem.starts_with("COM") || stem.starts_with("LPT"))
        && stem.chars().count() == 4
        && stem
            .chars()
            .last()
            .is_some_and(|c| matches!(c, '1'..='9' | '\u{b9}' | '\u{b2}' | '\u{b3}'));
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL") || numbered_device
}

/// Algum componente do caminho (o `id` também) tem um nome que o Windows não grava como está?
pub(crate) fn has_component_invalid_on_windows(relative_path: &str) -> bool {
    std::path::Path::new(relative_path)
        .components()
        .any(|component| is_name_invalid_on_windows(&component.as_os_str().to_string_lossy()))
}

/// Um caminho relativo de anexo só pode descer a partir da base: não vazio, só componentes
/// normais (`asset_attachments/5/a.pdf`), sem NUL nem `\` (que no Linux é nome de arquivo, mas
/// vira separador no Windows) e sem barra no fim, `//` ou `/./` (o `Path` os normaliza e o
/// arquivo acabaria sendo outro). `..`, `.`, raiz (`/x`) e prefixo de drive (`C:\x`) são
/// recusados, porque `base.join("/x")` descarta a base e `base.join("../x")` sai dela. O texto
/// vem de um arquivo de backup ou de uma linha restaurada, ou seja, não é confiável (P40). O
/// caminho não é ecoado no erro. NÃO confere a pasta (veja `validate_attachment_path`) nem o
/// comprimento do nome (veja `has_component_too_long_for_this_platform`).
pub(crate) fn validate_relative_path(relative_path: &str) -> Result<(), AppError> {
    let components: Vec<_> = std::path::Path::new(relative_path).components().collect();
    let well_formed = !relative_path.is_empty()
        && !relative_path.contains(['\0', '\\'])
        && relative_path.split('/').count() == components.len()
        && components
            .iter()
            .all(|component| matches!(component, std::path::Component::Normal(_)));
    if well_formed {
        Ok(())
    } else {
        Err(AppError::InvalidInput(
            "invalid storage path: it must stay inside the app data folder".to_string(),
        ))
    }
}

fn in_attachment_folders(relative_path: &str) -> bool {
    matches!(
        std::path::Path::new(relative_path).components().next(),
        Some(std::path::Component::Normal(first))
            if ATTACHMENT_FOLDERS.iter().any(|folder| first == *folder)
    )
}

/// Um ARQUIVO de anexo, exatamente `pasta/id/nome` (`asset_attachments/5/a.pdf`): é a única
/// forma que o app grava (`property.rs`, `thesis.rs`). O restore ignora o que não for (P40:
/// `anchor.db`, `thesis_attachments/5` que viraria um arquivo no lugar da pasta da tese). Com
/// exatamente 3 componentes, `a` e `a/b` também não coexistem no mesmo backup.
pub(crate) fn is_attachment_file_path(relative_path: &str) -> bool {
    in_attachment_folders(relative_path)
        && std::path::Path::new(relative_path).components().count() == 3
}

/// O que o provider local exige de TODA operação: caminho bem formado e dentro de uma das
/// pastas de anexo.
pub(crate) fn validate_attachment_path(relative_path: &str) -> Result<(), AppError> {
    validate_relative_path(relative_path)?;
    if in_attachment_folders(relative_path) {
        Ok(())
    } else {
        Err(AppError::InvalidInput(
            "invalid storage path: only the attachment folders are managed here".to_string(),
        ))
    }
}

/// Apaga o arquivo de um anexo. Um caminho que não é `pasta/id/nome` (de uma linha restaurada
/// de um backup forjado: `../x`, `anchor.db`, uma pasta) conta como "não há arquivo": o app
/// nunca gravou esse caminho, e o chamador ainda precisa apagar a linha do banco, senão ela
/// fica presa (P40). A decisão é pelo caminho, não pela variante do erro do provider: um erro
/// real de I/O sobe, e um provider futuro não consegue apagar a linha por engano.
pub(crate) fn delete_stored_file(
    provider: &dyn StorageProvider,
    relative_path: &str,
) -> Result<(), AppError> {
    if validate_relative_path(relative_path).is_err() || !is_attachment_file_path(relative_path) {
        return Ok(());
    }
    provider.delete(relative_path)
}

/// Maior extensão (em caracteres) que o nome em disco de um anexo novo mantém.
const MAX_STORED_EXTENSION: usize = 10;

/// Nome em disco de um anexo NOVO: `{ts}_{hex8}` mais a extensão do original, só quando ela é
/// ASCII alfanumérica de até 10 caracteres (em minúsculas). O nome original não entra: já está
/// no banco (`original_file_name`), e um nome em disco só com `[0-9a-z_.]` não depende de NFC,
/// de caractere proibido, de nome reservado do Windows nem do limite de 255 bytes, que o arca
/// recusa (ADR 0011, item 5). A extensão fica para o SO abrir o arquivo com o programa certo.
/// Também não há o que escapar da pasta: o nome não carrega separador.
pub(crate) fn stored_file_name(original_file_name: &str, timestamp_ms: i64, random: u32) -> String {
    let extension = std::path::Path::new(original_file_name)
        .extension()
        .and_then(|e| e.to_str())
        .filter(|e| {
            !e.is_empty()
                && e.len() <= MAX_STORED_EXTENSION
                && e.chars().all(|c| c.is_ascii_alphanumeric())
        })
        .map(str::to_ascii_lowercase);
    match extension {
        Some(e) => format!("{timestamp_ms}_{random:08x}.{e}"),
        None => format!("{timestamp_ms}_{random:08x}"),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StorageProviderKind {
    Local,
    SelfHosted,
    ManagedCloud,
    DecentralizedVault,
}

impl StorageProviderKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            StorageProviderKind::Local => "local",
            StorageProviderKind::SelfHosted => "self_hosted",
            StorageProviderKind::ManagedCloud => "managed_cloud",
            StorageProviderKind::DecentralizedVault => "decentralized_vault",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, AppError> {
        match raw {
            "local" => Ok(StorageProviderKind::Local),
            "self_hosted" => Ok(StorageProviderKind::SelfHosted),
            "managed_cloud" => Ok(StorageProviderKind::ManagedCloud),
            "decentralized_vault" => Ok(StorageProviderKind::DecentralizedVault),
            other => Err(AppError::InvalidInput(format!(
                "unknown storage provider '{other}'"
            ))),
        }
    }
}

/// Onde anexos/documentos financeiros são lidos/escritos. Caminhos são relativos (mesmo formato
/// que `stored_relative_path` já usava, ex. `"asset_attachments/5/xxx.pdf"`) — cada provider
/// decide o que isso significa de verdade (pasta local, upload remoto, blob cifrado no Vault).
pub trait StorageProvider: Send + Sync {
    fn write(&self, relative_path: &str, content: &[u8]) -> Result<(), AppError>;
    fn read(&self, relative_path: &str) -> Result<Vec<u8>, AppError>;
    fn list(&self, prefix: &str) -> Result<Vec<String>, AppError>;
    fn delete(&self, relative_path: &str) -> Result<(), AppError>;
    fn delete_prefix(&self, prefix: &str) -> Result<(), AppError>;

    /// Caminho absoluto no disco local, quando o provider expõe um (só `LocalFSProvider` por
    /// ora) — usado pelo frontend via `convertFileSrc` pra montar preview de anexo.
    fn local_path(&self, _relative_path: &str) -> Option<PathBuf> {
        None
    }

    fn export_all(&self) -> Result<Vec<(String, Vec<u8>)>, AppError>;

    /// Primeira fase do restore: leva os anexos para um lugar de preparo, SEM tocar os arquivos
    /// que já existem. As falhas de gravação do preparo (disco cheio, nome acima do limite, um
    /// destino que é pasta, uma pasta no lugar de outra) acontecem aqui, antes de o restore
    /// mexer no banco. O que só a publicação descobre (permissão da pasta de destino, arquivo
    /// aberto em outro programa, disco cheio do destino quando a pasta de anexos está em outro
    /// volume) volta como `PublishError`, depois do `commit`.
    fn stage_import(&self, files: Vec<(String, Vec<u8>)>) -> Result<StagedImport, AppError>;

    /// Segunda fase, depois do `commit` do banco: coloca cada arquivo preparado no lugar,
    /// tentando todos antes de devolver o erro.
    fn publish_import(&self, staged: StagedImport) -> Result<(), PublishError>;
}

/// Anexos já preparados, esperando o `commit` do banco. Tem a forma do provedor local (hoje o
/// único; um provedor remoto redefine). Campos privados: só `storage` o constrói.
#[must_use]
pub struct StagedImport {
    /// A pasta de preparo (dentro da base do provedor, fora das pastas de anexo).
    dir: PathBuf,
    /// Os caminhos relativos já gravados lá, sem repetição.
    files: Vec<String>,
}

/// Apaga a pasta de preparo SEMPRE, publicado ou não: depois da publicação só sobra o que
/// falhou, e antes dela (um `?` entre o preparo e o `commit`) sobra tudo. Erro de remoção é
/// engolido de propósito: o próximo restore apaga a sobra.
impl Drop for StagedImport {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Quantos arquivos preparados não puderam ser colocados no lugar e o primeiro erro. Dados, sem
/// texto de banco: quem monta a frase para a pessoa é o restore.
#[derive(Debug)]
pub struct PublishError {
    pub failed: usize,
    pub first: String,
}

/// Resolve o provider configurado em `storage_settings` (default `local` se a tabela estiver
/// vazia: linha única, ausente = valor padrão).
pub async fn resolve_active_provider(
    app: &tauri::AppHandle,
    db: &DatabaseConnection,
) -> Result<Box<dyn StorageProvider>, AppError> {
    let row = storage_settings::Entity::find().one(db).await?;
    let kind = match row {
        Some(r) => StorageProviderKind::parse(&r.provider)?,
        None => StorageProviderKind::Local,
    };

    match kind {
        StorageProviderKind::Local => {
            let base_dir = app.path().app_data_dir().map_err(|e| {
                AppError::InvalidInput(format!("could not resolve app data dir: {e}"))
            })?;
            Ok(Box::new(LocalFSProvider::new(base_dir)))
        }
        other => Err(AppError::InvalidInput(format!(
            "storage provider '{}' is not implemented yet",
            other.as_str()
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TS: i64 = 1_700_000_000_000;

    // O nome em disco de um anexo novo não carrega o nome original (que já está no banco, em
    // `original_file_name`): `{ts}_{hex8}` mais a extensão do original, só quando ela é ASCII
    // alfanumérica de até 10 caracteres, em minúsculas (ADR 0011, item 5: o arca recusa nome fora
    // de NFC, com `: ? * " < > |`, caractere de formato ou acima de 255 bytes).
    #[test]
    fn stored_name_is_timestamp_hex_and_the_lowercased_extension() {
        assert_eq!(stored_file_name("relatorio.pdf", TS, 0xabc), "1700000000000_00000abc.pdf");
        assert_eq!(stored_file_name("ESCRITURA.PDF", TS, 0xabc), "1700000000000_00000abc.pdf");
        assert_eq!(stored_file_name("a.tar.gz", TS, 1), "1700000000000_00000001.gz");
    }

    #[test]
    fn stored_name_has_no_extension_when_the_original_has_none_or_a_bad_one() {
        let sem_extensao = "1700000000000_00000abc";
        let casos = [
            "LEIAME",
            ".pdf",
            "x.",
            "..",
            "foto.ção",
            "x.p\\df",
            "x.abcdefghijk",
            "x.pd f",
        ];
        let errados: Vec<String> = casos
            .iter()
            .filter(|c| stored_file_name(c, TS, 0xabc) != sem_extensao)
            .map(|c| format!("{c:?} -> {:?}", stored_file_name(c, TS, 0xabc)))
            .collect();
        assert!(errados.is_empty(), "{errados:#?}");
        // limite exato: 10 caracteres entram, 11 não
        assert_eq!(stored_file_name("x.abcdefghij", TS, 0xabc), "1700000000000_00000abc.abcdefghij");
    }

    #[test]
    fn stored_name_never_carries_the_original_name_whatever_it_is() {
        let enorme = format!("{}.pdf", "ã".repeat(300));
        let nfd = "acao\u{0303}.pdf".to_string(); // `o` + til combinante: não está em NFC
        let casos = [
            "a:b?c*d\"e<f>g|h.pdf".to_string(),
            "doc\u{202e}fdp.exe".to_string(),
            "../../etc/passwd".to_string(),
            r"a\b\c.pdf".to_string(),
            "NUL.txt".to_string(),
            "com1.pdf".to_string(),
            enorme,
            nfd,
        ];
        let errados: Vec<String> = casos
            .iter()
            .filter_map(|c| {
                let nome = stored_file_name(c, TS, 0xabc);
                let so_ascii_seguro = nome
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '.');
                let caminho = format!("asset_attachments/1/{nome}");
                let aceito = so_ascii_seguro
                    && validate_attachment_path(&caminho).is_ok()
                    && !has_component_invalid_on_windows(&caminho)
                    && !has_component_too_long_for_this_platform(&caminho)
                    && nome.starts_with("1700000000000_00000abc");
                (!aceito).then(|| format!("{c:?} -> {nome:?}"))
            })
            .collect();
        assert!(errados.is_empty(), "{errados:#?}");
    }

    #[test]
    fn two_attachments_with_the_same_original_name_get_different_stored_names() {
        assert_ne!(stored_file_name("a.pdf", TS, 1), stored_file_name("a.pdf", TS, 2));
        assert_ne!(stored_file_name("a.pdf", TS, 1), stored_file_name("a.pdf", TS + 1, 1));
    }

    #[test]
    fn parse_accepts_all_known_providers() {
        assert_eq!(StorageProviderKind::parse("local").unwrap(), StorageProviderKind::Local);
        assert_eq!(
            StorageProviderKind::parse("self_hosted").unwrap(),
            StorageProviderKind::SelfHosted
        );
        assert_eq!(
            StorageProviderKind::parse("managed_cloud").unwrap(),
            StorageProviderKind::ManagedCloud
        );
        assert_eq!(
            StorageProviderKind::parse("decentralized_vault").unwrap(),
            StorageProviderKind::DecentralizedVault
        );
    }

    #[test]
    fn parse_rejects_unknown_provider() {
        let err = StorageProviderKind::parse("dropbox").unwrap_err();
        assert!(matches!(err, AppError::InvalidInput(msg) if msg.contains("dropbox")));
    }

    #[test]
    fn as_str_round_trips_through_parse() {
        for kind in [
            StorageProviderKind::Local,
            StorageProviderKind::SelfHosted,
            StorageProviderKind::ManagedCloud,
            StorageProviderKind::DecentralizedVault,
        ] {
            assert_eq!(StorageProviderKind::parse(kind.as_str()).unwrap(), kind);
        }
    }

    // P40: o que o provider local aceita (`validate_attachment_path`). `ok` são caminhos que o
    // app grava de verdade (inclusive nomes com acento, espaço e `..` DENTRO do nome); `deny`
    // são fugas da base, o banco vivo e caminhos que o `Path` normalizaria para outro arquivo.
    #[test]
    fn validate_attachment_path_accepts_what_the_app_writes_and_refuses_the_rest() {
        // O comprimento do nome NÃO é assunto deste validador (veja o teste logo abaixo): um
        // nome de 300 bytes acentuados ainda cabe no NTFS e não pode deixar de abrir.
        let longest_ok = format!("asset_attachments/1/{}", "x".repeat(255));
        let long_for_linux = format!("asset_attachments/1/{}", "ã".repeat(150));
        let ok = [
            long_for_linux.as_str(),
            "asset_attachments/1/a.pdf",
            "thesis_attachments/-5/relatório final.pdf",
            "asset_attachments/1/a..b.pdf",
            "asset_attachments", // a própria pasta: `list` e `export_all`
            longest_ok.as_str(),
        ];
        let deny = [
            "",
            "anchor.db",
            "anchor.db-wal",
            "asset_attachments2/x",
            "asset_attachments.bak/x",
            "../escape.txt",
            "asset_attachments/../../escape.txt",
            "asset_attachments/../anchor.db",
            "/etc/passwd",
            "asset_attachments/1/",
            "asset_attachments//1/a.pdf",
            "asset_attachments/./1/a.pdf",
            "asset_attachments/1\\..\\..\\anchor.db",
            "asset_attachments/1/a\0b.pdf",
        ];

        let mut errors: Vec<String> = ok
            .iter()
            .filter(|path| validate_attachment_path(path).is_err())
            .map(|path| format!("refused a valid path: {path:?}"))
            .collect();
        errors.extend(
            deny.iter()
                .filter(|path| validate_attachment_path(path).is_ok())
                .map(|path| format!("accepted an invalid path: {path:?}")),
        );
        assert!(errors.is_empty(), "{errors:#?}");
    }

    // O limite de nome é da plataforma: 255 bytes no Linux, 255 unidades UTF-16 no Windows e no
    // macOS (medido no runner, Sessão 470: no macOS 255 `ã` = 510 bytes gravam; no Linux 128
    // `ã` = 256 bytes já falham).
    #[test]
    fn a_component_is_too_long_only_past_the_platform_limit() {
        let at_limit = format!("asset_attachments/1/{}", "x".repeat(255));
        let past_limit = format!("asset_attachments/1/{}", "x".repeat(256));
        // 150 `ã` = 150 unidades UTF-16 (cabe no Windows e no macOS) e 300 bytes UTF-8 (não cabe
        // no Linux).
        let accented = format!("asset_attachments/1/{}", "ã".repeat(150));

        assert!(!has_component_too_long_for_this_platform(&at_limit));
        assert!(has_component_too_long_for_this_platform(&past_limit));
        assert_eq!(
            has_component_too_long_for_this_platform(&accented),
            !cfg!(any(windows, target_os = "macos"))
        );
    }

    // O miolo, com a unidade escolhida à mão: o que o CI (só Ubuntu) não alcança pelo `cfg!`.
    // Cada caso é (caminho, conta em UTF-16?, está longo demais?).
    #[test]
    fn a_component_length_is_counted_in_the_unit_it_is_told_to() {
        let under = |name: String| format!("asset_attachments/1/{name}");
        let cases = [
            (under("x".repeat(255)), true, false),
            (under("x".repeat(255)), false, false),
            (under("x".repeat(256)), true, true),
            (under("x".repeat(256)), false, true),
            (under("ã".repeat(127)), false, false),  // 254 bytes
            (under("ã".repeat(128)), false, true),   // 256 bytes
            (under("ã".repeat(128)), true, false),   // 128 unidades UTF-16
            (under("ã".repeat(255)), true, false),   // 255 unidades UTF-16 (medido no macOS)
            (under("ã".repeat(256)), true, true),    // 256 unidades UTF-16
            // Fora do BMP, 1 caractere são 2 unidades UTF-16: contar caracteres daria 128.
            (under("😀".repeat(127)), true, false),  // 254 unidades
            (under("😀".repeat(128)), true, true),   // 256 unidades (128 caracteres)
            (format!("asset_attachments/{}/a.pdf", "x".repeat(256)), true, true), // o id também
        ];

        let errors: Vec<String> = cases
            .iter()
            .filter(|(path, utf16, expected)| has_component_too_long(path, *utf16) != *expected)
            .map(|(path, utf16, expected)| {
                format!("utf16={utf16} esperava {expected} para um caminho de {} bytes", path.len())
            })
            .collect();
        assert!(errors.is_empty(), "{errors:#?}");
    }

    // P42: o que o Windows não grava como o Linux (medido no runner, Sessão 470): `:` vira stream
    // do NTFS (arquivo de 0 bytes na listagem), `?<>|"*` e controle dão erro 123, ponto e espaço
    // no fim são cortados, e `NUL` é dispositivo (`CON`/`COM1` gravaram como arquivo comum, mas
    // ficam na lista por cautela: o app nunca grava um nome reservado, o prefixo numérico impede).
    // Cada recusado tem um irmão aceito logo abaixo.
    #[test]
    fn a_name_the_windows_would_not_store_as_is_is_invalid_there() {
        let refused = [
            "1700_ab_Relatório: 2024.pdf",
            "a:b",
            "1700_ab_Qual é?.pdf",
            "a<b",
            "a>b",
            "a|b",
            "a\"b",
            "a*b",
            "c\u{1}d",
            "c\u{1f}d",
            "x.",
            "x ",
            "1700_ab_x.",
            "CON",
            "con",
            "con.txt",
            "NUL",
            "nul.pdf",
            "PRN",
            "AUX",
            "COM1",
            "COM9",
            "com5.txt",
            "LPT1",
            "LPT9",
            // Superscritos que a doc da Microsoft lista como reservados (não medidos no runner),
            // e o espaço antes da extensão, que o Win32 corta.
            "COM\u{b9}",
            "LPT\u{b2}.txt",
            "COM\u{b3}",
            "NUL .pdf",
            "CON .txt",
        ];
        let accepted = [
            "1700_ab_Relatório 2024.pdf",
            "ab",
            "1700_ab_Qual é.pdf",
            "a b",
            "c d",
            "x.y",
            "a..b",
            ".hidden",
            "1700_ab_CON",
            "CONSOLE.pdf",
            "NULL",
            // `COM0` e `LPT0` ficam de fora de propósito: não foram medidos, e a doc da
            // Microsoft pode listá-los. O teste não afirma nada sobre eles.
            "COM10",
            "COM11",
            "LPT12.txt",
            " CON.txt",
            "ã",
            "1",
        ];

        let mut errors: Vec<String> = refused
            .iter()
            .filter(|name| !is_name_invalid_on_windows(name))
            .map(|name| format!("aceitou um nome que o Windows recusa: {name:?}"))
            .collect();
        errors.extend(
            accepted
                .iter()
                .filter(|name| is_name_invalid_on_windows(name))
                .map(|name| format!("recusou um nome que o Windows grava: {name:?}")),
        );
        assert!(errors.is_empty(), "{errors:#?}");
    }

    // Todos os componentes contam, não só o nome: o `id` forjado também.
    #[test]
    fn every_component_of_the_path_is_checked_for_windows_names() {
        let cases = [
            ("asset_attachments/1/1700_ab_ok.pdf", false),
            ("asset_attachments/1/1700_ab_a:b", true),
            ("asset_attachments/a:b/1700_ab_ok.pdf", true),
            ("thesis_attachments/CON/1700_ab_ok.pdf", true),
            ("asset_attachments/1/1700_ab_ok.", true),
        ];

        let errors: Vec<String> = cases
            .iter()
            .filter(|(path, expected)| has_component_invalid_on_windows(path) != *expected)
            .map(|(path, expected)| format!("{path:?} deveria dar {expected}"))
            .collect();
        assert!(errors.is_empty(), "{errors:#?}");
    }

    #[test]
    fn is_attachment_file_path_is_exactly_folder_id_name() {
        let yes = ["asset_attachments/1/a.pdf", "thesis_attachments/5/b.pdf"];
        let no = [
            "asset_attachments",
            "asset_attachments/1",
            "thesis_attachments/5",
            "asset_attachments/1/a.pdf/x",
            "anchor.db",
            "asset_attachments2/1/a.pdf",
        ];

        let mut errors: Vec<String> = yes
            .iter()
            .filter(|path| !is_attachment_file_path(path))
            .map(|path| format!("rejected {path:?}"))
            .collect();
        errors.extend(
            no.iter()
                .filter(|path| is_attachment_file_path(path))
                .map(|path| format!("accepted {path:?}")),
        );
        assert!(errors.is_empty(), "{errors:#?}");
    }

    // Provider falso cujo `delete` sempre falha com erro de I/O e anota as chamadas.
    struct FailingDelete {
        calls: std::sync::Mutex<Vec<String>>,
    }

    impl StorageProvider for FailingDelete {
        fn write(&self, _: &str, _: &[u8]) -> Result<(), AppError> {
            unreachable!()
        }
        fn read(&self, _: &str) -> Result<Vec<u8>, AppError> {
            unreachable!()
        }
        fn list(&self, _: &str) -> Result<Vec<String>, AppError> {
            unreachable!()
        }
        fn delete(&self, relative_path: &str) -> Result<(), AppError> {
            self.calls.lock().unwrap().push(relative_path.to_owned());
            Err(std::io::Error::other("disk on fire").into())
        }
        fn delete_prefix(&self, _: &str) -> Result<(), AppError> {
            unreachable!()
        }
        fn export_all(&self) -> Result<Vec<(String, Vec<u8>)>, AppError> {
            unreachable!()
        }
        fn stage_import(&self, _: Vec<(String, Vec<u8>)>) -> Result<StagedImport, AppError> {
            unreachable!()
        }
        fn publish_import(&self, _: StagedImport) -> Result<(), PublishError> {
            unreachable!()
        }
    }

    #[test]
    fn delete_stored_file_lets_a_real_io_error_through_and_skips_paths_the_app_never_wrote() {
        let provider = FailingDelete { calls: std::sync::Mutex::new(Vec::new()) };

        let real = delete_stored_file(&provider, "asset_attachments/1/a.pdf");
        let never_written = ["../x", "anchor.db", "asset_attachments/1", "thesis_attachments", ""]
            .map(|path| (path, delete_stored_file(&provider, path)));

        let calls = provider.calls.lock().unwrap().clone();
        let mut errors = Vec::new();
        if !matches!(&real, Err(AppError::Io(_))) {
            errors.push(format!("a real I/O error did not come through: {real:?}"));
        }
        for (path, result) in &never_written {
            if result.is_err() {
                errors.push(format!("{path:?} should count as nothing to delete: {result:?}"));
            }
        }
        if calls != vec!["asset_attachments/1/a.pdf".to_owned()] {
            errors.push(format!("the provider was asked to delete: {calls:?}"));
        }
        assert!(errors.is_empty(), "{errors:#?}");
    }
}

// MEDIÇÃO DESCARTÁVEL (PR `mut/medicao-vacuum-into`, NÃO MESCLAR): o que o SQLite embutido faz com
// `VACUUM INTO` pelo sea-orm, com WAL e com escrita concorrente (ADR 0011, passo 1 da Fase 5).
// Termina em `panic!` com a tabela, porque o `cargo test` captura a saída de um teste verde.
#[cfg(test)]
mod medicao_vacuum_into {
    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    use rand::rngs::OsRng;
    use rand::RngCore;
    use sea_orm::{
        ConnectionTrait, Database, DatabaseConnection, DbBackend, Statement, Value,
    };

    async fn connect(path: &Path) -> DatabaseConnection {
        Database::connect(format!("sqlite://{}?mode=rwc", path.display())).await.unwrap()
    }

    async fn scalar(db: &DatabaseConnection, sql: &str) -> String {
        match db.query_one_raw(Statement::from_string(DbBackend::Sqlite, sql.to_owned())).await {
            Ok(Some(row)) => row
                .try_get_by_index::<String>(0)
                .or_else(|_| row.try_get_by_index::<i64>(0).map(|n| n.to_string()))
                .unwrap_or_else(|e| format!("<coluna: {e}>")),
            Ok(None) => "<sem linha>".to_owned(),
            Err(e) => format!("<erro: {e}>"),
        }
    }

    fn size(path: &Path) -> String {
        std::fs::metadata(path).map(|m| m.len().to_string()).unwrap_or_else(|_| "ausente".to_owned())
    }

    async fn vacuum_literal(db: &DatabaseConnection, dest: &Path) -> String {
        match db.execute_unprepared(&format!("VACUUM INTO '{}'", dest.display())).await {
            Ok(_) => "ok".to_owned(),
            Err(e) => format!("ERRO: {e}"),
        }
    }

    async fn vacuum_param(db: &DatabaseConnection, dest: &Path) -> String {
        let stmt = Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "VACUUM INTO ?",
            [Value::from(dest.display().to_string())],
        );
        match db.execute_raw(stmt).await {
            Ok(_) => "ok".to_owned(),
            Err(e) => format!("ERRO: {e}"),
        }
    }

    async fn describe(path: &Path) -> String {
        let db = connect(path).await;
        let rows = scalar(&db, "SELECT COUNT(*) FROM t").await;
        let max = scalar(&db, "SELECT MAX(id) FROM t").await;
        let integrity = scalar(&db, "PRAGMA integrity_check").await;
        let mode = scalar(&db, "PRAGMA journal_mode").await;
        format!("linhas={rows} max_id={max} integrity={integrity} journal_mode={mode}")
    }

    #[tokio::test]
    async fn medicao() {
        let dir = std::env::temp_dir().join(format!("anchor_medicao_{:08x}", OsRng.next_u32()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("src.db");
        let mut out: Vec<String> = Vec::new();

        // (b) conexão igual à do app (`db.rs:77`): o sqlx liga WAL sozinho?
        let db = connect(&src).await;
        out.push(format!("b. journal_mode do sqlx sem pedir nada: {}", scalar(&db, "PRAGMA journal_mode").await));
        out.push(format!("b. SELECT sqlite_version(): {}", scalar(&db, "SELECT sqlite_version()").await));
        db.execute_unprepared("CREATE TABLE t (id INTEGER PRIMARY KEY, v BLOB)").await.unwrap();
        db.execute_unprepared(
            "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM c WHERE x<2000) \
             INSERT INTO t(v) SELECT randomblob(1024) FROM c",
        )
        .await
        .unwrap();
        out.push(format!(
            "b. depois de 2000 linhas de 1 KiB: src.db={} src.db-wal={} src.db-shm={}",
            size(&src),
            size(&dir.join("src.db-wal")),
            size(&dir.join("src.db-shm"))
        ));
        out.push(format!("a0. origem: {}", describe_with(&db).await));

        // (a7) copiar só o `.db` com o app aberto: o que falta?
        let only_db = dir.join("copia_so_db.db");
        std::fs::copy(&src, &only_db).unwrap();
        out.push(format!("a7. cópia só do .db: {}", describe(&only_db).await));

        // (a1) VACUUM INTO literal, pool do app aberto
        let v1 = dir.join("v1.db");
        out.push(format!("a1. VACUUM INTO literal: {}", vacuum_literal(&db, &v1).await));
        out.push(format!("a1. destino v1.db={} sobra -wal={}: {}", size(&v1), size(&dir.join("v1.db-wal")), describe(&v1).await));
        // (a2) destino que já existe
        out.push(format!("a2. VACUUM INTO no mesmo destino de novo: {}", vacuum_literal(&db, &v1).await));
        // (a3) por parâmetro
        let v2 = dir.join("v2.db");
        out.push(format!("a3. VACUUM INTO ? (parâmetro): {}", vacuum_param(&db, &v2).await));
        out.push(format!("a3. v2.db: {}", describe(&v2).await));
        // (a4) caminho com aspa simples
        let q1 = dir.join("it's.db");
        let q2 = dir.join("it's2.db");
        out.push(format!("a4. aspa simples, literal: {}", vacuum_literal(&db, &q1).await));
        out.push(format!("a4. aspa simples, parâmetro: {}", vacuum_param(&db, &q2).await));
        out.push(format!("a4. existem: literal={} parametro={}", size(&q1), size(&q2)));

        // (a5) escrita concorrente por OUTRO pool enquanto o VACUUM INTO roda
        let writer = connect(&src).await;
        let progress = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicUsize::new(0));
        let (p, s) = (progress.clone(), stop.clone());
        let task = tokio::spawn(async move {
            let mut errors = 0usize;
            while s.load(Ordering::SeqCst) == 0 {
                match writer.execute_unprepared("INSERT INTO t(v) VALUES (randomblob(1024))").await {
                    Ok(_) => {
                        p.fetch_add(1, Ordering::SeqCst);
                    }
                    Err(_) => errors += 1,
                }
                tokio::task::yield_now().await;
            }
            errors
        });
        while progress.load(Ordering::SeqCst) < 50 {
            tokio::task::yield_now().await;
        }
        let at_start = progress.load(Ordering::SeqCst);
        let vc = dir.join("vc.db");
        let result = vacuum_literal(&db, &vc).await;
        let at_end = progress.load(Ordering::SeqCst);
        stop.store(1, Ordering::SeqCst);
        let write_errors = task.await.unwrap();
        out.push(format!(
            "a5. VACUUM INTO com escritor concorrente: {result}; inserts do escritor no início={at_start} no fim={at_end} (diferença>0 = houve sobreposição); erros do escritor={write_errors}"
        ));
        out.push(format!("a5. vc.db: {}", describe(&vc).await));
        out.push(format!("a5. origem no fim: {}", describe_with(&db).await));

        std::fs::remove_dir_all(&dir).ok();
        panic!("MEDICAO (descartável, falha de propósito):\n{}", out.join("\n"));
    }

    async fn describe_with(db: &DatabaseConnection) -> String {
        let rows = scalar(db, "SELECT COUNT(*) FROM t").await;
        let max = scalar(db, "SELECT MAX(id) FROM t").await;
        format!("linhas={rows} max_id={max}")
    }
}
