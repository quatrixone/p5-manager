import { useState, useEffect, useMemo, useRef, useCallback } from 'react';
import useVisiblePolling from '../hooks/useVisiblePolling';
import { api, apiSafe } from '../lib/api.js';
import PasswordModal from './UI/PasswordModal';

const TYPE_META = {
  download: { icon: '⬇️', label: 'Download' },
  extract: { icon: '📦', label: 'Extract' },
  convert: { icon: '🔄', label: 'Convert' },
  upload: { icon: '⬆️', label: 'Upload' },
  install: { icon: '📥', label: 'Install' },
  console: { icon: '🎮', label: 'On console' },
  'ps4-game': { icon: '🎮', label: 'Game' },
  save: { icon: '💾', label: 'Save' },
};

// A PS5 Dump Forge job, as the console reports it, in the shape this list
// already renders. Forge runs its own queue, so there is nothing to pause,
// reorder or retry here - only watch and cancel.
function consoleJobItem(ip, j) {
  const res = j?.done?.result;
  const req = j.request || {};
  const total = Number(j.progress?.total) || 0;
  const done = Number(j.progress?.done) || 0;
  return {
    type: 'console',
    id: `${ip}:${j.id}`,
    ip,
    source_name: String(req.output || req.source || `job ${j.id}`).split('/').pop(),
    status: res ? (res.Ok ? 'completed' : 'failed') : (j.progress?.stage ? 'running' : 'queued'),
    progress: total > 0 ? Math.floor((done / total) * 100) : 0,
    bytes_written: done || null,
    bytes_total: total || null,
    stage: j.progress?.stage || '',
    error: res && !res.Ok ? (typeof res.Err === 'string' ? res.Err : JSON.stringify(res.Err)) : undefined,
  };
}

// Map a queue item to the per-job REST endpoint that returns its `.log`.
// Returns null when the underlying job hasn't been created yet (item still
// sitting in the queue), so the dropdown can render an explanatory placeholder
// instead of hammering a 404.
function logUrlForItem(item) {
  if (item.type === 'download') return `/downloader/${item.id}`;
  if (item.type === 'upload') return `/convert/ftp/upload/${item.id}`;
  if (item.type === 'install') return `/convert/install/${item.id}`;
  // convert + extract use a separate jobs map keyed by job_id, which only
  // exists once the queue worker has picked the item up.
  if (!item.job_id) return null;
  if (item.type === 'convert') return `/convert/convert/${item.job_id}`;
  if (item.type === 'extract') return `/convert/extract/${item.job_id}`;
  return null;
}

function fmtBytes(b) {
  if (b == null || isNaN(b)) return '';
  const n = Number(b);
  if (n < 1024) return `${n} B`;
  const kb = n / 1024;
  if (kb < 1024) return `${kb.toFixed(1)} KB`;
  const mb = kb / 1024;
  if (mb < 1024) return `${mb.toFixed(mb >= 100 ? 0 : mb >= 10 ? 1 : 2)} MB`;
  return `${(mb / 1024).toFixed(2)} GB`;
}

const STATUS_META = {
  queued: { color: 'var(--magenta)', label: 'Queued' },
  starting: { color: 'var(--blue)', label: 'Starting' },
  staging: { color: 'var(--blue)', label: 'Staging' },
  running: { color: 'var(--blue)', label: 'Running' },
  pushing: { color: 'var(--blue)', label: 'Pushing' },
  sending: { color: 'var(--blue)', label: 'Sending' },
  installing: { color: 'var(--blue)', label: 'Installing' },
  unpacking: { color: 'var(--blue)', label: 'Unpacking' },
  completed: { color: 'var(--green)', label: 'Completed' },
  failed: { color: 'var(--red)', label: 'Failed' },
  push_failed: { color: 'var(--amber, #ffb86b)', label: 'Push failed' },
  cancelled: { color: '#7f8c8d', label: 'Cancelled' },
};

function fmtMB(b) {
  if (!b && b !== 0) return '';
  return fmtBytes(b);
}

