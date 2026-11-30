//! The payload library: the files on disk, the rows the UI lists, and sending
//! one to a console's loader. Files dropped into the folder by other means
//! (FTP, a file manager, a mounted volume) are picked up on every listing, so
//! the folder is the truth and the table only describes it.

use crate::reply::{fail, ok};
use crate::state::Shared;
use axum::extract::Path;
use axum::http::StatusCode;
use axum::response::Response;
use axum::Json;
use p5_console::probe;
use p5_domain::payload as rules;
use p5_store::Payload;
use serde_json::{json, Value};
use std::io::{Cursor, Read, Write};
use std::path::{Component, PathBuf};
use std::time::Duration;

const MAX_PAYLOAD: usize = 24 * 1024 * 1024;
const MAX_ARCHIVE: usize = 64 * 1024 * 1024;

/// Everything in the library, with whatever is new on disk filed first.
pub async fn list(state: Shared) -> Response {
    if let Err(e) = scan(&state) {
        tracing::warn!("scanning the payloads folder failed: {e}");
    }
    match state.db.payloads() {
        Ok(payloads) => ok(Value::Array(payloads)),
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

/// A payload the user picked in the browser, as base64 - the same body the web
/// UI has always sent.
pub async fn upload(state: Shared, Json(body): Json<Value>) -> Response {
    let (Some(name), Some(data)) = (
        body.get("name").and_then(Value::as_str),
        body.get("data").and_then(Value::as_str),
    ) else {
        return fail(StatusCode::BAD_REQUEST, "Name and data required");
    };
    let Some(filename) = safe_filename(name) else {
        return fail(StatusCode::BAD_REQUEST, "That file name cannot be stored");
    };
    let archive = filename.to_ascii_lowercase().ends_with(".zip");
    if !rules::is_payload(&filename) && !archive {
        return fail(
            StatusCode::BAD_REQUEST,
            "A payload is a .elf, .bin or .lua file (an archive has to be unpacked first)",
        );
    }
    let Some(dir) = state.payloads_dir.clone() else {
        return fail(
            StatusCode::NOT_IMPLEMENTED,
            "This build has nowhere to keep payloads",
        );
    };
    let bytes = match base64_decode(data) {
        Some(bytes) => bytes,
        None => return fail(StatusCode::BAD_REQUEST, "The file did not arrive as base64"),
    };
    if bytes.len() > if archive { MAX_ARCHIVE } else { MAX_PAYLOAD } {
        return fail(StatusCode::PAYLOAD_TOO_LARGE, "Payload exceeds size limit");
    }
    if archive {
        let files = match archive_files(bytes) {
            Ok(files) => files,
            Err(e) => return fail(StatusCode::BAD_REQUEST, e),
        };
        let mut uploaded = Vec::new();
        for (name, data) in files {
            let path = dir.join(&name);
            if let Err(e) = std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(&path, data)) {
                return fail(StatusCode::INTERNAL_SERVER_ERROR, e);
            }
            match file_into_library(&state, &path, requested_type(&body), None, None) {
                Ok(saved) => uploaded.push(saved),
                Err(e) => return fail(StatusCode::INTERNAL_SERVER_ERROR, e),
            }
        }
        return ok(json!({ "success": true, "zip": true, "extracted": uploaded, "skipped": [] }));
    }
    if let Err(e) = std::fs::create_dir_all(&dir) {
        return fail(StatusCode::INTERNAL_SERVER_ERROR, e);
    }
    let file = dir.join(&filename);
    if let Err(e) = std::fs::write(&file, &bytes) {
        return fail(StatusCode::INTERNAL_SERVER_ERROR, e);
    }
    let console_type = body
        .get("console_type")
        .and_then(Value::as_str)
        .map(str::to_ascii_lowercase)
        .filter(|t| t == "ps4" || t == "ps5")
        .or_else(|| rules::infer_console_type(&filename).map(str::to_string));

    match file_into_library(&state, &file, console_type.as_deref(), None, None) {
        Ok(mut saved) => {
            state.log(
                "info",
                format!("Payload uploaded: {filename} ({} bytes)", bytes.len()),
            );
            saved["success"] = json!(true);
            ok(saved)
        }
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

fn allowed_github_url(url: &reqwest::Url) -> bool {
    url.scheme() == "https"
        && url.port_or_known_default() == Some(443)
        && matches!(
            url.host_str(),
            Some(
                "github.com"
                    | "api.github.com"
                    | "raw.githubusercontent.com"
                    | "objects.githubusercontent.com"
                    | "release-assets.githubusercontent.com"
                    | "codeload.github.com"
            )
        )
}

async fn github_bytes(url: &reqwest::Url, limit: usize) -> Result<Vec<u8>, String> {
    if !allowed_github_url(url) {
        return Err("Only HTTPS GitHub URLs are supported".into());
    }
    let client = reqwest::Client::builder()
        .user_agent("P5-Manager")
        .timeout(Duration::from_secs(45))
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() < 6 && allowed_github_url(attempt.url()) {
                attempt.follow()
            } else {
                attempt.stop()
            }
        }))
        .build()
        .map_err(|e| e.to_string())?;
    let mut response = client.get(url.clone()).send().await.map_err(|e| e.to_string())?;
    if !response.status().is_success() {
        return Err(format!("GitHub returned {}", response.status()));
    }
    if response.content_length().is_some_and(|size| size > limit as u64) {
        return Err("GitHub file is too large".into());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|e| e.to_string())? {
        if bytes.len() + chunk.len() > limit {
            return Err("GitHub file is too large".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    if bytes.is_empty() {
        return Err("GitHub file is empty".into());
    }
    Ok(bytes)
}

async fn release(owner: &str, repo: &str, tag: Option<&str>) -> Result<Value, String> {
    let path = if let Some(tag) = tag {
        format!("releases/tags/{tag}")
    } else {
        "releases/latest".into()
    };
    let url = reqwest::Url::parse(&format!("https://api.github.com/repos/{owner}/{repo}/{path}"))
        .map_err(|e| e.to_string())?;
    serde_json::from_slice(&github_bytes(&url, 2 * 1024 * 1024).await?).map_err(|e| e.to_string())
}

fn requested_type(body: &Value) -> Option<&str> {
    body.get("console_type")
        .and_then(Value::as_str)
        .filter(|value| *value == "ps4" || *value == "ps5")
}

fn asset_list(release: &Value) -> Vec<Value> {
    release
        .get("assets")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|asset| {
            asset
                .get("name")
                .and_then(Value::as_str)
                .is_some_and(|name| rules::is_payload(name) || name.to_ascii_lowercase().ends_with(".zip"))
        })
        .filter_map(|asset| {
            Some(json!({
                "name": asset.get("name")?.as_str()?,
                "size": asset.get("size")?.as_u64()?,
                "download_url": asset.get("browser_download_url")?.as_str()?,
            }))
        })
        .collect()
}

fn archive_files(bytes: Vec<u8>) -> Result<Vec<(String, Vec<u8>)>, String> {
    let mut files = Vec::new();
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).map_err(|e| e.to_string())?;
    for index in 0..zip.len() {
        let entry = zip.by_index(index).map_err(|e| e.to_string())?;
        let Some(path) = entry.enclosed_name() else {
            continue;
        };
        let Some(filename) = path
            .file_name()
            .and_then(|part| part.to_str())
            .and_then(safe_filename)
        else {
            continue;
        };
        if !rules::is_payload(&filename) || entry.size() > MAX_PAYLOAD as u64 {
            continue;
        }
        let mut data = Vec::new();
        entry
            .take((MAX_PAYLOAD + 1) as u64)
            .read_to_end(&mut data)
            .map_err(|e| e.to_string())?;
        if data.len() > MAX_PAYLOAD {
            return Err("Archive payload is too large".into());
        }
        files.push((filename, data));
    }
    if files.is_empty() {
        return Err("Archive contains no payload files".into());
    }
    Ok(files)
}

async fn save_asset(
    state: &Shared,
    url: &str,
    name: &str,
    console_type: Option<&str>,
    version: Option<&str>,
) -> Result<Vec<Value>, String> {
    let url = reqwest::Url::parse(url).map_err(|e| e.to_string())?;
    if !allowed_github_url(&url) {
        return Err("Only HTTPS GitHub URLs are supported".into());
    }
    let name = safe_filename(name).ok_or("Invalid payload filename")?;
    let archive = name.to_ascii_lowercase().ends_with(".zip");
    if !archive && !rules::is_payload(&name) {
        return Err("Only .elf, .bin, .lua and .zip are supported".into());
    }
    let bytes = github_bytes(&url, if archive { MAX_ARCHIVE } else { MAX_PAYLOAD }).await?;
    let mut files = Vec::new();
    if archive {
        files = archive_files(bytes)?;
    } else {
        files.push((name, bytes));
    }
    let dir = state
        .payloads_dir
        .as_ref()
        .ok_or("This build has nowhere to keep payloads")?;
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let mut saved = Vec::new();
    for (filename, data) in files {
        let path = dir.join(&filename);
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|e| format!("{filename}: {e}"))?;
        file.write_all(&data).map_err(|e| e.to_string())?;
        let payload = file_into_library(
            state,
            &path,
            console_type.or_else(|| rules::infer_console_type(&filename)),
            Some(url.as_str()),
            version,
        )
        .map_err(|e| e.to_string())?;
        saved.push(json!({ "id": payload["id"], "name": filename, "size": data.len(), "console_type": payload["console_type"] }));
    }
    Ok(saved)
}

