//! The Remote Play screens: what is live on a console, opening a session,
//! ending it, the buttons the page sends, and the raw record stream a player
//! reads. `crate::remoteplay` holds the sessions; `p5rp` holds the protocol.

use crate::reply::{fail, ok};
use crate::state::{Shared, State};
use axum::extract::{Path, Query};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use p5_console::probe;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::time::Duration;

/// The console's pairing, which is what a session is opened with.
fn pairing_of(state: &State, ip: &str) -> Result<(p5_domain::pairing::Pairing, bool), String> {
    let profile = state
        .db
        .profile_by_ip(ip)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("{ip} is not one of the consoles here"))?;
    let raw = profile
        .get("rp_user_profile")
        .and_then(Value::as_str)
        .ok_or(
            "This console is not paired for Remote Play - pair it first, or import the settings from a P5 Manager",
        )?;
    let console_type = profile.get("console_type").and_then(Value::as_str);
    let paired = p5_domain::pairing::from_user_profile(raw, console_type).map_err(|e| e.to_string())?;
    Ok((paired, console_type == Some("ps4")))
}

fn ip_of(query: &HashMap<String, String>, body: Option<&Value>) -> Option<String> {
    query
        .get("ip")
        .cloned()
        .or_else(|| body.and_then(|body| body.get("ip").and_then(Value::as_str).map(str::to_string)))
        .map(|ip| ip.trim().to_string())
        .filter(|ip| ip.parse::<std::net::IpAddr>().is_ok())
}

/// Whether a session is live on a console, which the status poll reads.
pub async fn quick_status(state: Shared, Query(query): Query<HashMap<String, String>>) -> Response {
    let Some(ip) = ip_of(&query, None) else {
        return fail(StatusCode::BAD_REQUEST, "ip required");
    };
    match state.sessions.on(&ip) {
        Some(session) => ok(session),
        None => ok(json!({ "active": false, "ip": ip })),
    }
}

/// Retry countdown for a session start that is waiting out a console lock.
pub async fn retry_status(state: Shared, Query(query): Query<HashMap<String, String>>) -> Response {
    let Some(ip) = ip_of(&query, None) else {
        return fail(StatusCode::BAD_REQUEST, "ip required");
    };
    ok(state.sessions.retry_status(&ip))
}

/// Every session this core holds.
pub async fn live_status(state: Shared) -> Response {
    ok(json!({ "sessions": state.sessions.list() }))
}

/// Opens a session, or hands back the one already on that console.
pub async fn quick_start(state: Shared, Json(body): Json<Value>) -> Response {
    let Some(ip) = ip_of(&HashMap::new(), Some(&body)) else {
        return fail(StatusCode::BAD_REQUEST, "ip required");
    };
    let (paired, ps4) = match pairing_of(&state, &ip) {
        Ok(paired) => paired,
        Err(e) => return fail(StatusCode::BAD_REQUEST, e),
    };
    let wanted = crate::remoteplay::Wanted {
        ip: ip.clone(),
        regist_key: paired.regist_key,
        morning: paired.morning,
        resolution: body
            .get("resolution")
            .and_then(Value::as_str)
            .unwrap_or("720p")
            .to_string(),
        fps: body
            .get("fps")
            .and_then(Value::as_u64)
            .map(|fps| fps as u32)
            .unwrap_or(60),
        ps4,
        audio: body.get("audio").and_then(Value::as_bool).unwrap_or(true),
    };
    match crate::remoteplay::start(&state, &wanted).await {
        Ok(session) => {
            state.log("info", format!("Remote Play session open on {ip}"));
            ok(session)
        }
        Err(e) => fail(StatusCode::BAD_GATEWAY, e),
    }
}

