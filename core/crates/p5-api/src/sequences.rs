//! Running an autoload sequence: the steps, in order, against one console.
//! The rules of what a sequence may contain live in `p5_domain::sequence`;
//! this is what carries them out. Each step that is really a job - a
//! download, an extraction, a conversion, files to the console - is put in
//! the queue it belongs to and waited for, so a sequence and a hand-started
//! job are the same work done the same way.

use crate::state::State;
use p5_domain::sequence as rules;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// How many runs are remembered.
const MAX_RUNS: usize = 30;
const MAX_LOG: usize = 200_000;
/// How often a queued job is looked at while a step waits for it.
const JOB_POLL: Duration = Duration::from_millis(750);

pub struct Run {
    pub id: String,
    pub sequence_id: i64,
    pub sequence_name: String,
    pub profile_id: Option<i64>,
    pub status: &'static str,
    pub total: usize,
    pub current_step: usize,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub error: Option<String>,
    pub log: String,
    pub cancel: Arc<AtomicBool>,
}

impl Run {
    fn say(&mut self, line: &str) {
        // The time of day is enough: a run is minutes, not days.
        let stamp = p5_domain::bundle::now_iso8601();
        let time = stamp
            .split_once('T')
            .map(|(_, time)| time.trim_end_matches('Z').to_string())
            .unwrap_or(stamp);
        self.log.push_str(&format!("[{time}] {line}\n"));
        if self.log.len() > MAX_LOG {
            self.log = self.log.split_off(self.log.len() - MAX_LOG);
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "sequence_id": self.sequence_id,
            "sequence_name": self.sequence_name,
            "profile_id": self.profile_id,
            "status": self.status,
            "total": self.total,
            "current_step": self.current_step,
            "started_at": self.started_at,
            "finished_at": self.finished_at,
            "error": self.error,
            "log": self.log,
        })
    }
}

/// The runs this core has done, newest last.
#[derive(Default)]
pub struct Runs {
    runs: Mutex<Vec<Run>>,
    next_id: Mutex<u64>,
}

impl Runs {
    fn with<T>(&self, f: impl FnOnce(&mut Vec<Run>) -> T) -> T {
        let mut runs = self.runs.lock().unwrap_or_else(|p| p.into_inner());
        f(&mut runs)
    }

    fn add(&self, run: Run) -> String {
        let id = run.id.clone();
        self.with(|runs| {
            runs.push(run);
            while runs.len() > MAX_RUNS {
                runs.remove(0);
            }
        });
        id
    }

    fn next_id(&self) -> String {
        let mut next = self.next_id.lock().unwrap_or_else(|p| p.into_inner());
        *next += 1;
        format!("r{next}")
    }

    /// Newest first, as the Autoload screen lists them.
    pub fn recent(&self) -> Vec<Value> {
        self.with(|runs| runs.iter().rev().map(Run::to_json).collect())
    }

    pub fn one(&self, id: &str) -> Option<Value> {
        self.with(|runs| runs.iter().find(|run| run.id == id).map(Run::to_json))
    }

    pub fn cancel(&self, id: &str) -> bool {
        self.with(|runs| {
            let Some(run) = runs.iter_mut().find(|run| run.id == id) else {
                return false;
            };
            run.cancel.store(true, Ordering::Relaxed);
            true
        })
    }

    /// Whether any run is going, which is what the watcher asks before it
    /// takes over a console.
    pub fn busy(&self) -> bool {
        self.with(|runs| runs.iter().any(|run| run.status == "running"))
    }

    /// When a run on this console last ended, in milliseconds.
    pub fn last_ended_for(&self, profile_id: Option<i64>) -> u64 {
        self.with(|runs| {
            runs.iter()
                .filter(|run| profile_id.is_none() || run.profile_id == profile_id)
                .filter_map(|run| run.finished_at.as_deref())
                .filter_map(millis_of)
                .max()
                .unwrap_or(0)
        })
    }

    fn update(&self, id: &str, f: impl FnOnce(&mut Run)) {
        self.with(|runs| {
            if let Some(run) = runs.iter_mut().find(|run| run.id == id) {
                f(run);
            }
        });
    }