pub async fn fetch_url(state: Shared, Json(body): Json<Value>) -> Response {
    let Some(input) = body.get("url").and_then(Value::as_str) else {
        return fail(StatusCode::BAD_REQUEST, "URL required");
    };
    let url = match reqwest::Url::parse(input) {
        Ok(url) if allowed_github_url(&url) => url,
        _ => return fail(StatusCode::BAD_REQUEST, "Only HTTPS GitHub URLs are supported"),
    };
    let parts: Vec<_> = url
        .path_segments()
        .into_iter()
        .flatten()
        .filter(|part| !part.is_empty())
        .collect();
    let console_type = requested_type(&body);
    let result: Result<Value, String> = async {
        let host = url.host_str().unwrap_or_default();
        if host == "github.com" && parts.len() >= 2 {
            let (owner, repo) = (parts[0], parts[1]);
            if parts.len() >= 5 && parts[2] == "blob" {
                let raw = reqwest::Url::parse(&format!("https://raw.githubusercontent.com/{owner}/{repo}/{}", parts[3..].join("/"))).map_err(|e| e.to_string())?;
                let name = parts.last().copied().unwrap_or_default();
                let downloaded = save_asset(&state, raw.as_str(), name, console_type, None).await?;
                return Ok(json!({ "success": true, "downloaded": downloaded }));
            }
            if parts.len() >= 5 && parts[2] == "releases" && parts[3] == "download" {
                let name = parts.last().copied().unwrap_or_default();
                let downloaded = save_asset(&state, input, name, console_type, Some(parts[4])).await?;
                return Ok(json!({ "success": true, "downloaded": downloaded }));
            }
            if parts.len() == 2 || parts.get(2) == Some(&"releases") {
                let tag = if parts.get(3) == Some(&"tag") { parts.get(4).copied() } else { None };
                let release = release(owner, repo, tag).await?;
                let assets = asset_list(&release);
                let version = release.get("tag_name").and_then(Value::as_str).unwrap_or("latest");
                if parts.len() == 2 && assets.len() > 1 {
                    return Ok(json!({ "success": true, "needsSelection": true, "assets": assets, "version": version }));
                }
                let mut downloaded = Vec::new();
                for asset in assets {
                    downloaded.extend(save_asset(&state, asset["download_url"].as_str().unwrap_or_default(), asset["name"].as_str().unwrap_or_default(), console_type, Some(version)).await?);
                }
                return Ok(json!({ "success": true, "downloaded": downloaded }));
            }
        }
        if host == "raw.githubusercontent.com" && parts.len() >= 4 {
            let name = parts.last().copied().unwrap_or_default();
            let downloaded = save_asset(&state, input, name, console_type, None).await?;
            return Ok(json!({ "success": true, "downloaded": downloaded }));
        }
        Err("Unsupported GitHub URL".into())
    }.await;
    match result {
        Ok(value) => ok(value),
        Err(e) => fail(StatusCode::BAD_GATEWAY, e),
    }
}

