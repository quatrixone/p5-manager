//! Device Discovery Protocol, the part that is just bytes: the messages a
//! console answers, how its answer reads, and the two credentials - waking it
//! and signing the account in. The sockets live in `p5-console`.

use anyhow::{anyhow, Result};
use sha2::{Digest, Sha256};
use std::collections::HashMap;

pub const STATUS_OK: u16 = 200;
pub const STATUS_STANDBY: u16 = 620;

const PS5_VERSION: &str = "00030010";
const PS4_VERSION: &str = "00020020";

pub fn message(kind: &str, fields: &[(&str, &str)], ps5: bool) -> Vec<u8> {
    let mut lines = vec![format!("{kind} * HTTP/1.1")];
    for (key, value) in fields {
        lines.push(format!("{key}:{value}"));
    }
    lines.push(format!(
        "device-discovery-protocol-version:{}",
        if ps5 { PS5_VERSION } else { PS4_VERSION }
    ));
    format!("{}\n", lines.join("\n")).into_bytes()
}

/// A console's answer: "status-code", "status", "host-type", "host-name"...
pub fn parse(data: &[u8], ip: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let text = String::from_utf8_lossy(data);
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("HTTP/1.1 ") {
            let mut parts = rest.splitn(2, ' ');
            if let Some(code) = parts.next() {
                out.insert("status-code".into(), code.trim().to_string());
            }
            out.insert("status".into(), parts.next().unwrap_or("").trim().to_string());
        } else if let Some((key, value)) = line.split_once(':') {
            out.insert(key.trim().to_string(), value.trim().to_string());
        }
    }
    if !out.is_empty() {
        out.insert("host-ip".into(), ip.to_string());
    }
    out
}

/// WAKEUP's credential: the regist key's hex digits as a decimal number.
pub fn wake_credential(regist_key: &str) -> Result<String> {
    let key = regist_key.split('\0').next().unwrap_or("");
    if key.is_empty() || key.len() > 16 {
        return Err(anyhow!("the regist key cannot wake this console - pair it again"));
    }
    let number = u64::from_str_radix(key, 16)
        .map_err(|_| anyhow!("the regist key is not usable for waking - pair the console again"))?;
    Ok(number.to_string())
}

/// The whole WAKEUP message. A PS5 ignores one that does not carry these
/// four client fields as well, which is why they are here and not optional.
pub fn wake_message(regist_key: &str, ps5: bool) -> Result<Vec<u8>> {
    let credential = wake_credential(regist_key)?;
    Ok(message(
        "WAKEUP",
        &[
            ("client-type", "vr"),
            ("auth-type", "R"),
            ("model", "w"),
            ("app-type", "r"),
            ("user-credential", &credential),
        ],
        ps5,
    ))
}

/// LAUNCH's credential: sha256 of the decimal PSN account id.
pub fn launch_credential(account_id: &str) -> String {
    hex::encode(Sha256::digest(account_id.trim().as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_becomes_a_status() {
        let answer = b"HTTP/1.1 620 Server Standby\nhost-id:0011223344AA\nhost-type:PS5\nhost-name:PS5\n";
        let parsed = parse(answer, "192.0.2.10");
        assert_eq!(parsed["status-code"], "620");
        assert_eq!(parsed["status"], "Server Standby");
        assert_eq!(parsed["host-type"], "PS5");
        assert_eq!(parsed["host-ip"], "192.0.2.10");
    }

    #[test]
    fn a_search_says_which_family_it_asks() {
        let ps5 = String::from_utf8(message("SRCH", &[], true)).unwrap();
        assert!(ps5.starts_with("SRCH * HTTP/1.1\n"));
        assert!(ps5.contains("device-discovery-protocol-version:00030010"));
        assert!(String::from_utf8(message("SRCH", &[], false))
            .unwrap()
            .contains("00020020"));
    }

    #[test]
    fn the_wake_message_carries_the_fields_a_ps5_insists_on() {
        let sent = String::from_utf8(wake_message("12345678", true).unwrap()).unwrap();
        assert_eq!(
            sent,
            "WAKEUP * HTTP/1.1\nclient-type:vr\nauth-type:R\nmodel:w\napp-type:r\nuser-credential:305419896\ndevice-discovery-protocol-version:00030010\n"
        );
        assert!(String::from_utf8(wake_message("12345678", false).unwrap())
            .unwrap()
            .contains("device-discovery-protocol-version:00020020"));
        assert!(wake_message("not hex", true).is_err());
    }

    #[test]
    fn the_wake_credential_is_the_key_as_a_number() {
        assert_eq!(wake_credential("12345678").unwrap(), "305419896");
        assert!(wake_credential("").is_err());
        assert!(wake_credential("not hex").is_err());
    }

    #[test]
    fn the_launch_credential_is_the_account_hashed() {
        assert_eq!(
            launch_credential("1234567890"),
            "c775e7b757ede630cd0aa1113bd102661ab38829ca52a6422ab782862f268646"
        );
    }
}
