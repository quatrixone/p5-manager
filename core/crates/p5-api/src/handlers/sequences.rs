//! Autoload: the sequences the user saved, and the runs of them. A sequence
//! is a list of steps against one console; `crate::sequences` runs them.

use crate::reply::{fail, ok};
use crate::state::Shared;
use axum::extract::Path;
use axum::http::StatusCode;
use axum::response::Response;
use axum::Json;
use p5_domain::sequence as rules;
use p5_store::Sequence;
use serde_json::{json, Value};

pub async fn list(state: Shared) -> Response {
    match state.db.sequences() {
        Ok(sequences) => ok(Value::Array(sequences)),
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

pub async fn one(state: Shared, Path(id): Path<i64>) -> Response {
    match state.db.sequence(id) {
        Ok(Some(sequence)) => ok(sequence),
        Ok(None) => fail(StatusCode::NOT_FOUND, "Sequence not found"),
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

/// A sequence as it arrives from the builder, checked.
fn from_body(body: &Value) -> Result<Sequence, String> {
    let name = body
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .ok_or("name and steps required")?;
    let steps = body.get("steps").ok_or("name and steps required")?;
    rules::validate(steps)?;
    let trigger = rules::normalize_trigger(body.get("autoTrigger").and_then(Value::as_str));
    Ok(Sequence {
        profile_id: body.get("profileId").and_then(|id| {
            id.as_i64()
                .or_else(|| id.as_str().and_then(|text| text.parse().ok()))
        }),
        name: name.to_string(),
        steps: steps.to_string(),
        schedule_cron: body
            .get("scheduleCron")
            .and_then(Value::as_str)
            .filter(|cron| !cron.is_empty())
            .map(str::to_string),
        schedule_enabled: body
            .get("scheduleEnabled")
            .and_then(p5_domain::profile::truthy)
            .unwrap_or(false),
        // The settings of a trigger are only kept when there is one.
        auto_trigger_config: trigger.map(|_| {
            rules::TriggerConfig::parse(
                body.get("autoTriggerConfig")
                    .map(|config| match config.as_str() {
                        Some(text) => text.to_string(),
                        None => config.to_string(),
                    })
                    .as_deref(),
            )
            .to_json()
            .to_string()
        }),
        auto_trigger: trigger.map(str::to_string),
    })
}

pub async fn create(state: Shared, Json(body): Json<Value>) -> Response {
    let sequence = match from_body(&body) {
        Ok(sequence) => sequence,
        Err(e) => return fail(StatusCode::BAD_REQUEST, e),
    };
    match state.db.save_sequence(&sequence) {
        Ok(id) => {
            state.log("info", format!("Created sequence: {}", sequence.name));
            ok(json!({ "success": true, "id": id }))
        }
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

pub async fn update(state: Shared, Path(id): Path<i64>, Json(body): Json<Value>) -> Response {
    let sequence = match from_body(&body) {
        Ok(sequence) => sequence,
        Err(e) => return fail(StatusCode::BAD_REQUEST, e),
    };
    match state.db.update_sequence(id, &sequence) {
        Ok(true) => {
            state.log("info", format!("Updated sequence: {}", sequence.name));
            ok(json!({ "success": true }))
        }
        Ok(false) => fail(StatusCode::NOT_FOUND, "Sequence not found"),
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

pub async fn remove(state: Shared, Path(id): Path<i64>) -> Response {
    match state.db.delete_sequence(id) {
        Ok(_) => {
            state.log("info", format!("Deleted sequence {id}"));
            ok(json!({ "success": true }))
        }
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

pub async fn run(state: Shared, Path(id): Path<i64>) -> Response {
    match crate::sequences::start(&state, id, None) {
        Ok(answer) => ok(answer),
        Err((code, message)) => fail(
            StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            message,
        ),
    }
}

pub async fn recent_runs(state: Shared) -> Response {
    ok(Value::Array(state.runs.recent()))
}

pub async fn one_run(state: Shared, Path(run_id): Path<String>) -> Response {
    match state.runs.one(&run_id) {
        Some(run) => ok(run),
        None => fail(StatusCode::NOT_FOUND, "Run not found"),
    }
}

pub async fn cancel_run(state: Shared, Path(run_id): Path<String>) -> Response {
    if state.runs.cancel(&run_id) {
        ok(json!({ "success": true }))
    } else {
        fail(StatusCode::NOT_FOUND, "Run not found")
    }
}

/// The templates the builder offers: the curated ones, from the
/// marketplace's own list.
pub async fn templates(state: Shared) -> Response {
    match crate::builtins::read(&state, "templates.json", false).await {
        Ok(templates) => ok(json!({ "templates": templates })),
        Err(e) => fail(StatusCode::BAD_GATEWAY, e),
    }
}
