//! Downloads. A file onto this machine, a file onto a share, and a file onto
//! the console, which is streamed: the bytes come in over HTTP and go out
//! over FTP as they arrive, so nothing is written here and nothing on the
//! console is needed but its FTP server. All of those pass through this
//! machine, so they take its one slot in turn and the queue order means
//! something. A torrent on the console is the exception: Transmission runs
//! there and fetches it itself, so it neither waits for that slot nor holds
//! it.
//!
//! The queue starts paused, as the Node backend's does: adding a download is
//! not the same as starting it.

use crate::state::State;
use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use p5_domain::download as rules;
use p5_domain::links;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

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
    /// Unpack the archive once it has landed, wherever it landed.
    pub unpack: bool,
    /// The archive's password, for an archive that has one. Kept with the job
    /// because a retry needs it again; it is never sent back to the browser.
    pub password: Option<String>,
    /// What the server said the file was, the last time this job streamed it
    /// onto a console: its ETag, or when it was last modified. A half-written
    /// file is only carried on with when the source still answers the same.
    pub source_tag: Option<String>,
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
    #[serde(default)]
    source_tag: Option<String>,
    #[serde(default)]
    unpack: bool,
    #[serde(default)]
    password: Option<String>,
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
                            source_tag: saved.source_tag,
                            unpack: saved.unpack,
                            password: saved.password,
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
                    source_tag: job.source_tag.clone(),
                    unpack: job.unpack,
                    password: job.password.clone(),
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
    /// The next job to start, and whether its bytes pass through this
    /// machine. Only one that does runs at a time.
    fn next_to_run(&self) -> Option<(String, rules::Destination, bool)> {
        self.with(|jobs| {
            let busy = jobs
                .iter()
                .any(|job| job.status == Status::Running && through_here(job));
            jobs.iter()
                .find(|job| {
                    job.status == Status::Queued
                        && (job.auto_start || !self.paused())
                        && (!through_here(job) || !busy)
                })
                .map(|job| (job.id.clone(), job.destination, through_here(job)))
        })
    }
}

/// Whether a job's bytes pass through this machine. Everything does except a
/// torrent the console fetches itself, which has its own downloader there.
fn through_here(job: &Job) -> bool {
    if job.destination != rules::Destination::Console {
        return true;
    }
    job.torrent_file.is_none() && !rules::is_torrent(&job.url)
}

/// Starts the worker. It looks twice a second for a job to start, and runs one
/// transfer through this machine at a time.
pub fn spawn_worker(state: Arc<State>) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_millis(500)).await;
            let Some((id, destination, through_here)) = state.downloads.next_to_run() else {
                continue;
            };
            state.downloads.update(&id, |job| {
                job.status = Status::Running;
                job.started_at = Some(p5_domain::bundle::now_iso8601());
            });
            let state = state.clone();
            let task = async move {
                let outcome = match destination {
                    rules::Destination::Local => to_this_machine(&state, &id).await,
                    rules::Destination::Share => onto_a_share(&state, &id).await,
                    rules::Destination::Console => on_the_console(&state, &id).await,
                };
                finish(&state, &id, outcome);
            };
            if through_here {
                task.await;
            } else {
                // The console fetches that one itself, so this machine's one
                // slot stays free for the transfers that do pass through it.
                tokio::spawn(task);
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
        Ok(()) if !cancelled => {
            state.log("info", format!("download {id} completed"));
            unpack_when_asked(state, id);
        }
        Ok(()) => {}
        Err(e) => state.log("error", format!("download {id} failed: {e}")),
    }
}

