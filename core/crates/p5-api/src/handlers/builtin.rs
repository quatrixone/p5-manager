//! The editor for the curated lists (the hidden Settings panel): read one,
//! write one, and undo the last write. The lists themselves come from the
//! marketplace, so an edit here is kept as an override - `crate::builtins`
//! does that part.

use crate::reply::{fail, ok};
use crate::state::Shared;
use axum::extract::Path;
use axum::http::StatusCode;
use axum::response::Response;
use axum::Json;
use serde_json::{json, Value};

/// How large an edited list may be.
const MAX_BYTES: usize = 256 * 1024;

/// What each list is, for the panel that lists them.
fn about(name: &str) -> Option<(&'static str, &'static str)> {
    match name {
        "payloads.json" => Some((
            "Default Payloads",
            "Payloads fetched on startup. Each entry has filename + url + console_type + port + tag + description.",
        )),
        "templates.json" => Some((
            "Autoload Templates",
            "Sequence templates shown in the Autoload \"Templates\" panel.",
        )),
        "inputScripts.json" => Some((
            "Built-in Input Scripts",
            "Script Runner macros (Restart PS5, Rest Mode, …).",
        )),
        _ => None,
    }
}

pub async fn files(state: Shared) -> Response {
    let _ = &state;
    let files: Vec<Value> = p5_domain::builtins::LISTS
        .iter()
        .filter_map(|name| {
            let (title, description) = about(name)?;
            Some(json!({
                "name": name,
                "title": title,
                "description": description,
                "format": "json",
                // Every one of them is the marketplace's; the core ships none.
                "source": "marketplace",
                "exists": true,
                "size": 0,
                "mtime": Value::Null,
            }))
        })
        .collect();
    ok(json!({ "dir": "marketplace", "files": files }))
}

pub async fn one(state: Shared, Path(name): Path<String>) -> Response {
    if about(&name).is_none() {
        return fail(StatusCode::BAD_REQUEST, format!("File not editable: {name}"));
    }
    match crate::builtins::read(&state, &name, false).await {
        Ok(list) => {
            let content = serde_json::to_string_pretty(&list).unwrap_or_else(|_| "[]".into());
            ok(json!({
                "name": name,
                "content": content,
                "size": content.len(),
                "mtime": Value::Null,
                "source": "marketplace",
            }))
        }
        Err(e) => fail(StatusCode::BAD_GATEWAY, e),
    }
}

pub async fn save(state: Shared, Path(name): Path<String>, Json(body): Json<Value>) -> Response {
    if about(&name).is_none() {
        return fail(StatusCode::BAD_REQUEST, format!("File not editable: {name}"));
    }
    let Some(content) = body.get("content").and_then(Value::as_str) else {
        return fail(StatusCode::BAD_REQUEST, "`content` must be a string");
    };
    if content.len() > MAX_BYTES {
        return fail(
            StatusCode::PAYLOAD_TOO_LARGE,
            format!("File exceeds {MAX_BYTES} bytes"),
        );
    }
    let parsed: Value = match serde_json::from_str(content) {
        Ok(parsed) => parsed,
        Err(e) => return fail(StatusCode::BAD_REQUEST, format!("Invalid JSON: {e}")),
    };
    if !parsed.is_array() {
        return fail(StatusCode::BAD_REQUEST, "The file has to be a JSON array");
    }
    match crate::builtins::write_overrides(&state, &name, &parsed).await {
        Ok(()) => {
            state.log(
                "info",
                format!("Built-in updated: {name} ({} bytes)", content.len()),
            );
            ok(json!({ "success": true, "size": content.len(), "mtime": Value::Null }))
        }
        Err(e) => fail(StatusCode::BAD_REQUEST, e),
    }
}

/// The one level of undo the panel offers.
pub async fn restore(state: Shared, Path(name): Path<String>) -> Response {
    match crate::builtins::restore_overrides(&state, &name) {
        Ok(()) => {
            state.log("info", format!("Built-in restored from backup: {name}"));
            ok(json!({ "success": true, "mtime": Value::Null }))
        }
        Err(e) => fail(StatusCode::NOT_FOUND, e),
    }
}
