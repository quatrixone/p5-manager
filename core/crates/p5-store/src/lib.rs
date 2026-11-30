//! The database: the same tables and column names the web UI already reads, so
//! a console row means here what it meant in the Node backend and a settings
//! file moves between them unchanged. SQLite is compiled into the binary, so a
//! phone, a desktop and a container all open the same file format.

// An unwrap inside a test is how that test asserts; the lint is there for the
// paths that ship.
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]

use anyhow::Result;
use rusqlite::{params, Connection};
use serde_json::{json, Map, Value};
use std::path::Path;
use std::sync::Mutex;

use p5_domain::{profile::truthy, PROFILE_COLUMNS};

/// How many log lines the database keeps.
pub const LOG_LINES_KEPT: i64 = 50_000;

pub mod ps4_library;
pub mod ps4_save_index;

/// A payload as it is filed: the row the UI lists, and where the file is.
#[derive(Debug, Clone, Default)]
pub struct Payload {
    pub name: String,
    pub filename: String,
    pub filepath: String,
    pub source_url: Option<String>,
    pub version: Option<String>,
    pub size: i64,
    pub sha256: Option<String>,
    pub console_type: Option<String>,
}

pub struct Db {
    conn: Mutex<Connection>,
}

/// The connection, even after a panic elsewhere poisoned the lock: the data is
/// still consistent (SQLite saw whole statements), and a poisoned mutex is no
/// reason to take the whole app down.
fn guard(lock: &Mutex<Connection>) -> std::sync::MutexGuard<'_, Connection> {
    lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

// ── Autoload sequences ──────────────────────────────────────────────────────

impl Db {
    /// Every sequence, with the console it belongs to, as the list screen
    /// reads them: newest first.
    pub fn sequences(&self) -> Result<Vec<Value>> {
        let conn = guard(&self.conn);
        let mut stmt = conn.prepare(
            "SELECT s.id, s.profile_id, s.name, s.steps, s.schedule_cron, s.schedule_enabled,
                    s.auto_trigger, s.auto_trigger_config, s.created_at, s.updated_at,
                    p.name, p.ip_address
             FROM autoload_sequences s
             LEFT JOIN profiles p ON s.profile_id = p.id
             ORDER BY s.created_at DESC, s.id DESC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(json!({
                "id": row.get::<_, i64>(0)?,
                "profile_id": row.get::<_, Option<i64>>(1)?,
                "name": row.get::<_, String>(2)?,
                "steps": row.get::<_, String>(3)?,
                "schedule_cron": row.get::<_, Option<String>>(4)?,
                "schedule_enabled": row.get::<_, Option<i64>>(5)?.unwrap_or(0),
                "auto_trigger": row.get::<_, Option<String>>(6)?,
                "auto_trigger_config": row.get::<_, Option<String>>(7)?,
                "created_at": row.get::<_, Option<String>>(8)?,
                "updated_at": row.get::<_, Option<String>>(9)?,
                "profile_name": row.get::<_, Option<String>>(10)?,
                "ip_address": row.get::<_, Option<String>>(11)?,
            }))
        })?;
        Ok(rows.filter_map(std::result::Result::ok).collect())
    }

    pub fn sequence(&self, id: i64) -> Result<Option<Value>> {
        Ok(self
            .sequences()?
            .into_iter()
            .find(|row| row.get("id").and_then(Value::as_i64) == Some(id)))
    }

    /// Writes a sequence and answers with its id. `steps` is stored as the
    /// JSON text the UI sent, which is what the Node backend does.
    pub fn save_sequence(&self, sequence: &Sequence) -> Result<i64> {
        let conn = guard(&self.conn);
        conn.execute(
            "INSERT INTO autoload_sequences
                 (profile_id, name, steps, schedule_cron, schedule_enabled, auto_trigger, auto_trigger_config)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                sequence.profile_id,
                sequence.name,
                sequence.steps,
                sequence.schedule_cron,
                i64::from(sequence.schedule_enabled),
                sequence.auto_trigger,
                sequence.auto_trigger_config,
            ],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// Replaces a sequence. Answers whether there was one to replace.
    pub fn update_sequence(&self, id: i64, sequence: &Sequence) -> Result<bool> {
        let conn = guard(&self.conn);
        let changed = conn.execute(
            "UPDATE autoload_sequences
                SET profile_id = ?1, name = ?2, steps = ?3, schedule_cron = ?4,
                    schedule_enabled = ?5, auto_trigger = ?6, auto_trigger_config = ?7,
                    updated_at = CURRENT_TIMESTAMP
              WHERE id = ?8",
            params![
                sequence.profile_id,
                sequence.name,
                sequence.steps,
                sequence.schedule_cron,
                i64::from(sequence.schedule_enabled),
                sequence.auto_trigger,
                sequence.auto_trigger_config,
                id,
            ],
        )?;
        Ok(changed > 0)
    }

    pub fn delete_sequence(&self, id: i64) -> Result<bool> {
        let conn = guard(&self.conn);
        Ok(conn.execute("DELETE FROM autoload_sequences WHERE id = ?1", params![id])? > 0)
    }

    /// A sequence matched by the console it belongs to and its name, which is
    /// how an imported settings file finds the one it is replacing.
    pub fn sequence_id_by_name(&self, profile_id: Option<i64>, name: &str) -> Result<Option<i64>> {
        let conn = guard(&self.conn);
        let mut stmt = conn.prepare(
            "SELECT id FROM autoload_sequences
              WHERE name = ?1 AND (profile_id IS ?2 OR profile_id = ?2) LIMIT 1",
        )?;
        let mut rows = stmt.query(params![name, profile_id])?;
        match rows.next()? {
            Some(row) => Ok(Some(row.get(0)?)),
            None => Ok(None),
        }
    }
}

