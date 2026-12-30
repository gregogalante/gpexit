//! The yearly ZIPs are the durable archive; the gallery holds a working copy of the years in use.
use anyhow::{bail, ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};
use tempfile::TempDir;

use crate::{archive, config::Folders, files, gallery, task::TaskContext};

const DATABASE: &str = ".gpexit-library.sqlite3";
const REMOVED: &str = ".gpexit-removed.json";
const STAGING_PREFIX: &str = ".gpexit-update-";
const PREVIOUS: &str = "Previous versions";

/// What the gallery knows about a yearly ZIP it has read or written.
struct Volume {
    size: u64,
    modified: i64,
    /// Fingerprint of the gallery year that matches the ZIP; empty when they may differ.
    source: String,
}

fn database(folders: &Folders) -> Result<Connection> {
    let connection = Connection::open(folders.gallery.join(DATABASE))?;
    connection.execute_batch(
        "CREATE TABLE IF NOT EXISTS volumes (name TEXT PRIMARY KEY, size INTEGER NOT NULL, modified INTEGER NOT NULL, source TEXT NOT NULL);
         CREATE TABLE IF NOT EXISTS media (volume TEXT NOT NULL, checksum TEXT NOT NULL, PRIMARY KEY (volume, checksum));",
    )?;
    Ok(connection)
}

fn stamp(path: &Path) -> Result<(u64, i64)> {
    let metadata = fs::metadata(path)?;
    let modified = metadata
        .modified()?
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    Ok((metadata.len(), modified.as_nanos() as i64))
}

/// Yearly ZIPs at the top of the archive folder, by year name.
fn yearly_zips(root: &Path) -> Result<BTreeMap<String, PathBuf>> {
    let mut found = BTreeMap::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if let Some(year) = name.strip_suffix(".zip") {
            if archive::is_year(year) && entry.file_type()?.is_file() {
                found.insert(year.to_owned(), entry.path());
            }
        }
    }
    Ok(found)
}

/// The recorded volume, only while the ZIP on disk is still the one that was read or written.
fn current_volume(database: &Connection, year: &str, path: &Path) -> Result<Option<Volume>> {
    let volume = database
        .query_row(
            "SELECT size, modified, source FROM volumes WHERE name = ?1",
            [year],
            |row| {
                Ok(Volume {
                    size: row.get::<_, i64>(0)? as u64,
                    modified: row.get(1)?,
                    source: row.get(2)?,
                })
            },
        )
        .optional()?;
    let actual = stamp(path)?;
    Ok(volume.filter(|volume| (volume.size, volume.modified) == actual))
}

fn volume_media(database: &Connection, year: &str) -> Result<HashSet<String>> {
    let mut statement = database.prepare("SELECT checksum FROM media WHERE volume = ?1")?;
    let rows = statement.query_map([year], |row| row.get(0))?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

fn record_volume(
    database: &mut Connection,
    year: &str,
    path: &Path,
    source: &str,
    checksums: &HashSet<String>,
) -> Result<()> {
    let (size, modified) = stamp(path)?;
    let transaction = database.transaction()?;
    transaction.execute("DELETE FROM media WHERE volume = ?1", [year])?;
    transaction.execute(
        "INSERT OR REPLACE INTO volumes VALUES (?1, ?2, ?3, ?4)",
        params![year, size as i64, modified, source],
    )?;
    {
        let mut insert = transaction.prepare("INSERT INTO media VALUES (?1, ?2)")?;
        for checksum in checksums {
            insert.execute([year, checksum])?;
        }
    }
    transaction.commit()?;
    Ok(())
}

fn forget_volume(database: &Connection, year: &str) -> Result<()> {
    database.execute("DELETE FROM volumes WHERE name = ?1", [year])?;
    database.execute("DELETE FROM media WHERE volume = ?1", [year])?;
    Ok(())
}

fn load_removed(root: &Path) -> Result<HashSet<String>> {
    let path = root.join(REMOVED);
    if !path.exists() {
        return Ok(HashSet::new());
    }
    serde_json::from_slice(&fs::read(&path)?)
        .with_context(|| format!("Cannot read {}", path.display()))
}

fn previous_versions(root: &Path) -> Result<Vec<PathBuf>> {
    let folder = root.join(PREVIOUS);
    if !folder.is_dir() || folder.is_symlink() {
        return Ok(Vec::new());
    }
    let mut versions = Vec::new();
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() && !yearly_zips(&entry.path())?.is_empty() {
            versions.push(entry.path());
        }
    }
    Ok(versions)
}

