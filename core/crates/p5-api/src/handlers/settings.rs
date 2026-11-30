//! The settings, and the bundle that moves a whole setup to another
//! installation or to the phone.

use crate::reply::{fail, ok};
use crate::state::Shared;
use axum::http::StatusCode;
use axum::response::Response;
use axum::Json;
use p5_domain::bundle;
use serde_json::{json, Value};

pub async fn get(state: Shared) -> Response {
    match state.db.settings() {
        Ok(settings) => ok(Value::Object(settings)),
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

pub async fn put(state: Shared, Json(body): Json<Value>) -> Response {
    let Some(key) = body.get("key").and_then(Value::as_str).filter(|k| !k.is_empty()) else {
        return fail(StatusCode::BAD_REQUEST, "Key required");
    };
    // An object setting is stored as its JSON text, as the Node backend did.
    let value = match body.get("value") {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    };
    match state.db.set_setting(key, &value) {
        Ok(()) => {
            state.log("info", format!("Updated setting: {key}"));
            ok(json!({ "success": true }))
        }
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

/// `POST /api/settings/restart` - stop, and let whatever started this process
/// start it again: Docker on its restart policy, the launcher on code 75.
pub async fn restart(state: Shared) -> Response {
    state.log("info", "Restart requested from Settings");
    // The answer goes out first; the exit follows a moment later.
    tokio::spawn(async {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        std::process::exit(crate::handlers::update::RESTART_EXIT_CODE);
    });
    ok(json!({ "success": true }))
}

pub async fn export(state: Shared) -> Response {
    match (state.db.settings(), state.db.profiles()) {
        (Ok(settings), Ok(profiles)) => ok(bundle::build(settings, &profiles)),
        (Err(e), _) | (_, Err(e)) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

pub async fn import(state: Shared, Json(body): Json<Value>) -> Response {
    let parsed = match bundle::read(&body) {
        Ok(parsed) => parsed,
        Err(e) => return fail(StatusCode::BAD_REQUEST, e),
    };
    let mut settings = 0;
    for (key, value) in &parsed.settings {
        let text = value.as_str().unwrap_or_default();
        if let Err(e) = state.db.set_setting(key, text) {
            return fail(StatusCode::INTERNAL_SERVER_ERROR, e);
        }
        settings += 1;
    }
    let mut consoles = 0;
    for profile in &parsed.profiles {
        if let Err(e) = state.db.save_profile(profile) {
            return fail(StatusCode::INTERNAL_SERVER_ERROR, e);
        }
        consoles += 1;
    }
    state.log(
        "info",
        format!("Imported settings: {settings} settings, {consoles} console(s)"),
    );
    ok(json!({
        "success": true,
        "settings": settings,
        "consoles": consoles,
        // Autoload is not in this core yet, so its sequences are reported
        // rather than silently dropped.
        "sequences": 0,
        "skipped_sequences": parsed.sequences.len(),
    }))
}

/// Takes the whole setup off another P5 Manager on the network: the same
/// bundle its Settings page exports, fetched and imported in one step. This is
/// how a phone gets a console that was set up in Docker.
pub async fn pull(state: Shared, Json(body): Json<Value>) -> Response {
    let Some(url) = body
        .get("url")
        .and_then(Value::as_str)
        .map(|url| url.trim().trim_end_matches('/').to_string())
        .filter(|url| !url.is_empty())
    else {
        return fail(StatusCode::BAD_REQUEST, "url required");
    };
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return fail(
            StatusCode::BAD_REQUEST,
            "That is not an address this app can read",
        );
    }
    let fetched = state
        .http
        .get(format!("{url}/api/settings/export"))
        .timeout(std::time::Duration::from_secs(15))
        .send()
        .await;
    let bundle = match fetched {
        Ok(response) if response.status().is_success() => match response.json::<Value>().await {
            Ok(bundle) => bundle,
            Err(e) => {
                return fail(
                    StatusCode::BAD_GATEWAY,
                    format!("that P5 Manager answered something unreadable: {e}"),
                )
            }
        },
        Ok(response) => {
            return fail(
                StatusCode::BAD_GATEWAY,
                format!("that P5 Manager answered HTTP {}", response.status().as_u16()),
            )
        }
        Err(e) => return fail(StatusCode::BAD_GATEWAY, format!("cannot reach {url}: {e}")),
    };
    let mut answer = import(state, Json(bundle)).await;
    // Say where it came from, which is what the screen shows afterwards. A
    // header that will not encode is simply left out.
    if let Ok(value) = url.parse() {
        answer.headers_mut().insert("x-p5m-source", value);
    }
    answer
}
