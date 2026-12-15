//! The HTTP layer: the API the React build calls, and that build served from
//! wherever this platform keeps it.

// An unwrap inside a test is how that test asserts; the lint is there for the
// paths that ship.
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]

pub mod builtins;
pub mod catalogs;
pub mod downloads;
pub mod exfat;
pub mod extract;
pub mod handlers;
pub mod jobs;
pub mod keepawake;
pub mod mjpeg;
pub mod news;
pub mod remoteplay;
pub mod reply;
pub mod router;
pub mod sequences;
pub mod state;
pub mod torrent;
pub mod web;
pub mod webrtc_video;

pub use router::router;
pub use state::{Config, State};

/// The whole app as one router, ready to be served or tested. The worker that
/// runs queued jobs starts with it.
pub fn app(state: std::sync::Arc<State>) -> axum::Router {
    jobs::spawn_worker(state.clone());
    downloads::spawn_worker(state.clone());
    sequences::spawn_watcher(state.clone());
    router(state)
}
