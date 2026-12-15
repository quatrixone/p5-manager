//! Keeping a console out of rest mode while the app works on it.
//!
//! A console with nothing to do puts itself to rest on its own timer, which
//! is how a long copy, a conversion or an install gets cut off halfway. The
//! payloads in `p5managerclient/keepawake*` hold it open by calling the
//! console's own `sceSystemServicePowerTick()`; this is the side that drives
//! them.
//!
//! The two consoles are driven the way each one already is in this project:
//! a PS5 over a socket the payload listens on (port 9031), a PS4 through a
//! file over FTP, because GoldHEN's BinLoader closes its socket without a
//! word. Nothing here is fatal: a console that is not jailbroken, has no
//! payload or does not answer is left alone and the work goes on - it may
//! just fall asleep, which is what happened before any of this existed.

use crate::state::State;
use serde_json::Value;
use std::io::{Read, Write};
use std::sync::Arc;
use std::time::Duration;

/// The port the PS5 payload listens on, and the PS4's flag file.
pub const PORT: u16 = 9031;
const FLAG_PATH: &str = "/data/.p5m-keepawake";
/// How long a hold lasts if nothing turns it off: work that dies without
/// saying so must not leave the console awake for ever.
const MINUTES: u64 = 240;

/// What the user asked for in Settings. "working" is the default: hold the
/// console only while the app has something to do on it.
fn wanted(state: &State) -> String {
    state
        .db
        .settings()
        .ok()
        .and_then(|settings| {
            settings
                .get("keep_awake")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_else(|| "working".to_string())
}

/// One line to the payload, and its answer. An answer that does not begin
/// with `ok` is the payload refusing, not a hold: it listens even when it
/// could not reach the console's own power tick, so that it can say why.
fn say(ip: &str, line: &str) -> std::io::Result<String> {
    let address = format!("{ip}:{PORT}");
    let target = address
        .parse()
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "bad address"))?;
    let mut stream = std::net::TcpStream::connect_timeout(&target, Duration::from_secs(2))?;
    stream.set_read_timeout(Some(Duration::from_secs(3)))?;
    stream.write_all(format!("{line}\n").as_bytes())?;
    let mut answer = String::new();
    stream.take(128).read_to_string(&mut answer)?;
    let answer = answer.trim().to_string();
    if !answer.starts_with("ok") {
        return Err(std::io::Error::other(if answer.is_empty() {
            "the keep-awake payload said nothing".to_string()
        } else {
            answer
        }));
    }
    Ok(answer)
}

/// A hold on one or more consoles, for as long as the job runs. Dropping it
/// lets them rest again, whichever way the job ended - a `?` out of the
/// middle of a copy releases the console as surely as finishing does.
pub struct Hold {
    state: Arc<State>,
    ips: Vec<String>,
}

/// How many jobs are holding each console. An install inside a carry holds
/// the same console twice, and the first of them to finish must not let it
/// fall asleep under the other.
static HOLDS: std::sync::Mutex<Option<std::collections::HashMap<String, usize>>> =
    std::sync::Mutex::new(None);

/// Which consoles this app has actually asked to stay awake. The library
/// screen polls the console's storage job even when nothing runs, and a
/// console nobody is holding must not be sent an "off" every few seconds.
static HELD: std::sync::Mutex<Option<std::collections::HashSet<String>>> = std::sync::Mutex::new(None);

fn mark_held(ip: &str) {
    let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
    held.get_or_insert_with(std::collections::HashSet::new)
        .insert(ip.to_string());
}

/// True once, for the one release that follows a hold.
fn take_held(ip: &str) -> bool {
    let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
    held.as_mut().is_some_and(|held| held.remove(ip))
}

fn counted(ip: &str, by: i32) -> usize {
    let mut held = HOLDS.lock().unwrap_or_else(|e| e.into_inner());
    let held = held.get_or_insert_with(std::collections::HashMap::new);
    let count = held.entry(ip.to_string()).or_insert(0);
    *count = count.saturating_add_signed(by as isize);
    *count
}

impl Drop for Hold {
    fn drop(&mut self) {
        for ip in std::mem::take(&mut self.ips) {
            if counted(&ip, -1) > 0 {
                continue;
            }
            let state = self.state.clone();
            tokio::spawn(async move { release(&state, &ip).await });
        }
    }
}

/// Hold every console this job touches. The same console twice is one hold.
pub async fn hold_all(state: &Arc<State>, ips: &[&str]) -> Hold {
    let mut held: Vec<String> = Vec::new();
    for ip in ips {
        let ip = ip.trim();
        if ip.is_empty() || held.iter().any(|known| known == ip) {
            continue;
        }
        counted(ip, 1);
        hold(state, ip).await;
        held.push(ip.to_string());
    }
    Hold {
        state: state.clone(),
        ips: held,
    }
}

/// Hold this console awake. Called when work on it starts; safe to call
/// again while a hold is already on.
pub async fn hold(state: &Arc<State>, ip: &str) {
    hold_for(state, ip, MINUTES).await;
}

/// The same, with a limit of its own, for work that nothing will release:
/// the console's own storage job is started and then only watched.
pub async fn hold_for(state: &Arc<State>, ip: &str, minutes: u64) {
    if wanted(state) == "off" {
        return;
    }
    mark_held(ip);
    let (state, ip) = (state.clone(), ip.to_string());
    tokio::spawn(async move {
        match held(&state, &ip, minutes).await {
            Ok(true) => state.log("info", format!("Keeping {ip} awake")),
            Ok(false) => {}
            Err(e) => state.log("warn", format!("{ip} could not be kept awake: {e}")),
        }
    });
}

