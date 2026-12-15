import { useCallback, useEffect, useMemo, useState } from 'react';
import Modal from './UI/Modal';
import useVisiblePolling from '../hooks/useVisiblePolling';
import { api, apiSafe } from '../lib/api.js';
import ConsoleGameActions from './ConsoleGameActions';
import ProgressBar from './UI/ProgressBar';
import PathField from './UI/PathField';

// PS5 library comes from ShadowMountPlus and supports storage operations.
// PS4 library is an informational view read from app.db over FTP.

const fmtBytes = (n) => {
  if (!n && n !== 0) return '';
  if (n >= 1e12) return `${(n / 1e12).toFixed(2)} TB`;
  if (n >= 1e9) return `${(n / 1e9).toFixed(1)} GB`;
  if (n >= 1e6) return `${Math.round(n / 1e6)} MB`;
  return `${Math.max(1, Math.round(n / 1e3))} KB`;
};
const OP_LABEL = { move: 'Move', copy: 'Copy', unpack: 'Unpack', delete: 'Delete' };
const sizeOf = (g) => g.size_bytes || g.app_db_size_bytes || 0;
const isFolderSource = (g) => [g?.source_type, g?.image_type, g?.type]
  .some(type => ['folder', 'directory'].includes(String(type || '').toLowerCase()));
// An installed PKG is the console's own installation, not a Homebrew source:
// ShadowMount refuses to copy, move, unpack or delete one (403 EPERM), so the
// package carry does the copying and the console's uninstall does the delete.
const isInstalledPkg = (g) => g?.installed_pkg === true
  || String(g?.source_type || '').toLowerCase() === 'pkg';

function GameIcon({ game }) {
  const [broken, setBroken] = useState(false);
  if (!game.icon || broken) {
    return <div className="lib-icon lib-icon-fallback">{(game.title_name || game.title_id).slice(0, 2).toUpperCase()}</div>;
  }
  return <img className="lib-icon" src={game.icon} alt="" loading="lazy" onError={() => setBroken(true)} />;
}