/// Ends the session on one console.
pub async fn quick_stop(state: Shared, Json(body): Json<Value>) -> Response {
    let Some(ip) = ip_of(&HashMap::new(), Some(&body)) else {
        return fail(StatusCode::BAD_REQUEST, "ip required");
    };
    let stopped = crate::remoteplay::stop(&state, &ip).await;
    ok(json!({ "success": true, "stopped": stopped }))
}

/// Sends the helper's standby command through the live session, or opens a
/// short session if the console is not already connected.
pub async fn standby(state: Shared, Json(body): Json<Value>) -> Response {
    let profile = if let Some(id) = body.get("profile_id").and_then(Value::as_i64) {
        state.db.profile(id)
    } else if let Some(ip) = ip_of(&HashMap::new(), Some(&body)) {
        state.db.profile_by_ip(&ip)
    } else {
        return fail(StatusCode::BAD_REQUEST, "ip or profile_id required");
    };
    let profile = match profile {
        Ok(Some(profile)) => profile,
        Ok(None) => return fail(StatusCode::NOT_FOUND, "console not found"),
        Err(e) => return fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    };
    let Some(ip) = profile
        .get("ip_address")
        .and_then(Value::as_str)
        .map(str::to_string)
    else {
        return fail(StatusCode::BAD_REQUEST, "console has no IP address");
    };
    let (paired, ps4) = match pairing_of(&state, &ip) {
        Ok(paired) => paired,
        Err(e) => return fail(StatusCode::BAD_REQUEST, e),
    };
    if state.sessions.on(&ip).is_none() {
        let already = tokio::task::spawn_blocking({
            let ip = ip.clone();
            move || {
                probe::discover(&ip).and_then(|v| v.get("status_code").and_then(Value::as_u64)) == Some(620)
            }
        })
        .await
        .unwrap_or(false);
        if already {
            return ok(json!({ "success": true, "already_standby": true }));
        }
    }
    let existing = state.sessions.on(&ip);
    let session = match existing.clone() {
        Some(session) => session,
        None => {
            let wanted = crate::remoteplay::Wanted {
                ip: ip.clone(),
                regist_key: paired.regist_key,
                morning: paired.morning,
                resolution: "360p".into(),
                fps: 30,
                ps4,
                audio: false,
            };
            match crate::remoteplay::start(&state, &wanted).await {
                Ok(session) => session,
                Err(e) => return fail(StatusCode::BAD_GATEWAY, e),
            }
        }
    };
    let Some(id) = session.get("session_id").and_then(Value::as_str) else {
        return fail(StatusCode::BAD_GATEWAY, "Remote Play session has no ID");
    };
    let sent = crate::remoteplay::send(&state, id, "standby").await;
    if sent.is_ok() {
        for _ in 0..16 {
            tokio::time::sleep(Duration::from_millis(500)).await;
            let ip = ip.clone();
            let asleep = tokio::task::spawn_blocking(move || {
                probe::discover(&ip).and_then(|v| v.get("status_code").and_then(Value::as_u64)) == Some(620)
            })
            .await
            .unwrap_or(false);
            if asleep {
                break;
            }
        }
    }
    crate::remoteplay::stop(&state, &ip).await;
    match sent {
        Ok(()) => ok(
            json!({ "success": true, "via": if existing.is_some() { "existing_session" } else { "temporary_session" } }),
        ),
        Err(e) => fail(StatusCode::BAD_GATEWAY, e),
    }
}

pub async fn stop_all(state: Shared) -> Response {
    let stopped = crate::remoteplay::stop_all(&state).await;
    ok(json!({ "success": true, "stopped": stopped }))
}

pub async fn session(state: Shared, Path(id): Path<String>) -> Response {
    match state.sessions.one(&id) {
        Some(session) => ok(session),
        None => fail(StatusCode::NOT_FOUND, "there is no such session"),
    }
}

