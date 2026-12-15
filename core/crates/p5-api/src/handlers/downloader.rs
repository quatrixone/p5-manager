//! The Downloads screen and the download queue's own routes. A download goes
//! into a folder on this machine, onto a share, or onto the console, where
//! it is streamed over FTP as it arrives; `downloads.rs` runs them.

use crate::downloads::{Downloads, Job, Status};
use crate::reply::{fail, ok};
use crate::state::{Shared, State};
use axum::extract::Multipart;
use axum::extract::Path;
use axum::http::StatusCode;
use axum::response::Response;
use axum::Json;
use p5_domain::download as rules;
use p5_domain::localpath;
use serde_json::{json, Value};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

/// Where a download may be sent from this screen: the shares this
/// installation knows.
pub async fn sources(state: Shared) -> Response {
    let shares: Vec<Value> = state
        .db
        .sources()
        .unwrap_or_default()
        .into_iter()
        .filter(|source| source.get("type").and_then(Value::as_str) == Some("smb"))
        .collect();
    ok(json!({ "smb": shares }))
}

pub async fn list(state: Shared) -> Response {
    ok(Value::Array(state.downloads.list()))
}

pub async fn one(state: Shared, Path(id): Path<String>) -> Response {
    match state.downloads.one(&id) {
        Some(job) => ok(job),
        None => fail(StatusCode::NOT_FOUND, "job not found"),
    }
}

pub async fn queue(state: Shared) -> Response {
    ok(json!({ "paused": state.downloads.paused() }))
}

pub async fn pause(state: Shared) -> Response {
    state.downloads.set_paused(true);
    state.log("info", "download queue paused");
    ok(json!({ "success": true, "paused": true }))
}

pub async fn resume(state: Shared) -> Response {
    state.downloads.set_paused(false);
    state.log("info", "download queue resumed");
    ok(json!({ "success": true, "paused": false }))
}

pub async fn clear_finished(state: Shared) -> Response {
    ok(json!({ "success": true, "removed": state.downloads.clear_finished() }))
}

pub async fn cancel(state: Shared, Path(id): Path<String>) -> Response {
    match state.downloads.cancel(&id) {
        Some(Status::Running) => ok(json!({ "success": true })),
        Some(status) => fail(StatusCode::BAD_REQUEST, format!("job is {}", status.as_str())),
        None => fail(StatusCode::NOT_FOUND, "job not found"),
    }
}

pub async fn remove(state: Shared, Path(id): Path<String>) -> Response {
    if state.downloads.remove(&id) {
        ok(json!({ "success": true }))
    } else {
        fail(StatusCode::NOT_FOUND, "job not found")
    }
}

pub async fn retry(state: Shared, Path(id): Path<String>) -> Response {
    match state.downloads.retry(&id) {
        Ok(()) => ok(json!({ "success": true, "status": "queued" })),
        Err("job not found") => fail(StatusCode::NOT_FOUND, "job not found"),
        Err(why) => fail(StatusCode::CONFLICT, why),
    }
}

/// Queues a download for a sequence step, which has the same body the screen
/// sends. Answers the job's id, or why it was refused.
pub fn queue_from_step(state: &State, body: &Value) -> Result<String, String> {
    let url = body
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    if !rules::is_torrent(&url) && !rules::is_fetchable(&url) {
        return Err("url must be http(s) or magnet:?".into());
    }
    let destination =
        rules::Destination::parse(body.get("dest_kind").and_then(Value::as_str).unwrap_or("local"))
            .ok_or("dest_kind must be local or ps5")?;
    let named = body
        .get("filename")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty());
    let dest_path = body
        .get("dest_path")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    let job = match destination {
        rules::Destination::Local => local_job(state, body, &url, &dest_path, named),
        rules::Destination::Console => console_job(state, body, &url, &dest_path, named),
        rules::Destination::Share => share_job(state, body, &url, named),
    }
    .map_err(|(_, why)| why)?;
    Ok(state.downloads.add(job))
}