    fn cancelled(&self, id: &str) -> bool {
        self.with(|runs| {
            runs.iter()
                .find(|run| run.id == id)
                .is_some_and(|run| run.cancel.load(Ordering::Relaxed))
        })
    }
}

/// An ISO timestamp as milliseconds. Only used to compare two of our own.
fn millis_of(stamp: &str) -> Option<u64> {
    // yyyy-mm-ddThh:mm:ss(.sss)Z, which is what `now_iso8601` writes.
    let (date, time) = stamp.split_once('T')?;
    let mut date = date.split('-');
    let (year, month, day): (i64, i64, i64) = (
        date.next()?.parse().ok()?,
        date.next()?.parse().ok()?,
        date.next()?.parse().ok()?,
    );
    let time = time.trim_end_matches('Z');
    let mut parts = time.split(':');
    let (hour, minute): (i64, i64) = (parts.next()?.parse().ok()?, parts.next()?.parse().ok()?);
    let second: f64 = parts.next()?.parse().ok()?;
    // Days since the epoch, by the civil-calendar formula: no date library
    // for two timestamps this process wrote itself.
    let (y, m) = if month <= 2 {
        (year - 1, month + 12)
    } else {
        (year, month)
    };
    let era = y.div_euclid(400);
    let year_of_era = y - era * 400;
    let day_of_year = (153 * (m - 3) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    let seconds = days * 86_400 + hour * 3_600 + minute * 60;
    u64::try_from(seconds * 1_000 + (second * 1000.0) as i64).ok()
}

/// What the run needs about its console.
struct Console {
    id: Option<i64>,
    ip: String,
    port: u16,
    console_type: Option<String>,
}

/// Starts a run, which then goes on by itself. Everything that can be
/// refused - no such sequence, steps this app will not run - is refused here,
/// while the caller is still listening.
pub fn start(state: &Arc<State>, sequence_id: i64, started_by: Option<&str>) -> Result<Value, (u16, String)> {
    let sequence = state
        .db
        .sequence(sequence_id)
        .map_err(|e| (500, e.to_string()))?
        .ok_or((404, "Sequence not found".to_string()))?;
    let steps: Value = sequence
        .get("steps")
        .and_then(Value::as_str)
        .and_then(|text| serde_json::from_str(text).ok())
        .unwrap_or(Value::Null);
    let steps = rules::validate(&steps).map_err(|e| (400, e))?.clone();

    let profile_id = sequence.get("profile_id").and_then(Value::as_i64);
    let console = profile_id
        .and_then(|id| state.db.profile(id).ok().flatten())
        .map(|profile| Console {
            id: profile_id,
            ip: profile
                .get("ip_address")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            port: profile
                .get("port")
                .and_then(Value::as_u64)
                .and_then(|p| u16::try_from(p).ok())
                .unwrap_or(p5_console::probe::ELF_LOADER_PORT),
            console_type: profile
                .get("console_type")
                .and_then(Value::as_str)
                .map(str::to_string),
        });

    let name = sequence
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let run = Run {
        id: state.runs.next_id(),
        sequence_id,
        sequence_name: name.clone(),
        profile_id,
        status: "queued",
        total: steps.len(),
        current_step: 0,
        started_at: None,
        finished_at: None,
        error: None,
        log: String::new(),
        cancel: Arc::new(AtomicBool::new(false)),
    };
    let id = state.runs.add(run);
    if let Some(started_by) = started_by {
        state.runs.update(&id, |run| run.say(started_by));
    }
    state.log(
        "info",
        format!("Running sequence \"{name}\" ({} steps)", steps.len()),
    );

    let answer = json!({
        "success": true,
        "run_id": id,
        "message": format!("Sequence \"{name}\" started with {} steps", steps.len()),
    });
    let state = state.clone();
    tokio::spawn(async move {
        let run_id = id;
        state.runs.update(&run_id, |run| {
            run.status = "running";
            run.started_at = Some(p5_domain::bundle::now_iso8601());
        });
        let outcome = execute(&state, &run_id, console.as_ref(), &steps).await;
        let cancelled = state.runs.cancelled(&run_id);
        state.runs.update(&run_id, |run| {
            run.finished_at = Some(p5_domain::bundle::now_iso8601());
            match &outcome {
                _ if cancelled => {
                    run.status = "cancelled";
                    run.say("Cancelled");
                }
                Ok(()) => {
                    run.status = "completed";
                    run.say("Done");
                }
                Err(e) => {
                    run.status = "failed";
                    run.error = Some(e.to_string());
                    run.say(&format!("Failed: {e}"));
                }
            }
        });
        if let Err(e) = &outcome {
            if !cancelled {
                state.log("error", format!("Sequence run {run_id} failed: {e}"));
            }
        }
    });
    Ok(answer)
}

/// Every step, in order. A `check_port` that fails may send the run back to
/// an earlier step, which is the only way it goes backwards.
async fn execute(
    state: &Arc<State>,
    run_id: &str,
    console: Option<&Console>,
    steps: &[Value],
) -> anyhow::Result<()> {
    let mut at = 0;
    let mut budget = rules::Budget::new(steps.len());
    while at < steps.len() {
        if state.runs.cancelled(run_id) {
            anyhow::bail!("cancelled");
        }
        let step = &steps[at];
        let kind = step.get("type").and_then(Value::as_str).unwrap_or_default();
        state.runs.update(run_id, |run| {
            run.current_step = at + 1;
            run.say(&format!("Step {}/{}: {kind}", at + 1, steps.len()));
        });

        match run_step(state, run_id, console, step, kind).await {
            Ok(()) => at += 1,
            Err(e) => {
                // A port check may ask for earlier steps to run again.
                let retry = if kind == "check_port" {
                    rules::port_retry(step, at).ok().flatten()
                } else {
                    None
                };
                let Some(retry) = retry else { return Err(e) };
                let Some(left) = budget.take(at, &retry) else {
                    return Err(e);
                };
                state.runs.update(run_id, |run| {
                    run.say(&format!(
                        "  · {e} - running steps {}-{} again ({left} left)",
                        retry.from + 1,
                        retry.to + 1,
                    ));
                });
                at = retry.from;
            }
        }
    }
    Ok(())
}

async fn run_step(
    state: &Arc<State>,
    run_id: &str,
    console: Option<&Console>,
    step: &Value,
    kind: &str,
) -> anyhow::Result<()> {
    let needs_console = || console.ok_or_else(|| anyhow::anyhow!("{kind} needs a console on the sequence"));
    match kind {
        "wait" => {
            let ms = step.get("duration").and_then(Value::as_u64).unwrap_or(0);
            // In slices, so a cancelled run does not wait out its own timer.
            let mut left = ms;
            while left > 0 {
                if state.runs.cancelled(run_id) {
                    anyhow::bail!("cancelled");
                }
                let slice = left.min(500);
                tokio::time::sleep(Duration::from_millis(slice)).await;
                left -= slice;
            }
            Ok(())
        }
        "check_port" => {
            let console = needs_console()?;
            let port = step
                .get("port")
                .and_then(Value::as_u64)
                .and_then(|p| u16::try_from(p).ok())
                .unwrap_or(p5_console::probe::ELF_LOADER_PORT);
            let wait = step.get("waitSeconds").and_then(Value::as_u64).unwrap_or(0);
            let deadline = std::time::Instant::now() + Duration::from_secs(wait);
            loop {
                let (ip, probe_port) = (console.ip.clone(), port);
                let open = tokio::task::spawn_blocking(move || {
                    p5_console::probe::port_open(&ip, probe_port, Duration::from_secs(3))
                })
                .await
                .unwrap_or(false);
                if open {
                    return Ok(());
                }
                if std::time::Instant::now() >= deadline || state.runs.cancelled(run_id) {
                    anyhow::bail!("Port {port} not open on {}", console.ip);
                }
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
        }
        "wol" => {
            // Waking is a Remote Play credential and nothing else: the
            // console's own pairing, as `/api/remoteplay/wake` uses it. The
            // next step is what uses the console.
            let console = needs_console()?;
            let profile = console
                .id
                .and_then(|id| state.db.profile(id).ok().flatten())
                .ok_or_else(|| anyhow::anyhow!("that console is not in the database"))?;
            let raw = profile
                .get("rp_user_profile")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "This console is not paired for Remote Play, so it cannot be woken - pair it first, or import the settings from a P5 Manager"
                    )
                })?;
            let paired = p5_domain::pairing::from_user_profile(raw, console.console_type.as_deref())
                .map_err(|e| anyhow::anyhow!(e))?;
            let account = profile
                .get("psn_account_id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let ip = console.ip.clone();
            let said = ip.clone();
            tokio::task::spawn_blocking(move || {
                p5_console::ddp::wake(&ip, &paired.regist_key)?;
                // LAUNCH dismisses the account picker a woken console shows.
                if !account.is_empty() {
                    let _ = p5_console::ddp::launch(&ip, &account);
                }
                Ok::<(), anyhow::Error>(())
            })
            .await??;
            state
                .runs
                .update(run_id, |run| run.say(&format!("  · woke {said}")));
            Ok(())
        }
        "payload" => {
            let console = needs_console()?;
            let payload = find_payload(state, step)?;
            let path = payload
                .get("filepath")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let name = payload
                .get("filename")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let (ip, port) = (console.ip.clone(), console.port);
            let said = tokio::task::spawn_blocking(move || {
                let bytes = std::fs::read(&path)?;
                p5_console::probe::send_elf(&ip, port, &bytes)
            })
            .await??;
            state.runs.update(run_id, |run| {
                run.say(&format!("  · sent {name} to port {port}: {}", said.trim()));
            });
            Ok(())
        }
        "download" | "extract" | "convert" | "ftp_upload" => {
            queued_step(state, run_id, console, step, kind).await
        }
        "rp_session" => {
            let console = needs_console()?;
            match step.get("action").and_then(Value::as_str).unwrap_or("start") {
                "stop" => {
                    crate::remoteplay::stop(state, &console.ip).await;
                    state
                        .runs
                        .update(run_id, |run| run.say("  · stopped the Remote Play session"));
                    Ok(())
                }
                "start" => {
                    let session = open_session(state, &console.ip).await?;
                    state.runs.update(run_id, |run| {
                        run.say(&format!("  · Remote Play session {session} ready"));
                    });
                    Ok(())
                }
                other => anyhow::bail!("rp_session takes start or stop, not {other}"),
            }
        }
        "input_script" => {
            let console = needs_console()?;
            // The script itself, or the one the step names in My Scripts.
            let script = match step.get("script").and_then(Value::as_str) {
                Some(script) => script.to_string(),
                None => {
                    let id = step
                        .get("scriptId")
                        .and_then(|id| {
                            id.as_i64()
                                .or_else(|| id.as_str().and_then(|text| text.parse().ok()))
                        })
                        .ok_or_else(|| anyhow::anyhow!("input_script step needs a script or scriptId"))?;
                    state
                        .db
                        .input_script(id)?
                        .and_then(|row| row.get("script").and_then(Value::as_str).map(str::to_string))
                        .ok_or_else(|| anyhow::anyhow!("script {id} is not in My Scripts"))?
                }
            };
            // The session stays open for the next step, as the Node backend
            // leaves it.
            let session = open_session(state, &console.ip).await?;
            let mut played = 0;
            for line in script.lines() {
                let line = line.trim();
                if line.is_empty() || line.starts_with("//") {
                    continue;
                }
                if state.runs.cancelled(run_id) {
                    anyhow::bail!("cancelled");
                }
                // A script's own wait is this app's, not the console's.
                if let Some(ms) = line.strip_prefix("wait ").and_then(|ms| ms.trim().parse().ok()) {
                    tokio::time::sleep(Duration::from_millis(ms)).await;
                    played += 1;
                    continue;
                }
                let line = match p5_domain::remoteplay::button(line) {
                    Some(button) => format!("press {button}"),
                    // Anything else is a line the helper reads as it is.
                    None => line.to_string(),
                };
                crate::remoteplay::send(state, &session, &line)
                    .await
                    .map_err(|e| anyhow::anyhow!(e))?;
                played += 1;
            }
            state.runs.update(run_id, |run| {
                run.say(&format!("  · session {session} played {played} input(s)"));
            });
            Ok(())
        }
        "klog_read" | "lua_log_read" => {
            anyhow::bail!("{kind} is not in the Rust core yet")
        }
        other => anyhow::bail!("unknown step type {other}"),
    }
}

