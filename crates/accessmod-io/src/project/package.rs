//! Project files (`.am6p`, in place of AccessMod 5's `.am5p`): a whole
//! project in one zip, to move it to another machine or keep it.
//!
//! The zip holds `project.sqlite` (a consistent snapshot, `VACUUM INTO`,
//! even while the project is used), the file of every ready dataset with its
//! overviews (`.ovr`: a project opens ready to preview), and the `run.json`
//! of each run directory; `manifest.json` lists every file with its SHA-256
//! ([`crate::archive`]). Without results, run outputs are left out and the
//! runs keep only their jobs: a smaller file that replays.
//!
//! Importing treats the file as hostile: it is extracted by
//! [`crate::archive::extract`] into a new directory, its database must pass
//! SQLite's `quick_check`, hold no trigger nor view, open with this engine
//! (migrations, newer versions refused), and name only files inside it.

use crate::analysis::Monitor;
use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{DATASETS_DIR, DB_FILE, Id, Project, RUNS_DIR, now};
use crate::archive::{self, Entry, Limits, Source};
use crate::error::{Error, Result};
use crate::output::{Work, WorkDir};
use rusqlite::OptionalExtension;

/// `format` of a project file's manifest.
pub const PACKAGE_FORMAT: &str = "am6p";

/// Extension of project files.
pub const PACKAGE_EXTENSION: &str = "am6p";

/// Progress stage of an export: the database snapshot.
pub const STAGE_SNAPSHOT: &str = "snapshot";
/// Progress stage of an import: checking the database and files.
pub const STAGE_CHECK: &str = "check";

/// What a project file holds, in its manifest.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PackageContent {
    /// Project name.
    pub name: String,
    /// Free description.
    pub description: String,
    /// Datasets in the file.
    pub datasets: usize,
    /// Runs recorded.
    pub runs: usize,
    /// Whether run outputs are in the file.
    pub results: bool,
}

/// File name part of `name`: letters, digits, `-` and `_`.
fn file_stem(name: &str) -> String {
    let stem: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .take(48)
        .collect();
    let stem = stem.trim_matches('_').to_owned();
    if stem.is_empty() {
        "project".to_owned()
    } else {
        stem
    }
}

impl Project {
    /// Directory of the project's own exports, a disposable cache: exports
    /// older than an hour are removed by the next one
    /// ([`Project::export_latest`]).
    pub fn exports_dir(&self) -> PathBuf {
        self.cache_dir().join(PACKAGE_EXTENSION)
    }

