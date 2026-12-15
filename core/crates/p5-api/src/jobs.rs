//! The jobs the app runs for the user, and the one worker that runs them. The
//! rules live in `p5_domain::queue`; this is what turns a waiting job into
//! work: today a conversion, through PS5 Dump Forge, on the console or on this
//! machine. One at a time, because that is how long a game takes either way.

use crate::state::State;
use p5_domain::forge_cli::Event;
use p5_domain::queue::{Job, Queue, Status};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

/// The queues the UI knows, by the key it reads them under.
pub const QUEUE_KINDS: &[&str] = &[
    "convert", "extract", "upload", "download", "install", "ps4-game", "save",
];

/// Every job in the app, in one list. The UI shows them grouped by kind, so
/// the kind travels on the job rather than in four separate lists.
#[derive(Default)]
pub struct Jobs {
    queue: Mutex<Queue>,
    next_id: Mutex<u64>,
}

impl Jobs {
    pub fn with<T>(&self, f: impl FnOnce(&mut Queue) -> T) -> T {
        let mut queue = self.queue.lock().unwrap_or_else(|p| p.into_inner());
        f(&mut queue)
    }

    pub fn add(&self, kind: &str, title: &str, request: Value) -> String {
        let id = {
            let mut next = self.next_id.lock().unwrap_or_else(|p| p.into_inner());
            *next += 1;
            format!("{kind}-{next}")
        };
        let job = Job::new(kind, title, request, id.clone(), p5_domain::bundle::now_iso8601());
        self.with(|queue| queue.add(job));
        id
    }

    /// A job that is already running, for work a handler does itself rather
    /// than leaving to the worker: it goes in as Running under the same lock,
    /// so the worker never picks it up and fails on a kind it cannot run.
    pub fn add_running(&self, kind: &str, title: &str, request: Value) -> String {
        let id = self.add(kind, title, request);
        self.with(|queue| {
            if let Some(job) = queue.get_mut(&id) {
                job.status = Status::Running;
                job.stage = Some("starting".into());
            }
        });
        id
    }

    /// How such a job ends: what the handler answers decides it.
    pub fn finish(&self, id: &str, outcome: Result<(), String>) {
        self.with(|queue| {
            if let Some(job) = queue.get_mut(id) {
                match outcome {
                    Ok(()) => {
                        job.status = Status::Completed;
                        job.progress = Some(100);
                        job.stage = Some("done".into());
                    }
                    Err(error) => {
                        job.status = Status::Failed;
                        job.error = Some(error);
                    }
                }
            }
        });
    }

    /// What `GET /api/convert/queue/all` answers: every queue, the jobs in
    /// each, and which of them are paused.
    pub fn snapshot_all(&self) -> Value {
        self.with(|queue| {
            let mut out = serde_json::Map::new();
            let mut paused = serde_json::Map::new();
            for kind in QUEUE_KINDS {
                let items: Vec<Value> = queue
                    .ordered()
                    .iter()
                    .filter(|job| job.kind == *kind)
                    .map(|job| job.to_json())
                    .collect();
                out.insert(
                    (*kind).to_string(),
                    json!({ "paused": queue.paused, "items": items }),
                );
                paused.insert((*kind).to_string(), json!(queue.paused));
            }
            let all: Vec<Value> = queue.ordered().iter().map(|job| job.to_json()).collect();
            out.insert("all".into(), Value::Array(all));
            out.insert("paused".into(), Value::Object(paused));
            Value::Object(out)
        })
    }
}

/// Starts the one worker. It wakes twice a second, takes the next waiting job
/// and runs it; a paused queue or a job already running means it goes back to
/// sleep. Dropping the core ends it with the runtime.
pub fn spawn_worker(state: Arc<State>) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            let next = state.jobs.with(|queue| {
                queue
                    .next_queued()
                    .map(|job| (job.id.clone(), job.request.clone()))
            });
            let Some((id, request)) = next else { continue };
            state.jobs.with(|queue| {
                if let Some(job) = queue.get_mut(&id) {
                    job.status = Status::Running;
                    job.stage = Some("starting".into());
                }
            });
            let outcome = run(&state, &id, &request).await;
            state.jobs.with(|queue| {
                if let Some(job) = queue.get_mut(&id) {
                    // A job the user cancelled while it ran keeps that answer.
                    if job.status == Status::Running {
                        match &outcome {
                            Ok(()) => {
                                job.status = Status::Completed;
                                job.progress = Some(100);
                                job.stage = Some("done".into());
                            }
                            Err(error) => {
                                job.status = Status::Failed;
                                job.error = Some(error.to_string());
                            }
                        }
                    }
                }
            });
            match &outcome {
                Ok(()) => state.log("info", format!("Job {id} finished")),
                Err(e) => state.log("error", format!("Job {id} failed: {e}")),
            }
        }
    });
}

/// One job, by kind. Only conversions for now; the rest answer as such rather
/// than sitting in the queue forever.
async fn run(state: &Arc<State>, id: &str, request: &Value) -> anyhow::Result<()> {
    let kind = state
        .jobs
        .with(|queue| queue.get(id).map(|job| job.kind.clone()))
        .unwrap_or_default();
    match kind.as_str() {
        "convert" => convert(state, id, request).await,
        "extract" => extract(state, id, request).await,
        "upload" => upload(state, id, request).await,
        "catalog" => catalog(state, id, request).await,
        "install" => install(state, id, request).await,
        "ps4-game" => carry_ps4_game(state, id, request).await,
        other => Err(anyhow::anyhow!("{other} jobs are not in the Rust core yet")),
    }
}