pub async fn fetch_assets(state: Shared, Json(body): Json<Value>) -> Response {
    let Some(assets) = body.get("assets").and_then(Value::as_array) else {
        return fail(StatusCode::BAD_REQUEST, "assets required");
    };
    if assets.len() > 32 {
        return fail(StatusCode::BAD_REQUEST, "Too many assets");
    }
    let mut downloaded = Vec::new();
    for asset in assets {
        let (Some(url), Some(name)) = (
            asset.get("download_url").and_then(Value::as_str),
            asset.get("name").and_then(Value::as_str),
        ) else {
            return fail(StatusCode::BAD_REQUEST, "Asset name and URL required");
        };
        match save_asset(
            &state,
            url,
            name,
            requested_type(&body),
            body.get("version").and_then(Value::as_str),
        )
        .await
        {
            Ok(mut files) => downloaded.append(&mut files),
            Err(e) => return fail(StatusCode::BAD_GATEWAY, e),
        }
    }
    ok(json!({ "success": true, "downloaded": downloaded }))
}

// ── The app's own payloads, and the curated list ───────────────────────────

/// `GET /api/payloads/defaults` - the payloads the built-in features expect.
/// The list is a marketplace one, so a new default reaches running
/// installations without a release.
pub async fn defaults(state: Shared) -> Response {
    match crate::builtins::read(&state, "payloads.json", false).await {
        Ok(list) => ok(Value::Array(
            list.as_array()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .map(|entry| {
                    json!({
                        "filename": entry.get("filename"),
                        "url": entry.get("url"),
                        "tag": entry.get("tag"),
                        "description": entry.get("description"),
                    })
                })
                .collect(),
        )),
        Err(e) => fail(StatusCode::BAD_GATEWAY, e),
    }
}

