//! PS5 Dump Forge as a program on this machine: which build belongs to this
//! platform, the arguments one conversion takes, and how to read the lines it
//! prints. The same pins and the same argument rules as
//! `backend/src/lib/forgeCli.js`, so a conversion on a host and one on the
//! console go through the same code and the same checks.
//!
//! Nothing here runs anything - that is `p5-console` - so every rule is
//! testable without downloading a 7 MB binary.

use serde_json::Value;

/// The release this build is pinned to.
pub const FORGE_VERSION: &str = "0.5.7";

/// One platform's build: the asset to download, its checksum, and the program
/// inside it.
pub struct Asset {
    pub name: &'static str,
    pub sha256: &'static str,
    pub binary: &'static str,
}

/// The release asset for a platform, as `std::env::consts` names it.
pub fn asset_for(os: &str, arch: &str) -> Option<Asset> {
    Some(match (os, arch) {
        ("linux", "x86_64") => Asset {
            name: "ps5-dump-forge-0.5.7-linux-x86-64-musl.tar.gz",
            sha256: "f0c6b2201731c630a77215c4326c75d3c832841ea7eccdd74ba75178e1f7d364",
            binary: "ps5-dump-forge",
        },
        ("linux", "aarch64") => Asset {
            name: "ps5-dump-forge-0.5.7-linux-arm64.tar.gz",
            sha256: "830ca7414d7853c7872e8eb418877f19ef52d4c4afd3c7391e7aaff93c084e53",
            binary: "ps5-dump-forge",
        },
        ("windows", "x86_64") => Asset {
            name: "ps5-dump-forge-0.5.7-windows-x86-64.zip",
            sha256: "c569c39d692fbf1fad71035be6dc75937a33e8591ee84666a0d9c616ad918134",
            binary: "ps5-dump-forge.exe",
        },
        ("windows", "aarch64") => Asset {
            name: "ps5-dump-forge-0.5.7-windows-arm64.zip",
            sha256: "80373c7d7d61f28a914796df2d3e1945ecf42c064578d3a8dec89e3b2cc4f582",
            binary: "ps5-dump-forge.exe",
        },
        ("macos", _) => Asset {
            name: "ps5-dump-forge-0.5.7-macos-universal.zip",
            sha256: "de47e5a4954b945fd0fd854b31173966bbc7543e73ddf9f570283cc400048d39",
            binary: "ps5-dump-forge",
        },
        _ => return None,
    })
}

/// Where that asset is published.
pub fn download_url(asset: &Asset) -> String {
    format!(
        "https://github.com/quer3q/ps5-dump-forge/releases/download/v{FORGE_VERSION}/{}",
        asset.name
    )
}

/// Whether this mode is the core's own exFAT writer rather than a conversion
/// Forge runs. `exfat-lz4` is not one of them: there the image is the source.
pub fn is_own_exfat(mode: &str) -> bool {
    mode == "exfat-file" || mode == "exfat-folder"
}

/// Forge's target for one of the Convert screen's modes.
fn format_for(mode: &str, chosen: Option<&str>) -> anyhow::Result<String> {
    Ok(match mode {
        "forge" | "" => chosen.unwrap_or("folder").to_string(),
        "pack-file" | "pack-folder" => "ffpfsc".to_string(),
        "lz4-folder" | "exfat-lz4" | "ffpfsc-lz4" => "lz4".to_string(),
        other => anyhow::bail!("{other} is not a conversion that runs here"),
    })
}

/// What an output is called when the screen did not say.
fn default_output_name(source: &str, format: &str) -> String {
    let stem = std::path::Path::new(source)
        .file_stem()
        .map(|stem| stem.to_string_lossy().to_string())
        .unwrap_or_else(|| "converted".to_string());
    match format {
        "folder" => format!("{stem}-converted"),
        "lz4" => format!("{stem}-lz4"),
        other => format!("{stem}.{other}"),
    }
}

