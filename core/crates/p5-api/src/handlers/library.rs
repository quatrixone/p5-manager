//! The game Library. ShadowMountPlus does the work on the console; this is
//! the proxy in front of it, so the browser never talks to the console
//! directly - no mixed content, and a destructive call is checked here first.
//! A PS4 has no such API: what it has installed is read out of its own
//! `app.db` over FTP, and nothing on it is written.

use crate::handlers::files::connection;
use crate::reply::{fail, ok};
use crate::state::{Shared, State};
use axum::body::Body;
use axum::extract::{Path, Query};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use p5_console::{probe, shadowmount};
use p5_domain::library as rules;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

/// How much of a PS4's app.db this is willing to read; the real file is a few
/// megabytes.
const MAX_APP_DB: u64 = 64 * 1024 * 1024;
const MAX_ICON: u64 = 8 * 1024 * 1024;

/// Remote Package Installer, the PS4 app that installs and removes titles.
const RPI_PORT: u16 = 12800;

/// Where ShadowMountPlus answers on this installation's consoles.
pub fn shadowmount_port(state: &State) -> u16 {
    state
        .db
        .settings()
        .ok()
        .and_then(|settings| settings.get("shadowmount_port")?.as_str()?.parse().ok())
        .unwrap_or(shadowmount::DEFAULT_PORT)
}

pub(crate) fn is_ps4(state: &State, ip: &str) -> bool {
    state
        .db
        .profile_by_ip(ip)
        .ok()
        .flatten()
        .and_then(|p| p.get("console_type").and_then(Value::as_str).map(str::to_string))
        .is_some_and(|kind| kind.eq_ignore_ascii_case("ps4"))
}

/// Not an address is not a console: every route takes the IP from the path.
fn valid(ip: &str) -> bool {
    ip.parse::<std::net::IpAddr>().is_ok()
}

fn bad_ip() -> Response {
    fail(StatusCode::BAD_REQUEST, "Invalid console address")
}

/// The ShadowMountPlus payload in the library, newest name first.
fn shadowmount_payload(state: &State) -> Option<Value> {
    let payloads = state.db.payloads().ok()?;
    let mut candidates: Vec<Value> = payloads
        .into_iter()
        .filter(|p| {
            p.get("filename").and_then(Value::as_str).is_some_and(|name| {
                name.to_ascii_lowercase().starts_with("shadowmount")
                    && name.to_ascii_lowercase().ends_with(".elf")
            })
        })
        .filter(|p| {
            p.get("filepath")
                .and_then(Value::as_str)
                .is_some_and(|path| std::path::Path::new(path).is_file())
        })
        .collect();
    candidates.sort_by(|a, b| {
        b.get("filename")
            .and_then(Value::as_str)
            .cmp(&a.get("filename").and_then(Value::as_str))
    });
    candidates.into_iter().next()
}

/// Why the API does not answer, so the page can say what to do about it:
/// `offline` is nothing answering at all, `stopped` is a console whose loader
/// is up but which is not running ShadowMount.
async fn diagnose(state: &State, ip: &str) -> Value {
    let probe_ip = ip.to_string();
    let loader = tokio::task::spawn_blocking(move || {
        probe::port_open(&probe_ip, probe::ELF_LOADER_PORT, Duration::from_millis(1500))
    })
    .await
    .unwrap_or(false);
    let payload = shadowmount_payload(state).is_some();
    json!({
        "reason": if loader { "stopped" } else { "offline" },
        "can_start": loader && payload,
        "has_payload": payload,
    })
}

/// A ShadowMount error, in the shape the web UI handles.
fn refused(error: shadowmount::Error) -> Response {
    match error {
        shadowmount::Error::Unreachable(message) => fail(StatusCode::BAD_GATEWAY, message),
        shadowmount::Error::Refused { not_found, message } => fail(
            if not_found {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::BAD_REQUEST
            },
            message,
        ),
    }
}

