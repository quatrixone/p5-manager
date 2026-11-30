//! What this build is and what it can do. `GET /api/capabilities` is how the
//! web UI learns which sections to show: a core that does not serve a section
//! yet leaves it out instead of opening a tab whose endpoints answer 501.

use crate::reply::ok;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::json;

/// The sections this core serves today.
pub const TABS: &[&str] = &[
    // Every section the web UI has (App.jsx's own list), because the core
    // now serves all of them. "saves" is reached from Files.
    "files", "library", "remote", "payloads", "store", "autoload", "tasks", "logs", "settings",
];

pub async fn health() -> Response {
    ok(json!({ "status": "ok", "core": env!("CARGO_PKG_VERSION") }))
}

pub async fn capabilities() -> Response {
    ok(json!({
        "standalone": true,
        "host": std::env::consts::OS,
        "core": env!("CARGO_PKG_VERSION"),
        "tabs": TABS,
        "features": {
            "console_status": true,
            "forge": true,
            "settings_import": true,
            "payloads": true,
            "library": true,
            "downloads": true,
            "logs": true,
            "jobs": true,
            "extract": true,
            "ftp_upload": true,
            "autoload": true,
            "marketplace": true,
            "input_scripts": true,
            "smb_sources": true,
            "saves": true,
            "remoteplay_sessions": true,
        }
    }))
}

/// Anything under /api this core does not serve yet. The Node backend still
/// has these, so the answer says so rather than looking like a broken route.
pub async fn not_here(axum::extract::Path(rest): axum::extract::Path<String>) -> Response {
    (
        StatusCode::NOT_IMPLEMENTED,
        axum::Json(json!({
            "error": "This section is not in the Rust core yet - it is still served by the Node backend",
            "route": rest,
        })),
    )
        .into_response()
}