/// The session on a console, opened if there is not one yet. Its id is what
/// input is sent to.
async fn open_session(state: &Arc<State>, ip: &str) -> anyhow::Result<String> {
    if let Some(live) = state.sessions.on(ip) {
        if let Some(id) = live.get("session_id").and_then(Value::as_str) {
            return Ok(id.to_string());
        }
    }
    let profile = state
        .db
        .profile_by_ip(ip)?
        .ok_or_else(|| anyhow::anyhow!("{ip} is not one of the consoles here"))?;
    let raw = profile
        .get("rp_user_profile")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            anyhow::anyhow!(
                "This console is not paired for Remote Play - pair it first, or import the settings from a P5 Manager"
            )
        })?;
    let console_type = profile.get("console_type").and_then(Value::as_str);
    let paired = p5_domain::pairing::from_user_profile(raw, console_type).map_err(|e| anyhow::anyhow!(e))?;
    let session = crate::remoteplay::start(
        state,
        &crate::remoteplay::Wanted {
            ip: ip.to_string(),
            regist_key: paired.regist_key,
            morning: paired.morning,
            resolution: "720p".into(),
            fps: 60,
            ps4: console_type == Some("ps4"),
            // A run only needs the controller, not the sound.
            audio: false,
        },
    )
    .await
    .map_err(|e| anyhow::anyhow!(e))?;
    session
        .get("session_id")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| anyhow::anyhow!("the session opened without an id"))
}

