//! Projects of earlier releases, brought to this engine's schema when they
//! open. Every release of AccessMod 6 up to 6.0.0-alpha.6 wrote schema 4;
//! it is read here as those releases wrote it ([`V4`], frozen), never
//! through the current code. Nothing of a database is read before its
//! schema is known to be exactly that one (a project may come from a file),
//! and the conversion is one transaction holding the write lock: a failure
//! leaves the project as it was.

use std::collections::HashMap;
use std::path::Path;

use rusqlite::{Connection, Transaction, params};

use super::{RUNS_DIR, db, layout};
use crate::analysis::outputs_of;
use crate::error::{Error, Result};
use crate::report::Fingerprint;

/// The schema this engine brings to its own.
pub(super) const FROM: i64 = 4;

/// Schema 4 as the releases wrote it: version 1, then three steps.
pub(super) const V4: &str = "CREATE TABLE meta (
        key TEXT PRIMARY KEY,
        value TEXT NOT NULL
    );
    CREATE TABLE runs (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        analysis TEXT NOT NULL,
        tags TEXT NOT NULL,
        job TEXT NOT NULL,
        status TEXT NOT NULL
            CHECK (status IN ('queued', 'running', 'done', 'failed', 'cancelled', 'interrupted')),
        output_dir TEXT NOT NULL,
        outcome TEXT,
        error TEXT,
        started INTEGER NOT NULL,
        finished INTEGER
    );
    CREATE INDEX runs_status ON runs (status);
    CREATE TABLE datasets (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        class TEXT NOT NULL,
        tags TEXT NOT NULL,
        tags_key TEXT NOT NULL,
        file TEXT NOT NULL,
        state TEXT NOT NULL CHECK (state IN ('importing', 'ready', 'deleting')),
        origin TEXT NOT NULL,
        run INTEGER REFERENCES runs (id),
        sha256 TEXT,
        bytes INTEGER,
        preview TEXT,
        created INTEGER NOT NULL
    );
    CREATE UNIQUE INDEX datasets_class_tags ON datasets (class, tags_key);
    CREATE INDEX datasets_run ON datasets (run);
    CREATE INDEX datasets_file ON datasets (file);
    CREATE TABLE jobs (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        analysis TEXT NOT NULL,
        name TEXT NOT NULL,
        document TEXT NOT NULL,
        revision INTEGER NOT NULL DEFAULT 1,
        updated INTEGER NOT NULL
    );
    CREATE TABLE run_inputs (
            run INTEGER NOT NULL REFERENCES runs (id) ON DELETE CASCADE,
            dataset INTEGER NOT NULL REFERENCES datasets (id) ON DELETE CASCADE,
            PRIMARY KEY (run, dataset)
        );
        CREATE INDEX run_inputs_dataset ON run_inputs (dataset);
    ALTER TABLE runs ADD COLUMN overwrite INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE runs ADD COLUMN kind TEXT NOT NULL DEFAULT 'analysis'
            CHECK (kind IN ('analysis', 'manage'));
        ALTER TABLE runs ADD COLUMN result TEXT;";

/// Indexes of schema 4, dropped before its tables are renamed (their
/// names are taken again by the new schema).
const V4_INDEXES: &[&str] = &[
    "runs_status",
    "datasets_class_tags",
    "datasets_run",
    "datasets_file",
    "run_inputs_dataset",
];

/// Tables of schema 4 kept aside, under `v4_<name>`, while their rows move.
const V4_TABLES: &[&str] = &["meta", "runs", "datasets", "run_inputs", "jobs"];

/// Refuse the database `db` (at `path`) unless it has exactly schema 4.
pub(super) fn check_v4(db: &Connection, path: &Path) -> Result<()> {
    if db::has_schema(db, V4).map_err(Error::database(path))? {
        Ok(())
    } else {
        Err(Error::invalid(
            "this project's database is not one AccessMod wrote",
        ))
    }
}

/// The files the done analyses of a schema-4 database kept for
/// themselves, fingerprinted: read before the write lock is taken, since
/// hashing may be long.
pub(super) struct Kept {
    /// The done analyses, by id.
    runs: Vec<i64>,
    /// `(path, run, fingerprint)`.
    files: Vec<(String, i64, Fingerprint)>,
}

