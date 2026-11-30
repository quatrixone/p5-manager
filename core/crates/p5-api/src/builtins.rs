//! Fetching the curated lists and keeping them. They are the project's own
//! data, published beside the marketplace: fetched on a timer, written here
//! so a console can be brought up with no network, and never trusted without
//! `p5_domain::builtins::validate` first. The user's own edits are kept
//! separately, as only what they changed.

use p5_domain::builtins as rules;
use serde_json::Value;
use std::time::Duration;

/// How long a fetched list is good for.
const TTL: Duration = Duration::from_secs(10 * 60);

fn folder(state: &crate::state::State) -> std::path::PathBuf {
    state
        .data_dir
        .clone()
        .unwrap_or_else(std::env::temp_dir)
        .join("marketplace")
}

fn file(state: &crate::state::State, name: &str) -> std::path::PathBuf {
    folder(state).join(name)
}

fn read_file(path: &std::path::Path) -> Option<Value> {
    let text = std::fs::read_to_string(path).ok()?;
    let parsed: Value = serde_json::from_str(&text).ok()?;
    Some(p5_domain::catalog_links::decode(&parsed))
}

/// Written beside the real file and moved over it, so a crash never leaves
/// half a list.
fn write_file(path: &std::path::Path, value: &Value) -> std::io::Result<()> {
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)?;
    }
    let temporary = path.with_extension("tmp");
    let sealed = p5_domain::catalog_links::encode(value);
    std::fs::write(
        &temporary,
        serde_json::to_string_pretty(&sealed).unwrap_or_default(),
    )?;
    std::fs::rename(&temporary, path)
}

/// One curated list, with the user's edits on top. A fetch that fails falls
/// back to the copy on disk; without one there is nothing to answer with.
pub async fn read(state: &crate::state::State, name: &str, refresh: bool) -> Result<Value, String> {
    if !rules::is_list(name) {
        return Err("Unknown marketplace catalog".into());
    }
    let path = file(state, name);
    let stale = std::fs::metadata(&path)
        .and_then(|meta| meta.modified())
        .map(|at| at.elapsed().map(|since| since > TTL).unwrap_or(true))
        .unwrap_or(true);
    if refresh || stale {
        match fetch(state, name).await {
            Ok(list) => {
                let _ = write_file(&path, &list);
            }
            Err(e) => {
                // Only when there is nothing to fall back on.
                if refresh || !path.is_file() {
                    return Err(e);
                }
                tracing::warn!("the curated {name} could not be fetched: {e}");
            }
        }
    }
    let list = read_file(&path).ok_or("that curated list has not been fetched yet")?;
    rules::validate(name, &list)?;
    let overrides = read_file(&overrides_file(state, name)).unwrap_or(Value::Object(serde_json::Map::new()));
    Ok(rules::with_overrides(&list, &overrides))
}

fn overrides_file(state: &crate::state::State, name: &str) -> std::path::PathBuf {
    folder(state).join(format!("{name}.overrides"))
}

async fn fetch(state: &crate::state::State, name: &str) -> Result<Value, String> {
    let url = format!("{}builtin/{name}", p5_domain::store::store_base());
    let answer = state
        .http
        .get(&url)
        .timeout(Duration::from_secs(15))
        .header("Cache-Control", "no-cache")
        .send()
        .await
        .map_err(|e| format!("the marketplace is not reachable: {e}"))?;
    if !answer.status().is_success() {
        return Err(format!("the marketplace answered {}", answer.status().as_u16()));
    }
    let list: Value = answer
        .json()
        .await
        .map_err(|_| "that curated list is not JSON".to_string())?;
    let list = p5_domain::catalog_links::decode(&list);
    rules::validate(name, &list)?;
    Ok(list)
}

/// The user's edits to a curated list, kept as only what they changed.
pub async fn write_overrides(state: &crate::state::State, name: &str, edited: &Value) -> Result<(), String> {
    rules::validate(name, edited)?;
    // The curated list as it stands, which is what the edits are measured
    // against.
    read(state, name, false).await?;
    let base = read_file(&file(state, name)).ok_or("that curated list has not been fetched yet")?;
    let overrides = rules::overrides_of(&base, edited)?;
    let path = overrides_file(state, name);
    // The last set is kept, so one bad edit can be undone.
    let backup = path.with_extension("overrides.bak");
    if path.is_file() {
        let _ = std::fs::copy(&path, &backup);
    } else {
        let _ = write_file(&backup, &Value::Object(serde_json::Map::new()));
    }
    write_file(&path, &overrides).map_err(|e| e.to_string())
}

/// Puts the last set of edits back.
pub fn restore_overrides(state: &crate::state::State, name: &str) -> Result<(), String> {
    if !rules::is_list(name) {
        return Err("Unknown marketplace catalog".into());
    }
    let path = overrides_file(state, name);
    let backup = path.with_extension("overrides.bak");
    if !backup.is_file() {
        return Err("No backup available".into());
    }
    std::fs::copy(&backup, &path)
        .map(|_| ())
        .map_err(|e| e.to_string())
}