/// Archive summary polled by the interface.
pub fn overview(folders: &Folders) -> Result<Value> {
    let root = &folders.root;
    let known = folders.gallery.join(DATABASE).exists();
    let database = known.then(|| database(folders)).transpose()?;
    let mut volumes = Vec::new();
    for (year, path) in yearly_zips(root)? {
        let loaded = match &database {
            Some(database) => current_volume(database, &year, &path)?.is_some(),
            None => false,
        };
        volumes.push(json!({"name": format!("{year}.zip"), "size": fs::metadata(&path)?.len(), "loaded": loaded}));
    }
    let versions = previous_versions(root)?;
    let mut bytes = 0;
    for version in &versions {
        for zip in yearly_zips(version)?.values() {
            bytes += fs::metadata(zip)?.len();
        }
    }
    Ok(json!({"volumes": volumes, "previous": {"updates": versions.len(), "bytes": bytes}}))
}

/// Yearly ZIPs whose photos are not in the gallery.
fn unloaded(database: &Connection, root: &Path) -> Result<BTreeMap<String, PathBuf>> {
    let mut volumes = yearly_zips(root)?;
    for (year, path) in volumes.clone() {
        if current_volume(database, &year, &path)?.is_some() {
            volumes.remove(&year);
        }
    }
    Ok(volumes)
}

/// Files of every gallery year that holds photos or videos.
fn gallery_contents(folders: &Folders) -> Result<BTreeMap<String, Vec<walkdir::DirEntry>>> {
    let mut years = BTreeMap::new();
    for (year, path) in archive::gallery_years(&folders.gallery)? {
        let entries = archive::year_entries(&path)?;
        if entries
            .iter()
            .any(|entry| files::media_kind(&entry.file_name().to_string_lossy()).is_some())
        {
            years.insert(year, entries);
        }
    }
    Ok(years)
}

fn check_password(year: &str, path: &Path, password: &str, ctx: &TaskContext) -> Result<()> {
    if password.is_empty() && archive::is_encrypted(path)? {
        bail!("The archive is protected by a password. Enter it to continue. Nothing was changed.");
    }
    if !archive::opens_with(path, password)? {
        ctx.log(format!("Cannot open {year}.zip"));
        bail!("This password does not open your archive. Nothing was changed.");
    }
    Ok(())
}

struct Loader<'a> {
    folders: &'a Folders,
    database: Connection,
    password: &'a str,
    ctx: &'a TaskContext,
}

impl Loader<'_> {
    /// Copies yearly ZIPs and other ZIPs into the gallery in one import session.
    fn load(
        &mut self,
        volumes: &BTreeMap<String, PathBuf>,
        others: &[PathBuf],
    ) -> Result<archive::Imported> {
        let mut paths: Vec<_> = volumes.values().cloned().collect();
        paths.extend_from_slice(others);
        let before = volumes
            .values()
            .map(|path| stamp(path))
            .collect::<Result<Vec<_>>>()?;
        let removed = load_removed(&self.folders.root)?;
        let imported =
            archive::import_with(self.folders, &paths, self.password, 4, &removed, self.ctx)?;
        let contents = gallery_contents(self.folders)?;
        for ((year, path), before) in volumes.iter().zip(before) {
            ensure!(
                stamp(path)? == before,
                "{year}.zip changed while it was being read"
            );
            let checksums =
                archive::imported_checksums(&self.folders.gallery, &imported.session, path)?;
            let folder = self.folders.gallery.join(year);
            let present: HashSet<_> = imported
                .index
                .iter()
                .filter(|(_, path)| path.starts_with(&folder))
                .map(|(checksum, _)| checksum.clone())
                .collect();
            // A year holding the same photos as its ZIP needs no rewriting.
            let source = match contents.get(year) {
                Some(entries) if present == checksums => {
                    fingerprint(&self.folders.gallery, entries)?
                }
                _ => String::new(),
            };
            record_volume(&mut self.database, year, path, &source, &checksums)?;
        }
        Ok(imported)
    }

    /// Loads the ZIP of every year that has photos in the gallery, so that it can be rewritten
    /// without losing any. Placing its photos can touch further years.
    fn load_touched(&mut self) -> Result<Vec<String>> {
        let mut loaded = Vec::new();
        loop {
            let years = gallery_contents(self.folders)?;
            let mut volumes = unloaded(&self.database, &self.folders.root)?;
            volumes.retain(|year, _| years.contains_key(year));
            if volumes.is_empty() {
                return Ok(loaded);
            }
            for (year, path) in &volumes {
                check_password(year, path, self.password, self.ctx)?;
                self.ctx.log(format!("{year}.zip is needed: loading it"));
            }
            self.load(&volumes, &[])?;
            loaded.extend(volumes.into_keys());
        }
    }
}

