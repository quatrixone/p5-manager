//! Two different logs, as the UI shows them: the app's own lines, kept in the
//! database, and what a console sends while it runs - payload output over UDP
//! and the kernel log over TCP, each a live view the user can start and stop.

use crate::reply::{fail, ok};
use crate::state::Shared;
use axum::extract::Query;
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};
use std::collections::HashMap;

/// `GET /api/logs` - the app's own lines, newest first.
pub async fn list(state: Shared, Query(query): Query<HashMap<String, String>>) -> Response {
    let limit = query
        .get("limit")
        .and_then(|l| l.parse::<u32>().ok())
        .unwrap_or(100)
        .clamp(1, 500);
    let offset = query
        .get("offset")
        .and_then(|o| o.parse::<u32>().ok())
        .unwrap_or(0);
    let before = query.get("before").and_then(|b| b.parse::<i64>().ok());
    match state.db.logs(limit, offset, before) {
        Ok(logs) => ok(Value::Array(logs)),
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

pub async fn clear(state: Shared) -> Response {
    match state.db.clear_logs() {
        Ok(()) => ok(json!({ "success": true, "message": "Logs cleared" })),
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

/// The log as a file to attach to a problem report, with a header that says
/// what it may contain - it holds console addresses and file names.
pub async fn file(state: Shared) -> Response {
    let lines = state.db.logs(500, 0, None).unwrap_or_default();
    let mut text = format!(
        "P5 Manager core {} log, saved {}\nplatform: {} {}\n\
         This file can hold addresses of your consoles and names of your files. \
         Look through it before you post it in public.\n\n",
        env!("CARGO_PKG_VERSION"),
        p5_domain::bundle::now_iso8601(),
        std::env::consts::OS,
        std::env::consts::ARCH,
    );
    // Oldest first in a file, which is how a log is read.
    for line in lines.iter().rev() {
        text.push_str(&format!(
            "{} [{}] {}\n",
            line.get("timestamp").and_then(Value::as_str).unwrap_or(""),
            line.get("level").and_then(Value::as_str).unwrap_or("info"),
            line.get("message").and_then(Value::as_str).unwrap_or(""),
        ));
    }
    (
        [
            (header::CONTENT_TYPE, "text/plain; charset=utf-8".to_string()),
            (
                header::CONTENT_DISPOSITION,
                format!(
                    "attachment; filename=\"p5manager-log-{}.txt\"",
                    p5_domain::bundle::now_iso8601()
                        .chars()
                        .take(10)
                        .collect::<String>()
                ),
            ),
        ],
        text,
    )
        .into_response()
}

// ── What a console sends while it runs ──────────────────────────────────────

/// Payload output: `/api/logserver/...`, on UDP.
pub mod payload_output {
    use super::*;

    pub async fn status(state: Shared) -> Response {
        ok(json!({
            "running": state.log_server.is_running(),
            "port": state.log_server.port().unwrap_or(crate::state::DEFAULT_LOG_PORT),
            "logs": state.log_server.buffer().recent(100),
        }))
    }

    pub async fn start(state: Shared, body: Option<Json<Value>>) -> Response {
        let port = body
            .and_then(|Json(body)| body.get("port").and_then(Value::as_u64))
            .and_then(|p| u16::try_from(p).ok())
            .unwrap_or_else(|| state.log_server.port().unwrap_or(crate::state::DEFAULT_LOG_PORT));
        match state.log_server.start(port).await {
            Ok(port) => ok(json!({ "success": true, "port": port })),
            Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
        }
    }

    pub async fn stop(state: Shared) -> Response {
        state.log_server.stop();
        ok(json!({ "success": true }))
    }

    pub async fn lines(state: Shared) -> Response {
        ok(Value::Array(state.log_server.buffer().recent(100)))
    }
}

/// The kernel log: `/api/kernel-log/...`, on TCP.
pub mod kernel {
    use super::*;

    pub async fn status(state: Shared) -> Response {
        let peer = state.kernel_log.peer();
        ok(json!({
            "running": state.kernel_log.is_running(),
            "port": state.kernel_log.port().unwrap_or(crate::state::DEFAULT_KERNEL_LOG_PORT),
            "ps5Connected": peer.is_some(),
            "ps5Ip": peer,
            "logs": state.kernel_log.buffer().recent(100),
        }))
    }

    /// `POST /api/kernellog/connect` - the path the Logs screen uses: klogsrv
    /// on the console is the server, so this machine connects to it.
    pub async fn connect(state: Shared, Json(body): Json<Value>) -> Response {
        let Some(ip) = body
            .get("ip")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|ip| !ip.is_empty())
        else {
            return fail(StatusCode::BAD_REQUEST, "PS5 IP required");
        };
        let port = body
            .get("port")
            .and_then(Value::as_u64)
            .and_then(|p| u16::try_from(p).ok())
            .unwrap_or(crate::state::DEFAULT_KERNEL_LOG_PORT);
        match state.kernel_log.connect(ip, port).await {
            Ok(()) => {
                state.log("info", format!("Connected to the kernel log at {ip}:{port}"));
                ok(json!({ "success": true, "ip": ip, "port": port }))
            }
            Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
        }
    }

    pub async fn disconnect(state: Shared) -> Response {
        state.kernel_log.stop();
        ok(json!({ "success": true }))
    }

    pub async fn start(state: Shared, body: Option<Json<Value>>) -> Response {
        let port = body
            .and_then(|Json(body)| body.get("port").and_then(Value::as_u64))
            .and_then(|p| u16::try_from(p).ok())
            .unwrap_or_else(|| {
                state
                    .kernel_log
                    .port()
                    .unwrap_or(crate::state::DEFAULT_KERNEL_LOG_PORT)
            });
        match state.kernel_log.start(port).await {
            Ok(port) => ok(json!({ "success": true, "port": port })),
            Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
        }
    }

    pub async fn stop(state: Shared) -> Response {
        state.kernel_log.stop();
        ok(json!({ "success": true }))
    }

    pub async fn lines(state: Shared) -> Response {
        ok(Value::Array(state.kernel_log.buffer().recent(100)))
    }

    pub async fn clear(state: Shared) -> Response {
        state.kernel_log.buffer().clear();
        ok(json!({ "success": true }))
    }
}
