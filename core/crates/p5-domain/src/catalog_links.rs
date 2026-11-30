//! The marketplace's download links. Every address in a published catalog is
//! encrypted with one shared key that every client has - including this one.
//! It is not a vault and never carries anything secret: the key is in the
//! open, and the point is only that the catalog's files do not read as a
//! list of direct download links. The twin of
//! `backend/src/lib/catalogLinks.js`.

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use serde_json::Value;

const PREFIX: &str = "p5enc:v1:";
/// The key both ends derive the same way.
const KEY_MATERIAL: &[u8] = b"p5-manager/catalog-links/v1";

fn key() -> [u8; 32] {
    <sha2::Sha256 as sha2::Digest>::digest(KEY_MATERIAL).into()
}

/// One link, encrypted the way the catalog publishes them - what this app
/// writes into a submission draft, so the draft reads like every other item
/// in the catalog.
pub fn encrypt(value: &str) -> Result<String, String> {
    if value.starts_with(PREFIX) {
        // Already sealed: proving it opens is the check.
        decrypt(value)?;
        return Ok(value.to_string());
    }
    use aes_gcm::aead::rand_core::RngCore;
    let mut nonce = [0_u8; 12];
    aes_gcm::aead::OsRng.fill_bytes(&mut nonce);
    let cipher = Aes256Gcm::new_from_slice(&key()).map_err(|e| e.to_string())?;
    let sealed = cipher
        .encrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: value.as_bytes(),
                aad: &[],
            },
        )
        .map_err(|_| "that link could not be sealed".to_string())?;
    // Node writes nonce, then tag, then body; AEAD here puts the tag last.
    let (body, tag) = sealed.split_at(sealed.len().saturating_sub(16));
    let mut packed = nonce.to_vec();
    packed.extend_from_slice(tag);
    packed.extend_from_slice(body);
    Ok(format!("{PREFIX}{}", base64url_encode(&packed)))
}

