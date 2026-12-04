//! Project files (`.am6p`, in place of AccessMod 5's `.am5p`): a whole
//! project in one zip, to move it to another machine or keep it.
//!
//! The zip holds `project.sqlite` (a consistent snapshot, `VACUUM INTO`,
//! even while the project is used) and every file of its inventory, with
//! the overviews of rasters (`.ovr`: a project opens ready to preview);
//! `manifest.json` lists every file with its SHA-256 ([`crate::archive`]).
//! Without results, run outputs are left out and the runs keep their jobs
//! and reports: a smaller file that replays.
//!
//! Importing treats the file as hostile: it is extracted by
//! [`crate::archive::extract`] into a new directory, its database must have
//! exactly this engine's schema, and the project must pass
//! [`Project::validate`] in full, its inventory agreeing with the manifest.

use crate::analysis::Monitor;
use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{DATASETS_DIR, DB_FILE, Project, layout, now};
use crate::archive::{self, Entry, Limits, Source};
use crate::error::{Error, Result};
use crate::output::{Work, WorkDir};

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
        let count = |table: &str| -> Result<usize> {
            copy.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| {
                r.get::<_, i64>(0)
            })
            .map(|n| usize::try_from(n).unwrap_or(0))
            .map_err(Error::database(snapshot))
        };
        let (runs, datasets) = (count("runs")?, count("datasets")?);
        let files: Vec<String> = {
            let mut stmt = copy
                .prepare("SELECT path FROM files ORDER BY id")
                .map_err(Error::database(snapshot))?;
            stmt.query_map([], |r| r.get(0))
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
            let overview = format!("{file}{}", layout::OVERVIEW);
            if layout::has_overviews(file) && self.root.join(&overview).is_file() {
                add(&mut entries, overview)?;
            }
        }
        let content = PackageContent {
            name: name.to_owned(),
            description: description.to_owned(),
            datasets,
            runs,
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
            if !staging.join(DB_FILE).is_file() {
                return Err(Error::invalid(format!("the project file has no {DB_FILE}")));
            }
            // Exactly this engine's schema, before anything else is read.
            let project = Project::open(staging)?;
            // The files are those of the inventory, as it records them (the
            // manifest's hashes were checked on extraction), before any is
            // opened.
            project.check_fingerprints(&manifest)?;
            // Exactly what this engine writes, nothing in progress (an
            // export leaves unfinished work out).
            let validation = project.validate_with(super::Level::Full, false, true, monitor)?;
            if !validation.is_valid() {
                let issues = validation
                    .findings
                    .iter()
                    .map(|f| format!("{}: {}", f.subject, f.problem))
                    .collect();
                return Err(Error::Validation { issues });
            }
            // A restored copy is another project than the one exported.
            project.renew()?;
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

    /// The project file holds the database and the files of the inventory,
    /// with the overviews of its rasters, and nothing else; each was
    /// written as the project recorded it: the manifest (whose sizes and
    /// hashes [`archive::extract`] checked) gives it the size and SHA-256
    /// of its record. A file changed after it was recorded would otherwise
    /// travel with a stale fingerprint and summary.
    fn check_fingerprints(&self, manifest: &archive::Manifest) -> Result<()> {
        let written: std::collections::HashMap<&str, &archive::ManifestFile> = manifest
            .files
            .iter()
            .map(|f| (f.path.as_str(), f))
            .collect();
        let recorded = |path: &str| -> Result<bool> {
            self.db
                .query_row(
                    "SELECT EXISTS (SELECT 1 FROM files WHERE path = ?1)",
                    [path],
                    |r| r.get(0),
                )
                .map_err(self.db_error())
        };
        for path in written.keys() {
            let overview_of = path
                .strip_suffix(layout::OVERVIEW)
                .filter(|raster| layout::has_overviews(raster));
            let known = *path == DB_FILE
                || recorded(path)?
                || match overview_of {
                    Some(raster) => recorded(raster)?,
                    None => false,
                };
            if !known {
                return Err(Error::invalid(format!(
                    "{path}: a file no record of the project accounts for"
                )));
            }
        }
        let mut stmt = self
            .db
            .prepare("SELECT path, sha256, bytes FROM files ORDER BY id")
            .map_err(self.db_error())?;
        let mut rows = stmt.query([]).map_err(self.db_error())?;
        while let Some(row) = rows.next().map_err(self.db_error())? {
            let path: String = row.get(0).map_err(self.db_error())?;
            let sha256: Option<String> = row.get(1).map_err(self.db_error())?;
            let bytes: Option<i64> = row.get(2).map_err(self.db_error())?;
            let recorded = sha256.zip(bytes.and_then(|b| u64::try_from(b).ok()));
            let listed = written
                .get(path.as_str())
                .map(|e| (e.sha256.clone(), e.bytes));
            if listed.is_none() {
                return Err(Error::invalid(format!(
                    "{path} is not listed in the manifest"
                )));
            }
            if recorded != listed {
                return Err(Error::invalid(format!(
                    "{path} differs from the file the project recorded"
                )));
            }
        }
        Ok(())
    }
}

/// Remove from the snapshot `copy` what a project file leaves behind, in one
/// transaction with foreign keys enforced, so no row is left pointing at a
/// removed one: datasets not ready, unfinished runs (this export itself, and
/// analyses whose outputs are partial: imported, they would only read
/// "interrupted") and, without `results`, run outputs: those of datasets and
/// those kept with the run, its reports excepted.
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
            "DELETE FROM datasets WHERE id IN
                 (SELECT dataset FROM files WHERE path NOT LIKE ?1)",
            [format!("{DATASETS_DIR}/%")],
        )?;
        let reports: Vec<String> = layout::REPORTS.iter().map(|r| format!("/{r}")).collect();
        let mut stmt = tx.prepare("SELECT id, path FROM files WHERE run IS NOT NULL")?;
        let outputs: Vec<i64> = stmt
            .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            .filter(|(_, path)| !reports.iter().any(|r| path.ends_with(r)))
            .map(|(id, _)| id)
            .collect();
        drop(stmt);
        for id in outputs {
            tx.execute("DELETE FROM files WHERE id = ?1", [id])?;
        }
    }
    tx.commit()
}
