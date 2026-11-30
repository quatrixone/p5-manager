//! Catalogs this app reads but does not own: the public FPKGi Catalog Hub,
//! and any catalog a user points it at. A package listed in one is an
//! external reference - not a reviewed, checksum-pinned marketplace item -
//! and the shapes here keep that difference visible. The twin of
//! `backend/src/lib/fpkgiCatalog.js` and `catalogSource.js`.

use serde_json::{json, Map, Value};

pub const FPKGI_REPO: &str = "https://github.com/Dinos17/FPKGi-Catalog-Hub";

/// The categories the browser offers. Retail listings (games, updates, DLC,
/// demos, themes, PS1, PS2, PSP) are deliberately not among them.
pub const CATEGORIES: &[(&str, &str)] = &[
    ("apps", "Applications"),
    ("homebrew", "Homebrew"),
    ("emulators", "Emulators"),
];

pub fn categories() -> Value {
    Value::Array(
        CATEGORIES
            .iter()
            .map(|(id, label)| json!({ "id": id, "label": label }))
            .collect(),
    )
}

/// Where the hub keeps one platform's category, or nothing when either is
/// not one this app offers.
pub fn catalog_path(platform: &str, category: &str) -> Option<String> {
    if platform != "ps4" && platform != "ps5" {
        return None;
    }
    if !CATEGORIES.iter().any(|(id, _)| *id == category) {
        return None;
    }
    Some(if platform == "ps4" {
        format!("ps4/{category}.json")
    } else {
        format!("ps5/ps5-{category}.json")
    })
}

/// An address this app will follow unattended: plain https, no credentials
/// to leak into a log, nothing that could read the server's own disk.
pub fn external_url(value: Option<&str>) -> Option<String> {
    let value = value?.trim();
    if !value.starts_with("https://") || value.len() > 2048 {
        return None;
    }
    // No credentials: those are the part before an `@` in the authority.
    let authority = value.trim_start_matches("https://").split('/').next()?;
    if authority.contains('@') || authority.is_empty() {
        return None;
    }
    if value.contains(char::is_whitespace) {
        return None;
    }
    Some(value.to_string())
}

/// The same check, said in the words the Sources screen shows.
pub fn normalize_source_url(value: &str) -> Result<String, String> {
    let value = value.trim();
    if value.len() > 2048 {
        return Err("The source URL is too long".into());
    }
    if !value.starts_with("https://") {
        return Err("The source has to be an https URL".into());
    }
    let authority = value
        .trim_start_matches("https://")
        .split('/')
        .next()
        .unwrap_or_default();
    if authority.contains('@') {
        return Err("An https URL with a username or password cannot be a source".into());
    }
    external_url(Some(value)).ok_or_else(|| "The source has to be an https URL".into())
}

/// How many entries one catalog may list.
const MAX_ROWS: usize = 100_000;
/// How many items a store-shaped catalog may list.
const MAX_ITEMS: usize = 2_000;

fn text(value: Option<&Value>, max: usize) -> Option<String> {
    let text = value?.as_str()?;
    if text.trim().is_empty() {
        return None;
    }
    Some(text.chars().take(max).collect())
}

