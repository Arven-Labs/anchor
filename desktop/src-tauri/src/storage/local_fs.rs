use std::path::{Path, PathBuf};

use super::{
    validate_attachment_path, PublishError, StagedImport, StorageProvider, ATTACHMENT_FOLDERS,
};
use crate::error::AppError;

/// Default `StorageProvider` — grava direto num diretório do disco local (`app_data_dir()` em
/// produção). Mesmo comportamento em disco que `commands/property.rs`/`commands/thesis.rs` já
/// tinham antes desta fatia, só que por trás da trait em vez de `std::fs::*` espalhado.
pub struct LocalFSProvider {
    base_dir: PathBuf,
}

impl LocalFSProvider {
    pub fn new(base_dir: PathBuf) -> Self {
        Self { base_dir }
    }

    /// Toda operação passa por aqui: o caminho relativo vem de um backup ou de uma linha
    /// restaurada, então é validado antes de virar caminho de disco, e só as pastas de anexo
    /// são alcançáveis (o banco vivo mora na mesma base) (P40).
    fn resolve(&self, relative_path: &str) -> Result<PathBuf, AppError> {
        validate_attachment_path(relative_path)?;
        Ok(self.base_dir.join(relative_path))
    }
}

/// A pasta de preparo do restore: dentro da base, fora das pastas de anexo, então o
/// `export_all` nunca a lista. Nome fixo: a trava do comando garante um restore por vez NESTE
/// processo; duas instâncias do app (não há plugin de instância única) não são protegidas, e a
/// segunda apagaria o preparo da primeira (limite escrito no PENDING).
const STAGING_DIR: &str = ".anchor-restore";

/// `rename`, e, quando o destino está em outro volume (uma pasta de anexos que é link ou
/// montagem para outro disco), copia: o `write` de antes funcionava nesse layout. A origem
/// não é apagada aqui, o `Drop` do `StagedImport` apaga a pasta de preparo inteira. O CI não
/// exerce o desvio para outro volume (um volume só); a cópia em si é testada à parte.
fn move_file(from: &Path, to: &Path) -> std::io::Result<()> {
    match std::fs::rename(from, to) {
        Err(err) if err.kind() == std::io::ErrorKind::CrossesDevices => copy_into_place(from, to),
        other => other,
    }
}

/// Copia para um temporário na pasta do destino e o renomeia por cima: uma falha no meio deixa o
/// arquivo antigo inteiro, e um link no destino é trocado, não atravessado. O temporário tem
/// nome fixo (um restore por vez neste processo); se o app morrer no meio, ele sobra na pasta de
/// anexos até a próxima cópia ali.
fn copy_into_place(from: &Path, to: &Path) -> std::io::Result<()> {
    let tmp = to.with_file_name(".anchor-move.tmp");
    let _ = std::fs::remove_file(&tmp);
    let result = std::fs::copy(from, &tmp).and_then(|_| std::fs::rename(&tmp, to));
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// Apaga a sobra de um restore que morreu entre o `commit` e a publicação. Um link simbólico
/// com esse nome é removido como link, sem seguir o destino (o `remove_dir_all` do `std` não
/// segue links).
fn remove_leftover(dir: &Path) -> Result<(), AppError> {
    match std::fs::symlink_metadata(dir) {
        Ok(meta) if meta.is_dir() => Ok(std::fs::remove_dir_all(dir)?),
        Ok(_) => Ok(std::fs::remove_file(dir)?),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err.into()),
    }
}

fn walk(dir: &Path, base: &Path, out: &mut Vec<String>) -> Result<(), AppError> {
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            walk(&path, base, out)?;
        } else {
            let relative = path.strip_prefix(base).unwrap_or(&path);
            out.push(relative.to_string_lossy().replace('\\', "/"));
        }
    }
    Ok(())
}

impl StorageProvider for LocalFSProvider {
    fn write(&self, relative_path: &str, content: &[u8]) -> Result<(), AppError> {
        let dest = self.resolve(relative_path)?;
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(dest, content)?;
        Ok(())
    }

