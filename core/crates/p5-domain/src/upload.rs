//! Sending files to the console: where each one lands. A single file goes
//! into the folder the user picked; a folder is sent file by file, and its
//! shape has to survive the trip - which is all this module is about. The
//! twin of the queue half of `/api/convert/ftp/upload` in
//! `backend/src/routes/convert.js`.

/// One file to send: where it is, where it goes, and how big it is.
#[derive(Debug, PartialEq, Eq)]
pub struct Item {
    pub local_path: String,
    /// The folder on the console, absolute.
    pub dest_path: String,
    pub file_name: String,
    pub size: u64,
}

/// The folder the user picked, tidied: absolute, with no trailing slash.
pub fn dest_base(requested: Option<&str>) -> String {
    let requested = requested.unwrap_or_default().trim();
    if requested.is_empty() {
        return "/data/homebrew".to_string();
    }
    let trimmed = requested.trim_end_matches('/');
    if trimmed.is_empty() {
        "/".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Where one file of a sent folder goes: under the folder's own name, keeping
/// whatever subfolder it was in.
pub fn dest_for(base: &str, folder_name: &str, relative: &str) -> String {
    let base = base.trim_end_matches('/');
    let sub = relative.rsplit_once('/').map(|(head, _)| head).unwrap_or("");
    if sub.is_empty() {
        format!("{base}/{folder_name}")
    } else {
        format!("{base}/{folder_name}/{sub}")
    }
}

/// The name of the file itself, out of a path relative to the folder's root.
pub fn name_of(relative: &str) -> &str {
    relative.rsplit('/').next().unwrap_or(relative)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_destination_is_absolute_and_has_a_default() {
        assert_eq!(dest_base(None), "/data/homebrew");
        assert_eq!(dest_base(Some("  ")), "/data/homebrew");
        assert_eq!(dest_base(Some("/data/homebrew/")), "/data/homebrew");
        assert_eq!(dest_base(Some("/")), "/");
        assert_eq!(dest_base(Some("/mnt/usb0/games")), "/mnt/usb0/games");
    }

    #[test]
    fn a_sent_folder_keeps_its_shape_on_the_console() {
        // A file at the folder's root lands in the folder.
        assert_eq!(
            dest_for("/data/homebrew", "Game", "eboot.bin"),
            "/data/homebrew/Game"
        );
        // A file in a subfolder keeps it.
        assert_eq!(
            dest_for("/data/homebrew", "Game", "sce_sys/icon0.png"),
            "/data/homebrew/Game/sce_sys"
        );
        assert_eq!(
            dest_for("/data/homebrew/", "Game", "a/b/c/d.bin"),
            "/data/homebrew/Game/a/b/c"
        );
        assert_eq!(name_of("sce_sys/icon0.png"), "icon0.png");
        assert_eq!(name_of("eboot.bin"), "eboot.bin");
    }
}