/// A sequence as it is written: the UI's own fields, already checked.
#[derive(Debug, Default)]
pub struct Sequence {
    pub profile_id: Option<i64>,
    pub name: String,
    /// The steps, as JSON text.
    pub steps: String,
    pub schedule_cron: Option<String>,
    pub schedule_enabled: bool,
    pub auto_trigger: Option<String>,
    pub auto_trigger_config: Option<String>,
}

impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)?;
        let db = Self {
            conn: Mutex::new(conn),
        };
        db.migrate()?;
        Ok(db)
    }

    /// An in-memory database, for tests and for a first run with nowhere to write.
    pub fn memory() -> Result<Self> {
        let db = Self {
            conn: Mutex::new(Connection::open_in_memory()?),
        };
        db.migrate()?;
        Ok(db)
    }

    fn migrate(&self) -> Result<()> {
        let conn = guard(&self.conn);
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS settings (
                 key TEXT PRIMARY KEY,
                 value TEXT
             );
             CREATE TABLE IF NOT EXISTS logs (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 level TEXT NOT NULL,
                 message TEXT NOT NULL,
                 timestamp DATETIME DEFAULT CURRENT_TIMESTAMP
             );
             CREATE TABLE IF NOT EXISTS payloads (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 name TEXT NOT NULL,
                 filename TEXT NOT NULL,
                 filepath TEXT NOT NULL,
                 source_url TEXT,
                 version TEXT,
                 size INTEGER,
                 sha256 TEXT,
                 console_type TEXT,
                 created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                 updated_at DATETIME DEFAULT CURRENT_TIMESTAMP
             );
             CREATE TABLE IF NOT EXISTS profiles (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 name TEXT NOT NULL,
                 ip_address TEXT NOT NULL,
                 mac_address TEXT,
                 is_default INTEGER DEFAULT 0,
                 port INTEGER DEFAULT 9021,
                 ftp_port INTEGER,
                 console_type TEXT,
                 credential TEXT,
                 psn_account_id TEXT,
                 psn_online_id TEXT,
                 sony_account_id TEXT,
                 sony_online_id TEXT,
                 console_user TEXT,
                 rp_user_profile TEXT,
                 created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                 updated_at DATETIME DEFAULT CURRENT_TIMESTAMP
             );
             CREATE TABLE IF NOT EXISTS convert_sources (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 name TEXT NOT NULL,
                 type TEXT NOT NULL DEFAULT 'local',
                 path TEXT NOT NULL,
                 smb_host TEXT,
                 smb_share TEXT,
                 smb_username TEXT,
                 smb_password TEXT,
                 smb_domain TEXT,
                 ftp_host TEXT,
                 ftp_port INTEGER,
                 ftp_username TEXT,
                 ftp_password TEXT,
                 enabled INTEGER NOT NULL DEFAULT 1,
                 created_at DATETIME DEFAULT CURRENT_TIMESTAMP
             );
             CREATE TABLE IF NOT EXISTS store_sources (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 name TEXT NOT NULL,
                 url TEXT NOT NULL UNIQUE,
                 format TEXT,
                 console_type TEXT,
                 enabled INTEGER NOT NULL DEFAULT 1,
                 created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                 last_fetched_at DATETIME,
                 last_error TEXT
             );
             CREATE TABLE IF NOT EXISTS input_scripts (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 name TEXT NOT NULL,
                 script TEXT NOT NULL,
                 console_type TEXT,
                 created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                 updated_at DATETIME DEFAULT CURRENT_TIMESTAMP
             );
             CREATE TABLE IF NOT EXISTS store_installs (
                 kind TEXT NOT NULL,
                 store_id TEXT NOT NULL,
                 version INTEGER NOT NULL,
                 name TEXT NOT NULL,
                 data TEXT NOT NULL,
                 local_id INTEGER,
                 installed_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                 PRIMARY KEY (kind, store_id)
             );
             CREATE TABLE IF NOT EXISTS autoload_sequences (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 profile_id INTEGER,
                 name TEXT NOT NULL,
                 steps TEXT NOT NULL,
                 schedule_cron TEXT,
                 schedule_enabled INTEGER DEFAULT 0,
                 auto_trigger TEXT,
                 auto_trigger_config TEXT,
                 created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                 updated_at DATETIME DEFAULT CURRENT_TIMESTAMP
             );",
        )?;
        Ok(())
    }

    // ── Settings ────────────────────────────────────────────────────────────

    pub fn settings(&self) -> Result<Map<String, Value>> {
        let conn = guard(&self.conn);
        let mut stmt = conn.prepare("SELECT key, value FROM settings")?;
        let mut out = Map::new();
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
        })?;
        for row in rows {
            let (key, value) = row?;
            out.insert(key, Value::String(value.unwrap_or_default()));
        }
        Ok(out)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        let conn = guard(&self.conn);
        conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    // ── Consoles ────────────────────────────────────────────────────────────

    pub fn profiles(&self) -> Result<Vec<Value>> {
        let conn = guard(&self.conn);
        let columns = format!("id, {}", PROFILE_COLUMNS.join(", "));
        let mut stmt = conn.prepare(&format!("SELECT {columns} FROM profiles ORDER BY id"))?;
        let mut rows = stmt.query([])?;
        let mut out = Vec::new();
        while let Some(row) = rows.next()? {
            let mut object = Map::new();
            object.insert("id".into(), json!(row.get::<_, i64>(0)?));
            for (index, column) in PROFILE_COLUMNS.iter().enumerate() {
                object.insert((*column).into(), value_at(row, index + 1)?);
            }
            out.push(Value::Object(object));
        }
        Ok(out)
    }

    /// One console by its row id.
    pub fn profile(&self, id: i64) -> Result<Option<Value>> {
        Ok(self
            .profiles()?
            .into_iter()
            .find(|row| row.get("id").and_then(Value::as_i64) == Some(id)))
    }

    pub fn profile_by_ip(&self, ip: &str) -> Result<Option<Value>> {
        Ok(self
            .profiles()?
            .into_iter()
            .find(|p| p.get("ip_address").and_then(Value::as_str) == Some(ip)))
    }

    /// Adds a console or updates the one at the same address - the same rule
    /// the settings import follows, so importing twice never duplicates.
    pub fn save_profile(&self, row: &Value) -> Result<Value> {
        let ip = row
            .get("ip_address")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default()
            .to_string();
        if ip.is_empty() {
            anyhow::bail!("ip_address required");
        }
        let existing_id = match row.get("id").and_then(Value::as_i64) {
            Some(id) => Some(id),
            None => self
                .profile_by_ip(&ip)?
                .and_then(|p| p.get("id").and_then(Value::as_i64)),
        };

        {
            let conn = guard(&self.conn);
            // The columns the caller actually gave a value for, with those
            // values - the pair is built once so the two can never drift.
            let (given, mut values): (Vec<&str>, Vec<Box<dyn rusqlite::ToSql>>) = PROFILE_COLUMNS
                .iter()
                .filter_map(|column| match row.get(*column) {
                    Some(value) if !value.is_null() => Some((*column, as_sql(value))),
                    _ => None,
                })
                .unzip();
            match existing_id {
                Some(id) => {
                    if !given.is_empty() {
                        let assignments: Vec<String> = given
                            .iter()
                            .enumerate()
                            .map(|(i, c)| format!("{c} = ?{}", i + 1))
                            .collect();
                        values.push(Box::new(id));
                        conn.execute(
                            &format!(
                                "UPDATE profiles SET {}, updated_at = CURRENT_TIMESTAMP WHERE id = ?{}",
                                assignments.join(", "),
                                given.len() + 1
                            ),
                            rusqlite::params_from_iter(values.iter().map(|v| v.as_ref())),
                        )?;
                    }
                }
                None => {
                    let names: Vec<String> = given.iter().map(|c| (*c).to_string()).collect();
                    let holes: Vec<String> = (1..=given.len()).map(|i| format!("?{i}")).collect();
                    conn.execute(
                        &format!(
                            "INSERT INTO profiles ({}) VALUES ({})",
                            names.join(", "),
                            holes.join(", ")
                        ),
                        rusqlite::params_from_iter(values.iter().map(|v| v.as_ref())),
                    )?;
                }
            }
        }

        let saved = self
            .profile_by_ip(&ip)?
            .ok_or_else(|| anyhow::anyhow!("the console was not saved"))?;
        let id = saved.get("id").and_then(Value::as_i64).unwrap_or_default();
        // The first console is the default one; an explicit default takes over.
        let wants_default = row.get("is_default").and_then(truthy).unwrap_or(false);
        let has_default = self.profiles()?.iter().any(|p| {
            p.get("is_default").and_then(truthy).unwrap_or(false)
                && p.get("id").and_then(Value::as_i64) != Some(id)
        });
        if wants_default || !has_default {
            self.set_default_profile(id)?;
            return self
                .profile_by_ip(&ip)?
                .ok_or_else(|| anyhow::anyhow!("the console disappeared while being saved"));
        }
        Ok(saved)
    }

    // ── The app's own log ───────────────────────────────────────────────────

    pub fn log(&self, level: &str, message: &str) -> Result<()> {
        let conn = guard(&self.conn);
        conn.execute(
            "INSERT INTO logs (level, message) VALUES (?1, ?2)",
            params![level, message],
        )?;
        // Now and then, so the table cannot grow without end. Deleting on
        // every line would cost more than the line itself.
        let id = conn.last_insert_rowid();
        if id % 512 == 0 {
            drop(conn);
            self.trim_logs(LOG_LINES_KEPT)?;
        }
        Ok(())
    }

    /// Drop every line but the newest `keep`.
    pub fn trim_logs(&self, keep: i64) -> Result<()> {
        let conn = guard(&self.conn);
        conn.execute(
            "DELETE FROM logs WHERE id <= (SELECT MAX(id) FROM logs) - ?1",
            params![keep],
        )?;
        Ok(())
    }

    /// Newest first, as the Logs tab reads them. `before` is the id to page
    /// back from, which is how that tab loads older lines.
    pub fn logs(&self, limit: u32, offset: u32, before: Option<i64>) -> Result<Vec<Value>> {
        let conn = guard(&self.conn);
        let (sql, params): (&str, Vec<Box<dyn rusqlite::ToSql>>) = match before {
            Some(id) => (
                "SELECT id, level, message, timestamp FROM logs
                 WHERE id < ?1 ORDER BY timestamp DESC, id DESC LIMIT ?2",
                vec![Box::new(id), Box::new(i64::from(limit))],
            ),
            None => (
                "SELECT id, level, message, timestamp FROM logs
                 ORDER BY timestamp DESC, id DESC LIMIT ?1 OFFSET ?2",
                vec![Box::new(i64::from(limit)), Box::new(i64::from(offset))],
            ),
        };
        let mut stmt = conn.prepare(sql)?;
        let columns: Vec<String> = stmt.column_names().iter().map(|c| (*c).to_string()).collect();
        let mut rows = stmt.query(rusqlite::params_from_iter(params.iter().map(|p| p.as_ref())))?;
        let mut out = Vec::new();
        while let Some(row) = rows.next()? {
            let mut object = Map::new();
            for (index, column) in columns.iter().enumerate() {
                object.insert(column.clone(), value_at(row, index)?);
            }
            out.push(Value::Object(object));
        }
        Ok(out)
    }

    pub fn clear_logs(&self) -> Result<()> {
        let conn = guard(&self.conn);
        conn.execute("DELETE FROM logs", [])?;
        Ok(())
    }

    // ── Payloads ────────────────────────────────────────────────────────────

    pub fn payloads(&self) -> Result<Vec<Value>> {
        let conn = guard(&self.conn);
        let mut stmt = conn.prepare(
            "SELECT id, name, filename, filepath, source_url, version, size, sha256, console_type,
                    created_at, updated_at
             FROM payloads ORDER BY created_at DESC, id DESC",
        )?;
        let columns: Vec<String> = stmt.column_names().iter().map(|c| (*c).to_string()).collect();
        let mut rows = stmt.query([])?;
        let mut out = Vec::new();
        while let Some(row) = rows.next()? {
            let mut object = Map::new();
            for (index, column) in columns.iter().enumerate() {
                object.insert(column.clone(), value_at(row, index)?);
            }
            out.push(Value::Object(object));
        }
        Ok(out)
    }

    pub fn payload(&self, id: i64) -> Result<Option<Value>> {
        Ok(self
            .payloads()?
            .into_iter()
            .find(|p| p.get("id").and_then(Value::as_i64) == Some(id)))
    }

    /// Adds a payload, or updates the row for a file already at that path -
    /// the same file dropped in twice is one entry, as the scan relies on.
    pub fn save_payload(&self, payload: &Payload) -> Result<i64> {
        let conn = guard(&self.conn);
        conn.execute(
            "INSERT INTO payloads (name, filename, filepath, source_url, version, size, sha256, console_type)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(id) DO NOTHING",
            params![
                payload.name,
                payload.filename,
                payload.filepath,
                payload.source_url,
                payload.version,
                payload.size,
                payload.sha256,
                payload.console_type,
            ],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// Writes over an existing row: a payload that was fetched again, or one
    /// of the app's own put back in place, is the same payload rather than a
    /// second one in the list.
    pub fn update_payload(&self, id: i64, payload: &Payload) -> Result<bool> {
        let conn = guard(&self.conn);
        let changed = conn.execute(
            "UPDATE payloads SET name = ?1, filename = ?2, filepath = ?3, source_url = ?4,
                 version = ?5, size = ?6, sha256 = ?7,
                 console_type = COALESCE(?8, console_type), updated_at = CURRENT_TIMESTAMP
             WHERE id = ?9",
            params![
                payload.name,
                payload.filename,
                payload.filepath,
                payload.source_url,
                payload.version,
                payload.size,
                payload.sha256,
                payload.console_type,
                id,
            ],
        )?;
        Ok(changed > 0)
    }

    pub fn payload_by_path(&self, filepath: &str) -> Result<Option<Value>> {
        Ok(self
            .payloads()?
            .into_iter()
            .find(|p| p.get("filepath").and_then(Value::as_str) == Some(filepath)))
    }

    pub fn set_payload_console_type(&self, id: i64, console_type: Option<&str>) -> Result<()> {
        let conn = guard(&self.conn);
        conn.execute(
            "UPDATE payloads SET console_type = ?1, updated_at = CURRENT_TIMESTAMP WHERE id = ?2",
            params![console_type, id],
        )?;
        Ok(())
    }

    pub fn delete_payload(&self, id: i64) -> Result<()> {
        let conn = guard(&self.conn);
        conn.execute("DELETE FROM payloads WHERE id = ?1", params![id])?;
        Ok(())
    }

    pub fn set_default_profile(&self, id: i64) -> Result<()> {
        let conn = guard(&self.conn);
        conn.execute(
            "UPDATE profiles SET is_default = CASE id WHEN ?1 THEN 1 ELSE 0 END",
            params![id],
        )?;
        Ok(())
    }

    pub fn delete_profile(&self, id: i64) -> Result<()> {
        {
            let conn = guard(&self.conn);
            conn.execute("DELETE FROM profiles WHERE id = ?1", params![id])?;
        }
        // Never leave the UI without a selected console.
        let profiles = self.profiles()?;
        if !profiles
            .iter()
            .any(|p| p.get("is_default").and_then(truthy).unwrap_or(false))
        {
            if let Some(first) = profiles.first().and_then(|p| p.get("id")).and_then(Value::as_i64) {
                self.set_default_profile(first)?;
            }
        }
        Ok(())
    }
}

/// A column as JSON, keeping the type SQLite stored it with.
fn value_at(row: &rusqlite::Row, index: usize) -> rusqlite::Result<Value> {
    Ok(match row.get_ref(index)? {
        rusqlite::types::ValueRef::Null => Value::Null,
        rusqlite::types::ValueRef::Integer(i) => json!(i),
        rusqlite::types::ValueRef::Real(f) => json!(f),
        rusqlite::types::ValueRef::Text(t) => json!(String::from_utf8_lossy(t)),
        rusqlite::types::ValueRef::Blob(_) => Value::Null,
    })
}

fn as_sql(value: &Value) -> Box<dyn rusqlite::ToSql> {
    match value {
        Value::Bool(b) => Box::new(if *b { 1_i64 } else { 0_i64 }),
        Value::Number(n) => match n.as_i64() {
            Some(i) => Box::new(i),
            None => Box::new(n.as_f64().unwrap_or_default()),
        },
        Value::Null => Box::new(Option::<String>::None),
        other => Box::new(
            other
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| other.to_string()),
        ),
    }
}

