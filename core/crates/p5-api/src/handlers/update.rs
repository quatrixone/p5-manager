//! Whether there is a newer version, and what it would need. The rules are
//! in `p5_domain::update`; this reads the release that carries the bundles
//! and says what it found.
//!
//! Installing one is here too, for the core's own build: the binary is
//! fetched, checked against the checksum published beside it, and moved over
//! the running one. A running program's file can be replaced while it runs,
//! so what is left is to stop - and whatever started the process starts it
//! again, which is a container's restart policy or the launcher.

use crate::reply::{fail, ok};
use crate::state::{Shared, State};
use axum::extract::Query;
use axum::http::StatusCode;
use axum::response::Response;
use p5_domain::update as rules;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::time::Duration;

/// Where the bundles are published. `P5M_UPDATE_FEED` points this somewhere
/// else for a mirror, or to test an update without publishing one.
const REPO: &str = "quatrixone/p5-manager";

fn feed_url() -> String {
    std::env::var("P5M_UPDATE_FEED")
        .unwrap_or_else(|_| format!("https://api.github.com/repos/{REPO}/releases/tags/updates"))
}

/// How long a check is good for.
const TTL: Duration = Duration::from_secs(6 * 60 * 60);

/// What this installation is, out of the environment the launcher sets.
fn installation() -> rules::Installation {
    let text = |key: &str| std::env::var(key).unwrap_or_default();
    rules::Installation {
        version: env!("CARGO_PKG_VERSION").to_string(),
        platform: match text("P5M_PLATFORM") {
            empty if empty.is_empty() => "docker".to_string(),
            platform => platform,
        },
        image_level: text("P5M_IMAGE_LEVEL").parse().unwrap_or(1),
        deps: text("P5M_DEPS_HASH"),
        pydeps: text("P5M_PYDEPS"),
        // Set by the loader. Without it nothing would load a downloaded
        // copy, so taking one would achieve nothing.
        can_self_update: !text("P5M_BASE_ROOT").is_empty(),
    }
}

/// What the process exits with when it wants to be started again. Docker
/// restarts on any exit; the launcher only on this one.
pub const RESTART_EXIT_CODE: i32 = 75;

/// The release's assets, from the network or from what this process already
/// read.
async fn assets(state: &State, force: bool) -> (Vec<Value>, Option<String>) {
    if !force {
        if let Some(cached) = state.update_feed.lock().ok().and_then(|cache| {
            cache
                .as_ref()
                .filter(|(at, _)| at.elapsed() < TTL)
                .map(|(_, assets)| assets.clone())
        }) {
            return (cached, None);
        }
    }
    let answer = state
        .http
        .get(feed_url())
        .header("Accept", "application/vnd.github+json")
        // GitHub asks automated clients to name themselves; this names the
        // app, never the person running it.
        .header("User-Agent", "p5-manager")
        .timeout(Duration::from_secs(10))
        .send()
        .await;
    let release: Value = match answer {
        Ok(answer) if answer.status().is_success() => match answer.json().await {
            Ok(release) => release,
            Err(_) => {
                return (
                    Vec::new(),
                    Some("the update feed did not answer with JSON".into()),
                )
            }
        },
        Ok(answer) => {
            return (
                Vec::new(),
                Some(format!("GitHub answered {}", answer.status().as_u16())),
            )
        }
        Err(e) => return (Vec::new(), Some(e.to_string())),
    };
    let assets = release
        .get("assets")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if let Ok(mut cache) = state.update_feed.lock() {
        *cache = Some((std::time::Instant::now(), assets.clone()));
    }
    (assets, None)
}

/// The build of the core this installation would take, and the Node bundle
/// beside it - which this core cannot install, but can report.
async fn latest(state: &State, force: bool) -> (Option<rules::Bundle>, Option<String>) {
    let here = installation();
    let (assets, error) = assets(state, force).await;
    // The core's own build first: it is what this program can replace itself
    // with. Without one, the Node bundle is what the release has.
    let mine = rules::pick_core(&assets, std::env::consts::OS, std::env::consts::ARCH);
    (mine.or_else(|| rules::pick(&assets, &here.platform)), error)
}

