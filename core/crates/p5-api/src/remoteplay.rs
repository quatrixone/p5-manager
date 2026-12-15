//! Remote Play sessions. One `p5rp` process holds one session with a
//! console: it is told what to do on its standard input, says what happened
//! on its standard error, and writes the stream itself as records on its
//! standard output.
//!
//! `p5rp` stays a separate process on purpose: it is built on libchiaki,
//! which is AGPL, and keeping it at arm's length is what lets this crate be
//! MIT. The rules of that conversation are in `p5_domain::remoteplay`.

use p5_domain::remoteplay as rules;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};

/// How long a session is given to come up.
const START_TIMEOUT: Duration = Duration::from_secs(20);
/// How much of the newest video is kept for a viewer that joins late: one
/// key frame and what followed it.
const KEEP_FRAMES: usize = 120;
/// How long a connected session may send nothing before it counts as dead.
/// The helper keeps retrying a console that has gone away, so without this a
/// closed browser tab leaves a session running until the app is restarted.
const STREAM_TIMEOUT: Duration = Duration::from_secs(30);
/// How often that is checked.
const WATCHDOG_TICK: Duration = Duration::from_secs(5);
/// How long a console woken out of rest mode is given to become ready.
const WAKE_TIMEOUT: Duration = Duration::from_secs(45);

/// One live session.
pub struct Session {
    pub id: String,
    pub ip: String,
    resolution: String,
    fps: u32,
    pub started_at: Instant,
    /// What the helper last said about the stream.
    pub stats: Value,
    /// The audio format it announced, if it has yet.
    pub audio_format: Option<Vec<u8>>,
    /// The H.264 profile the console is sending, out of the first key frame.
    /// An offer has to name it for a browser to take the video.
    pub profile: Option<String>,
    /// Whether the console answered.
    pub connected: bool,
    /// Why it ended, once it has.
    pub ended: Option<String>,
    /// When the helper last wrote a record, which is how the watchdog below
    /// tells a live stream from one the console stopped answering.
    last_record: Instant,
    /// The newest records, for a viewer that joins after the session did.
    recent: Vec<(Vec<u8>, Vec<u8>)>,
    /// What the helper is told to do. Its own lock, because writing to it
    /// is an await and the session's lock must never be held across one.
    input: Option<Arc<tokio::sync::Mutex<tokio::process::ChildStdin>>>,
    child: Option<Child>,
    /// What the console said about refusing, out of libchiaki's log.
    prohibited: bool,
    quit_reason: String,
    quit_detail: String,
    quit_error: bool,
    app_reason: Option<String>,
}

impl Session {
    fn to_json(&self) -> Value {
        json!({
            "success": true,
            "session_id": self.id,
            "ip": self.ip,
            "active": self.connected && self.ended.is_none(),
            "connected": self.connected,
            "ended": self.ended,
            "video": true,
            "resolution": self.resolution,
            "fps": self.fps,
            "uptime_s": self.started_at.elapsed().as_secs(),
            "stats": self.stats,
            "audio_format": self
                .audio_format
                .as_ref()
                .map(|format| String::from_utf8_lossy(format).to_string()),
        })
    }
}

/// Every session this core holds, by the console's address: one at a time
/// per console, because the console allows one.
#[derive(Default)]
pub struct Sessions {
    live: Mutex<HashMap<String, Arc<Mutex<Session>>>>,
    starting: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    next_id: Mutex<u64>,
    retrying: Mutex<HashMap<String, (String, Instant, Duration)>>,
}