/// The rows of an FPKGi catalog: a map of package address to its fields. The
/// id is derived from the catalog and the address, so the same package in two
/// catalogs stays two rows and an id never changes between reads.
pub fn parse_rows(
    data: &Value,
    source: &str,
    category: &str,
    console_type: Option<&str>,
) -> Result<Vec<Value>, String> {
    let rows = data
        .get("DATA")
        .and_then(Value::as_object)
        .ok_or("Invalid FPKGi catalog DATA")?;
    if rows.len() > MAX_ROWS {
        return Err("FPKGi catalog has too many entries".into());
    }
    Ok(rows
        .iter()
        .filter(|(_, row)| row.is_object())
        .map(|(url, row)| {
            let id = hex::encode(<sha2::Sha256 as sha2::Digest>::digest(
                format!("{source}\n{url}").as_bytes(),
            ));
            json!({
                "id": id.chars().take(24).collect::<String>(),
                "name": text(row.get("name"), 300)
                    .or_else(|| text(row.get("title_id"), 80))
                    .unwrap_or_else(|| "Unnamed package".into()),
                "title_id": text(row.get("title_id"), 80),
                "version": text(row.get("version"), 80),
                "region": text(row.get("region"), 80),
                "min_fw": text(row.get("min_fw"), 80),
                "release": text(row.get("release"), 200),
                "size": row.get("size").and_then(Value::as_i64).filter(|size| *size > 0),
                "icon": external_url(row.get("cover_url").and_then(Value::as_str)),
                "package_url": external_url(Some(url)),
                "sha256": row
                    .get("sha256")
                    .and_then(Value::as_str)
                    .map(str::to_ascii_lowercase)
                    .filter(|sum| sum.len() == 64 && sum.bytes().all(|b| b.is_ascii_hexdigit())),
                "category": category,
                "console_type": console_type,
                "source_path": source,
            })
        })
        .collect())
}

/// A catalog row as the Marketplace list wants it: what it is, and what this
/// app may do with it. Only a `.pkg` can go onto a console; anything else in
/// a catalog stays a link.
pub fn decorate_rows(rows: Vec<Value>, origin: &str, author: &str) -> Vec<Value> {
    rows.into_iter()
        .map(|mut row| {
            let package = row
                .get("package_url")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let installable = package
                .split(['?', '#'])
                .next()
                .unwrap_or_default()
                .to_ascii_lowercase()
                .ends_with(".pkg");
            let title = row
                .get("title_id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let region = row
                .get("region")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let pinned = row.get("sha256").and_then(Value::as_str).is_some();
            if let Some(row) = row.as_object_mut() {
                row.insert("kind".into(), json!("catalog"));
                row.insert("origin".into(), json!(origin));
                row.insert(
                    "description".into(),
                    json!(match (title.is_empty(), region.is_empty()) {
                        (true, _) => String::new(),
                        (false, true) => title.clone(),
                        (false, false) => format!("{title} · {region}"),
                    }),
                );
                row.insert("author".into(), json!(author));
                row.insert("installable".into(), json!(installable));
                // A row the catalog pinned can be checked after it is
                // fetched; one it did not, cannot.
                row.insert("verified".into(), json!(pinned));
            }
            row
        })
        .collect()
}

/// Which shape a catalog a user pointed at is in.
#[derive(Debug, PartialEq, Eq)]
pub enum Format {
    /// The FPKGi shape: a `DATA` map of packages.
    Fpkgi,
    /// This project's own shape: an `items` list.
    Store,
}

pub fn detect_format(data: &Value) -> Result<Format, String> {
    if data.get("DATA").and_then(Value::as_object).is_some() {
        return Ok(Format::Fpkgi);
    }
    if data.get("items").and_then(Value::as_array).is_some() {
        return Ok(Format::Store);
    }
    Err("Not a catalog: expected an FPKGi file with DATA, or a P5 Manager index with items".into())
}

impl Format {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Fpkgi => "fpkgi",
            Self::Store => "store",
        }
    }
}

/// The kinds of item a catalog a user added may list.
pub const SOURCE_KINDS: &[&str] = &["script", "template", "homebrew", "payload"];