/// What the Settings screen shows: this version, the newest one, and why it
/// can or cannot be installed from here.
pub async fn status(state: Shared, Query(query): Query<HashMap<String, String>>) -> Response {
    let here = installation();
    let force = query.get("refresh").map(String::as_str) == Some("1");
    let (bundle, error) = latest(&state, force).await;
    let nothing_newer = rules::nothing_newer(bundle.as_ref(), &here);
    let blocker = rules::blocker(bundle.as_ref(), &here);
    ok(json!({
        "current": here.version,
        "platform": here.platform,
        "self_update": here.can_self_update,
        "latest": bundle.as_ref().map(|bundle| json!({
            "version": bundle.version,
            "url": format!("https://github.com/{REPO}/releases/tag/v{}", bundle.version),
            "name": format!("P5 Manager {}", bundle.version),
            "bundle": bundle.to_json(),
        })),
        "update_available": !nothing_newer && blocker.is_none(),
        // "nothing newer" is not a problem to report, so it is said apart
        // from the reasons an update is held back.
        "blocked": if nothing_newer { None } else { blocker },
        "error": error,
    }))
}

/// Installs the newest build of the core: fetched, checked, and moved over
/// the running binary. The process then stops, and whatever started it starts
/// the new one.
pub async fn apply(state: Shared) -> Response {
    let here = installation();
    let (assets, error) = assets(&state, true).await;
    if let Some(error) = error {
        return fail(StatusCode::BAD_GATEWAY, error);
    }
    let Some(build) = rules::pick_core(&assets, std::env::consts::OS, std::env::consts::ARCH) else {
        // A bundle of the Node app is a different program; it cannot replace
        // this one.
        return fail(
            StatusCode::NOT_IMPLEMENTED,
            format!(
                "That release carries no build of the core for {}-{} - pull the new image (docker compose pull && docker compose up -d) or download the new package",
                std::env::consts::OS,
                std::env::consts::ARCH
            ),
        );
    };
    if !rules::is_newer(&build.version, &here.version) {
        return fail(StatusCode::CONFLICT, "No newer version to install");
    }
    let running = match std::env::current_exe() {
        Ok(running) => running,
        Err(e) => return fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    };

    match fetch_and_swap(&state, &build, &running).await {
        Ok(()) => {
            state.log(
                "info",
                format!(
                    "Updated to {} - stopping so it can be started again",
                    build.version
                ),
            );
            // The answer goes out first; the exit follows a moment later, so
            // the page is told what happened rather than losing the
            // connection mid-request.
            tokio::spawn(async {
                tokio::time::sleep(Duration::from_millis(500)).await;
                std::process::exit(RESTART_EXIT_CODE);
            });
            ok(json!({
                "success": true,
                "version": build.version,
                "restarting": true,
            }))
        }
        Err(e) => fail(StatusCode::BAD_GATEWAY, e),
    }
}

/// Fetches the build, checks it against the checksum published beside it,
/// and moves it over the running binary. Nothing is moved until the checksum
/// matches.
async fn fetch_and_swap(
    state: &State,
    build: &rules::Bundle,
    running: &std::path::Path,
) -> Result<(), String> {
    let get = |url: String| async move {
        state
            .http
            .get(url)
            .header("User-Agent", "p5-manager")
            .timeout(Duration::from_secs(300))
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|e| e.to_string())
    };
    let wanted = get(build.sha256_url.clone())
        .await?
        .text()
        .await
        .map_err(|e| e.to_string())?;
    // A checksum file is "<hex>  <name>"; only the hex matters.
    let wanted = wanted
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_lowercase();
    if wanted.len() != 64 {
        return Err("the checksum published beside that build is not one".into());
    }
    let bytes = get(build.url.clone())
        .await?
        .bytes()
        .await
        .map_err(|e| e.to_string())?;
    let got = hex::encode(<sha2::Sha256 as sha2::Digest>::digest(&bytes));
    if got != wanted {
        return Err(format!(
            "that build is not the file its checksum names (expected {wanted}, got {got}) - nothing was changed"
        ));
    }

    // Beside the running one, so the move is on the same filesystem.
    let next = running.with_extension("next");
    std::fs::write(&next, &bytes).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&next, std::fs::Permissions::from_mode(0o755)).map_err(|e| e.to_string())?;
    }
    // The old one is kept until the new one is in place, so a failed move
    // leaves something that runs.
    let previous = running.with_extension("previous");
    let _ = std::fs::remove_file(&previous);
    std::fs::rename(running, &previous).map_err(|e| e.to_string())?;
    if let Err(e) = std::fs::rename(&next, running) {
        // Put back what was there.
        let _ = std::fs::rename(&previous, running);
        return Err(e.to_string());
    }
    Ok(())
}
