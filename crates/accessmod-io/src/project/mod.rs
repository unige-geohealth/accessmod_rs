//! Projects: datasets on one grid (the DEM's), saved jobs and runs.
//!
//! A project is a directory. Metadata lives in SQLite (`project.sqlite`);
//! data lives in files:
//!
//! ```text
//! <project>/
//!   project.sqlite        project, datasets, saved jobs, runs
//!   datasets/<id>.tif     rasters on the project grid (+ .ovr overviews)
//!   datasets/<id>.fgb     vectors in the project CRS
//!   datasets/<id>.csv     tables
//!   runs/<id>/            outputs of run <id>, job.resolved.json, run.json
//!   archives/<name>.zip   data archives (Data › Archive)
//! ```
//!
//! Jobs of a project name datasets by paths relative to the project
//! (`datasets/3.tif`, `runs/7/travel_time_seconds.tif`) and never leave it,
//! so a job exported from a project replays with the CLI. Run outputs enter
//! the catalogue as datasets of the class their analysis declares
//! ([`crate::analysis::Analysis::OUTPUTS`]).
//!
//! Several processes may use one project (server, CLI): SQLite serialises
//! writes; long work (imports, runs) happens outside transactions, on rows
//! reserved beforehand.

mod archives;
mod db;
mod import;
mod layout;
mod package;
mod runs;
mod upgrade;
mod validate;

use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, params};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub use archives::{
    ARCHIVES_DIR, ArchiveFormat, ArchiveInfo, ArchivedDataset, ArchivedRun, DATA_ARCHIVE,
};
pub use import::{ImportOptions, check_self_contained, resampling};
pub use package::{PACKAGE_EXTENSION, PACKAGE_FORMAT, PackageContent};
pub use runs::{RunError, RunKind, RunRecord, RunStatus};
pub use validate::{Finding, Level, Validation};

use crate::analysis::Cancelled;
use crate::class::DataClass;
use crate::error::{Error, Result};
use crate::grid::GridSpec;
use crate::output::{Staging, Work, WorkDir};
use crate::preview::Preview;
use crate::resources::ExecutionSettings;

/// Database file of a project.
pub const DB_FILE: &str = "project.sqlite";
/// Directory of datasets.
pub const DATASETS_DIR: &str = "datasets";
/// Directory of runs.
pub const RUNS_DIR: &str = "runs";
/// Directory of disposable caches (preview tiles).
pub const CACHE_DIR: &str = "cache";
/// Lock file: imports and runs hold it shared, recovery exclusive.
pub const LOCK_FILE: &str = ".lock";
/// Suffix of files being deleted.
const DELETING: &str = ".deleting";
/// Mark of a project directory renamed by [`Project::remove`].
const REMOVED: &str = ".removed-";
/// File that marks a project as removed, while its directory cannot be renamed
/// (Windows refuses as long as a file in it is open).
const REMOVED_FILE: &str = ".removed";
/// Attempts to rename the directory of a removed project, and the pause
/// between them: requests keep its files open for a moment.
const RENAME_ATTEMPTS: u32 = 20;
const RENAME_PAUSE: std::time::Duration = std::time::Duration::from_millis(50);

/// Whether the directory `root` holds a project (not a removed one).
pub fn is_project(root: &Path) -> bool {
    root.join(DB_FILE).is_file() && !root.join(REMOVED_FILE).exists()
}

/// A new name next to `root` for a project being removed.
fn removed_path(root: &Path) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let mut name = root.as_os_str().to_owned();
    name.push(format!("{REMOVED}{}-{nanos:x}", std::process::id()));
    PathBuf::from(name)
}

/// Delete what removals, and creations and imports that were killed, left in
/// `projects` (a directory of projects); at startup, when none is in progress.
pub fn purge_removed(projects: &Path) {
    let Ok(entries) = std::fs::read_dir(projects) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        if name.contains(REMOVED) || WorkDir::is_one(&name) {
            let _ = std::fs::remove_dir_all(path);
        } else {
            clear_removed(&path);
        }
    }
}

/// Free `root` from what a removed project left there, if any: renamed
/// aside first, since the mark must not be deleted before the database.
pub fn clear_removed(root: &Path) {
    if !root.join(REMOVED_FILE).is_file() {
        return;
    }
    let aside = removed_path(root);
    for attempt in 1..=RENAME_ATTEMPTS {
        match std::fs::rename(root, &aside) {
            Ok(()) => {
                let _ = std::fs::remove_dir_all(&aside);
                return;
            }
            Err(_) if attempt < RENAME_ATTEMPTS => std::thread::sleep(RENAME_PAUSE),
            Err(_) => {}
        }
    }
}

/// A hold on a project while an import or a run works in it; released when
/// dropped.
#[derive(Debug)]
pub struct Activity(#[allow(dead_code)] std::fs::File);

/// Identifier of a dataset, saved job or run (never reused).
pub type Id = i64;

/// A project.
#[derive(Debug)]
pub struct Project {
    root: PathBuf,
    db_path: PathBuf,
    db: Connection,
}

/// Name, grid and DEM of a project.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ProjectInfo {
    /// Name.
    pub name: String,
    /// Free description.
    pub description: String,
    /// Creation time, seconds since the Unix epoch.
    pub created: i64,
    /// Dataset holding the DEM, which defines the grid.
    pub dem: Id,
    /// The project grid.
    pub grid: GridInfo,
    /// Whether this is the demo project, built from the AccessMod 5 sample
    /// data.
    #[serde(default)]
    pub demo: bool,
}

