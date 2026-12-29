//! Append-only, hash-chained event log in SQLite.

use crate::artifacts::hex;
use crate::protocol::Event;
use anyhow::{bail, ensure, Context, Result};
use rusqlite::{
    params, Connection, OpenFlags, OptionalExtension, Transaction, TransactionBehavior,
};
use sha2::{Digest, Sha256};
use std::{fs, io, path::Path, time::Duration};
use uuid::Uuid;

const VERSION: u32 = 1;

pub struct EventStore {
    db: Connection,
}

struct Record {
    project: String,
    seq: i64,
    kind: String,
    version: u32,
    actor: String,
    payload: String,
    created_at: String,
    prev_hash: String,
    hash: String,
}

impl Record {
    /// Every field is length-prefixed so that field boundaries cannot be shifted.
    fn compute_hash(&self) -> String {
        let mut hasher = Sha256::new();
        for field in [
            &self.prev_hash,
            &self.project,
            &self.seq.to_string(),
            &self.kind,
            &self.version.to_string(),
            &self.actor,
            &self.payload,
            &self.created_at,
        ] {
            hasher.update((field.len() as u64).to_le_bytes());
            hasher.update(field.as_bytes());
        }
        hex(&hasher.finalize())
    }

    fn event(&self) -> Result<Event> {
        ensure!(
            self.version == VERSION,
            "Unsupported event version {} at seq {}",
            self.version,
            self.seq
        );
        serde_json::from_str(&self.payload)
            .with_context(|| format!("Unreadable event at seq {}", self.seq))
    }
}

/// Creates a directory and any missing parents as private. Existing ones keep their mode.
pub(crate) fn create_private_dir(path: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(path)
}

/// Options for a file only its owner can read.
pub(crate) fn private_file() -> fs::OpenOptions {
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(false);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options
}

fn refuse_legacy(path: &Path) -> Result<()> {
    // Read-write so that SQLite can roll back the journal a crash leaves behind.
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    let legacy: bool = db.query_row(
        "SELECT count(*) > 0 FROM sqlite_master WHERE type='table' AND name='projects'",
        [],
        |row| row.get(0),
    )?;
    if legacy {
        bail!(
            "{} was created by v0.1 and is not supported; use a new --db path",
            path.display()
        );
    }
    Ok(())
}

fn records(db: &Connection, project: &str) -> Result<Vec<Record>> {
    let mut statement = db.prepare(
        "SELECT project_id,seq,kind,version,actor,payload,created_at,prev_hash,hash
         FROM events WHERE project_id=?1 ORDER BY seq",
    )?;
    let rows = statement.query_map([project], |row| {
        Ok(Record {
            project: row.get(0)?,
            seq: row.get(1)?,
            kind: row.get(2)?,
            version: row.get(3)?,
            actor: row.get(4)?,
            payload: row.get(5)?,
            created_at: row.get(6)?,
            prev_hash: row.get(7)?,
            hash: row.get(8)?,
        })
    })?;
    let records = rows.collect::<rusqlite::Result<Vec<_>>>()?;
    check_chain(&records)?;
    Ok(records)
}

/// Sequence numbers must be contiguous and every hash must cover its predecessor.
fn check_chain(records: &[Record]) -> Result<()> {
    let mut prev_hash = "";
    for (seq, record) in (1..).zip(records) {
        ensure!(
            record.seq == seq
                && record.prev_hash == prev_hash
                && record.hash == record.compute_hash(),
            "Hash chain broken at seq {}",
            record.seq
        );
        prev_hash = &record.hash;
    }
    Ok(())
}

