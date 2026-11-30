//! Finding a console on the network, for the Settings screen: ask every
//! address of every local network at once, and read the MAC of one out of
//! this machine's own ARP table so a console can be woken later.

use crate::reply::{fail, ok};
use crate::state::Shared;
use axum::extract::Query;
use axum::http::StatusCode;
use axum::response::Response;
use p5_domain::lan;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::time::Duration;

/// How long a sweep waits for answers. A console answers in milliseconds;
/// this is for the ones that are busy.
const SWEEP: Duration = Duration::from_millis(3500);

/// A console's DDP answer in the shape the screen lists.
fn device(answer: &HashMap<String, String>) -> Value {
    let field = |key: &str| answer.get(key).map(String::as_str).unwrap_or_default();
    json!({
        "name": if field("host-name").is_empty() { "Unknown" } else { field("host-name") },
        "type": if field("host-type").is_empty() { "Unknown" } else { field("host-type") },
        "hostId": field("host-id"),
        "ip": field("host-ip"),
        "port": field("host-request-port").parse::<u16>().unwrap_or(997),
        "state": match field("status-code") {
            "200" => "ready",
            "620" => "standby",
            "" => "Unknown",
            _ => "unknown",
        },
        "runningApp": field("running-app-name"),
    })
}

/// `GET /api/ps5control/find` - every console on every network this machine
/// is on, with nothing to fill in. `?subnet=` adds one it cannot see itself,
/// which is the case in a bridged container.
pub async fn find(state: Shared, Query(query): Query<HashMap<String, String>>) -> Response {
    let mut nets = p5_console::lan::local_nets();
    let saved = state
        .db
        .settings()
        .ok()
        .and_then(|settings| {
            settings
                .get("default_subnet")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_default();
    for extra in [query.get("subnet").map(String::as_str).unwrap_or(""), &saved] {
        if let Some(net) = lan::parse_cidr(extra) {
            if !nets.contains(&net) {
                nets.push(net);
            }
        }
    }
    let mut targets: Vec<String> = vec!["255.255.255.255".to_string()];
    for net in &nets {
        targets.extend(net.targets());
    }
    let found = match tokio::task::spawn_blocking(move || p5_console::ddp::scan(&targets, SWEEP)).await {
        Ok(found) => found,
        Err(e) => return fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    };
    // A console that is already a profile here is marked as one.
    let known = state.db.profiles().unwrap_or_default();
    let name_of = |ip: &str| {
        known
            .iter()
            .find(|profile| profile.get("ip_address").and_then(Value::as_str).map(str::trim) == Some(ip))
            .and_then(|profile| profile.get("name").cloned())
    };
    let devices: Vec<Value> = found
        .iter()
        .map(|answer| {
            let mut row = device(answer);
            let ip = row["ip"].as_str().unwrap_or_default().to_string();
            if let Some(row) = row.as_object_mut() {
                row.insert("profile".into(), name_of(&ip).unwrap_or(Value::Null));
            }
            row
        })
        .collect();
    ok(json!({
        "success": true,
        "networks": nets.iter().map(lan::Net::label).collect::<Vec<String>>(),
        "devices": devices,
    }))
}

/// `GET /api/ps5control/scan` - one address when `?host=` names one (which
/// also puts it in this machine's ARP table), the whole network otherwise.
pub async fn scan(state: Shared, Query(query): Query<HashMap<String, String>>) -> Response {
    let seconds = query
        .get("timeout")
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(3)
        .clamp(1, 15);
    let targets: Vec<String> = match query
        .get("host")
        .map(String::as_str)
        .filter(|host| !host.is_empty())
    {
        Some(host) => {
            if host.parse::<std::net::IpAddr>().is_err() {
                return fail(StatusCode::BAD_REQUEST, "Invalid IP address");
            }
            vec![host.to_string()]
        }
        None => {
            let mut nets = match query.get("subnet").and_then(|subnet| lan::parse_cidr(subnet)) {
                Some(net) => vec![net],
                None => p5_console::lan::local_nets(),
            };
            if nets.is_empty() {
                nets = state
                    .db
                    .settings()
                    .ok()
                    .and_then(|settings| {
                        settings
                            .get("default_subnet")
                            .and_then(Value::as_str)
                            .and_then(lan::parse_cidr)
                    })
                    .into_iter()
                    .collect();
            }
            let mut targets = vec!["255.255.255.255".to_string()];
            for net in &nets {
                targets.push(lan::to_text(net.broadcast()));
            }
            targets
        }
    };
    match tokio::task::spawn_blocking(move || p5_console::ddp::scan(&targets, Duration::from_secs(seconds)))
        .await
    {
        Ok(found) => ok(json!({
            "success": true,
            "devices": found.iter().map(device).collect::<Vec<Value>>(),
        })),
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

/// `GET /api/ps5control/arp` - the MAC of one address, for the profile that
/// is about to be saved: without it a console cannot be woken.
pub async fn arp(Query(query): Query<HashMap<String, String>>) -> Response {
    let Some(ip) = query
        .get("ip")
        .map(String::as_str)
        .filter(|ip| ip.parse::<std::net::IpAddr>().is_ok())
        .map(str::to_string)
    else {
        return fail(StatusCode::BAD_REQUEST, "Invalid IP address");
    };
    // One packet, so the kernel has an entry to read back. Its own answer
    // does not matter: a console in rest mode may not reply at all.
    let _ = run("ping", &[ping_count(), "1", ping_wait(), "1", &ip]).await;
    let mut said = run("ip", &["neigh", "show", &ip]).await;
    if mac_in(&said).is_none() {
        // Where iproute2 is not installed, or on Windows and macOS.
        said = run("arp", &["-a", &ip]).await;
    }
    ok(json!({ "success": true, "ip": ip, "mac": mac_in(&said) }))
}

fn ping_count() -> &'static str {
    if cfg!(windows) {
        "-n"
    } else {
        "-c"
    }
}

fn ping_wait() -> &'static str {
    if cfg!(windows) {
        "-w"
    } else {
        "-W"
    }
}

/// One program, and everything it said. Never through a shell: an address
/// the browser sent is an argument, never part of a command line.
async fn run(program: &str, args: &[&str]) -> String {
    let started = tokio::process::Command::new(program)
        .args(args)
        .kill_on_drop(true)
        .output();
    match tokio::time::timeout(Duration::from_secs(5), started).await {
        Ok(Ok(out)) => format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
        _ => String::new(),
    }
}

/// The first hardware address in what a program printed, in any of the forms
/// `ip neigh` and `arp` use.
fn mac_in(text: &str) -> Option<String> {
    for word in text.split(|c: char| c.is_whitespace() || c == '(' || c == ')') {
        let groups: Vec<&str> = word.split([':', '-']).collect();
        if groups.len() == 6
            && groups
                .iter()
                .all(|group| group.len() == 2 && group.chars().all(|c| c.is_ascii_hexdigit()))
        {
            return Some(word.to_ascii_lowercase().replace('-', ":"));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{device, mac_in};
    use serde_json::json;
    use std::collections::HashMap;

    #[test]
    fn a_hardware_address_is_read_out_of_what_the_system_printed() {
        assert_eq!(
            mac_in("192.0.2.10 dev eth0 lladdr b4:0a:de:ad:be:ef REACHABLE").as_deref(),
            Some("b4:0a:de:ad:be:ef")
        );
        // Windows and macOS print it with dashes, and in brackets.
        assert_eq!(
            mac_in("  192.0.2.10          b4-0a-de-ad-be-ef     dynamic").as_deref(),
            Some("b4:0a:de:ad:be:ef")
        );
        // Nothing there: the profile is saved without one.
        assert_eq!(mac_in("192.0.2.10 dev eth0 FAILED"), None);
        assert_eq!(mac_in(""), None);
    }

    #[test]
    fn a_consoles_answer_becomes_a_row_the_screen_lists() {
        let answer: HashMap<String, String> = [
            ("host-ip", "192.0.2.10"),
            ("host-name", "PS5"),
            ("host-type", "PS5"),
            ("host-id", "ABCDEF"),
            ("host-request-port", "9295"),
            ("status-code", "620"),
        ]
        .into_iter()
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect();
        let row = device(&answer);
        assert_eq!(row["name"], json!("PS5"));
        assert_eq!(row["port"], json!(9295));
        assert_eq!(row["state"], json!("standby"));
        // Nothing known is said as such rather than left empty.
        assert_eq!(device(&HashMap::new())["name"], json!("Unknown"));
    }
}