/// The grid every raster of a project lies on.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct GridInfo {
    /// Columns.
    pub cols: usize,
    /// Rows.
    pub rows: usize,
    /// GDAL geotransform.
    pub geo_transform: [f64; 6],
    /// CRS as WKT.
    pub crs_wkt: String,
}

/// A dataset of the catalogue.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct DatasetRecord {
    /// Identifier.
    pub id: Id,
    /// Data class.
    pub class: DataClass,
    /// Tags (AccessMod 5): with the class, they name the dataset uniquely.
    pub tags: Vec<String>,
    /// File, relative to the project.
    pub file: String,
    /// Where it comes from.
    pub origin: Origin,
    /// SHA-256 of the file.
    pub sha256: String,
    /// Size of the file, bytes.
    pub bytes: u64,
    /// What it holds, for lists and legends.
    pub summary: Summary,
    /// Creation time, seconds since the Unix epoch.
    pub created: i64,
}

impl DatasetRecord {
    /// A sentence for outcomes when the import converted the cell type,
    /// e.g. "converted from Float32 to Int32: all values are whole".
    pub fn conversion(&self) -> Option<String> {
        match &self.origin {
            Origin::Import {
                converted_from: Some(from),
                ..
            } => Some(format!(
                "converted from {from} to Int32: all values are whole"
            )),
            _ => None,
        }
    }
}

/// Where a dataset comes from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Origin {
    /// Imported from a file.
    Import {
        /// Source file as given.
        source: String,
        /// Layer read (vectors).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        layer: Option<String>,
        /// Floating-point type of a class raster written as Int32, its
        /// values all whole (e.g. `Float32`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        converted_from: Option<String>,
    },
    /// Written by a run.
    Run {
        /// The run.
        run: Id,
        /// File in the run's output directory.
        file: String,
    },
}

/// What a dataset holds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Summary {
    /// Raster: overviews and statistics.
    Raster(Preview),
    /// Vector layer.
    Vector(VectorSummary),
    /// Table.
    Table(TableSummary),
}

/// Content of a vector dataset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VectorSummary {
    /// Features.
    pub features: u64,
    /// OGR geometry type of the layer, e.g. `Point`.
    pub geometry: String,
    /// Attribute fields, in order.
    pub fields: Vec<String>,
}

/// Content of a table dataset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TableSummary {
    /// Data rows (header excluded).
    pub rows: u64,
    /// Columns of the header.
    pub columns: Vec<String>,
}

/// A saved job: a draft job document, possibly incomplete.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SavedJob {
    /// Identifier.
    pub id: Id,
    /// Analysis name (`travel-time`).
    pub analysis: String,
    /// Free name.
    pub name: String,
    /// The job document, paths relative to the project.
    pub document: serde_json::Value,
    /// Revision, increased by every save.
    pub revision: i64,
    /// Last change, seconds since the Unix epoch.
    pub updated: i64,
}

/// Tags as AccessMod 5 keeps them (`amGetUniqueTags`): Latin letters
/// transliterated to ASCII (`santé` → `sante`, `ß` → `ss`), any character
/// but letters and digits separates words, duplicates removed, order kept.
pub fn normalize_tags<S: AsRef<str>>(tags: &[S]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for tag in tags {
        let ascii = latin_to_ascii(tag.as_ref());
        for word in ascii.split(|c: char| !c.is_alphanumeric()) {
            if !word.is_empty() && !out.iter().any(|t| t == word) {
                out.push(word.to_owned());
            }
        }
    }
    out
}

/// Latin letters without their diacritics, ligatures spelled out, as ICU's
/// `Latin-ASCII` transform does for the letters tags use. Other scripts
/// are kept.
pub(crate) fn latin_to_ascii(text: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    use unicode_normalization::char::is_combining_mark;
    let mut out = String::with_capacity(text.len());
    for c in text.nfd().filter(|c| !is_combining_mark(*c)) {
        match c {
            'ß' => out.push_str("ss"),
            'ẞ' => out.push_str("SS"),
            'æ' => out.push_str("ae"),
            'Æ' => out.push_str("AE"),
            'œ' => out.push_str("oe"),
            'Œ' => out.push_str("OE"),
            'ø' => out.push('o'),
            'Ø' => out.push('O'),
            'đ' | 'ð' => out.push('d'),
            'Đ' | 'Ð' => out.push('D'),
            'ł' => out.push('l'),
            'Ł' => out.push('L'),
            'þ' => out.push_str("th"),
            'Þ' => out.push_str("TH"),
            'ı' => out.push('i'),
            other => out.push(other),
        }
    }
    out
}

/// A new instance: time, process and a counter.
pub(crate) fn fresh_instance() -> String {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("{nanos:x}-{:x}-{n:x}", std::process::id())
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// `root` must not exist, or be an empty directory.
fn check_empty(root: &Path) -> Result<()> {
    if !root.exists() {
        return Ok(());
    }
    let mut entries = std::fs::read_dir(root)
        .map_err(|_| Error::invalid(format!("{} exists and is not a directory", root.display())))?;
    if entries.next().is_some() {
        return Err(Error::invalid(format!(
            "{} is not empty: a project is created in a new or empty directory",
            root.display()
        )));
    }
    Ok(())
}

/// Rename `from` to `to`; nothing to do when `from` does not exist.
fn rename_if_exists(from: &Path, to: &Path) -> Result<()> {
    match std::fs::rename(from, to) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(Error::file(from)(e)),
    }
}