/// A store-shaped catalog's items, held to the few fields the card needs.
/// Unlike the curated index, nothing here is installed without its checksum
/// being checked at fetch time, which `installable` says.
pub fn parse_store_items(
    data: &Value,
    origin: &str,
    console_type: Option<&str>,
) -> Result<Vec<Value>, String> {
    let items = data
        .get("items")
        .and_then(Value::as_array)
        .ok_or("Not a catalog: expected an items list")?;
    if items.len() > MAX_ITEMS {
        return Err(format!("A catalog may list at most {MAX_ITEMS} items"));
    }
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let fields = item.as_object().ok_or("A catalog item has to be an object")?;
        let kind = fields.get("kind").and_then(Value::as_str).unwrap_or_default();
        if !SOURCE_KINDS.contains(&kind) {
            return Err(format!("Unknown item kind \"{kind}\""));
        }
        let id = fields.get("id").and_then(Value::as_str).unwrap_or_default();
        if !is_slug(id) {
            return Err(format!("Unusable item id \"{id}\""));
        }
        let name = fields
            .get("name")
            .and_then(Value::as_str)
            .filter(|name| !name.trim().is_empty())
            .ok_or("A catalog item needs a name")?;
        match fields.get("version").and_then(Value::as_i64) {
            Some(version) if version >= 1 => {}
            _ => return Err(format!("Item \"{id}\" has no usable version")),
        }
        let console = fields
            .get("console_type")
            .and_then(Value::as_str)
            .or(console_type);
        if let Some(console) = console {
            if console != "ps4" && console != "ps5" {
                return Err(format!("Item \"{id}\" names an unknown console"));
            }
        }
        let mut row: Map<String, Value> = fields.clone();
        row.insert("name".into(), json!(name.chars().take(300).collect::<String>()));
        row.insert(
            "description".into(),
            json!(text(fields.get("description"), 2000).unwrap_or_default()),
        );
        row.insert(
            "author".into(),
            json!(text(fields.get("author"), 200).unwrap_or_else(|| "Unknown".into())),
        );
        row.insert("console_type".into(), json!(console));
        row.insert("origin".into(), json!(origin));
        // These are fetched whole before anything is written, and that fetch
        // checks the listed checksum.
        row.insert("installable".into(), json!(true));
        row.insert("verified".into(), json!(true));
        out.push(Value::Object(row));
    }
    Ok(out)
}