function itemTitle(item) {
  return (
    item.source_name ||
    item.archive ||
    item.pkg_name ||
    item.file_name ||
    item.filename ||
    item.url ||
    // A carried game and a save copy are named by what they are about, not
    // by the file they came from.
    (['ps4-game', 'save'].includes(item.type) && item.title) ||
    item.id
  );
}

function itemSubtitle(item) {
  if (item.type === 'download') {
    if (item.bytes_total) {
      return `${fmtMB(item.bytes_downloaded || 0)} / ${fmtMB(item.bytes_total)}`;
    }
    return item.dest_path || '';
  }
  if (item.type === 'console') return [item.ip, item.stage].filter(Boolean).join(' · ');
  if (item.type === 'convert') return `${item.mode || ''}${item.output_name ? ` → ${item.output_name}` : ''}`;
  if (item.type === 'extract') return `${item.archive_type || ''}${item.dest ? ` → ${item.dest}` : ''}`;
  if (item.type === 'upload') {
    // Transfer items (dual-pane drag & drop) carry a direction and an operation.
    const dest = item.dest_kind === 'local' ? `Server ${item.dest_path || ''}` : `${item.ip || ''}${item.dest_path ? ` → ${item.dest_path}` : ''}`;
    if (!item.batch_id) return dest;
    const from = item.source_kind === 'ps5-ftp' ? item.source_ip : item.source_kind === 'local' ? 'Server' : 'Remote';
    return `${item.op === 'move' ? 'Move' : 'Copy'} · ${from} → ${dest}`;
  }
  if (item.type === 'ps4-game') {
    const r = item.request || {};
    return [r.from_ip && `from ${r.from_ip}`, r.ip && `to ${r.ip}:${r.folder || ''}`,
      r.install && 'installs it', r.uninstall_after && 'then uninstalls on the PS4',
      item.stage].filter(Boolean).join(' · ');
  }
  if (item.type === 'save') {
    return [item.request?.ip && `on ${item.request.ip}`, item.stage].filter(Boolean).join(' · ');
  }
  if (item.type === 'install') {
    // For install items the title slot already shows the pkg name, so the
    // subtitle gives the target PS5 + the live install_status hint when the
    // payload has streamed one (`playable`, `transferring`, etc.).
    const parts = [];
    if (item.ip) parts.push(item.ip);
    if (item.install_status) parts.push(`status: ${item.install_status}`);
    if (item.staged_path) parts.push(item.staged_path);
    return parts.join(' · ');
  }
  return '';
}

