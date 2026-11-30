//! Exporting a PS4's own save, decrypted, without anyone touching the
//! console. `save-mounter-ps4.bin` is sent to GoldHEN's BinLoader and reads
//! one command line from a file on the console:
//!
//! ```text
//!   MOUNT <user id hex> <title id> <save name>   mounts, then prints
//!                                                "Mount point: <path>"
//!   UMOUNT                                       prints "Unmounted"
//! ```
//!
//! It copies the save image to a file of its own, unseals the key through
//! `/dev/pfsmgr` and mounts that copy, so the console's own save is never
//! touched. What comes out is plain files - the same thing Apollo Save Tool's
//! "export decrypted save files" produces, without the manual run.
//!
//! Everything the payload says comes back through its log file over FTP,
//! because GoldHEN closes the BinLoader socket without saying anything. The
//! twin of `backend/src/lib/ps4SaveExport.js`.

use serde_json::{json, Value};

pub const PAYLOAD: &str = "save-mounter-ps4.bin";
/// Where the payload reads its command, and writes what it did.
pub const COMMAND_FILE: &str = "/data/.p5manager-save-ps4";
pub const LOG_FILE: &str = "/data/.p5manager-save-ps4.log";

/// GoldHEN's BinLoader, and the port older builds used.
pub const BINLOADER_PORTS: &[u16] = &[9090, 9020];

/// A PS4 console user: up to eight hex digits.
pub fn is_user(value: &str) -> bool {
    (1..=8).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The command that mounts one save.
///
/// No trailing newline: the payload holds `UMOUNT` as one exact string, and
/// the mount line is read with `sscanf`, which does not care either way.
pub fn mount_command(user: &str, title: &str, dir: &str) -> String {
    format!("MOUNT {} {title} {dir}", user.to_lowercase())
}

pub const UNMOUNT_COMMAND: &str = "UMOUNT";

/// What the payload printed.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Said {
    pub mount_point: Option<String>,
    pub source: Option<String>,
    pub unmounted: bool,
    pub error: Option<String>,
    pub log: Vec<String>,
}

impl Said {
    /// Whether this is an answer at all, or the log has not been written yet.
    pub fn answered(&self) -> bool {
        self.mount_point.is_some() || self.unmounted || self.error.is_some()
    }
}

/// Reads the payload's log.
pub fn read_log(output: &str) -> Said {
    let after = |prefix: &str| {
        output
            .lines()
            .find_map(|line| line.trim_end().strip_prefix(prefix))
            .map(str::to_string)
            .filter(|value| !value.is_empty())
    };
    Said {
        mount_point: after("Mount point: "),
        source: after("Source: "),
        unmounted: output.lines().any(|line| line.trim_end() == "Unmounted"),
        error: after("Error: "),
        log: output
            .lines()
            .map(str::trim_end)
            .filter(|line| !line.is_empty())
            .map(str::to_string)
            .collect(),
    }
}

/// One save a PS4 holds, out of the names on its drive.
///
/// `/user/home/<user>/savedata/<title>/` keeps `sdimg_<name>` (the save)
/// beside `<name>.bin` (its sealed key). Both are encrypted - only the names
/// are read here, which is all a listing needs.
pub fn save_of(user: &str, title: &str, file: &str, size: u64, modified: Option<i64>) -> Option<Value> {
    let dir = file.strip_prefix("sdimg_")?;
    if dir.is_empty() {
        return None;
    }
    Some(json!({
        "user": user.to_lowercase(),
        "title": title.to_uppercase(),
        "dir": dir,
        "size": size,
        "modified": modified.map(crate::bundle::iso8601_of_unix),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_is_what_the_payload_reads() {
        assert_eq!(
            mount_command("1A2B3C4D", "CUSA12345", "save0"),
            "MOUNT 1a2b3c4d CUSA12345 save0"
        );
        assert_eq!(UNMOUNT_COMMAND, "UMOUNT");
        assert!(is_user("1a2b3c4d"));
        assert!(!is_user(""));
        assert!(!is_user("123456789"));
        assert!(!is_user("../1"));
    }

    #[test]
    fn the_payloads_log_says_what_it_did() {
        let said = read_log(
            "save-mounter-ps4 1.0\nSource: /user/home/1/savedata/CUSA12345/sdimg_save0\nMount point: /mnt/sandbox/pfsmnt/export\n",
        );
        assert_eq!(said.mount_point.as_deref(), Some("/mnt/sandbox/pfsmnt/export"));
        assert_eq!(
            said.source.as_deref(),
            Some("/user/home/1/savedata/CUSA12345/sdimg_save0")
        );
        assert!(!said.unmounted);
        assert_eq!(said.error, None);
        assert_eq!(said.log.len(), 3);
        assert!(said.answered());

        assert!(read_log("Unmounted\n").unmounted);
        assert_eq!(
            read_log("Error: no such save\n").error.as_deref(),
            Some("no such save")
        );
        // The log has not been written yet, which is not an answer.
        assert!(!read_log("").answered());
        assert!(!read_log("save-mounter-ps4 1.0\n").answered());
        // A line with trailing whitespace is the same line.
        assert_eq!(
            read_log("Mount point: /mnt/x  \n").mount_point.as_deref(),
            Some("/mnt/x")
        );
    }

    #[test]
    fn a_saves_image_names_the_save() {
        let save = save_of("1A2B", "cusa12345", "sdimg_save0", 1024, Some(1_700_000_000)).expect("a save");
        assert_eq!(save["user"], json!("1a2b"));
        assert_eq!(save["title"], json!("CUSA12345"));
        assert_eq!(save["dir"], json!("save0"));
        assert_eq!(save["size"], json!(1024));
        assert_eq!(save["modified"], json!("2023-11-14T22:13:20Z"));
        // The sealed key beside it is not a save, and neither is anything
        // else in the folder.
        assert!(save_of("1", "CUSA12345", "save0.bin", 0, None).is_none());
        assert!(save_of("1", "CUSA12345", "sdimg_", 0, None).is_none());
        assert!(save_of("1", "CUSA12345", "something", 0, None).is_none());
    }
}
