use anyhow::{Context, Result};
use gpexit_core::service::Engine;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
};
use zip::{write::FileOptions, AesMode, ZipArchive, ZipWriter};

type Files = BTreeMap<String, Vec<u8>>;

struct Fixture {
    root: tempfile::TempDir,
    engine: Option<Arc<Engine>>,
}

fn write_zip(path: &Path, entries: &[(&str, &[u8])], password: &str) -> Result<()> {
    let mut archive = ZipWriter::new(File::create(path)?);
    let mut options = FileOptions::<()>::default();
    if !password.is_empty() {
        options = options.with_aes_encryption(AesMode::Aes256, password);
    }
    for (name, content) in entries {
        archive.start_file(*name, options)?;
        archive.write_all(content)?;
    }
    archive.finish()?;
    Ok(())
}

impl Fixture {
    fn new() -> Result<Self> {
        let root = tempfile::tempdir()?;
        fs::create_dir(root.path().join("archive"))?;
        Ok(Self { root, engine: None })
    }
    fn archive(&self) -> PathBuf {
        self.root.path().join("archive")
    }
    fn yearly(&self, year: &str, entries: &[(&str, &[u8])], password: &str) -> Result<()> {
        write_zip(
            &self.archive().join(format!("{year}.zip")),
            entries,
            password,
        )
    }
    fn takeout(&self, entries: &[(&str, &[u8])]) -> Result<PathBuf> {
        let path = self.root.path().join("takeout.zip");
        write_zip(&path, entries, "")?;
        Ok(path)
    }
    fn open(&mut self) -> Result<()> {
        self.engine = None;
        let engine = Engine::new(
            self.root.path().join("folders.json"),
            self.root.path().join("cache"),
        )?;
        let state = engine.request("POST", "/api/settings", json!({"root": self.archive()}))?;
        assert_eq!(state["root"], json!(self.archive().canonicalize()?));
        self.engine = Some(engine);
        Ok(())
    }
    fn request(&self, method: &str, path: &str, body: Value) -> Result<Value> {
        self.engine
            .as_ref()
            .context("Open the engine first")?
            .request(method, path, body)
    }
    fn library(&self) -> Result<Value> {
        Ok(self.request("GET", "/api/state", Value::Null)?["library"].clone())
    }
    /// The task result, or its error message.
    fn task(&self, body: Value) -> Result<std::result::Result<Value, String>> {
        self.request("POST", "/api/tasks", body)?;
        let tasks = &self.engine.as_ref().unwrap().tasks;
        tasks.wait();
        let status = tasks.status();
        Ok(match status.result {
            Some(result) if status.status == "Completed" => Ok(result),
            _ => Err(status.log.back().cloned().unwrap_or_default()),
        })
    }
    fn import(
        &self,
        files: &[PathBuf],
        password: &str,
    ) -> Result<std::result::Result<Value, String>> {
        self.task(json!({"action":"import","inputs":files,"password":password}))
    }
    fn load(&self, years: &[&str], password: &str) -> Result<std::result::Result<Value, String>> {
        self.task(json!({"action":"import","years":years,"password":password}))
    }
    fn pending(&self) -> Result<Value> {
        Ok(self.request("GET", "/api/storage", Value::Null)?["pending"].clone())
    }
    fn update(&self, password: &str) -> Result<std::result::Result<Value, String>> {
        self.task(json!({"action":"export","password":password,"password_confirmation":password}))
    }
    fn media(&self, year: &str, password: &str) -> Result<Files> {
        read_media(&self.archive().join(format!("{year}.zip")), password)
    }
    fn previous(&self) -> Result<Vec<PathBuf>> {
        let folder = self.archive().join("Previous versions");
        if !folder.exists() {
            return Ok(vec![]);
        }
        let entries = fs::read_dir(folder)?.collect::<std::io::Result<Vec<_>>>()?;
        Ok(entries
            .iter()
            .map(|entry| entry.path())
            .filter(|path| path.is_dir())
            .collect())
    }
}

fn read_media(path: &Path, password: &str) -> Result<Files> {
    let mut archive = ZipArchive::new(File::open(path)?)?;
    let mut found = Files::new();
    for index in 0..archive.len() {
        let mut member = archive.by_index_decrypt(index, password.as_bytes())?;
        let name = member.name()?.into_owned();
        if name.ends_with(".jpg") {
            let mut content = Vec::new();
            member.read_to_end(&mut content)?;
            found.insert(name, content);
        }
    }
    Ok(found)
}

const OLD: &str = "2020/01/photos/IMG_20200102.jpg";
const OTHER: &str = "2021/03/photos/IMG_20210304.jpg";

