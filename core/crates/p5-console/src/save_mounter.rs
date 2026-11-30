//! Talking to `save-mounter.elf` on the console. The protocol's own rules are
//! in `p5_domain::save_mounter`; this keeps one connection per console and
//! lets commands take turns on it, because the payload answers one at a time.
//! Everything here blocks: it is a conversation on a socket, and the API
//! layer runs it on a blocking task.

use anyhow::{anyhow, Result};
use p5_domain::save_mounter as rules;
use serde_json::Value;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(4);
const COMMAND_TIMEOUT: Duration = Duration::from_secs(30);
/// How long the payload is given to come up after it is sent.
const START_TIMEOUT: Duration = Duration::from_secs(15);
/// How much of a file this will read out of a save.
pub const MAX_READ: u64 = 16 * 1024 * 1024;

/// One console's connection. The reader is buffered because the payload
/// answers in lines and then, for some commands, in raw bytes.
pub struct Connection {
    reader: BufReader<TcpStream>,
    writer: TcpStream,
}

impl Connection {
    fn open(ip: &str) -> Result<Self> {
        let address = format!("{ip}:{}", rules::PORT)
            .parse()
            .map_err(|_| anyhow!("{ip} is not an address"))?;
        let socket = TcpStream::connect_timeout(&address, CONNECT_TIMEOUT)
            .map_err(|_| anyhow!("the save mounter did not answer"))?;
        socket.set_read_timeout(Some(COMMAND_TIMEOUT))?;
        socket.set_write_timeout(Some(COMMAND_TIMEOUT))?;
        Ok(Self {
            writer: socket.try_clone()?,
            reader: BufReader::new(socket),
        })
    }

    fn line(&mut self) -> Result<String> {
        let mut line = String::new();
        let read = self.reader.read_line(&mut line)?;
        if read == 0 {
            return Err(anyhow!("the save mounter closed the connection"));
        }
        Ok(line.trim_end_matches(['\n', '\r']).to_string())
    }

    /// One command, and the value its answer carried.
    fn ok(&mut self, command: &str) -> Result<String> {
        self.writer.write_all(format!("{command}\n").as_bytes())?;
        self.writer.flush()?;
        rules::answer_of(&self.line()?).map_err(|why| anyhow!(why))
    }

    /// A command whose answer is a count and then that many lines.
    fn lines(&mut self, command: &str) -> Result<Vec<String>> {
        let count: usize = self.ok(command)?.trim().parse().unwrap_or(0);
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            out.push(self.line()?);
        }
        Ok(out)
    }

    /// A command whose answer is a count and then that many records, each of
    /// which may run over several lines.
    fn records(&mut self, command: &str, fields: usize) -> Result<Vec<String>> {
        let count: usize = self.ok(command)?.trim().parse().unwrap_or(0);
        let mut out: Vec<String> = Vec::with_capacity(count);
        while !rules::records_whole(&out, count, fields) {
            let line = self.line()?;
            rules::add_line(&mut out, &line, fields);
        }
        Ok(out)
    }

    fn bytes(&mut self, count: u64) -> Result<Vec<u8>> {
        let mut out = vec![0_u8; usize::try_from(count).unwrap_or(0)];
        self.reader.read_exact(&mut out)?;
        Ok(out)
    }
}

/// The connections this core holds, by console. One at a time each, because
/// the payload answers one command at a time.
fn connections() -> &'static Mutex<HashMap<String, Mutex<Connection>>> {
    static OPEN: OnceLock<Mutex<HashMap<String, Mutex<Connection>>>> = OnceLock::new();
    OPEN.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Forgets a console's connection, so the next command opens a new one.
pub fn drop_connection(ip: &str) {
    if let Ok(mut open) = connections().lock() {
        open.remove(ip);
    }
}

