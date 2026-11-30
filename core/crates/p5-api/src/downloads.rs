//! Downloads. Two kinds, and the difference matters: a file fetched onto this
//! machine, one at a time so the queue order means something, and a file the
//! console fetches itself through zftpd's web API - which neither waits for
//! nor holds this machine's slot, because nothing passes through here.
//!
//! The queue starts paused, as the Node backend's does: adding a download is
//! not the same as starting it.

use crate::state::State;
use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use p5_domain::download as rules;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// How many finished jobs are kept before the oldest is forgotten.
const MAX_JOBS: usize = 50;
/// How much of a job's log is kept.
const MAX_LOG: usize = 200_000;
/// How often the console is asked how its own transfer is going.
const CONSOLE_POLL: Duration = Duration::from_secs(2);
/// How many times in a row the console may fail to answer before the job is
/// called lost.
const CONSOLE_POLL_FAILURES: u32 = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Queued,
    Running,
    Completed,
    Failed,
    Cancelled,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn finished(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }
}

pub struct Job {
    pub id: String,
    pub url: String,
    pub filename: String,
    /// The caller named the file, so the server may not rename it.
    pub filename_locked: bool,
    pub destination: rules::Destination,
    /// Where it goes, as the UI shows it: a folder here, or `ip:/path`.
    pub dest_path: String,
    /// The console doing the fetching, when it is not this machine.
    pub console: Option<String>,
    /// The share this goes onto, when it goes onto one.
    pub share: Option<i64>,
    pub status: Status,
    pub bytes_total: u64,
    pub bytes_downloaded: u64,
    pub speed: u64,
    pub log: String,
    pub error: Option<String>,
    pub added_at: String,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    /// This one torrent may run even while the download queue is paused.
    pub auto_start: bool,
    /// Set when the user asked for it to stop; the running transfer checks it.
    pub cancel: Arc<AtomicBool>,
    pub torrent_file: Option<std::path::PathBuf>,
    pub torrent_staging: Option<std::path::PathBuf>,
}

impl Job {
    fn say(&mut self, line: &str) {
        self.log.push_str(line);
        if self.log.len() > MAX_LOG {
            // Keep the end: that is where the failure is.
            self.log = self.log.split_off(self.log.len() - MAX_LOG);
        }
    }

    /// What the browser gets. The log is big and noisy, so a listing says only
    /// how big it is and the one-job route carries it.
    pub fn to_json(&self, with_log: bool) -> Value {
        let mut out = json!({
            "id": self.id,
            "type": "download",
            "status": self.status.as_str(),
            "url": self.url,
            "filename": self.filename,
            "dest_kind": self.destination.as_str(),
            "dest_path": self.dest_path,
            "ps5_ip": self.console,
            "bytes_total": self.bytes_total,
            "bytes_downloaded": self.bytes_downloaded,
            "speed": self.speed,
            "progress": rules::percent_done(
                self.bytes_downloaded,
                self.bytes_total,
                self.status == Status::Completed,
            ),
            "error": self.error,
            "added_at": self.added_at,
            "started_at": self.started_at,
            "finished_at": self.finished_at,
            "auto_start": self.auto_start,
            "log_size": self.log.len(),
        });
        if with_log {
            if let Some(out) = out.as_object_mut() {
                out.insert("log".into(), json!(self.log));
            }
        }
        out
    }
}

/// Every download, in the order they were added.
pub struct Downloads {
    jobs: Mutex<Vec<Job>>,
    paused: AtomicBool,
    next_id: Mutex<u64>,
    state_file: Option<std::path::PathBuf>,
    persist_lock: Mutex<()>,
}

impl Default for Downloads {
    fn default() -> Self {
        Self::load(None)
    }
}

#[derive(Serialize, Deserialize)]
struct SavedQueue {
    paused: bool,
    next_id: u64,
    jobs: Vec<SavedJob>,
}

#[derive(Serialize, Deserialize)]
struct SavedJob {
    id: String,
    url: String,
    filename: String,
    filename_locked: bool,
    destination: String,
    dest_path: String,
    console: Option<String>,
    share: Option<i64>,
    status: String,
    bytes_total: u64,
    bytes_downloaded: u64,
    speed: u64,
    log: String,
    error: Option<String>,
    added_at: String,
    started_at: Option<String>,
    finished_at: Option<String>,
    #[serde(default)]
    auto_start: bool,
    torrent_file: Option<std::path::PathBuf>,
    torrent_staging: Option<std::path::PathBuf>,
}

