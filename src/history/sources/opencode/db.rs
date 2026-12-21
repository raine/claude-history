//! OpenCode's database, read-only. Only the v2 tables are read, and their
//! columns are checked rather than trusted, since OpenCode migrates the
//! schema as it updates.

use rusqlite::{Connection, OpenFlags};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// How long a read waits for OpenCode's writes before the database counts
/// as busy.
const BUSY_TIMEOUT: Duration = Duration::from_millis(200);

/// A `session_v2` row.
#[derive(Clone, Debug, Default)]
pub struct Session {
    pub id: String,
    pub parent_id: Option<String>,
    pub directory: Option<PathBuf>,
    pub title: Option<String>,
    /// `{"id", "providerID"}` of the session's model.
    pub model: Option<String>,
    pub updated_ms: i64,
    /// Highest `session_message.seq`, which grows with every record.
    pub last_seq: i64,
}

/// A `session_message` row, with the `session_part` rows of an assistant
/// message whose content lives there.
#[derive(Clone, Debug, Default)]
pub struct Record {
    pub kind: String,
    pub created_ms: i64,
    pub data: String,
    pub parts: Vec<String>,
}

pub struct Db {
    connection: Connection,
    has_parts: bool,
}

impl Db {
    /// `Ok(None)` when the database has no `session_v2` and
    /// `session_message` tables with the columns read here.
    pub fn open(path: &Path) -> rusqlite::Result<Option<Self>> {
        let connection = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        connection.busy_timeout(BUSY_TIMEOUT)?;
        let has = |table: &str, columns: &[&str]| -> rusqlite::Result<bool> {
            let mut statement = connection.prepare("SELECT name FROM pragma_table_info(?1)")?;
            let present: Vec<String> = statement
                .query_map([table], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            Ok(columns
                .iter()
                .all(|column| present.iter().any(|name| name == column)))
        };
        let sessions = has(
            "session_v2",
            &[
                "id",
                "parent_id",
                "directory",
                "title",
                "model",
                "time_created",
                "time_updated",
            ],
        )?;
        let messages = has(
            "session_message",
            &["session_id", "type", "seq", "time_created", "data"],
        )?;
        if !sessions || !messages {
            return Ok(None);
        }
        let has_parts = has(
            "session_part",
            &["message_id", "session_id", "ordinal", "data"],
        )?;
        Ok(Some(Self {
            connection,
            has_parts,
        }))
    }

    /// Every session, or only `id`: one pass over `session_v2`, with each
    /// session's last record found through the `(session_id, seq)` index.
    pub fn sessions(&self, id: Option<&str>) -> rusqlite::Result<Vec<Session>> {
        let sql = format!(
            "SELECT s.id, s.parent_id, s.directory, s.title, s.model, s.time_updated,
                    (SELECT max(m.seq) FROM session_message m WHERE m.session_id = s.id)
             FROM session_v2 s{}",
            if id.is_some() { " WHERE s.id = ?1" } else { "" }
        );
        let mut statement = self.connection.prepare(&sql)?;
        let map = |row: &rusqlite::Row<'_>| {
            Ok(Session {
                id: row.get(0)?,
                parent_id: row.get(1)?,
                directory: row.get::<_, Option<String>>(2)?.map(PathBuf::from),
                title: row.get(3)?,
                model: row.get(4)?,
                updated_ms: row.get(5)?,
                last_seq: row.get::<_, Option<i64>>(6)?.unwrap_or(0),
            })
        };
        match id {
            Some(id) => statement.query_map([id], map)?.collect(),
            None => statement.query_map([], map)?.collect(),
        }
    }

    /// The records of session `id` in order.
    pub fn records(&self, id: &str) -> rusqlite::Result<Vec<Record>> {
        let mut parts: HashMap<String, Vec<String>> = HashMap::new();
        if self.has_parts {
            let mut statement = self.connection.prepare(
                "SELECT message_id, data FROM session_part
                 WHERE session_id = ?1 ORDER BY message_id, ordinal",
            )?;
            let mut rows = statement.query([id])?;
            while let Some(row) = rows.next()? {
                parts.entry(row.get(0)?).or_default().push(row.get(1)?);
            }
        }
        let mut statement = self.connection.prepare(
            "SELECT id, type, time_created, data FROM session_message
             WHERE session_id = ?1 ORDER BY seq",
        )?;
        statement
            .query_map([id], |row| {
                let message_id: String = row.get(0)?;
                Ok(Record {
                    parts: parts.remove(&message_id).unwrap_or_default(),
                    kind: row.get(1)?,
                    created_ms: row.get(2)?,
                    data: row.get(3)?,
                })
            })?
            .collect()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use rusqlite::Connection;
    use std::path::Path;

    /// The v2 tables as OpenCode creates them, trimmed to the columns read.
    const SCHEMA: &str = "
        CREATE TABLE session_v2 (
            id text PRIMARY KEY, project_id text NOT NULL, parent_id text,
            directory text NOT NULL, title text, model text,
            time_created integer NOT NULL, time_updated integer NOT NULL,
            time_archived integer);
        CREATE TABLE session_message (
            id text PRIMARY KEY, session_id text NOT NULL, type text NOT NULL,
            seq integer NOT NULL, time_created integer NOT NULL,
            time_updated integer NOT NULL, data text NOT NULL);
        CREATE UNIQUE INDEX session_message_session_seq_idx
            ON session_message (session_id, seq);
        CREATE TABLE session_part (
            message_id text NOT NULL, session_id text NOT NULL,
            ordinal integer NOT NULL, type text NOT NULL, call_id text,
            time_created integer NOT NULL, time_updated integer NOT NULL,
            data text NOT NULL, PRIMARY KEY (message_id, ordinal));";

    /// A session row: id, parent, directory, title, model, updated (ms).
    pub type SessionRow<'a> = (&'a str, Option<&'a str>, &'a str, Option<&'a str>, i64);
    /// A message row: session, type, seq, created (ms), data, parts.
    pub type MessageRow<'a> = (&'a str, &'a str, i64, i64, &'a str, &'a [&'a str]);

    pub fn create(path: &Path, sessions: &[SessionRow<'_>], messages: &[MessageRow<'_>]) {
        let connection = Connection::open(path).unwrap();
        connection.execute_batch(SCHEMA).unwrap();
        for (id, parent, directory, title, updated) in sessions {
            connection
                .execute(
                    "INSERT INTO session_v2 (id, project_id, parent_id, directory, title,
                         model, time_created, time_updated)
                     VALUES (?1, 'p', ?2, ?3, ?4, '{\"id\":\"m\"}', 1, ?5)",
                    rusqlite::params![id, parent, directory, title, updated],
                )
                .unwrap();
        }
        for (index, (session, kind, seq, created, data, parts)) in messages.iter().enumerate() {
            let message_id = format!("msg_{index}");
            connection
                .execute(
                    "INSERT INTO session_message VALUES (?1, ?2, ?3, ?4, ?5, ?5, ?6)",
                    rusqlite::params![message_id, session, kind, seq, created, data],
                )
                .unwrap();
            for (ordinal, part) in parts.iter().enumerate() {
                connection
                    .execute(
                        "INSERT INTO session_part VALUES (?1, ?2, ?3, 'x', NULL, 0, 0, ?4)",
                        rusqlite::params![message_id, session, ordinal as i64, part],
                    )
                    .unwrap();
            }
        }
    }
}