function QueueItem({ item, queuePaused, onRemove, onRetry, onMove, onStart, onPause, onResume, onPassword }) {
  const meta = TYPE_META[item.type] || { icon: '📋', label: item.type };
  const statusMeta = STATUS_META[item.status] || { color: 'var(--muted)', label: item.status };
  const progress = Math.max(0, Math.min(100, Number(item.progress || 0)));
  const isActive = ['running', 'starting', 'staging', 'pushing', 'sending', 'installing', 'unpacking'].includes(item.status);
  const isDone = ['completed', 'failed', 'cancelled', 'push_failed'].includes(item.status);
  const isQueued = item.status === 'queued';
  // Forge owns its queue on the console: we can watch it and cancel it.
  const isConsole = item.type === 'console';
  // A carried game and a save copy run themselves, in the order they were
  // asked for: there is nothing to reorder, and a retry would be the same
  // button that started them, on the screen they came from.
  const watchOnly = isConsole || ['ps4-game', 'save'].includes(item.type);
  const canMove = isQueued && !watchOnly;
  // Retry is offered on EVERY terminal status (failed / cancelled /
  // push_failed / completed), not just failures. The user asked for
  // "moznost retry pri kazdom jobe" — completed gets it too so they can
  // re-run a finished conversion or re-upload an artefact without
  // re-queuing from scratch (executeConvertJob overwrites the existing
  // output, uploadFileResilient overwrites the destination file).
  const canRetry = !watchOnly && ['failed', 'cancelled', 'push_failed', 'completed'].includes(item.status);
  const needsPassword = item.type === 'extract' && item.status === 'failed' && !!item.needs_password;

  // ── Log dropdown state ─────────────────────────────────────────────────
  // The log lives on a separate per-job endpoint (`logUrlForItem`). We only
  // poll while the dropdown is expanded so we don't pull tens of KB per
  // second on the queue list view that's already polling /queue/all.
  const [logOpen, setLogOpen] = useState(false);
  const [logText, setLogText] = useState('');
  const [logErr, setLogErr] = useState(null);
  const logRef = useRef(null);
  // Stick to the newest line only while the reader is already down there.
  const logAtBottom = useRef(true);
  const logUrl = logUrlForItem(item);
  const hasLogEndpoint = !!logUrl;

  useEffect(() => {
    if (!logOpen) return;
    let cancelled = false;
    const tick = async () => {
      if (!logUrl) { setLogText(''); setLogErr('Log will appear once this task starts running.'); return; }
      try {
        const j = await api.get(logUrl);
        if (cancelled) return;
        setLogText(j.log || '');
        setLogErr(null);
      } catch (e) {
        if (!cancelled) setLogErr(e.message);
      }
    };
    tick();
    // While the job is active we want a snappy refresh; once it's done the
    // log is final so we can back off (still poll once a few seconds in case
    // mkpfs flushed a tail line after completion).
    const intervalMs = isActive ? 1500 : 5000;
    const h = setInterval(tick, intervalMs);
    return () => { cancelled = true; clearInterval(h); };
  }, [logOpen, logUrl, isActive]);

  useEffect(() => { logAtBottom.current = true; }, [logOpen]);

  // Follow the newest line, but never yank the pane while someone is reading
  // further up - and on a phone a forced scrollTop during a touch cancels the
  // page's own scrolling, which made the whole Tasks tab feel stuck.
  useEffect(() => {
    const el = logRef.current;
    if (logOpen && el && logAtBottom.current) el.scrollTop = el.scrollHeight;
  }, [logText, logOpen]);

  const onLogScroll = () => {
    const el = logRef.current;
    if (el) logAtBottom.current = el.scrollHeight - el.scrollTop - el.clientHeight < 40;
  };

  // We expose Start / Pause / Resume per-task even though the actual work
  // happens in a per-type worker. From the user's point of view:
  //   - Start (queued item): kick the worker so this one begins.
  //   - Pause (running or queued): freeze processing of this queue type.
  //   - Resume (queue type paused): unfreeze.
  //   - Stop: cancel-and-remove this item.
  const showStart = isQueued && queuePaused && !isConsole;
  const showResume = queuePaused && (isActive || isQueued) && !isConsole;
  const showPause = !queuePaused && !item.auto_start && (isActive || isQueued) && !isConsole;

  // Effective per-task label: a queued item under a paused queue is also "paused".
  const effectiveLabel = (isQueued || isActive) && queuePaused ? 'Paused' : statusMeta.label;
  const effectiveColor = (isQueued || isActive) && queuePaused ? '#7f8c8d' : statusMeta.color;

  // For silent jobs (notably mkpfs unpack) the % is synthesised from io
  // counters by the backend. We surface the live byte counts next to the
  // progress label so the user gets a real "is this thing alive?" signal
  // even when the percentage moves slowly.
  //
  // Convert/unpack jobs can be in one of these phases:
  //   - smb-staging: smbclient downloading source → show bytes_written / bytes_total
  //   - scanning:    mkpfs reading the .ffpfsc    → show bytes_read    / bytes_total
  //   - extracting:  mkpfs writing files          → show bytes_written / bytes_total
  //   - verifying:   mkpfs reading the image it wrote, silently → no percentage
  // The frontend treats them uniformly: pick the most-relevant byte counter
  // for the current phase and surface phase as a coloured tag.
  const isUnpack = item.type === 'convert' && item.mode === 'unpack';
  const phase = item.phase || item.unpack_phase || null;
  const liveBytes = (
    phase === 'smb-staging' && item.bytes_written != null ? item.bytes_written
    : isUnpack && phase === 'scanning' && item.bytes_read != null ? item.bytes_read
    : item.bytes_written != null && item.bytes_written > 0 ? item.bytes_written
    : isUnpack && item.bytes_read != null ? item.bytes_read
    : item.bytes_downloaded != null ? item.bytes_downloaded
    : item.bytes_sent != null ? item.bytes_sent
    : null
  );
  const liveBytesTotal = (
    item.bytes_total != null && item.bytes_total > 0 ? item.bytes_total
    : item.size != null ? item.size
    : null
  );
  const phaseLabel =
      phase === 'smb-staging' ? 'smb staging'
    : phase === 'scanning'    ? 'scanning'
    : phase === 'extracting'  ? 'extracting'
    : phase === 'verifying'   ? 'verifying the image'
    : null;
  const bytesLabel = (liveBytes != null && liveBytes > 0)
    ? (liveBytesTotal
        ? `${fmtBytes(liveBytes)} / ${fmtBytes(liveBytesTotal)}`
        : fmtBytes(liveBytes))
    : '';

  // Show an indeterminate animation when the task is clearly active but
  // we don't yet have a useful percentage (first few seconds before the
  // poller has a sample).
  const indeterminate = isActive && (phase === 'verifying' || (progress < 1 && liveBytes != null && liveBytes > 0));

  return (
    <div className="queue-item" style={{
      background: 'var(--panel2)',
      borderRadius: 10,
      padding: 'var(--space-sm) var(--space-md)',
      marginBottom: 'var(--space-xs)',
      borderLeft: `3px solid ${effectiveColor}`,
    }}>
      <div style={{ display: 'flex', alignItems: 'center', gap: 'var(--space-sm)' }}>
        <span style={{ fontSize: '1.25rem' }} title={meta.label}>{meta.icon}</span>

        {/* A task that stopped at a protected archive: a click on it asks
            for the password. */}
        <div
          style={{ flex: 1, minWidth: 0, cursor: needsPassword ? 'pointer' : undefined }}
          onClick={needsPassword ? () => onPassword(item) : undefined}
          title={needsPassword ? 'Select to enter the archive password' : undefined}
        >
          <div className="text-sm truncate" style={{ fontWeight: 500 }} title={itemTitle(item)}>
            {itemTitle(item)}
          </div>
          <div className="text-xs text-muted truncate">
            <span style={{ color: effectiveColor, fontWeight: 500 }}>{effectiveLabel}</span>
            {itemSubtitle(item) && <> · {itemSubtitle(item)}</>}
            {item.error && <span style={{ color: 'var(--red)' }}> · {item.error}</span>}
          </div>
        </div>

        <div style={{ display: 'flex', gap: 4, alignItems: 'center', flexShrink: 0 }}>
          {canMove && (
            <>
              <button className="btn btn-ghost btn-sm" onClick={() => onMove(item.type, item.id, 'up')} title="Move up">↑</button>
              <button className="btn btn-ghost btn-sm" onClick={() => onMove(item.type, item.id, 'down')} title="Move down">↓</button>
            </>
          )}
          {showStart && (
            <button className="btn btn-success btn-sm" onClick={() => onStart(item.type, item.id)} title="Start this task">▶</button>
          )}
          {showResume && !showStart && (
            <button className="btn btn-success btn-sm" onClick={() => onResume(item.type)} title={`Resume ${meta.label.toLowerCase()} queue`}>▶</button>
          )}
          {showPause && (
            <button className="btn btn-secondary btn-sm" onClick={() => onPause(item.type)} title={`Pause ${meta.label.toLowerCase()} queue`}>⏸</button>
          )}
          {needsPassword && (
            <button className="btn btn-primary btn-sm" onClick={() => onPassword(item)} title="Enter the archive password and extract again">🔑</button>
          )}
          {canRetry && (
            <button className="btn btn-secondary btn-sm" onClick={() => onRetry(item.type, item.id)} title="Retry">↻</button>
          )}
          {!isConsole && (
            <button
              className={`btn btn-sm ${logOpen ? 'btn-primary' : 'btn-ghost'}`}
              onClick={() => setLogOpen(v => !v)}
              title={logOpen ? 'Hide log' : 'Show log'}
              aria-expanded={logOpen}
            >
              📜
            </button>
          )}
          <button
            className="btn btn-ghost btn-sm"
            onClick={() => onRemove(item.type, item.id, isActive)}
            title={isActive ? 'Cancel & remove' : 'Remove'}
            style={{ color: isActive ? 'var(--red)' : undefined }}
          >
            ✕
          </button>
        </div>
      </div>

      <div style={{ marginTop: 6 }}>
        <div style={{
          height: 6,
          background: 'var(--panel)',
          borderRadius: 3,
          overflow: 'hidden',
          position: 'relative',
        }}>
          {indeterminate ? (
            <div className="queue-bar-indeterminate" style={{
              height: '100%',
              background: effectiveColor,
              borderRadius: 3,
            }} />
          ) : (
            <div style={{
              width: isDone && progress === 0 ? '100%' : `${progress}%`,
              height: '100%',
              background: isDone && item.status === 'failed' ? 'var(--red)'
                : isDone && item.status === 'cancelled' ? '#7f8c8d'
                : effectiveColor,
              transition: 'width 0.3s ease',
            }} />
          )}
        </div>
        <div className="text-xs text-muted" style={{ marginTop: 2, display: 'flex', justifyContent: 'space-between', gap: 'var(--space-sm)' }}>
          <span>
            {indeterminate ? 'working…' : `${progress}%`}
            {phaseLabel && <> · <span style={{ color: 'var(--blue)' }}>{phaseLabel}</span></>}
            {bytesLabel && ` · ${bytesLabel}`}
          </span>
          {item.added_at && <span>added {new Date(item.added_at).toLocaleTimeString()}</span>}
        </div>
      </div>

      {logOpen && (
        <div style={{ marginTop: 'var(--space-xs)' }}>
          <pre
            ref={logRef}
            className="queue-log"
            onScroll={onLogScroll}
            style={{
              // On a short screen a 260px log swallows most of the page.
              maxHeight: 'min(260px, 40vh)',
              overflow: 'auto',
              margin: 0,
              padding: 'var(--space-xs) var(--space-sm)',
              background: 'var(--panel)',
              border: '1px solid var(--border)',
              borderRadius: 6,
              fontSize: '0.72rem',
              lineHeight: 1.35,
              whiteSpace: 'pre-wrap',
              wordBreak: 'break-word',
              color: 'var(--text-muted)',
            }}
          >
            {logErr && !logText
              ? <span style={{ color: 'var(--muted)' }}>{logErr}</span>
              : (logText || (hasLogEndpoint ? 'Waiting for output…' : 'Log will appear once this task starts running.'))}
          </pre>
        </div>
      )}
    </div>
  );
}