const UNKNOWN_YEAR: &str = "Unknown year";

/// Adds the picked ZIPs to the gallery, with the yearly ZIPs they touch and the requested years.
/// Every other year stays in the archive, unread.
pub fn import(
    folders: &Folders,
    picked: &[PathBuf],
    years: &[String],
    password: &str,
    ctx: &TaskContext,
) -> Result<Value> {
    let database = database(folders)?;
    let yearly = yearly_zips(&folders.root)?;
    let mut others = Vec::new();
    for path in picked {
        let path = path.canonicalize()?;
        if yearly.values().any(|zip| *zip == path) {
            bail!(
                "{} is already part of your archive. Load its year instead.",
                path.display()
            );
        }
        if !others.contains(&path) {
            others.push(path);
        }
    }
    let mut volumes = unloaded(&database, &folders.root)?;
    let mut decisions = HashMap::new();
    for (year, path) in &volumes {
        // A known password also gives the manual dates, which decide the year a photo belongs to.
        if !password.is_empty() || archive::is_encrypted(path)? {
            check_password(year, path, password, ctx)?;
        }
        decisions.extend(archive::year_decisions(path, year, password)?);
    }
    // Photos without a date may find it in the new ZIPs, and leave the unknown year.
    volumes.retain(|year, _| years.contains(year) || (!others.is_empty() && year == UNKNOWN_YEAR));
    if volumes.is_empty() && others.is_empty() {
        bail!("Choose the ZIP files with your new photos first.");
    }
    gallery::set_decisions(&folders.gallery, &decisions)?;

    let mut loader = Loader {
        folders,
        database,
        password,
        ctx,
    };
    let imported = loader.load(&volumes, &others)?;
    let mut loaded: Vec<_> = volumes.into_keys().collect();
    loaded.extend(loader.load_touched()?);
    loaded.sort();

    let mut added = HashSet::new();
    for path in &others {
        added.extend(archive::imported_checksums(
            &folders.gallery,
            &imported.session,
            path,
        )?);
    }
    let found = added.len();
    let mut known = load_removed(&folders.root)?;
    known.extend(gallery::trashed_hashes(folders)?);
    for year in yearly.keys() {
        known.extend(volume_media(&loader.database, year)?);
    }
    added.retain(|checksum| !known.contains(checksum));
    ctx.log(format!(
        "{} new photos and videos, {} already in the archive; years loaded: {}",
        added.len(),
        found - added.len(),
        if loaded.is_empty() {
            "none".into()
        } else {
            loaded.join(", ")
        }
    ));
    Ok(
        json!({"added": added.len(), "known": found - added.len(), "loaded": loaded,
        "unrecognized": imported.counts["unrecognized"]}),
    )
}

/// Changes whenever a file in the gallery year is added, removed, moved, or rewritten.
fn fingerprint(gallery: &Path, entries: &[walkdir::DirEntry]) -> Result<String> {
    let mut digest = Sha256::new();
    for entry in entries {
        let (size, modified) = stamp(entry.path())?;
        digest.update(
            entry
                .path()
                .strip_prefix(gallery)?
                .to_string_lossy()
                .as_bytes(),
        );
        digest.update([0]);
        digest.update(size.to_le_bytes());
        digest.update(modified.to_le_bytes());
    }
    Ok(hex::encode(digest.finalize()))
}

/// Years whose ZIP no longer matches the gallery.
pub fn pending(folders: &Folders) -> Result<Vec<String>> {
    let database = database(folders)?;
    let contents = gallery_contents(folders)?;
    let mut years = Vec::new();
    let zips = yearly_zips(&folders.root)?;
    for (year, entries) in &contents {
        let volume = match zips.get(year) {
            Some(path) => current_volume(&database, year, path)?,
            None => None,
        };
        let source = fingerprint(&folders.gallery, entries)?;
        if volume.is_none_or(|volume| volume.source != source) {
            years.push(year.clone());
        }
    }
    for (year, path) in &zips {
        if !contents.contains_key(year) && current_volume(&database, year, path)?.is_some() {
            years.push(year.clone());
        }
    }
    years.sort();
    Ok(years)
}