impl Downloads {
    pub fn load(state_file: Option<std::path::PathBuf>) -> Self {
        let saved = state_file.as_ref().and_then(|path| {
            std::fs::read(path)
                .ok()
                .and_then(|bytes| match serde_json::from_slice::<SavedQueue>(&bytes) {
                    Ok(saved) => Some(saved),
                    Err(error) => {
                        tracing::warn!("could not restore download queue: {error}");
                        None
                    }
                })
        });
        let (paused, next_id, jobs) = match saved {
            Some(saved) => {
                let jobs = saved
                    .jobs
                    .into_iter()
                    .filter_map(|saved| {
                        let destination = rules::Destination::parse(&saved.destination)?;
                        if saved.torrent_file.as_ref().is_some_and(|file| !file.is_file()) {
                            return None;
                        }
                        Some(Job {
                            id: saved.id,
                            url: saved.url,
                            filename: saved.filename,
                            filename_locked: saved.filename_locked,
                            destination,
                            dest_path: saved.dest_path,
                            console: saved.console,
                            share: saved.share,
                            status: match saved.status.as_str() {
                                "running" | "queued" => Status::Queued,
                                "completed" => Status::Completed,
                                "cancelled" => Status::Cancelled,
                                _ => Status::Failed,
                            },
                            bytes_total: saved.bytes_total,
                            bytes_downloaded: saved.bytes_downloaded,
                            speed: 0,
                            log: saved.log,
                            error: saved.error,
                            added_at: saved.added_at,
                            started_at: saved.started_at,
                            finished_at: saved.finished_at,
                            auto_start: saved.auto_start,
                            cancel: Arc::new(AtomicBool::new(false)),
                            torrent_file: saved.torrent_file,
                            torrent_staging: saved.torrent_staging,
                        })
                    })
                    .collect::<Vec<_>>();
                (saved.paused, saved.next_id, jobs)
            }
            None => (true, 0, Vec::new()),
        };
        Self {
            jobs: Mutex::new(jobs),
            paused: AtomicBool::new(paused),
            next_id: Mutex::new(next_id),
            state_file,
            persist_lock: Mutex::new(()),
        }
    }

    fn persist(&self) {
        let Some(path) = &self.state_file else { return };
        let _guard = self.persist_lock.lock().unwrap_or_else(|p| p.into_inner());
        let next_id = *self.next_id.lock().unwrap_or_else(|p| p.into_inner());
        let paused = self.paused();
        let saved = self.with(|jobs| SavedQueue {
            paused,
            next_id,
            jobs: jobs
                .iter()
                .filter(|job| job.torrent_file.is_some() || rules::is_torrent(&job.url))
                .map(|job| SavedJob {
                    id: job.id.clone(),
                    url: job.url.clone(),
                    filename: job.filename.clone(),
                    filename_locked: job.filename_locked,
                    destination: job.destination.as_str().into(),
                    dest_path: job.dest_path.clone(),
                    console: job.console.clone(),
                    share: job.share,
                    status: job.status.as_str().into(),
                    bytes_total: job.bytes_total,
                    bytes_downloaded: job.bytes_downloaded,
                    speed: job.speed,
                    log: job.log.clone(),
                    error: job.error.clone(),
                    added_at: job.added_at.clone(),
                    started_at: job.started_at.clone(),
                    finished_at: job.finished_at.clone(),
                    auto_start: job.auto_start,
                    torrent_file: job.torrent_file.clone(),
                    torrent_staging: job.torrent_staging.clone(),
                })
                .collect(),
        });
        let result = (|| -> std::io::Result<()> {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let temporary = path.with_extension("tmp");
            std::fs::write(
                &temporary,
                serde_json::to_vec(&saved).map_err(std::io::Error::other)?,
            )?;
            std::fs::rename(temporary, path)
        })();
        if let Err(error) = result {
            tracing::warn!("could not save download queue: {error}");
        }
    }
}

impl Downloads {
    fn with<T>(&self, f: impl FnOnce(&mut Vec<Job>) -> T) -> T {
        let mut jobs = self.jobs.lock().unwrap_or_else(|p| p.into_inner());
        f(&mut jobs)
    }