pub async fn stop_session(state: Shared, Path(id): Path<String>) -> Response {
    let Some(session) = state.sessions.one(&id) else {
        return fail(StatusCode::NOT_FOUND, "there is no such session");
    };
    let ip = session
        .get("ip")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let stopped = crate::remoteplay::stop(&state, &ip).await;
    ok(json!({ "success": true, "stopped": stopped }))
}

/// The buttons, sticks and touches the page sends. Each one is a line the
/// helper reads; a name it does not know is refused here rather than there.
pub async fn input(state: Shared, Path(id): Path<String>, Json(body): Json<Value>) -> Response {
    let events = body
        .get("events")
        .and_then(Value::as_array)
        .cloned()
        .or_else(|| Some(vec![body.clone()]))
        .unwrap_or_default();
    let mut sent = Vec::new();
    for event in events {
        if event.get("type").and_then(Value::as_str) == Some("wait") {
            let ms = event
                .get("ms")
                .and_then(Value::as_u64)
                .unwrap_or_default()
                .min(30_000);
            tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
            continue;
        }

        if event.get("action").and_then(Value::as_str) == Some("tap") {
            let press = match line_of(&event, Some("press")) {
                Ok(line) => line,
                Err(e) => return fail(StatusCode::BAD_REQUEST, e),
            };
            let release = match line_of(&event, Some("release")) {
                Ok(line) => line,
                Err(e) => return fail(StatusCode::BAD_REQUEST, e),
            };
            if let Err(e) = crate::remoteplay::send(&state, &id, &press).await {
                return fail(StatusCode::BAD_GATEWAY, e);
            }
            let ms = event
                .get("duration_ms")
                .or_else(|| event.get("hold_ms"))
                .and_then(Value::as_u64)
                .unwrap_or(80)
                .clamp(1, 30_000);
            tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
            if let Err(e) = crate::remoteplay::send(&state, &id, &release).await {
                return fail(StatusCode::BAD_GATEWAY, e);
            }
            sent.push(json!({ "lines": [press, release] }));
            continue;
        }

        let line = match line_of(&event, None) {
            Ok(line) => line,
            Err(e) => return fail(StatusCode::BAD_REQUEST, e),
        };
        if let Err(e) = crate::remoteplay::send(&state, &id, &line).await {
            return fail(StatusCode::BAD_GATEWAY, e);
        }
        sent.push(json!({ "line": line }));
    }
    ok(json!({ "success": true, "events": sent }))
}

/// The helper's idle command clears every held button, trigger and stick.
pub async fn release_all(state: Shared, Path(id): Path<String>) -> Response {
    match crate::remoteplay::send(&state, &id, "idle").await {
        Ok(()) => ok(json!({ "success": true, "released": [] })),
        Err(e) => fail(StatusCode::NOT_FOUND, e),
    }
}

/// One event, as the line the helper reads.
fn line_of(event: &Value, action: Option<&str>) -> Result<String, String> {
    let text = |key: &str| event.get(key).and_then(Value::as_str).unwrap_or_default();
    let number = |key: &str| event.get(key).and_then(|value| value.as_f64()).unwrap_or(0.0);
    if text("type") == "stick" || !text("stick").is_empty() {
        let side = if text("stick") == "right" || text("side") == "right" {
            "right"
        } else {
            "left"
        };
        return Ok(format!(
            "stick {side} {:.0} {:.0}",
            number("x").clamp(-1.0, 1.0) * 32767.0,
            number("y").clamp(-1.0, 1.0) * 32767.0
        ));
    }
    match text("type") {
        "wait" => Ok(format!("wait {}", number("ms").max(0.0) as u64)),
        // A button, named either way the page names it.
        _ => {
            let name = match text("button") {
                "" => text("key"),
                button => button,
            };
            let button = p5_domain::remoteplay::button(name)
                .ok_or_else(|| format!("\"{name}\" is not a button this console has"))?;
            let down = action.unwrap_or_else(|| text("action")) != "release";
            let pressed = u8::from(down);
            Ok(if matches!(button, "l2" | "r2") {
                format!("trigger {button} {}", pressed * 255)
            } else {
                format!("btn {button} {pressed}")
            })
        }
    }
}

