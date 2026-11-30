//! Which app bundle to offer out of the release that carries them.
//!
//! The bundles are not attached to a version's own release: they sit in one
//! release tagged `updates`, so a version's page lists only what people
//! download. That release says nothing about the version, so it is read from
//! the bundle names - the newest one for this platform wins, and only a
//! bundle whose checksum is already there counts, because the two are
//! uploaded one after the other.
//!
//! What a bundle cannot change is the image underneath it: the system tools,
//! the runtime, the Remote Play service. Its name says which image it fits,
//! and one that does not fit the running installation is reported rather than
//! installed. The twin of `backend/src/lib/updateFeed.js`.

use serde_json::{json, Value};

/// The bundle this installation would take.
#[derive(Debug, PartialEq, Eq)]
pub struct Bundle {
    pub version: String,
    pub name: String,
    pub url: String,
    pub sha256_url: String,
    pub size: u64,
    /// The image level it needs.
    pub image_level: u32,
    /// The fingerprint of the dependencies it was built against.
    pub deps: String,
    /// The same for the Remote Play service's Python packages, on Windows.
    pub pydeps: String,
}

impl Bundle {
    pub fn to_json(&self) -> Value {
        json!({
            "name": self.name,
            "url": self.url,
            "sha256_url": self.sha256_url,
            "size": self.size,
            "image_level": self.image_level,
            "deps": self.deps,
            "pydeps": self.pydeps,
        })
    }
}

/// `p5-manager-app-<version>-<platform>-level<n>-deps<hash>[-py<hash>].zip`
fn read_name(name: &str) -> Option<(String, String, u32, String, String)> {
    let rest = name.strip_prefix("p5-manager-app-")?.strip_suffix(".zip")?;
    // The version holds dots, so the fields are taken from the end.
    let (rest, pydeps) = match rest.rsplit_once("-py") {
        Some((head, hash)) if is_hash(hash) => (head, hash.to_string()),
        _ => (rest, String::new()),
    };
    let (rest, deps) = rest.rsplit_once("-deps")?;
    if !is_hash(deps) {
        return None;
    }
    let (rest, level) = rest.rsplit_once("-level")?;
    let level: u32 = level.parse().ok()?;
    let (version, platform) = rest.rsplit_once('-')?;
    if platform != "docker" && platform != "windows" {
        return None;
    }
    // A version starts with a digit and holds only what a version holds.
    if !version.bytes().next().is_some_and(|byte| byte.is_ascii_digit())
        || !version
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'.')
    {
        return None;
    }
    Some((
        version.to_string(),
        platform.to_string(),
        level,
        deps.to_string(),
        pydeps,
    ))
}

fn is_hash(value: &str) -> bool {
    value.len() == 12
        && value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

/// Whether one version is newer than another. A pre-release suffix is not
/// part of the comparison, as the Node backend has it.
pub fn is_newer(candidate: &str, current: &str) -> bool {
    let parts = |version: &str| -> Vec<u32> {
        version
            .trim_start_matches(['v', 'V'])
            .split('-')
            .next()
            .unwrap_or_default()
            .split('.')
            .map(|part| part.parse().unwrap_or(0))
            .collect()
    };
    let (a, b) = (parts(candidate), parts(current));
    for at in 0..a.len().max(b.len()) {
        let (left, right) = (a.get(at).copied().unwrap_or(0), b.get(at).copied().unwrap_or(0));
        if left != right {
            return left > right;
        }
    }
    false
}

/// The newest bundle for this platform out of a release's assets, or nothing
/// when there is none.
pub fn pick(assets: &[Value], platform: &str) -> Option<Bundle> {
    let mut best: Option<Bundle> = None;
    for asset in assets {
        let name = asset.get("name").and_then(Value::as_str).unwrap_or_default();
        let Some((version, its_platform, image_level, deps, pydeps)) = read_name(name) else {
            continue;
        };
        if its_platform != platform {
            continue;
        }
        // Only a bundle whose checksum is already there: the two are uploaded
        // one after the other, so a bundle without one is half-published.
        let checksum = format!("{name}.sha256");
        let Some(sum) = assets
            .iter()
            .find(|other| other.get("name").and_then(Value::as_str) == Some(checksum.as_str()))
        else {
            continue;
        };
        if best
            .as_ref()
            .is_some_and(|best| !is_newer(&version, &best.version))
        {
            continue;
        }
        best = Some(Bundle {
            version,
            name: name.to_string(),
            url: asset
                .get("browser_download_url")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            sha256_url: sum
                .get("browser_download_url")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            size: asset.get("size").and_then(Value::as_u64).unwrap_or(0),
            image_level,
            deps,
            pydeps,
        });
    }
    best
}

/// What a release calls the core's own binary for one platform. A bundle of
/// the Node app cannot replace this core - it is a different program - so
/// this is the asset an update of the core comes as.
pub fn core_asset_name(version: &str, os: &str, arch: &str) -> String {
    format!("p5manager-{version}-{os}-{arch}{}", exe_suffix(os))
}

fn exe_suffix(os: &str) -> &'static str {
    if os == "windows" {
        ".exe"
    } else {
        ""
    }
}