/// Done analyses of `db` (at `path`, checked by [`check_v4`]), by id,
/// with their analysis.
pub(super) fn done_runs(db: &Connection, path: &Path) -> Result<Vec<(i64, String)>> {
    let sql = |e| Error::database(path)(e);
    let mut stmt = db
        .prepare(
            "SELECT id, analysis FROM runs
             WHERE kind = 'analysis' AND status = 'done' AND output_dir != '' ORDER BY id",
        )
        .map_err(sql)?;
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .map_err(sql)?
        .collect::<rusqlite::Result<_>>()
        .map_err(sql)
}

/// The files the done analyses `done` ([`done_runs`]) of the database at
/// `path` kept, fingerprinted.
pub(super) fn kept_files(path: &Path, done: Vec<(i64, String)>) -> Result<Kept> {
    let root = path
        .parent()
        .ok_or_else(|| Error::invalid("a project database is in a directory"))?;
    let real_dir = |dir: &Path| std::fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir());
    let mut files = Vec::new();
    for (run, analysis) in &done {
        // A link is no directory or file of the run: the validation
        // reports it where it is.
        let dir = root.join(layout::run_dir(*run));
        if !real_dir(&root.join(RUNS_DIR)) || !real_dir(&dir) {
            continue;
        }
        for name in outputs_of(analysis)
            .into_iter()
            .flat_map(layout::run_own_files)
        {
            let full = dir.join(name);
            if std::fs::symlink_metadata(&full).is_ok_and(|m| m.is_file()) {
                let fingerprint = crate::report::fingerprints(&[("output", &full)], &|| false)?
                    .pop()
                    .ok_or_else(|| Error::invalid("no fingerprint"))?;
                files.push((layout::run_file(*run, name), *run, fingerprint));
            }
        }
    }
    Ok(Kept {
        runs: done.into_iter().map(|(id, _)| id).collect(),
        files,
    })
}

