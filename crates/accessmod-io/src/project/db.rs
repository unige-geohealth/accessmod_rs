//! The project database: schema, connection settings.
//!
//! One schema, one version (SQLite's `user_version`). The tables are
//! `STRICT` and carry the rules SQLite can enforce: types, states, JSON
//! columns, one DEM, one file per path, file paths of the layout. The rules
//! it cannot (files on disk, vocabulary) are [`super::Project::validate`]'s.
//!
//! The schema of the earlier releases is brought to this one when a project
//! opens (`super::upgrade`); any other version is refused: a newer one
//! opens with a newer release.

use std::path::Path;
use std::time::Duration;

use rusqlite::Connection;

use super::upgrade;
use crate::error::{Error, Result};

/// Schema version this engine reads and writes.
pub const VERSION: i64 = 5;

/// The schema. Classes, analyses and tags are vocabulary, checked by the
/// engine: a new class needs no new schema.
const SCHEMA: &str = "CREATE TABLE project (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        name TEXT NOT NULL CHECK (name = trim(name) AND name != ''),
        description TEXT NOT NULL,
        created INTEGER NOT NULL,
        instance TEXT NOT NULL CHECK (instance != ''),
        demo INTEGER NOT NULL DEFAULT 0 CHECK (demo IN (0, 1)),
        creator TEXT CHECK (json_valid(creator)),
        dem INTEGER REFERENCES datasets (id)
    ) STRICT;
    CREATE TABLE runs (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        kind TEXT NOT NULL CHECK (kind IN ('analysis', 'manage')),
        analysis TEXT NOT NULL,
        tags TEXT NOT NULL CHECK (json_valid(tags) AND json_type(tags) = 'array'),
        job TEXT NOT NULL CHECK (json_valid(job)),
        status TEXT NOT NULL
            CHECK (status IN ('queued', 'running', 'done', 'failed', 'cancelled', 'interrupted')),
        output_dir TEXT NOT NULL,
        overwrite INTEGER NOT NULL DEFAULT 0 CHECK (overwrite IN (0, 1)),
        outcome TEXT,
        error TEXT CHECK (json_valid(error)),
        result TEXT CHECK (json_valid(result)),
        started INTEGER NOT NULL,
        finished INTEGER,
        CHECK (output_dir = '' OR (kind = 'analysis' AND output_dir IS 'runs/' || id)),
        CHECK (status != 'done' OR (outcome IS NOT NULL
            AND (kind = 'manage' OR output_dir != ''))),
        CHECK (status IN ('queued', 'running') OR finished IS NOT NULL)
    ) STRICT;
    CREATE INDEX runs_status ON runs (status);
    CREATE TABLE datasets (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        class TEXT NOT NULL,
        tags TEXT NOT NULL CHECK (json_valid(tags) AND json_type(tags) = 'array'),
        tags_key TEXT NOT NULL,
        state TEXT NOT NULL CHECK (state IN ('importing', 'ready', 'deleting')),
        origin TEXT NOT NULL CHECK (json_valid(origin)),
        run INTEGER REFERENCES runs (id),
        preview TEXT CHECK (json_valid(preview)),
        created INTEGER NOT NULL,
        CHECK (state != 'ready' OR preview IS NOT NULL)
    ) STRICT;
    CREATE UNIQUE INDEX datasets_class_tags ON datasets (class, tags_key);
    CREATE UNIQUE INDEX datasets_one_dem ON datasets (class) WHERE class = 'rDem';
    CREATE INDEX datasets_run ON datasets (run);
    CREATE TABLE files (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        path TEXT NOT NULL UNIQUE,
        dataset INTEGER UNIQUE REFERENCES datasets (id) ON DELETE CASCADE,
        run INTEGER REFERENCES runs (id) ON DELETE CASCADE,
        bytes INTEGER CHECK (bytes >= 0),
        sha256 TEXT CHECK (length(sha256) = 64 AND sha256 NOT GLOB '*[^0-9a-f]*'),
        CHECK ((dataset IS NULL) != (run IS NULL)),
        CHECK ((bytes IS NULL) = (sha256 IS NULL)),
        CHECK (run IS NULL OR (bytes IS NOT NULL
            AND substr(path, 1, length('runs/' || run || '/')) IS 'runs/' || run || '/')),
        CHECK (path NOT GLOB '*/.*' AND instr(path, char(92)) = 0 AND (
            (path GLOB 'datasets/?*' AND instr(substr(path, 10), '/') = 0)
            OR (path GLOB 'runs/[1-9]*/?*'
                AND substr(path, 6, instr(substr(path, 6), '/') - 1) NOT GLOB '*[^0-9]*'
                AND instr(substr(path, 6 + instr(substr(path, 6), '/')), '/') = 0)))
    ) STRICT;
    CREATE UNIQUE INDEX files_path_any_case ON files (path COLLATE NOCASE);
    CREATE INDEX files_run ON files (run);
    CREATE TABLE run_inputs (
        run INTEGER NOT NULL REFERENCES runs (id) ON DELETE CASCADE,
        dataset INTEGER NOT NULL,
        path TEXT NOT NULL,
        class TEXT NOT NULL,
        tags TEXT NOT NULL CHECK (json_valid(tags) AND json_type(tags) = 'array'),
        sha256 TEXT NOT NULL CHECK (length(sha256) = 64 AND sha256 NOT GLOB '*[^0-9a-f]*'),
        bytes INTEGER NOT NULL CHECK (bytes >= 0),
        PRIMARY KEY (run, dataset)
    ) STRICT;
    CREATE INDEX run_inputs_dataset ON run_inputs (dataset);
    CREATE TABLE jobs (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        analysis TEXT NOT NULL,
        name TEXT NOT NULL,
        document TEXT NOT NULL CHECK (json_valid(document) AND json_type(document) = 'object'),
        revision INTEGER NOT NULL DEFAULT 1 CHECK (revision >= 1),
        updated INTEGER NOT NULL
    ) STRICT;";