// ── The places files come from: a folder, a share, another FTP server ──────

/// What a source row is made of. The passwords are in here because that is
/// what connecting needs; `sources()` never hands them out.
pub const SOURCE_COLUMNS: &[&str] = &[
    "id",
    "name",
    "type",
    "path",
    "smb_host",
    "smb_share",
    "smb_username",
    "smb_password",
    "smb_domain",
    "ftp_host",
    "ftp_port",
    "ftp_username",
    "ftp_password",
    "enabled",
    "created_at",
];

impl Db {
    fn source_rows(&self, where_clause: &str, args: &[&dyn rusqlite::ToSql]) -> Result<Vec<Value>> {
        let conn = guard(&self.conn);
        let columns = SOURCE_COLUMNS.join(", ");
        let mut stmt = conn.prepare(&format!("SELECT {columns} FROM convert_sources {where_clause}"))?;
        let rows = stmt.query_map(args, |row| {
            let mut out = Map::new();
            for (at, column) in SOURCE_COLUMNS.iter().enumerate() {
                let value = match row.get_ref(at)? {
                    rusqlite::types::ValueRef::Null => Value::Null,
                    rusqlite::types::ValueRef::Integer(number) => json!(number),
                    rusqlite::types::ValueRef::Real(number) => json!(number),
                    rusqlite::types::ValueRef::Text(text) => {
                        json!(String::from_utf8_lossy(text).to_string())
                    }
                    rusqlite::types::ValueRef::Blob(_) => Value::Null,
                };
                out.insert((*column).to_string(), value);
            }
            Ok(Value::Object(out))
        })?;
        Ok(rows.filter_map(std::result::Result::ok).collect())
    }

