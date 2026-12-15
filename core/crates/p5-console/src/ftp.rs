//! The console's FTP server: what the Files screens browse. The console's own
//! daemon (zftpd on a PS5, GoldHEN's on a PS4) speaks plain FTP, so this is a
//! client and nothing more - the listings, folders, renames and deletes the
//! web UI already asks for, in the shapes it already reads.
//!
//! Every call here blocks, deliberately: an FTP control socket is a
//! conversation, and the API layer runs it on a blocking task rather than
//! pretending it is async.

use anyhow::{anyhow, Result};
use serde_json::{json, Value};
use std::time::Duration;
use suppaftp::FtpStream;

/// What a console's FTP daemon listens on when nothing says otherwise.
pub fn default_port(console_type: Option<&str>) -> u16 {
    match console_type {
        Some("ps4") => 2121,
        _ => 2120,
    }
}

#[derive(Clone)]
pub struct Login {
    pub username: String,
    pub password: String,
}

impl Default for Login {
    fn default() -> Self {
        Self {
            username: "anonymous".into(),
            password: String::new(),
        }
    }
}

/// Nothing moves for this long only when the other side is gone. A console
/// that falls asleep mid-transfer stops answering without closing anything,
/// and a socket with no timeout then blocks for ever - which parks the one
/// job worker behind it, and every queue with it. Generous, because a console
/// writing a few gigabytes to a slow USB drive does go quiet for a while.
const IDLE: Duration = Duration::from_secs(180);

/// One connection, used and closed. The console drops idle sessions, so
/// holding one open between requests buys nothing.
fn connect(ip: &str, port: u16, login: &Login) -> Result<FtpStream> {
    let mut stream = FtpStream::connect_timeout(
        format!("{ip}:{port}")
            .parse()
            .map_err(|_| anyhow!("{ip} is not an address"))?,
        Duration::from_secs(10),
    )?
    // The data connection is the one a transfer hangs on, and suppaftp opens
    // it itself: this is where its socket can be given the same limit.
    .passive_stream_builder(|address| {
        let socket = std::net::TcpStream::connect_timeout(&address, Duration::from_secs(10))
            .map_err(suppaftp::FtpError::ConnectionError)?;
        socket
            .set_read_timeout(Some(IDLE))
            .map_err(suppaftp::FtpError::ConnectionError)?;
        socket
            .set_write_timeout(Some(IDLE))
            .map_err(suppaftp::FtpError::ConnectionError)?;
        Ok(socket)
    });
    stream.get_ref().set_read_timeout(Some(IDLE))?;
    stream.get_ref().set_write_timeout(Some(IDLE))?;
    stream.login(&login.username, &login.password)?;
    Ok(stream)
}

/// The path as the console wants it: absolute, with no doubled slashes.
pub fn clean_path(path: &str) -> String {
    let mut out = String::from("/");
    for part in path.split('/').filter(|p| !p.is_empty() && *p != ".") {
        if out.len() > 1 {
            out.push('/');
        }
        out.push_str(part);
    }
    out
}

/// The parent of a path, or nothing when it is already the root.
pub fn parent_of(path: &str) -> Option<String> {
    let clean = clean_path(path);
    if clean == "/" {
        return None;
    }
    let parent = clean.rsplit_once('/').map(|(head, _)| head).unwrap_or("");
    Some(if parent.is_empty() {
        "/".to_string()
    } else {
        parent.to_string()
    })
}

/// `POST /api/convert/ftp/browse`: one folder, folders first, as the UI lists it.
pub fn browse(ip: &str, port: u16, login: &Login, path: &str) -> Result<Value> {
    let target = clean_path(path);
    let mut stream = connect(ip, port, login)?;
    stream.cwd(&target).map_err(|e| anyhow!("cd {target}: {e}"))?;
    let entries = stream.list(None)?;
    let _ = stream.quit();

    let mut files: Vec<Value> = entries
        .iter()
        .filter_map(|line| suppaftp::list::File::try_from(line.as_str()).ok())
        .filter(|file| file.name() != "." && file.name() != "..")
        .map(|file| {
            json!({
                "name": file.name(),
                "isDir": file.is_directory(),
                "size": file.size(),
                "mtime": file
                    .modified()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0),
            })
        })
        .collect();
    files.sort_by(|a, b| {
        let dir = b["isDir"].as_bool().cmp(&a["isDir"].as_bool());
        dir.then_with(|| {
            a["name"]
                .as_str()
                .unwrap_or_default()
                .cmp(b["name"].as_str().unwrap_or_default())
        })
    });

    Ok(json!({
        "success": true,
        "path": target,
        "parent": parent_of(&target),
        "files": files,
    }))
}

