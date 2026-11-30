//! The Remote Play pairing a console row carries. It is kept the way the
//! consoles have always stored it (pyremoteplay's layout, keys as hex), so
//! the core, the phone and the old backend all read the same rows.

use anyhow::{anyhow, Result};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pairing {
    /// As p5rp takes it: the characters the stored hex spells out.
    pub regist_key: String,
    /// 32 hex characters.
    pub morning: String,
    pub ps5: bool,
    pub nickname: String,
}

/// The regist key as p5rp wants it. The console sends the hex of its
/// characters; everything downstream needs the characters.
pub fn regist_key_from_hex(hex: &str) -> Result<String> {
    let clean = hex.trim();
    if clean.is_empty() || !clean.len().is_multiple_of(2) || !clean.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(anyhow!("the stored regist key is not hex"));
    }
    let bytes = hex::decode(clean)?;
    Ok(bytes.into_iter().filter(|b| *b != 0).map(|b| b as char).collect())
}

/// Reads the pairing out of a `rp_user_profile` column.
pub fn from_user_profile(raw: &str, console_type: Option<&str>) -> Result<Pairing> {
    let parsed: Value = serde_json::from_str(raw)?;
    let hosts = parsed
        .get("data")
        .and_then(|d| d.get("hosts"))
        .and_then(Value::as_object)
        .ok_or_else(|| anyhow!("the pairing data has no console in it - pair the console again"))?;
    let (_, host) = hosts
        .iter()
        .next()
        .ok_or_else(|| anyhow!("the pairing data has no console in it - pair the console again"))?;
    let data = host
        .get("data")
        .ok_or_else(|| anyhow!("the pairing data is not usable - pair the console again"))?;
    let regist_key = regist_key_from_hex(data.get("RegistKey").and_then(Value::as_str).unwrap_or(""))?;
    let morning = data
        .get("RP-Key")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if regist_key.is_empty() || morning.len() != 32 {
        return Err(anyhow!(
            "the pairing data is not usable (key length) - pair the console again"
        ));
    }
    let host_type = host.get("type").and_then(Value::as_str).unwrap_or("");
    let ps5 = if host_type.eq_ignore_ascii_case("PS4") {
        false
    } else if host_type.eq_ignore_ascii_case("PS5") {
        true
    } else {
        console_type != Some("ps4")
    };
    Ok(Pairing {
        regist_key,
        morning,
        ps5,
        nickname: data
            .get("Nickname")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
    })
}

/// The row a pairing is stored as, built from what `p5rp regist` answered.
/// The layout is the one the consoles have always been kept in
/// (pyremoteplay's), so a console paired here reads the same everywhere.
pub fn user_profile(mac: &str, nickname: &str, regist_key_hex: &str, rp_key_hex: &str, ps5: bool) -> Value {
    let key = mac.trim().to_uppercase();
    serde_json::json!({
        "data": {
            "hosts": {
                key.clone(): {
                    "type": if ps5 { "PS5" } else { "PS4" },
                    "data": {
                        "Mac": key,
                        "Nickname": nickname,
                        "RegistKey": regist_key_hex.trim().to_lowercase(),
                        "RP-Key": rp_key_hex.trim().to_lowercase(),
                    },
                },
            },
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_pairing_is_stored_as_is_what_a_session_reads_back() {
        let row = user_profile(
            "aa11bb22cc33",
            "PS5",
            "3132333435363738",
            "ABABABABABABABABABABABABABABABAB",
            true,
        );
        let read = from_user_profile(&row.to_string(), Some("ps5")).unwrap();
        // The stored hex spells out the characters p5rp wants.
        assert_eq!(read.regist_key, "12345678");
        assert_eq!(read.morning, "abababababababababababababababab");
        assert_eq!(read.nickname, "PS5");
        assert!(read.ps5);

        // A PS4 is stored as one, and read back as one.
        let ps4 = user_profile("aa11bb22cc33", "PS4", "3132333435363738", &"ab".repeat(16), false);
        assert!(!from_user_profile(&ps4.to_string(), None).unwrap().ps5);
    }

    const PROFILE: &str = r#"{"data":{"hosts":{"AA11":{"type":"PS5","data":{
        "RegistKey":"3132333435363738","RP-Key":"abababababababababababababababab","Nickname":"PS5"}}}}}"#;

    #[test]
    fn a_stored_pairing_becomes_what_p5rp_takes() {
        let pairing = from_user_profile(PROFILE, Some("ps5")).unwrap();
        assert_eq!(pairing.regist_key, "12345678");
        assert_eq!(pairing.nickname, "PS5");
        assert!(pairing.ps5);
        // And it is the key that wakes the console, as a number.
        assert_eq!(
            crate::ddp::wake_credential(&pairing.regist_key).unwrap(),
            "305419896"
        );
    }

    #[test]
    fn padding_in_the_key_goes_away() {
        assert_eq!(regist_key_from_hex("3132333400000000").unwrap(), "1234");
    }

    #[test]
    fn unusable_pairing_data_is_an_error_that_says_what_to_do() {
        assert!(from_user_profile("{}", None)
            .unwrap_err()
            .to_string()
            .contains("pair the console again"));
        let short_key = PROFILE.replace("abababababababababababababababab", "abab");
        assert!(from_user_profile(&short_key, None).is_err());
        assert!(regist_key_from_hex("zz").is_err());
    }
}
