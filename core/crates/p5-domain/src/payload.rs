//! What counts as a payload, and what a file name says about it. Pure rules:
//! the same ones the Node backend applies when it scans the payloads folder.

/// The formats a console's loaders accept.
pub const PAYLOAD_EXTENSIONS: &[&str] = &["elf", "bin", "lua"];

pub fn is_payload(filename: &str) -> bool {
    extension(filename)
        .map(|e| PAYLOAD_EXTENSIONS.contains(&e.as_str()))
        .unwrap_or(false)
}

pub fn extension(filename: &str) -> Option<String> {
    filename.rsplit_once('.').map(|(_, ext)| ext.to_ascii_lowercase())
}

/// Which console a payload is for, as far as its name gives it away. `None`
/// means "could be either" - the user picks, and nothing is guessed into the
/// wrong platform's list.
pub fn infer_console_type(filename: &str) -> Option<&'static str> {
    let name = filename.to_ascii_lowercase();
    // A .lua chain is the PS5's, GoldHEN's .bin payloads are the PS4's.
    match extension(&name).as_deref() {
        Some("lua") => return Some("ps5"),
        Some("bin") => return Some("ps4"),
        _ => {}
    }
    if name.contains("ps5") || name.contains("etahen") || name.contains("elfldr") {
        return Some("ps5");
    }
    if name.contains("ps4") || name.contains("goldhen") || name.contains("offact") {
        return Some("ps4");
    }
    None
}

/// The port a payload is sent to when the caller names none: the PS5's elfldr,
/// or GoldHEN on a PS4.
pub fn default_port(console_type: Option<&str>) -> u16 {
    match console_type {
        Some("ps4") => 9020,
        _ => 9021,
    }
}

/// One payload the app builds itself (`p5managerclient/`). They are not
/// fetched from anywhere: the built files ship beside the core, and are put in
/// the payload library when they are not there. `version` is what makes an
/// older copy on disk be replaced.
pub struct Vendored {
    pub filename: &'static str,
    /// The folder it is built in, for a checkout rather than an image.
    pub dir: &'static str,
    pub console_type: &'static str,
    pub version: Option<&'static str>,
}

pub const VENDORED: &[Vendored] = &[
    Vendored {
        filename: "rp-get-pin-ps4.bin",
        dir: "rp-get-pin-ps4",
        console_type: "ps4",
        version: Some("3"),
    },
    Vendored {
        filename: "offact-ps4.bin",
        dir: "offact-ps4",
        console_type: "ps4",
        version: Some("2"),
    },
    Vendored {
        filename: "rp-get-pin.elf",
        dir: "rp-get-pin",
        console_type: "ps5",
        version: None,
    },
    Vendored {
        filename: "offact.elf",
        dir: "offact",
        console_type: "ps5",
        version: Some("2"),
    },
    Vendored {
        filename: "pkg-install.elf",
        dir: "pkg-install",
        console_type: "ps5",
        version: None,
    },
    Vendored {
        filename: "save-mounter.elf",
        dir: "save-mounter",
        console_type: "ps5",
        version: None,
    },
    Vendored {
        filename: "save-mounter-ps4.bin",
        dir: "save-mounter-ps4",
        console_type: "ps4",
        version: None,
    },
    Vendored {
        filename: "keepawake.elf",
        dir: "keepawake",
        console_type: "ps5",
        // 2: calls sceSystemServicePowerTick through the SDK's stub. v1 tried
        // to load the module at runtime and never came back, so it never
        // opened its port - an installation that has v1 needs this copy.
        version: Some("2"),
    },
    Vendored {
        filename: "keepawake-ps4.bin",
        dir: "keepawake-ps4",
        console_type: "ps4",
        version: Some("1"),
    },
    Vendored {
        filename: "ps5-dump-forge.elf",
        dir: "forge",
        console_type: "ps5",
        version: Some("0.5.7"),
    },
];

/// A file name without the version in it: `zftpd-ps5-v1.5.0.elf` and
/// `zftpd-ps5-v1.6.0.elf` are the same payload, one release apart.
pub fn strip_version(name: &str) -> String {
    let chars: Vec<char> = name.to_ascii_lowercase().chars().collect();
    let mut out = String::new();
    let mut at = 0;
    while at < chars.len() {
        match version_at(&chars, at) {
            Some(end) => at = end,
            None => {
                out.push(chars[at]);
                at += 1;
            }
        }
    }
    out
}

/// Where the version that starts at `start` ends, if one does: an optional
/// separator and `v`, then numbers with at least one dot between them, then
/// whatever is stuck to it (`1.7beta3`).
fn version_at(chars: &[char], start: usize) -> Option<usize> {
    let mut at = start;
    if matches!(chars.get(at), Some('-' | '_' | '.')) {
        at += 1;
    }
    if chars.get(at) == Some(&'v') {
        at += 1;
    }
    let digits = at;
    while chars.get(at).is_some_and(char::is_ascii_digit) {
        at += 1;
    }
    if at == digits {
        return None;
    }
    let mut groups = 0;
    while chars.get(at) == Some(&'.') && chars.get(at + 1).is_some_and(char::is_ascii_digit) {
        at += 1;
        while chars.get(at).is_some_and(char::is_ascii_digit) {
            at += 1;
        }
        groups += 1;
    }
    if groups == 0 {
        return None;
    }
    while chars.get(at).is_some_and(char::is_ascii_alphanumeric) {
        at += 1;
    }
    Some(at)
}

