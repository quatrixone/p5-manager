//! The two-pane screen's drag and drop: copy or move a selection from one
//! side to the other. Every file becomes one job in the send queue, which is
//! what already knows how to carry a file between this machine, a console and
//! a Windows share - this works out which files those are.

use crate::reply::ok;
use crate::state::{Shared, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};

/// One file to carry: where it is, which folder it lands in, and its name.
struct Planned {
    from: String,
    dest_dir: String,
    name: String,
    size: u64,
}

fn text(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_string()
}

/// A path on a console or a share: absolute, forward slashes, no `..`.
fn clean_dir(path: &str) -> String {
    let joined = p5_domain::smb::clean_path(path);
    format!("/{joined}").trim_end_matches('/').to_string()
}

fn base_name(path: &str) -> String {
    path.trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .to_string()
}

/// Where one file of a folder lands: the folder's own name, then the path it
/// had inside it.
fn dest_for(base: &str, folder: &str, relative: &str) -> String {
    let inner = relative.rsplit_once('/').map(|(head, _)| head).unwrap_or("");
    let mut path = format!("{}/{folder}", base.trim_end_matches(['/', '\\']));
    if !inner.is_empty() {
        path.push('/');
        path.push_str(inner);
    }
    path
}

/// `POST /api/convert/transfer/queue`
pub async fn queue(state: Shared, Json(body): Json<Value>) -> Response {
    match enqueue(&state, &body).await {
        Ok(answer) => ok(answer),
        Err((code, body)) => (code, Json(body)).into_response(),
    }
}

/// What a refusal looks like, in the shape the web UI reads.
fn no(code: StatusCode, why: impl std::fmt::Display) -> (StatusCode, Value) {
    (code, json!({ "error": why.to_string() }))
}