/// Asks the console for an IDR frame, which is how a late viewer gets a
/// picture without waiting for the next one.
pub async fn idr(state: Shared, Path(id): Path<String>) -> Response {
    match crate::remoteplay::send(&state, &id, "idr").await {
        Ok(()) => ok(json!({ "success": true })),
        Err(e) => fail(StatusCode::BAD_GATEWAY, e),
    }
}

/// The newest records of a session: one key frame and what followed it, in
/// the same shape the helper writes - `kind(1) flags(1) length(4) time(8)`
/// and then the bytes. A player reads this and decodes it itself.
pub async fn stream(state: Shared, Path(id): Path<String>) -> Response {
    match crate::remoteplay::recent(&state, &id) {
        Some(records) => (
            StatusCode::OK,
            [(axum::http::header::CONTENT_TYPE, "application/octet-stream")],
            records,
        )
            .into_response(),
        None => fail(StatusCode::NOT_FOUND, "there is no such session"),
    }
}

/// Where `p5rp` is, and whether this build can open a session at all.
pub async fn health(state: Shared) -> Response {
    let helper = crate::remoteplay::helper();
    ok(json!({
        "ok": helper.is_some(),
        "helper": helper.map(|path| path.to_string_lossy().to_string()),
        "sessions": state.sessions.list().len(),
    }))
}

/// Opens a browser's own connection to the picture, and answers with the
/// offer it replies to.
pub async fn webrtc_offer(
    state: Shared,
    Path(id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    if state.sessions.one(&id).is_none() {
        return fail(StatusCode::NOT_FOUND, "there is no such session");
    }
    let profile = crate::remoteplay::profile_of(&state, &id);
    match crate::webrtc_video::offer(
        &state,
        &id,
        profile,
        query.get("lan_only").is_some_and(|value| value == "1"),
    )
    .await
    {
        Ok(offer) => ok(offer),
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

/// The browser's answer, which is when the picture starts.
pub async fn webrtc_answer(
    state: Shared,
    Path((_id, viewer)): Path<(String, String)>,
    Json(body): Json<Value>,
) -> Response {
    let Some(sdp) = body.get("sdp").and_then(Value::as_str) else {
        return fail(StatusCode::BAD_REQUEST, "sdp required");
    };
    match crate::webrtc_video::answer(&state, &viewer, sdp).await {
        Ok(()) => ok(json!({ "success": true })),
        Err(e) => fail(StatusCode::BAD_REQUEST, e),
    }
}

pub async fn webrtc_close(state: Shared, Path((_id, viewer)): Path<(String, String)>) -> Response {
    let closed = crate::webrtc_video::close(&state, &viewer).await;
    ok(json!({ "success": true, "closed": closed }))
}

/// The picture as single images, for a browser that cannot do WebRTC. ffmpeg
/// does the converting, as 7-Zip does the unpacking.
pub async fn video(state: Shared, Path(id): Path<String>) -> Response {
    if state.sessions.one(&id).is_none() {
        return fail(StatusCode::NOT_FOUND, "there is no such session");
    }
    if !crate::mjpeg::available().await {
        return fail(
            StatusCode::NOT_IMPLEMENTED,
            "ffmpeg is not installed, so this build cannot make single images - the WebRTC picture needs no such thing",
        );
    }
    match crate::mjpeg::start(&state, &id) {
        Ok(parts) => (
            StatusCode::OK,
            [
                (
                    axum::http::header::CONTENT_TYPE,
                    format!("multipart/x-mixed-replace; boundary={}", crate::mjpeg::BOUNDARY),
                ),
                (axum::http::header::CACHE_CONTROL, "no-store".to_string()),
            ],
            axum::body::Body::from_stream(parts),
        )
            .into_response(),
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}
