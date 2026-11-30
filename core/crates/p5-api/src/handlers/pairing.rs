//! Pairing a console for Remote Play: the account, the code the console
//! shows, and the registration itself. The steps and the parsing are
//! `p5_domain::rp_pair`; this sends the payloads and runs `p5rp regist`.

use crate::reply::{fail, ok};
use crate::state::{Shared, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use p5_domain::rp_pair::{Operation, Said};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The loader a PS5 payload is sent to.
const LOADER_PORT: u16 = 9021;
/// How long to wait for a code: three seconds when nothing is in the way, up
/// to half a minute when the payload has to stop an older copy of itself
/// first and wait for the console's Remote Play service to come back.
const PIN_CAP: Duration = Duration::from_secs(45);
const ACTIVATE_CAP: Duration = Duration::from_secs(45);
/// How long a PS4's log is waited on; it writes it as it goes.
const PS4_CAP: Duration = Duration::from_secs(60);
/// How long `p5rp regist` may take. The console answers in a second or two,
/// and gives up by itself after that.
const REGIST_CAP: Duration = Duration::from_secs(60);

/// The console a request is about: the row, its address, and whether it is a
/// PS4 - a PS4 runs different payloads and answers through a log.
struct Console {
    id: Option<i64>,
    ip: String,
    ps4: bool,
    row: Option<Value>,
}

fn console_of(state: &State, body: &Value) -> Result<Console, (StatusCode, String)> {
    let id = body
        .get("profile_id")
        .and_then(|id| id.as_i64().or_else(|| id.as_str().and_then(|v| v.parse().ok())));
    let row = id.and_then(|id| state.db.profile(id).ok().flatten());
    let ip = body
        .get("ip")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|ip| !ip.is_empty())
        .map(str::to_string)
        .or_else(|| {
            row.as_ref()
                .and_then(|row| row.get("ip_address").and_then(Value::as_str).map(str::to_string))
        })
        .ok_or((StatusCode::BAD_REQUEST, "ip or profile_id required".to_string()))?;
    // Without a row, the address is all there is to go on, and a PS4 is one
    // the user has to have set up as one.
    let ps4 = row
        .as_ref()
        .and_then(|row| row.get("console_type").and_then(Value::as_str))
        .or_else(|| body.get("console_type").and_then(Value::as_str))
        == Some("ps4");
    Ok(Console { id, ip, ps4, row })
}

/// The payload a step needs, out of the payload library.
fn payload_of(
    state: &State,
    operation: Operation,
    ps4: bool,
) -> Result<std::path::PathBuf, (StatusCode, String)> {
    let name = operation.payload(ps4);
    let Some(dir) = state.payloads_dir.clone() else {
        return Err((
            StatusCode::NOT_IMPLEMENTED,
            "this build keeps no payload library".to_string(),
        ));
    };
    let canonical = dir.join(name);
    if canonical.is_file() {
        return Ok(canonical);
    }
    // A hand-built variant is fine as long as it is named for the same step.
    let stem = name.split('.').next().unwrap_or(name);
    let found = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .find(|entry| {
            entry.file_name().to_str().is_some_and(|file| {
                file.starts_with(stem) && (file.ends_with(".elf") || file.ends_with(".bin"))
            })
        });
    found.map(|entry| entry.path()).ok_or((
        StatusCode::NOT_FOUND,
        format!(
            "{name} is not in the payload library - press Defaults on the Payloads tab to put the \
             copy that comes with the app back"
        ),
    ))
}

/// Sends a PS5 payload and reads what it prints until it has said enough.
async fn run_ps5(
    state: &State,
    ip: &str,
    file: &std::path::Path,
    cap: Duration,
    done: fn(&Said) -> bool,
) -> Result<Said, (StatusCode, String)> {
    let bytes = std::fs::read(file).map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let tag = file
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_default();
    state.log(
        "info",
        format!(
            "[pairing] sending {tag} ({} bytes) to {ip}:{LOADER_PORT}",
            bytes.len()
        ),
    );
    let said = Arc::new(Mutex::new(Said::default()));
    let (collect, enough) = (said.clone(), said.clone());
    let buffer = state.kernel_log.buffer();
    let (send_ip, line_ip) = (ip.to_string(), ip.to_string());
    let sent = tokio::task::spawn_blocking(move || {
        p5_console::probe::send_elf_until(
            &send_ip,
            LOADER_PORT,
            &bytes,
            Duration::from_secs(5),
            Some(cap),
            &move |line| {
                // Everything it says also goes to the Logs tab, as the Node
                // backend tees it there.
                buffer.push(line, &line_ip);
                if let Ok(mut said) = collect.lock() {
                    said.read(line);
                }
            },
            &move || enough.lock().map(|said| done(&said)).unwrap_or(false),
        )
    })
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    if let Err(e) = sent {
        return Err((StatusCode::BAD_GATEWAY, e.to_string()));
    }
    let said = Arc::try_unwrap(said)
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "the reader is still running".to_string(),
            )
        })?
        .into_inner()
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(said)
}