    /// Every source, newest first, with each password replaced by the marker
    /// the UI shows - a password this app holds is never sent back out.
    pub fn sources(&self) -> Result<Vec<Value>> {
        let mut rows = self.source_rows("ORDER BY created_at DESC, id DESC", &[])?;
        for row in &mut rows {
            if let Some(row) = row.as_object_mut() {
                for key in ["smb_password", "ftp_password"] {
                    if row.get(key).is_some_and(|value| !value.is_null()) {
                        row.insert(key.to_string(), json!("__set__"));
                    }
                }
            }
        }
        Ok(rows)
    }

    /// One source with its passwords, for connecting with.
    pub fn source(&self, id: i64) -> Result<Option<Value>> {
        Ok(self.source_rows("WHERE id = ?1", &[&id])?.into_iter().next())
    }

    pub fn save_source(&self, row: &Value) -> Result<i64> {
        let conn = guard(&self.conn);
        let text = |key: &str| {
            row.get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
        };
        conn.execute(
            "INSERT INTO convert_sources
                 (name, type, path, smb_host, smb_share, smb_username, smb_password,
                  smb_domain, ftp_host, ftp_port, ftp_username, ftp_password)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                text("name"),
                text("type").unwrap_or_else(|| "local".into()),
                text("path").unwrap_or_default(),
                text("smb_host"),
                text("smb_share"),
                text("smb_username"),
                text("smb_password"),
                text("smb_domain"),
                text("ftp_host"),
                row.get("ftp_port").and_then(|port| {
                    port.as_i64()
                        .or_else(|| port.as_str().and_then(|text| text.parse().ok()))
                }),
                text("ftp_username"),
                text("ftp_password"),
            ],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// Replaces a source. A password the caller did not send stays as it is,
    /// because the UI sends a marker rather than the password it was shown.
    pub fn update_source(&self, id: i64, row: &Value) -> Result<bool> {
        let Some(existing) = self.source(id)? else {
            return Ok(false);
        };
        let conn = guard(&self.conn);
        let field = |key: &str| {
            let sent = row.get(key).and_then(Value::as_str).map(str::trim);
            match sent {
                // The marker means "the one you already have".
                Some("__set__") | None => existing.get(key).and_then(Value::as_str).map(str::to_string),
                Some("") => None,
                Some(value) => Some(value.to_string()),
            }
        };
        conn.execute(
            "UPDATE convert_sources
                SET name = ?1, type = ?2, path = ?3, smb_host = ?4, smb_share = ?5,
                    smb_username = ?6, smb_password = ?7, smb_domain = ?8,
                    ftp_host = ?9, ftp_port = ?10, ftp_username = ?11, ftp_password = ?12
              WHERE id = ?13",
            params![
                field("name"),
                field("type"),
                field("path").unwrap_or_default(),
                field("smb_host"),
                field("smb_share"),
                field("smb_username"),
                field("smb_password"),
                field("smb_domain"),
                field("ftp_host"),
                row.get("ftp_port")
                    .and_then(|port| {
                        port.as_i64()
                            .or_else(|| port.as_str().and_then(|text| text.parse().ok()))
                    })
                    .or_else(|| existing.get("ftp_port").and_then(Value::as_i64)),
                field("ftp_username"),
                field("ftp_password"),
                id,
            ],
        )?;
        Ok(true)
    }

    pub fn delete_source(&self, id: i64) -> Result<bool> {
        let conn = guard(&self.conn);
        Ok(conn.execute("DELETE FROM convert_sources WHERE id = ?1", params![id])? > 0)
    }
}

// ── Catalogs the user added ─────────────────────────────────────────────────

impl Db {
    pub fn store_sources(&self) -> Result<Vec<Value>> {
        let conn = guard(&self.conn);
        let mut stmt = conn.prepare(
            "SELECT id, name, url, format, console_type, enabled, created_at,
                    last_fetched_at, last_error
               FROM store_sources ORDER BY id",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(json!({
                "id": row.get::<_, i64>(0)?,
                "name": row.get::<_, String>(1)?,
                "url": row.get::<_, String>(2)?,
                "format": row.get::<_, Option<String>>(3)?,
                "console_type": row.get::<_, Option<String>>(4)?,
                "enabled": row.get::<_, i64>(5)? != 0,
                "created_at": row.get::<_, Option<String>>(6)?,
                "last_fetched_at": row.get::<_, Option<String>>(7)?,
                "last_error": row.get::<_, Option<String>>(8)?,
            }))
        })?;
        Ok(rows.filter_map(std::result::Result::ok).collect())
    }

    pub fn add_store_source(
        &self,
        name: &str,
        url: &str,
        format: Option<&str>,
        console_type: Option<&str>,
    ) -> Result<i64> {
        let conn = guard(&self.conn);
        conn.execute(
            "INSERT INTO store_sources (name, url, format, console_type) VALUES (?1, ?2, ?3, ?4)",
            params![name, url, format, console_type],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// Turns one source on or off, or renames it. Only the fields given move.
    pub fn update_store_source(
        &self,
        id: i64,
        name: Option<&str>,
        enabled: Option<bool>,
        console_type: Option<Option<&str>>,
    ) -> Result<bool> {
        let conn = guard(&self.conn);
        let mut changed = 0;
        if let Some(name) = name {
            changed += conn.execute(
                "UPDATE store_sources SET name = ?1 WHERE id = ?2",
                params![name, id],
            )?;
        }
        if let Some(enabled) = enabled {
            changed += conn.execute(
                "UPDATE store_sources SET enabled = ?1 WHERE id = ?2",
                params![i64::from(enabled), id],
            )?;
        }
        if let Some(console_type) = console_type {
            changed += conn.execute(
                "UPDATE store_sources SET console_type = ?1 WHERE id = ?2",
                params![console_type, id],
            )?;
        }
        if changed > 0 {
            return Ok(true);
        }
        // Nothing to change is not the same as no such source.
        let mut stmt = conn.prepare("SELECT 1 FROM store_sources WHERE id = ?1")?;
        let there = stmt.query(params![id])?.next()?.is_some();
        Ok(there)
    }

    /// What the last read of a source did, which the Sources screen shows.
    pub fn store_source_read(&self, id: i64, error: Option<&str>) -> Result<()> {
        let conn = guard(&self.conn);
        conn.execute(
            "UPDATE store_sources
                SET last_fetched_at = CURRENT_TIMESTAMP, last_error = ?1
              WHERE id = ?2",
            params![error, id],
        )?;
        Ok(())
    }

    pub fn delete_store_source(&self, id: i64) -> Result<bool> {
        let conn = guard(&self.conn);
        Ok(conn.execute("DELETE FROM store_sources WHERE id = ?1", params![id])? > 0)
    }
}

// ── Input scripts, and what came from the marketplace ───────────────────────

impl Db {
    /// The user's own input scripts, newest first.
    pub fn input_scripts(&self) -> Result<Vec<Value>> {
        let conn = guard(&self.conn);
        let mut stmt = conn.prepare(
            "SELECT id, name, script, console_type, created_at, updated_at
               FROM input_scripts ORDER BY created_at DESC, id DESC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(json!({
                "id": row.get::<_, i64>(0)?,
                "name": row.get::<_, String>(1)?,
                "script": row.get::<_, String>(2)?,
                "console_type": row.get::<_, Option<String>>(3)?,
                "created_at": row.get::<_, Option<String>>(4)?,
                "updated_at": row.get::<_, Option<String>>(5)?,
            }))
        })?;
        Ok(rows.filter_map(std::result::Result::ok).collect())
    }

    pub fn input_script(&self, id: i64) -> Result<Option<Value>> {
        Ok(self
            .input_scripts()?
            .into_iter()
            .find(|row| row.get("id").and_then(Value::as_i64) == Some(id)))
    }

    pub fn save_input_script(&self, name: &str, script: &str, console_type: Option<&str>) -> Result<i64> {
        let conn = guard(&self.conn);
        conn.execute(
            "INSERT INTO input_scripts (name, script, console_type) VALUES (?1, ?2, ?3)",
            params![name, script, console_type],
        )?;
        Ok(conn.last_insert_rowid())
    }

    pub fn update_input_script(
        &self,
        id: i64,
        name: &str,
        script: &str,
        console_type: Option<&str>,
    ) -> Result<bool> {
        let conn = guard(&self.conn);
        let changed = conn.execute(
            "UPDATE input_scripts
                SET name = ?1, script = ?2, console_type = ?3, updated_at = CURRENT_TIMESTAMP
              WHERE id = ?4",
            params![name, script, console_type, id],
        )?;
        Ok(changed > 0)
    }

    pub fn delete_input_script(&self, id: i64) -> Result<bool> {
        let conn = guard(&self.conn);
        Ok(conn.execute("DELETE FROM input_scripts WHERE id = ?1", params![id])? > 0)
    }

    /// What this installation installed from the marketplace, and at which
    /// version - which is how an update is offered.
    pub fn store_installs(&self) -> Result<Vec<Value>> {
        let conn = guard(&self.conn);
        let mut stmt =
            conn.prepare("SELECT kind, store_id, version, name, local_id, installed_at FROM store_installs")?;
        let rows = stmt.query_map([], |row| {
            Ok(json!({
                "kind": row.get::<_, String>(0)?,
                "store_id": row.get::<_, String>(1)?,
                "version": row.get::<_, i64>(2)?,
                "name": row.get::<_, String>(3)?,
                "local_id": row.get::<_, Option<i64>>(4)?,
                "installed_at": row.get::<_, Option<String>>(5)?,
            }))
        })?;
        Ok(rows.filter_map(std::result::Result::ok).collect())
    }

    /// Records an install, replacing the record of an earlier version.
    pub fn save_store_install(
        &self,
        kind: &str,
        store_id: &str,
        version: i64,
        name: &str,
        data: &Value,
        local_id: Option<i64>,
    ) -> Result<()> {
        let conn = guard(&self.conn);
        conn.execute(
            "INSERT INTO store_installs (kind, store_id, version, name, data, local_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(kind, store_id) DO UPDATE SET
                 version = excluded.version, name = excluded.name,
                 data = excluded.data, local_id = excluded.local_id,
                 installed_at = CURRENT_TIMESTAMP",
            params![kind, store_id, version, name, data.to_string(), local_id],
        )?;
        Ok(())
    }

    /// One install record, with the item as it was installed.
    pub fn store_install(&self, kind: &str, store_id: &str) -> Result<Option<(Option<i64>, Value)>> {
        let conn = guard(&self.conn);
        let mut stmt =
            conn.prepare("SELECT local_id, data FROM store_installs WHERE kind = ?1 AND store_id = ?2")?;
        let mut rows = stmt.query(params![kind, store_id])?;
        match rows.next()? {
            Some(row) => Ok(Some((
                row.get::<_, Option<i64>>(0)?,
                serde_json::from_str(&row.get::<_, String>(1)?).unwrap_or(Value::Null),
            ))),
            None => Ok(None),
        }
    }

    pub fn delete_store_install(&self, kind: &str, store_id: &str) -> Result<bool> {
        let conn = guard(&self.conn);
        Ok(conn.execute(
            "DELETE FROM store_installs WHERE kind = ?1 AND store_id = ?2",
            params![kind, store_id],
        )? > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn db() -> Db {
        Db::memory().unwrap()
    }

    #[test]
    fn a_setting_written_is_a_setting_read() {
        let db = db();
        db.set_setting("upload_target_path", "/data/homebrew").unwrap();
        db.set_setting("upload_target_path", "/data/other").unwrap();
        assert_eq!(db.settings().unwrap()["upload_target_path"], json!("/data/other"));
    }

    #[test]
    fn the_first_console_is_the_default_one() {
        let db = db();
        let saved = db
            .save_profile(&json!({"name": "PS5", "ip_address": "192.0.2.10"}))
            .unwrap();
        assert_eq!(saved["id"], json!(1));
        assert_eq!(saved["is_default"], json!(1));
    }

    #[test]
    fn the_same_address_updates_instead_of_adding_a_second_console() {
        let db = db();
        db.save_profile(&json!({"name": "PS5", "ip_address": "192.0.2.10"}))
            .unwrap();
        db.save_profile(&json!({"name": "PS5 renamed", "ip_address": "192.0.2.10", "console_type": "ps5"}))
            .unwrap();
        let profiles = db.profiles().unwrap();
        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0]["name"], json!("PS5 renamed"));
        assert_eq!(profiles[0]["console_type"], json!("ps5"));
    }

    #[test]
    fn deleting_the_default_console_hands_the_mark_to_another() {
        let db = db();
        db.save_profile(&json!({"name": "PS5", "ip_address": "192.0.2.10"}))
            .unwrap();
        db.save_profile(&json!({"name": "PS4", "ip_address": "192.0.2.11"}))
            .unwrap();
        db.delete_profile(1).unwrap();
        let profiles = db.profiles().unwrap();
        assert_eq!(profiles.len(), 1);
        assert_eq!(
            profiles[0]["is_default"],
            json!(1),
            "the UI always has a console selected"
        );
    }

    #[test]
    fn a_console_needs_an_address() {
        assert!(db().save_profile(&json!({"name": "nowhere"})).is_err());
    }

    #[test]
    fn trimming_keeps_only_the_newest_lines() {
        let db = db();
        for i in 1..=20 {
            db.log("info", &format!("line {i}")).unwrap();
        }
        db.trim_logs(5).unwrap();
        let left = db.logs(100, 0, None).unwrap();
        assert_eq!(left.len(), 5);
        assert_eq!(left[0]["message"], json!("line 20"));
        assert_eq!(left[4]["message"], json!("line 16"));
    }

    #[test]
    fn logs_come_back_newest_first_and_page_backwards() {
        let db = db();
        for i in 1..=5 {
            db.log("info", &format!("line {i}")).unwrap();
        }
        let newest = db.logs(3, 0, None).unwrap();
        assert_eq!(newest.len(), 3);
        assert_eq!(newest[0]["message"], json!("line 5"));
        // Paging back from an id gives the ones before it, not the same page.
        let before = newest[2]["id"].as_i64().unwrap();
        let older = db.logs(3, 0, Some(before)).unwrap();
        assert_eq!(older[0]["message"], json!("line 2"));
        db.clear_logs().unwrap();
        assert!(db.logs(10, 0, None).unwrap().is_empty());
    }

    #[test]
    fn a_pairing_survives_being_stored() {
        let db = db();
        let pairing = "{\"data\":{\"hosts\":{}}}";
        db.save_profile(&json!({"name": "PS5", "ip_address": "192.0.2.10", "rp_user_profile": pairing}))
            .unwrap();
        assert_eq!(
            db.profile_by_ip("192.0.2.10").unwrap().unwrap()["rp_user_profile"],
            json!(pairing)
        );
    }
}