pub fn make_dir(ip: &str, port: u16, login: &Login, path: &str) -> Result<()> {
    let mut stream = connect(ip, port, login)?;
    stream.mkdir(clean_path(path))?;
    let _ = stream.quit();
    Ok(())
}

/// Removes a file, or a folder and everything in it.
pub fn remove(ip: &str, port: u16, login: &Login, path: &str, is_dir: bool) -> Result<()> {
    let target = clean_path(path);
    if target == "/" {
        return Err(anyhow!("refusing to delete the root of the console's filesystem"));
    }
    let mut stream = connect(ip, port, login)?;
    let result = if is_dir {
        remove_tree(&mut stream, &target)
    } else {
        stream.rm(&target).map_err(Into::into)
    };
    let _ = stream.quit();
    result
}

/// A folder, depth first: the console's daemon only removes empty ones.
fn remove_tree(stream: &mut FtpStream, path: &str) -> Result<()> {
    let entries = stream.list(Some(path))?;
    for line in entries {
        let Ok(file) = suppaftp::list::File::try_from(line.as_str()) else {
            continue;
        };
        if file.name() == "." || file.name() == ".." {
            continue;
        }
        let child = format!("{}/{}", path.trim_end_matches('/'), file.name());
        if file.is_directory() {
            remove_tree(stream, &child)?;
        } else {
            stream.rm(&child)?;
        }
    }
    stream.rmdir(path)?;
    Ok(())
}

/// Move or rename, which on FTP is the same thing: RNFR then RNTO.
pub fn rename(ip: &str, port: u16, login: &Login, from: &str, to: &str) -> Result<()> {
    let (from, to) = (clean_path(from), clean_path(to));
    if from == to {
        return Err(anyhow!("source and destination are identical"));
    }
    let mut stream = connect(ip, port, login)?;
    let result = stream.rename(&from, &to).map_err(Into::into);
    let _ = stream.quit();
    result
}

/// How much a folder holds, and how many files: what the UI's size column asks
/// for. Walks the tree, as the console gives no total.
pub fn disk_usage(ip: &str, port: u16, login: &Login, path: &str) -> Result<(u64, u64)> {
    let mut stream = connect(ip, port, login)?;
    let total = walk_size(&mut stream, &clean_path(path));
    let _ = stream.quit();
    total
}

fn walk_size(stream: &mut FtpStream, path: &str) -> Result<(u64, u64)> {
    let mut bytes = 0_u64;
    let mut count = 0_u64;
    for line in stream.list(Some(path))? {
        let Ok(file) = suppaftp::list::File::try_from(line.as_str()) else {
            continue;
        };
        if file.name() == "." || file.name() == ".." {
            continue;
        }
        let child = format!("{}/{}", path.trim_end_matches('/'), file.name());
        if file.is_directory() {
            let (child_bytes, child_count) = walk_size(stream, &child)?;
            bytes += child_bytes;
            count += child_count;
        } else {
            bytes += file.size() as u64;
            count += 1;
        }
    }
    Ok((bytes, count))
}

/// Unix permissions, through the SITE CHMOD the console's daemon supports.
pub fn chmod(ip: &str, port: u16, login: &Login, path: &str, mode: &str) -> Result<()> {
    if mode.len() < 3 || mode.len() > 4 || !mode.bytes().all(|b| (b'0'..=b'7').contains(&b)) {
        return Err(anyhow!("mode must be an octal value like 755"));
    }
    let mut stream = connect(ip, port, login)?;
    let result = stream
        .site(format!("CHMOD {mode} {}", clean_path(path)))
        .map(|_| ())
        .map_err(Into::into);
    let _ = stream.quit();
    result
}

