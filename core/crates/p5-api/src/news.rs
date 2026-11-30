//! The "New" feed's memory. The rules live in `p5_domain::news`; this is the
//! part that looks at the catalogs on a timer and keeps what it saw across
//! restarts, so "New" means what has happened since this installation last
//! looked - not everything that exists.

use p5_domain::news::{self as rules, Record};
use serde_json::Value;
use std::sync::Mutex;

/// What this core has seen, and when it last looked.
#[derive(Default)]
pub struct News {
    kept: Mutex<Kept>,
}

#[derive(Default)]
struct Kept {
    records: Vec<(String, Record)>,
    /// When the catalogs were last looked at, in milliseconds.
    checked_at: Option<u64>,
    warnings: Vec<String>,
    /// Whether anything has been read yet: the first look is a baseline.
    loaded: bool,
}

impl News {
    pub fn records(&self) -> Vec<(String, Record)> {
        self.kept
            .lock()
            .map(|kept| kept.records.clone())
            .unwrap_or_default()
    }
}

/// Where the snapshot is kept, so a restart does not call everything new.
fn snapshot_file(state: &crate::state::State) -> Option<std::path::PathBuf> {
    state
        .data_dir
        .as_ref()
        .map(|dir| dir.join("marketplace").join("news.json"))
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|since| since.as_millis() as u64)
        .unwrap_or(0)
}

/// Looks at the catalogs again if it is time, and answers when that was and
/// what did not answer.
pub async fn refresh(state: &std::sync::Arc<crate::state::State>, force: bool) -> (Option<u64>, Vec<String>) {
    // What the installation reads today: a catalog it no longer reads keeps
    // no entries, because only its own refresh could replace them.
    let sources: Vec<Value> = state
        .db
        .store_sources()
        .unwrap_or_default()
        .into_iter()
        .filter(|source| source.get("enabled") == Some(&Value::Bool(true)))
        .collect();
    // One key per catalog actually read. The hub is one per platform: two
    // groups under one key would have the second empty one delete the
    // first's entries, because a refresh drops what its own catalog no
    // longer lists.
    let mut keys = vec![
        "marketplace".to_string(),
        "fpkgi:ps4".to_string(),
        "fpkgi:ps5".to_string(),
    ];
    keys.extend(
        sources
            .iter()
            .map(|source| format!("source:{}", source.get("id").and_then(Value::as_i64).unwrap_or(0))),
    );

    // The snapshot, once per run.
    let first = {
        let mut kept = state.news.kept.lock().unwrap_or_else(|p| p.into_inner());
        if kept.loaded {
            false
        } else {
            kept.loaded = true;
            if let Some(saved) = snapshot_file(state)
                .and_then(|file| std::fs::read_to_string(file).ok())
                .and_then(|text| serde_json::from_str::<Value>(&text).ok())
                .map(|saved| p5_domain::catalog_links::decode(&saved))
            {
                let known = |key: &str| keys.iter().any(|known| known == key);
                let (records, checked_at, warnings) = rules::from_snapshot(&saved, &known);
                kept.records = records;
                kept.checked_at = Some(checked_at).filter(|at| *at > 0);
                kept.warnings = warnings;
                false
            } else {
                // Nothing has ever been read here: this look is the baseline.
                true
            }
        }
    };

    let (checked_at, warnings) = {
        let kept = state.news.kept.lock().unwrap_or_else(|p| p.into_inner());
        (kept.checked_at, kept.warnings.clone())
    };
    let now = now_ms();
    let fresh = checked_at.is_some_and(|at| now.saturating_sub(at) < rules::INTERVAL_MS);
    if !force && fresh {
        return (checked_at, warnings);
    }

    // Each catalog, as its own group. A failure is a warning, not a gap.
    let mut groups: Vec<(String, Vec<Value>, Option<String>)> = Vec::new();
    match crate::handlers::store::index_for_news(state).await {
        Ok(items) => groups.push(("marketplace".to_string(), items, None)),
        Err(e) => groups.push(("marketplace".to_string(), Vec::new(), Some(e))),
    }
    for platform in ["ps4", "ps5"] {
        if let Ok((catalog, _)) = crate::catalogs::hub(state, platform, "homebrew", force).await {
            groups.push((format!("fpkgi:{platform}"), catalog.items, catalog.warning));
        }
    }
    for source in &sources {
        let origin = format!("source:{}", source.get("id").and_then(Value::as_i64).unwrap_or(0));
        let catalog = crate::catalogs::source(state, source, force).await;
        groups.push((origin, catalog.items, catalog.warning));
    }

    let mut kept = state.news.kept.lock().unwrap_or_else(|p| p.into_inner());
    let mut warnings = Vec::new();
    let mut records = kept.records.clone();
    for (key, items, warning) in &groups {
        if let Some(warning) = warning {
            warnings.push(format!("{key}: {warning}"));
            // A catalog that did not answer keeps whatever it had.
            continue;
        }
        let mut present = Vec::new();
        for item in items {
            let id = format!(
                "{key}:{}",
                item.get("id").and_then(Value::as_str).unwrap_or_default()
            );
            present.push(id.clone());
            let old = records
                .iter()
                .find(|(known, _)| *known == id)
                .map(|(_, record)| record.clone());
            let seen = rules::observe(old.as_ref(), item, key, now, first);
            match records.iter_mut().find(|(known, _)| *known == id) {
                Some(entry) => entry.1 = seen,
                None => records.push((id, seen)),
            }
        }
        // An item a catalog no longer lists is no longer news.
        records.retain(|(id, record)| record.source_key != *key || present.contains(id));
    }
    kept.records = records;
    kept.checked_at = Some(now);
    kept.warnings = warnings.clone();

    if let Some(file) = snapshot_file(state) {
        let saved = rules::to_snapshot(&kept.records, now, &warnings);
        if let Some(dir) = file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        // Written beside the real file and moved over it, so a crash never
        // leaves half a snapshot.
        let temporary = file.with_extension("tmp");
        if std::fs::write(&temporary, p5_domain::catalog_links::encode(&saved).to_string()).is_ok() {
            let _ = std::fs::rename(&temporary, &file);
        }
    }
    (Some(now), warnings)
}

/// Marks everything the feed knows as seen, which is what the page does when
/// the user has looked at it.
pub fn mark_seen(state: &crate::state::State) -> usize {
    let mut kept = state.news.kept.lock().unwrap_or_else(|p| p.into_inner());
    let mut seen = 0;
    for (_, record) in &mut kept.records {
        if record.event != rules::Event::Seen {
            record.event = rules::Event::Seen;
            seen += 1;
        }
    }
    let (checked_at, warnings) = (kept.checked_at.unwrap_or(0), kept.warnings.clone());
    if let Some(file) = snapshot_file(state) {
        let saved = rules::to_snapshot(&kept.records, checked_at, &warnings);
        let _ = std::fs::write(file, p5_domain::catalog_links::encode(&saved).to_string());
    }
    seen
}
