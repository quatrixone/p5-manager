//! The settings bundle: everything an installation was set up with, in one
//! shape - the file the Settings page exports, and what the phone reads off a
//! running instance. The same contract as `backend/src/lib/settingsBundle.js`,
//! so a file written by either side is read by both.

use crate::profile::PROFILE_COLUMNS;
use anyhow::{anyhow, Result};
use serde_json::{json, Map, Value};

pub const BUNDLE_VERSION: i64 = 1;

pub struct Bundle {
    pub settings: Map<String, Value>,
    pub profiles: Vec<Value>,
    /// Autoload sequences travel by console address; the core does not run
    /// them yet, so they are carried through rather than kept.
    pub sequences: Vec<Value>,
}

pub fn build(settings: Map<String, Value>, profiles: &[Value]) -> Value {
    let rows: Vec<Value> = profiles
        .iter()
        .map(|profile| {
            let mut row = Map::new();
            for column in PROFILE_COLUMNS {
                match profile.get(*column) {
                    Some(value) if !value.is_null() => {
                        row.insert((*column).into(), value.clone());
                    }
                    _ => {}
                }
            }
            Value::Object(row)
        })
        .collect();
    json!({
        "p5manager_settings": BUNDLE_VERSION,
        "exported_at": now_iso8601(),
        "settings": settings,
        "profiles": rows,
        "sequences": [],
    })
}

/// Reads a bundle a user handed in, keeping only what belongs in it: an
/// arbitrary JSON file must never reach the database.
pub fn read(raw: &Value) -> Result<Bundle> {
    let version = raw
        .get("p5manager_settings")
        .and_then(|v| v.as_i64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
        .ok_or_else(|| anyhow!("This is not a P5 Manager settings file"))?;
    if version > BUNDLE_VERSION {
        return Err(anyhow!(
            "This file comes from a newer P5 Manager (format {version})"
        ));
    }

    let mut settings = Map::new();
    if let Some(given) = raw.get("settings").and_then(Value::as_object) {
        for (key, value) in given {
            if key.is_empty() {
                continue;
            }
            match value {
                Value::String(text) => settings.insert(key.clone(), json!(text)),
                Value::Number(number) => settings.insert(key.clone(), json!(number.to_string())),
                _ => None,
            };
        }
    }

    let mut profiles = Vec::new();
    for row in raw.get("profiles").and_then(Value::as_array).unwrap_or(&vec![]) {
        let ip = row
            .get("ip_address")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        if ip.is_empty() {
            continue;
        }
        let mut profile = Map::new();
        for column in PROFILE_COLUMNS {
            match row.get(*column) {
                Some(value) if !value.is_null() => {
                    profile.insert((*column).into(), value.clone());
                }
                _ => {}
            }
        }
        // A console with no name of its own is filed under its address.
        let named = profile
            .get("name")
            .and_then(Value::as_str)
            .map(|n| !n.trim().is_empty())
            .unwrap_or(false);
        if !named {
            profile.insert("name".into(), json!(ip));
        }
        profiles.push(Value::Object(profile));
    }

    let sequences = raw
        .get("sequences")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    Ok(Bundle {
        settings,
        profiles,
        sequences,
    })
}

/// The timestamp a bundle carries, without pulling in a date library for it.
/// Shared with everything else that stamps a line.
pub fn now_iso8601() -> String {
    iso8601_of_unix(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64,
    )
}

/// Any moment, as the same stamp - which is how a time a console reported is
/// shown beside one this app wrote.
pub fn iso8601_of_unix(now: i64) -> String {
    let days = now / 86_400;
    let seconds = now % 86_400;
    // Civil date from a day number (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!(
        "{year:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        seconds / 3600,
        (seconds % 3600) / 60,
        seconds % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bundle_keeps_what_matters_and_drops_the_id() {
        let profiles = vec![json!({
            "id": 7, "name": "PS5", "ip_address": "192.0.2.10",
            "console_type": "ps5", "rp_user_profile": "{\"a\":1}", "mac_address": null
        })];
        let mut settings = Map::new();
        settings.insert("upload_target_path".into(), json!("/data/homebrew"));
        let bundle = build(settings, &profiles);
        assert_eq!(bundle["p5manager_settings"], json!(1));
        let row = &bundle["profiles"][0];
        assert!(row.get("id").is_none(), "a console is matched by address, not id");
        assert_eq!(row["rp_user_profile"], json!("{\"a\":1}"));
        assert!(row.get("mac_address").is_none(), "nothing is carried as null");
    }

    #[test]
    fn a_bundle_survives_the_trip_back() {
        let mut settings = Map::new();
        settings.insert("ftp_login".into(), json!("{\"username\":\"anonymous\"}"));
        let built = build(
            settings,
            &[json!({"name": "PS4", "ip_address": "192.0.2.11", "console_type": "ps4"})],
        );
        let back = read(&built).unwrap();
        assert_eq!(back.settings["ftp_login"], json!("{\"username\":\"anonymous\"}"));
        assert_eq!(back.profiles[0]["ip_address"], json!("192.0.2.11"));
    }

    #[test]
    fn anything_else_is_refused() {
        assert!(read(&json!({"hello": "world"})).is_err());
        assert!(read(&json!({"p5manager_settings": 99})).is_err());
    }

    #[test]
    fn rows_that_cannot_be_used_are_dropped() {
        let read = read(&json!({
            "p5manager_settings": 1,
            "settings": {"good": "yes", "bad": {"nested": true}},
            "profiles": [{"name": "no address"}, {"ip_address": "  "}, {"ip_address": "10.0.0.5"}],
        }))
        .unwrap();
        assert_eq!(read.settings.len(), 1);
        assert_eq!(read.profiles.len(), 1);
        assert_eq!(read.profiles[0]["name"], json!("10.0.0.5"));
    }

    #[test]
    fn the_timestamp_is_a_date_a_file_name_can_use() {
        let stamp = now_iso8601();
        assert_eq!(stamp.len(), 20, "{stamp}");
        assert!(stamp.ends_with('Z'));
        assert!(stamp.starts_with("20"), "{stamp}");
    }
}
