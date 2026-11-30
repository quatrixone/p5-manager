//! The whole installation as one zip, which is what Settings → Backup
//! offers: the console rows, the sequences, the settings and the payload
//! files themselves. `settings/export` is the newer, narrower bundle two
//! installations exchange; this one is a restore of everything, and reads the
//! zips older versions wrote.

use crate::reply::{fail, ok};
use crate::state::{Shared, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::Engine;
use p5_store::Payload;
use serde_json::{json, Value};
use std::io::{Cursor, Write};

/// How large a restored zip may be: the payload files are in it, and it
/// arrives as base64 inside a JSON body, so a quarter more than this has to
/// fit in memory - which is what `BODY_LIMIT` allows for.
pub const MAX_ZIP: usize = 96 * 1024 * 1024;
/// What the route accepts, base64 and all.
pub const BODY_LIMIT: usize = 140 * 1024 * 1024;

/// One payload out of a backup zip: its name and its bytes.
type PayloadFile = (String, Vec<u8>);

fn rows(state: &State) -> Result<Value, String> {
    let settings = state.db.settings().map_err(|e| e.to_string())?;
    Ok(json!({
        "version": "1.0.0",
        "timestamp": p5_domain::bundle::now_iso8601(),
        "data": {
            "profiles": state.db.profiles().map_err(|e| e.to_string())?,
            "payloads": state.db.payloads().map_err(|e| e.to_string())?,
            "sequences": state.db.sequences().map_err(|e| e.to_string())?,
            // The zip keeps a row per setting, the shape the older backups have.
            "settings": settings
                .into_iter()
                .map(|(key, value)| json!({ "key": key, "value": value }))
                .collect::<Vec<Value>>(),
        },
    }))
}

/// `GET /api/backup` - the zip itself, for the browser to save.
pub async fn export(state: Shared) -> Response {
    let backup = match rows(&state) {
        Ok(backup) => backup,
        Err(e) => return fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    };
    let built = tokio::task::spawn_blocking(move || -> Result<Vec<u8>, String> {
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file("backup.json", options)
            .map_err(|e| e.to_string())?;
        zip.write_all(
            serde_json::to_string_pretty(&backup)
                .map_err(|e| e.to_string())?
                .as_bytes(),
        )
        .map_err(|e| e.to_string())?;
        // Every payload file that is still on disk, so a restore brings the
        // library back and not only its list.
        for payload in backup["data"]["payloads"].as_array().into_iter().flatten() {
            let (Some(name), Some(path)) = (
                payload.get("filename").and_then(Value::as_str),
                payload.get("filepath").and_then(Value::as_str),
            ) else {
                continue;
            };
            let Ok(bytes) = std::fs::read(path) else { continue };
            zip.start_file(format!("payloads/{name}"), options)
                .map_err(|e| e.to_string())?;
            zip.write_all(&bytes).map_err(|e| e.to_string())?;
        }
        Ok(zip.finish().map_err(|e| e.to_string())?.into_inner())
    })
    .await;
    let bytes = match built {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(e)) => return fail(StatusCode::INTERNAL_SERVER_ERROR, e),
        Err(e) => return fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    };
    state.log("info", "Backup exported");
    (
        [
            (header::CONTENT_TYPE, "application/zip".to_string()),
            (
                header::CONTENT_DISPOSITION,
                format!(
                    "attachment; filename=\"backup-{}.zip\"",
                    p5_domain::bundle::now_iso8601()
                        .chars()
                        .take(10)
                        .collect::<String>()
                ),
            ),
        ],
        bytes,
    )
        .into_response()
}

