//! Project validation: whether a project is exactly what this engine
//! writes, and if not, which dataset, run, saved job or file is wrong.
//!
//! The schema ([`super::db`]) holds every rule SQLite can enforce: types,
//! states, JSON columns, one DEM, one file per path, the paths of the
//! layout. This module checks only what it cannot: the vocabulary (classes,
//! analyses, tags), the records against each other where a constraint
//! cannot reach, and the files on disk against the inventory (`files`).
//! Keep it so: a rule within the database belongs in the schema.
//!
//! [`Level::Quick`] reads the database only: schema, integrity, links, the
//! project row. [`Level::Full`] reads everything: every record decoded as
//! the readers decode it, every file of the inventory there, of its size
//! and SHA-256, in the format of its class, on the project grid, and no
//! file the inventory does not account for.
//!
//! The records are read in one snapshot. In a project in use, work in
//! progress is not a finding (datasets being imported or deleted, queued
//! and running runs and their directories, staging directories), and what
//! changed since the snapshot is looked up again before it is reported;
//! [`Project::validate_idle`] is for a project nobody uses, and reports
//! work in progress as well.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{
    ARCHIVES_DIR, CACHE_DIR, DATASETS_DIR, DB_FILE, DELETING, DatasetRow, Id, LOCK_FILE, Origin,
    Project, RUNS_DIR, Summary, layout, normalize_tags,
};
use crate::analysis::{Monitor, outputs_of};
use crate::class::{DataClass, Kind};
use crate::error::{Error, Result};
use crate::grid::GridSpec;
use crate::output::Staging;

/// Findings kept at most; the rest are counted as truncated.
const MOST_FINDINGS: usize = 1000;

/// How much is checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    /// The database: schema, integrity, links, the project row.
    Quick,
    /// The database, every record, and every file read.
    Full,
}

/// One problem.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Finding {
    /// What it is about: `database`, `metadata`, `dataset 3`, `run 7`,
    /// `saved job 2` or a file relative to the project.
    pub subject: String,
    /// What is wrong.
    pub problem: String,
}

/// The verdict on a project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Validation {
    /// How much was checked.
    pub level: Level,
    /// Every problem found, up to a thousand.
    pub findings: Vec<Finding>,
    /// Problems found beyond those listed.
    pub more: usize,
}

impl Validation {
    /// Whether the project is valid: nothing found.
    pub fn is_valid(&self) -> bool {
        self.findings.is_empty()
    }

    /// One line per finding.
    pub fn summary(&self) -> String {
        if self.is_valid() {
            return "valid".to_owned();
        }
        let mut lines: Vec<String> = self
            .findings
            .iter()
            .map(|f| format!("{}: {}", f.subject, f.problem))
            .collect();
        if self.more > 0 {
            lines.push(format!("… and {} more", self.more));
        }
        lines.join("\n")
    }
}

/// Findings being collected.
#[derive(Default)]
struct Findings {
    list: Vec<Finding>,
    more: usize,
}

impl Findings {
    fn add(&mut self, subject: impl Into<String>, problem: impl Into<String>) {
        if self.list.len() < MOST_FINDINGS {
            self.list.push(Finding {
                subject: subject.into(),
                problem: problem.into(),
            });
        } else {
            self.more += 1;
        }
    }

    fn extend(&mut self, other: Findings) {
        for f in other.list {
            self.add(f.subject, f.problem);
        }
        self.more += other.more;
    }
}

/// A dataset as stored, with its file.
struct DatasetEntry {
    row: DatasetRow,
    state: String,
    tags_key: String,
    run: Option<Id>,
}

/// A run as stored.
struct RunEntry {
    kind: String,
    analysis: String,
    status: String,
    output_dir: String,
}

impl RunEntry {
    fn busy(&self) -> bool {
        matches!(self.status.as_str(), "queued" | "running")
    }
}

/// A file of the inventory.
struct FileEntry {
    path: String,
    run: Option<Id>,
    bytes: Option<i64>,
    sha256: Option<String>,
}

