import { useCallback, useEffect, useMemo, useState } from 'react';
import { api } from '../lib/api.js';
import ProgressBar from './UI/ProgressBar';

const API = '/saves';
const CARRY_LABEL = {
  'copy-install': 'Copy and install',
  'move-install': 'Move and install',
  copy: 'Copy only',
};
// Where Apollo Save Tool on a PS4 puts "export decrypted save files": on
// the internal drive or on a USB drive.
// Kept in step with the Apollo folders in core/.../handlers/saves.rs.
const PS4_PLACES = ['/data/apollo/', '/mnt/usb0/PS4/APOLLO/', '/mnt/usb1/PS4/APOLLO/', '/data/fakeusb/PS4/APOLLO/', '/mnt/usb0/', '/mnt/usb1/'];

const fmtTime = (iso) => (iso ? new Date(iso).toLocaleString() : '');
const fmtBytes = (n) => (!n ? '' : n >= 1e9 ? `${(n / 1e9).toFixed(1)} GB` : n >= 1e6 ? `${Math.round(n / 1e6)} MB` : `${Math.max(1, Math.round(n / 1e3))} KB`);
// The zip of one backup folder, straight from the server - no blob dance.
const zipUrl = (folder) => `/api${API}/backups/download?folder=${encodeURIComponent(folder)}`;
const isActive = (s) => ['queued', 'running', 'starting', 'staging', 'pushing'].includes(s);

function useJob(onDone) {
  const [job, setJob] = useState(null);
  useEffect(() => {
    if (!job || job.state !== 'running') return undefined;
    const t = setInterval(async () => {
      try {
        const r = await api.get(`${API}/jobs/${job.id}`);
        setJob(r.job);
        if (r.job.state !== 'running') onDone?.(r.job);
      } catch (_) { /* keep polling */ }
    }, 1000);
    return () => clearInterval(t);
  }, [job, onDone]);
  return [job, setJob];
}

function JobBox({ job, onClose }) {
  if (!job) return null;
  const color = job.state === 'failed' ? 'var(--red)' : job.state === 'done' ? 'var(--green)' : 'var(--accent, var(--blue))';
  return (
    <div className="comp-card mt-sm" style={{ borderColor: color }}>
      <div className="comp-card-body p-sm">
        <div className="flex items-center justify-between gap-sm">
          <span className="font-bold" style={{ color }}>
            {job.state === 'running' ? '⏳ ' : job.state === 'done' ? '✅ ' : '❌ '}
            {job.state === 'failed' ? job.error : job.step}
          </span>
          {job.state !== 'running' && <button className="btn btn-sm btn-secondary" onClick={onClose}>Close</button>}
        </div>
        {job.result?.folder && <div className="text-xs text-muted mt-xs" style={{ wordBreak: 'break-all' }}>Saved in {job.result.folder}</div>}
        {job.result?.ps4Backup && <div className="text-xs text-muted mt-xs" style={{ wordBreak: 'break-all' }}>PS4 export kept in {job.result.ps4Backup}</div>}
        {job.result?.ps5Backup && <div className="text-xs text-muted mt-xs" style={{ wordBreak: 'break-all' }}>The PS5 save it replaced is in {job.result.ps5Backup}</div>}
        <details className="mt-xs">
          <summary className="text-xs text-muted" style={{ cursor: 'pointer' }}>Steps</summary>
          <pre className="text-xs" style={{ whiteSpace: 'pre-wrap', margin: 0 }}>{job.log.join('\n')}</pre>
        </details>
      </div>
    </div>
  );
}

// A folder browser over FTP for the PS4 side.
function FtpPicker({ pid, value, onPick }) {
  const [path, setPath] = useState(PS4_PLACES[0]);
  const [list, setList] = useState(null);
  const [error, setError] = useState('');
  const [loading, setLoading] = useState(false);

  const load = useCallback(async (p) => {
    if (!pid) return;
    setLoading(true);
    setError('');
    try {
      const r = await api.get(`${API}/ftp/${pid}/list?path=${encodeURIComponent(p)}`);
      setPath(r.path.endsWith('/') ? r.path : `${r.path}/`);
      setList(r.entries);
    } catch (e) {
      setList(null);
      setError(e.message);
    }
    setLoading(false);
  }, [pid]);

  useEffect(() => { load(PS4_PLACES[0]); }, [load]);

  const up = () => {
    const parts = path.replace(/\/$/, '').split('/');
    parts.pop();
    load(`${parts.join('/') || ''}/`);
  };
  const here = path.replace(/\/$/, '') || '/';

  return (
    <div>
      <div className="flex gap-xs flex-wrap mb-sm">
        {PS4_PLACES.map((p) => (
          <button key={p} className={`btn btn-sm ${path === p ? 'btn-primary' : 'btn-secondary'}`} onClick={() => load(p)}>{p}</button>
        ))}
      </div>
      <div className="flex items-center gap-sm mb-sm">
        <button className="btn btn-sm btn-secondary" onClick={up} disabled={path === '/'}>⬆</button>
        <code className="text-sm flex-1" style={{ wordBreak: 'break-all' }}>{path}</code>
        <button className="btn btn-sm btn-primary" onClick={() => onPick(here)} disabled={path === '/'}>
          {value === here ? '✓ Picked' : 'Use this folder'}
        </button>
      </div>
      {loading && <div className="text-sm text-muted">Loading…</div>}
      {error && <div className="text-sm" style={{ color: 'var(--red)' }}>{error}</div>}
      {list && (
        <div style={{ maxHeight: 260, overflowY: 'auto', border: '1px solid var(--border)', borderRadius: 8 }}>
          {list.length === 0 && <div className="text-sm text-muted p-sm">Empty folder</div>}
          {list.map((e) => (
            <button
              key={e.name}
              type="button"
              className="flex items-center gap-sm"
              onClick={() => (e.dir ? load(`${path}${e.name}/`) : null)}
              style={{
                width: '100%', textAlign: 'left', padding: '10px 12px', background: 'none', border: 'none',
                borderBottom: '1px solid var(--border)', color: 'inherit', cursor: e.dir ? 'pointer' : 'default', minHeight: 44,
              }}
            >
              <span>{e.dir ? '📁' : '📄'}</span>
              <span className="flex-1" style={{ wordBreak: 'break-all' }}>{e.name}</span>
              {!e.dir && <span className="text-xs text-muted">{Math.ceil((e.size || 0) / 1024)} KB</span>}
            </button>
          ))}
        </div>
      )}
    </div>
  );
}

