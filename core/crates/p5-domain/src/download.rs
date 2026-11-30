//! What a download is, before anything is fetched: whether the address is one
//! this app will follow, what the file should be called, and how far along a
//! transfer is. The twin of the naming helpers in
//! `backend/src/routes/downloader.js`.

/// Where a finished download goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Destination {
    /// A folder on the machine running the core.
    Local,
    /// The console's own downloader, which fetches the file itself.
    Console,
    /// A Windows share: the file is fetched here and then put on the share,
    /// because smbclient cannot fetch a URL itself.
    Share,
}

impl Destination {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Console => "ps5",
            Self::Share => "smb",
        }
    }

    pub fn parse(kind: &str) -> Option<Self> {
        match kind {
            "local" => Some(Self::Local),
            "ps5" => Some(Self::Console),
            "smb" => Some(Self::Share),
            _ => None,
        }
    }
}

/// An address the app will fetch over HTTP: HTTP or HTTPS, and nothing else.
/// A `magnet:` link is a torrent, which `is_torrent` answers for.
pub fn is_fetchable(url: &str) -> bool {
    let url = url.trim();
    url.len() > 8 && (url[..7].eq_ignore_ascii_case("http://") || url[..8].eq_ignore_ascii_case("https://"))
}

pub fn is_torrent(url: &str) -> bool {
    let url = url.trim();
    url.to_ascii_lowercase().starts_with("magnet:?")
        || url
            .split('?')
            .next()
            .is_some_and(|head| head.to_ascii_lowercase().ends_with(".torrent"))
}

/// A name that is one file in one folder: no separators, no control
/// characters, never empty.
pub fn sanitize_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| match c {
            '/' | '\\' => '_',
            c if (c as u32) < 0x20 => '_',
            c => c,
        })
        .collect();
    let trimmed = cleaned.trim_matches(|c: char| c.is_whitespace() || c == '.');
    if trimmed.is_empty() {
        "download.bin".to_string()
    } else {
        trimmed.to_string()
    }
}

/// The last path segment of a URL, percent-decoded, as the file's name.
pub fn name_from_url(url: &str) -> String {
    let without_scheme = url.split("://").nth(1).unwrap_or(url);
    let path = without_scheme
        .split(['?', '#'])
        .next()
        .unwrap_or_default()
        .split_once('/')
        .map(|(_, path)| path)
        .unwrap_or_default();
    let last = path.rsplit('/').find(|part| !part.is_empty());
    match last {
        Some(name) => sanitize_name(&percent_decode(name)),
        None => "download.bin".to_string(),
    }
}

/// The name the server itself asked for, out of `Content-Disposition`.
pub fn name_from_disposition(header: &str) -> Option<String> {
    let lower = header.to_ascii_lowercase();
    // The RFC 5987 form first: it carries the encoding, so it wins.
    let value = if let Some(at) = lower.find("filename*=utf-8''") {
        let rest = &header[at + "filename*=utf-8''".len()..];
        rest.split(';').next()?.trim().to_string()
    } else {
        let at = lower.find("filename=")?;
        let rest = header[at + "filename=".len()..].trim();
        let rest = rest.split(';').next()?.trim();
        rest.trim_matches('"').to_string()
    };
    let decoded = percent_decode(&value);
    if decoded.trim().is_empty() {
        None
    } else {
        Some(sanitize_name(&decoded))
    }
}

/// `%20` and its kin, which is all a URL path or a filename* carries.
fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or_default();
            if let Ok(byte) = u8::from_str_radix(hex, 16) {
                out.push(byte);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

/// How far along, as a whole percent, for a transfer whose size the server
/// may not have told us.
pub fn percent_done(done: u64, total: u64, finished: bool) -> u8 {
    if let Some(percent) = done.saturating_mul(100).checked_div(total) {
        return u8::try_from(percent.min(100)).unwrap_or(100);
    }
    if finished {
        100
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_http_addresses_are_fetched_and_a_torrent_is_recognised() {
        assert!(is_fetchable("https://example.test/a.zip"));
        assert!(is_fetchable("HTTP://example.test/a.zip"));
        assert!(!is_fetchable("ftp://example.test/a.zip"));
        assert!(!is_fetchable("magnet:?xt=urn:btih:abc"));
        assert!(!is_fetchable("file:///etc/passwd"));
        assert!(!is_fetchable(""));

        assert!(is_torrent("magnet:?xt=urn:btih:abc"));
        assert!(is_torrent("https://example.test/a.TORRENT?x=1"));
        assert!(!is_torrent("https://example.test/a.zip"));
    }

    #[test]
    fn a_name_is_one_file_in_one_folder() {
        assert_eq!(sanitize_name("game.pkg"), "game.pkg");
        // The separators become underscores and the leading dots go, so
        // what is left is one name in the folder the caller chose.
        assert_eq!(sanitize_name("../../etc/passwd"), "_.._etc_passwd");
        assert_eq!(sanitize_name("a\nb"), "a_b");
        assert_eq!(sanitize_name("  . . "), "download.bin");
        assert_eq!(sanitize_name(""), "download.bin");
    }

    #[test]
    fn the_name_comes_from_the_url_when_the_server_does_not_say() {
        assert_eq!(name_from_url("https://x.test/a/b/game.pkg"), "game.pkg");
        assert_eq!(name_from_url("https://x.test/a/My%20Game.pkg"), "My Game.pkg");
        assert_eq!(name_from_url("https://x.test/a/game.pkg?v=2#frag"), "game.pkg");
        assert_eq!(name_from_url("https://x.test/"), "download.bin");
        assert_eq!(name_from_url("https://x.test"), "download.bin");
        // A path that tries to climb out is still one name.
        assert_eq!(name_from_url("https://x.test/a/..%2Fb"), "_b");
    }

    #[test]
    fn the_server_may_name_the_file_itself() {
        assert_eq!(
            name_from_disposition("attachment; filename=\"My Game.pkg\"").as_deref(),
            Some("My Game.pkg")
        );
        assert_eq!(
            name_from_disposition("attachment; filename*=UTF-8''My%20Game.pkg").as_deref(),
            Some("My Game.pkg")
        );
        // A name with a path in it is one name here too.
        assert_eq!(
            name_from_disposition("attachment; filename=\"/etc/passwd\"").as_deref(),
            Some("_etc_passwd")
        );
        assert_eq!(name_from_disposition("inline"), None);
        assert_eq!(name_from_disposition("attachment; filename=\"\""), None);
    }

    #[test]
    fn progress_admits_when_the_size_is_unknown() {
        assert_eq!(percent_done(50, 200, false), 25);
        assert_eq!(percent_done(200, 200, false), 100);
        // More than the server promised is still a finished file.
        assert_eq!(percent_done(300, 200, false), 100);
        assert_eq!(percent_done(1_000, 0, false), 0);
        assert_eq!(percent_done(1_000, 0, true), 100);
    }
}
