//! What the file browser remembers, and - on Windows - the network folders it
//! lists beside the machine's own. Both are settings; a share's password is
//! never one of them, because Windows itself keeps it (`net use`).

use crate::reply::{fail, ok};
use crate::state::{Shared, State};
use axum::extract::Path;
use axum::http::StatusCode;
use axum::response::Response;
use axum::Json;
use serde_json::{json, Map, Value};

const PREFS: &str = "file_browser_prefs";
const FOLDERS: &str = "network_folders";

/// How long `net use` may take before it is given up on.
const NET_USE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// One setting, read back as the JSON it was stored as.
fn stored(state: &State, key: &str) -> Value {
    state
        .db
        .settings()
        .ok()
        .and_then(|settings| settings.get(key).cloned())
        .and_then(|value| match value {
            Value::String(text) => serde_json::from_str(&text).ok(),
            other => Some(other),
        })
        .unwrap_or(Value::Null)
}

fn store(state: &State, key: &str, value: &Value) -> Result<(), String> {
    state
        .db
        .set_setting(key, &value.to_string())
        .map_err(|e| e.to_string())
}

fn prefs_of(state: &State) -> Value {
    let saved = stored(state, PREFS);
    json!({
        "local": saved.get("local").and_then(Value::as_str).unwrap_or_default(),
        "smb": saved
            .get("smb")
            .filter(|smb| smb.is_object())
            .cloned()
            .unwrap_or_else(|| json!({})),
    })
}

/// `GET /api/convert/browser-prefs` - the folder each browser tab opens in.
pub async fn prefs(state: Shared) -> Response {
    ok(prefs_of(&state))
}