#[test]
fn new_photos_load_and_rewrite_only_the_years_they_touch() -> Result<()> {
    let mut fixture = Fixture::new()?;
    fixture.yearly("2020", &[(OLD, b"old")], "secret")?;
    fixture.yearly("2021", &[(OTHER, b"other"), (".DS_Store", b"x")], "secret")?;
    let untouched = fs::read(fixture.archive().join("2020.zip"))?;
    let original = fs::read(fixture.archive().join("2021.zip"))?;
    fixture.open()?;
    let takeout = fixture.takeout(&[
        ("Takeout/IMG_20210304.jpg", b"other"),
        ("Takeout/IMG_20210506.jpg", b"new"),
        ("Takeout/IMG_20220708.jpg", b"fresh"),
    ])?;
    let result = fixture.import(&[takeout], "secret")?.unwrap();
    assert_eq!(result["added"], 2);
    assert_eq!(result["known"], 1);
    assert_eq!(result["loaded"], json!(["2021"]));
    let volumes = fixture.library()?["volumes"].clone();
    assert_eq!(volumes[0]["loaded"], false);
    assert_eq!(volumes[1]["loaded"], true);
    assert!(!fixture.archive().join("Gallery/2020").exists());

    assert_eq!(fixture.pending()?, json!(["2021", "2022"]));
    let result = fixture.update("secret")?.unwrap();
    assert_eq!(fixture.pending()?, json!([]));
    assert_eq!(result["updated"], json!(["2021.zip", "2022.zip"]));
    assert_eq!(result["unchanged"], 1);
    assert_eq!(result["retired"], 0);
    assert_eq!(fs::read(fixture.archive().join("2020.zip"))?, untouched);
    assert_eq!(fixture.media("2021", "secret")?.len(), 2);
    assert_eq!(fixture.media("2021", "secret")?[OTHER], b"other");
    assert_eq!(fixture.media("2022", "secret")?.len(), 1);
    let previous = fixture.previous()?;
    assert_eq!(previous.len(), 1);
    assert_eq!(fs::read(previous[0].join("2021.zip"))?, original);
    assert_eq!(fixture.update("secret")?.unwrap()["updated"], json!([]));
    assert_eq!(fixture.previous()?.len(), 1);

    let storage = fixture.request("GET", "/api/storage", Value::Null)?;
    assert_eq!(storage["archive"]["files"], 3);
    assert_eq!(storage["previous"]["files"], 1);
    assert!(storage["disk"]["gpexit"].as_u64().unwrap() > 0);
    fixture.request("POST", "/api/archive/discard-previous", json!({}))?;
    assert!(fixture.previous()?.is_empty());
    assert_eq!(fixture.media("2021", "secret")?.len(), 2);
    Ok(())
}

#[test]
fn a_year_can_be_loaded_on_its_own() -> Result<()> {
    let mut fixture = Fixture::new()?;
    fixture.yearly("2020", &[(OLD, b"old")], "secret")?;
    fixture.yearly("2021", &[(OTHER, b"other")], "secret")?;
    fixture.open()?;
    assert!(fixture.load(&[], "secret")?.is_err());
    let result = fixture.load(&["2020"], "secret")?.unwrap();
    assert_eq!(result["loaded"], json!(["2020"]));
    assert_eq!(result["added"], 0);
    assert_eq!(fixture.library()?["volumes"][1]["loaded"], false);
    assert_eq!(fixture.pending()?, json!([]));
    assert_eq!(fixture.update("secret")?.unwrap()["updated"], json!([]));
    let takeout = fixture.takeout(&[("Takeout/IMG_20200102.jpg", b"old")])?;
    assert_eq!(fixture.import(&[takeout], "secret")?.unwrap()["added"], 0);
    assert_eq!(fixture.pending()?, json!([]));
    // A correction can move a photo to a year that is still only in the archive.
    fixture.request(
        "POST",
        "/api/correct",
        json!({"path": OLD, "date": "2021-05-06"}),
    )?;
    assert_eq!(fixture.pending()?, json!(["2020", "2021"]));
    let result = fixture.update("secret")?.unwrap();
    assert_eq!(result["updated"], json!(["2021.zip"]));
    assert_eq!(result["retired"], 1);
    assert_eq!(fixture.media("2021", "secret")?.len(), 2);
    Ok(())
}