impl Sessions {
    pub fn retry_status(&self, ip: &str) -> Value {
        let Ok(mut retrying) = self.retrying.lock() else {
            return json!({ "waiting": false });
        };
        let Some((reason, started, total)) = retrying.get(ip) else {
            return json!({ "waiting": false });
        };
        let remaining = total.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            retrying.remove(ip);
            return json!({ "waiting": false });
        }
        json!({
            "waiting": true,
            "reason": reason,
            "remaining_s": (remaining.as_millis() as f64 / 100.0).ceil() / 10.0,
            "total_s": total.as_secs_f64(),
        })
    }

    fn set_retry_status(&self, ip: &str, reason: &str, wait: Duration) {
        if let Ok(mut retrying) = self.retrying.lock() {
            retrying.insert(ip.to_string(), (reason.to_string(), Instant::now(), wait));
        }
    }

    fn clear_retry_status(&self, ip: &str) {
        if let Ok(mut retrying) = self.retrying.lock() {
            retrying.remove(ip);
        }
    }

    fn id(&self) -> String {
        let mut next = self.next_id.lock().unwrap_or_else(|p| p.into_inner());
        *next += 1;
        format!("rp-{next}")
    }

    fn get(&self, ip: &str) -> Option<Arc<Mutex<Session>>> {
        let live = self.live.lock().ok()?;
        live.get(ip).cloned()
    }

    fn start_lock(&self, ip: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.starting
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .entry(ip.to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    fn by_id(&self, id: &str) -> Option<Arc<Mutex<Session>>> {
        let live = self.live.lock().ok()?;
        live.values()
            .find(|session| session.lock().map(|session| session.id == id).unwrap_or(false))
            .cloned()
    }

    /// What the UI's status poll reads.
    pub fn list(&self) -> Vec<Value> {
        let Ok(live) = self.live.lock() else {
            return Vec::new();
        };
        live.values()
            .filter_map(|session| session.lock().ok().map(|session| session.to_json()))
            .collect()
    }

    pub fn one(&self, id: &str) -> Option<Value> {
        let session = self.by_id(id)?;
        let session = session.lock().ok()?;
        Some(session.to_json())
    }

    /// The session on one console, if there is one and it is still up.
    pub fn on(&self, ip: &str) -> Option<Value> {
        let session = self.get(ip)?;
        let session = session.lock().ok()?;
        (session.connected && session.ended.is_none()).then(|| session.to_json())
    }
}

/// Where `p5rp` is: `P5RP_BIN`, beside this binary, or on the PATH.
pub fn helper() -> Option<std::path::PathBuf> {
    let name = if cfg!(windows) { "p5rp.exe" } else { "p5rp" };
    if let Some(named) = std::env::var("P5RP_BIN").ok().filter(|p| !p.is_empty()) {
        let path = std::path::PathBuf::from(named);
        if path.is_file() {
            return Some(path);
        }
    }
    let beside = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join(name)));
    if let Some(beside) = beside.filter(|path| path.is_file()) {
        return Some(beside);
    }
    // On the PATH, which is how the container has it.
    std::env::var("PATH").ok().and_then(|paths| {
        paths
            .split(if cfg!(windows) { ';' } else { ':' })
            .map(|dir| std::path::Path::new(dir).join(name))
            .find(|path| path.is_file())
    })
}

/// What a session was asked for.
pub struct Wanted {
    pub ip: String,
    pub regist_key: String,
    pub morning: String,
    pub resolution: String,
    pub fps: u32,
    pub ps4: bool,
    pub audio: bool,
}