/// Everything the page needs in one round trip.
pub async fn overview(state: Shared, Path(ip): Path<String>) -> Response {
    if !valid(&ip) {
        return bad_ip();
    }
    let port = shadowmount_port(&state);
    let (version, games, storage) = tokio::join!(
        shadowmount::get(&state.http, &ip, port, "/version"),
        shadowmount::call(
            &state.http,
            &ip,
            port,
            "/games",
            json!({ "include_size": true }),
            Duration::from_secs(20)
        ),
        shadowmount::get(&state.http, &ip, port, "/storage"),
    );
    let (version, games, storage) = match (version, games, storage) {
        (Ok(version), Ok(games), Ok(storage)) => (version, games, storage),
        (Err(e), _, _) | (_, Err(e), _) | (_, _, Err(e)) => {
            if !matches!(e, shadowmount::Error::Unreachable(_)) {
                return refused(e);
            }
            let why = diagnose(&state, &ip).await;
            let offline = why.get("reason").and_then(Value::as_str) == Some("offline");
            let mut answer = json!({
                "error": if offline {
                    format!("The console at {ip} is not answering - it is off, in rest mode, or the jailbreak has not been run since it was turned on.")
                } else {
                    "ShadowMountPlus is not running on the console.".to_string()
                },
            });
            if let (Some(answer), Some(why)) = (answer.as_object_mut(), why.as_object()) {
                answer.extend(why.clone());
            }
            return (StatusCode::BAD_GATEWAY, Json(answer)).into_response();
        }
    };
    // A job only exists while one runs, so its absence is not a failure.
    let job = shadowmount::get(&state.http, &ip, port, "/games/storage/status")
        .await
        .ok();

    let volumes = rules::build_volumes(storage.get("mounts").and_then(Value::as_array));
    let destinations =
        rules::build_destinations(&volumes, storage.get("destinations").and_then(Value::as_array));
    let listed: Vec<Value> = games
        .get("games")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .map(|mut game| {
            let title_id = game
                .get("title_id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let storage = rules::storage_of(game.get("path").and_then(Value::as_str).unwrap_or(""));
            if let Some(game) = game.as_object_mut() {
                game.insert("icon".into(), icon_path(&ip, &title_id, game.get("icon_url")));
                game.insert(
                    "storage".into(),
                    json!({ "id": storage.id, "label": storage.label, "root": storage.root }),
                );
            }
            game
        })
        .collect();

    ok(json!({
        "version": version.get("shadowmount_version"),
        "capabilities": version.get("capabilities").cloned().unwrap_or(json!([])),
        "games": listed,
        "volumes": volumes,
        "destinations": destinations,
        "job": job,
    }))
}

/// The icon's own URL, carrying the stamp the console put on it so the
/// browser may cache it until the title is reinstalled.
fn icon_path(ip: &str, title_id: &str, icon_url: Option<&Value>) -> Value {
    let Some(url) = icon_url.and_then(Value::as_str).filter(|u| !u.is_empty()) else {
        return Value::Null;
    };
    let stamp = url
        .split(['?', '&'])
        .find_map(|part| part.strip_prefix("v="))
        .filter(|v| !v.is_empty());
    json!(match stamp {
        Some(v) => format!("/api/library/{ip}/icon/{title_id}?v={v}"),
        None => format!("/api/library/{ip}/icon/{title_id}"),
    })
}

/// Sends ShadowMountPlus from the payload library and waits for its API.
pub async fn start(state: Shared, Path(ip): Path<String>) -> Response {
    if !valid(&ip) {
        return bad_ip();
    }
    let port = shadowmount_port(&state);
    let probe_ip = ip.clone();
    let (running, loader) = tokio::task::spawn_blocking(move || {
        (
            probe::port_open(&probe_ip, port, Duration::from_millis(1500)),
            probe::port_open(&probe_ip, probe::ELF_LOADER_PORT, Duration::from_secs(2)),
        )
    })
    .await
    .unwrap_or((false, false));
    if running {
        return ok(json!({ "success": true, "already_running": true }));
    }
    if !loader {
        return fail(
            StatusCode::CONFLICT,
            format!(
                "The ELF loader (port {}) is not reachable on {ip}",
                probe::ELF_LOADER_PORT
            ),
        );
    }
    let Some(payload) = shadowmount_payload(&state) else {
        return fail(
            StatusCode::CONFLICT,
            "No ShadowMountPlus payload in the payload library - add shadowmountplus.elf under Payloads first",
        );
    };
    let filename = payload
        .get("filename")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let filepath = payload
        .get("filepath")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    state.log("info", format!("library {ip}: sending {filename}"));
    let send_ip = ip.clone();
    let sent = tokio::task::spawn_blocking(move || {
        let bytes = std::fs::read(&filepath)?;
        probe::send_elf(&send_ip, probe::ELF_LOADER_PORT, &bytes)
    })
    .await;
    match sent {
        Ok(Ok(_)) => {}
        Ok(Err(e)) => return fail(StatusCode::BAD_GATEWAY, e),
        Err(e) => return fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
    for _ in 0..43 {
        tokio::time::sleep(Duration::from_millis(700)).await;
        let probe_ip = ip.clone();
        let up =
            tokio::task::spawn_blocking(move || probe::port_open(&probe_ip, port, Duration::from_secs(1)))
                .await
                .unwrap_or(false);
        if up {
            return ok(json!({ "success": true }));
        }
    }
    fail(
        StatusCode::GATEWAY_TIMEOUT,
        format!("Sent {filename} but its API did not come up on port {port} within 30 s. Check that \"Allow local network access\" is enabled in ShadowMount's settings."),
    )
}

// ── Icons ──────────────────────────────────────────────────────────────────

/// Icons change only when a title is reinstalled, and the URL carries the
/// stamp that says so, so they are kept here and cached hard by the browser.
/// Oldest out first, as a plain list of at most this many.
const ICON_CACHE_MAX: usize = 400;

/// The cache: a key and the PNG behind it, in the order they arrived.
type IconCache = Mutex<Vec<(String, Vec<u8>)>>;

fn icon_cache() -> &'static IconCache {
    static CACHE: OnceLock<IconCache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(Vec::new()))
}