    pub fn paused(&self) -> bool {
        self.paused.load(Ordering::Relaxed)
    }

    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Relaxed);
        self.persist();
    }

    pub fn add(&self, job: Job) -> String {
        let id = job.id.clone();
        self.with(|jobs| {
            jobs.push(job);
            // The oldest finished job goes first; a waiting one is never
            // dropped just because the list is long.
            while jobs.len() > MAX_JOBS {
                match jobs.iter().position(|job| job.status.finished()) {
                    Some(at) => {
                        jobs.remove(at);
                    }
                    None => break,
                }
            }
        });
        self.persist();
        id
    }

    pub fn start_now(&self, id: &str) {
        self.update(id, |job| job.auto_start = true);
        self.persist();
    }

    pub fn next_id(&self, kind: &str) -> String {
        let mut next = self.next_id.lock().unwrap_or_else(|p| p.into_inner());
        *next += 1;
        format!("{kind}-{next}")
    }

    /// Newest first, as the queue lists them.
    pub fn list(&self) -> Vec<Value> {
        self.with(|jobs| jobs.iter().rev().map(|job| job.to_json(false)).collect())
    }

    pub fn one(&self, id: &str) -> Option<Value> {
        self.with(|jobs| jobs.iter().find(|job| job.id == id).map(|job| job.to_json(true)))
    }

    /// Asks a running job to stop, and answers what it was doing.
    pub fn cancel(&self, id: &str) -> Option<Status> {
        self.with(|jobs| {
            let job = jobs.iter_mut().find(|job| job.id == id)?;
            if job.status == Status::Running || job.status == Status::Queued {
                job.cancel.store(true, Ordering::Relaxed);
            }
            Some(job.status)
        })
    }

    pub fn remove(&self, id: &str) -> bool {
        let removed = self.with(|jobs| {
            let Some(at) = jobs.iter().position(|job| job.id == id) else {
                return false;
            };
            if jobs[at].status == Status::Running {
                jobs[at].cancel.store(true, Ordering::Relaxed);
                jobs[at].status = Status::Cancelled;
                jobs[at].error = Some("cancelled".into());
            }
            if let Some(file) = &jobs[at].torrent_file {
                let _ = std::fs::remove_file(file);
            }
            if let Some(staging) = &jobs[at].torrent_staging {
                let _ = std::fs::remove_dir_all(staging);
            }
            jobs.remove(at);
            true
        });
        if removed {
            self.persist();
        }
        removed
    }

    pub fn clear_finished(&self) -> usize {
        let removed = self.with(|jobs| {
            let before = jobs.len();
            jobs.retain(|job| {
                if job.status.finished() {
                    if let Some(file) = &job.torrent_file {
                        let _ = std::fs::remove_file(file);
                    }
                    if let Some(staging) = &job.torrent_staging {
                        let _ = std::fs::remove_dir_all(staging);
                    }
                    false
                } else {
                    true
                }
            });
            before - jobs.len()
        });
        if removed > 0 {
            self.persist();
        }
        removed
    }

    pub fn retry(&self, id: &str) -> Result<(), &'static str> {
        let result = self.with(|jobs| {
            let job = jobs.iter_mut().find(|job| job.id == id).ok_or("job not found")?;
            if !matches!(job.status, Status::Failed | Status::Cancelled) {
                return Err("job is not failed or cancelled");
            }
            if job.url.starts_with("Uploaded:")
                && job.torrent_file.as_ref().is_none_or(|file| !file.is_file())
            {
                return Err("uploaded torrent file is missing; upload it again");
            }
            job.status = Status::Queued;
            job.error = None;
            job.bytes_total = 0;
            job.bytes_downloaded = 0;
            job.speed = 0;
            job.started_at = None;
            job.finished_at = None;
            job.cancel = Arc::new(AtomicBool::new(false));
            job.say("[manager] Retried\n");
            Ok(())
        });
        if result.is_ok() {
            self.persist();
        }
        result
    }

    fn update(&self, id: &str, f: impl FnOnce(&mut Job)) {
        self.with(|jobs| {
            if let Some(job) = jobs.iter_mut().find(|job| job.id == id) {
                f(job);
            }
        });
    }

    fn cancelled(&self, id: &str) -> bool {
        self.with(|jobs| {
            jobs.iter()
                .find(|job| job.id == id)
                .is_some_and(|job| job.cancel.load(Ordering::Relaxed))
        })
    }

    /// The next job to start, and whether this machine already has one
    /// running. A console's own transfer is not this machine's work.
    fn next_to_run(&self) -> Option<(String, rules::Destination)> {
        self.with(|jobs| {
            let busy = jobs
                .iter()
                .any(|job| job.status == Status::Running && job.destination == rules::Destination::Local);
            jobs.iter()
                .find(|job| {
                    job.status == Status::Queued
                        && (job.auto_start || !self.paused())
                        && (job.destination == rules::Destination::Console || !busy)
                })
                .map(|job| (job.id.clone(), job.destination))
        })
    }
}

/// Starts the worker. It looks twice a second for a job to start, and runs the
/// console's transfers alongside the one local download.
pub fn spawn_worker(state: Arc<State>) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_millis(500)).await;
            let Some((id, destination)) = state.downloads.next_to_run() else {
                continue;
            };
            state.downloads.update(&id, |job| {
                job.status = Status::Running;
                job.started_at = Some(p5_domain::bundle::now_iso8601());
            });
            let state = state.clone();
            // A console's transfer is the console's; this machine's one slot
            // stays free, so the loop does not await it.
            let task = async move {
                let outcome = match destination {
                    rules::Destination::Local => to_this_machine(&state, &id).await,
                    rules::Destination::Share => onto_a_share(&state, &id).await,
                    rules::Destination::Console => on_the_console(&state, &id).await,
                };
                finish(&state, &id, outcome);
            };
            match destination {
                // The console fetches its own; this machine's one slot stays
                // free for the transfers that do pass through it.
                rules::Destination::Console => {
                    tokio::spawn(task);
                }
                rules::Destination::Local | rules::Destination::Share => task.await,
            }
        }
    });
}

