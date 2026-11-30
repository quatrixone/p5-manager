//! PS5 Dump Forge on this machine, for conversions that do not happen on the
//! console. The program is not vendored: the pinned build is fetched once,
//! checked against the checksum published with its release, and reused from
//! then on. What it prints while it works comes back line by line.

use anyhow::{anyhow, Context, Result};
use p5_domain::forge_cli::{self, Asset, Event};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use tokio::io::AsyncBufReadExt;

/// Where a fetched copy lives: the app's own data, not the user's - this is a
/// working copy of a tool, not something they put there.
pub fn tool_dir(data_dir: &Path) -> PathBuf {
    data_dir
        .join("tools")
        .join(format!("ps5-dump-forge-{}", forge_cli::FORGE_VERSION))
}

fn asset_here() -> Result<Asset> {
    forge_cli::asset_for(std::env::consts::OS, std::env::consts::ARCH).ok_or_else(|| {
        anyhow!(
            "PS5 Dump Forge has no build for {}/{}",
            std::env::consts::OS,
            std::env::consts::ARCH
        )
    })
}

/// The program, fetched if this is the first time. `on_log` gets a line per
/// step, which is what the UI shows while it waits.
pub async fn ensure(
    client: &reqwest::Client,
    data_dir: &Path,
    on_log: &(dyn Fn(String) + Send + Sync),
) -> Result<PathBuf> {
    let asset = asset_here()?;
    let dir = tool_dir(data_dir);
    let binary = dir.join(asset.binary);
    if binary.is_file() {
        return Ok(binary);
    }
    std::fs::create_dir_all(&dir)?;

    let archive = dir.join(asset.name);
    if !matches_checksum(&archive, asset.sha256).unwrap_or(false) {
        on_log(format!("downloading {}", asset.name));
        let url = forge_cli::download_url(&asset);
        let bytes = client
            .get(&url)
            .send()
            .await
            .with_context(|| format!("cannot download {}", asset.name))?
            .error_for_status()?
            .bytes()
            .await?;
        std::fs::write(&archive, &bytes)?;
    }
    if !matches_checksum(&archive, asset.sha256)? {
        std::fs::remove_file(&archive).ok();
        return Err(anyhow!("{} does not match its published checksum", asset.name));
    }

    on_log(format!("unpacking {}", asset.name));
    unpack(&archive, &dir, asset.binary)?;
    if !binary.is_file() {
        return Err(anyhow!("{} did not contain {}", asset.name, asset.binary));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755))?;
    }
    on_log(format!("PS5 Dump Forge {} is ready", forge_cli::FORGE_VERSION));
    Ok(binary)
}

fn matches_checksum(file: &Path, expected: &str) -> Result<bool> {
    if !file.is_file() {
        return Ok(false);
    }
    let mut hasher = Sha256::new();
    let mut reader = std::fs::File::open(file)?;
    std::io::copy(&mut reader, &mut hasher)?;
    Ok(hex::encode(hasher.finalize()) == expected)
}

/// Takes the one program out of the archive, ignoring the paths inside it -
/// nothing from an archive may decide where a file lands.
fn unpack(archive: &Path, into: &Path, binary: &str) -> Result<()> {
    if archive.extension().and_then(|e| e.to_str()) == Some("zip") {
        let mut zip = zip::ZipArchive::new(std::fs::File::open(archive)?)?;
        for index in 0..zip.len() {
            let mut entry = zip.by_index(index)?;
            // zip 9 hands the name back as a Result: a broken name is a
            // broken entry, not a reason to stop looking at the others.
            let Ok(full) = entry.name().map(|name| name.to_string()) else {
                continue;
            };
            let name = full.rsplit('/').next().unwrap_or_default().to_string();
            if name == binary {
                let mut out = std::fs::File::create(into.join(binary))?;
                std::io::copy(&mut entry, &mut out)?;
                return Ok(());
            }
        }
    } else {
        let decoder = flate2::read::GzDecoder::new(std::fs::File::open(archive)?);
        let mut tar = tar::Archive::new(decoder);
        for entry in tar.entries()? {
            let mut entry = entry?;
            let path = entry.path()?.to_path_buf();
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default()
                .to_string();
            if name == binary {
                let mut out = std::fs::File::create(into.join(binary))?;
                std::io::copy(&mut entry, &mut out)?;
                return Ok(());
            }
        }
    }
    Err(anyhow!("{} did not contain {binary}", archive.display()))
}

/// Runs one conversion, handing every event to `on_event` as it arrives.
/// Answers with the outcome the program reported.
pub async fn convert(
    binary: &Path,
    request: &serde_json::Value,
    on_event: &(dyn Fn(Event) + Send + Sync),
) -> Result<Event> {
    let args = forge_cli::convert_args(request)?;
    let mut child = tokio::process::Command::new(binary)
        .args(&args)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .with_context(|| format!("cannot run {}", binary.display()))?;

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow!("no output from PS5 Dump Forge"))?;
    let mut lines = tokio::io::BufReader::new(stdout).lines();
    let mut outcome = None;
    while let Some(line) = lines.next_line().await? {
        if let Some(event) = forge_cli::parse_line(&line) {
            if let Event::Done { .. } = &event {
                outcome = Some(event.clone());
            }
            on_event(event);
        }
    }
    let status = child.wait().await?;
    match outcome {
        Some(event) => Ok(event),
        // It said nothing about the result, so the exit code is the answer.
        None if status.success() => Ok(Event::Done {
            ok: true,
            output: None,
            bytes: None,
            error: None,
        }),
        None => Ok(Event::Done {
            ok: false,
            output: None,
            bytes: None,
            error: Some(format!("PS5 Dump Forge stopped with {status}")),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tool_lives_under_the_apps_own_data() {
        let dir = tool_dir(Path::new("/app/data"));
        assert!(dir.ends_with(format!("ps5-dump-forge-{}", forge_cli::FORGE_VERSION)));
        assert!(dir.starts_with("/app/data/tools"));
    }

    #[test]
    fn a_missing_file_matches_no_checksum() {
        assert!(!matches_checksum(Path::new("/nonexistent"), "0".repeat(64).as_str()).unwrap());
    }

    #[tokio::test]
    async fn a_program_that_is_not_there_is_an_error_that_names_it() {
        let error = convert(
            Path::new("/nonexistent/ps5-dump-forge"),
            &serde_json::json!({"source": "/a", "output": "/b", "format": "pkg"}),
            &|_| {},
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(error.contains("cannot run"), "{error}");
    }

    #[tokio::test]
    async fn a_request_that_is_not_a_conversion_never_starts_one() {
        assert!(convert(Path::new("/bin/true"), &serde_json::json!({}), &|_| {})
            .await
            .is_err());
    }
}