/// `POST /api/payloads/defaults/restore` - puts the payloads this app builds
/// itself back in the library. `?force=1` rewrites the copies already there.
pub async fn restore_defaults(
    state: Shared,
    axum::extract::Query(query): axum::extract::Query<std::collections::HashMap<String, String>>,
    body: Option<Json<Value>>,
) -> Response {
    let force = query.get("force").is_some_and(|value| value == "1")
        || body.is_some_and(|Json(body)| body.get("force") == Some(&json!(true)));
    let shared = state.0.clone();
    match tokio::task::spawn_blocking(move || ensure_vendored(&shared, force)).await {
        Ok(mut summary) => {
            if let Some(summary) = summary.as_object_mut() {
                summary.insert("success".into(), json!(true));
            }
            ok(summary)
        }
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

/// Where a payload this app builds itself was shipped: beside the binary in
/// an image or a package, or in the folder it is built in, in a checkout.
fn vendored_source(entry: &rules::Vendored) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(dir) = std::env::var("P5M_VENDORED_DIR") {
        candidates.push(PathBuf::from(dir).join(entry.filename));
    }
    if let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(PathBuf::from))
    {
        candidates.push(dir.join("vendored").join(entry.filename));
        candidates.push(dir.join("..").join("vendored").join(entry.filename));
    }
    candidates.push(PathBuf::from("/app/vendored").join(entry.filename));
    // A checkout, from wherever the core happens to have been started.
    for base in [
        "p5managerclient",
        "../p5managerclient",
        "../../p5managerclient",
        "../../../p5managerclient",
    ] {
        candidates.push(PathBuf::from(base).join(entry.dir).join(entry.filename));
    }
    candidates.into_iter().find(|path| path.is_file())
}

/// Puts every payload this app builds itself in the library. Called at
/// startup and by the Payloads screen; `force` rewrites what is already
/// there. Answers the summary the screen shows.
pub fn ensure_vendored(state: &crate::state::State, force: bool) -> Value {
    let Some(dir) = state.payloads_dir.clone() else {
        return json!({ "added": [], "skipped": [], "failed": [] });
    };
    if let Err(e) = std::fs::create_dir_all(&dir) {
        state.log("warn", format!("the payloads folder could not be made: {e}"));
        return json!({ "added": [], "skipped": [], "failed": [] });
    }
    let mut added = Vec::new();
    let mut skipped = Vec::new();
    let mut failed = Vec::new();
    for entry in rules::VENDORED {
        let target = dir.join(entry.filename);
        let row = state.db.payload_by_path(&target.to_string_lossy()).ok().flatten();
        let filed_version = row
            .as_ref()
            .and_then(|row| row.get("version").and_then(Value::as_str))
            .map(str::to_string);
        // Already there, and the version on disk is the version shipped.
        if !force
            && target.is_file()
            && row.is_some()
            && (entry.version.is_none() || filed_version.as_deref() == entry.version)
        {
            skipped.push(json!(entry.filename));
            continue;
        }
        let Some(source) = vendored_source(entry) else {
            failed.push(json!({ "filename": entry.filename, "error": "not shipped with this installation" }));
            continue;
        };
        // A folder left over from a run as another user is read-only to us;
        // the same bytes being there already makes rewriting pointless.
        if let Err(e) = std::fs::copy(&source, &target) {
            if !same_bytes(&source, &target) {
                failed.push(json!({ "filename": entry.filename, "error": e.to_string() }));
                continue;
            }
        }
        let filed = match file_into_library(state, &target, Some(entry.console_type), None, entry.version) {
            Ok(filed) => filed,
            Err(e) => {
                failed.push(json!({ "filename": entry.filename, "error": e.to_string() }));
                continue;
            }
        };
        state.log("info", format!("Added the app's own payload: {}", entry.filename));
        added.push(json!({ "filename": entry.filename, "size": filed.get("size") }));
    }
    json!({ "added": added, "skipped": skipped, "failed": failed })
}