/// Queues one download. Everything that can be refused is refused here, while
/// the caller is still listening.
pub async fn start(state: Shared, Json(body): Json<Value>) -> Response {
    let url = body
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    let torrent = rules::is_torrent(&url);
    if !torrent && !rules::is_fetchable(&url) {
        return fail(StatusCode::BAD_REQUEST, "url must be http(s) or magnet:?");
    }
    let kind = body.get("dest_kind").and_then(Value::as_str).unwrap_or("");
    let Some(destination) = rules::Destination::parse(kind) else {
        return fail(StatusCode::BAD_REQUEST, "dest_kind must be local, smb or ps5");
    };
    let named = body
        .get("filename")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty());
    let dest_path = body
        .get("dest_path")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    let auto_start = destination == rules::Destination::Console && torrent;
    let console_path = if auto_start { "/data/homebrew" } else { &dest_path };

    let job = match destination {
        rules::Destination::Console => console_job(&state, &body, &url, console_path, named),
        rules::Destination::Local => local_job(&state, &body, &url, &dest_path, named),
        rules::Destination::Share => share_job(&state, &body, &url, named),
    };
    let job = match job {
        Ok(job) => job,
        Err((code, why)) => return fail(code, why),
    };
    if auto_start {
        if let Some(ip) = job.console.as_deref() {
            if let Err((code, why)) = require_ps5_profile(&state, ip) {
                return fail(code, why);
            }
        }
    }
    let (id, where_to) = (job.id.clone(), job.dest_path.clone());
    state.downloads.add(job);
    if auto_start {
        state.downloads.start_now(&id);
    }
    state.log("info", format!("download {id} queued: {url} -> {where_to}"));
    ok(json!({ "success": true, "job_id": id, "type": "download", "status": "queued" }))
}

/// Uploads a small .torrent file and queues its contents for the chosen destination.
pub async fn upload_torrent(state: Shared, mut multipart: Multipart) -> Response {
    const MAX_TORRENT: usize = 8 * 1024 * 1024;
    let mut name = String::new();
    let mut bytes = None;
    let mut ip = String::new();
    let mut dest_path = String::new();
    // Keep old clients working; the original upload route targeted a console.
    let mut dest_kind = String::from("ps5");
    let mut smb_source_id = String::new();
    let mut smb_subdir = String::new();
    loop {
        let field = match multipart.next_field().await {
            Ok(Some(field)) => field,
            Ok(None) => break,
            Err(error) => return fail(StatusCode::BAD_REQUEST, format!("invalid upload: {error}")),
        };
        match field.name().unwrap_or_default() {
            "file" => {
                name = field.file_name().unwrap_or("upload.torrent").to_string();
                let data = match field.bytes().await {
                    Ok(data) if !data.is_empty() && data.len() <= MAX_TORRENT => data,
                    Ok(_) => return fail(StatusCode::BAD_REQUEST, "torrent file must be 1 byte to 8 MiB"),
                    Err(error) => {
                        return fail(
                            StatusCode::BAD_REQUEST,
                            format!("could not read torrent file: {error}"),
                        )
                    }
                };
                bytes = Some(data);
            }
            "ps5_ip" => ip = field.text().await.unwrap_or_default(),
            "dest_path" => dest_path = field.text().await.unwrap_or_default(),
            "dest_kind" => dest_kind = field.text().await.unwrap_or_default(),
            "smb_source_id" => smb_source_id = field.text().await.unwrap_or_default(),
            "smb_subdir" => smb_subdir = field.text().await.unwrap_or_default(),
            _ => {}
        }
    }
    let safe_name = rules::sanitize_name(&name);
    if !safe_name.to_ascii_lowercase().ends_with(".torrent") {
        return fail(StatusCode::BAD_REQUEST, "upload must be a .torrent file");
    }
    let Some(bytes) = bytes else {
        return fail(StatusCode::BAD_REQUEST, "torrent file required");
    };
    let body = json!({
        "ps5_ip": ip,
        "dest_path": dest_path,
        "dest_kind": dest_kind,
        "smb_source_id": smb_source_id,
        "smb_subdir": smb_subdir,
    });
    let url = format!("https://uploaded.invalid/{safe_name}");
    let destination = rules::Destination::parse(&dest_kind);
    let Some(destination) = destination else {
        return fail(StatusCode::BAD_REQUEST, "dest_kind must be local, smb or ps5");
    };
    let auto_start = destination == rules::Destination::Console;
    let console_path = if auto_start { "/data/homebrew" } else { &dest_path };
    let result = match destination {
        rules::Destination::Local => local_job(&state, &body, &url, &dest_path, None),
        rules::Destination::Share => share_job(&state, &body, &url, None),
        rules::Destination::Console => console_job(&state, &body, &url, console_path, None),
    };
    let mut job = match result {
        Ok(job) => job,
        Err((status, why)) => return fail(status, why),
    };
    if auto_start {
        if let Some(ip) = job.console.as_deref() {
            if let Err((code, why)) = require_ps5_profile(&state, ip) {
                return fail(code, why);
            }
        }
    }
    let Some(data_dir) = state.data_dir.as_ref() else {
        return fail(StatusCode::INTERNAL_SERVER_ERROR, "DATA_DIR is not configured");
    };
    let directory = data_dir.join("torrent-uploads");
    if let Err(error) = std::fs::create_dir_all(&directory) {
        return fail(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("cannot prepare torrent storage: {error}"),
        );
    }
    let file = directory.join(format!("{}.torrent", job.id));
    if let Err(error) = std::fs::write(&file, bytes) {
        return fail(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("cannot save torrent: {error}"),
        );
    }
    let staging =
        (destination != rules::Destination::Console).then(|| directory.join(format!("{}-contents", job.id)));
    job.url = format!("Uploaded: {safe_name}");
    job.filename = safe_name;
    job.torrent_file = Some(file);
    job.torrent_staging = staging;
    let (id, where_to) = (job.id.clone(), job.dest_path.clone());
    state.downloads.add(job);
    if auto_start {
        state.downloads.start_now(&id);
    }
    state.log("info", format!("uploaded torrent queued: {id} -> {where_to}"));
    ok(json!({ "success": true, "job_id": id, "type": "download", "status": "queued" }))
}

