import { useState, useEffect, useCallback, useRef } from 'react';
import FileBrowser from './FileBrowser';
import PathField from './UI/PathField';
import { usePlatform } from '../contexts/PlatformContext';
import useVisiblePolling from '../hooks/useVisiblePolling';
import { api, apiSafe } from '../lib/api.js';

const C = {
  bg: 'var(--bg)',
  panel: 'var(--bg-elev)',
  panel2: 'var(--bg-elev-2)',
  accent: 'var(--accent)',
  text: '#fff',
  muted: '#aaa',
  border: 'var(--bg-elev-2)',
};

const styles = {
  section: { background: C.panel, padding: '1rem', borderRadius: 12, marginBottom: '1rem' },
  h: { fontSize: '1rem', fontWeight: 600, marginBottom: '0.75rem', color: C.text },
  h2: { fontSize: '0.9rem', fontWeight: 500, marginBottom: '0.5rem', color: C.text },
  label: { display: 'block', fontSize: '0.8rem', color: C.muted, marginBottom: '0.25rem' },
  input: {
    padding: '0.6rem', borderRadius: 6, background: C.bg, color: C.text,
    border: `1px solid ${C.border}`, fontSize: '0.9rem', width: '100%', boxSizing: 'border-box',
  },
  row: { display: 'flex', gap: '0.5rem', flexWrap: 'wrap', alignItems: 'center' },
  col: { display: 'flex', flexDirection: 'column', gap: '0.5rem' },
  grid2: { display: 'grid', gridTemplateColumns: 'repeat(auto-fit, minmax(180px, 1fr))', gap: '0.5rem' },
  pill: (color) => {
    // Map the raw color to a soft, readable tinted-badge palette so light
    // accents (mint, blue, magenta) don't print as light-on-light text.
    const tint = (bg, fg, border) => ({ bg, fg, border });
    const map = {
      'var(--accent)': tint('var(--accent-dim)', 'var(--accent)', 'rgba(124,255,179,0.28)'),
      'var(--red)':    tint('var(--red-dim)',    'var(--red)',    'rgba(255,93,122,0.28)'),
      'var(--blue)':   tint('var(--blue-dim)',   'var(--blue)',   'rgba(125,223,245,0.28)'),
      'var(--amber)':  tint('var(--amber-dim)',  'var(--amber)',  'rgba(255,184,107,0.28)'),
      'var(--magenta)': tint('rgba(196,144,255,0.16)', 'var(--magenta)', 'rgba(196,144,255,0.28)'),
    };
    const t = map[color] || tint('rgba(255,255,255,0.06)', '#cfd2dc', 'var(--border)');
    return {
      display: 'inline-block', padding: '0.18rem 0.55rem',
      background: t.bg, color: t.fg, border: `1px solid ${t.border}`,
      borderRadius: 999, fontSize: '0.7rem', fontWeight: 600, lineHeight: 1.4,
      whiteSpace: 'nowrap',
    };
  },
  card: { padding: '0.75rem', background: C.panel2, borderRadius: 8, marginBottom: '0.5rem' },
  tab: (active) => ({
    padding: '0.4rem 0.85rem',
    background: active ? 'var(--accent-dim)' : C.panel2,
    color: active ? 'var(--accent)' : C.text,
    border: `1px solid ${active ? 'rgba(124,255,179,0.28)' : 'transparent'}`,
    borderRadius: 8, cursor: 'pointer',
    fontSize: '0.82rem', fontWeight: 500, textTransform: 'capitalize',
  }),
};

function path_basename(p) {
  if (!p) return '';
  const s = String(p).replace(/[\\/]+$/, '');
  const i = s.lastIndexOf('/');
  return i >= 0 ? s.slice(i + 1) : s;
}