/// A PS4 game onto a PS5: its package straight from one console's FTP server
/// to the other's, and then ShadowMount told to scan the folder it landed in.
async fn carry_ps4_game(state: &Arc<State>, id: &str, request: &Value) -> anyhow::Result<()> {
    let field = |key: &str| {
        request
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let (from_ip, to_ip, title, folder) = (field("from_ip"), field("ip"), field("title"), field("folder"));
    // Neither console may fall asleep in the middle of this: the hold ends
    // when the job does, however it ends.
    let _awake = crate::keepawake::hold_all(state, &[&from_ip, &to_ip]).await;
    let into = format!("{}/{title}", folder.trim_end_matches('/'));
    let (from_port, from_login) = crate::handlers::files::connection(state, &from_ip);
    let (to_port, to_login) = crate::handlers::files::connection(state, &to_ip);
    let say = |line: String| {
        state.jobs.with(|queue| {
            if let Some(job) = queue.get_mut(id) {
                job.say(&line);
            }
        });
    };

    // The game, and its update when it has one. Nothing is parked here: what
    // comes down one connection goes up the other.
    let mut copied = 0_u64;
    let mut files = 0_u64;
    let mut landed: Vec<String> = Vec::new();
    let want_install = request.get("install").and_then(Value::as_bool) == Some(true);
    let to_is_ps4 = crate::handlers::library::is_ps4(state, &to_ip);
    for (what, source, name) in [
        ("Game", format!("/user/app/{title}/app.pkg"), "app.pkg"),
        ("Update", format!("/user/patch/{title}/patch.pkg"), "patch.pkg"),
    ] {
        let (probe_ip, probe_login, probe_path) = (from_ip.clone(), from_login.clone(), source.clone());
        let probed = tokio::task::spawn_blocking(move || {
            p5_console::ftp::size_of(&probe_ip, from_port, &probe_login, &probe_path)
        })
        .await?;
        // A console that refuses the connection is not a console without the
        // file, and the two used to read the same.
        if let (Err(e), "Game") = (&probed, what) {
            anyhow::bail!(
                "could not read {source} on {from_ip} over FTP: {e}. Is GoldHEN FTP running there?"
            );
        }
        let total = probed.unwrap_or(0);
        if total == 0 {
            if what == "Game" {
                // A disc game keeps no package of its own, so there is
                // nothing to carry over.
                anyhow::bail!("{source} is not on the PS4");
            }
            continue;
        }
        state.jobs.with(|queue| {
            if let Some(job) = queue.get_mut(id) {
                job.stage = Some(format!("copying {}", what.to_lowercase()));
            }
        });
        say(format!(
            "{what}: {:.2} GB -> {to_ip}:{into}/{name}",
            total as f64 / 1e9
        ));
        let (for_progress, job_id) = (state.clone(), id.to_string());
        let sent = move |done: u64| {
            let percent = p5_domain::download::percent_done(done, total, false);
            for_progress.jobs.with(|queue| {
                if let Some(job) = queue.get_mut(&job_id) {
                    job.progress = Some(percent);
                }
            });
        };
        let (a, b, c, d) = (
            from_ip.clone(),
            from_login.clone(),
            to_ip.clone(),
            to_login.clone(),
        );
        let (path, dir, file) = (source.clone(), into.clone(), name.to_string());
        let bytes = tokio::task::spawn_blocking(move || {
            p5_console::ftp::copy_between((&a, from_port, &b), (&c, to_port, &d), &path, &dir, &file, &sent)
        })
        .await??;
        copied += bytes;
        files += 1;
        landed.push(name.to_string());
        say(format!("{what}: {:.2} GB copied", bytes as f64 / 1e9));
    }

    // A PS4 has no ShadowMount: there the package is only copied, and the
    // console still plays the title it has installed.
    if to_is_ps4 {
        say(format!(
            "Copied to {into} - a PS4 has no ShadowMount, so nothing was registered there"
        ));
    } else if want_install {
        // An installed title is registered by the console itself, so there is
        // nothing for ShadowMount to scan.
        say("Installing it on the console, so ShadowMount is not involved".into());
    } else {
        // ShadowMount plays what it finds in the folders it scans, so the game is
        // only listed once its folder is one of them. Its settings go back whole
        // - only the scan paths differ - because it checks every field it knows.
        state.jobs.with(|queue| {
            if let Some(job) = queue.get_mut(id) {
                job.stage = Some("telling ShadowMount to scan the folder".into());
            }
        });
        let port = crate::handlers::library::shadowmount_port(state);
        let settings = p5_console::shadowmount::get(&state.http, &to_ip, port, "/settings").await;
        match settings {
            Ok(settings) => {
                let paths: Vec<Value> = settings
                    .get("scan_paths")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let known = paths.iter().any(|path| path.as_str() == Some(&folder));
                if known {
                    say("The folder is already one ShadowMount scans".into());
                } else {
                    let mut update = settings.clone();
                    if let Some(update) = update.as_object_mut() {
                        // What it derives itself is not something to send back.
                        update.remove("status");
                        update.remove("scan_path_count");
                        let mut paths = paths;
                        paths.push(json!(folder));
                        update.insert("scan_paths".into(), Value::Array(paths));
                    }
                    match p5_console::shadowmount::call(
                        &state.http,
                        &to_ip,
                        port,
                        "/settings/update",
                        update,
                        std::time::Duration::from_secs(60),
                    )
                    .await
                    {
                        Ok(_) => say(format!("{folder} is now one of ShadowMount's scan paths")),
                        Err(e) => say(format!(
                            "Copied, but ShadowMount would not take the scan path: {e} - add {folder} on the console"
                        )),
                    }
                }
            }
            Err(e) => say(format!(
                "Copied, but ShadowMount did not answer ({e}) - add {folder} to its scan paths on the console"
            )),
        }
    }
    say(format!(
        "{files} file(s), {:.2} GB, in {into}",
        copied as f64 / 1e9
    ));
    // "and install": the console installs the package it was just handed, so
    // the title is its own - playable from that drive, and visible in the
    // console's library rather than only in ShadowMount's.
    let mut installed = true;
    if want_install {
        if to_is_ps4 {
            // RPI installs from a URL, not from a path on the PS4 itself.
            installed = false;
            say(format!(
                "{to_ip} is a PS4: install {into}/app.pkg there with Remote Package Installer"
            ));
        } else {
            for name in &landed {
                state.jobs.with(|queue| {
                    if let Some(job) = queue.get_mut(id) {
                        job.stage = Some(format!("installing {name} on {to_ip}"));
                        job.progress = Some(0);
                    }
                });
                // Dump Forge on the console hands the package to Sony's own
                // installer, so nothing has to be set up for this; the
                // installer payload stays for a console without Forge.
                let forge = convert_on_console(
                    state,
                    id,
                    &to_ip,
                    // Forge's start_job takes the request in a "request" field.
                    &json!({ "request": {
                        "source": "",
                        "format": "folder",
                        "output": "",
                        "install": format!("{into}/{name}"),
                    } }),
                )
                .await;
                if let Err(e) = forge {
                    say(format!(
                        "Dump Forge did not install {name} ({e}); trying the installer payload"
                    ));
                    let plan = crate::handlers::queue::plan_install(
                        state,
                        &json!({
                            "ip": to_ip,
                            "source_kind": "ftp",
                            "source_remote_path": format!("{into}/{name}"),
                            "pkg_name": name,
                        }),
                    )
                    .map_err(|e| anyhow::anyhow!("copied to {into}, but the install could not start: {e}"))?;
                    install(state, id, &plan).await.map_err(|e| {
                        anyhow::anyhow!("copied to {into}, but installing {name} on {to_ip} failed: {e}")
                    })?;
                }
                say(format!("{name} installed on {to_ip}"));
            }
        }
    }
    // A move: the copy is safe on the other side, so the title goes off the
    // source console the only supported way - its own uninstall, which is
    // RPI on a PS4 and ShadowMount asking the console on a PS5.
    if request.get("uninstall_after").and_then(Value::as_bool) == Some(true) && !installed {
        say(format!(
            "{title} was left installed on {from_ip}: nothing installed it on {to_ip}, and a package file alone is not the game"
        ));
    } else if request.get("uninstall_after").and_then(Value::as_bool) == Some(true) {
        state.jobs.with(|queue| {
            if let Some(job) = queue.get_mut(id) {
                job.stage = Some("uninstalling on the source console".into());
            }
        });
        let gone = if crate::handlers::library::is_ps4(state, &from_ip) {
            crate::handlers::library::rpi_uninstall(state, &from_ip, &title)
                .await
                .map(|_| ())
                .map_err(|e| format!("{e}. Make sure Remote Package Installer is running there"))
        } else {
            p5_console::shadowmount::call(
                &state.http,
                &from_ip,
                crate::handlers::library::shadowmount_port(state),
                "/games/uninstall",
                json!({ "title_id": title }),
                std::time::Duration::from_secs(60),
            )
            .await
            .map(|_| ())
            .map_err(|e| e.to_string())
        };
        match gone {
            Ok(()) => say(format!("{title} uninstalled on {from_ip}")),
            Err(e) => anyhow::bail!(
                "copied to {into}, but {title} could not be uninstalled on {from_ip}: {e}. \
                 Remove it on the console itself."
            ),
        }
    }
    Ok(())
}

/// A package installed on the console. The console installs it: this stages
/// the file where the installer payload will look, writes the file that names
/// it, sends the payload, and then listens to what it says.
async fn install(state: &Arc<State>, id: &str, request: &Value) -> anyhow::Result<()> {
    use p5_domain::install as rules;

    let field = |key: &str| {
        request
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let (ip, name) = (field("ip"), field("pkg_name"));
    let _awake = crate::keepawake::hold_all(state, &[&ip]).await;
    let settings = crate::handlers::queue::install_settings(state);
    let payload = crate::handlers::queue::installer_payload(state).map_err(|e| anyhow::anyhow!(e))?;
    let payload_path = payload
        .get("filepath")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let payload_name = payload
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let (port, login) = crate::handlers::files::connection(state, &ip);
    let say = |line: String| {
        state.jobs.with(|queue| {
            if let Some(job) = queue.get_mut(id) {
                job.say(&line);
            }
        });
    };
    let stage = |status: &'static str, percent: u8| {
        state.jobs.with(|queue| {
            if let Some(job) = queue.get_mut(id) {
                job.stage = Some(status.into());
                job.progress = Some(job.progress.unwrap_or(0).max(percent));
            }
        });
    };

    // 1. The package where the payload will look for it.
    let source = rules::Source::parse(&field("source_kind"));
    let on_console = source == Some(rules::Source::Console);
    // A package on a share comes here first, into this build's own folder,
    // and goes again whatever happens.
    let mut staged_here = None;
    if matches!(source, Some(rules::Source::Share) | Some(rules::Source::Remote)) {
        stage("staging", 0);
        let id = request
            .get("source_id")
            .and_then(Value::as_i64)
            .ok_or_else(|| anyhow::anyhow!("no source on that job"))?;
        let row = state
            .db
            .source(id)?
            .ok_or_else(|| anyhow::anyhow!("Source #{id} no longer exists"))?;
        let folder = state
            .data_dir
            .clone()
            .unwrap_or_else(std::env::temp_dir)
            .join("installs");
        std::fs::create_dir_all(&folder)?;
        let here = folder.join(format!("{id}-{name}"));
        let source_name = row
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let remote = field("source_remote_path");
        match crate::handlers::sources::reach_of(&row).map_err(|(_, why)| anyhow::anyhow!(why))? {
            crate::handlers::sources::Reach::Smb(share) => {
                say(format!(
                    "[manager] staging from {source_name} ({})",
                    share.target()
                ));
                p5_console::smb::download(&share, &remote, &here).await?;
            }
            crate::handlers::sources::Reach::Ftp {
                host,
                port: source_port,
                login: source_login,
            } => {
                say(format!(
                    "[manager] staging from {source_name} (ftp://{host}:{source_port})"
                ));
                let into = here.clone();
                tokio::task::spawn_blocking(move || {
                    // A package is as big as a game, so this read has no
                    // ceiling of its own.
                    let bytes =
                        p5_console::ftp::download(&host, source_port, &source_login, &remote, u64::MAX)?;
                    std::fs::write(&into, bytes)?;
                    Ok::<(), anyhow::Error>(())
                })
                .await??;
            }
        }
        staged_here = Some(here);
    }
    let staged = if on_console {
        let path = field("source_remote_path");
        say(format!("[manager] using existing PS5 path: {path}"));
        path
    } else {
        stage("staging", 0);
        let local = staged_here
            .as_ref()
            .map(|path| path.to_string_lossy().to_string())
            .unwrap_or_else(|| field("local_path"));
        let staged = format!("{}/{name}", settings.stage_dir);
        say(format!("[manager] uploading {name} -> {ip}:{staged}"));
        let total = std::fs::metadata(&local)
            .map(|meta| meta.len())
            .unwrap_or_else(|_| request.get("size").and_then(Value::as_u64).unwrap_or(0));
        let (for_progress, job_id) = (state.clone(), id.to_string());
        let sent = move |done: u64| {
            let percent = rules::upload_percent(done, total);
            for_progress.jobs.with(|queue| {
                if let Some(job) = queue.get_mut(&job_id) {
                    job.progress = Some(percent);
                }
            });
        };
        let (dir, file, send_ip) = (settings.stage_dir.clone(), name.clone(), ip.clone());
        let login_for_upload = p5_console::ftp::Login {
            username: login.username.clone(),
            password: login.password.clone(),
        };
        tokio::task::spawn_blocking(move || {
            p5_console::ftp::upload(
                &send_ip,
                port,
                &login_for_upload,
                std::path::Path::new(&local),
                &dir,
                &file,
                &sent,
            )
        })
        .await??;
        stage("staging", 80);
        if let Some(staged_here) = &staged_here {
            // It is on the console now; the copy here is not needed.
            let _ = std::fs::remove_file(staged_here);
        }
        staged
    };

    // 2. The file that tells the payload which package to take.
    stage("sending", 85);
    say(format!(
        "[manager] writing trigger file {}",
        settings.trigger_file
    ));
    let body = rules::trigger_body(&staged, &name, &p5_domain::bundle::now_iso8601());
    let trigger = settings.trigger_file.clone();
    let (trigger_ip, trigger_login) = (
        ip.clone(),
        p5_console::ftp::Login {
            username: login.username.clone(),
            password: login.password.clone(),
        },
    );
    let written = tokio::task::spawn_blocking(move || {
        // The console's FTP server takes a file, so the trigger is written
        // here first and sent.
        let temporary = std::env::temp_dir().join(format!("p5m-install-{}.json", std::process::id()));
        std::fs::write(&temporary, body)?;
        let folder = trigger
            .rsplit_once('/')
            .map(|(head, _)| head.to_string())
            .filter(|head| !head.is_empty())
            .unwrap_or_else(|| "/".into());
        let file = trigger.rsplit('/').next().unwrap_or(&trigger).to_string();
        let sent = p5_console::ftp::upload(
            &trigger_ip,
            port,
            &trigger_login,
            &temporary,
            &folder,
            &file,
            &|_| {},
        );
        let _ = std::fs::remove_file(&temporary);
        sent
    })
    .await?;
    written.map_err(|e| anyhow::anyhow!("Failed to write trigger file: {e}"))?;

    // 3. The payload, and then everything it says while the console works.
    stage("installing", 85);
    say(format!("[manager] launching installer payload {payload_name}"));
    let installer_port = request
        .get("installer_port")
        .and_then(Value::as_u64)
        .and_then(|port| u16::try_from(port).ok())
        .unwrap_or(p5_console::probe::ELF_LOADER_PORT);
    let said = Arc::new(Mutex::new(None::<String>));
    let (for_output, job_id, status) = (state.clone(), id.to_string(), said.clone());
    let heard = {
        let line_of = move |line: &str| {
            let read = rules::read_line(line);
            for_output.jobs.with(|queue| {
                if let Some(job) = queue.get_mut(&job_id) {
                    job.say(line);
                    if let Some(percent) = read.progress {
                        job.progress = Some(percent);
                    }
                }
            });
            // The payload's last word about the install is the one that
            // decides whether the job succeeded.
            if let Some(word) = read.status {
                if let Ok(mut last) = status.lock() {
                    *last = Some(word);
                }
            }
        };
        let send_ip = ip.clone();
        tokio::task::spawn_blocking(move || {
            let bytes = std::fs::read(&payload_path)?;
            // An installer runs as long as a multi-gigabyte package takes.
            p5_console::probe::send_elf_and_listen(
                &send_ip,
                installer_port,
                &bytes,
                std::time::Duration::from_secs(30 * 60),
                &line_of,
            )
        })
        .await??
    };
    say(format!("[manager] installer socket closed ({heard} B captured)"));

    let last = said.lock().ok().and_then(|said| said.clone());
    if rules::failed(last.as_deref()) {
        anyhow::bail!("installer reported status=\"{}\"", last.unwrap_or_default());
    }
    // 4. The staged copy, when the user asked for it to go.
    if !on_console && request.get("delete_after") == Some(&Value::Bool(true)) {
        say(format!("[manager] removing staged {staged}"));
        let (remove_ip, remove_login, path) = (ip.clone(), login, staged.clone());
        let removed = tokio::task::spawn_blocking(move || {
            p5_console::ftp::remove(&remove_ip, port, &remove_login, &path, false)
        })
        .await?;
        if let Err(e) = removed {
            say(format!("[manager] WARNING: cleanup failed: {e}"));
        }
    }
    say("[manager] install completed".to_string());
    Ok(())
}

/// One file to the console, over its own FTP server.
async fn upload(state: &Arc<State>, id: &str, request: &Value) -> anyhow::Result<()> {
    let field = |key: &str| {
        request
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let (ip, dest, name) = (field("ip"), field("dest_path"), field("file_name"));
    let _awake = crate::keepawake::hold_all(state, &[&ip]).await;
    let (port, login) = crate::handlers::files::connection(state, &ip);
    let say = |line: String| {
        state.jobs.with(|queue| {
            if let Some(job) = queue.get_mut(id) {
                job.say(&line);
            }
        });
    };
    let progress = |total: u64| {
        let (for_progress, job_id) = (state.clone(), id.to_string());
        move |done: u64| {
            let percent = p5_domain::download::percent_done(done, total, false);
            for_progress.jobs.with(|queue| {
                if let Some(job) = queue.get_mut(&job_id) {
                    job.progress = Some(percent);
                }
            });
        }
    };
    // Where this file is going, and where it comes from: the two-pane screen
    // queues the same job for a console, for this machine, and from either.
    let to_disk = field("dest_kind") == "local";
    let from_console = field("source_ip");
    let moving = field("op") == "move";
    let remote_source = {
        let path = field("source_remote_path");
        if path.is_empty() {
            field("source_path")
        } else {
            path
        }
    };

    // Straight from one console to the other: nothing lands here on the way.
    if !from_console.is_empty() && !to_disk && !remote_source.is_empty() {
        let (source_port, source_login) = crate::handlers::files::connection(state, &from_console);
        let total = request.get("size").and_then(Value::as_u64).unwrap_or(0);
        let sent = progress(total);
        say(format!(
            "[ftp] {from_console}:{remote_source} -> {ip}:{dest}/{name}"
        ));
        let (from, into, source, folder, file) = (
            from_console.clone(),
            ip.clone(),
            remote_source.clone(),
            dest.clone(),
            name.clone(),
        );
        let copied = tokio::task::spawn_blocking(move || {
            p5_console::ftp::copy_between(
                (&from, source_port, &source_login),
                (&into, port, &login),
                &source,
                &folder,
                &file,
                &sent,
            )
        })
        .await??;
        say(format!("[ftp] copied {copied} bytes"));
        if moving {
            let (from, source) = (from_console.clone(), remote_source.clone());
            let (source_port, source_login) = crate::handlers::files::connection(state, &from_console);
            tokio::task::spawn_blocking(move || {
                p5_console::ftp::remove(&from, source_port, &source_login, &source, false)
            })
            .await??;
            say(format!("[ftp] removed {remote_source}"));
        }
        return Ok(());
    }

    // Off a console onto this machine: written straight into its folder.
    if !from_console.is_empty() && to_disk && !remote_source.is_empty() {
        let into = std::path::PathBuf::from(&dest).join(&name);
        if !p5_domain::localpath::is_allowed(&into) {
            anyhow::bail!("Path not allowed: {}", into.display());
        }
        let (source_port, source_login) = crate::handlers::files::connection(state, &from_console);
        let total = request.get("size").and_then(Value::as_u64).unwrap_or(0);
        let got = progress(total);
        say(format!(
            "[ftp] {from_console}:{remote_source} -> {}",
            into.display()
        ));
        let (from, source, target) = (from_console.clone(), remote_source.clone(), into.clone());
        let bytes = tokio::task::spawn_blocking(move || {
            p5_console::ftp::download_to(&from, source_port, &source_login, &source, &target, &got)
        })
        .await??;
        say(format!("[ftp] took {bytes} bytes"));
        if moving {
            let (from, source) = (from_console.clone(), remote_source.clone());
            let (source_port, source_login) = crate::handlers::files::connection(state, &from_console);
            tokio::task::spawn_blocking(move || {
                p5_console::ftp::remove(&from, source_port, &source_login, &source, false)
            })
            .await??;
            say(format!("[ftp] removed {remote_source}"));
        }
        return Ok(());
    }

    // A file on a share or another FTP server comes here first: nothing can
    // read from one server and write to another at once. It is this build's
    // own copy, and it goes again whatever happens.
    let mut staged = None;
    let mut local = field("local_path");
    if let Some(source_id) = request.get("source_id").and_then(Value::as_i64) {
        state.jobs.with(|queue| {
            if let Some(job) = queue.get_mut(id) {
                job.stage = Some("staging".into());
            }
        });
        let row = state
            .db
            .source(source_id)?
            .ok_or_else(|| anyhow::anyhow!("Source #{source_id} no longer exists"))?;
        let folder = state
            .data_dir
            .clone()
            .unwrap_or_else(std::env::temp_dir)
            .join("uploads");
        std::fs::create_dir_all(&folder)?;
        let here = folder.join(format!("{source_id}-{name}"));
        let remote = field("source_path");
        let source_name = row
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        match crate::handlers::sources::reach_of(&row).map_err(|(_, why)| anyhow::anyhow!(why))? {
            crate::handlers::sources::Reach::Smb(share) => {
                say(format!(
                    "[manager] staging {remote} from {source_name} ({})",
                    share.target()
                ));
                p5_console::smb::download(&share, &remote, &here).await?;
            }
            crate::handlers::sources::Reach::Ftp {
                host,
                port: source_port,
                login: source_login,
            } => {
                say(format!(
                    "[manager] staging {remote} from {source_name} (ftp://{host}:{source_port})"
                ));
                let into = here.clone();
                tokio::task::spawn_blocking(move || {
                    let bytes =
                        p5_console::ftp::download(&host, source_port, &source_login, &remote, u64::MAX)?;
                    std::fs::write(&into, bytes)?;
                    Ok::<(), anyhow::Error>(())
                })
                .await??;
            }
        }
        local = here.to_string_lossy().to_string();
        staged = Some(here);
    }
    let total = std::fs::metadata(&local)
        .map(|meta| meta.len())
        .unwrap_or_else(|_| request.get("size").and_then(Value::as_u64).unwrap_or(0));

    // Onto this machine: the file this job has is put in its folder. A staged
    // copy is moved rather than copied again.
    if to_disk {
        let into = std::path::PathBuf::from(&dest).join(&name);
        if !p5_domain::localpath::is_allowed(&into) {
            anyhow::bail!("Path not allowed: {}", into.display());
        }
        let from = std::path::PathBuf::from(&local);
        let was_staged = staged.is_some();
        let target = into.clone();
        tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
            if let Some(folder) = target.parent() {
                std::fs::create_dir_all(folder)?;
            }
            if was_staged && std::fs::rename(&from, &target).is_ok() {
                return Ok(());
            }
            std::fs::copy(&from, &target)?;
            Ok(())
        })
        .await??;
        if let Some(staged) = staged {
            let _ = std::fs::remove_file(staged);
        }
        say(format!("[manager] {local} -> {}", into.display()));
        if moving {
            remove_source(state, request, &say).await?;
        }
        return Ok(());
    }

    state.jobs.with(|queue| {
        if let Some(job) = queue.get_mut(id) {
            job.stage = Some("sending".into());
            job.say(&format!("[ftp] {local} -> {ip}:{dest}/{name}"));
        }
    });

    let sent = progress(total);
    // An FTP transfer is a blocking conversation, so it runs on its own thread.
    let sending = tokio::task::spawn_blocking(move || {
        p5_console::ftp::upload(
            &ip,
            port,
            &login,
            std::path::Path::new(&local),
            &dest,
            &name,
            &sent,
        )
    })
    .await?;
    // The staged copy is this build's own; it goes either way.
    if let Some(staged) = staged {
        let _ = std::fs::remove_file(staged);
    }
    let bytes = sending?;
    say(format!("[ftp] sent {bytes} bytes"));
    // A move takes the source away once the file is safely at the other end.
    if moving {
        remove_source(state, request, &say).await?;
    }
    Ok(())
}

