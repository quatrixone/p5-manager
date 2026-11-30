//! The Marketplace: the items published in the project's catalog, and
//! installing one. A template becomes an autoload sequence, a script becomes
//! one of the user's own input scripts, and a payload's files are fetched
//! from the author's own release page - checked against the SHA-256 the
//! listing pins - into the payload library. Nothing is stored in this
//! repository, and nothing is installed that the listing did not pin.

use crate::reply::{fail, ok};
use crate::state::{Shared, State};
use axum::extract::{Path, Query};
use axum::http::StatusCode;
use axum::response::Response;
use axum::Json;
use p5_domain::store as rules;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::time::Duration;

/// How long a fetched index is good for, as the Node backend keeps it.
const INDEX_TTL: Duration = Duration::from_secs(10 * 60);

/// The index, from the catalog or from the copy this process already has.
async fn index(state: &State, force: bool) -> Result<Value, (StatusCode, String)> {
    if !force {
        if let Some(cached) = state.store_index.lock().ok().and_then(|cache| {
            cache
                .as_ref()
                .filter(|(at, _)| at.elapsed() < INDEX_TTL)
                .map(|(_, data)| data.clone())
        }) {
            return Ok(cached);
        }
    }
    let url = format!("{}index.json", rules::store_base());
    let answer = state
        .http
        .get(&url)
        .timeout(Duration::from_secs(15))
        .header("Cache-Control", "no-cache")
        .send()
        .await
        .map_err(|e| {
            (
                StatusCode::BAD_GATEWAY,
                format!("the marketplace is not reachable: {e}"),
            )
        })?;
    if !answer.status().is_success() {
        return Err((
            StatusCode::BAD_GATEWAY,
            format!("the marketplace answered {}", answer.status().as_u16()),
        ));
    }
    let data: Value = answer.json().await.map_err(|_| {
        (
            StatusCode::BAD_GATEWAY,
            "the marketplace index is not JSON".to_string(),
        )
    })?;
    // Every entry has to be one this app could fetch and install.
    let usable = data.get("items").and_then(Value::as_array).is_some_and(|items| {
        items.iter().all(|item| {
            rules::store_dir(item.get("kind").and_then(Value::as_str).unwrap_or_default()).is_some()
                && item
                    .get("id")
                    .and_then(Value::as_str)
                    .is_some_and(rules::is_item_id)
                && item
                    .get("version")
                    .and_then(Value::as_i64)
                    .is_some_and(|v| v >= 1)
        })
    });
    if !usable {
        return Err((
            StatusCode::BAD_GATEWAY,
            "the marketplace index is not usable".to_string(),
        ));
    }
    if let Ok(mut cache) = state.store_index.lock() {
        *cache = Some((std::time::Instant::now(), data.clone()));
    }
    Ok(data)
}

/// One item's own file, checked the way the catalog's workflow checks it.
async fn item(state: &State, kind: &str, id: &str) -> Result<Value, (StatusCode, String)> {
    let listed = index(state, false).await?;
    let known = listed
        .get("items")
        .and_then(Value::as_array)
        .is_some_and(|items| {
            items.iter().any(|entry| {
                entry.get("kind").and_then(Value::as_str) == Some(kind)
                    && entry.get("id").and_then(Value::as_str) == Some(id)
            })
        });
    if !known {
        return Err((
            StatusCode::NOT_FOUND,
            "no such item in the marketplace".to_string(),
        ));
    }
    // The id and the kind came out of the index, so neither can be a path.
    let Some(folder) = rules::store_dir(kind) else {
        return Err((StatusCode::NOT_FOUND, "no such kind of item".to_string()));
    };
    let url = format!("{}{folder}/{id}.json", rules::store_base());
    let answer = state
        .http
        .get(&url)
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .map_err(|e| {
            (
                StatusCode::BAD_GATEWAY,
                format!("the marketplace is not reachable: {e}"),
            )
        })?;
    if !answer.status().is_success() {
        return Err((
            StatusCode::BAD_GATEWAY,
            format!("the marketplace answered {}", answer.status().as_u16()),
        ));
    }
    let fetched: Value = answer
        .json()
        .await
        .map_err(|_| (StatusCode::BAD_GATEWAY, "that item is not JSON".to_string()))?;
    let fetched = p5_domain::catalog_links::decode(&fetched);
    let errors = rules::validate(&fetched);
    if !errors.is_empty() {
        return Err((
            StatusCode::BAD_GATEWAY,
            format!("the item is not usable: {}", errors.join("; ")),
        ));
    }
    if fetched.get("kind").and_then(Value::as_str) != Some(kind)
        || fetched.get("id").and_then(Value::as_str) != Some(id)
    {
        return Err((
            StatusCode::BAD_GATEWAY,
            "the item does not match its listing".to_string(),
        ));
    }
    Ok(fetched)
}

fn refuse((code, message): (StatusCode, String)) -> Response {
    (code, Json(json!({ "success": false, "error": message }))).into_response()
}

use axum::response::IntoResponse;

