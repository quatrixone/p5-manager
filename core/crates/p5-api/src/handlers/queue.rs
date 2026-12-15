//! The Tasks screen: every queue, and what the user can do to a job in it.
//! The routes keep the paths the web UI already calls.

use crate::reply::{fail, ok};
use crate::state::Shared;
use axum::extract::Path;
use axum::http::StatusCode;
use axum::response::Response;
use axum::Json;
use p5_domain::queue::Direction;
use serde_json::{json, Value};

/// `GET /api/convert/queue/all` - every queue at once, which is what the
/// Tasks screen polls.
pub async fn all(state: Shared) -> Response {
    ok(state.jobs.snapshot_all())
}

/// One queue, in the shape the per-queue screens read.
pub async fn one(state: Shared, Path(kind): Path<String>) -> Response {
    named(&state, &kind)
}

fn named(state: &crate::state::State, kind: &str) -> Response {
    let snapshot = state.jobs.snapshot_all();
    match snapshot.get(kind) {
        Some(queue) => ok(queue.clone()),
        None => fail(StatusCode::NOT_FOUND, format!("there is no {kind} queue")),
    }
}

/// The two queues whose own path is a route of its own, because adding to
/// them is a POST to the same path: without these, reading them would be a
/// method the route does not have.
pub async fn convert_queue(state: Shared) -> Response {
    named(&state, "convert")
}

pub async fn extract_queue(state: Shared) -> Response {
    named(&state, "extract")
}

