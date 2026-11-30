//! `param.sfo`: the file a save carries its own description in, and who it
//! belongs to. Reading it is how a save is listed; rewriting part of it is
//! how a save from another console is made to look like this one's own. The
//! twin of `backend/src/lib/ps4SaveResign.js`.
//!
//! A save carries its owner in `sce_sys/param.sfo`: the account id, and
//! inside the `PARAMS` field an HMAC of the console's OpenPSID and the local
//! user id. A save brought from another PS4 carries that console's values,
//! which is why a PS5 finds it and then refuses to load it.
//!
//! There is no way to compute that HMAC here - it is keyed with Sony's key
//! over a console id nothing here can read - so it is taken from a save the
//! target console made itself. That is what MacheteSVG (GPL-3.0) calls
//! re-signing against a local save dummy; the layout of `PARAMS` below is
//! from its `sfo_resigner.hpp`, and this is our own code.
//!
//! ```text
//!   PARAMS + 0x08  32 bytes  HMAC of the console's OpenPSID
//!   PARAMS + 0x28   4 bytes  local user id
//!   PARAMS + 0x2C  16 bytes  title id
//!   PARAMS + 0x3C  16 bytes  the same title id again
//! ```

use std::collections::HashMap;

const MAGIC: u32 = 0x4653_5000;
const PSID_HMAC: usize = 0x08;
const USER_ID: usize = 0x28;
const TITLE_ID_1: usize = 0x2c;
const TITLE_ID_2: usize = 0x3c;
/// How long `PARAMS` has to be to hold all of that.
const PARAMS_MIN: usize = 0x4c;

/// Where one field's bytes are in the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Field {
    pub offset: usize,
    pub length: usize,
}

fn u16_at(bytes: &[u8], at: usize) -> Option<usize> {
    Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?) as usize)
}

fn u32_at(bytes: &[u8], at: usize) -> Option<usize> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?) as usize)
}

/// Every field in the file, by key. An unreadable file has none, rather than
/// being an error: it is a file a console wrote, and this only reads it.
pub fn fields(bytes: &[u8]) -> HashMap<String, Field> {
    let mut out = HashMap::new();
    if bytes.len() < 20 || u32_at(bytes, 0) != Some(MAGIC as usize) {
        return out;
    }
    let (Some(keys), Some(data), Some(count)) = (u32_at(bytes, 8), u32_at(bytes, 12), u32_at(bytes, 16))
    else {
        return out;
    };
    for index in 0..count {
        let entry = 20 + index * 16;
        if entry + 16 > bytes.len() {
            break;
        }
        let (Some(key_offset), Some(length), Some(value_offset)) = (
            u16_at(bytes, entry),
            u32_at(bytes, entry + 4),
            u32_at(bytes, entry + 12),
        ) else {
            continue;
        };
        let key_at = keys + key_offset;
        let offset = data + value_offset;
        if key_at >= bytes.len() || offset + length > bytes.len() {
            continue;
        }
        let end = bytes[key_at..]
            .iter()
            .position(|byte| *byte == 0)
            .map_or(bytes.len(), |at| key_at + at);
        let key = String::from_utf8_lossy(&bytes[key_at..end]).to_string();
        out.insert(key, Field { offset, length });
    }
    out
}

/// What a save says about itself, as the lists show it.
pub fn text_of(bytes: &[u8], key: &str) -> Option<String> {
    let field = fields(bytes).get(key).copied()?;
    let value = bytes.get(field.offset..field.offset + field.length)?;
    let end = value.iter().position(|byte| *byte == 0).unwrap_or(value.len());
    Some(String::from_utf8_lossy(&value[..end]).to_string())
}