/// A step that is really a job: it goes into its queue and the run waits for
/// it, so the Tasks screen shows it like any other.
async fn queued_step(
    state: &Arc<State>,
    run_id: &str,
    console: Option<&Console>,
    step: &Value,
    kind: &str,
) -> anyhow::Result<()> {
    let mut request = step.clone();
    if let (Some(request), Some(console)) = (request.as_object_mut(), console) {
        // A step that names no console uses the sequence's.
        if kind == "ftp_upload" && !request.contains_key("ip") {
            request.insert("ip".into(), json!(console.ip));
        }
    }
    let ids: Vec<String> = match kind {
        "download" => {
            // The download queue is its own; start it, or a sequence would
            // wait for a worker the user paused.
            state.downloads.set_paused(false);
            let answer = crate::handlers::downloader::queue_from_step(state, &request)
                .map_err(|e| anyhow::anyhow!(e))?;
            vec![answer]
        }
        _ => {
            state.jobs.with(|queue| queue.paused = false);
            match kind {
                "extract" => {
                    let plan =
                        crate::handlers::queue::plan_extract(&request).map_err(|e| anyhow::anyhow!(e))?;
                    let title = plan
                        .archive
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_default();
                    vec![state.jobs.add("extract", &title, request)]
                }
                "convert" => {
                    let title = request
                        .get("source_path")
                        .and_then(Value::as_str)
                        .unwrap_or("conversion")
                        .to_string();
                    vec![state.jobs.add("convert", &title, request)]
                }
                _ => {
                    let (ip, items) =
                        crate::handlers::queue::plan_upload_for(&request).map_err(|e| anyhow::anyhow!(e))?;
                    items
                        .iter()
                        .map(|item| {
                            state.jobs.add(
                                "upload",
                                &item.file_name,
                                json!({
                                    "ip": ip,
                                    "local_path": item.local_path,
                                    "dest_path": item.dest_path,
                                    "file_name": item.file_name,
                                    "size": item.size,
                                }),
                            )
                        })
                        .collect()
                }
            }
        }
    };
    state.runs.update(run_id, |run| {
        run.say(&format!("  · queued {} as {}", kind, ids.join(", ")));
    });

    // Wait for every job this step made.
    for id in &ids {
        loop {
            if state.runs.cancelled(run_id) {
                if kind == "download" {
                    state.downloads.cancel(id);
                } else {
                    state.jobs.with(|queue| queue.remove(id));
                }
                anyhow::bail!("cancelled");
            }
            let (status, error) = if kind == "download" {
                match state.downloads.one(id) {
                    Some(job) => (
                        job.get("status")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        job.get("error").and_then(Value::as_str).map(str::to_string),
                    ),
                    None => ("failed".to_string(), Some("the job disappeared".into())),
                }
            } else {
                state.jobs.with(|queue| match queue.get(id) {
                    Some(job) => (job.status.as_str().to_string(), job.error.clone()),
                    None => ("failed".to_string(), Some("the job disappeared".into())),
                })
            };
            match status.as_str() {
                "completed" => break,
                "failed" | "cancelled" => {
                    anyhow::bail!(
                        "{kind} {id} {status}: {}",
                        error.unwrap_or_else(|| "no reason given".into())
                    )
                }
                _ => tokio::time::sleep(JOB_POLL).await,
            }
        }
    }
    Ok(())
}

