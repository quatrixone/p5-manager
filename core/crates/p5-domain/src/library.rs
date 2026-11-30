//! The game Library's own rules, with nothing it talks to: what a title id
//! looks like, which console paths may be handed on, which storage a path
//! lives on, and the volumes and destinations the page shows. The twin of
//! `backend/src/lib/libraryModel.js`.

use serde_json::{json, Value};

/// A Sony title id: four letters and five digits, `CUSA12345`.
pub fn is_valid_title_id(id: &str) -> bool {
    id.len() == 9
        && id[..4].bytes().all(|b| b.is_ascii_uppercase())
        && id[4..].bytes().all(|b| b.is_ascii_digit())
}

/// An absolute console path with no traversal and no control characters. The
/// caller hands these to the console, so a `..` here is a path the user never
/// picked.
pub fn is_safe_console_dir(path: &str) -> bool {
    if !path.starts_with('/') || path.len() > 512 {
        return false;
    }
    if path.chars().any(|c| (c as u32) < 0x20) {
        return false;
    }
    !path.split('/').any(|part| part == ".." || part == ".")
}

/// Which physical storage a console path is on.
#[derive(Debug, PartialEq, Eq)]
pub struct Storage {
    pub id: String,
    pub label: String,
    /// The volume's own root, or nothing when the path is on neither.
    pub root: Option<String>,
}

/// `/data` and `/user` are the internal SSD, `/mnt/ext*` extended storage,
/// `/mnt/usb*` a USB drive; anything else is not a volume the page shows.
pub fn storage_of(path: &str) -> Storage {
    let digit_after = |prefix: &str| {
        let rest = path.strip_prefix(prefix)?;
        let mut chars = rest.chars();
        let digit = chars.next().filter(char::is_ascii_digit)?;
        // One digit, and then the end of the path or the next segment.
        match chars.next() {
            None | Some('/') => Some(digit),
            _ => None,
        }
    };
    if let Some(n) = digit_after("/mnt/usb") {
        return Storage {
            id: format!("usb{n}"),
            label: format!("USB {n}"),
            root: Some(format!("/mnt/usb{n}")),
        };
    }
    if let Some(n) = digit_after("/mnt/ext") {
        return Storage {
            id: format!("ext{n}"),
            label: if n == '1' {
                "Extended".to_string()
            } else {
                format!("Extended {n}")
            },
            root: Some(format!("/mnt/ext{n}")),
        };
    }
    let internal = ["/data", "/user"]
        .iter()
        .any(|root| path == *root || path.starts_with(&format!("{root}/")));
    if internal {
        return Storage {
            id: "internal".into(),
            label: "Internal".into(),
            root: Some("/data".into()),
        };
    }
    Storage {
        id: "other".into(),
        label: "Other".into(),
        root: None,
    }
}

/// The volumes behind the free-space bars, from ShadowMount's `/storage`
/// mounts. `/user` is reported by the console and shown as the internal SSD,
/// which is where `/data` lives.
pub fn build_volumes(mounts: Option<&Vec<Value>>) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    for mount in mounts.into_iter().flatten() {
        let Some(point) = mount.get("mount_point").and_then(Value::as_str) else {
            continue;
        };
        let storage = storage_of(if point == "/user" { "/data" } else { point });
        if storage.id == "other" {
            continue;
        }
        // A subfolder of a volume is not the volume itself.
        if point != "/user" && storage.root.as_deref() != Some(point) {
            continue;
        }
        if out
            .iter()
            .any(|v| v.get("id").and_then(Value::as_str) == Some(storage.id.as_str()))
        {
            continue;
        }
        out.push(json!({
            "id": storage.id,
            "label": storage.label,
            "path": storage.root,
            "total_bytes": mount.get("total_bytes").and_then(Value::as_u64).unwrap_or(0),
            "available_bytes": mount.get("available_bytes").and_then(Value::as_u64).unwrap_or(0),
            "read_only": mount.get("read_only").and_then(Value::as_bool).unwrap_or(false),
        }));
    }
    let rank = |v: &Value| match v.get("id").and_then(Value::as_str).unwrap_or("") {
        "internal" => 0,
        id if id.starts_with("ext") => 1,
        _ => 2,
    };
    out.sort_by(|a, b| {
        rank(a).cmp(&rank(b)).then_with(|| {
            a.get("id")
                .and_then(Value::as_str)
                .cmp(&b.get("id").and_then(Value::as_str))
        })
    });
    out
}

/// Where a game can be moved or copied to: the homebrew folder of every
/// volume, plus whatever ShadowMount suggests. USB 0 is always listed, so it
/// is clear why it cannot be picked while nothing is plugged in.
pub fn build_destinations(volumes: &[Value], api_destinations: Option<&Vec<Value>>) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    let mut add = |path: String| {
        if !is_safe_console_dir(&path)
            || out
                .iter()
                .any(|d| d.get("path").and_then(Value::as_str) == Some(path.as_str()))
        {
            return;
        }
        let storage = storage_of(&path);
        let volume = volumes
            .iter()
            .find(|v| v.get("id").and_then(Value::as_str) == Some(storage.id.as_str()));
        out.push(json!({
            "path": path,
            "storage": storage.id,
            "label": storage.label,
            "available_bytes": volume.and_then(|v| v.get("available_bytes").cloned()),
            "connected": volume
                .map(|v| !v.get("read_only").and_then(Value::as_bool).unwrap_or(false))
                .unwrap_or(false),
        }));
    };
    for volume in volumes {
        if let Some(path) = volume.get("path").and_then(Value::as_str) {
            add(format!("{path}/homebrew"));
        }
    }
    if !volumes
        .iter()
        .any(|v| v.get("id").and_then(Value::as_str) == Some("usb0"))
    {
        add("/mnt/usb0/homebrew".to_string());
    }
    for destination in api_destinations.into_iter().flatten() {
        let read_only = destination
            .get("read_only")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if let (Some(path), false) = (destination.get("path").and_then(Value::as_str), read_only) {
            add(path.to_string());
        }
    }
    out
}