/// The planning and the queueing: the route above answers with it, and the
/// Convert screen's folder import is the same thing with both ends filled in.
pub(crate) async fn enqueue(state: &State, body: &Value) -> Result<Value, (StatusCode, Value)> {
    let op = match body.get("op").and_then(Value::as_str).unwrap_or("copy") {
        kind @ ("copy" | "move") => kind.to_string(),
        _ => return Err(no(StatusCode::BAD_REQUEST, "op must be copy or move")),
    };
    let overwrite = body.get("overwrite").and_then(Value::as_bool).unwrap_or(false);
    let (source, destination) = (
        body.get("src").cloned().unwrap_or(Value::Null),
        body.get("dst").cloned().unwrap_or(Value::Null),
    );
    let (src_kind, dst_kind) = (text(&source, "kind"), text(&destination, "kind"));
    if !["local", "ftp", "smb"].contains(&src_kind.as_str()) {
        return Err(no(StatusCode::BAD_REQUEST, "src.kind must be local, ftp or smb"));
    }
    if !["local", "ftp"].contains(&dst_kind.as_str()) {
        return Err(no(
            StatusCode::BAD_REQUEST,
            "Destination must be the server disk or a console - remote sources are read-only",
        ));
    }
    let (src_ip, dst_ip) = (text(&source, "ip"), text(&destination, "ip"));
    if src_kind == "ftp" && src_ip.parse::<std::net::IpAddr>().is_err() {
        return Err(no(StatusCode::BAD_REQUEST, "src.ip must be a valid IP address"));
    }
    if dst_kind == "ftp" && dst_ip.parse::<std::net::IpAddr>().is_err() {
        return Err(no(StatusCode::BAD_REQUEST, "dst.ip must be a valid IP address"));
    }
    let dest_path = text(&destination, "path");
    if dest_path.is_empty() {
        return Err(no(StatusCode::BAD_REQUEST, "dst.path required"));
    }
    let dest_base = if dst_kind == "local" {
        let path = std::path::PathBuf::from(&dest_path);
        if !p5_domain::localpath::is_allowed(&path) {
            return Err(no(
                StatusCode::FORBIDDEN,
                format!("Destination not allowed: {dest_path}"),
            ));
        }
        if !path.is_dir() {
            return Err(no(
                StatusCode::BAD_REQUEST,
                format!("Destination folder not found: {dest_path}"),
            ));
        }
        p5_domain::localpath::normalize(&path)
    } else {
        clean_dir(&dest_path)
    };

    // A share or another FTP server, when that is where the files are.
    let remote = match src_kind.as_str() {
        "smb" => {
            let Some(id) = source
                .get("source_id")
                .and_then(|id| id.as_i64().or_else(|| id.as_str().and_then(|v| v.parse().ok())))
            else {
                return Err(no(StatusCode::BAD_REQUEST, "src.source_id required"));
            };
            match crate::handlers::sources::connect_to(state, id) {
                Ok(row) => Some((id, row)),
                Err((code, why)) => return Err(no(code, why)),
            }
        }
        _ => None,
    };

    // What was dropped: a file is itself, a folder is everything in it.
    let items: Vec<(String, bool)> = source
        .get("items")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let path = text(item, "path");
            if path.is_empty() {
                return None;
            }
            let path = if src_kind == "local" {
                path
            } else {
                clean_dir(&path)
            };
            Some((path, item.get("is_dir").and_then(Value::as_bool).unwrap_or(false)))
        })
        .collect();
    if items.is_empty() {
        return Err(no(StatusCode::BAD_REQUEST, "Nothing to transfer"));
    }

    // A drop onto the folder a file is already in, or a folder onto itself.
    let same_store = (src_kind == "local" && dst_kind == "local")
        || (src_kind == "ftp" && dst_kind == "ftp" && src_ip == dst_ip);
    for (path, is_dir) in &items {
        if src_kind == "local" {
            let path = std::path::PathBuf::from(path);
            if !p5_domain::localpath::is_allowed(&path) {
                return Err(no(
                    StatusCode::FORBIDDEN,
                    format!("Source not allowed: {}", path.display()),
                ));
            }
            if !path.exists() {
                return Err(no(
                    StatusCode::BAD_REQUEST,
                    format!("Source not found: {}", path.display()),
                ));
            }
        }
        if !same_store {
            continue;
        }
        let name = base_name(path);
        let normalized = path.replace('\\', "/");
        let inside = dest_base
            .replace('\\', "/")
            .starts_with(&format!("{}/", normalized.trim_end_matches('/')))
            || dest_base.replace('\\', "/") == normalized;
        if *is_dir && inside {
            return Err(no(
                StatusCode::BAD_REQUEST,
                format!("Cannot {op} \"{name}\" into itself"),
            ));
        }
        let folder = normalized
            .rsplit_once('/')
            .map(|(head, _)| head.to_string())
            .unwrap_or_default();
        if folder == dest_base.replace('\\', "/").trim_end_matches('/') {
            return Err(no(
                StatusCode::BAD_REQUEST,
                format!("\"{name}\" is already in that folder"),
            ));
        }
    }

    // Every file, with where it lands.
    let mut planned: Vec<Planned> = Vec::new();
    for (path, is_dir) in &items {
        let name = base_name(path);
        if !is_dir {
            let size = match src_kind.as_str() {
                "local" => std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0),
                "ftp" => {
                    let (port, login) = crate::handlers::files::connection(state, &src_ip);
                    let (ip, path) = (src_ip.clone(), path.clone());
                    tokio::task::spawn_blocking(move || p5_console::ftp::size_of(&ip, port, &login, &path))
                        .await
                        .ok()
                        .and_then(Result::ok)
                        .unwrap_or(0)
                }
                _ => 0,
            };
            planned.push(Planned {
                from: path.clone(),
                dest_dir: dest_base.clone(),
                name,
                size,
            });
            continue;
        }
        let files = match walk(state, &src_kind, &src_ip, remote.as_ref(), path).await {
            Ok(files) => files,
            Err((code, why)) => return Err(no(code, why)),
        };
        for (relative, size) in files {
            let from = if src_kind == "local" {
                std::path::Path::new(path)
                    .join(relative.replace('/', std::path::MAIN_SEPARATOR_STR))
                    .to_string_lossy()
                    .to_string()
            } else {
                format!("{}/{relative}", path.trim_end_matches('/'))
            };
            planned.push(Planned {
                from,
                dest_dir: dest_for(&dest_base, &name, &relative),
                name: base_name(&relative),
                size,
            });
        }
    }
    if planned.is_empty() {
        return Err(no(
            StatusCode::BAD_REQUEST,
            "Nothing to transfer - the selected folder is empty",
        ));
    }

    // Names already taken in the destination folder: nothing is queued until
    // the screen asks again with overwrite.
    if !overwrite {
        let taken = match existing(state, &dst_kind, &dst_ip, &dest_base).await {
            Ok(taken) => taken,
            Err((code, why)) => return Err(no(code, why)),
        };
        let clashes: Vec<String> = items
            .iter()
            .map(|(path, _)| base_name(path))
            .filter(|name| taken.iter().any(|there| there == name))
            .collect();
        if !clashes.is_empty() {
            return Err((
                StatusCode::CONFLICT,
                json!({
                    "error": format!("{} item(s) already exist in the destination", clashes.len()),
                    "conflicts": clashes,
                }),
            ));
        }
    }

    let batch = format!(
        "batch-{:x}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    );
    let source_id = remote.as_ref().map(|(id, _)| *id);
    for file in &planned {
        let request = json!({
            "ip": if dst_kind == "ftp" { dst_ip.clone() } else { String::new() },
            "dest_kind": if dst_kind == "local" { "local" } else { "ps5-ftp" },
            "dest_path": file.dest_dir,
            "file_name": file.name,
            "size": file.size,
            "local_path": if src_kind == "local" { file.from.clone() } else { String::new() },
            "source_kind": src_kind,
            "source_id": source_id,
            "source_remote_path": if src_kind == "local" { String::new() } else { file.from.clone() },
            "source_ip": if src_kind == "ftp" { src_ip.clone() } else { String::new() },
            "op": op,
            "batch_id": batch,
        });
        state.jobs.add("upload", &file.name, request);
    }
    state.log(
        "info",
        format!(
            "transfer queue add: {op} {} file(s) {src_kind} -> {dst_kind}:{dest_base}",
            planned.len()
        ),
    );
    Ok(json!({ "success": true, "count": planned.len(), "batch_id": batch }))
}