/// Every field as a value: a number where the file says it is one, text
/// otherwise. This is where the console's own lists take the names they show
/// a save by.
pub fn values(bytes: &[u8]) -> serde_json::Map<String, serde_json::Value> {
    let mut out = serde_json::Map::new();
    if bytes.len() < 20 || u32_at(bytes, 0) != Some(MAGIC as usize) {
        return out;
    }
    let (Some(keys), Some(data), Some(count)) = (u32_at(bytes, 8), u32_at(bytes, 12), u32_at(bytes, 16))
    else {
        return out;
    };
    for index in 0..count {
        let entry = 20 + index * 16;
        if entry + 16 > bytes.len() {
            break;
        }
        let (Some(key_offset), Some(format), Some(length), Some(value_offset)) = (
            u16_at(bytes, entry),
            u16_at(bytes, entry + 2),
            u32_at(bytes, entry + 4),
            u32_at(bytes, entry + 12),
        ) else {
            continue;
        };
        let (key_at, at) = (keys + key_offset, data + value_offset);
        if key_at >= bytes.len() || at + length > bytes.len() {
            continue;
        }
        let end = bytes[key_at..]
            .iter()
            .position(|byte| *byte == 0)
            .map_or(bytes.len(), |found| key_at + found);
        let key = String::from_utf8_lossy(&bytes[key_at..end]).to_string();
        // 0x0404 is the file's own way of saying "this is a number".
        let value = if format == 0x0404 {
            match u32_at(bytes, at) {
                Some(number) => serde_json::json!(number),
                None => continue,
            }
        } else {
            let text = bytes.get(at..at + length).unwrap_or_default();
            let end = text.iter().position(|byte| *byte == 0).unwrap_or(text.len());
            serde_json::json!(String::from_utf8_lossy(&text[..end]).to_string())
        };
        out.insert(key, value);
    }
    out
}

/// A save block, as the console counts them.
pub const BLOCK: u64 = 32 * 1024;

