//! PS5 Dump Forge on the console: whether it runs, starting it with the
//! payload this build carries, stopping it when it is idle, and passing the
//! web UI's own calls straight through to its API.

use crate::reply::{fail, ok};
use crate::state::Shared;
use axum::body::Body;
use axum::extract::{Path, Request};
use axum::http::header;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use p5_console::{forge, probe};
use serde_json::{json, Value};
use std::time::Duration;

pub async fn status(state: Shared, Path(ip): Path<String>) -> Response {
    let probe_ip = ip.clone();
    let (running, loader) = tokio::task::spawn_blocking(move || {
        (
            probe::port_open(&probe_ip, forge::FORGE_PORT, Duration::from_millis(1500)),
            probe::port_open(&probe_ip, probe::ELF_LOADER_PORT, Duration::from_millis(1500)),
        )
    })
    .await
    .unwrap_or((false, false));

    let mut answer = json!({
        "running": running,
        "loader": loader,
        "installed": state.forge_elf.as_ref().map(|p| p.exists()).unwrap_or(false),
        "url": format!("http://{ip}:{}/", forge::FORGE_PORT),
        "source": "https://github.com/quer3q/ps5-dump-forge",
    });
    if running {
        if let Ok((200, text)) = forge::request(&state.http, &ip, "session", "GET", None).await {
            if let Ok(session) = serde_json::from_str::<Value>(&text) {
                answer["session"] = session;
            }
        }
    }
    ok(answer)
}

pub async fn start(state: Shared, Path(ip): Path<String>) -> Response {
    let already = {
        let ip = ip.clone();
        tokio::task::spawn_blocking(move || {
            probe::port_open(&ip, forge::FORGE_PORT, Duration::from_millis(1500))
        })
        .await
        .unwrap_or(false)
    };
    if already {
        return ok(json!({ "success": true, "already_running": true }));
    }
    let Some(elf) = state.forge_elf.clone().filter(|p| p.exists()) else {
        return fail(
            StatusCode::NOT_IMPLEMENTED,
            "This build carries no PS5 Dump Forge payload - start it on the console, and everything here works against it",
        );
    };
    let send_ip = ip.clone();
    let sent = tokio::task::spawn_blocking(move || {
        let bytes = std::fs::read(&elf)?;
        probe::send_elf(&send_ip, probe::ELF_LOADER_PORT, &bytes)
    })
    .await;
    match sent {
        Ok(Ok(_)) => {}
        Ok(Err(e)) => return fail(StatusCode::BAD_GATEWAY, e),
        Err(e) => return fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
    // It takes a few seconds to come up; the caller wants to know that it did.
    for _ in 0..40 {
        tokio::time::sleep(Duration::from_millis(700)).await;
        let probe_ip = ip.clone();
        let up = tokio::task::spawn_blocking(move || {
            probe::port_open(&probe_ip, forge::FORGE_PORT, Duration::from_secs(1))
        })
        .await
        .unwrap_or(false);
        if up {
            return ok(json!({ "success": true }));
        }
    }
    fail(
        StatusCode::GATEWAY_TIMEOUT,
        format!(
            "Sent PS5 Dump Forge but its API did not come up on port {} in time",
            forge::FORGE_PORT
        ),
    )
}

pub async fn stop(state: Shared, Path(ip): Path<String>) -> Response {
    // Only when idle, so a running conversion is never cut off.
    match forge::request(&state.http, &ip, "quit", "POST", Some(json!({ "if_idle": true }))).await {
        Ok((code, text)) if (200..300).contains(&code) => {
            let _ = text;
            ok(json!({ "success": true }))
        }
        Ok((_, text)) => fail(
            StatusCode::CONFLICT,
            format!(
                "PS5 Dump Forge did not stop: {}",
                text.chars().take(200).collect::<String>()
            ),
        ),
        Err(_) => fail(
            StatusCode::BAD_GATEWAY,
            format!("PS5 Dump Forge is not reachable on {ip}:{}", forge::FORGE_PORT),
        ),
    }
}

pub async fn passthrough(
    state: Shared,
    Path((ip, tail)): Path<(String, String)>,
    request: Request,
) -> Response {
    let method = request.method().as_str().to_string();
    let body = axum::body::to_bytes(request.into_body(), 4 * 1024 * 1024)
        .await
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
    match forge::request(&state.http, &ip, &tail, &method, body).await {
        Ok((code, text)) => (
            StatusCode::from_u16(code).unwrap_or(StatusCode::OK),
            [(header::CONTENT_TYPE, "application/json")],
            Body::from(text),
        )
            .into_response(),
        Err(e) => fail(StatusCode::BAD_GATEWAY, e),
    }
}
