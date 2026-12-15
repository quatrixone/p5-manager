//! Save data. The console does the mounting: `save-mounter.elf` puts a save
//! read/write under `/mnt/pfs/`, where the Files screens and the FTP routes
//! can reach it, and makes new ones. This sends the payload when it is not
//! running and then speaks its protocol.

use crate::reply::ok;
use crate::state::{Shared, State};
use axum::extract::{Path, Query};
use axum::http::StatusCode;
use axum::response::Response;
use axum::Json;
use p5_console::save_mounter as mounter;
use p5_domain::save_mounter as rules;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::time::Duration;

/// The payload that does the mounting. It is one of the ones this
/// installation ships, so it is looked for in the payloads folder itself -
/// a file dropped there is usable before anything has listed it - and then
/// among the library's rows.
fn payload_of(state: &State) -> Result<String, String> {
    if let Some(file) = state
        .payloads_dir
        .as_ref()
        .map(|dir| dir.join("save-mounter.elf"))
        .filter(|file| file.is_file())
    {
        return Ok(file.to_string_lossy().to_string());
    }
    let payloads = state.db.payloads().map_err(|e| e.to_string())?;
    payloads
        .iter()
        .find(|payload| {
            payload
                .get("filename")
                .and_then(Value::as_str)
                .is_some_and(|name| name.eq_ignore_ascii_case("save-mounter.elf"))
        })
        .and_then(|payload| payload.get("filepath").and_then(Value::as_str))
        .filter(|path| std::path::Path::new(path).is_file())
        .map(str::to_string)
        .ok_or_else(|| "save-mounter.elf is not in the payload library - add it under Payloads first".into())
}

/// The console a route names, and the payload to send it.
fn console_of(state: &State, id: i64) -> Result<(String, String), (StatusCode, String)> {
    let profile = state
        .db
        .profile(id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or((StatusCode::NOT_FOUND, "no such console profile".to_string()))?;
    if profile.get("console_type").and_then(Value::as_str) == Some("ps4") {
        return Err((
            StatusCode::BAD_REQUEST,
            "The save mounter runs on a PS5 - pick the PS5 profile".to_string(),
        ));
    }
    let ip = profile
        .get("ip_address")
        .and_then(Value::as_str)
        .filter(|ip| !ip.is_empty())
        .ok_or((StatusCode::NOT_FOUND, "that console has no address".to_string()))?
        .to_string();
    let payload = payload_of(state).map_err(|e| (StatusCode::CONFLICT, e))?;
    Ok((ip, payload))
}

/// Runs one command on the console's save mounter, sending the payload first
/// when it is not running.
async fn talk<T: Send + 'static>(
    state: &State,
    id: i64,
    command: impl FnOnce(&mut mounter::Connection) -> anyhow::Result<T> + Send + 'static,
) -> Result<T, (StatusCode, String)> {
    let (ip, payload) = console_of(state, id)?;
    let send_ip = ip.clone();
    let outcome = tokio::task::spawn_blocking(move || {
        let send = move || {
            let bytes = std::fs::read(&payload)?;
            p5_console::probe::send_elf(&send_ip, p5_console::probe::ELF_LOADER_PORT, &bytes).map(|_| ())
        };
        mounter::with(&ip, &send, command)
    })
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    outcome.map_err(|e| (StatusCode::BAD_GATEWAY, e.to_string()))
}

fn said(answer: Result<Value, (StatusCode, String)>) -> Response {
    match answer {
        Ok(value) => ok(value),
        Err((code, why)) => (code, Json(json!({ "success": false, "error": why }))).into_response(),
    }
}

use axum::response::IntoResponse;

/// The console users with saves, and which firmware the payload found.
pub async fn users(state: Shared, Path(id): Path<i64>) -> Response {
    let firmware = talk(&state, id, mounter::firmware).await;
    let users = talk(&state, id, mounter::users).await;
    said(match (firmware, users) {
        (Ok(firmware), Ok(users)) => Ok(json!({
            "success": true,
            "firmware": firmware,
            "users": users,
        })),
        (Err(e), _) | (_, Err(e)) => Err(e),
    })
}

fn user_of(query: &HashMap<String, String>) -> Result<String, (StatusCode, String)> {
    query
        .get("user")
        .map(String::as_str)
        .filter(|user| rules::is_user(user))
        .map(str::to_ascii_lowercase)
        .ok_or((StatusCode::BAD_REQUEST, "user required".to_string()))
}

fn title_of(value: Option<&str>) -> Result<String, (StatusCode, String)> {
    value
        .filter(|title| rules::is_title_id(title))
        .map(str::to_string)
        .ok_or((
            StatusCode::BAD_REQUEST,
            "a title id like CUSA12345 or PPSA12345 is required".to_string(),
        ))
}

fn dir_of(value: Option<&str>) -> Result<String, (StatusCode, String)> {
    value
        .filter(|dir| rules::is_save_dir(dir))
        .map(str::to_string)
        .ok_or((
            StatusCode::BAD_REQUEST,
            "a save name of letters, digits, - _ . (up to 31) is required".to_string(),
        ))
}

/// The title ids one user has saves for.
pub async fn titles(
    state: Shared,
    Path(id): Path<i64>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match user_of(&query) {
        Ok(user) => user,
        Err(e) => return said(Err(e)),
    };
    said(
        talk(&state, id, move |c| mounter::titles(c, &user))
            .await
            .map(|titles| json!({ "success": true, "titles": titles })),
    )
}

/// The saves of one title.
pub async fn saves(
    state: Shared,
    Path(id): Path<i64>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let (user, title) = match (user_of(&query), title_of(query.get("title").map(String::as_str))) {
        (Ok(user), Ok(title)) => (user, title),
        (Err(e), _) | (_, Err(e)) => return said(Err(e)),
    };
    said(
        talk(&state, id, move |c| mounter::saves(c, &user, &title))
            .await
            .map(|saves| json!({ "success": true, "saves": saves })),
    )
}

/// What is mounted on this console, and whether the payload is running.
pub async fn state_of(state: Shared, Path(id): Path<i64>) -> Response {
    let (ip, _) = match console_of(&state, id) {
        Ok(console) => console,
        // Which payload is configured does not change whether one is running.
        Err((code, why)) if code != StatusCode::CONFLICT => return said(Err((code, why))),
        Err(_) => (
            state
                .db
                .profile(id)
                .ok()
                .flatten()
                .and_then(|p| p.get("ip_address").and_then(Value::as_str).map(str::to_string))
                .unwrap_or_default(),
            String::new(),
        ),
    };
    let probe_ip = ip.clone();
    let running = tokio::task::spawn_blocking(move || {
        p5_console::probe::port_open(&probe_ip, rules::PORT, Duration::from_millis(1200))
    })
    .await
    .unwrap_or(false);
    let mounted = state
        .mounted
        .lock()
        .ok()
        .and_then(|mounted| mounted.get(&ip).cloned());
    ok(json!({ "success": true, "running": running, "mounted": mounted }))
}