/// Which console an asset's name is for, as far as it says.
pub fn platform_of(name: &str) -> Option<&'static str> {
    let name = name.to_ascii_lowercase();
    if name.contains("ps5") || name.contains("prospero") {
        Some("ps5")
    } else if name.contains("ps4") || name.contains("orbis") {
        Some("ps4")
    } else {
        None
    }
}

/// The asset of a new release that replaces an installed file - or nothing,
/// when the release holds no safe replacement, which the caller reports
/// instead of guessing. A looser match never crosses platforms: that is how a
/// PS5 payload once ended up replaced by the PS4 build of the same release.
pub fn pick_release_asset<'a>(
    assets: &'a [serde_json::Value],
    old_name: &str,
) -> Option<&'a serde_json::Value> {
    let name_of = |asset: &serde_json::Value| {
        asset
            .get("name")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    if let Some(exact) = assets.iter().find(|asset| name_of(asset) == old_name) {
        return Some(exact);
    }
    let wanted = strip_version(old_name);
    if let Some(same) = assets
        .iter()
        .find(|asset| strip_version(&name_of(asset)) == wanted)
    {
        return Some(same);
    }
    let platform = platform_of(old_name);
    let compatible: Vec<&serde_json::Value> = assets
        .iter()
        .filter(|asset| {
            let of = platform_of(&name_of(asset));
            of == platform || of.is_none()
        })
        .collect();
    let extension_of = |name: &str| extension(name).unwrap_or_default();
    let wanted_extension = extension_of(old_name);
    let same_extension: Vec<&&serde_json::Value> = compatible
        .iter()
        .filter(|asset| extension_of(&name_of(asset)) == wanted_extension)
        .collect();
    // More than one is ambiguous, and a guess here overwrites a working file.
    if same_extension.len() == 1 {
        return same_extension.first().copied().copied();
    }
    if same_extension.len() > 1 {
        return None;
    }
    let zips: Vec<&&serde_json::Value> = compatible
        .iter()
        .filter(|asset| extension_of(&name_of(asset)) == "zip")
        .collect();
    if zips.len() == 1 {
        zips.first().copied().copied()
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_version_in_a_name_is_what_two_releases_differ_by() {
        assert_eq!(strip_version("zftpd-ps5-v1.5.0.elf"), "zftpd-ps5.elf");
        assert_eq!(strip_version("smp-1.7beta3.elf"), "smp.elf");
        assert_eq!(strip_version("etaHEN.elf"), "etahen.elf");
        // One number is not a version: 2 in a name stays part of it.
        assert_eq!(strip_version("ps4-tool2.elf"), "ps4-tool2.elf");
    }

    #[test]
    fn a_replacement_is_never_the_other_consoles_build() {
        let assets = vec![
            json!({ "name": "zftpd-ps5-v1.6.0.elf" }),
            json!({ "name": "zftpd-ps4-v1.6.0.elf" }),
        ];
        let picked = pick_release_asset(&assets, "zftpd-ps5-v1.5.0.elf").unwrap();
        assert_eq!(picked["name"], json!("zftpd-ps5-v1.6.0.elf"));

        // The same name is taken before anything is worked out.
        let same = vec![json!({ "name": "etaHEN.elf" }), json!({ "name": "other.elf" })];
        assert_eq!(
            pick_release_asset(&same, "etaHEN.elf").unwrap()["name"],
            json!("etaHEN.elf")
        );

        // Two files of the same kind and no way to tell which: nothing.
        let ambiguous = vec![json!({ "name": "one.elf" }), json!({ "name": "two.elf" })];
        assert!(pick_release_asset(&ambiguous, "mine.elf").is_none());

        // One file of the right kind, named for nothing: that is the one.
        let single = vec![json!({ "name": "loader.elf" }), json!({ "name": "notes.txt" })];
        assert_eq!(
            pick_release_asset(&single, "ps5-loader.elf").unwrap()["name"],
            json!("loader.elf")
        );

        // Nothing but an archive, and only one: it is unpacked by the caller.
        let zipped = vec![json!({ "name": "release.zip" })];
        assert_eq!(
            pick_release_asset(&zipped, "ps5-loader.elf").unwrap()["name"],
            json!("release.zip")
        );

        // A release with nothing in it at all.
        assert!(pick_release_asset(&[], "etaHEN.elf").is_none());
    }

    #[test]
    fn only_the_formats_a_loader_takes_are_payloads() {
        assert!(is_payload("etaHEN.elf"));
        assert!(is_payload("goldhen.bin"));
        assert!(is_payload("chain.LUA"));
        assert!(!is_payload("README.md"));
        assert!(!is_payload("payload"));
        assert!(!is_payload("archive.zip"));
    }

    #[test]
    fn a_name_can_say_which_console_it_is_for() {
        assert_eq!(infer_console_type("etaHEN.elf"), Some("ps5"));
        assert_eq!(infer_console_type("goldhen.bin"), Some("ps4"));
        assert_eq!(infer_console_type("ps4-offact.elf"), Some("ps4"));
        assert_eq!(infer_console_type("chain.lua"), Some("ps5"));
        // Nothing in the name: the user picks rather than us guessing.
        assert_eq!(infer_console_type("payload.elf"), None);
    }

    #[test]
    fn the_port_follows_the_console() {
        assert_eq!(default_port(Some("ps4")), 9020);
        assert_eq!(default_port(Some("ps5")), 9021);
        assert_eq!(default_port(None), 9021);
    }
}
