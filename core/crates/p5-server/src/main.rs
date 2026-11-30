//! The core as a program: the self-hosted server and the desktop app's engine.
//!
//!   p5core [--port 3001] [--db <file>] [--web <dir>] [--forge-elf <file>]
//!
//! The same defaults as the Node backend reads from its environment, so a
//! Docker image can swap one for the other without changing its compose file.

use anyhow::Result;
use p5_api::{app, Config, State};
use std::path::PathBuf;

#[tokio::main]
async fn main() -> Result<()> {
    // Reqwest and WebRTC enable both Rustls providers through the workspace.
    let _ = rustls::crypto::ring::default_provider().install_default();
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    let mut port: u16 = std::env::var("PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(3001);
    let mut db_path = std::env::var("P5M_DB_DIR")
        .or_else(|_| std::env::var("DATA_DIR"))
        .ok()
        .map(|dir| PathBuf::from(dir).join("p5manager.db"));
    let mut web_dir = std::env::var("P5M_WEB_DIR").ok().map(PathBuf::from);
    let mut forge_elf = std::env::var("P5M_FORGE_ELF").ok().map(PathBuf::from);
    let mut payloads_dir = std::env::var("P5M_PAYLOADS_DIR")
        .ok()
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var("USER_DATA_DIR")
                .ok()
                .map(|dir| PathBuf::from(dir).join("payloads"))
        });

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--port" => port = args.next().and_then(|p| p.parse().ok()).unwrap_or(port),
            "--db" => db_path = args.next().map(PathBuf::from),
            "--web" => web_dir = args.next().map(PathBuf::from),
            "--forge-elf" => forge_elf = args.next().map(PathBuf::from),
            "--payloads" => payloads_dir = args.next().map(PathBuf::from),
            "--help" | "-h" => {
                println!("p5manager [--port N] [--db FILE] [--web DIR] [--forge-elf FILE] [--payloads DIR]");
                return Ok(());
            }
            other => tracing::warn!("ignoring unknown argument {other}"),
        }
    }

    let user_data_dir = std::env::var("USER_DATA_DIR").ok().map(PathBuf::from);
    let state = State::new(Config {
        db_path,
        web_dir: web_dir.clone(),
        forge_elf,
        payloads_dir,
        user_data_dir,
        data_dir: std::env::var("DATA_DIR").ok().map(PathBuf::from),
    })?;
    // The payloads this app builds itself go in the library before anything
    // asks for them: a fresh installation has none otherwise, and the save
    // mounter and the pairing payloads are looked for there.
    p5_api::handlers::payloads::ensure_vendored(&state, false);
    // The two working folders the screens default to, so they are there to
    // browse before anything has been put in them.
    for folder in [
        p5_api::handlers::local::work_dir(&state),
        p5_api::handlers::local::downloads_dir(&state),
    ]
    .into_iter()
    .flatten()
    {
        let _ = std::fs::create_dir_all(folder);
    }
    let listener = tokio::net::TcpListener::bind(("0.0.0.0", port)).await?;
    tracing::info!(
        "P5 Manager core {} on http://0.0.0.0:{port}{}",
        env!("CARGO_PKG_VERSION"),
        match &web_dir {
            Some(dir) => format!(" serving {}", dir.display()),
            None => " (API only - pass --web for the interface)".to_string(),
        }
    );
    axum::serve(listener, app(state)).await?;
    Ok(())
}