/// The same answer as one job the Convert screen can watch: it polls one id
/// while a folder import runs, where the queue has one job per file.
pub(crate) fn as_import_job(answer: Result<Value, (StatusCode, Value)>) -> Response {
    match answer {
        Ok(answer) => ok(json!({
            "success": true,
            "id": answer.get("batch_id"),
            "job_id": answer.get("batch_id"),
            "status": "running",
            "count": answer.get("count"),
            "log": "",
            "error": Value::Null,
        })),
        Err((code, body)) => (code, Json(body)).into_response(),
    }
}

/// How a batch of files is doing, as one job: running while any of them is,
/// failed when one failed, done when they all are.
pub(crate) fn batch(state: &State, id: &str) -> Option<Value> {
    state.jobs.with(|queue| {
        let jobs: Vec<&p5_domain::queue::Job> = queue
            .ordered()
            .into_iter()
            .filter(|job| job.request.get("batch_id").and_then(Value::as_str) == Some(id))
            .collect();
        if jobs.is_empty() {
            return None;
        }
        let count = jobs.len();
        let failed: Vec<&&p5_domain::queue::Job> = jobs
            .iter()
            .filter(|job| job.status == p5_domain::queue::Status::Failed)
            .collect();
        let running = jobs.iter().any(|job| {
            matches!(
                job.status,
                p5_domain::queue::Status::Queued | p5_domain::queue::Status::Running
            )
        });
        let done = count
            - failed.len()
            - jobs
                .iter()
                .filter(|job| {
                    matches!(
                        job.status,
                        p5_domain::queue::Status::Queued | p5_domain::queue::Status::Running
                    )
                })
                .count();
        let status = if running {
            "running"
        } else if failed.is_empty() {
            "completed"
        } else {
            "failed"
        };
        Some(json!({
            "id": id,
            "status": status,
            "count": count,
            "done": done,
            "failed": failed.len(),
            "error": failed
                .first()
                .and_then(|job| job.error.clone())
                .map(Value::String)
                .unwrap_or(Value::Null),
            "log": jobs
                .iter()
                .flat_map(|job| job.log.lines())
                .collect::<Vec<&str>>()
                .join("\n"),
        }))
    })
}

/// What is already in the destination folder.
async fn existing(
    state: &State,
    kind: &str,
    ip: &str,
    path: &str,
) -> Result<Vec<String>, (StatusCode, String)> {
    if kind == "local" {
        return Ok(std::fs::read_dir(path)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .collect());
    }
    let (port, login) = crate::handlers::files::connection(state, ip);
    let (ip, path) = (ip.to_string(), path.to_string());
    let listed = tokio::task::spawn_blocking(move || p5_console::ftp::browse(&ip, port, &login, &path))
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    // A folder that is not there yet simply holds nothing.
    Ok(listed
        .map(|answer| {
            answer
                .get("files")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|file| file.get("name").and_then(Value::as_str).map(str::to_string))
                .collect()
        })
        .unwrap_or_default())
}