/// `path` relative to the project: no root, no `..`, not empty.
fn check_relative(path: &Path) -> std::result::Result<(), String> {
    if path.as_os_str().is_empty() {
        return Err("empty path".into());
    }
    for component in path.components() {
        match component {
            Component::Normal(_) | Component::CurDir => {}
            _ => {
                return Err(format!(
                    "{} leaves the project (paths are relative to the project, without `..`)",
                    path.display()
                ));
            }
        }
    }
    Ok(())
}

impl Project {
    /// Create a project in `root` (new or empty directory) on the grid of
    /// `dem`, which becomes its first dataset.
    pub fn create(
        root: &Path,
        name: &str,
        description: &str,
        dem: &Path,
        settings: &ExecutionSettings,
        cancelled: Cancelled<'_>,
    ) -> Result<Self> {
        Self::create_with(
            root,
            name,
            description,
            dem,
            settings,
            cancelled,
            |_| Ok(()),
        )
    }

    /// [`Project::create`], then `populate` (imports, metadata) before the
    /// project appears in `root`: it appears whole or not at all.
    pub fn create_with(
        root: &Path,
        name: &str,
        description: &str,
        dem: &Path,
        settings: &ExecutionSettings,
        cancelled: Cancelled<'_>,
        populate: impl FnOnce(&Self) -> Result<()>,
    ) -> Result<Self> {
        let name = name.trim();
        if name.is_empty() {
            return Err(Error::invalid("a project needs a name"));
        }
        check_empty(root)?;
        // The DEM must define a grid before anything is written.
        GridSpec::open_dem(dem)?;
        // Build the project in a directory of its own next to `root`, then
        // move it in place: a failure removes only what this call wrote.
        let parent = match root.parent() {
            Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
            _ => PathBuf::from("."),
        };
        std::fs::create_dir_all(&parent).map_err(Error::file(&parent))?;
        let work = WorkDir::new(&parent, Work::Project);
        let staging = work.path();
        std::fs::create_dir(staging).map_err(Error::file(staging))?;
        Self::create_in(staging, name, description, dem, settings, cancelled)
            .and_then(|project| populate(&project).map(|()| project))
            .and_then(|project| {
                // Close the database before moving its directory.
                drop(project);
                if root.exists() {
                    // Still empty (checked above): only an empty directory
                    // can be removed.
                    std::fs::remove_dir(root).map_err(|_| {
                        Error::invalid(format!(
                            "{} is not empty: a project is created in a new or empty directory",
                            root.display()
                        ))
                    })?;
                }
                std::fs::rename(staging, root).map_err(Error::file(root))
            })?;
        Self::open(root)
    }

    fn create_in(
        root: &Path,
        name: &str,
        description: &str,
        dem: &Path,
        settings: &ExecutionSettings,
        cancelled: Cancelled<'_>,
    ) -> Result<Self> {
        for dir in [DATASETS_DIR, RUNS_DIR] {
            let path = root.join(dir);
            std::fs::create_dir_all(&path).map_err(Error::file(&path))?;
        }
        let db_path = root.join(DB_FILE);
        let db = db::open(&db_path, true)?;
        let project = Self {
            root: root.to_path_buf(),
            db_path,
            db,
        };
        project
            .db
            .execute(
                "INSERT INTO project (id, name, description, created, instance)
                 VALUES (1, ?1, ?2, ?3, ?4)",
                params![name, description, now(), fresh_instance()],
            )
            .map_err(project.db_error())?;
        let record = project.import_dem(dem, settings, cancelled)?;
        project
            .db
            .execute("UPDATE project SET dem = ?1", [record.id])
            .map_err(project.db_error())?;
        Ok(project)
    }

    /// Hold the project for an import, a run or queuing a run: several may
    /// hold it at once, across processes; [`Project::recover`] and
    /// [`Project::remove`] wait for none. Fails once the project was
    /// removed, even when the removal ended while this call waited.
    pub fn activity(&self) -> Result<Activity> {
        let path = self.root.join(LOCK_FILE);
        if !is_project(&self.root) {
            return Err(Error::invalid("the project was removed"));
        }
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .map_err(Error::file(&path))?;
        file.lock_shared().map_err(Error::file(&path))?;
        // A removal may have ended while this call waited for the lock.
        if !is_project(&self.root) {
            return Err(Error::invalid("the project was removed"));
        }
        Ok(Activity(file))
    }

    /// Open the project in `root`.
    pub fn open(root: &Path) -> Result<Self> {
        let db_path = root.join(DB_FILE);
        if !is_project(root) {
            return Err(Error::invalid(format!(
                "{} is not a project (no {DB_FILE}, or removed)",
                root.display()
            )));
        }
        let db = db::open(&db_path, false)?;
        Ok(Self {
            root: root.to_path_buf(),
            db_path,
            db,
        })
    }

    /// Project directory.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Directory of disposable caches; anything in it may be deleted.
    pub fn cache_dir(&self) -> PathBuf {
        self.root.join(CACHE_DIR)
    }