/// The catalog's items for the feed, which needs them as a list rather than
/// as an answer to the browser.
pub async fn index_for_news(state: &State) -> Result<Vec<Value>, String> {
    let listed = index(state, false).await.map_err(|(_, why)| why)?;
    Ok(listed
        .get("items")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default())
}

pub async fn store_index(state: Shared) -> Response {
    match index(&state, false).await {
        Ok(data) => ok(json!({ "success": true, "index": data })),
        Err(e) => refuse(e),
    }
}

pub async fn refresh(state: Shared) -> Response {
    match index(&state, true).await {
        Ok(data) => ok(json!({
            "success": true,
            "items": data.get("items").and_then(Value::as_array).map_or(0, Vec::len),
        })),
        Err(e) => refuse(e),
    }
}

pub async fn one(state: Shared, Path((kind, id)): Path<(String, String)>) -> Response {
    match item(&state, &kind, &id).await {
        Ok(fetched) => {
            let installs = state.db.store_installs().unwrap_or_default();
            let decorated = rules::decorate(&[fetched], &installs);
            ok(json!({ "success": true, "item": decorated.into_iter().next() }))
        }
        Err(e) => refuse(e),
    }
}

/// The listing the page shows: the catalog's items with what this
/// installation already has marked on them.
pub async fn browse(state: Shared, Query(query): Query<HashMap<String, String>>) -> Response {
    let listed = match index(&state, false).await {
        Ok(listed) => listed,
        Err(e) => return refuse(e),
    };
    let items = listed
        .get("items")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let installs = state.db.store_installs().unwrap_or_default();
    let decorated = rules::decorate(&items, &installs);

    let text = |key: &str, fallback: &str| {
        query
            .get(key)
            .map(String::as_str)
            .filter(|value| !value.is_empty())
            .unwrap_or(fallback)
            .to_string()
    };
    let number = |key: &str, fallback: usize| {
        query
            .get(key)
            .and_then(|value| value.parse::<usize>().ok())
            .unwrap_or(fallback)
    };
    let asked = rules::Query {
        platform: text("platform", "ps5"),
        source: text("source", "all"),
        kind: text("kind", "all"),
        category: text("category", "all"),
        text: text("q", ""),
        updates_only: query.get("updatesOnly").map(String::as_str) == Some("1"),
        page: number("page", 1),
        limit: number("limit", 48),
    };
    let mut groups = vec![("marketplace".to_string(), decorated, None)];
    // The hub and the catalogs the user added are further groups in the same
    // list; each carries its own failure as a warning.
    if asked.source == "all" || asked.source == "fpkgi" {
        if let Ok((catalog, _)) = crate::catalogs::hub(&state, &asked.platform, "homebrew", false).await {
            groups.push(("fpkgi".to_string(), catalog.items, catalog.warning));
        }
    }
    for source in state.db.store_sources().unwrap_or_default() {
        if source.get("enabled") != Some(&json!(true)) {
            continue;
        }
        let origin = format!("source:{}", source.get("id").and_then(Value::as_i64).unwrap_or(0));
        if asked.source != "all" && asked.source != origin {
            continue;
        }
        let catalog = crate::catalogs::source(&state, &source, false).await;
        groups.push((origin, catalog.items, catalog.warning));
    }
    let mut answer = rules::browse(&groups, &asked);
    if let Some(answer) = answer.as_object_mut() {
        answer.insert("success".into(), json!(true));
    }
    ok(answer)
}

