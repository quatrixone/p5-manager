//! The Device Discovery Protocol on a real socket: ask a console how it is,
//! wake it, and sign the account in once it has woken. The messages themselves
//! and the credentials are in `p5-domain`.

use anyhow::Result;
use p5_domain::ddp::{launch_credential, message, parse, wake_message};
use std::collections::HashMap;
use std::net::{SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

const PS5_PORT: u16 = 9302;
const PS4_PORT: u16 = 987;
/// A console answers to 9303, so that is the port to ask from when it is free.
const LOCAL_PORT: u16 = 9303;

fn socket() -> Result<UdpSocket> {
    // 9303 when it is free, any port otherwise: a PS5 answers a direct search
    // either way, and nothing else may hold 9303 on this machine.
    Ok(UdpSocket::bind(("0.0.0.0", LOCAL_PORT)).or_else(|_| UdpSocket::bind(("0.0.0.0", 0)))?)
}

fn send_both(socket: &UdpSocket, ip: &str, kind: &str, fields: &[(&str, &str)]) -> Result<()> {
    for ps5 in [true, false] {
        let port = if ps5 { PS5_PORT } else { PS4_PORT };
        let address: SocketAddr = format!("{ip}:{port}").parse()?;
        socket.send_to(&message(kind, fields, ps5), address)?;
    }
    Ok(())
}

/// One console's status, or nothing when it does not answer. Blocking.
pub fn status(ip: &str, timeout: Duration) -> Option<HashMap<String, String>> {
    let socket = socket().ok()?;
    socket.set_read_timeout(Some(timeout)).ok()?;
    send_both(&socket, ip, "SRCH", &[]).ok()?;
    let deadline = Instant::now() + timeout;
    let mut buffer = [0_u8; 2048];
    while Instant::now() < deadline {
        let (read, from) = socket.recv_from(&mut buffer).ok()?;
        if from.ip().to_string() != ip {
            continue;
        }
        let answer = parse(&buffer[..read], ip);
        if !answer.is_empty() {
            return Some(answer);
        }
    }
    None
}

/// Wakes a console in rest mode. It answers nothing; the caller polls status.
pub fn wake(ip: &str, regist_key: &str) -> Result<()> {
    let socket = socket()?;
    for ps5 in [true, false] {
        let port = if ps5 { PS5_PORT } else { PS4_PORT };
        let address: SocketAddr = format!("{ip}:{port}").parse()?;
        socket.send_to(&wake_message(regist_key, ps5)?, address)?;
    }
    Ok(())
}

/// Signs the account in on a console that has just woken, which is what
/// dismisses the "press the PS button" picker.
pub fn launch(ip: &str, account_id: &str) -> Result<()> {
    let credential = launch_credential(account_id);
    let socket = socket()?;
    send_both(&socket, ip, "LAUNCH", &[("user-credential", &credential)])
}

/// Asks many addresses at once on one socket and collects everything that
/// answers before the deadline - a whole subnet in a couple of seconds. A
/// direct question finds a console where broadcasts are filtered; the
/// broadcast finds it where only those are answered. Blocking.
pub fn scan(targets: &[String], timeout: Duration) -> Vec<HashMap<String, String>> {
    let Ok(socket) = socket() else {
        return Vec::new();
    };
    let _ = socket.set_broadcast(true);
    // Short reads, so the deadline is what ends the scan rather than silence.
    let _ = socket.set_read_timeout(Some(Duration::from_millis(250)));
    for target in targets {
        let _ = send_both(&socket, target, "SRCH", &[]);
    }
    let deadline = Instant::now() + timeout;
    let mut found: HashMap<String, HashMap<String, String>> = HashMap::new();
    let mut buffer = [0_u8; 2048];
    while Instant::now() < deadline {
        if let Ok((read, from)) = socket.recv_from(&mut buffer) {
            let ip = from.ip().to_string();
            let answer = parse(&buffer[..read], &ip);
            if !answer.is_empty() {
                found.insert(ip, answer);
            }
        }
    }
    found.into_values().collect()
}