struct Update {
    year: String,
    staged: PathBuf,
    source: String,
    checksums: HashSet<String>,
}

/// Rewrites the yearly ZIPs that changed, first loading those the gallery adds photos to. Nothing
/// is replaced until every new ZIP has been read back and every photo in the current ZIPs of the
/// loaded years is accounted for; replaced ZIPs are kept aside. Other years are left as they are.
pub fn update(folders: &Folders, password: &str, ctx: &TaskContext) -> Result<Value> {
    let root = &folders.root;
    for (year, path) in yearly_zips(root)? {
        check_password(&year, &path, password, ctx)?;
        if !password.is_empty() && !archive::is_encrypted(&path)? {
            bail!("Your archive has no password. Leave the password empty. Nothing was changed.");
        }
    }
    archive::remove_stale_staging(root, STAGING_PREFIX)?;
    let mut loader = Loader {
        folders,
        database: database(folders)?,
        password,
        ctx,
    };
    loader.load_touched()?;
    let mut database = loader.database;
    let mut current = yearly_zips(root)?;
    let total = current.len();
    let skipped = unloaded(&database, root)?;
    current.retain(|year, _| !skipped.contains_key(year));
    let untouched = total - current.len();
    let mut archived = HashSet::new();
    for year in current.keys() {
        archived.extend(volume_media(&database, year)?);
    }
    let years = gallery_contents(folders)?;

    let mut present = HashSet::new();
    let mut changed = Vec::new();
    let mut needed = 0;
    for (year, entries) in &years {
        ctx.check_cancelled()?;
        let source = fingerprint(&folders.gallery, entries)?;
        if let Some(path) = current.get(year) {
            let unchanged = current_volume(&database, year, path)?
                .is_some_and(|volume| volume.source == source);
            if unchanged {
                present.extend(volume_media(&database, year)?);
                continue;
            }
        }
        for entry in entries {
            needed += entry.metadata()?.len();
        }
        changed.push((year, entries, source));
    }
    let free = fs2::available_space(root)?;
    if free <= needed {
        ctx.log(format!(
            "Space needed: {} MB; available: {} MB",
            needed.div_ceil(1_000_000),
            free / 1_000_000
        ));
        bail!("Not enough free space on the disk to update the archive. Nothing was changed.");
    }

    let staging = TempDir::with_prefix_in(STAGING_PREFIX, root)?;
    let mut updates = Vec::new();
    let total = changed.len() as u64;
    for (number, (year, entries, source)) in changed.into_iter().enumerate() {
        ctx.progress(number as u64, total);
        let staged = staging.path().join(format!("{year}.zip"));
        ctx.log(format!("Writing {year}.zip"));
        let checksums =
            archive::write_year(&folders.gallery, year, entries, password, &staged, ctx)?;
        ctx.log(format!("Checking {year}.zip"));
        ensure!(
            archive::read_checksums(&staged, password, ctx)? == checksums
                && fingerprint(&folders.gallery, entries)? == source,
            "{year}.zip does not match the gallery. Nothing was changed."
        );
        present.extend(checksums.iter().cloned());
        updates.push(Update {
            year: year.clone(),
            staged,
            source,
            checksums,
        });
    }
    ctx.progress(total, total);

    let mut removed = load_removed(root)?;
    removed.extend(gallery::trashed_hashes(folders)?);
    let missing: HashSet<_> = archived
        .iter()
        .filter(|checksum| !present.contains(*checksum) && !removed.contains(*checksum))
        .collect();
    if !missing.is_empty() {
        for year in current.keys() {
            if volume_media(&database, year)?
                .iter()
                .any(|checksum| missing.contains(checksum))
            {
                forget_volume(&database, year)?;
            }
        }
        ctx.log(format!("Missing files: {}", missing.len()));
        bail!("Some archived photos are missing from the gallery and were not moved to the trash. Nothing was changed. Update the archive again to recover them from its ZIP files.");
    }
    let retired: Vec<_> = current
        .iter()
        .filter(|(year, _)| !years.contains_key(*year))
        .collect();
    ctx.check_cancelled()?;

    // Saved first: an interruption must not let the next Takeout bring removed photos back.
    removed.retain(|checksum| !present.contains(checksum));
    if !removed.is_empty() || root.join(REMOVED).exists() {
        let mut removed: Vec<_> = removed.into_iter().collect();
        removed.sort();
        gallery::atomic_write(&root.join(REMOVED), &serde_json::to_vec(&removed)?)?;
    }
    let replaces = updates
        .iter()
        .any(|update| current.contains_key(&update.year));
    let previous = root.join(PREVIOUS).join(
        chrono::Local::now()
            .format("%Y-%m-%d %H-%M-%S%.3f")
            .to_string(),
    );
    if replaces || !retired.is_empty() {
        fs::create_dir_all(&previous)?;
    }
    let mut names = Vec::new();
    for update in &updates {
        let name = format!("{}.zip", update.year);
        let destination = root.join(&name);
        if destination.exists() {
            let old = previous.join(&name);
            fs::rename(&destination, &old)?;
            if let Err(error) = fs::rename(&update.staged, &destination) {
                fs::rename(&old, &destination).context("Cannot restore the previous ZIP")?;
                return Err(error.into());
            }
        } else {
            fs::rename(&update.staged, &destination)?;
        }
        record_volume(
            &mut database,
            &update.year,
            &destination,
            &update.source,
            &update.checksums,
        )?;
        names.push(name);
    }
    for (year, path) in &retired {
        fs::rename(path, previous.join(format!("{year}.zip")))?;
        forget_volume(&database, year)?;
    }
    ctx.log(format!(
        "Archive updated: {} ZIP files rewritten",
        names.len()
    ));
    Ok(
        json!({"updated": names, "unchanged": years.len() - updates.len() + untouched, "retired": retired.len()}),
    )
}

