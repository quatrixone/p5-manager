//! Where the file really is, when the user pasted the page they found it on.
//!
//! A file host hands out a share page, not a file. Each one says where the
//! file is in its own way: some in the address itself, some in a link on the
//! page, some only after a wait or a CAPTCHA that only a browser can pass.
//! This is the whole of that knowledge, with no I/O in it: the caller fetches
//! what these functions name.
//!
//! The hosts, their patterns and which of them allow only one connection
//! follow `resolver.py` of ChillQuant/direct-stream-ps5 (MIT), rewritten
//! here. The upstream project is Python and runs beside a console; this is
//! the same knowledge inside the core.

use regex::Regex;
use std::sync::OnceLock;

/// What a game, a package or an archive is called. Used to pick the one link
/// on a page that is the file.
const MEDIA: &str = r"(?:pkg|ffpkg|ffpfsc|exfat|ufs|bin|iso|img|tar|zip|rar|7z|001)";
/// The files a page about a game is really offering, preferred over an
/// archive or a screenshot pack when a page lists several.
const PRIMARY: [&str; 6] = [".ffpfsc", ".exfat", ".ufs", ".pkg", ".iso", ".bin"];

/// A compiled pattern, built once. Every pattern here is a literal in this
/// file, so one that does not compile is this module's own bug.
fn re(cache: &'static OnceLock<Regex>, pattern: &str) -> &'static Regex {
    cache.get_or_init(|| {
        #[allow(clippy::expect_used)]
        Regex::new(pattern).expect("a pattern in this file does not compile")
    })
}

macro_rules! pattern {
    ($name:ident, $source:expr) => {
        fn $name() -> &'static Regex {
            static CACHE: OnceLock<Regex> = OnceLock::new();
            re(&CACHE, $source)
        }
    };
}

pattern!(
    pixeldrain,
    r"(?i)^https?://(?:www\.)?pixeldrain\.com/u/([a-zA-Z0-9_-]+)"
);
pattern!(
    gdrive,
    r"(?i)drive\.google\.com/(?:file/d/|open\?id=|uc\?id=)([a-zA-Z0-9_-]+)"
);
pattern!(
    archive_file,
    r"(?i)^https?://(?:www\.)?archive\.org/details/([^/]+)/([^?#]+)"
);
pattern!(
    buzzheavier,
    r"(?i)^https?://(?:www\.)?(buzzheavier\.com|bzzhr\.to)/(?:f/)?([a-zA-Z0-9_-]+)/?$"
);
pattern!(
    akirabox,
    r"(?i)^https?://(?:www\.)?(?:akirabox\.to|akirabox\.com)/([a-zA-Z0-9_-]+)(?:/(?:file|download))?/?$"
);
pattern!(
    fileditch_files,
    r"(?i)^https?://(?:www\.)?fileditchfiles\.st/(?:d/|file/)?([^?#]+)"
);

/// The pages of a host that are not files, so an address that is one of them
/// is not turned into a download.
const NOT_A_FILE: [&str; 13] = [
    "premium",
    "developers",
    "blog",
    "contact-us",
    "terms",
    "privacy",
    "dmca",
    "login",
    "register",
    "offer",
    "ui",
    "user",
    "api",
];

/// The file an address names, where the address alone is enough. Nothing is
/// fetched: this is a rewrite, and the answer is the address to ask for.
pub fn pre_resolve(url: &str) -> String {
    let url = url.trim();
    if let Some(found) = pixeldrain().captures(url) {
        return format!("https://pixeldrain.com/api/file/{}", &found[1]);
    }
    if let Some(found) = gdrive().captures(url) {
        if !url.contains("export=download") {
            return format!("https://drive.google.com/uc?export=download&id={}", &found[1]);
        }
    }
    if let Some(found) = archive_file().captures(url) {
        return format!("https://archive.org/download/{}/{}", &found[1], &found[2]);
    }
    if let Some(found) = buzzheavier().captures(url) {
        return format!("https://{}/{}/download", &found[1], &found[2]);
    }
    if let Some(found) = akirabox().captures(url) {
        let id = &found[1];
        if !NOT_A_FILE.contains(&id.to_ascii_lowercase().as_str()) {
            return format!("https://akirabox.to/api/files/{id}/download");
        }
    }
    if let Some(found) = fileditch_files().captures(url) {
        return format!("https://new.fileditch.com/{}", &found[1]);
    }
    // Rootz answers on the bare host only.
    if url.to_ascii_lowercase().contains("www.rootz.so") {
        return url.replacen("www.rootz.so", "rootz.so", 1);
    }
    url.to_string()
}