function ConvertSection({ profiles, onNotification, onOpenQueue, initialPick, onPickConsumed }) {
  const [mkpfsStatus, setMkpfsStatus] = useState(null);
  const [mkpfsUpgrading, setMkpfsUpgrading] = useState(false);
  const [files, setFiles] = useState([]);
  const [sub, setSub] = useState('');
  const [workdir, setWorkdir] = useState('');
  const [sources, setSources] = useState([]);

  // scan path = default local browser path (configured in FileBrowser via "Save as default")
  // when set, Work files section browses that path absolutely instead of just workdir
  const [scanRoot, setScanRoot] = useState('');
  const [scanCurrent, setScanCurrent] = useState('');
  const [scanParent, setScanParent] = useState(null);

  const [folderImportJob, setFolderImportJob] = useState(null);

  const [mode, setMode] = useState('pack-file');
  // PS5 Dump Forge on this machine: one request, any target, packs as flags.
  const [forgeFormat, setForgeFormat] = useState('folder');
  const [forgePack, setForgePack] = useState('zstd'); // 'none' | 'zstd' | 'lz4'
  const [forgeZstdLevel, setForgeZstdLevel] = useState('5');
  const [forgeLz4Level, setForgeLz4Level] = useState('9');
  const [forgeInner, setForgeInner] = useState('ffpkg');
  const [forgeFullVerify, setForgeFullVerify] = useState(false);
  const [selected, setSelected] = useState('');
  // When source lives on PS5 FTP, we keep ip+path here and present them as
  // ftp://ip/path in the Source field. The backend stages the file locally,
  // runs mkpfs, then pushes the .ffpfsc back next to the original.
  const [sourceFtp, setSourceFtp] = useState(null); // { ip, path, name } | null
  const [outputName, setOutputName] = useState('');
  const [compress, setCompress] = useState(true);
  const [verify, setVerify] = useState(true);
  const [version, setVersion] = useState('PS5');
  const [compressionLevel, setCompressionLevel] = useState('');
  const [lz4Level, setLz4Level] = useState('9');
  const [caseSensitive, setCaseSensitive] = useState(false);
  const [skipExecComp, setSkipExecComp] = useState(false);
  const [signed, setSigned] = useState(false);
  const [requireGameFiles, setRequireGameFiles] = useState(false);
  // Auto-push the resulting .ffpfsc to PS5 FTP as soon as mkpfs finishes.
  // mkpfs writes a structured binary file (it seeks back to patch headers),
  // so true streaming-into-FTP isn't possible. Default OFF — most local
  // conversions don't need the auto-upload (user stages files separately
  // or wants to inspect the .ffpfsc first); the user explicitly opts in
  // by checking the box when they actually want the chained push.
  const [pushAfter, setPushAfter] = useState(false);
  const [pushIp, setPushIp] = useState('');
  const [pushDest, setPushDest] = useState('/data/homebrew');
  const [deleteSource, setDeleteSource] = useState(false);

  const [job, setJob] = useState(null);
  const [running, setRunning] = useState(false);

  // When a file/folder is sent here from the Files tab kebab menu with an
  // intent ('now' or 'queue'), we highlight the matching action button so
  // it's obvious which one the user originally clicked. Cleared after the
  // user actually starts/queues the conversion (or picks a new source).
  const [pendingIntent, setPendingIntent] = useState(null);

  const refresh = useCallback(async () => {
    const st = await apiSafe.get('/convert/mkpfs/status');
    setMkpfsStatus(st || { installed: false });

    const prefs = await apiSafe.get('/convert/browser-prefs');
    const savedScanRoot = prefs?.local?.path || '';
    if (savedScanRoot) setScanRoot(savedScanRoot);

    const applyBrowse = (d) => {
      setWorkdir(d.path);
      setScanCurrent(d.path);
      setScanParent(d.parent || null);
      setFiles(d.files || []);
    };

    if (savedScanRoot) {
      const target = scanCurrent && scanCurrent.startsWith(savedScanRoot) ? scanCurrent : savedScanRoot;
      let d = await apiSafe.post('/convert/local/browse', { path: target });
      // Fallback: if the target path no longer exists, retry from the saved root.
      if (!d) d = await apiSafe.post('/convert/local/browse', { path: savedScanRoot });
      if (d) applyBrowse(d);
    } else {
      const d = await apiSafe.get(`/convert/mkpfs/files?sub=${encodeURIComponent(sub)}`);
      if (d) {
        setWorkdir(d.workdir);
        setFiles(d.files || []);
        setScanCurrent('');
        setScanParent(null);
      }
    }

    const srcs = await apiSafe.get('/convert/sources');
    if (Array.isArray(srcs)) setSources(srcs.filter(s => s.type === 'smb'));
    // Recent jobs were previously listed inline here; the Queue tab now owns
    // job history so we don't refetch it on every refresh.
  }, [sub, scanCurrent]);

  useEffect(() => { refresh(); }, [refresh]);

  const doMkpfsUpgrade = useCallback(async () => {
    if (mkpfsUpgrading) return;
    const target = mkpfsStatus?.latest_version || 'latest';
    if (!window.confirm(`Update mkpfs to ${target}?\n\nThe new version is installed live into the running container — no rebuild or restart required.`)) {
      return;
    }
    setMkpfsUpgrading(true);
    try {
      const d = await api.post('/convert/mkpfs/upgrade', {});
      if (!d.ok) {
        const msg = d.stderr || d.error || 'upgrade failed';
        throw new Error(msg.split('\n').slice(-4).join('\n'));
      }
      onNotification?.(`mkpfs updated to ${d.version || 'latest'}`, 'success');
      // Re-fetch status with refresh=1 to bust the PyPI cache and pick
      // up update_available=false right away.
      const rr = await apiSafe.get('/convert/mkpfs/status?refresh=1');
      if (rr) setMkpfsStatus(rr);
    } catch (e) {
      onNotification?.(`mkpfs update failed: ${e.message}`, 'error');
    } finally {
      setMkpfsUpgrading(false);
    }
  }, [mkpfsUpgrading, mkpfsStatus?.latest_version, onNotification]);

  // The upload target (PS5 IP + destination path) is configured globally in
  // Settings → Config now, so we pull it here once and only fall back to the
  // current default profile if no override is saved.
  useEffect(() => {
    let cancelled = false;
    (async () => {
      const d = await apiSafe.get('/settings');
      if (cancelled) return;
      if (d) {
        if (d.upload_target_path) setPushDest(d.upload_target_path);
        if (d.upload_target_ip && profiles.some(x => x.ip_address === d.upload_target_ip && String(x.console_type || 'ps5').toLowerCase() !== 'ps4')) {
          setPushIp(d.upload_target_ip);
          return;
        }
      }
      const p = profiles.find(x => x.is_default && String(x.console_type || 'ps5').toLowerCase() !== 'ps4') || profiles.find(x => String(x.console_type || 'ps5').toLowerCase() !== 'ps4');
      if (p) setPushIp(p.ip_address);
    })();
    return () => { cancelled = true; };
  }, [profiles]);

  useEffect(() => {
    const id = localStorage.getItem('mm.job.convert');
    if (!id) return;
    let cancelled = false;
    apiSafe.get(`/convert/convert/${id}`).then(d => {
      if (cancelled) return;
      if (d && d.id) {
        setJob(d);
        if (d.status === 'running' || d.status === 'pushing') setRunning(true);
      } else {
        localStorage.removeItem('mm.job.convert');
      }
    });
    return () => { cancelled = true; };
  }, []);

  useEffect(() => {
    if (!job) return;
    const isActive = job.status === 'running' || job.status === 'pushing';
    if (isActive) {
      localStorage.setItem('mm.job.convert', job.id);
    } else {
      localStorage.removeItem('mm.job.convert');
    }
    if (!isActive) return;
    const t = setInterval(async () => {
      const d = await apiSafe.get(`/convert/convert/${job.id}`);
      if (!d) return;
      setJob(d);
      if (d.status !== 'running' && d.status !== 'pushing') {
        setRunning(false);
        refresh();
        if (d.status === 'completed') onNotification?.('Conversion completed', 'success');
        else if (d.status === 'failed') onNotification?.(`Conversion failed: ${d.error || `exit ${d.exit_code}`}`, 'error');
        else if (d.status === 'push_failed') onNotification?.(`Push failed: ${d.error}`, 'error');
        else if (d.status === 'cancelled') onNotification?.('Conversion cancelled', 'warning');
      }
    }, 1500);
    return () => clearInterval(t);
  }, [job?.id, job?.status, onNotification, refresh]);

  const goUp = () => {
    if (scanRoot && scanCurrent) {
      // limit traversal to scanRoot when set
      if (scanCurrent === scanRoot || scanParent === null) return;
      if (scanParent && scanParent.startsWith(scanRoot)) setScanCurrent(scanParent);
      else setScanCurrent(scanRoot);
      return;
    }
    const parts = sub.split('/').filter(Boolean);
    parts.pop();
    setSub(parts.join('/'));
  };
  const enter = (name) => {
    if (scanRoot && scanCurrent) {
      const next = scanCurrent.endsWith('/') ? `${scanCurrent}${name}` : `${scanCurrent}/${name}`;
      setScanCurrent(next);
      return;
    }
    setSub(sub ? `${sub}/${name}` : name);
  };

  const deleteFile = async (rel, fullPath, isDir) => {
    const label = scanRoot ? fullPath : rel;
    if (!confirm(`Delete ${label}?`)) return;
    try {
      if (scanRoot) {
        await api.post('/convert/local/delete', { path: fullPath, isDir: !!isDir });
      } else {
        await api.del(`/convert/mkpfs/files?sub=${encodeURIComponent(rel)}`);
      }
      refresh();
    } catch (e) { onNotification?.(e.message, 'error'); }
  };

  // Extract progress used to be polled here for an inline log panel. Job
  // tracking now lives entirely in the Queue tab, so we drop the local state
  // and the 1.5s polling loop — the Queue's own poller covers it.

  useEffect(() => {
    const id = localStorage.getItem('mm.job.folderImport');
    if (!id) return;
    let cancelled = false;
    apiSafe.get(`/convert/mkpfs/import-folder-from-smb/${id}`).then(d => {
      if (cancelled) return;
      if (d && d.id) setFolderImportJob(d);
      else localStorage.removeItem('mm.job.folderImport');
    });
    return () => { cancelled = true; };
  }, []);

  useEffect(() => {
    if (!folderImportJob) return;
    if (folderImportJob.status === 'running') {
      localStorage.setItem('mm.job.folderImport', folderImportJob.id);
    } else {
      localStorage.removeItem('mm.job.folderImport');
      return;
    }
    const t = setInterval(async () => {
      const d = await apiSafe.get(`/convert/mkpfs/import-folder-from-smb/${folderImportJob.id}`);
      if (!d) return;
      setFolderImportJob(d);
      if (d.status !== 'running') {
        refresh();
        if (d.status === 'completed') onNotification?.('Folder imported', 'success');
        else if (d.status === 'failed') onNotification?.(`Import failed: ${d.error}`, 'error');
      }
    }, 2000);
    return () => clearInterval(t);
  }, [folderImportJob?.id, folderImportJob?.status]);

  // Unified "submit" used by both the "🚀 Convert now" and "🕒 Add to queue"
  // buttons. `autoStart` controls whether we resume or pause the convert
  // queue after enqueuing — matching the kebab-menu semantics elsewhere in
  // the app:
  //   autoStart = true  → enqueue + resume queue (immediate start)
  //   autoStart = false → enqueue + pause queue  (user starts later via ▶)
  const submitConvert = async (autoStart) => {
    if (!selected && !sourceFtp) return onNotification?.('Pick a source first', 'error');
    setRunning(true);
    try {
      await api.post('/convert/convert/queue', buildConvertParams());
      await apiSafe.post(`/convert/convert/queue/${autoStart ? 'resume' : 'pause'}`);
      // The core answers with the job's id; the names are what this screen
      // already holds.
      const sourceName = String(sourceFtp?.path || selected).replace(/\/+$/, '').split('/').pop();
      const what = `${sourceName} → ${outputName || 'a name the converter picks'}`;
      onNotification?.(
        autoStart ? `Started: ${what}` : `Added to queue: ${what} — press ▶ in Queue to start`,
        autoStart ? 'success' : 'info',
      );
      setSelected('');
      setSourceFtp(null);
      setOutputName('');
      setPendingIntent(null);
      onOpenQueue?.();
    } catch (e) {
      onNotification?.(`Failed to queue: ${e.message}`, 'error');
    } finally {
      setRunning(false);
    }
  };

  const pickItem = (relPath, isDir, name) => {
    setSelected(relPath);
    // Honour the currently-selected target format (.ffpfsc vs .exfat) when
    // deriving the suggested output name. Pick the matching file/folder
    // variant of the same family — e.g. if the user is on `exfat-file` and
    // picks a directory, flip to `exfat-folder` rather than yanking them
    // back into PFS land.
    const isExfatFamily = mode === 'exfat-file' || mode === 'exfat-folder';
    const isLz4Family = ['lz4-folder', 'exfat-lz4', 'ffpfsc-lz4'].includes(mode);
    const ext = isLz4Family ? '-lz4' : isExfatFamily ? '.exfat' : '.ffpfsc';
    if (isDir) {
      const safeName = name.replace(/[^A-Za-z0-9_.\-]/g, '_');
      setOutputName(safeName + ext);
      const targetMode = isLz4Family ? 'lz4-folder' : isExfatFamily ? 'exfat-folder' : 'pack-folder';
      if (mode !== targetMode) setMode(targetMode);
    } else {
      const fileExt = isExfatFamily ? '.exfat' : '.ffpfsc';
      const lz4ImageMode = mode === 'exfat-lz4' || mode === 'ffpfsc-lz4';
      setOutputName(name.replace(/\.(exfat|ffpkg|ffpfsc)$/i, '') + (lz4ImageMode ? '-lz4' : fileExt));
      const targetMode = lz4ImageMode
        ? (/\.exfat$/i.test(name) ? 'exfat-lz4' : 'ffpfsc-lz4')
        : isExfatFamily ? 'exfat-file' : 'pack-file';
      if (mode !== targetMode) setMode(targetMode);
    }
  };

  const cancelJob = async () => {
    if (!job) return;
    await apiSafe.post(`/convert/convert/${job.id}/cancel`);
  };

  const buildConvertParams = () => ({
    mode,
    // Either local source_path OR PS5-FTP source_ftp - never both.
    source_path: sourceFtp ? undefined : selected,
    source_ftp: sourceFtp ? { ip: sourceFtp.ip, path: sourceFtp.path } : undefined,
    output_name: outputName || undefined,
    compress, verify, version,
    compression_level: compressionLevel || undefined,
    lz4_level: lz4Level,
    case_sensitive: caseSensitive,
    skip_executable_compression: skipExecComp,
    signed,
    require_game_files: requireGameFiles,
    push_after: pushAfter,
    push_ip: pushIp || undefined,
    push_dest: pushDest || undefined,
    delete_source_after: deleteSource,
    forge: mode === 'forge' ? {
      format: forgeFormat,
      inner: forgeFormat === 'ffpfsc' ? forgeInner : undefined,
      zstd_pack: forgePack === 'zstd' || undefined,
      zstd_level: forgePack === 'zstd' ? Number(forgeZstdLevel) : undefined,
      lz4: forgePack === 'lz4' && forgeFormat !== 'lz4' ? 'pack' : undefined,
      lz4_level: forgePack === 'lz4' ? Number(forgeLz4Level) : undefined,
      full_verify: forgeFullVerify || undefined,
      delete_source: deleteSource || undefined,
    } : undefined,
  });

  // Legacy addToQueue() removed — both convert-now and convert-queue go
  // through the unified `submitConvert(autoStart)` above so the queue
  // pause/resume side-effect stays in one place.

  const [queueState, setQueueState] = useState({ paused: false, items: [] });
  const refreshQueue = useCallback(async () => {
    const d = await apiSafe.get('/convert/convert/queue');
    if (d) setQueueState(d);
  }, []);

  // 3 s polling for the inline convert-queue mini-list, pauseable when
  // the Convert tab is in the background. The Tasks tab keeps its own
  // 2 s refresh for the authoritative view; this list is just the
  // contextual badge inside Convert so a slower cadence is fine.
  useVisiblePolling(refreshQueue, 3000);

  const queueRemove = async (id) => {
    try {
      await api.del(`/convert/convert/queue/${id}`);
      refreshQueue();
    } catch (e) { onNotification?.(e.message, 'error'); }
  };
  const queueMove = async (id, direction) => {
    await apiSafe.post(`/convert/convert/queue/${id}/move`, { direction });
    refreshQueue();
  };
  const queueRetry = async (id) => {
    try {
      await api.post(`/convert/convert/queue/${id}/retry`);
      refreshQueue();
    } catch (e) { onNotification?.(e.message, 'error'); }
  };
  const queuePause = async () => {
    await apiSafe.post('/convert/convert/queue/pause');
    refreshQueue();
  };
  const queueResume = async () => {
    await apiSafe.post('/convert/convert/queue/resume');
    refreshQueue();
  };
  const queueClearPending = async () => {
    if (!window.confirm('Clear all queued items?')) return;
    await apiSafe.post('/convert/convert/queue/clear');
    refreshQueue();
  };
  const queueClearFinished = async () => {
    await apiSafe.post('/convert/convert/queue/clear-finished');
    refreshQueue();
  };

  const isExfatLike = (n) => /\.(exfat|ffpkg)$/i.test(n);
  const isArchive = (n) => /\.(rar|7z|zip|tar\.gz|tgz|tar|r\d{2}|part\d+\.rar)$/i.test(n);

  // Shared "this is what 'Pick' / 'Convert now' does" logic. Used directly by
  // the nested FileBrowser inside the Convert tab AND by the parent FileOps
  // when the user clicks "Convert now" / "Convert queue" / "Open in Convert
  // tab" from a different sub-tab. The optional `intent` ('now' | 'queue' |
  // null) is stashed so the submit row can highlight the matching button.
  const applyConvertPick = useCallback(({ kind, ftpIp, path: abs, isDir, name, intent }) => {
    if (kind === 'ftp') {
      setMode(isDir ? 'pack-folder' : 'pack-file');
      setSourceFtp({ ip: ftpIp, path: abs, name, is_dir: isDir });
      setSelected(`ftp://${ftpIp}${abs}${isDir ? '/' : ''}`);
      if (isDir) {
        const safe = name.replace(/[^A-Za-z0-9_.\-]/g, '_');
        setOutputName(safe + '.ffpfsc');
      } else {
        setOutputName(name.replace(/\.(exfat|ffpkg|ffpfsc)$/i, '') + '.ffpfsc');
      }
    } else {
      setSourceFtp(null);
      setSelected(abs);
      if (isDir) {
        const safe = name.replace(/[^A-Za-z0-9_.\-]/g, '_');
        setOutputName(safe + '.ffpfsc');
        setMode(prev => prev === 'pack-file' ? 'pack-folder' : prev);
      } else {
        setOutputName(name.replace(/\.(exfat|ffpkg|ffpfsc)$/i, '') + '.ffpfsc');
        setMode(prev => prev !== 'pack-file' ? 'pack-file' : prev);
      }
    }
    setPendingIntent(intent || null);
  }, []);

  // Anchor we scroll to after a kebab-driven pick. Reference is attached
  // to the <section id="conversion"> below so deep-linking via #conversion
  // and "Convert now" from another sub-tab both land in the same place.
  const conversionSectionRef = useRef(null);

  // Consume a pending pick handed in by FileOps (e.g. user clicked
  // "Convert now" on a file inside the Files sub-tab). Only run once per pick.
  useEffect(() => {
    if (!initialPick) return;
    applyConvertPick(initialPick);
    const intentSuffix = initialPick.intent === 'now'
      ? ' — press 🚀 to start'
      : initialPick.intent === 'queue'
      ? ' — press 🕒 to add to queue'
      : '';
    onNotification?.(`Loaded ${initialPick.name} into Convert${intentSuffix}`, 'success');
    onPickConsumed?.();
    // Tab-switch + scroll. The Convert sub-tab is the parent's responsibility
    // (FileOps already calls switchTab('convert') before stashing the pick);
    // we just need to bring the conversion form into view. requestAnimationFrame
    // delays one frame so we run after the section's first paint — without it
    // scrollIntoView fires before the DOM has the new active sub-tab visible
    // and the browser scrolls to where the section *was*. Also update the
    // URL hash to "#conversion" so the deep-link works for both flows.
    requestAnimationFrame(() => {
      const el = conversionSectionRef.current;
      if (el) el.scrollIntoView({ behavior: 'smooth', block: 'start' });
      // Avoid replaceState when the hash is already set — saves a history entry.
      if (window.location.hash !== '#conversion') {
        try { window.history.replaceState(null, '', `${window.location.pathname}${window.location.search}#conversion`); } catch (_) {}
      }
    });
  }, [initialPick, applyConvertPick, onPickConsumed, onNotification]);

  // Honour `#conversion` deep-links: when this component mounts (or the
  // hash changes externally) jump to the section. Independent of the
  // initialPick flow above — useful when a user shares a link or navigates
  // directly to the Convert tab.
  useEffect(() => {
    const scrollIfMatching = () => {
      if (window.location.hash !== '#conversion') return;
      const el = conversionSectionRef.current;
      if (el) el.scrollIntoView({ behavior: 'smooth', block: 'start' });
    };
    scrollIfMatching();
    window.addEventListener('hashchange', scrollIfMatching);
    return () => window.removeEventListener('hashchange', scrollIfMatching);
  }, []);

  return (
    <>
      <section className="convert-intro">
        <div className="convert-intro-row" style={{ flexWrap: 'wrap', gap: '0.5rem' }}>
          <div className="convert-intro-title">🔄 PS5 converter</div>
          {mkpfsStatus && (
            mkpfsStatus.installed
              ? (
                <span style={{ display: 'inline-flex', alignItems: 'center', gap: '0.4rem', flexWrap: 'wrap' }}>
                  <span className="badge badge-success">
                    mkpfs installed{mkpfsStatus.version ? ` · v${mkpfsStatus.version}` : ''}
                  </span>
                  {mkpfsStatus.update_available && mkpfsStatus.latest_version && (
                    <>
                      <span
                        className="badge"
                        style={{
                          background: 'var(--amber-dim, rgba(255,184,107,0.16))',
                          color: 'var(--amber, #ffb86b)',
                          border: '1px solid rgba(255,184,107,0.32)',
                        }}
                        title={`PyPI has mkpfs ${mkpfsStatus.latest_version}; you have ${mkpfsStatus.version || '?'}.`}
                      >
                        update available · v{mkpfsStatus.latest_version}
                      </span>
                      <button
                        type="button"
                        disabled={mkpfsUpgrading}
                        onClick={doMkpfsUpgrade}
                        className="btn btn-info btn-sm"
                      >
                        {mkpfsUpgrading
                          ? 'Updating…'
                          : `⤴ Update to ${mkpfsStatus.latest_version}`}
                      </button>
                    </>
                  )}
                  {!mkpfsStatus.update_available && mkpfsStatus.version && mkpfsStatus.latest_version && (
                    <span className="text-xs text-muted" title="Checked against pypi.org">
                      latest
                    </span>
                  )}
                  {mkpfsStatus.latest_check_error && !mkpfsStatus.latest_version && (
                    <span className="text-xs text-muted" title={mkpfsStatus.latest_check_error}>
                      (offline – cannot check PyPI)
                    </span>
                  )}
                </span>
              )
              : null
          )}
        </div>
        <div className="convert-intro-hint">
          Pack a single file or a Homebrew dump folder into a PS5-mountable image:
          {' '}<code>.ffpfsc</code> via <code>mkpfs</code> for ShadowMount+,
          or raw <code>.exfat</code> via <code>mkfs.exfat</code> +
          loop-mount, or LZ4 asset packs for AMPR-compatible Homebrew titles. Pick the target format below. Sources are scanned from
          <code> {workdir || 'data/mkpfs'}</code>.
        </div>
      </section>

      <FileBrowser
        profiles={profiles}
        onNotification={onNotification}
        enableExtract enableDelete enableFtp enableFtpUpload
        onOpenQueue={onOpenQueue}
        onImported={() => refresh()}
        onPickConvert={applyConvertPick}
        title="Pick file or folder to convert"
        description="Local FS, SMB (after import) or PS5 FTP. Use the ⋮ menu → 🔄 Convert now to load it here."
      />

      <section ref={conversionSectionRef} id="conversion" style={styles.section}>
        <div style={styles.h}>Conversion</div>
        <div style={styles.col}>
          <div>
            <label style={styles.label}>Mode</label>
            {/* Four pack modes lined up in one row — used to be split between
                two sub-tabs (PS5 PFS vs PS5 exFAT). The active mode drives the
                source picker (file vs folder), the output extension and which
                advanced options stay visible. Switching mode auto-rewrites
                the output filename so a half-typed name doesn't end up with
                a stale extension. */}
            <div style={{ ...styles.row, gap: '0.4rem', flexWrap: 'wrap' }}>
              {[
                { id: 'pack-file', label: 'File → .ffpfsc' },
                { id: 'pack-folder', label: 'Folder → .ffpfsc' },
                { id: 'exfat-file', label: 'File → .exfat' },
                { id: 'exfat-folder', label: 'Folder → .exfat' },
                { id: 'lz4-folder', label: 'Folder → LZ4' },
                { id: 'exfat-lz4', label: '.exfat → LZ4' },
                { id: 'ffpfsc-lz4', label: '.ffpfsc → LZ4' },
                { id: 'forge', label: '⚒ Forge → any format' },
              ].map(m => (
                <button key={m.id} style={styles.tab(mode === m.id)} onClick={() => {
                  setMode(m.id);
                  const isExfatNew = m.id === 'exfat-file' || m.id === 'exfat-folder';
                  const isLz4New = ['lz4-folder', 'exfat-lz4', 'ffpfsc-lz4'].includes(m.id);
                  const ext = isLz4New ? '-lz4' : isExfatNew ? '.exfat' : '.ffpfsc';
                  if (outputName) {
                    const base = outputName.replace(/(-lz4|\.(exfat|ffpfsc|ffpkg))$/i, '');
                    setOutputName(base + ext);
                  }
                }}>{m.label}</button>
              ))}
            </div>
          </div>

          {mode === 'forge' && (
            <div style={{ ...styles.card, background: C.bg, marginBottom: 0 }}>
              <div style={{ ...styles.row, gap: '0.6rem', flexWrap: 'wrap', alignItems: 'flex-end' }}>
                <div>
                  <label style={styles.label}>Target</label>
                  <select className="select" value={forgeFormat} onChange={e => setForgeFormat(e.target.value)}>
                    <option value="folder">Folder</option>
                    <option value="exfat">.exfat image</option>
                    <option value="ffpkg">.ffpkg image</option>
                    <option value="ffpfs">.ffpfs image</option>
                    <option value="ffpfsc">.ffpfsc compressed image</option>
                    <option value="pkg">.pkg package</option>
                    <option value="lz4">LZ4 packed folder</option>
                  </select>
                </div>
                <div>
                  <label style={styles.label}>Asset packs</label>
                  <select className="select" value={forgePack} onChange={e => setForgePack(e.target.value)}>
                    <option value="none">None — plain files</option>
                    <option value="zstd">zstd packs</option>
                    <option value="lz4">LZ4 packs</option>
                  </select>
                </div>
                {forgePack === 'zstd' && (
                  <div>
                    <label style={styles.label}>zstd level</label>
                    <select className="select" value={forgeZstdLevel} onChange={e => setForgeZstdLevel(e.target.value)}>
                      {Array.from({ length: 22 }, (_, i) => String(i + 1)).map(l => <option key={l} value={l}>{l}</option>)}
                    </select>
                  </div>
                )}
                {forgePack === 'lz4' && (
                  <div>
                    <label style={styles.label}>LZ4 level</label>
                    <select className="select" value={forgeLz4Level} onChange={e => setForgeLz4Level(e.target.value)}>
                      {['0', '3', '4', '5', '6', '7', '8', '9', '10', '11', '12'].map(l => <option key={l} value={l}>{l}</option>)}
                    </select>
                  </div>
                )}
                {forgeFormat === 'ffpfsc' && (
                  <div>
                    <label style={styles.label}>Image inside</label>
                    <select className="select" value={forgeInner} onChange={e => setForgeInner(e.target.value)}>
                      <option value="ffpkg">.ffpkg</option>
                      <option value="exfat">.exfat</option>
                      <option value="ffpfs">.ffpfs</option>
                    </select>
                  </div>
                )}
                <label style={{ ...styles.label, display: 'flex', gap: '0.3rem', alignItems: 'center' }}>
                  <input type="checkbox" checked={forgeFullVerify} onChange={e => setForgeFullVerify(e.target.checked)} />
                  Re-read every byte
                </label>
              </div>
              <div className="text-xs text-muted" style={{ marginTop: '0.4rem' }}>
                The same program that converts on the console, run here. The source can be a
                folder, any image, a .pkg, or a .zip/.7z/.rar holding a game - read without
                unpacking it. A source that already holds LZ4 or zstd packs is taken apart on
                the way, and the output is verified against the source either way.
              </div>
            </div>
          )}

          <div>
            <label style={styles.label}>
              {(['pack-file', 'exfat-file', 'exfat-lz4', 'ffpfsc-lz4'].includes(mode)) ? 'Source file' : 'Source folder'}
              {sourceFtp ? (
                <span style={{ color: 'var(--blue)', fontWeight: 500 }}> · PS5 FTP (will stage locally first)</span>
              ) : scanRoot
                ? <span style={{ color: C.muted, fontWeight: 400 }}> · absolute path or relative to work dir</span>
                : <span style={{ color: C.muted, fontWeight: 400 }}> · relative to work dir</span>}
            </label>
            <PathField
              inputStyle={{ ...styles.input, flex: 1 }}
              inputClassName=""
              value={selected}
              onChange={(v) => { setSelected(v); setSourceFtp(null); }}
              placeholder={scanRoot
                  ? ((['pack-file', 'exfat-file', 'exfat-lz4', 'ffpfsc-lz4'].includes(mode)) ? '/mnt/sda1/.../GAME1234.exfat' : '/mnt/sda1/.../GAME1234/')
                  : ((['pack-file', 'exfat-file', 'exfat-lz4', 'ffpfsc-lz4'].includes(mode)) ? 'GAME1234.exfat' : 'GAME1234/')}
              // *-file modes pick a single file; *-folder modes pick a directory.
              selectFiles={['pack-file', 'exfat-file', 'exfat-lz4', 'ffpfsc-lz4'].includes(mode)}
              // PFS pack-file expects an existing exFAT / FFPKG / raw image;
              // exFAT pack-file wraps any single file, so it takes everything.
              fileFilter={mode === 'exfat-lz4' ? (n) => /\.exfat$/i.test(n) : mode === 'ffpfsc-lz4' ? (n) => /\.ffpfsc$/i.test(n) : mode === 'pack-file' ? (n) => /\.(exfat|iso|img|bin|ffpkg)$/i.test(n) : undefined}
              browseTitle={(['pack-file', 'exfat-file', 'exfat-lz4', 'ffpfsc-lz4'].includes(mode)) ? 'Browse for a source file' : 'Browse for a source folder'}
              pickerTitle={(['pack-file', 'exfat-file', 'exfat-lz4', 'ffpfsc-lz4'].includes(mode)) ? 'Pick source file' : 'Pick source folder'}
            />
            {sourceFtp && (
              <button
                type="button"
                className="btn btn-secondary btn-sm"
                style={{ marginTop: 6 }}
                onClick={() => { setSourceFtp(null); setSelected(''); }}
              >
                ↺ Clear FTP source (pick local instead)
              </button>
            )}
          </div>
          <div>
            <label style={styles.label}>{['lz4-folder', 'exfat-lz4', 'ffpfsc-lz4'].includes(mode) ? 'Output folder name' : 'Output filename'}</label>
            <input style={styles.input} value={outputName} onChange={e => setOutputName(e.target.value)}
              placeholder={['lz4-folder', 'exfat-lz4', 'ffpfsc-lz4'].includes(mode) ? 'PPSA12345-lz4' : (mode === 'exfat-file' || mode === 'exfat-folder') ? 'PPSA12345.exfat' : 'PPSA12345.ffpfsc'} />
          </div>

          {['lz4-folder', 'exfat-lz4', 'ffpfsc-lz4'].includes(mode) && (
            <div style={styles.grid2}>
              <div>
                <label style={styles.label}>LZ4 level (1–12)</label>
                <input type="number" min="1" max="12" style={styles.input} value={lz4Level} onChange={e => setLz4Level(e.target.value)} />
              </div>
              <div className="text-xs text-muted" style={{ alignSelf: 'end', paddingBottom: 8 }}>
                Builds verified AMPR asset packs in a Homebrew folder. The title must support APR-EMU packed assets.
              </div>
            </div>
          )}

          {/* PFS-specific toggles + advanced options. Hidden in exFAT mode
              because mkfs.exfat / loop-mount don't honour any of them — the
              image is always uncompressed and verification happens through
              the unpack round-trip if the user wants it. */}
          {(mode === 'pack-file' || mode === 'pack-folder') && (
            <>
              <div style={styles.grid2}>
                <label style={{ ...styles.row, fontSize: '0.85rem' }}>
                  <input type="checkbox" checked={compress} onChange={e => setCompress(e.target.checked)} /> Compress (PFSC)
                </label>
                <label style={{ ...styles.row, fontSize: '0.85rem' }}>
                  <input type="checkbox" checked={verify} onChange={e => setVerify(e.target.checked)} /> Verify after pack
                </label>
              </div>

              <details className="convert-advanced">
                <summary>⚙️ Advanced options</summary>
                <div className="convert-advanced-body">
                  <div style={styles.grid2}>
                    <div>
                      <label style={styles.label}>PFS version</label>
                      <select style={styles.input} value={version} onChange={e => setVersion(e.target.value)}>
                        <option value="PS5">PS5</option>
                        <option value="PS4">PS4</option>
                      </select>
                    </div>
                    <div>
                      <label style={styles.label}>Compression level (0-9)</label>
                      <input type="number" min="0" max="9" style={styles.input} value={compressionLevel} onChange={e => setCompressionLevel(e.target.value)} placeholder="9" />
                    </div>
                  </div>
                  {mode === 'pack-folder' && (
                    <div style={styles.grid2}>
                      <label style={{ ...styles.row, fontSize: '0.85rem' }}>
                        <input type="checkbox" checked={caseSensitive} onChange={e => setCaseSensitive(e.target.checked)} /> Case-sensitive
                      </label>
                      <label style={{ ...styles.row, fontSize: '0.85rem' }}>
                        <input type="checkbox" checked={skipExecComp} onChange={e => setSkipExecComp(e.target.checked)} /> Skip exec compression
                      </label>
                      <label style={{ ...styles.row, fontSize: '0.85rem' }}>
                        <input type="checkbox" checked={signed} onChange={e => setSigned(e.target.checked)} /> Signed (zero EKPFS)
                      </label>
                      <label style={{ ...styles.row, fontSize: '0.85rem' }}>
                        <input type="checkbox" checked={requireGameFiles} onChange={e => setRequireGameFiles(e.target.checked)} /> Require Homebrew files
                      </label>
                    </div>
                  )}
                </div>
              </details>
            </>
          )}

          {/* exFAT-specific hint card. Keeps the user oriented on what's
              about to happen (loop-mount + rsync into a freshly formatted
              container) so the absence of compression/verify checkboxes
              doesn't feel like missing options. */}
          {(mode === 'exfat-file' || mode === 'exfat-folder') && (
            <div style={{ ...styles.card, background: C.bg, marginBottom: 0, fontSize: '0.82rem', color: C.muted, lineHeight: 1.45 }}>
              <strong style={{ color: C.text }}>exFAT image build:</strong> formats a sparse
              container with <code>mkfs.exfat</code>, loop-mounts it inside the manager and
              <code>rsync</code>s your source in. Image size is auto-computed (payload + ~10% headroom,
              min 64 MiB). Mountable on PS5 directly via ShadowMount+.
            </div>
          )}

          {!['lz4-folder', 'exfat-lz4', 'ffpfsc-lz4'].includes(mode) && <div style={{ ...styles.card, background: C.bg, marginBottom: 0 }}>
            <label style={{ ...styles.row, fontSize: '0.85rem', marginBottom: '0.5rem' }}>
              <input type="checkbox" checked={pushAfter} onChange={e => setPushAfter(e.target.checked)} />
              {(mode === 'exfat-file' || mode === 'exfat-folder')
                ? ' Auto-upload .exfat to PS5 FTP when build finishes'
                : ' Auto-upload .ffpfsc to PS5 FTP when conversion finishes'}
            </label>
            {pushAfter && (
              <div style={{ fontSize: '0.8rem', color: 'var(--text-muted)', padding: '0.25rem 0 0.25rem 1.5rem' }}>
                Target:{' '}
                <span style={{ color: 'var(--text)' }}>
                  {(() => {
                    const p = profiles.find(x => x.ip_address === pushIp);
                    return p ? `${p.name} (${p.ip_address})` : (pushIp || '— not set —');
                  })()}
                </span>
                {' · '}
                <span style={{ color: 'var(--text)' }}>{pushDest || '/data/homebrew'}</span>
                {' '}
                <span style={{ opacity: 0.7 }}>· change in Settings → Config</span>
              </div>
            )}
          {!['lz4-folder', 'exfat-lz4', 'ffpfsc-lz4'].includes(mode) && (
            <label style={{ ...styles.row, fontSize: '0.85rem', marginTop: '0.5rem' }}>
              <input type="checkbox" checked={deleteSource} onChange={e => setDeleteSource(e.target.checked)} /> Delete source after success
            </label>
          )}
          </div>}

          {(() => {
            // exFAT modes don't depend on mkpfs being installed (they go
            // through mkfs.exfat + loop-mount instead), so the "mkpfs missing"
            // gate only applies when a PFS mode is selected.
            const isExfat = mode === 'exfat-file' || mode === 'exfat-folder';
            const isLz4 = ['lz4-folder', 'exfat-lz4', 'ffpfsc-lz4'].includes(mode);
            const blocked = (!selected && !sourceFtp) || (!isExfat && !isLz4 && !mkpfsStatus?.installed) || running;
            return (
          <div style={{ ...styles.row, gap: '0.5rem' }}>
            <button
              type="button"
              className="btn btn-primary"
              disabled={blocked}
              onClick={() => submitConvert(true)}
              title={isExfat || isLz4
                ? `Build this ${isLz4 ? 'LZ4 pack' : 'exFAT image'} now and resume the convert queue`
                : 'Enqueue this conversion and resume the convert queue so it starts immediately'}
            >
              🚀 {isExfat || isLz4 ? 'Build now' : 'Convert now'}
            </button>
            <button
              type="button"
              className="btn btn-secondary"
              disabled={blocked}
              onClick={() => submitConvert(false)}
              title="Enqueue this conversion and pause the convert queue — start it later from the Tasks tab"
            >
              🕒 Add to queue
            </button>
            {pendingIntent && (
              <span
                style={{
                  fontSize: '0.72rem',
                  color: C.muted,
                  fontStyle: 'italic',
                  alignSelf: 'center',
                }}
                title="The kebab menu pre-armed one of these buttons. You can still pick the other."
              >
                pre-armed: {pendingIntent === 'now' ? '🚀 Convert now' : '🕒 Add to queue'}
              </span>
            )}
            {job && (job.status === 'running' || job.status === 'pushing') && (
              <button type="button" className="btn btn-danger" onClick={cancelJob}>Cancel</button>
            )}
          </div>
            );
          })()}
        </div>
      </section>
    </>
  );
}

