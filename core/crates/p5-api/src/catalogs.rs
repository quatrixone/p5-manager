//! Reading the catalogs this app does not own: the public FPKGi Catalog Hub,
//! and the ones a user added. Each is fetched on a timer with a hard size
//! limit, kept in memory, and a failure costs the user a warning rather than
//! their list - so one dead source never empties the Marketplace.

use p5_domain::catalog as rules;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How long a fetched catalog is good for.
const TTL: Duration = Duration::from_secs(15 * 60);
/// How much of one catalog this app is willing to read.
const MAX_BYTES: usize = 32 * 1024 * 1024;

/// Where the hub is published. `P5M_FPKGI_CATALOG_URL` points this somewhere
/// else for a test, as the Node backend's does.
fn hub_base() -> String {
    let base = std::env::var("P5M_FPKGI_CATALOG_URL")
        .unwrap_or_else(|_| "https://raw.githubusercontent.com/Dinos17/FPKGi-Catalog-Hub/main/".into());
    if base.ends_with('/') {
        base
    } else {
        format!("{base}/")
    }
}

/// What one read produced.
#[derive(Clone, Default)]
pub struct Catalog {
    pub items: Vec<Value>,
    pub fetched_at: Option<String>,
    pub warning: Option<String>,
}

/// Every catalog this core has read, by the key it was read under.
#[derive(Default)]
pub struct Catalogs {
    read: Mutex<HashMap<String, (Instant, Catalog)>>,
}

impl Catalogs {
    fn cached(&self, key: &str, refresh: bool) -> Option<Catalog> {
        let read = self.read.lock().ok()?;
        let (at, catalog) = read.get(key)?;
        if !refresh && at.elapsed() < TTL {
            return Some(catalog.clone());
        }
        // Too old to trust, but still what is shown if the fetch fails.
        None
    }

    fn last(&self, key: &str) -> Option<Catalog> {
        let read = self.read.lock().ok()?;
        read.get(key).map(|(_, catalog)| catalog.clone())
    }

    fn keep(&self, key: &str, catalog: Catalog) {
        if let Ok(mut read) = self.read.lock() {
            read.insert(key.to_string(), (Instant::now(), catalog));
        }
    }

    pub fn forget(&self, key: &str) {
        if let Ok(mut read) = self.read.lock() {
            read.remove(key);
        }
    }
}

/// One catalog, from the network or from what this process already read.
/// Nothing larger than `MAX_BYTES` is read, because a catalog is a file on
/// someone else's server.
async fn fetch(client: &reqwest::Client, url: &str) -> anyhow::Result<Value> {
    let mut response = client
        .get(url)
        .timeout(Duration::from_secs(20))
        .send()
        .await?
        .error_for_status()?;
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        body.extend_from_slice(&chunk);
        if body.len() > MAX_BYTES {
            anyhow::bail!("the catalog exceeds {} MiB", MAX_BYTES / 1024 / 1024);
        }
    }
    let data: Value = serde_json::from_slice(&body)?;
    // A published catalog carries its links encrypted with the shared key.
    Ok(p5_domain::catalog_links::decode(&data))
}

/// One category of the FPKGi hub.
pub async fn hub(
    state: &crate::state::State,
    platform: &str,
    category: &str,
    refresh: bool,
) -> Result<(Catalog, String), String> {
    let path = rules::catalog_path(platform, category).ok_or("Unknown platform or catalog category")?;
    let source_url = format!("{}/blob/main/{path}", rules::FPKGI_REPO);
    let key = format!("fpkgi:{platform}:{category}");
    if let Some(cached) = state.catalogs.cached(&key, refresh) {
        return Ok((cached, source_url));
    }
    let url = format!("{}{path}", hub_base());
    let catalog = match fetch(&state.http, &url).await {
        Ok(data) => match rules::parse_rows(&data, &path, category, Some(platform)) {
            Ok(rows) => Catalog {
                items: rules::decorate_rows(rows, "fpkgi", "Catalog Hub"),
                fetched_at: Some(p5_domain::bundle::now_iso8601()),
                warning: None,
            },
            Err(e) => keep_last(state, &key, format!("FPKGi catalog unavailable: {e}")),
        },
        Err(e) => keep_last(state, &key, format!("FPKGi catalog unavailable: {e}")),
    };
    state.catalogs.keep(&key, catalog.clone());
    Ok((catalog, source_url))
}

/// A failed read keeps whatever was read before, with the reason on it: a
/// source that is down should cost a warning, not the list.
fn keep_last(state: &crate::state::State, key: &str, warning: String) -> Catalog {
    let mut catalog = state.catalogs.last(key).unwrap_or_default();
    catalog.warning = Some(warning);
    catalog
}

/// One catalog a user added, in whichever shape it is published.
pub async fn source(state: &crate::state::State, source: &Value, refresh: bool) -> Catalog {
    let id = source.get("id").and_then(Value::as_i64).unwrap_or(0);
    let key = format!("source:{id}");
    if let Some(cached) = state.catalogs.cached(&key, refresh) {
        return cached;
    }
    let name = source
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let console_type = source
        .get("console_type")
        .and_then(Value::as_str)
        .map(str::to_string);
    let url = source.get("url").and_then(Value::as_str).unwrap_or_default();
    let read = match rules::normalize_source_url(url) {
        Ok(url) => fetch(&state.http, &url).await.map_err(|e| e.to_string()),
        Err(e) => Err(e),
    };
    let catalog = match read.and_then(|data| parse(&data, &key, &name, console_type.as_deref())) {
        Ok(items) => {
            let _ = state.db.store_source_read(id, None);
            Catalog {
                items,
                fetched_at: Some(p5_domain::bundle::now_iso8601()),
                warning: None,
            }
        }
        Err(e) => {
            let why = format!(
                "{} unavailable: {e}",
                if name.is_empty() { url.to_string() } else { name }
            );
            let _ = state.db.store_source_read(id, Some(&why));
            keep_last(state, &key, why)
        }
    };
    state.catalogs.keep(&key, catalog.clone());
    catalog
}

fn parse(data: &Value, origin: &str, name: &str, console_type: Option<&str>) -> Result<Vec<Value>, String> {
    match rules::detect_format(data)? {
        rules::Format::Fpkgi => {
            let rows = rules::parse_rows(data, origin, "custom", console_type)?;
            Ok(rules::decorate_rows(
                rows,
                origin,
                if name.is_empty() { "Catalog" } else { name },
            ))
        }
        rules::Format::Store => rules::parse_store_items(data, origin, console_type),
    }
}

/// Which shape a catalog is in, for a source the user is about to add.
pub async fn detect(client: &reqwest::Client, url: &str) -> Result<&'static str, String> {
    let data = fetch(client, url).await.map_err(|e| e.to_string())?;
    rules::detect_format(&data).map(|format| format.as_str())
}