/// One PS4 save as a row of the console's own index: putting the files under
/// `/user/home/<user>/savedata/<title>/` is not enough, because what is not a
/// row in that database does not exist as far as the console is concerned -
/// not in Saved Data (PS4), and not to a game offering to import one.
pub fn save_row(
    title: &str,
    dir: &str,
    size_bytes: u64,
    used_bytes: u64,
    sfo: &serde_json::Map<String, serde_json::Value>,
    user_id: i64,
    stamp: &str,
) -> Vec<(&'static str, serde_json::Value)> {
    let number = |key: &str| sfo.get(key).and_then(serde_json::Value::as_u64);
    let text = |key: &str| {
        sfo.get(key)
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let blocks = number("SAVEDATA_BLOCKS").unwrap_or_else(|| size_bytes.div_ceil(BLOCK).max(1));
    let used = used_bytes.div_ceil(BLOCK).min(blocks);
    let main_title = match text("MAINTITLE") {
        empty if empty.is_empty() => "Saved Data".to_string(),
        title => title,
    };
    vec![
        ("title_id", serde_json::json!(title)),
        ("dir_name", serde_json::json!(dir)),
        ("main_title", serde_json::json!(main_title)),
        ("sub_title", serde_json::json!(text("SUBTITLE"))),
        ("detail", serde_json::json!(text("DETAIL"))),
        ("tmp_dir_name", serde_json::json!("")),
        ("is_broken", serde_json::json!(0)),
        (
            "user_param",
            serde_json::json!(number("SAVEDATA_LIST_PARAM").unwrap_or(0)),
        ),
        ("blocks", serde_json::json!(blocks)),
        ("free_blocks", serde_json::json!(blocks.saturating_sub(used))),
        ("size_kib", serde_json::json!(blocks * BLOCK / 1024)),
        ("mtime", serde_json::json!(stamp)),
        ("fake_broken", serde_json::json!(0)),
        ("account_id", serde_json::json!(0)),
        ("user_id", serde_json::json!(user_id)),
        ("faked_owner", serde_json::json!(0)),
        ("cloud_icon_url", serde_json::json!("")),
        ("cloud_revision", serde_json::json!(0)),
        ("game_title_id", serde_json::json!(title)),
        ("account_id_in_usb_path", serde_json::json!("0000000000000000")),
    ]
}

/// The console writes its times like `2026-10-23T22:15:37.00Z`.
pub fn console_time() -> String {
    format!("{}.00Z", crate::bundle::now_iso8601().trim_end_matches('Z'))
}

/// Where the console keeps one user's PS4 save index.
pub fn index_path(user: &str) -> String {
    format!(
        "/system_data/savedata/{:0>8}/db/user/savedata.db",
        user.to_lowercase()
    )
}

/// Whether a `param.sfo` carries an identity another save could be signed
/// with - which is what makes a save of this console's a usable donor.
pub fn has_console_identity(bytes: &[u8]) -> bool {
    let fields = fields(bytes);
    fields
        .get("PARAMS")
        .is_some_and(|params| params.length >= PARAMS_MIN)
        && fields.contains_key("ACCOUNT_ID")
}

/// `sfo` with the identity of `donor` - a `param.sfo` the target console
/// wrote - and `title` as the save's title. Everything else, the names the
/// console lists the save by among them, is left alone.
pub fn resign(sfo: &[u8], donor: &[u8], title: &str) -> Result<Vec<u8>, String> {
    let mine = fields(sfo);
    let theirs = fields(donor);
    let (Some(my_params), Some(their_params)) = (mine.get("PARAMS"), theirs.get("PARAMS")) else {
        return Err("param.sfo has no PARAMS field to re-sign".into());
    };
    if my_params.length < PARAMS_MIN || their_params.length < PARAMS_MIN {
        return Err("param.sfo PARAMS field is too short".into());
    }
    let (Some(my_account), Some(their_account)) = (mine.get("ACCOUNT_ID"), theirs.get("ACCOUNT_ID")) else {
        return Err("param.sfo has no account id to replace".into());
    };
    if my_account.length != their_account.length {
        return Err("param.sfo has no account id to replace".into());
    }
    let mut out = sfo.to_vec();
    let copy = |out: &mut Vec<u8>, to: usize, from: usize, length: usize| -> Result<(), String> {
        let source = donor
            .get(from..from + length)
            .ok_or("the donor's param.sfo is shorter than it says")?;
        let target = out
            .get_mut(to..to + length)
            .ok_or("this param.sfo is shorter than it says")?;
        target.copy_from_slice(source);
        Ok(())
    };
    copy(
        &mut out,
        my_account.offset,
        their_account.offset,
        their_account.length,
    )?;
    // The HMAC of the console's OpenPSID, and then the local user id.
    copy(
        &mut out,
        my_params.offset + PSID_HMAC,
        their_params.offset + PSID_HMAC,
        USER_ID - PSID_HMAC,
    )?;
    copy(
        &mut out,
        my_params.offset + USER_ID,
        their_params.offset + USER_ID,
        TITLE_ID_1 - USER_ID,
    )?;
    // The title the save is for stays ours: the donor is another game.
    for at in [TITLE_ID_1, TITLE_ID_2] {
        let field = out
            .get_mut(my_params.offset + at..my_params.offset + at + 16)
            .ok_or("this param.sfo is shorter than it says")?;
        field.fill(0);
        let title = title.as_bytes();
        let keep = title.len().min(15);
        field[..keep].copy_from_slice(&title[..keep]);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A `param.sfo` with the fields a save carries, built the way a console
    /// writes one: a table of entries, then the keys, then the values.
    fn sfo(entries: &[(&str, Vec<u8>)]) -> Vec<u8> {
        let header = 20 + entries.len() * 16;
        let mut keys = Vec::new();
        let mut key_offsets = Vec::new();
        for (key, _) in entries {
            key_offsets.push(keys.len());
            keys.extend_from_slice(key.as_bytes());
            keys.push(0);
        }
        let keys_at = header;
        let data_at = keys_at + keys.len();
        let mut table = Vec::new();
        let mut data = Vec::new();
        for (index, (_, value)) in entries.iter().enumerate() {
            let offset = data.len();
            data.extend_from_slice(value);
            table.extend_from_slice(&(key_offsets[index] as u16).to_le_bytes());
            // Format and alignment, which nothing here reads.
            table.extend_from_slice(&[0x04, 0x02]);
            table.extend_from_slice(&(value.len() as u32).to_le_bytes());
            table.extend_from_slice(&(value.len() as u32).to_le_bytes());
            table.extend_from_slice(&(offset as u32).to_le_bytes());
        }
        let mut out = Vec::new();
        out.extend_from_slice(&MAGIC.to_le_bytes());
        out.extend_from_slice(&0x0101_0000_u32.to_le_bytes());
        out.extend_from_slice(&(keys_at as u32).to_le_bytes());
        out.extend_from_slice(&(data_at as u32).to_le_bytes());
        out.extend_from_slice(&(entries.len() as u32).to_le_bytes());
        out.extend_from_slice(&table);
        out.extend_from_slice(&keys);
        out.extend_from_slice(&data);
        out
    }

    fn params(fill: u8) -> Vec<u8> {
        let mut out = vec![fill; PARAMS_MIN];
        // A user id that is recognisable in the test.
        out[USER_ID..USER_ID + 4].copy_from_slice(&[fill, fill, 0, 0]);
        out
    }

    fn save(title: &str, fill: u8) -> Vec<u8> {
        sfo(&[
            ("ACCOUNT_ID", vec![fill; 8]),
            ("MAINTITLE", {
                let mut name = title.as_bytes().to_vec();
                name.push(0);
                name
            }),
            ("PARAMS", params(fill)),
            ("TITLE_ID", b"CUSA12345\0".to_vec()),
        ])
    }

    #[test]
    fn a_file_a_console_wrote_is_read_field_by_field() {
        let bytes = save("A Game", 0x11);
        let fields = fields(&bytes);
        assert!(fields.contains_key("ACCOUNT_ID"));
        assert!(fields.contains_key("PARAMS"));
        assert_eq!(fields["PARAMS"].length, PARAMS_MIN);
        assert_eq!(text_of(&bytes, "MAINTITLE").as_deref(), Some("A Game"));
        assert_eq!(text_of(&bytes, "TITLE_ID").as_deref(), Some("CUSA12345"));
        assert_eq!(text_of(&bytes, "NOT_THERE"), None);
        assert!(has_console_identity(&bytes));
    }

    #[test]
    fn anything_that_is_not_one_has_no_fields_rather_than_failing() {
        assert!(fields(b"").is_empty());
        assert!(fields(b"not an sfo at all").is_empty());
        assert!(!has_console_identity(b"not an sfo at all"));
        // A count that claims more entries than the file holds reads what
        // is there and stops, rather than reading past the end.
        let mut broken = save("A Game", 1);
        broken[16..20].copy_from_slice(&9999_u32.to_le_bytes());
        assert_eq!(fields(&broken).len(), 4);
        // A key table that points outside the file yields no fields.
        let mut lost = save("A Game", 1);
        lost[8..12].copy_from_slice(&9999_u32.to_le_bytes());
        assert!(fields(&lost).is_empty());
    }

    #[test]
    fn a_number_in_the_file_comes_back_as_a_number() {
        let bytes = sfo(&[
            ("MAINTITLE", b"A Game\0".to_vec()),
            ("SAVEDATA_BLOCKS", 0_u32.to_le_bytes().to_vec()),
        ]);
        // The builder writes every entry as text, so only the text is read
        // here; the number case is checked against a hand-made entry below.
        let read = values(&bytes);
        assert_eq!(read["MAINTITLE"], serde_json::json!("A Game"));

        // One entry, with the format the console uses for a number.
        let mut numeric = sfo(&[("SAVEDATA_BLOCKS", 1234_u32.to_le_bytes().to_vec())]);
        numeric[20 + 2..20 + 4].copy_from_slice(&0x0404_u16.to_le_bytes());
        assert_eq!(values(&numeric)["SAVEDATA_BLOCKS"], serde_json::json!(1234));
        assert!(values(b"not an sfo").is_empty());
    }

    #[test]
    fn a_row_describes_the_save_the_way_the_consoles_list_does() {
        let mut sfo = serde_json::Map::new();
        sfo.insert("MAINTITLE".into(), serde_json::json!("A PS4 Game"));
        sfo.insert("SUBTITLE".into(), serde_json::json!("Chapter 1"));
        let row = save_row(
            "CUSA12345",
            "save0",
            BLOCK * 10,
            BLOCK * 4,
            &sfo,
            0x179f_0cc2,
            "2026-11-25T00:00:00.00Z",
        );
        let field = |key: &str| {
            row.iter()
                .find(|(name, _)| *name == key)
                .map(|(_, value)| value.clone())
                .unwrap_or(serde_json::Value::Null)
        };
        assert_eq!(field("title_id"), serde_json::json!("CUSA12345"));
        assert_eq!(field("main_title"), serde_json::json!("A PS4 Game"));
        assert_eq!(field("sub_title"), serde_json::json!("Chapter 1"));
        assert_eq!(field("blocks"), serde_json::json!(10));
        assert_eq!(field("free_blocks"), serde_json::json!(6));
        assert_eq!(field("size_kib"), serde_json::json!(320));
        assert_eq!(field("game_title_id"), serde_json::json!("CUSA12345"));

        // A save with no name of its own is still listed.
        let plain = save_row("CUSA1", "save0", 0, 0, &serde_json::Map::new(), 1, "t");
        let main = plain
            .iter()
            .find(|(name, _)| *name == "main_title")
            .map(|(_, value)| value.clone());
        assert_eq!(main, Some(serde_json::json!("Saved Data")));
        // And it takes at least one block.
        assert_eq!(
            plain
                .iter()
                .find(|(name, _)| *name == "blocks")
                .map(|(_, v)| v.clone()),
            Some(serde_json::json!(1))
        );
    }

    #[test]
    fn the_index_is_where_the_console_keeps_it() {
        assert_eq!(
            index_path("179f0cc2"),
            "/system_data/savedata/179f0cc2/db/user/savedata.db"
        );
        // A short user id is padded, as the console writes it.
        assert_eq!(
            index_path("1A2B"),
            "/system_data/savedata/00001a2b/db/user/savedata.db"
        );
        assert!(console_time().ends_with(".00Z"));
    }

    #[test]
    fn a_save_without_the_identity_fields_is_no_donor() {
        let short = sfo(&[("ACCOUNT_ID", vec![1; 8]), ("PARAMS", vec![1; 8])]);
        assert!(!has_console_identity(&short));
        let no_account = sfo(&[("PARAMS", params(1))]);
        assert!(!has_console_identity(&no_account));
    }

    #[test]
    fn re_signing_takes_the_consoles_identity_and_keeps_the_save_its_own() {
        let mine = save("A PS4 Game", 0x11);
        let donor = save("Another Game Of Mine", 0x22);
        let signed = resign(&mine, &donor, "CUSA54321").expect("a re-signed file");

        let fields = fields(&signed);
        // The console's own account id and HMAC came over.
        let account = fields["ACCOUNT_ID"];
        assert_eq!(
            &signed[account.offset..account.offset + account.length],
            &[0x22; 8]
        );
        let params = fields["PARAMS"].offset;
        assert_eq!(&signed[params + PSID_HMAC..params + USER_ID], &[0x22; 32]);
        assert_eq!(signed[params + USER_ID], 0x22);
        // What was in PARAMS before the HMAC is untouched.
        assert_eq!(&signed[params..params + PSID_HMAC], &[0x11; 8]);

        // The title is the save's own, not the donor's, and padded with zeros.
        for at in [TITLE_ID_1, TITLE_ID_2] {
            assert_eq!(&signed[params + at..params + at + 9], b"CUSA54321");
            assert_eq!(&signed[params + at + 9..params + at + 16], &[0; 7]);
        }
        // And the name the console lists it by is left alone.
        assert_eq!(text_of(&signed, "MAINTITLE").as_deref(), Some("A PS4 Game"));
        assert_eq!(signed.len(), mine.len());
    }

    #[test]
    fn re_signing_says_what_is_missing_rather_than_writing_nonsense() {
        let good = save("A Game", 1);
        let no_params = sfo(&[("ACCOUNT_ID", vec![1; 8])]);
        assert!(resign(&no_params, &good, "CUSA00001")
            .unwrap_err()
            .contains("no PARAMS field"));
        assert!(resign(&good, &no_params, "CUSA00001")
            .unwrap_err()
            .contains("no PARAMS field"));

        let short_params = sfo(&[("ACCOUNT_ID", vec![1; 8]), ("PARAMS", vec![1; 16])]);
        assert!(resign(&short_params, &good, "CUSA00001")
            .unwrap_err()
            .contains("too short"));

        let no_account = sfo(&[("PARAMS", params(1))]);
        assert!(resign(&no_account, &good, "CUSA00001")
            .unwrap_err()
            .contains("no account id"));

        // An account id of another length is not one that can be swapped in.
        let other_length = sfo(&[("ACCOUNT_ID", vec![1; 16]), ("PARAMS", params(1))]);
        assert!(resign(&good, &other_length, "CUSA00001")
            .unwrap_err()
            .contains("no account id"));
    }
}