/// Schema version of the database `db` (at `path`).
fn version(db: &Connection, path: &Path) -> Result<i64> {
    db.pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(Error::database(path))
}

/// The version of the database `db` (at `path`), refused unless this
/// engine's. The message names no path: it reaches the interface.
fn check_version(db: &Connection, path: &Path) -> Result<()> {
    match version(db, path)? {
        VERSION => Ok(()),
        v if v > VERSION => Err(Error::invalid(format!(
            "this project was saved by a newer release of AccessMod (project schema {v}, this \
             release reads {VERSION}): update AccessMod to open it"
        ))),
        v => Err(Error::invalid(format!(
            "this project was saved by a development build of AccessMod (project schema {v}) \
             that no release reads"
        ))),
    }
}

/// Bring the database `db` (at `path`) of the earlier releases' schema to
/// this one: its files fingerprinted first, then one transaction holding
/// the write lock.
fn upgrade(db: &mut Connection, path: &Path) -> Result<()> {
    // Another process may have brought it up since its version was read.
    let raced = |db: &Connection| version(db, path).is_ok_and(|v| v != upgrade::FROM);
    // The schema checked and the runs read in one snapshot; the files
    // hashed after it.
    let kept = (|| {
        let read = db.unchecked_transaction().map_err(Error::database(path))?;
        upgrade::check_v4(&read, path)?;
        let done = upgrade::done_runs(&read, path)?;
        drop(read);
        upgrade::kept_files(path, done)
    })();
    let kept = match kept {
        Ok(kept) => kept,
        Err(_) if raced(db) => return Ok(()),
        Err(error) => return Err(error),
    };
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(Error::database(path))?;
    if raced(&tx) {
        return Ok(());
    }
    upgrade::check_v4(&tx, path)?;
    upgrade::from_v4(&tx, path, SCHEMA, &kept)?;
    tx.pragma_update(None, "user_version", VERSION)
        .map_err(Error::database(path))?;
    check_schema(&tx, path)?;
    tx.commit().map_err(Error::database(path))
}