/// The records, read in one snapshot.
struct Snapshot {
    datasets: Vec<DatasetEntry>,
    runs: BTreeMap<Id, RunEntry>,
    files: Vec<FileEntry>,
    /// Runs with each of their reports in the inventory.
    reported: BTreeSet<Id>,
    /// Inputs recorded with another file than their dataset's now.
    moved_inputs: Vec<(Id, Id)>,
    jobs: Vec<(Id, String)>,
}

/// What the checks share.
struct Context<'a> {
    snapshot: &'a Snapshot,
    grid: Option<&'a GridSpec>,
    hash: bool,
    idle: bool,
}

impl Project {
    /// Check the project at `level`. Problems are findings; an error means
    /// the check itself could not run (I/O, cancellation). Work in progress
    /// is not a finding: the project may be in use.
    pub fn validate(&self, level: Level, monitor: Monitor<'_>) -> Result<Validation> {
        self.validate_with(level, true, false, monitor)
    }

    /// [`Project::validate`] of a project nobody uses (tests, a project
    /// file being imported): work in progress is a finding too.
    pub fn validate_idle(&self, level: Level, monitor: Monitor<'_>) -> Result<Validation> {
        self.validate_with(level, true, true, monitor)
    }

    /// [`Project::validate`]; at [`Level::Full`], `hash`: with the SHA-256
    /// of every file (sizes are always compared). Without, for a project
    /// whose files were just hashed (an imported project file).
    pub(super) fn validate_with(
        &self,
        level: Level,
        hash: bool,
        idle: bool,
        monitor: Monitor<'_>,
    ) -> Result<Validation> {
        let mut findings = Findings::default();
        monitor.stage("database");
        // Damaged, or of another schema: records cannot be read as this
        // engine's.
        if self.check_store(level, &mut findings)? {
            let dem = self.check_project_row(&mut findings)?;
            if level == Level::Full {
                monitor.stage("records");
                let snapshot = self.snapshot()?;
                let grid = dem.and_then(|d| self.dem_grid(d, &mut findings));
                let context = Context {
                    snapshot: &snapshot,
                    grid: grid.as_ref(),
                    hash,
                    idle,
                };
                let total = snapshot.datasets.len() as u64;
                monitor.advance("records", 0, Some(total));
                for (index, entry) in snapshot.datasets.iter().enumerate() {
                    if monitor.is_cancelled() {
                        return Err(Error::Cancelled);
                    }
                    let mut found = Findings::default();
                    self.check_dataset(entry, &context, monitor, &mut found)?;
                    // In use, a dataset replaced or removed meanwhile is
                    // not wrong.
                    if !found.list.is_empty() && (idle || self.unchanged(entry)?) {
                        findings.extend(found);
                    }
                    monitor.advance("records", (index + 1) as u64, Some(total));
                }
                self.check_runs(&context, monitor, &mut findings)?;
                for (id, analysis) in &snapshot.jobs {
                    if outputs_of(analysis).is_none() {
                        findings.add(
                            format!("saved job {id}"),
                            format!("no analysis named {analysis:?}"),
                        );
                    }
                }
                for (run, dataset) in &snapshot.moved_inputs {
                    findings.add(
                        format!("run {run}"),
                        format!("it read dataset {dataset} as another file than its own"),
                    );
                }
                monitor.stage("files");
                self.check_tree(&context, &mut findings)?;
            }
        }
        // Messages name files relative to the project, never where it is.
        let root = format!("{}/", self.root.display());
        let list = findings
            .list
            .into_iter()
            .map(|f| Finding {
                problem: f.problem.replace(&root, ""),
                ..f
            })
            .collect();
        Ok(Validation {
            level,
            findings: list,
            more: findings.more,
        })
    }

