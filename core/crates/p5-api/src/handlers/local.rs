//! The machine's own files, for the screens that browse them: what is where,
//! and the few operations the UI offers. Everything is held to the same rule
//! as the Node backend - anywhere a user keeps games, never the system's own
//! folders (`p5_domain::localpath`).

use crate::reply::{fail, ok};
use crate::state::Shared;
use axum::body::Body;
use axum::extract::Query;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use futures_util::StreamExt;
use p5_domain::localpath;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};

fn path_of(body: &Value, key: &str) -> Option<PathBuf> {
    body.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
}

/// The refusal for a path that is not ours to touch, or nothing when it is
/// fine - said in the words the UI shows.
fn refuse(path: &Path) -> Option<Response> {
    if localpath::is_allowed(path) {
        None
    } else {
        Some(fail(
            StatusCode::FORBIDDEN,
            format!("Path not allowed: {}", path.display()),
        ))
    }
}

fn upload_relative(raw: &str) -> Option<PathBuf> {
    let normalized = raw.replace('\\', "/");
    if normalized.is_empty()
        || normalized
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return None;
    }
    Some(PathBuf::from(normalized))
}

struct UploadReader {
    chunks: tokio::sync::mpsc::Receiver<Result<Vec<u8>, String>>,
    current: Cursor<Vec<u8>>,
}

impl Read for UploadReader {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        loop {
            let n = self.current.read(out)?;
            if n > 0 {
                return Ok(n);
            }
            match self.chunks.blocking_recv() {
                Some(Ok(chunk)) => self.current = Cursor::new(chunk),
                Some(Err(error)) => return Err(std::io::Error::other(error)),
                None => return Ok(0),
            }
        }
    }
}

/// Raw browser upload, one file per request. Stream to disk or directly to FTP.
pub async fn upload(state: Shared, Query(query): Query<HashMap<String, String>>, body: Body) -> Response {
    let Some(base) = query.get("path").filter(|p| !p.is_empty()) else {
        return fail(StatusCode::BAD_REQUEST, "path required");
    };
    let Some(rel) = query.get("rel").and_then(|r| upload_relative(r)) else {
        return fail(StatusCode::BAD_REQUEST, "Invalid file path");
    };
    let Some(name) = rel.file_name().and_then(|n| n.to_str()).map(str::to_string) else {
        return fail(StatusCode::BAD_REQUEST, "Invalid file path");
    };
    let overwrite = query.get("overwrite").is_some_and(|v| v == "1");
    let mut chunks = body.into_data_stream();
    match query.get("kind").map(String::as_str) {
        Some("local") => {
            let Ok(root) = Path::new(base).canonicalize() else {
                return fail(StatusCode::BAD_REQUEST, "Folder not found");
            };
            if !root.is_dir() || !localpath::is_allowed(&root) {
                return fail(StatusCode::FORBIDDEN, "Path not allowed");
            }
            let destination = root.join(&rel);
            let parent = destination.parent().unwrap_or(&root);
            if let Err(e) = tokio::fs::create_dir_all(parent).await {
                return fail(StatusCode::BAD_REQUEST, e);
            }
            let Ok(parent) = parent.canonicalize() else {
                return fail(StatusCode::BAD_REQUEST, "Folder not found");
            };
            if !parent.starts_with(&root) || !localpath::is_allowed(&parent) {
                return fail(StatusCode::FORBIDDEN, "Path not allowed");
            }
            let destination = parent.join(&name);
            if destination.exists() && !overwrite {
                return fail(StatusCode::CONFLICT, format!("{} already exists", rel.display()));
            }
            let part = parent.join(format!(
                ".{name}.{}.{}.part",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos()
            ));
            let mut file = match tokio::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&part)
                .await
            {
                Ok(file) => file,
                Err(e) => return fail(StatusCode::INTERNAL_SERVER_ERROR, e),
            };
            let result = async {
                use tokio::io::AsyncWriteExt;
                let mut size = 0_u64;
                while let Some(chunk) = chunks.next().await {
                    let chunk = chunk.map_err(|e| e.to_string())?;
                    file.write_all(&chunk).await.map_err(|e| e.to_string())?;
                    size += chunk.len() as u64;
                }
                file.flush().await.map_err(|e| e.to_string())?;
                drop(file);
                if overwrite {
                    tokio::fs::rename(&part, &destination)
                        .await
                        .map_err(|e| e.to_string())?;
                } else {
                    tokio::fs::hard_link(&part, &destination)
                        .await
                        .map_err(|e| e.to_string())?;
                    tokio::fs::remove_file(&part).await.map_err(|e| e.to_string())?;
                }
                Ok::<u64, String>(size)
            }
            .await;
            if result.is_err() {
                let _ = tokio::fs::remove_file(&part).await;
            }
            match result {
                Ok(size) => ok(json!({"success": true, "size": size})),
                Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
            }
        }
        Some("ftp") => {
            let Some(ip) = query
                .get("ip")
                .filter(|ip| ip.parse::<std::net::IpAddr>().is_ok())
            else {
                return fail(StatusCode::BAD_REQUEST, "ip must be a valid IP address");
            };
            if !base.starts_with('/') || base.split('/').any(|p| p == "..") {
                return fail(StatusCode::BAD_REQUEST, "Invalid destination path");
            }
            let directory = format!(
                "{}/{}",
                base.trim_end_matches('/'),
                rel.parent().unwrap_or(Path::new("")).display()
            );
            let (port, login) = crate::handlers::files::connection(&state, ip);
            if !overwrite
                && p5_console::ftp::size_of(ip, port, &login, &format!("{directory}/{name}")).is_ok()
            {
                return fail(StatusCode::CONFLICT, format!("{} already exists", rel.display()));
            }
            let (tx, rx) = tokio::sync::mpsc::channel(4);
            let ip = ip.clone();
            let worker = tokio::task::spawn_blocking(move || {
                let mut reader = UploadReader {
                    chunks: rx,
                    current: Cursor::new(Vec::new()),
                };
                p5_console::ftp::upload_reader(&ip, port, &login, &mut reader, &directory, &name)
            });
            while let Some(chunk) = chunks.next().await {
                let item = chunk.map(|b| b.to_vec()).map_err(|e| e.to_string());
                if tx.send(item).await.is_err() {
                    break;
                }
            }
            drop(tx);
            match worker.await {
                Ok(Ok(size)) => ok(json!({"success": true, "size": size})),
                Ok(Err(e)) => fail(StatusCode::BAD_GATEWAY, e),
                Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
            }
        }
        _ => fail(StatusCode::BAD_REQUEST, "kind must be local or ftp"),
    }
}