// ExfatSection (kerrdec97/ps5-exfat-builder-style standalone form) was
// removed when the four pack modes (file/folder × ffpfsc/exfat) got merged
// into the unified mode picker inside ConvertSection. The `exfat-file` /
// `exfat-folder` queue modes themselves still live on the backend and are
// driven from the unified Conversion form; only the duplicated UI panel
// was deleted. For `.exfat → folder` unpack, queue an `exfat-unpack` job
// through the File Browser kebab menu's "Unpack now" action.
//
// PS4 PKG sub-tab — light wrapper around the /pkg/* endpoints. Keeps the
// status badge + Update button visually parallel to the mkpfs section so
// the user sees the same shape whichever console they're targeting.
function PkgSection({ profiles, onNotification, onOpenQueue }) {
  const [pkgStatus, setPkgStatus] = useState(null);
  const [pkgUpgrading, setPkgUpgrading] = useState(false);
  const [unpackSrc, setUnpackSrc] = useState('');
  const [submitting, setSubmitting] = useState(false);

  const fetchStatus = useCallback(async () => {
    try {
      const j = await api.get('/convert/pkg/status');
      setPkgStatus(j || {});
    } catch (e) {
      setPkgStatus({ installed: false, error: e.message });
    }
  }, []);

  useEffect(() => {
    fetchStatus();
    const id = setInterval(fetchStatus, 60_000);
    return () => clearInterval(id);
  }, [fetchStatus]);

  const doPkgUpgrade = useCallback(async () => {
    if (pkgUpgrading) return;
    if (!window.confirm('Re-download the bundled PS4 PKG unpacker (unpkg.py)?')) return;
    setPkgUpgrading(true);
    try {
      const j = await api.post('/convert/pkg/upgrade', {});
      if (!j.ok) throw new Error(j.error || 'upgrade failed');
      onNotification?.(`PS4 PKG tool updated → ${j.version || 'unknown'}`, 'success');
      await fetchStatus();
    } catch (e) {
      onNotification?.(`PKG tool update failed: ${e.message}`, 'error');
    } finally {
      setPkgUpgrading(false);
    }
  }, [pkgUpgrading, fetchStatus, onNotification]);

  const enqueueUnpack = useCallback(async () => {
    if (!unpackSrc.trim()) return;
    setSubmitting(true);
    try {
      const j = await api.post('/convert/pkg/queue', { source_path: unpackSrc.trim() });
      if (!j.ok) throw new Error(j.error || 'queue failed');
      onNotification?.(`PS4 PKG unpack queued (job ${j.id.slice(0, 8)})`, 'success');
      setUnpackSrc('');
      onOpenQueue?.();
    } catch (e) {
      onNotification?.(`PKG unpack failed: ${e.message}`, 'error');
    } finally {
      setSubmitting(false);
    }
  }, [unpackSrc, onNotification, onOpenQueue]);

  return (
    <>
      <section className="convert-intro">
        <div className="convert-intro-row" style={{ flexWrap: 'wrap', gap: '0.5rem' }}>
          <div className="convert-intro-title">📦 PS4 PKG tools</div>
          {pkgStatus && (
            pkgStatus.installed
              ? (
                <span style={{ display: 'inline-flex', alignItems: 'center', gap: '0.4rem', flexWrap: 'wrap' }}>
                  <span className="badge badge-success">
                    pkg-tool installed{pkgStatus.version ? ` · ${pkgStatus.version}` : ''}
                  </span>
                  {!pkgStatus.unpkg_py_present && (
                    <span className="badge" style={{ background: 'var(--amber-dim)', color: 'var(--amber)', border: '1px solid rgba(255,184,107,0.32)' }}>
                      unpkg.py missing — click Refresh
                    </span>
                  )}
                  <button
                    type="button"
                    disabled={pkgUpgrading}
                    onClick={doPkgUpgrade}
                    className="btn btn-info btn-sm"
                  >
                    {pkgUpgrading ? 'Refreshing…' : '⤴ Refresh tool'}
                  </button>
                </span>
              )
              : (
                <span style={{ display: 'inline-flex', alignItems: 'center', gap: '0.4rem' }}>
                  <span className="badge badge-danger" title={pkgStatus.error || ''}>pkg-tool not installed</span>
                  <button
                    type="button"
                    disabled={pkgUpgrading}
                    onClick={doPkgUpgrade}
                    className="btn btn-info btn-sm"
                  >
                    {pkgUpgrading ? 'Installing…' : '⤴ Install'}
                  </button>
                </span>
              )
          )}
        </div>
        <div className="convert-intro-hint">
          PS4 <code>.pkg</code> unpack uses flatz&apos;s <code>unpkg.py</code>, bundled in <code>/app/.venv-pkg</code>.
          Pack (folder → <code>.pkg</code>) requires Sony <code>orbis-pub-cmd</code> which is Windows-only and not
          available here — produce the PKG on a Windows host and drop it back via the File Browser.
        </div>
      </section>

      <section style={styles.section}>
        <h3 style={styles.h}>Unpack PS4 .pkg</h3>
        <div style={styles.col}>
          <label style={styles.label}>Source PKG path</label>
          <PathField
            inputStyle={{ ...styles.input, flex: 1 }}
            inputClassName=""
            placeholder="/data/mkpfs/CUSA00000.pkg"
            value={unpackSrc}
            onChange={setUnpackSrc}
            fallbackPath="/data/mkpfs"
            selectFiles
            fileFilter={(n) => /\.pkg$/i.test(n)}
            browseTitle="Browse for a .pkg file"
            pickerTitle="Pick PKG file"
          />
          <div className="text-xs text-muted">
            Output lands in the same <code>/data/mkpfs/</code> working dir under a folder named after the PKG basename.
          </div>
          <div>
            <button
              type="button"
              onClick={enqueueUnpack}
              disabled={!unpackSrc.trim() || submitting || !pkgStatus?.installed}
              className="btn btn-primary"
            >
              {submitting ? 'Queuing…' : '📦 Unpack PKG'}
            </button>
          </div>
        </div>
      </section>

      <section style={styles.section}>
        <h3 style={styles.h}>Pack (folder → .pkg)</h3>
        <div className="text-sm text-muted">
          Not available in this image. {pkgStatus?.pack_supported_reason || ''}
        </div>
      </section>
    </>
  );
}