    /// Schema, integrity and links of the database; whether its rows can be
    /// read as this engine's (its schema, nothing damaged).
    fn check_store(&self, level: Level, findings: &mut Findings) -> Result<bool> {
        let schema = super::db::check_schema(&self.db, Path::new(DB_FILE));
        if let Err(e) = &schema {
            findings.add("database", problem(e));
        }
        // Integrity covers what the schema declares: types, checks, NOT NULL.
        let pragma = match level {
            Level::Quick => "quick_check",
            Level::Full => "integrity_check",
        };
        let damaged = self.lines(&format!("PRAGMA {pragma}"))?;
        let intact = damaged.iter().all(|l| l == "ok");
        for line in damaged.into_iter().filter(|l| l != "ok") {
            findings.add("database", format!("damaged: {line}"));
        }
        let mut stmt = self
            .db
            .prepare("SELECT \"table\", rowid, parent FROM pragma_foreign_key_check")
            .map_err(self.db_error())?;
        let dangling: Vec<(String, Option<i64>, String)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .map_err(self.db_error())?
            .take(MOST_FINDINGS)
            .collect::<rusqlite::Result<_>>()
            .map_err(self.db_error())?;
        for (table, row, parent) in dangling {
            let row = row.map_or_else(String::new, |r| format!(" {r}"));
            findings.add(
                "database",
                format!("row{row} of {table} points at a missing {parent}"),
            );
        }
        Ok(schema.is_ok() && intact)
    }

    /// The first lines a one-column statement returns, as text.
    fn lines(&self, sql: &str) -> Result<Vec<String>> {
        let mut stmt = self.db.prepare(sql).map_err(self.db_error())?;
        stmt.query_map([], |r| r.get(0))
            .map_err(self.db_error())?
            .take(MOST_FINDINGS)
            .collect::<rusqlite::Result<_>>()
            .map_err(self.db_error())
    }

