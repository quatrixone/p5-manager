//! The Files screens, against the console's own FTP server: browsing, folders,
//! renames, deletes, sizes and permissions. The routes keep the paths and the
//! bodies the web UI already sends (`/api/convert/ftp/...`), so the same
//! screens work whichever core answers them.

use crate::reply::{fail, ok};
use crate::state::{Shared, State};
use axum::http::StatusCode;
use axum::response::Response;
use axum::Json;
use p5_console::ftp;
use serde_json::{json, Value};

/// The login and port this console is reached with: the saved FTP login, and
/// the port the console's own row names - or the default for its family.
pub fn connection(state: &State, ip: &str) -> (u16, ftp::Login) {
    let profile = state.db.profile_by_ip(ip).ok().flatten();
    let console_type = profile
        .as_ref()
        .and_then(|p| p.get("console_type").and_then(Value::as_str))
        .map(str::to_string);
    let port = profile
        .as_ref()
        .and_then(|p| p.get("ftp_port").and_then(Value::as_u64))
        .and_then(|p| u16::try_from(p).ok())
        .unwrap_or_else(|| ftp::default_port(console_type.as_deref()));

    let login = state
        .db
        .settings()
        .ok()
        .and_then(|settings| {
            let raw = settings.get("ftp_login")?.as_str()?.to_string();
            let parsed: Value = serde_json::from_str(&raw).ok()?;
            Some(ftp::Login {
                username: parsed
                    .get("username")
                    .and_then(Value::as_str)
                    .unwrap_or("anonymous")
                    .to_string(),
                password: parsed
                    .get("password")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
            })
        })
        .unwrap_or_default();
    (port, login)
}

fn ip_of(body: &Value) -> Option<String> {
    body.get("ip")
        .and_then(Value::as_str)
        .map(str::to_string)
        .filter(|ip| !ip.is_empty())
}

fn path_of(body: &Value, key: &str) -> Option<String> {
    body.get(key).and_then(Value::as_str).map(str::to_string)
}

/// Runs one FTP conversation off the async runtime and answers in the shape
/// the UI reads: the value, or `{ error }` with the console's own words.
async fn blocking<T, F>(work: F, into: impl FnOnce(T) -> Value) -> Response
where
    T: Send + 'static,
    F: FnOnce() -> anyhow::Result<T> + Send + 'static,
{
    match tokio::task::spawn_blocking(work).await {
        Ok(Ok(value)) => ok(into(value)),
        Ok(Err(e)) => fail(StatusCode::BAD_REQUEST, e),
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

pub async fn browse(state: Shared, Json(body): Json<Value>) -> Response {
    let Some(ip) = ip_of(&body) else {
        return fail(StatusCode::BAD_REQUEST, "IP required");
    };
    let path = path_of(&body, "path").unwrap_or_else(|| "/".into());
    let (port, login) = connection(&state, &ip);
    blocking(move || ftp::browse(&ip, port, &login, &path), |value| value).await
}

pub async fn mkdir(state: Shared, Json(body): Json<Value>) -> Response {
    let (Some(ip), Some(path)) = (ip_of(&body), path_of(&body, "path")) else {
        return fail(StatusCode::BAD_REQUEST, "ip and path required");
    };
    let (port, login) = connection(&state, &ip);
    blocking(
        move || ftp::make_dir(&ip, port, &login, &path),
        |()| json!({ "success": true }),
    )
    .await
}

pub async fn delete(state: Shared, Json(body): Json<Value>) -> Response {
    let (Some(ip), Some(path)) = (ip_of(&body), path_of(&body, "path")) else {
        return fail(StatusCode::BAD_REQUEST, "ip and path required");
    };
    let is_dir = body.get("isDir").and_then(Value::as_bool).unwrap_or(false);
    let (port, login) = connection(&state, &ip);
    blocking(
        move || ftp::remove(&ip, port, &login, &path, is_dir),
        |()| json!({ "success": true }),
    )
    .await
}

/// Move and rename are the same request on FTP, as they are in the UI.
pub async fn rename(state: Shared, Json(body): Json<Value>) -> Response {
    let (Some(ip), Some(src), Some(dst)) = (ip_of(&body), path_of(&body, "src"), path_of(&body, "dst"))
    else {
        return fail(StatusCode::BAD_REQUEST, "ip, src and dst required");
    };
    let (port, login) = connection(&state, &ip);
    blocking(
        move || ftp::rename(&ip, port, &login, &src, &dst),
        |()| json!({ "success": true }),
    )
    .await
}

pub async fn disk_usage(state: Shared, Json(body): Json<Value>) -> Response {
    let (Some(ip), Some(path)) = (ip_of(&body), path_of(&body, "path")) else {
        return fail(StatusCode::BAD_REQUEST, "ip and path required");
    };
    let (port, login) = connection(&state, &ip);
    blocking(
        move || ftp::disk_usage(&ip, port, &login, &path),
        |(bytes, files)| json!({ "success": true, "bytes": bytes, "files": files }),
    )
    .await
}

pub async fn chmod(state: Shared, Json(body): Json<Value>) -> Response {
    let (Some(ip), Some(path), Some(mode)) = (
        ip_of(&body),
        path_of(&body, "path"),
        body.get("mode").and_then(Value::as_str).map(str::to_string),
    ) else {
        return fail(StatusCode::BAD_REQUEST, "ip, path and mode required");
    };
    let (port, login) = connection(&state, &ip);
    blocking(
        move || ftp::chmod(&ip, port, &login, &path, &mode),
        |()| json!({ "success": true, "count": 1 }),
    )
    .await
}
