//! Installing a package on the console. The console does the installing: the
//! app puts the `.pkg` where the installer payload will find it, writes the
//! file that tells it which one, and sends the payload. What comes back on
//! the socket is the payload's own output, and these are the rules for
//! reading it. The twin of the install half of
//! `backend/src/routes/convert.js`.

use serde_json::{json, Value};

/// Where a package is staged on the console, and the file that names it -
/// both settable, because an installer payload may expect its own.
pub const DEFAULT_STAGE_DIR: &str = "/data/pkg-stage";
pub const DEFAULT_TRIGGER_FILE: &str = "/data/.p5manager-install";

/// This installation's settings for installing a package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// The installer payload in the library, by its row id.
    pub payload_id: Option<i64>,
    pub stage_dir: String,
    pub trigger_file: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            payload_id: None,
            stage_dir: DEFAULT_STAGE_DIR.into(),
            trigger_file: DEFAULT_TRIGGER_FILE.into(),
        }
    }
}

impl Settings {
    /// What the Config screen saved, with anything missing left at its
    /// default.
    pub fn read(settings: &serde_json::Map<String, Value>) -> Self {
        let text = |key: &str| {
            settings
                .get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
        };
        let default = Self::default();
        Self {
            payload_id: text("pkg_installer_payload_id").and_then(|id| id.parse().ok()),
            stage_dir: text("pkg_stage_dir")
                .map(|dir| dir.trim_end_matches('/').to_string())
                .filter(|dir| !dir.is_empty())
                .unwrap_or(default.stage_dir),
            trigger_file: text("pkg_trigger_file").unwrap_or(default.trigger_file),
        }
    }
}

/// Where this app will install a package from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// A file on the machine running the core: it is sent to the console.
    Local,
    /// A file already on the console: it is installed where it lies.
    Console,
    /// A file on a Windows share: it comes here, then to the console.
    Share,
    /// A file on another FTP server - a NAS, a seedbox, another console.
    Remote,
}

impl Source {
    pub fn parse(kind: &str) -> Option<Self> {
        match kind {
            "local" => Some(Self::Local),
            "ftp" => Some(Self::Console),
            "remote-smb" => Some(Self::Share),
            "remote-ftp" => Some(Self::Remote),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Console => "ftp",
            Self::Share => "remote-smb",
            Self::Remote => "remote-ftp",
        }
    }
}

/// Whether a name is one this app will install.
pub fn is_package(name: &str) -> bool {
    name.to_ascii_lowercase().ends_with(".pkg") && name.len() > 4
}

/// The file that tells the installer payload which package to take.
pub fn trigger_body(staged_path: &str, display_name: &str, written_at: &str) -> String {
    json!({
        "pkg_path": staged_path,
        "content_name": display_name,
        "written_at": written_at,
    })
    .to_string()
}

/// What the installer payload said about itself in one line: how far along it
/// is, and the console's own install status.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Said {
    pub progress: Option<u8>,
    pub status: Option<String>,
}

/// The statuses `sceAppInstUtilGetInstallStatus` reports, which a payload may
/// print. `error` and `none` are failures; the rest are the task going well.
pub const STATUSES: &[&str] = &[
    "installed",
    "playable",
    "installing",
    "transferring",
    "promoting",
    "preparing",
    "error",
    "none",
];

/// Reads one line of the payload's output.
pub fn read_line(line: &str) -> Said {
    let lower = line.to_ascii_lowercase();
    Said {
        progress: percent_after(&lower),
        status: status_after(&lower),
    }
}

/// `status: "playable"`, `status=error`, and the shapes in between.
fn status_after(lower: &str) -> Option<String> {
    let at = lower.find("status")?;
    let rest = lower[at + "status".len()..].trim_start();
    let rest = rest.strip_prefix(':').or_else(|| rest.strip_prefix('='))?;
    let rest = rest.trim_start().trim_start_matches('"');
    STATUSES
        .iter()
        .find(|status| {
            rest.strip_prefix(**status).is_some_and(|after| {
                // The whole word, not the start of a longer one.
                after
                    .chars()
                    .next()
                    .is_none_or(|next| !next.is_ascii_alphanumeric() && next != '_')
            })
        })
        .map(|status| (*status).to_string())
}

/// `progress: 42%`, `prog=42`, and the shapes in between.
fn percent_after(lower: &str) -> Option<u8> {
    let at = lower.find("prog")?;
    let rest = &lower[at..];
    let rest = rest
        .strip_prefix("progress")
        .or_else(|| rest.strip_prefix("prog"))?
        .trim_start();
    let rest = rest.strip_prefix(':').or_else(|| rest.strip_prefix('='))?;
    let rest = rest.trim_start();
    let digits: String = rest
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    if digits.is_empty() {
        return None;
    }
    digits
        .parse::<f64>()
        .ok()
        .map(|value| value.round().clamp(0.0, 100.0) as u8)
}

