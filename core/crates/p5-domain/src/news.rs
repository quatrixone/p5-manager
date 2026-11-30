//! The Marketplace's "New" feed: what has changed in the catalogs since this
//! installation last looked. It is a memory of fingerprints - an item nobody
//! here had seen is new, one whose fields moved is updated, and the first
//! look at a catalog is a baseline rather than a feed of everything that
//! exists. The twin of `backend/src/lib/marketplaceNews.js`.

use serde_json::{json, Map, Value};

/// How often the catalogs are looked at again.
pub const INTERVAL_MS: u64 = 15 * 60 * 1000;
/// Snapshots written before the baseline rule marked a whole catalog as
/// newly discovered on their first check; one with an older number is
/// rebaselined once, so "New" says what has happened rather than what exists.
pub const SCHEMA: i64 = 2;

/// What happened to one item, as far as this installation knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// Known, and unchanged since.
    Seen,
    New,
    Updated,
}

impl Event {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Seen => "seen",
            Self::New => "new",
            Self::Updated => "updated",
        }
    }

    pub fn parse(text: &str) -> Self {
        match text {
            "new" => Self::New,
            "updated" => Self::Updated,
            _ => Self::Seen,
        }
    }
}

/// What the feed remembers about one item.
#[derive(Debug, Clone)]
pub struct Record {
    /// Which catalog it came from, so a catalog's own refresh replaces only
    /// its own entries.
    pub source_key: String,
    pub item: Value,
    pub fingerprint: String,
    pub event: Event,
    /// When this state was first seen, in milliseconds.
    pub detected_at: u64,
}

/// Everything about an item that counts as a change.
pub fn fingerprint(item: &Value) -> String {
    hex::encode(<sha2::Sha256 as sha2::Digest>::digest(
        item.to_string().as_bytes(),
    ))
}

/// What one item's record becomes after a fresh look at its catalog.
/// `baseline` is the first look this installation has had at anything: then
/// nothing is news, it is only now known.
pub fn observe(old: Option<&Record>, item: &Value, source_key: &str, now: u64, baseline: bool) -> Record {
    let fingerprint = fingerprint(item);
    let (event, detected_at) = match old {
        None if baseline => (Event::Seen, now),
        None => (Event::New, now),
        Some(old) if old.fingerprint != fingerprint => (Event::Updated, now),
        Some(old) => (old.event, old.detected_at),
    };
    Record {
        source_key: source_key.to_string(),
        item: item.clone(),
        fingerprint,
        event,
        detected_at,
    }
}

/// One page of the feed: only what is new or updated, newest first.
/// `pending_update` says an item whose listed version is ahead of the
/// installed one is an update waiting for this user, whatever the feed last
/// saw happen to it.
pub fn page(
    records: &[(String, Record)],
    platform: &str,
    query: &str,
    event: &str,
    page: usize,
    limit: usize,
    pending_update: &dyn Fn(&Value) -> bool,
) -> Value {
    let wanted: String = query.trim().to_lowercase().chars().take(200).collect();
    let limit = limit.clamp(1, 100);
    let field = |item: &Value, key: &str| {
        item.get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };

    let mut shown: Vec<(u64, &String, Value)> = Vec::new();
    for (id, record) in records {
        let console = field(&record.item, "console_type");
        if !console.is_empty() && console != platform {
            continue;
        }
        let mut kind = record.event;
        if kind != Event::New && pending_update(&record.item) {
            kind = Event::Updated;
        }
        if kind == Event::Seen {
            continue;
        }
        if event != "all" && event != kind.as_str() {
            continue;
        }
        if !wanted.is_empty() {
            let category = match field(&record.item, "category") {
                empty if empty.is_empty() => field(&record.item, "kind"),
                category => category,
            };
            let haystack = format!(
                "{} {} {} {category}",
                field(&record.item, "name"),
                field(&record.item, "author"),
                field(&record.item, "title_id")
            )
            .to_lowercase();
            if !haystack.contains(&wanted) {
                continue;
            }
        }
        let mut item = record.item.clone();
        if let Some(item) = item.as_object_mut() {
            item.insert("newsId".into(), json!(id));
            item.insert("event".into(), json!(kind.as_str()));
            item.insert("detectedAt".into(), json!(record.detected_at));
        }
        shown.push((record.detected_at, id, item));
    }
    shown.sort_by(|left, right| right.0.cmp(&left.0).then_with(|| left.1.cmp(right.1)));

    let total = shown.len();
    let pages = total.div_ceil(limit).max(1);
    let page = page.clamp(1, pages);
    json!({
        "items": shown
            .into_iter()
            .skip((page - 1) * limit)
            .take(limit)
            .map(|(_, _, item)| item)
            .collect::<Vec<Value>>(),
        "total": total,
        "page": page,
        "pages": pages,
        "intervalMs": INTERVAL_MS,
    })
}

