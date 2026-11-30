//! Windows shares. The core drives `smbclient`, the same program the Node
//! backend drives, rather than carrying an SMB implementation of its own -
//! the same choice as 7-Zip for archives and PS5 Dump Forge for conversion.
//! What is here is how to call it, how to read its listing, and how to turn
//! its NT statuses into something a user can act on. The twin of
//! `backend/src/lib/smb.js`.

use serde_json::{json, Value};

/// A share, as the Sources screen saved it.
#[derive(Debug, Default, Clone)]
pub struct Share {
    pub host: String,
    pub share: String,
    pub username: Option<String>,
    pub password: Option<String>,
    pub domain: Option<String>,
}

impl Share {
    /// A share row out of the database.
    pub fn read(row: &Value) -> Self {
        let text = |key: &str| {
            row.get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
        };
        Self {
            host: text("smb_host").unwrap_or_default(),
            share: text("smb_share").unwrap_or_default(),
            username: text("smb_username"),
            password: text("smb_password"),
            domain: text("smb_domain"),
        }
    }

    /// `//host/share`, which is what smbclient is pointed at.
    pub fn target(&self) -> String {
        format!("//{}/{}", self.host, self.share)
    }

    /// The arguments smbclient is run with. The password is one of them,
    /// because that is the interface smbclient has - so it never goes into a
    /// log; `safe_args` is what may be shown.
    pub fn args(&self) -> Vec<String> {
        let mut args = vec![self.target()];
        if let Some(password) = &self.password {
            args.push(password.clone());
        }
        match &self.username {
            Some(username) => {
                args.push("-U".into());
                args.push(match &self.domain {
                    Some(domain) => format!("{domain}\\{username}"),
                    None => username.clone(),
                });
            }
            // No user at all: an anonymous share.
            None => args.push("-N".into()),
        }
        args
    }

    /// The same arguments with the password left out, for the job's log.
    pub fn safe_args(&self) -> Vec<String> {
        let password = self.password.clone().unwrap_or_default();
        self.args()
            .into_iter()
            .filter(|arg| password.is_empty() || *arg != password)
            .collect()
    }
}

/// A path on a share as smbclient wants it: relative, with forward slashes.
pub fn clean_path(path: &str) -> String {
    path.replace('\\', "/")
        .trim_matches('/')
        .split('/')
        .filter(|part| !part.is_empty() && *part != "." && *part != "..")
        .collect::<Vec<_>>()
        .join("/")
}

/// What smbclient said went wrong, in words a user can act on. `None` means
/// it worked.
pub fn error_of(output: &str, code: i32) -> Option<String> {
    // Its NT status is the useful part, when there is one.
    if let Some(status) = output
        .split(|c: char| !(c.is_ascii_uppercase() || c == '_'))
        .find(|word| word.starts_with("NT_STATUS_") && *word != "NT_STATUS_OK")
    {
        return Some(match status {
            "NT_STATUS_OBJECT_NAME_NOT_FOUND" => "Path not found".to_string(),
            "NT_STATUS_ACCESS_DENIED" => "Access denied".to_string(),
            "NT_STATUS_LOGON_FAILURE" => "Authentication failed (check username/password)".to_string(),
            "NT_STATUS_BAD_NETWORK_NAME" => "Share not found".to_string(),
            "NT_STATUS_HOST_UNREACHABLE" | "NT_STATUS_CONNECTION_REFUSED" => "Host unreachable".to_string(),
            "NT_STATUS_NO_SUCH_FILE" => "No matching files".to_string(),
            other => other.to_string(),
        });
    }
    if code != 0 {
        // Its last words, which is where it usually says why.
        let tail: Vec<&str> = output
            .trim()
            .lines()
            .rev()
            .take(3)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        let said = tail.join(" ").trim().to_string();
        return Some(if said.is_empty() {
            format!("smbclient exit {code}")
        } else {
            said
        });
    }
    None
}