/// The folders the quick tabs offer: the app's own, then the machine's.
pub async fn roots(state: Shared) -> Response {
    let mut roots: Vec<String> = Vec::new();
    let mut add = |path: Option<PathBuf>| {
        if let Some(path) = path {
            if path.is_dir() {
                let text = localpath::normalize(&path);
                if !roots.contains(&text) {
                    roots.push(text);
                }
            }
        }
    };
    // The app's own working folders come first: that is where its files are.
    add(state.payloads_dir.clone());
    add(work_dir(&state));
    add(downloads_dir(&state));
    add(state.user_data_dir.clone());
    for candidate in ["/data", "/mnt", "/media", "/home", "/tmp"] {
        add(Some(PathBuf::from(candidate)));
    }
    // On Windows, the network folders the user added are places like any
    // other, with the names they gave them.
    let mut labels = serde_json::Map::new();
    for (path, name) in crate::handlers::browser::roots_of(&state) {
        if !roots.contains(&path) {
            roots.push(path.clone());
        }
        labels.insert(path, json!(name));
    }
    ok(json!({ "roots": roots, "labels": labels }))
}

/// `POST /api/convert/local/import-file` - one file off the machine into the
/// app's own work folder, which is where the convert and install screens look.
pub async fn import_file(state: Shared, Json(body): Json<Value>) -> Response {
    let Some(source) = path_of(&body, "local_path").or_else(|| path_of(&body, "path")) else {
        return fail(StatusCode::BAD_REQUEST, "path required");
    };
    if let Some(refusal) = refuse(&source) {
        return refusal;
    }
    if !source.is_file() {
        return fail(StatusCode::BAD_REQUEST, "Source must be a file");
    }
    let (work, name) = match work_target(&state, &body, &source) {
        Ok(target) => target,
        Err((code, why)) => return fail(code, why),
    };
    let destination = work.join(&name);
    match std::fs::copy(&source, &destination) {
        Ok(size) => {
            state.log(
                "info",
                format!(
                    "local import file: {} -> {}",
                    source.display(),
                    destination.display()
                ),
            );
            ok(json!({
                "success": true,
                "file": name,
                "size": size,
                "dest": localpath::normalize(&destination),
            }))
        }
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

/// The same for a whole folder. It is copied here rather than queued: the
/// source is a folder on this machine, so there is no transfer to watch.
pub async fn import_folder(state: Shared, Json(body): Json<Value>) -> Response {
    let Some(source) = path_of(&body, "local_path").or_else(|| path_of(&body, "path")) else {
        return fail(StatusCode::BAD_REQUEST, "path required");
    };
    if let Some(refusal) = refuse(&source) {
        return refusal;
    }
    if !source.is_dir() {
        return fail(StatusCode::BAD_REQUEST, "Source must be a directory");
    }
    let (work, name) = match work_target(&state, &body, &source) {
        Ok(target) => target,
        Err((code, why)) => return fail(code, why),
    };
    let destination = work.join(&name);
    let from = source.clone();
    let to = destination.clone();
    match tokio::task::spawn_blocking(move || copy_tree(&from, &to)).await {
        Ok(Ok(())) => {
            state.log(
                "info",
                format!(
                    "local import folder: {} -> {}",
                    source.display(),
                    destination.display()
                ),
            );
            ok(json!({
                "success": true,
                "folder": name,
                "dest": localpath::normalize(&destination),
            }))
        }
        Ok(Err(e)) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

/// The work folder, made if it is not there, and the name the import lands
/// under - a plain one, because it becomes a file name here.
fn work_target(
    state: &crate::state::State,
    body: &Value,
    source: &Path,
) -> Result<(PathBuf, String), (StatusCode, String)> {
    let Some(work) = work_dir(state) else {
        return Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            "this build has no work folder to import into".to_string(),
        ));
    };
    if let Err(e) = std::fs::create_dir_all(&work) {
        return Err((StatusCode::INTERNAL_SERVER_ERROR, e.to_string()));
    }
    let wanted = body
        .get("dest_name")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| {
            source
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_default()
        });
    let name: String = wanted
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if name.is_empty() || name.starts_with('.') {
        return Err((
            StatusCode::BAD_REQUEST,
            "that name cannot be used here".to_string(),
        ));
    }
    Ok((work, name))
}

/// Where this build keeps the user's things, so the UI can fill in defaults.
/// The same three folders the Node backend has under `USER_DATA_DIR`.
pub async fn paths(state: Shared) -> Response {
    let text = |path: &Option<PathBuf>| path.as_ref().map(|p| localpath::normalize(p)).unwrap_or_default();
    ok(json!({
        "payloads": text(&state.payloads_dir),
        "mkpfs": text(&work_dir(&state)),
        "downloads": text(&downloads_dir(&state)),
    }))
}

/// The work folder: where a conversion's files are staged and where an
/// import lands. `<USER_DATA_DIR>/mkpfs`, the folder the screens default to.
pub fn work_dir(state: &crate::state::State) -> Option<PathBuf> {
    state.user_data_dir.as_ref().map(|dir| dir.join("mkpfs"))
}

/// Where a download lands when the user named nothing.
pub fn downloads_dir(state: &crate::state::State) -> Option<PathBuf> {
    state.user_data_dir.as_ref().map(|dir| dir.join("downloads"))
}

/// One folder, folders first, in the shape the browser reads.
pub async fn browse(state: Shared, Json(body): Json<Value>) -> Response {
    let _ = &state;
    let path = path_of(&body, "path").unwrap_or_else(|| PathBuf::from("/"));
    if let Some(refusal) = refuse(&path) {
        return refusal;
    }
    match tokio::task::spawn_blocking(move || listing(&path)).await {
        Ok(Ok(value)) => ok(value),
        Ok(Err(e)) => fail(StatusCode::BAD_REQUEST, e),
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

fn listing(path: &Path) -> anyhow::Result<Value> {
    let mut files: Vec<Value> = Vec::new();
    for entry in std::fs::read_dir(path)? {
        let entry = entry?;
        let meta = match entry.metadata() {
            Ok(meta) => meta,
            // A dangling symlink is listed, not a reason to fail the folder.
            Err(_) => continue,
        };
        files.push(json!({
            "name": entry.file_name().to_string_lossy(),
            "isDir": meta.is_dir(),
            "size": if meta.is_dir() { 0 } else { meta.len() },
            "mtime": meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0),
        }));
    }
    files.sort_by(|a, b| {
        b["isDir"].as_bool().cmp(&a["isDir"].as_bool()).then_with(|| {
            a["name"]
                .as_str()
                .unwrap_or_default()
                .cmp(b["name"].as_str().unwrap_or_default())
        })
    });
    Ok(json!({
        "success": true,
        "path": localpath::normalize(path),
        "parent": localpath::parent_of(path),
        "files": files,
    }))
}

pub async fn mkdir(Json(body): Json<Value>) -> Response {
    let Some(path) = path_of(&body, "path") else {
        return fail(StatusCode::BAD_REQUEST, "path required");
    };
    if let Some(refusal) = refuse(&path) {
        return refusal;
    }
    match std::fs::create_dir_all(&path) {
        Ok(()) => ok(json!({ "success": true })),
        Err(e) => fail(StatusCode::BAD_REQUEST, e),
    }
}

pub async fn delete(state: Shared, Json(body): Json<Value>) -> Response {
    let Some(path) = path_of(&body, "path") else {
        return fail(StatusCode::BAD_REQUEST, "path required");
    };
    if let Some(refusal) = refuse(&path) {
        return refusal;
    }
    let is_dir = body
        .get("isDir")
        .and_then(Value::as_bool)
        .unwrap_or_else(|| path.is_dir());
    let removed = if is_dir {
        std::fs::remove_dir_all(&path)
    } else {
        std::fs::remove_file(&path)
    };
    match removed {
        Ok(()) => {
            state.log("info", format!("Deleted {}", path.display()));
            ok(json!({ "success": true }))
        }
        Err(e) => fail(StatusCode::BAD_REQUEST, e),
    }
}

pub async fn move_path(state: Shared, Json(body): Json<Value>) -> Response {
    transfer(state, body, false).await
}

pub async fn copy_path(state: Shared, Json(body): Json<Value>) -> Response {
    transfer(state, body, true).await
}

async fn transfer(state: Shared, body: Value, copy: bool) -> Response {
    let (Some(src), Some(dst)) = (path_of(&body, "src"), path_of(&body, "dst")) else {
        return fail(StatusCode::BAD_REQUEST, "src and dst required");
    };
    for path in [&src, &dst] {
        if let Some(refusal) = refuse(path) {
            return refusal;
        }
    }
    if src == dst {
        return fail(StatusCode::BAD_REQUEST, "Source and destination are identical");
    }
    // Never overwrite silently: the UI shows "already exists" and asks.
    if dst.exists() {
        return (
            StatusCode::CONFLICT,
            Json(json!({ "error": format!("{} already exists", dst.display()), "code": "EEXIST" })),
        )
            .into_response();
    }
    let is_dir = body
        .get("isDir")
        .and_then(Value::as_bool)
        .unwrap_or_else(|| src.is_dir());
    let work_src = src.clone();
    let work_dst = dst.clone();
    let result = tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
        if let Some(parent) = work_dst.parent() {
            std::fs::create_dir_all(parent)?;
        }
        if copy {
            if is_dir {
                copy_tree(&work_src, &work_dst)?;
            } else {
                std::fs::copy(&work_src, &work_dst)?;
            }
        } else {
            // A rename across filesystems fails, which is when a copy and a
            // delete is what "move" has to mean.
            if std::fs::rename(&work_src, &work_dst).is_err() {
                if is_dir {
                    copy_tree(&work_src, &work_dst)?;
                    std::fs::remove_dir_all(&work_src)?;
                } else {
                    std::fs::copy(&work_src, &work_dst)?;
                    std::fs::remove_file(&work_src)?;
                }
            }
        }
        Ok(())
    })
    .await;
    match result {
        Ok(Ok(())) => {
            state.log(
                "info",
                format!(
                    "{} {} -> {}",
                    if copy { "Copied" } else { "Moved" },
                    src.display(),
                    dst.display()
                ),
            );
            ok(json!({ "success": true }))
        }
        Ok(Err(e)) => fail(StatusCode::BAD_REQUEST, e),
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

fn copy_tree(from: &Path, to: &Path) -> anyhow::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

/// What this build can do, which the UI uses to hide what it cannot.
pub async fn platform() -> Response {
    ok(json!({
        "os": std::env::consts::OS,
        "portable": std::env::var("P5M_PORTABLE").is_ok(),
        "features": {
            // The exFAT pipeline needs loop devices and root; Linux only.
            "exfat": cfg!(target_os = "linux"),
            // SMB sources are not in the Rust core yet.
            "smb_sources": false,
        }
    }))
}

#[cfg(test)]
mod upload_tests {
    use super::upload_relative;

    #[test]
    fn upload_paths_stay_relative() {
        assert_eq!(
            upload_relative("folder/file.pkg").unwrap().to_str(),
            Some("folder/file.pkg")
        );
        for bad in [
            "",
            "/etc/passwd",
            "../escape",
            "folder/../escape",
            "folder//file",
            "./file",
        ] {
            assert!(upload_relative(bad).is_none(), "{bad}");
        }
    }
}