/// The newest build of the core for this platform out of a release's assets,
/// with the checksum it is checked against.
pub fn pick_core(assets: &[Value], os: &str, arch: &str) -> Option<Bundle> {
    let mut best: Option<Bundle> = None;
    let tail = format!("-{os}-{arch}{}", exe_suffix(os));
    for asset in assets {
        let name = asset.get("name").and_then(Value::as_str).unwrap_or_default();
        let Some(middle) = name
            .strip_prefix("p5manager-")
            .and_then(|rest| rest.strip_suffix(tail.as_str()))
        else {
            continue;
        };
        if middle.is_empty()
            || !middle.bytes().next().is_some_and(|byte| byte.is_ascii_digit())
            || !middle
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'.')
        {
            continue;
        }
        // Only one whose checksum is already there: the two are uploaded one
        // after the other, so a binary without one is half-published.
        let checksum = format!("{name}.sha256");
        let Some(sum) = assets
            .iter()
            .find(|other| other.get("name").and_then(Value::as_str) == Some(checksum.as_str()))
        else {
            continue;
        };
        if best.as_ref().is_some_and(|best| !is_newer(middle, &best.version)) {
            continue;
        }
        best = Some(Bundle {
            version: middle.to_string(),
            name: name.to_string(),
            url: asset
                .get("browser_download_url")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            sha256_url: sum
                .get("browser_download_url")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            size: asset.get("size").and_then(Value::as_u64).unwrap_or(0),
            // A single binary carries nothing underneath it, so there is no
            // image to fit: these are what "fits anything" looks like.
            image_level: 0,
            deps: String::new(),
            pydeps: String::new(),
        });
    }
    best
}

/// What this installation is, for deciding whether a bundle fits it.
#[derive(Debug, Default)]
pub struct Installation {
    pub version: String,
    pub platform: String,
    pub image_level: u32,
    pub deps: String,
    pub pydeps: String,
    /// Whether anything would load a downloaded copy. Without it, taking one
    /// would achieve nothing.
    pub can_self_update: bool,
}

/// Why an update cannot be offered, or nothing when it can.
pub fn blocker(bundle: Option<&Bundle>, here: &Installation) -> Option<String> {
    let bundle = bundle.filter(|bundle| is_newer(&bundle.version, &here.version))?;
    if !here.can_self_update {
        return Some("This installation cannot update itself".into());
    }
    let needs_image = bundle.image_level > here.image_level
        || bundle.deps != here.deps
        || (!bundle.pydeps.is_empty() && bundle.pydeps != here.pydeps);
    if needs_image {
        return Some(
            "This version needs a newer image - pull it (docker compose pull && docker compose up -d) or download the new Windows package".into(),
        );
    }
    None
}

