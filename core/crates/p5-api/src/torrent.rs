//! Torrents. A magnet link or a `.torrent` is a download like any other, so
//! it goes in the same queue and is reported the same way; what differs is
//! that the bytes come from other people rather than from one server.
//!
//! `librqbit` is the client, where the Node backend has webtorrent. One
//! session holds them all, started when the first torrent is asked for -
//! there is no reason to open a listening port on an installation that never
//! downloads one.

use anyhow::Result;
use std::path::Path;
use std::sync::Arc;
use tokio::sync::OnceCell;

/// The one session, and where it keeps what it is downloading.
static SESSION: OnceCell<Arc<librqbit::Session>> = OnceCell::const_new();

/// The session, started the first time a torrent is asked for.
async fn session(into: &Path, dht_file: &Path) -> Result<Arc<librqbit::Session>> {
    SESSION
        .get_or_try_init(|| async {
            std::fs::create_dir_all(into)?;
            if let Some(parent) = dht_file.parent() {
                std::fs::create_dir_all(parent)?;
            }
            librqbit::Session::new_with_opts(
                into.to_path_buf(),
                librqbit::SessionOptions {
                    dht: Some(librqbit::DhtSessionConfig {
                        persistence: Some(librqbit::dht::DhtPersistenceConfig {
                            config_filename: Some(dht_file.to_path_buf()),
                            ..Default::default()
                        }),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )
            .await
            .map_err(|e| anyhow::anyhow!("the torrent client could not be started: {e}"))
        })
        .await
        .cloned()
}

/// How far along a torrent is.
pub struct Progress {
    pub done: u64,
    pub total: u64,
    pub finished: bool,
    /// What it is called, once the metadata has come.
    pub name: Option<String>,
}

/// Downloads one torrent into a folder, reporting as it goes. `cancelled` is
/// checked between looks, and a cancelled torrent is dropped rather than left
/// running in the background.
pub async fn download(
    link: &str,
    into: &Path,
    dht_file: &Path,
    say: &(dyn Fn(&str) + Send + Sync),
    progress: &(dyn Fn(&Progress) + Send + Sync),
    cancelled: &(dyn Fn() -> bool + Send + Sync),
) -> Result<String> {
    let session = session(into, dht_file).await?;
    say("[torrent] asking for the metadata");
    let added = session
        .add_torrent(
            librqbit::AddTorrent::from_cli_argument(link)?,
            Some(librqbit::AddTorrentOptions {
                output_folder: Some(into.to_string_lossy().to_string()),
                overwrite: true,
                ..Default::default()
            }),
        )
        .await
        .map_err(|e| anyhow::anyhow!("that torrent could not be added: {e}"))?;
    let handle = added
        .into_handle()
        .ok_or_else(|| anyhow::anyhow!("that torrent was already in the list"))?;

    // The metadata first: until it has come, nothing knows how big it is.
    if let Err(error) = handle.wait_until_initialized().await {
        let _ = session.delete(handle.id().into(), false).await;
        return Err(anyhow::anyhow!("that torrent's metadata never came: {error}"));
    }
    let name = handle.name().unwrap_or_else(|| link.chars().take(60).collect());
    say(&format!("[torrent] {name}"));

    loop {
        if cancelled() {
            // Dropped, not left running where nothing can see it.
            let _ = session.delete(handle.id().into(), false).await;
            anyhow::bail!("cancelled");
        }
        let stats = handle.stats();
        let total = stats.total_bytes;
        let done = stats.progress_bytes;
        progress(&Progress {
            done,
            total,
            finished: stats.finished,
            name: Some(name.clone()),
        });
        if stats.finished {
            say(&format!("[torrent] {name}: {:.2} GB, done", total as f64 / 1e9));
            return Ok(name);
        }
        if let Some(error) = stats.error {
            let _ = session.delete(handle.id().into(), false).await;
            anyhow::bail!("{name}: {error}");
        }
        tokio::time::sleep(std::time::Duration::from_millis(750)).await;
    }
}
