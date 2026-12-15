import { useState, useEffect, useCallback, useRef } from 'react';
import PathField from './UI/PathField';
import Modal from './UI/Modal';
import { api, apiSafe } from '../lib/api.js';

// Compact download form. Job history / progress moved entirely to the Queue
// tab, so this view focuses on the single task of "add a URL to the queue".
// Every destination - this machine, a share, a console - has the same
// Browse button next to its path, which opens the folder picker onto that
// place; typing a path still works.
export default function Downloader({ profiles = [], onNotification, onOpenQueue }) {
  const [url, setUrl] = useState('');
  const [filename, setFilename] = useState('');
  const [torrentFile, setTorrentFile] = useState(null);
  const torrentInput = useRef(null);
  const [destKind, setDestKind] = useState('local');
  // Default to the canonical /data/downloads folder. We fetch the
  // authoritative path from /api/convert/paths once on mount so the
  // value tracks server-side overrides (USER_DATA_DIR env, etc.).
  const [destPath, setDestPath] = useState('/data/downloads');
  const [smbSourceId, setSmbSourceId] = useState('');
  const [smbSubdir, setSmbSubdir] = useState('');
  // The manager fetches torrent contents before writing to any destination.
  const [ps5Ip, setPs5Ip] = useState('');
  const [ps5Path, setPs5Path] = useState('/data/homebrew');
  const [overwrite, setOverwrite] = useState(false);
  // Unpacking a finished download. An archive on a share or on the console is
  // fetched here by the extract queue, unpacked and put back, so the option
  // means the same wherever the file lands.
  const [unpack, setUnpack] = useState(false);
  const [password, setPassword] = useState('');
  // A share page that only hands its file to a browser (a CAPTCHA, a wait, a
  // Cloudflare check) is opened here, in the app, so the user never leaves it:
  // they clear the check in the frame and bring the real link back.
  const [pageOpen, setPageOpen] = useState(false);
  const [pasted, setPasted] = useState('');
  const isWebLink = /^https?:\/\//i.test(url.trim());
  // A link grabbed off the page needs no second press: it goes to the queue as
  // it is caught. Anything that is not a fresh http link (the share page's own
  // address included) is ignored, so a stale clipboard cannot start a job.
  const landsIn = destKind === 'ps5'
    ? `the console ${ps5Ip || '(none chosen)'} - ${ps5Path.trim() || '/'}`
    : destKind === 'smb'
      ? `the share ${(smbSources.find(x => String(x.id) === String(smbSourceId)) || {}).name || '(none chosen)'}${smbSubdir.trim() ? ` - ${smbSubdir.trim()}` : ''}`
      : `this machine - ${destPath.trim() || '/'}`;
  const grab = (link) => {
    const found = (link || '').trim();
    if (!/^https?:\/\//i.test(found) || found === url.trim()) return false;
    setUrl(found);
    setPasted('');
    setPageOpen(false);
    start(found);
    return true;
  };
  const looksLikeAnArchive = /\.(zip|rar|7z|r\d\d|z\d\d|00\d|tar|tgz|tar\.gz|tar\.xz|gz|xz)(\?|$)/i
    .test(url.trim().split(/[?#]/)[0] || '') || !!filename.trim().match(/\.(zip|rar|7z|tar|gz|xz)$/i);
  const [smbSources, setSmbSources] = useState([]);
  const [submitting, setSubmitting] = useState(false);
  const directPs5Torrent = destKind === 'ps5'
    && (!!torrentFile || /^magnet:\?/i.test(url.trim()) || /\.torrent(?:\?|$)/i.test(url.trim()));

  const refreshSources = useCallback(async () => {
    const d = await apiSafe.get('/downloader/sources');
    if (!d) return;
    setSmbSources(d.smb || []);
    if (!smbSourceId && d.smb && d.smb[0]) setSmbSourceId(String(d.smb[0].id));
  }, [smbSourceId]);

  useEffect(() => { refreshSources(); }, [refreshSources]);

  // Pull the server-side default download folder so the input reflects
  // wherever USER_DATA_DIR actually points to (useful when tests
  // override it or when running outside Docker).
  useEffect(() => {
    apiSafe.get('/convert/paths').then(d => { if (d?.downloads) setDestPath(d.downloads); });
  }, []);

  useEffect(() => {
    if (ps5Ip || profiles.length === 0) return;
    const def = profiles.find(p => p.is_default) || profiles[0];
    if (def) setPs5Ip(def.ip_address);
  }, [profiles, ps5Ip]);

  // Where the browser lets a page read the clipboard - https, or localhost -
  // the copied link is caught by itself, so the share page is the last thing
  // the user touches. Only while this window is open, and only an http link.
  const grabRef = useRef(grab);
  grabRef.current = grab;
  useEffect(() => {
    if (!pageOpen || !navigator.clipboard?.readText) return undefined;
    let last = '';
    const look = async () => {
      if (!document.hasFocus()) return;
      try {
        const text = (await navigator.clipboard.readText()).trim();
        if (text && text !== last) { last = text; grabRef.current(text); }
      } catch (_) { /* the browser said no; the paste box still works */ }
    };
    const timer = setInterval(look, 800);
    return () => clearInterval(timer);
  }, [pageOpen]);

  const start = async (grabbed) => {
    const trimmed = (typeof grabbed === 'string' ? grabbed : url).trim();
    const uploadingTorrent = !!torrentFile;
    if (!uploadingTorrent && !trimmed) return onNotification?.('URL or torrent file required', 'error');
    if (!uploadingTorrent && !/^https?:\/\//i.test(trimmed) && !/^magnet:\?/i.test(trimmed)) {
      return onNotification?.('URL must be http(s) or magnet:?', 'error');
    }
    if (destKind === 'local' && !destPath.trim()) return onNotification?.('Destination directory required', 'error');
    if (destKind === 'smb' && !smbSourceId) return onNotification?.('SMB source required', 'error');
    if (destKind === 'ps5' && !ps5Ip) return onNotification?.('Select a console first.', 'error');
    if (destKind === 'ps5' && !directPs5Torrent && !ps5Path.trim().startsWith('/')) return onNotification?.('Console folder must be an absolute path', 'error');

    setSubmitting(true);
    try {
      if (uploadingTorrent) {
        const form = new FormData();
        form.append('file', torrentFile);
        form.append('dest_kind', destKind);
        if (destKind === 'local') form.append('dest_path', destPath.trim());
        else if (destKind === 'smb') {
          form.append('smb_source_id', smbSourceId);
          form.append('smb_subdir', smbSubdir.trim());
        } else {
          form.append('ps5_ip', ps5Ip);
          form.append('dest_path', ps5Path.trim());
        }
        const res = await api.raw('/downloader/torrent', { method: 'POST', body: form });
        const data = await res.json();
        if (!res.ok) throw new Error(data?.error || `HTTP ${res.status}`);
      } else {
        const body = {
          url: trimmed,
          filename: filename.trim() || undefined,
          dest_kind: destKind,
          overwrite,
        };
        if (destKind === 'local') body.dest_path = destPath.trim();
        else if (destKind === 'ps5') { body.ps5_ip = ps5Ip; body.dest_path = ps5Path.trim(); body.filename = undefined; }
        else { body.smb_source_id = smbSourceId; body.smb_subdir = smbSubdir.trim() || undefined; }
        if (unpack) body.unpack = true;
        if (password) body.password = password;

        await api.post('/downloader/start', body);
      }
      if (directPs5Torrent) {
        onNotification?.('Torrent sent to PS5; download started', 'success');
      } else {
        // One transfer runs at a time, so a new job often waits. Saying only
        // "added" reads as "nothing happened" when something is already going.
        const queue = await apiSafe.get('/downloader');
        const ahead = (queue || []).filter(j => j.status === 'running' || j.status === 'queued').length - 1;
        onNotification?.(
          ahead > 0
            ? `Added - ${ahead} transfer${ahead > 1 ? 's' : ''} ahead of it. It starts when they finish (Tasks shows the line).`
            : 'Download started.',
          'success',
        );
      }
      setUrl('');
      setFilename('');
      setTorrentFile(null);
      if (torrentInput.current) torrentInput.current.value = '';
      onOpenQueue?.();
    } catch (e) { onNotification?.(e.message, 'error'); }
    setSubmitting(false);
  };

  return (
    <div className="comp-card">
      <div className="comp-card-header">
        <div>
          <span className="comp-card-title">⬇️ Downloads</span>
          <div className="text-xs text-muted mt-xs">
            Add a URL or upload a torrent for any destination. PS5 torrents start automatically and show progress in Tasks.
          </div>
        </div>
      </div>

      <Modal
        isOpen={pageOpen}
        onClose={() => setPageOpen(false)}
        title="The page, here"
        footer={<div className="flex gap-sm items-center flex-wrap" style={{ width: '100%' }}>
          <input
            className="input flex-1" style={{ minWidth: 200 }} autoFocus
            value={pasted} onChange={e => setPasted(e.target.value)}
            onPaste={e => { if (grab(e.clipboardData?.getData('text'))) e.preventDefault(); }}
            onKeyDown={e => { if (e.key === 'Enter') grab(pasted); }}
            placeholder="Paste the link here - it starts by itself"
          />
          <button
            type="button" className="btn btn-primary"
            disabled={!/^https?:\/\//i.test(pasted.trim())}
            onClick={() => grab(pasted)}
          >Use this link</button>
          <div className="text-xs text-muted" style={{ width: '100%' }}>
            Goes to <b>{landsIn}</b>. Close this window to choose somewhere else.
          </div>
        </div>}
      >
        <div className="flex-col gap-sm">
          <div className="text-xs text-muted">
            Clear whatever the page asks for, then right-click (or long-press) its Download button and
            choose <b>Copy link address</b>. <b>Clicking that button does nothing here on purpose</b> -
            a click would save the file into this device instead of sending it where you chose, so the
            frame is not allowed to start a download. The copied link is caught as soon as you paste it
            below (where the browser allows it, even without pasting) and the download starts by
            itself: the file is fetched by the server and streamed to the destination, never through
            your browser.
            {' '}<a href={url.trim()} target="_blank" rel="noreferrer noopener">Open in a new tab</a> if the
            page refuses to show here.
          </div>
          {pageOpen && (
            <iframe
              title="The share page"
              src={url.trim()}
              referrerPolicy="no-referrer"
              sandbox="allow-scripts allow-same-origin allow-forms allow-popups allow-popups-to-escape-sandbox"
              style={{ width: '100%', height: '60vh', border: '1px solid var(--border)', borderRadius: 8, background: '#fff' }}
            />
          )}
        </div>
      </Modal>

      <div className="comp-card-body">
        <div className="flex-col gap-md">
          <div>
            <label className="text-sm text-muted mb-sm" style={{ display: 'block' }}>URL</label>
            <div className="flex gap-xs items-center" style={{ minWidth: 0 }}>
              <input
                className="input flex-1"
                value={url} onChange={e => setUrl(e.target.value)}
                placeholder="https://example.com/file.iso  ·  magnet:?xt=urn:btih:…"
              />
              <button
                type="button" className="btn btn-secondary" style={{ flexShrink: 0 }}
                disabled={!isWebLink}
                onClick={() => { setPasted(''); setPageOpen(true); }}
                title="Open this page here, clear its check, and bring the direct link back"
              >🌐 Open page</button>
            </div>
            <div className="text-xs text-muted mt-xs">
              A page that asks for a CAPTCHA or a countdown gives its file to a browser only. Open it
              here, click its own Download, then copy that link back into the box.
            </div>
          </div>

          <div>
            <label className="text-sm text-muted mb-sm" style={{ display: 'block' }}>Torrent file <span className="text-muted">(optional)</span></label>
            <input ref={torrentInput} className="input" type="file" accept=".torrent,application/x-bittorrent" onChange={e => setTorrentFile(e.target.files?.[0] || null)} />
          </div>

          {destKind !== 'ps5' && (
            <div>
              <label className="text-sm text-muted mb-sm" style={{ display: 'block' }}>Filename <span className="text-muted">(optional)</span></label>
              <input className="input" value={filename} onChange={e => setFilename(e.target.value)} placeholder="(auto-detected)" />
            </div>
          )}

          <div className="downloader-dest">
            <div className="flex items-center justify-between flex-wrap gap-sm">
              <span className="text-sm font-medium">📍 Destination</span>
              <div className="tabs" style={{ borderBottom: 'none' }}>
                <button
                  type="button"
                  className={`tab-item ${destKind === 'local' ? 'active' : ''}`}
                  onClick={() => setDestKind('local')}
                >
                  💾 Local
                </button>
                <button
                  type="button"
                  className={`tab-item ${destKind === 'smb' ? 'active' : ''}`}
                  onClick={() => setDestKind('smb')}
                >
                  📂 SMB
                </button>
                <button
                  type="button"
                  className={`tab-item ${destKind === 'ps5' ? 'active' : ''}`}
                  onClick={() => setDestKind('ps5')}
                >
                  🎮 PS5
                </button>
              </div>
            </div>

            {destKind === 'ps5' ? (
              <div>
                <div className={directPs5Torrent ? '' : 'grid-2'}>
                  <div>
                    <label className="text-xs text-muted mb-sm" style={{ display: 'block' }}>Console</label>
                    <select className="select" value={ps5Ip} onChange={e => setPs5Ip(e.target.value)}>
                      <option value="">— Select a console —</option>
                      {profiles.map(p => (
                        <option key={p.id} value={p.ip_address}>{p.name} ({p.ip_address})</option>
                      ))}
                    </select>
                  </div>
                  {!directPs5Torrent && <div>
                    <label className="text-xs text-muted mb-sm" style={{ display: 'block' }}>Folder on the console</label>
                    <PathField
                      value={ps5Path}
                      onChange={setPs5Path}
                      placeholder="/data/homebrew"
                      fallbackPath="/data"
                      source={{ kind: 'ps5', ip: ps5Ip }}
                      browseTitle={ps5Ip ? 'Browse the console over FTP' : 'Select a console first'}
                      pickerTitle="Pick a folder on the console"
                      disabled={!ps5Ip}
                    />
                  </div>}
                </div>
                <div className="text-xs text-muted mt-sm">
                  {directPs5Torrent ? (
                    <>The app sends the Transmission payload, adds this torrent and tracks its progress here. Choose a download folder once in Transmission settings first; torrents go straight to the PS5.</>
                  ) : (
                    <>A direct HTTP URL is streamed straight onto the console over FTP - several connections at once, nothing written on this machine, and the file only gets its real name once every byte is there. A share page (MediaFire, PixelDrain, GoFile, Google Drive and the rest) is followed to the file on it.</>
                  )}
                </div>
                {directPs5Torrent && ps5Ip && (
                  <a className="btn btn-secondary btn-sm mt-sm" href={`http://${ps5Ip}:9092/`} target="_blank" rel="noreferrer">Open PS5 Transmission settings</a>
                )}
              </div>
            ) : destKind === 'local' ? (
              <div>
                <label className="text-xs text-muted mb-sm" style={{ display: 'block' }}>Folder on the manager</label>
                <PathField
                  value={destPath}
                  onChange={setDestPath}
                  placeholder="/data/downloads"
                  fallbackPath="/data/downloads"
                  browseTitle="Browse folders graphically"
                  pickerTitle="Pick download folder"
                />
                <div className="text-xs text-muted mt-sm">
                  Files are saved to <code>/data/downloads</code> by default. Choose <b>Browse…</b> to select another folder, or enter its path.
                </div>
              </div>
            ) : (
              <div className="grid-2">
                <div>
                  <label className="text-xs text-muted mb-sm" style={{ display: 'block' }}>SMB source</label>
                  <select className="select" value={smbSourceId} onChange={e => setSmbSourceId(e.target.value)}>
                    <option value="">— Select a source —</option>
                    {smbSources.map(s => (
                      <option key={s.id} value={s.id}>{s.name}</option>
                    ))}
                  </select>
                </div>
                <div>
                  <label className="text-xs text-muted mb-sm" style={{ display: 'block' }}>Sub-folder</label>
                  <PathField
                    value={smbSubdir}
                    onChange={setSmbSubdir}
                    placeholder="downloads"
                    fallbackPath=""
                    source={{ kind: 'smb', id: smbSourceId }}
                    browseTitle={smbSourceId ? 'Browse the share' : 'Select a source first'}
                    pickerTitle="Pick a folder on the share"
                    disabled={!smbSourceId}
                  />
                </div>
              </div>
            )}
          </div>

          {destKind !== 'ps5' && (
            <label className="flex items-center gap-sm" style={{ cursor: 'pointer' }}>
              <input type="checkbox" checked={overwrite} onChange={e => setOverwrite(e.target.checked)} />
              <span className="text-sm">Overwrite if file already exists</span>
            </label>
          )}

          {!directPs5Torrent && (
            <div className="flex-col gap-sm">
              <label className="flex items-center gap-sm" style={{ cursor: 'pointer' }}>
                <input type="checkbox" checked={unpack} onChange={e => setUnpack(e.target.checked)} />
                <span className="text-sm">Unpack the archive when it lands</span>
              </label>
              <label className="text-xs text-muted" htmlFor="download-password">
                Password <span className="text-muted">(for a share link that asks for one, or an encrypted archive)</span>
              </label>
              <input
                id="download-password"
                className="input"
                type="password"
                autoComplete="new-password"
                value={password}
                onChange={e => setPassword(e.target.value)}
                placeholder="Leave empty if neither needs one"
              />
              {unpack && (
                <>
                  <div className="text-xs text-muted">
                    {destKind === 'local'
                      ? <>It is unpacked next to the archive, into a folder named after it. Follow it in Tasks.</>
                      : destKind === 'ps5'
                        ? <>The console unpacks it itself with the <code>unrar-ps5</code> payload (needs etaHEN or an ELF loader on port 9021) - nothing comes back over the network, and the archive is removed when it is done. If the console cannot, it is fetched back here instead.</>
                        : <>The archive is fetched back here to unpack, and what comes out goes back to the share - so there has to be room here for it. Follow it in Tasks.</>}
                  </div>
                </>
              )}
              {unpack && !looksLikeAnArchive && url.trim() && (
                <div className="text-xs" style={{ color: 'var(--yellow, #d7a21a)' }}>
                  That address does not look like a zip, rar or 7z - if it is not an archive, nothing will be unpacked.
                </div>
              )}
            </div>
          )}

          <button className="btn btn-success btn-block" onClick={start} disabled={submitting}>
            {submitting ? '⏳ Adding…' : '＋ Add to queue'}
          </button>
        </div>
      </div>
    </div>
  );
}
