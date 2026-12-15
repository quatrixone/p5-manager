//! What a download is, before anything is fetched: whether the address is one
//! this app will follow, what the file should be called, and how far along a
//! transfer is. The twin of the naming helpers in
//! `backend/src/routes/downloader.js`.

/// Where a finished download goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Destination {
    /// A folder on the machine running the core.
    Local,
    /// A folder on the console: the file is streamed there over FTP as it
    /// arrives, so nothing is written on this machine. A torrent is the
    /// exception - Transmission on the console fetches that itself.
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
    let after_host = without_scheme
        .split_once('/')
        .map(|(_, rest)| rest)
        .unwrap_or_default();
    let (path, query) = match after_host.split_once('?') {
        Some((path, query)) => (path, query.split('#').next().unwrap_or_default()),
        None => (after_host.split('#').next().unwrap_or_default(), ""),
    };
    // A host that hands the file over from a script says the name in the
    // query rather than in the path.
    for (key, value) in query.split('&').filter_map(|pair| pair.split_once('=')) {
        if ["filename", "file_name", "name", "file"].contains(&key) && !value.is_empty() {
            let named = sanitize_name(&percent_decode(value));
            if named != "download.bin" {
                return named;
            }
        }
    }
    let last = path.rsplit('/').find(|part| !part.is_empty());
    match last {
        // A path that ends in the name of the page is not a file's name.
        Some(name) if !NOT_A_NAME.contains(&name.to_ascii_lowercase().as_str()) => {
            sanitize_name(&percent_decode(name))
        }
        _ => "download.bin".to_string(),
    }
}

/// The last part of an address that is the page, not the file on it.
const NOT_A_NAME: [&str; 7] = [
    "file",
    "download",
    "uc",
    "view",
    "index.html",
    "index.php",
    "share",
];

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

/// How many HTTP connections a transfer streamed onto the console opens at
/// once. One connection is as fast as the file host lets it be, and the hosts
/// these files live on cap a single one; several ranges at a time is what
/// makes the difference. `STREAM_SEGMENT` is how much one of them fetches
/// before the next, and segments wait in memory to be written in order, so
/// the two numbers together bound how much memory a transfer takes.
pub const STREAM_WORKERS: usize = 4;
pub const STREAM_SEGMENT: u64 = 4 * 1024 * 1024;

/// The byte ranges still to fetch, in the order they have to be written. Each
/// is `(first, last)` as an HTTP `Range` header wants them - last included.
/// `from` is where to carry on, which is how an interrupted transfer picks up
/// what is already on the console.
pub fn segments(from: u64, total: u64, segment: u64) -> Vec<(u64, u64)> {
    if total == 0 || segment == 0 || from >= total {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut at = from;
    while at < total {
        let end = (at + segment).min(total) - 1;
        out.push((at, end));
        at = end + 1;
    }
    out
}

/// What a half-written file is called while it is being streamed. The name
/// the user asked for only appears once every byte is there, so an
/// interrupted transfer can never be mistaken for a finished game.
pub fn part_name(file: &str, job: &str) -> String {
    format!("{file}.{job}.ps5part")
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
    fn a_name_comes_from_the_query_when_the_path_is_only_a_page() {
        assert_eq!(
            name_from_url("https://host.test/d/Game%20One.pkg"),
            "Game One.pkg"
        );
        assert_eq!(
            name_from_url("https://host.test/get.php?filename=Game.rar&id=9"),
            "Game.rar"
        );
        // The page's own name is not the file's.
        assert_eq!(name_from_url("https://host.test/x/download"), "download.bin");
        assert_eq!(
            name_from_url("https://host.test/share/abc123/view"),
            "download.bin"
        );
        assert_eq!(name_from_url("https://host.test/"), "download.bin");
    }

    #[test]
    fn a_file_is_cut_into_ranges_that_cover_it_exactly_once() {
        assert_eq!(segments(0, 10, 4), vec![(0, 3), (4, 7), (8, 9)]);
        assert_eq!(segments(0, 8, 4), vec![(0, 3), (4, 7)]);
        assert_eq!(segments(0, 3, 4), vec![(0, 2)]);
        assert_eq!(segments(0, 1, 1), vec![(0, 0)]);
        // Carrying on from what is already there.
        assert_eq!(segments(4, 10, 4), vec![(4, 7), (8, 9)]);
        assert_eq!(segments(9, 10, 4), vec![(9, 9)]);
        // Nothing left to fetch, nothing to fetch at all, and a segment size
        // that would never end.
        assert!(segments(10, 10, 4).is_empty());
        assert!(segments(11, 10, 4).is_empty());
        assert!(segments(0, 0, 4).is_empty());
        assert!(segments(0, 10, 0).is_empty());
        // Every byte, in order, with no gap and no overlap.
        let ranges = segments(0, 1000, 64);
        assert_eq!(ranges.first(), Some(&(0, 63)));
        assert_eq!(ranges.last(), Some(&(960, 999)));
        assert!(ranges.windows(2).all(|two| two[1].0 == two[0].1 + 1));
    }

    #[test]
    fn a_half_written_file_is_named_so_it_cannot_be_taken_for_the_real_one() {
        assert_eq!(part_name("game.pkg", "dl-7"), "game.pkg.dl-7.ps5part");
    }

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