/// Unpacking a download the user asked to have unpacked. The archive is not
/// moved: the extract queue takes it from wherever it landed - this machine,
/// a share or the console - unpacks it here and puts what came out back
/// there, which is the one way to unpack a console's archive without needing
/// anything on the console.
fn unpack_when_asked(state: &Arc<State>, id: &str) {
    let Some((name, dest_path, console, share, password)) = state.downloads.with(|jobs| {
        jobs.iter()
            .find(|job| job.id == id)
            .filter(|job| job.unpack)
            .map(|job| {
                (
                    job.filename.clone(),
                    job.dest_path.clone(),
                    job.console.clone(),
                    job.share,
                    job.password.clone().unwrap_or_default(),
                )
            })
    }) else {
        return;
    };
    if p5_domain::archive::detect(&name).is_none() {
        state.downloads.update(id, |job| {
            job.say("[unpack] not an archive this app can unpack - left as it is\n")
        });
        return;
    }
    let folder = dest_path
        .split_once(':')
        .map(|(_, path)| path.to_string())
        .unwrap_or_else(|| dest_path.clone());
    let at = |folder: &str| format!("{}/{name}", folder.trim_end_matches('/'));
    let body = match (console.clone(), share) {
        (Some(ip), _) => json!({
            "source": "ftp", "ip": ip, "remote_path": at(&folder),
            "dest_kind": "ftp-back", "password": password,
        }),
        (None, Some(source_id)) => json!({
            "source": "smb", "source_id": source_id, "filename": name,
            "smb_path": folder, "dest_kind": "smb-back", "password": password,
        }),
        (None, None) => json!({
            "source": "local-fs", "local_path": at(&folder), "password": password,
        }),
    };
    // An archive on the console is unpacked there by a payload: nothing has
    // to come back over the network for it. If that cannot be done - no
    // loader running, no payload to be had - the extract queue's way is
    // still there, which fetches it here and puts the result back.
    if let Some(ip) = console.clone() {
        let (state, id, folder, name, password) = (
            state.clone(),
            id.to_string(),
            folder.clone(),
            name.clone(),
            password.clone(),
        );
        let fallback = body.clone();
        tokio::spawn(async move {
            state.downloads.update(&id, |job| {
                job.say("[unpack] unpacking on the console - follow it in this job's log\n")
            });
            match unpack_on_console(&state, &id, &ip, &folder, &name, &password).await {
                Ok(()) => {}
                Err(e) => {
                    state.downloads.update(&id, |job| {
                        job.say(&format!(
                            "[unpack] the console could not do it ({e}) - fetching it back here instead\n"
                        ))
                    });
                    queue_an_extraction(&state, &id, &name, fallback);
                }
            }
        });
        return;
    }
    queue_an_extraction(state, id, &name, body);
}