/// Whether a path is a folder - the one thing a listing of the parent answers
/// and the UI needs before it decides how to delete something.
pub fn is_dir(ip: &str, port: u16, login: &Login, path: &str) -> Result<bool> {
    let mut stream = connect(ip, port, login)?;
    let kind = stream.cwd(clean_path(path)).is_ok();
    let _ = stream.quit();
    Ok(kind)
}

// ── Reading files, and the PS4's packages ──────────────────────────────────

/// One file off the console, in memory. `max_bytes` is what the caller is
/// willing to hold: the console answers with whatever it has, and a 60 GB
/// package is not something to read into a buffer by accident.
pub fn download(ip: &str, port: u16, login: &Login, remote: &str, max_bytes: u64) -> Result<Vec<u8>> {
    let remote = clean_path(remote);
    let mut stream = connect(ip, port, login)?;
    let result = (|| {
        stream.transfer_type(suppaftp::types::FileType::Binary)?;
        // SIZE before the transfer, so an unexpectedly large file is refused
        // instead of filling this process's memory.
        if let Ok(size) = stream.size(&remote) {
            if size as u64 > max_bytes {
                return Err(anyhow!("{remote} is larger than this read allows ({size} bytes)"));
            }
        }
        Ok(stream.retr_as_buffer(&remote)?.into_inner())
    })();
    let _ = stream.quit();
    result
}