#[test]
fn update_never_drops_photos_it_cannot_account_for() -> Result<()> {
    let mut fixture = Fixture::new()?;
    let second = "2020/02/photos/IMG_20200203.jpg";
    fixture.yearly("2020", &[(OLD, b"old"), (second, b"second")], "secret")?;
    fixture.open()?;
    let zip = fixture.archive().join("2020.zip");
    let original = fs::read(&zip)?;
    let gallery = fixture.archive().join("Gallery");

    for (password, expected) in [("", "protected by a password"), ("wrong", "does not open")] {
        let error = fixture.load(&["2020"], password)?.unwrap_err();
        assert!(error.contains(expected), "{error}");
        let error = fixture.update(password)?.unwrap_err();
        assert!(error.contains(expected), "{error}");
    }
    assert!(!gallery.join("2020").exists());

    // A photo lost from the gallery outside GPExit must never vanish from the archive.
    fixture.load(&["2020"], "secret")?.unwrap();
    fs::remove_file(gallery.join(OLD))?;
    let error = fixture.update("secret")?.unwrap_err();
    assert!(error.contains("missing from the gallery"), "{error}");
    assert_eq!(fs::read(&zip)?, original);
    assert!(fixture.previous()?.is_empty());
    fixture.update("secret")?.unwrap();
    assert_eq!(fs::read(gallery.join(OLD))?, b"old");
    assert_eq!(fixture.media("2020", "secret")?.len(), 2);

    // A ZIP replaced behind GPExit's back is read again before it is rewritten.
    let added = "2020/03/photos/IMG_20200304.jpg";
    fixture.yearly("2020", &[(OLD, b"old"), (added, b"added")], "secret")?;
    fixture.update("secret")?.unwrap();
    assert_eq!(fixture.media("2020", "secret")?.len(), 3);
    Ok(())
}

#[test]
fn an_unprotected_archive_accepts_protected_photos_but_no_new_password() -> Result<()> {
    let mut fixture = Fixture::new()?;
    fixture.yearly("2020", &[(OLD, b"old")], "")?;
    fixture.open()?;
    let picked = fixture.root.path().join("protected.zip");
    write_zip(&picked, &[("IMG_20200405.jpg", b"new")], "secret")?;
    assert_eq!(fixture.import(&[picked], "secret")?.unwrap()["added"], 1);
    let error = fixture.update("secret")?.unwrap_err();
    assert!(error.contains("has no password"), "{error}");
    fixture.update("")?.unwrap();
    assert_eq!(fixture.media("2020", "")?.len(), 2);
    Ok(())
}

#[test]
fn removed_photos_stay_removed_after_the_gallery_is_rebuilt() -> Result<()> {
    let mut fixture = Fixture::new()?;
    fixture.yearly("2020", &[(OLD, b"old")], "")?;
    fixture.yearly("2021", &[(OTHER, b"other")], "")?;
    fixture.open()?;
    fixture.load(&["2020", "2021"], "")?.unwrap();
    fixture.request("POST", "/api/gallery/trash", json!({"path": OTHER}))?;
    let result = fixture.update("")?.unwrap();
    assert_eq!(result["retired"], 1);
    assert!(!fixture.archive().join("2021.zip").exists());
    assert_eq!(
        read_media(&fixture.previous()?[0].join("2021.zip"), "")?[OTHER],
        b"other"
    );

    fixture.engine = None;
    fs::remove_dir_all(fixture.archive().join("Gallery"))?;
    fixture.open()?;
    assert_eq!(fixture.library()?["volumes"][0]["loaded"], false);
    let takeout = fixture.takeout(&[("Takeout/IMG_20210304.jpg", b"other")])?;
    let result = fixture.import(&[takeout], "")?.unwrap();
    assert_eq!(result["added"], 0);
    assert_eq!(result["known"], 1);
    assert_eq!(fixture.update("")?.unwrap()["updated"], json!([]));
    assert!(fixture.archive().join("2020.zip").exists());
    assert!(!fixture.archive().join("2021.zip").exists());
    Ok(())
}