// Guesses the game and the save's name from an Apollo export folder, which
// is named after them (CUSA12345_SAVEDATA00 and the like).
function guessFromFolder(folder) {
  const name = (folder || '').split('/').filter(Boolean).pop() || '';
  const m = /([A-Z]{4}\d{5})[-_ ]?(.*)$/.exec(name);
  if (!m) return {};
  const dir = (m[2] || '').replace(/[^A-Za-z0-9_.-]/g, '').slice(0, 31);
  return { title: m[1], dir: dir || undefined };
}

export default function SaveMounter({ profiles = [], onNotification, initialPick, onPickConsumed }) {
  const ps5s = useMemo(() => profiles.filter((p) => p.console_type !== 'ps4'), [profiles]);
  const ps4s = useMemo(() => profiles.filter((p) => p.console_type === 'ps4'), [profiles]);
  const [pid, setPid] = useState('');
  const [info, setInfo] = useState(null); // { firmware, users }
  const [user, setUser] = useState('');
  const [titles, setTitles] = useState([]);
  const [title, setTitle] = useState('');
  const [saves, setSaves] = useState([]);
  const [mounted, setMounted] = useState(null);
  const [busy, setBusy] = useState('');
  const [backups, setBackups] = useState([]);

  // "Copy a decrypted save into the PS5"
  const [srcKind, setSrcKind] = useState('ps4');
  const [srcPid, setSrcPid] = useState('');
  const [srcFolder, setSrcFolder] = useState('');
  const [srcBackup, setSrcBackup] = useState('');
  const [dstTitle, setDstTitle] = useState('');
  const [dstDir, setDstDir] = useState('');
  const [dstNew, setDstNew] = useState(true);
  const [dstSize, setDstSize] = useState(32);

  // "Games on both consoles": what the PS4 and the PS5 both have installed,
  // crossed with the decrypted saves Apollo has exported on the PS4.
  const [match, setMatch] = useState(null);
  const [matchBusy, setMatchBusy] = useState(false);
  // The game itself, not only its save: the PS4's packages, where they may
  // land on the PS5, and the jobs carrying them over.
  const [pkgs, setPkgs] = useState({});
  const [dests, setDests] = useState([]);
  const [dest, setDest] = useState('');
  // How a game is carried over: install it on the PS5 (the console registers
  // it itself and plays it from that drive), and whether the PS4 keeps it.
  const [carryMode, setCarryMode] = useState('copy-install'); // copy-install | move-install | copy
  const [carrySave, setCarrySave] = useState(false);
  const [gameJobs, setGameJobs] = useState([]);
  const [filter, setFilter] = useState('');
  const [tab, setTab] = useState(() => {
    try { return localStorage.getItem('saves.tab') === 'saves' ? 'saves' : 'games'; } catch (_) { return 'games'; }
  });
  const pickTab = (next) => {
    setTab(next);
    try { localStorage.setItem('saves.tab', next); } catch (_) { /* private window */ }
  };

  const notifyErr = (e) => onNotification?.(e.message, 'error');
  const refreshBackups = useCallback(async () => {
    try { setBackups((await api.get(`${API}/backups`)).backups); } catch (_) { /* none */ }
  }, []);
  const [job, setJob] = useJob(useCallback((j) => {
    if (j.state === 'done') {
      onNotification?.(j.kind === 'backup' ? 'Save backed up'
        : j.kind === 'export' ? 'PS4 save copied to this computer'
        : 'Save copied into the PS5', 'success');
    }
    refreshBackups();
  }, [onNotification, refreshBackups]));

  useEffect(() => {
    if (!pid && ps5s.length) setPid(String((ps5s.find((p) => p.is_default) || ps5s[0]).id));
    if (!srcPid && ps4s.length) setSrcPid(String(ps4s[0].id));
  }, [ps5s, ps4s, pid, srcPid]);
  useEffect(() => { refreshBackups(); }, [refreshBackups]);
  useEffect(() => { setInfo(null); setUser(''); setTitles([]); setTitle(''); setSaves([]); setMounted(null); }, [pid]);

  const connect = async () => {
    setBusy('connect');
    try {
      const r = await api.get(`${API}/ps5/${pid}/users`);
      setInfo(r);
      if (r.users.length) setUser(r.users[0].hex);
      const st = await api.get(`${API}/ps5/${pid}/state`);
      setMounted(st.mounted);
      return r;
    } catch (e) { notifyErr(e); return null; }
    finally { setBusy(''); }
  };

  useEffect(() => {
    if (!user) return;
    setTitle('');
    setSaves([]);
    api.get(`${API}/ps5/${pid}/titles?user=${user}`).then((r) => setTitles(r.titles)).catch(notifyErr);
  }, [user]); // eslint-disable-line react-hooks/exhaustive-deps

  const loadSaves = useCallback(async (t = title) => {
    if (!t || !user) return;
    try { setSaves((await api.get(`${API}/ps5/${pid}/saves?user=${user}&title=${t}`)).saves); } catch (e) { notifyErr(e); }
  }, [pid, user, title]); // eslint-disable-line react-hooks/exhaustive-deps
  useEffect(() => { loadSaves(title); }, [title]); // eslint-disable-line react-hooks/exhaustive-deps

  const mount = async (dir) => {
    setBusy(`mount:${dir}`);
    try {
      const r = await api.post(`${API}/ps5/${pid}/mount`, { user, title, dir });
      setMounted({ user, title, dir, mountPoint: r.mountPoint });
    } catch (e) { notifyErr(e); }
    setBusy('');
  };
  const unmount = async () => {
    setBusy('unmount');
    try {
      await api.post(`${API}/ps5/${pid}/unmount`, {});
      setMounted(null);
      onNotification?.('Save unmounted and written back', 'success');
    } catch (e) { notifyErr(e); }
    setBusy('');
  };
  const backup = async (dir) => {
    try { setJob((await api.post(`${API}/backup`, { pid, user, title, dir })).job); } catch (e) { notifyErr(e); }
  };
  const fillInto = (dir) => {
    setDstTitle(title);
    setDstDir(dir);
    setDstNew(false);
    document.getElementById('save-transfer')?.scrollIntoView({ behavior: 'smooth' });
  };

  const pickFolder = (folder) => {
    setSrcFolder(folder);
    const g = guessFromFolder(folder);
    if (g.title) setDstTitle(g.title);
    if (g.dir) setDstDir(g.dir);
  };

  const loadMatch = useCallback(async () => {
    const ps4 = ps4s.find((p) => String(p.id) === String(srcPid));
    const ps5 = ps5s.find((p) => String(p.id) === String(pid));
    if (!ps4 || !ps5) return;
    setMatchBusy(true);
    try {
      const [lib4, lib5, exp, packages] = await Promise.all([
        api.get(`/library/${ps4.ip_address}/ps4`),
        api.get(`/library/${ps5.ip_address}/overview`),
        api.get(`${API}/ps4/${srcPid}/saves`),
        // The packages are what makes a game copyable; without FTP on the
        // PS4 there simply are none, and the saves still list.
        api.get(`/library/${ps4.ip_address}/ps4/packages`).catch(() => ({ packages: [] })),
      ]);
      const sizes = {};
      for (const p of packages.packages || []) sizes[String(p.title_id).toUpperCase()] = p;
      setPkgs(sizes);
      const places = (lib5.destinations || []).filter((d) => d.connected);
      setDests(places);
      setDest((now) => now || places[0]?.path || '');
      const id = (g) => String(g?.title_id || '').toUpperCase();
      const norm = (v) => String(v || '').toLowerCase().replace(/[^a-z0-9]/g, '');
      const onPs5 = new Set((lib5.games || []).map(id));
      // A game can be on both consoles as two different builds - Red Dead
      // Redemption is CUSA… on the PS4 and PPSA… on the PS5. Same name, other
      // save format, so it is matched only to be able to say why it can't move.
      const ps5ByName = new Map();
      for (const g of lib5.games || []) {
        const n = norm(g.title_name || g.name);
        if (n && !ps5ByName.has(n)) ps5ByName.set(n, id(g));
      }
      // The newest save per game is the one offered; the rest are reachable
      // through the manual form below.
      const saves = new Map();
      for (const e of [...(exp.saves || [])].sort((a, b) => String(b.modified).localeCompare(String(a.modified)))) {
        if (!saves.has(e.title)) saves.set(e.title, e);
      }
      const rows = (lib4.games || []).filter((g) => id(g)).map((g) => ({
        title: id(g), name: g.title_name || id(g), icon: g.icon,
        onPs5: onPs5.has(id(g)),
        ps5Other: onPs5.has(id(g)) ? null : ps5ByName.get(norm(g.title_name)) || null,
        ps4Ip: ps4.ip_address, save: saves.get(id(g)) || null,
      }));
      // A save whose game is no longer installed on the PS4 still works.
      const known = new Set(rows.map((r) => r.title));
      for (const [title, e] of saves) {
        if (!known.has(title)) rows.push({ title, name: title, icon: null, onPs5: onPs5.has(title), ps5Other: null, ps4Ip: ps4.ip_address, save: e });
      }
      rows.sort((a, b) => a.name.localeCompare(b.name));
      setMatch({
        both: rows.filter((r) => r.onPs5),
        otherVersion: rows.filter((r) => !r.onPs5 && r.ps5Other),
        ps4Only: rows.filter((r) => !r.onPs5 && !r.ps5Other),
      });
    } catch (e) { notifyErr(e); }
    setMatchBusy(false);
  }, [pid, srcPid, ps4s, ps5s]); // eslint-disable-line react-hooks/exhaustive-deps

  // Both consoles picked is enough to show the list; nothing here changes
  // anything on either console.
  useEffect(() => { if (pid && srcPid) loadMatch(); }, [pid, srcPid]); // eslint-disable-line react-hooks/exhaustive-deps

  // Carrying the game over is a job in the shared queue, so it survives
  // leaving this screen - this only follows it while the screen is open.
  const refreshGameJobs = useCallback(async () => {
    try {
      const q = await api.get('/convert/ps4-game/queue');
      setGameJobs(q.items || []);
    } catch (_) { /* no queue yet */ }
  }, []);
  useEffect(() => {
    refreshGameJobs();
    const t = setInterval(refreshGameJobs, 2000);
    return () => clearInterval(t);
  }, [refreshGameJobs]);

  const copyGame = async (row) => {
    const ps5 = ps5s.find((p) => String(p.id) === String(pid));
    const ps4 = ps4s.find((p) => String(p.id) === String(srcPid));
    if (!ps5 || !ps4 || !dest) return;
    const size = (pkgs[row.title]?.app_bytes || 0) + (pkgs[row.title]?.patch_bytes || 0);
    const install = carryMode !== 'copy';
    const move = carryMode === 'move-install';
    const what = `${CARRY_LABEL[carryMode]} ${row.name} (${fmtBytes(size) || 'unknown size'})`;
    if (!confirm(`${what} from the PS4 to ${dest} on the PS5?\n\n${install
      ? 'The PS5 installs the package once it has it, so it plays as its own title.'
      : 'The PS5 plays it through ShadowMountPlus, which scans that folder.'}\n${move
      ? 'Then the PS4 uninstalls it - only after the install on the PS5 has worked.'
      : 'Nothing on the PS4 is changed.'}`)) return;
    try {
      await api.post(`/library/${ps5.ip_address}/ps4-game`, {
        from_ip: ps4.ip_address, title: row.title, folder: dest,
        install, uninstall_after: move,
      });
      onNotification?.(`Carrying ${row.name} to the PS5 - follow it here or under Tasks`, 'success');
      refreshGameJobs();
      // The save cannot follow the game in one step: the PS5 only accepts one
      // into a save it made itself, which this game has not run to make yet.
      // So the PS4's save is kept here, ready for the 💾 button afterwards.
      if (carrySave && row.save) {
        await backupPs4(row.title, true);
        onNotification?.(`${row.name}: its PS4 save is being backed up here - after the game has saved once on the PS5, use 💾 Copy save to PS5`, 'info');
      }
    } catch (e) { notifyErr(e); }
  };

  // The whole move, from one button: the PS4 save is mounted and copied off
  // decrypted by our payload, both sides are backed up, and the files go
  // into the PS5's save - which is created when the game has none there yet.
  const transferGame = async (row) => {
    try {
      // A game the PS5 has as its own build keeps its save under *its* title
      // id, which is where the files have to go.
      const toTitle = row.ps5Other || row.title;
      const conn = info || await connect();
      const who = user || conn?.users?.[0]?.hex;
      if (!who) throw new Error('No PS5 user to put the save under - connect to the PS5 first.');
      if (!user) setUser(who);
      const existing = (await api.get(`${API}/ps5/${pid}/saves?user=${who}&title=${toTitle}`)).saves || [];
      // The PS5 has to have made the save itself: its sce_sys carries the
      // account and the signature this console checks, and a save we create
      // from nothing has neither. So the game writes one, we fill it.
      const target = existing.find((x) => x.dir === row.save.dir) || existing[0];
      if (!target) {
        throw new Error(`${row.name} has no save on the PS5 yet. Start the game there, let it save once (a new game or the first autosave is enough), close it, then press Refresh here.`);
      }
      setJob((await api.post(`${API}/transfer`, {
        toPid: pid, user: who, title: toTitle, dir: target.dir,
        fromSave: { pid: srcPid, user: row.save.user, title: row.title, dir: row.save.dir },
      })).job);
    } catch (e) { notifyErr(e); }
  };

  // Saves onto this computer: one game's, or a whole console's. Each save
  // is mounted in turn, so a whole console takes a while - the job box says
  // where it is.
  const backupPs4 = async (title, quiet = false) => {
    if (!title && !quiet && !confirm('Copy every save on the PS4 to this computer? Each one is mounted in turn, so this takes a while.')) return;
    try { setJob((await api.post(`${API}/ps4/${srcPid}/backup-all`, title ? { title } : {})).job); } catch (e) { notifyErr(e); }
  };
  const backupPs5 = async (title) => {
    if (!title && !confirm('Copy every save of this PS5 user to this computer? Each one is mounted in turn, so this takes a while.')) return;
    try { setJob((await api.post(`${API}/ps5/${pid}/backup-all`, { user, ...(title ? { title } : {}) })).job); } catch (e) { notifyErr(e); }
  };

  // A folder handed over from the file browser ("Send to PS5 save").
  useEffect(() => {
    if (!initialPick) return;
    const from = ps4s.find((p) => p.ip_address === initialPick.ip);
    setSrcKind('ps4');
    if (from) setSrcPid(String(from.id));
    pickFolder(initialPick.path);
    pickTab('saves');
    onPickConsumed?.();
    document.getElementById('save-transfer')?.scrollIntoView({ behavior: 'smooth' });
  }, [initialPick]); // eslint-disable-line react-hooks/exhaustive-deps

  // What each tab lists, filtered by its search box. The Games tab is about
  // the game itself, so the ones already on the PS5 come last; the Saves tab
  // only shows a game that has a save or a backup to do something with.
  const groups = useMemo(() => {
    if (!match) return [];
    const needle = filter.trim().toLowerCase();
    const keep = (rows) => rows.filter((r) => (!needle
      || r.name.toLowerCase().includes(needle) || r.title.toLowerCase().includes(needle))
      && (tab === 'games' || r.save || backups.some((b) => b.title === r.title)));
    const named = tab === 'games'
      ? [
        ['Not on the PS5 yet', 'Carried over as the package the PS4 installed it from.', keep(match.ps4Only)],
        ['On the PS5 as its own build', 'The PS5 runs these under a title id of its own - nothing to carry.', keep(match.otherVersion)],
        ['Already on the PS5', '', keep(match.both)],
      ]
      : [
        ['On both consoles', '', keep(match.both)],
        ['On the PS5 as its own build', 'The PS5 runs these under a title id of its own.', keep(match.otherVersion)],
        ['Only on the PS4', 'Nothing to copy a save into yet - carry the game over first, under Games.', keep(match.ps4Only)],
      ];
    return named.filter(([, , rows]) => rows.length > 0);
  }, [match, filter, tab, backups]);

  // A backup as the source of a copy into a PS5 save: the manual form below
  // is where the destination is chosen.
  const useBackup = (b) => {
    setSrcKind('backup');
    setSrcBackup(b.folder);
    setDstTitle(b.title);
    setDstDir(b.name.replace(/_\d{4}-\d{2}-\d{2}-.*$/, ''));
    setDstNew(false);
    document.getElementById('save-transfer')?.scrollIntoView({ behavior: 'smooth' });
  };

  // The backups this app has, newest first per game.
  const backupsOf = (title) => backups.filter((b) => b.title === title);

  const matchRow = (r, mode) => {
    const pkg = pkgs[r.title];
    const carrying = gameJobs.find((j) => j.title === r.title && isActive(j.status));
    const mine = backupsOf(r.title);
    const canCarry = !!pkg?.app_bytes && !!dest;
    return (
      <div key={r.title} className="comp-card mt-xs">
        <div className="comp-card-body p-sm">
          <div className="flex items-center justify-between gap-sm flex-wrap">
            <div className="flex items-center gap-sm" style={{ minWidth: 0, flex: '1 1 220px' }}>
              {r.icon && <img src={r.icon} alt="" width={40} height={40} style={{ borderRadius: 6 }} onError={(e) => { e.currentTarget.style.display = 'none'; }} />}
              <div style={{ minWidth: 0 }}>
                <div className="font-bold truncate" title={r.name}>{r.name}</div>
                <div className="text-xs text-muted" style={{ wordBreak: 'break-all' }}>
                  {r.title}
                  {pkg?.app_bytes ? ` · game ${fmtBytes(pkg.app_bytes)}${pkg.patch_bytes ? ` + update ${fmtBytes(pkg.patch_bytes)}` : ''}` : ' · no package on the PS4 (disc game)'}
                  {r.save ? ` · save ${r.save.dir}${r.save.modified ? ` (${fmtTime(r.save.modified)})` : ''}` : ' · no save on the PS4'}
                  {mine.length ? ` · ${mine.length} backup${mine.length > 1 ? 's' : ''} here` : ''}
                </div>
                {r.onPs5 && <div className="text-xs" style={{ color: 'var(--green)' }}>Already on the PS5</div>}
                {r.ps5Other && (
                  <div className="text-xs text-muted">
                    The PS5 has {r.ps5Other}, a build of its own - whether it reads a PS4 save is up to the game,
                    and what it replaces is backed up first.
                  </div>
                )}
              </div>
            </div>
            <div className="flex gap-xs flex-wrap items-center">
              {mode === 'games' && !r.onPs5 && (
                <button
                  className="btn btn-sm btn-primary"
                  onClick={() => copyGame(r)}
                  disabled={!canCarry || !!carrying}
                  title={pkg?.app_bytes
                    ? (dest ? `Copy app.pkg${pkg.patch_bytes ? ' and patch.pkg' : ''} straight to the PS5` : 'Pick where it should land on the PS5')
                    : 'Only a game installed from a package can be carried over - a disc game keeps none'}
                >
                  {carrying ? `🎮 ${carrying.progress ?? 0}%` : `🎮 ${CARRY_LABEL[carryMode]}`}
                </button>
              )}
              {mode === 'games' && r.onPs5 && <span className="text-xs text-muted">Nothing to carry over</span>}
              {mode === 'saves' && r.save && (r.onPs5 || r.ps5Other) && (
                <button
                  className={`btn btn-sm ${r.ps5Other ? 'btn-secondary' : 'btn-primary'}`}
                  onClick={() => transferGame(r)}
                  disabled={job?.state === 'running' || !!busy}
                >
                  {r.ps5Other ? `💾 Save → ${r.ps5Other}` : '💾 Copy save to PS5'}
                </button>
              )}
              {mode === 'saves' && r.save && (
                <button className="btn btn-sm btn-secondary" onClick={() => backupPs4(r.title)} disabled={job?.state === 'running'}
                  title="Copy every save this game has on the PS4 to this computer, decrypted">
                  ⬇ Back up save
                </button>
              )}
              {mode === 'saves' && mine.length > 0 && (
                <a className="btn btn-sm btn-secondary" href={zipUrl(mine[0].folder)} download
                  title={`Download ${mine[0].name} as a zip`}>
                  ⬇ Download save
                </a>
              )}
            </div>
          </div>
          {mode === 'games' && carrying && <ProgressBar value={carrying.progress ?? 0} label={carrying.stage || 'copying'} />}
        </div>
      </div>
    );
  };

  const transfer = async () => {
    try {
      const body = {
        toPid: pid, user, title: dstTitle.trim().toUpperCase(), dir: dstDir.trim(),
        ...(srcKind === 'ps4' ? { fromPid: srcPid, fromPath: srcFolder } : { fromFolder: srcBackup }),
        ...(dstNew ? { create: { sizeMb: dstSize } } : {}),
      };
      setJob((await api.post(`${API}/transfer`, body)).job);
    } catch (e) { notifyErr(e); }
  };

  const ready = info && user;
  const canTransfer = ready && /^[A-Z]{4}\d{5}$/i.test(dstTitle.trim()) && /^[A-Za-z0-9_.-]{1,31}$/.test(dstDir.trim())
    && (srcKind === 'ps4' ? srcPid && srcFolder : srcBackup) && job?.state !== 'running';

  if (ps5s.length === 0) {
    return (
      <div className="empty-state">
        <div className="empty-state-icon">💾</div>
        <div className="empty-state-title">No PS5 profile</div>
        <div className="empty-state-text">The save mounter runs on a PS5. Add one under Settings → Profiles.</div>
      </div>
    );
  }

  return (
    <div>
      <JobBox job={job} onClose={() => setJob(null)} />
      <div className="tabs mt-sm">
        <button className={`tab-item ${tab === 'games' ? 'active' : ''}`} aria-pressed={tab === 'games'} onClick={() => pickTab('games')}>🎮 Games</button>
        <button className={`tab-item ${tab === 'saves' ? 'active' : ''}`} aria-pressed={tab === 'saves'} onClick={() => pickTab('saves')}>💾 Saves</button>
      </div>
      <div className="comp-card mt-sm">
        <div className="comp-card-body">
          <div className="flex items-center justify-between gap-sm flex-wrap mb-sm">
            <span className="font-bold">{tab === 'games' ? '🎮 Games on the PS4' : '💾 Saves per game'}</span>
            <div className="flex gap-xs flex-wrap">
              {tab === 'saves' && (
                <button className="btn btn-sm btn-secondary" onClick={() => backupPs4()} disabled={!srcPid || job?.state === 'running'}
                  title="Copy every save on the PS4 to this computer, decrypted">
                  ⬇ Back up all PS4 saves
                </button>
              )}
              <button className="btn btn-sm btn-secondary" onClick={loadMatch} disabled={matchBusy || !srcPid || !pid}>
                {matchBusy ? 'Looking…' : '↻ Refresh'}
              </button>
            </div>
          </div>
          <div className="text-xs text-muted mb-sm">
            {tab === 'games'
              ? <>A game is carried over as its own <code>app.pkg</code> (and its update) straight from one console
                to the other - nothing passes through this computer. The PS5 then installs it, so it becomes a
                title of its own there; without the install it is ShadowMountPlus that plays it, out of the folder
                it lands in. A game installed from a disc keeps no package, so it cannot be carried.</>
              : <>A save is a copy of its own, and the PS5 has to have made one first: start the game there, let
                it save once, then copy the PS4's save in. Backups are kept on this computer and can be
                downloaded as a zip.</>}
          </div>
          {ps4s.length === 0 && <div className="text-sm text-muted">No PS4 profile - add one under Settings → Profiles (console type PS4).</div>}
          <div className="flex gap-sm flex-wrap mb-sm">
            {ps4s.length > 1 && (
              <select className="select" value={srcPid} onChange={(e) => { setSrcPid(e.target.value); setMatch(null); }} style={{ flex: '1 1 160px', minHeight: 40 }}>
                {ps4s.map((p) => <option key={p.id} value={p.id}>PS4: {p.name}</option>)}
              </select>
            )}
            {tab === 'games' && ps5s.length > 1 && (
              <select className="select" value={pid} onChange={(e) => { setPid(e.target.value); setMatch(null); }} style={{ flex: '1 1 160px', minHeight: 40 }}>
                {ps5s.map((p) => <option key={p.id} value={p.id}>PS5: {p.name}</option>)}
              </select>
            )}
            <input className="input" placeholder="Search games…" value={filter} onChange={(e) => setFilter(e.target.value)} style={{ flex: '2 1 200px', minHeight: 40 }} />
            {tab === 'games' && (
              <select className="select" value={dest} onChange={(e) => setDest(e.target.value)} style={{ flex: '1 1 200px', minHeight: 40 }} title="Where a carried game lands on the PS5">
                {dests.length === 0 && <option value="">No writable folder on the PS5 yet</option>}
                {dests.map((d) => (
                  <option key={d.path} value={d.path}>
                    → {d.path}{d.available_bytes ? ` (${fmtBytes(d.available_bytes)} free)` : ''}
                  </option>
                ))}
              </select>
            )}
          </div>
          {tab === 'games' && (
            <div className="flex gap-sm flex-wrap items-center mb-sm">
              <select
                className="select"
                value={carryMode}
                onChange={(e) => setCarryMode(e.target.value)}
                style={{ flex: '1 1 220px', minHeight: 40 }}
                title="Copy and install: the PS5 installs the package and plays it as its own title. Move also uninstalls it on the PS4, but only once the install worked."
              >
                <option value="copy-install">{CARRY_LABEL['copy-install']} on the PS5</option>
                <option value="move-install">{CARRY_LABEL['move-install']} (removes it from the PS4)</option>
                <option value="copy">{CARRY_LABEL.copy} (ShadowMount plays the package)</option>
              </select>
              <label className="flex items-center gap-xs text-sm" title="The PS4's save is backed up onto this computer, ready to be copied into the PS5's save once the game has made one there.">
                <input type="checkbox" checked={carrySave} onChange={(e) => setCarrySave(e.target.checked)} />
                Take the save too
              </label>
            </div>
          )}
          {tab === 'games' && gameJobs.filter((j) => isActive(j.status)).length > 0 && (
            <div className="text-xs text-muted mb-sm">
              {gameJobs.filter((j) => isActive(j.status)).length} game copy in progress - it keeps going if you leave this screen.
            </div>
          )}
          {matchBusy && !match && <div className="text-sm text-muted">Reading both consoles…</div>}
          {match && groups.length === 0 && <div className="text-sm text-muted">Nothing matches.</div>}
          {groups.map(([label, hint, rows]) => (
            <div key={label}>
              <div className="font-bold mt-md">{label}</div>
              {hint && <div className="text-xs text-muted">{hint}</div>}
              {rows.map((r) => matchRow(r, tab))}
            </div>
          ))}
        </div>
      </div>

      {tab === 'saves' && (
      <>
      <div className="comp-card mt-sm">
        <div className="comp-card-body">
          <div className="flex items-center justify-between gap-sm flex-wrap mb-sm">
            <span className="font-bold">🗄️ Backups on this computer ({backups.length})</span>
            <button className="btn btn-sm btn-secondary" onClick={refreshBackups}>↻ Refresh</button>
          </div>
          {backups.length === 0
            ? <div className="text-sm text-muted">None yet - “Back up save” above puts a decrypted copy here.</div>
            : (
              <div style={{ maxHeight: 320, overflowY: 'auto' }}>
                {backups.map((b) => (
                  <div key={b.folder} className="comp-card mt-xs">
                    <div className="comp-card-body p-sm flex items-center justify-between gap-sm flex-wrap">
                      <div style={{ minWidth: 0, flex: '1 1 200px' }}>
                        <div className="font-bold" style={{ wordBreak: 'break-all' }}>{b.title} / {b.name}</div>
                        <div className="text-xs text-muted">{fmtTime(b.modified)}</div>
                      </div>
                      <div className="flex gap-xs flex-wrap">
                        <a className="btn btn-sm btn-secondary" href={zipUrl(b.folder)} download>⬇ Download zip</a>
                        <button className="btn btn-sm btn-secondary" onClick={() => useBackup(b)}>Copy into a PS5 save…</button>
                      </div>
                    </div>
                  </div>
                ))}
              </div>
            )}
        </div>
      </div>

      <div className="comp-card mt-sm">
        <div className="comp-card-body">
          <div className="font-bold mb-sm">💾 PS5 saves</div>
          <div className="text-xs text-muted mb-sm">
            Mounts a save read/write so its files can be copied over FTP, backs saves up to this computer and fills a
            save with a decrypted one - from a PS4 or from a backup. Needs the ELF loader on the PS5; FTP starts by itself.
          </div>
          <div className="flex gap-sm flex-wrap items-center">
            <select className="select" value={pid} onChange={(e) => setPid(e.target.value)} style={{ flex: '1 1 180px', minHeight: 40 }}>
              {ps5s.map((p) => <option key={p.id} value={p.id}>{p.name} ({p.ip_address})</option>)}
            </select>
            <button className="btn btn-primary" onClick={connect} disabled={busy === 'connect'} style={{ minHeight: 40 }}>
              {busy === 'connect' ? 'Connecting…' : info ? 'Reconnect' : 'Connect'}
            </button>
            {info && user && (
              <button className="btn btn-secondary" onClick={() => backupPs5()} disabled={job?.state === 'running' || !!busy} style={{ minHeight: 40 }}
                title="Copy every save of the selected user to this computer">
                ⬇ Back up all
              </button>
            )}
            {info && <span className="text-xs text-muted">firmware {info.firmware}</span>}
          </div>

          {info && (
            <div className="flex gap-sm flex-wrap mt-sm">
              <select className="select" value={user} onChange={(e) => setUser(e.target.value)} style={{ flex: '1 1 160px', minHeight: 40 }}>
                {info.users.map((u) => <option key={u.hex} value={u.hex}>👤 {u.name}</option>)}
              </select>
              <select className="select" value={title} onChange={(e) => setTitle(e.target.value)} style={{ flex: '1 1 160px', minHeight: 40 }}>
                <option value="">Homebrew title with saves… ({titles.length})</option>
                {titles.map((t) => <option key={t} value={t}>{t}{t.startsWith('CUSA') ? ' (PS4)' : t.startsWith('PPSA') ? ' (PS5)' : ''}</option>)}
              </select>
              {title && (
                <button className="btn btn-secondary" onClick={() => backupPs5(title)} disabled={job?.state === 'running' || !!busy} style={{ minHeight: 40 }}
                  title="Copy every save this game has on the PS5 to this computer">
                  ⬇ Back up this game
                </button>
              )}
            </div>
          )}

          {mounted && (
            <div className="comp-card mt-sm" style={{ borderColor: 'var(--green)' }}>
              <div className="comp-card-body p-sm flex items-center gap-sm flex-wrap">
                <span className="flex-1 text-sm" style={{ minWidth: 200, wordBreak: 'break-all' }}>
                  📂 <b>{mounted.title}/{mounted.dir}</b> is mounted at <code>{mounted.mountPoint}</code> - open it in File Ops on the
                  console side. Unmount when done: that writes it back.
                </span>
                <button className="btn btn-success" onClick={unmount} disabled={busy === 'unmount'} style={{ minHeight: 40 }}>
                  {busy === 'unmount' ? 'Unmounting…' : 'Unmount'}
                </button>
              </div>
            </div>
          )}

          {title && (
            <div className="mt-sm">
              {saves.length === 0 && <div className="text-sm text-muted">No saves of {title} for this user.</div>}
              {saves.map((s) => (
                <div key={s.dir} className="comp-card mt-xs">
                  <div className="comp-card-body p-sm">
                    <div className="flex items-center justify-between gap-sm flex-wrap">
                      <div style={{ minWidth: 0, flex: '1 1 200px' }}>
                        <div className="font-bold" style={{ wordBreak: 'break-all' }}>{s.subtitle || s.title || s.dir}</div>
                        <div className="text-xs text-muted" style={{ wordBreak: 'break-all' }}>
                          {s.dir}{s.detail ? ` · ${s.detail}` : ''}{s.modified ? ` · ${fmtTime(s.modified)}` : ''}
                        </div>
                      </div>
                      <div className="flex gap-xs flex-wrap">
                        <button className="btn btn-sm btn-secondary" onClick={() => mount(s.dir)} disabled={!!busy || mounted?.dir === s.dir}>
                          {busy === `mount:${s.dir}` ? 'Mounting…' : 'Mount'}
                        </button>
                        <button className="btn btn-sm btn-secondary" onClick={() => backup(s.dir)} disabled={job?.state === 'running'}>Back up</button>
                        <button className="btn btn-sm btn-secondary" onClick={() => fillInto(s.dir)}>Replace…</button>
                      </div>
                    </div>
                  </div>
                </div>
              ))}
            </div>
          )}
        </div>
      </div>

      <div className="comp-card mt-md" id="save-transfer">
        <details className="comp-card-body" open={srcKind === 'backup' && !!srcBackup}>
          <summary className="font-bold mb-sm" style={{ cursor: 'pointer' }}>➡️ PS4 save to PS5, by hand</summary>
          <ol className="text-sm text-muted save-transfer-steps">
            <li><b>Export from PS4.</b> In Apollo Save Tool, choose “Export decrypted save files”.</li>
            <li><b>Choose the source.</b> Select the exported folder or a backup below.</li>
            <li><b>Set the destination.</b> Enter the PS4 title ID and save name for the new PS5 save.</li>
          </ol>

          <h3 className="save-transfer-stage-title">Step 2 · Choose the source</h3>
          <div className="tabs mb-sm">
            <button className={`tab-item ${srcKind === 'ps4' ? 'active' : ''}`} aria-pressed={srcKind === 'ps4'} onClick={() => setSrcKind('ps4')}>From a PS4</button>
            <button className={`tab-item ${srcKind === 'backup' ? 'active' : ''}`} aria-pressed={srcKind === 'backup'} onClick={() => setSrcKind('backup')}>From a backup</button>
          </div>

          {srcKind === 'ps4' && (
            ps4s.length === 0
              ? <div className="text-sm text-muted">No PS4 profile - add one under Settings → Profiles (console type PS4).</div>
              : (
                <div>
                  <select className="select mb-sm save-transfer-select" value={srcPid} onChange={(e) => { setSrcPid(e.target.value); setSrcFolder(''); }}>
                    {ps4s.map((p) => <option key={p.id} value={p.id}>{p.name} ({p.ip_address})</option>)}
                  </select>
                  <FtpPicker pid={srcPid} value={srcFolder} onPick={pickFolder} />
                </div>
              )
          )}
          {srcKind === 'backup' && (
            backups.length === 0
              ? <div className="text-sm text-muted">No backups yet - use Back up on a save above.</div>
              : (
                <select className="select" value={srcBackup} onChange={(e) => {
                  setSrcBackup(e.target.value);
                  const b = backups.find((x) => x.folder === e.target.value);
                  if (b) { setDstTitle(b.title); setDstDir(b.name.replace(/_\d{4}-\d{2}-\d{2}-.*$/, '')); }
                }} style={{ width: '100%', minHeight: 40 }}>
                  <option value="">Pick a backup…</option>
                  {backups.map((b) => <option key={b.folder} value={b.folder}>{b.title} / {b.name}</option>)}
                </select>
              )
          )}

          <h3 className="save-transfer-stage-title">Step 3 · Set the destination</h3>
          <div className="flex gap-sm flex-wrap mt-sm save-transfer-destination">
            <input className="input" aria-label="PS4 title ID" placeholder="Title ID, e.g. CUSA12345" value={dstTitle} onChange={(e) => setDstTitle(e.target.value.toUpperCase())} />
            <input className="input" aria-label="Save name" placeholder="Save name, e.g. SAVEDATA00" value={dstDir} onChange={(e) => setDstDir(e.target.value)} />
          </div>
          <div className="flex gap-sm flex-wrap items-center mt-sm text-sm">
            <label className="flex items-center gap-xs save-transfer-option">
              <input type="radio" checked={dstNew} onChange={() => setDstNew(true)} /> New save of
              <input className="input save-transfer-size" type="number" min={1} max={8192} value={dstSize} onChange={(e) => setDstSize(Number(e.target.value))} /> MB
            </label>
            <label className="flex items-center gap-xs save-transfer-option">
              <input type="radio" checked={!dstNew} onChange={() => setDstNew(false)} /> Replace the files of an existing save
            </label>
          </div>
          <div className="text-xs text-muted mt-xs">
            Replacing is the one that works: a save the console made carries the account and signature it checks.
            A new save is built from the PS4's own metadata and signed with what this console uses elsewhere -
            worth a try where the game has no save at all, but most games refuse it.
          </div>
          {!ready && <div className="text-xs text-muted mt-xs">Connect to the PS5 above first.</div>}
          <button className="btn btn-primary mt-sm save-transfer-submit" onClick={transfer} disabled={!canTransfer}>
            Copy into the PS5 save
          </button>
          <div className="text-xs text-muted mt-xs">The save's sce_sys folder is left as the PS5 made it.</div>
        </details>
      </div>
      </>
      )}
    </div>
  );
}