/// The PS4 packages that can be carried over to a PS5, with their sizes: an
/// installed game keeps its own `app.pkg` (its update a `patch.pkg`), and a
/// disc game keeps none - which is why a title with no package is left out.
pub fn ps4_packages(ip: &str, port: u16, login: &Login) -> Result<Vec<(String, u64, u64)>> {
    let mut stream = connect(ip, port, login)?;
    let result = (|| -> Result<Vec<(String, u64, u64)>> {
        // SIZE is refused in text mode.
        stream.transfer_type(suppaftp::types::FileType::Binary)?;
        let entries = stream.list(Some("/user/app"))?;
        let titles: Vec<String> = entries
            .iter()
            .filter_map(|line| suppaftp::list::File::try_from(line.as_str()).ok())
            .filter(|file| file.is_directory())
            .map(|file| file.name().to_string())
            .filter(|name| p5_domain::library::is_valid_title_id(name))
            .collect();
        let mut out = Vec::new();
        for title in titles {
            let app = stream
                .size(format!("/user/app/{title}/app.pkg"))
                .map(|size| size as u64)
                .unwrap_or(0);
            if app == 0 {
                continue;
            }
            let patch = stream
                .size(format!("/user/patch/{title}/patch.pkg"))
                .map(|size| size as u64)
                .unwrap_or(0);
            out.push((title, app, patch));
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(out)
    })();
    let _ = stream.quit();
    result
}

/// Copies a folder from this machine onto the console, keeping its shape.
/// `skip_top` are folders not to send from the top level: a save the console
/// made already holds its own `sce_sys`, and another console's would put the
/// wrong metadata there.
pub fn upload_tree(
    ip: &str,
    port: u16,
    login: &Login,
    local: &std::path::Path,
    remote: &str,
    skip_top: &[&str],
    each: &(dyn Fn(&str) + Send + Sync),
) -> Result<u64> {
    let mut stream = connect(ip, port, login)?;
    let result = (|| {
        stream.transfer_type(suppaftp::types::FileType::Binary)?;
        walk_up(&mut stream, local, &clean_path(remote), skip_top, each)
    })();
    let _ = stream.quit();
    result
}

fn walk_up(
    stream: &mut FtpStream,
    local: &std::path::Path,
    remote: &str,
    skip_top: &[&str],
    each: &(dyn Fn(&str) + Send + Sync),
) -> Result<u64> {
    ensure_dir(stream, remote)?;
    let mut sent = 0;
    let mut entries: Vec<_> = std::fs::read_dir(local)?.flatten().collect();
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for entry in entries {
        let name = entry.file_name().to_string_lossy().to_string();
        let meta = entry.metadata()?;
        let there = format!("{}/{name}", remote.trim_end_matches('/'));
        if meta.is_dir() {
            if skip_top.contains(&name.as_str()) {
                continue;
            }
            sent += walk_up(stream, &entry.path(), &there, &[], each)?;
        } else if meta.is_file() {
            stream.cwd(remote)?;
            let mut file = std::fs::File::open(entry.path())?;
            stream.put_file(&name, &mut file)?;
            sent += 1;
            each(&there);
        }
    }
    Ok(sent)
}

/// Writes one file's bytes onto the console, which is how a single rewritten
/// file goes back without a folder around it.
pub fn put_bytes(
    ip: &str,
    port: u16,
    login: &Login,
    bytes: &[u8],
    dest_dir: &str,
    file_name: &str,
) -> Result<u64> {
    let dest_dir = clean_path(dest_dir);
    let mut stream = connect(ip, port, login)?;
    let result = (|| -> Result<u64> {
        stream.transfer_type(suppaftp::types::FileType::Binary)?;
        ensure_dir(&mut stream, &dest_dir)?;
        stream.cwd(&dest_dir)?;
        let mut reader = std::io::Cursor::new(bytes);
        Ok(stream.put_file(file_name, &mut reader)?)
    })();
    let _ = stream.quit();
    result
}

/// Copies a folder off the console onto this machine, keeping its shape.
/// `each` is called with every file as it lands, so a job can count them.
pub fn download_tree(
    ip: &str,
    port: u16,
    login: &Login,
    remote: &str,
    local: &std::path::Path,
    each: &(dyn Fn(&str, u64) + Send + Sync),
) -> Result<(u64, u64)> {
    let mut stream = connect(ip, port, login)?;
    let result = (|| {
        stream.transfer_type(suppaftp::types::FileType::Binary)?;
        walk_down(&mut stream, &clean_path(remote), local, each)
    })();
    let _ = stream.quit();
    result
}

/// One folder, and then the folders in it.
fn walk_down(
    stream: &mut FtpStream,
    remote: &str,
    local: &std::path::Path,
    each: &(dyn Fn(&str, u64) + Send + Sync),
) -> Result<(u64, u64)> {
    std::fs::create_dir_all(local)?;
    let mut files = 0_u64;
    let mut bytes = 0_u64;
    // The whole listing first: the reads below use the same connection.
    let entries: Vec<(String, bool, u64)> = stream
        .list(Some(remote))?
        .iter()
        .filter_map(|line| suppaftp::list::File::try_from(line.as_str()).ok())
        .filter(|file| file.name() != "." && file.name() != "..")
        .map(|file| (file.name().to_string(), file.is_directory(), file.size() as u64))
        .collect();
    for (name, is_dir, size) in entries {
        let child = format!("{}/{name}", remote.trim_end_matches('/'));
        let here = local.join(&name);
        if is_dir {
            let (deeper_files, deeper_bytes) = walk_down(stream, &child, &here, each)?;
            files += deeper_files;
            bytes += deeper_bytes;
        } else {
            let got = stream.retr_as_buffer(&child)?.into_inner();
            std::fs::write(&here, &got)?;
            files += 1;
            bytes += got.len() as u64;
            each(&child, size.max(got.len() as u64));
        }
    }
    Ok((files, bytes))
}

/// Copies one file straight from one console to another: what comes down the
/// first connection goes up the second, so a game never lands on this
/// machine. `sent` is called as the bytes go.
pub fn copy_between(
    from: (&str, u16, &Login),
    to: (&str, u16, &Login),
    source: &str,
    dest_dir: &str,
    file_name: &str,
    sent: &(dyn Fn(u64) + Send + Sync),
) -> Result<u64> {
    let source = clean_path(source);
    let dest_dir = clean_path(dest_dir);
    let mut reader = connect(from.0, from.1, from.2)?;
    let mut writer = connect(to.0, to.1, to.2)?;
    let result = (|| -> Result<u64> {
        reader.transfer_type(suppaftp::types::FileType::Binary)?;
        writer.transfer_type(suppaftp::types::FileType::Binary)?;
        ensure_dir(&mut writer, &dest_dir)?;
        writer.cwd(&dest_dir)?;
        // Both streams are open at once: the upload reads from the download.
        let copied = reader.retr(&source, |stream| {
            let mut counted = CountingRead {
                inner: stream,
                done: 0,
                sent,
            };
            // The upload's own failure is reported as the read's, because
            // that is where this closure can raise it.
            writer
                .put_file(file_name, &mut counted)
                .map_err(|e| suppaftp::FtpError::ConnectionError(std::io::Error::other(e.to_string())))
        })?;
        Ok(copied)
    })();
    let _ = reader.quit();
    let _ = writer.quit();
    result
}

/// How big a file on a console is, which is what a copy's progress needs.
pub fn size_of(ip: &str, port: u16, login: &Login, path: &str) -> Result<u64> {
    let mut stream = connect(ip, port, login)?;
    let result = (|| -> Result<u64> {
        stream.transfer_type(suppaftp::types::FileType::Binary)?;
        Ok(stream.size(clean_path(path))? as u64)
    })();
    let _ = stream.quit();
    result
}

/// A reader over somebody else's reader that says how much went through.
struct CountingRead<'a, 'b> {
    inner: &'a mut dyn std::io::Read,
    done: u64,
    sent: &'b (dyn Fn(u64) + Send + Sync),
}

impl std::io::Read for CountingRead<'_, '_> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let read = self.inner.read(buffer)?;
        if read > 0 {
            self.done += read as u64;
            (self.sent)(self.done);
        }
        Ok(read)
    }
}