/// Check that the database `db` (at `path`) is of this engine's version
/// and has exactly its schema: a database from a file (a project file) must
/// hold no object of its own (table, index, trigger, view, check) whose code
/// would run when it is checked, read or written. Reading the schema runs
/// none.
pub fn check_schema(db: &Connection, path: &Path) -> Result<()> {
    check_version(db, path)?;
    if !has_schema(db, SCHEMA).map_err(Error::database(path))? {
        return Err(Error::invalid(format!(
            "this project's database is not one AccessMod wrote: its schema differs from \
             version {VERSION}"
        )));
    }
    Ok(())
}

/// Whether `db` holds exactly the objects `schema` creates. Nothing is
/// left out (this engine never runs `ANALYZE`): a name is no proof of what
/// an object is.
pub(super) fn has_schema(db: &Connection, schema: &str) -> rusqlite::Result<bool> {
    type Object = (String, String, String, Option<String>);
    let objects = |c: &Connection| -> rusqlite::Result<Vec<Object>> {
        let mut stmt = c.prepare(
            "SELECT type, name, tbl_name, sql FROM sqlite_master ORDER BY type, name, tbl_name",
        )?;
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect()
    };
    let reference = Connection::open_in_memory()?;
    reference.execute_batch(schema)?;
    Ok(objects(db)? == objects(&reference)?)
}