#[test]
fn the_gallery_is_emptied_only_when_saved_and_opens_again_as_it_was() -> Result<()> {
    let mut fixture = Fixture::new()?;
    let trashed = "2020/01/photos/IMG_20200103.jpg";
    fixture.yearly("2020", &[(OLD, b"old"), (trashed, b"trashed")], "secret")?;
    fixture.yearly("2021", &[(OTHER, b"other")], "secret")?;
    fixture.open()?;
    fixture.load(&["2020", "2021"], "secret")?.unwrap();
    let gallery = fixture.archive().join("Gallery");
    let empty = || fixture.task(json!({"action":"empty"}));
    fixture.request("POST", "/api/gallery/keep", json!({"path": OLD}))?;
    fixture.request("POST", "/api/gallery/trash", json!({"path": trashed}))?;
    assert!(empty()?.unwrap_err().contains("Update the archive first"));
    assert!(gallery.join(OLD).exists() && gallery.join(OTHER).exists());

    fixture.update("secret")?.unwrap();
    let zips = [
        fs::read(fixture.archive().join("2020.zip"))?,
        fs::read(fixture.archive().join("2021.zip"))?,
    ];
    fs::write(gallery.join("2021/.DS_Store"), b"finder")?;
    // Written with the ZIP already up to date, so not part of it.
    fs::write(gallery.join("2020/notes.txt"), b"mine")?;
    assert!(empty()?.is_err());
    fs::rename(gallery.join("2020/notes.txt"), gallery.join("notes.txt"))?;
    let result = empty()?.unwrap();
    assert_eq!(result["files"], 2);
    assert!(!gallery.join("2020").exists() && !gallery.join("2021").exists());
    assert!(gallery.join("notes.txt").exists());
    assert_eq!(
        fixture.request("GET", "/api/trash", Value::Null)?["total"],
        1
    );
    assert_eq!(fixture.pending()?, json!([]));
    assert_eq!(fixture.library()?["volumes"][0]["loaded"], false);
    // An update without a working copy leaves the archive alone.
    let result = fixture.update("secret")?.unwrap();
    assert_eq!(result["retired"], 0);
    assert_eq!(fs::read(fixture.archive().join("2020.zip"))?, zips[0]);
    assert_eq!(fs::read(fixture.archive().join("2021.zip"))?, zips[1]);

    fixture.load(&["2020"], "secret")?.unwrap();
    assert_eq!(fs::read(gallery.join(OLD))?, b"old");
    assert!(!gallery.join(trashed).exists());
    assert!(!gallery.join(OTHER).exists());
    assert_eq!(fixture.pending()?, json!([]));
    let all = fixture.request("GET", "/api/gallery?review=all", Value::Null)?;
    assert_eq!(all["items"][0]["kept"], true);
    Ok(())
}

#[test]
fn an_interrupted_emptying_recovers_the_year_from_its_zip() -> Result<()> {
    let mut fixture = Fixture::new()?;
    let second = "2020/01/photos/IMG_20200103.jpg";
    fixture.yearly("2020", &[(OLD, b"old"), (second, b"second")], "")?;
    fixture.open()?;
    fixture.load(&["2020"], "")?.unwrap();
    // As left by a disk unplugged halfway: the year is forgotten, one photo is gone.
    let gallery = fixture.archive().join("Gallery");
    let database = rusqlite::Connection::open(gallery.join(".gpexit-library.sqlite3"))?;
    database.execute_batch("DELETE FROM volumes; DELETE FROM media;")?;
    fs::remove_file(gallery.join(OLD))?;
    fixture.update("")?.unwrap();
    assert_eq!(fixture.media("2020", "")?.len(), 2);
    assert_eq!(fs::read(gallery.join(OLD))?, b"old");
    Ok(())
}

#[test]
fn corrected_photos_are_recognized_in_the_year_they_were_moved_to() -> Result<()> {
    let mut fixture = Fixture::new()?;
    fixture.yearly("2020", &[(OLD, b"old")], "secret")?;
    fixture.yearly("2021", &[(OTHER, b"other")], "secret")?;
    fixture.open()?;
    fixture.load(&["2020"], "secret")?.unwrap();
    fixture.request(
        "POST",
        "/api/correct",
        json!({"path": OLD, "date": "2021-05-06"}),
    )?;
    fixture.update("secret")?.unwrap();

    // With a new gallery the correction is known only by the ZIP that is not loaded yet.
    fixture.engine = None;
    fs::remove_dir_all(fixture.archive().join("Gallery"))?;
    fixture.open()?;
    let takeout = fixture.takeout(&[("Takeout/IMG_20200102.jpg", b"old")])?;
    let result = fixture.import(&[takeout], "secret")?.unwrap();
    assert_eq!(result["added"], 0);
    assert_eq!(result["loaded"], json!(["2021"]));
    assert_eq!(fixture.pending()?, json!([]));
    fixture.update("secret")?.unwrap();
    assert!(!fixture.archive().join("2020.zip").exists());
    assert_eq!(fixture.media("2021", "secret")?.len(), 2);
    Ok(())
}

#[test]
fn an_archive_can_be_chosen_when_the_saved_folders_are_gone() -> Result<()> {
    let mut fixture = Fixture::new()?;
    fixture.yearly("Unknown year", &[], "")?;
    let gone = fixture.root.path().join("gone");
    fs::write(
        fixture.root.path().join("folders.json"),
        json!({"inputs": gone.join("Inputs"), "gallery": gone.join("Gallery"), "exports": gone.join("Exports")})
            .to_string(),
    )?;
    fixture.engine = Some(Engine::new(
        fixture.root.path().join("folders.json"),
        fixture.root.path().join("cache"),
    )?);
    let settings = fixture.request("GET", "/api/settings", Value::Null)?;
    let error = settings["error"].as_str().unwrap();
    assert!(error.contains("one archive folder"), "{error}");
    fixture.open()?;
    assert_eq!(fixture.library()?["volumes"][0]["name"], "Unknown year.zip");
    assert!(!gone.exists());
    Ok(())
}