/// Mounts one save read/write. One at a time per console: the payload copies
/// it back when it is unmounted.
pub async fn mount(state: Shared, Path(id): Path<i64>, Json(body): Json<Value>) -> Response {
    let text = |key: &str| body.get(key).and_then(Value::as_str);
    let (user, title, dir) = match (
        text("user")
            .filter(|user| rules::is_user(user))
            .map(str::to_ascii_lowercase)
            .ok_or((StatusCode::BAD_REQUEST, "user required".to_string())),
        title_of(text("title")),
        dir_of(text("dir")),
    ) {
        (Ok(user), Ok(title), Ok(dir)) => (user, title, dir),
        (Err(e), _, _) | (_, Err(e), _) | (_, _, Err(e)) => return said(Err(e)),
    };
    let (ip, _) = match console_of(&state, id) {
        Ok(console) => console,
        Err(e) => return said(Err(e)),
    };
    let (for_mount, title_for_mount, dir_for_mount) = (user.clone(), title.clone(), dir.clone());
    let mounted = talk(&state, id, move |c| {
        mounter::mount(c, &for_mount, &title_for_mount, &dir_for_mount)
    })
    .await;
    match mounted {
        Ok(point) => {
            if let Ok(mut open) = state.mounted.lock() {
                open.insert(
                    ip,
                    json!({ "user": user, "title": title, "dir": dir, "mountPoint": point }),
                );
            }
            state.log("info", format!("Mounted {title}/{dir} at {point}"));
            ok(json!({ "success": true, "mountPoint": point }))
        }
        Err(e) => said(Err(e)),
    }
}

/// A new, empty save, left mounted. `blocks` are of 32 KiB.
pub async fn create(state: Shared, Path(id): Path<i64>, Json(body): Json<Value>) -> Response {
    let text = |key: &str| body.get(key).and_then(Value::as_str);
    let (user, title, dir) = match (
        text("user")
            .filter(|user| rules::is_user(user))
            .map(str::to_ascii_lowercase)
            .ok_or((StatusCode::BAD_REQUEST, "user required".to_string())),
        title_of(text("title")),
        dir_of(text("dir")),
    ) {
        (Ok(user), Ok(title), Ok(dir)) => (user, title, dir),
        (Err(e), _, _) | (_, Err(e), _) | (_, _, Err(e)) => return said(Err(e)),
    };
    // 32 KiB each, and the console will not take a save of nothing.
    let blocks = body
        .get("blocks")
        .and_then(Value::as_u64)
        .unwrap_or(96)
        .clamp(96, 32_768);
    let (ip, _) = match console_of(&state, id) {
        Ok(console) => console,
        Err(e) => return said(Err(e)),
    };
    let (for_create, title_for_create, dir_for_create) = (user.clone(), title.clone(), dir.clone());
    let made = talk(&state, id, move |c| {
        mounter::create(c, &for_create, &title_for_create, &dir_for_create, blocks)
    })
    .await;
    match made {
        Ok(point) => {
            if let Ok(mut open) = state.mounted.lock() {
                open.insert(
                    ip,
                    json!({ "user": user, "title": title, "dir": dir, "mountPoint": point }),
                );
            }
            state.log("info", format!("Created {title}/{dir} at {point}"));
            ok(json!({ "success": true, "mountPoint": point, "blocks": blocks }))
        }
        Err(e) => said(Err(e)),
    }
}

/// Unmounts whatever is mounted, which is when the console copies it back.
pub async fn unmount(state: Shared, Path(id): Path<i64>) -> Response {
    let (ip, _) = match console_of(&state, id) {
        Ok(console) => console,
        Err(e) => return said(Err(e)),
    };
    let answer = talk(&state, id, mounter::unmount).await;
    match answer {
        Ok(_) => {
            if let Ok(mut open) = state.mounted.lock() {
                open.remove(&ip);
            }
            ok(json!({ "success": true }))
        }
        Err(e) => said(Err(e)),
    }
}

/// Ends the payload on the console.
pub async fn stop(state: Shared, Path(id): Path<i64>) -> Response {
    let (ip, _) = match console_of(&state, id) {
        Ok(console) => console,
        Err(e) => return said(Err(e)),
    };
    if let Ok(mut open) = state.mounted.lock() {
        open.remove(&ip);
    }
    let stopped = tokio::task::spawn_blocking(move || mounter::stop(&ip))
        .await
        .unwrap_or(false);
    ok(json!({ "success": true, "stopped": stopped }))
}

// ── Off the console, onto this machine ─────────────────────────────────────
//
// A save is mounted, its files are copied over FTP, and it is unmounted -
// which is also when the console writes back anything that changed. The copy
// is kept under the user's own data folder, by title and with a timestamp, so
// a second backup never overwrites the first.

/// Where a backup of one save goes.
fn backup_folder(state: &State, title: &str, dir: &str) -> Option<std::path::PathBuf> {
    let stamp = p5_domain::bundle::now_iso8601()
        .replace([':', 'T'], "-")
        .trim_end_matches('Z')
        .to_string();
    Some(
        state
            .user_data_dir
            .clone()?
            .join("saves")
            .join(title)
            .join(format!("{dir}_{stamp}")),
    )
}

/// The one FTP connection a save is copied over.
fn ftp_of(state: &State, ip: &str) -> (u16, p5_console::ftp::Login) {
    crate::handlers::files::connection(state, ip)
}

/// Copies one save to this machine: mount, download, unmount. The unmount
/// happens whatever went wrong in between, because a save left mounted is a
/// save the console cannot use.
async fn back_up_one(
    state: &std::sync::Arc<State>,
    id: i64,
    ip: &str,
    user: &str,
    title: &str,
    dir: &str,
) -> Result<(std::path::PathBuf, u64, u64), (StatusCode, String)> {
    let folder = backup_folder(state, title, dir).ok_or((
        StatusCode::NOT_IMPLEMENTED,
        "This build has nowhere to keep a backup".to_string(),
    ))?;
    let (for_mount, title_for_mount, dir_for_mount) = (user.to_string(), title.to_string(), dir.to_string());
    let point = talk(state, id, move |c| {
        mounter::mount(c, &for_mount, &title_for_mount, &dir_for_mount)
    })
    .await?;

    let (port, login) = ftp_of(state, ip);
    let (fetch_ip, from, into) = (ip.to_string(), point.clone(), folder.clone());
    let copied = tokio::task::spawn_blocking(move || {
        p5_console::ftp::download_tree(&fetch_ip, port, &login, &from, &into, &|_, _| {})
    })
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    // Unmounted either way: the console cannot use a save left mounted.
    let unmounted = talk(state, id, mounter::unmount).await;
    let (files, bytes) = copied.map_err(|e| (StatusCode::BAD_GATEWAY, format!("{title}/{dir}: {e}")))?;
    unmounted?;
    Ok((folder, files, bytes))
}