/// Open the database at `path`: a new one with the schema when `create`,
/// otherwise an existing one, brought from the earlier releases' schema,
/// checked to be of this engine's.
pub fn open(path: &Path, create: bool) -> Result<Connection> {
    let flags = if create {
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_CREATE
    } else {
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE
    };
    let mut db = Connection::open_with_flags(path, flags).map_err(Error::database(path))?;
    // Several processes (server, CLI) may use one project: wait for locks
    // rather than fail, and let readers work during a write.
    db.busy_timeout(Duration::from_secs(30))
        .map_err(Error::database(path))?;
    // Schema code (checks) never calls functions with side effects: a
    // project may come from a file.
    db.pragma_update(None, "trusted_schema", "OFF")
        .map_err(Error::database(path))?;
    if create {
        // A database being created is nobody else's yet.
        let tx = db.transaction().map_err(Error::database(path))?;
        tx.execute_batch(SCHEMA).map_err(Error::database(path))?;
        tx.pragma_update(None, "user_version", VERSION)
            .map_err(Error::database(path))?;
        tx.commit().map_err(Error::database(path))?;
    } else {
        if version(&db, path)? == upgrade::FROM {
            upgrade(&mut db, path)?;
        }
        check_schema(&db, path)?;
    }
    db.pragma_update(None, "journal_mode", "WAL")
        .map_err(Error::database(path))?;
    db.pragma_update(None, "foreign_keys", "ON")
        .map_err(Error::database(path))?;
    Ok(db)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_database_opens_again() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("p.sqlite");
        drop(open(&path, true).unwrap());
        let db = open(&path, false).unwrap();
        let version: i64 = db
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(version, VERSION);
    }

    #[test]
    fn other_versions_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("p.sqlite");
        let db = open(&path, true).unwrap();
        db.pragma_update(None, "user_version", VERSION + 1).unwrap();
        drop(db);
        let err = open(&path, false).unwrap_err();
        assert!(err.to_string().contains("update AccessMod"), "{err}");
        let db = Connection::open(&path).unwrap();
        db.pragma_update(None, "user_version", 3).unwrap();
        drop(db);
        let err = open(&path, false).unwrap_err();
        assert!(err.to_string().contains("no release reads"), "{err}");
    }

    #[test]
    fn missing_database_is_not_created_on_open() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("p.sqlite");
        assert!(open(&path, false).is_err());
        assert!(!path.exists());
    }

    /// What the schema refuses, whoever writes.
    #[test]
    fn the_schema_refuses_what_the_format_does_not_allow() {
        let dir = tempfile::tempdir().unwrap();
        let db = open(&dir.path().join("p.sqlite"), true).unwrap();
        db.execute_batch(
            "INSERT INTO runs (id, kind, analysis, tags, job, status, output_dir, started)
             VALUES (1, 'analysis', 'travel-time', '[]', '{}', 'queued', 'runs/1', 0);
             INSERT INTO datasets (id, class, tags, tags_key, state, origin, created)
             VALUES (1, 'rDem', '[\"dem\"]', 'dem', 'importing', '{}', 0);",
        )
        .unwrap();
        let sha = "0".repeat(64);
        for sql in [
            // Types, JSON, states.
            "INSERT INTO jobs (analysis, name, document, updated) VALUES ('x', 'n', '[]', 0)"
                .into(),
            "INSERT INTO jobs (analysis, name, document, updated) VALUES ('x', 'n', '{}', 'now')"
                .into(),
            "UPDATE datasets SET state = 'gone'".into(),
            "UPDATE datasets SET state = 'ready'".into(),
            "UPDATE runs SET status = 'done'".into(),
            "UPDATE runs SET output_dir = 'runs/2'".into(),
            // One DEM, one file per path whatever its case, paths of the
            // layout.
            "INSERT INTO datasets (class, tags, tags_key, state, origin, created)
             VALUES ('rDem', '[\"b\"]', 'b', 'importing', '{}', 0)"
                .into(),
            format!(
                "INSERT INTO files (path, dataset, bytes, sha256) VALUES ('datasets/1.tif', 1, 1, \
                 '{sha}'); INSERT INTO files (path, run, bytes, sha256) VALUES ('runs/1/a.tif', 1, \
                 1, '{sha}'); INSERT INTO files (path, run, bytes, sha256) VALUES ('runs/1/A.TIF', \
                 1, 1, '{sha}')"
            ),
            // A run's files are in its directory, fingerprinted.
            format!(
                "INSERT INTO files (path, run, bytes, sha256) VALUES ('datasets/2.tif', 1, 1, \
                 '{sha}')"
            ),
            format!(
                "INSERT INTO files (path, run, bytes, sha256) VALUES ('runs/2/run.json', 1, 1, \
                 '{sha}')"
            ),
            "INSERT INTO files (path, run) VALUES ('runs/1/run.json', 1)".into(),
            format!(
                "INSERT INTO files (path, run, bytes, sha256) VALUES ('runs/1/a\\b.tif', 1, 1, \
                 '{sha}')"
            ),
            "INSERT INTO runs (kind, analysis, tags, job, status, output_dir, started)
             VALUES ('analysis', 'x', '[]', '{}', 'queued', '../evil', 0)"
                .into(),
            "INSERT INTO files (path, run) VALUES ('datasets/./1.tif', 1)".into(),
            "INSERT INTO files (path, run) VALUES ('runs/1/../x', 1)".into(),
            "INSERT INTO files (path, run) VALUES ('runs/x/a.tif', 1)".into(),
            "INSERT INTO files (path, run) VALUES ('runs/1/a/b.tif', 1)".into(),
            "INSERT INTO files (path, run) VALUES ('elsewhere/a.tif', 1)".into(),
            "INSERT INTO files (path, dataset, run) VALUES ('runs/1/a.tif', 1, 1)".into(),
            "INSERT INTO files (path, run, bytes) VALUES ('runs/1/a.tif', 1, 3)".into(),
            "INSERT INTO files (path, run, bytes, sha256) VALUES ('runs/1/a.tif', 1, 3, 'AB')"
                .into(),
        ] {
            let tx = db.unchecked_transaction().unwrap();
            assert!(tx.execute_batch(&sql).is_err(), "{sql}");
            drop(tx);
        }
        db.execute_batch(&format!(
            "INSERT INTO files (path, run, bytes, sha256) VALUES ('runs/1/run.json', 1, 3, '{sha}');
             INSERT INTO files (path, dataset) VALUES ('datasets/1.tif', 1);"
        ))
        .expect("paths of the layout");
    }
}