/// Hands an archive to the extract queue, which fetches it from wherever it
/// is, unpacks it here and puts what came out back.
fn queue_an_extraction(state: &Arc<State>, id: &str, name: &str, body: Value) {
    // The same check the Extract screen's own route makes, so a job that
    // cannot work is said so here instead of failing later in the queue.
    match crate::handlers::queue::plan_extract_in(Some(state), &body) {
        Ok(_) => {
            let job = state.jobs.add("extract", name, body);
            state.downloads.update(id, |download| {
                download.say(&format!("[unpack] queued as {job} - follow it in Tasks\n"))
            });
            state.log(
                "info",
                format!("Queued extraction {job}: {name} (after download {id})"),
            );
        }
        Err(e) => {
            state
                .downloads
                .update(id, |job| job.say(&format!("[unpack] could not be queued: {e}\n")));
            state.log("warn", format!("download {id}: unpacking was not queued: {e}"));
        }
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
    source_tag: Option<String>,
    password: Option<String>,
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
            source_tag: job.source_tag.clone(),
            password: job.password.clone(),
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

/// A file onto the console. Nothing is written on this machine: the bytes
/// come in over HTTP and go straight out over FTP as they arrive.
async fn on_the_console(state: &Arc<State>, id: &str) -> anyhow::Result<()> {
    let plan = plan_of(state, id)?;
    let ip = plan
        .console
        .clone()
        .ok_or_else(|| anyhow::anyhow!("no console on that job"))?;
    if plan.torrent_file.is_some() || rules::is_torrent(&plan.url) {
        return on_ps5_transmission(state, id, &ip, &plan).await;
    }
    streamed_onto_the_console(state, id, &plan, &ip).await
}

/// A file streamed onto the console. One HTTP connection is only as fast as
/// the file host allows and these hosts cap one, so several fetch different
/// ranges at once; they go into the console's single FTP connection in the
/// order the file has, under a `.ps5part` name that is renamed to the real
/// one only once every byte is there - so an interrupted transfer can never
/// be taken for a finished game. What was already written stays on the
/// console, and a retry carries on from it as long as the server still
/// answers with the same file. The console's own downloader is not used:
/// this needs nothing there but the FTP server that is already running.
async fn streamed_onto_the_console(
    state: &Arc<State>,
    id: &str,
    plan: &Plan,
    ip: &str,
) -> anyhow::Result<()> {
    let (port, login) = crate::handlers::files::connection(state, ip);
    let folder = plan
        .dest_path
        .split_once(':')
        .map(|(_, path)| path.to_string())
        .unwrap_or_else(|| plan.dest_path.clone());
    let source = probe_source(state, id, plan).await?;
    let (total, ranged, name, tag) = (
        source.total,
        source.ranged,
        source.name.clone(),
        source.tag.clone(),
    );
    let part = rules::part_name(&name, id);
    let path = |file: &str| format!("{}/{file}", folder.trim_end_matches('/'));
    // What an earlier run of this job left on the console. Carrying on with
    // it needs a server that serves ranges and the same file behind the
    // address; anything else starts again, because half of one file followed
    // by half of another is worse than a download that takes longer.
    let mut have = on_console_already(ip, port, &login, &path(&part)).await;
    let same_file = tag.is_some() && tag == plan.source_tag;
    if have > 0 && !(ranged && total > 0 && have <= total && same_file) {
        let said = if same_file {
            "the server will not serve ranges"
        } else {
            "the file behind that address changed"
        };
        state.downloads.update(id, |job| {
            job.say(&format!("[stream] starting {part} again: {said}\n"))
        });
        let (gone_ip, gone_login, gone_part) = (ip.to_string(), login.clone(), path(&part));
        let _ = tokio::task::spawn_blocking(move || {
            p5_console::ftp::remove(&gone_ip, port, &gone_login, &gone_part, false)
        })
        .await;
        have = 0;
    }
    let lanes = if ranged
        && total.saturating_sub(have) > rules::STREAM_SEGMENT
        && !links::single_connection(&source.url)
    {
        rules::STREAM_WORKERS
    } else {
        1
    };
    state.downloads.update(id, |job| {
        job.filename = name.clone();
        job.bytes_total = total;
        job.bytes_downloaded = have;
        job.source_tag = tag.clone();
        job.say(&format!(
            "[stream] {} -> {ip}:{folder}/{name} ({lanes} connection{}){}\n",
            if total > 0 {
                format!("{:.1} MB", total as f64 / 1e6)
            } else {
                "size unknown".to_string()
            },
            if lanes == 1 { "" } else { "s" },
            if have > 0 {
                format!(", carrying on at {:.1} MB", have as f64 / 1e6)
            } else {
                String::new()
            },
        ));
    });

    let (tx, rx) = tokio::sync::mpsc::channel::<Vec<u8>>(lanes);
    let written = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let stopped = Arc::new(AtomicBool::new(false));
    // The FTP side is blocking, and it is what holds the HTTP side back: the
    // segments wait in the channel until the console has taken the ones
    // before them.
    let writer = {
        let (ip, login, folder, part) = (ip.to_string(), login.clone(), folder.clone(), part.clone());
        let (written, stopped) = (written.clone(), stopped.clone());
        tokio::task::spawn_blocking(move || {
            let mut pipe = Pipe {
                rx,
                held: Vec::new(),
                at: 0,
                written,
                stopped,
            };
            if have > 0 {
                p5_console::ftp::append_reader(&ip, port, &login, &mut pipe, &folder, &part)
            } else {
                p5_console::ftp::upload_reader(&ip, port, &login, &mut pipe, &folder, &part)
            }
        })
    };
    let fetched = feed(state, id, &source.url, have, total, lanes, tx, &written).await;
    if fetched.is_err() {
        // The FTP side is in the middle of a file it will never finish;
        // failing its next read is how it is told to stop.
        stopped.store(true, Ordering::Relaxed);
    }
    let sent = writer.await?;
    // How much the console actually took this time round: nothing, after a
    // resume, means its FTP server would not add to the part file.
    let took = *sent.as_ref().unwrap_or(&0);
    // When the console's FTP gives up, the feed fails too - its bytes have
    // nowhere to go - so the console's own complaint is the one worth showing;
    // the feed's "nobody is taking this" says nothing about why.
    let outcome = match sent {
        Err(e) => Err(anyhow::anyhow!("{}", console_said(&e.to_string()))),
        Ok(sent) => fetched.map(|()| sent),
    }
    .and_then(|sent| {
        let on_console = have + sent;
        if total > 0 && on_console != total {
            anyhow::bail!("the console took {on_console} of {total} bytes");
        }
        Ok(on_console)
    });
    let sent = match outcome {
        Ok(sent) => sent,
        Err(e) => {
            if have > 0 && took == 0 {
                // Carrying on was refused before a single byte went over, so
                // the part is of no use to anyone: taking it away is what
                // makes the next try start the file again.
                let (gone_ip, gone_login, gone_part) = (ip.to_string(), login.clone(), path(&part));
                let _ = tokio::task::spawn_blocking(move || {
                    p5_console::ftp::remove(&gone_ip, port, &gone_login, &gone_part, false)
                })
                .await;
                state.downloads.update(id, |job| {
                    job.bytes_downloaded = 0;
                    job.say("[stream] the console's FTP would not add to the part file - it is gone, so a retry starts the file again\n");
                });
                return Err(anyhow::anyhow!(
                    "{e} - the console's FTP server cannot carry on a part file, so a retry starts it again"
                ));
            }
            // Whether a retry can carry on is not ours to assume: a console
            // that stopped mid-file often throws the part away itself.
            let kept = on_console_already(ip, port, &login, &path(&part)).await;
            state.downloads.update(id, |job| {
                job.bytes_downloaded = kept;
                job.say(&if kept > 0 {
                    format!("[stream] {part} is still on the console, {kept} bytes - a retry carries on from it\n")
                } else {
                    "[stream] the console did not keep the part file, so a retry starts the file again\n"
                        .to_string()
                })
            });
            return Err(e);
        }
    };
    let (from, to) = (path(&part), path(&name));
    let (moved_ip, moved_login) = (ip.to_string(), login.clone());
    tokio::task::spawn_blocking(move || p5_console::ftp::rename(&moved_ip, port, &moved_login, &from, &to))
        .await??;
    state.downloads.update(id, |job| {
        job.bytes_downloaded = sent;
        job.speed = 0;
        job.say(&format!(
            "[stream] {:.2} MB on the console as {name}\n",
            sent as f64 / 1e6
        ));
    });
    Ok(())
}

/// How much of a half-written file is on the console already. A file that is
/// not there, or a console that will not say, is nothing to carry on with.
async fn on_console_already(ip: &str, port: u16, login: &p5_console::ftp::Login, path: &str) -> u64 {
    let (ip, login, path) = (ip.to_string(), login.clone(), path.to_string());
    tokio::task::spawn_blocking(move || p5_console::ftp::size_of(&ip, port, &login, &path))
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or(0)
}

/// What is behind the address: the file itself, how big it is, whether the
/// server serves ranges of it, what it is called, and what it says the file
/// is - its ETag, or when it was last modified, which is how a resumed
/// transfer knows it is the same file.
struct Source {
    url: String,
    total: u64,
    ranged: bool,
    name: String,
    tag: Option<String>,
}

/// How much of a page is read while looking for the file it points at. A
/// share page is a few hundred kilobytes; anything longer is not one.
const PAGE_LIMIT: usize = 2 * 1024 * 1024;

/// Asks what is behind the address, following a share page to the file on it.
/// One byte is asked for: a server that answers `206` with a `Content-Range`
/// can be fetched by several connections at once.
async fn probe_source(state: &Arc<State>, id: &str, plan: &Plan) -> anyhow::Result<Source> {
    let mut url = links::pre_resolve(&plan.url);
    if url != plan.url {
        state.downloads.update(id, |job| {
            job.say(&format!("[http] the file behind that page: {url}\n"))
        });
    }
    // A host that says where its file is in JSON rather than on a page, and
    // hands it over only when the share's password has been sent first.
    if links::json_step(&url, None).is_some() {
        match where_the_json_says(state, &url, plan).await {
            Ok(found) => {
                state.downloads.update(id, |job| {
                    job.say(&format!("[http] the file that share is: {found}\n"))
                });
                url = found;
            }
            Err(e) => {
                state
                    .downloads
                    .update(id, |job| job.say(&format!("[http] {e}\n")));
            }
        }
    }
    state
        .downloads
        .update(id, |job| job.say(&format!("[http] GET {url}\n")));
    let mut response = ask_for_one_byte(state, &url).await?;
    // A page, not a file: the link its own download button uses is on it.
    if is_a_page(&response) {
        let page = read_page(state, &url).await?;
        // Rootz hands its own page a short id and a token, and says which
        // file that is only when both come back.
        let from_rootz = match links::rootz_step(&url, &page) {
            Some((asked, headers)) => read_json(state, &asked, &headers)
                .await
                .ok()
                .and_then(|body| links::rootz_file(&body)),
            None => None,
        };
        let found = from_rootz
            .or_else(|| links::from_page(&url, &page))
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "{}no file on that page - open it in a browser, start the download there and \
                 copy the address it uses (Ctrl+J shows it)",
                    links::browser_hint(&url)
                        .map(|hint| format!("{hint} "))
                        .unwrap_or_default(),
                )
            })?;
        state.downloads.update(id, |job| {
            job.say(&format!("[http] the file on that page: {found}\n"))
        });
        url = found;
        response = ask_for_one_byte(state, &url).await?;
        if is_a_page(&response) {
            anyhow::bail!("that address answers with a web page, not a file");
        }
    }
    let ranged = response.status() == reqwest::StatusCode::PARTIAL_CONTENT;
    let total = if ranged {
        response
            .headers()
            .get(reqwest::header::CONTENT_RANGE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| {
                value
                    .rsplit('/')
                    .next()
                    .map(str::trim)
                    .and_then(|all| all.parse().ok())
            })
            .unwrap_or(0)
    } else {
        response.content_length().unwrap_or(0)
    };
    let said = |name: reqwest::header::HeaderName| {
        response
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string)
    };
    let tag = said(reqwest::header::ETAG).or_else(|| said(reqwest::header::LAST_MODIFIED));
    // What the file is called. The caller's name wins; then the one the
    // server asks for; then the address the file really came from - which is
    // not the share page the user pasted.
    let mut name = if plan.filename_locked {
        plan.filename.clone()
    } else {
        response
            .headers()
            .get(reqwest::header::CONTENT_DISPOSITION)
            .and_then(|value| value.to_str().ok())
            .and_then(rules::name_from_disposition)
            .unwrap_or_default()
    };
    if name.trim().is_empty() {
        name = rules::name_from_url(&url);
    }
    if name == "download.bin" && !plan.filename.trim().is_empty() {
        name = plan.filename.clone();
    }
    Ok(Source {
        url,
        total,
        ranged,
        name: rules::sanitize_name(&name),
        tag,
    })
}

