//! Project validation: whether a project is exactly what this engine
//! writes, and if not, which dataset, run, saved job or file is wrong.
//!
//! [`Level::Quick`] reads the database only: its schema, its integrity,
//! its links and the project metadata. [`Level::Full`] reads everything:
//! every record decoded and consistent with its origin, every file of the
//! project accounted for (a file nothing records is a finding), every
//! dataset file of the size and SHA-256 recorded, every raster on the
//! project grid.
//!
//! Work in progress is not a finding: datasets being imported or deleted,
//! queued and running runs and their directories, staging directories.
//! Checks on files run after the records are read; a file found then that
//! no record names is looked up again before it is reported, so an import
//! or a run that starts meanwhile is not reported either.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use rusqlite::OptionalExtension;
use rusqlite::types::ValueRef;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{
    ARCHIVES_DIR, CACHE_DIR, DATASETS_DIR, DB_FILE, DELETING, Id, LOCK_FILE, Origin, Project,
    RUNS_DIR, RunError, Summary, normalize_tags,
};
use crate::analysis::{Monitor, outputs_of, parses_as_job};
use crate::class::{DataClass, Kind};
use crate::error::{Error, Result};
use crate::grid::GridSpec;
use crate::output::Staging;

/// Findings kept at most; the rest are counted as truncated.
const MOST_FINDINGS: usize = 1000;

/// Files every run directory holds besides its outputs.
const RUN_FILES: &[&str] = &["job.resolved.json", "run.json"];

/// Extension of overviews.
const OVERVIEW: &str = ".ovr";

/// How much is checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    /// The database: schema, integrity, links, metadata.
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
}

/// A dataset row as stored.
struct DatasetRow {
    id: Id,
    class: String,
    tags: String,
    tags_key: String,
    file: String,
    state: String,
    origin: String,
    run: Option<Id>,
    sha256: Option<String>,
    bytes: Option<i64>,
    preview: Option<String>,
    /// Columns holding a value of another type than this engine writes.
    wrong: Vec<String>,
}

/// A run row as stored.
struct RunRow {
    id: Id,
    analysis: String,
    tags: String,
    job: String,
    status: String,
    output_dir: String,
    outcome: Option<String>,
    error: Option<String>,
    result: Option<String>,
    kind: String,
    /// Columns holding a value of another type than this engine writes.
    wrong: Vec<String>,
}

/// The columns of a row read as this engine writes them: SQLite stores any
/// type in any column, and a value of another type is noted rather than an
/// error that would stop the check.
struct Columns<'r, 's> {
    row: &'r rusqlite::Row<'s>,
    wrong: Vec<String>,
}

impl<'r, 's> Columns<'r, 's> {
    fn new(row: &'r rusqlite::Row<'s>) -> Self {
        Self {
            row,
            wrong: Vec::new(),
        }
    }

    fn note(&mut self, i: usize) {
        let name = self.row.as_ref().column_name(i).unwrap_or("?");
        self.wrong.push(name.to_owned());
    }

    /// Text (UTF-8, decoded without trusting the file) or NULL.
    fn text_or_null(&mut self, i: usize) -> rusqlite::Result<Option<String>> {
        Ok(match self.row.get_ref(i)? {
            ValueRef::Text(bytes) => match std::str::from_utf8(bytes) {
                Ok(text) => Some(text.to_owned()),
                Err(_) => {
                    self.note(i);
                    None
                }
            },
            ValueRef::Null => None,
            _ => {
                self.note(i);
                None
            }
        })
    }

    fn text(&mut self, i: usize) -> rusqlite::Result<String> {
        if matches!(self.row.get_ref(i)?, ValueRef::Null) {
            self.note(i);
        }
        Ok(self.text_or_null(i)?.unwrap_or_default())
    }

    fn integer_or_null(&mut self, i: usize) -> rusqlite::Result<Option<i64>> {
        Ok(match self.row.get_ref(i)? {
            ValueRef::Integer(n) => Some(n),
            ValueRef::Null => None,
            _ => {
                self.note(i);
                None
            }
        })
    }

    fn integer(&mut self, i: usize) -> rusqlite::Result<i64> {
        if matches!(self.row.get_ref(i)?, ValueRef::Null) {
            self.note(i);
        }
        Ok(self.integer_or_null(i)?.unwrap_or_default())
    }
}