    fn read(&self, relative_path: &str) -> Result<Vec<u8>, AppError> {
        Ok(std::fs::read(self.resolve(relative_path)?)?)
    }

    fn list(&self, prefix: &str) -> Result<Vec<String>, AppError> {
        let root = self.resolve(prefix)?;
        let mut out = Vec::new();
        if root.is_dir() {
            walk(&root, &self.base_dir, &mut out)?;
        } else if root.is_file() {
            out.push(prefix.to_string());
        }
        Ok(out)
    }

    fn delete(&self, relative_path: &str) -> Result<(), AppError> {
        let path = self.resolve(relative_path)?;
        if path.exists() {
            std::fs::remove_file(path)?;
        }
        Ok(())
    }

    fn delete_prefix(&self, prefix: &str) -> Result<(), AppError> {
        let path = self.resolve(prefix)?;
        if path.exists() {
            std::fs::remove_dir_all(path)?;
        }
        Ok(())
    }

    fn local_path(&self, relative_path: &str) -> Option<PathBuf> {
        self.resolve(relative_path).ok()
    }

    fn export_all(&self) -> Result<Vec<(String, Vec<u8>)>, AppError> {
        // Só as pastas de anexo: a base também tem o banco vivo (P40).
        let mut paths = Vec::new();
        for folder in ATTACHMENT_FOLDERS {
            paths.extend(self.list(folder)?);
        }
        paths
            .into_iter()
            .map(|path| {
                let bytes = self.read(&path)?;
                Ok((path, bytes))
            })
            .collect()
    }