/// The Convert screen's own shape as a request Forge understands. The screen
/// speaks of a mode, a source and an output *name*; Forge wants its target
/// and a whole output path, and the output goes beside the source. The source
/// is given rather than read out of the body, because one on a console is
/// copied here first and the request has to name that copy.
pub fn request_from_screen(body: &Value, source: &str) -> anyhow::Result<Value> {
    let mode = body.get("mode").and_then(Value::as_str).unwrap_or("forge");
    let forge = body.get("forge").cloned().unwrap_or(Value::Null);
    let format = format_for(mode, forge.get("format").and_then(Value::as_str))?;
    // Everything Forge takes is already in the screen's `forge` object; the
    // older modes send only a level, and at the top.
    let mut request = forge.as_object().cloned().unwrap_or_default();
    if !request.contains_key("lz4_level") {
        if let Some(level) = body.get("lz4_level").filter(|level| !level.is_null()) {
            request.insert("lz4_level".into(), level.clone());
        }
    }
    if !request.contains_key("full_verify") {
        if let Some(verify) = body.get("verify").and_then(Value::as_bool) {
            request.insert("full_verify".into(), Value::Bool(verify));
        }
    }
    let name = body
        .get("output_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| default_output_name(source, &format));
    let named = std::path::Path::new(&name);
    let output = if named.is_absolute() || name.contains('/') || name.contains('\\') {
        name.clone()
    } else {
        std::path::Path::new(source)
            .parent()
            .map(|parent| parent.join(&name).to_string_lossy().to_string())
            .unwrap_or(name)
    };
    request.insert("format".into(), Value::String(format));
    request.insert("source".into(), Value::String(source.to_string()));
    request.insert("output".into(), Value::String(output));
    Ok(Value::Object(request))
}

/// The arguments for one conversion. `format` is Forge's own target name
/// (folder, exfat, ffpkg, ffpfs, ffpfsc, pkg, lz4) and the packs are flags, as
/// in its API - so a packed source is unpacked on the way by the same request.
pub fn convert_args(request: &Value) -> anyhow::Result<Vec<String>> {
    let text = |key: &str| request.get(key).and_then(Value::as_str).map(str::to_string);
    let number = |key: &str| {
        request
            .get(key)
            .and_then(|v| v.as_i64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
    };
    let flag = |key: &str| request.get(key).and_then(Value::as_bool).unwrap_or(false);

    let (Some(source), Some(output), Some(format)) = (text("source"), text("output"), text("format")) else {
        anyhow::bail!("source, output and format are required");
    };

    let mut args = vec!["convert".to_string(), source, "--to".to_string(), format.clone()];
    if let Some(inner) = text("inner") {
        args.push("--inner".into());
        args.push(inner);
    }
    if flag("zstd_pack") {
        args.push("--zstd-pack".into());
        if let Some(level) = number("zstd_level") {
            args.push("--zstd-level".into());
            args.push(level.to_string());
        }
    }
    if flag("zstd_unpack") {
        args.push("--zstd-unpack".into());
    }
    let lz4 = text("lz4");
    // `--to lz4` already means "packed with LZ4"; --lz4-pack is the other way
    // of asking for it, on another target, and the two are alternatives.
    if lz4.as_deref() == Some("pack") && format != "lz4" {
        args.push("--lz4-pack".into());
    }
    if lz4.as_deref() == Some("pack") || format == "lz4" {
        if let Some(level) = number("lz4_level") {
            args.push("--lz4-level".into());
            args.push(level.to_string());
        }
    }
    if lz4.as_deref() == Some("unpack") {
        args.push("--lz4-unpack".into());
    }
    if let Some(threads) = number("threads") {
        args.push("--threads".into());
        args.push(threads.to_string());
    }
    if flag("remove_backport") {
        args.push("--remove-backport".into());
    }
    if let Some(profile) = text("pack_profile") {
        args.push("--pack-profile".into());
        args.push(profile);
    }
    if format == "ffpfsc" {
        if let Some(level) = number("ffpfsc_level") {
            args.push("--level".into());
            args.push(level.to_string());
        }
    }
    if format == "pkg" {
        if let Some(kraken) = text("kraken_level") {
            args.push("--kraken".into());
            args.push(kraken);
        }
    }
    if flag("full_verify") {
        args.push("--full-verify".into());
    }
    if flag("delete_source") {
        args.push("--delete-source".into());
    }
    args.push("-o".into());
    args.push(output);
    Ok(args)
}

/// One line of what the program printed, when it is one of its events.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    Progress {
        stage: String,
        done: u64,
        total: u64,
    },
    Log(String),
    Done {
        ok: bool,
        output: Option<String>,
        bytes: Option<u64>,
        error: Option<String>,
    },
}