/// Every file under a folder, as a path relative to it and its size.
async fn walk(
    state: &State,
    kind: &str,
    ip: &str,
    remote: Option<&(i64, Value)>,
    path: &str,
) -> Result<Vec<(String, u64)>, (StatusCode, String)> {
    match kind {
        "local" => Ok(crate::handlers::queue::walk_files(std::path::Path::new(path))
            .into_iter()
            .map(|(_, relative, size)| (relative, size))
            .collect()),
        "ftp" => {
            let (port, login) = crate::handlers::files::connection(state, ip);
            let (ip, path) = (ip.to_string(), path.to_string());
            tokio::task::spawn_blocking(move || walk_ftp(&ip, port, &login, &path, ""))
                .await
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
        }
        _ => {
            let Some((_, row)) = remote else {
                return Err((StatusCode::BAD_REQUEST, "src.source_id required".into()));
            };
            match crate::handlers::sources::reach_of(row)? {
                crate::handlers::sources::Reach::Smb(share) => walk_smb(&share, path, "").await,
                crate::handlers::sources::Reach::Ftp { host, port, login } => {
                    let path = path.to_string();
                    tokio::task::spawn_blocking(move || walk_ftp(&host, port, &login, &path, ""))
                        .await
                        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
                }
            }
        }
    }
}

fn walk_ftp(
    ip: &str,
    port: u16,
    login: &p5_console::ftp::Login,
    path: &str,
    prefix: &str,
) -> Vec<(String, u64)> {
    let mut out = Vec::new();
    let Ok(listed) = p5_console::ftp::browse(ip, port, login, path) else {
        return out;
    };
    for file in listed
        .get("files")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(name) = file.get("name").and_then(Value::as_str) else {
            continue;
        };
        let relative = if prefix.is_empty() {
            name.to_string()
        } else {
            format!("{prefix}/{name}")
        };
        if file.get("isDir").and_then(Value::as_bool).unwrap_or(false) {
            let deeper = format!("{}/{name}", path.trim_end_matches('/'));
            out.extend(walk_ftp(ip, port, login, &deeper, &relative));
        } else {
            out.push((relative, file.get("size").and_then(Value::as_u64).unwrap_or(0)));
        }
    }
    out
}

async fn walk_smb(
    share: &p5_domain::smb::Share,
    path: &str,
    prefix: &str,
) -> Result<Vec<(String, u64)>, (StatusCode, String)> {
    let listed = p5_console::smb::browse(share, path)
        .await
        .map_err(|e| (StatusCode::BAD_GATEWAY, e.to_string()))?;
    let mut out = Vec::new();
    for file in listed {
        let Some(name) = file.get("name").and_then(Value::as_str) else {
            continue;
        };
        let relative = if prefix.is_empty() {
            name.to_string()
        } else {
            format!("{prefix}/{name}")
        };
        if file.get("isDir").and_then(Value::as_bool).unwrap_or(false) {
            let deeper = format!("{}/{name}", path.trim_end_matches('/'));
            out.extend(Box::pin(walk_smb(share, &deeper, &relative)).await?);
        } else {
            out.push((relative, file.get("size").and_then(Value::as_u64).unwrap_or(0)));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::{base_name, clean_dir, dest_for};

    #[test]
    fn a_file_of_a_folder_keeps_the_shape_it_had() {
        assert_eq!(dest_for("/data/games", "Game", "eboot.bin"), "/data/games/Game");
        assert_eq!(
            dest_for("/data/games", "Game", "sce_sys/param.json"),
            "/data/games/Game/sce_sys"
        );
        assert_eq!(base_name("/data/games/Game/eboot.bin"), "eboot.bin");
        assert_eq!(base_name("/data/games/Game/"), "Game");
    }

    #[test]
    fn a_path_on_a_console_cannot_climb_out_of_itself() {
        assert_eq!(clean_dir("/data/homebrew/"), "/data/homebrew");
        assert_eq!(clean_dir("data/../../etc"), "/data/etc");
        assert_eq!(clean_dir("/"), "");
    }
}