fn is_slug(value: &str) -> bool {
    (1..=64).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
        && value
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

/// One page of a catalog: a search over the fields a package is recognised
/// by, in one order, so pages are stable.
pub fn page(items: &[Value], query: &str, page: usize, limit: usize) -> Value {
    let wanted: String = query.trim().to_lowercase().chars().take(200).collect();
    let limit = limit.clamp(1, 100);
    let field = |item: &Value, key: &str| {
        item.get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let mut found: Vec<&Value> = items
        .iter()
        .filter(|item| {
            if wanted.is_empty() {
                return true;
            }
            format!(
                "{} {} {} {}",
                field(item, "name"),
                field(item, "title_id"),
                field(item, "region"),
                field(item, "version")
            )
            .to_lowercase()
            .contains(&wanted)
        })
        .collect();
    found.sort_by(|left, right| {
        field(left, "name")
            .cmp(&field(right, "name"))
            .then_with(|| field(left, "id").cmp(&field(right, "id")))
    });
    let total = found.len();
    let pages = total.div_ceil(limit).max(1);
    let page = page.clamp(1, pages);
    json!({
        "items": found
            .into_iter()
            .skip((page - 1) * limit)
            .take(limit)
            .cloned()
            .collect::<Vec<Value>>(),
        "total": total,
        "catalogTotal": items.len(),
        "page": page,
        "pages": pages,
        "limit": limit,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn catalog() -> Value {
        json!({
            "DATA": {
                "https://files.test/a/Game.pkg": {
                    "name": "A Game",
                    "title_id": "CUSA00001",
                    "region": "EUR",
                    "version": "1.01",
                    "size": 1234,
                    "cover_url": "https://files.test/a/cover.png",
                    "sha256": "AB".repeat(32),
                },
                "https://files.test/b/Tool.zip": { "name": "A Tool" },
                "http://files.test/c/Insecure.pkg": { "name": "Over http" },
                "https://user:pw@files.test/d/Creds.pkg": { "name": "With credentials" },
                "https://files.test/e/Nameless.pkg": {},
                "https://files.test/f/NotARow.pkg": "not an object",
            }
        })
    }

    #[test]
    fn only_the_platforms_and_categories_this_app_offers_have_a_path() {
        assert_eq!(
            catalog_path("ps5", "homebrew").as_deref(),
            Some("ps5/ps5-homebrew.json")
        );
        assert_eq!(catalog_path("ps4", "apps").as_deref(), Some("ps4/apps.json"));
        // Retail listings are deliberately not offered.
        assert_eq!(catalog_path("ps5", "games"), None);
        assert_eq!(catalog_path("ps3", "homebrew"), None);
        // And neither is anything that would walk out of the hub.
        assert_eq!(catalog_path("ps5", "../../etc/passwd"), None);
    }

    #[test]
    fn an_address_this_app_follows_unattended_is_plain_https() {
        assert!(external_url(Some("https://files.test/a.pkg")).is_some());
        assert!(external_url(Some("http://files.test/a.pkg")).is_none());
        assert!(external_url(Some("https://user:pw@files.test/a.pkg")).is_none());
        assert!(external_url(Some("file:///etc/passwd")).is_none());
        assert!(external_url(Some("https://files.test/a b.pkg")).is_none());
        assert!(external_url(None).is_none());
        // And the words the screen shows.
        assert!(normalize_source_url("ftp://x.test/a.json").is_err());
        assert!(normalize_source_url("https://u:p@x.test/a.json")
            .unwrap_err()
            .contains("username or password"));
        assert_eq!(
            normalize_source_url("  https://x.test/a.json  ").as_deref(),
            Ok("https://x.test/a.json")
        );
    }

    #[test]
    fn a_catalogs_rows_keep_only_what_can_be_trusted() {
        let rows = parse_rows(&catalog(), "ps5/ps5-homebrew.json", "homebrew", Some("ps5"))
            .expect("a catalog with DATA");
        // The row that was not an object is left out; the rest are read.
        assert_eq!(rows.len(), 5);
        let by_name = |name: &str| {
            rows.iter()
                .find(|row| row["name"] == json!(name))
                .cloned()
                .unwrap_or(Value::Null)
        };
        let game = by_name("A Game");
        assert_eq!(game["title_id"], json!("CUSA00001"));
        assert_eq!(game["size"], json!(1234));
        assert_eq!(game["package_url"], json!("https://files.test/a/Game.pkg"));
        // An uppercase checksum is the same checksum.
        assert_eq!(game["sha256"], json!("ab".repeat(32)));

        // An address this app will not follow is dropped, and the row with it.
        assert_eq!(by_name("Over http")["package_url"], json!(null));
        assert_eq!(by_name("With credentials")["package_url"], json!(null));
        // A package with no name at all is still listed, said so.
        assert_eq!(by_name("Unnamed package")["name"], json!("Unnamed package"));

        // The id follows the catalog and the address, so it never moves
        // between reads - and the same package in another catalog is another
        // row, not the same one twice.
        let again = parse_rows(&catalog(), "ps5/ps5-homebrew.json", "homebrew", Some("ps5")).unwrap();
        let same_name = |rows: &[Value]| {
            rows.iter()
                .find(|row| row["name"] == json!("A Game"))
                .map(|row| row["id"].clone())
        };
        assert_eq!(same_name(&rows), same_name(&again));
        let elsewhere = parse_rows(&catalog(), "another-catalog.json", "homebrew", Some("ps5")).unwrap();
        assert_ne!(same_name(&rows), same_name(&elsewhere));

        assert!(parse_rows(&json!({}), "x", "homebrew", None).is_err());
    }

    #[test]
    fn a_catalog_row_says_what_the_app_may_do_with_it() {
        let rows = parse_rows(&catalog(), "x", "homebrew", Some("ps5")).unwrap();
        let shown = decorate_rows(rows, "fpkgi", "Catalog Hub");
        let by_name = |name: &str| {
            shown
                .iter()
                .find(|row| row["name"] == json!(name))
                .cloned()
                .unwrap_or(Value::Null)
        };
        let game = by_name("A Game");
        assert_eq!(game["kind"], json!("catalog"));
        assert_eq!(game["origin"], json!("fpkgi"));
        assert_eq!(game["author"], json!("Catalog Hub"));
        assert_eq!(game["description"], json!("CUSA00001 · EUR"));
        // A .pkg can go onto a console; a zip is a link and nothing more.
        assert_eq!(game["installable"], json!(true));
        assert_eq!(by_name("A Tool")["installable"], json!(false));
        // Pinned by the catalog, or not.
        assert_eq!(game["verified"], json!(true));
        assert_eq!(by_name("A Tool")["verified"], json!(false));
        // A row whose address was refused cannot be installed either.
        assert_eq!(by_name("Over http")["installable"], json!(false));
    }

    #[test]
    fn a_catalog_a_user_adds_is_read_in_whichever_shape_it_is() {
        assert_eq!(detect_format(&catalog()), Ok(Format::Fpkgi));
        assert_eq!(detect_format(&json!({ "items": [] })), Ok(Format::Store));
        assert!(detect_format(&json!({ "nothing": true })).is_err());
        assert!(detect_format(&json!([])).is_err());
        assert_eq!(Format::Fpkgi.as_str(), "fpkgi");
    }

    #[test]
    fn a_store_shaped_catalog_is_held_to_the_fields_the_card_needs() {
        let data = json!({
            "items": [{
                "kind": "payload", "id": "a-payload", "name": "A payload",
                "version": 2, "description": "d", "author": "someone",
            }]
        });
        let items = parse_store_items(&data, "source:3", Some("ps5")).expect("usable");
        assert_eq!(items[0]["origin"], json!("source:3"));
        assert_eq!(items[0]["console_type"], json!("ps5"));
        assert_eq!(items[0]["installable"], json!(true));

        // Every refusal names what is wrong, as the Sources screen shows it.
        let bad = |item: Value| {
            parse_store_items(&json!({ "items": [item] }), "source:3", None).expect_err("refused")
        };
        assert!(
            bad(json!({ "kind": "nonsense", "id": "a", "name": "n", "version": 1 }))
                .contains("Unknown item kind")
        );
        assert!(
            bad(json!({ "kind": "payload", "id": "../etc", "name": "n", "version": 1 }))
                .contains("Unusable item id")
        );
        assert!(bad(json!({ "kind": "payload", "id": "a-b", "version": 1 })).contains("needs a name"));
        assert!(bad(json!({ "kind": "payload", "id": "a-b", "name": "n" })).contains("no usable version"));
        assert!(bad(
            json!({ "kind": "payload", "id": "a-b", "name": "n", "version": 1, "console_type": "ps6" })
        )
        .contains("unknown console"));
    }

    #[test]
    fn a_page_of_a_catalog_is_searched_sorted_and_counted() {
        let rows = parse_rows(&catalog(), "x", "homebrew", Some("ps5")).unwrap();
        let all = page(&rows, "", 1, 48);
        assert_eq!(all["total"], json!(5));
        assert_eq!(all["catalogTotal"], json!(5));
        // By name, so the list does not jump about between reads.
        assert_eq!(all["items"][0]["name"], json!("A Game"));
        assert_eq!(all["items"][1]["name"], json!("A Tool"));

        // The search covers the fields a package is recognised by.
        assert_eq!(page(&rows, "cusa00001", 1, 48)["total"], json!(1));
        assert_eq!(page(&rows, "eur", 1, 48)["total"], json!(1));
        assert_eq!(page(&rows, "1.01", 1, 48)["total"], json!(1));
        assert_eq!(page(&rows, "nothing here", 1, 48)["total"], json!(0));

        // Paging, and a page past the end.
        let second = page(&rows, "", 2, 2);
        assert_eq!(second["pages"], json!(3));
        assert_eq!(second["items"].as_array().unwrap().len(), 2);
        assert_eq!(page(&rows, "", 99, 2)["page"], json!(3));
        assert_eq!(page(&rows, "", 1, 9999)["limit"], json!(100));
    }
}
