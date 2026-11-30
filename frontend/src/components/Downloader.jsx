import { useState, useEffect, useCallback, useRef } from 'react';
import PathField from './UI/PathField';
import { api, apiSafe } from '../lib/api.js';

// Compact download form. Job history / progress moved entirely to the Queue
// tab, so this view focuses on the single task of "add a URL to the queue".
// The user can pick a destination folder from the Browse tab via the file
// browser's ✓ Pick action and paste it here, or just type a path.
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

  const start = async () => {
    const trimmed = url.trim();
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

        await api.post('/downloader/start', body);
      }
      onNotification?.(directPs5Torrent ? 'Torrent sent to PS5; download started' : 'Download added to queue', 'success');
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

      <div className="comp-card-body">
        <div className="flex-col gap-md">
          <div>
            <label className="text-sm text-muted mb-sm" style={{ display: 'block' }}>URL</label>
            <input
              className="input"
              value={url} onChange={e => setUrl(e.target.value)}
              placeholder="https://example.com/file.iso  ·  magnet:?xt=urn:btih:…"
            />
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
                    <input className="input" value={ps5Path} onChange={e => setPs5Path(e.target.value)} placeholder="/data/homebrew" />
                  </div>}
                </div>
                <div className="text-xs text-muted mt-sm">
                  {directPs5Torrent ? (
                    <>The app sends the Transmission payload, adds this torrent and tracks its progress here. Choose a download folder once in Transmission settings first; torrents go straight to the PS5.</>
                  ) : (
                    <>For a direct HTTP URL, the console fetches it itself and needs zftpd 1.6.0+ <code>zhttp</code>.</>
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
                  <input className="input" value={smbSubdir} onChange={e => setSmbSubdir(e.target.value)} placeholder="downloads" />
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

          <button className="btn btn-success btn-block" onClick={start} disabled={submitting}>
            {submitting ? '⏳ Adding…' : '＋ Add to queue'}
          </button>
        </div>
      </div>
    </div>
  );
}
