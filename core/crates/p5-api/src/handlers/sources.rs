//! The places files come from: a folder on this machine, a Windows share, or
//! another FTP server. The screens that browse them and the jobs that stage
//! from them both ask here.

use crate::reply::{fail, ok};
use crate::state::{Shared, State};
use axum::extract::Path;
use axum::http::StatusCode;
use axum::response::Response;
use axum::Json;
use p5_domain::smb::Share;
use serde_json::{json, Value};

/// The kinds of source this core can read.
const KINDS: &[&str] = &["local", "smb", "ftp"];

pub async fn list(state: Shared) -> Response {
    match state.db.sources() {
        Ok(sources) => ok(Value::Array(sources)),
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

/// What a source needs to be usable, said while the user is still looking at
/// the form.
fn check(body: &Value) -> Result<(), String> {
    let text = |key: &str| {
        body.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
    };
    if text("name").is_none() || text("type").is_none() {
        return Err("name and type required".into());
    }
    let kind = text("type").unwrap_or_default();
    if !KINDS.contains(&kind) {
        return Err("type must be local, smb or ftp".into());
    }
    if kind == "smb" && (text("smb_host").is_none() || text("smb_share").is_none()) {
        return Err("smb_host and smb_share required for smb type".into());
    }
    if kind == "ftp" && text("ftp_host").is_none() {
        return Err("ftp_host required for ftp type".into());
    }
    Ok(())
}

pub async fn create(state: Shared, Json(body): Json<Value>) -> Response {
    if let Err(e) = check(&body) {
        return fail(StatusCode::BAD_REQUEST, e);
    }
    match state.db.save_source(&body) {
        Ok(id) => {
            state.log(
                "info",
                format!(
                    "Source added: {} ({})",
                    body.get("name").and_then(Value::as_str).unwrap_or_default(),
                    body.get("type").and_then(Value::as_str).unwrap_or_default()
                ),
            );
            ok(json!({ "success": true, "id": id }))
        }
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

pub async fn update(state: Shared, Path(id): Path<i64>, Json(body): Json<Value>) -> Response {
    if let Err(e) = check(&body) {
        return fail(StatusCode::BAD_REQUEST, e);
    }
    match state.db.update_source(id, &body) {
        Ok(true) => ok(json!({ "success": true })),
        Ok(false) => fail(StatusCode::NOT_FOUND, "Source not found"),
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

pub async fn remove(state: Shared, Path(id): Path<i64>) -> Response {
    match state.db.delete_source(id) {
        Ok(true) => ok(json!({ "success": true })),
        Ok(false) => fail(StatusCode::NOT_FOUND, "Source not found"),
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

/// A source with its passwords, by id, for the calls that connect.
pub fn connect_to(state: &State, id: i64) -> Result<Value, (StatusCode, String)> {
    state
        .db
        .source(id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or((StatusCode::NOT_FOUND, "Source not found".to_string()))
}

/// What a source is reached with: a share, or another FTP server with its
/// own credentials - not the console's.
pub enum Reach {
    Smb(Share),
    Ftp {
        host: String,
        port: u16,
        login: p5_console::ftp::Login,
    },
}

pub fn reach_of(source: &Value) -> Result<Reach, (StatusCode, String)> {
    let text = |key: &str| {
        source
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    };
    match source.get("type").and_then(Value::as_str) {
        Some("smb") => Ok(Reach::Smb(Share::read(source))),
        Some("ftp") => {
            let host = text("ftp_host")
                .ok_or((StatusCode::BAD_REQUEST, "That source has no address".to_string()))?;
            Ok(Reach::Ftp {
                host,
                port: source
                    .get("ftp_port")
                    .and_then(Value::as_u64)
                    .and_then(|port| u16::try_from(port).ok())
                    .unwrap_or(21),
                login: p5_console::ftp::Login {
                    username: text("ftp_username").unwrap_or_else(|| "anonymous".into()),
                    password: text("ftp_password").unwrap_or_default(),
                },
            })
        }
        Some("local") => Err((
            StatusCode::BAD_REQUEST,
            "A local source is browsed with the machine's own files".to_string(),
        )),
        _ => Err((
            StatusCode::BAD_REQUEST,
            "That source has no usable type".to_string(),
        )),
    }
}

/// The share a source names, for the callers that only work with one.
pub fn share_of(source: &Value) -> Result<Share, (StatusCode, String)> {
    match reach_of(source)? {
        Reach::Smb(share) => Ok(share),
        Reach::Ftp { .. } => Err((
            StatusCode::BAD_REQUEST,
            "That source is not a Windows share".to_string(),
        )),
    }
}

/// One folder of a source.
pub async fn browse(state: Shared, Path(id): Path<i64>, body: Option<Json<Value>>) -> Response {
    let source = match connect_to(&state, id) {
        Ok(source) => source,
        Err((code, why)) => return fail(code, why),
    };
    let reach = match reach_of(&source) {
        Ok(reach) => reach,
        Err((code, why)) => return fail(code, why),
    };
    let path = body
        .and_then(|Json(body)| body.get("path").and_then(Value::as_str).map(str::to_string))
        .unwrap_or_default();
    match reach {
        Reach::Smb(share) => match p5_console::smb::browse(&share, &path).await {
            Ok(files) => ok(json!({
                "success": true,
                "type": "smb",
                "path": p5_domain::smb::clean_path(&path),
                "files": files,
            })),
            Err(e) => fail(StatusCode::BAD_GATEWAY, e),
        },
        // An FTP conversation blocks, so it runs on its own thread.
        Reach::Ftp { host, port, login } => {
            let listed =
                tokio::task::spawn_blocking(move || p5_console::ftp::browse(&host, port, &login, &path))
                    .await;
            match listed {
                Ok(Ok(mut answer)) => {
                    if let Some(answer) = answer.as_object_mut() {
                        answer.insert("type".into(), json!("ftp"));
                    }
                    ok(answer)
                }
                Ok(Err(e)) => fail(StatusCode::BAD_GATEWAY, e),
                Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
            }
        }
    }
}

/// `POST /api/convert/sources/{id}/move` - a rename inside one share, which
/// is what smbclient can do: files and folders alike, never across shares.
pub async fn move_path(state: Shared, Path(id): Path<i64>, Json(body): Json<Value>) -> Response {
    let share = match connect_to(&state, id).and_then(|source| share_of(&source)) {
        Ok(share) => share,
        Err((code, why)) => return fail(code, why),
    };
    let clean = |key: &str| {
        body.get(key)
            .and_then(Value::as_str)
            .map(p5_domain::smb::clean_path)
            .filter(|path| !path.is_empty())
    };
    let (Some(from), Some(to)) = (clean("src"), clean("dst")) else {
        return fail(StatusCode::BAD_REQUEST, "src and dst required");
    };
    if from == to {
        return fail(StatusCode::BAD_REQUEST, "Source and destination are identical");
    }
    let commands = vec![format!("rename \"{from}\" \"{to}\"")];
    match p5_console::smb::run(&share, &commands, None).await {
        Ok(_) => {
            state.log("info", format!("SMB move {}/{from} -> {to}", share.target()));
            ok(json!({ "success": true }))
        }
        Err(e) => fail(StatusCode::BAD_REQUEST, e),
    }
}

/// `POST /api/convert/sources/{id}/delete` - one file or one folder on a
/// share. The root of the share is never it.
pub async fn delete(state: Shared, Path(id): Path<i64>, Json(body): Json<Value>) -> Response {
    let share = match connect_to(&state, id).and_then(|source| share_of(&source)) {
        Ok(share) => share,
        Err((code, why)) => return fail(code, why),
    };
    let Some(target) = body
        .get("path")
        .and_then(Value::as_str)
        .map(p5_domain::smb::clean_path)
        .filter(|path| !path.is_empty())
    else {
        return fail(StatusCode::BAD_REQUEST, "path required");
    };
    let is_dir = body.get("isDir").and_then(Value::as_bool).unwrap_or(false);
    let (folder, name) = match target.rsplit_once('/') {
        Some((folder, name)) => (folder.to_string(), name.to_string()),
        None => (String::new(), target.clone()),
    };
    let mut commands = Vec::new();
    if !folder.is_empty() {
        commands.push(format!("cd \"{folder}\""));
    }
    commands.push(format!("{} \"{name}\"", if is_dir { "deltree" } else { "del" }));
    match p5_console::smb::run(&share, &commands, None).await {
        Ok(_) => {
            state.log(
                "info",
                format!(
                    "SMB delete {}/{target}{}",
                    share.target(),
                    if is_dir { " (dir)" } else { "" }
                ),
            );
            ok(json!({ "success": true }))
        }
        Err(e) => fail(StatusCode::BAD_REQUEST, e),
    }
}

/// Whether this machine can reach the source at all.
pub async fn test(state: Shared, Path(id): Path<i64>) -> Response {
    let source = match connect_to(&state, id) {
        Ok(source) => source,
        Err((code, why)) => return fail(code, why),
    };
    let reach = match reach_of(&source) {
        Ok(reach) => reach,
        Err((code, why)) => return fail(code, why),
    };
    match reach {
        Reach::Smb(share) => match p5_console::smb::test(&share).await {
            Ok(entries) => ok(json!({
                "success": true,
                "message": format!("{} ({entries} entries at the root)", share.target()),
            })),
            Err(e) => fail(StatusCode::BAD_GATEWAY, e),
        },
        Reach::Ftp { host, port, login } => {
            let said = format!("ftp://{host}:{port}");
            let listed =
                tokio::task::spawn_blocking(move || p5_console::ftp::browse(&host, port, &login, "/")).await;
            match listed {
                Ok(Ok(answer)) => {
                    let entries = answer.get("files").and_then(Value::as_array).map_or(0, Vec::len);
                    ok(json!({
                        "success": true,
                        "message": format!("{said} ({entries} entries at the root)"),
                    }))
                }
                Ok(Err(e)) => fail(StatusCode::BAD_GATEWAY, e),
                Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
            }
        }
    }
}