pub async fn icon(
    state: Shared,
    Path((ip, title_id)): Path<(String, String)>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    if !valid(&ip) || !rules::is_valid_title_id(&title_id) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let stamp = query.get("v").cloned().unwrap_or_default();
    let key = format!("{ip}|{title_id}|{stamp}");
    let cached = {
        let cache = icon_cache().lock().unwrap_or_else(|p| p.into_inner());
        cache
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, bytes)| bytes.clone())
    };
    let bytes = match cached {
        Some(bytes) => bytes,
        None => {
            let fetched = if is_ps4(&state, &ip) {
                let (port, login) = connection(&state, &ip);
                let path = format!("/user/appmeta/{title_id}/icon0.png");
                let ip = ip.clone();
                tokio::task::spawn_blocking(move || {
                    p5_console::ftp::download(&ip, port, &login, &path, MAX_ICON)
                })
                .await
                .map_err(anyhow::Error::from)
                .and_then(|r| r)
            } else {
                shadowmount::icon(&state.http, &ip, shadowmount_port(&state), &title_id).await
            };
            let Ok(bytes) = fetched else {
                return StatusCode::NOT_FOUND.into_response();
            };
            let mut cache = icon_cache().lock().unwrap_or_else(|p| p.into_inner());
            if cache.len() >= ICON_CACHE_MAX {
                cache.remove(0);
            }
            cache.push((key, bytes.clone()));
            bytes
        }
    };
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "image/png"),
            (
                header::CACHE_CONTROL,
                if stamp.is_empty() {
                    "public, max-age=300"
                } else {
                    "public, max-age=604800, immutable"
                },
            ),
        ],
        bytes,
    )
        .into_response()
}

// ── The storage job, scans, and what the page does to one game ─────────────

pub async fn job(state: Shared, Path(ip): Path<String>) -> Response {
    if !valid(&ip) {
        return bad_ip();
    }
    match shadowmount::get(
        &state.http,
        &ip,
        shadowmount_port(&state),
        "/games/storage/status",
    )
    .await
    {
        Ok(answer) => {
            // The screen polls this while the job runs, so this is where the
            // console is let go of again - as soon as it is no longer busy.
            if answer.get("active") != Some(&json!(true)) {
                crate::keepawake::release(&state, &ip).await;
            }
            ok(answer)
        }
        Err(e) => refused(e),
    }
}

