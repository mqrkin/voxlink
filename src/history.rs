use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};

use crate::error::VoxError;

pub const DEFAULT_MAX_ENTRIES: usize = 500;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewEntry {
    pub text: String,
    pub language: String,
    pub provider: String,
    pub model: String,
    pub duration_ms: u64,
    pub latency_ms: u64,
    pub git_repo: Option<String>,
    pub git_branch: Option<String>,
    pub created_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub id: i64,
    pub created_at: i64,
    pub text: String,
    pub language: String,
    pub provider: String,
    pub model: String,
    pub duration_ms: u64,
    pub latency_ms: u64,
    pub git_repo: Option<String>,
    pub git_branch: Option<String>,
}

pub struct HistoryStore {
    conn: Connection,
    max_entries: usize,
}

impl HistoryStore {
    pub fn default_path() -> PathBuf {
        if let Ok(xdg) = std::env::var("XDG_DATA_HOME")
            && !xdg.trim().is_empty()
        {
            return PathBuf::from(xdg).join("voxlink").join("history.db");
        }
        dirs::data_local_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("voxlink")
            .join("history.db")
    }

    pub fn open(path: &Path) -> Result<Self, VoxError> {
        Self::open_with_max_entries(path, DEFAULT_MAX_ENTRIES)
    }

    pub fn open_with_max_entries(path: &Path, max_entries: usize) -> Result<Self, VoxError> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)?;
            fs::set_permissions(parent, fs::Permissions::from_mode(0o700))?;
        }

        let conn = Connection::open(path)?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             CREATE TABLE IF NOT EXISTS dictations (
                 id          INTEGER PRIMARY KEY AUTOINCREMENT,
                 created_at  INTEGER NOT NULL,
                 text        TEXT    NOT NULL,
                 language    TEXT    NOT NULL,
                 provider    TEXT    NOT NULL,
                 model       TEXT    NOT NULL,
                 duration_ms INTEGER NOT NULL,
                 latency_ms  INTEGER NOT NULL,
                 git_repo    TEXT,
                 git_branch  TEXT
             );
             CREATE INDEX IF NOT EXISTS idx_dictations_created_at
                 ON dictations (created_at DESC, id DESC);",
        )?;

        Ok(Self { conn, max_entries })
    }

    pub fn set_max_entries(&mut self, max_entries: usize) {
        self.max_entries = max_entries;
    }

    pub fn insert(&self, entry: &NewEntry) -> Result<i64, VoxError> {
        let created_at = entry.created_at.unwrap_or_else(now_epoch_ms);
        self.conn.execute(
            "INSERT INTO dictations (
                created_at, text, language, provider, model, duration_ms, latency_ms, git_repo, git_branch
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                created_at,
                entry.text,
                entry.language,
                entry.provider,
                entry.model,
                entry.duration_ms as i64,
                entry.latency_ms as i64,
                entry.git_repo,
                entry.git_branch,
            ],
        )?;
        let id = self.conn.last_insert_rowid();

        if self.max_entries > 0 {
            self.conn.execute(
                "DELETE FROM dictations
                 WHERE id NOT IN (
                     SELECT id FROM dictations ORDER BY id DESC LIMIT ?1
                 )",
                params![self.max_entries as i64],
            )?;
        }

        Ok(id)
    }

    pub fn list(&self, query: Option<&str>, limit: usize) -> Result<Vec<HistoryEntry>, VoxError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let query = query.map(str::trim).filter(|q| !q.is_empty());

        let mut rows_out = Vec::new();
        if let Some(q) = query {
            // SQLite LIKE is ASCII-only; stream newest-first and match Unicode case-insensitively.
            let needle = q.to_lowercase();
            let mut stmt = self.conn.prepare(
                "SELECT id, created_at, text, language, provider, model, duration_ms, latency_ms, git_repo, git_branch
                 FROM dictations
                 ORDER BY id DESC",
            )?;
            let mapped = stmt.query_map([], row_to_entry)?;
            for row in mapped {
                let entry = row?;
                let matches = entry.text.to_lowercase().contains(&needle)
                    || entry
                        .git_repo
                        .as_deref()
                        .is_some_and(|r| r.to_lowercase().contains(&needle))
                    || entry
                        .git_branch
                        .as_deref()
                        .is_some_and(|b| b.to_lowercase().contains(&needle));
                if matches {
                    rows_out.push(entry);
                    if rows_out.len() >= limit {
                        break;
                    }
                }
            }
        } else {
            let mut stmt = self.conn.prepare(
                "SELECT id, created_at, text, language, provider, model, duration_ms, latency_ms, git_repo, git_branch
                 FROM dictations
                 ORDER BY id DESC
                 LIMIT ?1",
            )?;
            let mapped = stmt.query_map(params![limit as i64], row_to_entry)?;
            for row in mapped {
                rows_out.push(row?);
            }
        }

        Ok(rows_out)
    }

    pub fn delete(&self, id: i64) -> Result<bool, VoxError> {
        let affected = self
            .conn
            .execute("DELETE FROM dictations WHERE id = ?1", params![id])?;
        Ok(affected > 0)
    }

    pub fn clear(&self) -> Result<usize, VoxError> {
        let affected = self.conn.execute("DELETE FROM dictations", [])?;
        Ok(affected)
    }

    pub fn count(&self) -> Result<usize, VoxError> {
        let count: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM dictations", [], |row| row.get(0))?;
        Ok(count.max(0) as usize)
    }
}

fn row_to_entry(row: &rusqlite::Row<'_>) -> rusqlite::Result<HistoryEntry> {
    Ok(HistoryEntry {
        id: row.get(0)?,
        created_at: row.get(1)?,
        text: row.get(2)?,
        language: row.get(3)?,
        provider: row.get(4)?,
        model: row.get(5)?,
        duration_ms: row.get::<_, i64>(6)?.max(0) as u64,
        latency_ms: row.get::<_, i64>(7)?.max(0) as u64,
        git_repo: row.get(8)?,
        git_branch: row.get(9)?,
    })
}

fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}