/// The same, with what the user just chose merged in - one share at a time,
/// so saving a default for one never forgets the others.
pub async fn save_prefs(state: Shared, Json(body): Json<Value>) -> Response {
    let current = prefs_of(&state);
    let local = body
        .get("local")
        .or_else(|| current.get("local"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let mut smb: Map<String, Value> = current
        .get("smb")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    if let Some(sent) = body.get("smb").and_then(Value::as_object) {
        for (id, path) in sent {
            smb.insert(id.clone(), json!(path.as_str().unwrap_or_default()));
        }
    }
    let clean = json!({ "local": local, "smb": smb });
    match store(&state, PREFS, &clean) {
        Ok(()) => ok(clean),
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

// ── Windows network folders ────────────────────────────────────────────────

/// A network address as Explorer shows it.
#[derive(Debug, PartialEq)]
struct NetPath {
    host: String,
    share: String,
    sub: String,
}

/// `\\server\share\folder`, `//server/share` or an `smb:` address - or
/// nothing, when it is not one of those.
fn net_path(text: &str) -> Option<NetPath> {
    let trimmed = text.trim().trim_matches('"').trim();
    let slashed = trimmed
        .strip_prefix("smb:")
        .or_else(|| trimmed.strip_prefix("SMB:"))
        .unwrap_or(trimmed)
        .replace('\\', "/");
    if !slashed.starts_with("//") {
        return None;
    }
    let mut parts = slashed.split('/').filter(|part| !part.is_empty());
    let host = parts.next()?.to_string();
    let share = parts.next()?.to_string();
    if host.contains(|c: char| c.is_whitespace() || "<>\"|?*".contains(c))
        || share.contains(|c: char| "<>:\"|?*".contains(c))
    {
        return None;
    }
    Some(NetPath {
        host,
        share,
        sub: parts.collect::<Vec<_>>().join("/"),
    })
}

/// The UNC path Windows opens.
fn unc(path: &NetPath, with_sub: bool) -> String {
    let mut text = format!("\\\\{}\\{}", path.host, path.share);
    if with_sub && !path.sub.is_empty() {
        text.push('\\');
        text.push_str(&path.sub.replace('/', "\\"));
    }
    text
}

/// The folders the Local browser offers beside the machine's own, with the
/// names the user gave them. Empty anywhere but Windows.
pub fn roots_of(state: &State) -> Vec<(String, String)> {
    if !cfg!(windows) {
        return Vec::new();
    }
    folders_of(state)
        .iter()
        .filter_map(|folder| {
            let path = folder.get("path").and_then(Value::as_str)?;
            let name = folder.get("name").and_then(Value::as_str).unwrap_or(path);
            Some((path.to_string(), name.to_string()))
        })
        .collect()
}

fn folders_of(state: &State) -> Vec<Value> {
    stored(state, FOLDERS).as_array().cloned().unwrap_or_default()
}

pub async fn folders(state: Shared) -> Response {
    ok(json!({
        "supported": cfg!(windows),
        "folders": if cfg!(windows) { folders_of(&state) } else { Vec::new() },
    }))
}

/// `net use`, and everything it said.
async fn net_use(args: &[String]) -> (i32, String) {
    let started = tokio::process::Command::new("net")
        .arg("use")
        .args(args)
        .kill_on_drop(true)
        .output();
    match tokio::time::timeout(NET_USE_TIMEOUT, started).await {
        Ok(Ok(out)) => (
            out.status.code().unwrap_or(-1),
            format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            ),
        ),
        Ok(Err(e)) => (-1, e.to_string()),
        Err(_) => (-1, "net use did not answer in time".into()),
    }
}

/// What `net use` refused for, in words a user can act on.
fn why(said: &str, code: i32) -> String {
    if said.contains("1326") || said.contains(" 86") {
        "the name or password is not right".into()
    } else if said.contains("53") || said.contains("67") {
        "the server or the share was not found".into()
    } else if said.contains("1219") {
        "Windows is already signed in to that server under another name; disconnect it in Explorer first"
            .into()
    } else {
        said.lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("net use exit {code}"))
    }
}

pub async fn add_folder(state: Shared, Json(body): Json<Value>) -> Response {
    if !cfg!(windows) {
        return fail(
            StatusCode::BAD_REQUEST,
            "Network folders are for Windows; here add the share under Remote sources",
        );
    }
    let text = |key: &str| {
        body.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    };
    let Some(parsed) = text("address").as_deref().and_then(net_path) else {
        return fail(
            StatusCode::BAD_REQUEST,
            "That is not a network address. It looks like \\\\server\\share or \
             \\\\server\\share\\folder - copy it from the address bar of Explorer.",
        );
    };
    let share_unc = unc(&parsed, false);
    let full = unc(&parsed, true);

    if let Some(username) = text("username") {
        let args = vec![
            share_unc.clone(),
            text("password").unwrap_or_default(),
            format!("/user:{username}"),
            "/persistent:yes".to_string(),
        ];
        let mut said = net_use(&args).await;
        // 1219: Windows already holds a connection to that server under
        // another name. Drop the one to this share and sign in again.
        if said.0 != 0 && said.1.contains("1219") {
            let _ = net_use(&[share_unc.clone(), "/delete".into(), "/y".into()]).await;
            said = net_use(&args).await;
        }
        if said.0 != 0 {
            return fail(
                StatusCode::BAD_REQUEST,
                format!(
                    "Windows could not sign in to {share_unc}: {}",
                    why(&said.1, said.0)
                ),
            );
        }
    }
    if let Err(e) = std::fs::read_dir(&full) {
        let hint = if text("username").is_some() {
            ""
        } else {
            " If the share asks for a sign-in, fill in the name and password."
        };
        return fail(
            StatusCode::BAD_REQUEST,
            format!("Windows cannot open {full} ({e}).{hint}"),
        );
    }

    let name = text("name").unwrap_or_else(|| {
        let last = parsed
            .sub
            .rsplit('/')
            .find(|part| !part.is_empty())
            .unwrap_or(&parsed.share);
        format!("{last} ({})", parsed.host)
    });
    let folder = json!({
        "id": format!("{:x}", std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()),
        "name": name,
        "path": full,
    });
    let mut list = folders_of(&state);
    list.retain(|saved| {
        saved
            .get("path")
            .and_then(Value::as_str)
            .map(|path| !path.eq_ignore_ascii_case(&full))
            .unwrap_or(true)
    });
    list.push(folder.clone());
    match store(&state, FOLDERS, &Value::Array(list)) {
        Ok(()) => {
            state.log("info", format!("network folder added: {full}"));
            ok(json!({ "success": true, "folder": folder }))
        }
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

pub async fn remove_folder(state: Shared, Path(id): Path<String>) -> Response {
    let mut list = folders_of(&state);
    list.retain(|folder| folder.get("id").and_then(Value::as_str) != Some(id.as_str()));
    match store(&state, FOLDERS, &Value::Array(list)) {
        Ok(()) => ok(json!({ "success": true })),
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

#[cfg(test)]
mod tests {
    use super::{net_path, unc, NetPath};

    #[test]
    fn an_address_is_read_the_way_explorer_shows_it() {
        let parsed = net_path("\\\\nas\\games\\PS5").unwrap();
        assert_eq!(
            parsed,
            NetPath {
                host: "nas".into(),
                share: "games".into(),
                sub: "PS5".into()
            }
        );
        assert_eq!(unc(&parsed, false), "\\\\nas\\games");
        assert_eq!(unc(&parsed, true), "\\\\nas\\games\\PS5");
        // The other ways of writing the same thing.
        assert_eq!(net_path("//nas/games").unwrap().share, "games");
        assert_eq!(net_path("smb://nas/games").unwrap().host, "nas");
        // Not a network address.
        for bad in ["", "C:\\games", "/mnt/games", "\\\\nas", "\\\\n as\\games"] {
            assert!(net_path(bad).is_none(), "{bad}");
        }
    }
}