/// Sends a PS4 payload to GoldHEN's BinLoader and reads its log over FTP:
/// BinLoader closes the socket without a word, so the log is the answer.
async fn run_ps4(
    state: &State,
    ip: &str,
    operation: Operation,
    file: &std::path::Path,
) -> Result<Said, (StatusCode, String)> {
    let bytes = std::fs::read(file).map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let (port, login) = crate::handlers::files::connection(state, ip);
    let log_file = operation.ps4_log();

    // An old log would be read as this run's answer.
    {
        let (ip, login) = (ip.to_string(), login.clone());
        let _ =
            tokio::task::spawn_blocking(move || p5_console::ftp::remove(&ip, port, &login, log_file, false))
                .await;
    }
    let send_ip = ip.to_string();
    tokio::task::spawn_blocking(move || {
        let mut last = None;
        for binloader in p5_domain::ps4_save::BINLOADER_PORTS {
            match p5_console::probe::send_elf(&send_ip, *binloader, &bytes) {
                Ok(_) => return Ok(()),
                Err(e) => last = Some(e),
            }
        }
        Err(last.unwrap_or_else(|| anyhow::anyhow!("the payload could not be sent")))
    })
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map_err(|e| (StatusCode::BAD_GATEWAY, e.to_string()))?;

    let deadline = std::time::Instant::now() + PS4_CAP;
    let mut said = Said::default();
    while std::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let (read_ip, read_login) = (ip.to_string(), login.clone());
        let read = tokio::task::spawn_blocking(move || {
            p5_console::ftp::download(&read_ip, port, &read_login, log_file, 1024 * 1024)
        })
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        let Ok(bytes) = read else { continue };
        said = Said::read_all(&String::from_utf8_lossy(&bytes));
        if said.done || (operation == Operation::Pin && said.has_pin()) {
            return Ok(said);
        }
    }
    Ok(said)
}

/// Remembers what the payload found out about the account, so the next steps
/// need no sign-in of their own.
fn remember(state: &State, console: &Console, said: &Said) {
    let Some(id) = console.id else { return };
    let Some(account) = said.account_id.as_deref() else {
        return;
    };
    let mut row = json!({ "id": id, "ip_address": console.ip, "psn_account_id": account });
    if let (Some(row), Some(user)) = (row.as_object_mut(), said.online_id.as_deref()) {
        row.insert("psn_online_id".into(), json!(user));
        if console.ps4 {
            row.insert("console_user".into(), json!(user));
        }
    }
    match state.db.save_profile(&row) {
        Ok(_) => state.log(
            "info",
            format!("[pairing] kept the account {account} on console {id}"),
        ),
        Err(e) => state.log("warn", format!("[pairing] the account could not be kept: {e}")),
    }
}

/// `POST /api/remoteplay/get-pin` - the eight digits the console shows, and
/// the account they belong to.
pub async fn get_pin(state: Shared, Json(body): Json<Value>) -> Response {
    let console = match console_of(&state, &body) {
        Ok(console) => console,
        Err((code, why)) => return fail(code, why),
    };
    let file = match payload_of(&state, Operation::Pin, console.ps4) {
        Ok(file) => file,
        Err((code, why)) => return fail(code, why),
    };
    let said = if console.ps4 {
        run_ps4(&state, &console.ip, Operation::Pin, &file).await
    } else {
        run_ps5(&state, &console.ip, &file, PIN_CAP, Said::has_pin).await
    };
    let said = match said {
        Ok(said) => said,
        Err((code, why)) => return fail(code, why),
    };
    remember(&state, &console, &said);
    let mut answer = said.to_json();
    if let Some(answer) = answer.as_object_mut() {
        answer.insert("success".into(), json!(said.has_pin()));
        answer.insert(
            "console_type".into(),
            json!(if console.ps4 { "ps4" } else { "ps5" }),
        );
        if !said.has_pin() {
            answer.insert("message".into(), json!(said.why_no_pin()));
        }
    }
    ok(answer)
}