    fn stage_import(&self, files: Vec<(String, Vec<u8>)>) -> Result<StagedImport, AppError> {
        let dir = self.base_dir.join(STAGING_DIR);
        remove_leftover(&dir)?;

        // Criado antes do primeiro arquivo: qualquer `?` abaixo devolve o `StagedImport` ao
        // `Drop`, que apaga o preparo, e o banco nem foi tocado.
        let mut staged = StagedImport { dir, files: Vec::new() };
        let mut seen = std::collections::HashSet::new();
        for (path, bytes) in files {
            let destination = self.resolve(&path)?;
            // Uma pasta no lugar do arquivo: o `rename` da publicação não a substitui, e o
            // `write` de antes falhava depois do `commit`.
            if std::fs::symlink_metadata(&destination).is_ok_and(|meta| meta.is_dir()) {
                return Err(AppError::InvalidInput(format!(
                    "cannot restore {path}: a folder with that name is in the way (nothing \
                     was restored)"
                )));
            }
            // Cria as pastas finais já aqui: uma pasta que existe como arquivo falha agora.
            if let Some(parent) = destination.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let staging_path = staged.dir.join(&path);
            if let Some(parent) = staging_path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&staging_path, bytes)?;
            // Caminho repetido no backup: o último conteúdo vence, como na gravação direta.
            if seen.insert(path.clone()) {
                staged.files.push(path);
            }
        }
        Ok(staged)
    }

    fn publish_import(&self, staged: StagedImport) -> Result<(), PublishError> {
        let mut failed = 0;
        let mut first = String::new();
        // Tenta todos, sem parar no primeiro: cada arquivo que entra é um a menos para refazer.
        for path in &staged.files {
            let moved = self
                .resolve(path)
                .and_then(|destination| Ok(move_file(&staged.dir.join(path), &destination)?));
            if let Err(err) = moved {
                failed += 1;
                if first.is_empty() {
                    first = format!("{path}: {err}");
                }
            }
        }
        if failed == 0 {
            Ok(())
        } else {
            Err(PublishError { failed, first })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::rngs::OsRng;
    use rand::RngCore;

    fn temp_provider() -> (LocalFSProvider, PathBuf) {
        let dir = std::env::temp_dir().join(format!("anchor_storage_test_{:08x}", OsRng.next_u32()));
        (LocalFSProvider::new(dir.clone()), dir)
    }

    #[test]
    fn write_then_read_round_trips() {
        let (provider, dir) = temp_provider();
        provider.write("asset_attachments/1/a.pdf", b"hello").unwrap();
        assert_eq!(provider.read("asset_attachments/1/a.pdf").unwrap(), b"hello");
        std::fs::remove_dir_all(&dir).ok();
    }

    // P43 (4): a cópia entre volumes troca o arquivo, não escreve por cima dele. Um hard link
    // para o arquivo antigo mostra a diferença: ele só muda se a cópia truncar o destino.
    #[test]
    fn the_cross_volume_copy_replaces_the_destination_instead_of_rewriting_it() {
        let (_, dir) = temp_provider();
        std::fs::create_dir_all(dir.join("d")).unwrap();
        std::fs::write(dir.join("new"), b"new").unwrap();
        std::fs::write(dir.join("d/a.pdf"), b"old").unwrap();
        std::fs::hard_link(dir.join("d/a.pdf"), dir.join("witness")).unwrap();

        copy_into_place(&dir.join("new"), &dir.join("d/a.pdf")).unwrap();

        let dest = std::fs::read(dir.join("d/a.pdf")).unwrap();
        let witness = std::fs::read(dir.join("witness")).unwrap();
        let entries = std::fs::read_dir(dir.join("d")).unwrap().count();
        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(dest, b"new");
        assert_eq!(witness, b"old", "o arquivo antigo foi reescrito no lugar");
        assert_eq!(entries, 1, "sobrou arquivo temporário");
    }

    #[test]
    fn a_cross_volume_copy_that_fails_keeps_the_old_file() {
        let (_, dir) = temp_provider();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.pdf"), b"old").unwrap();

        let result = copy_into_place(&dir.join("missing"), &dir.join("a.pdf"));

        let dest = std::fs::read(dir.join("a.pdf"));
        std::fs::remove_dir_all(&dir).ok();
        assert!(result.is_err());
        assert_eq!(dest.unwrap(), b"old");
    }

    #[test]
    fn a_cross_volume_copy_that_cannot_be_renamed_leaves_no_temporary() {
        let (_, dir) = temp_provider();
        std::fs::create_dir_all(dir.join("d/a.pdf")).unwrap();
        std::fs::write(dir.join("new"), b"new").unwrap();

        let result = copy_into_place(&dir.join("new"), &dir.join("d/a.pdf"));

        let entries = std::fs::read_dir(dir.join("d")).unwrap().count();
        std::fs::remove_dir_all(&dir).ok();
        assert!(result.is_err());
        assert_eq!(entries, 1, "sobrou arquivo temporário");
    }

    #[cfg(unix)]
    #[test]
    fn the_cross_volume_copy_replaces_a_link_instead_of_writing_through_it() {
        let (_, dir) = temp_provider();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("new"), b"new").unwrap();
        std::fs::write(dir.join("outside"), b"keep").unwrap();
        std::os::unix::fs::symlink(dir.join("outside"), dir.join("a.pdf")).unwrap();

        copy_into_place(&dir.join("new"), &dir.join("a.pdf")).unwrap();

        let outside = std::fs::read(dir.join("outside")).unwrap();
        let is_link = std::fs::symlink_metadata(dir.join("a.pdf")).unwrap().is_symlink();
        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(outside, b"keep", "a cópia escreveu através do link");
        assert!(!is_link, "o link continua no destino");
    }

    #[test]
    fn delete_is_idempotent_for_missing_file() {
        let (provider, dir) = temp_provider();
        provider.delete("asset_attachments/1/missing.pdf").unwrap();
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn delete_prefix_removes_whole_subtree() {
        let (provider, dir) = temp_provider();
        provider.write("thesis_attachments/9/a.pdf", b"a").unwrap();
        provider.write("thesis_attachments/9/b.pdf", b"b").unwrap();
        provider.delete_prefix("thesis_attachments/9").unwrap();
        assert!(provider.list("thesis_attachments/9").unwrap().is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn export_all_then_stage_and_publish_recreates_every_file() {
        let (source, source_dir) = temp_provider();
        source.write("asset_attachments/1/a.pdf", b"a").unwrap();
        source.write("asset_attachments/2/b.pdf", b"b").unwrap();

        let (target, target_dir) = temp_provider();
        let exported = source.export_all().unwrap();
        let staged = target.stage_import(exported).unwrap();
        target.publish_import(staged).unwrap();

        assert_eq!(target.read("asset_attachments/1/a.pdf").unwrap(), b"a");
        assert_eq!(target.read("asset_attachments/2/b.pdf").unwrap(), b"b");

        std::fs::remove_dir_all(&source_dir).ok();
        std::fs::remove_dir_all(&target_dir).ok();
    }

    // O preparo guarda os bytes fora das pastas de anexo e não toca o destino: o arquivo antigo
    // continua com o conteúdo antigo até a publicação. (Premissa antes da asserção: o preparo
    // existe, senão "não tocou o destino" passaria sobre um esqueleto que não faz nada.)
    #[test]
    fn stage_import_keeps_the_bytes_in_a_staging_folder_and_leaves_the_destination_alone() {
        let (provider, dir) = temp_provider();
        provider.write("asset_attachments/1/a.pdf", b"old").unwrap();

        let staged = provider
            .stage_import(vec![("asset_attachments/1/a.pdf".to_owned(), b"new".to_vec())])
            .unwrap();

        let in_staging = std::fs::read(dir.join(".anchor-restore/asset_attachments/1/a.pdf")).ok();
        let destination = provider.read("asset_attachments/1/a.pdf").ok();
        let exported: Vec<String> =
            provider.export_all().unwrap().into_iter().map(|(path, _)| path).collect();
        drop(staged);
        std::fs::remove_dir_all(&dir).ok();
        let mut errors = Vec::new();
        if in_staging.as_deref() != Some(b"new".as_slice()) {
            errors.push(format!("the staging folder does not hold the new bytes: {in_staging:?}"));
        }
        if destination.as_deref() != Some(b"old".as_slice()) {
            errors.push(format!("the destination was touched by stage_import: {destination:?}"));
        }
        if exported != ["asset_attachments/1/a.pdf"] {
            errors.push(format!("export_all lists something else: {exported:?}"));
        }
        assert!(errors.is_empty(), "{errors:#?}");
    }

    #[test]
    fn dropping_a_staged_import_removes_the_staging_folder() {
        let (provider, dir) = temp_provider();
        let staged = provider
            .stage_import(vec![("asset_attachments/1/a.pdf".to_owned(), b"new".to_vec())])
            .unwrap();
        let existed = dir.join(".anchor-restore").is_dir();

        drop(staged);

        let left = dir.join(".anchor-restore").exists();
        std::fs::remove_dir_all(&dir).ok();
        assert!(existed, "the staging folder was never created");
        assert!(!left, "the staging folder survived the drop");
    }

    #[test]
    fn publish_import_replaces_an_old_file_and_removes_the_staging_folder_afterwards() {
        let (provider, dir) = temp_provider();
        provider.write("asset_attachments/1/a.pdf", b"old").unwrap();
        let staged = provider
            .stage_import(vec![("asset_attachments/1/a.pdf".to_owned(), b"new".to_vec())])
            .unwrap();
        let staged_before = dir.join(".anchor-restore/asset_attachments/1/a.pdf").exists();

        provider.publish_import(staged).unwrap();

        let content = provider.read("asset_attachments/1/a.pdf").ok();
        let staging_left = dir.join(".anchor-restore").exists();
        std::fs::remove_dir_all(&dir).ok();
        let mut errors = Vec::new();
        if !staged_before {
            errors.push("nothing was staged before the publish".to_owned());
        }
        if content.as_deref() != Some(b"new".as_slice()) {
            errors.push(format!("the old file was not replaced: {content:?}"));
        }
        if staging_left {
            errors.push("the staging folder was left behind".to_owned());
        }
        assert!(errors.is_empty(), "{errors:#?}");
    }

    // Um destino que virou pasta DEPOIS do preparo (a corrida que o preparo não vê): o `rename`
    // falha só para ele e o publicar segue com os outros, contando 1 falha.
    #[test]
    fn publish_import_tries_every_file_and_counts_the_failures() {
        let (provider, dir) = temp_provider();
        let staged = provider
            .stage_import(vec![
                ("asset_attachments/1/a.pdf".to_owned(), b"a".to_vec()),
                ("asset_attachments/2/b.pdf".to_owned(), b"b".to_vec()),
            ])
            .unwrap();
        std::fs::create_dir_all(dir.join("asset_attachments/1/a.pdf/inside")).unwrap();

        let result = provider.publish_import(staged);

        let second = provider.read("asset_attachments/2/b.pdf").ok();
        std::fs::remove_dir_all(&dir).ok();
        let mut errors = Vec::new();
        match &result {
            Err(PublishError { failed: 1, first }) if !first.is_empty() => {}
            other => errors.push(format!("unexpected result: {other:?}")),
        }
        if second.as_deref() != Some(b"b".as_slice()) {
            errors.push(format!("the second file was not published: {second:?}"));
        }
        assert!(errors.is_empty(), "{errors:#?}");
    }

    // Um destino que já é pasta é recusado no preparo. O 1º arquivo é aceito e fica preparado
    // antes da recusa do 2º: a pasta de preparo só some se o `StagedImport` já existia (e não
    // foi montado só depois do laço), e o texto diz que nada foi restaurado.
    #[test]
    fn stage_import_refuses_a_destination_that_is_a_folder_and_leaves_no_staging_folder() {
        let (provider, dir) = temp_provider();
        std::fs::create_dir_all(dir.join("asset_attachments/2/b.pdf")).unwrap();

        let result = provider.stage_import(vec![
            ("asset_attachments/1/a.pdf".to_owned(), b"a".to_vec()),
            ("asset_attachments/2/b.pdf".to_owned(), b"b".to_vec()),
        ]);

        let staging_left = dir.join(".anchor-restore").exists();
        let still_a_folder = dir.join("asset_attachments/2/b.pdf").is_dir();
        std::fs::remove_dir_all(&dir).ok();
        let mut errors = Vec::new();
        match &result {
            Err(AppError::InvalidInput(message))
                if message.contains("asset_attachments/2/b.pdf")
                    && message.contains("nothing was restored") => {}
            Err(other) => errors.push(format!("unexpected error: {other:?}")),
            Ok(_) => errors.push("a folder at the destination was accepted".to_owned()),
        }
        if staging_left {
            errors.push("the staging folder was left behind after the refusal".to_owned());
        }
        if !still_a_folder {
            errors.push("the folder at the destination is gone".to_owned());
        }
        assert!(errors.is_empty(), "{errors:#?}");
    }

    // Uma sobra que atrapalha o preparo (um ARQUIVO com o nome da pasta de preparo): só a
    // limpeza da sobra deixa o preparo funcionar.
    #[test]
    fn stage_import_removes_a_leftover_that_is_in_the_way() {
        let (provider, dir) = temp_provider();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(".anchor-restore"), b"junk").unwrap();

        let staged = provider
            .stage_import(vec![("asset_attachments/1/a.pdf".to_owned(), b"a".to_vec())]);

        let in_staging = std::fs::read(dir.join(".anchor-restore/asset_attachments/1/a.pdf")).ok();
        drop(staged);
        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(in_staging.as_deref(), Some(b"a".as_slice()));
    }

    // A sobra realista é uma PASTA (o processo morreu entre o commit e a publicação), e ela tem
    // uma PASTA no caminho que o backup novo prepara: sem a limpeza, o `write` do preparo
    // falha; e o braço de pasta do `remove_leftover` não pode virar `remove_file`.
    #[test]
    fn stage_import_removes_a_leftover_folder_that_is_in_the_way() {
        let (provider, dir) = temp_provider();
        std::fs::create_dir_all(dir.join(".anchor-restore/asset_attachments/1/a.pdf")).unwrap();

        let staged = provider
            .stage_import(vec![("asset_attachments/1/a.pdf".to_owned(), b"a".to_vec())]);

        let in_staging = std::fs::read(dir.join(".anchor-restore/asset_attachments/1/a.pdf")).ok();
        drop(staged);
        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(in_staging.as_deref(), Some(b"a".as_slice()));
    }

    // Caminho repetido no backup: o último conteúdo vence e a publicação não falha (um caminho
    // contado duas vezes teria o 2º `rename` sem origem).
    #[test]
    fn a_repeated_path_publishes_the_last_content_and_does_not_fail() {
        let (provider, dir) = temp_provider();
        let staged = provider
            .stage_import(vec![
                ("asset_attachments/1/a.pdf".to_owned(), b"first".to_vec()),
                ("asset_attachments/1/a.pdf".to_owned(), b"last".to_vec()),
            ])
            .unwrap();

        let result = provider.publish_import(staged);

        let content = provider.read("asset_attachments/1/a.pdf").ok();
        std::fs::remove_dir_all(&dir).ok();
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(content.as_deref(), Some(b"last".as_slice()));
    }

    // `first` cita o caminho do PRIMEIRO arquivo que falhou (não o último).
    #[test]
    fn publish_import_reports_the_first_failure_with_its_path() {
        let (provider, dir) = temp_provider();
        let staged = provider
            .stage_import(vec![
                ("asset_attachments/1/a.pdf".to_owned(), b"a".to_vec()),
                ("asset_attachments/2/b.pdf".to_owned(), b"b".to_vec()),
            ])
            .unwrap();
        std::fs::create_dir_all(dir.join("asset_attachments/1/a.pdf/inside")).unwrap();
        std::fs::create_dir_all(dir.join("asset_attachments/2/b.pdf/inside")).unwrap();

        let result = provider.publish_import(staged);

        std::fs::remove_dir_all(&dir).ok();
        match result {
            Err(PublishError { failed: 2, first }) => {
                assert!(first.starts_with("asset_attachments/1/a.pdf: "), "{first}");
            }
            other => panic!("unexpected result: {other:?}"),
        }
    }

    #[test]
    fn local_path_resolves_under_base_dir() {
        let (provider, dir) = temp_provider();
        let path = provider.local_path("asset_attachments/1/a.pdf").unwrap();
        assert_eq!(path, dir.join("asset_attachments/1/a.pdf"));
    }

    // P40: um caminho relativo vindo de um backup (ou de uma linha restaurada) é texto não
    // confiável. Estes testes usam uma raiz própria com a base DENTRO dela (`root/base`), então
    // um `..` cai em `root/` e nunca em arquivo de verdade do dono.
    fn nested_provider() -> (LocalFSProvider, PathBuf) {
        let root = std::env::temp_dir().join(format!("anchor_p40_test_{:08x}", OsRng.next_u32()));
        std::fs::create_dir_all(&root).unwrap();
        (LocalFSProvider::new(root.join("base")), root)
    }

    #[test]
    fn write_refuses_a_path_that_climbs_out_of_the_base() {
        let (provider, root) = nested_provider();

        let result = provider.write("../escape.txt", b"x");

        // O efeito vem primeiro: mede se o arquivo chegou a ser gravado fora da base.
        let escaped = root.join("escape.txt").exists();
        std::fs::remove_dir_all(&root).ok();
        assert!(!escaped, "the file was written outside the base (result: {result:?})");
        assert!(
            matches!(&result, Err(AppError::InvalidInput(_))),
            "got {result:?}"
        );
    }

    #[test]
    fn write_refuses_an_absolute_path() {
        let (provider, root) = nested_provider();
        let target = root.join("absolute_target.txt");

        let result = provider.write(target.to_str().unwrap(), b"x");

        let escaped = target.exists();
        std::fs::remove_dir_all(&root).ok();
        assert!(!escaped, "the file was written at the absolute path (result: {result:?})");
        assert!(
            matches!(&result, Err(AppError::InvalidInput(_))),
            "got {result:?}"
        );
    }

    // Em release o banco vivo (`anchor.db`, `-wal`, `-shm`) mora na MESMA pasta base dos
    // anexos. Só `asset_attachments/` e `thesis_attachments/` são território do provider.
    #[test]
    fn write_and_delete_refuse_a_file_outside_the_attachment_folders() {
        let (provider, root) = nested_provider();
        std::fs::create_dir_all(root.join("base")).unwrap();
        std::fs::write(root.join("base/anchor.db"), b"the live database").unwrap();

        let delete_result = provider.delete("anchor.db");
        let survived = root.join("base/anchor.db").exists();
        let write_result = provider.write("anchor.db-wal", b"x");
        let wrote = root.join("base/anchor.db-wal").exists();
        // Pasta cujo nome só COMEÇA como uma pasta de anexo não é pasta de anexo.
        let sibling_result = provider.write("asset_attachments2/x.txt", b"x");
        let sibling_wrote = root.join("base/asset_attachments2/x.txt").exists();
        std::fs::remove_dir_all(&root).ok();

        let mut errors = Vec::new();
        if sibling_wrote || !matches!(&sibling_result, Err(AppError::InvalidInput(_))) {
            errors.push(format!(
                "asset_attachments2/ was accepted (wrote: {sibling_wrote}, result: {sibling_result:?})"
            ));
        }
        if !survived {
            errors.push("delete removed the live database file".to_owned());
        }
        if !matches!(&delete_result, Err(AppError::InvalidInput(_))) {
            errors.push(format!("delete returned {delete_result:?}"));
        }
        if wrote {
            errors.push("write created a file outside the attachment folders".to_owned());
        }
        if !matches!(&write_result, Err(AppError::InvalidInput(_))) {
            errors.push(format!("write returned {write_result:?}"));
        }
        assert!(errors.is_empty(), "{errors:#?}");
    }

    #[test]
    fn write_refuses_an_empty_path_a_nul_byte_and_a_backslash() {
        let (provider, root) = nested_provider();
        // O 3º caso tem a pasta certa: só a `\` o recusa (no Linux seria um nome de arquivo).
        let cases = ["", "asset_attachments/1/a\0b.pdf", "asset_attachments/1\\..\\..\\anchor.db"];

        let errors: Vec<String> = cases
            .iter()
            .filter_map(|case| match provider.write(case, b"x") {
                Err(AppError::InvalidInput(_)) => None,
                other => Some(format!("{case:?} returned {other:?}")),
            })
            .collect();

        std::fs::remove_dir_all(&root).ok();
        assert!(errors.is_empty(), "{errors:#?}");
    }

    // O vetor de fuga que PASSA pela checagem de pasta: começa em `asset_attachments/` e sobe.
    #[test]
    fn write_refuses_a_path_that_starts_in_an_attachment_folder_and_climbs_out() {
        let (provider, root) = nested_provider();

        let result = provider.write("asset_attachments/../../escape.txt", b"x");

        let escaped = root.join("escape.txt").exists();
        std::fs::remove_dir_all(&root).ok();
        assert!(!escaped, "the file was written outside the base (result: {result:?})");
        assert!(matches!(&result, Err(AppError::InvalidInput(_))), "got {result:?}");
    }

    // Nomes legítimos (acento, espaço, id negativo, `..` dentro do nome) continuam funcionando.
    #[test]
    fn write_then_read_round_trips_names_the_app_really_produces() {
        let (provider, root) = nested_provider();
        let paths = [
            "asset_attachments/-5/relatório final (2).pdf",
            "thesis_attachments/7/1700000000000_00ab12cd_a..b.pdf",
        ];

        let errors: Vec<String> = paths
            .iter()
            .filter_map(|path| {
                let outcome = provider.write(path, b"x").and_then(|()| provider.read(path));
                match outcome {
                    Ok(bytes) if bytes == b"x" => None,
                    other => Some(format!("{path:?}: {other:?}")),
                }
            })
            .collect();

        std::fs::remove_dir_all(&root).ok();
        assert!(errors.is_empty(), "{errors:#?}");
    }

    // Linha restaurada com caminho inválido: apagar o anexo não pode ficar preso nela.
    #[test]
    fn delete_stored_file_treats_an_invalid_path_as_nothing_to_delete() {
        let (provider, root) = nested_provider();
        std::fs::create_dir_all(root.join("base")).unwrap();
        std::fs::write(root.join("bait.txt"), b"bait").unwrap();
        provider.write("asset_attachments/1/a.pdf", b"a").unwrap();

        let invalid = crate::storage::delete_stored_file(&provider, "../bait.txt");
        let outside = crate::storage::delete_stored_file(&provider, "anchor.db");
        let missing = crate::storage::delete_stored_file(&provider, "asset_attachments/1/gone.pdf");
        // Uma linha que aponta para uma PASTA também precisa sair: a pasta não é tocada.
        let folder = crate::storage::delete_stored_file(&provider, "asset_attachments/1");
        let valid = crate::storage::delete_stored_file(&provider, "asset_attachments/1/a.pdf");
        let bait_survived = root.join("bait.txt").exists();
        let valid_removed = !root.join("base/asset_attachments/1/a.pdf").exists();
        let folder_survived = root.join("base/asset_attachments/1").is_dir();
        std::fs::remove_dir_all(&root).ok();

        let mut errors = Vec::new();
        if !folder_survived {
            errors.push("the folder was removed".to_owned());
        }
        for (name, result) in [
            ("invalid", invalid),
            ("outside", outside),
            ("missing", missing),
            ("folder", folder),
            ("valid", valid),
        ] {
            if result.is_err() {
                errors.push(format!("{name} returned {result:?}"));
            }
        }
        if !bait_survived {
            errors.push("a file outside the base was removed".to_owned());
        }
        if !valid_removed {
            errors.push("the valid file was not removed".to_owned());
        }
        assert!(errors.is_empty(), "{errors:#?}");
    }

    #[test]
    fn export_all_lists_only_the_attachment_folders() {
        let (provider, root) = nested_provider();
        provider.write("asset_attachments/1/a.pdf", b"a").unwrap();
        provider.write("thesis_attachments/2/b.pdf", b"b").unwrap();
        std::fs::write(root.join("base/anchor.db"), b"the live database").unwrap();
        std::fs::write(root.join("base/anchor.db-wal"), b"wal").unwrap();

        let mut exported: Vec<String> =
            provider.export_all().unwrap().into_iter().map(|(path, _)| path).collect();
        exported.sort();
        std::fs::remove_dir_all(&root).ok();

        assert_eq!(
            exported,
            vec!["asset_attachments/1/a.pdf".to_owned(), "thesis_attachments/2/b.pdf".to_owned()]
        );
    }

    #[test]
    fn read_delete_and_local_path_refuse_a_path_that_climbs_out_of_the_base() {
        let (provider, root) = nested_provider();
        // A base precisa existir: no Linux, `base/../x` só resolve se `base` for um diretório.
        std::fs::create_dir_all(root.join("base")).unwrap();
        std::fs::write(root.join("bait.txt"), b"bait").unwrap();

        let delete_result = provider.delete("../bait.txt");
        let bait_survived = root.join("bait.txt").exists();
        let read_result = provider.read("../bait.txt");
        let local_path = provider.local_path("../bait.txt");
        std::fs::remove_dir_all(&root).ok();

        let mut errors = Vec::new();
        if !bait_survived {
            errors.push(format!("delete removed a file outside the base ({delete_result:?})"));
        }
        if !matches!(&delete_result, Err(AppError::InvalidInput(_))) {
            errors.push(format!("delete returned {delete_result:?}"));
        }
        if !matches!(&read_result, Err(AppError::InvalidInput(_))) {
            errors.push(format!("read returned {read_result:?}"));
        }
        if local_path.is_some() {
            errors.push(format!("local_path returned {local_path:?}"));
        }
        assert!(errors.is_empty(), "{errors:#?}");
    }
}
