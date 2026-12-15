//! Every route this core answers, in one place. The paths and the shapes are
//! the Node backend's, so the React build runs against either unchanged.

use crate::handlers::logs::{kernel, payload_output};
use crate::handlers::pairing;
use crate::handlers::{
    backup, browser, builtin, console, downloader, files, forge, input_scripts, library, local, logs, meta,
    mkpfs, payloads, profiles, ps5control, queue, remoteplay, saves, sequences, settings, sources, store,
    transfer, update,
};
use crate::state::State;
use crate::web;
use axum::routing::{any, get, post, put};
use axum::Router;
use std::sync::Arc;

pub fn router(state: Arc<State>) -> Router {
    Router::new()
        .route("/api/health", get(meta::health))
        .route(
            "/api/backup",
            get(backup::export)
                .post(backup::import)
                // A backup carries the payload library, as base64 in a JSON
                // body: the default two megabytes is nowhere near it.
                .layer(axum::extract::DefaultBodyLimit::max(backup::BODY_LIMIT)),
        )
        .route("/api/builtin/files", get(builtin::files))
        .route("/api/builtin/files/{name}", get(builtin::one).put(builtin::save))
        .route("/api/builtin/files/{name}/restore-backup", post(builtin::restore))
        .route("/api/capabilities", get(meta::capabilities))
        .route("/api/settings", get(settings::get).put(settings::put))
        .route("/api/settings/export", get(settings::export))
        .route("/api/settings/import", post(settings::import))
        .route("/api/settings/pull", post(settings::pull))
        .route("/api/settings/restart", post(settings::restart))
        .route("/api/profiles", get(profiles::list).post(profiles::create))
        .route(
            "/api/profiles/{id}",
            put(profiles::update).delete(profiles::remove),
        )
        .route("/api/profiles/{id}/default", post(profiles::make_default))
        .route("/api/profiles/{id}/set-default", post(profiles::make_default))
        .route("/api/sequences", get(sequences::list).post(sequences::create))
        .route("/api/sequences/runs/recent", get(sequences::recent_runs))
        .route("/api/sequences/runs/{run_id}", get(sequences::one_run))
        .route("/api/sequences/runs/{run_id}/cancel", post(sequences::cancel_run))
        .route("/api/sequences/templates/list", get(sequences::templates))
        .route(
            "/api/sequences/{id}",
            get(sequences::one)
                .put(sequences::update)
                .delete(sequences::remove),
        )
        .route("/api/sequences/{id}/run", post(sequences::run))
        .route(
            "/api/input-scripts",
            get(input_scripts::list).post(input_scripts::create),
        )
        .route(
            "/api/input-scripts/builtin",
            get(input_scripts::builtin).put(input_scripts::edit_builtin),
        )
        .route(
            "/api/input-scripts/builtin/{id}",
            put(input_scripts::edit_builtin_one),
        )
        .route(
            "/api/input-scripts/{id}",
            get(input_scripts::one)
                .put(input_scripts::update)
                .delete(input_scripts::remove),
        )
        .route("/api/store/index", get(store::store_index))
        .route("/api/store/browse", get(store::browse))
        .route("/api/store/installs", get(store::installs))
        .route("/api/store/updates", get(store::installs))
        .route("/api/store/updates/seen", post(store::updates_seen))
        .route("/api/store/refresh-builtins", post(store::refresh))
        .route("/api/store/sources", get(store::sources).post(store::add_source))
        .route(
            "/api/store/sources/{id}",
            axum::routing::patch(store::update_source).delete(store::remove_source),
        )
        .route("/api/store/catalog", get(store::catalog))
        .route("/api/store/catalog/categories", get(store::catalog_categories))
        .route("/api/store/news", get(store::news))
        .route("/api/store/publish", post(store::publish))
        .route("/api/store/install", post(store::install))
        .route("/api/store/install-catalog", post(store::install_catalog))
        .route("/api/store/jobs/{id}", get(store::job))
        .route("/api/store/uninstall", post(store::uninstall))
        .route("/api/store/item/{kind}/{id}", get(store::one))
        .route("/api/saves/ps5/{id}/users", get(saves::users))
        .route("/api/saves/ps5/{id}/titles", get(saves::titles))
        .route("/api/saves/ps5/{id}/saves", get(saves::saves))
        .route("/api/saves/ps5/{id}/state", get(saves::state_of))
        .route("/api/saves/ps5/{id}/mount", post(saves::mount))
        .route("/api/saves/ps5/{id}/create", post(saves::create))
        .route("/api/saves/ps5/{id}/unmount", post(saves::unmount))
        .route("/api/saves/ps5/{id}/stop", post(saves::stop))
        .route("/api/saves/ps5/{id}/backup-all", post(saves::backup_all))
        .route("/api/saves/backup", post(saves::backup))
        .route("/api/saves/backups", get(saves::backups))
        .route("/api/saves/backups/download", get(saves::backup_download))
        .route("/api/saves/transfer", post(saves::transfer))
        .route("/api/saves/ps4/{id}/saves", get(saves::ps4_saves))
        .route("/api/saves/ps4/{id}/backup-all", post(saves::ps4_backup_all))
        .route("/api/saves/ps4/{id}/mount", post(saves::ps4_mount))
        .route("/api/saves/ps4/{id}/unmount", post(saves::ps4_unmount))
        .route("/api/saves/ftp/{id}/list", get(saves::ftp_list))
        .route("/api/update/status", get(update::status))
        .route("/api/update/apply", post(update::apply))
        .route("/api/logs", get(logs::list).delete(logs::clear))
        .route("/api/logs/file", get(logs::file))
        .route("/api/logserver/status", get(payload_output::status))
        .route("/api/logserver/start", post(payload_output::start))
        .route("/api/logserver/stop", post(payload_output::stop))
        .route("/api/logserver/logs", get(payload_output::lines))
        .route("/api/kernel-log/status", get(kernel::status))
        .route("/api/kernel-log/start", post(kernel::start))
        .route("/api/kernel-log/stop", post(kernel::stop))
        .route("/api/kernel-log/connect", post(kernel::connect))
        .route("/api/kernel-log/disconnect", post(kernel::disconnect))
        .route("/api/kernel-log/logs", get(kernel::lines).delete(kernel::clear))
        // The web UI calls the same group /api/kernellog/..., which is the
        // name the Node backend mounted it under.
        .route("/api/kernellog/status", get(kernel::status))
        .route("/api/kernellog/start", post(kernel::start))
        .route("/api/kernellog/stop", post(kernel::stop))
        .route("/api/kernellog/connect", post(kernel::connect))
        .route("/api/kernellog/disconnect", post(kernel::disconnect))
        .route("/api/kernellog/logs", get(kernel::lines).delete(kernel::clear))
        .route("/api/payloads", get(payloads::list))
        .route(
            "/api/payloads/upload",
            post(payloads::upload).layer(axum::extract::DefaultBodyLimit::max(90 * 1024 * 1024)),
        )
        .route("/api/payloads/defaults", get(payloads::defaults))
        .route("/api/payloads/defaults/restore", post(payloads::restore_defaults))
        .route("/api/payloads/fetch-url", post(payloads::fetch_url))
        .route("/api/payloads/fetch-assets", post(payloads::fetch_assets))
        .route("/api/payloads/send-raw", post(payloads::send_raw))
        .route("/api/payloads/send/{id}", post(payloads::send_id))
        .route("/api/payloads/{id}", axum::routing::delete(payloads::remove))
        .route("/api/payloads/{id}/console-type", put(payloads::set_console_type))
        .route("/api/payloads/{id}/check-update", get(payloads::check_update))
        .route("/api/payloads/{id}/update", put(payloads::update))
        .route("/api/ps5/send", post(payloads::send))
        .route("/api/ps5control/find", get(ps5control::find))
        .route("/api/ps5control/scan", get(ps5control::scan))
        .route("/api/ps5control/arp", get(ps5control::arp))
        .route("/api/ps5/status/{ip}", get(console::status))
        .route("/api/remoteplay/discover", get(console::discover))
        .route("/api/remoteplay/wake", post(console::wake))
        .route("/api/remoteplay/get-pin", post(pairing::get_pin))
        .route(
            "/api/remoteplay/activate-account",
            post(pairing::activate_account),
        )
        .route("/api/remoteplay/register", post(pairing::register))
        .route("/api/remoteplay/standby", post(remoteplay::standby))
        .route("/api/remoteplay/health", get(remoteplay::health))
        .route("/api/remoteplay/live-status", get(remoteplay::live_status))
        .route("/api/remoteplay/quick-status", get(remoteplay::quick_status))
        .route("/api/remoteplay/retry-status", get(remoteplay::retry_status))
        .route("/api/remoteplay/quick-start", post(remoteplay::quick_start))
        .route("/api/remoteplay/quick-stop", post(remoteplay::quick_stop))
        .route("/api/remoteplay/sessions/start", post(remoteplay::quick_start))
        .route("/api/remoteplay/sessions/stop-all", post(remoteplay::stop_all))
        .route("/api/remoteplay/sessions/{id}", get(remoteplay::session))
        .route(
            "/api/remoteplay/sessions/{id}/stop",
            post(remoteplay::stop_session),
        )
        .route("/api/remoteplay/sessions/{id}/input", post(remoteplay::input))
        .route(
            "/api/remoteplay/sessions/{id}/release-all",
            post(remoteplay::release_all),
        )
        .route("/api/remoteplay/sessions/{id}/idr", post(remoteplay::idr))
        .route("/api/remoteplay/sessions/{id}/stream", get(remoteplay::stream))
        .route(
            "/api/remoteplay/sessions/{id}/webrtc",
            post(remoteplay::webrtc_offer),
        )
        .route(
            "/api/remoteplay/sessions/{id}/webrtc/{viewer}/answer",
            post(remoteplay::webrtc_answer),
        )
        .route(
            "/api/remoteplay/sessions/{id}/webrtc/{viewer}/close",
            post(remoteplay::webrtc_close),
        )
        .route(
            "/api/remoteplay/sessions/{id}/video.mjpeg",
            get(remoteplay::video),
        )
        .route("/api/convert/queue/all", get(queue::all))
        .route("/api/convert/queue/clear-finished", post(queue::clear_finished))
        .route(
            "/api/convert/convert/queue",
            get(queue::convert_queue).post(queue::add_convert),
        )
        .route(
            "/api/convert/extract/queue",
            get(queue::extract_queue).post(queue::add_extract),
        )
        .route("/api/convert/extract/check", post(queue::check_extract))
        .route(
            "/api/convert/install/queue",
            get(queue::install_queue).post(queue::add_install),
        )
        .route("/api/convert/install/settings", get(queue::install_preflight))
        .route("/api/convert/install/{id}", get(queue::job_log))
        .route(
            "/api/convert/extract/queue/{id}/password",
            post(queue::extract_password),
        )
        .route("/api/convert/extract/{id}", get(queue::job_log))
        .route("/api/convert/convert/{id}", get(queue::job_log))
        .route("/api/convert/convert/{id}/cancel", post(queue::cancel))
        .route(
            "/api/convert/browser-prefs",
            get(browser::prefs).put(browser::save_prefs),
        )
        .route(
            "/api/convert/network-folders",
            get(browser::folders).post(browser::add_folder),
        )
        .route(
            "/api/convert/network-folders/{id}",
            axum::routing::delete(browser::remove_folder),
        )
        .route("/api/convert/{kind}/queue", get(queue::one))
        .route("/api/convert/{kind}/queue/pause", post(queue::pause))
        .route("/api/convert/{kind}/queue/resume", post(queue::resume))
        .route("/api/convert/{kind}/queue/clear", post(queue::clear))
        .route(
            "/api/convert/{kind}/queue/clear-finished",
            post(queue::clear_finished),
        )
        .route(
            "/api/convert/{kind}/queue/{id}",
            axum::routing::delete(queue::remove),
        )
        .route("/api/convert/{kind}/queue/{id}/retry", post(queue::retry))
        .route("/api/convert/{kind}/queue/{id}/move", post(queue::move_job))
        .route("/api/downloader", get(downloader::list))
        .route("/api/downloader/sources", get(downloader::sources))
        .route("/api/downloader/start", post(downloader::start))
        .route(
            "/api/downloader/torrent",
            post(downloader::upload_torrent).layer(axum::extract::DefaultBodyLimit::max(9 * 1024 * 1024)),
        )
        .route("/api/downloader/queue", get(downloader::queue))
        .route("/api/downloader/queue/pause", post(downloader::pause))
        .route("/api/downloader/queue/resume", post(downloader::resume))
        .route(
            "/api/downloader/queue/clear-finished",
            post(downloader::clear_finished),
        )
        .route("/api/downloader/local-roots", get(local::roots))
        .route("/api/downloader/local-browse", post(local::browse))
        .route(
            "/api/downloader/{id}",
            get(downloader::one).delete(downloader::remove),
        )
        .route("/api/downloader/{id}/retry", post(downloader::retry))
        .route("/api/downloader/{id}/cancel", post(downloader::cancel))
        .route("/api/convert/sources", get(sources::list).post(sources::create))
        .route(
            "/api/convert/sources/{id}",
            put(sources::update).delete(sources::remove),
        )
        .route("/api/convert/sources/{id}/browse", post(sources::browse))
        .route("/api/convert/sources/{id}/test", post(sources::test))
        .route("/api/convert/sources/{id}/move", post(sources::move_path))
        .route("/api/convert/sources/{id}/delete", post(sources::delete))
        .route("/api/convert/local/roots", get(local::roots))
        .route("/api/convert/local/browse", post(local::browse))
        .route("/api/convert/local/mkdir", post(local::mkdir))
        .route("/api/convert/local/delete", post(local::delete))
        .route("/api/convert/local/move", post(local::move_path))
        .route("/api/convert/local/copy", post(local::copy_path))
        .route("/api/convert/local/import-file", post(local::import_file))
        .route("/api/convert/local/import-folder", post(local::import_folder))
        .route("/api/convert/paths", get(local::paths))
        .route("/api/convert/platform", get(local::platform))
        .route(
            "/api/convert/ftp/upload/queue",
            get(queue::upload_queue).post(queue::add_upload),
        )
        .route("/api/convert/ftp/upload/{id}", get(queue::job_log))
        // The upload screen has its own pause and resume buttons.
        .route("/api/convert/ftp/upload/queue/pause", post(queue::pause))
        .route("/api/convert/ftp/upload/queue/resume", post(queue::resume))
        .route("/api/convert/upload", put(local::upload))
        .route("/api/convert/transfer/queue", post(transfer::queue))
        .route("/api/convert/mkpfs/status", get(mkpfs::status))
        .route("/api/convert/mkpfs/upgrade", post(mkpfs::upgrade))
        .route(
            "/api/convert/mkpfs/files",
            get(mkpfs::files).delete(mkpfs::remove),
        )
        .route(
            "/api/convert/mkpfs/import-folder-from-smb",
            post(mkpfs::import_folder),
        )
        .route(
            "/api/convert/mkpfs/import-folder-from-smb/{id}",
            get(mkpfs::import_status),
        )
        .route("/api/convert/pkg/status", get(mkpfs::pkg_status))
        .route("/api/convert/pkg/upgrade", post(mkpfs::upgrade))
        .route("/api/convert/ftp/browse", post(files::browse))
        .route("/api/convert/ftp/mkdir", post(files::mkdir))
        .route("/api/convert/ftp/delete", post(files::delete))
        .route("/api/convert/ftp/move", post(files::rename))
        .route("/api/convert/ftp/du", post(files::disk_usage))
        .route("/api/convert/ftp/chmod", post(files::chmod))
        .route(
            "/api/library/ps4/pkg/{token}/{name}",
            get(library::serve_pkg).head(library::serve_pkg),
        )
        .route("/api/library/{ip}/ps4/install", post(library::ps4_install))
        .route("/api/library/{ip}/overview", get(library::overview))
        .route("/api/library/{ip}/start", post(library::start))
        .route("/api/library/{ip}/icon/{title_id}", get(library::icon))
        .route("/api/library/{ip}/job", get(library::job))
        .route("/api/library/{ip}/job/cancel", post(library::cancel_job))
        .route("/api/library/{ip}/scan", post(library::scan))
        .route(
            "/api/library/{ip}/games/{title_id}/{op}",
            post(library::operation),
        )
        .route("/api/library/{ip}/ps4", get(library::ps4))
        .route("/api/library/{ip}/ps4/packages", get(library::ps4_packages))
        .route("/api/library/{ip}/ps4-game", post(library::ps4_game))
        .route(
            "/api/library/{ip}/ps4/{title_id}/uninstall",
            post(library::ps4_uninstall),
        )
        .route("/api/forge/{ip}/status", get(forge::status))
        .route("/api/forge/{ip}/start", post(forge::start))
        .route("/api/forge/{ip}/stop", post(forge::stop))
        .route("/api/forge/{ip}/api/{tail}", any(forge::passthrough))
        .route("/api/{*rest}", any(meta::not_here))
        .fallback(get(web::page))
        .with_state(state)
}