/// A request to a file host, carrying what that host wants to see: several of
/// them hand over nothing without the page the link was on.
fn asking(http: &reqwest::Client, url: &str) -> reqwest::RequestBuilder {
    let mut asking = http.get(url);
    for (name, value) in links::headers_for(url) {
        asking = asking.header(name, value);
    }
    asking
}

/// The first byte of what is behind an address, which is all it takes to
/// learn the rest.
async fn ask_for_one_byte(state: &Arc<State>, url: &str) -> anyhow::Result<reqwest::Response> {
    let response = asking(&state.http, url)
        .header(reqwest::header::RANGE, "bytes=0-0")
        .send()
        .await
        .map_err(|e| anyhow::anyhow!(why(&e)))?;
    if !response.status().is_success() {
        anyhow::bail!("HTTP {}", response.status());
    }
    Ok(response)
}

/// Whether what came back is a web page rather than the file.
fn is_a_page(response: &reqwest::Response) -> bool {
    response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|kind| kind.starts_with("text/html") || kind.starts_with("application/xhtml"))
}

/// What a host's own API says the file behind a share is. A share that is
/// locked is asked again with the key its password got.
async fn where_the_json_says(state: &Arc<State>, url: &str, plan: &Plan) -> anyhow::Result<String> {
    let Some(asked) = links::json_step(url, None) else {
        anyhow::bail!("that host does not answer in JSON");
    };
    let answer = read_json(state, &asked, &[]).await?;
    if let Some(found) = links::url_in_json(&answer) {
        return Ok(found);
    }
    let password = plan
        .password
        .as_deref()
        .map(str::trim)
        .filter(|password| !password.is_empty());
    let Some((ask_for_key, password)) = links::password_step(url).zip(password) else {
        anyhow::bail!(
            "{}",
            links::browser_hint(url).unwrap_or("that share did not say where its file is")
        );
    };
    let key = state
        .http
        .post(&ask_for_key)
        .header(reqwest::header::USER_AGENT, links::BROWSER_AGENT)
        .json(&json!({ "password": password }))
        .send()
        .await
        .map_err(|e| anyhow::anyhow!(why(&e)))?
        .text()
        .await
        .map_err(|e| anyhow::anyhow!(why(&e)))?;
    let key =
        links::token_in_json(&key).ok_or_else(|| anyhow::anyhow!("that share did not take the password"))?;
    let asked = links::json_step(url, Some(&key))
        .ok_or_else(|| anyhow::anyhow!("that host does not answer in JSON"))?;
    let answer = read_json(state, &asked, &[]).await?;
    links::url_in_json(&answer)
        .ok_or_else(|| anyhow::anyhow!("that share did not say where its file is, even with the password"))
}