/// Bring the database of schema 4 at `path` (in transaction `tx`, checked
/// by [`check_v4`]) to `schema`: the project row from the key/value `meta`,
/// the files of the datasets and those the runs `kept` into the inventory,
/// the inputs of each run pinned to the file it read.
pub(super) fn from_v4(tx: &Transaction<'_>, path: &Path, schema: &str, kept: &Kept) -> Result<()> {
    let sql = |e| Error::database(path)(e);
    let root = path
        .parent()
        .ok_or_else(|| Error::invalid("a project database is in a directory"))?;
    let done: Vec<i64> = done_runs(tx, path)?.into_iter().map(|(id, _)| id).collect();
    if done != kept.runs {
        return Err(Error::invalid(
            "the project changed while it was converted: open it again",
        ));
    }
    let meta: HashMap<String, String> = {
        let mut stmt = tx.prepare("SELECT key, value FROM meta").map_err(sql)?;
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(sql)?
            .collect::<rusqlite::Result<_>>()
            .map_err(sql)?
    };
    let inputs: i64 = tx
        .query_row("SELECT count(*) FROM run_inputs", [], |r| r.get(0))
        .map_err(sql)?;
    for index in V4_INDEXES {
        tx.execute_batch(&format!("DROP INDEX {index}"))
            .map_err(sql)?;
    }
    for table in V4_TABLES {
        tx.execute_batch(&format!("ALTER TABLE {table} RENAME TO v4_{table}"))
            .map_err(sql)?;
    }
    tx.execute_batch(schema).map_err(sql)?;

    // Schema 4 left an analysis run's directory and a finished run's time
    // to the code; schema 5 holds them. Populate runs and datasets before
    // `project` (whose `dem` references `datasets(id)`), so foreign keys
    // hold at every step even when SQLite enforces them by default.
    tx.execute_batch(
        "INSERT INTO runs (id, kind, analysis, tags, job, status, output_dir, overwrite,
            outcome, error, result, started, finished)
         SELECT id, kind, analysis, tags, job, status,
            CASE WHEN kind = 'analysis' AND output_dir != '' THEN 'runs/' || id ELSE '' END,
            overwrite,
            CASE WHEN status = 'done' THEN coalesce(outcome, '') ELSE outcome END,
            error, result, started,
            CASE WHEN status IN ('queued', 'running') THEN finished
                ELSE coalesce(finished, started) END
         FROM v4_runs ORDER BY id;
         INSERT INTO datasets (id, class, tags, tags_key, state, origin, run, preview, created)
         SELECT id, class, tags, tags_key, state, origin, run, preview, created
         FROM v4_datasets ORDER BY id;
         INSERT INTO files (path, dataset, bytes, sha256)
         SELECT file, id,
            CASE WHEN sha256 IS NOT NULL THEN bytes END,
            CASE WHEN bytes IS NOT NULL THEN sha256 END
         FROM v4_datasets WHERE file != '' ORDER BY id;
         INSERT INTO run_inputs (run, dataset, path, class, tags, sha256, bytes)
         SELECT i.run, i.dataset, d.file, d.class, d.tags, d.sha256, d.bytes
         FROM v4_run_inputs i JOIN v4_datasets d ON d.id = i.dataset
         WHERE d.sha256 IS NOT NULL AND d.bytes IS NOT NULL;
         INSERT INTO jobs (id, analysis, name, document, revision, updated)
         SELECT id, analysis, name, document, revision, updated FROM v4_jobs ORDER BY id;",
    )
    .map_err(sql)?;
    let named = |n: &str| Some(n.trim().to_owned()).filter(|n| !n.is_empty());
    let name = meta
        .get("name")
        .and_then(|n| named(n))
        .or_else(|| root.file_name().and_then(|n| n.to_str()).and_then(named))
        .unwrap_or_else(|| "project".to_owned());
    tx.execute(
        "INSERT INTO project (id, name, description, created, instance, demo, creator, dem)
         VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            name,
            meta.get("description").map_or("", String::as_str),
            meta.get("created")
                .and_then(|c| c.parse::<i64>().ok())
                .unwrap_or(0),
            meta.get("instance")
                .filter(|i| !i.is_empty())
                .cloned()
                .unwrap_or_else(super::fresh_instance),
            meta.get("demo").is_some_and(|d| d == "1"),
            meta.get("creator").filter(|c| !c.is_empty()),
            meta.get("dem").and_then(|d| d.parse::<i64>().ok()),
        ],
    )
    .map_err(sql)?;
    let pinned: i64 = tx
        .query_row("SELECT count(*) FROM run_inputs", [], |r| r.get(0))
        .map_err(sql)?;
    if pinned != inputs {
        return Err(Error::invalid(format!(
            "{} inputs of runs name no fingerprinted dataset",
            inputs - pinned
        )));
    }
    for (file, run, fingerprint) in &kept.files {
        tx.execute(
            "INSERT INTO files (path, run, bytes, sha256) VALUES (?1, ?2, ?3, ?4)",
            params![file, run, fingerprint.bytes as i64, fingerprint.sha256],
        )
        .map_err(sql)?;
    }
    // Identifiers are never given again: the counters of the old tables
    // carry over (a removed dataset stays named in the runs that read it).
    for table in ["runs", "datasets", "jobs"] {
        tx.execute(
            "DELETE FROM sqlite_sequence WHERE name = ?1 AND EXISTS
                (SELECT 1 FROM sqlite_sequence WHERE name = 'v4_' || ?1)",
            [table],
        )
        .map_err(sql)?;
        tx.execute(
            "UPDATE sqlite_sequence SET name = ?1 WHERE name = 'v4_' || ?1",
            [table],
        )
        .map_err(sql)?;
    }
    for table in ["run_inputs", "datasets", "runs", "jobs", "meta"] {
        tx.execute_batch(&format!("DROP TABLE v4_{table}"))
            .map_err(sql)?;
    }
    let dangling: i64 = tx
        .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| {
            r.get(0)
        })
        .map_err(sql)?;
    if dangling > 0 {
        return Err(Error::invalid(format!(
            "the project of an earlier release has {dangling} records pointing at none"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use rusqlite::Connection;

    use super::super::db;
    use super::V4;

    #[test]
    fn a_project_of_the_earlier_releases_opens() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let path = root.join("project.sqlite");
        let sha = |c: char| c.to_string().repeat(64);
        let old = Connection::open(&path).unwrap();
        old.execute_batch(V4).unwrap();
        old.pragma_update(None, "user_version", 4).unwrap();
        old.execute_batch(&format!(
            "INSERT INTO meta VALUES ('name', ' Old '), ('description', 'd'), ('created', '7'),
                ('dem', '1'), ('demo', '1');
             INSERT INTO runs (id, analysis, tags, job, status, output_dir, outcome, started,
                finished, kind)
             VALUES (1, 'merge-land-cover', '[\"a\"]', '{{}}', 'done', 'runs/1', 'ok', 1, 2,
                'analysis'),
                (2, 'archive', '[]', '{{}}', 'done', '', 'ok', 3, 4, 'manage'),
                (3, 'travel-time', '[]', '{{}}', 'interrupted', 'runs/3', NULL, 5, NULL,
                'analysis');
             INSERT INTO datasets (id, class, tags, tags_key, file, state, origin, run, sha256,
                bytes, preview, created)
             VALUES (1, 'rDem', '[\"dem\"]', 'dem', 'datasets/1.tif', 'ready', '{{}}', NULL,
                '{a}', 10, '{{}}', 0),
                (2, 'rLandCover', '[\"lc\"]', 'lc', 'datasets/2.tif', 'ready', '{{}}', NULL,
                '{b}', 20, '{{}}', 0),
                (3, 'rLandCoverMerged', '[\"a\"]', 'a', 'runs/1/land_cover_merged.tif', 'ready',
                '{{}}', 1, '{c}', 30, '{{}}', 0),
                (4, 'tScenario', '[\"x\"]', 'x', 'datasets/4.csv', 'importing', '{{}}', NULL,
                NULL, NULL, NULL, 0),
                (9, 'tScenario', '[\"y\"]', 'y', 'datasets/9.csv', 'ready', '{{}}', NULL,
                '{a}', 1, '{{}}', 0);
             DELETE FROM datasets WHERE id = 9;
             INSERT INTO run_inputs VALUES (1, 1), (1, 2);
             INSERT INTO jobs (id, analysis, name, document, revision, updated)
             VALUES (1, 'travel-time', 'j', '{{}}', 2, 0);",
            a = sha('a'),
            b = sha('b'),
            c = sha('c'),
        ))
        .unwrap();
        drop(old);
        std::fs::create_dir_all(root.join("runs/1")).unwrap();
        for (name, text) in [
            ("run.json", "{}"),
            ("job.resolved.json", "{}"),
            ("bridges.tif", "b"),
        ] {
            std::fs::write(root.join("runs/1").join(name), text).unwrap();
        }

        let db = db::open(&path, false).expect("upgraded");
        let one = |sql: &str| -> String { db.query_row(sql, [], |r| r.get(0)).unwrap() };
        assert_eq!(
            one(
                "SELECT name || '|' || description || '|' || created || '|' || demo || '|' || dem
                 FROM project"
            ),
            "Old|d|7|1|1"
        );
        assert_eq!(
            one(
                "SELECT group_concat(id || ':' || output_dir || ':' || finished, ' ')
                 FROM (SELECT * FROM runs ORDER BY id)"
            ),
            "1:runs/1:2 2::4 3:runs/3:5"
        );
        // The files of the datasets, then those run 1 kept, fingerprinted.
        assert_eq!(
            one(
                "SELECT group_concat(path || ':' || coalesce(dataset, '') || ':'
                    || coalesce(run, '') || ':' || coalesce(bytes, ''), ' ')
                 FROM (SELECT * FROM files ORDER BY id)"
            ),
            "datasets/1.tif:1::10 datasets/2.tif:2::20 runs/1/land_cover_merged.tif:3::30 \
             datasets/4.csv:4:: runs/1/bridges.tif::1:1 runs/1/job.resolved.json::1:2 \
             runs/1/run.json::1:2"
        );
        // Inputs pinned to the file each run read.
        assert_eq!(
            one(
                "SELECT group_concat(dataset || ':' || path || ':' || class, ' ')
                 FROM (SELECT * FROM run_inputs ORDER BY dataset)"
            ),
            "1:datasets/1.tif:rDem 2:datasets/2.tif:rLandCover"
        );
        assert_eq!(one("SELECT document || revision FROM jobs"), "{}2");
        // A removed dataset's identifier is not given again.
        assert_eq!(
            one("SELECT CAST(seq AS TEXT) FROM sqlite_sequence WHERE name = 'datasets'"),
            "9"
        );
        drop(db);
        // Opening again changes nothing.
        db::open(&path, false).expect("opens again");
    }

    /// A database of version 4 that is not exactly schema 4 is refused
    /// before any of it is read: a view in place of a table would run.
    #[test]
    fn a_foreign_schema_4_is_refused_unread() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("project.sqlite");
        let old = Connection::open(&path).unwrap();
        old.execute_batch(&V4.replace(
            "CREATE TABLE meta (\n        key TEXT PRIMARY KEY,\n        value TEXT NOT NULL\n    );",
            "CREATE VIEW meta (key, value) AS WITH RECURSIVE n(i) AS \
             (SELECT 1 UNION ALL SELECT i + 1 FROM n) SELECT 'name', i FROM n;",
        ))
        .unwrap();
        old.pragma_update(None, "user_version", 4).unwrap();
        drop(old);
        let err = db::open(&path, false).unwrap_err();
        assert!(err.to_string().contains("not one AccessMod wrote"), "{err}");
    }
}