pub async fn cancel_job(state: Shared, Path(ip): Path<String>, Json(body): Json<Value>) -> Response {
    if !valid(&ip) {
        return bad_ip();
    }
    let Some(job_id) = body
        .get("job_id")
        .and_then(|v| v.as_i64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
    else {
        return fail(StatusCode::BAD_REQUEST, "job_id required");
    };
    state.log("info", format!("library {ip}: cancel storage job {job_id}"));
    match shadowmount::call(
        &state.http,
        &ip,
        shadowmount_port(&state),
        "/games/storage/cancel",
        json!({ "job_id": job_id }),
        Duration::from_secs(20),
    )
    .await
    {
        Ok(answer) => ok(answer),
        Err(e) => refused(e),
    }
}

pub async fn scan(state: Shared, Path(ip): Path<String>, body: Option<Json<Value>>) -> Response {
    if !valid(&ip) {
        return bad_ip();
    }
    let reset = body
        .and_then(|Json(body)| body.get("reset_attempts").and_then(Value::as_bool))
        .unwrap_or(false);
    match shadowmount::call(
        &state.http,
        &ip,
        shadowmount_port(&state),
        "/scan",
        json!({ "reset_attempts": reset }),
        Duration::from_secs(20),
    )
    .await
    {
        Ok(answer) => ok(answer),
        Err(e) => refused(e),
    }
}

/// `mount`, `unmount` and `uninstall` act at once; `move`, `copy`, `unpack`
/// and `delete` start ShadowMount's single storage job, which `/job` follows.
pub async fn operation(
    state: Shared,
    Path((ip, title_id, op)): Path<(String, String, String)>,
    body: Option<Json<Value>>,
) -> Response {
    if !valid(&ip) {
        return bad_ip();
    }
    if !rules::is_valid_title_id(&title_id) {
        return fail(StatusCode::BAD_REQUEST, "Invalid title id");
    }
    if !rules::OPERATIONS.contains(&op.as_str()) {
        return fail(StatusCode::BAD_REQUEST, "Unknown operation");
    }
    // move/copy/unpack is a game's worth of copying, done by the console
    // itself: hold it awake for it. Nothing here waits for the job, so the
    // hold carries its own limit and `job` below lifts it when it is over.
    if matches!(op.as_str(), "move" | "copy" | "unpack") {
        crate::keepawake::hold_for(&state, &ip, 120).await;
    }
    let body = body.map(|Json(body)| body).unwrap_or(Value::Null);
    let mut payload = json!({ "title_id": title_id });
    let mut destination = None;
    if matches!(op.as_str(), "move" | "copy" | "unpack") {
        let dir = body
            .get("destination_dir")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim_end_matches('/')
            .to_string();
        if !rules::is_safe_console_dir(&dir) {
            return fail(
                StatusCode::BAD_REQUEST,
                "destination_dir must be an absolute path on the console",
            );
        }
        if let Some(payload) = payload.as_object_mut() {
            payload.insert("destination_dir".into(), json!(dir));
            if op == "unpack" {
                payload.insert(
                    "delete_source".into(),
                    json!(body
                        .get("delete_source")
                        .and_then(Value::as_bool)
                        .unwrap_or(false)),
                );
            }
        }
        destination = Some(dir);
    }
    if op == "delete" {
        // Deletes the game's files for good: the caller has to say so.
        if body.get("confirm").and_then(Value::as_bool) != Some(true) {
            return fail(StatusCode::BAD_REQUEST, "confirm required");
        }
        if let Some(payload) = payload.as_object_mut() {
            payload.insert("confirm".into(), json!(true));
        }
    }
    state.log(
        "info",
        match &destination {
            Some(dir) => format!("library {ip}: {op} {title_id} -> {dir}"),
            None => format!("library {ip}: {op} {title_id}"),
        },
    );
    match shadowmount::call(
        &state.http,
        &ip,
        shadowmount_port(&state),
        &format!("/games/{op}"),
        payload,
        Duration::from_secs(60),
    )
    .await
    {
        Ok(answer) => ok(answer),
        Err(e) => refused(e),
    }
}

// ── The PS4, which has no such API ─────────────────────────────────────────

/// What a PS4 has installed, read out of its own `app.db` over FTP. Nothing
/// on the console is written: the file is copied here and queried read-only.
pub async fn ps4(state: Shared, Path(ip): Path<String>) -> Response {
    if !valid(&ip) {
        return bad_ip();
    }
    let (port, login) = connection(&state, &ip);
    let Some(dir) = state.data_dir.clone() else {
        return fail(
            StatusCode::NOT_IMPLEMENTED,
            "This build has nowhere to put the console's app.db while it is read",
        );
    };
    let fetch_ip = ip.clone();
    let read = tokio::task::spawn_blocking(move || -> anyhow::Result<Vec<Value>> {
        let bytes = p5_console::ftp::download(
            &fetch_ip,
            port,
            &login,
            "/system_data/priv/mms/app.db",
            MAX_APP_DB,
        )?;
        // SQLite reads a file, so the copy lands in this build's own folder
        // and goes again at once.
        std::fs::create_dir_all(&dir)?;
        let file = dir.join(format!("ps4-app-{}.db", std::process::id()));
        std::fs::write(&file, &bytes)?;
        let games = p5_store::ps4_library::read(&file);
        let _ = std::fs::remove_file(&file);
        games
    })
    .await;
    match read {
        Ok(Ok(games)) => {
            let games: Vec<Value> = games
                .into_iter()
                .map(|mut game| {
                    let id = game
                        .get("title_id")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    if let Some(game) = game.as_object_mut() {
                        game.insert("icon".into(), json!(format!("/api/library/{ip}/icon/{id}")));
                    }
                    game
                })
                .collect();
            ok(json!({
                "platform": "ps4",
                "source": "app.db",
                "count": games.len(),
                "games": games,
            }))
        }
        Ok(Err(e)) => {
            state.log("warn", format!("PS4 library {ip}: {e}"));
            fail(
                StatusCode::BAD_GATEWAY,
                format!("Could not read the PS4 library over FTP: {e}. Make sure GoldHEN FTP is enabled."),
            )
        }
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

/// Remote Package Installer's own app removal, which is the only supported
/// way: deleting `/user/app` over FTP would leave the console's app database
/// inconsistent. The carry-over job calls it too, for a move.
pub(crate) async fn rpi_uninstall(state: &State, ip: &str, title_id: &str) -> Result<Value, String> {
    let response = state
        .http
        .post(format!("http://{ip}:{RPI_PORT}/api/uninstall_game"))
        .json(&json!({ "title_id": title_id }))
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let code = response.status();
    let body: Value = response.json().await.unwrap_or(Value::Null);
    let refused = body.get("error").and_then(Value::as_str).map(str::to_string);
    if !code.is_success() || refused.is_some() || body.get("success") == Some(&json!(false)) {
        return Err(refused.unwrap_or_else(|| format!("Remote Package Installer returned HTTP {code}")));
    }
    Ok(body)
}

pub async fn ps4_uninstall(
    state: Shared,
    Path((ip, title_id)): Path<(String, String)>,
    Json(body): Json<Value>,
) -> Response {
    if !valid(&ip) {
        return bad_ip();
    }
    if !rules::is_valid_title_id(&title_id) {
        return fail(StatusCode::BAD_REQUEST, "Invalid title id");
    }
    if body.get("confirm").and_then(Value::as_bool) != Some(true) {
        return fail(StatusCode::BAD_REQUEST, "confirm required");
    }
    match rpi_uninstall(&state, &ip, &title_id).await {
        Ok(body) => {
            state.log("info", format!("PS4 uninstall {title_id} on {ip}"));
            ok(json!({ "success": true, "title_id": title_id, "result": body }))
        }
        Err(why) => fail(
            StatusCode::BAD_GATEWAY,
            format!(
                "PS4 uninstall failed: {why}. Make sure Remote Package Installer is running on the console."
            ),
        ),
    }
}

// ── A package from this machine onto a PS4 ────────────────────────────────
//
// Remote Package Installer fetches the file itself, so the browser cannot
// hand it over: this app serves the package for a while under a URL that is
// only a random token, and tells RPI where to find it. The token carries no
// path, expires by itself, and can only ever name a file this app chose.

/// How long one of those URLs works for.
const PKG_LINK_TTL: Duration = Duration::from_secs(6 * 60 * 60);

/// Hands out a URL for one file, and forgets the ones that have expired.
fn issue_link(state: &State, file: std::path::PathBuf) -> String {
    let token = hex::encode(<sha2::Sha256 as sha2::Digest>::digest(
        format!("{}-{:?}", std::process::id(), std::time::SystemTime::now()).as_bytes(),
    ))[..48]
        .to_string();
    if let Ok(mut links) = state.pkg_links.lock() {
        links.retain(|(_, _, until)| *until > std::time::Instant::now());
        links.push((token.clone(), file, std::time::Instant::now() + PKG_LINK_TTL));
    }
    token
}

fn file_for(state: &State, token: &str) -> Option<std::path::PathBuf> {
    let links = state.pkg_links.lock().ok()?;
    links
        .iter()
        .find(|(known, _, until)| known == token && *until > std::time::Instant::now())
        .map(|(_, file, _)| file.clone())
}

fn forget_link(state: &State, token: &str) {
    if let Ok(mut links) = state.pkg_links.lock() {
        links.retain(|(known, _, _)| known != token);
    }
}

/// Serves a package to the console, in whole or in part: RPI may resume a
/// read, so a `Range` is answered as one.
pub async fn serve_pkg(
    state: Shared,
    Path((token, _name)): Path<(String, String)>,
    request: axum::extract::Request,
) -> Response {
    use p5_domain::ranges;

    let Some(file) = file_for(&state, &token) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Ok(meta) = std::fs::metadata(&file) else {
        forget_link(&state, &token);
        return StatusCode::NOT_FOUND.into_response();
    };
    if !meta.is_file() {
        forget_link(&state, &token);
        return StatusCode::NOT_FOUND.into_response();
    }
    let size = meta.len();
    let asked = request
        .headers()
        .get(header::RANGE)
        .and_then(|value| value.to_str().ok());
    let span = match ranges::parse(asked, size) {
        Ok(span) => span,
        Err(_) => {
            return (
                StatusCode::RANGE_NOT_SATISFIABLE,
                [(header::CONTENT_RANGE, ranges::unsatisfiable(size))],
            )
                .into_response()
        }
    };
    let name = ranges::safe_filename(
        &file
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_default(),
    );
    let head = request.method() == axum::http::Method::HEAD;
    let (code, from, length) = match &span {
        Some(span) => (StatusCode::PARTIAL_CONTENT, span.start, span.len()),
        None => (StatusCode::OK, 0, size),
    };
    let mut headers = axum::http::HeaderMap::new();
    let mut set = |key: header::HeaderName, value: String| {
        if let Ok(value) = value.parse() {
            headers.insert(key, value);
        }
    };
    set(header::CONTENT_TYPE, "application/octet-stream".into());
    set(header::ACCEPT_RANGES, "bytes".into());
    set(header::CONTENT_LENGTH, length.to_string());
    set(
        header::CONTENT_DISPOSITION,
        format!("attachment; filename=\"{name}\""),
    );
    if let Some(span) = &span {
        set(header::CONTENT_RANGE, ranges::content_range(span, size));
    }
    if head {
        return (code, headers).into_response();
    }
    // Read in pieces: a package is gigabytes, and the console reads it
    // whole.
    let body = match read_span(&file, from, length) {
        Ok(bytes) => bytes,
        Err(e) => return fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    };
    (code, headers, Body::from(body)).into_response()
}

fn read_span(file: &std::path::Path, from: u64, length: u64) -> std::io::Result<Vec<u8>> {
    use std::io::{Read, Seek};
    let mut handle = std::fs::File::open(file)?;
    handle.seek(std::io::SeekFrom::Start(from))?;
    let mut bytes = Vec::with_capacity(usize::try_from(length).unwrap_or(0));
    handle.take(length).read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// Asks the PS4's Remote Package Installer to fetch a package from here.
pub async fn ps4_install(state: Shared, Path(ip): Path<String>, Json(body): Json<Value>) -> Response {
    if !valid(&ip) {
        return bad_ip();
    }
    let Some(path) = body
        .get("local_path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|path| !path.is_empty())
    else {
        return fail(StatusCode::BAD_REQUEST, "Select an existing local .pkg file");
    };
    let file = std::path::PathBuf::from(path);
    if !p5_domain::localpath::is_allowed(&file) {
        return fail(StatusCode::BAD_REQUEST, "Select an existing local .pkg file");
    }
    let Ok(meta) = std::fs::metadata(&file) else {
        return fail(StatusCode::BAD_REQUEST, "Select an existing local .pkg file");
    };
    if !meta.is_file() || meta.len() == 0 || !p5_domain::install::is_package(path) {
        return fail(StatusCode::BAD_REQUEST, "Install expects a non-empty .pkg file");
    }
    if !is_ps4(&state, &ip) {
        return fail(
            StatusCode::BAD_REQUEST,
            "The selected console profile is not a PS4",
        );
    }
    // The console downloads from this app, so the address it is given has to
    // be one the console can reach - not this app's own loopback.
    let base = body
        .get("manager_url")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .trim_end_matches('/')
        .to_string();
    if !reachable_from_a_console(&base) {
        return fail(
            StatusCode::BAD_REQUEST,
            "Manager URL must be an HTTP(S) address reachable from the PS4, not localhost",
        );
    }
    let name = file
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_default();
    let token = issue_link(&state, file.clone());
    let url = format!("{base}/api/library/ps4/pkg/{token}/{}", encode_path(&name));
    let answer = state
        .http
        .post(format!("http://{ip}:{RPI_PORT}/api/install"))
        .json(&json!({ "type": "direct", "packages": [url] }))
        .timeout(Duration::from_secs(15))
        .send()
        .await;
    let failed = |why: String| {
        fail(
            StatusCode::BAD_GATEWAY,
            format!("PS4 install failed: {why}. Make sure Remote Package Installer is open on the console."),
        )
    };
    let response = match answer {
        Ok(response) => response,
        Err(e) => {
            forget_link(&state, &token);
            return failed(e.to_string());
        }
    };
    let code = response.status();
    let result: Value = response.json().await.unwrap_or(Value::Null);
    let refused = result.get("error").and_then(Value::as_str).map(str::to_string);
    if !code.is_success() || refused.is_some() || result.get("success") == Some(&json!(false)) {
        forget_link(&state, &token);
        return fail(
            StatusCode::BAD_GATEWAY,
            refused.unwrap_or_else(|| {
                format!("Remote Package Installer returned HTTP {code}. Make sure RPI is open on the PS4.")
            }),
        );
    }
    state.log("info", format!("PS4 RPI install requested: {name} -> {ip}"));
    ok(json!({ "success": true, "filename": name, "result": result }))
}

/// An address a console on the network can fetch from: http or https, no
/// credentials, and not this machine talking to itself.
fn reachable_from_a_console(base: &str) -> bool {
    let Some(rest) = base
        .strip_prefix("http://")
        .or_else(|| base.strip_prefix("https://"))
    else {
        return false;
    };
    let authority = rest.split('/').next().unwrap_or_default();
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    let host = authority
        .rsplit_once(':')
        .map(|(host, _)| host)
        .unwrap_or(authority);
    !matches!(host, "localhost" | "127.0.0.1" | "::1" | "[::1]")
}

/// Percent-encoding for one path segment.
fn encode_path(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

// ── A PS4 game on a PS5, without installing it ────────────────────────────
//
// An installed PS4 game keeps its own package at /user/app/<title>/app.pkg
// (its update at /user/patch/<title>/patch.pkg), so there is nothing to
// dump: the package is copied straight to a folder the user picks on the
// PS5 and ShadowMount is told to scan that folder. The game is then played
// from where it lies - the console's own storage gets nothing, and removing
// it is removing the folder.

/// Starts the copy. It runs on its own, as a job in the upload queue, so the
/// Tasks screen follows it like any other transfer.
pub async fn ps4_game(state: Shared, Path(ip): Path<String>, Json(body): Json<Value>) -> Response {
    if !valid(&ip) {
        return bad_ip();
    }
    let Some(from) = body
        .get("from_ip")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|from| !from.is_empty())
    else {
        return fail(StatusCode::BAD_REQUEST, "from_ip (the PS4) is required");
    };
    if from.parse::<std::net::IpAddr>().is_err() {
        return fail(StatusCode::BAD_REQUEST, "from_ip is not an address");
    }
    let title = body
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if !rules::is_valid_title_id(&title) {
        return fail(StatusCode::BAD_REQUEST, "a title id like CUSA12345 is required");
    }
    let folder = body
        .get("folder")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim_end_matches('/')
        .to_string();
    if !rules::is_safe_console_dir(&folder) {
        return fail(
            StatusCode::BAD_REQUEST,
            "folder must be an absolute path on the PS5",
        );
    }
    // A move is the same copy, with the PS4's own uninstall after it: the
    // files go nowhere the console knows about, so the title has to be
    // removed the supported way or app.db keeps a row with nothing behind it.
    let uninstall_after = body
        .get("uninstall_after")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let request = json!({
        "from_ip": from,
        "ip": ip,
        "title": title,
        "folder": folder,
        "scan_path": folder,
        "uninstall_after": uninstall_after,
        // "and install": the destination installs the package it is handed,
        // instead of the copy only being registered with ShadowMount.
        "install": body.get("install").and_then(Value::as_bool).unwrap_or(false),
    });
    let id = state.jobs.add("ps4-game", &title, request);
    state.log(
        "info",
        format!(
            "Carrying {title} from {from} to {ip}:{folder}/{title}{}",
            if uninstall_after { " (move)" } else { "" }
        ),
    );
    ok(json!({
        "success": true,
        "job": { "id": id, "job_id": id, "kind": "ps4-game", "state": "running", "step": "" },
    }))
}

/// The PS4 packages that could be carried over to a PS5, with their sizes.
pub async fn ps4_packages(state: Shared, Path(ip): Path<String>) -> Response {
    if !valid(&ip) {
        return bad_ip();
    }
    let (port, login) = connection(&state, &ip);
    let fetch_ip = ip.clone();
    let listed =
        tokio::task::spawn_blocking(move || p5_console::ftp::ps4_packages(&fetch_ip, port, &login)).await;
    match listed {
        Ok(Ok(packages)) => ok(json!({
            "packages": packages
                .into_iter()
                .map(|(title_id, app, patch)| json!({
                    "title_id": title_id,
                    "app_bytes": app,
                    "patch_bytes": patch,
                }))
                .collect::<Vec<Value>>(),
        })),
        Ok(Err(_)) => fail(
            StatusCode::BAD_GATEWAY,
            format!("No FTP on the PS4 at {ip} - start it on the console."),
        ),
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_icons_url_carries_the_stamp_the_console_put_on_it() {
        assert_eq!(
            icon_path("10.0.0.5", "CUSA12345", Some(&json!("http://x/icon?v=7f3"))),
            json!("/api/library/10.0.0.5/icon/CUSA12345?v=7f3")
        );
        assert_eq!(
            icon_path("10.0.0.5", "CUSA12345", Some(&json!("http://x/icon"))),
            json!("/api/library/10.0.0.5/icon/CUSA12345")
        );
        // No icon on the console is no URL, not one that answers 404.
        assert_eq!(icon_path("10.0.0.5", "CUSA12345", None), Value::Null);
        assert_eq!(icon_path("10.0.0.5", "CUSA12345", Some(&json!(""))), Value::Null);
    }
}