fn same_bytes(a: &std::path::Path, b: &std::path::Path) -> bool {
    match (std::fs::metadata(a), std::fs::metadata(b)) {
        (Ok(one), Ok(two)) if one.len() == two.len() => {
            matches!((std::fs::read(a), std::fs::read(b)), (Ok(one), Ok(two)) if one == two)
        }
        _ => false,
    }
}

// ── Updating one from its release ──────────────────────────────────────────

/// The owner, the repository and the tag a stored source URL names, when it
/// is a GitHub release URL at all.
fn release_url_parts(url: &str) -> Option<(String, String, Option<String>)> {
    let parsed = reqwest::Url::parse(url).ok()?;
    if parsed.host_str() != Some("github.com") {
        return None;
    }
    let parts: Vec<&str> = parsed
        .path_segments()
        .into_iter()
        .flatten()
        .filter(|part| !part.is_empty())
        .collect();
    if parts.len() < 3 || parts[2] != "releases" {
        return None;
    }
    // .../releases/download/<tag>/<asset> or .../releases/tag/<tag>
    let tag = match parts.get(3) {
        Some(&"download") | Some(&"tag") => parts.get(4).map(|tag| tag.to_string()),
        _ => None,
    };
    Some((parts[0].to_string(), parts[1].to_string(), tag))
}

/// `GET /api/payloads/{id}/check-update` - whether the release it came from
/// has a newer tag than the copy here.
pub async fn check_update(state: Shared, Path(id): Path<i64>) -> Response {
    let payload = match state.db.payload(id) {
        Ok(Some(payload)) => payload,
        Ok(None) => return fail(StatusCode::NOT_FOUND, "Payload not found"),
        Err(e) => return fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    };
    let Some(source) = payload.get("source_url").and_then(Value::as_str) else {
        return ok(json!({ "success": false, "error": "No source URL" }));
    };
    let Some((owner, repo, _)) = release_url_parts(source) else {
        return ok(json!({ "success": false, "error": "Not a releases URL" }));
    };
    let release = match release(&owner, &repo, None).await {
        Ok(release) => release,
        Err(e) => return fail(StatusCode::BAD_GATEWAY, e),
    };
    let newest = release
        .get("tag_name")
        .and_then(Value::as_str)
        .unwrap_or("latest");
    let current = payload.get("version").and_then(Value::as_str);
    if current == Some(newest) {
        return ok(json!({
            "success": true, "updateAvailable": false,
            "currentVersion": current, "newVersion": Value::Null,
        }));
    }
    ok(json!({
        "success": true, "updateAvailable": true,
        "currentVersion": current, "newVersion": newest,
    }))
}

