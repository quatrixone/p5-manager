//! The user's own input scripts: the button presses an autoload step plays
//! back through Remote Play. The core keeps them; playing one needs Remote
//! Play, which is a separate process.

use crate::reply::{fail, ok};
use crate::state::Shared;
use axum::extract::{Path, Query};
use axum::http::StatusCode;
use axum::response::Response;
use axum::Json;
use serde_json::{json, Value};
use std::collections::HashMap;

/// How long a script may be, as the marketplace's own check has it.
const MAX_SCRIPT: usize = 20_000;

pub async fn list(state: Shared) -> Response {
    match state.db.input_scripts() {
        Ok(scripts) => ok(Value::Array(scripts)),
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

/// The curated scripts, from the marketplace's own list. A copy is kept on
/// disk, so a console can be brought up with no network.
pub async fn builtin(state: Shared, Query(query): Query<HashMap<String, String>>) -> Response {
    let refresh = query.get("refresh").is_some_and(|value| value == "1");
    match crate::builtins::read(&state, "inputScripts.json", refresh).await {
        Ok(scripts) => {
            let wanted = query
                .get("console_type")
                .map(String::as_str)
                .filter(|kind| !kind.is_empty());
            // A script that says which console it is for is only for that one.
            let list: Vec<Value> = scripts
                .as_array()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .filter(
                    |entry| match (wanted, entry.get("console_type").and_then(Value::as_str)) {
                        (Some(wanted), Some(kind)) => kind == wanted,
                        _ => true,
                    },
                )
                .collect();
            ok(Value::Array(list))
        }
        Err(e) => fail(StatusCode::BAD_GATEWAY, e),
    }
}

/// `PUT /api/input-scripts/builtin/{id}` - the script of one curated entry,
/// as the user edited it. Kept as an override, so a later update to the
/// curated list still reaches everything else about it.
pub async fn edit_builtin_one(state: Shared, Path(id): Path<String>, Json(body): Json<Value>) -> Response {
    let Some(script) = body
        .get("script")
        .and_then(Value::as_str)
        .filter(|script| script.len() <= MAX_SCRIPT)
    else {
        return fail(
            StatusCode::BAD_REQUEST,
            format!("script must be text, at most {MAX_SCRIPT} characters"),
        );
    };
    let mut list = match crate::builtins::read(&state, "inputScripts.json", false).await {
        Ok(list) => list,
        Err(e) => return fail(StatusCode::BAD_GATEWAY, e),
    };
    let found = list
        .as_array_mut()
        .into_iter()
        .flatten()
        .filter_map(Value::as_object_mut)
        .find(|entry| entry.get("id").and_then(Value::as_str) == Some(id.as_str()))
        .map(|entry| entry.insert("script".into(), json!(script)));
    if found.is_none() {
        return fail(StatusCode::NOT_FOUND, "Marketplace script not found");
    }
    match crate::builtins::write_overrides(&state, "inputScripts.json", &list).await {
        Ok(()) => ok(json!({ "success": true })),
        Err(e) => fail(StatusCode::BAD_REQUEST, e),
    }
}

/// An edit to one of them. Only the fields the user changed are kept, so a
/// later update to the list still reaches the fields they left alone.
pub async fn edit_builtin(state: Shared, Json(body): Json<Value>) -> Response {
    let list = body.get("scripts").unwrap_or(&body);
    match crate::builtins::write_overrides(&state, "inputScripts.json", list).await {
        Ok(()) => ok(json!({ "success": true })),
        Err(e) => fail(StatusCode::BAD_REQUEST, e),
    }
}

pub async fn one(state: Shared, Path(id): Path<i64>) -> Response {
    match state.db.input_script(id) {
        Ok(Some(script)) => ok(script),
        Ok(None) => fail(StatusCode::NOT_FOUND, "Script not found"),
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

/// The name, the script and which console it is for, checked.
fn fields(body: &Value) -> Result<(String, String, Option<String>), String> {
    let name = body
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .ok_or("name and script required")?;
    let script = body
        .get("script")
        .and_then(Value::as_str)
        .filter(|script| !script.trim().is_empty())
        .ok_or("name and script required")?;
    if script.len() > MAX_SCRIPT {
        return Err(format!("the script is longer than {MAX_SCRIPT} characters"));
    }
    let console_type = body
        .get("console_type")
        .and_then(Value::as_str)
        .map(str::to_ascii_lowercase)
        .filter(|kind| kind == "ps4" || kind == "ps5");
    Ok((name.to_string(), script.to_string(), console_type))
}

pub async fn create(state: Shared, Json(body): Json<Value>) -> Response {
    let (name, script, console_type) = match fields(&body) {
        Ok(fields) => fields,
        Err(e) => return fail(StatusCode::BAD_REQUEST, e),
    };
    match state
        .db
        .save_input_script(&name, &script, console_type.as_deref())
    {
        Ok(id) => {
            state.log("info", format!("Created input script: {name}"));
            ok(json!({ "success": true, "id": id }))
        }
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

pub async fn update(state: Shared, Path(id): Path<i64>, Json(body): Json<Value>) -> Response {
    let (name, script, console_type) = match fields(&body) {
        Ok(fields) => fields,
        Err(e) => return fail(StatusCode::BAD_REQUEST, e),
    };
    match state
        .db
        .update_input_script(id, &name, &script, console_type.as_deref())
    {
        Ok(true) => ok(json!({ "success": true })),
        Ok(false) => fail(StatusCode::NOT_FOUND, "Script not found"),
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

pub async fn remove(state: Shared, Path(id): Path<i64>) -> Response {
    match state.db.delete_input_script(id) {
        Ok(true) => ok(json!({ "success": true })),
        Ok(false) => fail(StatusCode::NOT_FOUND, "Script not found"),
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}