/// One save, to this machine.
pub async fn backup(state: Shared, Json(body): Json<Value>) -> Response {
    let text = |key: &str| body.get(key).and_then(Value::as_str);
    let id = body
        .get("pid")
        .and_then(|pid| {
            pid.as_i64()
                .or_else(|| pid.as_str().and_then(|text| text.parse().ok()))
        })
        .unwrap_or(0);
    let (user, title, dir) = match (
        text("user")
            .filter(|user| rules::is_user(user))
            .map(str::to_ascii_lowercase)
            .ok_or((StatusCode::BAD_REQUEST, "user required".to_string())),
        title_of(text("title")),
        dir_of(text("dir")),
    ) {
        (Ok(user), Ok(title), Ok(dir)) => (user, title, dir),
        (Err(e), _, _) | (_, Err(e), _) | (_, _, Err(e)) => return said(Err(e)),
    };
    let (ip, _) = match console_of(&state, id) {
        Ok(console) => console,
        Err(e) => return said(Err(e)),
    };
    match back_up_one(&state, id, &ip, &user, &title, &dir).await {
        Ok((folder, files, bytes)) => {
            state.log(
                "info",
                format!("Backed up {title}/{dir}: {files} file(s) to {}", folder.display()),
            );
            ok(json!({
                "success": true,
                "folder": folder.to_string_lossy(),
                "files": files,
                "bytes": bytes,
            }))
        }
        Err(e) => said(Err(e)),
    }
}

/// Every save one user has, or every save of one game. A save that cannot be
/// copied is said and skipped: one bad save should not cost the rest.
pub async fn backup_all(state: Shared, Path(id): Path<i64>, Json(body): Json<Value>) -> Response {
    let user = match body
        .get("user")
        .and_then(Value::as_str)
        .filter(|user| rules::is_user(user))
        .map(str::to_ascii_lowercase)
        .ok_or((StatusCode::BAD_REQUEST, "user required".to_string()))
    {
        Ok(user) => user,
        Err(e) => return said(Err(e)),
    };
    let only = match body.get("title").and_then(Value::as_str) {
        Some(title) => match title_of(Some(title)) {
            Ok(title) => Some(title),
            Err(e) => return said(Err(e)),
        },
        None => None,
    };
    let (ip, _) = match console_of(&state, id) {
        Ok(console) => console,
        Err(e) => return said(Err(e)),
    };

    let titles = match only {
        Some(title) => vec![title],
        None => {
            let for_titles = user.clone();
            match talk(&state, id, move |c| mounter::titles(c, &for_titles)).await {
                Ok(titles) => titles,
                Err(e) => return said(Err(e)),
            }
        }
    };
    let job = state.jobs.add_running(
        "save",
        &format!(
            "{} off {ip}",
            if titles.len() == 1 {
                titles[0].clone()
            } else {
                "every save".to_string()
            }
        ),
        json!({ "ip": ip, "titles": titles.len() }),
    );
    let mut saves = 0_u64;
    let mut done = 0_u64;
    let mut files = 0_u64;
    let mut failed: Vec<String> = Vec::new();
    for title in titles {
        state.jobs.with(|queue| {
            if let Some(job) = queue.get_mut(&job) {
                job.stage = Some(title.clone());
            }
        });
        let (for_saves, title_for_saves) = (user.clone(), title.clone());
        let listed = match talk(&state, id, move |c| {
            mounter::saves(c, &for_saves, &title_for_saves)
        })
        .await
        {
            Ok(listed) => listed,
            Err((_, why)) => {
                failed.push(format!("{title}: {why}"));
                continue;
            }
        };
        saves += listed.len() as u64;
        for save in listed {
            let Some(dir) = save.get("dir").and_then(Value::as_str) else {
                continue;
            };
            match back_up_one(&state, id, &ip, &user, &title, dir).await {
                Ok((_, copied, _)) => {
                    files += copied;
                    done += 1;
                }
                Err((_, why)) => {
                    failed.push(why);
                    // Whatever happened, leave nothing mounted for the next.
                    let _ = talk(&state, id, mounter::unmount).await;
                }
            }
        }
    }
    state.jobs.finish(
        &job,
        if done > 0 || failed.is_empty() {
            Ok(())
        } else {
            Err(failed.join("; "))
        },
    );
    state.log("info", format!("Backed up {done} of {saves} save(s) from {ip}"));
    ok(json!({
        "success": true,
        "saves": saves,
        "backedUp": done,
        "files": files,
        "failed": failed,
    }))
}

/// The backups on this machine, newest first - also what a copy into a save
/// is filled from.
pub async fn backups(state: Shared) -> Response {
    let Some(folder) = state.user_data_dir.clone().map(|dir| dir.join("saves")) else {
        return said(Err((
            StatusCode::NOT_IMPLEMENTED,
            "This build has nowhere to keep a backup".to_string(),
        )));
    };
    let mut out = Vec::new();
    for title in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
        if !title.path().is_dir() {
            continue;
        }
        let title_name = title.file_name().to_string_lossy().to_string();
        for save in std::fs::read_dir(title.path()).into_iter().flatten().flatten() {
            if !save.path().is_dir() {
                continue;
            }
            out.push(json!({
                "title": title_name,
                "name": save.file_name().to_string_lossy(),
                "folder": save.path().to_string_lossy(),
                "modified": save
                    .metadata()
                    .ok()
                    .and_then(|meta| meta.modified().ok())
                    .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|since| p5_domain::bundle::iso8601_of_unix(since.as_secs() as i64)),
            }));
        }
    }
    out.sort_by(|a, b| {
        b.get("modified")
            .and_then(Value::as_str)
            .cmp(&a.get("modified").and_then(Value::as_str))
    });
    ok(json!({
        "success": true,
        "folder": folder.to_string_lossy(),
        "backups": out,
    }))
}