/// `PUT /api/payloads/{id}/update` - fetches the newest release's asset for
/// this payload and writes it over the copy here.
pub async fn update(state: Shared, Path(id): Path<i64>) -> Response {
    let payload = match state.db.payload(id) {
        Ok(Some(payload)) => payload,
        Ok(None) => return fail(StatusCode::NOT_FOUND, "Payload not found"),
        Err(e) => return fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    };
    let Some(source) = payload
        .get("source_url")
        .and_then(Value::as_str)
        .map(str::to_string)
    else {
        return fail(StatusCode::BAD_REQUEST, "Payload has no source URL");
    };
    let filename = payload
        .get("filename")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let Some(dir) = state.payloads_dir.clone() else {
        return fail(
            StatusCode::NOT_IMPLEMENTED,
            "This build has nowhere to keep payloads",
        );
    };

    let mut url = source.clone();
    let mut name = filename.clone();
    let mut version: Option<String> = None;
    if let Some((owner, repo, old_tag)) = release_url_parts(&source) {
        let release = match release(&owner, &repo, None).await {
            Ok(release) => release,
            Err(e) => return fail(StatusCode::BAD_GATEWAY, e),
        };
        let newest = release
            .get("tag_name")
            .and_then(Value::as_str)
            .unwrap_or("latest")
            .to_string();
        if payload.get("version").and_then(Value::as_str) == Some(newest.as_str()) {
            return ok(json!({
                "success": false, "error": "No newer version available",
                "currentVersion": newest, "newVersion": Value::Null,
            }));
        }
        let assets = release
            .get("assets")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        match rules::pick_release_asset(&assets, &filename) {
            Some(asset) => {
                url = asset
                    .get("browser_download_url")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                name = asset
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or(&filename)
                    .to_string();
            }
            None if !assets.is_empty() => {
                return fail(
                    StatusCode::CONFLICT,
                    format!("Release {newest} has no asset matching {filename} - update it manually"),
                )
            }
            // No assets listed at all: try the same URL with the new tag.
            None => {
                if let Some(old_tag) = old_tag {
                    url = url.replace(
                        &format!("/releases/download/{old_tag}/"),
                        &format!("/releases/download/{newest}/"),
                    );
                }
            }
        }
        version = Some(newest);
    }

    let parsed = match reqwest::Url::parse(&url) {
        Ok(parsed) if allowed_github_url(&parsed) => parsed,
        _ => return fail(StatusCode::BAD_REQUEST, "Only HTTPS GitHub URLs are supported"),
    };
    let archive = name.to_ascii_lowercase().ends_with(".zip");
    let bytes = match github_bytes(&parsed, if archive { MAX_ARCHIVE } else { MAX_PAYLOAD }).await {
        Ok(bytes) => bytes,
        Err(e) => return fail(StatusCode::BAD_GATEWAY, e),
    };
    // An archive holds the payload: take the entry that replaces this file.
    let (name, data) = if archive || bytes.starts_with(b"PK\x03\x04") {
        let files = match archive_files(bytes) {
            Ok(files) => files,
            Err(e) => return fail(StatusCode::BAD_GATEWAY, e),
        };
        let listed: Vec<Value> = files.iter().map(|(name, _)| json!({ "name": name })).collect();
        let Some(chosen) = rules::pick_release_asset(&listed, &filename)
            .and_then(|asset| asset.get("name").and_then(Value::as_str))
            .map(str::to_string)
        else {
            return fail(
                StatusCode::CONFLICT,
                format!("the archive holds nothing that replaces {filename} - update it manually"),
            );
        };
        match files.into_iter().find(|(name, _)| *name == chosen) {
            Some(found) => found,
            None => return fail(StatusCode::BAD_GATEWAY, "the archive could not be read"),
        }
    } else {
        let Some(name) = safe_filename(&name) else {
            return fail(StatusCode::BAD_REQUEST, "Invalid payload filename");
        };
        (name, bytes)
    };

    let file = dir.join(&name);
    if let Err(e) = std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(&file, &data)) {
        return fail(StatusCode::INTERNAL_SERVER_ERROR, e);
    }
    // A release that renamed the file leaves the old one behind otherwise.
    if name != filename && !filename.is_empty() {
        let _ = std::fs::remove_file(dir.join(&filename));
    }
    let updated = Payload {
        name: name.clone(),
        filename: name.clone(),
        filepath: file.to_string_lossy().to_string(),
        size: data.len() as i64,
        sha256: Some(hex::encode(<sha2::Sha256 as sha2::Digest>::digest(&data))),
        console_type: payload
            .get("console_type")
            .and_then(Value::as_str)
            .map(str::to_string),
        source_url: Some(url),
        version: version.clone(),
    };
    if let Err(e) = state.db.update_payload(id, &updated) {
        return fail(StatusCode::INTERNAL_SERVER_ERROR, e);
    }
    state.log(
        "info",
        format!(
            "Payload updated: {name}{}",
            match &version {
                Some(version) => format!(" ({version})"),
                None => String::new(),
            }
        ),
    );
    ok(json!({
        "success": true,
        "name": name,
        "size": data.len(),
        "version": version,
    }))
}

