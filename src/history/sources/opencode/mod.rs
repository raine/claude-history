//! OpenCode: sessions kept in one SQLite database
//! (`$XDG_DATA_HOME/opencode/opencode.db`, else
//! `~/.local/share/opencode/opencode.db`), read-only from its v2 tables.
//!
//! The instance root is the database file. A session's own artifact is the
//! virtual path `<db>/<session id>`, so every session has a path of its own
//! under the root and its native id is that path's last component.
//! OpenCode's CLI acts on sessions by id.

mod db;
mod decode;

use crate::error::{AppError, Result};
use crate::history::actions::{Capabilities, Launch, Launcher, Resume, Target};
use crate::history::adapter::{Adapter, Completeness, Discovery, Located, Stamp};
use crate::history::model::{ConversationKey, Event, SourceInstance, SourceKind, Transcript};
use db::{Db, Session};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// The adapter of an OpenCode database.
pub struct OpenCodeAdapter {
    instance: SourceInstance,
}

impl OpenCodeAdapter {
    pub fn new(db: PathBuf) -> Self {
        Self {
            instance: SourceInstance {
                kind: SourceKind::OpenCode,
                root: db,
            },
        }
    }

    fn db(&self) -> &Path {
        &self.instance.root
    }

    /// The database, `None` when there is none to read sessions from.
    fn open(&self) -> Result<Option<Db>> {
        if !self.db().is_file() {
            return Ok(None);
        }
        Db::open(self.db()).map_err(sqlite_error)
    }

    fn located(&self, session: Session, scan_started: SystemTime) -> Located {
        let modified =
            UNIX_EPOCH.checked_add(Duration::from_millis(session.updated_ms.max(0) as u64));
        let size = session.last_seq.max(0) as u64;
        Located {
            key: ConversationKey {
                instance: self.instance.clone(),
                native_id: session.id.clone(),
            },
            path: self.db().join(&session.id),
            size,
            modified,
            // Every session shares the database's inode; the path is its
            // identity.
            file_id: None,
            stamp: Stamp::of(size, modified, scan_started),
            native: None,
        }
    }
}

/// `$XDG_DATA_HOME/opencode/opencode.db`, else under `~/.local/share`, as
/// OpenCode resolves it on every platform.
pub fn db_from_env() -> Option<PathBuf> {
    let data = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| home::home_dir().map(|home| home.join(".local/share")))?;
    Some(data.join("opencode").join("opencode.db"))
}

fn sqlite_error(error: rusqlite::Error) -> AppError {
    AppError::Io(std::io::Error::other(format!(
        "OpenCode database unavailable: {error}"
    )))
}

/// The session id of the virtual path `<db>/<session id>`.
fn session_id_of(path: &Path) -> Result<String> {
    path.file_name()
        .and_then(|name| name.to_str())
        .filter(|name| name.starts_with("ses_"))
        .map(str::to_owned)
        .ok_or_else(|| {
            AppError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("not an OpenCode session: {}", path.display()),
            ))
        })
}

impl Adapter for OpenCodeAdapter {
    fn instance(&self) -> &SourceInstance {
        &self.instance
    }

    fn native_id_of(&self, path: &Path) -> Option<String> {
        (path.parent() == Some(self.db()))
            .then(|| session_id_of(path).ok())
            .flatten()
    }

    fn discover(&self, scan_started: SystemTime) -> Discovery {
        let sessions = match self.open().and_then(|db| match db {
            None => Ok(Vec::new()),
            Some(db) => db.sessions(None).map_err(sqlite_error),
        }) {
            Ok(sessions) => sessions,
            Err(_) => {
                return Discovery {
                    found: Vec::new(),
                    completeness: Completeness::Degraded,
                };
            }
        };
        Discovery {
            found: sessions
                .into_iter()
                .map(|session| self.located(session, scan_started))
                .collect(),
            completeness: Completeness::Complete,
        }
    }

    fn resolve(&self, native_id: &str, scan_started: SystemTime) -> Result<Located> {
        let session = self
            .open()?
            .map(|db| db.sessions(Some(native_id)).map_err(sqlite_error))
            .transpose()?
            .and_then(|sessions| sessions.into_iter().next())
            .ok_or_else(|| {
                AppError::Io(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    format!("no OpenCode session {native_id}"),
                ))
            })?;
        Ok(self.located(session, scan_started))
    }

    fn decode_into(
        &self,
        located: &Located,
        events: &mut dyn FnMut(Event),
    ) -> Result<Option<Transcript>> {
        let Some(db) = self.open()? else {
            return Ok(None);
        };
        let id = &located.key.native_id;
        let Some(session) = db
            .sessions(Some(id))
            .map_err(sqlite_error)?
            .into_iter()
            .next()
        else {
            return Ok(None);
        };
        let records = db.records(id).map_err(sqlite_error)?;
        Ok(Some(decode::decode(
            located.key.clone(),
            located.path.clone(),
            &session,
            records,
            events,
        )))
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            resume: true,
            fork: false,
            delete: true,
            rename: false,
        }
    }

    /// `opencode -s <session id>` in the session's directory.
    fn resume(&self, target: Target<'_>, fork: bool, launch: &Launch) -> Result<Resume> {
        if fork {
            return Err(unsupported("forked"));
        }
        let id = session_id_of(target.path)?;
        let mut command = launch.launcher.command();
        command.args(&launch.default_args);
        command.args(["-s", &id]);
        if let Some(project) = target.project.filter(|project| project.is_dir()) {
            command.current_dir(project);
        }
        Ok(Resume {
            copy: None,
            command,
        })
    }

    /// `opencode session delete <session id>`.
    fn delete(&self, path: &Path, launcher: &Launcher) -> Result<()> {
        let id = session_id_of(path)?;
        launcher.check(SourceKind::OpenCode)?;
        let output = launcher
            .command()
            .args(["session", "delete", &id])
            .stdin(std::process::Stdio::null())
            .output()
            .map_err(AppError::Io)?;
        if output.status.success() {
            return Ok(());
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        Err(AppError::Io(std::io::Error::other(format!(
            "opencode session delete failed ({}): {}",
            output.status,
            stderr.trim()
        ))))
    }

    fn rename(&self, _path: &Path, _title: &str) -> Result<()> {
        Err(unsupported("renamed"))
    }
}

fn unsupported(done: &str) -> AppError {
    AppError::Io(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        format!("OpenCode sessions cannot be {done} from here"),
    ))
}

#[cfg(test)]
mod tests;