// Convert tab — sub-tab shell. PS5 mode shows only the mkpfs / PFS
// converter; PS4 mode shows only the PKG section; All mode lets the user
// flip between them with a segmented control. The sub-tab is auto-picked
// from the active platform mode so the common case ("user is in PS5
// mode, opens Convert") is zero clicks deep.
export default function Convert({ profiles, onNotification, onOpenQueue, initialPick, onPickConsumed }) {
  const { mode } = usePlatform();
  const showPs5 = mode !== 'ps4';
  const showPs4 = mode !== 'ps5';

  // No more sub-tabs — the PS5 converter now handles both PFS (.ffpfsc) and
  // exFAT (.exfat) targets through a unified mode picker inside ConvertSection
  // itself, and the PS4 PKG section just stacks underneath when the user is
  // in PS4 / All mode. This collapses the previously three sub-tabbed views
  // (PS5 PFS · PS5 exFAT · PS4 PKG) into a single scrollable page.
  return (
    <>
      {showPs5 && (
        <ConvertSection
          profiles={profiles}
          onNotification={onNotification}
          onOpenQueue={onOpenQueue}
          initialPick={initialPick}
          onPickConsumed={onPickConsumed}
        />
      )}
      {showPs4 && (
        <PkgSection
          profiles={profiles}
          onNotification={onNotification}
          onOpenQueue={onOpenQueue}
        />
      )}
    </>
  );
}
