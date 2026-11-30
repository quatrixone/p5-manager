export const DEFAULT_KEYS = {
  ArrowUp: 'up', ArrowDown: 'down', ArrowLeft: 'left', ArrowRight: 'right',
  KeyW: 'up', KeyS: 'down', KeyA: 'left', KeyD: 'right',
  Enter: 'cross', Space: 'cross', Escape: 'circle', Backspace: 'circle',
  KeyJ: 'square', KeyI: 'triangle', KeyQ: 'l1', KeyE: 'r1',
  Digit1: 'l2', Digit3: 'r2', KeyP: 'ps', KeyO: 'options', KeyT: 'touchpad',
};

export function bindKey(keys, button, code) {
  return { ...Object.fromEntries(Object.entries(keys).filter(([key, target]) => key !== code && target !== button)), [code]: button };
}