/// The host of an address, lowercased, or nothing when it has none.
fn host_of(url: &str) -> String {
    url.split("://")
        .nth(1)
        .unwrap_or(url)
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase()
}

/// The host with the digits a mirror domain uses in place of letters put back,
/// so `vik1ngf1le.online` is recognised as the VikingFile it is. Matching a
/// host family checks this as well as the real host, never instead of it.
fn host_family(url: &str) -> String {
    host_of(url)
        .replace('1', "i")
        .replace('0', "o")
        .replace('3', "e")
        .replace('4', "a")
        .replace('5', "s")
}

/// The path of an address, without its host or query.
fn url_path(url: &str) -> String {
    let after_host = url
        .split("://")
        .nth(1)
        .unwrap_or(url)
        .split_once('/')
        .map(|(_, path)| path)
        .unwrap_or_default();
    after_host
        .split(['?', '#'])
        .next()
        .unwrap_or_default()
        .to_string()
}

/// `&amp;` and `\/` as a page writes them, written back.
fn plain(link: &str) -> String {
    link.replace("&amp;", "&").replace("\\/", "/")
}

/// A link on a page, made absolute against the page it was on.
fn beside(page_url: &str, link: &str) -> String {
    let link = plain(link);
    if link.starts_with("http://") || link.starts_with("https://") {
        return link;
    }
    let scheme = if page_url.starts_with("http://") {
        "http"
    } else {
        "https"
    };
    let host = host_of(page_url);
    if link.starts_with('/') {
        return format!("{scheme}://{host}{link}");
    }
    let folder = page_url
        .split(['?', '#'])
        .next()
        .unwrap_or(page_url)
        .rsplit_once('/')
        .map(|(head, _)| head.to_string())
        .unwrap_or_else(|| format!("{scheme}://{host}"));
    format!("{folder}/{link}")
}

/// The first group of the first match, as a link beside the page.
fn first(page_url: &str, html: &str, pattern: &str) -> Option<String> {
    #[allow(clippy::expect_used)]
    let found = Regex::new(pattern).expect("a pattern in this file does not compile");
    found
        .captures(html)
        .and_then(|caps| caps.get(1))
        .map(|one| beside(page_url, one.as_str()))
}