impl EventStore {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            create_private_dir(parent)?;
        }
        if path.exists() {
            refuse_legacy(path)?;
        }
        // Created here so that SQLite never creates it with the umask default.
        private_file().open(path)?;
        let db = Connection::open(path)?;
        db.busy_timeout(Duration::from_secs(5))?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS events(
              project_id TEXT NOT NULL, seq INTEGER NOT NULL, kind TEXT NOT NULL,
              version INTEGER NOT NULL, actor TEXT NOT NULL, payload TEXT NOT NULL,
              created_at TEXT NOT NULL, prev_hash TEXT NOT NULL, hash TEXT NOT NULL,
              PRIMARY KEY(project_id,seq));
             CREATE TRIGGER IF NOT EXISTS events_no_update BEFORE UPDATE ON events
              BEGIN SELECT RAISE(ABORT,'events are append-only'); END;
             CREATE TRIGGER IF NOT EXISTS events_no_delete BEFORE DELETE ON events
              BEGIN SELECT RAISE(ABORT,'events are append-only'); END;",
        )?;
        Ok(Self { db })
    }

    /// Random text that only readers of the database know. Created on first use, or `None` if
    /// there is none yet and the database cannot be written to.
    pub(crate) fn secret(&self) -> Result<Option<String>> {
        use rusqlite::ErrorCode::{CannotOpen, PermissionDenied, ReadOnly};
        match self.create_secret() {
            Err(error)
                if matches!(
                    error.sqlite_error_code(),
                    Some(CannotOpen | PermissionDenied | ReadOnly)
                ) =>
            {
                Ok(None)
            }
            secret => Ok(Some(secret?)),
        }
    }

    fn create_secret(&self) -> rusqlite::Result<String> {
        let read = || {
            self.db
                .query_row("SELECT value FROM secret", [], |row| row.get(0))
                .optional()
        };
        self.db.execute_batch(
            "CREATE TABLE IF NOT EXISTS secret(
              id INTEGER PRIMARY KEY CHECK(id=1), value TEXT NOT NULL);",
        )?;
        if let Some(secret) = read()? {
            return Ok(secret);
        }
        let new = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        // Another process may have been faster, and only one value may ever be used.
        self.db
            .execute("INSERT OR IGNORE INTO secret VALUES (1,?1)", [new])?;
        read()?.ok_or(rusqlite::Error::QueryReturnedNoRows)
    }

    /// Every stream, newest first.
    pub(crate) fn projects(&self) -> Result<Vec<String>> {
        // Timestamps have millisecond resolution, so insertion order breaks ties.
        let mut statement = self.db.prepare(
            "SELECT project_id FROM events GROUP BY project_id
             ORDER BY min(created_at) DESC, min(rowid) DESC",
        )?;
        let projects = statement.query_map([], |row| row.get(0))?;
        Ok(projects.collect::<rusqlite::Result<_>>()?)
    }

    pub fn load(&self, project: &str) -> Result<Vec<Event>> {
        records(&self.db, project)?
            .iter()
            .map(Record::event)
            .collect()
    }

    /// Loads the stream, lets `decide` choose new events and appends them atomically.
    pub fn execute(
        &self,
        project: &str,
        actor: &str,
        decide: impl FnOnce(&[Event]) -> Result<Vec<Event>>,
    ) -> Result<Vec<Event>> {
        let tx = Transaction::new_unchecked(&self.db, TransactionBehavior::Immediate)?;
        let existing = records(&tx, project)?;
        let history = existing
            .iter()
            .map(Record::event)
            .collect::<Result<Vec<_>>>()?;
        let events = decide(&history)?;
        let next = existing.last().map_or(1, |last| last.seq + 1);
        let mut prev_hash = existing.last().map_or(String::new(), |l| l.hash.clone());
        for (seq, event) in (next..).zip(&events) {
            let value = serde_json::to_value(event)?;
            let mut record = Record {
                project: project.to_owned(),
                seq,
                kind: value["kind"]
                    .as_str()
                    .context("Event without a kind")?
                    .to_owned(),
                version: VERSION,
                actor: actor.to_owned(),
                payload: value.to_string(),
                created_at: tx.query_row(
                    "SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now')",
                    [],
                    |row| row.get(0),
                )?,
                prev_hash,
                hash: String::new(),
            };
            record.hash = record.compute_hash();
            tx.execute(
                "INSERT INTO events VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
                params![
                    record.project,
                    record.seq,
                    record.kind,
                    record.version,
                    record.actor,
                    record.payload,
                    record.created_at,
                    record.prev_hash,
                    record.hash
                ],
            )?;
            prev_hash = record.hash;
        }
        tx.commit()?;
        Ok(events)
    }

    /// Checks the hash chain of one project and that every event can be read.
    pub fn verify(&self, project: &str) -> Result<()> {
        self.load(project)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::temp_dir;
    use rusqlite::params;

    fn created(question: &str) -> Vec<Event> {
        vec![Event::ProjectCreated {
            question: question.into(),
            fake: false,
        }]
    }

    fn store_with_event(path: &Path) -> EventStore {
        let store = EventStore::open(path).unwrap();
        store
            .execute("a", "director", |_| Ok(created("Q")))
            .unwrap();
        store
    }

    #[test]
    fn events_survive_reopen() {
        let path = temp_dir().join("db.sqlite");
        drop(store_with_event(&path));
        let store = EventStore::open(&path).unwrap();
        assert_eq!(store.load("a").unwrap(), created("Q"));
        store.verify("a").unwrap();
    }

    #[test]
    fn secret_is_random_and_permanent() {
        let path = temp_dir().join("db.sqlite");
        let secret = store_with_event(&path).secret().unwrap().unwrap();
        assert_eq!(secret.len(), 64);
        let again = EventStore::open(&path).unwrap().secret().unwrap();
        assert_eq!(again.as_ref(), Some(&secret));
        let other = store_with_event(&temp_dir().join("db.sqlite"));
        assert_ne!(other.secret().unwrap(), Some(secret));
    }

    #[test]
    fn streams_are_isolated() {
        let store = store_with_event(&temp_dir().join("db.sqlite"));
        store
            .execute("b", "director", |seen| {
                assert!(seen.is_empty());
                Ok(created("other"))
            })
            .unwrap();
        assert_eq!(store.load("a").unwrap(), created("Q"));
        assert_eq!(store.load("b").unwrap(), created("other"));
    }

    #[test]
    fn failed_decision_appends_nothing() {
        let store = store_with_event(&temp_dir().join("db.sqlite"));
        let result = store.execute("a", "director", |_| anyhow::bail!("no"));
        assert!(result.is_err());
        assert_eq!(store.load("a").unwrap().len(), 1);
    }

    #[test]
    fn update_and_delete_are_rejected() {
        let path = temp_dir().join("db.sqlite");
        store_with_event(&path);
        let db = Connection::open(&path).unwrap();
        assert!(db.execute("UPDATE events SET actor='x'", []).is_err());
        assert!(db.execute("DELETE FROM events", []).is_err());
    }

    #[test]
    fn tampering_is_detected() {
        let path = temp_dir().join("db.sqlite");
        let store = store_with_event(&path);
        let db = Connection::open(&path).unwrap();
        db.execute_batch(
            "DROP TRIGGER events_no_update;
             UPDATE events SET payload = replace(payload, '\"Q\"', '\"Z\"');",
        )
        .unwrap();
        let error = store.verify("a").unwrap_err().to_string();
        assert!(error.contains("seq 1"), "{error}");
    }

    #[test]
    fn legacy_database_is_refused() {
        let dir = temp_dir();
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("db.sqlite");
        Connection::open(&path)
            .unwrap()
            .execute_batch("CREATE TABLE projects(id TEXT PRIMARY KEY, question TEXT NOT NULL)")
            .unwrap();
        let before = std::fs::read(&path).unwrap();
        let error = EventStore::open(&path).err().unwrap().to_string();
        assert!(error.contains("v0.1"), "{error}");
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    #[cfg(unix)]
    #[test]
    fn database_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir();
        let path = dir.join("db.sqlite");
        store_with_event(&path);
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(&path), 0o600);
    }

    #[test]
    fn crash_during_commit_is_recovered() {
        let dir = temp_dir();
        let path = dir.join("db.sqlite");
        store_with_event(&path);
        // Copying the database and journal of an open, spilled transaction is what a kill leaves.
        let db = Connection::open(&path).unwrap();
        db.execute_batch("PRAGMA cache_size=1; BEGIN IMMEDIATE;")
            .unwrap();
        for seq in 2..200 {
            db.execute(
                "INSERT INTO events VALUES ('a',?1,'k',1,'x',?2,'t','p','h')",
                params![seq, "y".repeat(2000)],
            )
            .unwrap();
        }
        let crashed = dir.join("crashed.sqlite");
        std::fs::copy(&path, &crashed).unwrap();
        std::fs::copy(
            dir.join("db.sqlite-journal"),
            dir.join("crashed.sqlite-journal"),
        )
        .unwrap();
        let store = EventStore::open(&crashed).unwrap();
        assert_eq!(store.load("a").unwrap(), created("Q"));
    }

    #[test]
    fn broken_chain_blocks_reads_and_writes() {
        let path = temp_dir().join("db.sqlite");
        let store = store_with_event(&path);
        Connection::open(&path)
            .unwrap()
            .execute_batch(
                "DROP TRIGGER events_no_update;
                 UPDATE events SET actor = 'someone';",
            )
            .unwrap();
        assert!(store.load("a").is_err());
        let result = store.execute("a", "director", |_| Ok(created("again")));
        assert!(result.unwrap_err().to_string().contains("seq 1"));
    }
}