/// What this installation installed, which is what the "Updates" count reads.
pub async fn installs(state: Shared) -> Response {
    match state.db.store_installs() {
        Ok(installs) => ok(json!({ "success": true, "installs": installs })),
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

// ── Installing ─────────────────────────────────────────────────────────────

/// Installs one item. A template becomes a sequence, a script becomes one of
/// the user's own, and a payload's files are fetched and checked.
pub async fn install(state: Shared, Json(body): Json<Value>) -> Response {
    let (Some(kind), Some(id)) = (
        body.get("kind").and_then(Value::as_str).map(str::to_string),
        body.get("id").and_then(Value::as_str).map(str::to_string),
    ) else {
        return refuse((StatusCode::BAD_REQUEST, "kind and id required".into()));
    };
    let fetched = match item(&state, &kind, &id).await {
        Ok(fetched) => fetched,
        Err(e) => return refuse(e),
    };
    let version = fetched.get("version").and_then(Value::as_i64).unwrap_or(1);
    let name = fetched
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();

    let installed = match kind.as_str() {
        "template" => install_template(&state, &fetched).await,
        "script" => install_script(&state, &fetched),
        "payload" | "homebrew" => install_files(&state, &fetched).await,
        other => Err((
            StatusCode::BAD_REQUEST,
            format!("there is nowhere to install a {other}"),
        )),
    };
    let (local_id, said) = match installed {
        Ok(installed) => installed,
        Err(e) => return refuse(e),
    };
    if let Err(e) = state
        .db
        .save_store_install(&kind, &id, version, &name, &fetched, local_id)
    {
        return fail(StatusCode::INTERNAL_SERVER_ERROR, e);
    }
    state.log("info", format!("Marketplace: installed {kind} {id} ({name})"));
    ok(json!({
        "success": true,
        "kind": kind,
        "id": id,
        "name": name,
        "version": version,
        "local_id": local_id,
        "message": said,
    }))
}

async fn install_template(
    state: &State,
    item: &Value,
) -> Result<(Option<i64>, String), (StatusCode, String)> {
    let name = item
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let steps = item.get("steps").cloned().unwrap_or(Value::Null);
    let trigger = item
        .get("autoTrigger")
        .and_then(Value::as_str)
        .and_then(|trigger| p5_domain::sequence::normalize_trigger(Some(trigger)));
    let sequence = p5_store::Sequence {
        profile_id: None,
        name: name.clone(),
        steps: steps.to_string(),
        schedule_cron: None,
        schedule_enabled: false,
        auto_trigger_config: trigger.map(|_| {
            p5_domain::sequence::TriggerConfig::default()
                .to_json()
                .to_string()
        }),
        auto_trigger: trigger.map(str::to_string),
    };
    // An item installed again replaces the sequence it made before, rather
    // than leaving two with the same name.
    let existing = state
        .db
        .sequence_id_by_name(None, &name)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let id = match existing {
        Some(id) => {
            state
                .db
                .update_sequence(id, &sequence)
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
            id
        }
        None => state
            .db
            .save_sequence(&sequence)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?,
    };
    Ok((
        Some(id),
        format!("\"{name}\" is in Autoload - pick its console there"),
    ))
}

fn install_script(state: &State, item: &Value) -> Result<(Option<i64>, String), (StatusCode, String)> {
    let name = item
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let script = item
        .get("script")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let console_type = item.get("console_type").and_then(Value::as_str);
    let existing = state
        .db
        .input_scripts()
        .unwrap_or_default()
        .into_iter()
        .find(|row| row.get("name").and_then(Value::as_str) == Some(name.as_str()))
        .and_then(|row| row.get("id").and_then(Value::as_i64));
    let id = match existing {
        Some(id) => {
            state
                .db
                .update_input_script(id, &name, &script, console_type)
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
            id
        }
        None => state
            .db
            .save_input_script(&name, &script, console_type)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?,
    };
    Ok((Some(id), format!("\"{name}\" is in My Scripts")))
}

/// A homebrew or payload item: its files, from the author's own release page,
/// each checked against the checksum the listing pins before it is kept.
async fn install_files(state: &State, item: &Value) -> Result<(Option<i64>, String), (StatusCode, String)> {
    let left_out = rules::uninstallable_files(item);
    let Some(dir) = state.payloads_dir.clone() else {
        return Err((
            StatusCode::NOT_IMPLEMENTED,
            "This build has nowhere to keep payloads".into(),
        ));
    };
    let files: Vec<Value> = item
        .get("files")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|file| {
            matches!(
                file.get("type").and_then(Value::as_str),
                Some("elf" | "bin" | "lua")
            )
        })
        .collect();
    if files.is_empty() {
        // A package is not a payload: it is downloaded and then installed on
        // the console, which is the install queue's work.
        let packages: Vec<&Value> = item
            .get("files")
            .and_then(Value::as_array)
            .map(|files| {
                files
                    .iter()
                    .filter(|file| file.get("type").and_then(Value::as_str) == Some("pkg"))
                    .collect()
            })
            .unwrap_or_default();
        if packages.is_empty() {
            return Err((
                StatusCode::NOT_IMPLEMENTED,
                format!(
                    "This core installs .elf, .bin, .lua and .pkg files; {} is a native PS5 archive, which nothing here mounts",
                    if left_out.is_empty() {
                        "this item".to_string()
                    } else {
                        left_out.join(", ")
                    }
                ),
            ));
        }
        return queue_packages(state, &packages).await;
    }
    std::fs::create_dir_all(&dir).map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let mut kept = Vec::new();
    let mut last_id = None;
    for file in &files {
        let name = rules::file_name(file);
        let url = file.get("url").and_then(Value::as_str).unwrap_or_default();
        let pinned = file
            .get("sha256")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let bytes = state
            .http
            .get(url)
            .timeout(Duration::from_secs(300))
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|e| {
                (
                    StatusCode::BAD_GATEWAY,
                    format!("{name} could not be fetched: {e}"),
                )
            })?
            .bytes()
            .await
            .map_err(|e| {
                (
                    StatusCode::BAD_GATEWAY,
                    format!("{name} did not arrive whole: {e}"),
                )
            })?;
        let got = hex::encode(<sha2::Sha256 as sha2::Digest>::digest(&bytes));
        if got != pinned {
            return Err((
                StatusCode::BAD_GATEWAY,
                format!(
                    "{name} is not the file the listing pins (expected {pinned}, got {got}) - nothing was installed"
                ),
            ));
        }
        let path = dir.join(&name);
        std::fs::write(&path, &bytes).map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        let payload = p5_store::Payload {
            name: name.clone(),
            filename: name.clone(),
            filepath: path.to_string_lossy().to_string(),
            size: bytes.len() as i64,
            sha256: Some(got),
            console_type: item
                .get("console_type")
                .and_then(Value::as_str)
                .map(str::to_string),
            source_url: Some(url.to_string()),
            version: item
                .get("app_version")
                .and_then(Value::as_str)
                .map(str::to_string),
        };
        last_id = state.db.save_payload(&payload).ok();
        kept.push(name);
    }
    let mut said = format!("{} is in the payload library", kept.join(", "));
    if !left_out.is_empty() {
        said.push_str(&format!(
            " ({} needs the install queue, which is not in this core yet)",
            left_out.join(", ")
        ));
    }
    Ok((last_id, said))
}