fn require_ps5_profile(state: &State, ip: &str) -> Result<(), (StatusCode, String)> {
    let profile = state
        .db
        .profile_by_ip(ip)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    match profile {
        None => Err((StatusCode::BAD_REQUEST, "Select a saved PS5 profile".into())),
        Some(profile) if profile.get("console_type").and_then(Value::as_str) == Some("ps4") => Err((
            StatusCode::BAD_REQUEST,
            "Transmission-PS5 requires a PS5 profile".into(),
        )),
        Some(_) => Ok(()),
    }
}

/// A download into a folder on this machine. The folder is held to the same
/// rule as every other local path, and made if it is not there.
fn local_job(
    state: &State,
    body: &Value,
    url: &str,
    dest_path: &str,
    named: Option<&str>,
) -> Result<Job, (StatusCode, String)> {
    if dest_path.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            "dest_path required for local downloads".to_string(),
        ));
    }
    let folder = std::path::PathBuf::from(dest_path);
    if !localpath::is_allowed(&folder) {
        return Err((
            StatusCode::FORBIDDEN,
            format!("Path not allowed: {}", folder.display()),
        ));
    }
    if !folder.exists() {
        if let Err(e) = std::fs::create_dir_all(&folder) {
            return Err((StatusCode::BAD_REQUEST, format!("Cannot create dir: {e}")));
        }
    }
    if !folder.is_dir() {
        return Err((
            StatusCode::BAD_REQUEST,
            "dest_path must be a directory".to_string(),
        ));
    }
    let torrent = rules::is_torrent(url);
    let filename = match named {
        Some(name) => rules::sanitize_name(name),
        // A torrent says what it holds once its metadata has come; until
        // then this is only a label.
        None if torrent => "torrent".to_string(),
        None => rules::name_from_url(url),
    };
    let file = folder.join(&filename);
    let overwrite = body.get("overwrite").and_then(Value::as_bool).unwrap_or(false);
    if !torrent && file.exists() && !overwrite {
        return Err((
            StatusCode::CONFLICT,
            format!("File exists: {}. Set overwrite=true.", file.display()),
        ));
    }
    Ok(asked_for(
        new_job(
            state,
            url,
            filename,
            named.is_some(),
            rules::Destination::Local,
            folder.to_string_lossy().to_string(),
            None,
        ),
        body,
    ))
}