    /// The project row and its DEM: a ready DEM dataset.
    fn check_project_row(&self, findings: &mut Findings) -> Result<Option<Id>> {
        let row: Option<Option<Id>> = self
            .db
            .query_row("SELECT dem FROM project", [], |r| r.get(0))
            .map(Some)
            .or_else(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => Ok(None),
                e => Err(e),
            })
            .map_err(self.db_error())?;
        let Some(dem) = row else {
            findings.add("metadata", "no project row");
            return Ok(None);
        };
        let Some(dem) = dem else {
            findings.add("metadata", "no DEM");
            return Ok(None);
        };
        let found: Option<(String, String)> = self
            .db
            .query_row(
                "SELECT class, state FROM datasets WHERE id = ?1",
                [dem],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map(Some)
            .or_else(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => Ok(None),
                e => Err(e),
            })
            .map_err(self.db_error())?;
        match found {
            Some((class, state)) if class == DataClass::Dem.code() && state == "ready" => {
                Ok(Some(dem))
            }
            Some((class, _)) if class != DataClass::Dem.code() => {
                findings.add("metadata", format!("the DEM, dataset {dem}, is a {class}"));
                Ok(None)
            }
            _ => {
                findings.add("metadata", format!("the DEM, dataset {dem}, is not ready"));
                Ok(None)
            }
        }
    }

    /// The records, read in one transaction: one state of the project.
    fn snapshot(&self) -> Result<Snapshot> {
        let tx = self.db.unchecked_transaction().map_err(self.db_error())?;
        let datasets = {
            let mut stmt = tx
                .prepare(
                    "SELECT d.id, d.class, d.tags, coalesce(f.path, ''), d.origin, f.sha256,
                     f.bytes, d.preview, d.created, d.state, d.tags_key, d.run
                     FROM datasets d LEFT JOIN files f ON f.dataset = d.id ORDER BY d.id",
                )
                .map_err(self.db_error())?;
            stmt.query_map([], |r| {
                Ok(DatasetEntry {
                    row: super::dataset_row(r)?,
                    state: r.get(9)?,
                    tags_key: r.get(10)?,
                    run: r.get(11)?,
                })
            })
            .map_err(self.db_error())?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(self.db_error())?
        };
        let runs = {
            let mut stmt = tx
                .prepare("SELECT id, kind, analysis, status, output_dir FROM runs ORDER BY id")
                .map_err(self.db_error())?;
            stmt.query_map([], |r| {
                Ok((
                    r.get(0)?,
                    RunEntry {
                        kind: r.get(1)?,
                        analysis: r.get(2)?,
                        status: r.get(3)?,
                        output_dir: r.get(4)?,
                    },
                ))
            })
            .map_err(self.db_error())?
            .collect::<rusqlite::Result<BTreeMap<_, _>>>()
            .map_err(self.db_error())?
        };
        let files = {
            let mut stmt = tx
                .prepare("SELECT path, run, bytes, sha256 FROM files ORDER BY id")
                .map_err(self.db_error())?;
            stmt.query_map([], |r| {
                Ok(FileEntry {
                    path: r.get(0)?,
                    run: r.get(1)?,
                    bytes: r.get(2)?,
                    sha256: r.get(3)?,
                })
            })
            .map_err(self.db_error())?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(self.db_error())?
        };
        let reported = runs
            .keys()
            .copied()
            .filter(|id| {
                layout::REPORTS.iter().all(|name| {
                    let path = layout::run_file(*id, name);
                    files.iter().any(|f| f.run == Some(*id) && f.path == path)
                })
            })
            .collect();
        let moved_inputs = {
            let mut stmt = tx
                .prepare(
                    "SELECT i.run, i.dataset FROM run_inputs i
                     JOIN files f ON f.dataset = i.dataset
                     WHERE f.sha256 IS NOT NULL
                     AND (f.sha256 != i.sha256 OR f.bytes != i.bytes OR f.path != i.path)
                     ORDER BY i.run, i.dataset",
                )
                .map_err(self.db_error())?;
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .map_err(self.db_error())?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(self.db_error())?
        };
        let jobs = {
            let mut stmt = tx
                .prepare("SELECT id, analysis FROM jobs ORDER BY id")
                .map_err(self.db_error())?;
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .map_err(self.db_error())?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(self.db_error())?
        };
        drop(tx);
        Ok(Snapshot {
            datasets,
            runs,
            files,
            reported,
            moved_inputs,
            jobs,
        })
    }

    /// Whether dataset `entry` is still ready with the same file and
    /// fingerprint.
    fn unchanged(&self, entry: &DatasetEntry) -> Result<bool> {
        let row = &entry.row;
        self.db
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM datasets d LEFT JOIN files f ON f.dataset = d.id
                 WHERE d.id = ?1 AND d.state = 'ready' AND coalesce(f.path, '') = ?2
                 AND f.sha256 IS ?3)",
                rusqlite::params![row.id, row.file, row.sha256],
                |r| r.get(0),
            )
            .map_err(self.db_error())
    }

    /// The grid the DEM `id` defines; its file is opened only once confined
    /// to the project and reading nothing but itself (its own checks report
    /// it otherwise).
    fn dem_grid(&self, id: Id, findings: &mut Findings) -> Option<GridSpec> {
        let record = self.dataset(id).ok()?;
        let path = self.resolve_existing(Path::new(&record.file)).ok()?;
        super::check_self_contained(&path).ok()?;
        match GridSpec::open_dem(&path) {
            Ok((_, grid)) => Some(grid),
            Err(e) => {
                findings.add(
                    "metadata",
                    format!("the DEM, dataset {id}, defines no grid: {e}"),
                );
                None
            }
        }
    }

    /// A dataset: decoded as the readers decode it, named by normalised
    /// tags, its file where its origin puts it, of the recorded size and
    /// SHA-256, in the format of its class, on the grid.
    fn check_dataset(
        &self,
        entry: &DatasetEntry,
        context: &Context<'_>,
        monitor: Monitor<'_>,
        findings: &mut Findings,
    ) -> Result<()> {
        let subject = format!("dataset {}", entry.row.id);
        if entry.state != "ready" {
            if context.idle {
                findings.add(&subject, format!("left {}", entry.state));
            }
            return Ok(());
        }
        if entry.row.file.is_empty() {
            findings.add(&subject, "no file recorded");
            return Ok(());
        }
        let record = match entry.row.clone().decode() {
            Ok(record) => record,
            Err(e) => {
                findings.add(&subject, problem(&e));
                return Ok(());
            }
        };
        let class = record.class;
        if record.tags.is_empty() {
            findings.add(&subject, "no tags");
        } else if normalize_tags(&record.tags) != record.tags {
            findings.add(
                &subject,
                format!("tags {:?} are not normalised", record.tags),
            );
        } else if entry.tags_key != record.tags.join("_") {
            findings.add(
                &subject,
                format!("tag key {:?} differs from its tags", entry.tags_key),
            );
        }
        let kind = match record.summary {
            Summary::Raster(_) => Kind::Raster,
            Summary::Vector(_) => Kind::Vector,
            Summary::Table(_) => Kind::Table,
        };
        if kind != class.kind() {
            findings.add(
                &subject,
                format!("a {} with a summary of another kind", class.label()),
            );
        }
        let expected = match &record.origin {
            Origin::Import { .. } => {
                if let Some(run) = entry.run {
                    findings.add(
                        &subject,
                        format!("an import recorded as written by run {run}"),
                    );
                }
                layout::dataset_file(record.id, class.kind())
            }
            Origin::Run { run, file } => {
                self.check_output(entry, *run, file, class, context, findings);
                layout::run_file(*run, file)
            }
        };
        if record.file != expected {
            findings.add(
                &subject,
                format!("its file is {}, not {expected}", record.file),
            );
        }
        if !record
            .file
            .ends_with(&format!(".{}", layout::extension(class.kind())))
        {
            findings.add(
                &subject,
                format!("{} is not a file of a {}", record.file, class.label()),
            );
        }
        let Some(path) = self.check_file(
            &subject,
            &record.file,
            entry.row.bytes,
            entry.row.sha256.as_deref(),
            context.hash,
            monitor,
            findings,
        )?
        else {
            return Ok(());
        };
        if let Some(driver) = layout::driver(class.kind()) {
            match super::import::driver_of(&path, class.kind()) {
                Ok(Some(found)) if found == driver => {}
                Ok(found) => findings.add(
                    &subject,
                    format!(
                        "a {} file, not {driver}",
                        found.as_deref().unwrap_or("unknown")
                    ),
                ),
                Err(Error::Cancelled) => return Err(Error::Cancelled),
                Err(e) => findings.add(&subject, problem(&e)),
            }
        }
        if class.kind() == Kind::Raster
            && class != DataClass::Dem
            && let Some(grid) = context.grid
        {
            // The project grid exactly: CRS, lattice, origin and size.
            match crate::raster::open_aligned_raster(&path, grid, class.label()) {
                Ok((_, a))
                    if (a.row_offset, a.col_offset, a.rows, a.cols)
                        != (0, 0, grid.rows, grid.cols) =>
                {
                    findings.add(&subject, "not on the project grid");
                }
                Ok(_) => {}
                Err(e) => findings.add(&subject, problem(&e)),
            }
        }
        Ok(())
    }

    /// Output `file` of run `run` as a dataset of `class`: linked to its
    /// run while that is recorded, which is done and declares it.
    fn check_output(
        &self,
        entry: &DatasetEntry,
        run: Id,
        file: &str,
        class: DataClass,
        context: &Context<'_>,
        findings: &mut Findings,
    ) {
        let subject = format!("dataset {}", entry.row.id);
        let Some(recorded) = context.snapshot.runs.get(&run) else {
            if let Some(other) = entry.run {
                findings.add(
                    &subject,
                    format!("written by run {run}, recorded for run {other}"),
                );
            }
            return;
        };
        if entry.run != Some(run) {
            // Its removal would leave the dataset behind.
            findings.add(
                &subject,
                format!("written by run {run}, still recorded, but not linked to it"),
            );
        }
        if recorded.status != "done" {
            findings.add(
                &subject,
                format!("an output of run {run}, which is {}", recorded.status),
            );
        }
        let declared = outputs_of(&recorded.analysis).is_some_and(|outputs| {
            outputs
                .iter()
                .any(|o| o.file == file && o.class == Some(class))
        });
        if !declared {
            findings.add(
                &subject,
                format!(
                    "{file} is not a {} output of {}",
                    class.label(),
                    recorded.analysis
                ),
            );
        }
    }

    /// File `file` of the inventory: in the project, a regular file reading
    /// nothing but itself, of `bytes` and (with `hash`) `sha256`. Its path
    /// when it can be read further.
    #[allow(clippy::too_many_arguments)]
    fn check_file(
        &self,
        subject: &str,
        file: &str,
        bytes: Option<i64>,
        sha256: Option<&str>,
        hash: bool,
        monitor: Monitor<'_>,
        findings: &mut Findings,
    ) -> Result<Option<std::path::PathBuf>> {
        let path = match self.resolve_existing(Path::new(file)) {
            Ok(path) if path.is_file() => path,
            Ok(_) => {
                findings.add(subject, format!("{file} is not a file"));
                return Ok(None);
            }
            Err(e) if e.kind() == crate::error::ErrorKind::Validation => {
                findings.add(subject, problem(&e));
                return Ok(None);
            }
            Err(_) => {
                findings.add(subject, format!("{file} is missing"));
                return Ok(None);
            }
        };
        let (Some(bytes), Some(sha256)) = (bytes, sha256) else {
            findings.add(subject, format!("{file} has no fingerprint"));
            return Ok(None);
        };
        // A file GDAL reads (not a report) must read nothing but itself.
        if layout::read_by_gdal(file)
            && let Err(e) = super::check_self_contained(&path)
        {
            // Read no further: it reads other files.
            findings.add(subject, problem(&e));
            return Ok(None);
        }
        // Gone meanwhile (in use): a finding, which a later look may drop.
        let Ok(size) = std::fs::metadata(&path).map(|m| m.len()) else {
            findings.add(subject, format!("{file} is missing"));
            return Ok(None);
        };
        if u64::try_from(bytes).ok() != Some(size) {
            findings.add(
                subject,
                format!("{file} is {size} bytes, not the {bytes} recorded"),
            );
        } else if hash {
            match crate::report::fingerprints(&[("file", &path)], monitor.cancelled()) {
                Ok(mut found) => {
                    if found.pop().map(|f| f.sha256).as_deref() != Some(sha256) {
                        findings.add(subject, format!("{file} changed since it was recorded"));
                    }
                }
                Err(Error::Cancelled) => return Err(Error::Cancelled),
                Err(_) => {
                    findings.add(subject, format!("{file} cannot be read"));
                    return Ok(None);
                }
            }
        }
        Ok(Some(path))
    }

    /// Runs: decoded as the readers decode them, of a known analysis; a
    /// done analysis with its reports, their files as recorded; a run that
    /// did not end done with no directory left.
    fn check_runs(
        &self,
        context: &Context<'_>,
        monitor: Monitor<'_>,
        findings: &mut Findings,
    ) -> Result<()> {
        let snapshot = context.snapshot;
        for (&id, run) in &snapshot.runs {
            let subject = format!("run {id}");
            if run.busy() {
                if context.idle {
                    findings.add(&subject, format!("left {}", run.status));
                }
                continue;
            }
            match self.run_record(id) {
                Ok(_) => {}
                // Removed since the snapshot.
                Err(_) if !context.idle && !self.run_exists(id)? => continue,
                Err(e) => findings.add(&subject, problem(&e)),
            }
            if run.kind != "analysis" {
                continue;
            }
            if outputs_of(&run.analysis).is_none() {
                findings.add(&subject, format!("no analysis named {:?}", run.analysis));
            }
            if run.status == "done" && !snapshot.reported.contains(&id) {
                findings.add(&subject, "done without its reports");
            }
        }
        // Files kept with a run: in its directory (the schema says so), a
        // report or an output of no class its analysis declares, of a run
        // done.
        for file in &snapshot.files {
            let Some(id) = file.run else { continue };
            if monitor.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let subject = format!("run {id}");
            let mut found = Findings::default();
            let name = file.path.rsplit('/').next().unwrap_or_default();
            match snapshot.runs.get(&id) {
                Some(run) if run.kind == "analysis" && run.status == "done" => {
                    let declared = outputs_of(&run.analysis)
                        .is_some_and(|outputs| layout::run_own_files(outputs).any(|f| f == name));
                    if !declared {
                        found.add(&subject, format!("{name} is not a file it writes"));
                    }
                }
                _ => found.add(&subject, format!("{} kept for no analysis done", file.path)),
            }
            if found.list.is_empty() {
                self.check_file(
                    &subject,
                    &file.path,
                    file.bytes,
                    file.sha256.as_deref(),
                    context.hash,
                    monitor,
                    &mut found,
                )?;
            }
            // In use, a run removed meanwhile is not wrong.
            if !found.list.is_empty() && (context.idle || self.run_exists(id)?) {
                findings.extend(found);
            }
        }
        Ok(())
    }

    fn run_exists(&self, id: Id) -> Result<bool> {
        self.db
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM runs WHERE id = ?1)",
                [id],
                |r| r.get(0),
            )
            .map_err(self.db_error())
    }

    /// Every file of the project is in the inventory, or derived from a
    /// file there (overviews of a raster, a dataset being deleted).
    fn check_tree(&self, context: &Context<'_>, findings: &mut Findings) -> Result<()> {
        let snapshot = context.snapshot;
        let mut known: BTreeSet<String> = BTreeSet::new();
        for file in &snapshot.files {
            if layout::has_overviews(&file.path) {
                known.insert(format!("{}{}", file.path, layout::OVERVIEW));
            }
            known.insert(file.path.clone());
        }
        for entry in snapshot.datasets.iter().filter(|e| e.state != "ready") {
            let aside = format!("{}{DELETING}", entry.row.file);
            known.insert(format!("{aside}{}", layout::OVERVIEW));
            known.insert(aside);
        }
        let mut orphans: Vec<String> = Vec::new();
        let top = [DATASETS_DIR, RUNS_DIR, ARCHIVES_DIR, CACHE_DIR];
        let files = [
            DB_FILE.to_owned(),
            format!("{DB_FILE}-wal"),
            format!("{DB_FILE}-shm"),
            format!("{DB_FILE}-journal"),
            LOCK_FILE.to_owned(),
        ];
        // Directories of the project itself: never one a link leads to.
        let mut real: BTreeSet<String> = BTreeSet::new();
        for (name, entry) in read_dir(&self.root, "", findings)? {
            match (entry, name.as_str()) {
                (Entry::Dir, n) if top.contains(&n) => {
                    real.insert(name);
                }
                (Entry::File, n) if files.iter().any(|f| f == n) => {}
                (Entry::Other, _) => findings.add(&name, "a link, or not a regular file"),
                _ => orphans.push(name),
            }
        }
        let list = |dir: &str, findings: &mut Findings| -> Result<Vec<(String, Entry)>> {
            if real.contains(dir) {
                read_dir(&self.root.join(dir), dir, findings)
            } else {
                Ok(Vec::new())
            }
        };
        let files_in =
            |dir: &str, findings: &mut Findings, orphans: &mut Vec<String>| -> Result<()> {
                for (name, entry) in read_dir(&self.root.join(dir), dir, findings)? {
                    let path = format!("{dir}/{name}");
                    match entry {
                        Entry::File if known.contains(&path) => {
                            if path.ends_with(layout::OVERVIEW)
                                && let Err(e) = super::check_self_contained(&self.root.join(&path))
                            {
                                findings.add(&path, problem(&e));
                            }
                        }
                        Entry::File => orphans.push(path),
                        _ => findings.add(&path, "a link, or not a regular file"),
                    }
                }
                Ok(())
            };
        if real.contains(DATASETS_DIR) {
            files_in(DATASETS_DIR, findings, &mut orphans)?;
        }
        let dirs: BTreeMap<&str, &RunEntry> = snapshot
            .runs
            .values()
            .filter(|r| !r.output_dir.is_empty())
            .map(|r| (r.output_dir.as_str(), r))
            .collect();
        let recorded: BTreeSet<&str> = snapshot
            .files
            .iter()
            .filter_map(|f| f.path.rsplit_once('/').map(|(dir, _)| dir))
            .collect();
        for (name, entry) in list(RUNS_DIR, findings)? {
            let dir = format!("{RUNS_DIR}/{name}");
            match entry {
                Entry::Dir if Staging::is_one(&name) && !context.idle => continue,
                Entry::Dir => {}
                Entry::File => {
                    orphans.push(dir);
                    continue;
                }
                Entry::Other => {
                    findings.add(&dir, "a link, or not a directory");
                    continue;
                }
            }
            match dirs.get(dir.as_str()) {
                // At work: anything.
                Some(run) if run.busy() => continue,
                Some(run) if run.status != "done" => {
                    findings.add(&dir, format!("left by a run that is {}", run.status));
                    continue;
                }
                None if !recorded.contains(dir.as_str()) => {
                    orphans.push(dir);
                    continue;
                }
                _ => {}
            }
            files_in(&dir, findings, &mut orphans)?;
        }
        for (name, entry) in list(ARCHIVES_DIR, findings)? {
            // Archives, and the temporary files of one being written.
            let path = format!("{ARCHIVES_DIR}/{name}");
            match entry {
                Entry::File if name.ends_with(".zip") && !name.starts_with('.') => {}
                Entry::File if name.starts_with('.') && !context.idle => {}
                Entry::File => orphans.push(path),
                _ => findings.add(&path, "a link, or not a regular file"),
            }
        }
        for path in orphans {
            // Gone since, or recorded since (an import or a run meanwhile).
            if !context.idle
                && (std::fs::symlink_metadata(self.root.join(&path)).is_err()
                    || self.recorded_since(&path)?)
            {
                continue;
            }
            findings.add(&path, "no record of the project accounts for it");
        }
        Ok(())
    }

    /// Whether `path` is accounted for now: a file of the inventory, the
    /// overviews of a raster there, a file of a dataset being deleted, a run
    /// directory recorded since, or in the directory of a run at work.
    fn recorded_since(&self, path: &str) -> Result<bool> {
        let run_dir = path.split('/').take(2).collect::<Vec<_>>().join("/");
        let raster = format!("*.{}", layout::extension(Kind::Raster));
        self.db
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM files WHERE path = ?1
                     OR (path GLOB ?5 AND path || ?2 = ?1))
                 OR EXISTS (SELECT 1 FROM files f JOIN datasets d ON d.id = f.dataset
                     WHERE d.state != 'ready' AND (f.path || ?3 = ?1
                         OR (f.path GLOB ?5 AND f.path || ?3 || ?2 = ?1)))
                 OR EXISTS (SELECT 1 FROM runs WHERE output_dir = ?4
                     AND ((?1 = ?4 AND status = 'done') OR status IN ('queued', 'running')))
                 OR EXISTS (SELECT 1 FROM files WHERE substr(path, 1, length(?1) + 1) = ?1 || '/')",
                rusqlite::params![path, layout::OVERVIEW, DELETING, run_dir, raster],
                |r| r.get(0),
            )
            .map_err(self.db_error())
    }
}

/// What an entry of a directory is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Entry {
    File,
    Dir,
    /// A symbolic link, or anything else: never written by a project.
    Other,
}

/// Entries of `dir` (`label` in the project), by name, links not followed;
/// none when it does not exist. A name that is not UTF-8 is a finding, not
/// an entry.
fn read_dir(dir: &Path, label: &str, findings: &mut Findings) -> Result<Vec<(String, Entry)>> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(Error::file(dir)(e)),
    };
    let mut names: Vec<(String, Entry)> = Vec::new();
    for e in entries.flatten() {
        let entry = match e.file_type() {
            Ok(t) if t.is_file() => Entry::File,
            Ok(t) if t.is_dir() => Entry::Dir,
            _ => Entry::Other,
        };
        match e.file_name().into_string() {
            Ok(name) => names.push((name, entry)),
            Err(name) => {
                let path = Path::new(label).join(name.to_string_lossy().as_ref());
                findings.add(
                    path.to_string_lossy(),
                    "a name that is not UTF-8: no record can name it",
                );
            }
        }
    }
    names.sort();
    Ok(names)
}

/// What `error` says, without the prefix of its kind.
fn problem(error: &Error) -> String {
    error.issues().join("; ")
}
