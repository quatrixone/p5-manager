//! A PS4's own app database. The console keeps its home-screen app list in
//! `app.db` (SQLite, with one browse table per console user), so reading what
//! is installed means reading that file - never writing it. The twin of
//! `backend/src/lib/ps4Library.js`.

use anyhow::Result;
use p5_domain::library::is_valid_title_id;
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;

/// The installed titles in a copy of `app.db`, by title id, named where the
/// console named them. Opened read-only: this is the console's file.
pub fn read(file: &Path) -> Result<Vec<Value>> {
    let db = Connection::open_with_flags(file, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut games: BTreeMap<String, String> = BTreeMap::new();

    let tables: Vec<String> = db
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name LIKE 'tbl_appbrowse_%'")?
        .query_map([], |row| row.get::<_, String>(0))?
        .filter_map(Result::ok)
        .filter(|name| {
            name.strip_prefix("tbl_appbrowse_")
                .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
        })
        .collect();

    for table in tables {
        // The name came from sqlite_master and matched the pattern above, so
        // there is nothing in it to quote around; it is quoted all the same.
        let query = format!("SELECT titleId, titleName FROM \"{table}\"");
        let mut statement = db.prepare(&query)?;
        let rows = statement.query_map([], |row| {
            Ok((row.get::<_, Option<String>>(0)?, row.get::<_, Option<String>>(1)?))
        })?;
        for (id, name) in rows.filter_map(Result::ok) {
            let id = id.unwrap_or_default().to_uppercase();
            if !is_valid_title_id(&id) {
                continue;
            }
            let name = name.unwrap_or_default().trim().to_string();
            // A title with no name in this user's table may have one in
            // another's, so a name never loses to an empty one.
            let slot = games.entry(id).or_default();
            if slot.is_empty() {
                *slot = name;
            }
        }
    }

    // Some titles have a row in appinfo but are in no account's browse table.
    // Their readable name is there under the TITLE key.
    if let Ok(mut statement) = db.prepare("SELECT titleId, val FROM tbl_appinfo WHERE key = 'TITLE'") {
        let rows = statement.query_map([], |row| {
            Ok((row.get::<_, Option<String>>(0)?, row.get::<_, Option<String>>(1)?))
        });
        if let Ok(rows) = rows {
            for (id, name) in rows.filter_map(Result::ok) {
                let id = id.unwrap_or_default().to_uppercase();
                if is_valid_title_id(&id) && !games.contains_key(&id) {
                    games.insert(id, name.unwrap_or_default().trim().to_string());
                }
            }
        }
    }

    let mut out: Vec<(String, String)> = games.into_iter().collect();
    // As the console shows them: by name, and by id for the unnamed.
    out.sort_by(|a, b| {
        let key = |(id, name): &(String, String)| {
            if name.is_empty() {
                id.clone()
            } else {
                name.clone()
            }
        };
        key(a).to_lowercase().cmp(&key(b).to_lowercase())
    });
    Ok(out
        .into_iter()
        .map(|(id, name)| json!({ "title_id": id, "title_name": name }))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A directory of this test's own, as the API tests do it.
    fn temp_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("p5store-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn app_db(dir: &Path) -> std::path::PathBuf {
        let file = dir.join("app.db");
        let db = Connection::open(&file).unwrap();
        db.execute_batch(
            "CREATE TABLE tbl_appbrowse_0 (titleId TEXT, titleName TEXT);
             CREATE TABLE tbl_appbrowse_1 (titleId TEXT, titleName TEXT);
             CREATE TABLE tbl_appinfo (titleId TEXT, key TEXT, val TEXT);
             CREATE TABLE tbl_other (titleId TEXT, titleName TEXT);
             INSERT INTO tbl_appbrowse_0 VALUES ('CUSA12345', 'Bloodborne');
             INSERT INTO tbl_appbrowse_0 VALUES ('cusa00001', 'Lowercase id');
             INSERT INTO tbl_appbrowse_0 VALUES ('nonsense', 'Not a title');
             INSERT INTO tbl_appbrowse_1 VALUES ('CUSA99999', '');
             INSERT INTO tbl_appbrowse_1 VALUES ('CUSA12345', 'Bloodborne');
             INSERT INTO tbl_appinfo VALUES ('CUSA55555', 'TITLE', 'Only In Appinfo');
             INSERT INTO tbl_appinfo VALUES ('CUSA12345', 'TITLE', 'Something Else');
             INSERT INTO tbl_other VALUES ('CUSA77777', 'Wrong table');",
        )
        .unwrap();
        file
    }

    #[test]
    fn every_users_browse_table_is_read_and_merged_by_title() {
        let dir = temp_dir("app-db");
        let games = read(&app_db(&dir)).unwrap();
        let ids: Vec<&str> = games
            .iter()
            .map(|g| g["title_id"].as_str().unwrap_or_default())
            .collect();
        // Sorted by name; the unnamed one sorts under its id. A lowercase id
        // is the same title, a table that is not a browse table is not read,
        // and a browse name wins over the appinfo one.
        assert_eq!(ids, vec!["CUSA12345", "CUSA99999", "CUSA00001", "CUSA55555"]);
        assert_eq!(games[0]["title_name"], json!("Bloodborne"));
        assert_eq!(games[1]["title_name"], json!(""));
        assert_eq!(games[3]["title_name"], json!("Only In Appinfo"));
    }

    #[test]
    fn a_file_that_is_not_an_app_db_is_an_error_not_a_panic() {
        let dir = temp_dir("not-a-db");
        let file = dir.join("app.db");
        std::fs::write(&file, b"not a database").unwrap();
        assert!(read(&file).is_err());
    }
}