/// The payload a step names, by id or by name, as the Node backend finds it:
/// the exact name, then the file name, then either without case.
fn find_payload(state: &Arc<State>, step: &Value) -> anyhow::Result<Value> {
    if let Some(id) = step.get("payloadId").and_then(Value::as_i64) {
        return state
            .db
            .payload(id)?
            .ok_or_else(|| anyhow::anyhow!("payload {id} is not in the library"));
    }
    let wanted = step
        .get("payloadName")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("payloadId or payloadName required"))?;
    let payloads = state.db.payloads()?;
    let matching = |key: &str, exact: bool| {
        payloads.iter().find(|payload| {
            payload.get(key).and_then(Value::as_str).is_some_and(|value| {
                if exact {
                    value == wanted
                } else {
                    value.eq_ignore_ascii_case(wanted)
                }
            })
        })
    };
    matching("name", true)
        .or_else(|| matching("filename", true))
        .or_else(|| matching("name", false))
        .or_else(|| matching("filename", false))
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("Payload \"{wanted}\" not found - install it first"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_timestamp_this_process_wrote_compares_as_a_number() {
        // The epoch itself, and a day that is easy to check by hand.
        assert_eq!(millis_of("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(millis_of("1970-01-02T00:00:00Z"), Some(86_400_000));
        assert_eq!(millis_of("2026-11-25T00:00:00Z"), Some(1_795_564_800_000));
        // Later is larger, which is all this is used for.
        let (before, after) = (
            millis_of("2026-11-25T03:00:00Z").unwrap_or_default(),
            millis_of("2026-11-25T03:00:01Z").unwrap_or_default(),
        );
        assert_eq!(after - before, 1000);
        assert_eq!(millis_of("not a time"), None);
    }

    #[test]
    fn a_runs_log_is_stamped_and_kept_to_its_end() {
        let mut run = Run {
            id: "r1".into(),
            sequence_id: 1,
            sequence_name: "Bring up".into(),
            profile_id: None,
            status: "running",
            total: 2,
            current_step: 0,
            started_at: None,
            finished_at: None,
            error: None,
            log: String::new(),
            cancel: Arc::new(AtomicBool::new(false)),
        };
        run.say("Step 1/2: wol");
        assert!(run.log.ends_with("Step 1/2: wol\n"));
        assert!(run.log.starts_with('['));
        run.say(&"x".repeat(MAX_LOG));
        assert_eq!(run.log.len(), MAX_LOG);
        // The run is sent to the browser as it is, log and all.
        assert_eq!(run.to_json()["sequence_name"], json!("Bring up"));
    }
}

// ── The watcher ────────────────────────────────────────────────────────────
//
// A sequence saved with `auto_trigger = 'loader_down'` runs by itself when
// its console answers as on while the watched port stays closed - which is
// what a console looks like after it was restarted and is not jailbroken any
// more. It takes over the controller, so it is deliberately slow to fire and
// every rule for that is in `p5_domain::sequence::should_trigger`.

/// How often the watcher looks at its own list. Each sequence then has its
/// own interval on top of this.
const WATCH_TICK: Duration = Duration::from_secs(5);

/// What the watcher remembers between ticks, per sequence.
#[derive(Default, Clone, Copy)]
struct Watched {
    next_check_at: u64,
    down_since: u64,
    last_run_at: u64,
}

pub fn spawn_watcher(state: Arc<State>) {
    tokio::spawn(async move {
        let mut watched: std::collections::HashMap<i64, Watched> = std::collections::HashMap::new();
        loop {
            tokio::time::sleep(WATCH_TICK).await;
            let Ok(sequences) = state.db.sequences() else {
                continue;
            };
            let now = unix_millis();
            for sequence in sequences {
                let trigger = sequence.get("auto_trigger").and_then(Value::as_str);
                if rules::normalize_trigger(trigger).is_none() {
                    continue;
                }
                let Some(id) = sequence.get("id").and_then(Value::as_i64) else {
                    continue;
                };
                let config =
                    rules::TriggerConfig::parse(sequence.get("auto_trigger_config").and_then(Value::as_str));
                let mut seen = watched.get(&id).copied().unwrap_or_default();
                if now < seen.next_check_at {
                    continue;
                }
                seen.next_check_at = now + config.interval_s * 1000;

                let profile_id = sequence.get("profile_id").and_then(Value::as_i64);
                let Some(profile) =
                    profile_id.and_then(|profile_id| state.db.profile(profile_id).ok().flatten())
                else {
                    watched.insert(id, seen);
                    continue;
                };
                let ip = profile
                    .get("ip_address")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let port = config.port.unwrap_or_else(|| {
                    profile
                        .get("port")
                        .and_then(Value::as_u64)
                        .and_then(|p| u16::try_from(p).ok())
                        .unwrap_or(p5_console::probe::ELF_LOADER_PORT)
                });

                // The cheap facts first; the console is only asked if they
                // have not already settled it.
                let mut facts = rules::Facts {
                    busy: state.runs.busy(),
                    last_run_ended_at: state.runs.last_ended_for(profile_id),
                    ..rules::Facts::default()
                };
                let settled = rules::should_trigger(seen.last_run_at, seen.down_since, config, now, facts);
                if !settled.run && settled.reason != "the console is not on" {
                    seen.down_since = settled.down_since;
                    watched.insert(id, seen);
                    continue;
                }
                let (probe_ip, probe_port) = (ip.clone(), port);
                let (on, open) = tokio::task::spawn_blocking(move || {
                    (
                        // "ok" is a console that is on; a console in rest
                        // mode answers "standby", which is not on.
                        p5_console::ddp::status(&probe_ip, Duration::from_secs(2))
                            .and_then(|answer| answer.get("status").cloned())
                            .is_some_and(|status| status.to_ascii_lowercase().contains("ok")),
                        p5_console::probe::port_open(&probe_ip, probe_port, Duration::from_secs(2)),
                    )
                })
                .await
                .unwrap_or((false, false));
                facts.console_on = on;
                facts.port_open = open;
                // Remote Play is not in this core, so nobody can be on the
                // controller through it: that fact is false rather than
                // unknown, which the Node watcher treats as a reason to wait.
                let decision = rules::should_trigger(seen.last_run_at, seen.down_since, config, now, facts);
                seen.down_since = decision.down_since;
                if decision.run {
                    seen.last_run_at = now;
                    let name = sequence
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    state.log(
                        "info",
                        format!("Auto-trigger: {name} - {} ({ip}, port {port})", decision.reason),
                    );
                    let started_by = format!("Started by the watcher: {}", decision.reason);
                    if let Err((_, why)) = start(&state, id, Some(&started_by)) {
                        state.log("error", format!("Auto-trigger: {name} could not start: {why}"));
                    }
                }
                watched.insert(id, seen);
            }
        }
    });
}

/// Now, in milliseconds. The watcher only ever compares two of these.
fn unix_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|since| since.as_millis() as u64)
        .unwrap_or(0)
}