/// What a move deletes once the copy is through: the file on this machine, or
/// the one on the share or FTP server it came from.
async fn remove_source(state: &Arc<State>, request: &Value, say: &impl Fn(String)) -> anyhow::Result<()> {
    let text = |key: &str| {
        request
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let remote = {
        let path = text("source_remote_path");
        if path.is_empty() {
            text("source_path")
        } else {
            path
        }
    };
    match request.get("source_id").and_then(Value::as_i64) {
        Some(source_id) if !remote.is_empty() => {
            let row = state
                .db
                .source(source_id)?
                .ok_or_else(|| anyhow::anyhow!("Source #{source_id} no longer exists"))?;
            match crate::handlers::sources::reach_of(&row).map_err(|(_, why)| anyhow::anyhow!(why))? {
                crate::handlers::sources::Reach::Smb(share) => {
                    let path = p5_domain::smb::clean_path(&remote);
                    p5_console::smb::run(&share, &[format!("del \"{path}\"")], None).await?;
                }
                crate::handlers::sources::Reach::Ftp { host, port, login } => {
                    let path = remote.clone();
                    tokio::task::spawn_blocking(move || {
                        p5_console::ftp::remove(&host, port, &login, &path, false)
                    })
                    .await??;
                }
            }
            say(format!("[manager] removed {remote}"));
        }
        _ => {
            let source = text("local_path");
            if !source.is_empty() {
                let _ = std::fs::remove_file(&source);
                say(format!("[manager] removed {source}"));
            }
        }
    }
    Ok(())
}

/// An extraction, with the tool this machine has. What the tool says is the
/// job's log, and the percentages in it are its progress. An archive that is
/// not on this machine is fetched here first and what came out of it is put
/// back where the archive was, so none of the user's files move.
async fn extract(state: &Arc<State>, id: &str, request: &Value) -> anyhow::Result<()> {
    use crate::extract::{Back, Origin};

    let plan =
        crate::handlers::queue::plan_extract_in(Some(state), request).map_err(|e| anyhow::anyhow!(e))?;
    let (for_log, job_id) = (state.clone(), id.to_string());
    let say = move |line: &str, percent: Option<u8>| {
        for_log.jobs.with(|queue| {
            if let Some(job) = queue.get_mut(&job_id) {
                job.say(line);
                if let Some(percent) = percent {
                    job.progress = Some(percent);
                }
            }
        });
    };
    let stage = |name: &'static str| {
        state.jobs.with(|queue| {
            if let Some(job) = queue.get_mut(id) {
                job.stage = Some(name.into());
            }
        });
    };

    // 1. The archive, where the unpacking tool can read it.
    let staged = plan.origin != Origin::Local;
    if staged {
        stage("staging");
        if let Some(folder) = plan.archive.parent() {
            std::fs::create_dir_all(folder)?;
        }
        match &plan.origin {
            Origin::Local => {}
            Origin::Share {
                source_id,
                remote_path,
            } => {
                let row = state
                    .db
                    .source(*source_id)?
                    .ok_or_else(|| anyhow::anyhow!("Source #{source_id} no longer exists"))?;
                let share = p5_domain::smb::Share::read(&row);
                say(&format!("[smb] get {remote_path}"), Some(0));
                p5_console::smb::download(&share, remote_path, &plan.archive).await?;
            }
            Origin::Console { ip, remote_path } => {
                let (port, login) = crate::handlers::files::connection(state, ip);
                say(&format!("[ftp] get {ip}:{remote_path}"), Some(0));
                let (fetch_ip, path, into) = (ip.clone(), remote_path.clone(), plan.archive.clone());
                let bytes = tokio::task::spawn_blocking(move || {
                    // An archive on a console is as big as a game, so this is
                    // the one read with no ceiling of its own.
                    p5_console::ftp::download(&fetch_ip, port, &login, &path, u64::MAX)
                })
                .await??;
                std::fs::write(&into, bytes)?;
            }
        }
    }

    // 2. The unpacking itself.
    stage("extracting");
    let tools = crate::extract::tools().await;
    let (for_cancel, job_id) = (state.clone(), id.to_string());
    let cancelled = move || {
        for_cancel
            .jobs
            .with(|queue| queue.get(&job_id).map(|job| job.status) == Some(Status::Cancelled))
    };
    let unpacked = crate::extract::run(&plan, tools, &say, &cancelled).await;
    // Whatever happened, the staged archive is this build's and goes.
    if staged {
        let _ = std::fs::remove_file(&plan.archive);
    }
    unpacked?;

    // 3. What came out, back where the archive was.
    let pushed = match &plan.back {
        Back::Here => Ok(()),
        Back::Share {
            source_id,
            remote_dir,
        } => {
            stage("pushing");
            let row = state
                .db
                .source(*source_id)?
                .ok_or_else(|| anyhow::anyhow!("Source #{source_id} no longer exists"))?;
            let share = p5_domain::smb::Share::read(&row);
            let name = plan
                .destination
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_default();
            let into = match remote_dir.is_empty() {
                true => name,
                false => format!("{remote_dir}/{name}"),
            };
            say(&format!("[smb] put -> {into}"), None);
            p5_console::smb::upload_dir(&share, &plan.destination, &into)
                .await
                .map(|files| {
                    say(&format!("[smb] {files} file(s) uploaded"), None);
                })
        }
        Back::Console { ip, remote_dir } => {
            stage("pushing");
            let (port, login) = crate::handlers::files::connection(state, ip);
            let name = plan
                .destination
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_default();
            let into = format!("{}/{name}", remote_dir.trim_end_matches('/'));
            say(&format!("[ftp] put -> {ip}:{into}"), None);
            let (push_ip, folder, from) = (ip.clone(), into, plan.destination.clone());
            tokio::task::spawn_blocking(move || {
                // File by file, keeping the shape the archive had.
                let mut sent = 0;
                let mut todo = vec![(from.clone(), folder.clone())];
                while let Some((dir, remote)) = todo.pop() {
                    for entry in std::fs::read_dir(&dir)?.flatten() {
                        let name = entry.file_name().to_string_lossy().to_string();
                        let meta = entry.metadata()?;
                        if meta.is_dir() {
                            todo.push((entry.path(), format!("{remote}/{name}")));
                        } else if meta.is_file() {
                            p5_console::ftp::upload(
                                &push_ip,
                                port,
                                &login,
                                &entry.path(),
                                &remote,
                                &name,
                                &|_| {},
                            )?;
                            sent += 1;
                        }
                    }
                }
                Ok::<usize, anyhow::Error>(sent)
            })
            .await?
            .map(|files| {
                say(&format!("[ftp] {files} file(s) uploaded"), None);
            })
        }
    };
    // What was unpacked here for somebody else goes too, whatever happened.
    if plan.back != Back::Here {
        let _ = std::fs::remove_dir_all(&plan.destination);
    }
    pushed?;
    Ok(())
}