/// Let it rest again - unless the user asked for "always", which is a hold
/// that outlives the work.
pub async fn release(state: &Arc<State>, ip: &str) {
    if wanted(state) != "working" {
        return;
    }
    // Another job still wants this console, or nothing ever held it.
    if counted(ip, 0) > 0 || !take_held(ip) {
        return;
    }
    let (state, ip) = (state.clone(), ip.to_string());
    tokio::spawn(async move {
        let is_ps4 = crate::handlers::library::is_ps4(&state, &ip);
        let done = if is_ps4 {
            let (port, login) = crate::handlers::files::connection(&state, &ip);
            let (ip, login) = (ip.clone(), login);
            tokio::task::spawn_blocking(move || p5_console::ftp::remove(&ip, port, &login, FLAG_PATH, false))
                .await
                .map(|r| r.is_ok())
                .unwrap_or(false)
        } else {
            let ip = ip.clone();
            tokio::task::spawn_blocking(move || say(&ip, "off").is_ok())
                .await
                .unwrap_or(false)
        };
        if done {
            state.log("info", format!("{ip} may rest again"));
        }
    });
}

/// The hold itself: talk to a payload that is already there, and send it
/// first when it is not. Answers whether the console is now held.
async fn held(state: &Arc<State>, ip: &str, minutes: u64) -> Result<bool, String> {
    if crate::handlers::library::is_ps4(state, ip) {
        return hold_ps4(state, ip, minutes).await;
    }
    let asking = ip.to_string();
    let spoke = tokio::task::spawn_blocking(move || say(&asking, &format!("on {minutes}")))
        .await
        .map_err(|e| e.to_string())?;
    if spoke.is_ok() {
        return Ok(true);
    }
    // Not there yet: send it, then ask again. What the loader printed is
    // kept, because a payload that gave up before its port says why there and
    // nowhere else - the retry below only ever sees "connection refused".
    let said = send_payload(state, ip, "keepawake.elf", p5_console::probe::ELF_LOADER_PORT).await?;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let asking = ip.to_string();
    tokio::task::spawn_blocking(move || say(&asking, &format!("on {minutes}")))
        .await
        .map_err(|e| e.to_string())?
        .map(|_| true)
        .map_err(|e| match said.trim() {
            "" => e.to_string(),
            said => format!("{e} - the payload said: {said}"),
        })
}

/// A PS4 reads its orders from a file: the minutes to hold for, written
/// before the payload is sent so it is there when the payload looks.
async fn hold_ps4(state: &Arc<State>, ip: &str, minutes: u64) -> Result<bool, String> {
    let (port, login) = crate::handlers::files::connection(state, ip);
    let (write_ip, write_login) = (ip.to_string(), login.clone());
    let already = tokio::task::spawn_blocking(move || {
        let held = p5_console::ftp::size_of(&write_ip, port, &write_login, FLAG_PATH).is_ok();
        p5_console::ftp::put_bytes(
            &write_ip,
            port,
            &write_login,
            minutes.to_string().as_bytes(),
            "/data",
            ".p5m-keepawake",
        )
        .map(|_| held)
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())?;
    // The flag was already there, so a payload is already reading it.
    if already {
        return Ok(true);
    }
    send_payload_ps4(state, ip, "keepawake-ps4.bin").await?;
    Ok(true)
}

/// The PS4's loader answers on one of a couple of ports, depending on what
/// is running there, so each is tried in turn - as pairing already does.
async fn send_payload_ps4(state: &Arc<State>, ip: &str, filename: &str) -> Result<(), String> {
    let mut last = String::new();
    for port in p5_domain::ps4_save::BINLOADER_PORTS {
        match send_payload(state, ip, filename, *port).await {
            Ok(_) => return Ok(()),
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// The payload out of the library, by the name the app ships it under, and
/// whatever the loader printed while it started.
async fn send_payload(state: &Arc<State>, ip: &str, filename: &str, port: u16) -> Result<String, String> {
    let path = state
        .db
        .payloads()
        .ok()
        .and_then(|rows| {
            rows.into_iter()
                .find(|row| row.get("filename").and_then(Value::as_str) == Some(filename))
        })
        .and_then(|row| row.get("filepath").and_then(Value::as_str).map(str::to_string))
        .ok_or_else(|| format!("{filename} is not in the payload library"))?;
    let send_ip = ip.to_string();
    tokio::task::spawn_blocking(move || {
        let bytes = std::fs::read(&path)?;
        p5_console::probe::send_elf(&send_ip, port, &bytes)
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_console_is_let_go_of_once_the_last_job_is_done() {
        let ip = "203.0.113.9"; // a test address, not a console on anyone's LAN
        assert_eq!(counted(ip, 1), 1);
        mark_held(ip);
        // A second job on the same console: the first to finish must not
        // let it fall asleep under the other.
        assert_eq!(counted(ip, 1), 2);
        assert_eq!(counted(ip, -1), 1);
        assert_eq!(counted(ip, 0), 1);
        assert_eq!(counted(ip, -1), 0);
        // And the release that follows happens exactly once.
        assert!(take_held(ip));
        assert!(!take_held(ip));
    }

    #[test]
    fn a_console_nobody_held_is_not_sent_anything() {
        assert!(!take_held("203.0.113.10"));
        // Counting down an unknown console stays at zero rather than wrapping.
        assert_eq!(counted("203.0.113.10", -1), 0);
    }
}