/// Opens a session, asking again while there is budget and a reason to.
pub async fn start(state: &Arc<crate::state::State>, wanted: &Wanted) -> Result<Value, String> {
    let start_lock = state.sessions.start_lock(&wanted.ip);
    let _start = start_lock.lock().await;
    // The console allows one session; a live one is reused rather than
    // fought over.
    if let Some(already) = state.sessions.on(&wanted.ip) {
        let mut already = already;
        if let Some(already) = already.as_object_mut() {
            already.insert("reused".into(), json!(true));
        }
        return Ok(already);
    }
    let helper = helper().ok_or("p5rp is not installed beside this core")?;
    // A console in rest mode never answers a session request, so it is woken
    // first - the same DDP credential `/api/remoteplay/wake` uses.
    wake_if_resting(state, wanted).await?;
    let deadline = Instant::now() + START_TIMEOUT;
    let mut attempt = 0;
    loop {
        attempt += 1;
        let session = spawn(state, &helper, wanted).await?;
        let left = deadline.saturating_duration_since(Instant::now());
        let settled = wait_for_start(&session, left.min(Duration::from_millis(rules::ATTEMPT_WAIT_MS))).await;
        let (connected, ended, prohibited, reason, detail, error, app_reason) = {
            let session = session.lock().map_err(|_| "that session is in a bad state")?;
            (
                session.connected,
                session.ended.is_some(),
                session.prohibited,
                session.quit_reason.clone(),
                session.quit_detail.clone(),
                session.quit_error,
                session.app_reason.clone(),
            )
        };
        let _ = settled;
        if connected {
            state.sessions.clear_retry_status(&wanted.ip);
            if attempt > 1 {
                state.log(
                    "info",
                    format!("rp {}: connected on attempt {attempt}", wanted.ip),
                );
            }
            let answer = session
                .lock()
                .map(|session| session.to_json())
                .map_err(|_| "that session is in a bad state")?;
            return Ok(answer);
        }
        let left = deadline.saturating_duration_since(Instant::now());
        stop_session(&session).await;
        forget(state, &wanted.ip);
        if !ended {
            // Silent so far: start over while there is budget left. The
            // pause before asking again is for a console that refused, not
            // for one that said nothing.
            if left < Duration::from_millis(500) {
                return Err("the console did not answer in time".into());
            }
            state.log("info", format!("rp {}: no answer yet - asking again", wanted.ip));
            continue;
        }
        let said = rules::describe_quit(prohibited, &reason, &detail, app_reason.as_deref());
        if !rules::worth_retrying(
            prohibited,
            &reason,
            error,
            app_reason.as_deref(),
            left.as_millis() as u64,
            attempt > 1,
        ) {
            state.sessions.clear_retry_status(&wanted.ip);
            // The console held the session through every attempt of ours, so
            // the one it is busy with is a leftover of this app, not another
            // client the user could close. Say what actually clears it.
            if rules::in_use(&reason) && attempt > 1 {
                return Err(
                    "the console is still holding a Remote Play session from an earlier \
                            attempt and would not let go. Put it in standby and wake it (Remote \
                            Play: Standby, then Wake PS5) to clear it, then start again."
                        .into(),
                );
            }
            return Err(said);
        }
        // "In use" after an attempt of our own is that attempt: the console
        // is still holding the session it just gave us, so say that instead
        // of blaming a client the user does not have open.
        let ours = rules::in_use(&reason);
        let said = if ours {
            "the console is still letting go of the session we just asked for".to_string()
        } else {
            said
        };
        state.log("info", format!("rp {}: {said} - asking again", wanted.ip));
        let wait = Duration::from_millis(if ours {
            rules::IN_USE_PAUSE_MS
        } else {
            rules::RETRY_PAUSE_MS
        });
        state.sessions.set_retry_status(&wanted.ip, &said, wait);
        tokio::time::sleep(wait).await;
        state.sessions.clear_retry_status(&wanted.ip);
    }
}

/// Whether a DDP answer means the console is in rest mode. A console that
/// said nothing is left alone: the session attempt gives the better error.
fn resting(code: Option<u64>) -> bool {
    code == Some(u64::from(p5_domain::ddp::STATUS_STANDBY))
}

/// The console's DDP status code, or nothing when it did not answer.
async fn ddp_code(ip: &str) -> Option<u64> {
    let ip = ip.to_string();
    tokio::task::spawn_blocking(move || {
        p5_console::probe::discover(&ip).and_then(|answer| answer.get("status_code").and_then(Value::as_u64))
    })
    .await
    .ok()
    .flatten()
}