    fn db_error(&self) -> impl FnOnce(rusqlite::Error) -> Error + '_ {
        Error::database(&self.db_path)
    }

    /// Mark the project as the demo.
    pub(crate) fn mark_demo(&self) -> Result<()> {
        self.db
            .execute("UPDATE project SET demo = 1", [])
            .map_err(self.db_error())?;
        Ok(())
    }

    /// Record the manifest of the Project Creator that made the project
    /// (JSON text).
    pub(crate) fn set_creator(&self, manifest: &str) -> Result<()> {
        self.db
            .execute("UPDATE project SET creator = ?1", [manifest])
            .map_err(self.db_error())?;
        Ok(())
    }

    /// Make this copy another project than the one it was copied from (a
    /// restored project file): a fresh instance, not the demo.
    fn renew(&self) -> Result<()> {
        self.db
            .execute(
                "UPDATE project SET instance = ?1, demo = 0",
                [fresh_instance()],
            )
            .map_err(self.db_error())?;
        Ok(())
    }

    /// This copy of the project: fresh at creation and at a restore (a
    /// project file keeps its creation time), so a project made again at
    /// the same path is another.
    pub fn instance(&self) -> Result<String> {
        self.db
            .query_row("SELECT instance FROM project", [], |r| r.get(0))
            .map_err(self.db_error())
    }

    /// The DEM, which defines the grid.
    fn dem_id(&self) -> Result<Id> {
        self.db
            .query_row("SELECT dem FROM project", [], |r| r.get::<_, Option<Id>>(0))
            .optional()
            .map_err(self.db_error())?
            .flatten()
            .ok_or_else(|| Error::invalid("the project has no DEM"))
    }

    /// Name, grid and DEM.
    pub fn info(&self) -> Result<ProjectInfo> {
        let (name, description, created, demo): (String, String, i64, bool) = self
            .db
            .query_row(
                "SELECT name, description, created, demo FROM project",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .map_err(self.db_error())?;
        let dem = self.dem_id()?;
        let grid = self.grid()?;
        Ok(ProjectInfo {
            name,
            description,
            created,
            dem,
            demo,
            grid: GridInfo {
                cols: grid.cols,
                rows: grid.rows,
                geo_transform: grid.geo_transform,
                crs_wkt: grid.srs.to_wkt().unwrap_or_default(),
            },
        })
    }

    /// Change the name and description.
    pub fn rename(&self, name: &str, description: &str) -> Result<()> {
        let name = name.trim();
        if name.is_empty() {
            return Err(Error::invalid("a project needs a name"));
        }
        self.db
            .execute(
                "UPDATE project SET name = ?1, description = ?2",
                params![name, description],
            )
            .map_err(self.db_error())?;
        Ok(())
    }

    /// The grid of the project: the DEM's.
    pub fn grid(&self) -> Result<GridSpec> {
        let record = self.dataset(self.dem_id()?)?;
        Ok(GridSpec::open_dem(&self.root.join(&record.file))?.1)
    }

    /// Absolute path of a path relative to the project, checked to stay
    /// inside it.
    pub fn resolve(&self, relative: &Path) -> Result<PathBuf> {
        check_relative(relative).map_err(Error::invalid)?;
        Ok(self.root.join(relative))
    }

    /// Whether `relative` is a directory of the project itself: its real
    /// path is where it is named, no link on the way.
    pub(crate) fn owns_dir(&self, relative: &Path) -> bool {
        let real = |p: &Path| std::fs::canonicalize(p).ok();
        match (real(&self.root), real(&self.root.join(relative))) {
            (Some(root), Some(dir)) => dir.is_dir() && dir == root.join(relative),
            _ => false,
        }
    }

    /// [`Project::resolve`] of an existing file, checked to stay inside the
    /// project once symbolic links are resolved: what is read for a client
    /// (archives, downloads) never leaves the project.
    pub fn resolve_existing(&self, relative: &Path) -> Result<PathBuf> {
        let path = self.resolve(relative)?;
        let root = std::fs::canonicalize(&self.root).map_err(Error::file(&self.root))?;
        let real = std::fs::canonicalize(&path).map_err(Error::file(&path))?;
        if !real.starts_with(&root) {
            return Err(Error::invalid(format!(
                "{} leaves the project through a link",
                relative.display()
            )));
        }
        Ok(path)
    }

    /// Clean up after a crash: half-done imports and deletions are removed,
    /// runs left queued or running are marked interrupted. Only when no
    /// process is importing or running in this project (none holds it,
    /// [`Project::activity`]); otherwise nothing is done and `false` is
    /// returned.
    pub fn recover(&self) -> Result<bool> {
        let path = self.root.join(LOCK_FILE);
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .map_err(Error::file(&path))?;
        match file.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => return Ok(false),
            Err(std::fs::TryLockError::Error(e)) => return Err(Error::file(&path)(e)),
        }
        let mut stmt = self
            .db
            .prepare(
                "SELECT d.id, coalesce(f.path, '') FROM datasets d
                 LEFT JOIN files f ON f.dataset = d.id WHERE d.state IN ('importing', 'deleting')",
            )
            .map_err(self.db_error())?;
        let stale: Vec<(Id, String)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(self.db_error())?
            .collect::<rusqlite::Result<_>>()
            .map_err(self.db_error())?;
        drop(stmt);
        for (id, file) in stale {
            // An import or a deletion: its file goes (run outputs are
            // registered ready, at once).
            if !file.is_empty() {
                self.remove_files(&format!("{file}{DELETING}"))?;
                self.remove_files(&file)?;
            }
            self.db
                .execute("DELETE FROM datasets WHERE id = ?1", [id])
                .map_err(self.db_error())?;
        }
        self.db
            .execute(
                "UPDATE runs SET status = 'interrupted', finished = ?1
                 WHERE status IN ('queued', 'running')",
                [now()],
            )
            .map_err(self.db_error())?;
        // Archives and exports whose writing was interrupted: their
        // temporary files (`.partial`, a database snapshot) start with a dot.
        for dir in [self.root.join(ARCHIVES_DIR), self.exports_dir()] {
            if let Ok(entries) = std::fs::read_dir(dir) {
                for entry in entries.flatten() {
                    if entry.file_name().to_string_lossy().starts_with('.') {
                        let _ = std::fs::remove_file(entry.path());
                    }
                }
            }
        }
        // Outputs of analyses that did not end done (killed, or whose
        // outputs could not be registered): nothing records them.
        let unfinished: Vec<String> = {
            let mut stmt = self
                .db
                .prepare(
                    "SELECT output_dir FROM runs WHERE kind = 'analysis' AND output_dir != ''
                     AND status NOT IN ('done', 'queued', 'running')",
                )
                .map_err(self.db_error())?;
            stmt.query_map([], |r| r.get(0))
                .map_err(self.db_error())?
                .collect::<rusqlite::Result<_>>()
                .map_err(self.db_error())?
        };
        for dir in unfinished {
            if self.owns_dir(Path::new(&dir)) {
                let _ = std::fs::remove_dir_all(self.root.join(&dir));
            }
        }
        // Outputs of runs killed before they were moved in place.
        if let Ok(entries) = std::fs::read_dir(self.root.join(RUNS_DIR)) {
            for entry in entries.flatten() {
                if Staging::is_one(&entry.file_name().to_string_lossy()) {
                    let _ = std::fs::remove_dir_all(entry.path());
                }
            }
        }
        // Dropping `file` releases the lock.
        Ok(true)
    }

    /// Remove the project and every file in it. Refused while a process
    /// imports or runs in it ([`Project::activity`]) or a run is queued.
    /// It is first marked as removed ([`is_project`]): from then on the
    /// removal is done. The directory is then renamed aside, to a new
    /// `<root>.removed-<id>`, and its files deleted; what a failure leaves
    /// (files still open, on Windows) is deleted by [`purge_removed`].
    pub fn remove(self) -> Result<()> {
        self.remove_instance(None)
    }

    /// [`Project::remove`], only if it is still `instance` (checked under
    /// the lock that removal holds): a project made again at its path since
    /// is kept.
    pub fn remove_if(self, instance: &str) -> Result<()> {
        self.remove_instance(Some(instance))
    }

    fn remove_instance(self, expected: Option<&str>) -> Result<()> {
        let path = self.root.join(LOCK_FILE);
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .map_err(Error::file(&path))?;
        match file.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => {
                return Err(Error::invalid(
                    "the project is in use by an import or a run; try again when it ends",
                ));
            }
            Err(std::fs::TryLockError::Error(e)) => return Err(Error::file(&path)(e)),
        }
        // Read again under the lock, from the directory there now: the
        // connection opened before may be on a project removed and made
        // again at this path meanwhile (nobody can while the lock is held).
        if let Some(expected) = expected
            && Self::open(&self.root)?.instance()? != expected
        {
            return Err(Error::invalid(
                "the project was made again since its removal was asked: nothing removed",
            ));
        }
        let pending: i64 = self
            .db
            .query_row(
                "SELECT COUNT(*) FROM runs WHERE status IN ('queued', 'running')",
                [],
                |r| r.get(0),
            )
            .map_err(self.db_error())?;
        if pending > 0 {
            return Err(Error::invalid(
                "the project has queued or running runs; cancel them first",
            ));
        }
        let Self { root, db, .. } = self;
        let mark = root.join(REMOVED_FILE);
        std::fs::File::create(&mark).map_err(Error::file(&mark))?;
        // The project is gone; a failure from here leaves files for
        // `purge_removed`. Windows renames no directory with a file open in
        // it: the database and the lock file are closed before.
        drop(db);
        drop(file);
        clear_removed(&root);
        Ok(())
    }

    // ---- datasets ------------------------------------------------------

    /// Datasets, of `class` when given, by identifier.
    pub fn datasets(&self, class: Option<DataClass>) -> Result<Vec<DatasetRecord>> {
        let mut stmt = self
            .db
            .prepare(
                "SELECT d.id, d.class, d.tags, f.path, d.origin, f.sha256, f.bytes, d.preview,
                 d.created FROM datasets d JOIN files f ON f.dataset = d.id
                 WHERE d.state = 'ready' AND (?1 IS NULL OR d.class = ?1) ORDER BY d.id",
            )
            .map_err(self.db_error())?;
        let rows = stmt
            .query_map([class.map(DataClass::code)], dataset_row)
            .map_err(self.db_error())?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(self.db_error())?;
        rows.into_iter().map(|row| row.decode()).collect()
    }

    /// Dataset `id`.
    pub fn dataset(&self, id: Id) -> Result<DatasetRecord> {
        self.db
            .query_row(
                "SELECT d.id, d.class, d.tags, f.path, d.origin, f.sha256, f.bytes, d.preview,
                 d.created FROM datasets d JOIN files f ON f.dataset = d.id
                 WHERE d.state = 'ready' AND d.id = ?1",
                [id],
                dataset_row,
            )
            .optional()
            .map_err(self.db_error())?
            .ok_or_else(|| Error::invalid(format!("no dataset {id} in this project")))?
            .decode()
    }

    /// Replace the tags of dataset `id`.
    pub fn retag(&self, id: Id, tags: &[String]) -> Result<DatasetRecord> {
        let record = self.dataset(id)?;
        let tags = self.free_tags(record.class, tags, Some(id))?;
        self.db
            .execute(
                "UPDATE datasets SET tags = ?1, tags_key = ?2 WHERE id = ?3",
                params![json(&tags)?, tags.join("_"), id],
            )
            .map_err(self.db_error())?;
        self.dataset(id)
    }

    /// Remove dataset `id` and its files. The DEM cannot be removed.
    pub fn remove_dataset(&self, id: Id) -> Result<()> {
        if self.dem_id()? == id {
            return Err(Error::invalid(
                "the DEM defines the project grid and cannot be removed",
            ));
        }
        let record = self.dataset(id)?;
        if let Some(reader) = self.active_reader(id, None)? {
            return Err(Error::invalid(format!(
                "dataset {id} is read by run {reader}: remove it once that run ends"
            )));
        }
        // Files are moved and deleted only in the project's own
        // directory, never through a link (a project file may hold one).
        let parent = Path::new(&record.file).parent().unwrap_or(Path::new(""));
        if self.root.join(parent).exists() && !self.owns_dir(parent) {
            return Err(Error::invalid(format!(
                "dataset {id}: {} is reached through a link; nothing removed",
                record.file
            )));
        }
        // Claim the row first: two removals cannot both proceed, and an
        // interrupted one is finished by `recover`. Atomic with the reader
        // check: a run recording this dataset as an input (`link_inputs`)
        // either comes first and keeps it, or finds it being deleted.
        let claimed = self
            .db
            .execute(
                "UPDATE datasets SET state = 'deleting' WHERE id = ?1 AND state = 'ready'
                 AND NOT EXISTS (SELECT 1 FROM run_inputs i JOIN runs r ON r.id = i.run
                     WHERE i.dataset = ?1 AND r.status IN ('queued', 'running'))",
                [id],
            )
            .map_err(self.db_error())?;
        if claimed != 1 {
            if let Some(reader) = self.active_reader(id, None)? {
                return Err(Error::invalid(format!(
                    "dataset {id} is read by run {reader}: remove it once that run ends"
                )));
            }
            return Err(Error::invalid(format!("no dataset {id} in this project")));
        }
        // Move the files aside; on failure the dataset stays as it was.
        let path = self.resolve(Path::new(&record.file))?;
        let aside = self.resolve(Path::new(&format!("{}{DELETING}", record.file)))?;
        let moved = rename_if_exists(&path, &aside).and_then(|()| {
            rename_if_exists(
                &crate::preview::overview_path(&path),
                &crate::preview::overview_path(&aside),
            )
        });
        if let Err(error) = moved {
            let _ = rename_if_exists(&aside, &path);
            let _ = self.db.execute(
                "UPDATE datasets SET state = 'ready' WHERE id = ?1 AND state = 'deleting'",
                [id],
            );
            return Err(error);
        }
        self.db
            .execute("DELETE FROM datasets WHERE id = ?1", [id])
            .map_err(self.db_error())?;
        // Left-overs are removed by `recover` if this fails.
        let _ = self.remove_files(&format!("{}{DELETING}", record.file));
        Ok(())
    }

    /// Remove a file and its side files (overviews); a run directory it
    /// leaves empty (outputs kept after their run) goes too.
    fn remove_files(&self, file: &str) -> Result<()> {
        if file.is_empty() {
            return Ok(());
        }
        let path = self.resolve(Path::new(file))?;
        for path in [crate::preview::overview_path(&path), path] {
            match std::fs::remove_file(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(Error::file(&path)(e)),
            }
        }
        if let Some(dir) = Path::new(file).parent()
            && dir.starts_with(RUNS_DIR)
            && dir != Path::new(RUNS_DIR)
            && self.owns_dir(dir)
        {
            // Only when empty: never a directory with a file left.
            let _ = std::fs::remove_dir(self.root.join(dir));
        }
        Ok(())
    }

    /// Normalised `tags`, checked non-empty and free for `class` (ignoring
    /// dataset `except`).
    fn free_tags(
        &self,
        class: DataClass,
        tags: &[String],
        except: Option<Id>,
    ) -> Result<Vec<String>> {
        let tags = normalize_tags(tags);
        if tags.is_empty() {
            return Err(Error::invalid("a dataset needs at least one tag"));
        }
        let taken: Option<Id> = self
            .db
            .query_row(
                "SELECT id FROM datasets WHERE class = ?1 AND tags_key = ?2 AND id IS NOT ?3",
                params![class.code(), tags.join("_"), except],
                |r| r.get(0),
            )
            .optional()
            .map_err(self.db_error())?;
        if let Some(other) = taken {
            return Err(Error::invalid(format!(
                "dataset {other} is already a {} tagged {}",
                class.label(),
                tags.join(" ")
            )));
        }
        Ok(tags)
    }

    /// The dataset of `class` tagged `tags` that an output of run `run` would
    /// replace: none when the tags are free; refused without `overwrite`,
    /// for the project DEM, for a dataset being imported or removed, and for
    /// one that another queued or running run reads.
    fn replaceable(
        &self,
        class: DataClass,
        tags: &[String],
        overwrite: bool,
        run: Id,
    ) -> Result<Option<DatasetRecord>> {
        if !overwrite {
            return self.free_tags(class, tags, None).map(|_| None);
        }
        let tags = normalize_tags(tags);
        if tags.is_empty() {
            return Err(Error::invalid("a dataset needs at least one tag"));
        }
        let taken: Option<(Id, String)> = self
            .db
            .query_row(
                "SELECT id, state FROM datasets WHERE class = ?1 AND tags_key = ?2",
                params![class.code(), tags.join("_")],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(self.db_error())?;
        let Some((id, state)) = taken else {
            return Ok(None);
        };
        if state != "ready" || self.dem_id()? == id {
            return Err(Error::invalid(format!(
                "dataset {id}, a {} tagged {}, cannot be replaced now",
                class.label(),
                tags.join(" ")
            )));
        }
        if let Some(reader) = self.active_reader(id, Some(run))? {
            return Err(Error::invalid(format!(
                "dataset {id}, a {} tagged {}, is read by run {reader}: it is replaced only once \
                 that run ends",
                class.label(),
                tags.join(" ")
            )));
        }
        self.dataset(id).map(Some)
    }

    /// A queued or running run (other than `except`) that reads dataset
    /// `id`: an analysis on its inputs, an archive or export on its files.
    pub(crate) fn active_reader(&self, id: Id, except: Option<Id>) -> Result<Option<Id>> {
        self.db
            .query_row(
                "SELECT r.id FROM run_inputs i JOIN runs r ON r.id = i.run
                 WHERE i.dataset = ?1 AND r.id IS NOT ?2 AND r.status IN ('queued', 'running')
                 ORDER BY r.id LIMIT 1",
                params![id, except],
                |r| r.get(0),
            )
            .optional()
            .map_err(self.db_error())
    }

    /// Reserve a dataset row (state `importing`) and its file, together.
    fn reserve(&self, class: DataClass, tags: &[String], origin: &Origin) -> Result<(Id, String)> {
        let tags = self.free_tags(class, tags, None)?;
        let (key, tags, origin) = (tags.join("_"), json(&tags)?, json(origin)?);
        (|| {
            let tx = self.db.unchecked_transaction()?;
            tx.execute(
                "INSERT INTO datasets (class, tags, tags_key, state, origin, created)
                 VALUES (?1, ?2, ?3, 'importing', ?4, ?5)",
                params![class.code(), tags, key, origin, now()],
            )?;
            let id = tx.last_insert_rowid();
            let file = layout::dataset_file(id, class.kind());
            tx.execute(
                "INSERT INTO files (path, dataset) VALUES (?1, ?2)",
                params![file, id],
            )?;
            tx.commit().map(|()| Ok((id, file)))
        })()
        .map_err(self.db_error())?
    }

    /// Mark a reserved dataset ready, with its file `file` (relative).
    fn complete(
        &self,
        id: Id,
        file: &str,
        summary: &Summary,
        cancelled: Cancelled<'_>,
    ) -> Result<DatasetRecord> {
        let path = self.resolve(Path::new(file))?;
        let fingerprint = crate::report::fingerprints(&[("dataset", &path)], cancelled)?
            .pop()
            .ok_or_else(|| Error::invalid("no fingerprint"))?;
        let summary = json(summary)?;
        let changed = (|| {
            let tx = self.db.unchecked_transaction()?;
            let changed = tx.execute(
                "UPDATE datasets SET state = 'ready', preview = ?1
                 WHERE id = ?2 AND state = 'importing'",
                params![summary, id],
            )?;
            if changed == 1 {
                tx.execute(
                    "UPDATE files SET bytes = ?1, sha256 = ?2 WHERE dataset = ?3",
                    params![fingerprint.bytes as i64, fingerprint.sha256, id],
                )?;
            }
            tx.commit().map(|()| changed)
        })()
        .map_err(self.db_error())?;
        if changed != 1 {
            return Err(Error::invalid(format!(
                "dataset {id} was removed while it was being imported"
            )));
        }
        self.dataset(id)
    }

    /// Drop a reserved dataset after a failure.
    fn abandon(&self, id: Id, file: &str) {
        let _ = self.remove_files(file);
        let _ = self.db.execute("DELETE FROM datasets WHERE id = ?1", [id]);
    }

    // ---- saved jobs ----------------------------------------------------

    /// Save a job document: a new job when `id` is `None`; otherwise job
    /// `id`, which must still be at `revision` (the one the caller read), so
    /// that two users editing one job cannot overwrite each other silently.
    pub fn save_job(
        &self,
        id: Option<(Id, i64)>,
        analysis: &str,
        name: &str,
        document: &serde_json::Value,
    ) -> Result<SavedJob> {
        if !crate::analysis::job_schemas()
            .iter()
            .any(|(n, _)| *n == analysis)
        {
            return Err(Error::invalid(format!("no analysis named {analysis:?}")));
        }
        // A draft may be incomplete, but it is a JSON object.
        if !document.is_object() {
            return Err(Error::invalid("a job document is a JSON object"));
        }
        let text = serde_json::to_string(document).map_err(|e| Error::invalid(e.to_string()))?;
        let id = match id {
            Some((id, revision)) => {
                let changed = self
                    .db
                    .execute(
                        "UPDATE jobs SET analysis = ?1, name = ?2, document = ?3, updated = ?4,
                         revision = revision + 1 WHERE id = ?5 AND revision = ?6",
                        params![analysis, name, text, now(), id, revision],
                    )
                    .map_err(self.db_error())?;
                if changed == 0 {
                    let current = self.job(id)?;
                    return Err(Error::invalid(format!(
                        "saved job {id} changed since revision {revision} (now {}): reload it",
                        current.revision
                    )));
                }
                id
            }
            None => {
                self.db
                    .execute(
                        "INSERT INTO jobs (analysis, name, document, updated) VALUES (?1, ?2, ?3, ?4)",
                        params![analysis, name, text, now()],
                    )
                    .map_err(self.db_error())?;
                self.db.last_insert_rowid()
            }
        };
        self.job(id)
    }

    /// Saved jobs, by identifier.
    pub fn jobs(&self) -> Result<Vec<SavedJob>> {
        let mut stmt = self
            .db
            .prepare("SELECT id, analysis, name, document, revision, updated FROM jobs ORDER BY id")
            .map_err(self.db_error())?;
        let rows = stmt
            .query_map([], job_row)
            .map_err(self.db_error())?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(self.db_error())?;
        rows.into_iter().map(|r| r.decode()).collect()
    }

    /// Saved job `id`.
    pub fn job(&self, id: Id) -> Result<SavedJob> {
        self.db
            .query_row(
                "SELECT id, analysis, name, document, revision, updated FROM jobs WHERE id = ?1",
                [id],
                job_row,
            )
            .optional()
            .map_err(self.db_error())?
            .ok_or_else(|| Error::invalid(format!("no saved job {id} in this project")))?
            .decode()
    }

    /// Remove saved job `id`.
    pub fn remove_job(&self, id: Id) -> Result<()> {
        let removed = self
            .db
            .execute("DELETE FROM jobs WHERE id = ?1", [id])
            .map_err(self.db_error())?;
        if removed == 0 {
            return Err(Error::invalid(format!("no saved job {id} in this project")));
        }
        Ok(())
    }
}