/// Analysis and status of each recorded run.
type Runs = BTreeMap<Id, (String, String)>;

/// What every dataset is checked against.
struct Context<'a> {
    /// Analysis and status of each recorded run.
    runs: &'a Runs,
    /// The project's DEM.
    dem: Option<Id>,
    /// Its grid.
    grid: Option<&'a GridSpec>,
    /// Whether files are hashed.
    hash: bool,
}

/// What a run directory may hold.
enum RunDir {
    /// A run at work (queued, running): anything.
    Busy,
    /// A finished run of an analysis (named): its declared outputs and
    /// reports.
    Finished(String),
}

impl Project {
    /// Check the project at `level`. Problems are findings; an error means
    /// the check itself could not run (cancelled, unreadable database).
    pub fn validate(&self, level: Level, monitor: Monitor<'_>) -> Result<Validation> {
        self.validate_with(level, true, monitor)
    }

    /// [`Project::validate`]; at [`Level::Full`], `hash`: with the SHA-256
    /// of every dataset file (sizes are always compared). Without, for a
    /// project whose files were just hashed (an imported project file).
    pub(super) fn validate_with(
        &self,
        level: Level,
        hash: bool,
        monitor: Monitor<'_>,
    ) -> Result<Validation> {
        let mut findings = Findings {
            list: Vec::new(),
            more: 0,
        };
        monitor.stage("database");
        // With another schema, records cannot be read as this engine's.
        if self.check_store(level, &mut findings)? {
            let dem = self.check_metadata(&mut findings);
            if level == Level::Full {
                monitor.stage("records");
                let grid = dem.as_ref().and_then(|d| self.dem_grid(d, &mut findings));
                let datasets = self.dataset_rows()?;
                let (runs, dirs) = self.check_runs(&mut findings)?;
                // One file, one dataset, whatever its state: removing one
                // (or recovering a deletion) would delete the other's.
                // Names compared whatever their case: one file on a
                // case-insensitive volume.
                let mut owners: BTreeMap<String, Id> = BTreeMap::new();
                for row in datasets.iter().filter(|r| !r.file.is_empty()) {
                    if let Some(other) = owners.insert(row.file.to_lowercase(), row.id) {
                        findings.add(
                            format!("dataset {}", row.id),
                            format!("its file {} is also dataset {other}'s", row.file),
                        );
                    }
                }
                let context = Context {
                    runs: &runs,
                    dem: dem.as_ref().map(|d| d.id),
                    grid: grid.as_ref(),
                    hash,
                };
                for row in &datasets {
                    if monitor.is_cancelled() {
                        return Err(Error::Cancelled);
                    }
                    if !row.wrong.is_empty() {
                        findings.add(format!("dataset {}", row.id), wrong_types(&row.wrong));
                        continue;
                    }
                    let mut found = Findings {
                        list: Vec::new(),
                        more: 0,
                    };
                    self.check_dataset(row, &context, monitor, &mut found)?;
                    // A dataset replaced or removed meanwhile is not wrong.
                    if !found.list.is_empty() && self.unchanged(row)? {
                        for f in found.list {
                            findings.add(f.subject, f.problem);
                        }
                        findings.more += found.more;
                    }
                }
                self.check_jobs(&mut findings)?;
                monitor.stage("files");
                self.check_tree(&datasets, &dirs, &mut findings)?;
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

    /// Whether dataset `row` is still ready with the same file and
    /// fingerprint.
    fn unchanged(&self, row: &DatasetRow) -> Result<bool> {
        self.db
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM datasets WHERE id = ?1 AND state = 'ready'
                 AND file = ?2 AND sha256 IS ?3 AND bytes IS ?4)",
                rusqlite::params![row.id, row.file, row.sha256, row.bytes],
                |r| r.get(0),
            )
            .map_err(self.db_error())
    }

    /// Schema, integrity and links of the database; whether the schema is
    /// this engine's.
    fn check_store(&self, level: Level, findings: &mut Findings) -> Result<bool> {
        let schema = super::db::check_schema(&self.db, Path::new(DB_FILE));
        if let Err(e) = &schema {
            findings.add("database", problem(e));
        }
        let pragma = match level {
            Level::Quick => "quick_check",
            Level::Full => "integrity_check",
        };
        let mut stmt = self
            .db
            .prepare(&format!("PRAGMA {pragma}"))
            .map_err(self.db_error())?;
        let lines: Vec<String> = stmt
            .query_map([], |r| r.get(0))
            .map_err(self.db_error())?
            .take(MOST_FINDINGS)
            .collect::<rusqlite::Result<_>>()
            .map_err(self.db_error())?;
        for line in lines.into_iter().filter(|l| l != "ok") {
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
        Ok(schema.is_ok())
    }

    /// Name, creation time, instance and DEM; the DEM record.
    fn check_metadata(&self, findings: &mut Findings) -> Option<super::DatasetRecord> {
        match self.meta("name") {
            Ok(name) if name.trim().is_empty() => findings.add("metadata", "the name is empty"),
            Ok(_) => {}
            Err(e) => findings.add("metadata", problem(&e)),
        }
        for key in ["description", super::INSTANCE] {
            if let Err(e) = self.meta(key) {
                findings.add("metadata", problem(&e));
            }
        }
        if let Err(e) = self.meta("created").and_then(|c| {
            c.parse::<i64>()
                .map_err(|_| Error::invalid(format!("the creation time {c:?} is not a time")))
        }) {
            findings.add("metadata", problem(&e));
        }
        let dem = self.meta("dem").and_then(|d| {
            d.parse::<Id>()
                .ok()
                .filter(|id| id.to_string() == d)
                .ok_or_else(|| Error::invalid(format!("the DEM {d:?} is not a dataset")))
        });
        match dem.and_then(|id| self.dataset(id)) {
            Ok(record) if record.class != DataClass::Dem => findings.add(
                "metadata",
                format!(
                    "the DEM, dataset {}, is a {}",
                    record.id,
                    record.class.label()
                ),
            ),
            Ok(record) => return Some(record),
            Err(e) => findings.add("metadata", problem(&e)),
        }
        None
    }

    /// The grid the DEM `record` defines; its file is opened only once
    /// confined to the project and reading nothing but itself.
    fn dem_grid(&self, record: &super::DatasetRecord, findings: &mut Findings) -> Option<GridSpec> {
        let path = self.resolve_existing(Path::new(&record.file)).ok()?;
        // Its own check reports a file that reads others.
        super::check_self_contained(&path).ok()?;
        match GridSpec::open_dem(&path) {
            Ok((_, grid)) => Some(grid),
            Err(e) => {
                findings.add(
                    "metadata",
                    format!("the DEM, dataset {}, defines no grid: {e}", record.id),
                );
                None
            }
        }
    }

    fn dataset_rows(&self) -> Result<Vec<DatasetRow>> {
        let mut stmt = self
            .db
            .prepare(
                "SELECT id, class, tags, tags_key, file, state, origin, run, sha256, bytes, preview,
                 created
                 FROM datasets ORDER BY id",
            )
            .map_err(self.db_error())?;
        stmt.query_map([], |r| {
            let mut c = Columns::new(r);
            Ok(DatasetRow {
                id: r.get(0)?,
                class: c.text(1)?,
                tags: c.text(2)?,
                tags_key: c.text(3)?,
                file: c.text(4)?,
                state: c.text(5)?,
                origin: c.text(6)?,
                run: c.integer_or_null(7)?,
                sha256: c.text_or_null(8)?,
                bytes: c.integer_or_null(9)?,
                preview: c.text_or_null(10)?,
                wrong: {
                    c.integer(11)?;
                    c.wrong
                },
            })
        })
        .map_err(self.db_error())?
        .collect::<rusqlite::Result<_>>()
        .map_err(self.db_error())
    }

    /// Runs, read one at a time: the analysis of each, and what each run
    /// directory may hold.
    fn check_runs(&self, findings: &mut Findings) -> Result<(Runs, BTreeMap<String, RunDir>)> {
        let mut stmt = self
            .db
            .prepare(
                "SELECT id, analysis, tags, job, status, output_dir, outcome, error, result, kind,
                 started, finished, overwrite
                 FROM runs ORDER BY id",
            )
            .map_err(self.db_error())?;
        let rows = stmt
            .query_map([], |r| {
                let mut c = Columns::new(r);
                Ok(RunRow {
                    id: r.get(0)?,
                    analysis: c.text(1)?,
                    tags: c.text(2)?,
                    job: c.text(3)?,
                    status: c.text(4)?,
                    output_dir: c.text(5)?,
                    outcome: c.text_or_null(6)?,
                    error: c.text_or_null(7)?,
                    result: c.text_or_null(8)?,
                    kind: c.text(9)?,
                    wrong: {
                        c.integer(10)?;
                        c.integer_or_null(11)?;
                        c.integer(12)?;
                        c.wrong
                    },
                })
            })
            .map_err(self.db_error())?;
        let mut analyses = BTreeMap::new();
        let mut dirs = BTreeMap::new();
        for row in rows {
            let row = row.map_err(self.db_error())?;
            check_run(&row, findings, &mut dirs);
            analyses.insert(row.id, (row.analysis, row.status));
        }
        Ok((analyses, dirs))
    }

    /// A dataset record: decoded, named by normalised tags, its file where
    /// its origin puts it, of the recorded size and SHA-256, on the grid.
    fn check_dataset(
        &self,
        row: &DatasetRow,
        context: &Context<'_>,
        monitor: Monitor<'_>,
        findings: &mut Findings,
    ) -> Result<()> {
        if row.state != "ready" {
            // Being imported or deleted.
            return Ok(());
        }
        let subject = format!("dataset {}", row.id);
        let Some(class) = DataClass::from_code(&row.class) else {
            findings.add(&subject, format!("unknown class {:?}", row.class));
            return Ok(());
        };
        let Context {
            runs,
            dem,
            grid,
            hash,
        } = *context;
        if let Some(dem) = dem
            && class == DataClass::Dem
            && row.id != dem
        {
            findings.add(
                &subject,
                format!("a second DEM: the project's is dataset {dem}"),
            );
        }
        match serde_json::from_str::<Vec<String>>(&row.tags) {
            Ok(tags) if tags.is_empty() => findings.add(&subject, "no tags"),
            Ok(tags) if normalize_tags(&tags) != tags => {
                findings.add(&subject, format!("tags {tags:?} are not normalised"));
            }
            Ok(tags) if row.tags_key != tags.join("_") => findings.add(
                &subject,
                format!("tag key {:?} differs from its tags {tags:?}", row.tags_key),
            ),
            Ok(_) => {}
            Err(e) => findings.add(&subject, format!("invalid tags: {e}")),
        }
        let extension = extension(class.kind());
        if Path::new(&row.file).extension().and_then(|e| e.to_str()) != Some(extension) {
            findings.add(
                &subject,
                format!(
                    "file {} of a {} is not .{extension}",
                    row.file,
                    class.label()
                ),
            );
        }
        match row.preview.as_deref().map(serde_json::from_str::<Summary>) {
            None => findings.add(&subject, "no summary"),
            Some(Err(e)) => findings.add(&subject, format!("invalid summary: {e}")),
            Some(Ok(summary)) => {
                let kind = match summary {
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
            }
        }
        match serde_json::from_str::<Origin>(&row.origin) {
            Err(e) => findings.add(&subject, format!("invalid origin: {e}")),
            Ok(Origin::Import { .. }) => {
                let expected = format!("{DATASETS_DIR}/{}.{extension}", row.id);
                if row.file != expected {
                    findings.add(
                        &subject,
                        format!("an import whose file is {}, not {expected}", row.file),
                    );
                }
                if let Some(run) = row.run {
                    findings.add(
                        &subject,
                        format!("an import recorded as written by run {run}"),
                    );
                }
            }
            Ok(Origin::Run { run, file }) => {
                // A name, so that one file has one spelling.
                let plain = Path::new(&file).file_name().and_then(|n| n.to_str()) == Some(&file);
                if !plain {
                    findings.add(&subject, format!("output {file:?} is not a file name"));
                }
                let expected = format!("{RUNS_DIR}/{run}/{file}");
                if row.file != expected {
                    findings.add(
                        &subject,
                        format!("output {file} of run {run} stored as {}", row.file),
                    );
                }
                if row.run.is_none() && runs.contains_key(&run) {
                    // Its removal would leave the dataset behind.
                    findings.add(
                        &subject,
                        format!("written by run {run}, still recorded, but not linked to it"),
                    );
                }
                if row.run.is_some_and(|r| r != run) {
                    findings.add(
                        &subject,
                        format!("written by run {run}, recorded for run {:?}", row.run),
                    );
                }
                // While its run is recorded, the run is done (its outputs
                // and its status are written together) and the file is one
                // its analysis declares for this class.
                if let Some((analysis, status)) = row.run.and_then(|r| runs.get(&r)) {
                    if status != "done" {
                        findings.add(
                            &subject,
                            format!("an output of run {run}, which is {status}"),
                        );
                    }
                    let declared = outputs_of(analysis).is_some_and(|outputs| {
                        outputs
                            .iter()
                            .any(|o| o.file == file && o.class == Some(class))
                    });
                    if !declared {
                        findings.add(
                            &subject,
                            format!("{file} is not a {} output of {}", class.label(), analysis),
                        );
                    }
                }
            }
        }
        // The file itself.
        let path = match self.resolve_existing(Path::new(&row.file)) {
            Ok(path) if path.is_file() => path,
            Ok(_) => {
                findings.add(&subject, format!("its file {} is not a file", row.file));
                return Ok(());
            }
            Err(e) if e.kind() == crate::error::ErrorKind::Validation => {
                findings.add(&subject, problem(&e));
                return Ok(());
            }
            Err(_) => {
                findings.add(&subject, format!("its file {} is missing", row.file));
                return Ok(());
            }
        };
        if let Err(e) = super::check_self_contained(&path) {
            // Read no further: it reads other files.
            findings.add(&subject, problem(&e));
            return Ok(());
        }
        // Stored as this engine writes the class: GeoTIFF, FlatGeobuf, CSV.
        let expected = match class.kind() {
            Kind::Raster => Some("GTiff"),
            Kind::Vector => Some("FlatGeobuf"),
            Kind::Table => Some("CSV"),
            Kind::Config => None,
        };
        if let Some(expected) = expected {
            match super::import::driver_of(&path, class.kind()) {
                Ok(Some(driver)) if driver == expected => {}
                Ok(found) => {
                    findings.add(
                        &subject,
                        format!(
                            "its file is {}, not {expected}",
                            found.as_deref().unwrap_or("of no known format")
                        ),
                    );
                    return Ok(());
                }
                Err(e) => {
                    findings.add(&subject, problem(&e));
                    return Ok(());
                }
            }
        }
        let recorded = u64::try_from(row.bytes.unwrap_or(-1)).ok();
        let size = std::fs::metadata(&path).map(|m| m.len()).ok();
        if recorded != size {
            findings.add(
                &subject,
                format!(
                    "its file {} differs from the one registered (size)",
                    row.file
                ),
            );
        } else if hash {
            match crate::report::fingerprints(&[("dataset", &path)], monitor.cancelled()) {
                Ok(prints) => {
                    if prints.first().map(|p| p.sha256.as_str()) != row.sha256.as_deref() {
                        findings.add(
                            &subject,
                            format!("its file {} differs from the one registered", row.file),
                        );
                    }
                }
                Err(Error::Cancelled) => return Err(Error::Cancelled),
                Err(e) => findings.add(&subject, problem(&e)),
            }
        }
        if class.kind() == Kind::Raster
            && class != DataClass::Dem
            && let Some(grid) = grid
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

    /// Saved jobs: of a known analysis, a JSON object (drafts may be
    /// incomplete).
    fn check_jobs(&self, findings: &mut Findings) -> Result<()> {
        let mut stmt = self
            .db
            .prepare("SELECT id, analysis, document, name, revision, updated FROM jobs ORDER BY id")
            .map_err(self.db_error())?;
        let jobs: Vec<(Id, String, String, Vec<String>)> = stmt
            .query_map([], |r| {
                let mut c = Columns::new(r);
                let (analysis, document) = (c.text(1)?, c.text(2)?);
                c.text(3)?;
                c.integer(4)?;
                c.integer(5)?;
                Ok((r.get(0)?, analysis, document, c.wrong))
            })
            .map_err(self.db_error())?
            .collect::<rusqlite::Result<_>>()
            .map_err(self.db_error())?;
        for (id, analysis, document, wrong) in jobs {
            let subject = format!("saved job {id}");
            if !wrong.is_empty() {
                findings.add(&subject, wrong_types(&wrong));
                continue;
            }
            if outputs_of(&analysis).is_none() {
                findings.add(&subject, format!("no analysis named {analysis:?}"));
            }
            if !serde_json::from_str::<serde_json::Value>(&document).is_ok_and(|d| d.is_object()) {
                findings.add(&subject, "its document is not a JSON object");
            }
        }
        Ok(())
    }

    /// Every file of the project is one its records account for.
    fn check_tree(
        &self,
        datasets: &[DatasetRow],
        dirs: &BTreeMap<String, RunDir>,
        findings: &mut Findings,
    ) -> Result<()> {
        // Files of datasets, whatever their state, with their overviews and
        // what a deletion leaves aside.
        let mut known: BTreeSet<String> = BTreeSet::new();
        for row in datasets.iter().filter(|r| !r.file.is_empty()) {
            known.insert(row.file.clone());
            known.insert(format!("{}{OVERVIEW}", row.file));
            if row.state != "ready" {
                known.insert(format!("{}{DELETING}", row.file));
                known.insert(format!("{}{DELETING}{OVERVIEW}", row.file));
            }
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
        for (name, entry) in list(DATASETS_DIR, findings)? {
            let file = format!("{DATASETS_DIR}/{name}");
            match entry {
                Entry::File if known.contains(&file) => {}
                Entry::Other => findings.add(&file, "a link, or not a regular file"),
                _ => orphans.push(file),
            }
        }
        for (name, entry) in list(RUNS_DIR, findings)? {
            let dir = format!("{RUNS_DIR}/{name}");
            if Staging::is_one(&name) && matches!(entry, Entry::Dir) {
                continue;
            }
            match entry {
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
            let allowed = dirs.get(&dir);
            if matches!(allowed, Some(RunDir::Busy)) {
                continue;
            }
            let files = match allowed {
                Some(RunDir::Finished(analysis)) => run_files(analysis),
                _ => BTreeSet::new(),
            };
            for (file, entry) in read_dir(&self.root.join(&dir), &dir, findings)? {
                let path = format!("{dir}/{file}");
                let declared = files.contains(&file);
                match entry {
                    Entry::File if declared || known.contains(&path) => {}
                    Entry::Other => findings.add(&path, "a link, or not a regular file"),
                    _ => orphans.push(path),
                }
            }
        }
        for (name, entry) in list(ARCHIVES_DIR, findings)? {
            // Archives, and the temporary files of one being written.
            let path = format!("{ARCHIVES_DIR}/{name}");
            match entry {
                Entry::File if name.ends_with(".zip") || name.starts_with('.') => {}
                Entry::Other => findings.add(&path, "a link, or not a regular file"),
                _ => orphans.push(path),
            }
        }
        for path in orphans {
            // Gone since (a run removed meanwhile), or recorded since.
            let entry = std::fs::symlink_metadata(self.root.join(&path));
            let Ok(entry) = entry else { continue };
            if !entry.is_file() || !self.recorded_since(&path, dirs)? {
                findings.add(&path, "no record of the project accounts for this file");
            }
        }
        Ok(())
    }

    /// Whether `path`, a file no record named when they were read, is now
    /// a dataset file, or a file of a run that was at work or not recorded
    /// then (`dirs`): one at work now, or one of the files it declares.
    fn recorded_since(&self, path: &str, dirs: &BTreeMap<String, RunDir>) -> Result<bool> {
        let dataset: bool = self
            .db
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM datasets WHERE file = ?1 OR file || ?2 = ?1
                 OR (state != 'ready' AND (file || ?3 = ?1 OR file || ?3 || ?2 = ?1)))",
                [path, OVERVIEW, DELETING],
                |r| r.get(0),
            )
            .map_err(self.db_error())?;
        if dataset {
            return Ok(true);
        }
        let Some((dir, name)) = path.rsplit_once('/') else {
            return Ok(false);
        };
        let Some(id) = dir
            .strip_prefix(&format!("{RUNS_DIR}/"))
            .and_then(|id| id.parse::<Id>().ok())
        else {
            return Ok(false);
        };
        if matches!(dirs.get(dir), Some(RunDir::Finished(_))) {
            // Unless the run was removed since: its files go next.
            let removed: bool = self
                .db
                .query_row(
                    "SELECT NOT EXISTS (SELECT 1 FROM runs WHERE id = ?1)",
                    [id],
                    |r| r.get(0),
                )
                .map_err(self.db_error())?;
            return Ok(removed);
        }
        // Read as the rows are: a malformed value is no error here.
        let run: Option<(String, String, String, Vec<String>)> = self
            .db
            .query_row(
                "SELECT analysis, status, output_dir FROM runs WHERE id = ?1",
                [id],
                |r| {
                    let mut c = Columns::new(r);
                    Ok((c.text(0)?, c.text(1)?, c.text(2)?, c.wrong))
                },
            )
            .optional()
            .map_err(self.db_error())?;
        Ok(run.is_some_and(|(analysis, status, output_dir, wrong)| {
            wrong.is_empty()
                && output_dir == dir
                && (matches!(status.as_str(), "queued" | "running")
                    || run_files(&analysis).contains(name))
        }))
    }
}

/// A run: decoded, of a known analysis, its job typed once it was
/// accepted, its output directory its own, noted in `dirs` with what it
/// may hold.
fn check_run(row: &RunRow, findings: &mut Findings, dirs: &mut BTreeMap<String, RunDir>) {
    let subject = format!("run {}", row.id);
    if !row.wrong.is_empty() {
        findings.add(&subject, wrong_types(&row.wrong));
        return;
    }
    match serde_json::from_str::<Vec<String>>(&row.tags) {
        Ok(tags) if normalize_tags(&tags) != tags => {
            findings.add(&subject, format!("tags {tags:?} are not normalised"));
        }
        Ok(_) => {}
        Err(e) => findings.add(&subject, format!("invalid tags: {e}")),
    }
    if serde_json::from_str::<serde_json::Value>(&row.job).is_err() {
        findings.add(&subject, "its job is not JSON");
    }
    if let Some(error) = &row.error
        && serde_json::from_str::<RunError>(error).is_err()
    {
        findings.add(&subject, "invalid error");
    }
    if let Some(result) = &row.result
        && serde_json::from_str::<serde_json::Value>(result).is_err()
    {
        findings.add(&subject, "invalid result");
    }
    let busy = matches!(row.status.as_str(), "queued" | "running");
    if row.kind == "manage" {
        if !row.output_dir.is_empty() {
            findings.add(&subject, "an operation with an output directory");
        }
        return;
    }
    if outputs_of(&row.analysis).is_none() {
        findings.add(&subject, format!("no analysis named {:?}", row.analysis));
        return;
    }
    if row.output_dir.is_empty() {
        // Being recorded, refused before it was accepted, or interrupted
        // meanwhile: no directory, any job.
        if row.status == "done" {
            findings.add(
                &subject,
                format!("{} without an output directory", row.status),
            );
        }
        return;
    }
    let own = format!("{RUNS_DIR}/{}", row.id);
    if row.output_dir != own {
        findings.add(
            &subject,
            format!("its output directory is {}, not {own}", row.output_dir),
        );
        return;
    }
    if !parses_as_job(&row.analysis, &row.job) {
        findings.add(&subject, format!("its job is not a {} job", row.analysis));
    }
    if row.status == "done" && row.outcome.is_none() {
        findings.add(&subject, "done without an outcome");
    }
    let allowed = if busy {
        RunDir::Busy
    } else {
        RunDir::Finished(row.analysis.clone())
    };
    dirs.insert(own, allowed);
}

/// Extension of the files of a kind of dataset.
pub(super) fn extension(kind: Kind) -> &'static str {
    match kind {
        Kind::Raster => "tif",
        Kind::Vector => "fgb",
        Kind::Table => "csv",
        Kind::Config => "json",
    }
}

/// Files a finished run of `analysis` may hold in its directory: its
/// reports and the outputs it declares, with their overviews.
pub(super) fn run_files(analysis: &str) -> BTreeSet<String> {
    let mut files: BTreeSet<String> = RUN_FILES.iter().map(|f| (*f).to_owned()).collect();
    for output in outputs_of(analysis).unwrap_or_default() {
        files.insert(output.file.to_owned());
        files.insert(format!("{}{OVERVIEW}", output.file));
    }
    files
}

/// What an entry of a directory is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Entry {
    File,
    Dir,
    /// A symbolic link, or anything else: never written by a project.
    Other,
}

/// Names of the entries of `dir` and what each is (links not followed);
/// none when it does not exist.
/// Entries of `dir` (`label` in the project), by name; a name that is not
/// UTF-8 is a finding, not an entry.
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

/// The finding for columns holding values of another type.
fn wrong_types(columns: &[String]) -> String {
    format!(
        "{} {} a value of another type than this engine writes",
        columns.join(", "),
        if columns.len() == 1 { "holds" } else { "hold" }
    )
}

/// What `error` says, without the prefix of its kind.
fn problem(error: &Error) -> String {
    error.issues().join("; ")
}
