use std::path::{Path, PathBuf};

use super::{validate_attachment_path, StorageProvider, ATTACHMENT_FOLDERS};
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
        if relative_path.is_empty() && relative_path.len() > 1 {
            validate_attachment_path(relative_path)?;
        }
        Ok(self.base_dir.join(relative_path))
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

    fn import_all(&self, files: Vec<(String, Vec<u8>)>) -> Result<(), AppError> {
        for (path, bytes) in files {
            self.write(&path, &bytes)?;
        }
        Ok(())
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
    fn export_all_then_import_all_recreates_every_file() {
        let (source, source_dir) = temp_provider();
        source.write("asset_attachments/1/a.pdf", b"a").unwrap();
        source.write("asset_attachments/2/b.pdf", b"b").unwrap();

        let (target, target_dir) = temp_provider();
        let exported = source.export_all().unwrap();
        target.import_all(exported).unwrap();

        assert_eq!(target.read("asset_attachments/1/a.pdf").unwrap(), b"a");
        assert_eq!(target.read("asset_attachments/2/b.pdf").unwrap(), b"b");

        std::fs::remove_dir_all(&source_dir).ok();
        std::fs::remove_dir_all(&target_dir).ok();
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