/// JSON text of `value` for a database column.
fn json(value: &impl Serialize) -> Result<String> {
    serde_json::to_string(value).map_err(|e| Error::invalid(format!("cannot encode: {e}")))
}

/// JSON column `text` decoded.
fn decode<T: serde::de::DeserializeOwned>(text: &str, what: &str) -> Result<T> {
    serde_json::from_str(text)
        .map_err(|e| Error::invalid(format!("project database: invalid {what} ({e})")))
}

/// Raw dataset row, with its file.
#[derive(Clone)]
pub(super) struct DatasetRow {
    pub(super) id: Id,
    class: String,
    tags: String,
    pub(super) file: String,
    origin: String,
    pub(super) sha256: Option<String>,
    pub(super) bytes: Option<i64>,
    preview: Option<String>,
    created: i64,
}

/// A [`DatasetRow`] from columns id, class, tags, file, origin, sha256,
/// bytes, preview, created.
pub(super) fn dataset_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<DatasetRow> {
    Ok(DatasetRow {
        id: r.get(0)?,
        class: r.get(1)?,
        tags: r.get(2)?,
        file: r.get(3)?,
        origin: r.get(4)?,
        sha256: r.get(5)?,
        bytes: r.get(6)?,
        preview: r.get(7)?,
        created: r.get(8)?,
    })
}