/// The file a share page points at, host by host, and then by what any page
/// that offers a file looks like. `page_url` is the page this HTML came from,
/// so a link on it that is relative still comes back whole.
pub fn from_page(page_url: &str, html: &str) -> Option<String> {
    if html.is_empty() {
        return None;
    }
    let host = host_of(page_url);
    let family = host_family(page_url);
    let at = |needle: &str| host.contains(needle) || family.contains(needle);
    let media = MEDIA;

    if at("mediafire.com") {
        for pattern in [
            r#"(?i)id=["']downloadButton["'][^>]*href=["'](https?://[^"']+)["']"#,
            r#"(?i)aria-label=["']Download file["'][^>]*href=["'](https?://[^"']+)["']"#,
            r#"(?i)href=["'](https?://download[^"']+\.mediafire\.com/[^"']+)["']"#,
            r#"(?i)href=["'](https?://[^"']+)["'][^>]*id=["']downloadButton["']"#,
        ] {
            if let Some(link) = first(page_url, html, pattern) {
                return Some(link);
            }
        }
    }
    if at("archive.org") {
        let listed = format!(
            r#"(?i)href=["']((?:https?://(?:www\.)?archive\.org)?/download/[^"']+\.{media}(?:\?[^"']*)?)["']"#
        );
        let any = format!(r#"(?i)<a[^>]*href=["']([^"']+\.{media}(?:\?[^"']*)?)["']"#);
        if let Some(link) = best_of(page_url, html, &listed).or_else(|| best_of(page_url, html, &any)) {
            return Some(link);
        }
    }
    if at("buzzheavier.com") || at("bzzhr.to") {
        if let Some(link) = first(
            page_url,
            html,
            r#"href=["'](https?://[a-zA-Z0-9.-]*buzzheavier\.com/[^"']+)["']"#,
        ) {
            return Some(link);
        }
        if let Some(link) = first(
            page_url,
            html,
            r#"(?:hx-get|hx-post|href)=["']([^"']*/download[^"']*)["']"#,
        ) {
            return Some(link);
        }
    }
    if at("1fichier.com") {
        if let Some(link) = first(
            page_url,
            html,
            r#"href=["'](https?://[a-zA-Z0-9.-]+\.1fichier\.com/[^"']+)["']"#,
        ) {
            return Some(link);
        }
        if let Some(link) = first(
            page_url,
            html,
            r#"<a[^>]*class=["'][^"']*btn-orange[^"']*["'][^>]*href=["'](https?://[^"']+)["']"#,
        ) {
            return Some(link);
        }
    }
    if at("krakenfiles.com") {
        for pattern in [
            r#"(?i)<a[^>]*id=["']downloadButton["'][^>]*href=["']([^"']+)["']"#,
            r#"(?i)href=["'](https?://[a-zA-Z0-9.-]*krakenfiles\.com/download/[^"']+)["']"#,
        ] {
            if let Some(link) = first(page_url, html, pattern) {
                return Some(link);
            }
        }
    }
    if at("qiwi.") {
        let pattern =
            format!(r#"(?i)href=["'](https?://[a-zA-Z0-9.-]*qiwi\.[a-z]+/[^"']+\.{media}(?:\?[^"']*)?)["']"#);
        if let Some(link) = first(page_url, html, &pattern) {
            return Some(link);
        }
    }
    if at("send.cm") {
        let pattern =
            format!(r#"(?i)href=["'](https?://[a-zA-Z0-9.-]*send\.cm/[^"']+\.{media}(?:\?[^"']*)?)["']"#);
        if let Some(link) = first(page_url, html, &pattern) {
            return Some(link);
        }
    }
    if at("google.com") || at("googleusercontent.com") {
        if let Some(link) = first(
            page_url,
            html,
            r#"(?i)id=["']uc-download-link["'][^>]*href=["']([^"']+)["']"#,
        ) {
            return Some(link);
        }
        // The virus warning is a form, and its hidden fields are the answer.
        if let Some(action) = first(page_url, html, r#"(?i)<form[^>]*action=["']([^"']+)["']"#) {
            #[allow(clippy::expect_used)]
            let field = Regex::new(r#"(?i)<input[^>]*name=["']([^"']+)["'][^>]*value=["']([^"']*)["']"#)
                .expect("a pattern in this file does not compile");
            let fields: Vec<String> = field
                .captures_iter(html)
                .map(|caps| format!("{}={}", &caps[1], &caps[2]))
                .collect();
            if fields
                .iter()
                .any(|one| one.starts_with("confirm=") || one.starts_with("id="))
            {
                let joined = fields.join("&");
                let mark = if action.contains('?') { "&" } else { "?" };
                return Some(format!("{action}{mark}{joined}"));
            }
        }
    }
    if at("gofile.io") {
        if let Some(link) = first(page_url, html, r#""link":\s*"(https?://store[^"]+)""#) {
            return Some(link);
        }
    }
    if at("rootz.so") {
        for pattern in [
            r#"href=["'](/api/files/proxy-download/[^"']+)["']"#,
            r#"href=["'](https?://[a-zA-Z0-9.-]*alcyone\.so/[^"']+)["']"#,
        ] {
            if let Some(link) = first(page_url, html, pattern) {
                return Some(link);
            }
        }
    }
    if at("akirabox.to") || at("akirabox.com") {
        for pattern in [
            r#"href=["'](/api/files/[a-zA-Z0-9_-]+/download(?:\?[^"']*)?)["']"#,
            r#"href=["'](https?://(?:storage|cdn|files)[a-zA-Z0-9.-]*akirabox\.[a-z]+/[^"']+)["']"#,
        ] {
            if let Some(link) = first(page_url, html, pattern) {
                return Some(link);
            }
        }
        // Nothing on the page: the address itself carries the file's id.
        if let Some(id) = url_path(page_url)
            .split('/')
            .find(|part| !part.is_empty() && !NOT_A_FILE.contains(&part.to_ascii_lowercase().as_str()))
        {
            return Some(format!("https://akirabox.to/api/files/{id}/download"));
        }
    }
    if at("datanodes.to") {
        if let Some(link) = first(
            page_url,
            html,
            r#"href=["'](https?://[a-zA-Z0-9.-]*datanodes\.to/d/[^"']+)["']"#,
        ) {
            return Some(link);
        }
        let any = format!(r#"(?i)href=["'](https?://[^"']+\.{media}(?:\?[^"']*)?)["']"#);
        if let Some(link) = first(page_url, html, &any) {
            return Some(link);
        }
    }
    if at("vikingfile") {
        for pattern in [
            r#"["']link["']:\s*["'](https?://[^"']+)["']"#,
            r#"id=["']download-link["'][^>]*href=["'](https?://[^"']+)["']"#,
        ] {
            if let Some(link) = first(page_url, html, pattern) {
                return Some(link);
            }
        }
    }
    if at("fileditch") {
        for pattern in [
            format!(
                r#"(?i)href=["'](https?://(?:files|new)\.fileditch\.com/[^"']+\.{media}(?:\?[^"']*)?)["']"#
            ),
            r#"(?i)href=["'](https?://(?:files|new)\.fileditch\.com/[^"']+)["']"#.to_string(),
        ] {
            if let Some(link) = first(page_url, html, &pattern) {
                return Some(link);
            }
        }
    }

    // Any page: a redirect it asks the browser to follow.
    if let Some(link) = first(
        page_url,
        html,
        r#"(?i)<meta[^>]*http-equiv=["']refresh["'][^>]*content=["'][^"']*url=([^"'>\s]+)"#,
    ) {
        return Some(link);
    }
    // Any page: the links on it that are named like the file.
    let anchors = format!(r#"(?i)<a[^>]*href=["'](https?://[^"']+\.{media}(?:\?[^"']*)?)["']"#);
    let relative = format!(r#"(?i)<a[^>]*href=["'](/[^"']+\.{media}(?:\?[^"']*)?)["']"#);
    if let Some(link) = best_of(page_url, html, &anchors).or_else(|| best_of(page_url, html, &relative)) {
        return Some(link);
    }
    // Any page: a link the page itself marks as a download.
    first(
        page_url,
        html,
        r#"(?i)<a[^>]*download(?:\s*=\s*["'][^"']*["'])?[^>]*href=["'](https?://[^"']+)["']"#,
    )
}

/// Of the links a pattern finds, the one that is the game rather than its
/// extras: a disc image or a package before an archive.
fn best_of(page_url: &str, html: &str, pattern: &str) -> Option<String> {
    #[allow(clippy::expect_used)]
    let found = Regex::new(pattern).expect("a pattern in this file does not compile");
    let links: Vec<String> = found
        .captures_iter(html)
        .filter_map(|caps| caps.get(1))
        .map(|one| beside(page_url, one.as_str()))
        .collect();
    links
        .iter()
        .find(|link| {
            let path = link
                .split(['?', '#'])
                .next()
                .unwrap_or_default()
                .to_ascii_lowercase();
            PRIMARY.iter().any(|ending| path.ends_with(ending))
        })
        .or_else(|| links.first())
        .cloned()
}

/// Hosts that answer where the file is in JSON instead of on a page. The
/// answer is the address to ask; `url` in what comes back is the file.
///
/// mocha.my is the one that needs it: its share page asks its own API, and
/// the file's address never appears in the HTML. A share that does not
/// insist on the ticket its page's widget issues answers here with the file,
/// and one that does insist says so plainly, which is better than a page
/// with nothing in it.
pub fn json_step(url: &str, key: Option<&str>) -> Option<String> {
    let host = host_of(url);
    if host.contains("mocha.my") {
        let code = share_code(url)?;
        let key = key
            .filter(|key| !key.is_empty())
            .map(|key| format!("&accessToken={}", escape(key)))
            .unwrap_or_default();
        return Some(format!(
            "https://api.mocha.my/api/shares/{code}/download?format=json{key}"
        ));
    }
    None
}

/// The code in a `/share/...` address.
fn share_code(url: &str) -> Option<&str> {
    url.split("/share/")
        .nth(1)?
        .split(['/', '?', '#'])
        .next()
        .filter(|code| !code.is_empty())
}

/// A value put in a query string: only what a token or a name can hold is
/// kept as it is, and everything else becomes its percent escape.
fn escape(value: &str) -> String {
    value
        .bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (byte as char).to_string(),
            other => format!("%{other:02X}"),
        })
        .collect()
}

/// Where to send the password of a share that is locked. What comes back
/// carries a key, which `token_in_json` reads and `json_step` then carries.
/// The password goes in a JSON body as `{"password": "..."}`.
pub fn password_step(url: &str) -> Option<String> {
    if host_of(url).contains("mocha.my") {
        let code = share_code(url)?;
        return Some(format!("https://api.mocha.my/api/shares/{code}/verify-password"));
    }
    None
}

/// The key a host answered with, to carry into the request that follows.
pub fn token_in_json(body: &str) -> Option<String> {
    let parsed: serde_json::Value = serde_json::from_str(body).ok()?;
    ["accessToken", "access_token", "token"]
        .iter()
        .find_map(|key| {
            parsed
                .get(*key)
                .or_else(|| parsed.get("data").and_then(|data| data.get(*key)))
                .and_then(serde_json::Value::as_str)
        })
        .map(str::to_string)
}

/// Rootz tells its own page a short id and a token that goes with it, and
/// says which file that is only when both come back. The answer carries
/// `fileId`, which `rootz_file` turns into the address of the file.
pub fn rootz_step(page_url: &str, html: &str) -> Option<(String, Vec<(&'static str, String)>)> {
    if !host_of(page_url).contains("rootz.so") {
        return None;
    }
    let found = {
        static CACHE: OnceLock<Regex> = OnceLock::new();
        re(
            &CACHE,
            r#"(?s)shortId["\':\s]+([a-zA-Z0-9_-]+).*?pageToken["\':\s]+([a-zA-Z0-9_.-]+)"#,
        )
    }
    .captures(html)?;
    Some((
        format!(
            "https://rootz.so/api/files/download-by-short?shortId={}",
            escape(&found[1])
        ),
        vec![
            ("X-Page-Token", found[2].to_string()),
            ("Referer", page_url.to_string()),
        ],
    ))
}

/// The file Rootz named, as an address.
pub fn rootz_file(json: &str) -> Option<String> {
    let parsed: serde_json::Value = serde_json::from_str(json).ok()?;
    let id = parsed
        .get("data")
        .and_then(|data| data.get("fileId"))
        .or_else(|| parsed.get("fileId"))
        .and_then(serde_json::Value::as_str)?;
    Some(format!("https://rootz.so/api/files/proxy-download/{id}"))
}

/// The file's address in what a host's API answered. `url` is where every
/// one of them puts it, at the top or under `data`.
pub fn url_in_json(body: &str) -> Option<String> {
    let parsed: serde_json::Value = serde_json::from_str(body).ok()?;
    ["url", "link", "downloadUrl"]
        .iter()
        .find_map(|key| {
            parsed
                .get(*key)
                .or_else(|| parsed.get("data").and_then(|data| data.get(*key)))
                .and_then(serde_json::Value::as_str)
        })
        .map(str::to_string)
}

/// What to send with a request to a file host. Several of them hand over
/// nothing without the page the link was on, and several turn away anything
/// that does not look like a browser. `identity` matters as much as the rest:
/// a compressed answer would not match the byte ranges this app asks for.
///
/// The header set and the hosts that need a page of their own are
/// `get_request_headers_for_url` of ChillQuant/direct-stream-ps5 (MIT).
pub fn headers_for(url: &str) -> Vec<(&'static str, String)> {
    let mut headers = vec![
        ("User-Agent", BROWSER_AGENT.to_string()),
        ("Accept", "*/*".to_string()),
        ("Accept-Language", "en-US,en;q=0.9".to_string()),
        ("Accept-Encoding", "identity".to_string()),
    ];
    if let Some(referer) = referer_for(url) {
        headers.push(("Referer", referer));
    }
    headers
}

/// What this app says it is to a file host. A plain library name is turned
/// away by several of them.
pub const BROWSER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/128.0.0.0 Safari/537.36";

/// The page a host expects a request for its file to have come from.
fn referer_for(url: &str) -> Option<String> {
    let host = host_of(url);
    if host.is_empty() {
        return None;
    }
    let family = host_family(url);
    let at = |needle: &str| host.contains(needle) || family.contains(needle);
    let known = if at("datanodes.to") {
        "https://datanodes.to/"
    } else if at("rootz.so") || at("alcyone.so") {
        "https://rootz.so/"
    } else if at("vikingfile") {
        "https://vikingfile.com/"
    } else if at("akirabox") {
        "https://akirabox.to/"
    } else if at("fileditch") {
        "https://new.fileditch.com/"
    } else if at("mediafire.com") {
        "https://www.mediafire.com/"
    } else if at("1fichier.com") {
        "https://1fichier.com/"
    } else if at("mocha.my") {
        "https://mocha.my/"
    } else if at("torbox") || at("tb-cdn") {
        "https://torbox.app/"
    } else if at("real-debrid.com") || at("rdb.gg") {
        "https://real-debrid.com/"
    } else if at("alldebrid") {
        "https://alldebrid.com/"
    } else {
        return Some(format!("https://{host}/"));
    };
    Some(known.to_string())
}

/// Whether this host gives a free user one connection at a time. Asking for
/// several gets the extra ones refused, or - worse, on a host whose link is
/// single-use - the whole transfer cut off.
pub fn single_connection(url: &str) -> bool {
    let host = host_of(url);
    let family = host_family(url);
    [
        "torbox",
        "tb-cdn",
        "real-debrid",
        "alldebrid",
        "debrid-link",
        "premiumize",
        "pikpak",
        "datanodes.to",
        "vikingfile",
        "akirabox.to",
        "akirabox.com",
        "fileditchfiles.st",
        "fileditch.com",
        "1fichier.com",
        "rapidgator.net",
        "ddownload.com",
        "katfile.com",
        "nitroflare.com",
        "mypikpak.com",
    ]
    .iter()
    .any(|known| host.contains(known) || family.contains(known))
}

/// What to tell the user when a host will not hand the file to anything but a
/// browser: a wait, a CAPTCHA, or a check this app cannot pass. The way round
/// it is always the same, so the hint says it.
pub fn browser_hint(url: &str) -> Option<&'static str> {
    let host = host_of(url);
    let family = host_family(url);
    let known: [(&str, &str); 13] = [
        (
            "1fichier.com",
            "1fichier makes a free download wait before it hands over the file.",
        ),
        (
            "buzzheavier.com",
            "BuzzHeavier's page is behind a Cloudflare check.",
        ),
        ("bzzhr.to", "BuzzHeavier's page is behind a Cloudflare check."),
        ("rapidgator.net", "Rapidgator asks for a CAPTCHA."),
        (
            "ddownload.com",
            "DDownload asks for a CAPTCHA, or a premium direct link.",
        ),
        (
            "mega.nz",
            "MEGA decrypts the file in the browser, so only a browser or the MEGA API can fetch it.",
        ),
        ("katfile.com", "Katfile asks for a CAPTCHA."),
        ("nitroflare.com", "Nitroflare asks for a CAPTCHA."),
        (
            "uploadhaven.com",
            "UploadHaven waits fifteen seconds before it makes a link.",
        ),
        ("datanodes.to", "DataNodes makes the link after a countdown."),
        (
            "vikingfile",
            "VikingFile makes the link after a Cloudflare Turnstile.",
        ),
        ("akirabox", "AkiraBox's page is behind a Cloudflare check."),
        (
            "mocha.my",
            "mocha.my hands a share out only to its own page, which gets a ticket from the widget \
             on it. A permanent direct link (mocha.my/dl/...) needs none of that, if whoever \
             uploaded it made one.",
        ),
    ];
    known
        .iter()
        .find(|(needle, _)| host.contains(needle) || family.contains(needle))
        .map(|(_, hint)| *hint)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mirror_domain_counts_as_the_host_it_mirrors() {
        let mirror = "https://vik1ngf1le.online/f/ltscRVlFlq";
        assert!(browser_hint(mirror).unwrap_or_default().contains("Turnstile"));
        assert!(single_connection(mirror));
        assert_eq!(
            headers_for(mirror)
                .into_iter()
                .find(|(name, _)| *name == "Referer")
                .map(|(_, value)| value),
            Some("https://vikingfile.com/".to_string())
        );
        // A host that only looks like one of ours after folding must not match.
        assert!(browser_hint("https://example.test/f/abc").is_none());
    }

    #[test]
    fn an_address_that_already_says_where_the_file_is_is_rewritten() {
        assert_eq!(
            pre_resolve("https://pixeldrain.com/u/abc123"),
            "https://pixeldrain.com/api/file/abc123"
        );
        assert_eq!(
            pre_resolve("https://drive.google.com/file/d/1AbC_d-9/view?usp=sharing"),
            "https://drive.google.com/uc?export=download&id=1AbC_d-9"
        );
        assert_eq!(
            pre_resolve("https://archive.org/details/an-item/game.pkg"),
            "https://archive.org/download/an-item/game.pkg"
        );
        assert_eq!(
            pre_resolve("https://buzzheavier.com/f/xY9z"),
            "https://buzzheavier.com/xY9z/download"
        );
        assert_eq!(
            pre_resolve("https://akirabox.to/aBc123/file"),
            "https://akirabox.to/api/files/aBc123/download"
        );
        assert_eq!(
            pre_resolve("https://fileditchfiles.st/d/folder/game.zip"),
            "https://new.fileditch.com/folder/game.zip"
        );
        assert_eq!(
            pre_resolve("https://www.rootz.so/f/abc"),
            "https://rootz.so/f/abc"
        );
        // A host's own pages are not files, and an ordinary address is left
        // exactly as it was.
        assert_eq!(
            pre_resolve("https://akirabox.to/premium"),
            "https://akirabox.to/premium"
        );
        assert_eq!(
            pre_resolve("https://example.test/game.pkg"),
            "https://example.test/game.pkg"
        );
        assert_eq!(
            pre_resolve("https://drive.google.com/uc?export=download&id=1AbC"),
            "https://drive.google.com/uc?export=download&id=1AbC"
        );
    }

    #[test]
    fn the_file_a_share_page_points_at_is_found_on_it() {
        // MediaFire's own download button.
        assert_eq!(
            from_page(
                "https://www.mediafire.com/file/abc/Game.zip/file",
                r#"<a id="downloadButton" href="https://download2231.mediafire.com/abc/Game.zip">Download</a>"#
            )
            .as_deref(),
            Some("https://download2231.mediafire.com/abc/Game.zip")
        );
        // GoFile puts it in the JSON its page carries.
        assert_eq!(
            from_page(
                "https://gofile.io/d/abc",
                r#"{"link": "https://store1.gofile.io/download/x/Game.rar"}"#
            )
            .as_deref(),
            Some("https://store1.gofile.io/download/x/Game.rar")
        );
        // 1fichier's orange button.
        assert_eq!(
            from_page(
                "https://1fichier.com/?abc",
                r#"<a class="ok btn-general btn-orange" href="https://a1.1fichier.com/p1234">Download</a>"#
            )
            .as_deref(),
            Some("https://a1.1fichier.com/p1234")
        );
        // Rootz answers on a path of its own.
        assert_eq!(
            from_page(
                "https://rootz.so/f/abc",
                r#"<a href="/api/files/proxy-download/9">Get</a>"#
            )
            .as_deref(),
            Some("https://rootz.so/api/files/proxy-download/9")
        );
        // Google Drive's virus warning, which is a form.
        let drive = from_page(
            "https://drive.google.com/uc?export=download&id=1AbC",
            r#"<form action="https://drive.usercontent.google.com/download"><input name="id" value="1AbC"><input name="confirm" value="t"></form>"#,
        );
        assert_eq!(
            drive.as_deref(),
            Some("https://drive.usercontent.google.com/download?id=1AbC&confirm=t")
        );
        // Archive.org lists everything; the disc image wins over the extras.
        assert_eq!(
            from_page(
                "https://archive.org/download/an-item/",
                r#"<a href="/download/an-item/extras.zip">x</a><a href="/download/an-item/Game.ffpfsc">y</a>"#
            )
            .as_deref(),
            Some("https://archive.org/download/an-item/Game.ffpfsc")
        );
        // A host nobody wrote a rule for: the page's own file link.
        assert_eq!(
            from_page(
                "https://unknown.test/x",
                r#"<script src="https://cdn.test/a.js"></script><a href="https://dl.unknown.test/Game.pkg">Download</a>"#
            )
            .as_deref(),
            Some("https://dl.unknown.test/Game.pkg")
        );
        // A page that only redirects.
        assert_eq!(
            from_page(
                "https://unknown.test/x",
                r#"<meta http-equiv="refresh" content="0;url=/files/Game.iso">"#
            )
            .as_deref(),
            Some("https://unknown.test/files/Game.iso")
        );
        // Nothing on the page is a file.
        assert_eq!(from_page("https://unknown.test/x", "<p>no files here</p>"), None);
        assert_eq!(from_page("https://unknown.test/x", ""), None);
    }

    #[test]
    fn a_host_that_answers_in_json_is_asked_in_json() {
        assert_eq!(
            json_step("https://mocha.my/share/AbC123", None),
            Some("https://api.mocha.my/api/shares/AbC123/download?format=json".into())
        );
        // A share that was locked is asked again with the key it gave back.
        assert_eq!(
            json_step("https://mocha.my/share/AbC123", Some("k/1+2")),
            Some("https://api.mocha.my/api/shares/AbC123/download?format=json&accessToken=k%2F1%2B2".into())
        );
        assert_eq!(
            password_step("https://mocha.my/share/AbC123"),
            Some("https://api.mocha.my/api/shares/AbC123/verify-password".into())
        );
        assert_eq!(
            token_in_json(r#"{"accessToken":"abc.def"}"#).as_deref(),
            Some("abc.def")
        );
        assert_eq!(token_in_json(r#"{"error":"Wrong password"}"#), None);
        // A permanent direct link is the file already, and so is anything
        // else on that host.
        assert_eq!(json_step("https://mocha.my/dl/AbC123", None), None);
        assert_eq!(json_step("https://mocha.my/share/", None), None);
        assert_eq!(json_step("https://example.test/share/AbC123", None), None);

        // Rootz: the page carries the two things its API asks for.
        let (asked, headers) = rootz_step(
            "https://rootz.so/f/abc",
            r#"{"shortId":"abc123","x":1,"pageToken":"tok.en-1"}"#,
        )
        .unwrap();
        assert_eq!(
            asked,
            "https://rootz.so/api/files/download-by-short?shortId=abc123"
        );
        assert!(headers
            .iter()
            .any(|(name, value)| *name == "X-Page-Token" && value == "tok.en-1"));
        assert_eq!(
            rootz_file(r#"{"data":{"fileId":"9xy"}}"#).as_deref(),
            Some("https://rootz.so/api/files/proxy-download/9xy")
        );
        assert_eq!(
            rootz_step("https://example.test/f/abc", "shortId pageToken"),
            None
        );

        assert_eq!(
            url_in_json(r#"{"url":"https://s1.mocha.my/x/Game.pkg?sig=1"}"#).as_deref(),
            Some("https://s1.mocha.my/x/Game.pkg?sig=1")
        );
        assert_eq!(
            url_in_json(r#"{"data":{"url":"https://s1.mocha.my/x/Game.pkg"}}"#).as_deref(),
            Some("https://s1.mocha.my/x/Game.pkg")
        );
        // What a host says when it will not: no address in it.
        assert_eq!(url_in_json(r#"{"error":"Verification required"}"#), None);
        assert_eq!(url_in_json("<html>"), None);
    }

    #[test]
    fn a_host_that_wants_the_page_it_came_from_gets_it() {
        let sent = |url: &str| -> Vec<(String, String)> {
            headers_for(url)
                .into_iter()
                .map(|(name, value)| (name.to_string(), value))
                .collect()
        };
        let referer = |url: &str| -> Option<String> {
            sent(url)
                .into_iter()
                .find(|(name, _)| name == "Referer")
                .map(|(_, value)| value)
        };
        assert_eq!(
            referer("https://download2231.mediafire.com/abc/Game.zip").as_deref(),
            Some("https://www.mediafire.com/")
        );
        assert_eq!(
            referer("https://datanodes.to/d/abc").as_deref(),
            Some("https://datanodes.to/")
        );
        assert_eq!(
            referer("https://mocha.my/dl/abc").as_deref(),
            Some("https://mocha.my/")
        );
        // Anything else is sent its own host, which is what a browser does.
        assert_eq!(
            referer("https://example.test/a/game.pkg").as_deref(),
            Some("https://example.test/")
        );
        // Every request looks like a browser, and asks for the bytes as they
        // are: a compressed answer would not match the ranges asked for.
        let all = sent("https://example.test/a/game.pkg");
        assert!(all
            .iter()
            .any(|(name, value)| name == "User-Agent" && value.contains("Chrome/")));
        assert!(all
            .iter()
            .any(|(name, value)| name == "Accept-Encoding" && value == "identity"));
    }

    #[test]
    fn a_host_that_allows_one_connection_is_known() {
        assert!(single_connection("https://1fichier.com/?abc"));
        assert!(single_connection("https://datanodes.to/d/abc"));
        assert!(single_connection("https://my.torbox.app/x"));
        assert!(!single_connection("https://pixeldrain.com/api/file/abc"));
        assert!(!single_connection("https://example.test/game.pkg"));
    }

    #[test]
    fn a_host_only_a_browser_can_get_past_says_so() {
        assert!(browser_hint("https://1fichier.com/?abc").is_some_and(|hint| hint.contains("wait")));
        assert!(browser_hint("https://mega.nz/file/abc").is_some_and(|hint| hint.contains("browser")));
        assert_eq!(browser_hint("https://pixeldrain.com/u/abc"), None);
    }
}