/// The one thing a blocker cannot say: that there is nothing newer at all.
pub fn nothing_newer(bundle: Option<&Bundle>, here: &Installation) -> bool {
    !bundle.is_some_and(|bundle| is_newer(&bundle.version, &here.version))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asset(name: &str, size: u64) -> Value {
        json!({
            "name": name,
            "size": size,
            "browser_download_url": format!("https://example.test/{name}"),
        })
    }

    fn release() -> Vec<Value> {
        vec![
            asset("p5-manager-app-1.2.0-docker-level1-deps0123456789ab.zip", 100),
            asset(
                "p5-manager-app-1.2.0-docker-level1-deps0123456789ab.zip.sha256",
                64,
            ),
            asset("p5-manager-app-1.10.0-docker-level2-depsbbbbbbbbbbbb.zip", 200),
            asset(
                "p5-manager-app-1.10.0-docker-level2-depsbbbbbbbbbbbb.zip.sha256",
                64,
            ),
            // Half-published: the bundle is there, its checksum is not.
            asset("p5-manager-app-2.0.0-docker-level2-depscccccccccccc.zip", 300),
            // Another platform, with its Python fingerprint.
            asset(
                "p5-manager-app-1.9.0-windows-level3-depsdddddddddddd-pyeeeeeeeeeeee.zip",
                400,
            ),
            asset(
                "p5-manager-app-1.9.0-windows-level3-depsdddddddddddd-pyeeeeeeeeeeee.zip.sha256",
                64,
            ),
            asset("something-else.zip", 10),
        ]
    }

    #[test]
    fn versions_compare_by_their_numbers_not_their_text() {
        assert!(is_newer("1.10.0", "1.9.0"));
        assert!(is_newer("2.0.0", "1.99.99"));
        assert!(is_newer("1.2.3", "1.2"));
        assert!(!is_newer("1.2.0", "1.2.0"));
        assert!(!is_newer("1.2.0", "1.10.0"));
        // A leading v and a pre-release suffix are not part of it.
        assert!(is_newer("v1.3.0", "1.2.0"));
        assert!(!is_newer("1.2.0-rc1", "1.2.0"));
    }

    #[test]
    fn the_newest_bundle_for_this_platform_wins() {
        let docker = pick(&release(), "docker").expect("a bundle");
        // 1.10.0 beats 1.2.0, and 2.0.0 has no checksum yet.
        assert_eq!(docker.version, "1.10.0");
        assert_eq!(docker.image_level, 2);
        assert_eq!(docker.deps, "bbbbbbbbbbbb");
        assert_eq!(docker.pydeps, "");
        assert_eq!(docker.size, 200);
        assert!(docker.url.ends_with(".zip"));
        assert!(docker.sha256_url.ends_with(".zip.sha256"));

        let windows = pick(&release(), "windows").expect("a bundle");
        assert_eq!(windows.version, "1.9.0");
        assert_eq!(windows.image_level, 3);
        assert_eq!(windows.pydeps, "eeeeeeeeeeee");

        // A platform with nothing published for it.
        assert_eq!(pick(&release(), "macos"), None);
        assert_eq!(pick(&[], "docker"), None);
    }

    #[test]
    fn a_name_that_is_not_a_bundles_is_not_read_as_one() {
        for name in [
            "p5-manager-app-1.0.0-docker-level1-depsZZZZZZZZZZZZ.zip",
            "p5-manager-app-1.0.0-docker-level1-deps0123.zip",
            "p5-manager-app-1.0.0-linux-level1-deps0123456789ab.zip",
            "p5-manager-app-1.0.0-docker-levelX-deps0123456789ab.zip",
            "p5-manager-app-docker-level1-deps0123456789ab.zip",
            "p5-manager-app-1.0.0-docker-level1-deps0123456789ab.tar.gz",
            "../../etc/passwd",
        ] {
            let assets = vec![asset(name, 1), asset(&format!("{name}.sha256"), 1)];
            assert_eq!(pick(&assets, "docker"), None, "{name}");
        }
    }

    #[test]
    fn the_cores_own_build_is_picked_for_this_platform() {
        let assets = vec![
            asset("p5manager-1.2.0-linux-x86_64", 4_000_000),
            asset("p5manager-1.2.0-linux-x86_64.sha256", 64),
            asset("p5manager-1.3.0-linux-x86_64", 4_100_000),
            asset("p5manager-1.3.0-linux-x86_64.sha256", 64),
            // Half-published, and another platform.
            asset("p5manager-2.0.0-linux-x86_64", 4_200_000),
            asset("p5manager-1.1.0-windows-x86_64.exe", 4_000_000),
            asset("p5manager-1.1.0-windows-x86_64.exe.sha256", 64),
            asset("p5-manager-app-1.9.0-docker-level1-deps0123456789ab.zip", 100),
        ];
        let linux = pick_core(&assets, "linux", "x86_64").expect("a build");
        assert_eq!(linux.version, "1.3.0");
        assert_eq!(linux.name, "p5manager-1.3.0-linux-x86_64");
        assert!(linux.sha256_url.ends_with(".sha256"));
        // A single binary has no image underneath it to fit.
        assert_eq!(linux.image_level, 0);
        assert_eq!(linux.deps, "");

        let windows = pick_core(&assets, "windows", "x86_64").expect("a build");
        assert_eq!(windows.version, "1.1.0");
        assert!(windows.name.ends_with(".exe"));

        assert_eq!(pick_core(&assets, "macos", "aarch64"), None);
        assert_eq!(pick_core(&[], "linux", "x86_64"), None);
        assert_eq!(
            core_asset_name("1.3.0", "linux", "x86_64"),
            "p5manager-1.3.0-linux-x86_64"
        );
        assert_eq!(
            core_asset_name("1.3.0", "windows", "x86_64"),
            "p5manager-1.3.0-windows-x86_64.exe"
        );
    }

    #[test]
    fn an_update_is_offered_only_when_it_fits_what_is_running() {
        let bundle = pick(&release(), "docker");
        let fits = Installation {
            version: "1.0.0".into(),
            platform: "docker".into(),
            image_level: 2,
            deps: "bbbbbbbbbbbb".into(),
            pydeps: String::new(),
            can_self_update: true,
        };
        assert_eq!(blocker(bundle.as_ref(), &fits), None);
        assert!(!nothing_newer(bundle.as_ref(), &fits));

        // Already as new, or newer.
        let current = Installation {
            version: "1.10.0".into(),
            ..fits
        };
        assert_eq!(blocker(bundle.as_ref(), &current), None);
        assert!(nothing_newer(bundle.as_ref(), &current));

        // Nothing here would load a downloaded copy.
        let no_loader = Installation {
            version: "1.0.0".into(),
            image_level: 2,
            deps: "bbbbbbbbbbbb".into(),
            can_self_update: false,
            ..Installation::default()
        };
        assert_eq!(
            blocker(bundle.as_ref(), &no_loader).as_deref(),
            Some("This installation cannot update itself")
        );

        // The image underneath is older than the bundle needs.
        let old_image = Installation {
            version: "1.0.0".into(),
            image_level: 1,
            deps: "bbbbbbbbbbbb".into(),
            can_self_update: true,
            ..Installation::default()
        };
        assert!(blocker(bundle.as_ref(), &old_image)
            .unwrap_or_default()
            .contains("needs a newer image"));

        // Its dependencies are not the ones the bundle was built against.
        let other_deps = Installation {
            version: "1.0.0".into(),
            image_level: 2,
            deps: "aaaaaaaaaaaa".into(),
            can_self_update: true,
            ..Installation::default()
        };
        assert!(blocker(bundle.as_ref(), &other_deps)
            .unwrap_or_default()
            .contains("needs a newer image"));

        // And on Windows, the Remote Play service's packages count too.
        let windows = pick(&release(), "windows");
        let wrong_py = Installation {
            version: "1.0.0".into(),
            platform: "windows".into(),
            image_level: 3,
            deps: "dddddddddddd".into(),
            pydeps: "ffffffffffff".into(),
            can_self_update: true,
        };
        assert!(blocker(windows.as_ref(), &wrong_py)
            .unwrap_or_default()
            .contains("needs a newer image"));
    }
}
