//! What a running core holds: the database, one HTTP client, and where this
//! build keeps the web interface and the Forge payload.

use crate::catalogs::Catalogs;
use crate::downloads::Downloads;
use crate::jobs::Jobs;
use crate::news::News;
use crate::remoteplay::Sessions;
use crate::sequences::Runs;
use crate::webrtc_video::Viewers;
use anyhow::Result;
use p5_console::logserver::{Kind, LogServer};
use p5_store::Db;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

/// Where a payload sends its output, and where the kernel log comes in. The
/// console's own defaults; both can be moved while the app runs.
pub const DEFAULT_LOG_PORT: u16 = 8080;
pub const DEFAULT_KERNEL_LOG_PORT: u16 = 3232;

/// How long the same line is held back before it is logged again.
const LOG_REPEAT: Duration = Duration::from_secs(60);

pub struct State {
    pub db: Db,
    /// Payload output, over UDP.
    pub log_server: LogServer,
    /// The kernel log, over TCP.
    pub kernel_log: LogServer,
    pub http: reqwest::Client,
    /// The React build to serve, when this build carries one.
    pub web_dir: Option<PathBuf>,
    /// The PS5 Dump Forge payload to send to a console, when there is one.
    pub forge_elf: Option<PathBuf>,
    /// Where this build keeps the payload library.
    pub payloads_dir: Option<PathBuf>,
    /// The user's own data folder: downloads, work files, games.
    pub user_data_dir: Option<PathBuf>,
    /// The app's own data folder, where fetched tools live.
    pub data_dir: Option<PathBuf>,
    /// The jobs the app is running for the user.
    pub jobs: Jobs,
    /// Downloads, which have their own queue and their own worker.
    pub downloads: Downloads,
    /// The autoload runs this core has done.
    pub runs: Runs,
    /// The marketplace index, and when it was fetched: it changes rarely and
    /// every screen asks for it.
    pub store_index: std::sync::Mutex<Option<(std::time::Instant, serde_json::Value)>>,
    /// The catalogs this app reads but does not own: the FPKGi hub, and the
    /// ones a user added.
    pub catalogs: Catalogs,
    /// What the "New" feed has seen in those catalogs.
    pub news: News,
    /// The short-lived URLs a console downloads a package from: a token, the
    /// file it names, and when it stops working.
    pub pkg_links: std::sync::Mutex<Vec<(String, PathBuf, std::time::Instant)>>,
    /// What save is mounted on which console, which only this app knows: the
    /// payload holds one at a time and does not say which.
    pub mounted: std::sync::Mutex<std::collections::HashMap<String, serde_json::Value>>,
    /// The release that carries the app bundles, and when it was read.
    pub update_feed: std::sync::Mutex<Option<(std::time::Instant, Vec<serde_json::Value>)>>,
    /// The Remote Play sessions this core holds, one per console.
    pub sessions: Sessions,
    /// The browsers watching those sessions, one peer connection each.
    pub viewers: Viewers,
    /// The last line logged, so a failure that repeats five times a second
    /// does not fill the log table and hammer the disk.
    last_log: std::sync::Mutex<Option<(String, std::time::Instant)>>,
}

#[derive(Default)]
pub struct Config {
    pub db_path: Option<PathBuf>,
    pub web_dir: Option<PathBuf>,
    pub forge_elf: Option<PathBuf>,
    pub payloads_dir: Option<PathBuf>,
    pub user_data_dir: Option<PathBuf>,
    pub data_dir: Option<PathBuf>,
}

impl State {
    pub fn new(config: Config) -> Result<Arc<Self>> {
        let data_dir = config.data_dir.clone().or_else(|| {
            config
                .db_path
                .as_ref()
                .and_then(|p| p.parent().map(std::path::Path::to_path_buf))
        });
        let db = match &config.db_path {
            Some(path) => Db::open(path)?,
            None => Db::memory()?,
        };
        Ok(Arc::new(Self {
            db,
            log_server: LogServer::new(Kind::Udp),
            kernel_log: LogServer::new(Kind::Tcp),
            http: reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(5))
                .build()?,
            web_dir: config.web_dir,
            forge_elf: config.forge_elf,
            payloads_dir: config.payloads_dir,
            user_data_dir: config.user_data_dir,
            data_dir: data_dir.clone(),
            jobs: Jobs::default(),
            downloads: Downloads::load(data_dir.map(|path| path.join("torrent-queue.json"))),
            runs: Runs::default(),
            store_index: std::sync::Mutex::new(None),
            catalogs: Catalogs::default(),
            news: News::default(),
            pkg_links: std::sync::Mutex::new(Vec::new()),
            mounted: std::sync::Mutex::new(std::collections::HashMap::new()),
            update_feed: std::sync::Mutex::new(None),
            sessions: Sessions::default(),
            viewers: Viewers::default(),
            last_log: std::sync::Mutex::new(None),
        }))
    }
}

impl State {
    /// One line in the app's own log, which the Logs tab reads, and in the
    /// process log at the same time - so a container's output and the UI tell
    /// the same story.
    pub fn log(&self, level: &str, message: impl AsRef<str>) {
        let message = message.as_ref();
        if self.repeated(level, message) {
            return;
        }
        match level {
            "error" => tracing::error!("{message}"),
            "warn" => tracing::warn!("{message}"),
            _ => tracing::info!("{message}"),
        }
        if let Err(e) = self.db.log(level, message) {
            tracing::warn!("could not write that line to the log table: {e}");
        }
    }

    /// True when this exact line went out less than `LOG_REPEAT` ago. A loop
    /// still shows up, once a minute, instead of thousands of times.
    fn repeated(&self, level: &str, message: &str) -> bool {
        let line = format!("{level}\u{0}{message}");
        let Ok(mut last) = self.last_log.lock() else {
            return false;
        };
        let now = std::time::Instant::now();
        if let Some((previous, at)) = last.as_ref() {
            if previous == &line && now.duration_since(*at) < LOG_REPEAT {
                return true;
            }
        }
        *last = Some((line, now));
        false
    }
}

/// The type every handler takes.
pub type Shared = axum::extract::State<Arc<State>>;

#[cfg(test)]
mod tests {
    use super::{Config, State};

    #[test]
    fn a_line_that_repeats_is_written_once() {
        let state = State::new(Config::default()).unwrap();
        for _ in 0..100 {
            state.log("warn", "Takion failed to send raw: Bad file descriptor");
        }
        state.log("warn", "something else");
        let lines = state.db.logs(10, 0, None).unwrap();
        assert_eq!(lines.len(), 2);
    }
}