/// One folder of a share, out of what `ls` printed.
pub fn parse_list(output: &str) -> Vec<Value> {
    let mut files = Vec::new();
    for line in output.lines() {
        // Two spaces, the name, two or more spaces, the attributes, the size,
        // then the date - which is the shape smbclient's `ls` prints.
        let Some(rest) = line.strip_prefix("  ") else {
            continue;
        };
        let Some((name, rest)) = split_on_run(rest) else {
            continue;
        };
        let name = name.trim();
        if name.is_empty() || name == "." || name == ".." {
            continue;
        }
        let mut fields = rest.split_whitespace();
        let (attributes, size) = match (fields.next(), fields.next()) {
            // The attribute column may be empty, which puts the size first.
            (Some(first), Some(second)) if first.parse::<u64>().is_ok() => {
                let _ = second;
                ("", first)
            }
            (Some(first), Some(second)) => (first, second),
            _ => continue,
        };
        if !attributes.is_empty() && !attributes.bytes().all(|b| b"DAHRSN".contains(&b)) {
            continue;
        }
        let Ok(size) = size.parse::<u64>() else {
            continue;
        };
        files.push(json!({
            "name": name,
            "size": size,
            "isDir": attributes.contains('D'),
        }));
    }
    files
}

fn split_on_run(text: &str) -> Option<(&str, &str)> {
    let bytes = text.as_bytes();
    let mut at = 0;
    while at + 1 < bytes.len() {
        if bytes[at] == b' ' && bytes[at + 1] == b' ' {
            let rest = text[at..].trim_start();
            if rest.is_empty() {
                return None;
            }
            return Some((&text[..at], rest));
        }
        at += 1;
    }
    None
}