/// Which console a payload belongs to, when the name did not say.
pub async fn set_console_type(state: Shared, Path(id): Path<i64>, Json(body): Json<Value>) -> Response {
    let console_type = body
        .get("console_type")
        .and_then(Value::as_str)
        .map(str::to_ascii_lowercase)
        .filter(|t| t == "ps4" || t == "ps5");
    match state.db.set_payload_console_type(id, console_type.as_deref()) {
        Ok(()) => ok(json!({ "success": true })),
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

/// Removes a payload from the library and from the folder.
pub async fn remove(state: Shared, Path(id): Path<i64>) -> Response {
    let payload = match state.db.payload(id) {
        Ok(Some(payload)) => payload,
        Ok(None) => return fail(StatusCode::NOT_FOUND, "No such payload"),
        Err(e) => return fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    };
    if let Some(path) = payload.get("filepath").and_then(Value::as_str) {
        // Only ever a file this build put there.
        if inside_payloads_dir(&state, path) {
            let _ = std::fs::remove_file(path);
        }
    }
    match state.db.delete_payload(id) {
        Ok(()) => ok(json!({ "success": true })),
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

/// `POST /api/ps5/send` - hands a payload to a console's loader.
pub async fn send(state: Shared, Json(body): Json<Value>) -> Response {
    let Some(ip) = body.get("ip").and_then(Value::as_str).map(str::to_string) else {
        return fail(StatusCode::BAD_REQUEST, "IP and filepath required");
    };
    let Some(filepath) = body.get("filepath").and_then(Value::as_str).map(str::to_string) else {
        return fail(StatusCode::BAD_REQUEST, "IP and filepath required");
    };
    if ip.parse::<std::net::IpAddr>().is_err() {
        return fail(StatusCode::BAD_REQUEST, "Invalid IP address");
    }
    // A payload comes from the library, never from an arbitrary host path: the
    // caller is a web page, and this reads a file and sends it off the machine.
    if !inside_payloads_dir(&state, &filepath) {
        return fail(
            StatusCode::BAD_REQUEST,
            "filepath must be inside the payloads folder",
        );
    }
    let console_type = state
        .db
        .profile_by_ip(&ip)
        .ok()
        .flatten()
        .and_then(|p| p.get("console_type").and_then(Value::as_str).map(str::to_string));
    let port = body
        .get("port")
        .and_then(|p| p.as_u64().or_else(|| p.as_str().and_then(|s| s.parse().ok())))
        .and_then(|p| u16::try_from(p).ok())
        .unwrap_or_else(|| rules::default_port(console_type.as_deref()));

    let sent = tokio::task::spawn_blocking(move || {
        let bytes = std::fs::read(&filepath)?;
        probe::send_elf(&ip, port, &bytes).map(|said| (said, port))
    })
    .await;
    match sent {
        Ok(Ok((said, port))) => {
            state.log("info", format!("Payload sent to port {port}"));
            ok(json!({
                "success": true,
                "message": format!("Sent to port {port}"),
                "output": said,
            }))
        }
        Ok(Err(e)) => fail(StatusCode::BAD_GATEWAY, e),
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

/// Sends one saved payload by its library id, as the Payloads and Remote Play tabs request.
pub async fn send_id(state: Shared, Path(id): Path<i64>, Json(body): Json<Value>) -> Response {
    let payload = match state.db.payload(id) {
        Ok(Some(payload)) => payload,
        Ok(None) => return fail(StatusCode::NOT_FOUND, "Payload not found"),
        Err(e) => return fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    };
    let Some(path) = payload.get("filepath").and_then(Value::as_str) else {
        return fail(StatusCode::NOT_FOUND, "Payload file not found on disk");
    };
    let Some(dir) = state.payloads_dir.as_ref() else {
        return fail(StatusCode::NOT_FOUND, "Payload file not found on disk");
    };
    let current = if std::path::Path::new(path).is_file() {
        PathBuf::from(path)
    } else {
        dir.join(std::path::Path::new(path).file_name().unwrap_or_default())
    };
    if !inside_payloads_dir(&state, &current.to_string_lossy()) {
        return fail(StatusCode::NOT_FOUND, "Payload file not found on disk");
    }
    let name = payload
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_ascii_lowercase();
    let requested = body
        .get("port")
        .and_then(|p| p.as_u64().or_else(|| p.as_str().and_then(|s| s.parse().ok())))
        .and_then(|p| u16::try_from(p).ok());
    let port = payload_port(
        &name,
        payload.get("console_type").and_then(Value::as_str),
        requested,
    );
    let request = json!({ "ip": body.get("ip"), "filepath": current, "port": port });
    send(state, Json(request)).await
}

/// Sends bytes from the log viewer to a loader without saving a library row.
pub async fn send_raw(Json(body): Json<Value>) -> Response {
    let Some(ip) = body
        .get("ip")
        .and_then(Value::as_str)
        .filter(|s| s.parse::<std::net::IpAddr>().is_ok())
    else {
        return fail(StatusCode::BAD_REQUEST, "Invalid IP address");
    };
    let Some(data) = body.get("data").and_then(Value::as_str).and_then(base64_decode) else {
        return fail(StatusCode::BAD_REQUEST, "IP, port, and data required");
    };
    let name = body
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_ascii_lowercase();
    let requested = body
        .get("port")
        .and_then(Value::as_u64)
        .and_then(|p| u16::try_from(p).ok());
    let port = payload_port(&name, None, requested);
    let ip = ip.to_string();
    match tokio::task::spawn_blocking(move || probe::send_elf(&ip, port, &data)).await {
        Ok(Ok(output)) => {
            ok(json!({"success": true, "message": format!("Sent to port {port}"), "output": output}))
        }
        Ok(Err(e)) => fail(StatusCode::BAD_GATEWAY, e),
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

fn payload_port(name: &str, console_type: Option<&str>, requested: Option<u16>) -> u16 {
    if name.ends_with(".lua") {
        9026
    } else if name.ends_with(".bin") || console_type == Some("ps4") {
        9020
    } else {
        requested.unwrap_or(9021)
    }
}

// ── The folder and the table ────────────────────────────────────────────────

/// Files in the payloads folder that the table does not know yet.
fn scan(state: &crate::state::State) -> anyhow::Result<usize> {
    let Some(dir) = state.payloads_dir.clone() else {
        return Ok(0);
    };
    if !dir.is_dir() {
        return Ok(0);
    }
    let mut filed = 0;
    for entry in std::fs::read_dir(&dir)? {
        let path = entry?.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !rules::is_payload(name) {
            continue;
        }
        let known = state.db.payload_by_path(&path.to_string_lossy())?.is_some();
        if known {
            continue;
        }
        let console_type = rules::infer_console_type(name);
        file_into_library(state, &path, console_type, None, None)?;
        filed += 1;
    }
    Ok(filed)
}

/// Files one payload: writes the row and answers with it.
fn file_into_library(
    state: &crate::state::State,
    file: &std::path::Path,
    console_type: Option<&str>,
    source_url: Option<&str>,
    version: Option<&str>,
) -> anyhow::Result<Value> {
    let filename = file
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| anyhow::anyhow!("that file has no name"))?
        .to_string();
    let bytes = std::fs::read(file)?;
    let payload = Payload {
        name: filename.clone(),
        filename,
        filepath: file.to_string_lossy().to_string(),
        size: bytes.len() as i64,
        sha256: Some(hex::encode(<sha2::Sha256 as sha2::Digest>::digest(&bytes))),
        console_type: console_type.map(str::to_string),
        source_url: source_url.map(str::to_string),
        version: version.map(str::to_string),
    };
    // A file that is filed again - fetched anew, or one of the app's own put
    // back in place - is the same payload, not a second row for one file.
    let existing = state
        .db
        .payload_by_path(&payload.filepath)?
        .and_then(|row| row.get("id").and_then(Value::as_i64));
    let id = match existing {
        Some(id) => {
            state.db.update_payload(id, &payload)?;
            id
        }
        None => state.db.save_payload(&payload)?,
    };
    state
        .db
        .payload(id)?
        .ok_or_else(|| anyhow::anyhow!("the payload was not filed"))
}

/// Whether a path is a file this build keeps, with no way out of the folder.
fn inside_payloads_dir(state: &crate::state::State, path: &str) -> bool {
    let Some(dir) = state.payloads_dir.as_ref() else {
        return false;
    };
    let Ok(dir) = dir.canonicalize() else { return false };
    // canonicalize follows symlinks too, so a link inside the folder cannot
    // point at something outside it.
    match PathBuf::from(path).canonicalize() {
        Ok(file) => file.starts_with(&dir) && file.is_file(),
        Err(_) => false,
    }
}

/// A name that cannot escape the folder: one path component, nothing else.
pub(crate) fn safe_filename(name: &str) -> Option<String> {
    let path = PathBuf::from(name);
    let mut components = path.components();
    match (components.next(), components.next()) {
        (Some(Component::Normal(part)), None) => part.to_str().map(str::to_string),
        _ => None,
    }
}

/// base64, without a crate for it: the browser sends standard base64.
fn base64_decode(text: &str) -> Option<Vec<u8>> {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut value: u32 = 0;
    let mut bits = 0;
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    for byte in text.bytes() {
        if byte == b'=' || byte.is_ascii_whitespace() {
            continue;
        }
        let index = TABLE.iter().position(|c| *c == byte)? as u32;
        value = (value << 6) | index;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((value >> bits) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_name_cannot_reach_out_of_the_folder() {
        assert_eq!(safe_filename("etaHEN.elf").as_deref(), Some("etaHEN.elf"));
        assert!(safe_filename("../etaHEN.elf").is_none());
        assert!(safe_filename("sub/etaHEN.elf").is_none());
        assert!(safe_filename("/etc/passwd").is_none());
    }

    #[test]
    fn base64_comes_back_as_the_bytes_that_went_in() {
        assert_eq!(base64_decode("aGVsbG8=").as_deref(), Some(&b"hello"[..]));
        assert_eq!(base64_decode("").as_deref(), Some(&b""[..]));
        // Whitespace from a data URL split is not a reason to refuse it.
        assert_eq!(base64_decode("aGVs\nbG8=").as_deref(), Some(&b"hello"[..]));
        assert!(base64_decode("not base64!").is_none());
    }

    #[test]
    fn payload_format_selects_loader_port() {
        assert_eq!(payload_port("tool.lua", None, Some(9021)), 9026);
        assert_eq!(payload_port("tool.bin", None, Some(9021)), 9020);
        assert_eq!(payload_port("tool.elf", Some("ps4"), Some(9021)), 9020);
        assert_eq!(payload_port("tool.elf", Some("ps5"), Some(1234)), 1234);
    }
}