/// A package from the catalog: fetched here, checked against the checksum
/// the listing pins, and then queued for the console to install.
async fn queue_packages(
    state: &State,
    packages: &[&Value],
) -> Result<(Option<i64>, String), (StatusCode, String)> {
    let Some(folder) = state.user_data_dir.clone().map(|dir| dir.join("downloads")) else {
        return Err((
            StatusCode::NOT_IMPLEMENTED,
            "This build has nowhere to put a package".into(),
        ));
    };
    let console = state
        .db
        .profiles()
        .unwrap_or_default()
        .into_iter()
        .find(|profile| {
            profile.get("is_default").and_then(Value::as_i64) == Some(1)
                || profile.get("ip_address").is_some()
        })
        .and_then(|profile| {
            profile
                .get("ip_address")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .ok_or((
            StatusCode::CONFLICT,
            "Add a console first: a package is installed on one".to_string(),
        ))?;
    std::fs::create_dir_all(&folder).map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let mut queued = Vec::new();
    for file in packages {
        let name = rules::file_name(file);
        let url = file.get("url").and_then(Value::as_str).unwrap_or_default();
        let pinned = file
            .get("sha256")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let bytes = state
            .http
            .get(url)
            .timeout(Duration::from_secs(3600))
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|e| {
                (
                    StatusCode::BAD_GATEWAY,
                    format!("{name} could not be fetched: {e}"),
                )
            })?
            .bytes()
            .await
            .map_err(|e| {
                (
                    StatusCode::BAD_GATEWAY,
                    format!("{name} did not arrive whole: {e}"),
                )
            })?;
        let got = hex::encode(<sha2::Sha256 as sha2::Digest>::digest(&bytes));
        if got != pinned {
            return Err((
                StatusCode::BAD_GATEWAY,
                format!("{name} is not the file the listing pins - nothing was installed"),
            ));
        }
        let path = folder.join(&name);
        std::fs::write(&path, &bytes).map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        let request = crate::handlers::queue::plan_install(
            state,
            &json!({
                "ip": console,
                "source_kind": "local",
                "local_path": path.to_string_lossy(),
                "pkg_name": name,
                "delete_after": true,
            }),
        )
        .map_err(|e| (StatusCode::CONFLICT, e))?;
        queued.push(state.jobs.add("install", &name, request));
    }
    let said = format!(
        "{} queued to install on {console} - watch it in Tasks",
        queued.len()
    );
    Ok((None, said))
}

/// Takes an installed item back out: the sequence or script it made, and its
/// record. A payload's file stays in the library, where the user may have
/// renamed or sent it - the Payloads screen removes those.
pub async fn uninstall(state: Shared, Json(body): Json<Value>) -> Response {
    let (Some(kind), Some(id)) = (
        body.get("kind").and_then(Value::as_str).map(str::to_string),
        body.get("id").and_then(Value::as_str).map(str::to_string),
    ) else {
        return refuse((StatusCode::BAD_REQUEST, "kind and id required".into()));
    };
    let Ok(Some((local_id, _))) = state.db.store_install(&kind, &id) else {
        return refuse((StatusCode::NOT_FOUND, "that item is not installed".into()));
    };
    if let Some(local_id) = local_id {
        let _ = match kind.as_str() {
            "template" => state.db.delete_sequence(local_id),
            "script" => state.db.delete_input_script(local_id),
            _ => Ok(false),
        };
    }
    match state.db.delete_store_install(&kind, &id) {
        Ok(_) => {
            state.log("info", format!("Marketplace: removed {kind} {id}"));
            ok(json!({ "success": true }))
        }
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

// ── The FPKGi hub, and the catalogs a user added ──────────────────────────

/// The categories the package browser offers, and where they come from.
pub async fn catalog_categories() -> Response {
    ok(json!({
        "categories": p5_domain::catalog::categories(),
        "repo": p5_domain::catalog::FPKGI_REPO,
    }))
}

/// One page of one category of the hub.
pub async fn catalog(state: Shared, Query(query): Query<HashMap<String, String>>) -> Response {
    let platform = query.get("platform").map(String::as_str).unwrap_or("ps4");
    let category = query.get("category").map(String::as_str).unwrap_or("homebrew");
    let refresh = query.get("refresh").map(String::as_str) == Some("1");
    let (catalog, source_url) = match crate::catalogs::hub(&state, platform, category, refresh).await {
        Ok(read) => read,
        Err(e) => return refuse((StatusCode::BAD_REQUEST, e)),
    };
    let page = query.get("page").and_then(|page| page.parse().ok()).unwrap_or(1);
    let limit = query
        .get("limit")
        .and_then(|limit| limit.parse().ok())
        .unwrap_or(48);
    let mut answer = p5_domain::catalog::page(
        &catalog.items,
        query.get("q").map(String::as_str).unwrap_or_default(),
        page,
        limit,
    );
    if let Some(answer) = answer.as_object_mut() {
        answer.insert("success".into(), json!(true));
        answer.insert("fetchedAt".into(), json!(catalog.fetched_at));
        answer.insert("warning".into(), json!(catalog.warning));
        answer.insert("sourceUrl".into(), json!(source_url));
        // The hub keeps one list for both consoles in some categories.
        answer.insert(
            "sharedCatalog".into(),
            json!(platform == "ps5" && p5_domain::catalog::catalog_path(platform, category).is_none()),
        );
    }
    ok(answer)
}

/// The catalogs the user added.
pub async fn sources(state: Shared) -> Response {
    match state.db.store_sources() {
        Ok(sources) => ok(json!({ "success": true, "sources": sources })),
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

/// Adds one. The address is read once before it is kept, so a catalog that
/// is not one is refused while the user is still looking at the form.
pub async fn add_source(state: Shared, Json(body): Json<Value>) -> Response {
    let url = match p5_domain::catalog::normalize_source_url(
        body.get("url").and_then(Value::as_str).unwrap_or_default(),
    ) {
        Ok(url) => url,
        Err(e) => return refuse((StatusCode::BAD_REQUEST, e)),
    };
    let format = match crate::catalogs::detect(&state.http, &url).await {
        Ok(format) => format,
        Err(e) => return refuse((StatusCode::BAD_REQUEST, e)),
    };
    // A name of its own, or the host it comes from.
    let name = body
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(|name| name.chars().take(80).collect::<String>())
        .unwrap_or_else(|| {
            url.trim_start_matches("https://")
                .split('/')
                .next()
                .unwrap_or("Catalog")
                .to_string()
        });
    let console_type = body
        .get("console_type")
        .and_then(Value::as_str)
        .map(str::to_ascii_lowercase)
        .filter(|kind| kind == "ps4" || kind == "ps5");
    match state
        .db
        .add_store_source(&name, &url, Some(format), console_type.as_deref())
    {
        Ok(id) => {
            state.log("info", format!("Marketplace: added the catalog {name}"));
            ok(json!({ "success": true, "id": id, "format": format, "name": name }))
        }
        Err(e) => refuse((
            StatusCode::CONFLICT,
            format!("that catalog could not be added: {e}"),
        )),
    }
}

pub async fn update_source(state: Shared, Path(id): Path<i64>, Json(body): Json<Value>) -> Response {
    let name = body
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty());
    let enabled = body.get("enabled").and_then(Value::as_bool);
    let console_type = body.get("console_type").map(|value| {
        value
            .as_str()
            .map(str::to_ascii_lowercase)
            .filter(|kind| kind == "ps4" || kind == "ps5")
    });
    match state.db.update_store_source(
        id,
        name,
        enabled,
        console_type.as_ref().map(|console| console.as_deref()),
    ) {
        Ok(true) => {
            // Whatever was read under the old settings is no longer it.
            state.catalogs.forget(&format!("source:{id}"));
            ok(json!({ "success": true }))
        }
        Ok(false) => refuse((StatusCode::NOT_FOUND, "no such catalog".into())),
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

pub async fn remove_source(state: Shared, Path(id): Path<i64>) -> Response {
    match state.db.delete_store_source(id) {
        Ok(true) => {
            state.catalogs.forget(&format!("source:{id}"));
            ok(json!({ "success": true }))
        }
        Ok(false) => refuse((StatusCode::NOT_FOUND, "no such catalog".into())),
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

// ── What is not in this core yet ───────────────────────────────────────────

/// The "New" feed: what has changed in the catalogs since this installation
/// last looked, and what is installed here with a newer listing.
pub async fn news(state: Shared, Query(query): Query<HashMap<String, String>>) -> Response {
    let platform = query.get("platform").map(String::as_str).unwrap_or("ps4");
    if platform != "ps4" && platform != "ps5" {
        return refuse((StatusCode::BAD_REQUEST, "Unknown platform".into()));
    }
    let refresh = query.get("refresh").map(String::as_str) == Some("1");
    let (checked_at, warnings) = crate::news::refresh(&state, refresh).await;

    // What is installed decides as much as what moved in a catalog.
    let installs = state.db.store_installs().unwrap_or_default();
    let pending = move |item: &Value| {
        let (kind, id) = (
            item.get("kind").and_then(Value::as_str).unwrap_or_default(),
            item.get("store_id")
                .or_else(|| item.get("id"))
                .and_then(Value::as_str)
                .unwrap_or_default(),
        );
        installs.iter().any(|have| {
            have.get("kind").and_then(Value::as_str) == Some(kind)
                && have.get("store_id").and_then(Value::as_str) == Some(id)
                && item.get("version").and_then(Value::as_i64).unwrap_or(0)
                    > have.get("version").and_then(Value::as_i64).unwrap_or(0)
        })
    };
    let records = state.news.records();
    let mut answer = p5_domain::news::page(
        &records,
        platform,
        query.get("q").map(String::as_str).unwrap_or_default(),
        query.get("event").map(String::as_str).unwrap_or("all"),
        query.get("page").and_then(|page| page.parse().ok()).unwrap_or(1),
        query
            .get("limit")
            .and_then(|limit| limit.parse().ok())
            .unwrap_or(48),
        &pending,
    );
    if let Some(answer) = answer.as_object_mut() {
        answer.insert("success".into(), json!(true));
        answer.insert("checkedAt".into(), json!(checked_at));
        answer.insert(
            "nextCheckAt".into(),
            json!(checked_at.map(|at| at + p5_domain::news::INTERVAL_MS)),
        );
        answer.insert("warnings".into(), json!(warnings));
    }
    ok(answer)
}

/// Turns something of the user's own into a submission draft and the link
/// that opens it. The draft is unverified by design: only the catalog's own
/// acceptance step, which reads the GitHub identity that opened the issue,
/// authorizes an update or pins an owner.
pub async fn publish(state: Shared, Json(body): Json<Value>) -> Response {
    let kind = body.get("kind").and_then(Value::as_str).unwrap_or_default();
    let local_id = body
        .get("localId")
        .and_then(|id| id.as_i64().or_else(|| id.as_str().and_then(|s| s.parse().ok())));
    let author = body
        .get("author")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    let meta = json!({
        "description": body.get("description").and_then(Value::as_str).unwrap_or_default().trim(),
        "console_type": body.get("console_type").and_then(Value::as_str),
    });

    let mut item = match kind {
        "script" => {
            let Some(row) = local_id.and_then(|id| state.db.input_script(id).ok().flatten()) else {
                return refuse((StatusCode::NOT_FOUND, "no such script".into()));
            };
            p5_domain::store::item_from_script(
                row.get("name").and_then(Value::as_str).unwrap_or_default(),
                row.get("script").and_then(Value::as_str).unwrap_or_default(),
                &meta,
            )
        }
        "template" => {
            let Some(row) = local_id.and_then(|id| state.db.sequence(id).ok().flatten()) else {
                return refuse((StatusCode::NOT_FOUND, "no such sequence".into()));
            };
            let steps: Value = row
                .get("steps")
                .and_then(Value::as_str)
                .and_then(|text| serde_json::from_str(text).ok())
                .unwrap_or(Value::Null);
            p5_domain::store::item_from_sequence(
                row.get("name").and_then(Value::as_str).unwrap_or_default(),
                &steps,
                row.get("auto_trigger").and_then(Value::as_str),
                &meta,
            )
        }
        "homebrew" | "payload" => {
            let Some(submitted) = body.get("item").filter(|item| item.is_object()) else {
                return refuse((StatusCode::BAD_REQUEST, "Provide the homebrew item JSON".into()));
            };
            // The form may paste an item whose links are already sealed.
            let mut item = p5_domain::catalog_links::decode(submitted);
            if let Some(fields) = item.as_object_mut() {
                let name = fields
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                fields.insert("kind".into(), json!(kind));
                fields.insert("id".into(), json!(p5_domain::store::slugify(&name)));
                fields.insert("version".into(), json!(1));
            }
            p5_domain::store::add_meta_for_publish(&mut item, &meta);
            item
        }
        _ => {
            return refuse((
                StatusCode::BAD_REQUEST,
                "Choose script, template, homebrew or payload".into(),
            ))
        }
    };

    // Updating an item already in the catalog counts up from what is there.
    let store_id = body.get("storeId").and_then(Value::as_str);
    let updating = store_id.is_some();
    item = match store_id {
        Some(store_id) => {
            let old = match self::item(&state, kind, store_id).await {
                Ok(old) => old,
                Err(e) => return refuse(e),
            };
            if let Some(fields) = item.as_object_mut() {
                fields.insert("id".into(), old.get("id").cloned().unwrap_or(Value::Null));
            }
            match p5_domain::store::prepare_draft(&item, Some(&old), &author) {
                Ok(draft) => draft,
                Err(e) => return refuse((StatusCode::BAD_REQUEST, e)),
            }
        }
        None => {
            let listed = match index(&state, true).await {
                Ok(listed) => listed,
                Err(e) => return refuse(e),
            };
            let taken = listed
                .get("items")
                .and_then(Value::as_array)
                .is_some_and(|items| {
                    items.iter().any(|entry| {
                        entry.get("kind").and_then(Value::as_str) == Some(kind)
                            && entry.get("id") == item.get("id")
                    })
                });
            if taken {
                return refuse((
                    StatusCode::CONFLICT,
                    "This item id already exists; choose Update my item or use a different name".into(),
                ));
            }
            match p5_domain::store::prepare_draft(&item, None, &author) {
                Ok(draft) => draft,
                Err(e) => return refuse((StatusCode::BAD_REQUEST, e)),
            }
        }
    };

    let errors = rules::validate(&item);
    if !errors.is_empty() {
        return refuse((StatusCode::BAD_REQUEST, errors.join("; ")));
    }
    // Published items carry their links sealed, so a draft does too.
    let json_text = match serde_json::to_string_pretty(&p5_domain::catalog_links::encode(&item)) {
        Ok(text) => text,
        Err(e) => return fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    };
    let (url, prefilled) = rules::issue_url(&item, &json_text, updating);
    ok(json!({
        "success": true,
        // Nothing here proves who the submitter is; the catalog decides that.
        "identityVerified": false,
        "item": item,
        "json": json_text,
        "issueUrl": url,
        "prefilled": prefilled,
    }))
}

pub async fn updates_seen(state: Shared) -> Response {
    let seen = crate::news::mark_seen(&state);
    ok(json!({ "success": true, "seen": seen }))
}

// ── Installing a package a catalog listed ─────────────────────────────────

/// The row an install refers to, read out of the catalog itself rather than
/// trusted from the browser: a listing changes, and what is installed has to
/// be what the list showed.
async fn catalog_item(
    state: &State,
    origin: &str,
    id: &str,
    platform: &str,
) -> Result<Value, (StatusCode, String)> {
    if origin == "fpkgi" {
        for (category, _) in p5_domain::catalog::CATEGORIES {
            let Ok((catalog, _)) = crate::catalogs::hub(state, platform, category, false).await else {
                continue;
            };
            if let Some(found) = catalog
                .items
                .into_iter()
                .find(|item| item.get("id").and_then(Value::as_str) == Some(id))
            {
                return Ok(found);
            }
        }
        return Err((
            StatusCode::NOT_FOUND,
            "that package is no longer in the catalog".to_string(),
        ));
    }
    let Some(source_id) = origin
        .strip_prefix("source:")
        .and_then(|id| id.parse::<i64>().ok())
    else {
        return Err((StatusCode::BAD_REQUEST, "unknown catalog".to_string()));
    };
    let row = state
        .db
        .store_sources()
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .into_iter()
        .find(|row| row.get("id").and_then(Value::as_i64) == Some(source_id))
        .ok_or((StatusCode::NOT_FOUND, "no such catalog".to_string()))?;
    crate::catalogs::source(state, &row, false)
        .await
        .items
        .into_iter()
        .find(|item| item.get("id").and_then(Value::as_str) == Some(id))
        .ok_or((
            StatusCode::NOT_FOUND,
            "that package is no longer in the source".to_string(),
        ))
}

/// `POST /api/store/install-catalog` - a package a catalog listed, onto the
/// console the user picked. It is a job, because the download is as long as
/// the game; the screen watches it under `/api/store/jobs/{id}`.
pub async fn install_catalog(
    state: Shared,
    headers: axum::http::HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let profile_id = body
        .get("profileId")
        .and_then(|id| id.as_i64().or_else(|| id.as_str().and_then(|v| v.parse().ok())));
    let profile = match profile_id.and_then(|id| state.db.profile(id).ok().flatten()) {
        Some(profile) => profile,
        None => {
            return refuse((
                StatusCode::BAD_REQUEST,
                "pick the console to install it on".into(),
            ))
        }
    };
    let Some(ip) = profile
        .get("ip_address")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|ip| !ip.is_empty())
        .map(str::to_string)
    else {
        return refuse((
            StatusCode::BAD_REQUEST,
            "pick the console to install it on".into(),
        ));
    };
    let name_of_console = profile
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or(&ip)
        .to_string();
    let platform = profile
        .get("console_type")
        .and_then(Value::as_str)
        .unwrap_or("ps5")
        .to_string();
    let (origin, id) = (
        body.get("origin")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        body.get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
    );
    let item = match catalog_item(&state, &origin, &id, &platform).await {
        Ok(item) => item,
        Err(e) => return refuse(e),
    };
    if item.get("installable") != Some(&json!(true)) {
        return refuse((
            StatusCode::BAD_REQUEST,
            "this listing has no package this app can install".into(),
        ));
    }
    match item.get("console_type").and_then(Value::as_str) {
        Some(theirs) if theirs != platform => {
            return refuse((
                StatusCode::BAD_REQUEST,
                format!(
                    "this is a {} package and {name_of_console} is not one",
                    theirs.to_uppercase()
                ),
            ))
        }
        _ => {}
    }
    // An address is not the same as a console that is on.
    let reachable = {
        let ip = ip.clone();
        tokio::task::spawn_blocking(move || p5_console::probe::discover(&ip))
            .await
            .unwrap_or(None)
    };
    if reachable.is_none() {
        return refuse((
            StatusCode::BAD_REQUEST,
            format!("{name_of_console} is not on - turn the console on and try again"),
        ));
    }
    // A catalog rarely pins a checksum. Installing anyway is the user's call,
    // and it is theirs to make out loud.
    let verified = item.get("verified") == Some(&json!(true));
    if !verified && body.get("acknowledgeUnverified") != Some(&json!(true)) {
        return refuse((
            StatusCode::PRECONDITION_REQUIRED,
            "this package has no checksum; confirm that you want to install it unverified".into(),
        ));
    }

    let title = item
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("package")
        .to_string();
    let job = state.jobs.add(
        "catalog",
        &title,
        json!({
            "origin": origin,
            "id": id,
            "ip": ip,
            "console_name": name_of_console,
            "platform": platform,
            "verified": verified,
            // Where the console reaches this app, for a PS4: it downloads the
            // package from here, so the address has to be one it can open.
            // The browser just used it, which is why it is read off the request.
            "manager_url": manager_url(&headers),
            "item": item,
        }),
    );
    state.log(
        "info",
        format!("Marketplace: queued the catalog package \"{title}\" from {origin}"),
    );
    ok(json!({
        "success": true,
        "unverified": !verified,
        "job": { "id": job, "state": "running", "step": format!("Queued {title}"), "error": Value::Null },
    }))
}

/// The address the browser reached this app on, which is the one a console on
/// the same network can reach too. Nothing is taken from a header for a
/// request that goes anywhere else: this becomes a URL the console opens.
fn manager_url(headers: &axum::http::HeaderMap) -> String {
    let host = headers
        .get(axum::http::header::HOST)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .trim()
        .to_string();
    if host.is_empty() || host.contains("localhost") || host.starts_with("127.") {
        return String::new();
    }
    format!("http://{host}")
}

/// `GET /api/store/jobs/{id}` - how that install is doing, in the shape the
/// marketplace card polls for.
pub async fn job(state: Shared, Path(id): Path<String>) -> Response {
    let found = state.jobs.with(|queue| {
        queue.get(&id).map(|job| {
            let state_of = match job.status {
                p5_domain::queue::Status::Completed => "done",
                p5_domain::queue::Status::Failed => "failed",
                p5_domain::queue::Status::Cancelled => "failed",
                _ => "running",
            };
            json!({
                "id": job.id,
                "state": state_of,
                "step": job
                    .log
                    .lines()
                    .last()
                    .map(str::to_string)
                    .or_else(|| job.stage.clone())
                    .unwrap_or_default(),
                "progress": job.progress,
                "error": job.error,
                "done": job
                    .log
                    .lines()
                    .filter(|line| line.starts_with("[done] "))
                    .map(|line| line.trim_start_matches("[done] ").to_string())
                    .collect::<Vec<String>>(),
            })
        })
    });
    match found {
        Some(job) => ok(json!({ "success": true, "job": job })),
        None => fail(StatusCode::NOT_FOUND, "no such job"),
    }
}

/// Fetches a file, written as it arrives and hashed on the way: a package is
/// as large as a game. A checksum the listing pinned is checked before the
/// file is used at all.
pub async fn fetch_checked(
    state: &State,
    url: &str,
    into: &std::path::Path,
    pinned: Option<&str>,
    progress: &(dyn Fn(u64, Option<u64>) + Send + Sync),
) -> Result<(), String> {
    use sha2::Digest;
    use tokio::io::AsyncWriteExt;

    if let Some(folder) = into.parent() {
        std::fs::create_dir_all(folder).map_err(|e| e.to_string())?;
    }
    // The same file, already here and already right, is not fetched again.
    if let (Some(pinned), Ok(bytes)) = (pinned, std::fs::read(into)) {
        if hex::encode(sha2::Sha256::digest(&bytes)) == pinned.to_ascii_lowercase() {
            return Ok(());
        }
    }
    let answer = state
        .http
        .get(url)
        .timeout(Duration::from_secs(6 * 60 * 60))
        .send()
        .await
        .map_err(|e| format!("the download could not be started: {e}"))?;
    if !answer.status().is_success() {
        return Err(format!("the download answered HTTP {}", answer.status().as_u16()));
    }
    let total = answer.content_length();
    let part = into.with_extension("part");
    let mut file = tokio::fs::File::create(&part).await.map_err(|e| e.to_string())?;
    let mut hasher = sha2::Sha256::new();
    let mut done = 0_u64;
    let mut answer = answer;
    let result = async {
        while let Some(chunk) = answer
            .chunk()
            .await
            .map_err(|e| format!("the download stopped: {e}"))?
        {
            hasher.update(&chunk);
            file.write_all(&chunk).await.map_err(|e| e.to_string())?;
            done += chunk.len() as u64;
            progress(done, total);
        }
        file.flush().await.map_err(|e| e.to_string())?;
        Ok::<(), String>(())
    }
    .await;
    drop(file);
    if let Err(e) = result {
        let _ = std::fs::remove_file(&part);
        return Err(e);
    }
    let got = hex::encode(hasher.finalize());
    if let Some(pinned) = pinned {
        if got != pinned.to_ascii_lowercase() {
            let _ = std::fs::remove_file(&part);
            return Err("that file is not the one the listing pins - nothing was installed".into());
        }
    }
    std::fs::rename(&part, into).map_err(|e| e.to_string())
}
