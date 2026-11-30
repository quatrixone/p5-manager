//! The core as the phone's own server. The Android app loads this library,
//! starts it on a loopback port and points its WebView at it, so the phone
//! runs the very same code as the desktop and the container - including the
//! same web interface, which the app hands over as a directory.

// An unwrap inside a test is how that test asserts; the lint is there for the
// paths that ship.
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]

use anyhow::Result;
use p5_api::{app, Config, State};
use std::path::PathBuf;
use std::sync::OnceLock;

struct Running {
    port: u16,
    _runtime: tokio::runtime::Runtime,
}

static RUNNING: OnceLock<Running> = OnceLock::new();

/// Starts the core once and answers with the port it listens on. Calling it
/// again just returns that port: an Android activity is recreated often, and a
/// second server on a second port would be a second app.
pub fn start(data_dir: PathBuf, web_dir: Option<PathBuf>) -> Result<u16> {
    if let Some(running) = RUNNING.get() {
        return Ok(running.port);
    }
    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    let state = State::new(Config {
        db_path: Some(data_dir.join("p5manager.db")),
        web_dir,
        // The phone carries no Forge payload; Forge is started from the
        // console or from a desktop P5 Manager.
        forge_elf: None,
        payloads_dir: Some(data_dir.join("payloads")),
        user_data_dir: Some(data_dir.clone()),
        data_dir: Some(data_dir.clone()),
    })?;
    let listener = runtime.block_on(async { tokio::net::TcpListener::bind(("127.0.0.1", 0)).await })?;
    let port = listener.local_addr()?.port();
    runtime.spawn(async move {
        if let Err(e) = axum::serve(listener, app(state)).await {
            tracing::error!("the core stopped: {e}");
        }
    });
    let _ = RUNNING.set(Running {
        port,
        _runtime: runtime,
    });
    Ok(port)
}

#[cfg(target_os = "android")]
mod android {
    use super::start;
    use jni::objects::{JClass, JString};
    use jni::sys::jint;
    use jni::JNIEnv;
    use std::path::PathBuf;

    /// `com.p5manager.app.core.Core.start(dataDir, webDir)` - the port, or 0
    /// when it could not start (the reason goes to logcat).
    #[no_mangle]
    pub extern "system" fn Java_com_p5manager_app_core_Core_start(
        mut env: JNIEnv,
        _class: JClass,
        data_dir: JString,
        web_dir: JString,
    ) -> jint {
        let _ = tracing_subscriber::fmt::try_init();
        // The closure borrows the environment to read a string, so it is mut.
        let mut read = |value: JString| -> Option<PathBuf> {
            env.get_string(&value)
                .ok()
                .map(|s| PathBuf::from(String::from(s)))
                .filter(|p| !p.as_os_str().is_empty())
        };
        let data = match read(data_dir) {
            Some(path) => path,
            None => {
                tracing::error!("no data directory given");
                return 0;
            }
        };
        match start(data, read(web_dir)) {
            Ok(port) => port as jint,
            Err(e) => {
                tracing::error!("the core did not start: {e}");
                0
            }
        }
    }
}
