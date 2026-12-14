use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Mutex;

pub struct DbStore {
    _path: PathBuf,
    conn: Mutex<Connection>,
}

impl DbStore {
    pub fn open(path: impl Into<PathBuf>) -> anyhow::Result<Self> {
        let path = path.into();
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let conn = Connection::open(&path)?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE IF NOT EXISTS entries (
               key TEXT PRIMARY KEY,
               value TEXT NOT NULL,
               updated_at TEXT NOT NULL DEFAULT (datetime('now'))
             );",
        )?;
        Ok(Self {
            _path: path,
            conn: Mutex::new(conn),
        })
    }

    pub fn get(&self, key: &str) -> anyhow::Result<Option<Value>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("db lock poisoned"))?;
        let raw: Option<String> = conn
            .query_row(
                "SELECT value FROM entries WHERE key = ?1",
                params![key],
                |row| row.get(0),
            )
            .optional()?;
        match raw {
            Some(s) => Ok(Some(serde_json::from_str(&s)?)),
            None => Ok(None),
        }
    }

    pub fn set(&self, key: &str, value: &Value) -> anyhow::Result<Option<Value>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("db lock poisoned"))?;
        let old = {
            let raw: Option<String> = conn
                .query_row(
                    "SELECT value FROM entries WHERE key = ?1",
                    params![key],
                    |row| row.get(0),
                )
                .optional()?;
            match raw {
                Some(s) => Some(serde_json::from_str(&s)?),
                None => None,
            }
        };
        let value_str = serde_json::to_string(value)?;
        conn.execute(
            "INSERT INTO entries(key, value, updated_at) VALUES(?1, ?2, datetime('now'))
             ON CONFLICT(key) DO UPDATE SET value=excluded.value, updated_at=datetime('now')",
            params![key, value_str],
        )?;
        Ok(old)
    }

    pub fn list_by_prefix(&self, prefix: &str) -> anyhow::Result<Vec<(String, Value)>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("db lock poisoned"))?;
        let like = format!("{}%", prefix.replace('%', r"\%").replace('_', r"\_"));
        let mut stmt = conn
            .prepare(r"SELECT key, value FROM entries WHERE key LIKE ?1 ESCAPE '\' ORDER BY key")?;
        let rows = stmt.query_map(params![like], |row| {
            let key: String = row.get(0)?;
            let value: String = row.get(1)?;
            Ok((key, value))
        })?;
        let mut out = Vec::new();
        for r in rows {
            let (k, v) = r?;
            out.push((k, serde_json::from_str(&v)?));
        }
        Ok(out)
    }

    pub fn ensure_keys(&self, keys: &[String]) -> anyhow::Result<()> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("db lock poisoned"))?;
        let tx = conn.transaction()?;
        {
            let mut stmt =
                tx.prepare("INSERT OR IGNORE INTO entries(key, value) VALUES(?1, 'null')")?;
            for key in keys {
                stmt.execute(params![key])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn list_keys(&self, prefix: Option<&str>) -> anyhow::Result<Vec<String>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("db lock poisoned"))?;
        let mut out = Vec::new();
        if let Some(prefix) = prefix {
            let like = format!("{}%", prefix.replace('%', "\\%").replace('_', "\\_"));
            let mut stmt =
                conn.prepare("SELECT key FROM entries WHERE key LIKE ?1 ESCAPE '\\' ORDER BY key")?;
            let rows = stmt.query_map(params![like], |row| row.get(0))?;
            for r in rows {
                out.push(r?);
            }
        } else {
            let mut stmt = conn.prepare("SELECT key FROM entries ORDER BY key")?;
            let rows = stmt.query_map([], |row| row.get(0))?;
            for r in rows {
                out.push(r?);
            }
        }
        Ok(out)
    }
}