/// A folder on a console, for picking the decrypted PS4 save by hand.
pub async fn ftp_list(
    state: Shared,
    Path(id): Path<i64>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let profile = match state.db.profile(id) {
        Ok(Some(profile)) => profile,
        Ok(None) => return said(Err((StatusCode::NOT_FOUND, "no such console profile".into()))),
        Err(e) => return said(Err((StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))),
    };
    let ip = profile
        .get("ip_address")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let path = query.get("path").cloned().unwrap_or_else(|| "/".into());
    if !path.starts_with('/') || path.contains("..") {
        return said(Err((StatusCode::BAD_REQUEST, "bad path".into())));
    }
    let (port, login) = ftp_of(&state, &ip);
    let listed = tokio::task::spawn_blocking(move || p5_console::ftp::browse(&ip, port, &login, &path)).await;
    match listed {
        Ok(Ok(answer)) => ok(json!({
            "success": true,
            "path": answer.get("path"),
            // The Saves screen calls them entries, with `dir` for a folder.
            "entries": answer
                .get("files")
                .and_then(Value::as_array)
                .map(|files| {
                    files
                        .iter()
                        .map(|file| json!({
                            "name": file.get("name"),
                            "dir": file.get("isDir"),
                            "size": file.get("size"),
                        }))
                        .collect::<Vec<Value>>()
                })
                .unwrap_or_default(),
        })),
        Ok(Err(e)) => said(Err((StatusCode::BAD_GATEWAY, e.to_string()))),
        Err(e) => said(Err((StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))),
    }
}

// ── Filling a save from a decrypted one ───────────────────────────────────
//
// A PS5 save is mounted - or created first, when a size is given - the files
// of a decrypted save go in, and it is unmounted, which writes it back. Both
// sides are copied to this machine first, always: a PS4 export because it is
// the only decrypted copy there is, and the PS5 save because the files going
// in replace it.

/// A save the console made already holds its own `sce_sys`: the `param.sfo`
/// and keystone in it belong to this console and this account, and another
/// console's would put the wrong ones there. A save this app had to create is
/// empty, so it takes the source's - which then has to be signed.
const SKIP_TOP: &[&str] = &["sce_sys"];

/// Where the decrypted save is coming from.
enum From {
    /// A backup on this machine, out of the folder this app keeps.
    Here(std::path::PathBuf),
    /// A folder on another console, over its own FTP server.
    Console { id: i64, remote: String },
}

/// Fills a PS5 save from a decrypted one.
pub async fn transfer(state: Shared, Json(body): Json<Value>) -> Response {
    let text = |key: &str| body.get(key).and_then(Value::as_str);
    let number = |key: &str| {
        body.get(key).and_then(|value| {
            value
                .as_i64()
                .or_else(|| value.as_str().and_then(|text| text.parse().ok()))
        })
    };
    let (user, title, dir) = match (
        text("user")
            .filter(|user| rules::is_user(user))
            .map(str::to_ascii_lowercase)
            .ok_or((StatusCode::BAD_REQUEST, "user required".to_string())),
        title_of(text("title")),
        dir_of(text("dir")),
    ) {
        (Ok(user), Ok(title), Ok(dir)) => (user, title, dir),
        (Err(e), _, _) | (_, Err(e), _) | (_, _, Err(e)) => return said(Err(e)),
    };
    let target = number("toPid").unwrap_or(0);
    let (ip, _) = match console_of(&state, target) {
        Ok(console) => console,
        Err(e) => return said(Err(e)),
    };

    // Where it comes from. A folder on this machine has to be one of the
    // backups this app made: the transfer reads it and sends it to a console.
    let source = match (number("fromPid"), text("fromFolder")) {
        (Some(id), _) => {
            let remote = text("fromPath").unwrap_or_default().to_string();
            if !remote.starts_with('/') || remote.contains("..") {
                return said(Err((
                    StatusCode::BAD_REQUEST,
                    "pick the folder of the decrypted save".to_string(),
                )));
            }
            From::Console { id, remote }
        }
        (None, Some(folder)) => match one_backup(&state, folder) {
            Ok(folder) => From::Here(folder),
            Err(e) => return said(Err(e)),
        },
        (None, None) => {
            // The PS4's own save: its payload mounts it decrypted, and the
            // folder it mounts at is then the source.
            let Some(from) = body.get("fromSave").filter(|from| from.is_object()) else {
                return said(Err((
                    StatusCode::BAD_REQUEST,
                    "pick a backup on this machine, the folder of a decrypted save on a console, or the PS4's own save".to_string(),
                )));
            };
            let id = from
                .get("pid")
                .and_then(|pid| {
                    pid.as_i64()
                        .or_else(|| pid.as_str().and_then(|text| text.parse().ok()))
                })
                .unwrap_or(0);
            let text = |key: &str| from.get(key).and_then(Value::as_str).unwrap_or_default();
            // Every name the payload builds a path from, checked here first.
            if !p5_domain::ps4_save::is_user(text("user")) {
                return said(Err((
                    StatusCode::BAD_REQUEST,
                    "pick the PS4 user the save belongs to".to_string(),
                )));
            }
            let (ps4_title, ps4_dir) = match (title_of(Some(text("title"))), dir_of(Some(text("dir")))) {
                (Ok(title), Ok(dir)) => (title, dir),
                (Err(e), _) | (_, Err(e)) => return said(Err(e)),
            };
            let command =
                p5_domain::ps4_save::mount_command(&text("user").to_lowercase(), &ps4_title, &ps4_dir);
            let point = match run_ps4_payload(&state, id, &command, Duration::from_secs(120)).await {
                Ok((Some(point), _)) => point,
                Ok((None, _)) => {
                    return said(Err((
                        StatusCode::BAD_GATEWAY,
                        "the PS4 payload mounted nothing".to_string(),
                    )))
                }
                Err(e) => return said(Err(e)),
            };
            From::Console { id, remote: point }
        }
    };
    // A save of this size is created first; without one, an existing save is
    // filled. 32 KiB blocks, as the console counts them.
    let create_mb = body
        .get("create")
        .and_then(|create| create.get("sizeMb"))
        .and_then(|size| size.as_u64())
        .map(|size| size.clamp(1, 8192));

    // One job around the work itself (not the checks above, which answer at
    // once): a save copy takes minutes, and Tasks is where it is watched.
    let _awake = crate::keepawake::hold_all(&state, &[&ip]).await;
    let job = state.jobs.add_running(
        "save",
        &format!("{title} save into {ip}"),
        json!({ "ip": ip, "title": title, "dir": dir }),
    );
    let filled = fill(&state, target, &ip, &user, &title, &dir, source, create_mb).await;
    state
        .jobs
        .finish(&job, filled.as_ref().map(|_| ()).map_err(|(_, why)| why.clone()));
    match filled {
        Ok(answer) => ok(answer),
        Err(e) => said(Err(e)),
    }
}

