//! The Convert screen's work folder, and what it says about the PS4 tooling.
//!
//! The Node stack installed two Python programs with pip - `mkpfs` for PFS
//! images and `unpkg.py` for PS4 packages - and the screen has a panel for
//! each. This core carries no Python: a conversion goes through PS5 Dump
//! Forge, on the console or here, so those panels are answered honestly
//! rather than with a tool that is not there.

use crate::reply::{fail, ok};
use crate::state::Shared;
use axum::extract::{Path, Query};
use axum::http::StatusCode;
use axum::response::Response;
use axum::Json;
use serde_json::{json, Value};
use std::collections::HashMap;

/// What the screen is told about the PS4 tooling, in the words the panel
/// shows.
const NO_PYTHON: &str = "This build converts with PS5 Dump Forge, on the console or on this machine. \
                         The pip-installed PS4 tooling is not part of it.";

pub async fn status(state: Shared) -> Response {
    ok(json!({
        "installed": false,
        "bundled": false,
        "workdir": crate::handlers::local::work_dir(&state)
            .map(|dir| p5_domain::localpath::normalize(&dir))
            .unwrap_or_default(),
        "version": Value::Null,
        "latest_version": Value::Null,
        "update_available": false,
        "error": NO_PYTHON,
    }))
}

pub async fn pkg_status() -> Response {
    ok(json!({
        "installed": false,
        "bin": Value::Null,
        "venv": Value::Null,
        "unpkg_py_present": false,
        "version": Value::Null,
        "error": NO_PYTHON,
        "pack_supported": false,
        "pack_supported_reason": "PS4 PKG repack needs Sony's orbis-pub-cmd, which is not shipped with the manager.",
    }))
}

pub async fn upgrade() -> Response {
    fail(StatusCode::NOT_IMPLEMENTED, NO_PYTHON)
}

/// `GET /api/convert/mkpfs/files?sub=` - one folder of the work folder, and
/// `DELETE` with the same `sub` removes one thing in it.
pub async fn files(state: Shared, Query(query): Query<HashMap<String, String>>) -> Response {
    let (work, target) = match target_of(&state, query.get("sub")) {
        Ok(paths) => paths,
        Err((code, why)) => return fail(code, why),
    };
    let _ = std::fs::create_dir_all(&work);
    let mut entries: Vec<Value> = Vec::new();
    for entry in std::fs::read_dir(&target).into_iter().flatten().flatten() {
        let Ok(meta) = entry.metadata() else { continue };
        let name = entry.file_name().to_string_lossy().to_string();
        let relative = match entry.path().strip_prefix(&work) {
            Ok(relative) => relative.to_string_lossy().replace('\\', "/"),
            Err(_) => name.clone(),
        };
        entries.push(json!({
            "name": name,
            "path": relative,
            "isDir": meta.is_dir(),
            "size": if meta.is_dir() { 0 } else { meta.len() },
            "mtime": meta
                .modified()
                .ok()
                .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|since| since.as_millis() as u64)
                .unwrap_or(0),
        }));
    }
    entries.sort_by(|a, b| {
        b["isDir"].as_bool().cmp(&a["isDir"].as_bool()).then_with(|| {
            a["name"]
                .as_str()
                .unwrap_or_default()
                .cmp(b["name"].as_str().unwrap_or_default())
        })
    });
    ok(json!({
        "workdir": p5_domain::localpath::normalize(&work),
        "files": entries,
    }))
}

pub async fn remove(state: Shared, Query(query): Query<HashMap<String, String>>) -> Response {
    let (work, target) = match target_of(&state, query.get("sub")) {
        Ok(paths) => paths,
        Err((code, why)) => return fail(code, why),
    };
    if target == work {
        return fail(StatusCode::BAD_REQUEST, "sub required");
    }
    let removed = if target.is_dir() {
        std::fs::remove_dir_all(&target)
    } else {
        std::fs::remove_file(&target)
    };
    match removed {
        Ok(()) => {
            state.log(
                "info",
                format!("Removed {} from the work folder", target.display()),
            );
            ok(json!({ "success": true }))
        }
        Err(e) => fail(StatusCode::BAD_REQUEST, e),
    }
}

/// The work folder, and the thing inside it the caller named - which can
/// never be anything outside it.
fn target_of(
    state: &crate::state::State,
    sub: Option<&String>,
) -> Result<(std::path::PathBuf, std::path::PathBuf), (StatusCode, String)> {
    let work = crate::handlers::local::work_dir(state).ok_or((
        StatusCode::NOT_IMPLEMENTED,
        "this build has no work folder".to_string(),
    ))?;
    let relative = p5_domain::smb::clean_path(sub.map(String::as_str).unwrap_or_default());
    let target = if relative.is_empty() {
        work.clone()
    } else {
        work.join(&relative)
    };
    Ok((work, target))
}

/// `POST /api/convert/mkpfs/import-folder-from-smb` - a folder off a share or
/// another FTP server into the work folder. It is the two-pane transfer with
/// both ends filled in, so it is one job per file in the send queue.
pub async fn import_folder(state: Shared, Json(body): Json<Value>) -> Response {
    let Some(work) = crate::handlers::local::work_dir(&state) else {
        return fail(StatusCode::NOT_IMPLEMENTED, "this build has no work folder");
    };
    if let Err(e) = std::fs::create_dir_all(&work) {
        return fail(StatusCode::INTERNAL_SERVER_ERROR, e);
    }
    let text = |key: &str| {
        body.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default()
            .to_string()
    };
    let folder = text("folder_name");
    if folder.is_empty() {
        return fail(StatusCode::BAD_REQUEST, "folder_name required");
    }
    let base = text("smb_path");
    let request = json!({
        "op": "copy",
        "overwrite": body.get("overwrite").cloned().unwrap_or(json!(false)),
        "src": {
            "kind": "smb",
            "source_id": body.get("source_id"),
            "items": [{
                "path": format!("{}/{folder}", base.trim_end_matches('/')),
                "is_dir": true,
            }],
        },
        "dst": { "kind": "local", "path": p5_domain::localpath::normalize(&work) },
    });
    // The screen watches one id, which here is the batch the files share.
    crate::handlers::transfer::as_import_job(crate::handlers::transfer::enqueue(&state, &request).await)
}

/// `GET /api/convert/mkpfs/import-folder-from-smb/{id}` - how that batch is
/// doing, in the shape the screen polls for.
pub async fn import_status(state: Shared, Path(id): Path<String>) -> Response {
    match crate::handlers::transfer::batch(&state, &id) {
        Some(job) => ok(job),
        None => fail(StatusCode::NOT_FOUND, "Job not found"),
    }
}