impl DatasetRow {
    /// The record, as every reader decodes it.
    pub(super) fn decode(self) -> Result<DatasetRecord> {
        Ok(DatasetRecord {
            id: self.id,
            class: DataClass::from_code(&self.class).ok_or_else(|| {
                Error::invalid(format!(
                    "project database: unknown class {} of dataset {}",
                    self.class, self.id
                ))
            })?,
            tags: decode(&self.tags, &format!("tags of dataset {}", self.id))?,
            file: self.file,
            origin: decode(&self.origin, &format!("origin of dataset {}", self.id))?,
            sha256: self.sha256.unwrap_or_default(),
            bytes: self.bytes.unwrap_or(0) as u64,
            summary: decode(
                self.preview.as_deref().unwrap_or("null"),
                &format!("summary of dataset {}", self.id),
            )?,
            created: self.created,
        })
    }
}

/// Raw saved-job row.
struct JobRow {
    id: Id,
    analysis: String,
    name: String,
    document: String,
    revision: i64,
    updated: i64,
}

fn job_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<JobRow> {
    Ok(JobRow {
        id: r.get(0)?,
        analysis: r.get(1)?,
        name: r.get(2)?,
        document: r.get(3)?,
        revision: r.get(4)?,
        updated: r.get(5)?,
    })
}