/// Sends one file to the console, making the folders it needs on the way.
/// `sent` is called as the bytes go, which is the only progress FTP gives.
pub fn upload(
    ip: &str,
    port: u16,
    login: &Login,
    local: &std::path::Path,
    dest_dir: &str,
    file_name: &str,
    sent: &(dyn Fn(u64) + Send + Sync),
) -> Result<u64> {
    let dest_dir = clean_path(dest_dir);
    let mut file = std::fs::File::open(local)?;
    let mut stream = connect(ip, port, login)?;
    let result = (|| -> Result<u64> {
        stream.transfer_type(suppaftp::types::FileType::Binary)?;
        ensure_dir(&mut stream, &dest_dir)?;
        stream.cwd(&dest_dir)?;
        let mut counted = Counting {
            inner: &mut file,
            done: 0,
            sent,
        };
        Ok(stream.put_file(file_name, &mut counted)?)
    })();
    let _ = stream.quit();
    result
}

/// One file off the console onto this machine, written as it arrives: a game
/// is far too large to hold in memory, which is what `download` is for.
/// `got` is called with the bytes so far, for the job's progress.
pub fn download_to(
    ip: &str,
    port: u16,
    login: &Login,
    remote: &str,
    local: &std::path::Path,
    got: &(dyn Fn(u64) + Send + Sync),
) -> Result<u64> {
    use std::io::Write;
    let remote = clean_path(remote);
    if let Some(folder) = local.parent() {
        std::fs::create_dir_all(folder)?;
    }
    let mut file = std::fs::File::create(local)?;
    let mut stream = connect(ip, port, login)?;
    let result = (|| -> Result<u64> {
        stream.transfer_type(suppaftp::types::FileType::Binary)?;
        let written = stream.retr(&remote, |reader| {
            let mut done = 0_u64;
            let mut buffer = [0_u8; 64 * 1024];
            loop {
                let read =
                    std::io::Read::read(reader, &mut buffer).map_err(suppaftp::FtpError::ConnectionError)?;
                if read == 0 {
                    break;
                }
                file.write_all(&buffer[..read])
                    .map_err(suppaftp::FtpError::ConnectionError)?;
                done += read as u64;
                got(done);
            }
            Ok(done)
        })?;
        Ok(written)
    })();
    let _ = stream.quit();
    if result.is_err() {
        // A half-written file is worse than none: the next run would skip it.
        let _ = std::fs::remove_file(local);
    }
    result
}