/// Every string of a catalog that holds an address, sealed - which is how a
/// published item looks.
pub fn encode(value: &Value) -> Value {
    match value {
        Value::String(text) if text.contains("http://") || text.contains("https://") => {
            Value::String(encrypt(text).unwrap_or_else(|_| text.clone()))
        }
        Value::Array(items) => Value::Array(items.iter().map(encode).collect()),
        Value::Object(fields) => Value::Object(
            fields
                .iter()
                .map(|(key, value)| (key.clone(), encode(value)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// One link, decrypted. A value that was never encrypted comes back as it
/// is, because older catalogs are plain text.
pub fn decrypt(value: &str) -> Result<String, String> {
    let Some(packed) = value.strip_prefix(PREFIX) else {
        return Ok(value.to_string());
    };
    let packed = base64url_decode(packed).ok_or("that catalog link is not base64url")?;
    // 12 bytes of nonce, 16 of tag, and at least one of content.
    if packed.len() < 29 {
        return Err("Invalid encrypted catalog link".into());
    }
    let (nonce, rest) = packed.split_at(12);
    let (tag, body) = rest.split_at(16);
    let cipher = Aes256Gcm::new_from_slice(&key()).map_err(|e| e.to_string())?;
    // Rust's AEAD wants the tag after the body; node hands it separately.
    let mut sealed = body.to_vec();
    sealed.extend_from_slice(tag);
    let plain = cipher
        .decrypt(
            Nonce::from_slice(nonce),
            Payload {
                msg: &sealed,
                aad: &[],
            },
        )
        .map_err(|_| "that catalog link did not decrypt".to_string())?;
    String::from_utf8(plain).map_err(|_| "that catalog link is not text".to_string())
}

/// Every string in a catalog, decrypted where it was encrypted: a link may
/// be anywhere, including inside a script or a template's steps.
pub fn decode(value: &Value) -> Value {
    match value {
        Value::String(text) => Value::String(decrypt(text).unwrap_or_else(|_| text.clone())),
        Value::Array(items) => Value::Array(items.iter().map(decode).collect()),
        Value::Object(fields) => Value::Object(
            fields
                .iter()
                .map(|(key, value)| (key.clone(), decode(value)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn base64url_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let mut value = 0_u32;
        for (at, byte) in chunk.iter().enumerate() {
            value |= u32::from(*byte) << (16 - 8 * at);
        }
        // No padding: that is what base64url without `=` means.
        for at in 0..=chunk.len() {
            let index = (value >> (18 - 6 * at)) & 0x3f;
            out.push(char::from(TABLE[index as usize]));
        }
    }
    out
}

/// base64url, which is what the catalog uses: `-` and `_`, no padding.
fn base64url_decode(text: &str) -> Option<Vec<u8>> {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut value: u32 = 0;
    let mut bits = 0;
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    for byte in text.bytes() {
        if byte == b'=' || byte.is_ascii_whitespace() {
            continue;
        }
        let index = TABLE.iter().position(|c| *c == byte)? as u32;
        value = (value << 6) | index;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((value >> bits) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A link encrypted by the Node implementation, taken from the published
    /// catalog: if the two ever stop agreeing, this test says so.
    const FROM_THE_CATALOG: &str = "p5enc:v1:nNqKnjpXeTnvSTS953ACVK2L52wo96t0UIjZ7_cPuMxe7m2d1Bgp1QhRYQRByZtriiJKTFlH9D0fLfqL3SEGmp8mWLpwOqS23CwqyBY7rP05K4Cxp6gGr87f2Gmj5aVElJNEbWLpbDnEOeqX50BBZUH03z1p";

    #[test]
    fn a_link_the_node_backend_encrypted_reads_back_here() {
        let plain = decrypt(FROM_THE_CATALOG).expect("the shared key still matches");
        assert!(plain.starts_with("https://"), "{plain}");
        assert!(plain.ends_with(".elf"), "{plain}");
    }

    #[test]
    fn a_plain_catalog_is_still_readable_and_rubbish_is_refused() {
        assert_eq!(
            decrypt("https://x.test/a.elf").as_deref(),
            Ok("https://x.test/a.elf")
        );
        assert_eq!(decrypt("").as_deref(), Ok(""));
        // The prefix with nothing behind it, and with something that is not
        // a sealed message.
        assert!(decrypt("p5enc:v1:").is_err());
        assert!(decrypt("p5enc:v1:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA").is_err());
    }

    #[test]
    fn a_link_this_app_seals_opens_again_and_looks_like_the_catalogs() {
        let sealed = encrypt("https://files.test/a/Game.pkg").expect("sealed");
        assert!(sealed.starts_with("p5enc:v1:"));
        assert_eq!(decrypt(&sealed).as_deref(), Ok("https://files.test/a/Game.pkg"));
        // Sealing twice is not sealing it twice.
        assert_eq!(encrypt(&sealed).as_deref(), Ok(sealed.as_str()));
        // Two seals of the same link differ, because the nonce does.
        assert_ne!(
            encrypt("https://files.test/a.pkg").unwrap_or_default(),
            encrypt("https://files.test/a.pkg").unwrap_or_default()
        );

        // A whole item: only the strings with an address in them change.
        let item = json!({
            "name": "A Game",
            "files": [{ "url": "https://files.test/a.pkg", "type": "pkg" }],
            "version": 1,
        });
        let sealed = encode(&item);
        assert_eq!(sealed["name"], json!("A Game"));
        assert_eq!(sealed["version"], json!(1));
        assert!(sealed["files"][0]["url"]
            .as_str()
            .unwrap_or_default()
            .starts_with("p5enc:v1:"));
        assert_eq!(decode(&sealed), item);
    }

    #[test]
    fn a_link_is_decrypted_wherever_it_sits_in_the_catalog() {
        let catalog = json!({
            "files": [{ "url": FROM_THE_CATALOG, "type": "elf" }],
            "steps": [{ "type": "download", "url": FROM_THE_CATALOG }],
            "version": 1,
            "nested": { "deep": [[FROM_THE_CATALOG]] },
        });
        let read = decode(&catalog);
        assert!(read["files"][0]["url"]
            .as_str()
            .unwrap_or_default()
            .starts_with("https://"));
        assert!(read["steps"][0]["url"]
            .as_str()
            .unwrap_or_default()
            .starts_with("https://"));
        assert!(read["nested"]["deep"][0][0]
            .as_str()
            .unwrap_or_default()
            .starts_with("https://"));
        // Everything that is not a string is untouched.
        assert_eq!(read["version"], json!(1));
        assert_eq!(read["files"][0]["type"], json!("elf"));
    }
}
