//! Which local paths the app may touch. The file browser, and the jobs that
//! read and write for it, may go anywhere a user keeps games - but not into
//! the system's own folders, where nothing of theirs lives and a mistake is
//! expensive. The same list the Node backend uses, so both answer alike.

use std::path::{Path, PathBuf};

/// Folders that belong to the system, not to the user.
const POSIX_BLOCKED: &[&str] = &[
    "/etc",
    "/root",
    "/sys",
    "/proc",
    "/boot",
    "/usr",
    "/bin",
    "/sbin",
    "/lib",
    "/lib32",
    "/lib64",
    "/dev",
    "/run",
    "/var/run",
    "/var/cache",
    "/var/lib/docker",
    "/var/lib/containers",
    "/var/lib/snapd",
    "/snap",
];

/// Whether the app may read or write here.
pub fn is_allowed(path: &Path) -> bool {
    is_allowed_on(path, cfg!(windows), std::env::var("SystemRoot").ok().as_deref())
}

/// The same question with the platform spelled out, which is how it is tested.
pub fn is_allowed_on(path: &Path, windows: bool, system_root: Option<&str>) -> bool {
    let normalized = normalize(path);
    if windows {
        // On Windows only the system's own tree is out of bounds; the drives
        // and the home folder are where games live.
        let Some(root) = system_root else { return true };
        let root = normalize(Path::new(root)).to_ascii_lowercase();
        let candidate = normalized.to_ascii_lowercase();
        return !(candidate == root || candidate.starts_with(&format!("{root}\\")));
    }
    !POSIX_BLOCKED
        .iter()
        .any(|blocked| normalized == *blocked || normalized.starts_with(&format!("{blocked}/")))
}

/// A path without `.` or `..` in it, and without a trailing separator - the
/// form both the check and the browser compare.
pub fn normalize(path: &Path) -> String {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    let text = out.to_string_lossy().to_string();
    if text.len() > 1 {
        text.trim_end_matches(['/', '\\']).to_string()
    } else {
        text
    }
}

/// The parent of a path, or nothing when it is a filesystem root.
pub fn parent_of(path: &Path) -> Option<String> {
    let normalized = normalize(path);
    if normalized == "/" || normalized.len() <= 3 && normalized.contains(':') {
        return None;
    }
    Path::new(&normalized).parent().map(|p| {
        let text = p.to_string_lossy().to_string();
        if text.is_empty() {
            "/".to_string()
        } else {
            text
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_systems_own_folders_are_out_of_bounds() {
        for blocked in [
            "/etc",
            "/etc/passwd",
            "/usr/bin/ls",
            "/proc/1",
            "/var/lib/docker/x",
        ] {
            assert!(!is_allowed_on(Path::new(blocked), false, None), "{blocked}");
        }
    }

    #[test]
    fn where_a_user_keeps_games_is_allowed() {
        for ok in [
            "/data",
            "/home/someone/games",
            "/mnt/usb",
            "/media/x",
            "/tmp/work",
            "/etcetera",
        ] {
            assert!(is_allowed_on(Path::new(ok), false, None), "{ok}");
        }
    }

    #[test]
    fn a_path_cannot_climb_out_with_dot_dot() {
        // The check normalizes first, so this is /etc and refused.
        assert!(!is_allowed_on(Path::new("/data/../etc"), false, None));
        assert!(is_allowed_on(Path::new("/data/../home/games"), false, None));
    }

    #[test]
    fn on_windows_only_the_system_tree_is_out_of_bounds() {
        assert!(!is_allowed_on(
            Path::new(r"C:\Windows\System32"),
            true,
            Some(r"C:\Windows")
        ));
        assert!(!is_allowed_on(
            Path::new(r"c:\windows"),
            true,
            Some(r"C:\Windows")
        ));
        assert!(is_allowed_on(Path::new(r"D:\Games"), true, Some(r"C:\Windows")));
        assert!(is_allowed_on(
            Path::new(r"C:\Users\x\Downloads"),
            true,
            Some(r"C:\Windows")
        ));
    }

    #[test]
    fn a_root_has_no_parent() {
        assert_eq!(parent_of(Path::new("/")), None);
        assert_eq!(parent_of(Path::new("/data")).as_deref(), Some("/"));
        assert_eq!(
            parent_of(Path::new("/data/games/x")).as_deref(),
            Some("/data/games")
        );
    }
}