/// Sends an incoming request body directly to FTP without staging it on disk.
pub fn upload_reader<R: std::io::Read>(
    ip: &str,
    port: u16,
    login: &Login,
    reader: &mut R,
    dest_dir: &str,
    file_name: &str,
) -> Result<u64> {
    let mut stream = connect(ip, port, login)?;
    let result = (|| -> Result<u64> {
        stream.transfer_type(suppaftp::types::FileType::Binary)?;
        ensure_dir(&mut stream, &clean_path(dest_dir))?;
        stream.cwd(clean_path(dest_dir))?;
        Ok(stream.put_file(file_name, reader)?)
    })();
    let _ = stream.quit();
    result
}

/// The same, onto the end of a file that is already there: an interrupted
/// transfer carries on instead of starting the file again.
pub fn append_reader<R: std::io::Read>(
    ip: &str,
    port: u16,
    login: &Login,
    reader: &mut R,
    dest_dir: &str,
    file_name: &str,
) -> Result<u64> {
    let mut stream = connect(ip, port, login)?;
    let result = (|| -> Result<u64> {
        stream.transfer_type(suppaftp::types::FileType::Binary)?;
        stream.cwd(clean_path(dest_dir))?;
        Ok(stream.append_file(file_name, reader)?)
    })();
    let _ = stream.quit();
    result
}

/// Makes a folder and every folder above it. The console's daemon has no
/// recursive mkdir, and an existing folder is not an error here.
fn ensure_dir(stream: &mut FtpStream, path: &str) -> Result<()> {
    let mut so_far = String::new();
    for part in path.split('/').filter(|part| !part.is_empty()) {
        so_far.push('/');
        so_far.push_str(part);
        if stream.cwd(&so_far).is_ok() {
            continue;
        }
        // Someone else may have made it between the two calls, so a failure
        // here only matters if the folder is still not there.
        let _ = stream.mkdir(&so_far);
        stream
            .cwd(&so_far)
            .map_err(|e| anyhow!("could not make {so_far} on the console: {e}"))?;
    }
    Ok(())
}

/// A reader that says how much has gone through it.
struct Counting<'a> {
    inner: &'a mut std::fs::File,
    done: u64,
    sent: &'a (dyn Fn(u64) + Send + Sync),
}

impl std::io::Read for Counting<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let read = self.inner.read(buffer)?;
        if read > 0 {
            self.done += read as u64;
            (self.sent)(self.done);
        }
        Ok(read)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_is_cleaned_the_way_the_console_wants_it() {
        assert_eq!(clean_path("/data//homebrew/"), "/data/homebrew");
        assert_eq!(clean_path("data/homebrew"), "/data/homebrew");
        assert_eq!(clean_path(""), "/");
        assert_eq!(clean_path("/"), "/");
        assert_eq!(clean_path("/./data/"), "/data");
    }

    #[test]
    fn the_root_has_no_parent_and_everything_else_does() {
        assert_eq!(parent_of("/"), None);
        assert_eq!(parent_of("/data"), Some("/".into()));
        assert_eq!(parent_of("/data/homebrew/game"), Some("/data/homebrew".into()));
    }

    #[test]
    fn the_ftp_port_follows_the_console() {
        assert_eq!(default_port(Some("ps4")), 2121);
        assert_eq!(default_port(Some("ps5")), 2120);
        assert_eq!(default_port(None), 2120);
    }

    #[test]
    fn the_root_is_never_deleted_and_a_bad_mode_is_refused() {
        let login = Login::default();
        // Both checks happen before anything is dialled, so there is nothing
        // to connect to here.
        assert!(remove("10.255.255.1", 2120, &login, "/", true).is_err());
        assert!(chmod("10.255.255.1", 2120, &login, "/data", "77x").is_err());
        assert!(chmod("10.255.255.1", 2120, &login, "/data", "99999").is_err());
    }
}