/// Runs one command against a console, starting the payload when nothing
/// answers on its port. `send` is how the payload gets there - through the
/// ELF loader - and is only called when it has to be.
pub fn with<T>(
    ip: &str,
    send: &dyn Fn() -> Result<()>,
    command: impl FnOnce(&mut Connection) -> Result<T>,
) -> Result<T> {
    ensure_running(ip, send)?;
    // The map is held only long enough to find the console's connection;
    // the command itself holds that console's lock.
    let mut open = connections()
        .lock()
        .map_err(|_| anyhow!("the save mounter's connections are in a bad state"))?;
    if !open.contains_key(ip) {
        open.insert(ip.to_string(), Mutex::new(Connection::open(ip)?));
    }
    let entry = open
        .get(ip)
        .ok_or_else(|| anyhow!("the save mounter's connection is gone"))?;
    let mut connection = entry
        .lock()
        .map_err(|_| anyhow!("the save mounter's connection is in a bad state"))?;
    let outcome = command(&mut connection);
    if outcome.is_err() {
        // A failed command may have left the connection mid-answer; the next
        // one opens a new one rather than reading the rest of this.
        drop(connection);
        open.remove(ip);
    }
    outcome
}

fn ensure_running(ip: &str, send: &dyn Fn() -> Result<()>) -> Result<()> {
    if crate::probe::port_open(ip, rules::PORT, Duration::from_millis(1500)) {
        return Ok(());
    }
    drop_connection(ip);
    send()?;
    let deadline = std::time::Instant::now() + START_TIMEOUT;
    while !crate::probe::port_open(ip, rules::PORT, Duration::from_secs(1)) {
        if std::time::Instant::now() > deadline {
            return Err(anyhow!(
                "sent the save mounter, but it did not start listening on port {}",
                rules::PORT
            ));
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    Ok(())
}

// ── The commands ───────────────────────────────────────────────────────────

pub fn firmware(connection: &mut Connection) -> Result<String> {
    connection.ok("GET_FW")
}

pub fn users(connection: &mut Connection) -> Result<Vec<Value>> {
    Ok(connection
        .lines("GET_USERS")?
        .iter()
        .filter_map(|line| rules::user_of(line))
        .collect())
}

/// The title ids a user has saves for.
pub fn titles(connection: &mut Connection, user: &str) -> Result<Vec<String>> {
    let mut titles = connection.lines(&format!("LIST_SAVES {user}"))?;
    titles.sort();
    Ok(titles)
}

pub fn saves(connection: &mut Connection, user: &str, title: &str) -> Result<Vec<Value>> {
    Ok(connection
        .records(&format!("SEARCH {user} {title}"), rules::SAVE_FIELDS)?
        .iter()
        .map(|record| rules::save_of(record))
        .collect())
}

/// Mounts a save read/write and answers with its mount point under
/// `/mnt/pfs/`. One save at a time: the payload copies it back on unmount.
pub fn mount(connection: &mut Connection, user: &str, title: &str, dir: &str) -> Result<String> {
    connection.ok(&format!("MOUNT {user} {title} {dir}"))
}

pub fn unmount(connection: &mut Connection) -> Result<String> {
    connection.ok("UMOUNT")
}

/// A new, empty save, left mounted. `blocks` are of 32 KiB.
pub fn create(
    connection: &mut Connection,
    user: &str,
    title: &str,
    dir: &str,
    blocks: u64,
) -> Result<String> {
    connection.ok(&format!("CREATE {user} {title} {dir} {blocks}"))
}

/// One file out of a mounted save.
pub fn read_file(connection: &mut Connection, file: &str) -> Result<Vec<u8>> {
    let size: u64 = connection
        .ok(&format!("READ_FILE {file}"))?
        .trim()
        .parse()
        .map_err(|_| anyhow!("the save mounter gave no size"))?;
    if size > MAX_READ {
        // The bytes are still coming, so this connection is no longer usable.
        return Err(anyhow!("{file} is too large ({size} bytes)"));
    }
    connection.bytes(size)
}

/// Ends the payload, which exits on `EXIT`.
pub fn stop(ip: &str) -> bool {
    let sent = with(ip, &|| Err(anyhow!("the save mounter is not running")), |c| {
        c.ok("EXIT")
    });
    drop_connection(ip);
    sent.is_ok()
}