impl JobRow {
    fn decode(self) -> Result<SavedJob> {
        Ok(SavedJob {
            id: self.id,
            analysis: self.analysis,
            name: self.name,
            document: decode(&self.document, "job document")?,
            revision: self.revision,
            updated: self.updated,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_split_on_anything_but_letters_and_digits() {
        assert_eq!(
            normalize_tags(&["Road network; 2024", "road", "network"]),
            vec!["Road", "network", "2024", "road"]
        );
        assert_eq!(normalize_tags(&["  ", "--"]), Vec::<String>::new());
        // Latin-ASCII, as AccessMod 5 (`stri_trans_general`).
        assert_eq!(
            normalize_tags(&["santé publique"]),
            vec!["sante", "publique"]
        );
        assert_eq!(
            normalize_tags(&["Straße", "Ærø", "œuvre", "Łódź"]),
            vec!["Strasse", "AEro", "oeuvre", "Lodz"]
        );
        assert_eq!(normalize_tags(&["_a__b_ "]), vec!["a", "b"]);
    }

    #[test]
    fn relative_paths_stay_inside() {
        assert!(check_relative(Path::new("datasets/3.tif")).is_ok());
        assert!(check_relative(Path::new("./runs/7/x.tif")).is_ok());
        assert!(check_relative(Path::new("../other/x.tif")).is_err());
        assert!(check_relative(Path::new("datasets/../../x")).is_err());
        assert!(check_relative(Path::new("/etc/passwd")).is_err());
        assert!(check_relative(Path::new("")).is_err());
    }
}
