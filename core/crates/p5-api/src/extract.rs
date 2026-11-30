//! Unpacking an archive on this machine. The core runs the tool the platform
//! already has - 7-Zip, unar, unrar or tar - rather than carrying a
//! decompressor of its own, the same choice as conversion. What comes out of
//! the tool is the job's log, and the percentages in it are its progress.

use anyhow::{anyhow, Result};
use p5_domain::archive::{self, Tools};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;

/// Where the archive is. One on this machine is unpacked where it lies; one
/// anywhere else is fetched here first, because every unpacking tool reads a
/// local file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Origin {
    Local,
    /// A file on a Windows share, by the source that names it.
    Share {
        source_id: i64,
        remote_path: String,
    },
    /// A file on a console, over its own FTP server.
    Console {
        ip: String,
        remote_path: String,
    },
}

/// Where what came out of the archive goes. `Here` is the folder the plan
/// already names; the others are put back where the archive came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Back {
    Here,
    Share { source_id: i64, remote_dir: String },
    Console { ip: String, remote_dir: String },
}

/// What a prepared extraction knows before anything runs.
pub struct Plan {
    pub archive: PathBuf,
    pub kind: archive::Kind,
    /// The folder the archive unpacks into.
    pub destination: PathBuf,
    pub password: String,
    pub delete_after: bool,
    pub origin: Origin,
    pub back: Back,
}

/// The programs this machine has. 7-Zip is the one the app expects; the
/// others only change how a rar is opened.
pub async fn tools() -> Tools {
    Tools {
        unar: has("unar").await,
        unrar: has("unrar").await,
    }
}

async fn has(program: &str) -> bool {
    // --help is the one argument all of them answer, and none of them touch
    // anything while answering it.
    Command::new(program)
        .arg("--help")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await
        .is_ok()
}

/// Runs the tool. Every line it writes goes to `say`, and a percentage in one
/// of them is the job's progress. A tool that overwrites its line with `\r`
/// is read the same way, so progress does not wait for the end.
pub async fn run(
    plan: &Plan,
    tools: Tools,
    say: &(dyn Fn(&str, Option<u8>) + Send + Sync),
    cancelled: &(dyn Fn() -> bool + Send + Sync),
) -> Result<()> {
    std::fs::create_dir_all(&plan.destination)?;
    // An exFAT image is read here rather than handed to a program, which is
    // what makes it work with no mount and no privileges.
    if !archive::needs_a_tool(plan.kind) {
        say(
            &format!(
                "[exfat] reading {} -> {}",
                plan.archive
                    .file_name()
                    .map(|name| name.to_string_lossy().to_string())
                    .unwrap_or_default(),
                plan.destination.display()
            ),
            Some(0),
        );
        let (image, into) = (plan.archive.clone(), plan.destination.clone());
        let for_progress = |done: u64, total: u64| {
            say("", Some(p5_domain::download::percent_done(done, total, false)));
        };
        let extracted = crate::exfat::extract(&image, &into, &for_progress, cancelled)?;
        say(
            &format!(
                "[exfat] {} file(s), {} folder(s), {:.1} MB",
                extracted.files,
                extracted.folders,
                extracted.bytes as f64 / 1e6
            ),
            Some(100),
        );
        if plan.delete_after {
            match std::fs::remove_file(&plan.archive) {
                Ok(()) => say("[manager] Image deleted", None),
                Err(e) => say(&format!("[manager] Could not delete the image: {e}"), None),
            }
        }
        return Ok(());
    }
    let command = archive::command(
        plan.kind,
        &plan.archive.to_string_lossy(),
        &plan.destination.to_string_lossy(),
        &plan.password,
        tools,
    );
    say(
        &format!(
            "[manager] Extracting {} ({}) -> {}",
            plan.archive
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default(),
            plan.kind.as_str(),
            plan.destination.display()
        ),
        Some(0),
    );

    let mut child = Command::new(command.program)
        .args(&command.args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| {
            anyhow!(
                "{} could not be started ({e}). Install it to unpack {} archives.",
                command.program,
                plan.kind.as_str()
            )
        })?;

    // Both streams matter: 7-Zip puts progress on stdout and its refusals on
    // stderr, and a tool that overwrites its line with `\r` is split on that
    // rather than on newlines, so progress arrives while it works.
    let mut stdout = child.stdout.take().map(|out| BufReader::new(out).split(b'\r'));
    let mut stderr = child.stderr.take().map(|err| BufReader::new(err).split(b'\r'));
    let report = |chunk: Vec<u8>| {
        let text = String::from_utf8_lossy(&chunk);
        for line in text.lines().filter(|line| !line.trim().is_empty()) {
            say(line, archive::percent_in(line));
        }
    };
    while stdout.is_some() || stderr.is_some() {
        if cancelled() {
            let _ = child.kill().await;
            // A half-unpacked folder is not a result; it goes with the job.
            let _ = std::fs::remove_dir_all(&plan.destination);
            return Err(anyhow!("Extraction cancelled"));
        }
        // Whichever stream speaks first, with a tick so a cancel is noticed
        // even while the tool is silent.
        tokio::select! {
            chunk = async { match stdout.as_mut() { Some(s) => s.next_segment().await, None => Ok(None) } }, if stdout.is_some() => {
                match chunk {
                    Ok(Some(chunk)) => report(chunk),
                    _ => stdout = None,
                }
            }
            chunk = async { match stderr.as_mut() { Some(s) => s.next_segment().await, None => Ok(None) } }, if stderr.is_some() => {
                match chunk {
                    Ok(Some(chunk)) => report(chunk),
                    _ => stderr = None,
                }
            }
            () = tokio::time::sleep(std::time::Duration::from_millis(500)) => {}
        }
    }

    let status = child.wait().await?;
    if !status.success() {
        return Err(anyhow!(
            "{} exited with {}",
            command.program,
            status.code().unwrap_or(-1)
        ));
    }
    if plan.delete_after {
        match std::fs::remove_file(&plan.archive) {
            Ok(()) => say("[manager] Archive deleted", None),
            Err(e) => say(&format!("[manager] Could not delete the archive: {e}"), None),
        }
    }
    say("[manager] Done", Some(100));
    Ok(())
}

/// Whether an archive needs a password, which only 7-Zip can be asked. `None`
/// is an honest "cannot tell from here" - the Node backend answers the same.
pub async fn needs_password(archive: &Path) -> Option<bool> {
    let output = Command::new("7z")
        .arg("l")
        .arg("-slt")
        .arg("-p")
        .arg(archive)
        .stdin(Stdio::null())
        .output()
        .await
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    if text.lines().any(|line| line.starts_with("Encrypted = +")) {
        return Some(true);
    }
    // 7-Zip cannot even list the entries of an archive whose header is
    // encrypted, and says so.
    let stderr = String::from_utf8_lossy(&output.stderr).to_ascii_lowercase();
    if stderr.contains("wrong password") || stderr.contains("cannot open encrypted") {
        return Some(true);
    }
    if !output.status.success() {
        return None;
    }
    Some(false)
}
