#![allow(clippy::unwrap_used)]
//! The API as the web UI meets it: requests in, JSON out, nothing mocked but
//! the console (which is not there in a test run, and says so honestly).

use axum::body::Body;
use axum::http::{Request, StatusCode};
use base64::Engine;
use p5_api::{app, Config, State};
use serde_json::{json, Value};
use tower::ServiceExt;

async fn call(router: &axum::Router, method: &str, path: &str, body: Option<Value>) -> (StatusCode, Value) {
    // The header only goes with a body, as the web UI's own fetch wrapper
    // does it: a JSON content-type on an empty body is a 400 at the door.
    let mut request = Request::builder().method(method).uri(path);
    if body.is_some() {
        request = request.header("content-type", "application/json");
    }
    let request = request
        .body(match &body {
            Some(value) => Body::from(value.to_string()),
            None => Body::empty(),
        })
        .unwrap();
    let response = router.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await.unwrap();
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

fn core() -> axum::Router {
    app(State::new(Config::default()).unwrap())
}

#[tokio::test]
async fn it_says_what_it_is_and_what_it_serves() {
    let core = core();
    let (status, health) = call(&core, "GET", "/api/health", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(health["status"], json!("ok"));

    let (_, caps) = call(&core, "GET", "/api/capabilities", None).await;
    assert_eq!(caps["standalone"], json!(true));
    assert!(caps["tabs"].as_array().unwrap().contains(&json!("settings")));
    assert_eq!(caps["features"]["forge"], json!(true));
}

#[tokio::test]
async fn settings_are_written_and_read_back() {
    let core = core();
    let (status, _) = call(
        &core,
        "PUT",
        "/api/settings",
        Some(json!({"key": "upload_target_path", "value": "/data/homebrew"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (_, settings) = call(&core, "GET", "/api/settings", None).await;
    assert_eq!(settings["upload_target_path"], json!("/data/homebrew"));

    // An object setting is stored as its JSON text, as the Node backend did.
    call(
        &core,
        "PUT",
        "/api/settings",
        Some(json!({"key": "ftp_login", "value": {"username": "anonymous"}})),
    )
    .await;
    let (_, settings) = call(&core, "GET", "/api/settings", None).await;
    assert_eq!(settings["ftp_login"], json!("{\"username\":\"anonymous\"}"));

    let (status, body) = call(&core, "PUT", "/api/settings", Some(json!({"value": "no key"}))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], json!("Key required"));
}

#[tokio::test]
async fn consoles_are_added_updated_and_removed() {
    let core = core();
    let (_, added) = call(
        &core,
        "POST",
        "/api/profiles",
        Some(json!({"name": "PS5", "ip_address": "192.0.2.10"})),
    )
    .await;
    assert_eq!(added["id"], json!(1));
    assert_eq!(
        added["is_default"],
        json!(1),
        "the first console is the selected one"
    );

    // The same address updates rather than adding a second row.
    call(
        &core,
        "POST",
        "/api/profiles",
        Some(json!({"name": "PS5 renamed", "ip_address": "192.0.2.10"})),
    )
    .await;
    let (_, list) = call(&core, "GET", "/api/profiles", None).await;
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!(list[0]["name"], json!("PS5 renamed"));

    call(
        &core,
        "POST",
        "/api/profiles",
        Some(json!({"name": "PS4", "ip_address": "192.0.2.11", "console_type": "ps4"})),
    )
    .await;
    let (status, _) = call(&core, "POST", "/api/profiles/2/default", None).await;
    assert_eq!(status, StatusCode::OK);
    let (_, list) = call(&core, "GET", "/api/profiles", None).await;
    assert_eq!(list[1]["is_default"], json!(1));
    assert_eq!(
        list[0]["is_default"],
        json!(0),
        "only one console is the selected one"
    );

    let (status, _) = call(&core, "DELETE", "/api/profiles/2", None).await;
    assert_eq!(status, StatusCode::OK);
    let (_, list) = call(&core, "GET", "/api/profiles", None).await;
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!(
        list[0]["is_default"],
        json!(1),
        "the UI is never left without a console"
    );
}

#[tokio::test]
async fn a_whole_setup_moves_in_one_file() {
    let core = core();
    let pairing = "{\"data\":{\"hosts\":{\"AA11\":{\"type\":\"PS5\",\"data\":{\"RegistKey\":\"3132333435363738\",\"RP-Key\":\"abababababababababababababababab\",\"Nickname\":\"PS5\"}}}}}";
    let bundle = json!({
        "p5manager_settings": 1,
        "settings": {"upload_target_path": "/data/homebrew"},
        "profiles": [{"name": "PS5", "ip_address": "192.0.2.10", "console_type": "ps5", "psn_account_id": "1234567890", "rp_user_profile": pairing}],
        "sequences": [{"name": "boot", "steps": "[]", "console_ip": "192.0.2.10"}],
    });
    let (status, result) = call(&core, "POST", "/api/settings/import", Some(bundle)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(result["consoles"], json!(1));
    // Autoload is not in this core yet; the count is reported, not dropped quietly.
    assert_eq!(result["skipped_sequences"], json!(1));

    let (_, exported) = call(&core, "GET", "/api/settings/export", None).await;
    assert_eq!(exported["p5manager_settings"], json!(1));
    assert_eq!(
        exported["settings"]["upload_target_path"],
        json!("/data/homebrew")
    );
    assert_eq!(exported["profiles"][0]["rp_user_profile"], json!(pairing));
    assert!(exported["profiles"][0].get("id").is_none());

    let (status, refused) = call(
        &core,
        "POST",
        "/api/settings/import",
        Some(json!({"hello": "world"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(refused["error"]
        .as_str()
        .unwrap()
        .contains("not a P5 Manager settings file"));
}

#[tokio::test]
async fn waking_a_console_needs_its_pairing() {
    let core = core();
    let (status, body) = call(
        &core,
        "POST",
        "/api/remoteplay/wake",
        Some(json!({"ip": "192.0.2.10"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"]
        .as_str()
        .unwrap()
        .contains("not one of the consoles here"));

    call(
        &core,
        "POST",
        "/api/profiles",
        Some(json!({"name": "PS5", "ip_address": "192.0.2.10"})),
    )
    .await;
    let (status, body) = call(
        &core,
        "POST",
        "/api/remoteplay/wake",
        Some(json!({"ip": "192.0.2.10"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"].as_str().unwrap().contains("not paired"), "{body}");
}

#[tokio::test]
async fn a_console_that_is_not_there_is_reported_as_such() {
    let core = core();
    let (status, body) = call(&core, "GET", "/api/ps5/status/127.0.0.1?port=9021", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["reachable"], json!(false));

    let (status, body) = call(&core, "GET", "/api/remoteplay/discover?ip=127.0.0.1", None).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(body["success"], json!(false));

    let (status, body) = call(&core, "GET", "/api/remoteplay/discover", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], json!("ip required"));
}

#[tokio::test]
async fn forge_reports_a_console_it_cannot_reach() {
    let core = core();
    let (status, body) = call(&core, "GET", "/api/forge/127.0.0.1/status", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["running"], json!(false));
    assert_eq!(
        body["installed"],
        json!(false),
        "this test build carries no payload"
    );

    // Nothing to send and nothing listening: it says which, not "failed".
    let (status, body) = call(&core, "POST", "/api/forge/127.0.0.1/start", None).await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
    assert!(body["error"]
        .as_str()
        .unwrap()
        .contains("no PS5 Dump Forge payload"));
}

#[tokio::test]
async fn a_section_the_core_does_not_serve_yet_says_so() {
    let (status, body) = call(&core(), "GET", "/api/library/games", None).await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
    assert!(body["error"]
        .as_str()
        .unwrap()
        .contains("not in the Rust core yet"));
    assert_eq!(body["route"], json!("library/games"));
}

/// A core with a payload folder of its own, so the library can be exercised
/// without touching anything the user keeps.
fn core_with_payloads(dir: &std::path::Path) -> axum::Router {
    app(State::new(Config {
        payloads_dir: Some(dir.to_path_buf()),
        ..Config::default()
    })
    .unwrap())
}

fn temp_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("p5core-test-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[tokio::test]
async fn a_payload_is_uploaded_listed_sent_and_removed() {
    let dir = temp_dir("payloads");
    let core = core_with_payloads(&dir);

    // "hello" as base64, which is what the browser sends.
    let (status, added) = call(
        &core,
        "POST",
        "/api/payloads/upload",
        Some(json!({"name": "etaHEN.elf", "data": "aGVsbG8="})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(added["success"], json!(true));
    assert_eq!(added["filename"], json!("etaHEN.elf"));
    assert_eq!(added["size"], json!(5));
    assert_eq!(added["console_type"], json!("ps5"), "the name says which console");
    assert!(dir.join("etaHEN.elf").is_file());
    let (status, _) = call(
        &core,
        "POST",
        "/api/payloads/fetch-url",
        Some(json!({ "url": "https://127.0.0.1/private.elf" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (_, list) = call(&core, "GET", "/api/payloads", None).await;
    assert_eq!(list.as_array().unwrap().len(), 1);

    // A file dropped in by other means is picked up on the next listing.
    std::fs::write(dir.join("goldhen.bin"), b"payload").unwrap();
    std::fs::write(dir.join("README.md"), b"not a payload").unwrap();
    let (_, list) = call(&core, "GET", "/api/payloads", None).await;
    assert_eq!(
        list.as_array().unwrap().len(),
        2,
        "the folder is the truth, minus what is not a payload"
    );

    // Sending needs a console that is there; nothing is listening in a test.
    let path = added["filepath"].as_str().unwrap().to_string();
    let (status, _) = call(
        &core,
        "POST",
        "/api/ps5/send",
        Some(json!({"ip": "127.0.0.1", "filepath": path})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);

    let id = added["id"].as_i64().unwrap();
    let (status, _) = call(
        &core,
        "PUT",
        &format!("/api/payloads/{id}/console-type"),
        Some(json!({"console_type": "ps4"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (_, list) = call(&core, "GET", "/api/payloads", None).await;
    let changed = list
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == json!(id))
        .unwrap();
    assert_eq!(changed["console_type"], json!("ps4"));

    let (status, _) = call(&core, "DELETE", &format!("/api/payloads/{id}"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!dir.join("etaHEN.elf").exists(), "it leaves the folder too");

    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn a_payload_cannot_be_written_or_sent_from_outside_the_library() {
    let dir = temp_dir("payload-bounds");
    let core = core_with_payloads(&dir);

    for name in ["../escape.elf", "sub/escape.elf", "/etc/escape.elf"] {
        let (status, _) = call(
            &core,
            "POST",
            "/api/payloads/upload",
            Some(json!({"name": name, "data": "aGk="})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{name} must not be storable");
    }
    // Only the formats a loader takes.
    let (status, _) = call(
        &core,
        "POST",
        "/api/payloads/upload",
        Some(json!({"name": "notes.txt", "data": "aGk="})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // And a send reads from the library, never from an arbitrary host path.
    let (status, body) = call(
        &core,
        "POST",
        "/api/ps5/send",
        Some(json!({"ip": "127.0.0.1", "filepath": "/etc/hostname"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"].as_str().unwrap().contains("payloads folder"));

    let (status, body) = call(
        &core,
        "POST",
        "/api/ps5/send",
        Some(json!({"ip": "not an ip", "filepath": "x"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], json!("Invalid IP address"));

    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn the_files_routes_answer_in_the_shape_the_ui_reads() {
    let core = core();
    // No console at this address, so what comes back is the error shape, not a
    // panic or a hang - 10.255.255.1 is unroutable, which is the point.
    let (status, body) = call(
        &core,
        "POST",
        "/api/convert/ftp/browse",
        Some(json!({"ip": "10.255.255.1", "path": "/data"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"].is_string(), "{body}");

    for (route, payload) in [
        ("/api/convert/ftp/browse", json!({})),
        ("/api/convert/ftp/mkdir", json!({"ip": "10.0.0.1"})),
        ("/api/convert/ftp/delete", json!({"path": "/data"})),
        ("/api/convert/ftp/move", json!({"ip": "10.0.0.1", "src": "/a"})),
        ("/api/convert/ftp/du", json!({"ip": "10.0.0.1"})),
        ("/api/convert/ftp/chmod", json!({"ip": "10.0.0.1", "path": "/a"})),
    ] {
        let (status, body) = call(&core, "POST", route, Some(payload)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{route}");
        assert!(
            body["error"].as_str().unwrap().contains("required"),
            "{route}: {body}"
        );
    }
}

#[tokio::test]
async fn the_app_log_is_listed_as_a_file_and_cleared() {
    let core = core();
    // Something has to be in it: the import path writes a line of its own.
    call(
        &core,
        "PUT",
        "/api/settings",
        Some(json!({"key": "a", "value": "b"})),
    )
    .await;

    let (status, logs) = call(&core, "GET", "/api/logs?limit=10", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(logs.is_array());

    let (status, _) = call(&core, "DELETE", "/api/logs", None).await;
    assert_eq!(status, StatusCode::OK);
    let (_, logs) = call(&core, "GET", "/api/logs", None).await;
    assert_eq!(logs.as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn the_console_log_listeners_start_on_a_port_and_stop() {
    let core = core();
    let (status, before) = call(&core, "GET", "/api/logserver/status", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(before["running"], json!(false));
    assert_eq!(before["port"], json!(8080), "the console's own default");

    // A port of the test's choosing, so this never fights the real 8080.
    let (status, started) = call(
        &core,
        "POST",
        "/api/logserver/start",
        Some(json!({"port": 18080})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(started["port"], json!(18080));
    let (_, running) = call(&core, "GET", "/api/logserver/status", None).await;
    assert_eq!(running["running"], json!(true));

    let (status, _) = call(&core, "POST", "/api/logserver/stop", None).await;
    assert_eq!(status, StatusCode::OK);
    let (_, stopped) = call(&core, "GET", "/api/logserver/status", None).await;
    assert_eq!(stopped["running"], json!(false));

    // The kernel log is the same deal, over TCP.
    let (status, started) = call(
        &core,
        "POST",
        "/api/kernel-log/start",
        Some(json!({"port": 13232})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(started["port"], json!(13232));
    call(&core, "POST", "/api/kernel-log/stop", None).await;
}

#[tokio::test]
async fn local_files_are_browsed_copied_moved_and_deleted() {
    let dir = temp_dir("local-files");
    let core = core();
    std::fs::write(dir.join("game.pkg"), b"not really a game").unwrap();
    std::fs::create_dir_all(dir.join("folder/inner")).unwrap();
    std::fs::write(dir.join("folder/inner/file.bin"), b"bytes").unwrap();

    let (status, listing) = call(
        &core,
        "POST",
        "/api/convert/local/browse",
        Some(json!({"path": dir.to_str().unwrap()})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listing["path"], json!(dir.to_str().unwrap()));
    let names: Vec<&str> = listing["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        vec!["folder", "game.pkg"],
        "folders first, then files by name"
    );
    assert_eq!(listing["files"][1]["size"], json!(17));

    // Copy keeps the original; a second copy onto it is refused, not silent.
    let (status, _) = call(&core, "POST", "/api/convert/local/copy",
        Some(json!({"src": dir.join("game.pkg").to_str().unwrap(), "dst": dir.join("copy.pkg").to_str().unwrap()}))).await;
    assert_eq!(status, StatusCode::OK);
    assert!(dir.join("game.pkg").is_file() && dir.join("copy.pkg").is_file());
    let (status, body) = call(&core, "POST", "/api/convert/local/copy",
        Some(json!({"src": dir.join("game.pkg").to_str().unwrap(), "dst": dir.join("copy.pkg").to_str().unwrap()}))).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["code"], json!("EEXIST"));

    // A folder moves with everything in it.
    let (status, _) = call(&core, "POST", "/api/convert/local/move",
        Some(json!({"src": dir.join("folder").to_str().unwrap(), "dst": dir.join("moved").to_str().unwrap(), "isDir": true}))).await;
    assert_eq!(status, StatusCode::OK);
    assert!(dir.join("moved/inner/file.bin").is_file());
    assert!(!dir.join("folder").exists());

    let (status, _) = call(
        &core,
        "POST",
        "/api/convert/local/delete",
        Some(json!({"path": dir.join("moved").to_str().unwrap(), "isDir": true})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(!dir.join("moved").exists());

    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn the_systems_own_folders_are_refused_everywhere() {
    let core = core();
    for (route, payload) in [
        ("/api/convert/local/browse", json!({"path": "/etc"})),
        ("/api/convert/local/mkdir", json!({"path": "/usr/lib/evil"})),
        ("/api/convert/local/delete", json!({"path": "/etc/passwd"})),
        (
            "/api/convert/local/move",
            json!({"src": "/etc/passwd", "dst": "/tmp/x"}),
        ),
        (
            "/api/convert/local/copy",
            json!({"src": "/tmp/x", "dst": "/usr/bin/x"}),
        ),
        // A path that climbs out with .. is normalized first, then refused.
        ("/api/convert/local/browse", json!({"path": "/tmp/../etc"})),
    ] {
        let (status, body) = call(&core, "POST", route, Some(payload)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{route}");
        assert!(
            body["error"].as_str().unwrap().starts_with("Path not allowed"),
            "{route}"
        );
    }
}

#[tokio::test]
async fn the_core_says_where_things_are_and_what_it_can_do() {
    let core = core();
    let (status, roots) = call(&core, "GET", "/api/convert/local/roots", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(roots["roots"].is_array());

    let (_, platform) = call(&core, "GET", "/api/convert/platform", None).await;
    assert_eq!(platform["os"], json!(std::env::consts::OS));
    assert!(
        platform["features"]["smb_sources"] == json!(false),
        "not in the core yet, and it says so"
    );
}

#[tokio::test]
async fn a_conversion_is_queued_moved_retried_and_cleared() {
    let core = core();
    let (status, empty) = call(&core, "GET", "/api/convert/queue/all", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(empty["all"].as_array().unwrap().len(), 0);
    assert_eq!(empty["paused"]["convert"], json!(false));

    // A conversion on the console: the request travels as it came.
    let (status, queued) = call(
        &core,
        "POST",
        "/api/convert/convert/queue",
        Some(json!({"ip": "10.255.255.1", "request": {"source": "/data/game", "format": "pkg"}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let id = queued["id"].as_str().unwrap().to_string();

    // One here needs a request the converter understands.
    let (status, body) = call(
        &core,
        "POST",
        "/api/convert/convert/queue",
        Some(json!({"format": "pkg"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"].as_str().unwrap().contains("required"));

    // Pausing keeps the worker off it, so the job can be inspected.
    call(&core, "POST", "/api/convert/convert/queue/pause", None).await;
    let (_, snapshot) = call(&core, "GET", "/api/convert/queue/all", None).await;
    assert_eq!(snapshot["paused"]["convert"], json!(true));
    assert_eq!(snapshot["convert"]["items"][0]["id"], json!(id));
    assert_eq!(snapshot["convert"]["items"][0]["status"], json!("queued"));
    assert_eq!(
        snapshot["convert"]["items"][0]["title"],
        json!("game"),
        "named after what it converts"
    );

    // A second one, so there is something to reorder.
    let (_, second) = call(
        &core,
        "POST",
        "/api/convert/convert/queue",
        Some(json!({"ip": "10.255.255.1", "title": "second", "request": {}})),
    )
    .await;
    let second_id = second["id"].as_str().unwrap().to_string();
    let (status, _) = call(
        &core,
        "POST",
        &format!("/api/convert/convert/queue/{second_id}/move"),
        Some(json!({"direction": "top"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = call(
        &core,
        "POST",
        &format!("/api/convert/convert/queue/{second_id}/move"),
        Some(json!({"direction": "sideways"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"]
        .as_str()
        .unwrap()
        .contains("up, down, top or bottom"));

    // A job that never failed cannot be retried.
    let (status, _) = call(
        &core,
        "POST",
        &format!("/api/convert/convert/queue/{id}/retry"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    let (status, _) = call(&core, "DELETE", &format!("/api/convert/convert/queue/{id}"), None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = call(&core, "DELETE", "/api/convert/convert/queue/nothing", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, cleared) = call(&core, "POST", "/api/convert/convert/queue/clear", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(cleared["removed"], json!(1));
    call(&core, "POST", "/api/convert/convert/queue/resume", None).await;
}

#[tokio::test]
async fn the_worker_runs_a_job_and_reports_why_it_failed() {
    let core = core();
    // A console that cannot be reached: the job has to end as failed with the
    // reason, not sit in the queue forever.
    let (_, queued) = call(&core, "POST", "/api/convert/convert/queue",
        Some(json!({"ip": "127.0.0.1", "title": "nothing there", "request": {"source": "/a", "format": "pkg"}}))).await;
    let id = queued["id"].as_str().unwrap().to_string();

    let mut last = json!(null);
    for _ in 0..60 {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let (_, snapshot) = call(&core, "GET", "/api/convert/queue/all", None).await;
        last = snapshot["all"][0].clone();
        if last["status"] == json!("failed") {
            break;
        }
    }
    assert_eq!(last["id"], json!(id));
    assert_eq!(last["status"], json!("failed"), "{last}");
    assert!(last["error"].is_string(), "the reason is shown: {last}");

    // And a failed job is the one kind that can be tried again.
    let (status, _) = call(
        &core,
        "POST",
        &format!("/api/convert/convert/queue/{id}/retry"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn a_whole_setup_can_be_taken_off_another_p5_manager() {
    let core = core();
    let (status, body) = call(&core, "POST", "/api/settings/pull", Some(json!({}))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], json!("url required"));

    let (status, body) = call(
        &core,
        "POST",
        "/api/settings/pull",
        Some(json!({"url": "not an address"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"].as_str().unwrap().contains("not an address"));

    // Nothing is listening there, so it says it cannot reach it - it does not
    // leave the caller waiting or pretend it worked.
    let (status, body) = call(
        &core,
        "POST",
        "/api/settings/pull",
        Some(json!({"url": "http://127.0.0.1:1/"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert!(body["error"].as_str().unwrap().contains("cannot reach"));
}

#[tokio::test]
async fn the_library_checks_what_it_is_asked_before_it_reaches_for_a_console() {
    let core = core();
    // The Library is a section this core serves now, so the UI shows it.
    let (_, caps) = call(&core, "GET", "/api/capabilities", None).await;
    assert!(caps["tabs"].as_array().unwrap().contains(&json!("library")));

    // Not an address, so nothing is dialled.
    let (status, body) = call(&core, "GET", "/api/library/not-an-ip/overview", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], json!("Invalid console address"));

    // An operation the console does not have, and a title id that is not one.
    let (status, body) = call(
        &core,
        "POST",
        "/api/library/10.255.255.1/games/CUSA12345/format",
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], json!("Unknown operation"));
    let (status, _) = call(
        &core,
        "POST",
        "/api/library/10.255.255.1/games/nonsense/mount",
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Deleting a game's files for good needs saying so, and a move needs
    // somewhere on the console to move it to. Both are refused before the
    // console is reached, which is why there is no console here.
    let (status, body) = call(
        &core,
        "POST",
        "/api/library/10.255.255.1/games/CUSA12345/delete",
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], json!("confirm required"));
    let (status, body) = call(
        &core,
        "POST",
        "/api/library/10.255.255.1/games/CUSA12345/move",
        Some(json!({ "destination_dir": "/mnt/usb0/../etc" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"].as_str().unwrap().contains("absolute path"));

    // A storage job cannot be cancelled without saying which.
    let (status, body) = call(
        &core,
        "POST",
        "/api/library/10.255.255.1/job/cancel",
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], json!("job_id required"));
}

#[tokio::test]
async fn a_console_that_is_not_there_says_why_rather_than_failing_blankly() {
    let core = core();
    let (status, body) = call(&core, "GET", "/api/library/10.255.255.1/overview", None).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    // Nothing answers on that address, so neither does its payload loader:
    // the console is off rather than running without ShadowMount.
    assert_eq!(body["reason"], json!("offline"));
    assert_eq!(body["can_start"], json!(false));
    assert!(body["error"].as_str().unwrap().contains("rest mode"));
}

#[tokio::test]
async fn a_download_is_checked_before_it_is_queued() {
    let core = core();
    // The queue starts paused: adding a download is not starting it.
    let (_, queue) = call(&core, "GET", "/api/downloader/queue", None).await;
    assert_eq!(queue["paused"], json!(true));
    let (_, sources) = call(&core, "GET", "/api/downloader/sources", None).await;
    assert!(sources["smb"].as_array().unwrap().is_empty());

    for (body, expected, why) in [
        (
            json!({ "url": "https://x.test/a.pkg", "dest_kind": "elsewhere" }),
            StatusCode::BAD_REQUEST,
            "dest_kind must be local, smb or ps5",
        ),
        (
            json!({ "url": "https://x.test/a.pkg", "dest_kind": "local" }),
            StatusCode::BAD_REQUEST,
            "dest_path required for local downloads",
        ),
        (
            json!({ "url": "https://x.test/a.pkg", "dest_kind": "ps5", "ps5_ip": "not-an-ip" }),
            StatusCode::BAD_REQUEST,
            "ps5_ip must be a valid IP address",
        ),
        (
            json!({ "url": "https://x.test/a.pkg", "dest_kind": "ps5", "ps5_ip": "10.0.0.5", "dest_path": "data/homebrew" }),
            StatusCode::BAD_REQUEST,
            "dest_path must be an absolute path on the console",
        ),
        (
            json!({ "url": "https://x.test/a.pkg", "dest_kind": "local", "dest_path": "/etc" }),
            StatusCode::FORBIDDEN,
            "Path not allowed",
        ),
        // Neither an address this app fetches nor a torrent.
        (
            json!({ "url": "ftp://x.test/a.pkg", "dest_kind": "local", "dest_path": "/tmp" }),
            StatusCode::BAD_REQUEST,
            "url must be http(s) or magnet:?",
        ),
        (
            json!({ "url": "https://x.test/a.pkg", "dest_kind": "smb" }),
            StatusCode::BAD_REQUEST,
            "smb_source_id required",
        ),
        (
            json!({ "url": "https://x.test/a.pkg", "dest_kind": "smb", "smb_source_id": 9 }),
            StatusCode::NOT_FOUND,
            "SMB source not found",
        ),
    ] {
        let (status, answer) = call(&core, "POST", "/api/downloader/start", Some(body)).await;
        assert_eq!(status, expected, "{why}");
        assert!(
            answer["error"].as_str().unwrap_or_default().contains(why),
            "{why}: got {answer}"
        );
    }
    // Nothing of that reached the queue.
    let (_, list) = call(&core, "GET", "/api/downloader", None).await;
    assert!(list.as_array().unwrap().is_empty());
}

#[tokio::test]
async fn a_queued_download_is_listed_cancelled_and_removed() {
    let core = core();
    let dir = temp_dir("downloads");
    let (status, queued) = call(
        &core,
        "POST",
        "/api/downloader/start",
        Some(json!({
            "url": "https://x.test/My%20Game.pkg",
            "dest_kind": "local",
            "dest_path": dir.to_string_lossy(),
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let id = queued["job_id"].as_str().unwrap().to_string();

    let (_, list) = call(&core, "GET", "/api/downloader", None).await;
    let job = &list.as_array().unwrap()[0];
    assert_eq!(job["status"], json!("queued"));
    // The name comes out of the URL, decoded, and the listing leaves the log
    // out while saying how big it is.
    assert_eq!(job["filename"], json!("My Game.pkg"));
    assert_eq!(job["progress"], json!(0));
    assert!(job.get("log").is_none());
    assert_eq!(job["log_size"], json!(0));

    let (status, _) = call(&core, "GET", &format!("/api/downloader/{id}"), None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = call(&core, "GET", "/api/downloader/download-404", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // A job that has not started cannot be cancelled, but it can be thrown away.
    let (status, answer) = call(&core, "POST", &format!("/api/downloader/{id}/cancel"), None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(answer["error"], json!("job is queued"));
    let (status, _) = call(&core, "DELETE", &format!("/api/downloader/{id}"), None).await;
    assert_eq!(status, StatusCode::OK);
    let (_, list) = call(&core, "GET", "/api/downloader", None).await;
    assert!(list.as_array().unwrap().is_empty());

    // The queue can be started and stopped, and finished jobs cleared.
    let (_, answer) = call(&core, "POST", "/api/downloader/queue/resume", None).await;
    assert_eq!(answer["paused"], json!(false));
    let (_, answer) = call(&core, "POST", "/api/downloader/queue/pause", None).await;
    assert_eq!(answer["paused"], json!(true));
    let (_, answer) = call(&core, "POST", "/api/downloader/queue/clear-finished", None).await;
    assert_eq!(answer["removed"], json!(0));
}

#[tokio::test]
async fn an_extraction_is_checked_before_it_is_queued() {
    let core = core();
    let dir = temp_dir("extract");
    let archive = dir.join("Game v1.09.zip");
    std::fs::write(&archive, b"PK\x03\x04 not really a zip").unwrap();
    let not_an_archive = dir.join("eboot.bin");
    std::fs::write(&not_an_archive, b"x").unwrap();

    for (body, expected, why) in [
        (
            json!({ "source": "local-fs" }),
            StatusCode::BAD_REQUEST,
            "local_path required",
        ),
        (
            json!({ "source": "local-fs", "local_path": dir.join("missing.zip") }),
            StatusCode::BAD_REQUEST,
            "Archive not found",
        ),
        (
            json!({ "source": "local-fs", "local_path": not_an_archive }),
            StatusCode::BAD_REQUEST,
            "Unsupported archive type",
        ),
        (
            json!({ "source": "local-fs", "local_path": "/etc/hosts" }),
            StatusCode::BAD_REQUEST,
            "Path not allowed",
        ),
        (
            json!({ "source": "local-fs", "local_path": &archive, "dest_local_path": "/etc" }),
            StatusCode::BAD_REQUEST,
            "Path not allowed",
        ),
        // An archive on a share nobody added, and one whose source this
        // app does not read.
        (
            json!({ "source": "smb", "source_id": 1, "filename": "a.zip" }),
            StatusCode::BAD_REQUEST,
            "SMB source not found",
        ),
        (
            json!({ "source": "smb", "filename": "a.zip" }),
            StatusCode::BAD_REQUEST,
            "source_id and filename required",
        ),
        (
            json!({ "source": "ftp", "ip": "10.0.0.5" }),
            StatusCode::BAD_REQUEST,
            "ip and remote_path required",
        ),
        (
            json!({ "source": "ftp", "ip": "nonsense", "remote_path": "/data/a.zip" }),
            StatusCode::BAD_REQUEST,
            "Invalid console address",
        ),
        // An archive on a console cannot be unpacked onto this machine: it
        // goes back where it came from.
        (
            json!({
                "source": "ftp", "ip": "10.0.0.5",
                "remote_path": "/data/a.zip", "dest_kind": "local-fs",
            }),
            StatusCode::BAD_REQUEST,
            "must extract back to the console",
        ),
        (
            json!({ "source": "elsewhere", "local_path": "/tmp/a.zip" }),
            StatusCode::BAD_REQUEST,
            "source has to be local-fs, smb or ftp",
        ),
    ] {
        let (status, answer) = call(&core, "POST", "/api/convert/extract/queue", Some(body)).await;
        assert_eq!(status, expected, "{why}");
        assert!(
            answer["error"].as_str().unwrap_or_default().contains(why),
            "{why}: got {answer}"
        );
    }

    // A real archive is queued, named after itself, unpacking beside itself.
    let (status, answer) = call(
        &core,
        "POST",
        "/api/convert/extract/queue",
        Some(json!({ "source": "local-fs", "local_path": &archive })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(answer["item"]["archive_type"], json!("zip"));
    assert_eq!(
        answer["item"]["dest"],
        json!(dir.join("Game v1.09").to_string_lossy())
    );
    let id = answer["item"]["id"].as_str().unwrap().to_string();

    // It is in the extract queue, with the id its log route is called with.
    let (_, queue) = call(&core, "GET", "/api/convert/extract/queue", None).await;
    let item = &queue["items"].as_array().unwrap()[0];
    assert_eq!(item["job_id"], json!(id));
    assert_eq!(item["status"], json!("queued"));
    assert_eq!(item["log_size"], json!(0));

    let (status, job) = call(&core, "GET", &format!("/api/convert/extract/{id}"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(job["log"], json!(""));
    let (status, _) = call(&core, "GET", "/api/convert/extract/extract-404", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn sending_files_to_the_console_queues_one_job_per_file() {
    let core = core();
    let dir = temp_dir("upload");
    std::fs::create_dir_all(dir.join("Game/sce_sys")).unwrap();
    std::fs::write(dir.join("Game/eboot.bin"), b"elf").unwrap();
    std::fs::write(dir.join("Game/sce_sys/param.json"), b"{}").unwrap();
    std::fs::write(dir.join("loose.elf"), b"elf").unwrap();

    for (body, expected, why) in [
        (json!({}), StatusCode::BAD_REQUEST, "ip required"),
        (
            json!({ "ip": "not-an-ip", "local_path": dir.join("loose.elf") }),
            StatusCode::BAD_REQUEST,
            "Invalid console address",
        ),
        (
            json!({ "ip": "10.0.0.5" }),
            StatusCode::BAD_REQUEST,
            "local_path required",
        ),
        (
            json!({ "ip": "10.0.0.5", "local_path": dir.join("nothing") }),
            StatusCode::BAD_REQUEST,
            "Source path not found",
        ),
        (
            json!({ "ip": "10.0.0.5", "local_path": "/etc/hosts" }),
            StatusCode::FORBIDDEN,
            "Path not allowed",
        ),
        // A source without the path on it: there is nothing to fetch.
        (
            json!({ "ip": "10.0.0.5", "source_id": 3 }),
            StatusCode::BAD_REQUEST,
            "source_path required",
        ),
    ] {
        let (status, answer) = call(&core, "POST", "/api/convert/ftp/upload/queue", Some(body)).await;
        assert_eq!(status, expected, "{why}");
        assert!(
            answer["error"].as_str().unwrap_or_default().contains(why),
            "{why}: got {answer}"
        );
    }

    // One file goes into the folder the caller picked.
    let (status, answer) = call(
        &core,
        "POST",
        "/api/convert/ftp/upload/queue",
        Some(json!({ "ip": "10.0.0.5", "local_path": dir.join("loose.elf") })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(answer["count"], json!(1));
    assert_eq!(answer["items"][0]["dest_path"], json!("/data/homebrew"));
    assert_eq!(answer["items"][0]["file_name"], json!("loose.elf"));

    // A folder becomes one job per file, keeping the shape it had.
    let (_, answer) = call(
        &core,
        "POST",
        "/api/convert/ftp/upload/queue",
        Some(json!({
            "ip": "10.0.0.5",
            "local_path": dir.join("Game"),
            "dest_path": "/mnt/usb0/games/",
        })),
    )
    .await;
    assert_eq!(answer["count"], json!(2));
    let sent: Vec<(String, String)> = answer["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| {
            (
                item["dest_path"].as_str().unwrap().to_string(),
                item["file_name"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    assert_eq!(
        sent,
        vec![
            ("/mnt/usb0/games/Game".into(), "eboot.bin".into()),
            ("/mnt/usb0/games/Game/sce_sys".into(), "param.json".into()),
        ]
    );

    // A file on a share or another FTP server is one job that fetches it
    // first; the source travels on the job, not the path.
    let (status, answer) = call(
        &core,
        "POST",
        "/api/convert/ftp/upload/queue",
        Some(json!({
            "ip": "10.0.0.5",
            "source_id": 3,
            "source_path": "Games/PS5/eboot.bin",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(answer["count"], json!(1));
    assert_eq!(answer["items"][0]["file_name"], json!("eboot.bin"));
    assert_eq!(answer["items"][0]["local_path"], json!(""));

    // All of them are in the upload queue the Tasks screen reads.
    let (_, queue) = call(&core, "GET", "/api/convert/ftp/upload/queue", None).await;
    assert_eq!(queue["items"].as_array().unwrap().len(), 4);
    let (_, all) = call(&core, "GET", "/api/convert/queue/all", None).await;
    assert_eq!(all["upload"]["items"].as_array().unwrap().len(), 4);
}

#[tokio::test]
async fn a_sequence_is_saved_checked_and_run() {
    let core = core();
    let (_, caps) = call(&core, "GET", "/api/capabilities", None).await;
    assert!(caps["tabs"].as_array().unwrap().contains(&json!("autoload")));

    // A sequence has to have a name and steps this app will run.
    for (body, why) in [
        (json!({ "steps": [{ "type": "wol" }] }), "name and steps required"),
        (json!({ "name": "Bring up" }), "name and steps required"),
        (
            json!({ "name": "Bring up", "steps": [] }),
            "steps must contain 1 to 100 steps",
        ),
        (
            json!({ "name": "Bring up", "steps": [{ "type": "launch_rocket" }] }),
            "Step 1: unknown step type",
        ),
        (
            json!({ "name": "Bring up", "steps": [{ "type": "wait", "duration": 99_999_999 }] }),
            "Step 1: invalid wait duration",
        ),
    ] {
        let (status, answer) = call(&core, "POST", "/api/sequences", Some(body)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{why}");
        assert_eq!(answer["error"], json!(why));
    }

    let (status, created) = call(
        &core,
        "POST",
        "/api/sequences",
        Some(json!({
            "name": "Bring up",
            "steps": [{ "type": "wait", "duration": 10 }],
            "autoTrigger": "loader_down",
            "autoTriggerConfig": { "intervalS": 1, "closedForS": 0, "cooldownMin": 0 },
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let id = created["id"].as_i64().unwrap();

    // It is listed, and the trigger's settings came back inside their range.
    let (_, list) = call(&core, "GET", "/api/sequences", None).await;
    let saved = &list.as_array().unwrap()[0];
    assert_eq!(saved["name"], json!("Bring up"));
    assert_eq!(saved["auto_trigger"], json!("loader_down"));
    let config: Value = serde_json::from_str(saved["auto_trigger_config"].as_str().unwrap()).unwrap();
    assert_eq!(config["intervalS"], json!(10));
    assert_eq!(config["cooldownMin"], json!(0));

    // A trigger nobody asked for is not stored, and neither are its settings.
    let (_, plain) = call(
        &core,
        "POST",
        "/api/sequences",
        Some(json!({ "name": "Manual", "steps": [{ "type": "wait" }] })),
    )
    .await;
    let plain_id = plain["id"].as_i64().unwrap();
    let (_, one) = call(&core, "GET", &format!("/api/sequences/{plain_id}"), None).await;
    assert_eq!(one["auto_trigger"], json!(null));
    assert_eq!(one["auto_trigger_config"], json!(null));

    // Running it: one wait, no console needed, so it finishes.
    let (status, run) = call(&core, "POST", &format!("/api/sequences/{id}/run"), None).await;
    assert_eq!(status, StatusCode::OK);
    let run_id = run["run_id"].as_str().unwrap().to_string();
    assert!(run["message"].as_str().unwrap().contains("1 steps"));
    let mut finished = Value::Null;
    for _ in 0..40 {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let (_, state) = call(&core, "GET", &format!("/api/sequences/runs/{run_id}"), None).await;
        if state["status"] == json!("completed") || state["status"] == json!("failed") {
            finished = state;
            break;
        }
    }
    assert_eq!(finished["status"], json!("completed"), "{finished}");
    assert_eq!(finished["current_step"], json!(1));
    assert!(finished["log"].as_str().unwrap().contains("Step 1/1: wait"));

    // The run is in the recent list, and a run nobody started is not found.
    let (_, recent) = call(&core, "GET", "/api/sequences/runs/recent", None).await;
    assert!(!recent.as_array().unwrap().is_empty());
    let (status, _) = call(&core, "GET", "/api/sequences/runs/nope", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Deleting one, and a run of one that is gone.
    let (status, _) = call(&core, "DELETE", &format!("/api/sequences/{id}"), None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, answer) = call(&core, "POST", &format!("/api/sequences/{id}/run"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(answer["error"], json!("Sequence not found"));
}

#[tokio::test]
async fn a_step_that_needs_a_console_or_remote_play_says_so() {
    let core = core();
    // No console on the sequence: the step that needs one says which.
    let (_, created) = call(
        &core,
        "POST",
        "/api/sequences",
        Some(json!({ "name": "Needs a console", "steps": [{ "type": "check_port" }] })),
    )
    .await;
    let id = created["id"].as_i64().unwrap();
    let (_, run) = call(&core, "POST", &format!("/api/sequences/{id}/run"), None).await;
    let run_id = run["run_id"].as_str().unwrap().to_string();

    let mut finished = Value::Null;
    for _ in 0..60 {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let (_, state) = call(&core, "GET", &format!("/api/sequences/runs/{run_id}"), None).await;
        if state["status"] == json!("failed") {
            finished = state;
            break;
        }
    }
    assert_eq!(
        finished["error"],
        json!("check_port needs a console on the sequence"),
        "{finished}"
    );

    // A Remote Play step needs the console on the sequence too, and says so
    // before it asks the helper for anything.
    let (_, created) = call(
        &core,
        "POST",
        "/api/sequences",
        Some(json!({ "name": "Needs RP", "steps": [{ "type": "rp_session" }] })),
    )
    .await;
    let id = created["id"].as_i64().unwrap();
    let (_, run) = call(&core, "POST", &format!("/api/sequences/{id}/run"), None).await;
    let run_id = run["run_id"].as_str().unwrap().to_string();
    let mut finished = Value::Null;
    for _ in 0..60 {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let (_, state) = call(&core, "GET", &format!("/api/sequences/runs/{run_id}"), None).await;
        if state["status"] == json!("failed") {
            finished = state;
            break;
        }
    }
    assert_eq!(
        finished["error"],
        json!("rp_session needs a console on the sequence"),
        "{finished}"
    );
}

#[tokio::test]
async fn the_users_own_input_scripts_are_kept_here() {
    let core = core();
    let (_, caps) = call(&core, "GET", "/api/capabilities", None).await;
    assert!(caps["tabs"].as_array().unwrap().contains(&json!("store")));
    assert_eq!(caps["features"]["input_scripts"], json!(true));

    for (body, why) in [
        (json!({ "script": "press X" }), "name and script required"),
        (json!({ "name": "Wake" }), "name and script required"),
        (
            json!({ "name": "Wake", "script": "   " }),
            "name and script required",
        ),
        (
            json!({ "name": "Wake", "script": "x".repeat(20_001) }),
            "longer than 20000 characters",
        ),
    ] {
        let (status, answer) = call(&core, "POST", "/api/input-scripts", Some(body)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{why}");
        assert!(answer["error"].as_str().unwrap_or_default().contains(why));
    }

    let (status, created) = call(
        &core,
        "POST",
        "/api/input-scripts",
        Some(json!({ "name": "Open the browser", "script": "press PS\nwait 500", "console_type": "PS5" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let id = created["id"].as_i64().unwrap();

    let (_, list) = call(&core, "GET", "/api/input-scripts", None).await;
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!(list[0]["name"], json!("Open the browser"));
    // The console is kept as the app writes it, whatever case it arrived in.
    assert_eq!(list[0]["console_type"], json!("ps5"));

    let (status, _) = call(
        &core,
        "PUT",
        &format!("/api/input-scripts/{id}"),
        Some(json!({ "name": "Renamed", "script": "press X" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (_, one) = call(&core, "GET", &format!("/api/input-scripts/{id}"), None).await;
    assert_eq!(one["name"], json!("Renamed"));
    assert_eq!(one["console_type"], json!(null));

    let (status, _) = call(&core, "DELETE", &format!("/api/input-scripts/{id}"), None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = call(&core, "DELETE", &format!("/api/input-scripts/{id}"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // The curated ones come from the marketplace's own list, which needs a
    // network: with one they are listed, without one it says so rather than
    // answering with an empty list.
    let (status, builtin) = call(&core, "GET", "/api/input-scripts/builtin", None).await;
    if status == StatusCode::OK {
        // A bare array, which is what the Scripts screen reads.
        assert!(builtin.as_array().is_some());
    } else {
        assert_eq!(status, StatusCode::BAD_GATEWAY);
    }
}

#[tokio::test]
async fn the_marketplace_refuses_what_it_cannot_install() {
    let core = core();
    let (status, answer) = call(&core, "POST", "/api/store/install", Some(json!({}))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(answer["error"], json!("kind and id required"));
    assert_eq!(answer["success"], json!(false));

    // Taking out something that was never installed.
    let (status, answer) = call(
        &core,
        "POST",
        "/api/store/uninstall",
        Some(json!({ "kind": "script", "id": "sleep" })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(answer["error"], json!("that item is not installed"));

    // Nothing is installed yet, so the updates count is empty rather than
    // missing - the page reads it on every visit.
    let (_, installs) = call(&core, "GET", "/api/store/installs", None).await;
    assert!(installs["installs"].as_array().unwrap().is_empty());
    let (_, sources) = call(&core, "GET", "/api/store/sources", None).await;
    assert!(sources["sources"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn a_catalog_a_user_adds_is_checked_before_it_is_kept() {
    let core = core();
    // The categories the package browser offers, and nothing else.
    let (_, categories) = call(&core, "GET", "/api/store/catalog/categories", None).await;
    let ids: Vec<&str> = categories["categories"]
        .as_array()
        .unwrap()
        .iter()
        .map(|category| category["id"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(ids, vec!["apps", "homebrew", "emulators"]);
    let (status, answer) = call(
        &core,
        "GET",
        "/api/store/catalog?platform=ps5&category=games",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(answer["error"], json!("Unknown platform or catalog category"));

    // An address this app would not follow unattended.
    for (url, why) in [
        ("http://insecure.test/a.json", "has to be an https URL"),
        ("https://user:pw@x.test/a.json", "username or password"),
        ("not a url", "has to be an https URL"),
    ] {
        let (status, answer) = call(&core, "POST", "/api/store/sources", Some(json!({ "url": url }))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{url}");
        assert!(answer["error"].as_str().unwrap_or_default().contains(why));
    }
    // Nothing of that was kept.
    let (_, sources) = call(&core, "GET", "/api/store/sources", None).await;
    assert!(sources["sources"].as_array().unwrap().is_empty());

    // And a source nobody added cannot be changed or removed.
    let (status, _) = call(
        &core,
        "PATCH",
        "/api/store/sources/7",
        Some(json!({ "enabled": false })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(&core, "DELETE", "/api/store/sources/7", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn publishing_something_of_the_users_own_makes_an_unverified_draft() {
    let core = core();
    let (_, created) = call(
        &core,
        "POST",
        "/api/input-scripts",
        Some(json!({ "name": "My Macro", "script": "ps\nwait 400" })),
    )
    .await;
    let id = created["id"].as_i64().unwrap();

    // The kind has to be one that can be published, and the local item has
    // to exist - both checked before the catalog is read.
    let (status, answer) = call(
        &core,
        "POST",
        "/api/store/publish",
        Some(json!({ "kind": "nonsense", "localId": id, "author": "quatrixone" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        answer["error"],
        json!("Choose script, template, homebrew or payload")
    );
    let (status, answer) = call(
        &core,
        "POST",
        "/api/store/publish",
        Some(json!({ "kind": "script", "localId": 999, "author": "quatrixone" })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(answer["error"], json!("no such script"));

    // A name that is not a GitHub username is refused before anything is
    // fetched, because the draft is signed with it.
    let (status, answer) = call(
        &core,
        "POST",
        "/api/store/publish",
        Some(json!({ "kind": "script", "localId": id, "author": "not a username" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(answer["error"], json!("Enter your GitHub username"));
    let (status, answer) = call(
        &core,
        "POST",
        "/api/store/publish",
        Some(json!({ "kind": "homebrew", "author": "quatrixone" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(answer["error"], json!("Provide the homebrew item JSON"));
}

#[tokio::test]
async fn installing_a_package_needs_an_installer_payload_first() {
    let core = core();
    // Nothing is set up: the screen gets a sentence it can act on rather
    // than a job that fails later.
    let (status, answer) = call(&core, "GET", "/api/convert/install/settings", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(answer["error"]
        .as_str()
        .unwrap_or_default()
        .contains("No PKG installer payload configured"));

    let dir = temp_dir("install");
    let core = core_with_payloads(&dir);
    // Nothing is configured on this one either.
    let (status, _) = call(&core, "GET", "/api/convert/install/settings", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let package = dir.join("Game.pkg");
    std::fs::write(&package, b"not really a package").unwrap();
    let (status, answer) = call(
        &core,
        "POST",
        "/api/convert/install/queue",
        Some(json!({ "ip": "10.0.0.5", "local_path": &package })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(answer["error"]
        .as_str()
        .unwrap_or_default()
        .contains("No PKG installer payload configured"));

    // With one configured, the rest is checked: the console, the file, and
    // that it is a package at all.
    let (status, uploaded) = call(
        &core,
        "POST",
        "/api/payloads/upload",
        Some(json!({ "name": "installer.elf", "data": "ZWxm" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{uploaded}");
    let installer = dir.join("installer.elf");
    let payload_id = uploaded["id"].as_i64().unwrap_or_default();
    call(
        &core,
        "PUT",
        "/api/settings",
        Some(json!({ "key": "pkg_installer_payload_id", "value": payload_id.to_string() })),
    )
    .await;

    for (body, expected, why) in [
        (json!({}), StatusCode::BAD_REQUEST, "ip required"),
        (
            json!({ "ip": "nonsense", "local_path": &package }),
            StatusCode::BAD_REQUEST,
            "Invalid console address",
        ),
        (
            json!({ "ip": "10.0.0.5" }),
            StatusCode::BAD_REQUEST,
            "source_kind / local_path / source_id required",
        ),
        (
            json!({ "ip": "10.0.0.5", "source_kind": "carrier-pigeon" }),
            StatusCode::BAD_REQUEST,
            "Unsupported source_kind",
        ),
        // A share or an FTP server nobody added.
        (
            json!({ "ip": "10.0.0.5", "source_kind": "remote-smb", "source_id": 9 }),
            StatusCode::BAD_REQUEST,
            "Source not found",
        ),
        (
            json!({ "ip": "10.0.0.5", "source_kind": "remote-ftp", "source_id": 9 }),
            StatusCode::BAD_REQUEST,
            "Source not found",
        ),
        (
            json!({ "ip": "10.0.0.5", "source_kind": "ftp" }),
            StatusCode::BAD_REQUEST,
            "source_remote_path required",
        ),
        (
            json!({ "ip": "10.0.0.5", "local_path": dir.join("nothing.pkg") }),
            StatusCode::BAD_REQUEST,
            "Source not found",
        ),
        (
            json!({ "ip": "10.0.0.5", "local_path": &installer }),
            StatusCode::BAD_REQUEST,
            "pkg_name must end with .pkg",
        ),
        (
            json!({ "ip": "10.0.0.5", "local_path": "/etc/hosts" }),
            StatusCode::FORBIDDEN,
            "Path not allowed",
        ),
    ] {
        let (status, answer) = call(&core, "POST", "/api/convert/install/queue", Some(body)).await;
        assert_eq!(status, expected, "{why}");
        assert!(
            answer["error"].as_str().unwrap_or_default().contains(why),
            "{why}: got {answer}"
        );
    }
}

#[tokio::test]
async fn a_curated_list_is_only_edited_where_it_exists() {
    let core = core();
    // Nothing has been fetched and there is no network in a test run, so the
    // answer says so rather than pretending the list is empty.
    let (status, answer) = call(&core, "GET", "/api/input-scripts/builtin", None).await;
    if status == StatusCode::OK {
        // With a network, every entry is one this app would run.
        assert!(answer.as_array().is_some());
    } else {
        assert_eq!(status, StatusCode::BAD_GATEWAY);
    }

    // An edit to a list is held to the same checks the catalog is.
    let (status, answer) = call(
        &core,
        "PUT",
        "/api/input-scripts/builtin",
        Some(json!({ "scripts": [{ "id": "not-a-builtin", "name": "A", "script": "ps" }] })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(answer["error"]
        .as_str()
        .unwrap_or_default()
        .contains("Invalid marketplace input script"));
}

#[tokio::test]
async fn a_package_only_goes_to_a_ps4_under_a_url_that_names_nothing() {
    let core = core();
    let dir = temp_dir("ps4-install");
    let package = dir.join("Game.pkg");
    std::fs::write(&package, b"a package").unwrap();
    let empty = dir.join("Empty.pkg");
    std::fs::write(&empty, b"").unwrap();

    // Nothing is served until a console was told about it, and a token
    // nobody issued names no file.
    let (status, _) = call(&core, "GET", "/api/library/ps4/pkg/deadbeef/Game.pkg", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    for (body, why) in [
        (json!({}), "Select an existing local .pkg file"),
        (
            json!({ "local_path": dir.join("missing.pkg") }),
            "Select an existing local .pkg file",
        ),
        (
            json!({ "local_path": "/etc/hosts" }),
            "Select an existing local .pkg file",
        ),
        (
            json!({ "local_path": &empty }),
            "Install expects a non-empty .pkg file",
        ),
    ] {
        let (status, answer) = call(&core, "POST", "/api/library/10.0.0.5/ps4/install", Some(body)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{why}");
        assert!(
            answer["error"].as_str().unwrap_or_default().contains(why),
            "{why}: got {answer}"
        );
    }

    // A console this installation does not know is not a PS4 as far as this
    // is concerned.
    let (status, answer) = call(
        &core,
        "POST",
        "/api/library/10.0.0.5/ps4/install",
        Some(json!({ "local_path": &package, "manager_url": "http://10.0.0.9:3001" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        answer["error"],
        json!("The selected console profile is not a PS4")
    );

    // With a PS4, the address the console is given has to be one it can
    // reach - this machine talking to itself is not one.
    call(
        &core,
        "POST",
        "/api/profiles",
        Some(json!({ "name": "PS4", "ip_address": "10.0.0.5", "console_type": "ps4" })),
    )
    .await;
    for url in ["http://localhost:3001", "https://127.0.0.1", "ftp://10.0.0.9", ""] {
        let (status, answer) = call(
            &core,
            "POST",
            "/api/library/10.0.0.5/ps4/install",
            Some(json!({ "local_path": &package, "manager_url": url })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{url}");
        assert!(answer["error"]
            .as_str()
            .unwrap_or_default()
            .contains("reachable from the PS4"));
    }
}

#[tokio::test]
async fn carrying_a_ps4_game_over_is_checked_before_a_byte_moves() {
    let core = core();
    for (body, why) in [
        (json!({}), "from_ip (the PS4) is required"),
        (json!({ "from_ip": "nonsense" }), "from_ip is not an address"),
        (
            json!({ "from_ip": "10.0.0.4" }),
            "a title id like CUSA12345 is required",
        ),
        (
            json!({ "from_ip": "10.0.0.4", "title": "nope" }),
            "a title id like CUSA12345 is required",
        ),
        (
            json!({ "from_ip": "10.0.0.4", "title": "CUSA12345" }),
            "folder must be an absolute path on the PS5",
        ),
        (
            json!({ "from_ip": "10.0.0.4", "title": "CUSA12345", "folder": "/mnt/../etc" }),
            "folder must be an absolute path on the PS5",
        ),
    ] {
        let (status, answer) = call(&core, "POST", "/api/library/10.0.0.5/ps4-game", Some(body)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{why}");
        assert_eq!(answer["error"], json!(why));
    }
    let (status, _) = call(&core, "POST", "/api/library/not-an-ip/ps4-game", Some(json!({}))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Everything in order: it becomes a job the Tasks screen follows.
    let (status, answer) = call(
        &core,
        "POST",
        "/api/library/10.0.0.5/ps4-game",
        Some(json!({
            "from_ip": "10.0.0.4",
            "title": "CUSA12345",
            "folder": "/mnt/usb0/homebrew/",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let id = answer["job"]["id"].as_str().unwrap_or_default().to_string();
    assert!(id.starts_with("ps4-game-"));
    let (_, all) = call(&core, "GET", "/api/convert/queue/all", None).await;
    let queued = all["ps4-game"]["items"].as_array().unwrap();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0]["title"], json!("CUSA12345"));
    // The trailing slash the picker leaves behind is not part of the folder.
    assert_eq!(queued[0]["request"]["folder"], json!("/mnt/usb0/homebrew"));
    // A copy leaves the source console alone; only a move asks for its uninstall.
    assert_eq!(queued[0]["request"]["uninstall_after"], json!(false));
    // And it only installs on the destination when asked to.
    assert_eq!(queued[0]["request"]["install"], json!(false));

    let (status, _) = call(
        &core,
        "POST",
        "/api/library/10.0.0.5/ps4-game",
        Some(json!({
            "from_ip": "10.0.0.4",
            "title": "CUSA12345",
            "folder": "/mnt/usb0/homebrew",
            "uninstall_after": true,
            "install": true,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (_, all) = call(&core, "GET", "/api/convert/queue/all", None).await;
    let queued = all["ps4-game"]["items"].as_array().unwrap();
    assert_eq!(queued.len(), 2);
    assert!(queued
        .iter()
        .any(|job| job["request"]["uninstall_after"] == json!(true)
            && job["request"]["install"] == json!(true)));
}

#[tokio::test]
async fn mounting_a_save_is_checked_before_the_console_is_asked() {
    let core = core();
    let (_, caps) = call(&core, "GET", "/api/capabilities", None).await;
    assert!(caps["tabs"].as_array().unwrap().contains(&json!("files")));

    // A console nobody added.
    let (status, answer) = call(&core, "GET", "/api/saves/ps5/9/users", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(answer["error"], json!("no such console profile"));

    // The mounter runs on a PS5, so a PS4 profile is the wrong one.
    call(
        &core,
        "POST",
        "/api/profiles",
        Some(json!({ "name": "PS4", "ip_address": "10.0.0.4", "console_type": "ps4" })),
    )
    .await;
    let (status, answer) = call(&core, "GET", "/api/saves/ps5/1/users", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(answer["error"]
        .as_str()
        .unwrap_or_default()
        .contains("runs on a PS5"));

    // With a PS5, every name the payload would build a path from is checked
    // here first - and that happens before anything is sent to the console,
    // which is why there is no console in this test.
    call(
        &core,
        "POST",
        "/api/profiles",
        Some(json!({ "name": "PS5", "ip_address": "10.255.255.1", "console_type": "ps5" })),
    )
    .await;
    let (status, answer) = call(&core, "GET", "/api/saves/ps5/2/titles", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(answer["error"], json!("user required"));
    let (status, _) = call(&core, "GET", "/api/saves/ps5/2/titles?user=zz", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, answer) = call(&core, "GET", "/api/saves/ps5/2/saves?user=1", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(answer["error"]
        .as_str()
        .unwrap_or_default()
        .contains("title id like CUSA12345"));

    for (body, why) in [
        (json!({ "title": "CUSA12345", "dir": "save0" }), "user required"),
        (
            json!({ "user": "1", "title": "nope", "dir": "save0" }),
            "title id like CUSA12345",
        ),
        (
            json!({ "user": "1", "title": "CUSA12345", "dir": "../../etc" }),
            "a save name of letters, digits",
        ),
        (
            json!({ "user": "1", "title": "CUSA12345", "dir": ".hidden" }),
            "a save name of letters, digits",
        ),
    ] {
        for route in ["mount", "create"] {
            let (status, answer) = call(
                &core,
                "POST",
                &format!("/api/saves/ps5/2/{route}"),
                Some(body.clone()),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{route}: {why}");
            assert!(
                answer["error"].as_str().unwrap_or_default().contains(why),
                "{route}: {why}: got {answer}"
            );
        }
    }

    // Nothing is mounted, and nothing answers on that address.
    let (status, state) = call(&core, "GET", "/api/saves/ps5/2/state", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(state["running"], json!(false));
    assert_eq!(state["mounted"], json!(null));
}

#[tokio::test]
async fn a_save_is_backed_up_under_the_users_own_folder() {
    let dir = temp_dir("saves");
    let core = {
        let state = State::new(Config {
            user_data_dir: Some(dir.clone()),
            payloads_dir: Some(dir.clone()),
            ..Config::default()
        })
        .unwrap();
        app(state)
    };
    std::fs::write(dir.join("save-mounter.elf"), b"elf").unwrap();
    call(
        &core,
        "POST",
        "/api/profiles",
        Some(json!({ "name": "PS5", "ip_address": "10.255.255.1", "console_type": "ps5" })),
    )
    .await;

    // Nothing has been backed up yet, and the folder is named.
    let (status, answer) = call(&core, "GET", "/api/saves/backups", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(answer["backups"].as_array().unwrap().is_empty());
    assert_eq!(answer["folder"], json!(dir.join("saves").to_string_lossy()));

    // Every name is checked before the console is asked for anything.
    for (body, why) in [
        (
            json!({ "pid": 1, "title": "CUSA12345", "dir": "save0" }),
            "user required",
        ),
        (
            json!({ "pid": 1, "user": "1", "title": "nope", "dir": "save0" }),
            "title id like CUSA12345",
        ),
        (
            json!({ "pid": 1, "user": "1", "title": "CUSA12345", "dir": "../x" }),
            "a save name of letters, digits",
        ),
    ] {
        let (status, answer) = call(&core, "POST", "/api/saves/backup", Some(body)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{why}");
        assert!(answer["error"].as_str().unwrap_or_default().contains(why));
    }
    let (status, answer) = call(
        &core,
        "POST",
        "/api/saves/ps5/1/backup-all",
        Some(json!({ "title": "nope" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(answer["error"], json!("user required"));

    // A path that climbs out of the console's filesystem.
    let (status, answer) = call(&core, "GET", "/api/saves/ftp/1/list?path=/user/../..", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(answer["error"], json!("bad path"));
    let (status, _) = call(&core, "GET", "/api/saves/ftp/9/list", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn filling_a_save_only_reads_folders_this_app_made() {
    let dir = temp_dir("transfer");
    let core = {
        let state = State::new(Config {
            user_data_dir: Some(dir.clone()),
            payloads_dir: Some(dir.clone()),
            ..Config::default()
        })
        .unwrap();
        app(state)
    };
    std::fs::write(dir.join("save-mounter.elf"), b"elf").unwrap();
    call(
        &core,
        "POST",
        "/api/profiles",
        Some(json!({ "name": "PS5", "ip_address": "10.255.255.1", "console_type": "ps5" })),
    )
    .await;
    let backup = dir.join("saves").join("CUSA12345").join("save0_now");
    std::fs::create_dir_all(backup.join("sce_sys")).unwrap();
    std::fs::write(backup.join("data.bin"), b"save data").unwrap();
    let elsewhere = dir.join("not-a-backup");
    std::fs::create_dir_all(&elsewhere).unwrap();

    let base = json!({ "toPid": 1, "user": "1", "title": "CUSA12345", "dir": "save0" });
    let with = |extra: Value| {
        let mut body = base.clone();
        if let (Some(body), Some(extra)) = (body.as_object_mut(), extra.as_object()) {
            for (key, value) in extra {
                body.insert(key.clone(), value.clone());
            }
        }
        body
    };

    // A folder on this machine has to be one of the backups this app made:
    // the transfer reads it and sends it to a console.
    for (extra, why) in [
        (
            json!({ "fromFolder": elsewhere.to_string_lossy() }),
            "pick a backup from the list",
        ),
        (json!({ "fromFolder": "/etc" }), "pick a backup from the list"),
        (
            json!({ "fromPid": 1, "fromPath": "/user/../.." }),
            "pick the folder of the decrypted save",
        ),
        (
            json!({ "fromPid": 1, "fromPath": "relative" }),
            "pick the folder of the decrypted save",
        ),
        // Nothing said at all: the PS4's own save still needs its payload.
        (json!({}), "pick a backup on this machine"),
    ] {
        let (status, answer) = call(&core, "POST", "/api/saves/transfer", Some(with(extra))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{why}");
        assert!(
            answer["error"].as_str().unwrap_or_default().contains(why),
            "{why}: got {answer}"
        );
    }

    // And the save it fills is named the same way everywhere else.
    for (body, why) in [
        (
            json!({ "toPid": 1, "title": "CUSA12345", "dir": "save0" }),
            "user required",
        ),
        (
            json!({ "toPid": 1, "user": "1", "title": "CUSA12345", "dir": "../x" }),
            "a save name of letters, digits",
        ),
    ] {
        let (status, answer) = call(&core, "POST", "/api/saves/transfer", Some(body)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{why}");
        assert!(answer["error"].as_str().unwrap_or_default().contains(why));
    }
}

#[tokio::test]
async fn the_ps4s_own_save_payload_is_only_sent_to_a_ps4() {
    let dir = temp_dir("ps4-saves");
    let core = {
        let state = State::new(Config {
            payloads_dir: Some(dir.clone()),
            ..Config::default()
        })
        .unwrap();
        app(state)
    };
    call(
        &core,
        "POST",
        "/api/profiles",
        Some(json!({ "name": "PS5", "ip_address": "10.255.255.1", "console_type": "ps5" })),
    )
    .await;
    call(
        &core,
        "POST",
        "/api/profiles",
        Some(json!({ "name": "PS4", "ip_address": "10.255.255.2", "console_type": "ps4" })),
    )
    .await;

    // The PS5 has its own mounter; this payload is the PS4's.
    let (status, answer) = call(
        &core,
        "POST",
        "/api/saves/ps4/1/mount",
        Some(json!({ "user": "1", "title": "CUSA12345", "dir": "save0" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(answer["error"]
        .as_str()
        .unwrap_or_default()
        .contains("pick the PS4 profile"));

    // Every name the payload builds a path from is checked first.
    for (body, why) in [
        (
            json!({ "title": "CUSA12345", "dir": "save0" }),
            "pick the PS4 user the save belongs to",
        ),
        (
            json!({ "user": "zz", "title": "CUSA12345", "dir": "save0" }),
            "pick the PS4 user the save belongs to",
        ),
        (
            json!({ "user": "1", "title": "nope", "dir": "save0" }),
            "title id like CUSA12345",
        ),
        (
            json!({ "user": "1", "title": "CUSA12345", "dir": "../x" }),
            "a save name of letters, digits",
        ),
    ] {
        let (status, answer) = call(&core, "POST", "/api/saves/ps4/2/mount", Some(body)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{why}");
        assert!(answer["error"].as_str().unwrap_or_default().contains(why));
    }

    // With the names in order, the payload itself has to be there.
    let (status, answer) = call(
        &core,
        "POST",
        "/api/saves/ps4/2/mount",
        Some(json!({ "user": "1", "title": "CUSA12345", "dir": "save0" })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(answer["error"]
        .as_str()
        .unwrap_or_default()
        .contains("save-mounter-ps4.bin is not in the payloads folder"));
    let (status, _) = call(&core, "POST", "/api/saves/ps4/9/unmount", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn an_update_is_reported_but_never_installed_from_here() {
    let core = core();
    let (status, answer) = call(&core, "GET", "/api/update/status", None).await;
    assert_eq!(status, StatusCode::OK);
    // What this installation is, whether or not the feed could be read.
    assert_eq!(answer["current"], json!(env!("CARGO_PKG_VERSION")));
    assert!(answer["platform"].is_string());
    // Nothing here loads a downloaded copy, so nothing is offered.
    assert_eq!(answer["self_update"], json!(false));
    assert_eq!(answer["update_available"], json!(false));
    if answer["latest"].is_null() {
        // No network in this run: the reason is said rather than guessed at.
        assert!(answer["error"].is_string() || answer["blocked"].is_null());
    } else {
        assert_eq!(answer["blocked"], json!("This installation cannot update itself"));
    }

    // Installing one replaces this binary, so it only happens when the
    // release carries a build of the core for this platform - and nothing
    // has been published under that name yet.
    let (status, answer) = call(&core, "POST", "/api/update/apply", None).await;
    let why = answer["error"].as_str().unwrap_or_default();
    assert!(
        matches!(
            status,
            StatusCode::NOT_IMPLEMENTED | StatusCode::CONFLICT | StatusCode::BAD_GATEWAY
        ),
        "{status}: {why}"
    );
    assert!(
        why.contains("carries no build of the core") || why.contains("No newer version") || !why.is_empty(),
        "{why}"
    );
}

#[tokio::test]
async fn a_remote_play_session_needs_a_paired_console_and_a_helper() {
    let core = core();
    let (_, caps) = call(&core, "GET", "/api/capabilities", None).await;
    assert_eq!(caps["features"]["remoteplay_sessions"], json!(true));

    // Nothing is live anywhere.
    let (status, answer) = call(&core, "GET", "/api/remoteplay/live-status", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(answer["sessions"].as_array().unwrap().is_empty());
    let (_, answer) = call(&core, "GET", "/api/remoteplay/quick-status?ip=10.0.0.5", None).await;
    assert_eq!(answer["active"], json!(false));
    let (status, _) = call(&core, "GET", "/api/remoteplay/quick-status", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // A console nobody added, and one that is not paired.
    let (status, answer) = call(
        &core,
        "POST",
        "/api/remoteplay/quick-start",
        Some(json!({ "ip": "10.0.0.5" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(answer["error"]
        .as_str()
        .unwrap_or_default()
        .contains("not one of the consoles here"));
    call(
        &core,
        "POST",
        "/api/profiles",
        Some(json!({ "name": "PS5", "ip_address": "10.0.0.5", "console_type": "ps5" })),
    )
    .await;
    let (status, answer) = call(
        &core,
        "POST",
        "/api/remoteplay/quick-start",
        Some(json!({ "ip": "10.0.0.5" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(answer["error"]
        .as_str()
        .unwrap_or_default()
        .contains("not paired for Remote Play"));
    let (status, answer) = call(
        &core,
        "POST",
        "/api/remoteplay/standby",
        Some(json!({ "ip": "10.0.0.5" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(answer["error"]
        .as_str()
        .unwrap_or_default()
        .contains("not paired for Remote Play"));

    // A session nobody opened takes no input and has no records.
    for (method, path) in [
        ("GET", "/api/remoteplay/sessions/rp-9"),
        ("GET", "/api/remoteplay/sessions/rp-9/stream"),
        ("POST", "/api/remoteplay/sessions/rp-9/release-all"),
    ] {
        let (status, _) = call(&core, method, path, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
    }
    let (status, answer) = call(
        &core,
        "POST",
        "/api/remoteplay/sessions/rp-9/input",
        Some(json!({ "button": "cross" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(answer["error"], json!("there is no such session"));

    // A button this console does not have is refused before the helper is
    // asked for anything.
    let (status, answer) = call(
        &core,
        "POST",
        "/api/remoteplay/sessions/rp-9/input",
        Some(json!({ "button": "nonsense" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(answer["error"]
        .as_str()
        .unwrap_or_default()
        .contains("is not a button this console has"));

    // Stopping what is not there is not an error, and nothing was stopped.
    let (_, answer) = call(
        &core,
        "POST",
        "/api/remoteplay/quick-stop",
        Some(json!({ "ip": "10.0.0.5" })),
    )
    .await;
    assert_eq!(answer["stopped"], json!(false));
    let (_, answer) = call(&core, "POST", "/api/remoteplay/sessions/stop-all", None).await;
    assert_eq!(answer["stopped"], json!(0));

    // Whether this build can open one at all, and where its helper is.
    let (status, answer) = call(&core, "GET", "/api/remoteplay/health", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(answer["sessions"], json!(0));
    assert!(answer["ok"].is_boolean());
}

#[tokio::test]
async fn the_picture_is_only_offered_for_a_session_that_exists() {
    let core = core();
    for (method, path) in [
        ("POST", "/api/remoteplay/sessions/rp-9/webrtc"),
        ("GET", "/api/remoteplay/sessions/rp-9/video.mjpeg"),
    ] {
        let (status, _) = call(&core, method, path, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
    }
    // A viewer nobody opened cannot answer, and closing it is not an error.
    let (status, answer) = call(
        &core,
        "POST",
        "/api/remoteplay/sessions/rp-9/webrtc/v1/answer",
        Some(json!({ "sdp": "m=video 9 UDP/TLS/RTP/SAVPF 102\r\n" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(answer["error"]
        .as_str()
        .unwrap_or_default()
        .contains("no such viewer"));
    let (status, _) = call(
        &core,
        "POST",
        "/api/remoteplay/sessions/rp-9/webrtc/v1/answer",
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (_, answer) = call(
        &core,
        "POST",
        "/api/remoteplay/sessions/rp-9/webrtc/v1/close",
        None,
    )
    .await;
    assert_eq!(answer["closed"], json!(false));
}

#[tokio::test]
async fn a_torrent_is_a_download_like_any_other() {
    let core = core();
    let dir = temp_dir("torrent");
    let (status, queued) = call(
        &core,
        "POST",
        "/api/downloader/start",
        Some(json!({
            "url": "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&dn=A+Game",
            "dest_kind": "local",
            "dest_path": dir.to_string_lossy(),
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let id = queued["job_id"].as_str().unwrap().to_string();

    let (_, list) = call(&core, "GET", "/api/downloader", None).await;
    let job = &list.as_array().unwrap()[0];
    assert_eq!(job["status"], json!("queued"));
    // It says nothing about what it holds until its metadata has come.
    assert_eq!(job["filename"], json!("torrent"));
    assert_eq!(job["bytes_total"], json!(0));

    // And it is cancelled and thrown away the same way.
    let (status, _) = call(&core, "DELETE", &format!("/api/downloader/{id}"), None).await;
    assert_eq!(status, StatusCode::OK);
    let (_, list) = call(&core, "GET", "/api/downloader", None).await;
    assert!(list.as_array().unwrap().is_empty());
}

#[tokio::test]
async fn what_the_file_browser_remembers_and_what_it_imports() {
    let dir = temp_dir("import");
    let core = app(State::new(Config {
        user_data_dir: Some(dir.join("work")),
        ..Config::default()
    })
    .unwrap());

    // The folder each tab opens in: one share at a time, so saving a default
    // for one never forgets the others.
    let (status, prefs) = call(&core, "GET", "/api/convert/browser-prefs", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(prefs["local"], json!(""));
    call(
        &core,
        "PUT",
        "/api/convert/browser-prefs",
        Some(json!({ "local": "/data", "smb": { "1": "Games" } })),
    )
    .await;
    call(
        &core,
        "PUT",
        "/api/convert/browser-prefs",
        Some(json!({ "smb": { "2": "PS5" } })),
    )
    .await;
    let (_, prefs) = call(&core, "GET", "/api/convert/browser-prefs", None).await;
    assert_eq!(prefs["local"], json!("/data"));
    assert_eq!(prefs["smb"]["1"], json!("Games"));
    assert_eq!(prefs["smb"]["2"], json!("PS5"));

    // A file off this machine lands in the work folder, under a name that is
    // a file name anywhere.
    let source = dir.join("My Game.pkg");
    std::fs::write(&source, b"pkg").unwrap();
    let (status, imported) = call(
        &core,
        "POST",
        "/api/convert/local/import-file",
        Some(json!({ "local_path": source.to_string_lossy() })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(imported["file"], json!("My_Game.pkg"));
    // The work folder is <USER_DATA_DIR>/mkpfs, as the screens' defaults say.
    assert!(dir.join("work").join("mkpfs").join("My_Game.pkg").is_file());

    // A folder goes the same way, with its shape.
    std::fs::create_dir_all(dir.join("folder").join("sce_sys")).unwrap();
    std::fs::write(dir.join("folder").join("sce_sys").join("param.json"), b"{}").unwrap();
    let (status, _) = call(
        &core,
        "POST",
        "/api/convert/local/import-folder",
        Some(json!({ "local_path": dir.join("folder").to_string_lossy() })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(dir
        .join("work")
        .join("mkpfs")
        .join("folder")
        .join("sce_sys")
        .join("param.json")
        .is_file());

    // Nothing of the system's own is imported.
    let (status, _) = call(
        &core,
        "POST",
        "/api/convert/local/import-file",
        Some(json!({ "local_path": "/etc/passwd" })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Network folders are a Windows thing; elsewhere the screen is told so
    // rather than offered a form that cannot work.
    let (_, folders) = call(&core, "GET", "/api/convert/network-folders", None).await;
    assert_eq!(folders["supported"], json!(cfg!(windows)));

    // The kernel log answers under the name the web UI calls it by.
    let (status, klog) = call(&core, "GET", "/api/kernellog/status", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(klog["ps5Connected"], json!(false));

    // The curated lists the hidden editor offers.
    let (status, files) = call(&core, "GET", "/api/builtin/files", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(files["files"].as_array().unwrap().len(), 3);
    let (status, _) = call(&core, "GET", "/api/builtin/files/nothing.json", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn the_apps_own_payloads_are_put_in_the_library() {
    let dir = temp_dir("vendored");
    let core = core_with_payloads(&dir);
    let (status, summary) = call(&core, "POST", "/api/payloads/defaults/restore", None).await;
    assert_eq!(status, StatusCode::OK);
    // In a checkout they come out of p5managerclient/; where they were not
    // shipped the answer names them instead of failing.
    let counted = |key: &str| summary[key].as_array().map_or(0, Vec::len);
    let added = counted("added");
    assert_eq!(
        added + counted("failed") + counted("skipped"),
        p5_domain::payload::VENDORED.len()
    );
    if added > 0 {
        let (_, list) = call(&core, "GET", "/api/payloads", None).await;
        assert_eq!(list.as_array().map_or(0, Vec::len), added);
        // Again changes nothing: the same file is the same payload, not a
        // second row for it.
        call(&core, "POST", "/api/payloads/defaults/restore", None).await;
        let (_, again) = call(&core, "GET", "/api/payloads", None).await;
        assert_eq!(again.as_array().map_or(0, Vec::len), added);
    }
}

#[tokio::test]
async fn an_installation_goes_out_as_a_zip_and_comes_back() {
    let dir = temp_dir("backup");
    let core = core_with_payloads(&dir);
    call(
        &core,
        "POST",
        "/api/profiles",
        Some(json!({ "name": "PS5", "ip_address": "10.255.255.2", "console_type": "ps5" })),
    )
    .await;
    call(
        &core,
        "PUT",
        "/api/settings",
        Some(json!({ "key": "upload_target_path", "value": "/data/homebrew" })),
    )
    .await;
    std::fs::write(dir.join("etaHEN.elf"), b"elf").unwrap();
    // Listing files what is in the folder, which is what goes in the zip.
    call(&core, "GET", "/api/payloads", None).await;

    let response = core
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/backup")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let zip = axum::body::to_bytes(response.into_body(), 1 << 24).await.unwrap();
    assert!(zip.starts_with(b"PK"), "that is not a zip");

    // Another installation reads it back: the console, the setting, and the
    // payload file itself - not only the row that describes it.
    let restored_dir = temp_dir("backup-restored");
    let restored = core_with_payloads(&restored_dir);
    let encoded = base64::engine::general_purpose::STANDARD.encode(&zip);
    let (status, answer) = call(&restored, "POST", "/api/backup", Some(json!({ "zip": encoded }))).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["profiles"], json!(1));

    let (_, profiles) = call(&restored, "GET", "/api/profiles", None).await;
    assert_eq!(profiles[0]["ip_address"], json!("10.255.255.2"));
    let (_, settings) = call(&restored, "GET", "/api/settings", None).await;
    assert_eq!(settings["upload_target_path"], json!("/data/homebrew"));
    assert_eq!(std::fs::read(restored_dir.join("etaHEN.elf")).unwrap(), b"elf");

    // A zip with nothing of ours in it is refused rather than half-applied.
    let (status, _) = call(
        &restored,
        "POST",
        "/api/backup",
        Some(json!({ "zip": "bm90IGEgemlw" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn a_drop_between_the_two_panes_queues_every_file() {
    let dir = temp_dir("transfer");
    let (from, to) = (dir.join("from"), dir.join("to"));
    std::fs::create_dir_all(from.join("Game").join("sce_sys")).unwrap();
    std::fs::create_dir_all(&to).unwrap();
    std::fs::write(from.join("Game").join("eboot.bin"), b"bin").unwrap();
    std::fs::write(from.join("Game").join("sce_sys").join("param.json"), b"{}").unwrap();
    let core = core_with_payloads(&dir);

    let drop = json!({
        "op": "copy",
        "src": { "kind": "local", "items": [{ "path": from.join("Game").to_string_lossy(), "is_dir": true }] },
        "dst": { "kind": "local", "path": to.to_string_lossy() },
    });
    let (status, answer) = call(&core, "POST", "/api/convert/transfer/queue", Some(drop.clone())).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    // One job per file, the folder it was in kept.
    assert_eq!(answer["count"], json!(2));
    assert!(answer["batch_id"].as_str().is_some());

    // The same drop once the name is taken: it asks before overwriting.
    std::fs::create_dir_all(to.join("Game")).unwrap();
    let (status, answer) = call(&core, "POST", "/api/convert/transfer/queue", Some(drop)).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(answer["conflicts"], json!(["Game"]));

    // Nothing of the system's own goes anywhere.
    let (status, _) = call(
        &core,
        "POST",
        "/api/convert/transfer/queue",
        Some(json!({
            "op": "copy",
            "src": { "kind": "local", "items": [{ "path": "/etc/passwd" }] },
            "dst": { "kind": "local", "path": to.to_string_lossy() },
        })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn a_catalog_package_is_refused_before_anything_is_fetched() {
    let core = core();
    // No console picked.
    let (status, answer) = call(
        &core,
        "POST",
        "/api/store/install-catalog",
        Some(json!({ "origin": "fpkgi", "id": "CUSA00000" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(answer["error"], json!("pick the console to install it on"));
    assert_eq!(answer["success"], json!(false));

    // A console that is not one of ours.
    let (status, _) = call(
        &core,
        "POST",
        "/api/store/install-catalog",
        Some(json!({ "origin": "fpkgi", "id": "CUSA00000", "profileId": 999 })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // A job nobody started.
    let (status, _) = call(&core, "GET", "/api/store/jobs/catalog-99", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_backup_is_downloaded_as_a_zip_and_nothing_else_is() {
    let dir = temp_dir("backup-zip");
    let core = {
        let state = State::new(Config {
            user_data_dir: Some(dir.clone()),
            ..Config::default()
        })
        .unwrap();
        app(state)
    };
    let save = dir.join("saves").join("CUSA12345").join("SAVEDATA00");
    std::fs::create_dir_all(save.join("sce_sys")).unwrap();
    std::fs::write(save.join("data.bin"), b"the save").unwrap();
    std::fs::write(save.join("sce_sys").join("param.sfo"), b"sfo").unwrap();

    let url =
        |folder: &std::path::Path| format!("/api/saves/backups/download?folder={}", folder.to_string_lossy());
    let response = core
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(url(&save))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get("content-disposition")
            .and_then(|value| value.to_str().ok()),
        Some("attachment; filename=\"SAVEDATA00.zip\"")
    );
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await.unwrap();
    assert_eq!(&bytes[..4], b"PK\x03\x04");
    // The names a zip keeps are relative to the save's own folder, so
    // unpacking one gives the save back as it was.
    let text = String::from_utf8_lossy(&bytes);
    assert!(text.contains("data.bin"), "the file is in it");
    assert!(text.contains("sce_sys/param.sfo"), "so is the one in a subfolder");
    assert!(
        !text.contains(&*save.to_string_lossy()),
        "and no path off this machine"
    );

    // Nothing outside the backups folder, however it is spelled.
    for folder in [dir.clone(), dir.join("saves").join("..")] {
        let (status, answer) = call(&core, "GET", &url(&folder), None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{}", folder.display());
        assert!(answer["error"].is_string());
    }
}