export default function Library({ profiles = [], onNotification }) {
  const [ip, setIp] = useState('');
  const selectedProfile = profiles.find(p => p.ip_address === ip);
  const isPs4Profile = String(selectedProfile?.console_type || '').toLowerCase() === 'ps4';
  const [data, setData] = useState(null);
  const [error, setError] = useState(null); // { message, reason, can_start, has_payload }
  const [starting, setStarting] = useState(false);
  const [waking, setWaking] = useState(false);
  const [loading, setLoading] = useState(false);
  const [query, setQuery] = useState('');
  const [sortBy, setSortBy] = useState('name');
  const [storage, setStorage] = useState('all');
  const [selected, setSelected] = useState(null); // title_id shown in the details modal
  const [picker, setPicker] = useState(null); // { game, op } - destination dialog
  const [dest, setDest] = useState('');
  const [destIp, setDestIp] = useState(''); // PS4 copy/move: the console the package goes to
  const [destInstall, setDestInstall] = useState(true); // let the destination install what it is handed
  const [carrySave, setCarrySave] = useState(false);
  const [customDest, setCustomDest] = useState('');
  const [deleteSource, setDeleteSource] = useState(false);
  const [deleting, setDeleting] = useState(null); // game pending delete confirmation
  const [renaming, setRenaming] = useState(null);
  // "Convert to…": the title the Forge dialog is open for, and what
  // the engine on that console says it is doing right now.
  const [converting, setConverting] = useState(null);
  const [engine, setEngine] = useState(null); // { job } | { off: true } | null while loading
  // Once a conversion starts here the dialog stays open and follows it,
  // because the console keeps the job and the Library is where it was asked for.
  const [convertJob, setConvertJob] = useState(null); // { id, job, done }
  const [renameValue, setRenameValue] = useState('');
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    if (ip || profiles.length === 0) return;
    const def = profiles.find(p => p.is_default) || profiles[0];
    if (def) setIp(def.ip_address);
  }, [profiles, ip]);

  const load = useCallback(async (quiet = false) => {
    if (!ip) return;
    if (!quiet) setLoading(true);
    try {
      const d = await api.get(isPs4Profile ? `/library/${ip}/ps4` : `/library/${ip}/overview`);
      setData(isPs4Profile ? { ...d, volumes: [], destinations: [], job: null } : d);
      setError(null);
    } catch (e) {
      if (!quiet) { setData(null); setError({ message: e.message, ...(e.data || {}) }); }
    } finally {
      if (!quiet) setLoading(false);
    }
  }, [ip, isPs4Profile]);

  // Clear the old console's error too, or the card names the console you just
  // switched away from until the new request comes back.
  useEffect(() => { setData(null); setSelected(null); setError(null); load(); }, [load]);

  const job = data?.job && Number(data.job.job_id) > 0 ? data.job : null;
  const jobActive = !!job?.active;

  // Fast poll while a storage job runs, slow background refresh otherwise.
  // While the console is unreachable, keep trying: it shows up by itself
  // once the console is awake and ShadowMount runs.
  useVisiblePolling(() => { if (ip && error && !starting) load(); }, error ? 8000 : 0, [ip, !!error, starting]);

  // Nothing answers on a console in rest mode, so the library's "offline"
  // card is where a wake belongs - the same DDP wake the top bar sends, for
  // the console this page is pointed at (PS4 or PS5).
  const wakeConsole = async () => {
    setWaking(true);
    try {
      const d = await api.post('/remoteplay/wake', { ip });
      const who = selectedProfile?.name || ip;
      onNotification?.(d.success ? `Wake sent to ${who}` : `Wake failed: ${d.error || 'Unknown error'}`, d.success ? 'success' : 'error');
    } catch (e) { onNotification?.(`Wake error: ${e.message}`, 'error'); }
    setWaking(false);
  };

  const startShadowMount = async () => {
    setStarting(true);
    try {
      await api.post(`/library/${ip}/start`);
      onNotification?.('ShadowMount started', 'success');
      await load();
    } catch (e) { onNotification?.(e.message, 'error'); }
    setStarting(false);
  };

  useVisiblePolling(async () => {
    if (!ip || !data) return;
    if (!jobActive) { load(true); return; }
    const j = await apiSafe.get(`/library/${ip}/job`);
    if (!j) return;
    if (!j.active) {
      onNotification?.(
        j.state === 'failed' ? `${OP_LABEL[j.operation] || j.operation} ${j.title_id} failed: ${j.result_error || 'see ShadowMount log'}`
          : j.state === 'cancelled' ? `${OP_LABEL[j.operation] || j.operation} ${j.title_id} cancelled`
            : `${OP_LABEL[j.operation] || j.operation} ${j.title_id} finished`,
        j.state === 'failed' ? 'error' : 'success',
      );
      load(true);
    } else {
      setData(d => (d ? { ...d, job: j } : d));
    }
  }, jobActive ? 2000 : 15000, [ip, jobActive, !!data]);

  const games = data?.games || [];
  const counts = useMemo(() => {
    const c = {};
    for (const g of games) if (g.storage?.id) c[g.storage.id] = (c[g.storage.id] || 0) + 1;
    return c;
  }, [games]);
  const storages = useMemo(() => {
    const seen = new Map();
    for (const v of data?.volumes || []) seen.set(v.id, v.label);
    for (const g of games) if (g.storage?.id && !seen.has(g.storage.id)) seen.set(g.storage.id, g.storage.label);
    return Array.from(seen, ([id, label]) => ({ id, label }));
  }, [data, games]);
  const shown = useMemo(() => {
    const q = query.trim().toLowerCase();
    return games
      .filter(g => storage === 'all' || g.storage?.id === storage)
      .filter(g => !q || `${g.title_name} ${g.title_id}`.toLowerCase().includes(q))
      .sort((a, b) => sortBy === 'size'
        ? sizeOf(b) - sizeOf(a) || (a.title_name || a.title_id).localeCompare(b.title_name || b.title_id)
        : (a.title_name || a.title_id).localeCompare(b.title_name || b.title_id));
  }, [games, query, storage, sortBy]);
  const game = selected ? games.find(g => g.title_id === selected) : null;

  const run = async (g, op, body, okText) => {
    setBusy(true);
    try {
      await api.post(`/library/${ip}/games/${g.title_id}/${op}`, body || {});
      onNotification?.(okText, 'success');
      await load(true);
      return true;
    } catch (e) {
      onNotification?.(e.message, 'error');
      return false;
    } finally { setBusy(false); }
  };

  const mount = async (g) => {
    // ShadowMount keeps one image mounted at a time; its own page unmounts
    // the current one first, so do the same - after asking.
    const others = games.filter(x => x.mounted && x.title_id !== g.title_id);
    if (others.length && !window.confirm(`${others.map(x => x.title_name || x.title_id).join(', ')} is currently mounted. Unmount it and mount ${g.title_name || g.title_id}?`)) return;
    setBusy(true);
    try {
      for (const o of others) await api.post(`/library/${ip}/games/${o.title_id}/unmount`, {});
      await api.post(`/library/${ip}/games/${g.title_id}/mount`, {});
      onNotification?.(`Mounted ${g.title_name || g.title_id}`, 'success');
    } catch (e) { onNotification?.(e.message, 'error'); }
    setBusy(false);
    load(true);
  };

  const uninstall = (g) => {
    if (!window.confirm(`Uninstall ${g.title_name || g.title_id}?\n\nThis removes it from the console’s home screen. The Homebrew files will stay on the drive.`)) return;
    run(g, 'uninstall', {}, `Uninstalled ${g.title_name || g.title_id}`).then(ok => { if (ok) setSelected(null); });
  };

  const fixPermissions = async (g) => {
    setBusy(true);
    try {
      const result = await api.post('/convert/ftp/chmod', {
        ip,
        path: g.path,
        mode: '777',
        recursive: true,
      });
      onNotification?.(`Permissions set to 777 recursively (${result.count} items)`, 'success');
    } catch (e) {
      onNotification?.(e.message, 'error');
    } finally {
      setBusy(false);
    }
  };

  const openConvert = async (game) => {
    setConverting(game);
    setConvertJob(null);
    setEngine(null);
    // Reading never starts the payload, so "not running" is a real state to
    // show rather than an error. The picker needs this title's kind and pack
    // flags, which a Library row has not, and those come from inspecting its
    // own path - not from a library scan: that scan has a time budget and
    // leaves titles "not probed" on a full console, a different set each
    // run, so a game would go missing here for no reason the user can see.
    try {
      const jobs = await api.get(`/forge/${ip}/api/jobs`);
      const [info, places] = await Promise.all([
        apiSafe.post(`/forge/${ip}/api/inspect`, { path: game.path }),
        apiSafe.post(`/forge/${ip}/api/list_dir`, { path: null }),
      ]);
      const entry = info?.title_id ? { ...info, path: game.path } : null;
      const roots = (places?.entries || []).filter(e => e.dir).map(e => e.path);
      setEngine({ jobs: jobs?.jobs || [], game: entry, roots });
    } catch (e) { setEngine({ off: true, message: e.message }); }
  };

  useEffect(() => {
    if (convertJob?.id == null || convertJob.done) return undefined;
    let live = true;
    const tick = async () => {
      const d = await apiSafe.get(`/forge/${ip}/api/jobs`);
      if (!live) return;
      const mine = (d?.jobs || []).find(j => j.id === convertJob.id);
      if (!mine) return;
      if (mine.done) setConvertJob(c => (c ? { ...c, done: mine.done } : c));
      else setConvertJob(c => (c ? { ...c, job: mine } : c));
    };
    tick();
    const t = setInterval(tick, 2000);
    return () => { live = false; clearInterval(t); };
  }, [convertJob?.id, convertJob?.done, ip]);

  const cancelConvert = async () => {
    try { await api.post(`/forge/${ip}/api/cancel_job`, { id: convertJob?.id }); }
    catch (e) { onNotification?.(e.message, 'error'); }
  };

  const startConverter = async () => {
    setEngine(null);
    try {
      await api.post(`/forge/${ip}/start`);
      await openConvert(converting);
    } catch (e) { setEngine({ off: true, message: e.message }); }
  };

  const openRename = (g) => {
    setRenaming(g);
    setRenameValue(String(g.path || '').split('/').filter(Boolean).at(-1) || '');
  };

  const confirmRename = async () => {
    if (!renaming) return;
    const name = renameValue.trim();
    const oldName = String(renaming.path || '').split('/').filter(Boolean).at(-1) || '';
    if (!name) return onNotification?.('Name cannot be empty', 'error');
    if (name.includes('/') || name.includes('\\')) return onNotification?.('Name cannot contain "/" or "\\"', 'error');
    if (name === oldName) { setRenaming(null); return; }
    const parent = String(renaming.path).slice(0, String(renaming.path).lastIndexOf('/')) || '/';
    const dst = `${parent === '/' ? '' : parent}/${name}`;
    setBusy(true);
    try {
      await api.post('/convert/ftp/move', { ip, src: renaming.path, dst });
      onNotification?.(`Renamed to ${name}`, 'success');
      setRenaming(null);
      setSelected(null);
      await load(true);
    } catch (e) {
      onNotification?.(`Rename failed: ${e.message}`, 'error');
    } finally {
      setBusy(false);
    }
  };

  const openPicker = (g, op) => {
    const first = (data?.destinations || []).find(d => d.connected && d.storage !== g.storage.id);
    setDest(first ? first.path : '');
    setCustomDest('');
    setDeleteSource(false);
    setPicker({ game: g, op });
  };
  // An installed game - on a PS4, and on a PS5 whose source is an installed
  // PKG - lives as its own package (/user/app/<id>/app.pkg, the update beside
  // it), so copying it is a file copy over FTP: to a folder on this console or
  // straight onto another, where ShadowMount then plays it. A move is the same
  // copy plus the source console's own uninstall.
  const openCarryPicker = (g, op) => {
    const ps5 = profiles.find(p => String(p.console_type || '').toLowerCase() !== 'ps4');
    const to = (ps5 || selectedProfile)?.ip_address || ip;
    setDestIp(to);
    setDest('__custom__');
    setCustomDest(to === ip ? '/mnt/usb0' : '/data/homebrew');
    setDestInstall(to !== ip);
    setCarrySave(false);
    setPicker({ game: g, op, carry: true });
  };
  const startCarry = async () => {
    const { game: g, op } = picker;
    setBusy(true);
    try {
      const install = destInstall && destIp !== ip;
      await api.post(`/library/${destIp}/ps4-game`, {
        from_ip: ip, title: g.title_id, folder: destPath, uninstall_after: op === 'move',
        install,
      });
      onNotification?.(`${OP_LABEL[op]}${install ? ' and install' : ''} started: ${g.title_name || g.title_id} → ${destIp}:${destPath}/${g.title_id} - follow it under Tasks`, 'success');
      // The save cannot ride along: the PS5 only takes one into a save the
      // game made there itself. Keeping it here is what can be done now.
      if (carrySave && selectedProfile) {
        await api.post(`/saves/ps4/${selectedProfile.id}/backup-all`, { title: g.title_id });
        onNotification?.(`The PS4 save of ${g.title_name || g.title_id} is being backed up here - put it into the PS5 under Games & saves once the game has saved there`, 'info');
      }
      setPicker(null);
      setSelected(null);
    } catch (e) { onNotification?.(e.message, 'error'); }
    finally { setBusy(false); }
  };

  const destPath = (dest === '__custom__' ? customDest : dest).trim();
  const destIsPs4 = String(profiles.find(p => p.ip_address === destIp)?.console_type || '').toLowerCase() === 'ps4';
  const startTransfer = async () => {
    const { game: g, op } = picker;
    const body = { destination_dir: destPath };
    if (op === 'unpack') body.delete_source = deleteSource;
    const ok = await run(g, op, body, `${OP_LABEL[op]} started: ${g.title_name || g.title_id} → ${destPath}`);
    if (ok) { setPicker(null); setSelected(null); }
  };
  const confirmDelete = async () => {
    const g = deleting;
    if (isPs4Profile) {
      setBusy(true);
      try {
        await api.post(`/library/${ip}/ps4/${g.title_id}/uninstall`, { confirm: true });
        onNotification?.(`Deleted ${g.title_name || g.title_id} from the PS4`, 'success');
        setDeleting(null);
        setSelected(null);
        await load(true);
      } catch (e) { onNotification?.(e.message, 'error'); }
      finally { setBusy(false); }
      return;
    }
    // An installed PKG has no Homebrew source to delete: the console's own
    // uninstall is what removes the title and its data.
    const ok = isInstalledPkg(g)
      ? await run(g, 'uninstall', {}, `Uninstalled ${g.title_name || g.title_id}`)
      : await run(g, 'delete', { confirm: true }, `Deleting ${g.title_name || g.title_id}`);
    if (ok) { setDeleting(null); setSelected(null); }
  };
  const cancelJob = async () => {
    try {
      await api.post(`/library/${ip}/job/cancel`, { job_id: job.job_id });
      onNotification?.('Cancel requested', 'info');
    } catch (e) { onNotification?.(e.message, 'error'); }
  };
  const rescan = async () => {
    try {
      await api.post(`/library/${ip}/scan`, { reset_attempts: false });
      onNotification?.('Rescan started on the console', 'success');
      setTimeout(() => load(true), 4000);
    } catch (e) { onNotification?.(e.message, 'error'); }
  };

  const pct = job ? Math.max(0, Math.min(100, Number(job.progress_percent) || 0)) : 0;
  const pickerSize = picker ? sizeOf(picker.game) : 0;
  const pickedDest = (data?.destinations || []).find(d => d.path === dest);
  const tooSmall = !!pickedDest && pickedDest.available_bytes != null && pickerSize > pickedDest.available_bytes;

  return (
    <div className="flex-col gap-md screen screen-library">
      <div className="comp-card">
        <div className="comp-card-header">
          <div>
            <span className="comp-card-title screen-section-title">🎮 Library</span>
            <div className="text-xs text-muted mt-xs">
              {isPs4Profile ? 'Installed titles read from the PS4 app database over FTP · view only' : `Homebrew titles known to ShadowMount on the console${data?.version ? ` · ShadowMount ${data.version}` : ''}`}
            </div>
          </div>
          <div className="flex gap-xs items-center flex-wrap">
            <select className="select" style={{ width: 'auto' }} value={ip} onChange={e => setIp(e.target.value)} aria-label="Console">
              <option value="">— Select a console —</option>
              {profiles.map(p => <option key={p.id} value={p.ip_address}>{String(p.console_type || '').toLowerCase() === 'ps4' ? 'PS4' : 'PS5'} · {p.name} ({p.ip_address})</option>)}
            </select>
            {!isPs4Profile && <button className="btn btn-secondary btn-sm" onClick={rescan} disabled={!data} title="Ask ShadowMount to rescan its folders">🔍 Rescan</button>}
            <button className="btn btn-ghost btn-sm" onClick={() => load()} disabled={loading || !ip}>↻</button>
          </div>
        </div>

        {data && (
          <div className="comp-card-body flex-col gap-md">
            {!isPs4Profile && <div className="lib-volumes">
              {data.volumes.map(v => {
                const used = v.total_bytes - v.available_bytes;
                const p = v.total_bytes ? Math.round((used / v.total_bytes) * 100) : 0;
                return (
                  <div key={v.id} className="lib-volume">
                    <div className="flex justify-between text-xs">
                      <span><b>{v.label}</b> <span className="text-muted">{v.path} · {counts[v.id] || 0} Homebrew title{counts[v.id] === 1 ? '' : 's'}</span></span>
                      <span className="text-muted">{fmtBytes(v.available_bytes)} free of {fmtBytes(v.total_bytes)}</span>
                    </div>
                    <div className="lib-bar"><div style={{ width: `${p}%` }} /></div>
                  </div>
                );
              })}
            </div>}

            {/* Only a running job: ShadowMount keeps reporting its last job
                forever, so a failure from days ago would otherwise sit here.
                Failures of jobs watched from this page arrive as a toast. */}
            {jobActive && (
              <div className="lib-job">
                <div className="flex justify-between gap-sm text-xs items-center">
                  <span className="truncate" title={`${job.source} → ${job.destination}`}>
                    <b>{OP_LABEL[job.operation] || job.operation}</b> {job.title_id}
                    {job.destination ? ` → ${job.destination}` : ''}
                  </span>
                  <span className="flex items-center gap-sm" style={{ whiteSpace: 'nowrap' }}>
                    <span className="text-muted">
                      {job.state === 'measuring' ? 'calculating…' : `${Math.round(pct)}%`}
                      {job.total_bytes > 0 ? ` · ${fmtBytes(Number(job.processed_bytes))} / ${fmtBytes(Number(job.total_bytes))}` : ''}
                      {job.speed_bytes_per_second > 0 ? ` · ${fmtBytes(Number(job.speed_bytes_per_second))}/s` : ''}
                    </span>
                    {job.cancellable && <button className="btn btn-ghost btn-sm" onClick={cancelJob} disabled={job.cancel_requested}>{job.cancel_requested ? 'Cancelling…' : 'Cancel'}</button>}
                  </span>
                </div>
                <div className="lib-bar"><div style={{ width: `${pct}%` }} /></div>
              </div>
            )}

            <div className="flex gap-sm items-center flex-wrap library-list-tools">
              <input className="input" type="search" aria-label="Search Homebrew titles" placeholder="Search Homebrew…" value={query} onChange={e => setQuery(e.target.value)} />
              <select className="select" aria-label="Sort Homebrew titles" value={sortBy} onChange={e => setSortBy(e.target.value)}>
                <option value="name">Name</option>
                <option value="size">Largest first</option>
              </select>
              {!isPs4Profile && <div className="tabs" style={{ flex: '0 1 auto' }}>
                <button className={`tab-item ${storage === 'all' ? 'active' : ''}`} onClick={() => setStorage('all')}>All ({games.length})</button>
                {storages.map(s => (
                  <button key={s.id} className={`tab-item ${storage === s.id ? 'active' : ''}`} onClick={() => setStorage(s.id)}>
                    {s.label} ({counts[s.id] || 0})
                  </button>
                ))}
              </div>}
            </div>
          </div>
        )}
      </div>

      {!ip && <div className="text-sm text-muted">Add a console in Settings to see its library.</div>}
      {loading && !data && <div className="text-sm text-muted">Loading library…</div>}
      {error && (
        <div className="comp-card">
          <div className="comp-card-body flex-col gap-sm">
            <div className="text-sm"><b>{error.message}</b></div>
            <div className="text-xs text-muted">
              {error.reason === 'offline'
                ? 'Wake it from here if it is in rest mode, then run the jailbreak. This page checks again every few seconds.'
                : error.reason === 'stopped'
                  ? (error.has_payload
                    ? 'The ELF loader is up, so ShadowMount can be started from here.'
                    : 'Add shadowmountplus.elf under Payloads, then it can be started from here.')
                  : 'This page checks again every few seconds.'}
            </div>
            <div className="flex gap-sm flex-wrap">
              {error.can_start && (
                <button className="btn btn-primary btn-sm" onClick={startShadowMount} disabled={starting}>
                  {starting ? '⏳ Starting…' : '▶ Start ShadowMount'}
                </button>
              )}
              {/* 'stopped' is the one case the console is demonstrably awake; the
                  PS4 path reports no reason at all, so anything else gets the button. */}
              {error.reason !== 'stopped' && ip && (
                <button className="btn btn-secondary btn-sm" onClick={wakeConsole} disabled={waking} title={`Send a wake packet to ${selectedProfile?.name || ip}`}>
                  {waking ? '⏳ Waking…' : '⏻ Wake console'}
                </button>
              )}
              <button className="btn btn-secondary btn-sm" onClick={() => load()} disabled={loading || starting}>↻ Check again</button>
            </div>
          </div>
        </div>
      )}

      {data && shown.length === 0 && (
        <div className="empty-state">
          <div className="empty-state-icon">🎮</div>
          <div className="empty-state-title">{games.length === 0 ? 'No Homebrew titles found' : 'No Homebrew titles match your search'}</div>
          <div className="empty-state-text">{games.length === 0 ? (isPs4Profile ? 'No installed Homebrew titles were found on this PS4.' : 'No Homebrew titles have been added to the library yet. Try refreshing the library.') : 'Try a different search or storage filter.'}</div>
        </div>
      )}

      <div className="lib-grid">
        {shown.map(g => (
          <button key={g.title_id} type="button" className="lib-card" onClick={() => setSelected(g.title_id)}>
            <GameIcon game={g} />
            <div className="lib-card-main">
              <div className="lib-card-title truncate" title={g.title_name}>{g.title_name || g.title_id}</div>
              <div className="text-xs text-muted">{g.title_id}{sizeOf(g) ? ` · ${fmtBytes(sizeOf(g))}` : ''}</div>
              {!isPs4Profile && <div className="lib-badges">
                <span className={`badge ${g.storage.id === 'internal' ? 'badge-info' : g.storage.id === 'other' ? 'badge-muted' : 'badge-success'}`}>{g.storage.label}</span>
                {g.mounted && <span className="badge badge-warning">Mounted</span>}
                {!g.source_available && <span className="badge badge-danger">Source missing</span>}
                {!g.installed && <span className="badge badge-muted">Not installed</span>}
              </div>}
            </div>
          </button>
        ))}
      </div>

      <Modal
        isOpen={!!game}
        onClose={() => setSelected(null)}
        title={game ? (game.title_name || game.title_id) : ''}
      >
        {game && (
          <div className="flex-col gap-md">
            <div className="flex gap-md items-center">
              <GameIcon game={game} />
              <div style={{ minWidth: 0 }}>
                <div className="text-sm">{game.title_id} · {isPs4Profile ? 'PS4 · Installed app' : `${(game.platform || '').toUpperCase()} · ${game.image_type || game.source_type}`}</div>
                {!isPs4Profile && <>
                  <div className="text-xs text-muted">{fmtBytes(sizeOf(game))} · {game.storage.label}</div>
                  <div className="text-xs text-muted" style={{ wordBreak: 'break-all' }}>{game.path}</div>
                </>}
              </div>
            </div>
            {jobActive && <div className="text-xs text-muted">A storage operation is running - move, copy, unpack and delete are available when it finishes.</div>}
            {isPs4Profile ? (
              <div className="lib-actions">
                <button className="btn btn-secondary" disabled={busy} onClick={() => openCarryPicker(game, 'copy')} title="Copy this game's package to a folder on this PS4 or onto a PS5">📋 Copy to…</button>
                <button className="btn btn-secondary" disabled={busy} onClick={() => openCarryPicker(game, 'move')} title="Copy the package, then uninstall the game on this PS4">➡ Move to…</button>
                <button className="btn btn-danger" disabled={busy} onClick={() => setDeleting(game)} title="Remove the title and its files from this PS4">✖ Uninstall</button>
              </div>
            ) : <div className="lib-actions">
              {game.mounted
                ? <button className="btn btn-secondary" disabled={busy} onClick={() => run(game, 'unmount', {}, `Unmounted ${game.title_name || game.title_id}`)}>⏏ Unmount</button>
                : <button className="btn btn-primary" disabled={busy || !game.source_available} onClick={() => mount(game)}>▶ Mount</button>}
              <button className="btn btn-secondary" disabled={busy || jobActive || !game.source_available} onClick={() => (isInstalledPkg(game) ? openCarryPicker : openPicker)(game, 'move')}>➡ Move to…</button>
              <button className="btn btn-secondary" disabled={busy || jobActive || !game.source_available} onClick={() => (isInstalledPkg(game) ? openCarryPicker : openPicker)(game, 'copy')}>📋 Copy to…</button>
              {game.image_backed && (
                <button className="btn btn-secondary" disabled={busy || jobActive || !game.source_available} onClick={() => openPicker(game, 'unpack')}>📂 Unpack to…</button>
              )}
              {isFolderSource(game) && (
                <button className="btn btn-secondary" disabled={busy || jobActive || !game.source_available} onClick={() => fixPermissions(game)} title="Set permissions to 777 recursively over FTP">🔓 Fix permissions (777)</button>
              )}
              <button className="btn btn-secondary" disabled={busy || jobActive || !game.source_available} onClick={() => openConvert(game)} title="Convert this title on the console itself - LZ4, .ffpfsc, .exfat or back to a folder">🗜 Convert to…</button>
              <button className="btn btn-secondary" disabled={busy || jobActive || !game.source_available || !game.path} onClick={() => openRename(game)}>✏️ Rename</button>
              {!isPs4Profile && <>
                {!isInstalledPkg(game) && (
                  <button className="btn btn-secondary" disabled={busy || !game.installed} onClick={() => uninstall(game)} title="Remove the title from the console's home screen; files stay">✖ Uninstall</button>
                )}
                <button className="btn btn-danger" disabled={busy || jobActive} onClick={() => setDeleting(game)} title={isInstalledPkg(game) ? 'Uninstall the title on the console, which removes it and its data' : 'Delete the Homebrew files for good'}>🗑 Delete</button>
              </>}
            </div>}
          </div>
        )}
      </Modal>

      <Modal
        isOpen={!!converting}
        onClose={() => setConverting(null)}
        title={`Convert ${converting?.title_name || converting?.title_id || 'title'}`}
      >
        {converting && (
          engine === null ? <div className="text-xs text-muted">Asking the console…</div>
          : engine.off ? (
            <div className="flex-col gap-sm">
              <div className="text-xs text-muted">PS5 Dump Forge is not running on this console, so there is nothing to convert with yet. {engine.message}</div>
              <button className="btn btn-primary btn-sm" onClick={startConverter}>▶ Start PS5 Dump Forge</button>
            </div>
          ) : (
            convertJob ? (
              <div className="flex-col gap-sm">
                {convertJob.done ? (
                  <>
                    {(() => {
                      const r = convertJob.done?.result || {};
                      const ok = !!r.Ok;
                      return (
                        <>
                          <div className="text-sm" style={{ color: ok ? 'var(--success)' : 'var(--danger)' }}>
                            {ok ? `✓ Converted on the console · ${(r.Ok.checks || []).length} checks passed`
                                : `Failed: ${typeof r.Err === 'string' ? r.Err : 'the console did not say why'}`}
                          </div>
                          {ok && <div className="text-xs text-muted" style={{ wordBreak: 'break-all' }}>{r.Ok.output}</div>}
                        </>
                      );
                    })()}
                    <button className="btn btn-secondary btn-sm" onClick={() => { setConverting(null); load(); }}>Close</button>
                  </>
                ) : (
                  <>
                    <ProgressBar
                      value={Number(convertJob.job?.progress?.done) || 0}
                      max={Number(convertJob.job?.progress?.total) || 1}
                      label={`Converting · ${convertJob.job?.progress?.stage || 'queued'}`}
                    />
                    <div className="text-xs text-muted">
                      {fmtBytes(Number(convertJob.job?.progress?.done) || 0)} of {fmtBytes(Number(convertJob.job?.progress?.total) || 0)}
                      {(convertJob.job?.stages || []).length ? ` · ${convertJob.job.stages.join(' → ')}` : ''}
                    </div>
                    <div className="flex gap-sm">
                      <button className="btn btn-ghost btn-sm" onClick={cancelConvert}>✖ Cancel</button>
                      <button className="btn btn-secondary btn-sm" onClick={() => setConverting(null)}>
                        Close — it keeps running
                      </button>
                    </div>
                  </>
                )}
              </div>
            ) : (
            <div className="flex-col gap-sm">
              {(engine.jobs || []).some(j => !j.done) && (
                <div className="text-xs text-muted">
                  The console already has {(engine.jobs || []).filter(j => !j.done).length} job(s) going; this one joins the queue.
                </div>
              )}
              {engine.game ? (
                <ConsoleGameActions
                  ip={ip}
                  game={engine.game}
                  roots={engine.roots || []}
                  onStarted={(fmt, id) => setConvertJob({ id: typeof id === 'number' ? id : id?.id, job: null })}
                  onQueuedHere={() => {
                    onNotification?.('Queued here: the title is copied off the console first — follow it in Tasks', 'success');
                    setConverting(null);
                  }}
                  onError={m => onNotification?.(m, 'error')}
                />
              ) : (
                <div className="text-xs text-muted">
                  PS5 Dump Forge cannot read this file as a game: {converting.path}
                  . It converts a folder, an .exfat, .ffpkg, .ffpfs, .ffpfsc or
                  .pkg, and a .zip, .7z or .rar holding one game folder.
                </div>
              )}
            </div>
            )
          )
        )}
      </Modal>

      <Modal
        isOpen={!!renaming}
        onClose={() => { if (!busy) setRenaming(null); }}
        title={`Rename ${renaming?.title_name || renaming?.title_id || 'title'}`}
        footer={renaming && (
          <>
            <button className="btn btn-ghost" onClick={() => setRenaming(null)} disabled={busy}>Cancel</button>
            <button className="btn btn-primary" onClick={confirmRename} disabled={busy || !renameValue.trim()}>
              {busy ? '⏳ Renaming…' : 'Rename'}
            </button>
          </>
        )}
      >
        {renaming && (
          <form onSubmit={e => { e.preventDefault(); confirmRename(); }} className="flex-col gap-sm">
            <div className="text-xs text-muted" style={{ wordBreak: 'break-all' }}>Current path: {renaming.path}</div>
            <input className="input" autoFocus value={renameValue} onChange={e => setRenameValue(e.target.value)} placeholder="New name" disabled={busy} />
            <div className="text-xs text-muted">The title is renamed in its current location over FTP.</div>
          </form>
        )}
      </Modal>

      <Modal
        isOpen={!!picker}
        onClose={() => { if (!busy) setPicker(null); }}
        title={picker ? `${OP_LABEL[picker.op]} ${picker.game.title_name || picker.game.title_id}` : ''}
        footer={picker && (
          <>
            <button className="btn btn-ghost" onClick={() => setPicker(null)} disabled={busy}>Cancel</button>
            <button className="btn btn-primary" onClick={picker.carry ? startCarry : startTransfer} disabled={busy || !destPath.startsWith('/') || (!picker.carry && tooSmall) || (picker.carry && !destIp)}>
              {busy ? '⏳ Starting…' : OP_LABEL[picker.op]}
            </button>
          </>
        )}
      >
        {picker?.carry && (
          <div className="flex-col gap-sm">
            <div className="text-xs text-muted">
              The game's package (app.pkg, and its update) goes to &lt;folder&gt;/{picker.game.title_id} over FTP.
              {picker.op === 'move'
                ? ' When the copy is done the game is uninstalled on this console - the copy is files only, so it would otherwise keep both.'
                : ' Nothing on this console changes.'}
            </div>
            <select className="select" value={destIp} onChange={e => {
              setDestIp(e.target.value);
              setCustomDest(e.target.value === ip ? '/mnt/usb0' : '/data/homebrew');
            }}>
              {profiles.map(p => (
                <option key={p.id} value={p.ip_address}>
                  {String(p.console_type || '').toLowerCase() === 'ps4' ? 'PS4' : 'PS5'} · {p.name}{p.ip_address === ip ? ' (this console)' : ''}
                </option>
              ))}
            </select>
            <PathField value={customDest} onChange={v => { setDest('__custom__'); setCustomDest(v); }}
              placeholder="/data/homebrew" source={{ kind: 'ps5', ip: destIp }} fallbackPath="/" />
            {destIp !== ip && (
              <label className="flex items-center gap-xs text-sm" title="The console installs the package once it has it, so it shows up in its own library and plays from that drive.">
                <input type="checkbox" checked={destInstall} onChange={e => setDestInstall(e.target.checked)} />
                Install it on the destination afterwards
              </label>
            )}
            {isPs4Profile && (
              <label className="flex items-center gap-xs text-sm" title="The PS4's save for this game is backed up onto this computer, ready to be copied into the PS5's save once the game has made one there.">
                <input type="checkbox" checked={carrySave} onChange={e => setCarrySave(e.target.checked)} />
                Take the save too
              </label>
            )}
            <div className="text-xs text-muted">
              {destIsPs4
                ? 'A PS4 plays only what it has installed: the copy is a package file, so reinstall it from there (or from this app) when you want to play it from that drive.'
                : destInstall && destIp !== ip
                  ? 'The PS5 installs it, so it plays as its own title - a move only uninstalls it here once that has worked.'
                  : 'The folder is added to ShadowMount, which then plays the game from there.'}
            </div>
          </div>
        )}
        {picker && !picker.carry && (
          <div className="flex-col gap-sm">
            <div className="text-xs text-muted">
              {fmtBytes(pickerSize)} · now on {picker.game.storage.label}
              {picker.op === 'unpack' ? ' · the image is unpacked into a folder' : ''}
            </div>
            {(data?.destinations || []).map(d => (
              <label key={d.path} className={`lib-dest ${!d.connected ? 'lib-dest-off' : ''}`}>
                <input type="radio" name="lib-dest" checked={dest === d.path} disabled={!d.connected} onChange={() => setDest(d.path)} />
                <span className="flex-1" style={{ minWidth: 0 }}>
                  <span className="text-sm">{d.label}</span> <span className="text-xs text-muted">{d.path}</span>
                </span>
                <span className="text-xs text-muted">
                  {!d.connected ? 'not connected' : d.available_bytes != null ? `${fmtBytes(d.available_bytes)} free` : ''}
                </span>
              </label>
            ))}
            <label className="lib-dest">
              <input type="radio" name="lib-dest" checked={dest === '__custom__'} onChange={() => setDest('__custom__')} />
              <input className="input flex-1" placeholder="/mnt/usb0/homebrew" value={customDest}
                onFocus={() => setDest('__custom__')} onChange={e => setCustomDest(e.target.value)} />
            </label>
            {picker.op === 'unpack' && (
              <label className="flex items-center gap-sm" style={{ cursor: 'pointer' }}>
                <input type="checkbox" checked={deleteSource} onChange={e => setDeleteSource(e.target.checked)} />
                <span className="text-sm">Delete the image after unpacking</span>
              </label>
            )}
            {tooSmall && <div className="text-xs" style={{ color: 'var(--red)' }}>Not enough free space there for {fmtBytes(pickerSize)}.</div>}
          </div>
        )}
      </Modal>

      <Modal
        isOpen={!!deleting}
        onClose={() => { if (!busy) setDeleting(null); }}
        title={isPs4Profile || isInstalledPkg(deleting) ? 'Uninstall from the console' : 'Delete Homebrew files'}
        footer={deleting && (
          <>
            <button className="btn btn-ghost" onClick={() => setDeleting(null)} disabled={busy}>No</button>
            <button className="btn btn-danger" onClick={confirmDelete} disabled={busy}>
              {busy ? '⏳ Deleting…' : 'Yes, delete'}
            </button>
          </>
        )}
      >
        {deleting && (
          <div className="flex-col gap-sm">
            <div className="text-sm">
              {isPs4Profile ? <>Uninstall <b>{deleting.title_name || deleting.title_id}</b> ({deleting.title_id}) from this PS4? Remote Package Installer removes the title and its files - the console's own way, so app.db stays right. This can’t be undone.</>
                : isInstalledPkg(deleting) ? <>Uninstall <b>{deleting.title_name || deleting.title_id}</b> ({fmtBytes(sizeOf(deleting))}) from this console? This one is installed, so the console removes the title and its data itself - the only supported way. This can’t be undone.</>
                  : <>Permanently delete <b>{deleting.title_name || deleting.title_id}</b> ({fmtBytes(sizeOf(deleting))}) from this console? This can’t be undone.</>}
            </div>
            {!isPs4Profile && <div className="text-xs text-muted" style={{ wordBreak: 'break-all' }}>{deleting.path}</div>}
          </div>
        )}
      </Modal>
    </div>
  );
}