#[allow(clippy::too_many_arguments)]
async fn fill(
    state: &std::sync::Arc<State>,
    target: i64,
    ip: &str,
    user: &str,
    title: &str,
    dir: &str,
    source: From,
    create_mb: Option<u64>,
) -> Result<Value, (StatusCode, String)> {
    let (port, login) = ftp_of(state, ip);
    let bad = |code: StatusCode, why: String| (code, why);

    // 1. The decrypted save, here. A folder on another console is copied
    //    into this app's own backups: it is the only decrypted copy of it.
    let (local, from_console) = match source {
        From::Here(folder) => (folder, None),
        From::Console { id, remote } => {
            let (from_ip, _) = console_of(state, id)?;
            let folder = backup_folder(state, title, &format!("{dir}-from-ps4")).ok_or_else(|| {
                bad(
                    StatusCode::NOT_IMPLEMENTED,
                    "This build has nowhere to keep the decrypted copy".to_string(),
                )
            })?;
            let (source_port, source_login) = ftp_of(state, &from_ip);
            let (fetch_ip, path, into) = (from_ip.clone(), remote.clone(), folder.clone());
            let copied = tokio::task::spawn_blocking(move || {
                p5_console::ftp::download_tree(
                    &fetch_ip,
                    source_port,
                    &source_login,
                    &path,
                    &into,
                    &|_, _| {},
                )
            })
            .await
            .map_err(|e| bad(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
            .map_err(|e| bad(StatusCode::BAD_GATEWAY, e.to_string()))?;
            if copied.0 == 0 {
                return Err(bad(
                    StatusCode::BAD_REQUEST,
                    format!("{remote} has no files - is it the folder of the decrypted save?"),
                ));
            }
            (folder, Some(from_ip))
        }
    };

    // 2. What this console signs its own saves with, when the save is being
    //    created: a created save has no metadata of its own, so it takes the
    //    source's, and that has to look like this console's.
    let donor = match create_mb {
        None => None,
        Some(_) => donor_sfo(state, target, user, title).await,
    };

    // 3. The save itself: created, or mounted and copied away first.
    let (for_mount, title_for_mount, dir_for_mount) = (user.to_string(), title.to_string(), dir.to_string());
    let point = match create_mb {
        Some(size) => {
            let blocks = (size * 1024 * 1024).div_ceil(p5_domain::sfo::BLOCK);
            talk(state, target, move |c| {
                mounter::create(c, &for_mount, &title_for_mount, &dir_for_mount, blocks)
            })
            .await?
        }
        None => {
            talk(state, target, move |c| {
                mounter::mount(c, &for_mount, &title_for_mount, &dir_for_mount)
            })
            .await?
        }
    };

    let outcome = fill_mounted(
        state,
        ip,
        port,
        &login,
        &point,
        &local,
        title,
        create_mb.is_some(),
        donor,
    )
    .await;
    // Unmounted either way: that is when the console writes the save back,
    // and a save left mounted is one it cannot use.
    let unmounted = talk(state, target, mounter::unmount).await;
    let (sent, replaced, signed) = outcome?;
    unmounted?;

    // 4. A PS4 save the console does not have in its index is invisible to
    //    it, however complete the files are.
    let listed = if title.to_ascii_uppercase().starts_with("CUSA") {
        register(state, ip, port, &login, user, title, dir, &local).await
    } else {
        None
    };
    state.log(
        "info",
        format!("save {title}/{dir} on {ip} filled with {sent} file(s)"),
    );
    Ok(json!({
        "success": true,
        "files": sent,
        "signed": signed,
        "ps4Backup": from_console.map(|_| local.to_string_lossy().to_string()),
        "ps5Backup": replaced,
        "listed": listed,
    }))
}

/// The files into the mounted save, and the metadata signed when it needs to
/// be. Answers how many files went in, where what they replaced was kept,
/// and whether the metadata was signed.
#[allow(clippy::too_many_arguments)]
async fn fill_mounted(
    state: &std::sync::Arc<State>,
    ip: &str,
    port: u16,
    login: &p5_console::ftp::Login,
    point: &str,
    local: &std::path::Path,
    title: &str,
    created: bool,
    donor: Option<Vec<u8>>,
) -> Result<(u64, Option<String>, bool), (StatusCode, String)> {
    // Never overwrite a save without a copy of what was in it.
    let mut replaced = None;
    if !created {
        if let Some(folder) = backup_folder(state, title, "replaced") {
            let (fetch_ip, from, into) = (ip.to_string(), point.to_string(), folder.clone());
            let (copy_port, copy_login) = (port, login.clone());
            let saved = tokio::task::spawn_blocking(move || {
                p5_console::ftp::download_tree(&fetch_ip, copy_port, &copy_login, &from, &into, &|_, _| {})
            })
            .await
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
            saved.map_err(|e| {
                (
                    StatusCode::BAD_GATEWAY,
                    format!("the save it would replace could not be copied first: {e}"),
                )
            })?;
            replaced = Some(folder.to_string_lossy().to_string());
        }
    }

    // A created save takes the source's metadata; one the console made keeps
    // its own.
    let skip: &[&str] = if created { &[] } else { SKIP_TOP };
    let (send_ip, send_port, send_login) = (ip.to_string(), port, login.clone());
    let (from, into, skipped) = (
        local.to_path_buf(),
        point.to_string(),
        skip.iter().map(|name| (*name).to_string()).collect::<Vec<_>>(),
    );
    let sent = tokio::task::spawn_blocking(move || {
        let skip: Vec<&str> = skipped.iter().map(String::as_str).collect();
        p5_console::ftp::upload_tree(&send_ip, send_port, &send_login, &from, &into, &skip, &|_| {})
    })
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map_err(|e| (StatusCode::BAD_GATEWAY, e.to_string()))?;

    // The source's metadata, made to look like this console's.
    let mut signed = false;
    let sfo_file = local.join("sce_sys").join("param.sfo");
    if let (Some(donor), Ok(sfo)) = (donor, std::fs::read(&sfo_file)) {
        match p5_domain::sfo::resign(&sfo, &donor, title) {
            Ok(bytes) => {
                let (put_ip, put_port, put_login) = (ip.to_string(), port, login.clone());
                let folder = format!("{point}/sce_sys");
                let written = tokio::task::spawn_blocking(move || {
                    p5_console::ftp::put_bytes(&put_ip, put_port, &put_login, &bytes, &folder, "param.sfo")
                })
                .await
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
                signed = written.is_ok();
            }
            Err(e) => tracing::warn!("the save's metadata could not be signed: {e}"),
        }
    }
    Ok((sent, replaced, signed))
}

/// A `param.sfo` this console wrote itself, to sign another save against. The
/// first save of the same title, then any save of this user.
async fn donor_sfo(state: &std::sync::Arc<State>, id: i64, user: &str, title: &str) -> Option<Vec<u8>> {
    let (for_saves, title_for_saves) = (user.to_string(), title.to_string());
    let listed = talk(state, id, move |c| {
        mounter::saves(c, &for_saves, &title_for_saves)
    })
    .await
    .ok()?;
    let dir = listed
        .iter()
        .filter_map(|save| save.get("dir").and_then(Value::as_str))
        .next()?
        .to_string();
    let (for_mount, title_for_mount, dir_for_mount) = (user.to_string(), title.to_string(), dir.clone());
    let point = talk(state, id, move |c| {
        mounter::mount(c, &for_mount, &title_for_mount, &dir_for_mount)
    })
    .await
    .ok()?;
    let read = talk(state, id, move |c| {
        mounter::read_file(c, &format!("{point}/sce_sys/param.sfo"))
    })
    .await
    .ok();
    let _ = talk(state, id, mounter::unmount).await;
    read.filter(|bytes| p5_domain::sfo::has_console_identity(bytes))
}

/// Puts the save in the console's own index, which is what makes it visible.
#[allow(clippy::too_many_arguments)]
async fn register(
    state: &std::sync::Arc<State>,
    ip: &str,
    port: u16,
    login: &p5_console::ftp::Login,
    user: &str,
    title: &str,
    dir: &str,
    local: &std::path::Path,
) -> Option<String> {
    let folder = state.data_dir.clone()?.join("save-index");
    std::fs::create_dir_all(&folder).ok()?;
    let file = folder.join(format!("savedata-{}.db", std::process::id()));
    let remote = p5_domain::sfo::index_path(user);

    let (fetch_ip, fetch_login, path) = (ip.to_string(), login.clone(), remote.clone());
    let index = tokio::task::spawn_blocking(move || {
        // The index is a few hundred kilobytes.
        p5_console::ftp::download(&fetch_ip, port, &fetch_login, &path, 64 * 1024 * 1024)
    })
    .await
    .ok()?
    .ok()?;
    std::fs::write(&file, &index).ok()?;

    let sfo = std::fs::read(local.join("sce_sys").join("param.sfo"))
        .map(|bytes| p5_domain::sfo::values(&bytes))
        .unwrap_or_default();
    let used = folder_size(local);
    let user_id = p5_store::ps4_save_index::existing_user(&file)
        .or_else(|| i64::from_str_radix(user, 16).ok())
        .unwrap_or(0);
    let row = p5_domain::sfo::save_row(
        title,
        dir,
        used,
        used,
        &sfo,
        user_id,
        &p5_domain::sfo::console_time(),
    );
    let written = p5_store::ps4_save_index::write_row(&file, &row).ok()?;

    let bytes = std::fs::read(&file).ok()?;
    let (put_ip, put_login) = (ip.to_string(), login.clone());
    let folder_of = remote.rsplit_once('/').map(|(head, _)| head.to_string())?;
    let name = remote.rsplit('/').next()?.to_string();
    let put = tokio::task::spawn_blocking(move || {
        p5_console::ftp::put_bytes(&put_ip, port, &put_login, &bytes, &folder_of, &name)
    })
    .await
    .ok()?;
    let _ = std::fs::remove_file(&file);
    put.ok()?;
    written
        .get("main_title")
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// How much a folder holds, which is what the index records as used.
fn folder_size(folder: &std::path::Path) -> u64 {
    let mut total = 0;
    let mut todo = vec![folder.to_path_buf()];
    while let Some(dir) = todo.pop() {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            match entry.metadata() {
                Ok(meta) if meta.is_dir() => todo.push(entry.path()),
                Ok(meta) => total += meta.len(),
                Err(_) => {}
            }
        }
    }
    total
}

// ── The PS4's own save ────────────────────────────────────────────────────

/// The saves a PS4 holds, straight off its drive. Only the names are read:
/// both the image and its sealed key are encrypted, and the payload below is
/// what decrypts them.
pub async fn ps4_saves(state: Shared, Path(id): Path<i64>) -> Response {
    let profile = match state.db.profile(id) {
        Ok(Some(profile)) => profile,
        Ok(None) => return said(Err((StatusCode::NOT_FOUND, "no such console profile".into()))),
        Err(e) => return said(Err((StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))),
    };
    let ip = profile
        .get("ip_address")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let (port, login) = ftp_of(&state, &ip);
    let listed = tokio::task::spawn_blocking(move || list_ps4_saves(&ip, port, &login)).await;
    match listed {
        Ok(Ok(saves)) => ok(json!({ "success": true, "saves": saves })),
        Ok(Err(e)) => said(Err((StatusCode::BAD_GATEWAY, e.to_string()))),
        Err(e) => said(Err((StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))),
    }
}

/// Walks `/user/home/<user>/savedata/<title>/` for the save images. A folder
/// that is not there is a console with no saves for that user, not a failure.
fn list_ps4_saves(ip: &str, port: u16, login: &p5_console::ftp::Login) -> anyhow::Result<Vec<Value>> {
    let mut out = Vec::new();
    let folders = |path: &str| -> Vec<(String, bool, u64, u64)> {
        p5_console::ftp::browse(ip, port, login, path)
            .ok()
            .and_then(|answer| answer.get("files").and_then(Value::as_array).cloned())
            .unwrap_or_default()
            .iter()
            .map(|file| {
                (
                    file.get("name")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    file.get("isDir").and_then(Value::as_bool).unwrap_or(false),
                    file.get("size").and_then(Value::as_u64).unwrap_or(0),
                    file.get("mtime").and_then(Value::as_u64).unwrap_or(0),
                )
            })
            .collect()
    };
    // A console that refuses the connection is not a console without saves:
    // `folders` swallows the error, so the top of the tree is read for real.
    p5_console::ftp::browse(ip, port, login, "/user/home")
        .map_err(|e| anyhow::anyhow!("could not read /user/home on {ip} over FTP: {e}"))?;
    for (user, is_dir, _, _) in folders("/user/home") {
        if !is_dir || !p5_domain::ps4_save::is_user(&user) {
            continue;
        }
        for (title, is_dir, _, _) in folders(&format!("/user/home/{user}/savedata")) {
            if !is_dir || !p5_domain::save_mounter::is_title_id(&title.to_uppercase()) {
                continue;
            }
            for (file, _, size, mtime) in folders(&format!("/user/home/{user}/savedata/{title}")) {
                let modified = (mtime > 0).then_some((mtime / 1000) as i64);
                if let Some(save) = p5_domain::ps4_save::save_of(&user, &title, &file, size, modified) {
                    out.push(save);
                }
            }
        }
    }
    Ok(out)
}

/// Mounts one of the PS4's own saves, decrypted, and answers where. The
/// payload reads its command from a file on the console and says what it did
/// in a log beside it, because GoldHEN's BinLoader closes its socket without
/// a word.
pub async fn ps4_mount(state: Shared, Path(id): Path<i64>, Json(body): Json<Value>) -> Response {
    let text = |key: &str| body.get(key).and_then(Value::as_str);
    let (user, title, dir) = match (
        text("user")
            .filter(|user| p5_domain::ps4_save::is_user(user))
            .map(str::to_ascii_lowercase)
            .ok_or((
                StatusCode::BAD_REQUEST,
                "pick the PS4 user the save belongs to".to_string(),
            )),
        title_of(text("title")),
        dir_of(text("dir")),
    ) {
        (Ok(user), Ok(title), Ok(dir)) => (user, title, dir),
        (Err(e), _, _) | (_, Err(e), _) | (_, _, Err(e)) => return said(Err(e)),
    };
    let command = p5_domain::ps4_save::mount_command(&user, &title, &dir);
    said(
        run_ps4_payload(&state, id, &command, Duration::from_secs(120))
            .await
            .map(|answer| json!({ "success": true, "mountPoint": answer.0, "log": answer.1 })),
    )
}

/// Unmounts whatever that payload mounted.
pub async fn ps4_unmount(state: Shared, Path(id): Path<i64>) -> Response {
    said(
        run_ps4_payload(
            &state,
            id,
            p5_domain::ps4_save::UNMOUNT_COMMAND,
            Duration::from_secs(60),
        )
        .await
        .map(|answer| json!({ "success": true, "log": answer.1 })),
    )
}

/// Puts one command in front of the payload, sends it, and waits for its
/// answer in the log.
async fn run_ps4_payload(
    state: &State,
    id: i64,
    command: &str,
    timeout: Duration,
) -> Result<(Option<String>, Vec<String>), (StatusCode, String)> {
    use p5_domain::ps4_save as rules;

    let profile = state
        .db
        .profile(id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or((StatusCode::NOT_FOUND, "no such console profile".to_string()))?;
    if profile.get("console_type").and_then(Value::as_str) != Some("ps4") {
        return Err((
            StatusCode::BAD_REQUEST,
            "This is the PS4's own save payload - pick the PS4 profile".to_string(),
        ));
    }
    let ip = profile
        .get("ip_address")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let payload = state
        .payloads_dir
        .as_ref()
        .map(|dir| dir.join(rules::PAYLOAD))
        .filter(|file| file.is_file())
        .ok_or((
            StatusCode::CONFLICT,
            format!("{} is not in the payloads folder", rules::PAYLOAD),
        ))?;
    let (port, login) = ftp_of(state, &ip);

    // The old log goes first, so what is read next is this run's.
    let (clean_ip, clean_login) = (ip.clone(), login.clone());
    let _ = tokio::task::spawn_blocking(move || {
        p5_console::ftp::remove(&clean_ip, port, &clean_login, rules::LOG_FILE, false)
    })
    .await;

    let (put_ip, put_login, line) = (ip.clone(), login.clone(), command.to_string());
    let folder = rules::COMMAND_FILE
        .rsplit_once('/')
        .map(|(head, _)| head.to_string())
        .unwrap_or_else(|| "/".into());
    let name = rules::COMMAND_FILE
        .rsplit('/')
        .next()
        .unwrap_or(rules::COMMAND_FILE)
        .to_string();
    tokio::task::spawn_blocking(move || {
        p5_console::ftp::put_bytes(&put_ip, port, &put_login, line.as_bytes(), &folder, &name)
    })
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map_err(|e| {
        (
            StatusCode::BAD_GATEWAY,
            format!("the command could not be put on the console: {e}"),
        )
    })?;

    // GoldHEN's BinLoader, and the port older builds used.
    let (send_ip, bin) = (ip.clone(), payload.clone());
    tokio::task::spawn_blocking(move || {
        let bytes = std::fs::read(&bin)?;
        let mut last = None;
        for port in rules::BINLOADER_PORTS {
            match p5_console::probe::send_elf(&send_ip, *port, &bytes) {
                Ok(_) => return Ok(()),
                Err(e) => last = Some(e),
            }
        }
        Err(last.unwrap_or_else(|| anyhow::anyhow!("the payload could not be sent")))
    })
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map_err(|e| (StatusCode::BAD_GATEWAY, e.to_string()))?;

    // What it says comes back through the log.
    let deadline = std::time::Instant::now() + timeout;
    while std::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let (read_ip, read_login) = (ip.clone(), login.clone());
        let output = tokio::task::spawn_blocking(move || {
            p5_console::ftp::download(&read_ip, port, &read_login, rules::LOG_FILE, 1024 * 1024)
        })
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        let Ok(bytes) = output else { continue };
        let answer = rules::read_log(&String::from_utf8_lossy(&bytes));
        if let Some(why) = answer.error {
            return Err((StatusCode::BAD_GATEWAY, why));
        }
        if answer.answered() {
            return Ok((answer.mount_point, answer.log));
        }
    }
    Err((
        StatusCode::GATEWAY_TIMEOUT,
        "the PS4 save payload did not answer in time".to_string(),
    ))
}

/// A backup folder, checked to be one of the ones this app made: both the
/// transfer and the download take a path from the browser, and neither may
/// read anything outside `<USER_DATA_DIR>/saves`.
fn one_backup(state: &State, folder: &str) -> Result<std::path::PathBuf, (StatusCode, String)> {
    let Some(root) = state.user_data_dir.clone().map(|dir| dir.join("saves")) else {
        return Err((
            StatusCode::NOT_IMPLEMENTED,
            "This build keeps no backups".to_string(),
        ));
    };
    let folder = std::path::PathBuf::from(folder);
    folder
        .canonicalize()
        .ok()
        .zip(root.canonicalize().ok())
        .filter(|(folder, root)| folder.starts_with(root) && folder.is_dir())
        .map(|(folder, _)| folder)
        .ok_or((StatusCode::BAD_REQUEST, "pick a backup from the list".to_string()))
}

/// `GET /api/saves/backups/download?folder=` - one backup as a zip, for the
/// browser to save. The names in it are relative to the backup's own folder,
/// so unpacking it gives back the save as it was.
pub async fn backup_download(state: Shared, Query(query): Query<HashMap<String, String>>) -> Response {
    let folder = match one_backup(&state, query.get("folder").map(String::as_str).unwrap_or("")) {
        Ok(folder) => folder,
        Err(e) => return said(Err(e)),
    };
    let name = format!(
        "{}.zip",
        folder
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| "save".to_string())
    );
    let built = tokio::task::spawn_blocking(move || -> Result<Vec<u8>, String> {
        use std::io::Write;
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default();
        let mut todo = vec![folder.clone()];
        while let Some(dir) = todo.pop() {
            for entry in std::fs::read_dir(&dir).map_err(|e| e.to_string())?.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    todo.push(path);
                    continue;
                }
                let inside = path
                    .strip_prefix(&folder)
                    .map_err(|e| e.to_string())?
                    .to_string_lossy()
                    .replace('\\', "/");
                zip.start_file(inside, options).map_err(|e| e.to_string())?;
                zip.write_all(&std::fs::read(&path).map_err(|e| e.to_string())?)
                    .map_err(|e| e.to_string())?;
            }
        }
        Ok(zip.finish().map_err(|e| e.to_string())?.into_inner())
    })
    .await;
    use axum::response::IntoResponse;
    match built {
        Ok(Ok(bytes)) => (
            [
                (axum::http::header::CONTENT_TYPE, "application/zip"),
                (
                    axum::http::header::CONTENT_DISPOSITION,
                    &format!("attachment; filename=\"{name}\""),
                ),
            ],
            bytes,
        )
            .into_response(),
        Ok(Err(e)) => said(Err((StatusCode::INTERNAL_SERVER_ERROR, e))),
        Err(e) => said(Err((StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))),
    }
}