/// What an API answered, as text. Small by nature, and capped in case it is
/// not what it should be.
async fn read_json(
    state: &Arc<State>,
    url: &str,
    extra: &[(&'static str, String)],
) -> anyhow::Result<String> {
    let mut asked = asking(&state.http, url);
    for (name, value) in extra {
        asked = asked.header(*name, value);
    }
    let answer = asked.send().await.map_err(|e| anyhow::anyhow!(why(&e)))?;
    let mut body = Vec::new();
    let mut answer = answer;
    while let Some(chunk) = answer.chunk().await.map_err(|e| anyhow::anyhow!(why(&e)))? {
        body.extend_from_slice(&chunk);
        if body.len() >= 256 * 1024 {
            break;
        }
    }
    Ok(String::from_utf8_lossy(&body).to_string())
}

/// A page, read far enough to find a link in it.
async fn read_page(state: &Arc<State>, url: &str) -> anyhow::Result<String> {
    let mut response = asking(&state.http, url)
        .send()
        .await
        .map_err(|e| anyhow::anyhow!(why(&e)))?;
    let mut page = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|e| anyhow::anyhow!(why(&e)))? {
        page.extend_from_slice(&chunk);
        if page.len() >= PAGE_LIMIT {
            break;
        }
    }
    Ok(String::from_utf8_lossy(&page).to_string())
}

/// The HTTP side of a streamed transfer: it hands what is still missing to
/// `tx` in order, in one piece per segment. With more than one lane each
/// connection takes every nth segment, so none of them can run more than one
/// segment ahead of what has been written - which is what bounds the memory a
/// transfer takes.
#[allow(clippy::too_many_arguments)]
async fn feed(
    state: &Arc<State>,
    id: &str,
    url: &str,
    have: u64,
    total: u64,
    lanes: usize,
    tx: tokio::sync::mpsc::Sender<Vec<u8>>,
    written: &Arc<std::sync::atomic::AtomicU64>,
) -> anyhow::Result<()> {
    let segments = if lanes > 1 {
        rules::segments(have, total, rules::STREAM_SEGMENT)
    } else {
        Vec::new()
    };
    if segments.len() < 2 {
        return feed_one(state, id, url, have, tx, written).await;
    }
    let lanes = lanes.min(segments.len());
    let mut taking = Vec::with_capacity(lanes);
    let mut connections = Vec::with_capacity(lanes);
    for lane in 0..lanes {
        let (ltx, lrx) = tokio::sync::mpsc::channel::<Vec<u8>>(1);
        taking.push(lrx);
        let (http, url, mine) = (
            state.http.clone(),
            url.to_string(),
            segments
                .iter()
                .copied()
                .skip(lane)
                .step_by(lanes)
                .collect::<Vec<_>>(),
        );
        connections.push(tokio::spawn(async move {
            for (first, last) in mine {
                let response = asking(&http, &url)
                    .header(reqwest::header::RANGE, format!("bytes={first}-{last}"))
                    .send()
                    .await
                    .map_err(|e| anyhow::anyhow!(why(&e)))?;
                if !response.status().is_success() {
                    anyhow::bail!("HTTP {} on bytes {first}-{last}", response.status());
                }
                let bytes = response.bytes().await.map_err(|e| anyhow::anyhow!(why(&e)))?;
                if bytes.len() as u64 != last - first + 1 {
                    anyhow::bail!(
                        "the server sent {} bytes for the {} it was asked for",
                        bytes.len(),
                        last - first + 1
                    );
                }
                if ltx.send(bytes.to_vec()).await.is_err() {
                    // Nobody is writing any more; the error is theirs.
                    return Ok(());
                }
            }
            Ok(())
        }));
    }
    let mut said = Said::new(have);
    for at in 0..segments.len() {
        if state.downloads.cancelled(id) {
            anyhow::bail!("cancelled");
        }
        let Some(segment) = taking[at % lanes].recv().await else {
            // The lane stopped early; its own error is the one to show.
            break;
        };
        tx.send(segment)
            .await
            .map_err(|_| anyhow::anyhow!("the console stopped taking the file"))?;
        said.maybe(state, id, have + written.load(Ordering::Relaxed), total);
    }
    drop(tx);
    for connection in connections {
        connection.await??;
    }
    Ok(())
}

/// The same, over one connection: for a server that will not serve ranges, or
/// a file with less than one segment of it left to fetch.
async fn feed_one(
    state: &Arc<State>,
    id: &str,
    url: &str,
    have: u64,
    tx: tokio::sync::mpsc::Sender<Vec<u8>>,
    written: &Arc<std::sync::atomic::AtomicU64>,
) -> anyhow::Result<()> {
    let mut one = asking(&state.http, url);
    if have > 0 {
        one = one.header(reqwest::header::RANGE, format!("bytes={have}-"));
    }
    let mut response = one.send().await.map_err(|e| anyhow::anyhow!(why(&e)))?;
    if !response.status().is_success() {
        anyhow::bail!("HTTP {}", response.status());
    }
    if have > 0 && response.status() != reqwest::StatusCode::PARTIAL_CONTENT {
        // Carrying on was agreed before this request; a server that now sends
        // the file from the start would double what is on the console.
        anyhow::bail!("the server would not carry on from {have} bytes");
    }
    let total = have + response.content_length().unwrap_or(0);
    let mut said = Said::new(have);
    while let Some(chunk) = response.chunk().await.map_err(|e| anyhow::anyhow!(why(&e)))? {
        if state.downloads.cancelled(id) {
            anyhow::bail!("cancelled");
        }
        tx.send(chunk.to_vec())
            .await
            .map_err(|_| anyhow::anyhow!("the console stopped taking the file"))?;
        said.maybe(state, id, have + written.load(Ordering::Relaxed), total);
    }
    Ok(())
}

/// What the console's FTP said, in words that say what to do about it. Its
/// own text is kept after them, because a reason we have not met before is
/// better read than hidden.
fn console_said(complaint: &str) -> String {
    let said = complaint.to_ascii_lowercase();
    if said.contains("errno=28") || said.contains("no space") || said.contains("enospc") {
        return format!("the console has no free space left for this file ({complaint})");
    }
    if said.contains("errno=13") || said.contains("permission") {
        return format!("the console would not let this folder be written to ({complaint})");
    }
    format!("the console stopped taking the file: {complaint}")
}

/// How often a streamed transfer writes a line in the job's log, and the
/// speed it reports in between.
struct Said {
    at: std::time::Instant,
    bytes: u64,
}

impl Said {
    fn new(from: u64) -> Self {
        Self {
            at: std::time::Instant::now(),
            bytes: from,
        }
    }

    fn maybe(&mut self, state: &Arc<State>, id: &str, done: u64, total: u64) {
        let elapsed = self.at.elapsed();
        if elapsed < Duration::from_millis(1500) {
            state.downloads.update(id, |job| job.bytes_downloaded = done);
            return;
        }
        let speed = ((done.saturating_sub(self.bytes)) as f64 / elapsed.as_secs_f64()) as u64;
        let line = format!(
            "[stream] {:.1} MB{} @ {:.2} MB/s\n",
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
        self.at = std::time::Instant::now();
        self.bytes = done;
    }
}

/// The file as the FTP side reads it: one segment at a time, out of the
/// channel the HTTP side fills.
struct Pipe {
    rx: tokio::sync::mpsc::Receiver<Vec<u8>>,
    held: Vec<u8>,
    at: usize,
    written: Arc<std::sync::atomic::AtomicU64>,
    stopped: Arc<AtomicBool>,
}

impl std::io::Read for Pipe {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        while self.at >= self.held.len() {
            if self.stopped.load(Ordering::Relaxed) {
                return Err(std::io::Error::other("the transfer was stopped"));
            }
            match self.rx.blocking_recv() {
                Some(next) => {
                    self.held = next;
                    self.at = 0;
                }
                // Nothing more is coming: the file ends here.
                None => return Ok(0),
            }
        }
        let take = (self.held.len() - self.at).min(out.len());
        out[..take].copy_from_slice(&self.held[self.at..self.at + take]);
        self.at += take;
        self.written
            .fetch_add(take as u64, std::sync::atomic::Ordering::Relaxed);
        Ok(take)
    }
}

/// Unpacking an archive on the console itself: bizkut's `unrar-ps5`, which
/// reads what to do from `/data/unrar/config.ini`, is sent to the console's
/// payload loader and writes what it did to `/data/unrar/unrar.log`. Nothing
/// comes back over the network, which is why it is worth having.
const UNRAR_ELF: &str = "unrar_ps5.elf";
const UNRAR_ELF_URL: &str = "https://github.com/bizkut/unrar-ps5/releases/download/v1.4.0/unrar_ps5.elf";
const UNRAR_ELF_SHA256: &str = "2ef04b0bc8fc1932b29da1a53336c40ed0a3f6a945a0746bef2e5dde52149701";
/// The loader etaHEN listens on, and where the payload says what it did.
const UNRAR_PORT: u16 = 9021;
const UNRAR_DIR: &str = "/data/unrar";
/// How long an unpack on the console may take before it is given up on, and
/// how often it is looked in on.
const UNRAR_TIMEOUT: Duration = Duration::from_secs(60 * 60);
const UNRAR_POLL: Duration = Duration::from_secs(5);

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

/// The unrar payload: the one in the payload folder, or fetched once from its
/// release and kept there. Checked against the release's own SHA-256 both
/// times, because this is sent to the console to run.
async fn unrar_elf(state: &State) -> anyhow::Result<Vec<u8>> {
    let dir = state
        .payloads_dir
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("the payload folder is not configured"))?;
    let path = dir.join(UNRAR_ELF);
    let bytes = match tokio::fs::read(&path).await {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let response = state
                .http
                .get(UNRAR_ELF_URL)
                .timeout(Duration::from_secs(120))
                .send()
                .await?;
            if !response.status().is_success()
                || response
                    .content_length()
                    .is_some_and(|length| length > 32 * 1024 * 1024)
            {
                anyhow::bail!("could not download the unrar-ps5 payload");
            }
            let bytes = response.bytes().await?.to_vec();
            if bytes.len() > 32 * 1024 * 1024 {
                anyhow::bail!("the unrar-ps5 payload is unexpectedly large");
            }
            verify_unrar_elf(&bytes)?;
            tokio::fs::create_dir_all(dir).await?;
            tokio::fs::write(path, &bytes).await?;
            bytes
        }
        Err(error) => return Err(error.into()),
    };
    verify_unrar_elf(&bytes)?;
    Ok(bytes)
}

