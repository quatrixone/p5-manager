import test from 'node:test';
import assert from 'node:assert/strict';
import { DEFAULT_KEYS, bindKey } from './browserKeys.js';

test('rebinding replaces both the old target keys and the old owner of the new key', () => {
  assert.deepEqual(bindKey(DEFAULT_KEYS, 'circle', 'KeyW'), {
    ...Object.fromEntries(Object.entries(DEFAULT_KEYS).filter(([key, button]) => key !== 'KeyW' && button !== 'circle')),
    KeyW: 'circle',
  });
});
