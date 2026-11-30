//! What the console says about itself: whether a loader is listening, its DDP
//! answer, and waking it with the key its pairing carries.

use crate::reply::{fail, ok};
use crate::state::Shared;
use axum::extract::{Path, Query};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use p5_console::{ddp, probe};
use p5_domain::pairing;
use serde_json::{json, Value};
use std::collections::HashMap;

pub async fn status(Path(ip): Path<String>, Query(query): Query<HashMap<String, String>>) -> Response {
    let port = query.get("port").and_then(|p| p.parse::<u16>().ok());
    // Probing is blocking; it must not hold the runtime.
    match tokio::task::spawn_blocking(move || probe::status(&ip, port)).await {
        Ok(status) => ok(status),
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

pub async fn discover(Query(query): Query<HashMap<String, String>>) -> Response {
    let Some(ip) = query.get("ip").cloned() else {
        return fail(StatusCode::BAD_REQUEST, "ip required");
    };
    let found = tokio::task::spawn_blocking({
        let ip = ip.clone();
        move || probe::discover(&ip)
    })
    .await
    .unwrap_or(None);
    match found {
        Some(answer) => ok(answer),
        None => (
            StatusCode::BAD_GATEWAY,
            Json(json!({
                "success": false,
                "error": format!("no answer from {ip} - the console is off or not on the network"),
            })),
        )
            .into_response(),
    }
}

pub async fn wake(state: Shared, Json(body): Json<Value>) -> Response {
    let Some(ip) = body.get("ip").and_then(Value::as_str).map(str::to_string) else {
        return fail(StatusCode::BAD_REQUEST, "ip required");
    };
    let profile = match state.db.profile_by_ip(&ip) {
        Ok(Some(profile)) => profile,
        Ok(None) => {
            return fail(
                StatusCode::BAD_REQUEST,
                format!("{ip} is not one of the consoles here"),
            )
        }
        Err(e) => return fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    };
    let Some(raw) = profile.get("rp_user_profile").and_then(Value::as_str) else {
        return fail(
            StatusCode::BAD_REQUEST,
            "This console is not paired for Remote Play - pair it first, or import the settings from a P5 Manager",
        );
    };
    let console_type = profile.get("console_type").and_then(Value::as_str);
    let paired = match pairing::from_user_profile(raw, console_type) {
        Ok(paired) => paired,
        Err(e) => return fail(StatusCode::BAD_REQUEST, e),
    };
    let account = profile
        .get("psn_account_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let result = tokio::task::spawn_blocking(move || {
        ddp::wake(&ip, &paired.regist_key)?;
        // LAUNCH dismisses the account picker a woken console shows.
        if !account.is_empty() {
            let _ = ddp::launch(&ip, &account);
        }
        Ok::<(), anyhow::Error>(())
    })
    .await;
    match result {
        Ok(Ok(())) => ok(json!({ "success": true })),
        Ok(Err(e)) => fail(StatusCode::BAD_GATEWAY, e),
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}