/// A download onto the console. It is streamed there as it arrives, so what
/// is checked is the address and the folder on the console.
fn console_job(
    state: &State,
    body: &Value,
    url: &str,
    dest_path: &str,
    named: Option<&str>,
) -> Result<Job, (StatusCode, String)> {
    let ip = body
        .get("ps5_ip")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    if ip.parse::<std::net::IpAddr>().is_err() {
        return Err((
            StatusCode::BAD_REQUEST,
            "ps5_ip must be a valid IP address".to_string(),
        ));
    }
    let folder = match dest_path.trim_end_matches('/') {
        "" => "/data/homebrew".to_string(),
        folder => folder.to_string(),
    };
    if !p5_domain::library::is_safe_console_dir(&folder) {
        return Err((
            StatusCode::BAD_REQUEST,
            "dest_path must be an absolute path on the console".to_string(),
        ));
    }
    // The server may name the file itself; this is a label until it does.
    let filename = match named {
        Some(name) => rules::sanitize_name(name),
        None => rules::name_from_url(url),
    };
    Ok(asked_for(
        new_job(
            state,
            url,
            filename,
            named.is_some(),
            rules::Destination::Console,
            format!("{ip}:{folder}"),
            Some(ip),
        ),
        body,
    ))
}

/// A download onto a Windows share. It passes through this machine, because
/// smbclient cannot fetch a URL itself.
fn share_job(
    state: &State,
    body: &Value,
    url: &str,
    named: Option<&str>,
) -> Result<Job, (StatusCode, String)> {
    let id = body
        .get("smb_source_id")
        .and_then(|id| {
            id.as_i64()
                .or_else(|| id.as_str().and_then(|text| text.parse().ok()))
        })
        .ok_or((StatusCode::BAD_REQUEST, "smb_source_id required".to_string()))?;
    let source = state
        .db
        .source(id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or((StatusCode::NOT_FOUND, "SMB source not found".to_string()))?;
    if source.get("type").and_then(Value::as_str) != Some("smb") {
        return Err((
            StatusCode::BAD_REQUEST,
            "That source is not a Windows share".to_string(),
        ));
    }
    let share = p5_domain::smb::Share::read(&source);
    let folder = p5_domain::smb::clean_path(body.get("smb_subdir").and_then(Value::as_str).unwrap_or(""));
    let filename = match named {
        Some(name) => rules::sanitize_name(name),
        None => rules::name_from_url(url),
    };
    let mut job = new_job(
        state,
        url,
        filename,
        named.is_some(),
        rules::Destination::Share,
        match folder.is_empty() {
            true => share.target(),
            false => format!("{}/{folder}", share.target()),
        },
        None,
    );
    job.share = Some(id);
    Ok(asked_for(job, body))
}

fn new_job(
    state: &State,
    url: &str,
    filename: String,
    filename_locked: bool,
    destination: rules::Destination,
    dest_path: String,
    console: Option<String>,
) -> Job {
    Job {
        id: state.downloads.next_id("download"),
        url: url.to_string(),
        filename,
        filename_locked,
        destination,
        dest_path,
        console,
        share: None,
        status: Status::Queued,
        bytes_total: 0,
        bytes_downloaded: 0,
        speed: 0,
        log: String::new(),
        error: None,
        added_at: p5_domain::bundle::now_iso8601(),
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

/// The two things the form says about the file itself rather than about where
/// it goes: whether to unpack it once it lands, and the password of an
/// archive that has one.
fn asked_for(mut job: Job, body: &Value) -> Job {
    job.unpack = body.get("unpack").and_then(Value::as_bool).unwrap_or(false);
    job.password = body
        .get("password")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|password| !password.is_empty())
        .map(str::to_string);
    job
}

/// So the module is used the same way whether or not a route needs it.
pub type Registry = Arc<Downloads>;