/// `POST /api/backup` - a zip the browser read, as base64, or the plain
/// `data` an older client sent.
pub async fn import(state: Shared, Json(body): Json<Value>) -> Response {
    let mut files: Vec<PayloadFile> = Vec::new();
    let data = if let Some(encoded) = body.get("zip").and_then(Value::as_str) {
        let bytes = match base64::engine::general_purpose::STANDARD.decode(encoded.trim()) {
            Ok(bytes) if bytes.len() <= MAX_ZIP => bytes,
            Ok(_) => {
                return fail(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    format!(
                        "That backup is larger than {} MB - restore it by hand",
                        MAX_ZIP / 1_000_000
                    ),
                )
            }
            Err(e) => return fail(StatusCode::BAD_REQUEST, format!("Invalid ZIP file: {e}")),
        };
        match read_zip(bytes) {
            Ok((data, payloads)) => {
                files = payloads;
                data
            }
            Err(e) => return fail(StatusCode::BAD_REQUEST, format!("Invalid ZIP file: {e}")),
        }
    } else {
        body.get("data").cloned().unwrap_or(Value::Null)
    };
    let data = data.get("data").cloned().unwrap_or(data);
    if !data.get("profiles").is_some_and(|p| p.is_array()) {
        return fail(StatusCode::BAD_REQUEST, "Invalid backup data");
    }

    // Consoles: what the backup has replaces what is here.
    for profile in state.db.profiles().unwrap_or_default() {
        if let Some(id) = profile.get("id").and_then(Value::as_i64) {
            let _ = state.db.delete_profile(id);
        }
    }
    let mut consoles = 0;
    for profile in data["profiles"].as_array().into_iter().flatten() {
        // An id out of the old database would collide with a live one.
        let mut row = profile.clone();
        if let Some(row) = row.as_object_mut() {
            row.remove("id");
        }
        if state.db.save_profile(&row).is_ok() {
            consoles += 1;
        }
    }

    let mut sequences = 0;
    if data.get("sequences").is_some_and(|s| s.is_array()) {
        for sequence in state.db.sequences().unwrap_or_default() {
            if let Some(id) = sequence.get("id").and_then(Value::as_i64) {
                let _ = state.db.delete_sequence(id);
            }
        }
        for sequence in data["sequences"].as_array().into_iter().flatten() {
            let text = |key: &str| sequence.get(key).and_then(Value::as_str).map(str::to_string);
            let saved = p5_store::Sequence {
                // The console a sequence belonged to is gone with its id; the
                // address it names is what matches it to the new row.
                profile_id: sequence
                    .get("ip_address")
                    .and_then(Value::as_str)
                    .and_then(|ip| state.db.profile_by_ip(ip).ok().flatten())
                    .and_then(|profile| profile.get("id").and_then(Value::as_i64)),
                name: text("name").unwrap_or_default(),
                steps: text("steps").unwrap_or_else(|| "[]".into()),
                schedule_cron: text("schedule_cron"),
                schedule_enabled: sequence.get("schedule_enabled").and_then(Value::as_i64) == Some(1),
                auto_trigger: text("auto_trigger"),
                auto_trigger_config: text("auto_trigger_config"),
            };
            if saved.name.is_empty() {
                continue;
            }
            if state.db.save_sequence(&saved).is_ok() {
                sequences += 1;
            }
        }
    }

    let mut settings = 0;
    for setting in data["settings"].as_array().into_iter().flatten() {
        let (Some(key), value) = (setting.get("key").and_then(Value::as_str), setting.get("value")) else {
            continue;
        };
        let text = match value {
            Some(Value::String(text)) => text.clone(),
            Some(Value::Null) | None => String::new(),
            Some(other) => other.to_string(),
        };
        if state.db.set_setting(key, &text).is_ok() {
            settings += 1;
        }
    }

    let mut payloads = 0;
    if let Some(dir) = state.payloads_dir.clone() {
        if data.get("payloads").is_some_and(|p| p.is_array()) {
            let _ = std::fs::create_dir_all(&dir);
            for payload in state.db.payloads().unwrap_or_default() {
                if let Some(id) = payload.get("id").and_then(Value::as_i64) {
                    let _ = state.db.delete_payload(id);
                }
            }
            for payload in data["payloads"].as_array().into_iter().flatten() {
                let name = payload
                    .get("filename")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                // The name comes out of the zip, so it is the user's data:
                // one plain file name, nothing that reaches out of the folder.
                let Some(name) = super::payloads::safe_filename(name) else {
                    return fail(
                        StatusCode::BAD_REQUEST,
                        format!("Invalid payload filename: {name}"),
                    );
                };
                let file = dir.join(&name);
                if let Some((_, bytes)) = files.iter().find(|(from, _)| *from == name) {
                    if let Err(e) = std::fs::write(&file, bytes) {
                        return fail(StatusCode::INTERNAL_SERVER_ERROR, e);
                    }
                } else if !file.is_file() {
                    // Neither in the zip nor already here: nothing to file.
                    continue;
                }
                let bytes = std::fs::read(&file).unwrap_or_default();
                let row = Payload {
                    name: payload
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or(&name)
                        .to_string(),
                    filename: name.clone(),
                    filepath: file.to_string_lossy().to_string(),
                    size: bytes.len() as i64,
                    sha256: Some(hex::encode(<sha2::Sha256 as sha2::Digest>::digest(&bytes))),
                    console_type: payload
                        .get("console_type")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                        .or_else(|| p5_domain::payload::infer_console_type(&name).map(str::to_string)),
                    source_url: payload
                        .get("source_url")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    version: payload.get("version").and_then(Value::as_str).map(str::to_string),
                };
                if state.db.save_payload(&row).is_ok() {
                    payloads += 1;
                }
            }
        }
    }

    state.log(
        "info",
        format!(
            "Backup imported: {consoles} console(s), {sequences} sequence(s), {settings} setting(s), {payloads} payload(s)"
        ),
    );
    ok(json!({
        "success": true,
        "message": "Backup restored successfully",
        "profiles": consoles,
        "sequences": sequences,
        "settings": settings,
        "payloads": payloads,
    }))
}

/// `backup.json` and the payload files a backup zip holds.
fn read_zip(bytes: Vec<u8>) -> Result<(Value, Vec<PayloadFile>), String> {
    use std::io::Read;
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).map_err(|e| e.to_string())?;
    let mut data = Value::Null;
    let mut files = Vec::new();
    for index in 0..zip.len() {
        let mut entry = zip.by_index(index).map_err(|e| e.to_string())?;
        let Some(path) = entry.enclosed_name() else {
            continue;
        };
        let name = path.to_string_lossy().replace('\\', "/");
        if name == "backup.json" {
            let mut text = String::new();
            entry.read_to_string(&mut text).map_err(|e| e.to_string())?;
            data = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        } else if let Some(file) = name.strip_prefix("payloads/") {
            let Some(file) = super::payloads::safe_filename(file) else {
                continue;
            };
            let mut bytes = Vec::new();
            entry.read_to_end(&mut bytes).map_err(|e| e.to_string())?;
            files.push((file, bytes));
        }
    }
    if data.is_null() {
        return Err("that zip holds no backup.json".into());
    }
    Ok((data, files))
}