/// Adds a conversion. With an `ip` it runs on that console through PS5 Dump
/// Forge; without one it runs here, through the same program as a command.
pub async fn add_convert(state: Shared, Json(body): Json<Value>) -> Response {
    let on_console = body.get("ip").and_then(Value::as_str);
    let title = body
        .get("title")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| {
            body.get("source")
                .or_else(|| body.get("request").and_then(|r| r.get("source")))
                .and_then(Value::as_str)
                .map(|source| source.rsplit('/').next().unwrap_or(source).to_string())
        })
        .unwrap_or_else(|| "conversion".into());

    if on_console.is_none() {
        let mode = body.get("mode").and_then(Value::as_str).unwrap_or("");
        let from_console = body.get("source_ftp").filter(|ftp| !ftp.is_null()).is_some();
        let source = body
            .get("source_path")
            .or_else(|| body.get("source"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if !from_console && source.is_empty() {
            return fail(StatusCode::BAD_REQUEST, "a source to convert is required");
        }
        // Running it here needs a request Forge understands; say so now rather
        // than failing once the job starts. A source on a console is copied
        // here first, so its path is only known once the job runs - and the
        // core writes its own exFAT images without Forge at all.
        if !from_console && !p5_domain::forge_cli::is_own_exfat(mode) {
            let args = p5_domain::forge_cli::request_from_screen(&body, &source)
                .and_then(|request| p5_domain::forge_cli::convert_args(&request));
            if let Err(e) = args {
                return fail(StatusCode::BAD_REQUEST, e);
            }
        }
    }
    let id = state.jobs.add("convert", &title, body);
    state.log("info", format!("Queued conversion {id}: {title}"));
    ok(json!({ "success": true, "id": id }))
}

pub async fn remove(state: Shared, Path((kind, id)): Path<(String, String)>) -> Response {
    let _ = kind;
    match state.jobs.with(|queue| queue.remove(&id)) {
        Some(status) => ok(json!({ "success": true, "status": status.as_str() })),
        None => fail(StatusCode::NOT_FOUND, "there is no such job"),
    }
}

/// `POST /api/convert/convert/{id}/cancel` - the Convert screen's own button.
/// Taking a job out of the queue is what cancelling one is, running or not.
pub async fn cancel(state: Shared, Path(id): Path<String>) -> Response {
    match state.jobs.with(|queue| queue.remove(&id)) {
        Some(status) => ok(json!({ "success": true, "status": status.as_str() })),
        None => fail(StatusCode::NOT_FOUND, "there is no such job"),
    }
}

pub async fn retry(state: Shared, Path((kind, id)): Path<(String, String)>) -> Response {
    let _ = kind;
    if state.jobs.with(|queue| queue.retry(&id)) {
        ok(json!({ "success": true }))
    } else {
        fail(
            StatusCode::CONFLICT,
            "only a job that failed or was cancelled can be tried again",
        )
    }
}

pub async fn move_job(
    state: Shared,
    Path((kind, id)): Path<(String, String)>,
    Json(body): Json<Value>,
) -> Response {
    let _ = kind;
    let Some(direction) = body
        .get("direction")
        .and_then(Value::as_str)
        .and_then(Direction::parse)
    else {
        return fail(StatusCode::BAD_REQUEST, "direction is up, down, top or bottom");
    };
    if state.jobs.with(|queue| queue.move_job(&id, direction)) {
        ok(json!({ "success": true }))
    } else {
        fail(
            StatusCode::CONFLICT,
            "that job cannot be moved - it is running or already there",
        )
    }
}

pub async fn pause(state: Shared) -> Response {
    state.jobs.with(|queue| queue.paused = true);
    ok(json!({ "success": true, "paused": true }))
}

pub async fn resume(state: Shared) -> Response {
    state.jobs.with(|queue| queue.paused = false);
    ok(json!({ "success": true, "paused": false }))
}

pub async fn clear(state: Shared) -> Response {
    let removed = state.jobs.with(|queue| queue.clear());
    ok(json!({ "success": true, "removed": removed }))
}

pub async fn clear_finished(state: Shared) -> Response {
    let removed = state.jobs.with(|queue| queue.clear_finished());
    ok(json!({ "success": true, "removed": removed }))
}

// ── Extract ────────────────────────────────────────────────────────────────

/// What an extraction was asked to do, checked before it is queued: the
/// archive has to be a file this app may read and a kind it can unpack, and
/// the destination a folder it may write.
pub fn plan_extract(body: &Value) -> Result<crate::extract::Plan, String> {
    plan_extract_in(None, body)
}

/// The same, with the state the remote sources need. A plan made without it
/// can only be a local one, which is all the worker needs to re-read.
pub fn plan_extract_in(
    state: Option<&crate::state::State>,
    body: &Value,
) -> Result<crate::extract::Plan, String> {
    use crate::extract::{Back, Origin};

    let text = |key: &str| {
        body.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    };
    let source = body.get("source").and_then(Value::as_str).unwrap_or("local-fs");
    let dest_kind = body.get("dest_kind").and_then(Value::as_str);

    // Where the archive is, and where what comes out of it goes. An archive
    // that is not on this machine is staged here and pushed back, so the
    // user's files stay where they were.
    let (origin, name, back) = match source {
        "local-fs" | "local" => {
            let path = text("local_path").ok_or("local_path required")?;
            let path = std::path::PathBuf::from(path);
            if !p5_domain::localpath::is_allowed(&path) {
                return Err(format!("Path not allowed: {}", path.display()));
            }
            if !path.is_file() {
                return Err("Archive not found".to_string());
            }
            let name = path
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_default();
            // Where it unpacks to: the folder the caller named, or the
            // archive's own, and then a folder named after the archive.
            let base = match text("dest_local_path") {
                Some(path) => std::path::PathBuf::from(path),
                None => path
                    .parent()
                    .map(std::path::Path::to_path_buf)
                    .unwrap_or_default(),
            };
            if !p5_domain::localpath::is_allowed(&base) {
                return Err(format!("Path not allowed: {}", base.display()));
            }
            let folder = base.join(p5_domain::archive::strip_extension(&name));
            return Ok(crate::extract::Plan {
                kind: p5_domain::archive::detect(&name)
                    .ok_or_else(|| format!("Unsupported archive type: {name}"))?,
                archive: path,
                destination: folder,
                password: text("password").unwrap_or_default(),
                delete_after: body
                    .get("delete_archive_after")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                origin: Origin::Local,
                back: Back::Here,
            });
        }
        "smb" => {
            let id = body
                .get("source_id")
                .and_then(|id| {
                    id.as_i64()
                        .or_else(|| id.as_str().and_then(|text| text.parse().ok()))
                })
                .ok_or("source_id and filename required")?;
            let name = text("filename").ok_or("source_id and filename required")?;
            if let Some(state) = state {
                let row = state
                    .db
                    .source(id)
                    .map_err(|e| e.to_string())?
                    .ok_or("SMB source not found")?;
                if row.get("type").and_then(Value::as_str) != Some("smb") {
                    return Err("That source is not a Windows share".into());
                }
            }
            let folder = p5_domain::smb::clean_path(&text("smb_path").unwrap_or_default());
            let remote = if folder.is_empty() {
                name.clone()
            } else {
                format!("{folder}/{name}")
            };
            if dest_kind.is_some_and(|kind| kind != "smb-back") {
                return Err("An archive on a share has to extract back to the share".into());
            }
            (
                Origin::Share {
                    source_id: id,
                    remote_path: remote,
                },
                name,
                Back::Share {
                    source_id: id,
                    remote_dir: folder,
                },
            )
        }
        "ftp" => {
            let ip = text("ip").ok_or("ip and remote_path required")?;
            if ip.parse::<std::net::IpAddr>().is_err() {
                return Err("Invalid console address".into());
            }
            let remote = text("remote_path").ok_or("ip and remote_path required")?;
            let remote = p5_console::ftp::clean_path(&remote);
            let name = remote.rsplit('/').next().unwrap_or(&remote).to_string();
            let folder = p5_console::ftp::parent_of(&remote).unwrap_or_else(|| "/".into());
            if dest_kind.is_some_and(|kind| kind != "ftp-back") {
                return Err("Console archives must extract back to the console".into());
            }
            (
                Origin::Console {
                    ip: ip.clone(),
                    remote_path: remote,
                },
                name,
                Back::Console {
                    ip,
                    remote_dir: folder,
                },
            )
        }
        other => {
            return Err(format!(
                "source has to be local-fs, smb or ftp (\"{other}\" is not one)"
            ))
        }
    };

    // A staged archive is unpacked in this build's own folder, which the
    // worker makes; nothing of the user's is touched until it goes back.
    let staging = state
        .and_then(|state| state.data_dir.clone())
        .unwrap_or_else(std::env::temp_dir)
        .join("extract");
    Ok(crate::extract::Plan {
        kind: p5_domain::archive::detect(&name).ok_or_else(|| format!("Unsupported archive type: {name}"))?,
        archive: staging.join(&name),
        destination: staging.join(p5_domain::archive::strip_extension(&name)),
        password: text("password").unwrap_or_default(),
        delete_after: body
            .get("delete_archive_after")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        origin,
        back,
    })
}

/// Queues an extraction.
pub async fn add_extract(state: Shared, Json(body): Json<Value>) -> Response {
    let plan = match plan_extract_in(Some(&state), &body) {
        Ok(plan) => plan,
        Err(e) => return fail(StatusCode::BAD_REQUEST, e),
    };
    let archive = plan
        .archive
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let destination = plan.destination.to_string_lossy().to_string();
    let id = state.jobs.add("extract", &archive, body);
    state.log(
        "info",
        format!("Queued extraction {id}: {archive} -> {destination}"),
    );
    ok(json!({
        "success": true,
        "item": {
            "id": id,
            "status": "queued",
            "archive": archive,
            "archive_type": plan.kind.as_str(),
            "dest": destination,
            "dest_kind": "local-fs",
            "source": "local-fs",
        },
    }))
}

/// Whether the archive is locked, so the screen can ask for the password
/// before the job starts instead of failing on it.
pub async fn check_extract(state: Shared, Json(body): Json<Value>) -> Response {
    match plan_extract_in(Some(&state), &body) {
        Ok(plan) => ok(json!({
            // Only an archive already on this machine can be looked into
            // before the job runs; anything else has to be fetched first.
            "needs_password": match plan.origin {
                crate::extract::Origin::Local => {
                    crate::extract::needs_password(&plan.archive).await
                }
                _ => None,
            },
        })),
        Err(e) => fail(StatusCode::BAD_REQUEST, e),
    }
}

/// The password the screen asked the user for, then the job runs again.
pub async fn extract_password(state: Shared, Path(id): Path<String>, Json(body): Json<Value>) -> Response {
    let password = body
        .get("password")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let found = state.jobs.with(|queue| {
        let Some(job) = queue.get_mut(&id) else {
            return false;
        };
        if let Some(request) = job.request.as_object_mut() {
            request.insert("password".into(), json!(password));
        }
        true
    });
    if !found {
        return fail(StatusCode::NOT_FOUND, "there is no such job");
    }
    if state.jobs.with(|queue| queue.retry(&id)) {
        state.jobs.with(|queue| queue.paused = false);
        ok(json!({ "success": true }))
    } else {
        fail(
            StatusCode::CONFLICT,
            "only a job that failed or was cancelled can be tried again",
        )
    }
}

/// One job with everything it said, which is what the queue's "Show log"
/// opens. The job's own id is what the UI calls this with.
pub async fn job_log(state: Shared, Path(id): Path<String>) -> Response {
    let job = state.jobs.with(|queue| {
        queue.get(&id).map(|job| {
            let mut shown = job.to_json();
            if let Some(shown) = shown.as_object_mut() {
                shown.insert("log".into(), json!(job.log));
            }
            shown
        })
    });
    match job {
        Some(job) => ok(job),
        None => fail(StatusCode::NOT_FOUND, "Job not found"),
    }
}

// ── Sending files to the console ───────────────────────────────────────────

/// Every file one request asks to send. A file is itself; a folder is each
/// file in it, keeping the shape it had.
pub fn plan_upload_for(body: &Value) -> Result<(String, Vec<p5_domain::upload::Item>), String> {
    use p5_domain::upload as rules;

    let ip = body
        .get("ip")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|ip| !ip.is_empty())
        .ok_or("ip required")?
        .to_string();
    if ip.parse::<std::net::IpAddr>().is_err() {
        return Err("Invalid console address".into());
    }
    let base = rules::dest_base(body.get("dest_path").and_then(Value::as_str));
    // A file on a share or another FTP server is staged here first, because
    // nothing can read from one server and write to another at once. It is
    // one job: the worker fetches it and then sends what it fetched.
    if let Some(id) = body.get("source_id").and_then(|id| {
        id.as_i64()
            .or_else(|| id.as_str().and_then(|text| text.parse().ok()))
    }) {
        let remote = body
            .get("source_path")
            .or_else(|| body.get("source_remote_path"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|path| !path.is_empty())
            .ok_or("source_path required")?
            .to_string();
        let _ = id;
        return Ok((
            ip,
            // Nothing local yet: the job carries the source, and the worker
            // fetches it before it sends anything.
            vec![p5_domain::upload::Item {
                local_path: String::new(),
                dest_path: base,
                file_name: p5_domain::upload::name_of(&remote).to_string(),
                size: 0,
            }],
        ));
    }
    let local = body
        .get("local_path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .ok_or("local_path required")?;
    let local = std::path::PathBuf::from(local);
    if !p5_domain::localpath::is_allowed(&local) {
        return Err("Path not allowed".into());
    }
    let meta = std::fs::metadata(&local).map_err(|_| "Source path not found".to_string())?;
    if meta.is_file() {
        return Ok((
            ip,
            vec![rules::Item {
                local_path: local.to_string_lossy().to_string(),
                dest_path: base,
                file_name: local
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default(),
                size: meta.len(),
            }],
        ));
    }
    if !meta.is_dir() {
        return Err("Source is neither a file nor a directory".into());
    }
    let folder = local
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "folder".into());
    let mut items = Vec::new();
    for (path, relative, size) in walk_files(&local) {
        items.push(rules::Item {
            local_path: path,
            dest_path: rules::dest_for(&base, &folder, &relative),
            file_name: rules::name_of(&relative).to_string(),
            size,
        });
    }
    if items.is_empty() {
        return Err("Folder is empty".into());
    }
    Ok((ip, items))
}

/// Every file under a folder, with its path relative to that folder. A folder
/// that cannot be read is skipped rather than failing the whole request - the
/// Node backend does the same.
pub(crate) fn walk_files(root: &std::path::Path) -> Vec<(String, String, u64)> {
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
                out.push((entry.path().to_string_lossy().to_string(), relative, meta.len()));
            }
        }
    }
    // One order, so a queue of a folder reads the way the folder does.
    out.sort_by(|a, b| a.1.cmp(&b.1));
    out
}

