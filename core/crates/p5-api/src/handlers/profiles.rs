//! The consoles the user has set up.

use crate::reply::{fail, ok};
use crate::state::Shared;
use axum::extract::Path;
use axum::http::StatusCode;
use axum::response::Response;
use axum::Json;
use serde_json::{json, Value};

pub async fn list(state: Shared) -> Response {
    match state.db.profiles() {
        Ok(profiles) => ok(Value::Array(profiles)),
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

pub async fn create(state: Shared, Json(body): Json<Value>) -> Response {
    match state.db.save_profile(&body) {
        Ok(saved) => {
            state.log(
                "info",
                format!(
                    "Console saved: {}",
                    saved.get("ip_address").and_then(Value::as_str).unwrap_or("?")
                ),
            );
            ok(saved)
        }
        Err(e) => fail(StatusCode::BAD_REQUEST, e),
    }
}

pub async fn update(state: Shared, Path(id): Path<i64>, Json(mut body): Json<Value>) -> Response {
    if let Some(object) = body.as_object_mut() {
        object.insert("id".into(), json!(id));
    }
    match state.db.save_profile(&body) {
        Ok(saved) => ok(saved),
        Err(e) => fail(StatusCode::BAD_REQUEST, e),
    }
}

pub async fn remove(state: Shared, Path(id): Path<i64>) -> Response {
    match state.db.delete_profile(id) {
        Ok(()) => ok(json!({ "success": true })),
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

pub async fn make_default(state: Shared, Path(id): Path<i64>) -> Response {
    match state.db.set_default_profile(id) {
        Ok(()) => ok(json!({ "success": true })),
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}
