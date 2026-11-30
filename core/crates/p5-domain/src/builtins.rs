//! The curated lists: the input scripts, autoload templates and default
//! payloads the project maintains. They are data fetched from the
//! marketplace at runtime, never shipped in the image, and every entry is
//! checked before it is used - a list that was tampered with on the way here
//! is refused rather than run. The twin of
//! `backend/src/lib/marketplaceCatalog.js`.

use serde_json::Value;

/// The lists there are. Nothing else is fetched under this name, because the
/// name becomes a file name.
pub const LISTS: &[&str] = &["inputScripts.json", "templates.json", "payloads.json"];

/// How many entries one list may hold.
const MAX_ENTRIES: usize = 200;
const MAX_SCRIPT_CHARS: usize = 20_000;

pub fn is_list(name: &str) -> bool {
    LISTS.contains(&name)
}

/// What identifies an entry in its list: scripts and templates carry an id,
/// the payload list is keyed by the file it installs.
pub fn key_of(entry: &Value) -> Option<String> {
    entry
        .get("id")
        .or_else(|| entry.get("filename"))
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// The problems with a fetched list, or nothing when there are none.
pub fn validate(name: &str, list: &Value) -> Result<(), String> {
    if !is_list(name) {
        return Err("Unknown marketplace catalog".into());
    }
    let entries = list
        .as_array()
        .filter(|entries| entries.len() <= MAX_ENTRIES)
        .ok_or("Invalid marketplace built-in catalog")?;
    let mut seen: Vec<String> = Vec::new();
    for entry in entries {
        let text = |key: &str| entry.get(key).and_then(Value::as_str);
        if name == "payloads.json" {
            // The default payload list: a file name, where to fetch it, and
            // the few fields the log servers and the platform filter read.
            let filename = text("filename").unwrap_or_default();
            if !is_payload_filename(filename) {
                return Err("Invalid marketplace payload file name".into());
            }
            if seen.contains(&filename.to_string()) {
                return Err("Duplicate marketplace payload".into());
            }
            let url = text("url").unwrap_or_default();
            if url.trim().is_empty() || url.len() > 4000 {
                return Err(format!("Invalid URL for marketplace payload {filename}"));
            }
            if entry.get("port").is_some_and(|port| port.as_i64().is_none()) {
                return Err(format!("Invalid port for marketplace payload {filename}"));
            }
            check_console(entry)?;
            seen.push(filename.to_string());
            continue;
        }
        let id = text("id").unwrap_or_default();
        if id.is_empty() || seen.contains(&id.to_string()) || text("name").is_none() {
            return Err("Invalid or duplicate marketplace built-in id".into());
        }
        if name == "inputScripts.json" {
            if !is_builtin_script_id(id) {
                return Err("Invalid marketplace input script".into());
            }
            match text("script") {
                Some(script) if !script.trim().is_empty() && script.len() <= MAX_SCRIPT_CHARS => {}
                _ => return Err("Invalid marketplace input script".into()),
            }
        }
        if name == "templates.json" {
            if !is_builtin_template_id(id) {
                return Err("Invalid marketplace template id".into());
            }
            // A curated template is held to the same steps a sequence is.
            crate::sequence::validate(entry.get("steps").unwrap_or(&Value::Null))
                .map_err(|e| format!("Invalid marketplace template: {e}"))?;
        }
        check_console(entry)?;
        seen.push(id.to_string());
    }
    Ok(())
}

fn check_console(entry: &Value) -> Result<(), String> {
    match entry.get("console_type").and_then(Value::as_str) {
        None => Ok(()),
        Some("ps4" | "ps5") => Ok(()),
        Some(_) => Err("Invalid marketplace platform".into()),
    }
}

/// A file name that cannot be anything but a file in the payloads folder.
fn is_payload_filename(name: &str) -> bool {
    (1..=120).contains(&name.len())
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-')
}

fn is_builtin_script_id(id: &str) -> bool {
    id.strip_prefix("builtin:").is_some_and(is_slug)
}

fn is_builtin_template_id(id: &str) -> bool {
    id.strip_prefix("tpl-").is_some_and(is_slug)
}

fn is_slug(rest: &str) -> bool {
    !rest.is_empty()
        && rest
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// A curated list with the user's own edits on top. Only the fields that
/// changed are kept as an override, so a later update still reaches the
/// fields nobody touched.
pub fn with_overrides(list: &Value, overrides: &Value) -> Value {
    let Some(entries) = list.as_array() else {
        return list.clone();
    };
    Value::Array(
        entries
            .iter()
            .map(|entry| {
                let Some(edits) = key_of(entry)
                    .and_then(|key| overrides.get(&key))
                    .and_then(Value::as_object)
                else {
                    return entry.clone();
                };
                let mut merged = entry.as_object().cloned().unwrap_or_default();
                for (key, value) in edits {
                    merged.insert(key.clone(), value.clone());
                }
                Value::Object(merged)
            })
            .collect(),
    )
}

/// The user's edits, as only what differs from the curated entry - so a
/// field they never touched keeps following the catalog.
pub fn overrides_of(base: &Value, edited: &Value) -> Result<Value, String> {
    let (Some(base), Some(edited)) = (base.as_array(), edited.as_array()) else {
        return Err("Invalid marketplace built-in catalog".into());
    };
    if base.len() != edited.len() {
        return Err("Remove curated items through Marketplace, not the catalog editor".into());
    }
    let mut overrides = serde_json::Map::new();
    for entry in edited {
        let key = key_of(entry).ok_or("A catalog entry has no id")?;
        let original = base
            .iter()
            .find(|original| key_of(original).as_deref() == Some(key.as_str()))
            .ok_or("Create new scripts in My Scripts or publish them to Marketplace")?;
        let mut changed = serde_json::Map::new();
        for (field, value) in entry.as_object().into_iter().flatten() {
            // What identifies the entry is not something to override.
            if matches!(field.as_str(), "id" | "filename" | "store") {
                continue;
            }
            if original.get(field) != Some(value) {
                changed.insert(field.clone(), value.clone());
            }
        }
        if !changed.is_empty() {
            overrides.insert(key, Value::Object(changed));
        }
    }
    Ok(Value::Object(overrides))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_the_three_lists_there_are_can_be_fetched() {
        assert!(is_list("templates.json"));
        assert!(is_list("inputScripts.json"));
        assert!(is_list("payloads.json"));
        // The name becomes a file name, so nothing else is one.
        assert!(!is_list("../../etc/passwd"));
        assert!(!is_list("anything.json"));
        assert!(validate("anything.json", &json!([])).is_err());
    }

    #[test]
    fn a_curated_input_script_has_a_builtin_id_and_a_script() {
        let good = json!([{ "id": "builtin:close-game", "name": "Close", "script": "ps" }]);
        assert!(validate("inputScripts.json", &good).is_ok());
        for bad in [
            json!([{ "id": "close-game", "name": "Close", "script": "ps" }]),
            json!([{ "id": "builtin:close-game", "name": "Close" }]),
            json!([{ "id": "builtin:close-game", "name": "Close", "script": "  " }]),
            json!([{ "id": "builtin:close-game", "script": "ps" }]),
            json!([{ "id": "builtin:Close", "name": "Close", "script": "ps" }]),
        ] {
            assert!(validate("inputScripts.json", &bad).is_err(), "{bad}");
        }
        // Two entries with one id.
        let twice = json!([
            { "id": "builtin:a", "name": "A", "script": "x" },
            { "id": "builtin:a", "name": "A again", "script": "y" },
        ]);
        assert!(validate("inputScripts.json", &twice).is_err());
    }

    #[test]
    fn a_curated_template_is_held_to_the_same_steps_a_sequence_is() {
        let good = json!([{ "id": "tpl-bring-up", "name": "Bring up", "steps": [{ "type": "wol" }] }]);
        assert!(validate("templates.json", &good).is_ok());
        let bad_steps = json!([{ "id": "tpl-a", "name": "A", "steps": [{ "type": "launch_rocket" }] }]);
        assert!(validate("templates.json", &bad_steps)
            .unwrap_err()
            .contains("unknown step type"));
        let bad_id = json!([{ "id": "bring-up", "name": "A", "steps": [{ "type": "wol" }] }]);
        assert!(validate("templates.json", &bad_id).is_err());
        let no_steps = json!([{ "id": "tpl-a", "name": "A" }]);
        assert!(validate("templates.json", &no_steps).is_err());
    }

    #[test]
    fn a_default_payload_names_a_file_in_the_payloads_folder() {
        let good = json!([{ "filename": "etaHEN.elf", "url": "https://x.test/etaHEN.elf", "port": 9021 }]);
        assert!(validate("payloads.json", &good).is_ok());
        for bad in [
            json!([{ "filename": "../etaHEN.elf", "url": "https://x.test/a" }]),
            json!([{ "filename": ".hidden", "url": "https://x.test/a" }]),
            json!([{ "filename": "sub/etaHEN.elf", "url": "https://x.test/a" }]),
            json!([{ "filename": "etaHEN.elf" }]),
            json!([{ "filename": "etaHEN.elf", "url": "  " }]),
            json!([{ "filename": "etaHEN.elf", "url": "https://x.test/a", "port": "nine" }]),
            json!([{ "filename": "etaHEN.elf", "url": "https://x.test/a", "console_type": "ps6" }]),
        ] {
            assert!(validate("payloads.json", &bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_list_that_is_too_long_or_not_a_list_is_refused() {
        assert!(validate("templates.json", &json!({})).is_err());
        let many: Vec<Value> = (0..201)
            .map(|n| json!({ "id": format!("tpl-{n}"), "name": "A", "steps": [{ "type": "wol" }] }))
            .collect();
        assert!(validate("templates.json", &Value::Array(many)).is_err());
    }

    #[test]
    fn the_users_own_edits_sit_on_top_without_pinning_the_rest() {
        let curated = json!([
            { "id": "builtin:a", "name": "A", "script": "ps", "console_type": "ps5" },
            { "id": "builtin:b", "name": "B", "script": "cross" },
        ]);
        let edited = json!([
            { "id": "builtin:a", "name": "A renamed", "script": "ps", "console_type": "ps5" },
            { "id": "builtin:b", "name": "B", "script": "cross" },
        ]);
        let overrides = overrides_of(&curated, &edited).expect("usable");
        // Only the field that changed is kept.
        assert_eq!(overrides["builtin:a"], json!({ "name": "A renamed" }));
        assert_eq!(overrides.get("builtin:b"), None);

        // And it is read back on top of whatever the catalog says now.
        let newer = json!([
            { "id": "builtin:a", "name": "A", "script": "ps\nwait 400", "console_type": "ps5" },
            { "id": "builtin:b", "name": "B", "script": "cross" },
        ]);
        let shown = with_overrides(&newer, &overrides);
        assert_eq!(shown[0]["name"], json!("A renamed"));
        // The field nobody touched followed the catalog.
        assert_eq!(shown[0]["script"], json!("ps\nwait 400"));
        assert_eq!(shown[1]["name"], json!("B"));

        // A curated list is not where new entries are made, or removed.
        let extra = json!([
            { "id": "builtin:a", "name": "A", "script": "ps", "console_type": "ps5" },
            { "id": "builtin:b", "name": "B", "script": "cross" },
            { "id": "builtin:c", "name": "C", "script": "circle" },
        ]);
        assert!(overrides_of(&curated, &extra)
            .unwrap_err()
            .contains("Remove curated items"));
        let swapped = json!([
            { "id": "builtin:a", "name": "A", "script": "ps", "console_type": "ps5" },
            { "id": "builtin:z", "name": "Z", "script": "cross" },
        ]);
        assert!(overrides_of(&curated, &swapped)
            .unwrap_err()
            .contains("Create new scripts in My Scripts"));
    }
}
