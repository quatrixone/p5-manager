//! The marketplace: what an item is, and how a list of them is shown. The
//! items live in the `store/` folder of a GitHub repository, so this is the
//! shape they have to arrive in and the ordering the page reads - nothing
//! fetches anything here. The twin of `backend/src/lib/storeItem.js` and
//! `marketplaceBrowse.js`.

use serde_json::Value;

/// Where the items are published. `P5M_STORE_URL` points this somewhere else
/// for a test, as the Node backend's does.
pub const STORE_REPO: &str = "quatrixone/p5-marketplace";
pub const STORE_BRANCH: &str = "main";

pub fn store_base() -> String {
    let base = std::env::var("P5M_STORE_URL")
        .unwrap_or_else(|_| format!("https://raw.githubusercontent.com/{STORE_REPO}/{STORE_BRANCH}/store/"));
    if base.ends_with('/') {
        base
    } else {
        format!("{base}/")
    }
}

/// The folder each kind of item is published in, or nothing when the kind is
/// not one of them.
pub fn store_dir(kind: &str) -> Option<&'static str> {
    match kind {
        "template" => Some("templates"),
        "script" => Some("scripts"),
        "homebrew" => Some("homebrew"),
        "payload" => Some("payloads"),
        _ => None,
    }
}

/// The file types an item may point at, and the ones this app has somewhere
/// to put: a package goes to the console, the rest into the payload library.
pub const FILE_TYPES: &[&str] = &["pkg", "elf", "bin", "lua", "zip", "ffpfsc"];
pub const INSTALLABLE_FILE_TYPES: &[&str] = &["pkg", "elf", "bin", "lua"];

const MAX_SCRIPT_CHARS: usize = 20_000;