    /// Export the project to [`Project::exports_dir`], removing exports older
    /// than an hour (time to download them) once it is written; the file name.
    pub fn export_latest(&self, results: bool, monitor: Monitor<'_>) -> Result<String> {
        let dir = self.exports_dir();
        let path = self.export_package(&dir, results, monitor)?;
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                // Earlier exports only, not the temporary files of one in
                // progress, nor one another export just returned.
                let other = entry.file_name().to_string_lossy().into_owned();
                let old = entry
                    .metadata()
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| t.elapsed().ok())
                    .is_some_and(|age| age > std::time::Duration::from_secs(3600));
                if other != name && old && other.ends_with(&format!(".{PACKAGE_EXTENSION}")) {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }
        Ok(name)
    }

    /// Path of export `name` of [`Project::exports_dir`].
    pub fn exported_package(&self, name: &str) -> Result<PathBuf> {
        let missing = || Error::invalid(format!("no project file {name:?}"));
        let plain = name.ends_with(&format!(".{PACKAGE_EXTENSION}"))
            && !name.starts_with('.')
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c));
        if !plain {
            return Err(missing());
        }
        let relative = Path::new(super::CACHE_DIR)
            .join(PACKAGE_EXTENSION)
            .join(name);
        let path = self.resolve_existing(&relative).map_err(|_| missing())?;
        if !path.is_file() {
            return Err(missing());
        }
        Ok(path)
    }

    /// Write the project to a new `.am6p` file in `dir` and return its path;
    /// `results`: with run outputs.
    pub fn export_package(
        &self,
        dir: &Path,
        results: bool,
        monitor: Monitor<'_>,
    ) -> Result<PathBuf> {
        // Held while files are read: the project is not removed meanwhile.
        let _hold = self.activity()?;
        let info = self.info()?;
        std::fs::create_dir_all(dir).map_err(Error::file(dir))?;
        let snapshot = dir.join(format!(
            ".snapshot-{}-{}.sqlite",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let result = self.write_package(
            dir,
            &snapshot,
            &info.name,
            &info.description,
            results,
            monitor,
        );
        let _ = std::fs::remove_file(&snapshot);
        result
    }

    fn write_package(
        &self,
        dir: &Path,
        snapshot: &Path,
        name: &str,
        description: &str,
        results: bool,
        monitor: Monitor<'_>,
    ) -> Result<PathBuf> {
        monitor.stage(STAGE_SNAPSHOT);
        self.db
            .execute("VACUUM INTO ?1", [snapshot.to_string_lossy()])
            .map_err(self.db_error())?;
        let mut copy = rusqlite::Connection::open(snapshot).map_err(Error::database(snapshot))?;
        prune_snapshot(&mut copy, results).map_err(Error::database(snapshot))?;
        let runs: i64 = copy
            .query_row("SELECT COUNT(*) FROM runs", [], |r| r.get(0))
            .map_err(Error::database(snapshot))?;
        let files: Vec<String> = {
            let mut stmt = copy
                .prepare("SELECT file FROM datasets ORDER BY id")
                .map_err(Error::database(snapshot))?;
            stmt.query_map([], |r| r.get(0))
                .map_err(Error::database(snapshot))?
                .collect::<rusqlite::Result<_>>()
                .map_err(Error::database(snapshot))?
        };
        let run_dirs: Vec<(String, String)> = {
            let mut stmt = copy
                .prepare(
                    "SELECT output_dir, analysis FROM runs
                     WHERE output_dir != '' AND kind = 'analysis' ORDER BY id",
                )
                .map_err(Error::database(snapshot))?;
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .map_err(Error::database(snapshot))?
                .collect::<rusqlite::Result<_>>()
                .map_err(Error::database(snapshot))?
        };
        drop(copy);
        let mut entries = vec![Entry {
            name: DB_FILE.to_owned(),
            source: Source::File(snapshot.to_path_buf()),
        }];
        let mut named = std::collections::HashSet::new();
        let mut add = |entries: &mut Vec<Entry>, name: String| -> Result<()> {
            if named.insert(name.clone()) {
                let path = self.resolve_existing(Path::new(&name))?;
                entries.push(Entry {
                    name,
                    source: Source::File(path),
                });
            }
            Ok(())
        };
        for file in &files {
            add(&mut entries, file.clone())?;
            let overview = format!("{file}.ovr");
            if self.root.join(&overview).is_file() {
                add(&mut entries, overview)?;
            }
        }
        if results {
            // The files each run owns: its reports and the outputs it
            // declares, those kept only with the run (e.g.
            // nearest_facility.json) too; nothing else its directory holds.
            for (run_dir, analysis) in &run_dirs {
                for name in super::validate::run_files(analysis) {
                    let file = format!("{run_dir}/{name}");
                    if self.root.join(&file).is_file() {
                        add(&mut entries, file)?;
                    }
                }
            }
        }
        let content = PackageContent {
            name: name.to_owned(),
            description: description.to_owned(),
            datasets: files.len(),
            runs: usize::try_from(runs).unwrap_or(0),
            results,
        };
        let content =
            serde_json::to_value(&content).map_err(|e| Error::invalid(format!("manifest: {e}")))?;
        let stem = file_stem(name);
        let stamp = archive::utc_stamp(now());
        let mut names = (1..).map(|n| match n {
            1 => format!("{stem}_{stamp}.{PACKAGE_EXTENSION}"),
            n => format!("{stem}_{stamp}_{n}.{PACKAGE_EXTENSION}"),
        });
        archive::write(dir, &mut names, &entries, PACKAGE_FORMAT, content, monitor)
            .map(|(path, _)| path)
    }

    /// Import the project file `package` as the new project directory
    /// `target`, which must not exist: extracted beside it, checked, then
    /// moved in place. The project is not the demo, whatever it was.
    pub fn import_package(
        package: &Path,
        target: &Path,
        limits: Limits,
        monitor: Monitor<'_>,
    ) -> Result<Project> {
        if target.exists() {
            return Err(Error::invalid(format!(
                "{} already exists",
                target.display()
            )));
        }
        let parent = target
            .parent()
            .ok_or_else(|| Error::invalid("a project directory needs a parent"))?;
        let work = WorkDir::new(parent, Work::Import);
        let staging = work.path();
        archive::extract(package, staging, limits, monitor).and_then(|manifest| {
            if manifest.format != PACKAGE_FORMAT {
                return Err(Error::invalid(format!(
                    "{} is not an AccessMod project file (format {:?})",
                    package.display(),
                    manifest.format
                )));
            }
            monitor.stage(STAGE_CHECK);
            check_database(&staging.join(DB_FILE))?;
            let project = Project::open(staging)?;
            project.check_files()?;
            project.check_fingerprints(&manifest)?;
            // A usable project: its metadata, grid and DEM.
            let info = project.info()?;
            project.dataset(info.dem)?;
            project
                .db
                .execute("DELETE FROM meta WHERE key = 'demo'", [])
                .map_err(project.db_error())?;
            // A restored copy is another project than the one exported.
            project.set_meta(super::INSTANCE, &super::fresh_instance())?;
            // Runs left unfinished in the file are interrupted here.
            project
                .db
                .execute(
                    "UPDATE runs SET status = 'interrupted', finished = ?1
                         WHERE status IN ('queued', 'running')",
                    [now()],
                )
                .map_err(project.db_error())?;
            // Exactly what this engine writes; the hashes were just checked
            // against the manifest, the sizes and the rest are checked here.
            let validation = project.validate_with(super::Level::Full, false, monitor)?;
            if !validation.is_valid() {
                let issues = validation
                    .findings
                    .iter()
                    .map(|f| format!("{}: {}", f.subject, f.problem))
                    .collect();
                return Err(Error::Validation { issues });
            }
            // Cancelled meanwhile: nothing is published.
            if monitor.is_cancelled() {
                return Err(Error::Cancelled);
            }
            Ok(())
        })?;
        std::fs::rename(staging, target).map_err(Error::file(target))?;
        Project::open(target)
    }

    /// Import `file` as the new project directory `target`: a project file
    /// ([`Self::import_package`]) or an AccessMod 5 data archive
    /// ([`crate::am5::import_archive`]). A non-empty `name` renames the
    /// project; otherwise it keeps the name in the file (a project file) or
    /// takes the file's (an archive). Returns the project and a summary.
    pub fn import_file(
        file: &Path,
        target: &Path,
        name: &str,
        limits: Limits,
        settings: &crate::resources::ExecutionSettings,
        monitor: Monitor<'_>,
    ) -> Result<(Project, String)> {
        use crate::am5;
        if am5::is_archive(&archive::file_names(file, limits)?) {
            let name = if name.is_empty() {
                am5::project_name(file)
            } else {
                name.to_owned()
            };
            let (project, report) =
                am5::import_archive(file, target, &name, limits, settings, monitor)?;
            return Ok((project, report.summary()));
        }
        let project = Self::import_package(file, target, limits, monitor)?;
        if !name.is_empty() {
            let description = project.info()?.description;
            project.rename(name, &description)?;
        }
        Ok((project, "imported".to_owned()))
    }

    /// Every ready dataset was written in the file as the project recorded
    /// it: the manifest (whose sizes and hashes [`archive::extract`] checked)
    /// gives its file the size and SHA-256 of its record. A file changed
    /// after it was registered would otherwise travel with a stale
    /// fingerprint and summary.
    fn check_fingerprints(&self, manifest: &archive::Manifest) -> Result<()> {
        let written: std::collections::HashMap<&str, &archive::ManifestFile> = manifest
            .files
            .iter()
            .map(|f| (f.path.as_str(), f))
            .collect();
        // Every ready record decodes too (class, tags, origin, summary); its
        // errors name the dataset.
        for record in self.datasets(None)? {
            let (id, file) = (record.id, &record.file);
            let Some(entry) = written.get(file.as_str()) else {
                return Err(Error::invalid(format!(
                    "dataset {id}: its file {file} is not listed in the manifest"
                )));
            };
            if (record.sha256.as_str(), record.bytes) != (entry.sha256.as_str(), entry.bytes) {
                return Err(Error::invalid(format!(
                    "dataset {id}: its file {file} differs from the one the project registered"
                )));
            }
        }
        Ok(())
    }

    /// Every dataset is ready (an export writes no other: one being
    /// imported or deleted would be a deletion `recover` carries out);
    /// every dataset's file is inside the project and reads nothing but
    /// itself (as an upload: [`super::check_self_contained`]); no other
    /// file GDAL would read beside a dataset (sidecars) is there.
    fn check_files(&self) -> Result<()> {
        let unfinished: Option<Id> = self
            .db
            .query_row(
                "SELECT id FROM datasets WHERE state != 'ready' LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()
            .map_err(self.db_error())?;
        if let Some(id) = unfinished {
            return Err(Error::invalid(format!(
                "dataset {id} is being imported or deleted; a project file holds none"
            )));
        }
        let files: Vec<String> = {
            let mut stmt = self
                .db
                .prepare("SELECT file FROM datasets WHERE state = 'ready'")
                .map_err(self.db_error())?;
            stmt.query_map([], |r| r.get(0))
                .map_err(self.db_error())?
                .collect::<rusqlite::Result<_>>()
                .map_err(self.db_error())?
        };
        for file in files {
            if !(file.starts_with(&format!("{DATASETS_DIR}/"))
                || file.starts_with(&format!("{RUNS_DIR}/")))
            {
                return Err(Error::invalid(format!(
                    "dataset file {file} is not a project path"
                )));
            }
            let path = self.resolve_existing(Path::new(&file))?;
            if !path.is_file() {
                return Err(Error::invalid(format!("dataset file {file} is missing")));
            }
            super::check_self_contained(&path)?;
            let overview = crate::preview::overview_path(&path);
            if overview.is_file() {
                super::check_self_contained(&overview)?;
            }
        }
        let mut pending = vec![self.root.clone()];
        while let Some(dir) = pending.pop() {
            for entry in std::fs::read_dir(&dir)
                .map_err(Error::file(&dir))?
                .flatten()
            {
                let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
                if entry.file_type().is_ok_and(|t| t.is_dir()) {
                    pending.push(entry.path());
                } else if SIDECARS.iter().any(|s| name.ends_with(s)) {
                    return Err(Error::invalid(format!(
                        "{name}: a file GDAL would read beside a dataset; project files hold none"
                    )));
                }
            }
        }
        Ok(())
    }
}

/// Files GDAL reads beside a raster or a vector on its own (metadata, masks,
/// world files, overviews other than `.ovr` of a dataset, virtual formats).
const SIDECARS: &[&str] = &[
    ".aux.xml", ".aux", ".msk", ".vrt", ".tfw", ".tifw", ".wld", ".rrd", ".ige", ".xml", ".ovr.ovr",
];

/// Remove from the snapshot `copy` what a project file leaves behind, in one
/// transaction with foreign keys enforced, so no row is left pointing at a
/// removed one: datasets not ready, unfinished runs (this export itself, and
/// analyses whose outputs are partial: imported, they would only read
/// "interrupted") and, without `results`, run outputs.
fn prune_snapshot(copy: &mut rusqlite::Connection, results: bool) -> rusqlite::Result<()> {
    copy.pragma_update(None, "foreign_keys", "ON")?;
    let tx = copy.transaction()?;
    tx.execute("DELETE FROM datasets WHERE state != 'ready'", [])?;
    tx.execute_batch(
        "UPDATE datasets SET run = NULL WHERE run IN
             (SELECT id FROM runs WHERE status IN ('queued', 'running'));
         DELETE FROM runs WHERE status IN ('queued', 'running');",
    )?;
    if !results {
        tx.execute(
            "DELETE FROM datasets WHERE file NOT LIKE ?1",
            [format!("{DATASETS_DIR}/%")],
        )?;
    }
    tx.commit()
}

/// The first row of `db` that points at a missing row, as `table → parent`:
/// one row read, whatever the database holds.
fn foreign_key_violation(db: &rusqlite::Connection) -> rusqlite::Result<Option<String>> {
    use rusqlite::OptionalExtension;
    db.query_row(
        "SELECT \"table\", parent FROM pragma_foreign_key_check LIMIT 1",
        [],
        |r| {
            let table: String = r.get(0)?;
            let parent: String = r.get(1)?;
            Ok(format!("{table} → {parent}"))
        },
    )
    .optional()
}

/// A database from a file: exactly this engine's schema (checked first,
/// reading nothing but it), then intact, with no row pointing at a missing
/// one.
fn check_database(path: &Path) -> Result<()> {
    if !path.is_file() {
        return Err(Error::invalid(format!("the project file has no {DB_FILE}")));
    }
    let db =
        rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)
            .map_err(Error::database(path))?;
    db.pragma_update(None, "trusted_schema", "OFF")
        .map_err(Error::database(path))?;
    super::db::check_schema(&db, path)?;
    let check: String = db
        .query_row("PRAGMA quick_check", [], |r| r.get(0))
        .map_err(Error::database(path))?;
    if check != "ok" {
        return Err(Error::invalid(format!("{DB_FILE} is damaged: {check}")));
    }
    // Files from earlier versions (schema 2 on: run inputs) may link a
    // recorded run to a dataset a project file without results left out:
    // that link means nothing here. Any other dangling row is refused.
    let version: i64 = db
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .map_err(Error::database(path))?;
    if version >= 2 {
        db.execute(
            "DELETE FROM run_inputs WHERE dataset NOT IN (SELECT id FROM datasets)
                 AND run IN (SELECT id FROM runs)",
            [],
        )
        .map_err(Error::database(path))?;
    }
    if let Some(row) = foreign_key_violation(&db).map_err(Error::database(path))? {
        return Err(Error::invalid(format!(
            "{DB_FILE} is inconsistent: a row points at a missing one ({row})"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::db::{VERSION, create_at_version};

    const ROWS: &str = "INSERT INTO runs (id, analysis, tags, job, status, output_dir, started)
         VALUES (1, 'travel-time', '[]', '{}', 'done', 'runs/1', 0);
         INSERT INTO datasets (id, class, tags, tags_key, file, state, origin, run, created)
         VALUES (1, 'rDem', '[]', '', 'datasets/1.tif', 'ready', '{}', NULL, 0);";

    #[test]
    fn databases_before_run_inputs_are_checked() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(DB_FILE);
        create_at_version(&path, 1).execute_batch(ROWS).unwrap();
        check_database(&path).expect("schema 1");
    }

    #[test]
    fn dangling_rows_are_refused_but_left_out_inputs_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let check = |name: &str, rows: &str| {
            let path = dir.path().join(name);
            let db = create_at_version(&path, VERSION as usize);
            // Rows a damaged file could hold: written without enforcement.
            db.pragma_update(None, "foreign_keys", "OFF").unwrap();
            db.execute_batch(ROWS).unwrap();
            db.execute_batch(rows).unwrap();
            drop(db);
            (check_database(&path), path)
        };
        // A recorded run that read a dataset left out of the file: the
        // link goes.
        let (result, path) = check("left-out.sqlite", "INSERT INTO run_inputs VALUES (1, 9);");
        result.expect("left-out input dropped");
        let links: i64 = rusqlite::Connection::open(&path)
            .unwrap()
            .query_row("SELECT COUNT(*) FROM run_inputs", [], |r| r.get(0))
            .unwrap();
        assert_eq!(links, 0);
        // A link with neither its run nor its dataset, a dataset of a missing
        // run: refused.
        for (name, rows) in [
            ("no-run.sqlite", "INSERT INTO run_inputs VALUES (8, 9);"),
            (
                "dataset-run.sqlite",
                "INSERT INTO datasets (id, class, tags, tags_key, file, state, origin, run, created)
                 VALUES (2, 'rTravelTime', '[]', '', 'runs/7/t.tif', 'ready', '{}', 7, 0);",
            ),
        ] {
            let err = check(name, rows).0.expect_err(name);
            assert!(err.to_string().contains("is inconsistent"), "{err}");
        }
    }
}
