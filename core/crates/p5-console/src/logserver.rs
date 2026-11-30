//! The two listeners a console talks into: payloads send their lines over UDP
//! (:8080 by default) and the kernel log comes over TCP (:3232). Both keep the
//! last few hundred lines in memory - they are a live view, not a record - and
//! both can be started and stopped while the app runs, because a console that
//! is not running anything should not hold a port open on the user's machine.

use anyhow::{anyhow, Result};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use tokio::io::AsyncBufReadExt;
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::task::JoinHandle;

/// How many lines a listener remembers. The UI shows the last hundred.
const KEEP: usize = 500;

#[derive(Clone)]
pub struct LogBuffer {
    lines: Arc<Mutex<VecDeque<Value>>>,
}

impl Default for LogBuffer {
    fn default() -> Self {
        Self {
            lines: Arc::new(Mutex::new(VecDeque::with_capacity(KEEP))),
        }
    }
}

impl LogBuffer {
    pub fn push(&self, message: &str, from: &str) {
        let line = json!({
            "timestamp": now_iso8601(),
            "message": message.trim_end(),
            "ip": from,
        });
        let mut lines = self.lines.lock().unwrap_or_else(|p| p.into_inner());
        lines.push_front(line);
        while lines.len() > KEEP {
            lines.pop_back();
        }
    }

    /// The newest lines first, at most `limit` of them.
    pub fn recent(&self, limit: usize) -> Vec<Value> {
        let lines = self.lines.lock().unwrap_or_else(|p| p.into_inner());
        lines.iter().take(limit).cloned().collect()
    }

    pub fn clear(&self) {
        self.lines.lock().unwrap_or_else(|p| p.into_inner()).clear();
    }
}

/// A listener that is running, and the port it took.
struct Running {
    port: u16,
    task: JoinHandle<()>,
}

/// One log listener: start it, stop it, read what it heard.
pub struct LogServer {
    kind: Kind,
    buffer: LogBuffer,
    running: Mutex<Option<Running>>,
    /// The console this machine is reading from, when it connected itself
    /// instead of listening.
    peer: Mutex<Option<String>>,
}

/// How long one attempt at reaching the console may take, and how many
/// attempts there are: klogsrv needs a second or three after the payload
/// starts before it accepts anything.
const CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
const CONNECT_ATTEMPTS: u32 = 6;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Payload output, one UDP datagram a line.
    Udp,
    /// The kernel log: one TCP connection, lines until it closes.
    Tcp,
}

impl LogServer {
    pub fn new(kind: Kind) -> Self {
        Self {
            kind,
            buffer: LogBuffer::default(),
            running: Mutex::new(None),
            peer: Mutex::new(None),
        }
    }

    /// The console whose kernel log this is reading, when it connected out.
    pub fn peer(&self) -> Option<String> {
        self.peer.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// The kernel log the other way round: klogsrv on the console is the
    /// server, so this machine connects to it. That is the path the Logs
    /// screen uses - a listener here never hears anything.
    pub async fn connect(&self, host: &str, port: u16) -> Result<()> {
        let mut last: Option<anyhow::Error> = None;
        for attempt in 1..=CONNECT_ATTEMPTS {
            match tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect((host, port))).await {
                Ok(Ok(stream)) => {
                    self.stop();
                    let buffer = self.buffer.clone();
                    let from = host.to_string();
                    let task = tokio::spawn(async move {
                        let mut lines = tokio::io::BufReader::new(stream).lines();
                        // It stays open for as long as the console is up.
                        while let Ok(Some(line)) = lines.next_line().await {
                            if !line.trim().is_empty() {
                                buffer.push(&line, &from);
                            }
                        }
                    });
                    *self.running.lock().unwrap_or_else(|p| p.into_inner()) = Some(Running { port, task });
                    *self.peer.lock().unwrap_or_else(|p| p.into_inner()) = Some(host.to_string());
                    return Ok(());
                }
                Ok(Err(e)) => last = Some(anyhow!("{host}:{port}: {e}")),
                Err(_) => last = Some(anyhow!("connect timeout ({host}:{port})")),
            }
            if attempt < CONNECT_ATTEMPTS {
                tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
            }
        }
        Err(last.unwrap_or_else(|| anyhow!("kernel log connect failed")))
    }

