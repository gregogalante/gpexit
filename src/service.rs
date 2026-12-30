use crate::{
    cleanup,
    config::{self, Folders},
    files, gallery, library,
    task::TaskManager,
};
use anyhow::{anyhow, bail, Context, Result};
use fs2::FileExt;
use serde_json::{json, Value};
use std::{
    fs::{self, File, OpenOptions},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, TryLockError},
};
use url::Url;

type Snapshot = Option<Arc<Vec<Value>>>;

pub struct Engine {
    folders: Mutex<Option<Folders>>,
    pub tasks: TaskManager,
    gate: Mutex<()>,
    settings_path: PathBuf,
    pub cache_path: PathBuf,
    gallery_lock: Mutex<Option<(PathBuf, File)>>,
    gallery_cache: Mutex<Snapshot>,
    conflict_cache: Mutex<Snapshot>,
    cleanup_cache: Mutex<std::collections::HashMap<String, cleanup::CleanupResults>>,
    pub preview_lock: Mutex<()>,
    startup_error: Mutex<Option<String>>,
}

fn lock<T>(mutex: &Mutex<T>) -> Result<MutexGuard<'_, T>> {
    mutex
        .lock()
        .map_err(|_| anyhow::anyhow!("Application state unavailable; restart GPExit."))
}

fn field<'a>(value: &'a Value, name: &str) -> Result<&'a str> {
    value
        .get(name)
        .and_then(Value::as_str)
        .with_context(|| format!("Missing {name}"))
}

/// An optional list of strings.
fn strings(value: &Value, name: &str) -> Result<Vec<String>> {
    match value.get(name) {
        Some(list) => {
            serde_json::from_value(list.clone()).with_context(|| format!("Invalid {name}"))
        }
        None => Ok(vec![]),
    }
}

const UNAVAILABLE: &str = "GPExit folder not available. If it is on an external disk, connect it: GPExit resumes on its own.";

