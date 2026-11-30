//! The console's own index of PS4 saves. Putting the files under
//! `/user/home/<user>/savedata/<title>/` is not enough: the console keeps
//! what PS4 saves it has in a SQLite file of its own, and what is not a row
//! in there does not exist as far as the console is concerned - not in Saved
//! Data (PS4), and not to a game offering to import a PS4 save.
//!
//! The file is read, changed and written back over FTP, which is safe enough
//! in the moment right after a save was made: the console only touches it
//! when a save is made or deleted. MacheteSVG (GPL-3.0), where this was
//! found, does the same from a homebrew app on the console. The twin of
//! `backend/src/lib/ps5SaveIndex.js`.

use anyhow::Result;
use rusqlite::Connection;
use serde_json::Value;
use std::path::Path;

/// Writes one save's row into a copy of the index, in place. Answers the row
/// as it was written.
///
/// The account id is a 64-bit number the console signs its saves with, and it
/// is copied from a row the console wrote itself - inside SQL, so it never
/// has to be read out and put back.
pub fn write_row(file: &Path, row: &[(&str, Value)]) -> Result<Value> {
    let db = Connection::open(file)?;
    let title = value_of(row, "title_id");
    let dir = value_of(row, "dir_name");

    db.execute(
        "DELETE FROM savedata WHERE title_id = ?1 AND dir_name = ?2",
        rusqlite::params![title, dir],
    )?;
    let columns: Vec<&str> = row.iter().map(|(name, _)| *name).collect();
    let places: Vec<String> = (1..=columns.len()).map(|at| format!("?{at}")).collect();
    let statement = format!(
        "INSERT INTO savedata ({}) VALUES ({})",
        columns.join(", "),
        places.join(", ")
    );
    let values: Vec<Box<dyn rusqlite::ToSql>> = row
        .iter()
        .map(|(_, value)| -> Box<dyn rusqlite::ToSql> {
            match value {
                Value::Number(number) => match number.as_i64() {
                    Some(number) => Box::new(number),
                    None => Box::new(number.as_f64().unwrap_or(0.0)),
                },
                Value::String(text) => Box::new(text.clone()),
                Value::Bool(yes) => Box::new(i64::from(*yes)),
                _ => Box::new(Option::<String>::None),
            }
        })
        .collect();
    let bound: Vec<&dyn rusqlite::ToSql> = values.iter().map(std::convert::AsRef::as_ref).collect();
    db.execute(&statement, bound.as_slice())?;

    // The account id, from a row the console wrote: too large to read out and
    // put back without losing it, so SQL moves it.
    db.execute(
        "UPDATE savedata SET account_id = COALESCE((SELECT account_id FROM savedata
             WHERE account_id IS NOT NULL AND typeof(account_id) = 'integer'
               AND NOT (title_id = ?1 AND dir_name = ?2) LIMIT 1), account_id)
           WHERE title_id = ?1 AND dir_name = ?2",
        rusqlite::params![title, dir],
    )?;
    db.close().map_err(|(_, e)| e)?;

    let mut out = serde_json::Map::new();
    for (name, value) in row {
        out.insert((*name).to_string(), value.clone());
    }
    Ok(Value::Object(out))
}

/// A user id the console already uses, out of its own index - the one to file
/// a new save under.
pub fn existing_user(file: &Path) -> Option<i64> {
    let db = Connection::open(file).ok()?;
    let mut statement = db
        .prepare("SELECT user_id FROM savedata WHERE user_id IS NOT NULL LIMIT 1")
        .ok()?;
    let mut rows = statement.query([]).ok()?;
    rows.next().ok()?.and_then(|row| row.get(0).ok())
}

fn value_of(row: &[(&str, Value)], key: &str) -> String {
    row.iter()
        .find(|(name, _)| *name == key)
        .and_then(|(_, value)| value.as_str())
        .unwrap_or_default()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// An index the way the console's looks: the one table, and a row it
    /// wrote itself with the account id this app cannot compute.
    fn index(dir: &Path) -> std::path::PathBuf {
        let file = dir.join("savedata.db");
        let db = Connection::open(&file).unwrap();
        db.execute_batch(
            "CREATE TABLE savedata (
                 title_id TEXT, dir_name TEXT, main_title TEXT, sub_title TEXT,
                 detail TEXT, tmp_dir_name TEXT, is_broken INTEGER, user_param INTEGER,
                 blocks INTEGER, free_blocks INTEGER, size_kib INTEGER, mtime TEXT,
                 fake_broken INTEGER, account_id INTEGER, user_id INTEGER,
                 faked_owner INTEGER, cloud_icon_url TEXT, cloud_revision INTEGER,
                 game_title_id TEXT, account_id_in_usb_path TEXT
             );
             INSERT INTO savedata (title_id, dir_name, main_title, account_id, user_id)
                 VALUES ('CUSA00001', 'save0', 'A Game Of Mine', 1234605616436508552, 396692674);",
        )
        .unwrap();
        file
    }

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("p5store-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn row(title: &str, dir: &str) -> Vec<(&'static str, Value)> {
        let sfo = serde_json::Map::new();
        p5_domain::sfo::save_row(title, dir, 0, 0, &sfo, 396_692_674, "2026-11-25T00:00:00.00Z")
    }

    #[test]
    fn a_new_save_becomes_a_row_with_the_consoles_own_account_id() {
        let dir = temp_dir("save-index");
        let file = index(&dir);
        let written = write_row(&file, &row("CUSA12345", "save1")).expect("a row");
        assert_eq!(written["title_id"], json!("CUSA12345"));

        let db = Connection::open(&file).unwrap();
        let (account, user, main): (i64, i64, String) = db
            .query_row(
                "SELECT account_id, user_id, main_title FROM savedata
                  WHERE title_id = 'CUSA12345' AND dir_name = 'save1'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        // Taken from the console's own row, not from anything this app made.
        assert_eq!(account, 1_234_605_616_436_508_552);
        assert_eq!(user, 396_692_674);
        assert_eq!(main, "Saved Data");
        // The console's own row is untouched.
        let still: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM savedata WHERE dir_name = 'save0'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(still, 1);
    }

    #[test]
    fn writing_the_same_save_again_replaces_its_row_rather_than_adding_one() {
        let dir = temp_dir("save-index-again");
        let file = index(&dir);
        write_row(&file, &row("CUSA12345", "save1")).unwrap();
        write_row(&file, &row("CUSA12345", "save1")).unwrap();
        let db = Connection::open(&file).unwrap();
        let rows: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM savedata WHERE title_id = 'CUSA12345'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(rows, 1);
    }

    #[test]
    fn the_user_the_console_files_saves_under_is_read_from_its_own_index() {
        let dir = temp_dir("save-index-user");
        let file = index(&dir);
        assert_eq!(existing_user(&file), Some(396_692_674));
        // Anything that is not an index answers nothing rather than failing.
        let not_a_db = dir.join("nope.db");
        std::fs::write(&not_a_db, b"not a database").unwrap();
        assert_eq!(existing_user(&not_a_db), None);
        assert!(write_row(&not_a_db, &row("CUSA1", "save0")).is_err());
    }
}