/// `POST /api/remoteplay/activate-account` - writes an account into the
/// console's own registry, for a console with no PSN account signed in.
pub async fn activate_account(state: Shared, Json(body): Json<Value>) -> Response {
    let console = match console_of(&state, &body) {
        Ok(console) => console,
        Err((code, why)) => return fail(code, why),
    };
    let file = match payload_of(&state, Operation::Activate, console.ps4) {
        Ok(file) => file,
        Err((code, why)) => return fail(code, why),
    };
    // An account the caller named, or the one this console was paired with
    // before. Without one the payload uses whatever the console itself has.
    let account = body
        .get("account_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_string)
        .or_else(|| {
            console.row.as_ref().and_then(|row| {
                row.get("sony_account_id")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
        });
    let online_id = body
        .get("online_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_string);
    let trigger = body
        .get("trigger_path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|path| path.starts_with('/'))
        .unwrap_or(p5_domain::rp_pair::OFFACT_TRIGGER)
        .to_string();
    let (port, login) = crate::handlers::files::connection(&state, &console.ip);
    let folder = trigger
        .rsplit_once('/')
        .map(|(head, _)| head.to_string())
        .filter(|head| !head.is_empty())
        .unwrap_or_else(|| "/".into());
    let name = trigger.rsplit('/').next().unwrap_or(&trigger).to_string();

    // The trigger file is how the payload is told which account to write.
    // Whatever happens, it is taken away again: a stale one would link the
    // wrong account on the next run.
    let wrote_trigger = match &account {
        Some(account) => {
            let body = p5_domain::rp_pair::trigger_body(account, online_id.as_deref());
            let (ip, login, folder, name) = (console.ip.clone(), login.clone(), folder.clone(), name.clone());
            let written = tokio::task::spawn_blocking(move || {
                p5_console::ftp::put_bytes(&ip, port, &login, body.as_bytes(), &folder, &name)
            })
            .await;
            match written {
                Ok(Ok(_)) => true,
                Ok(Err(e)) => {
                    return fail(
                        StatusCode::BAD_GATEWAY,
                        format!("the account could not be put on the console: {e}"),
                    )
                }
                Err(e) => return fail(StatusCode::INTERNAL_SERVER_ERROR, e),
            }
        }
        None => {
            // Nothing named: make sure an older trigger cannot stand in for
            // the console's own account.
            let (ip, login, trigger) = (console.ip.clone(), login.clone(), trigger.clone());
            let _ = tokio::task::spawn_blocking(move || {
                p5_console::ftp::remove(&ip, port, &login, &trigger, false)
            })
            .await;
            false
        }
    };

    let said = if console.ps4 {
        run_ps4(&state, &console.ip, Operation::Activate, &file).await
    } else {
        run_ps5(&state, &console.ip, &file, ACTIVATE_CAP, |said| {
            said.activated.is_some()
        })
        .await
    };
    if wrote_trigger {
        let (ip, login, trigger) = (console.ip.clone(), login.clone(), trigger.clone());
        let _ =
            tokio::task::spawn_blocking(move || p5_console::ftp::remove(&ip, port, &login, &trigger, false))
                .await;
    }
    let said = match said {
        Ok(said) => said,
        Err((code, why)) => return fail(code, why),
    };
    remember(&state, &console, &said);
    let mut answer = said.to_json();
    if let Some(answer) = answer.as_object_mut() {
        answer.insert("success".into(), json!(said.activated_ok()));
        answer.insert("trigger_written".into(), json!(wrote_trigger));
        answer.insert(
            "console_type".into(),
            json!(if console.ps4 { "ps4" } else { "ps5" }),
        );
        if !said.activated_ok() {
            answer.insert(
                "message".into(),
                json!(said.error.clone().unwrap_or_else(|| {
                    "The payload did not link an account. Sign in on the console, or give the \
                     account id to use."
                        .into()
                })),
            );
        }
    }
    ok(answer)
}

/// `POST /api/remoteplay/register` - chiaki's registration, with the code the
/// console is showing. What comes back is the pairing a session needs, and it
/// is kept on the console's row.
pub async fn register(state: Shared, Json(body): Json<Value>) -> Response {
    let console = match console_of(&state, &body) {
        Ok(console) => console,
        Err((code, why)) => return fail(code, why),
    };
    let Some(pin) = body
        .get("pin")
        .and_then(|pin| {
            pin.as_str()
                .map(str::to_string)
                .or_else(|| pin.as_i64().map(|pin| pin.to_string()))
        })
        .map(|pin| pin.chars().filter(char::is_ascii_digit).collect::<String>())
        .filter(|pin| pin.len() == 8)
    else {
        return fail(
            StatusCode::BAD_REQUEST,
            "ip and pin required - the code is eight digits",
        );
    };
    let account = body
        .get("account_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_string)
        .or_else(|| {
            console.row.as_ref().and_then(|row| {
                row.get("psn_account_id")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
        });
    let Some(account) = account else {
        return fail(
            StatusCode::BAD_REQUEST,
            "PSN account_id required - get the code first, which reads it off the console",
        );
    };
    let Some(helper) = crate::remoteplay::helper() else {
        return fail(
            StatusCode::NOT_IMPLEMENTED,
            "p5rp is not installed beside this build, and Remote Play needs it",
        );
    };

    let mut command = tokio::process::Command::new(helper);
    command.arg("regist").arg("--host").arg(&console.ip);
    if console.ps4 {
        command.arg("--ps4");
    }
    // The account and the code travel in the environment, not on the command
    // line, which anything on the machine can read.
    let started = command
        .env("P5RP_ACCOUNT_ID", &account)
        .env("P5RP_PIN", &pin)
        .kill_on_drop(true)
        .output();
    let said = match tokio::time::timeout(REGIST_CAP, started).await {
        Ok(Ok(out)) => out,
        Ok(Err(e)) => {
            return fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("p5rp could not be started: {e}"),
            )
        }
        Err(_) => {
            return fail(
                StatusCode::GATEWAY_TIMEOUT,
                "the console did not answer the registration in time",
            )
        }
    };
    let stdout = String::from_utf8_lossy(&said.stdout).to_string();
    let log: Vec<String> = String::from_utf8_lossy(&said.stderr)
        .lines()
        .map(str::to_string)
        .collect();
    let answer: Option<Value> = stdout
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line.trim()).ok())
        .find(|line| line.get("ok").is_some());
    let answer = match answer {
        Some(answer) => answer,
        None => {
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({
                    "success": false,
                    "error": "p5rp said nothing about the registration",
                    "log": log,
                })),
            )
                .into_response()
        }
    };
    if answer.get("ok") != Some(&json!(true)) {
        let why = answer
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("the console refused the registration");
        return (
            StatusCode::BAD_GATEWAY,
            Json(json!({
                "success": false,
                "error": format!("Regist failed: {why}"),
                "log": log,
            })),
        )
            .into_response();
    }
    let text = |key: &str| {
        answer
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let profile = p5_domain::pairing::user_profile(
        &text("mac"),
        &text("nickname"),
        &text("regist_key"),
        &text("rp_key"),
        !console.ps4,
    );
    // It has to be readable as a pairing before it is kept: a row that is not
    // would only fail later, when a session is opened.
    if let Err(e) = p5_domain::pairing::from_user_profile(
        &profile.to_string(),
        Some(if console.ps4 { "ps4" } else { "ps5" }),
    ) {
        return (
            StatusCode::BAD_GATEWAY,
            Json(json!({ "success": false, "error": e.to_string(), "log": log })),
        )
            .into_response();
    }
    if let Some(id) = console.id {
        let row = json!({
            "id": id,
            "ip_address": console.ip,
            "rp_user_profile": profile.to_string(),
        });
        if let Err(e) = state.db.save_profile(&row) {
            return fail(StatusCode::INTERNAL_SERVER_ERROR, e);
        }
        state.log("info", format!("Paired console {id} for Remote Play"));
    }
    ok(json!({ "success": true, "profile": profile, "log": log }))
}
