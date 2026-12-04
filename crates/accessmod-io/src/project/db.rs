//! The project database: schema, connection settings.
//!
//! One schema, one version (SQLite's `user_version`). The tables are
//! `STRICT` and carry the rules SQLite can enforce: types, states, JSON
//! columns, one DEM, one file per path, file paths of the layout. The rules
//! it cannot (files on disk, vocabulary) are [`super::Project::validate`]'s.
//!
//! A database of another version is refused, never migrated: an older one
//! opens with the release that made it, a newer one with a newer release.

use std::path::Path;
use std::time::Duration;

use rusqlite::Connection;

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

/// The version of the database `db` (at `path`), refused unless this
/// engine's.
fn check_version(db: &Connection, path: &Path) -> Result<()> {
    let version: i64 = db
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(Error::database(path))?;
    match version {
        VERSION => Ok(()),
        v if v > VERSION => Err(Error::invalid(format!(
            "{} has schema version {v}; this engine reads version {VERSION}: update accessmod",
            path.display()
        ))),
        v => Err(Error::invalid(format!(
            "{} has schema version {v}, from an earlier alpha of AccessMod; this engine reads \
             version {VERSION}: open it with the release that made it",
            path.display()
        ))),
    }
}

/// Check that the database `db` (at `path`) is of this engine's version
/// and has exactly its schema: a database from a file (a project file) must
/// hold no object of its own (table, index, trigger, view, check) whose code
/// would run when it is checked, read or written. Reading the schema runs
/// none.
pub fn check_schema(db: &Connection, path: &Path) -> Result<()> {
    check_version(db, path)?;
    let reference = Connection::open_in_memory().map_err(Error::database(path))?;
    reference
        .execute_batch(SCHEMA)
        .map_err(Error::database(path))?;
    type Object = (String, String, String, Option<String>);
    // Nothing is left out (this engine never runs `ANALYZE`): a name is
    // no proof of what an object is.
    let objects = |c: &Connection| -> rusqlite::Result<Vec<Object>> {
        let mut stmt = c.prepare(
            "SELECT type, name, tbl_name, sql FROM sqlite_master ORDER BY type, name, tbl_name",
        )?;
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect()
    };
    let found = objects(db).map_err(Error::database(path))?;
    let expected = objects(&reference).map_err(Error::database(path))?;
    if found != expected {
        return Err(Error::invalid(format!(
            "{} is not an AccessMod project database: its schema differs from version {VERSION}",
            path.display()
        )));
    }
    Ok(())
}

/// Open the database at `path`: a new one with the schema when `create`,
/// otherwise an existing one, checked to be of this engine's schema.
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
        assert!(err.to_string().contains("update accessmod"), "{err}");
        let db = Connection::open(&path).unwrap();
        db.pragma_update(None, "user_version", 4).unwrap();
        drop(db);
        let err = open(&path, false).unwrap_err();
        assert!(err.to_string().contains("release that made it"), "{err}");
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