fn verify_unrar_elf(bytes: &[u8]) -> anyhow::Result<()> {
    if hex::encode(Sha256::digest(bytes)) != UNRAR_ELF_SHA256 {
        anyhow::bail!("the unrar-ps5 payload failed its SHA-256 check");
    }
    Ok(())
}

/// Unpacks an archive on the console, where it already is: a config file next
/// to the payload's own folder, the payload sent to the loader, and then its
/// log read until the archive it was given is gone - which is how it says it
/// is done, because it is told to remove it.
///
/// shortcut: the payload's log is shown as it is written but is not parsed -
/// the archive disappearing is what counts as finished. If a later release
/// of unrar-ps5 states its outcome in the log, read that instead.
async fn unpack_on_console(
    state: &Arc<State>,
    id: &str,
    ip: &str,
    folder: &str,
    name: &str,
    password: &str,
) -> anyhow::Result<()> {
    let (port, login) = crate::handlers::files::connection(state, ip);
    if !p5_console::probe::port_open(ip, UNRAR_PORT, Duration::from_secs(3)) {
        anyhow::bail!(
            "nothing is listening on {ip}:{UNRAR_PORT} - etaHEN or an ELF loader has to be running \
             to unpack on the console"
        );
    }
    let config = p5_domain::archive::console_unrar_config(name, folder, folder, password, true)?;
    let elf = unrar_elf(state).await?;
    let archive = format!("{}/{name}", folder.trim_end_matches('/'));
    {
        let (ip, login) = (ip.to_string(), login.clone());
        tokio::task::spawn_blocking(move || {
            p5_console::ftp::put_bytes(&ip, port, &login, config.as_bytes(), UNRAR_DIR, "config.ini")
        })
        .await??;
    }
    state.downloads.update(id, |job| {
        job.say(&format!(
            "[unpack] {UNRAR_DIR}/config.ini written, sending the payload to {ip}:{UNRAR_PORT}\n"
        ))
    });
    {
        let ip = ip.to_string();
        tokio::task::spawn_blocking(move || p5_console::probe::send_elf(&ip, UNRAR_PORT, &elf)).await??;
    }

    let log = format!("{UNRAR_DIR}/unrar.log");
    let deadline = Instant::now() + UNRAR_TIMEOUT;
    let mut said = 0_usize;
    loop {
        tokio::time::sleep(UNRAR_POLL).await;
        // Whatever the payload has written since the last look.
        let read = {
            let (ip, login, log) = (ip.to_string(), login.clone(), log.clone());
            tokio::task::spawn_blocking(move || {
                p5_console::ftp::download(&ip, port, &login, &log, 256 * 1024)
            })
            .await?
        };
        if let Ok(bytes) = read {
            let text = String::from_utf8_lossy(&bytes).to_string();
            if text.len() > said {
                let fresh = text[said.min(text.len())..].trim_end().to_string();
                said = text.len();
                if !fresh.is_empty() {
                    state.downloads.update(id, |job| {
                        for line in fresh.lines() {
                            job.say(&format!("[ps5-unrar] {line}\n"));
                        }
                    });
                }
            }
        }
        // The payload removes the archive once it has unpacked it.
        let left = {
            let (ip, login, archive) = (ip.to_string(), login.clone(), archive.clone());
            tokio::task::spawn_blocking(move || p5_console::ftp::size_of(&ip, port, &login, &archive)).await?
        };
        if left.is_err() {
            state.downloads.update(id, |job| {
                job.say("[unpack] the console unpacked it and removed the archive\n")
            });
            return Ok(());
        }
        if Instant::now() >= deadline {
            anyhow::bail!("the console was still unpacking after an hour");
        }
    }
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
            source_tag: None,
            unpack: false,
            password: None,
        }
    }

    #[test]
    fn one_local_download_runs_at_a_time_and_a_console_never_waits_for_it() {
        let downloads = Downloads::default();
        downloads.add(job("a", Status::Running, rules::Destination::Local));
        downloads.add(job("b", Status::Queued, rules::Destination::Local));
        downloads.add(job("c", Status::Queued, rules::Destination::Console));
        // A torrent is the console's own business, whatever this machine is
        // doing.
        let mut torrent = job("d", Status::Queued, rules::Destination::Console);
        torrent.url = "magnet:?xt=urn:btih:abc".into();
        downloads.add(torrent);
        // A paused queue starts nothing at all, whatever is waiting.
        assert!(downloads.next_to_run().is_none());
        downloads.set_paused(false);
        // This machine is busy with "a", and a streamed console download
        // passes through it too, so only the torrent can start.
        assert_eq!(downloads.next_to_run().map(|(id, ..)| id), Some("d".into()));
        downloads.update("d", |job| job.status = Status::Running);
        // Nothing else can start while "a" holds this machine's slot.
        assert!(downloads.next_to_run().is_none());
        // Once the slot is free, order decides.
        downloads.update("a", |job| job.status = Status::Completed);
        assert_eq!(downloads.next_to_run().map(|(id, ..)| id), Some("b".into()));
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