    pub fn buffer(&self) -> LogBuffer {
        self.buffer.clone()
    }

    pub fn port(&self) -> Option<u16> {
        self.running
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .map(|r| r.port)
    }

    pub fn is_running(&self) -> bool {
        self.port().is_some()
    }

    /// Starts it, replacing a listener that is already up - the user asking for
    /// another port means they want that port, not two listeners.
    pub async fn start(&self, port: u16) -> Result<u16> {
        self.stop();
        let buffer = self.buffer.clone();
        let task = match self.kind {
            Kind::Udp => {
                let socket = UdpSocket::bind(("0.0.0.0", port)).await?;
                tokio::spawn(async move {
                    let mut datagram = vec![0_u8; 64 * 1024];
                    loop {
                        match socket.recv_from(&mut datagram).await {
                            Ok((read, from)) => {
                                let text = String::from_utf8_lossy(&datagram[..read]).to_string();
                                for line in text.lines().filter(|l| !l.trim().is_empty()) {
                                    buffer.push(line, &from.ip().to_string());
                                }
                            }
                            Err(e) => {
                                tracing::warn!("the log listener stopped: {e}");
                                break;
                            }
                        }
                    }
                })
            }
            Kind::Tcp => {
                let listener = TcpListener::bind(("0.0.0.0", port)).await?;
                tokio::spawn(async move {
                    loop {
                        match listener.accept().await {
                            Ok((stream, from)) => {
                                let buffer = buffer.clone();
                                tokio::spawn(async move {
                                    let mut lines = tokio::io::BufReader::new(stream).lines();
                                    // A kernel log connection stays open for as
                                    // long as the console is up.
                                    while let Ok(Some(line)) = lines.next_line().await {
                                        if !line.trim().is_empty() {
                                            buffer.push(&line, &from.ip().to_string());
                                        }
                                    }
                                });
                            }
                            Err(e) => {
                                tracing::warn!("the kernel log listener stopped: {e}");
                                break;
                            }
                        }
                    }
                })
            }
        };
        *self.running.lock().unwrap_or_else(|p| p.into_inner()) = Some(Running { port, task });
        Ok(port)
    }

    pub fn stop(&self) {
        if let Some(running) = self.running.lock().unwrap_or_else(|p| p.into_inner()).take() {
            running.task.abort();
        }
        self.peer.lock().unwrap_or_else(|p| p.into_inner()).take();
    }
}

impl Drop for LogServer {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The timestamp a line carries. Same format as the rest of the app.
fn now_iso8601() -> String {
    p5_domain::bundle::now_iso8601()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_buffer_keeps_the_newest_lines_and_forgets_the_rest() {
        let buffer = LogBuffer::default();
        for i in 0..(KEEP + 10) {
            buffer.push(&format!("line {i}"), "192.0.2.10");
        }
        let recent = buffer.recent(5);
        assert_eq!(recent.len(), 5);
        assert_eq!(recent[0]["message"], json!(format!("line {}", KEEP + 9)));
        assert_eq!(recent[0]["ip"], json!("192.0.2.10"));
        assert_eq!(buffer.recent(usize::MAX).len(), KEEP);
        buffer.clear();
        assert!(buffer.recent(10).is_empty());
    }

    #[tokio::test]
    async fn a_payload_line_arrives_over_udp() {
        let server = LogServer::new(Kind::Udp);
        // Port 0 lets the system pick, so a test never fights the real 8080.
        let socket = UdpSocket::bind(("127.0.0.1", 0)).await.unwrap();
        let port = {
            let picked = socket.local_addr().unwrap().port();
            drop(socket);
            picked
        };
        server.start(port).await.unwrap();
        assert!(server.is_running());

        let sender = UdpSocket::bind(("127.0.0.1", 0)).await.unwrap();
        sender
            .send_to(b"hello from the payload\n", ("127.0.0.1", port))
            .await
            .unwrap();
        // The listener is a task; give it a moment to be scheduled.
        for _ in 0..50 {
            if !server.buffer().recent(1).is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let recent = server.buffer().recent(1);
        assert_eq!(recent[0]["message"], json!("hello from the payload"));

        server.stop();
        assert!(!server.is_running());
    }
}