fn finish(state: &Arc<State>, id: &str, outcome: anyhow::Result<()>) {
    let cancelled = state.downloads.cancelled(id);
    let cleanup = state.downloads.with(|jobs| {
        jobs.iter_mut().find(|job| job.id == id).and_then(|job| {
            if outcome.is_ok() {
                job.torrent_staging.take()
            } else {
                None
            }
        })
    });
    if let Some(staging) = cleanup {
        let _ = std::fs::remove_dir_all(staging);
    }
    state.downloads.update(id, |job| {
        job.finished_at = Some(p5_domain::bundle::now_iso8601());
        if cancelled {
            job.status = Status::Cancelled;
            job.error = Some("cancelled".into());
            job.say("[manager] Cancelled\n");
            return;
        }
        match &outcome {
            Ok(()) => job.status = Status::Completed,
            Err(e) => {
                job.status = Status::Failed;
                job.error = Some(e.to_string());
                job.say(&format!("[manager] ERROR: {e}\n"));
            }
        }
        job.auto_start = false;
    });
    state.downloads.persist();
    match &outcome {
        Ok(()) if !cancelled => state.log("info", format!("download {id} completed")),
        Ok(()) => {}
        Err(e) => state.log("error", format!("download {id} failed: {e}")),
    }
}

/// What the job was asked to do, taken out of the registry so the transfer
/// itself holds no lock.
struct Plan {
    url: String,
    dest_path: String,
    filename: String,
    filename_locked: bool,
    console: Option<String>,
    share: Option<i64>,
    torrent_file: Option<std::path::PathBuf>,
}

fn plan_of(state: &Arc<State>, id: &str) -> anyhow::Result<Plan> {
    state.downloads.with(|jobs| {
        let job = jobs
            .iter()
            .find(|job| job.id == id)
            .ok_or_else(|| anyhow::anyhow!("that download is gone"))?;
        Ok(Plan {
            url: job.url.clone(),
            dest_path: job.dest_path.clone(),
            filename: job.filename.clone(),
            filename_locked: job.filename_locked,
            console: job.console.clone(),
            share: job.share,
            torrent_file: job.torrent_file.clone(),
        })
    })
}

/// A failed request, with the reason underneath it: reqwest's own message
/// names the URL and nothing else, which tells the user nothing about why.
fn why(error: &reqwest::Error) -> String {
    let mut cause: Option<&dyn std::error::Error> = std::error::Error::source(error);
    let mut said = error.to_string();
    while let Some(next) = cause {
        said = format!("{said}: {next}");
        cause = next.source();
    }
    said
}

/// A file fetched onto this machine, written as it arrives.
async fn to_this_machine(state: &Arc<State>, id: &str) -> anyhow::Result<()> {
    let plan = plan_of(state, id)?;
    if plan.torrent_file.is_some() || rules::is_torrent(&plan.url) {
        return from_other_people(state, id, &plan).await;
    }
    let file = std::path::Path::new(&plan.dest_path).join(&plan.filename);
    // A local download is written under the name the server gives it.
    fetch_into(state, id, &plan, &file, true).await
}

/// A torrent: the same queue and the same reporting, with the bytes coming
/// from other people rather than from one server.
async fn from_other_people(state: &Arc<State>, id: &str, plan: &Plan) -> anyhow::Result<()> {
    let (for_log, job_id) = (state.clone(), id.to_string());
    let say = move |line: &str| {
        let line = line.to_string();
        for_log
            .downloads
            .update(&job_id, |job| job.say(&format!("{line}\n")));
    };
    let (for_progress, job_id) = (state.clone(), id.to_string());
    let progress = move |progress: &crate::torrent::Progress| {
        for_progress.downloads.update(&job_id, |job| {
            job.bytes_total = progress.total;
            job.bytes_downloaded = progress.done;
            if let Some(name) = &progress.name {
                job.filename = name.clone();
            }
        });
    };
    let (for_cancel, job_id) = (state.clone(), id.to_string());
    let cancelled = move || for_cancel.downloads.cancelled(&job_id);
    let torrent_source = plan
        .torrent_file
        .as_ref()
        .map(|path| path.to_string_lossy().into_owned());
    let dht_file = state
        .data_dir
        .clone()
        .unwrap_or_else(std::env::temp_dir)
        .join("torrent-dht.json");
    crate::torrent::download(
        torrent_source.as_deref().unwrap_or(&plan.url),
        std::path::Path::new(&plan.dest_path),
        &dht_file,
        &say,
        &progress,
        &cancelled,
    )
    .await
    .map(|_| ())
}