/// Removes the working copy of every year from the gallery, once all of it is in the yearly ZIPs.
/// The trash and anything that is not a photo, a video, or its metadata stay.
pub fn empty_gallery(folders: &Folders, ctx: &TaskContext) -> Result<Value> {
    let contents = gallery_contents(folders)?;
    if !pending(folders)?.is_empty() {
        bail!("Some photos are not in your yearly ZIP files yet. Update the archive first. Nothing was removed.");
    }
    let database = database(folders)?;
    let total = contents.len() as u64;
    let (mut files, mut bytes) = (0_u64, 0_u64);
    for (number, (year, entries)) in contents.iter().enumerate() {
        // Never halfway through a year: what is left of it would look like a change to save.
        ctx.check_cancelled()?;
        ctx.log(format!("Removing {year} from the gallery"));
        // Forgotten first: after an interruption the ZIP is loaded again instead of rewritten.
        forget_volume(&database, year)?;
        for entry in entries {
            let path = entry.path();
            if files::media_kind(&entry.file_name().to_string_lossy()).is_none() {
                continue;
            }
            let sidecar = files::sidecar(path);
            if sidecar.is_file() {
                bytes += fs::metadata(&sidecar)?.len();
                fs::remove_file(sidecar)?;
            }
            bytes += entry.metadata()?.len();
            fs::remove_file(path)?;
            files += 1;
        }
        remove_empty_folders(&folders.gallery.join(year))?;
        ctx.progress(number as u64 + 1, total);
    }
    Ok(json!({"files": files, "bytes": bytes}))
}

/// Removes `folder` and its subfolders, except those that still hold something of the user.
fn remove_empty_folders(folder: &Path) -> Result<()> {
    for entry in walkdir::WalkDir::new(folder).contents_first(true) {
        let entry = entry?;
        if !entry.file_type().is_dir() {
            continue;
        }
        let left = fs::read_dir(entry.path())?
            .map(|item| Ok(item?.path()))
            .collect::<Result<Vec<_>>>()?;
        if left.iter().all(|path| files::is_system_file(path)) {
            for path in left {
                // macOS removes a companion on its own together with its file.
                let _ = fs::remove_file(path);
            }
            fs::remove_dir(entry.path())?;
        }
    }
    Ok(())
}

/// Deletes the ZIPs replaced by earlier updates, on explicit request.
pub fn discard_previous(folders: &Folders) -> Result<()> {
    for version in previous_versions(&folders.root)? {
        for zip in yearly_zips(&version)?.values() {
            fs::remove_file(zip)?;
        }
        // Anything the user put there stays, together with its folder.
        let _ = fs::remove_dir(version);
    }
    Ok(())
}
