import { useEffect, useRef, useState } from 'react';
import { DEFAULT_KEYS, bindKey } from '../lib/browserKeys.js';

const KEY_STORAGE = 'p5manager.browserControllerKeys';
const PAD_BUTTONS = ['cross', 'circle', 'square', 'triangle', 'l1', 'r1', 'l2', 'r2', 'share', 'options', 'l3', 'r3', 'up', 'down', 'left', 'right', 'ps', 'touchpad'];

export default function BrowserController({ sessionId, sendInput, sendTouchpadTap }) {
  const [enabled, setEnabled] = useState(false);
  const [pairingOpen, setPairingOpen] = useState(false);
  const [gamepad, setGamepad] = useState('');
  const [keys, setKeys] = useState(() => {
    try {
      const saved = JSON.parse(localStorage.getItem(KEY_STORAGE));
      if (saved && typeof saved === 'object' && !Array.isArray(saved) && Object.entries(saved).every(([code, button]) => code.length < 40 && PAD_BUTTONS.includes(button))) return saved;
    } catch (_) { /* use defaults */ }
    return DEFAULT_KEYS;
  });
  const [binding, setBinding] = useState('');
  const held = useRef(new Set());
  const padConnected = useRef(false);
  const sticks = useRef({ left: [0, 0], right: [0, 0] });
  const mouseTimer = useRef();
  const inputRef = useRef({ sendInput, sendTouchpadTap });
  inputRef.current = { sendInput, sendTouchpadTap };
  const active = enabled && !!sessionId;

  useEffect(() => {
    try { localStorage.setItem(KEY_STORAGE, JSON.stringify(keys)); } catch (_) { /* private mode */ }
  }, [keys]);

  useEffect(() => {
    if (!binding) return undefined;
    const capture = e => {
      e.preventDefault();
      e.stopPropagation();
      if (/^(Control|Alt|Meta|Shift)/.test(e.code)) return;
      setKeys(current => bindKey(current, binding, e.code));
      setBinding('');
    };
    window.addEventListener('keydown', capture, true);
    return () => window.removeEventListener('keydown', capture, true);
  }, [binding]);

  useEffect(() => {
    const detect = () => setGamepad(Array.from(navigator.getGamepads?.() || []).find(p => p?.connected && p.mapping === 'standard')?.id || '');
    const timer = setInterval(detect, 500);
    window.addEventListener('gamepadconnected', detect);
    window.addEventListener('gamepaddisconnected', detect);
    detect();
    return () => {
      clearInterval(timer);
      window.removeEventListener('gamepadconnected', detect);
      window.removeEventListener('gamepaddisconnected', detect);
    };
  }, []);

  useEffect(() => {
    if (!active) return undefined;
    const button = (name, down) => {
      if (name === 'touchpad') {
        if (down && !held.current.has(name)) inputRef.current.sendTouchpadTap();
        if (down) held.current.add(name);
        else held.current.delete(name);
        return;
      }
      if (held.current.has(name) === down) return;
      if (down) held.current.add(name);
      else held.current.delete(name);
      inputRef.current.sendInput({ button: name, action: down ? 'press' : 'release' });
    };
    const stick = (side, x, y) => {
      const value = [Math.abs(x) < 0.12 ? 0 : Math.round(x * 20) / 20, Math.abs(y) < 0.12 ? 0 : Math.round(y * 20) / 20];
      if (sticks.current[side][0] === value[0] && sticks.current[side][1] === value[1]) return;
      sticks.current[side] = value;
      inputRef.current.sendInput({ stick: side, x: value[0], y: value[1] });
    };
    const key = (e, down) => {
      if (e.target instanceof HTMLElement && e.target.closest('input, textarea, select, [contenteditable="true"]')) return;
      if (down && (e.ctrlKey || e.metaKey || e.altKey)) return;
      const name = keys[e.code];
      if (!name) return;
      e.preventDefault();
      if (!e.repeat) button(name, down);
    };
    const onDown = e => key(e, true);
    const onUp = e => key(e, false);
    const release = () => {
      for (const name of held.current) if (name !== 'touchpad') inputRef.current.sendInput({ button: name, action: 'release' });
      held.current.clear();
      for (const side of ['left', 'right']) stick(side, 0, 0);
      clearTimeout(mouseTimer.current);
    };
    const onBlur = () => release();
    const onVisibility = () => { if (document.hidden) release(); };
    window.addEventListener('keydown', onDown);
    window.addEventListener('keyup', onUp);
    window.addEventListener('blur', onBlur);
    document.addEventListener('visibilitychange', onVisibility);
    const poll = setInterval(() => {
      if (document.hidden) return;
      const pad = Array.from(navigator.getGamepads?.() || []).find(p => p?.connected && p.mapping === 'standard');
      if (!pad) {
        if (padConnected.current) release();
        padConnected.current = false;
        return;
      }
      padConnected.current = true;
      PAD_BUTTONS.forEach((name, index) => button(name, !!pad.buttons[index]?.pressed));
      stick('left', pad.axes[0] || 0, pad.axes[1] || 0);
      stick('right', pad.axes[2] || 0, pad.axes[3] || 0);
    }, 50);
    return () => {
      clearInterval(poll);
      window.removeEventListener('keydown', onDown);
      window.removeEventListener('keyup', onUp);
      window.removeEventListener('blur', onBlur);
      document.removeEventListener('visibilitychange', onVisibility);
      release();
      padConnected.current = false;
    };
  }, [active, sessionId, keys]);

  return <div className="flex-col gap-sm text-sm">
    <div className="flex items-center gap-sm flex-wrap">
      <button type="button" className="btn btn-secondary btn-sm" onClick={() => setPairingOpen(!pairingOpen)}>🎮 Pair controller</button>
      <span className="text-muted" role="status">{gamepad ? `Connected: ${gamepad}` : 'No controller detected'}</span>
    </div>
    {pairingOpen && <div className="flex-col gap-sm" style={{ padding: 12, border: '1px solid var(--border)', borderRadius: 8 }}>
      <strong>Pair with the computer running this browser</strong>
      <span>1. Hold <b>PS + Share</b> on DualShock 4, or <b>PS + Create</b> on DualSense, until the light flashes.</span>
      <span>2. Open this computer’s Bluetooth settings and connect the Wireless Controller.</span>
      <span>3. Return here and press any controller button. The connected name appears above.</span>
      <span className="text-muted">The browser cannot open the computer’s Bluetooth pairing dialog itself.</span>
    </div>}
    <label className="flex items-center gap-sm"><input type="checkbox" checked={enabled} onChange={e => setEnabled(e.target.checked)} /> Use computer controls {sessionId ? '' : '(after starting Remote Play)'}</label>
    <details>
      <summary style={{ cursor: 'pointer' }}>Customize keyboard</summary>
      <div className="flex-col gap-sm" style={{ paddingTop: 8 }}>
        {PAD_BUTTONS.map(button => <div key={button} className="flex items-center gap-sm flex-wrap">
          <span style={{ minWidth: 72, textTransform: 'uppercase' }}>{button}</span>
          <button type="button" className="btn btn-ghost btn-sm" onClick={() => setBinding(button)}>{binding === button ? 'Press a key…' : 'Bind key'}</button>
          <span className="text-muted">{Object.entries(keys).filter(([, target]) => target === button).map(([code]) => code.replace(/^Key/, '').replace(/^Digit/, '')).join(', ') || 'None'}</span>
        </div>)}
        <div className="flex gap-sm">
          {binding && <button type="button" className="btn btn-ghost btn-sm" onClick={() => setBinding('')}>Cancel</button>}
          <button type="button" className="btn btn-ghost btn-sm" onClick={() => { setBinding(''); setKeys(DEFAULT_KEYS); }}>Reset defaults</button>
        </div>
      </div>
    </details>
    {enabled && sessionId && <>
      <span className="text-muted">Keyboard bindings are shown under Customize keyboard.</span>
      <div onMouseMove={e => {
        if (!active || !e.buttons) return;
        const x = Math.max(-1, Math.min(1, e.movementX / 20));
        const y = Math.max(-1, Math.min(1, e.movementY / 20));
        sticks.current.right = [x, y];
        sendInput({ stick: 'right', x, y });
        clearTimeout(mouseTimer.current);
        mouseTimer.current = setTimeout(() => { sticks.current.right = [0, 0]; sendInput({ stick: 'right', x: 0, y: 0 }); }, 80);
      }} onMouseDown={e => e.preventDefault()} onClick={() => sendInput({ button: 'cross', action: 'tap' })} onContextMenu={e => { e.preventDefault(); sendInput({ button: 'circle', action: 'tap' }); }} style={{ padding: 12, border: '1px solid var(--border)', borderRadius: 8, userSelect: 'none' }}>
        Drag here to move the right stick. Left click = X, right click = ○.
      </div>
    </>}
  </div>;
}