/// Copies what is being converted off a console onto this machine, into the
/// downloads folder, and answers with where it landed. A title is a folder or
/// a single image, so both are handled; FTP is what the console offers.
async fn stage_from_console(state: &Arc<State>, id: &str, ftp: &Value) -> anyhow::Result<String> {
    let ip = ftp
        .get("ip")
        .and_then(Value::as_str)
        .filter(|ip| !ip.is_empty())
        .ok_or_else(|| anyhow::anyhow!("that source has no console address"))?
        .to_string();
    let remote = ftp
        .get("path")
        .and_then(Value::as_str)
        .filter(|path| !path.is_empty())
        .ok_or_else(|| anyhow::anyhow!("that source has no path on the console"))?
        .to_string();
    let name = p5_domain::download::sanitize_name(
        remote.trim_end_matches('/').rsplit('/').next().unwrap_or("title"),
    );
    let into = crate::handlers::local::downloads_dir(state)
        .ok_or_else(|| anyhow::anyhow!("this build has nowhere to put the copy"))?
        .join("staged")
        .join(&name);
    let (port, login) = crate::handlers::files::connection(state, &ip);
    state.jobs.with(|queue| {
        if let Some(job) = queue.get_mut(id) {
            job.stage = Some("copying from the console".into());
            job.progress = Some(0);
            job.say(&format!("[ftp] {ip}:{remote} -> {}", into.display()));
        }
    });
    // How much there is to fetch, so the copy has a percentage. A console
    // that cannot say leaves it a byte count in the log.
    let (size_ip, size_remote, size_login) = (ip.clone(), remote.clone(), login.clone());
    let total = tokio::task::spawn_blocking(move || {
        p5_console::ftp::size_of(&size_ip, port, &size_login, &size_remote).unwrap_or(0)
    })
    .await
    .unwrap_or(0);
    let (for_progress, job_id) = (state.clone(), id.to_string());
    // One reporter for both shapes: a tree says how big each finished file
    // was, a single file says how far it has got.
    let report = Arc::new(move |so_far: u64| {
        let percent = p5_domain::download::percent_done(so_far, total, false);
        for_progress.jobs.with(|queue| {
            if let Some(job) = queue.get_mut(&job_id) {
                job.progress = Some(percent);
            }
        });
    });
    let target = into.clone();
    let copied = tokio::task::spawn_blocking(move || {
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        if p5_console::ftp::is_dir(&ip, port, &login, &remote)? {
            let counted = std::sync::atomic::AtomicU64::new(0);
            let each = |_path: &str, bytes: u64| {
                let so_far = counted.fetch_add(bytes, std::sync::atomic::Ordering::Relaxed) + bytes;
                report(so_far);
            };
            let (files, bytes) = p5_console::ftp::download_tree(&ip, port, &login, &remote, &target, &each)?;
            Ok::<(u64, u64), anyhow::Error>((files, bytes))
        } else {
            let one = |so_far: u64| report(so_far);
            let bytes = p5_console::ftp::download_to(&ip, port, &login, &remote, &target, &one)?;
            Ok((1, bytes))
        }
    })
    .await?;
    match copied {
        Ok((files, bytes)) => {
            state.jobs.with(|queue| {
                if let Some(job) = queue.get_mut(id) {
                    job.progress = Some(100);
                    job.say(&format!(
                        "[ftp] {files} file(s), {:.1} MB copied here",
                        bytes as f64 / 1e6
                    ));
                }
            });
            Ok(into.to_string_lossy().to_string())
        }
        Err(e) => {
            // Half a game is not a source; it goes with the failure.
            let _ = std::fs::remove_dir_all(&into);
            let _ = std::fs::remove_file(&into);
            Err(e)
        }
    }
}