/// The operations the page offers on one game. `mount`, `unmount` and
/// `uninstall` act at once; the rest start ShadowMount's single storage job.
pub const OPERATIONS: &[&str] = &[
    "mount",
    "unmount",
    "uninstall",
    "move",
    "copy",
    "unpack",
    "delete",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_title_id_is_four_letters_and_five_digits() {
        assert!(is_valid_title_id("CUSA12345"));
        assert!(is_valid_title_id("PPSA01234"));
        assert!(!is_valid_title_id("cusa12345"));
        assert!(!is_valid_title_id("CUSA1234"));
        assert!(!is_valid_title_id("CUSA123456"));
        assert!(!is_valid_title_id(""));
        // Not nine ASCII bytes of the right kind, whatever its length in chars.
        assert!(!is_valid_title_id("CUSÁ12345"));
    }

    #[test]
    fn a_console_path_has_to_be_absolute_and_plain() {
        assert!(is_safe_console_dir("/mnt/usb0/homebrew"));
        assert!(!is_safe_console_dir("mnt/usb0"));
        assert!(!is_safe_console_dir("/mnt/../etc"));
        assert!(!is_safe_console_dir("/mnt/./usb0"));
        assert!(!is_safe_console_dir("/mnt/usb0\nRETR"));
        assert!(!is_safe_console_dir(&format!("/{}", "a".repeat(600))));
    }

    #[test]
    fn a_path_names_the_storage_it_is_on() {
        assert_eq!(storage_of("/mnt/usb3/homebrew").id, "usb3");
        assert_eq!(storage_of("/mnt/ext1").label, "Extended");
        assert_eq!(storage_of("/mnt/ext2").label, "Extended 2");
        assert_eq!(storage_of("/data/homebrew").root.as_deref(), Some("/data"));
        assert_eq!(storage_of("/user/app").id, "internal");
        assert_eq!(storage_of("/mnt/other").id, "other");
        // "/userland" is not /user.
        assert_eq!(storage_of("/userland").id, "other");
        assert_eq!(storage_of("/mnt/usb10").id, "other");
    }

    #[test]
    fn volumes_are_the_mounts_worth_showing_internal_first() {
        let mounts = vec![
            json!({ "mount_point": "/mnt/usb0", "total_bytes": 10, "available_bytes": 4 }),
            json!({ "mount_point": "/user", "total_bytes": 100, "available_bytes": 50 }),
            json!({ "mount_point": "/mnt/ext1", "total_bytes": 200, "available_bytes": 20, "read_only": true }),
            // Not a volume: a folder on one, and a mount of its own kind.
            json!({ "mount_point": "/mnt/usb0/homebrew", "total_bytes": 1 }),
            json!({ "mount_point": "/preinst" }),
        ];
        let volumes = build_volumes(Some(&mounts));
        let ids: Vec<&str> = volumes
            .iter()
            .filter_map(|v| v.get("id").and_then(Value::as_str))
            .collect();
        assert_eq!(ids, vec!["internal", "ext1", "usb0"]);
        assert_eq!(volumes[0]["path"], json!("/data"));
        assert_eq!(volumes[0]["available_bytes"], json!(50));
        assert_eq!(volumes[1]["read_only"], json!(true));
    }

    #[test]
    fn destinations_cover_every_volume_and_say_which_are_there() {
        let volumes = build_volumes(Some(&vec![
            json!({ "mount_point": "/user", "available_bytes": 50 }),
            json!({ "mount_point": "/mnt/ext1", "available_bytes": 20, "read_only": true }),
        ]));
        let api = vec![
            json!({ "path": "/data/games" }),
            json!({ "path": "/mnt/ext1/locked", "read_only": true }),
            json!({ "path": "../escape" }),
        ];
        let out = build_destinations(&volumes, Some(&api));
        let paths: Vec<&str> = out
            .iter()
            .filter_map(|d| d.get("path").and_then(Value::as_str))
            .collect();
        assert_eq!(
            paths,
            vec![
                "/data/homebrew",
                "/mnt/ext1/homebrew",
                "/mnt/usb0/homebrew",
                "/data/games",
            ]
        );
        // A read-only volume cannot be picked, and a USB that is not there
        // is listed but not connected.
        assert_eq!(out[0]["connected"], json!(true));
        assert_eq!(out[1]["connected"], json!(false));
        assert_eq!(out[2]["connected"], json!(false));
        assert_eq!(out[2]["available_bytes"], json!(null));
    }
}