/// The fetch itself: into that exact file, with the server allowed to rename
/// it as long as the caller did not.
async fn fetch_into(
    state: &Arc<State>,
    id: &str,
    plan: &Plan,
    into: &std::path::Path,
    // follow_rename: whether a name the server offers renames the file on
    // disk too. A file staged for somewhere else keeps its staging name;
    // only the name it arrives under there changes.
    follow_rename: bool,
) -> anyhow::Result<()> {
    use tokio::io::AsyncWriteExt;

    state
        .downloads
        .update(id, |job| job.say(&format!("[http] GET {}\n", plan.url)));
    let response = state
        .http
        .get(&plan.url)
        .send()
        .await
        .map_err(|e| anyhow::anyhow!(why(&e)))?;
    if !response.status().is_success() {
        anyhow::bail!("HTTP {}", response.status());
    }
    // The server may name the file itself, unless the caller already did.
    let mut filename = plan.filename.clone();
    if !plan.filename_locked {
        let offered = response
            .headers()
            .get(reqwest::header::CONTENT_DISPOSITION)
            .and_then(|value| value.to_str().ok())
            .and_then(rules::name_from_disposition);
        if let Some(offered) = offered.filter(|offered| *offered != filename) {
            filename = offered.clone();
            state.downloads.update(id, |job| {
                job.filename = offered.clone();
                job.say(&format!("[http] Filename from server: {offered}\n"));
            });
        }
    }
    let total = response.content_length().unwrap_or(0);
    let file = match (follow_rename, into.parent()) {
        (true, Some(folder)) => folder.join(&filename),
        _ => into.to_path_buf(),
    };
    state.downloads.update(id, |job| {
        job.bytes_total = total;
        job.say(&format!(
            "[http] Size: {}\n[http] -> {}\n",
            if total > 0 {
                format!("{:.1} MB", total as f64 / 1e6)
            } else {
                "unknown".to_string()
            },
            file.display()
        ));
    });

    let mut out = tokio::fs::File::create(&file).await?;
    let mut response = response;
    let mut done: u64 = 0;
    let mut said_at = std::time::Instant::now();
    let mut said_bytes = 0_u64;
    loop {
        if state.downloads.cancelled(id) {
            // A half-written file is not a download; it goes with the job.
            drop(out);
            let _ = tokio::fs::remove_file(&file).await;
            anyhow::bail!("cancelled");
        }
        let Some(chunk) = response.chunk().await? else {
            break;
        };
        out.write_all(&chunk).await?;
        done += chunk.len() as u64;
        let elapsed = said_at.elapsed();
        if elapsed >= Duration::from_millis(1500) {
            let speed = ((done - said_bytes) as f64 / elapsed.as_secs_f64()) as u64;
            let line = format!(
                "[http] {:.1} MB{} @ {:.2} MB/s\n",
                done as f64 / 1e6,
                if total > 0 {
                    format!(" {:.1}%", done as f64 / total as f64 * 100.0)
                } else {
                    String::new()
                },
                speed as f64 / 1e6
            );
            state.downloads.update(id, |job| {
                job.bytes_downloaded = done;
                job.speed = speed;
                job.say(&line);
            });
            said_at = std::time::Instant::now();
            said_bytes = done;
        } else {
            state.downloads.update(id, |job| job.bytes_downloaded = done);
        }
    }
    out.flush().await?;
    state.downloads.update(id, |job| {
        job.bytes_downloaded = done;
        job.speed = 0;
        job.say(&format!("[http] Downloaded {:.2} MB\n", done as f64 / 1e6));
    });
    Ok(())
}

/// A file onto a Windows share. smbclient cannot fetch a URL, so the file
/// comes here first and then goes over - and the half-finished copy never
/// stays on this machine.
async fn onto_a_share(state: &Arc<State>, id: &str) -> anyhow::Result<()> {
    let plan = plan_of(state, id)?;
    let share_id = plan
        .share
        .ok_or_else(|| anyhow::anyhow!("no share on that job"))?;
    let source = state
        .db
        .source(share_id)?
        .ok_or_else(|| anyhow::anyhow!("Source #{share_id} no longer exists"))?;
    let share = p5_domain::smb::Share::read(&source);

    // The staging folder: this build's own, so a half-download is never left
    // among the user's files.
    let staging = state
        .data_dir
        .clone()
        .unwrap_or_else(std::env::temp_dir)
        .join("downloads");
    std::fs::create_dir_all(&staging)?;
    if plan.torrent_file.is_some() || rules::is_torrent(&plan.url) {
        let remote_dir = plan
            .dest_path
            .strip_prefix(&share.target())
            .unwrap_or_default()
            .trim_start_matches('/')
            .to_string();
        let torrent_staging = state
            .downloads
            .with(|jobs| {
                jobs.iter()
                    .find(|job| job.id == id)
                    .and_then(|job| job.torrent_staging.clone())
            })
            .unwrap_or_else(|| staging.join(format!("{id}-torrent")));
        std::fs::create_dir_all(&torrent_staging)?;
        let torrent_plan = Plan {
            dest_path: torrent_staging.to_string_lossy().to_string(),
            ..plan
        };
        from_other_people(state, id, &torrent_plan).await?;
        let uploaded = p5_console::smb::upload_dir(&share, &torrent_staging, &remote_dir)
            .await
            .map_err(|e| anyhow::anyhow!("SMB upload failed: {e}"))?;
        state
            .downloads
            .update(id, |job| job.say(&format!("[smb] uploaded {uploaded} file(s)\n")));
        let _ = std::fs::remove_dir_all(&torrent_staging);
        return Ok(());
    }
    let staged = staging.join(format!("{id}-{}", plan.filename));
    state.downloads.update(id, |job| {
        job.say(&format!("[smb] staging through {}", staged.display()));
    });
    // The same fetch as a local download, into the staging folder.
    let outcome = fetch_into(state, id, &plan, &staged, false).await;
    let name = state
        .downloads
        .with(|jobs| {
            jobs.iter()
                .find(|job| job.id == id)
                .map(|job| job.filename.clone())
        })
        .unwrap_or(plan.filename);
    let result = match outcome {
        Ok(()) => {
            state.downloads.update(id, |job| {
                job.say(&format!("[smb] put -> {}/{name}", plan.dest_path));
            });
            let folder = plan
                .dest_path
                .strip_prefix(&share.target())
                .unwrap_or_default()
                .trim_start_matches('/')
                .to_string();
            p5_console::smb::upload(&share, &staged, &folder, &name)
                .await
                .map_err(|e| anyhow::anyhow!("SMB upload failed: {e}"))
        }
        Err(e) => Err(e),
    };
    let _ = std::fs::remove_file(&staged);
    result.map(|()| {
        state.downloads.update(id, |job| job.say("[smb] OK"));
    })
}

