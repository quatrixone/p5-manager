# The port off Node - what it covered

The Node backend is gone; this is the record of what was moved and where the
tricky parts went. Every route the React build calls is served by the core
(`crates/p5-api/src/router.rs` is the whole list).

## Done

- **A** the small, mechanical ones: the kernel log under the name the UI calls
  it by (and `connect`, which is the one that works - klogsrv on the console is
  the server, so the core connects out to it), `settings/restart`, the file
  browser's remembered folders, Windows network folders, importing a file or a
  folder into the work folder, a rename and a delete on a share, cancelling a
  conversion, the upload queue's own pause and resume, an edit to one curated
  input script, and the editor for the curated lists
  (`GET|PUT /api/builtin/files/{name}`).
- **B** the payload library: the curated default list, the payloads this
  project builds itself put back in place (`payloads::ensure_vendored`, which
  also runs at startup - a fresh installation had none before), and checking
  and taking an update of one from its GitHub release
  (`p5_domain::payload::pick_release_asset` never swaps a PS5 build for the
  PS4 one).
- **C** `GET|POST /api/backup`: the whole installation as a zip, and read back.
  The payload files really are in it now; the Node version listed them without
  the path and quietly shipped none.
- **D** the work folder (`<USER_DATA_DIR>/mkpfs`) and what the Convert screen
  is told about the pip-installed PS4 tooling: nothing is pretended to be
  installed, because a conversion goes through PS5 Dump Forge.
- **E** finding a console: every address of every local network at once
  (`p5_domain::lan` + `p5_console::ddp::scan`), and the MAC out of this
  machine's own ARP table so one can be woken later.
- **F** Remote Play pairing: the account (`offact`), the code the console shows
  (`rp-get-pin`) and `p5rp regist`. A PS4 answers through a log file over FTP.
  The Python sidecar is gone with it.
- **G** the two-pane copy and move (`/api/convert/transfer/queue`): one job per
  file in the send queue, which now carries a file onto this machine and off a
  console as well as onto one - console to console goes straight through
  without landing here.
- **H** installing a package a catalog listed: one job that fetches it (checked
  against the checksum when the listing pins one), then the install queue on a
  PS5 or Remote Package Installer on a PS4.

## Left out on purpose

- `POST /api/convert/sources/{id}/import-file`: the Node backend had no such
  route either, so the SMB "import" button in the file browser was already
  dead. Either the button goes or the route is written - decide it with the UI.
- `POST /api/convert/ftp/copy`: a copy on one console, which the UI never
  called. The two-pane transfer does it with a queue and progress instead.
- `POST /api/payloads/fetch`: the frontend's own dead code, removed with it.

## Still Node, and not part of the app

The marketplace's maintainer tooling, which runs on this repository rather
than in the app: `scripts/build-store-index.mjs`, `scripts/store-accept.mjs`,
`scripts/prepare-catalog.mjs` and the libraries they share in `scripts/lib/`.
Porting them would mean a small Rust tool with the item rules, the index and
the submission parsing in it.

## Not rebuilt yet

- The Windows package. `.github/workflows/core.yml` builds the binary on
  Windows; the zip that used to carry Node, Python and a launcher
  (`packaging/`, `windows-portable.yml`) was deleted with them, and a new one
  around `p5manager.exe` + `p5rp.exe` + `frontend/dist` has to be written.
- Publishing a build for the in-app update. `update.rs` fetches a binary and
  its checksum from a release; nothing publishes those yet.
- The phone does not carry the payloads the app builds itself, so pairing and
  the save mounter still need a host for those files.