/// Every save this PS4 has (or one game's), decrypted onto this machine. The
/// console has no backup of its own: each save is mounted by the payload,
/// pulled off over FTP and unmounted again, one at a time, which is why this
/// is a job in the queue - the Tasks screen is where it is watched.
pub async fn ps4_backup_all(state: Shared, Path(id): Path<i64>, Json(body): Json<Value>) -> Response {
    let only = match body.get("title").and_then(Value::as_str) {
        Some(title) => match title_of(Some(title)) {
            Ok(title) => Some(title),
            Err(e) => return said(Err(e)),
        },
        None => None,
    };
    // The PS4's own address, straight off its profile: `console_of` is the
    // save mounter's PS5 lookup and refuses a PS4.
    let ip = match state.db.profile(id) {
        Ok(Some(profile)) => profile
            .get("ip_address")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        Ok(None) => return said(Err((StatusCode::NOT_FOUND, "no such console profile".into()))),
        Err(e) => return said(Err((StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))),
    };
    let (port, login) = ftp_of(&state, &ip);
    let (listing_ip, listing_login) = (ip.clone(), login.clone());
    let listed =
        match tokio::task::spawn_blocking(move || list_ps4_saves(&listing_ip, port, &listing_login)).await {
            Ok(Ok(saves)) => saves,
            Ok(Err(e)) => return said(Err((StatusCode::BAD_GATEWAY, e.to_string()))),
            Err(e) => return said(Err((StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))),
        };
    let wanted: Vec<Value> = listed
        .into_iter()
        .filter(|save| {
            only.as_deref()
                .is_none_or(|title| save.get("title").and_then(Value::as_str) == Some(title))
        })
        .collect();
    if wanted.is_empty() {
        return said(Err((
            StatusCode::NOT_FOUND,
            match &only {
                Some(title) => format!("{title} has no save on this PS4"),
                None => "this PS4 has no saves".to_string(),
            },
        )));
    }

    let job = state.jobs.add_running(
        "save",
        &match &only {
            Some(title) => format!("{title} save off {ip}"),
            None => format!("every save off {ip}"),
        },
        json!({ "ip": ip, "title": only, "saves": wanted.len() }),
    );
    let total = wanted.len();
    let mut done = 0_u64;
    let mut files = 0_u64;
    let mut failed: Vec<String> = Vec::new();
    for (index, save) in wanted.iter().enumerate() {
        let text = |key: &str| save.get(key).and_then(Value::as_str).unwrap_or_default();
        let (user, title, dir) = (text("user"), text("title"), text("dir"));
        state.jobs.with(|queue| {
            if let Some(job) = queue.get_mut(&job) {
                job.stage = Some(format!("{title}/{dir}"));
                job.progress = Some((index * 100 / total) as u8);
            }
        });
        let command = p5_domain::ps4_save::mount_command(user, title, dir);
        let mounted = run_ps4_payload(&state, id, &command, Duration::from_secs(120)).await;
        let point = match mounted {
            Ok((Some(point), _)) if !point.is_empty() => point,
            Ok((_, log)) => {
                failed.push(format!(
                    "{title}/{dir}: the payload mounted nothing ({})",
                    log.join(" ")
                ));
                continue;
            }
            Err((_, why)) => {
                failed.push(format!("{title}/{dir}: {why}"));
                continue;
            }
        };
        let folder = match backup_folder(&state, title, &format!("{dir}-from-ps4")) {
            Some(folder) => folder,
            None => {
                failed.push(format!("{title}/{dir}: this build has nowhere to keep it"));
                break;
            }
        };
        let (fetch_ip, fetch_login, from, into) = (ip.clone(), login.clone(), point.clone(), folder.clone());
        let copied = tokio::task::spawn_blocking(move || {
            p5_console::ftp::download_tree(&fetch_ip, port, &fetch_login, &from, &into, &|_, _| {})
                .map(|(files, _)| files)
        })
        .await;
        // Whatever happened, the save does not stay mounted: the next one
        // cannot be, and the console is left as it was found.
        let _ = run_ps4_payload(
            &state,
            id,
            p5_domain::ps4_save::UNMOUNT_COMMAND,
            Duration::from_secs(60),
        )
        .await;
        match copied {
            Ok(Ok(count)) if count > 0 => {
                files += count;
                done += 1;
            }
            Ok(Ok(_)) => failed.push(format!("{title}/{dir}: {point} held no files")),
            Ok(Err(e)) => failed.push(format!("{title}/{dir}: {e}")),
            Err(e) => failed.push(format!("{title}/{dir}: {e}")),
        }
    }
    state.jobs.finish(
        &job,
        if done > 0 || failed.is_empty() {
            Ok(())
        } else {
            Err(failed.join("; "))
        },
    );
    state.log(
        "info",
        format!("Backed up {done} of {total} PS4 save(s) from {ip}"),
    );
    ok(json!({
        "success": true,
        "saves": total,
        "backedUp": done,
        "files": files,
        "failed": failed,
    }))
}