/// A file the console fetches itself: this only asks, and then watches.
async fn on_the_console(state: &Arc<State>, id: &str) -> anyhow::Result<()> {
    let plan = plan_of(state, id)?;
    let ip = plan
        .console
        .clone()
        .ok_or_else(|| anyhow::anyhow!("no console on that job"))?;
    if plan.torrent_file.is_some() || rules::is_torrent(&plan.url) {
        return on_ps5_transmission(state, id, &ip, &plan).await;
    }
    let (port, _) = crate::handlers::files::connection(state, &ip);
    let folder = plan
        .dest_path
        .split_once(':')
        .map(|(_, path)| path.to_string())
        .unwrap_or_else(|| plan.dest_path.clone());

    let (version, token) = p5_console::zftpd::connect(&state.http, &ip, port).await?;
    state.downloads.update(id, |job| {
        job.say(&format!("[ps5] zftpd {version} on {ip}:{port}\n"))
    });
    let started =
        p5_console::zftpd::start_download(&state.http, &ip, port, &token, &plan.url, &folder).await?;
    let remote_id = started.get("id").cloned().unwrap_or(Value::Null);
    state.downloads.update(id, |job| {
        if let Some(name) = started.get("name").and_then(Value::as_str) {
            job.filename = name.to_string();
        }
        job.say(&format!(
            "[ps5] console accepted transfer #{remote_id}{}\n",
            if started.get("queued") == Some(&json!(true)) {
                " (queued on console)"
            } else {
                ""
            }
        ));
    });

    let mut failures = 0;
    let mut missing = 0;
    loop {
        tokio::time::sleep(CONSOLE_POLL).await;
        if state.downloads.cancelled(id) {
            let _ = p5_console::zftpd::cancel_download(&state.http, &ip, port, &token, &remote_id).await;
            anyhow::bail!("cancelled");
        }
        let transfers = match p5_console::zftpd::transfers(&state.http, &ip, port).await {
            Ok(transfers) => {
                failures = 0;
                transfers
            }
            Err(e) => {
                failures += 1;
                if failures >= CONSOLE_POLL_FAILURES {
                    anyhow::bail!("Lost contact with the console while it was downloading ({e})");
                }
                continue;
            }
        };
        let Some(transfer) = transfers.iter().find(|t| t.get("id") == Some(&remote_id)) else {
            missing += 1;
            if missing >= 5 {
                anyhow::bail!("The console no longer lists this transfer (zftpd was restarted?)");
            }
            continue;
        };
        missing = 0;
        let number = |key: &str| transfer.get(key).and_then(Value::as_u64).unwrap_or(0);
        let (downloaded, size, speed) = (number("downloaded"), number("total_size"), number("speed"));
        let name = transfer.get("name").and_then(Value::as_str).map(str::to_string);
        let destination = transfer
            .get("dst")
            .and_then(Value::as_str)
            .map(|dst| format!("{ip}:{dst}"));
        state.downloads.update(id, |job| {
            job.bytes_downloaded = downloaded;
            job.bytes_total = size;
            job.speed = speed;
            if let Some(name) = name {
                job.filename = name;
            }
            if let Some(destination) = destination {
                job.dest_path = destination;
            }
        });
        if transfer.get("cancelled") == Some(&json!(true)) {
            anyhow::bail!("Cancelled on the console");
        }
        if let Some(error) = transfer.get("error").and_then(Value::as_str) {
            if !error.is_empty() {
                anyhow::bail!("Console download failed: {error}");
            }
        }
        if transfer.get("done") == Some(&json!(true)) {
            state.downloads.update(id, |job| job.say("[ps5] OK\n"));
            return Ok(());
        }
    }
}

const TRANSMISSION_ELF: &str = "Transmission-0.4.elf";
const TRANSMISSION_ELF_URL: &str =
    "https://github.com/freefelt/Transmission-PS5/releases/download/0.4/Transmission-0.4.elf";
const TRANSMISSION_ELF_SHA256: &str = "bce3465e22c72e8d849f3a5973e88433b01d4391a65b0b30a76d5c7c5c0dfa51";

