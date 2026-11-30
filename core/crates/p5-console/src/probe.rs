//! Is anything listening on the console, and what does it say over DDP - plus
//! the one write this module does: handing a payload to the loader.

use crate::ddp;
use anyhow::Result;
use p5_domain::ddp as protocol;
use serde_json::{json, Value};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

/// The PS5's elfldr, where a payload goes.
pub const ELF_LOADER_PORT: u16 = 9021;

/// Ports that mean "a payload loader is up": elfldr, the Lua listener,
/// GoldHEN, the PS4 web host, etaHEN.
const PAYLOAD_PORTS: [u16; 5] = [9021, 9026, 9020, 8080, 6970];

pub fn port_open(ip: &str, port: u16, timeout: Duration) -> bool {
    let Ok(address) = format!("{ip}:{port}").parse::<SocketAddr>() else {
        return false;
    };
    TcpStream::connect_timeout(&address, timeout).is_ok()
}

/// `GET /api/ps5/status/:ip`, in the shape the web UI's status poll reads.
pub fn status(ip: &str, preferred_port: Option<u16>) -> Value {
    let mut ports: Vec<u16> = preferred_port.into_iter().collect();
    ports.extend(
        PAYLOAD_PORTS
            .iter()
            .copied()
            .filter(|p| Some(*p) != preferred_port),
    );
    let open = ports
        .into_iter()
        .find(|port| port_open(ip, *port, Duration::from_millis(1200)));
    let discover = if open.is_none() {
        ddp::status(ip, Duration::from_secs(2))
    } else {
        None
    };
    let host_type = discover.as_ref().and_then(|d| d.get("host-type")).cloned();
    let console_type = host_type.as_deref().and_then(|t| {
        let upper = t.to_uppercase();
        if upper.contains("PS4") {
            Some("ps4")
        } else if upper.contains("PS5") {
            Some("ps5")
        } else {
            None
        }
    });
    json!({
        "ip": ip,
        "reachable": open.is_some() || discover.is_some(),
        "openPort": open,
        "via": if open.is_some() { Some("payload") } else if discover.is_some() { Some("discover") } else { None },
        "discover_status": discover.as_ref().and_then(|d| d.get("status")).cloned(),
        "host_name": discover.as_ref().and_then(|d| d.get("host-name")).cloned(),
        "host_type": host_type,
        "console_type": console_type,
    })
}

/// `GET /api/remoteplay/discover`: the DDP answer, as the UI expects it.
pub fn discover(ip: &str) -> Option<Value> {
    let answer = ddp::status(ip, Duration::from_millis(2500))?;
    let code = answer.get("status-code").and_then(|c| c.parse::<u16>().ok());
    Some(json!({
        "success": true,
        "status": answer.get("status").cloned().unwrap_or_else(|| {
            if code == Some(protocol::STATUS_OK) { "OK".into() } else { "Standby".into() }
        }),
        "status_code": code,
        "host_name": answer.get("host-name").cloned(),
        "host_type": answer.get("host-type").cloned(),
        "host_id": answer.get("host-id").cloned(),
        "running_app_name": answer.get("running-app-name").cloned(),
    }))
}

/// Sends an ELF to a payload loader and returns whatever it printed back.
pub fn send_elf(ip: &str, port: u16, bytes: &[u8]) -> Result<String> {
    use std::io::{Read, Write};
    let address: SocketAddr = format!("{ip}:{port}").parse()?;
    let mut socket = TcpStream::connect_timeout(&address, Duration::from_secs(10))?;
    socket.set_write_timeout(Some(Duration::from_secs(30)))?;
    socket.set_read_timeout(Some(Duration::from_secs(5)))?;
    socket.write_all(bytes)?;
    socket.flush()?;
    socket.shutdown(std::net::Shutdown::Write).ok();
    let mut said = String::new();
    // The loader answers with a line or two, or closes without a word.
    let _ = socket.take(8192).read_to_string(&mut said);
    Ok(said)
}

/// Sends a payload and then stays to listen: an installer payload runs for
/// as long as the package takes and talks while it works, so every line it
/// writes goes to `say`. It ends when the payload closes the socket or stops
/// saying anything for `idle`.
pub fn send_elf_and_listen(
    ip: &str,
    port: u16,
    bytes: &[u8],
    idle: Duration,
    say: &(dyn Fn(&str) + Send + Sync),
) -> Result<usize> {
    // No reason to stop early, and no cap: the payload decides when it is
    // done by closing the socket.
    send_elf_until(ip, port, bytes, idle, None, say, &|| false)
}

/// The same, but it also stops as soon as `enough` says what the caller was
/// waiting for has been printed, and never later than `cap`. Pairing needs
/// that: the payload holds the socket open for two minutes after it has
/// printed the code.
pub fn send_elf_until(
    ip: &str,
    port: u16,
    bytes: &[u8],
    idle: Duration,
    cap: Option<Duration>,
    say: &(dyn Fn(&str) + Send + Sync),
    enough: &(dyn Fn() -> bool + Send + Sync),
) -> Result<usize> {
    use std::io::{Read, Write};
    let deadline = cap.map(|cap| std::time::Instant::now() + cap);
    let address: SocketAddr = format!("{ip}:{port}").parse()?;
    let mut socket = TcpStream::connect_timeout(&address, Duration::from_secs(10))?;
    socket.set_write_timeout(Some(Duration::from_secs(60)))?;
    socket.set_read_timeout(Some(idle))?;
    socket.write_all(bytes)?;
    socket.flush()?;
    // Half-closed, so the loader sees the end of the file and starts it while
    // the read side stays open for what it says.
    socket.shutdown(std::net::Shutdown::Write).ok();

    let mut buffer = [0_u8; 4096];
    let mut partial = String::new();
    let mut heard = 0;
    loop {
        match socket.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => {
                heard += read;
                partial.push_str(&String::from_utf8_lossy(&buffer[..read]));
                // Whole lines only: a payload writes its progress in pieces.
                while let Some(at) = partial.find('\n') {
                    let line: String = partial.drain(..=at).collect();
                    let line = line.trim_end_matches(['\n', '\r']);
                    if !line.trim().is_empty() {
                        say(line);
                    }
                }
                if enough() {
                    break;
                }
            }
            Err(e) => {
                // A payload that exits mid-write closes the socket, which is
                // how it ends rather than a failure.
                let normal = matches!(
                    e.kind(),
                    std::io::ErrorKind::BrokenPipe
                        | std::io::ErrorKind::ConnectionReset
                        | std::io::ErrorKind::WouldBlock
                        | std::io::ErrorKind::TimedOut
                );
                if !normal {
                    return Err(e.into());
                }
                // A read that timed out is silence, not the end - unless the
                // caller's own time is up.
                let silent = matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                );
                if silent
                    && deadline.is_some_and(|deadline| std::time::Instant::now() < deadline)
                    && !enough()
                {
                    continue;
                }
                break;
            }
        }
        if deadline.is_some_and(|deadline| std::time::Instant::now() >= deadline) {
            break;
        }
    }
    if !partial.trim().is_empty() {
        say(partial.trim_end());
    }
    Ok(heard)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_console_that_answers_nothing_is_not_reachable() {
        // 127.0.0.1 has none of these ports open in a test run, and DDP there
        // answers nothing either.
        let status = status("127.0.0.1", None);
        assert_eq!(status["reachable"], json!(false));
        assert_eq!(status["openPort"], Value::Null);
        assert_eq!(status["via"], Value::Null);
    }
}