/// An id as the marketplace writes them: lowercase, 3 to 64 characters.
pub fn is_item_id(id: &str) -> bool {
    (3..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && id
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

/// The problems with an item, or nothing when there are none. The same checks
/// the catalog's own workflow runs before it lists one, so a listing that was
/// tampered with on the way here is refused rather than installed.
pub fn validate(item: &Value) -> Vec<String> {
    let mut errors = Vec::new();
    let Some(object) = item.as_object() else {
        return vec!["the item has to be a JSON object".into()];
    };
    let kind = object.get("kind").and_then(Value::as_str).unwrap_or_default();
    if store_dir(kind).is_none() {
        errors.push("kind has to be \"template\", \"script\" \"homebrew\" or \"payload\"".into());
    }
    if !object.get("id").and_then(Value::as_str).is_some_and(is_item_id) {
        errors.push("id has to be 3 to 64 lowercase letters, digits and dashes".into());
    }
    for (field, max) in [("name", 80), ("description", 500), ("author", 40)] {
        match object.get(field).and_then(Value::as_str) {
            None | Some("") => errors.push(format!("{field} is missing")),
            Some(text) if text.len() > max => {
                errors.push(format!("{field} is longer than {max} characters"));
            }
            Some(_) => {}
        }
    }
    match object.get("version").and_then(Value::as_i64) {
        Some(version) if version >= 1 => {}
        _ => errors.push("version has to be a whole number from 1".into()),
    }
    let console = object.get("console_type").and_then(Value::as_str);
    if let Some(console) = console {
        if console != "ps4" && console != "ps5" {
            errors.push("console_type has to be \"ps4\" or \"ps5\" (or left out for both)".into());
        }
    }
    if let Some(icon) = object.get("icon") {
        if !icon.as_str().is_some_and(is_https) {
            errors.push("icon has to be an https:// address".into());
        }
    }

    match kind {
        "template" => {
            let steps = object.get("steps").unwrap_or(&Value::Null);
            if let Err(e) = crate::sequence::validate(steps) {
                errors.push(e);
            }
            if let Some(trigger) = object.get("autoTrigger").and_then(Value::as_str) {
                if trigger != crate::sequence::LOADER_DOWN {
                    errors.push("autoTrigger can only be \"loader_down\"".into());
                }
            }
        }
        "script" => match object.get("script").and_then(Value::as_str) {
            Some(script) if !script.trim().is_empty() => {
                if script.len() > MAX_SCRIPT_CHARS {
                    errors.push(format!("script is longer than {MAX_SCRIPT_CHARS} characters"));
                }
            }
            _ => errors.push("script is missing".into()),
        },
        "homebrew" | "payload" => {
            if console != Some("ps4") && console != Some("ps5") {
                errors.push("console_type has to be \"ps4\" or \"ps5\"".into());
            }
            // A coming-soon listing has nothing to download, deliberately.
            if kind == "homebrew" && object.get("comingSoon") == Some(&Value::Bool(true)) {
                let empty = object
                    .get("files")
                    .and_then(Value::as_array)
                    .is_none_or(|files| files.is_empty());
                if !empty {
                    errors.push("coming-soon entries cannot contain downloadable files".into());
                }
                return errors;
            }
            match object.get("files").and_then(Value::as_array) {
                Some(files) if (1..=5).contains(&files.len()) => {
                    for (at, file) in files.iter().enumerate() {
                        errors.extend(file_errors(kind, file, at + 1));
                    }
                }
                _ => errors.push("files has to list 1 to 5 files".into()),
            }
        }
        _ => {}
    }
    errors
}

fn file_errors(kind: &str, file: &Value, number: usize) -> Vec<String> {
    let mut errors = Vec::new();
    let Some(object) = file.as_object() else {
        return vec![format!("file {number} has to be an object")];
    };
    let file_type = object.get("type").and_then(Value::as_str).unwrap_or_default();
    if kind == "payload" && file_type == "pkg" {
        errors.push(format!("file {number}: payloads cannot contain pkg files"));
    }
    if !FILE_TYPES.contains(&file_type) {
        errors.push(format!("file {number}: unsupported file type"));
    }
    if !object.get("url").and_then(Value::as_str).is_some_and(is_https) {
        errors.push(format!("file {number}: url has to be an https:// address"));
    }
    // Every file is pinned, because it is fetched from somewhere this project
    // does not control.
    if !object
        .get("sha256")
        .and_then(Value::as_str)
        .is_some_and(is_sha256)
    {
        errors.push(format!("file {number}: sha256 has to be 64 lowercase hex digits"));
    }
    if let Some(size) = object.get("size") {
        if !size.as_i64().is_some_and(|size| size > 0) {
            errors.push(format!("file {number}: size has to be a positive whole number"));
        }
    }
    let name = file_name(file);
    if !is_file_name(&name) {
        errors.push(format!(
            "file {number}: the file name (from the url, or \"name\") is not usable"
        ));
    } else if !name
        .to_ascii_lowercase()
        .ends_with(&format!(".{}", file_type.to_ascii_lowercase()))
    {
        errors.push(format!("file {number}: filename extension must match file type"));
    }
    errors
}

/// The name a file is stored under: its own `name`, or the last part of its
/// address.
pub fn file_name(file: &Value) -> String {
    if let Some(name) = file.get("name").and_then(Value::as_str) {
        return name.to_string();
    }
    let url = file.get("url").and_then(Value::as_str).unwrap_or_default();
    let path = url
        .split("://")
        .nth(1)
        .unwrap_or(url)
        .split(['?', '#'])
        .next()
        .unwrap_or_default();
    crate::download::name_from_url(&format!("https://{path}"))
}

/// The files of an item this app has nowhere to put, by name. An empty list
/// means every file has a destination.
pub fn uninstallable_files(item: &Value) -> Vec<String> {
    item.get("files")
        .and_then(Value::as_array)
        .map(|files| {
            files
                .iter()
                .filter(|file| {
                    !INSTALLABLE_FILE_TYPES
                        .contains(&file.get("type").and_then(Value::as_str).unwrap_or_default())
                })
                .map(file_name)
                .collect()
        })
        .unwrap_or_default()
}

fn is_https(url: &str) -> bool {
    url.starts_with("https://") && (12..=500).contains(&url.len()) && !url.contains(char::is_whitespace)
}

fn is_sha256(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn is_file_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    (1..=126).contains(&name.len())
        && FILE_TYPES.iter().any(|kind| lower.ends_with(&format!(".{kind}")))
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-')
        && name.bytes().next().is_some_and(|b| b.is_ascii_alphanumeric())
}

// ── The list the page reads ────────────────────────────────────────────────

/// How a listing was asked for.
pub struct Query {
    pub platform: String,
    pub source: String,
    pub kind: String,
    pub category: String,
    pub text: String,
    pub updates_only: bool,
    pub page: usize,
    pub limit: usize,
}

impl Default for Query {
    fn default() -> Self {
        Self {
            platform: "ps5".into(),
            source: "all".into(),
            kind: "all".into(),
            category: "all".into(),
            text: String::new(),
            updates_only: false,
            page: 1,
            limit: 48,
        }
    }
}

const MAX_LIMIT: usize = 100;

/// One list out of every catalog that could be read. A group is one origin,
/// already in the shared item shape; what is left is to filter, order and
/// page them together, and to carry each failure as a warning so one dead
/// source never empties the screen.
pub fn browse(groups: &[(String, Vec<Value>, Option<String>)], query: &Query) -> Value {
    let wanted = query.text.trim().to_lowercase();
    let wanted = wanted.chars().take(200).collect::<String>();
    let limit = query.limit.clamp(1, MAX_LIMIT);

    let mut warnings = Vec::new();
    let mut items: Vec<(&String, &Value)> = Vec::new();
    for (origin, group, warning) in groups {
        if let Some(warning) = warning {
            warnings.push(Value::String(warning.clone()));
        }
        if query.source != "all" && *origin != query.source {
            continue;
        }
        items.extend(group.iter().map(|item| (origin, item)));
    }
    let field = |item: &Value, key: &str| {
        item.get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    items.retain(|(_, item)| {
        let console = field(item, "console_type");
        if !console.is_empty() && console != query.platform {
            return false;
        }
        if query.kind != "all" && field(item, "kind") != query.kind {
            return false;
        }
        if query.category != "all" && field(item, "category") != query.category {
            return false;
        }
        if query.updates_only && item.get("update") != Some(&Value::Bool(true)) {
            return false;
        }
        if wanted.is_empty() {
            return true;
        }
        let haystack = format!(
            "{} {} {} {}",
            field(item, "name"),
            field(item, "description"),
            field(item, "author"),
            field(item, "title_id")
        )
        .to_lowercase();
        haystack.contains(&wanted)
    });
    // The curated items are the ones this app can verify and update, so they
    // lead; the rest follows by name, with the id breaking ties so pages are
    // stable.
    items.sort_by(|(left_origin, left), (right_origin, right)| {
        let curated = |origin: &str| u8::from(origin != "marketplace");
        curated(left_origin)
            .cmp(&curated(right_origin))
            .then_with(|| field(left, "name").cmp(&field(right, "name")))
            .then_with(|| field(left, "id").cmp(&field(right, "id")))
    });

    let total = items.len();
    let pages = total.div_ceil(limit).max(1);
    let page = query.page.clamp(1, pages);
    let shown: Vec<Value> = items
        .into_iter()
        .skip((page - 1) * limit)
        .take(limit)
        .map(|(_, item)| item.clone())
        .collect();
    serde_json::json!({
        "items": shown,
        "total": total,
        "page": page,
        "pages": pages,
        "limit": limit,
        "warnings": warnings,
    })
}

/// What a listing says about an item the user may already have: which version
/// is installed, and whether the listed one is newer.
pub fn decorate(items: &[Value], installs: &[Value]) -> Vec<Value> {
    items
        .iter()
        .map(|item| {
            let mut item = item.clone();
            let (kind, id) = (
                item.get("kind").and_then(Value::as_str).unwrap_or_default(),
                item.get("id").and_then(Value::as_str).unwrap_or_default(),
            );
            let have = installs.iter().find(|install| {
                install.get("kind").and_then(Value::as_str) == Some(kind)
                    && install.get("store_id").and_then(Value::as_str) == Some(id)
            });
            let installed = have.and_then(|have| have.get("version").and_then(Value::as_i64));
            let listed = item.get("version").and_then(Value::as_i64).unwrap_or(0);
            if let Some(item) = item.as_object_mut() {
                item.insert("installed".into(), serde_json::json!(installed));
                item.insert(
                    "update".into(),
                    serde_json::json!(installed.is_some_and(|installed| listed > installed)),
                );
                item.insert(
                    "installedFrom".into(),
                    serde_json::json!(installed.map(|_| "records")),
                );
            }
            item
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn payload_item() -> Value {
        json!({
            "kind": "payload",
            "id": "etahen",
            "name": "etaHEN",
            "description": "The payload loader",
            "author": "someone",
            "version": 3,
            "console_type": "ps5",
            "files": [{
                "type": "elf",
                "url": "https://example.test/releases/etaHEN.elf",
                "sha256": "a".repeat(64),
                "size": 1024,
            }],
        })
    }

    #[test]
    fn every_kind_has_its_own_folder_and_nothing_else_does() {
        assert_eq!(store_dir("template"), Some("templates"));
        assert_eq!(store_dir("script"), Some("scripts"));
        assert_eq!(store_dir("homebrew"), Some("homebrew"));
        assert_eq!(store_dir("payload"), Some("payloads"));
        assert_eq!(store_dir("../etc"), None);
        assert_eq!(store_dir(""), None);
    }

    #[test]
    fn an_id_cannot_be_a_path_or_anything_but_lowercase() {
        assert!(is_item_id("etahen-2"));
        assert!(!is_item_id("etaHEN"));
        assert!(!is_item_id("../etc/passwd"));
        assert!(!is_item_id("ab"));
        assert!(!is_item_id(&"a".repeat(65)));
        assert!(!is_item_id("-leading"));
    }

    #[test]
    fn a_good_item_passes_and_each_missing_field_is_named() {
        assert!(validate(&payload_item()).is_empty());
        assert_eq!(
            validate(&json!("not an object")),
            vec!["the item has to be a JSON object"]
        );
        let mut bad = payload_item();
        bad["name"] = json!("");
        bad["version"] = json!(0);
        let errors = validate(&bad);
        assert!(errors.contains(&"name is missing".to_string()));
        assert!(errors.contains(&"version has to be a whole number from 1".to_string()));
    }

    #[test]
    fn a_file_is_pinned_named_and_fetched_over_https() {
        let mut item = payload_item();
        item["files"][0]["url"] = json!("http://example.test/etaHEN.elf");
        assert!(validate(&item)
            .iter()
            .any(|e| e.contains("url has to be an https:// address")));

        let mut item = payload_item();
        item["files"][0]["sha256"] = json!("nope");
        assert!(validate(&item).iter().any(|e| e.contains("sha256")));

        // The extension has to match what the item says the file is.
        let mut item = payload_item();
        item["files"][0]["type"] = json!("bin");
        assert!(validate(&item).iter().any(|e| e.contains("extension must match")));

        // A payload may not carry a package: that goes somewhere else.
        let mut item = payload_item();
        item["files"][0]["type"] = json!("pkg");
        item["files"][0]["url"] = json!("https://example.test/a.pkg");
        assert!(validate(&item)
            .iter()
            .any(|e| e.contains("payloads cannot contain pkg files")));

        // A name that would escape the payloads folder.
        let mut item = payload_item();
        item["files"][0]["name"] = json!("../../etc/cron.elf");
        assert!(validate(&item)
            .iter()
            .any(|e| e.contains("file name (from the url")));
    }

    #[test]
    fn a_template_is_held_to_the_same_steps_a_sequence_is() {
        let good = json!({
            "kind": "template", "id": "bring-up", "name": "Bring up",
            "description": "d", "author": "a", "version": 1,
            "steps": [{ "type": "wol" }, { "type": "check_port", "port": 9021 }],
        });
        assert!(validate(&good).is_empty());
        let mut bad = good.clone();
        bad["steps"] = json!([{ "type": "launch_rocket" }]);
        assert!(validate(&bad).iter().any(|e| e.contains("unknown step type")));
        let mut bad = good.clone();
        bad["autoTrigger"] = json!("whenever");
        assert!(validate(&bad)
            .iter()
            .any(|e| e.contains("autoTrigger can only be")));
    }

    #[test]
    fn a_files_name_comes_from_its_own_field_or_its_address() {
        assert_eq!(
            file_name(&json!({ "url": "https://x.test/a/etaHEN.elf" })),
            "etaHEN.elf"
        );
        assert_eq!(
            file_name(&json!({ "url": "https://x.test/a/x.elf?v=2" })),
            "x.elf"
        );
        assert_eq!(
            file_name(&json!({ "url": "https://x.test/a.elf", "name": "named.elf" })),
            "named.elf"
        );
    }

    #[test]
    fn the_app_says_which_files_it_has_nowhere_to_put() {
        let mut item = payload_item();
        assert!(uninstallable_files(&item).is_empty());
        item["files"] = json!([
            { "type": "elf", "url": "https://x.test/a.elf" },
            { "type": "ffpfsc", "url": "https://x.test/b.ffpfsc" },
        ]);
        assert_eq!(uninstallable_files(&item), vec!["b.ffpfsc"]);
    }

    #[test]
    fn a_listing_is_filtered_ordered_and_paged() {
        let curated = (
            "marketplace".to_string(),
            vec![
                json!({ "kind": "payload", "id": "zeta", "name": "Zeta", "console_type": "ps5" }),
                json!({ "kind": "script", "id": "alpha", "name": "Alpha" }),
            ],
            None,
        );
        let elsewhere = (
            "other".to_string(),
            vec![json!({ "kind": "payload", "id": "aaa", "name": "Aaa", "console_type": "ps5" })],
            Some("that source did not answer".to_string()),
        );
        let groups = [curated, elsewhere];

        // Curated first, then by name - whatever order they arrived in.
        let all = browse(&groups, &Query::default());
        let names: Vec<&str> = all["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["name"].as_str().unwrap_or_default())
            .collect();
        assert_eq!(names, vec!["Alpha", "Zeta", "Aaa"]);
        assert_eq!(all["total"], json!(3));
        // A source that failed is a warning, not an empty screen.
        assert_eq!(all["warnings"][0], json!("that source did not answer"));

        // An item for no particular console is shown whichever is picked; one
        // for a PS5 is not shown on a PS4.
        let ps4 = browse(
            &groups,
            &Query {
                platform: "ps4".into(),
                ..Query::default()
            },
        );
        assert_eq!(ps4["total"], json!(1));
        assert_eq!(ps4["items"][0]["name"], json!("Alpha"));

        // One origin, one kind, and a search.
        assert_eq!(
            browse(
                &groups,
                &Query {
                    source: "other".into(),
                    ..Query::default()
                }
            )["total"],
            json!(1)
        );
        assert_eq!(
            browse(
                &groups,
                &Query {
                    kind: "script".into(),
                    ..Query::default()
                }
            )["total"],
            json!(1)
        );
        assert_eq!(
            browse(
                &groups,
                &Query {
                    text: "zet".into(),
                    ..Query::default()
                }
            )["total"],
            json!(1)
        );

        // Paging: the page is held inside what there is.
        let paged = browse(
            &groups,
            &Query {
                limit: 2,
                page: 2,
                ..Query::default()
            },
        );
        assert_eq!(paged["pages"], json!(2));
        assert_eq!(paged["items"].as_array().unwrap().len(), 1);
        let past_the_end = browse(
            &groups,
            &Query {
                limit: 2,
                page: 99,
                ..Query::default()
            },
        );
        assert_eq!(past_the_end["page"], json!(2));
        // And a limit nobody should get.
        assert_eq!(
            browse(
                &groups,
                &Query {
                    limit: 9999,
                    ..Query::default()
                }
            )["limit"],
            json!(MAX_LIMIT)
        );
    }

    #[test]
    fn a_listing_says_what_is_installed_and_what_is_newer() {
        let items = vec![
            json!({ "kind": "payload", "id": "etahen", "name": "etaHEN", "version": 3 }),
            json!({ "kind": "payload", "id": "goldhen", "name": "GoldHEN", "version": 2 }),
            json!({ "kind": "script", "id": "sleep", "name": "Sleep", "version": 1 }),
        ];
        let installs = vec![
            json!({ "kind": "payload", "store_id": "etahen", "version": 2 }),
            json!({ "kind": "payload", "store_id": "goldhen", "version": 2 }),
        ];
        let shown = decorate(&items, &installs);
        assert_eq!(shown[0]["installed"], json!(2));
        assert_eq!(shown[0]["update"], json!(true));
        assert_eq!(shown[1]["installed"], json!(2));
        assert_eq!(shown[1]["update"], json!(false));
        assert_eq!(shown[2]["installed"], json!(null));
        assert_eq!(shown[2]["update"], json!(false));
        assert_eq!(shown[2]["installedFrom"], json!(null));
    }
}

// ── Publishing something of the user's own ─────────────────────────────────

/// GitHub refuses longer new-issue links; what does not fit is pasted by the
/// user instead of prefilled.
pub const MAX_ISSUE_URL: usize = 7_500;

/// An id out of a name: lowercase, dashes, nothing else.
pub fn slugify(name: &str) -> String {
    let mut out = String::new();
    let mut dash = false;
    for character in name.to_lowercase().chars() {
        if character.is_ascii_lowercase() || character.is_ascii_digit() {
            out.push(character);
            dash = false;
        } else if !out.is_empty() && !dash {
            out.push('-');
            dash = true;
        }
    }
    let trimmed: String = out.trim_matches('-').chars().take(64).collect();
    let trimmed = trimmed.trim_end_matches('-').to_string();
    if trimmed.is_empty() {
        "item".to_string()
    } else {
        trimmed
    }
}

/// A submission draft. It is unverified by design: only the catalog's own
/// acceptance step, which reads the GitHub identity that opened the issue,
/// authorizes an update or pins an owner - so this never carries an owner id
/// and never claims a curated id.
pub fn prepare_draft(item: &Value, old: Option<&Value>, login: &str) -> Result<Value, String> {
    if !is_github_login(login) {
        return Err("Enter your GitHub username".into());
    }
    let claims_builtin = item.get("builtin_id").is_some()
        && old.map(|old| old.get("builtin_id")) != Some(item.get("builtin_id"));
    if claims_builtin {
        return Err("Curated builtin ids cannot be claimed through submissions".into());
    }
    let mut draft = old.and_then(|old| old.as_object().cloned()).unwrap_or_default();
    if let Some(fields) = item.as_object() {
        for (key, value) in fields {
            draft.insert(key.clone(), value.clone());
        }
    }
    draft.insert("author".into(), serde_json::json!(login));
    let version = old
        .and_then(|old| old.get("version").and_then(Value::as_i64))
        .map_or(1, |version| version + 1);
    draft.insert("version".into(), serde_json::json!(version));
    // Whatever the catalog pinned is the catalog's to pin, not a draft's.
    draft.remove("github_owner_id");
    draft.remove("owner");
    Ok(Value::Object(draft))
}

fn is_github_login(login: &str) -> bool {
    (1..=39).contains(&login.len())
        && login.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        && !login.starts_with('-')
        && !login.ends_with('-')
}

/// A script of the user's own, as an item.
pub fn item_from_script(name: &str, script: &str, meta: &Value) -> Value {
    let mut item = serde_json::json!({
        "kind": "script",
        "id": slugify(name),
        "name": name,
        "version": 1,
        "script": script,
    });
    add_meta_for_publish(&mut item, meta);
    item
}

/// A sequence of the user's own, as an item.
pub fn item_from_sequence(name: &str, steps: &Value, auto_trigger: Option<&str>, meta: &Value) -> Value {
    let mut item = serde_json::json!({
        "kind": "template",
        "id": slugify(name),
        "name": name,
        "version": 1,
        "requiresProfile": true,
        "steps": steps,
    });
    if auto_trigger == Some(crate::sequence::LOADER_DOWN) {
        item["autoTrigger"] = serde_json::json!(crate::sequence::LOADER_DOWN);
    }
    add_meta_for_publish(&mut item, meta);
    item
}

/// The fields a submission form fills in, onto an item.
pub fn add_meta_for_publish(item: &mut Value, meta: &Value) {
    let Some(fields) = item.as_object_mut() else {
        return;
    };
    for key in ["description", "author", "console_type"] {
        if let Some(value) = meta.get(key).and_then(Value::as_str).filter(|v| !v.is_empty()) {
            fields.insert(key.to_string(), serde_json::json!(value));
        }
    }
}

/// Where a submission is opened, and whether the draft fitted in the link.
pub fn issue_url(item: &Value, json: &str, updating: bool) -> (String, bool) {
    let name = item.get("name").and_then(Value::as_str).unwrap_or_default();
    let version = item.get("version").and_then(Value::as_i64).unwrap_or(1);
    let title = format!(
        "[store] {}{name} v{version}",
        if updating { "Update " } else { "" }
    );
    let base = format!(
        "https://github.com/{STORE_REPO}/issues/new?template=store-submission.yml&title={}&labels=store-submission",
        percent_encode(&title)
    );
    let full = format!("{base}&item={}", percent_encode(json));
    if full.len() <= MAX_ISSUE_URL {
        (full, true)
    } else {
        (base, false)
    }
}

/// Percent-encoding for a query value: everything but the unreserved set.
fn percent_encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod publish_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_id_is_made_out_of_the_name_the_user_gave_it() {
        assert_eq!(slugify("My Payload"), "my-payload");
        assert_eq!(slugify("etaHEN 2.1b"), "etahen-2-1b");
        assert_eq!(slugify("  spaced  out  "), "spaced-out");
        assert_eq!(slugify("!!!"), "item");
        assert_eq!(slugify(""), "item");
        assert!(is_item_id(&slugify("A name with lots of words in it")));
        // Long enough to be cut, and still a usable id.
        assert!(is_item_id(&slugify(&"word ".repeat(40))));
    }

    #[test]
    fn a_draft_is_unverified_by_design() {
        let mine = json!({ "kind": "script", "id": "a-script", "name": "A script", "script": "x" });
        let draft = prepare_draft(&mine, None, "quatrixone").expect("a usable draft");
        assert_eq!(draft["author"], json!("quatrixone"));
        assert_eq!(draft["version"], json!(1));

        // An update counts up from what the catalog has, and never carries
        // an owner: only the catalog's own acceptance pins one.
        let old = json!({
            "kind": "script", "id": "a-script", "name": "Old name", "version": 7,
            "owner": { "github_id": 1 }, "github_owner_id": 1,
        });
        let draft = prepare_draft(&mine, Some(&old), "someone-else").expect("a usable draft");
        assert_eq!(draft["version"], json!(8));
        assert_eq!(draft["author"], json!("someone-else"));
        assert_eq!(draft.get("owner"), None);
        assert_eq!(draft.get("github_owner_id"), None);

        // A name that is not a GitHub username, and a curated id nobody may
        // claim through a submission.
        assert!(prepare_draft(&mine, None, "").is_err());
        assert!(prepare_draft(&mine, None, "not a username").is_err());
        assert!(prepare_draft(&mine, None, "-leading").is_err());
        let claiming = json!({ "kind": "script", "id": "a", "builtin_id": "builtin:sleep" });
        assert!(prepare_draft(&claiming, None, "quatrixone")
            .unwrap_err()
            .contains("Curated builtin ids"));
    }

    #[test]
    fn something_of_the_users_own_becomes_an_item() {
        let meta = json!({ "description": "d", "console_type": "ps5" });
        let script = item_from_script("My script", "press X", &meta);
        assert_eq!(script["kind"], json!("script"));
        assert_eq!(script["id"], json!("my-script"));
        assert_eq!(script["console_type"], json!("ps5"));
        assert_eq!(script["version"], json!(1));

        let steps = json!([{ "type": "wol" }]);
        let template = item_from_sequence("My run", &steps, Some("loader_down"), &meta);
        assert_eq!(template["kind"], json!("template"));
        assert_eq!(template["autoTrigger"], json!("loader_down"));
        assert_eq!(template["requiresProfile"], json!(true));
        // A sequence with no trigger does not claim one.
        let plain = item_from_sequence("My run", &steps, None, &meta);
        assert_eq!(plain.get("autoTrigger"), None);
    }

    #[test]
    fn a_draft_that_fits_prefills_the_issue_and_one_that_does_not_says_so() {
        let item = json!({ "name": "A script", "version": 1 });
        let (url, prefilled) = issue_url(&item, &item.to_string(), false);
        assert!(prefilled);
        assert!(url.contains("store-submission.yml"));
        assert!(url.contains("%5Bstore%5D%20A%20script%20v1"));
        assert!(url.contains("&item="));

        // An item bigger than the link allows: the user pastes it instead.
        let big = json!({ "name": "A script", "version": 1, "script": "x".repeat(MAX_ISSUE_URL) });
        let (url, prefilled) = issue_url(&big, &big.to_string(), true);
        assert!(!prefilled);
        assert!(!url.contains("&item="));
        assert!(url.contains("Update%20"));
        assert!(url.len() <= MAX_ISSUE_URL);
    }
}