impl Engine {
    pub fn new(settings_path: PathBuf, cache_path: PathBuf) -> Result<Arc<Self>> {
        fs::create_dir_all(&cache_path)?;
        let (folders, error) = match config::load(&settings_path) {
            Ok(folders) => (folders, None),
            Err(e) => (None, Some(format!("{e:#}"))),
        };
        let engine = Arc::new(Self {
            folders: Mutex::new(folders),
            tasks: TaskManager::default(),
            gate: Mutex::new(()),
            settings_path,
            cache_path,
            gallery_lock: Mutex::new(None),
            gallery_cache: Mutex::new(None),
            conflict_cache: Mutex::new(None),
            cleanup_cache: Mutex::new(std::collections::HashMap::new()),
            preview_lock: Mutex::new(()),
            startup_error: Mutex::new(error),
        });
        engine.sync_availability()?;
        Ok(engine)
    }
    fn open_gallery_lock(folders: &Folders) -> Result<File> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(folders.gallery.join(".gpexit-desktop.lock"))?;
        file.try_lock_exclusive()
            .context("Gallery already open in another GPExit desktop instance")?;
        Ok(file)
    }
    /// Follows the saved folders as their disk is disconnected and reconnected.
    fn sync_availability(&self) -> Result<()> {
        let mut held = lock(&self.gallery_lock)?;
        let Some(saved) = lock(&self.folders)?.clone() else {
            return Ok(());
        };
        let available = saved.root.is_dir();
        if available && saved.gallery.is_dir() && held.is_some() {
            return Ok(());
        }
        // A lock taken before a disconnection does not protect the reconnected volume.
        *held = None;
        let opened = if available {
            // The gallery is a working copy: when it is gone it starts again from the ZIPs.
            Folders::open(&saved.root)
                .and_then(|folders| Ok((Self::open_gallery_lock(&folders)?, folders)))
        } else {
            Err(anyhow!(UNAVAILABLE))
        };
        *lock(&self.startup_error)? = match opened {
            Ok((file, folders)) => {
                *held = Some((folders.gallery.clone(), file));
                *lock(&self.folders)? = Some(folders);
                None
            }
            Err(error) => Some(format!("{error:#}")),
        };
        self.invalidate();
        Ok(())
    }
    pub fn configured_folders(&self) -> Result<Folders> {
        if let Some(error) = &*lock(&self.startup_error)? {
            bail!("{error}");
        }
        lock(&self.folders)?
            .clone()
            .context("Choose your archive folder in Settings first.")
    }
    pub fn invalidate(&self) {
        if let Ok(mut cache) = self.cleanup_cache.lock() {
            cache.clear();
        }
        if let Ok(mut cache) = self.gallery_cache.lock() {
            *cache = None;
        }
        if let Ok(mut cache) = self.conflict_cache.lock() {
            *cache = None;
        }
    }
    /// Files picked in a cleanup view, by path with their fingerprint. All must be unchanged.
    fn cleanup_selection(
        folders: &Folders,
        body: &Value,
    ) -> Result<std::collections::BTreeMap<String, String>> {
        let selected = body
            .get("items")
            .and_then(Value::as_array)
            .context("Select at least one file.")?;
        if selected.is_empty() || selected.len() > 500 {
            bail!("Select between 1 and 500 files.");
        }
        let mut paths = std::collections::BTreeMap::new();
        for item in selected {
            let relative = field(item, "path")?;
            let fingerprint = field(item, "fingerprint")?;
            if paths
                .insert(relative.to_string(), fingerprint.to_string())
                .is_some()
            {
                bail!("Duplicate selection.");
            }
            let path = files::media_path(&folders.gallery, relative)?;
            if cleanup::fingerprint(&path)? != fingerprint {
                bail!("A selected file has changed; refresh the cleanup view before continuing.");
            }
        }
        Ok(paths)
    }
    fn settings(&self) -> Result<Value> {
        let folders = lock(&self.folders)?.clone();
        let configured = self.configured_folders().is_ok();
        let error = lock(&self.startup_error)?.clone();
        let root = folders.map(|folders| folders.root);
        Ok(json!({"root":root, "configured":configured, "error":error}))
    }
    fn idle_guard(&self) -> Result<MutexGuard<'_, ()>> {
        let guard = match self.gate.try_lock() {
            Ok(guard) => guard,
            Err(TryLockError::WouldBlock) => bail!("Wait for the current operation to finish."),
            Err(_) => bail!("Application state unavailable; restart GPExit."),
        };
        if self.tasks.running() {
            bail!("Wait for the current task to finish.");
        }
        Ok(guard)
    }
    fn snapshot(
        &self,
        folders: &Folders,
        conflicts: bool,
        refresh: bool,
    ) -> Result<Arc<Vec<Value>>> {
        let mut cache = lock(if conflicts {
            &self.conflict_cache
        } else {
            &self.gallery_cache
        })?;
        if refresh || cache.is_none() {
            *cache = Some(Arc::new(if conflicts {
                gallery::conflicts(folders)?
            } else {
                gallery::list_gallery(folders)?
            }));
        }
        Ok(cache.as_ref().unwrap().clone())
    }
    pub fn request(self: &Arc<Self>, method: &str, path: &str, body: Value) -> Result<Value> {
        let url = Url::parse(&format!("http://local{path}"))?;
        let query: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
        let text = |key: &str| query.get(key).map(String::as_str).unwrap_or("");
        let page = query
            .get("page")
            .map(|p| p.parse::<usize>())
            .transpose()?
            .unwrap_or(1)
            .max(1);
        if method == "GET" && matches!(url.path(), "/api/settings" | "/api/state") {
            self.sync_availability()?;
        }
        if method == "GET" && url.path() == "/api/settings" {
            return self.settings();
        }
        if method == "GET" && url.path() == "/api/state" {
            let folders = lock(&self.folders)?.clone();
            let valid = self.configured_folders().is_ok();
            let library = match folders.as_ref().filter(|_| valid) {
                Some(folders) => library::overview(folders)?,
                None => Value::Null,
            };
            return Ok(
                json!({"configured":valid, "error":*lock(&self.startup_error)?, "library":library,
                "root":folders.map(|folders| folders.root), "task":self.tasks.status()}),
            );
        }
        if method == "POST" && url.path() == "/api/cancel" {
            self.tasks.cancel();
            return Ok(json!({"ok":true}));
        }
        if method == "POST" && url.path() == "/api/settings" {
            let _guard = self.idle_guard()?;
            let folders = Folders::open(Path::new(field(&body, "root")?))?;
            // Retain the previous gallery lock if persisting the replacement settings fails.
            let mut held = lock(&self.gallery_lock)?;
            let replacement = if held
                .as_ref()
                .is_some_and(|(path, _)| *path == folders.gallery)
            {
                None
            } else {
                Some(Self::open_gallery_lock(&folders)?)
            };
            config::save(&self.settings_path, &folders)?;
            if let Some(file) = replacement {
                *held = Some((folders.gallery.clone(), file));
            }
            *lock(&self.folders)? = Some(folders);
            *lock(&self.startup_error)? = None;
            drop(held);
            self.invalidate();
            return self.settings();
        }
        let folders = self.configured_folders()?;
        if method == "POST" && url.path() == "/api/tasks" {
            let _guard = self.idle_guard()?;
            let action = field(&body, "action")?.to_owned();
            let password = body
                .get("password")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let mut picked = vec![];
            let mut years = vec![];
            match action.as_str() {
                "import" => {
                    picked = strings(&body, "inputs")?
                        .into_iter()
                        .map(PathBuf::from)
                        .collect();
                    years = strings(&body, "years")?;
                    for path in &picked {
                        if !path.is_absolute() || !is_zip(path) || !path.is_file() {
                            bail!("Input ZIP not found: {}", path.display());
                        }
                    }
                }
                "export" => {
                    // A new archive takes this password; later ones are checked against its ZIPs.
                    let created = library::overview(&folders)?["volumes"] == json!([]);
                    let confirmation = body.get("password_confirmation").and_then(Value::as_str);
                    if created && confirmation.unwrap_or("") != password {
                        bail!("The passwords do not match.");
                    }
                }
                "analyze" | "empty" => {}
                _ => bail!("Unknown task"),
            }
            let engine = self.clone();
            self.tasks.start(move |context| {
                let _guard = lock(&engine.gate)?;
                let result = match action.as_str() {
                    "import" => library::import(&folders, &picked, &years, &password, &context),
                    "empty" => library::empty_gallery(&folders, &context),
                    "analyze" => cleanup::analyze(&folders, &engine.cache_path, &context),
                    _ => library::update(&folders, &password, &context),
                };
                engine.invalidate();
                result
            })?;
            return Ok(json!({"ok":true}));
        }
        if method == "GET" && url.path() == "/api/storage" {
            return gallery::storage_stats(&folders);
        }
        let _guard = self.idle_guard()?;
        match (method, url.path()) {
            ("POST", "/api/archive/discard-previous") => {
                library::discard_previous(&folders)?;
                Ok(json!({"ok":true}))
            }
            ("GET", "/api/cleanup") => {
                let mode = if text("mode").is_empty() {
                    "large"
                } else {
                    text("mode")
                };
                let min_bytes = query
                    .get("min_bytes")
                    .map(|v| v.parse::<u64>())
                    .transpose()?
                    .unwrap_or(10 * 1024 * 1024);
                let gap = query
                    .get("gap_seconds")
                    .map(|v| v.parse::<u64>())
                    .transpose()?
                    .unwrap_or(10);
                let distance = query
                    .get("distance")
                    .map(|v| v.parse::<u32>())
                    .transpose()?
                    .unwrap_or(5);
                let quality = query
                    .get("quality_threshold")
                    .map(|v| v.parse::<f64>())
                    .transpose()?
                    .unwrap_or(60.0);
                if !["large", "doubles", "similar", "quality"].contains(&mode)
                    || !(1..=60).contains(&gap)
                    || distance > cleanup::MAX_DISTANCE
                    || !quality.is_finite()
                    || !(0.0..=5000.0).contains(&quality)
                {
                    bail!("Invalid cleanup filter.");
                }
                let key = format!("{mode}:{min_bytes}:{gap}:{distance}:{quality}");
                let mut cache = lock(&self.cleanup_cache)?;
                if text("refresh") == "1" {
                    cache.clear();
                }
                if !cache.contains_key(&key) {
                    if cache.len() >= 4 {
                        cache.clear();
                    }
                    cache.insert(
                        key.clone(),
                        cleanup::results(&folders, mode, min_bytes, gap, distance, quality)?,
                    );
                }
                let result = cache.get(&key).context("Cleanup results unavailable")?;
                let mut response = paginate(&result.items, page);
                response["summary"] = result.summary.clone();
                Ok(response)
            }
            ("POST", "/api/cleanup/keep") => {
                let paths = Self::cleanup_selection(&folders, &body)?;
                for path in paths.keys() {
                    gallery::keep_file(&folders, path)?;
                }
                *lock(&self.gallery_cache)? = None;
                // Computing suggestions reads the whole gallery: update the ones at hand instead.
                let kept = paths.keys().map(String::as_str).collect();
                lock(&self.cleanup_cache)?.retain(|_, results| results.forget(&kept));
                Ok(json!({"ok":true}))
            }
            ("POST", "/api/cleanup/trash") => {
                let paths = Self::cleanup_selection(&folders, &body)?;
                let protected: std::collections::HashSet<_> = gallery::list_gallery(&folders)?
                    .into_iter()
                    .filter(|item| item["kept"] == true)
                    .filter_map(|item| item["path"].as_str().map(str::to_owned))
                    .collect();
                if paths.keys().any(|path| protected.contains(path)) {
                    bail!("A selected file is marked Keep; refresh the cleanup view.");
                }
                let engine = self.clone();
                self.tasks.start(move |context| {
                    let _guard = lock(&engine.gate)?;
                    let mut moved = vec![];
                    let mut failed = vec![];
                    let total = paths.len() as u64;
                    for (index, (relative, expected)) in paths.into_iter().enumerate() {
                        if context.is_cancelled() {
                            break;
                        }
                        context.log(format!("Trash: {relative}"));
                        let result = (|| -> Result<String> {
                            let path = files::media_path(&folders.gallery, &relative)?;
                            if cleanup::fingerprint(&path)? != expected {
                                bail!("File changed after selection; skipped.");
                            }
                            gallery::trash_file_checked(&folders, &relative, &context)
                        })();
                        match result {
                            Ok(id) => moved.push(json!({"path":relative,"id":id})),
                            Err(_) if context.is_cancelled() => break,
                            Err(error) => {
                                failed.push(json!({"path":relative,"error":format!("{error:#}")}))
                            }
                        }
                        context.progress((index + 1) as u64, total);
                    }
                    engine.invalidate();
                    Ok(json!({"moved":moved,"failed":failed,"cancelled":context.is_cancelled()}))
                })?;
                Ok(json!({"started":true}))
            }
            ("GET", "/api/gallery" | "/api/gallery/options") => {
                let items = self.snapshot(&folders, false, text("refresh") == "1")?;
                if url.path().ends_with("/options") {
                    let years: std::collections::BTreeSet<_> =
                        items.iter().filter_map(|v| v["year"].as_str()).collect();
                    let months: std::collections::BTreeSet<_> =
                        items.iter().filter_map(|v| v["month"].as_str()).collect();
                    return Ok(json!({"years":years,"months":months}));
                }
                let review = text("review");
                if !["", "pending", "all"].contains(&review) {
                    bail!("Invalid review filter");
                }
                let selected: Vec<_> = items
                    .iter()
                    .filter(|v| {
                        (review == "all" || v["kept"] != true)
                            && (text("year").is_empty() || v["year"] == text("year"))
                            && (text("month").is_empty() || v["month"] == text("month"))
                    })
                    .collect();
                Ok(paginate(&selected, page))
            }
            ("GET", "/api/conflicts") => Ok(paginate(
                self.snapshot(&folders, true, text("refresh") == "1")?
                    .as_ref(),
                page,
            )),
            ("GET", "/api/trash") => Ok(paginate(&gallery::list_trash(&folders)?, page)),
            ("POST", "/api/gallery/keep") => {
                gallery::keep_file(&folders, field(&body, "path")?)?;
                self.invalidate();
                Ok(json!({"ok":true}))
            }
            ("POST", "/api/gallery/trash") => {
                let id = gallery::trash_file(&folders, field(&body, "path")?)?;
                self.invalidate();
                Ok(json!({"id":id}))
            }
            ("POST", "/api/gallery/restore") => {
                let path = gallery::restore_file(&folders, field(&body, "id")?)?;
                self.invalidate();
                Ok(json!({"path":path}))
            }
            ("POST", "/api/correct" | "/api/keep") => {
                let relative = field(&body, "path")?;
                let date = if url.path() == "/api/keep" {
                    let path = files::media_path(&folders.gallery, relative)?;
                    let metadata: Value =
                        serde_json::from_slice(&fs::read(files::sidecar(&path))?)?;
                    crate::dates::google_date(&metadata)
                        .context("Google date unavailable")?
                        .to_string()
                } else {
                    field(&body, "date")?.into()
                };
                let destination = gallery::correct_date(&folders, relative, &date)?;
                self.invalidate();
                Ok(json!({"path":destination}))
            }
            _ => bail!("Unknown operation"),
        }
    }
    pub fn save_report(&self, destination: &Path) -> Result<()> {
        let _guard = self.idle_guard()?;
        let folders = self.configured_folders()?;
        let rows = gallery::conflicts(&folders)?;
        let parent = destination.parent().context("Invalid report destination")?;
        let mut report = tempfile::NamedTempFile::new_in(parent)?;
        use std::io::Write;
        writeln!(report, "file,filename_date,google_date")?;
        for row in rows {
            let values: Vec<_> = ["path", "filename_date", "google_date"]
                .iter()
                .map(|key| {
                    format!(
                        "\"{}\"",
                        row[key].as_str().unwrap_or("").replace('"', "\"\"")
                    )
                })
                .collect();
            writeln!(report, "{}", values.join(","))?;
        }
        report.as_file().sync_all()?;
        report.persist(destination).map_err(|e| e.error)?;
        Ok(())
    }
}

fn is_zip(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("zip"))
        && !files::is_system_file(path)
}

pub fn paginate<T: serde::Serialize>(items: &[T], page: usize) -> Value {
    let pages = items.len().div_ceil(24).max(1);
    let page = page.max(1).min(pages);
    let start = (page - 1) * 24;
    json!({"items":&items[start..items.len().min(start+24)],"page":page,"pages":pages,"total":items.len()})
}