async fn transmission_elf(state: &State) -> anyhow::Result<Vec<u8>> {
    let dir = state
        .payloads_dir
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("the payload folder is not configured"))?;
    let path = dir.join(TRANSMISSION_ELF);
    let bytes = match tokio::fs::read(&path).await {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let response = state
                .http
                .get(TRANSMISSION_ELF_URL)
                .timeout(Duration::from_secs(90))
                .send()
                .await?;
            if !response.status().is_success()
                || response
                    .content_length()
                    .is_some_and(|length| length > 32 * 1024 * 1024)
            {
                anyhow::bail!("could not download the Transmission-PS5 payload");
            }
            let bytes = response.bytes().await?.to_vec();
            if bytes.len() > 32 * 1024 * 1024 {
                anyhow::bail!("Transmission-PS5 payload is unexpectedly large");
            }
            verify_transmission_elf(&bytes)?;
            tokio::fs::create_dir_all(dir).await?;
            tokio::fs::write(path, &bytes).await?;
            bytes
        }
        Err(error) => return Err(error.into()),
    };
    verify_transmission_elf(&bytes)?;
    Ok(bytes)
}

fn verify_transmission_elf(bytes: &[u8]) -> anyhow::Result<()> {
    if hex::encode(Sha256::digest(bytes)) != TRANSMISSION_ELF_SHA256 {
        anyhow::bail!("Transmission-PS5 payload failed its SHA-256 check");
    }
    Ok(())
}

async fn transmission_rpc(
    http: &reqwest::Client,
    ip: &str,
    method: &str,
    arguments: Value,
) -> anyhow::Result<Value> {
    let host = if ip.contains(':') {
        format!("[{ip}]")
    } else {
        ip.to_string()
    };
    let url = format!("http://{host}:9091/transmission/rpc");
    let body = json!({ "method": method, "arguments": arguments });
    let mut response = http
        .post(&url)
        .timeout(Duration::from_secs(10))
        .json(&body)
        .send()
        .await?;
    if response.status() == reqwest::StatusCode::CONFLICT {
        let session_id = response
            .headers()
            .get("X-Transmission-Session-Id")
            .and_then(|value| value.to_str().ok())
            .ok_or_else(|| anyhow::anyhow!("Transmission omitted its RPC session id"))?
            .to_string();
        response = http
            .post(&url)
            .timeout(Duration::from_secs(10))
            .header("X-Transmission-Session-Id", session_id)
            .json(&body)
            .send()
            .await?;
    }
    let status = response.status();
    let bytes = response.bytes().await?;
    if !status.is_success() {
        anyhow::bail!("Transmission RPC returned HTTP {status}");
    }
    let result: Value = serde_json::from_slice(&bytes)?;
    if result.get("result").and_then(Value::as_str) != Some("success") {
        anyhow::bail!(
            "Transmission RPC {method} failed: {}",
            result
                .get("result")
                .and_then(Value::as_str)
                .unwrap_or("unknown error")
        );
    }
    Ok(result.get("arguments").cloned().unwrap_or(Value::Null))
}

