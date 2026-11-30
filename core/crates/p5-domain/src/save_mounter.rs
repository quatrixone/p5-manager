//! The save mounter's own protocol. `save-mounter.elf` runs on the console
//! and mounts save data - the PS5's own and the PS4 saves of
//! backwards-compatible games - read/write under `/mnt/pfs/`, where FTP can
//! reach the files. It listens on TCP 9090 and speaks lines: a command, then
//! `OK [value]` or `ERR <reason>`, for some commands followed by a counted
//! list of lines or by raw bytes. The twin of
//! `backend/src/lib/saveMounter.js`.

use serde_json::{json, Value};

/// Where the payload listens.
pub const PORT: u16 = 9090;

/// What the payload answered to a command.
#[derive(Debug, PartialEq, Eq)]
pub enum Answer {
    /// `OK`, with the value it carried (empty when it carried none).
    Ok(String),
    /// `ERR <reason>`.
    Err(String),
}

/// Reads one answer line.
pub fn answer_of(line: &str) -> Result<String, String> {
    if let Some(reason) = line.strip_prefix("ERR ") {
        return Err(reason.to_string());
    }
    if line == "OK" {
        return Ok(String::new());
    }
    if let Some(value) = line.strip_prefix("OK ") {
        return Ok(value.to_string());
    }
    Err(format!("unexpected answer from the save mounter: {line}"))
}

/// A user, out of `GET_USERS`: an id in hex, then the name.
pub fn user_of(line: &str) -> Option<Value> {
    let (hex, name) = line.split_once(' ')?;
    let id = u64::from_str_radix(hex, 16).ok()?;
    Some(json!({ "id": id, "hex": hex, "name": name }))
}

/// How many fields one save record has.
pub const SAVE_FIELDS: usize = 5;

/// Appends a line to the records read so far: its own record, or the rest of
/// the last one when that is still short of its fields.
///
/// A save listing is one record a line - unless the game put a newline in the
/// text it shows with the save, and then the record goes on over the next
/// lines. Reading those as records of their own would turn the rest of the
/// answer into nonsense.
pub fn add_line(records: &mut Vec<String>, line: &str, fields: usize) {
    match records.last_mut() {
        Some(last) if last.split('\t').count() < fields => {
            last.push('\n');
            last.push_str(line);
        }
        _ => records.push(line.to_string()),
    }
}

/// Whether every record has been read: not just `count` of them, because the
/// last one may still be waiting for the rest of its fields - and leaving
/// those unread would make them the answer to the next command.
pub fn records_whole(records: &[String], count: usize, fields: usize) -> bool {
    if records.len() < count {
        return false;
    }
    match records.last() {
        None => count == 0,
        Some(last) => count == 0 || last.split('\t').count() >= fields,
    }
}

/// One save, out of a `SEARCH` record.
pub fn save_of(record: &str) -> Value {
    let mut fields = record.split('\t');
    let mut next = || fields.next().unwrap_or_default().to_string();
    let (dir, title, subtitle, detail, time) = (next(), next(), next(), next(), next());
    json!({
        "dir": dir,
        "title": title,
        "subtitle": subtitle,
        "detail": detail,
        "modified": time
            .parse::<i64>()
            .ok()
            .filter(|seconds| *seconds > 0)
            .map(crate::bundle::iso8601_of_unix),
    })
}

/// Whether a name may be a save's folder. The payload builds paths from it.
pub fn is_save_dir(name: &str) -> bool {
    (1..=31).contains(&name.len())
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.' || b == b'-')
}

/// A title id the mounter takes: four capitals and five digits.
pub fn is_title_id(id: &str) -> bool {
    crate::library::is_valid_title_id(id)
}

/// A console user, as the routes take it: up to eight hex digits.
pub fn is_user(value: &str) -> bool {
    (1..=8).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_is_a_value_or_a_reason() {
        assert_eq!(answer_of("OK").as_deref(), Ok(""));
        assert_eq!(answer_of("OK /mnt/pfs/save0").as_deref(), Ok("/mnt/pfs/save0"));
        assert_eq!(
            answer_of("ERR no such save").unwrap_err(),
            "no such save".to_string()
        );
        // Anything else is not an answer at all, and says so rather than
        // being read as a value.
        assert!(answer_of("hello").unwrap_err().contains("unexpected answer"));
        assert!(answer_of("").is_err());
    }

    #[test]
    fn a_user_line_is_an_id_and_a_name() {
        let user = user_of("1 Someone").expect("a user");
        assert_eq!(user["id"], json!(1));
        assert_eq!(user["hex"], json!("1"));
        assert_eq!(user["name"], json!("Someone"));
        // A name with a space in it is still one name.
        assert_eq!(
            user_of("1a2b3c4d A Long Name").unwrap()["name"],
            json!("A Long Name")
        );
        assert_eq!(user_of("1a2b3c4d A Long Name").unwrap()["id"], json!(439_041_101));
        assert!(user_of("nonsense").is_none());
        assert!(user_of("zz Someone").is_none());
    }

    #[test]
    fn a_save_record_that_runs_over_several_lines_is_joined_back_on() {
        let mut records = Vec::new();
        // One whole record.
        add_line(
            &mut records,
            "save0\tA Game\tChapter 1\t3h\t1700000000",
            SAVE_FIELDS,
        );
        assert_eq!(records.len(), 1);
        assert!(records_whole(&records, 1, SAVE_FIELDS));

        // A record whose subtitle holds a newline arrives over two lines.
        add_line(&mut records, "save1\tA Game\tChapter", SAVE_FIELDS);
        assert!(!records_whole(&records, 2, SAVE_FIELDS));
        add_line(&mut records, "2\t5h\t1700000001", SAVE_FIELDS);
        assert_eq!(records.len(), 2);
        assert!(records_whole(&records, 2, SAVE_FIELDS));
        assert_eq!(records[1], "save1\tA Game\tChapter\n2\t5h\t1700000001");

        // No records at all is whole at once.
        assert!(records_whole(&[], 0, SAVE_FIELDS));
    }

    #[test]
    fn a_save_record_becomes_what_the_page_lists() {
        let save = save_of("save0\tA Game\tChapter 1\t3h 20m\t1700000000");
        assert_eq!(save["dir"], json!("save0"));
        assert_eq!(save["title"], json!("A Game"));
        assert_eq!(save["subtitle"], json!("Chapter 1"));
        assert_eq!(save["detail"], json!("3h 20m"));
        assert_eq!(save["modified"], json!("2023-11-14T22:13:20Z"));
        // A save with no time, and a record with fields missing.
        assert_eq!(save_of("save0\tA Game\t\t\t0")["modified"], json!(null));
        assert_eq!(save_of("save0")["title"], json!(""));
    }

    #[test]
    fn what_the_payload_builds_a_path_from_is_checked_first() {
        assert!(is_save_dir("save0"));
        assert!(is_save_dir("my-save_1.bak"));
        assert!(!is_save_dir(""));
        assert!(!is_save_dir(".hidden"));
        assert!(!is_save_dir("../../etc/passwd"));
        assert!(!is_save_dir("has space"));
        assert!(!is_save_dir(&"a".repeat(32)));

        assert!(is_title_id("CUSA12345"));
        assert!(is_title_id("PPSA01234"));
        assert!(!is_title_id("cusa12345"));

        assert!(is_user("1"));
        assert!(is_user("1a2b3c4d"));
        assert!(!is_user(""));
        assert!(!is_user("123456789"));
        assert!(!is_user("../1"));
    }
}