/// The snapshot as it is written, so a restart does not call the whole
/// catalog news again.
pub fn to_snapshot(records: &[(String, Record)], checked_at: u64, warnings: &[String]) -> Value {
    let mut saved = Map::new();
    for (id, record) in records {
        saved.insert(
            id.clone(),
            json!({
                "sourceKey": record.source_key,
                "item": record.item,
                "fingerprint": record.fingerprint,
                "event": record.event.as_str(),
                "detectedAt": record.detected_at,
            }),
        );
    }
    json!({
        "schema": SCHEMA,
        "records": Value::Object(saved),
        "checkedAt": checked_at,
        "warnings": warnings,
    })
}

/// A snapshot read back. `known` drops the entries of a catalog this
/// installation no longer reads, which only its own refresh could replace.
/// A snapshot from an older schema keeps when each entry was first seen and
/// loses only the claim that it is news.
pub fn from_snapshot(
    saved: &Value,
    known: &dyn Fn(&str) -> bool,
) -> (Vec<(String, Record)>, u64, Vec<String>) {
    let rebaseline = saved.get("schema").and_then(Value::as_i64) != Some(SCHEMA);
    let mut records = Vec::new();
    if let Some(entries) = saved.get("records").and_then(Value::as_object) {
        for (id, entry) in entries {
            let source_key = entry
                .get("sourceKey")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            if !known(&source_key) {
                continue;
            }
            records.push((
                id.clone(),
                Record {
                    source_key,
                    item: entry.get("item").cloned().unwrap_or(Value::Null),
                    fingerprint: entry
                        .get("fingerprint")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    event: if rebaseline {
                        Event::Seen
                    } else {
                        Event::parse(entry.get("event").and_then(Value::as_str).unwrap_or_default())
                    },
                    detected_at: entry.get("detectedAt").and_then(Value::as_u64).unwrap_or(0),
                },
            ));
        }
    }
    let warnings = saved
        .get("warnings")
        .and_then(Value::as_array)
        .map(|warnings| {
            warnings
                .iter()
                .filter_map(|warning| warning.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    (
        records,
        saved.get("checkedAt").and_then(Value::as_u64).unwrap_or(0),
        warnings,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(name: &str, version: i64) -> Value {
        json!({ "kind": "payload", "id": name, "name": name, "version": version })
    }

    fn never(_: &Value) -> bool {
        false
    }

    #[test]
    fn the_first_look_at_a_catalog_is_a_baseline_not_a_feed_of_everything() {
        let first = observe(None, &item("a", 1), "marketplace", 1_000, true);
        assert_eq!(first.event, Event::Seen);
        // Afterwards, an item nobody here had seen is news.
        let later = observe(None, &item("b", 1), "marketplace", 2_000, false);
        assert_eq!(later.event, Event::New);
        assert_eq!(later.detected_at, 2_000);
    }

    #[test]
    fn an_item_whose_fields_moved_is_an_update_and_one_that_did_not_is_not() {
        let known = observe(None, &item("a", 1), "marketplace", 1_000, false);
        let unchanged = observe(Some(&known), &item("a", 1), "marketplace", 5_000, false);
        assert_eq!(unchanged.event, Event::New);
        // Still when it was first seen, not when it was looked at again.
        assert_eq!(unchanged.detected_at, 1_000);

        let moved = observe(Some(&known), &item("a", 2), "marketplace", 5_000, false);
        assert_eq!(moved.event, Event::Updated);
        assert_eq!(moved.detected_at, 5_000);
    }

    #[test]
    fn the_feed_shows_only_what_is_new_or_updated_newest_first() {
        let records = vec![
            (
                "marketplace:a".to_string(),
                Record {
                    source_key: "marketplace".into(),
                    item: item("a", 1),
                    fingerprint: "x".into(),
                    event: Event::New,
                    detected_at: 1_000,
                },
            ),
            (
                "marketplace:b".to_string(),
                Record {
                    source_key: "marketplace".into(),
                    item: item("b", 1),
                    fingerprint: "y".into(),
                    event: Event::Updated,
                    detected_at: 3_000,
                },
            ),
            (
                "marketplace:c".to_string(),
                Record {
                    source_key: "marketplace".into(),
                    item: item("c", 1),
                    fingerprint: "z".into(),
                    event: Event::Seen,
                    detected_at: 2_000,
                },
            ),
        ];
        let all = page(&records, "ps5", "", "all", 1, 48, &never);
        assert_eq!(all["total"], json!(2));
        // Newest first.
        assert_eq!(all["items"][0]["name"], json!("b"));
        assert_eq!(all["items"][0]["event"], json!("updated"));
        assert_eq!(all["items"][0]["newsId"], json!("marketplace:b"));
        assert_eq!(all["items"][1]["name"], json!("a"));

        // One kind of event, and a search.
        assert_eq!(page(&records, "ps5", "", "new", 1, 48, &never)["total"], json!(1));
        assert_eq!(
            page(&records, "ps5", "b", "all", 1, 48, &never)["total"],
            json!(1)
        );
        assert_eq!(
            page(&records, "ps5", "nothing", "all", 1, 48, &never)["total"],
            json!(0)
        );

        // An item already installed with a newer listing is an update, even
        // when the feed last saw nothing happen to it.
        let pending = |item: &Value| item["name"] == json!("c");
        let with_pending = page(&records, "ps5", "", "all", 1, 48, &pending);
        assert_eq!(with_pending["total"], json!(3));
    }

    #[test]
    fn a_feed_for_one_console_leaves_the_other_out() {
        let records = vec![(
            "marketplace:a".to_string(),
            Record {
                source_key: "marketplace".into(),
                item: json!({ "name": "a", "console_type": "ps4" }),
                fingerprint: "x".into(),
                event: Event::New,
                detected_at: 1,
            },
        )];
        assert_eq!(page(&records, "ps4", "", "all", 1, 48, &never)["total"], json!(1));
        assert_eq!(page(&records, "ps5", "", "all", 1, 48, &never)["total"], json!(0));
    }

    #[test]
    fn a_snapshot_survives_a_restart_and_forgets_catalogs_that_are_gone() {
        let records = vec![
            (
                "marketplace:a".to_string(),
                Record {
                    source_key: "marketplace".into(),
                    item: item("a", 1),
                    fingerprint: "x".into(),
                    event: Event::New,
                    detected_at: 1_000,
                },
            ),
            (
                "source:9:b".to_string(),
                Record {
                    source_key: "source:9".into(),
                    item: item("b", 1),
                    fingerprint: "y".into(),
                    event: Event::New,
                    detected_at: 2_000,
                },
            ),
        ];
        let saved = to_snapshot(&records, 5_000, &["a source was down".to_string()]);
        // A catalog this installation no longer reads loses its entries.
        let known = |key: &str| key == "marketplace";
        let (read, checked_at, warnings) = from_snapshot(&saved, &known);
        assert_eq!(read.len(), 1);
        assert_eq!(read[0].0, "marketplace:a");
        assert_eq!(read[0].1.event, Event::New);
        assert_eq!(read[0].1.detected_at, 1_000);
        assert_eq!(checked_at, 5_000);
        assert_eq!(warnings, vec!["a source was down".to_string()]);

        // An older snapshot keeps when things were seen and loses the claim
        // that they are news.
        let mut older = saved.clone();
        older["schema"] = json!(1);
        let (read, _, _) = from_snapshot(&older, &|_| true);
        assert!(read.iter().all(|(_, record)| record.event == Event::Seen));
        assert_eq!(read.len(), 2);
    }
}