/// Wakes a console that is in rest mode and waits until it says it is ready.
/// Does nothing for a console that is already up or does not answer DDP at
/// all - there the session attempt itself gives the better error.
async fn wake_if_resting(state: &Arc<crate::state::State>, wanted: &Wanted) -> Result<(), String> {
    if !resting(ddp_code(&wanted.ip).await) {
        return Ok(());
    }
    let account = state
        .db
        .profile_by_ip(&wanted.ip)
        .ok()
        .flatten()
        .and_then(|profile| {
            profile
                .get("psn_account_id")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_default();
    let (ip, key) = (wanted.ip.clone(), wanted.regist_key.clone());
    state.log(
        "info",
        format!("rp {ip}: the console is in rest mode - waking it"),
    );
    tokio::task::spawn_blocking(move || {
        p5_console::ddp::wake(&ip, &key)?;
        // LAUNCH dismisses the account picker a woken console shows.
        if !account.is_empty() {
            let _ = p5_console::ddp::launch(&ip, &account);
        }
        Ok::<(), anyhow::Error>(())
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| format!("the console could not be woken: {e}"))?;
    let deadline = Instant::now() + WAKE_TIMEOUT;
    while Instant::now() < deadline {
        tokio::time::sleep(Duration::from_secs(2)).await;
        if ddp_code(&wanted.ip).await == Some(u64::from(p5_domain::ddp::STATUS_OK)) {
            state.sessions.clear_retry_status(&wanted.ip);
            return Ok(());
        }
        state.sessions.set_retry_status(
            &wanted.ip,
            "waking the console",
            deadline.saturating_duration_since(Instant::now()),
        );
    }
    state.sessions.clear_retry_status(&wanted.ip);
    Err("the console stayed in rest mode - wake it by hand and try again".into())
}

async fn wait_for_start(session: &Arc<Mutex<Session>>, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Ok(session) = session.lock() {
            if session.connected || session.ended.is_some() {
                return true;
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

/// Starts the helper and the two readers that follow it.
async fn spawn(
    state: &Arc<crate::state::State>,
    helper: &std::path::Path,
    wanted: &Wanted,
) -> Result<Arc<Mutex<Session>>, String> {
    let mut child = Command::new(helper)
        .args(rules::arguments(
            &wanted.ip,
            &wanted.resolution,
            wanted.fps,
            wanted.ps4,
            wanted.audio,
        ))
        // The pairing travels in the environment, not on the command line:
        // a command line is readable by anything on the machine.
        .env("P5RP_REGIST_KEY", &wanted.regist_key)
        .env("P5RP_MORNING", &wanted.morning)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("p5rp could not be started: {e}"))?;

    let (stdout, stderr, stdin) = (child.stdout.take(), child.stderr.take(), child.stdin.take());
    let session = Arc::new(Mutex::new(Session {
        id: state.sessions.id(),
        ip: wanted.ip.clone(),
        resolution: wanted.resolution.clone(),
        fps: wanted.fps,
        started_at: Instant::now(),
        stats: Value::Null,
        audio_format: None,
        profile: None,
        connected: false,
        ended: None,
        last_record: Instant::now(),
        recent: Vec::new(),
        input: stdin.map(|stdin| Arc::new(tokio::sync::Mutex::new(stdin))),
        child: Some(child),
        prohibited: false,
        quit_reason: String::new(),
        quit_detail: String::new(),
        quit_error: false,
        app_reason: None,
    }));
    if let Ok(mut live) = state.sessions.live.lock() {
        live.insert(wanted.ip.clone(), session.clone());
    }

    // Its events, which say when the session is up and why it ended.
    if let Some(stderr) = stderr {
        let (for_events, ip) = (session.clone(), wanted.ip.clone());
        let logger = state.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let Some(event) = rules::read_event(&line) else {
                    continue;
                };
                let Ok(mut session) = for_events.lock() else {
                    break;
                };
                match event {
                    rules::Event::Connected => session.connected = true,
                    rules::Event::Quit {
                        reason,
                        detail,
                        error,
                    } => {
                        session.quit_reason = reason.clone();
                        session.quit_detail = detail.clone();
                        session.quit_error = error;
                        session.ended = Some(rules::describe_quit(
                            session.prohibited,
                            &reason,
                            &detail,
                            session.app_reason.as_deref(),
                        ));
                    }
                    rules::Event::Stats(stats) => session.stats = stats,
                    rules::Event::Log { level, message } => {
                        let read = rules::read_log(&message);
                        if let Some(reason) = read.app_reason {
                            session.app_reason = Some(reason);
                        }
                        if read.prohibited {
                            session.prohibited = true;
                        }
                        if level == "error" {
                            logger.log("warn", format!("p5rp {ip}: {message}"));
                        }
                    }
                    rules::Event::FecFailure | rules::Event::Other => {}
                }
            }
            // The helper is gone, whatever it last said.
            if let Ok(mut session) = for_events.lock() {
                if session.ended.is_none() {
                    session.ended = Some(rules::describe_quit(
                        session.prohibited,
                        &session.quit_reason.clone(),
                        &session.quit_detail.clone(),
                        session.app_reason.clone().as_deref(),
                    ));
                }
            }
        });
    }

    // Its records: the stream itself.
    if let Some(stdout) = stdout {
        let (for_records, state) = (session.clone(), state.clone());
        tokio::spawn(async move {
            let mut out = stdout;
            let mut audio_duration = Duration::from_millis(20);
            let mut head = [0_u8; rules::RECORD_HEAD];
            loop {
                if out.read_exact(&mut head).await.is_err() {
                    break;
                }
                let Some((kind, flags, length)) = rules::read_head(&head) else {
                    break;
                };
                let mut data = vec![0_u8; length];
                if out.read_exact(&mut data).await.is_err() {
                    break;
                }
                let time = u64::from_be_bytes(head[6..14].try_into().unwrap_or([0; 8]));
                let session_id = {
                    let Ok(mut session) = for_records.lock() else {
                        break;
                    };
                    session.last_record = Instant::now();
                    if kind == rules::Record::AudioFormat {
                        if let Some(duration) = crate::webrtc_video::audio_packet_duration(&data) {
                            audio_duration = duration;
                        }
                        session.audio_format = Some(data.clone());
                        continue;
                    }
                    // Keep the newest records, starting from a key frame, so
                    // a viewer that joins late has something to decode.
                    if kind == rules::Record::Video && flags & rules::FLAG_KEY != 0 {
                        session.recent.clear();
                        if session.profile.is_none() {
                            session.profile = rules::h264_profile_level_id(&data);
                        }
                    }
                    session.recent.push((head.to_vec(), data.clone()));
                    if session.recent.len() > KEEP_FRAMES {
                        session.recent.remove(0);
                    }
                    session.id.clone()
                };
                // And on to whatever browser is watching.
                crate::webrtc_video::feed(
                    &state,
                    &session_id,
                    &rules::Framed {
                        kind,
                        flags,
                        time,
                        data,
                    },
                    audio_duration,
                )
                .await;
            }
        });
    }
    // And the watchdog, which ends it when the stream goes quiet.
    {
        let (watched, state, ip) = (session.clone(), state.clone(), wanted.ip.clone());
        tokio::spawn(async move { watch(&state, &ip, watched).await });
    }

    Ok(session)
}

/// Whether a session counts as dead: connected once, and silent since. Before
/// it connects the start-up timeout is what minds it, so silence is expected.
fn gone_quiet(connected: bool, since: Duration) -> bool {
    connected && since >= STREAM_TIMEOUT
}

/// Ends a connected session that has sent nothing for `STREAM_TIMEOUT`. The
/// helper does not give up on a console that went away, so somebody has to.
async fn watch(state: &Arc<crate::state::State>, ip: &str, session: Arc<Mutex<Session>>) {
    loop {
        tokio::time::sleep(WATCHDOG_TICK).await;
        let quiet = {
            let Ok(held) = session.lock() else {
                return;
            };
            if held.ended.is_some() {
                return;
            }
            gone_quiet(held.connected, held.last_record.elapsed())
        };
        if !quiet {
            continue;
        }
        if let Ok(mut held) = session.lock() {
            held.ended = Some("the console stopped sending; the session was ended".into());
        }
        state.log(
            "warn",
            format!("Remote Play {ip}: the stream went quiet, ending the session"),
        );
        stop_session(&session).await;
        // Only if this is still the session on that address: a newer one may
        // have taken its place while this was waiting.
        let mine = state
            .sessions
            .get(ip)
            .is_some_and(|live| Arc::ptr_eq(&live, &session));
        if mine {
            forget(state, ip);
        }
        return;
    }
}

fn forget(state: &Arc<crate::state::State>, ip: &str) {
    if let Ok(mut live) = state.sessions.live.lock() {
        live.remove(ip);
    }
}

async fn stop_session(session: &Arc<Mutex<Session>>) {
    // "quit" first, so the console is told rather than cut off.
    let (input, child) = {
        let Ok(mut session) = session.lock() else {
            return;
        };
        (session.input.clone(), session.child.take())
    };
    if let Some(input) = input {
        let mut input = input.lock().await;
        let _ = input.write_all(b"quit\n").await;
        let _ = input.flush().await;
    }
    if let Some(mut child) = child {
        // A moment to go on its own, then it is ended.
        let ended = tokio::time::timeout(Duration::from_secs(3), child.wait()).await;
        if ended.is_err() {
            let _ = child.kill().await;
        }
    }
}

/// Ends the session on one console.
pub async fn stop(state: &Arc<crate::state::State>, ip: &str) -> bool {
    let Some(session) = state.sessions.get(ip) else {
        return false;
    };
    stop_session(&session).await;
    forget(state, ip);
    true
}

/// Ends every session.
pub async fn stop_all(state: &Arc<crate::state::State>) -> usize {
    let addresses: Vec<String> = state
        .sessions
        .live
        .lock()
        .map(|live| live.keys().cloned().collect())
        .unwrap_or_default();
    let mut stopped = 0;
    for ip in addresses {
        if stop(state, &ip).await {
            stopped += 1;
        }
    }
    stopped
}

/// One command line to the helper: a button, a stick, a touch.
pub async fn send(state: &Arc<crate::state::State>, id: &str, line: &str) -> Result<(), String> {
    let session = state.sessions.by_id(id).ok_or("there is no such session")?;
    // The session's own lock is let go before anything is awaited.
    let input = {
        let session = session.lock().map_err(|_| "that session is in a bad state")?;
        if session.ended.is_some() {
            return Err("that session has ended".into());
        }
        session.input.clone().ok_or("that session takes no input")?
    };
    let mut input = input.lock().await;
    input
        .write_all(format!("{line}\n").as_bytes())
        .await
        .map_err(|e| e.to_string())?;
    input.flush().await.map_err(|e| e.to_string())
}

/// The H.264 profile a session is sending, once a key frame has come.
pub fn profile_of(state: &Arc<crate::state::State>, id: &str) -> Option<String> {
    let session = state.sessions.by_id(id)?;
    let session = session.lock().ok()?;
    session.profile.clone()
}

/// The video frames a session is holding, newest key frame first - what a
/// decoder is fed to make a picture.
pub fn video_frames(state: &Arc<crate::state::State>, id: &str) -> Option<Vec<(u64, bool, Vec<u8>)>> {
    let session = state.sessions.by_id(id)?;
    let session = session.lock().ok()?;
    Some(
        session
            .recent
            .iter()
            .filter(|(head, _)| head.first() == Some(&b'V') && head.len() >= 14)
            .map(|(head, data)| {
                (
                    u64::from_be_bytes(head[6..14].try_into().unwrap_or([0; 8])),
                    head[1] & rules::FLAG_KEY != 0,
                    data.clone(),
                )
            })
            .collect(),
    )
}

/// The newest records of a session, for a viewer that just joined.
pub fn recent(state: &Arc<crate::state::State>, id: &str) -> Option<Vec<u8>> {
    let session = state.sessions.by_id(id)?;
    let session = session.lock().ok()?;
    let mut out = Vec::new();
    for (head, data) in &session.recent {
        out.extend_from_slice(head);
        out.extend_from_slice(data);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::{gone_quiet, resting, STREAM_TIMEOUT};
    use std::time::Duration;

    #[test]
    fn only_a_console_that_said_standby_is_woken() {
        assert!(resting(Some(620)));
        assert!(!resting(Some(200)));
        // No DDP answer at all: not our business.
        assert!(!resting(None));
    }

    #[test]
    fn only_a_connected_session_that_went_silent_counts_as_dead() {
        // Still starting up: silence is the start-up timeout's business.
        assert!(!gone_quiet(false, STREAM_TIMEOUT * 10));
        // Connected and sending: alive.
        assert!(!gone_quiet(true, Duration::from_secs(1)));
        // Connected and silent for long enough: dead.
        assert!(gone_quiet(true, STREAM_TIMEOUT));
        assert!(gone_quiet(true, STREAM_TIMEOUT + Duration::from_secs(1)));
    }
}
