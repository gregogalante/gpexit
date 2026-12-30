use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
};

/// The archive folder holds the yearly ZIPs; the gallery inside it is their working copy.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Folders {
    pub root: PathBuf,
    pub gallery: PathBuf,
}

#[derive(Deserialize)]
struct Saved {
    root: Option<PathBuf>,
    /// Written instead of `root` by versions that let the user pick three folders.
    gallery: Option<PathBuf>,
    exports: Option<PathBuf>,
}

impl Folders {
    fn at(root: PathBuf) -> Self {
        let gallery = root.join("Gallery");
        Self { root, gallery }
    }

    /// Uses `root` as the archive, creating its gallery when missing.
    pub fn open(root: &Path) -> Result<Self> {
        if !root.is_dir() {
            bail!("Directory not found: {}", root.display());
        }
        let folders = Self::at(
            root.canonicalize()
                .with_context(|| format!("Cannot access {}", root.display()))?,
        );
        fs::create_dir_all(&folders.gallery)
            .with_context(|| format!("Cannot create {}", folders.gallery.display()))?;
        if folders.gallery.is_symlink() {
            bail!("The Gallery folder cannot be a link.");
        }
        Ok(folders)
    }

    pub fn trash(&self) -> PathBuf {
        self.gallery.join(".gpexit-trash")
    }
}

pub fn load(path: &Path) -> Result<Option<Folders>> {
    if !path.exists() {
        return Ok(None);
    }
    let read = || -> Result<Saved> { Ok(serde_json::from_slice(&fs::read(path)?)?) };
    let saved = read().context("Cannot read settings")?;
    let root = saved.root.or_else(|| {
        let exports = saved.exports?;
        (saved.gallery? == exports.join("Gallery")).then_some(exports)
    });
    match root {
        Some(root) => Ok(Some(Folders::at(root))),
        None => bail!("GPExit now works with one archive folder. Choose the folder that holds your yearly ZIP files. Your previous folders are not changed."),
    }
}

pub fn save(path: &Path, folders: &Folders) -> Result<()> {
    let parent = path.parent().context("Invalid settings path")?;
    fs::create_dir_all(parent)?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer_pretty(&mut temporary, &serde_json::json!({"root": folders.root}))?;
    temporary.as_file().sync_all()?;
    temporary.persist(path).map_err(|e| e.error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn archive_folder_holds_its_gallery_and_keeps_existing_files() -> Result<()> {
        let root = tempfile::tempdir()?;
        fs::write(root.path().join("2020.zip"), b"zip")?;
        let folders = Folders::open(root.path())?;
        assert_eq!(folders.root, root.path().canonicalize()?);
        assert!(folders.gallery.is_dir());
        assert_eq!(Folders::open(root.path())?, folders);
        assert_eq!(fs::read(root.path().join("2020.zip"))?, b"zip");
        assert!(Folders::open(&root.path().join("missing")).is_err());
        assert!(!root.path().join("missing").exists());
        let path = root.path().join("settings/folders.json");
        save(&path, &folders)?;
        assert_eq!(load(&path)?, Some(folders));
        Ok(())
    }

    #[test]
    fn earlier_settings_are_kept_only_when_they_describe_one_archive() -> Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("folders.json");
        let archive = root.path().join("archive");
        let write = |exports: &Path| {
            let saved =
                json!({"inputs": exports, "gallery": archive.join("Gallery"), "exports": exports});
            fs::write(&path, saved.to_string())
        };
        write(&archive)?;
        assert_eq!(load(&path)?.unwrap().root, archive);
        write(&archive.join("Exports"))?;
        assert!(load(&path)
            .unwrap_err()
            .to_string()
            .contains("one archive folder"));
        Ok(())
    }
}