/// The commands that put one local folder on a share, keeping its shape.
/// `files` are the paths relative to that folder, and the folders they need
/// are made on the way.
pub fn upload_script(local_dir: &str, remote_dir: &str, files: &[String]) -> Vec<String> {
    let mut lines = Vec::new();
    let remote = clean_path(remote_dir);
    if !remote.is_empty() {
        lines.push(format!("cd \"{remote}\""));
    }
    let mut made: Vec<String> = Vec::new();
    for file in files {
        let relative = file.replace('\\', "/");
        // Every folder above the file, outermost first, once each.
        let mut parts: Vec<&str> = relative.split('/').collect();
        parts.pop();
        let mut so_far = String::new();
        for part in parts {
            if !so_far.is_empty() {
                so_far.push('/');
            }
            so_far.push_str(part);
            if !made.contains(&so_far) {
                made.push(so_far.clone());
                lines.push(format!("mkdir \"{so_far}\""));
            }
        }
        lines.push(format!(
            "put \"{}/{relative}\" \"{relative}\"",
            local_dir.trim_end_matches('/')
        ));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn share() -> Share {
        Share {
            host: "nas.test".into(),
            share: "games".into(),
            username: Some("someone".into()),
            password: Some("secret".into()),
            domain: None,
        }
    }

    #[test]
    fn the_arguments_point_at_the_share_and_never_log_the_password() {
        let share = share();
        assert_eq!(share.target(), "//nas.test/games");
        assert_eq!(share.args(), vec!["//nas.test/games", "secret", "-U", "someone"]);
        // What a job's log may show.
        assert_eq!(share.safe_args(), vec!["//nas.test/games", "-U", "someone"]);
        assert!(!share.safe_args().contains(&"secret".to_string()));

        // A domain goes in front of the user, as smbclient wants it.
        let with_domain = Share {
            domain: Some("WORKGROUP".into()),
            ..share
        };
        assert!(with_domain.args().contains(&"WORKGROUP\\someone".to_string()));

        // No user at all is an anonymous share.
        let anonymous = Share {
            host: "nas.test".into(),
            share: "public".into(),
            ..Share::default()
        };
        assert_eq!(anonymous.args(), vec!["//nas.test/public", "-N"]);
    }

    #[test]
    fn a_share_row_is_read_with_whatever_it_has() {
        let share = Share::read(&json!({
            "smb_host": "nas.test", "smb_share": "games",
            "smb_username": "  ", "smb_password": "pw",
        }));
        assert_eq!(share.host, "nas.test");
        // A field that was saved blank is a field that was not saved.
        assert_eq!(share.username, None);
        assert_eq!(share.password.as_deref(), Some("pw"));
    }

    #[test]
    fn a_path_on_a_share_is_relative_with_forward_slashes() {
        assert_eq!(clean_path("\\Games\\PS5\\"), "Games/PS5");
        assert_eq!(clean_path("/games//ps5/"), "games/ps5");
        assert_eq!(clean_path(""), "");
        assert_eq!(clean_path("/"), "");
        // Nothing that climbs out of the share.
        assert_eq!(clean_path("../../etc"), "etc");
        assert_eq!(clean_path("games/../ps5"), "games/ps5");
    }

    #[test]
    fn smbclients_own_words_become_something_a_user_can_act_on() {
        assert_eq!(
            error_of("tree connect failed: NT_STATUS_BAD_NETWORK_NAME", 1).as_deref(),
            Some("Share not found")
        );
        assert_eq!(
            error_of("session setup failed: NT_STATUS_LOGON_FAILURE", 1).as_deref(),
            Some("Authentication failed (check username/password)")
        );
        assert_eq!(
            error_of("NT_STATUS_OBJECT_NAME_NOT_FOUND listing \\x\\*", 1).as_deref(),
            Some("Path not found")
        );
        // A status with no friendlier wording is passed on as it is.
        assert_eq!(
            error_of("NT_STATUS_SOMETHING_ODD", 1).as_deref(),
            Some("NT_STATUS_SOMETHING_ODD")
        );
        // It worked.
        assert_eq!(error_of("NT_STATUS_OK\ngetting file...", 0), None);
        assert_eq!(error_of("", 0), None);
        // It failed without saying an NT status: its last words.
        assert_eq!(
            error_of("line one\nsomething went wrong", 1).as_deref(),
            Some("line one something went wrong")
        );
        assert_eq!(error_of("   ", 2).as_deref(), Some("smbclient exit 2"));
    }

    #[test]
    fn a_listing_is_read_as_folders_and_files() {
        let output = "  .                                   D        0  Mon Nov 24 10:00:00 2026\n\
                       \x20 ..                                  D        0  Mon Nov 24 10:00:00 2026\n\
                       \x20 Games                               D        0  Mon Nov 24 10:00:00 2026\n\
                       \x20 My Game.pkg                         A 42949672  Mon Nov 24 10:00:00 2026\n\
                       \x20 readme.txt                                 128  Mon Nov 24 10:00:00 2026\n\
                      \n\
                      \t\t63000000 blocks of size 1024. 12000000 blocks available\n";
        let files = parse_list(output);
        assert_eq!(files.len(), 3);
        assert_eq!(files[0]["name"], json!("Games"));
        assert_eq!(files[0]["isDir"], json!(true));
        // A name with a space in it survives.
        assert_eq!(files[1]["name"], json!("My Game.pkg"));
        assert_eq!(files[1]["isDir"], json!(false));
        assert_eq!(files[1]["size"], json!(42_949_672));
        // A file with no attribute column at all.
        assert_eq!(files[2]["name"], json!("readme.txt"));
        assert_eq!(files[2]["size"], json!(128));
        // Nothing else in the output is a file.
        assert!(parse_list("Domain=[WORKGROUP] OS=[Windows]").is_empty());
    }

    #[test]
    fn a_folder_goes_up_with_the_shape_it_had() {
        let files = vec![
            "eboot.bin".to_string(),
            "sce_sys/param.json".to_string(),
            "sce_sys/icon0.png".to_string(),
        ];
        let script = upload_script("/data/Game", "Games/PS5", &files);
        assert_eq!(script[0], "cd \"Games/PS5\"");
        assert_eq!(script[1], "put \"/data/Game/eboot.bin\" \"eboot.bin\"");
        // The folder is made once, before the files that need it.
        assert_eq!(script[2], "mkdir \"sce_sys\"");
        assert_eq!(
            script[3],
            "put \"/data/Game/sce_sys/param.json\" \"sce_sys/param.json\""
        );
        assert_eq!(
            script[4],
            "put \"/data/Game/sce_sys/icon0.png\" \"sce_sys/icon0.png\""
        );
        assert_eq!(script.len(), 5);

        // The root of the share needs no cd.
        let at_root = upload_script("/data/Game", "", &["a.bin".to_string()]);
        assert_eq!(at_root, vec!["put \"/data/Game/a.bin\" \"a.bin\""]);
    }
}