impl Event {
    /// The share of the work done, when the numbers allow one.
    pub fn percent(&self) -> Option<u8> {
        match self {
            Event::Progress { done, total, .. } if *total > 0 => {
                Some(((*done as f64 / *total as f64) * 100.0).round().clamp(0.0, 100.0) as u8)
            }
            _ => None,
        }
    }
}

/// Reads one NDJSON line, or nothing when the line is not an event.
pub fn parse_line(line: &str) -> Option<Event> {
    let value: Value = serde_json::from_str(line.trim()).ok()?;
    match value.get("kind").and_then(Value::as_str)? {
        "progress" => Some(Event::Progress {
            stage: value
                .get("stage")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            done: value.get("done").and_then(Value::as_u64).unwrap_or(0),
            total: value.get("total").and_then(Value::as_u64).unwrap_or(0),
        }),
        "log" => Some(Event::Log(
            value
                .get("line")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
        )),
        "done" => {
            let result = value.get("result");
            if let Some(ok) = result.and_then(|r| r.get("Ok")) {
                Some(Event::Done {
                    ok: true,
                    output: ok.get("output").and_then(Value::as_str).map(str::to_string),
                    bytes: ok.get("bytes").and_then(Value::as_u64),
                    error: None,
                })
            } else {
                let error = result.and_then(|r| r.get("Err")).map(|e| match e {
                    Value::String(text) => text.clone(),
                    other => other.to_string(),
                });
                Some(Event::Done {
                    ok: false,
                    output: None,
                    bytes: None,
                    error: Some(error.unwrap_or_else(|| "failed".into())),
                })
            }
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_screens_modes_become_forge_targets_and_a_whole_output_path() {
        // The Forge mode takes the target the user picked, and everything
        // else in that object goes through untouched.
        let body = json!({
            "mode": "forge",
            "output_name": "PPSA1.ffpfsc",
            "forge": { "format": "ffpfsc", "inner": "ffpkg", "zstd_pack": true, "zstd_level": 7 },
        });
        let request = request_from_screen(&body, "/data/games/PPSA1").unwrap();
        assert_eq!(request["format"], "ffpfsc");
        assert_eq!(request["source"], "/data/games/PPSA1");
        assert_eq!(request["output"], "/data/games/PPSA1.ffpfsc");
        assert_eq!(request["inner"], "ffpkg");
        assert_eq!(request["zstd_level"], 7);
        // It has to be an argument list Forge accepts.
        let args = convert_args(&request).unwrap();
        assert!(args.contains(&"--zstd-pack".to_string()));

        // The older modes name their target themselves.
        for (mode, format) in [
            ("pack-file", "ffpfsc"),
            ("pack-folder", "ffpfsc"),
            ("lz4-folder", "lz4"),
            ("exfat-lz4", "lz4"),
            ("ffpfsc-lz4", "lz4"),
        ] {
            let body = json!({ "mode": mode, "lz4_level": 9 });
            let request = request_from_screen(&body, "/data/games/PPSA1.exfat").unwrap();
            assert_eq!(request["format"], format, "{mode}");
            // No name given: one is made beside the source.
            assert!(request["output"]
                .as_str()
                .unwrap()
                .starts_with("/data/games/PPSA1"));
        }

        // The core writes its own exFAT images, so those are not sent here.
        assert!(is_own_exfat("exfat-file") && is_own_exfat("exfat-folder"));
        assert!(!is_own_exfat("exfat-lz4"));
        assert!(request_from_screen(&json!({ "mode": "exfat-file" }), "/x").is_err());

        // An output name that is a path of its own is left alone.
        let body = json!({ "mode": "forge", "output_name": "/data/out/PPSA1.ffpkg", "forge": { "format": "ffpkg" } });
        let request = request_from_screen(&body, "/data/games/PPSA1").unwrap();
        assert_eq!(request["output"], "/data/out/PPSA1.ffpkg");
    }

    #[test]
    fn every_desktop_platform_has_a_build() {
        for (os, arch) in [
            ("linux", "x86_64"),
            ("linux", "aarch64"),
            ("windows", "x86_64"),
            ("windows", "aarch64"),
            ("macos", "aarch64"),
            ("macos", "x86_64"),
        ] {
            let asset = asset_for(os, arch).unwrap_or_else(|| panic!("{os}/{arch} has no build"));
            assert!(asset.name.contains(FORGE_VERSION));
            assert_eq!(asset.sha256.len(), 64);
            assert!(download_url(&asset).ends_with(asset.name));
        }
        // The phone is not a host for conversions; the console does that work.
        assert!(asset_for("android", "aarch64").is_none());
    }

    #[test]
    fn a_conversion_needs_a_source_a_target_and_somewhere_to_put_it() {
        assert!(convert_args(&json!({"source": "/a", "format": "pkg"})).is_err());
        let args = convert_args(&json!({"source": "/games/x", "output": "/out", "format": "pkg"})).unwrap();
        assert_eq!(args, vec!["convert", "/games/x", "--to", "pkg", "-o", "/out"]);
    }

    #[test]
    fn the_packs_are_flags_the_way_forge_takes_them() {
        let args = convert_args(&json!({
            "source": "/games/x", "output": "/out", "format": "ffpfsc",
            "inner": "ffpkg", "zstd_pack": true, "zstd_level": 5,
            "ffpfsc_level": 3, "full_verify": true, "threads": 4
        }))
        .unwrap();
        assert!(args.windows(2).any(|w| w == ["--inner", "ffpkg"]));
        assert!(args.windows(2).any(|w| w == ["--zstd-level", "5"]));
        assert!(args.windows(2).any(|w| w == ["--level", "3"]));
        assert!(args.contains(&"--full-verify".to_string()));
        assert!(args.windows(2).any(|w| w == ["--threads", "4"]));
    }

    #[test]
    fn asking_for_lz4_twice_is_asked_for_once() {
        // --to lz4 already means packed, so --lz4-pack is not added as well.
        let args = convert_args(
            &json!({"source": "/a", "output": "/b", "format": "lz4", "lz4": "pack", "lz4_level": 9}),
        )
        .unwrap();
        assert!(!args.contains(&"--lz4-pack".to_string()));
        assert!(args.windows(2).any(|w| w == ["--lz4-level", "9"]));

        // On another target it is the way to ask.
        let args =
            convert_args(&json!({"source": "/a", "output": "/b", "format": "pkg", "lz4": "pack"})).unwrap();
        assert!(args.contains(&"--lz4-pack".to_string()));
    }

    #[test]
    fn the_lines_it_prints_become_progress_and_an_outcome() {
        let progress = parse_line(r#"{"kind":"progress","stage":"reading","done":50,"total":200}"#).unwrap();
        assert_eq!(progress.percent(), Some(25));
        assert_eq!(
            parse_line(r#"{"kind":"log","line":"mounting"}"#),
            Some(Event::Log("mounting".into()))
        );

        let done =
            parse_line(r#"{"kind":"done","result":{"Ok":{"output":"/out/x.pkg","bytes":42}}}"#).unwrap();
        assert_eq!(
            done,
            Event::Done {
                ok: true,
                output: Some("/out/x.pkg".into()),
                bytes: Some(42),
                error: None
            }
        );

        let failed = parse_line(r#"{"kind":"done","result":{"Err":"no space left"}}"#).unwrap();
        assert_eq!(
            failed,
            Event::Done {
                ok: false,
                output: None,
                bytes: None,
                error: Some("no space left".into())
            }
        );

        // Anything that is not one of its events is not one.
        assert!(parse_line("not json").is_none());
        assert!(parse_line(r#"{"kind":"something else"}"#).is_none());
        assert!(parse_line(r#"{"hello":"world"}"#).is_none());
    }

    #[test]
    fn progress_with_nothing_to_divide_by_is_no_percentage() {
        let progress = parse_line(r#"{"kind":"progress","stage":"starting","done":0,"total":0}"#).unwrap();
        assert_eq!(progress.percent(), None);
    }
}