/// A conversion. On a console it is PS5 Dump Forge's own job API; on this
/// machine it is the same program as a command, so both go through its checks.
async fn convert(state: &Arc<State>, id: &str, request: &Value) -> anyhow::Result<()> {
    // An exFAT image is made here: the core lays it out and writes it, so
    // there is no loop device and no mkfs to ask for.
    let mode = request.get("mode").and_then(Value::as_str).unwrap_or("");
    if p5_domain::forge_cli::is_own_exfat(mode) {
        return exfat_image(state, id, request).await;
    }
    let on_console = request.get("ip").and_then(Value::as_str).map(str::to_string);
    if let Some(ip) = on_console {
        let _awake = crate::keepawake::hold_all(state, &[&ip]).await;
        return convert_on_console(state, id, &ip, request).await;
    }
    // The program runs on this machine, so a title that is on a console is
    // copied here first.
    let source = match request.get("source_ftp").filter(|ftp| !ftp.is_null()) {
        Some(ftp) => stage_from_console(state, id, ftp).await?,
        None => request
            .get("source_path")
            .or_else(|| request.get("source"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
    };
    if source.is_empty() {
        anyhow::bail!("that conversion has no source");
    }
    let request = &p5_domain::forge_cli::request_from_screen(request, &source)?;
    let Some(data_dir) = state.data_dir.clone() else {
        anyhow::bail!("this build has nowhere to keep the converter");
    };
    let job_id = id.to_string();
    let state_for_log = state.clone();
    let binary = p5_console::forge_host::ensure(&state.http, &data_dir, &move |line| {
        state_for_log.log("info", format!("[{job_id}] {line}"));
    })
    .await?;

    let state_for_events = state.clone();
    let job_id = id.to_string();
    let outcome = p5_console::forge_host::convert(&binary, request, &move |event| match event {
        Event::Progress { stage, done, total } => {
            let percent = Event::Progress {
                stage: stage.clone(),
                done,
                total,
            }
            .percent();
            state_for_events.jobs.with(|queue| {
                if let Some(job) = queue.get_mut(&job_id) {
                    job.stage = Some(stage.clone());
                    job.progress = percent;
                }
            });
        }
        Event::Log(line) => state_for_events.log("info", format!("[{job_id}] {line}")),
        Event::Done { .. } => {}
    })
    .await?;

    match outcome {
        Event::Done { ok: true, .. } => Ok(()),
        Event::Done { error, .. } => Err(anyhow::anyhow!(
            error.unwrap_or_else(|| "the conversion failed".into())
        )),
        _ => Ok(()),
    }
}

/// An exFAT image of a folder, or of one file. ShadowMountPlus on a PS5
/// mounts it straight off external storage.
async fn exfat_image(state: &Arc<State>, id: &str, request: &Value) -> anyhow::Result<()> {
    let source = request
        .get("source_path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .ok_or_else(|| anyhow::anyhow!("source_path required"))?;
    let source = std::path::PathBuf::from(source);
    if !p5_domain::localpath::is_allowed(&source) {
        anyhow::bail!("Path not allowed: {}", source.display());
    }
    if !source.exists() {
        anyhow::bail!("{} is not there", source.display());
    }
    // Beside the source, under the name the screen asked for.
    let name = request
        .get("output_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            format!(
                "{}.exfat",
                source
                    .file_stem()
                    .map(|stem| stem.to_string_lossy().to_string())
                    .unwrap_or_else(|| "image".into())
            )
        });
    let name = p5_domain::download::sanitize_name(&name);
    let out = source
        .parent()
        .map(std::path::Path::to_path_buf)
        .unwrap_or_default()
        .join(&name);
    if !p5_domain::localpath::is_allowed(&out) {
        anyhow::bail!("Path not allowed: {}", out.display());
    }
    // The size the screen asked for, if it did; the writer grows it when the
    // content needs more.
    let wanted = request
        .get("size_mb")
        .and_then(Value::as_u64)
        .map(|size| size * p5_domain::exfat::MIB)
        .unwrap_or(0);
    let label = request
        .get("label")
        .and_then(Value::as_str)
        .filter(|label| !label.is_empty())
        .unwrap_or("PS5DATA")
        .to_string();

    state.jobs.with(|queue| {
        if let Some(job) = queue.get_mut(id) {
            job.stage = Some("writing the image".into());
            job.say(&format!("[exfat] {} -> {}", source.display(), out.display()));
        }
    });
    let (for_progress, job_id) = (state.clone(), id.to_string());
    let progress = move |done: u64, total: u64| {
        let percent = p5_domain::download::percent_done(done, total, false);
        for_progress.jobs.with(|queue| {
            if let Some(job) = queue.get_mut(&job_id) {
                job.progress = Some(percent);
            }
        });
    };
    let (for_cancel, job_id) = (state.clone(), id.to_string());
    let cancelled = move || {
        for_cancel
            .jobs
            .with(|queue| queue.get(&job_id).map(|job| job.status) == Some(Status::Cancelled))
    };
    let (from, into) = (source.clone(), out.clone());
    let written = tokio::task::spawn_blocking(move || {
        crate::exfat::write(&from, &into, &label, wanted, &progress, &cancelled)
    })
    .await?;
    match written {
        Ok(written) => {
            state.jobs.with(|queue| {
                if let Some(job) = queue.get_mut(id) {
                    job.say(&format!(
                        "[exfat] {} file(s), {} folder(s), {:.1} MB image, {} KiB clusters",
                        written.files,
                        written.folders,
                        written.size_bytes as f64 / 1e6,
                        written.cluster_size / 1024
                    ));
                }
            });
            Ok(())
        }
        Err(e) => {
            // A half-written image is not one; it goes with the job.
            let _ = std::fs::remove_file(&out);
            Err(e)
        }
    }
}

/// A conversion on the console: hand the request to Forge there and follow its
/// job until it is over.
async fn convert_on_console(state: &Arc<State>, id: &str, ip: &str, request: &Value) -> anyhow::Result<()> {
    let body = request.get("request").cloned().unwrap_or_else(|| request.clone());
    let (code, text) = p5_console::forge::request(&state.http, ip, "start_job", "POST", Some(body)).await?;
    if !(200..300).contains(&code) {
        anyhow::bail!(
            "PS5 Dump Forge refused the job: {}",
            text.chars().take(200).collect::<String>()
        );
    }
    let console_job: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    let console_job_id = console_job
        .get("id")
        .and_then(|v| {
            v.as_str()
                .map(str::to_string)
                .or_else(|| v.as_i64().map(|n| n.to_string()))
        })
        .unwrap_or_else(|| text.trim().trim_matches('"').to_string());

    loop {
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        // The user may have cancelled it in the meantime.
        let cancelled = state
            .jobs
            .with(|queue| queue.get(id).map(|job| job.status == Status::Cancelled))
            .unwrap_or(true);
        if cancelled {
            let _ = p5_console::forge::request(
                &state.http,
                ip,
                "cancel_job",
                "POST",
                Some(json!({ "id": console_job_id })),
            )
            .await;
            return Ok(());
        }
        let (code, text) = p5_console::forge::request(&state.http, ip, "jobs", "GET", None).await?;
        if !(200..300).contains(&code) {
            continue;
        }
        let jobs: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        let Some(entry) = find_job(&jobs, &console_job_id) else {
            continue;
        };
        let status = entry
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let percent = entry
            .get("progress")
            .and_then(|p| p.as_f64())
            .map(|p| (if p <= 1.0 { p * 100.0 } else { p }).round().clamp(0.0, 100.0) as u8);
        state.jobs.with(|queue| {
            if let Some(job) = queue.get_mut(id) {
                job.stage = entry
                    .get("stage")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .or(Some(status.clone()));
                job.progress = percent;
            }
        });
        match status.as_str() {
            "done" | "completed" | "finished" => return Ok(()),
            "failed" | "error" => {
                let error = entry
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("the console reported a failure")
                    .to_string();
                anyhow::bail!(error);
            }
            _ => {}
        }
    }
}

/// Finds one job in whatever shape Forge answers with: a list, or a map of
/// jobs by id.
fn find_job<'a>(jobs: &'a Value, id: &str) -> Option<&'a Value> {
    if let Some(list) = jobs.as_array() {
        return list.iter().find(|job| {
            job.get("id")
                .map(|value| match value.as_str() {
                    Some(text) => text == id,
                    // A numeric id in JSON is the same job as "7" in a path.
                    None => value.as_i64().is_some_and(|number| number.to_string() == id),
                })
                .unwrap_or(false)
        });
    }
    if let Some(map) = jobs.as_object() {
        if let Some(job) = map.get(id) {
            return Some(job);
        }
        if let Some(list) = map.get("jobs") {
            return find_job(list, id);
        }
    }
    None
}