async fn on_ps5_transmission(state: &Arc<State>, id: &str, ip: &str, plan: &Plan) -> anyhow::Result<()> {
    if transmission_rpc(&state.http, ip, "session-get", json!({}))
        .await
        .is_err()
    {
        state.downloads.update(id, |job| {
            job.say("[ps5] Sending Transmission-PS5 payload to ELF loader\n")
        });
        let elf = transmission_elf(state).await?;
        let target = ip.to_string();
        tokio::task::spawn_blocking(move || p5_console::probe::send_elf(&target, 9021, &elf)).await??;
        let mut ready = false;
        for _ in 0..30 {
            tokio::time::sleep(Duration::from_secs(1)).await;
            if transmission_rpc(&state.http, ip, "session-get", json!({}))
                .await
                .is_ok()
            {
                ready = true;
                break;
            }
        }
        if !ready {
            anyhow::bail!("Transmission did not start on the PS5");
        }
        state
            .downloads
            .update(id, |job| job.say("[ps5] Transmission is ready\n"));
    }

    let add_arguments = if let Some(file) = &plan.torrent_file {
        let bytes = tokio::fs::read(file).await?;
        json!({ "metainfo": BASE64.encode(bytes), "paused": false })
    } else {
        json!({ "filename": plan.url, "paused": false })
    };
    let added = transmission_rpc(&state.http, ip, "torrent-add", add_arguments).await?;
    let torrent = added
        .get("torrent-added")
        .or_else(|| added.get("torrent-duplicate"))
        .ok_or_else(|| anyhow::anyhow!("Transmission did not return the added torrent"))?;
    let torrent_id = torrent
        .get("id")
        .and_then(Value::as_u64)
        .ok_or_else(|| anyhow::anyhow!("Transmission returned an invalid torrent id"))?;
    state.downloads.update(id, |job| {
        if let Some(name) = torrent.get("name").and_then(Value::as_str) {
            job.filename = name.to_string();
        }
        job.say("[ps5] Torrent accepted by Transmission; monitoring progress\n");
    });
    transmission_rpc(&state.http, ip, "torrent-start", json!({ "ids": [torrent_id] })).await?;

    let mut failures = 0;
    loop {
        tokio::time::sleep(CONSOLE_POLL).await;
        if state.downloads.cancelled(id) {
            let _ = transmission_rpc(&state.http, ip, "torrent-stop", json!({ "ids": [torrent_id] })).await;
            anyhow::bail!("cancelled");
        }
        let response = match transmission_rpc(
            &state.http,
            ip,
            "torrent-get",
            json!({
                "ids": [torrent_id],
                "fields": ["name", "percentDone", "totalSize", "downloadedEver", "rateDownload", "errorString"]
            }),
        )
        .await
        {
            Ok(response) => {
                failures = 0;
                response
            }
            Err(error) => {
                failures += 1;
                if failures >= CONSOLE_POLL_FAILURES {
                    anyhow::bail!("Lost contact with Transmission on the PS5: {error}");
                }
                continue;
            }
        };
        let Some(torrent) = response
            .get("torrents")
            .and_then(Value::as_array)
            .and_then(|torrents| torrents.first())
        else {
            anyhow::bail!("Transmission no longer lists this torrent");
        };
        let number = |key: &str| torrent.get(key).and_then(Value::as_u64).unwrap_or(0);
        let (downloaded, total, speed) = (
            number("downloadedEver"),
            number("totalSize"),
            number("rateDownload"),
        );
        let name = torrent.get("name").and_then(Value::as_str).map(str::to_string);
        state.downloads.update(id, |job| {
            job.bytes_downloaded = downloaded.min(total);
            job.bytes_total = total;
            job.speed = speed;
            if let Some(name) = name {
                job.filename = name;
            }
        });
        if let Some(error) = torrent.get("errorString").and_then(Value::as_str) {
            if !error.is_empty() {
                anyhow::bail!("Transmission: {error}");
            }
        }
        if torrent
            .get("percentDone")
            .and_then(Value::as_f64)
            .is_some_and(|progress| progress >= 1.0)
        {
            state
                .downloads
                .update(id, |job| job.say("[ps5] Torrent complete\n"));
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(id: &str, status: Status, destination: rules::Destination) -> Job {
        Job {
            id: id.into(),
            url: "https://x.test/a.pkg".into(),
            filename: "a.pkg".into(),
            filename_locked: false,
            destination,
            dest_path: "/data".into(),
            console: None,
            share: None,
            status,
            bytes_total: 0,
            bytes_downloaded: 0,
            speed: 0,
            log: String::new(),
            error: None,
            added_at: "now".into(),
            started_at: None,
            finished_at: None,
            cancel: Arc::new(AtomicBool::new(false)),
            auto_start: false,
            torrent_file: None,
            torrent_staging: None,
        }
    }

    #[test]
    fn one_local_download_runs_at_a_time_and_a_console_never_waits_for_it() {
        let downloads = Downloads::default();
        downloads.add(job("a", Status::Running, rules::Destination::Local));
        downloads.add(job("b", Status::Queued, rules::Destination::Local));
        downloads.add(job("c", Status::Queued, rules::Destination::Console));
        // A paused queue starts nothing at all, whatever is waiting.
        assert!(downloads.next_to_run().is_none());
        downloads.set_paused(false);
        // This machine is busy, so the waiting local job stays waiting while
        // the console fetches its own file.
        assert_eq!(downloads.next_to_run().map(|(id, _)| id), Some("c".into()));
        // Once it is free, order decides.
        downloads.update("a", |job| job.status = Status::Completed);
        assert_eq!(downloads.next_to_run().map(|(id, _)| id), Some("b".into()));
    }

    #[test]
    fn the_queue_starts_paused_and_a_finished_job_can_be_cleared() {
        let downloads = Downloads::default();
        assert!(downloads.paused());
        downloads.add(job("a", Status::Completed, rules::Destination::Local));
        downloads.add(job("b", Status::Queued, rules::Destination::Local));
        assert_eq!(downloads.clear_finished(), 1);
        assert_eq!(downloads.list().len(), 1);
        // Newest first, and a listing leaves the log out.
        assert_eq!(downloads.list()[0]["id"], json!("b"));
        assert!(downloads.list()[0].get("log").is_none());
        assert!(downloads.one("b").is_some_and(|job| job.get("log").is_some()));
    }

    #[test]
    fn cancelling_marks_the_job_and_removing_a_running_one_stops_it() {
        let downloads = Downloads::default();
        downloads.add(job("a", Status::Running, rules::Destination::Local));
        assert_eq!(downloads.cancel("a"), Some(Status::Running));
        assert!(downloads.cancelled("a"));
        assert!(downloads.cancel("missing").is_none());
        assert!(downloads.remove("a"));
        assert!(!downloads.remove("a"));
    }

    #[test]
    fn a_long_log_keeps_its_end_where_the_failure_is() {
        let mut job = job("a", Status::Running, rules::Destination::Local);
        job.say(&"x".repeat(MAX_LOG));
        job.say("the last line\n");
        assert_eq!(job.log.len(), MAX_LOG);
        assert!(job.log.ends_with("the last line\n"));
    }

    #[test]
    fn progress_is_reported_the_way_the_queue_shows_it() {
        let mut job = job("a", Status::Running, rules::Destination::Console);
        job.bytes_total = 400;
        job.bytes_downloaded = 100;
        let shown = job.to_json(false);
        assert_eq!(shown["progress"], json!(25));
        assert_eq!(shown["dest_kind"], json!("ps5"));
        assert_eq!(shown["type"], json!("download"));
    }
}