/// Queues the files to send. A folder becomes one job per file, as it does in
/// the Node backend: one of them failing is one file to try again.
pub async fn add_upload(state: Shared, Json(body): Json<Value>) -> Response {
    let (ip, items) = match plan_upload_for(&body) {
        Ok(planned) => planned,
        Err(e) => {
            let code = if e == "Path not allowed" {
                StatusCode::FORBIDDEN
            } else {
                StatusCode::BAD_REQUEST
            };
            return fail(code, e);
        }
    };
    // A job that fetches first carries where from; one with a local path
    // does not need it.
    let source_id = body.get("source_id").and_then(|id| {
        id.as_i64()
            .or_else(|| id.as_str().and_then(|text| text.parse().ok()))
    });
    let source_path = body
        .get("source_path")
        .or_else(|| body.get("source_remote_path"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let mut added = Vec::new();
    for item in &items {
        let request = json!({
            "ip": ip,
            "local_path": item.local_path,
            "dest_path": item.dest_path,
            "file_name": item.file_name,
            "size": item.size,
            "source_id": source_id,
            "source_path": source_path,
        });
        let id = state.jobs.add("upload", &item.file_name, request);
        added.push(json!({
            "id": id,
            "job_id": id,
            "ip": ip,
            "dest_path": item.dest_path,
            "file_name": item.file_name,
            "local_path": item.local_path,
            "size": item.size,
            "status": "queued",
        }));
    }
    state.log("info", format!("Queued {} file(s) to send to {ip}", added.len()));
    ok(json!({ "success": true, "items": added, "count": added.len() }))
}

pub async fn upload_queue(state: Shared) -> Response {
    named(&state, "upload")
}

// ── Installing a package on the console ────────────────────────────────────

/// This installation's settings for installing a package.
pub fn install_settings(state: &crate::state::State) -> p5_domain::install::Settings {
    state
        .db
        .settings()
        .map(|settings| p5_domain::install::Settings::read(&settings))
        .unwrap_or_default()
}

/// The row `ensure_vendored` keeps for `pkg-install.elf`, used when Config
/// names no installer.
fn vendored_installer_id(state: &crate::state::State) -> Option<i64> {
    state
        .db
        .payloads()
        .ok()?
        .iter()
        .find(|p| p.get("filename").and_then(Value::as_str) == Some("pkg-install.elf"))?
        .get("id")
        .and_then(Value::as_i64)
}

/// The installer payload, by the row the Config screen points at. This is
/// what turns "nothing happens" into a sentence the user can act on.
pub fn installer_payload(state: &crate::state::State) -> Result<Value, String> {
    let settings = install_settings(state);
    // Nothing picked in Config: the installer this project builds itself is
    // already in the library (ensure_vendored puts it there), so an install
    // works without anyone setting it first.
    let id = settings
        .payload_id
        .or_else(|| vendored_installer_id(state))
        .ok_or("No PKG installer payload configured. Settings → Config → \"PKG installer payload\".")?;
    let payload = state
        .db
        .payload(id)
        .map_err(|e| e.to_string())?
        .ok_or("The configured PKG installer payload is not in the library any more")?;
    let path = payload
        .get("filepath")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if !std::path::Path::new(path).is_file() {
        return Err(format!("The installer payload file is missing: {path}"));
    }
    Ok(payload)
}

/// What the Files screen asks before it queues ten packages: whether this is
/// set up at all.
pub async fn install_preflight(state: Shared) -> Response {
    let settings = install_settings(&state);
    match installer_payload(&state) {
        Ok(payload) => ok(json!({
            "ready": true,
            "payload": payload.get("name"),
            "stage_dir": settings.stage_dir,
            "trigger_file": settings.trigger_file,
        })),
        Err(e) => fail(StatusCode::BAD_REQUEST, e),
    }
}

/// What one install was asked to do, checked before it is queued.
pub fn plan_install(state: &crate::state::State, body: &Value) -> Result<Value, String> {
    use p5_domain::install as rules;

    let ip = body
        .get("ip")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|ip| !ip.is_empty())
        .ok_or("ip required")?
        .to_string();
    if ip.parse::<std::net::IpAddr>().is_err() {
        return Err("Invalid console address".into());
    }
    let asked = body.get("source_kind").and_then(Value::as_str).unwrap_or("");
    let kind = if !asked.is_empty() {
        asked.to_string()
    } else if body.get("local_path").is_some() {
        "local".to_string()
    } else {
        return Err("source_kind / local_path / source_id required".into());
    };
    let Some(source) = rules::Source::parse(&kind) else {
        return Err(format!("Unsupported source_kind: {kind}"));
    };
    // Before anything is queued: without an installer payload nothing can
    // install, whatever else is right.
    installer_payload(state)?;

    let named = body
        .get("pkg_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string);
    let share_id = body.get("source_id").and_then(|id| {
        id.as_i64()
            .or_else(|| id.as_str().and_then(|text| text.parse().ok()))
    });
    let (local_path, remote_path, name, size) = match source {
        rules::Source::Local => {
            let path = body
                .get("local_path")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|path| !path.is_empty())
                .ok_or("local_path required")?;
            let path = std::path::PathBuf::from(path);
            if !p5_domain::localpath::is_allowed(&path) {
                return Err("Path not allowed".into());
            }
            let meta = std::fs::metadata(&path).map_err(|_| "Source not found".to_string())?;
            if !meta.is_file() {
                return Err("Source must be a .pkg file".into());
            }
            let name = named.unwrap_or_else(|| {
                path.file_name()
                    .map(|name| name.to_string_lossy().to_string())
                    .unwrap_or_default()
            });
            (Some(path.to_string_lossy().to_string()), None, name, meta.len())
        }
        rules::Source::Share | rules::Source::Remote => {
            let id = share_id.ok_or("source_id required")?;
            let row = state
                .db
                .source(id)
                .map_err(|e| e.to_string())?
                .ok_or("Source not found")?;
            let wanted = match source {
                rules::Source::Remote => "ftp",
                _ => "smb",
            };
            if row.get("type").and_then(Value::as_str) != Some(wanted) {
                return Err(format!("That source is not {wanted}"));
            }
            let path = body
                .get("source_remote_path")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|path| !path.is_empty())
                .ok_or("source_remote_path required")?
                .to_string();
            let name = named
                .clone()
                .unwrap_or_else(|| path.rsplit('/').next().unwrap_or(&path).to_string());
            (None, Some(path), name, 0)
        }
        rules::Source::Console => {
            let path = body
                .get("source_remote_path")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|path| !path.is_empty())
                .ok_or("source_remote_path required for kind=ftp")?
                .to_string();
            let name = named.unwrap_or_else(|| path.rsplit('/').next().unwrap_or(&path).to_string());
            (None, Some(path), name, 0)
        }
    };
    if !rules::is_package(&name) {
        return Err("pkg_name must end with .pkg".into());
    }
    Ok(json!({
        "ip": ip,
        "source_kind": source.as_str(),
        "source_id": share_id,
        "local_path": local_path,
        "source_remote_path": remote_path,
        "pkg_name": name,
        "size": size,
        "delete_after": body.get("delete_after").and_then(Value::as_bool).unwrap_or(false),
        "installer_port": body
            .get("installer_port")
            .and_then(Value::as_u64)
            .unwrap_or(u64::from(p5_console::probe::ELF_LOADER_PORT)),
    }))
}

/// Queues one package to install.
pub async fn add_install(state: Shared, Json(body): Json<Value>) -> Response {
    let request = match plan_install(&state, &body) {
        Ok(request) => request,
        Err(e) => {
            let code = if e == "Path not allowed" {
                StatusCode::FORBIDDEN
            } else {
                StatusCode::BAD_REQUEST
            };
            return fail(code, e);
        }
    };
    let name = request
        .get("pkg_name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let ip = request
        .get("ip")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let id = state.jobs.add("install", &name, request.clone());
    state.log("info", format!("install queue add {id}: {name} -> {ip}"));
    let mut item = request;
    if let Some(item) = item.as_object_mut() {
        item.insert("id".into(), json!(id));
        item.insert("job_id".into(), json!(id));
        item.insert("status".into(), json!("queued"));
    }
    ok(json!({ "success": true, "item": item }))
}

pub async fn install_queue(state: Shared) -> Response {
    named(&state, "install")
}