/// A package a catalog listed: fetched here - checked against the checksum
/// when the listing pins one - and then installed on the console. A PS5 takes
/// it through the install queue; a PS4 downloads it from this app itself,
/// through Remote Package Installer.
async fn catalog(state: &Arc<State>, id: &str, request: &Value) -> anyhow::Result<()> {
    let say = |line: String| {
        state.jobs.with(|queue| {
            if let Some(job) = queue.get_mut(id) {
                job.say(&line);
            }
        });
    };
    let text = |key: &str| {
        request
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let item = request
        .get("item")
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("that install has nothing to install"))?;
    let field = |key: &str| {
        item.get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let name = {
        let name = field("name");
        if name.is_empty() {
            "package".to_string()
        } else {
            name
        }
    };
    let url = field("package_url");
    if url.is_empty() {
        anyhow::bail!("that listing has no package to fetch");
    }
    let (ip, platform) = (text("ip"), text("platform"));
    let file_name = {
        let base = if field("title_id").is_empty() {
            field("id")
        } else {
            field("title_id")
        };
        format!("{base}.pkg")
    };
    let folder = crate::handlers::local::downloads_dir(state)
        .ok_or_else(|| anyhow::anyhow!("this build has nowhere to put a package"))?
        .join("store")
        .join("catalog");
    let file = folder.join(&file_name);

    say(format!("Downloading {name}"));
    let pinned = item
        .get("sha256")
        .and_then(Value::as_str)
        .filter(|sum| sum.len() == 64)
        .map(str::to_string);
    let (for_progress, job_id, progress_name) = (state.clone(), id.to_string(), name.clone());
    let progress = move |done: u64, total: Option<u64>| {
        let (percent, said) = match total {
            Some(total) if total > 0 => (
                p5_domain::download::percent_done(done, total, false),
                format!(
                    "Downloading {progress_name}: {} %",
                    done.saturating_mul(100) / total
                ),
            ),
            _ => (
                0,
                format!("Downloading {progress_name}: {:.1} MB", done as f64 / 1_000_000.0),
            ),
        };
        for_progress.jobs.with(|queue| {
            if let Some(job) = queue.get_mut(&job_id) {
                job.progress = Some(percent);
                job.stage = Some(said);
            }
        });
    };
    crate::handlers::store::fetch_checked(state, &url, &file, pinned.as_deref(), &progress)
        .await
        .map_err(|e| anyhow::anyhow!(e))?;

    let said = if platform == "ps4" {
        let manager_url = text("manager_url");
        if manager_url.is_empty() {
            anyhow::bail!(
                "a PS4 downloads the package from this app, and the address it was reached on \
                 is not one the console can open - open P5 Manager by its address on the network \
                 and try again"
            );
        }
        say(format!("Asking {} to install {name}", text("console_name")));
        let answer = crate::handlers::library::ps4_install(
            axum::extract::State(state.clone()),
            axum::extract::Path(ip.clone()),
            axum::Json(json!({
                "local_path": file.to_string_lossy(),
                "manager_url": manager_url,
            })),
        )
        .await;
        let status = answer.status();
        let body = axum::body::to_bytes(answer.into_body(), 1 << 20)
            .await
            .map(|bytes| String::from_utf8_lossy(&bytes).to_string())
            .unwrap_or_default();
        if !status.is_success() {
            let why = serde_json::from_str::<Value>(&body)
                .ok()
                .and_then(|answer| answer.get("error").and_then(Value::as_str).map(str::to_string))
                .unwrap_or_else(|| format!("the console answered {}", status.as_u16()));
            anyhow::bail!(why);
        }
        format!("{name}: installing on {}", text("console_name"))
    } else {
        say(format!("Adding {name} to the install queue"));
        let plan = crate::handlers::queue::plan_install(
            state,
            &json!({
                "ip": ip,
                "source_kind": "local",
                "local_path": file.to_string_lossy(),
                "pkg_name": file_name,
                "delete_after": true,
            }),
        )
        .map_err(|e| anyhow::anyhow!(e))?;
        state.jobs.add("install", &name, plan);
        format!("{name}: in the install queue (File Ops → Tasks)")
    };

    // What this installation has, which is what the listing is marked with.
    let store_id = format!("{}:{}", text("origin"), text("id"));
    if let Err(e) = state.db.save_store_install(
        "catalog",
        &store_id,
        item.get("version").and_then(Value::as_i64).unwrap_or(1),
        &name,
        &item,
        None,
    ) {
        tracing::warn!("the catalog install could not be recorded: {e}");
    }
    state.log(
        "info",
        format!(
            "marketplace: installed {}catalog package \"{name}\" ({said})",
            if request.get("verified") == Some(&json!(true)) {
                ""
            } else {
                "unverified "
            }
        ),
    );
    say(format!("[done] {said}"));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jobs_are_listed_per_queue_and_all_together() {
        let jobs = Jobs::default();
        jobs.add("convert", "game to pkg", json!({"format": "pkg"}));
        jobs.add("download", "a file", json!({}));
        let snapshot = jobs.snapshot_all();
        assert_eq!(snapshot["convert"]["items"].as_array().unwrap().len(), 1);
        assert_eq!(snapshot["download"]["items"].as_array().unwrap().len(), 1);
        assert_eq!(snapshot["extract"]["items"].as_array().unwrap().len(), 0);
        assert_eq!(snapshot["all"].as_array().unwrap().len(), 2);
        assert_eq!(snapshot["paused"]["convert"], json!(false));
        // Each job says which queue it is in, as the UI groups them by that.
        assert_eq!(snapshot["all"][0]["type"], json!("download"));
    }

    #[test]
    fn ids_are_unique_per_queue() {
        let jobs = Jobs::default();
        let first = jobs.add("convert", "a", json!({}));
        let second = jobs.add("convert", "b", json!({}));
        assert_ne!(first, second);
        assert!(first.starts_with("convert-"));
    }

    #[test]
    fn a_console_job_is_found_in_either_shape_forge_answers_with() {
        let list = json!([{ "id": "7", "status": "running" }]);
        assert_eq!(find_job(&list, "7").unwrap()["status"], json!("running"));
        let map = json!({ "7": { "status": "done" } });
        assert_eq!(find_job(&map, "7").unwrap()["status"], json!("done"));
        let nested = json!({ "jobs": [{ "id": 7, "status": "failed" }] });
        assert_eq!(find_job(&nested, "7").unwrap()["status"], json!("failed"));
        assert!(find_job(&json!({}), "7").is_none());
    }
}
