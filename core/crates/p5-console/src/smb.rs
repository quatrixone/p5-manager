//! Running `smbclient`. The rules - the arguments, the listing, the NT
//! statuses - are in `p5_domain::smb`; this is the part that starts the
//! program and reads what it said.

use anyhow::{anyhow, Result};
use p5_domain::smb::{self as rules, Share};
use serde_json::Value;
use std::process::Stdio;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

/// How long one smbclient call may take. A listing is instant; a transfer is
/// as long as the file, so a transfer passes its own.
const DEFAULT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// One call, with the commands handed to it on standard input - which is how
/// several operations go in one connection.
pub async fn run(share: &Share, commands: &[String], timeout: Option<std::time::Duration>) -> Result<String> {
    let mut child = Command::new("smbclient")
        .args(share.args())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| {
            anyhow!("smbclient could not be started ({e}). Install smbclient to use Windows shares.")
        })?;
    if let Some(mut stdin) = child.stdin.take() {
        let script = format!("{}\nquit\n", commands.join("\n"));
        let _ = stdin.write_all(script.as_bytes()).await;
        let _ = stdin.shutdown().await;
    }
    let finished = tokio::time::timeout(timeout.unwrap_or(DEFAULT_TIMEOUT), child.wait_with_output())
        .await
        .map_err(|_| anyhow!("smbclient did not answer in time"))??;

    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&finished.stdout),
        String::from_utf8_lossy(&finished.stderr)
    );
    match rules::error_of(&said, finished.status.code().unwrap_or(-1)) {
        Some(why) => Err(anyhow!(why)),
        None => Ok(said),
    }
}

/// One folder of a share.
pub async fn browse(share: &Share, path: &str) -> Result<Vec<Value>> {
    let path = rules::clean_path(path);
    let commands = if path.is_empty() {
        vec!["ls".to_string()]
    } else {
        vec![format!("cd \"{path}\""), "ls".to_string()]
    };
    Ok(rules::parse_list(&run(share, &commands, None).await?))
}

/// One file off a share, onto this machine.
pub async fn download(share: &Share, remote: &str, local: &std::path::Path) -> Result<()> {
    let remote = rules::clean_path(remote);
    let commands = vec![format!("get \"{remote}\" \"{}\"", local.to_string_lossy())];
    // A file may be gigabytes; its own time.
    run(
        share,
        &commands,
        Some(std::time::Duration::from_secs(6 * 60 * 60)),
    )
    .await
    .map(|_| ())
}

/// One file from this machine onto a share.
pub async fn upload(share: &Share, local: &std::path::Path, remote_dir: &str, name: &str) -> Result<()> {
    let mut commands = Vec::new();
    let dir = rules::clean_path(remote_dir);
    if !dir.is_empty() {
        commands.push(format!("cd \"{dir}\""));
    }
    commands.push(format!("put \"{}\" \"{name}\"", local.to_string_lossy()));
    run(
        share,
        &commands,
        Some(std::time::Duration::from_secs(6 * 60 * 60)),
    )
    .await
    .map(|_| ())
}

/// A whole folder onto a share, keeping the shape it had.
pub async fn upload_dir(share: &Share, local_dir: &std::path::Path, remote_dir: &str) -> Result<usize> {
    let files = walk(local_dir);
    if files.is_empty() {
        return Ok(0);
    }
    let commands = rules::upload_script(&local_dir.to_string_lossy(), remote_dir, &files);
    run(
        share,
        &commands,
        Some(std::time::Duration::from_secs(6 * 60 * 60)),
    )
    .await?;
    Ok(files.len())
}

/// Every file under a folder, as a path relative to it.
fn walk(root: &std::path::Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut todo = vec![(root.to_path_buf(), String::new())];
    while let Some((dir, prefix)) = todo.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            let relative = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };
            let Ok(meta) = entry.metadata() else { continue };
            if meta.is_dir() {
                todo.push((entry.path(), relative));
            } else if meta.is_file() {
                out.push(relative);
            }
        }
    }
    out.sort();
    out
}

/// Whether this machine can talk to a share at all - what the Sources
/// screen's "Test" asks.
pub async fn test(share: &Share) -> Result<usize> {
    browse(share, "").await.map(|files| files.len())
}