/// Whether what the payload last said means the install failed.
pub fn failed(status: Option<&str>) -> bool {
    matches!(status, Some("error" | "none"))
}

/// How far along the job is while the package is being sent. The upload is
/// the first four fifths of it; the install itself takes it to the end.
pub fn upload_percent(done: u64, total: u64) -> u8 {
    if total == 0 {
        return 0;
    }
    ((done.saturating_mul(80) / total).min(80)) as u8
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Map;

    #[test]
    fn the_settings_fall_back_to_what_an_installer_payload_expects() {
        let empty = Settings::read(&Map::new());
        assert_eq!(empty, Settings::default());
        assert_eq!(empty.stage_dir, "/data/pkg-stage");
        assert_eq!(empty.payload_id, None);

        let mut saved = Map::new();
        saved.insert("pkg_installer_payload_id".into(), json!("7"));
        saved.insert("pkg_stage_dir".into(), json!("/mnt/usb0/stage/"));
        saved.insert("pkg_trigger_file".into(), json!("/data/.trigger"));
        let read = Settings::read(&saved);
        assert_eq!(read.payload_id, Some(7));
        // The trailing slash goes, because a path is built onto it.
        assert_eq!(read.stage_dir, "/mnt/usb0/stage");
        assert_eq!(read.trigger_file, "/data/.trigger");

        // A setting left blank is a setting left out.
        let mut blank = Map::new();
        blank.insert("pkg_stage_dir".into(), json!("   "));
        assert_eq!(Settings::read(&blank).stage_dir, DEFAULT_STAGE_DIR);
    }

    #[test]
    fn only_a_package_is_installed_and_only_from_somewhere_known() {
        assert!(is_package("game.pkg"));
        assert!(is_package("GAME.PKG"));
        assert!(!is_package(".pkg"));
        assert!(!is_package("game.elf"));
        assert_eq!(Source::parse("local"), Some(Source::Local));
        assert_eq!(Source::parse("ftp"), Some(Source::Console));
        assert_eq!(Source::parse("remote-smb"), Some(Source::Share));
        assert_eq!(Source::parse("remote-ftp"), Some(Source::Remote));
        assert_eq!(Source::parse(""), None);
        assert_eq!(Source::parse("carrier-pigeon"), None);
    }

    #[test]
    fn the_trigger_file_names_the_package_the_payload_should_take() {
        let body = trigger_body("/data/pkg-stage/g.pkg", "g.pkg", "2026-11-25T00:00:00Z");
        let parsed: Value = serde_json::from_str(&body).expect("JSON");
        assert_eq!(parsed["pkg_path"], json!("/data/pkg-stage/g.pkg"));
        assert_eq!(parsed["content_name"], json!("g.pkg"));
        assert_eq!(parsed["written_at"], json!("2026-11-25T00:00:00Z"));
    }

    #[test]
    fn the_payloads_own_words_are_read_for_progress_and_status() {
        assert_eq!(
            read_line("[inst] status: \"playable\""),
            Said {
                progress: None,
                status: Some("playable".into())
            }
        );
        assert_eq!(read_line("STATUS=ERROR").status.as_deref(), Some("error"));
        assert_eq!(read_line("progress: 42%").progress, Some(42));
        assert_eq!(read_line("prog=99.6").progress, Some(100));
        // Both in one line.
        let both = read_line("installing... progress=50% status=installing");
        assert_eq!(both.progress, Some(50));
        assert_eq!(both.status.as_deref(), Some("installing"));
        // Nothing to read.
        assert_eq!(read_line("copying files"), Said::default());
        // A word that only starts like a status is not that status.
        assert_eq!(read_line("status: errorless").status, None);
        // Nonsense is clamped rather than wrapped.
        assert_eq!(read_line("progress: 900").progress, Some(100));
    }

    #[test]
    fn only_error_and_none_mean_the_install_failed() {
        assert!(failed(Some("error")));
        assert!(failed(Some("none")));
        assert!(!failed(Some("playable")));
        // Many payloads exit before promotion finishes, so no word at all is
        // not a failure: the user can see the result on the console.
        assert!(!failed(None));
    }

    #[test]
    fn the_upload_is_the_first_four_fifths_of_the_job() {
        assert_eq!(upload_percent(0, 100), 0);
        assert_eq!(upload_percent(50, 100), 40);
        assert_eq!(upload_percent(100, 100), 80);
        assert_eq!(upload_percent(200, 100), 80);
        assert_eq!(upload_percent(10, 0), 0);
    }
}