export default function Queue() {
  const [data, setData] = useState(null);
  const [downloads, setDownloads] = useState([]);
  const [downloaderPaused, setDownloaderPaused] = useState(true);
  const [consoleIps, setConsoleIps] = useState([]);
  const [consoleJobs, setConsoleJobs] = useState([]);
  const [loading, setLoading] = useState(true);
  const [filter, setFilter] = useState('all');
  const [statusFilter, setStatusFilter] = useState('all');
  const [query, setQuery] = useState('');

  const fetchQueue = useCallback(async () => {
    try {
      const [queueData, downloadData, dlQueue] = await Promise.all([
        api.get('/convert/queue/all'),
        api.get('/downloader'),
        api.get('/downloader/queue'),
      ]);

      const downloadItems = Array.isArray(downloadData)
        ? downloadData.map(job => ({
            ...job,
            type: 'download',
            id: job.id,
            file_name: job.filename,
            source_name: job.filename || job.url,
          }))
        : [];

      setData(queueData);
      setDownloads(downloadItems);
      setDownloaderPaused(!!dlQueue.paused);
    } catch (err) {
      console.error('Failed to fetch queue:', err);
    } finally {
      setLoading(false);
    }
  }, []);

  // Jobs converting on the console itself (PS5 Dump Forge). A GET never
  // starts the payload - it answers 409 while Forge is not running, which
  // apiSafe swallows - so this poll costs nothing on an idle console.
  useEffect(() => {
    apiSafe.get('/profiles').then(ps => setConsoleIps(
      (ps || []).filter(p => String(p.console_type || 'ps5').toLowerCase() !== 'ps4').map(p => p.ip_address),
    ));
  }, []);
  const fetchConsoleJobs = useCallback(async () => {
    if (consoleIps.length === 0) return;
    const lists = await Promise.all(consoleIps.map(async (ip) => {
      const d = await apiSafe.get(`/forge/${ip}/api/jobs`);
      return (d?.jobs || []).map(j => consoleJobItem(ip, j));
    }));
    setConsoleJobs(lists.flat());
  }, [consoleIps]);
  useVisiblePolling(fetchConsoleJobs, 5000, [consoleIps]);

  // 2 s while the Tasks tab is visible (was a fixed 1.5 s setInterval that
  // kept running even when the user was on another tab). The visibility
  // hook also fires immediately on tab-resume so the bar isn't stale.
  useVisiblePolling(fetchQueue, 2000);

  const extractItems = (data?.extract?.items || []).map(i => ({ ...i, type: 'extract' }));
  const convertItems = (data?.convert?.items || []).map(i => ({ ...i, type: 'convert' }));
  const uploadItems = (data?.upload?.items || []).map(i => ({ ...i, type: 'upload' }));
  const installItems = (data?.install?.items || []).map(i => ({ ...i, type: 'install' }));
  // Games carried between consoles and save copies run themselves - they are
  // here to be watched, like the console's own jobs, not paused or reordered.
  const gameItems = (data?.['ps4-game']?.items || []).map(i => ({ ...i, type: 'ps4-game' }));
  const saveItems = (data?.save?.items || []).map(i => ({ ...i, type: 'save' }));

  // Pause state per queue type. The UI uses these to render the correct per-task
  // start/pause/resume button on each item. There is no global pause anymore.
  //
  // Backend shape (see /api/convert/queue/all):
  //   { extract: { paused, items }, convert: { paused, items }, upload: { paused, items }, all: [...] }
  // The previous code read `data.paused.<type>` — `data.paused` doesn't
  // exist, so every queue evaluated to `paused: false` even when the
  // backend was paused. That hid the Resume buttons and left Pause as the
  // only visible action — clicking it pinged /pause on an already-paused
  // queue, leaving the user no escape. Reading from the right path
  // restores the per-queue Start/Pause/Resume rotation.
  const pausedByType = useMemo(() => ({
    download: !!downloaderPaused,
    extract: !!data?.extract?.paused,
    convert: !!data?.convert?.paused,
    upload: !!data?.upload?.paused,
    install: !!data?.install?.paused,
    console: false,
    'ps4-game': false,
    save: false,
  }), [data, downloaderPaused]);

  // The upload queue is mounted under /ftp/upload/... not /upload/..., so
  // map types to their actual REST path. Everything else uses the type id
  // directly.
  const apiPathForType = (type) => (type === 'upload' ? 'ftp/upload' : type);

  // Build the canonical queue-control path for a given type.
  // download has its own top-level routes; everything else lives under /convert/<type>/queue.
  const queuePath = (type, suffix = '') => (
    type === 'download'
      ? `/downloader/queue${suffix}`
      : `/convert/${apiPathForType(type)}/queue${suffix}`
  );

  const handlePauseType = async (type) => {
    await apiSafe.post(queuePath(type, '/pause'));
    fetchQueue();
  };

  const handleResumeType = async (type) => {
    await apiSafe.post(queuePath(type, '/resume'));
    fetchQueue();
  };

  const handleClearFinished = async () => {
    await Promise.all([
      apiSafe.post('/convert/queue/clear-finished'),
      apiSafe.post('/downloader/queue/clear-finished'),
    ]);
    fetchQueue();
  };

  const handleRemove = async (type, id, isActive) => {
    if (isActive && !window.confirm('Cancel this running task?')) return;
    if (type === 'console') {
      const at = id.lastIndexOf(':');
      const jobId = id.slice(at + 1);
      await apiSafe.post(`/forge/${id.slice(0, at)}/api/cancel_job`, { id: /^\d+$/.test(jobId) ? Number(jobId) : jobId });
      fetchConsoleJobs();
      return;
    }
    await apiSafe.del(
      type === 'download'
        ? `/downloader/${id}`
        : `/convert/${apiPathForType(type)}/queue/${id}`,
    );
    fetchQueue();
  };

  const handleRetry = async (type, id) => {
    if (type === 'download') {
      await apiSafe.post(`/downloader/${id}/retry`);
    } else {
      await apiSafe.post(`/convert/${apiPathForType(type)}/queue/${id}/retry`);
    }
    fetchQueue();
  };

  // Extract task waiting for its archive's password (see PasswordModal).
  const [passwordItem, setPasswordItem] = useState(null);
  const submitPassword = async (password) => {
    const item = passwordItem;
    setPasswordItem(null);
    await apiSafe.post(`/convert/extract/queue/${item.id}/password`, { password });
    fetchQueue();
  };

  const handleMove = async (type, id, direction) => {
    if (type !== 'download') {
      await apiSafe.post(`/convert/${apiPathForType(type)}/queue/${id}/move`, { direction });
    }
    fetchQueue();
  };

  // Start a single queued task = move it to the head and unpause its queue
  // type. The worker then picks it first.
  const handleStartItem = async (type, id) => {
    if (type !== 'download') {
      await apiSafe.post(`/convert/${apiPathForType(type)}/queue/${id}/move`, { direction: 'top' });
    }
    await handleResumeType(type);
  };

  if (loading) return <div className="comp-card"><div className="comp-card-body">Loading...</div></div>;

  const allItems = [
    ...extractItems,
    ...convertItems,
    ...uploadItems,
    ...installItems,
    ...gameItems,
    ...saveItems,
    ...downloads,
    ...consoleJobs,
  ].sort((a, b) => {
    const statusOrder = { running: 0, starting: 0, staging: 0, pushing: 0, sending: 0, installing: 0, unpacking: 0, queued: 1, completed: 2, failed: 3, push_failed: 3, cancelled: 4 };
    const aOrder = statusOrder[a.status] ?? 5;
    const bOrder = statusOrder[b.status] ?? 5;
    if (aOrder !== bOrder) return aOrder - bOrder;
    return new Date(b.added_at || b.started_at || 0) - new Date(a.added_at || a.started_at || 0);
  });

  const activeCount = (arr) => arr.filter(i => ['queued', 'running', 'starting', 'staging', 'pushing', 'sending', 'installing', 'unpacking'].includes(i.status)).length;

  const counts = {
    all: allItems.length,
    download: activeCount(downloads),
    extract: activeCount(extractItems),
    convert: activeCount(convertItems),
    upload: activeCount(uploadItems),
    install: activeCount(installItems),
    console: activeCount(consoleJobs),
    'ps4-game': activeCount(gameItems),
    save: activeCount(saveItems),
  };

  const totalActive = counts.download + counts.extract + counts.convert + counts.upload
    + counts.install + counts.console + counts['ps4-game'] + counts.save;

  const byType = filter === 'all' ? allItems
    : filter === 'download' ? downloads
    : filter === 'extract' ? extractItems
    : filter === 'convert' ? convertItems
    : filter === 'install' ? installItems
    : filter === 'console' ? consoleJobs
    : filter === 'ps4-game' ? gameItems
    : filter === 'save' ? saveItems
    : uploadItems;
  const activeStatuses = ['queued', 'running', 'starting', 'staging', 'pushing', 'sending', 'installing', 'unpacking'];
  const filtered = byType.filter(item => {
    const failed = ['failed', 'push_failed'].includes(item.status);
    const active = activeStatuses.includes(item.status);
    const statusMatches = statusFilter === 'all' || (statusFilter === 'active' && active)
      || (statusFilter === 'failed' && failed) || (statusFilter === 'finished' && !active && !failed);
    const textMatches = !query.trim() || `${itemTitle(item)} ${item.status} ${item.type}`.toLowerCase().includes(query.trim().toLowerCase());
    return statusMatches && textMatches;
  });

  const anyPaused = pausedByType.download || pausedByType.extract || pausedByType.convert || pausedByType.upload || pausedByType.install;

  return (
    <div className="comp-card">
      <div className="comp-card-header" style={{ flexWrap: 'wrap', gap: 'var(--space-sm)' }}>
        <div style={{ display: 'flex', alignItems: 'center', gap: 'var(--space-sm)' }}>
          <span className="comp-card-title">📋 Tasks</span>
          {totalActive > 0 && (
            <span className="badge" style={{ background: anyPaused ? '#7f8c8d' : 'var(--blue)' }}>
              {totalActive} active
            </span>
          )}
        </div>

        <div style={{ display: 'flex', gap: 'var(--space-xs)', flexWrap: 'wrap' }}>
          <button className="btn btn-ghost btn-sm" onClick={handleClearFinished}>🗑 Clear done</button>
        </div>
      </div>

      <div className="comp-card-body">
        <div className="text-xs text-muted mb-md">
          Each task has its own ▶ Start / ⏸ Pause / ▶ Resume / ✕ Stop controls. Items added from Upload / Convert / Download / Extract sit idle until you press ▶ on them.
        </div>

        <div className="queue-type-filters">
          {[
            { key: 'all', label: `All (${counts.all})` },
            { key: 'download', label: `⬇️ Download (${counts.download})` },
            { key: 'extract', label: `📦 Extract (${counts.extract})` },
            { key: 'convert', label: `🔄 Convert (${counts.convert})` },
            { key: 'upload', label: `⬆️ Upload (${counts.upload})` },
            { key: 'install', label: `📥 Install (${counts.install})` },
            { key: 'console', label: `🎮 On console (${counts.console})` },
            { key: 'ps4-game', label: `🎮 Game (${counts['ps4-game']})` },
            { key: 'save', label: `💾 Save (${counts.save})` },
          ].map(f => (
            <button
              key={f.key}
              className={`btn btn-sm ${filter === f.key ? 'btn-primary' : 'btn-ghost'}`}
              aria-pressed={filter === f.key}
              onClick={() => setFilter(f.key)}
            >
              {f.label}
            </button>
          ))}
        </div>

        <div className="queue-list-tools">
          <input className="input" type="search" aria-label="Search tasks" placeholder="Search tasks…" value={query} onChange={e => setQuery(e.target.value)} />
          <div className="queue-status-filters" role="group" aria-label="Filter tasks by status">
            {[
              ['all', 'All status'], ['active', 'Active'], ['failed', 'Failed'], ['finished', 'Finished'],
            ].map(([key, label]) => <button key={key} className={`btn btn-sm ${statusFilter === key ? 'btn-primary' : 'btn-ghost'}`} aria-pressed={statusFilter === key} onClick={() => setStatusFilter(key)}>{label}</button>)}
          </div>
        </div>

        {filtered.length === 0 ? (
          <div className="empty-state">
            <div className="empty-state-icon">📋</div>
            <div className="empty-state-title">{allItems.length ? 'No tasks match these filters' : 'You’re all caught up'}</div>
            <div className="empty-state-text">
              {allItems.length ? 'Try another search or status filter.' : 'Tasks you add from Files, Convert or Downloads will appear here.'}
            </div>
            {allItems.length > 0 && <button className="btn btn-secondary" onClick={() => { setQuery(''); setStatusFilter('all'); setFilter('all'); }}>Clear filters</button>}
          </div>
        ) : (
          filtered.map(item => (
            <QueueItem
              key={`${item.type}-${item.id}`}
              item={item}
              queuePaused={pausedByType[item.type] && !item.auto_start}
              onRemove={handleRemove}
              onRetry={handleRetry}
              onMove={handleMove}
              onStart={handleStartItem}
              onPause={handlePauseType}
              onResume={handleResumeType}
              onPassword={setPasswordItem}
            />
          ))
        )}
      </div>
      <PasswordModal
        isOpen={!!passwordItem}
        name={passwordItem ? itemTitle(passwordItem) : ''}
        onSubmit={submitPassword}
        onClose={() => setPasswordItem(null)}
      />
    </div>
  );
}
