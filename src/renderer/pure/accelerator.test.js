import test from 'node:test';
import assert from 'node:assert/strict';
import { HOTKEY_OFF_LABEL, formatAccelerator, isHotkeyOff } from './accelerator.ts';

test('off label and off detection share one canonical value', () => {
  assert.equal(HOTKEY_OFF_LABEL, 'None');
  for (const value of ['', '   ', 'None', 'none', null, undefined]) {
    assert.equal(isHotkeyOff(value), true, String(value));
    assert.equal(formatAccelerator(value), HOTKEY_OFF_LABEL, String(value));
  }
  assert.equal(isHotkeyOff('O'), false);
  assert.equal(isHotkeyOff('Control+O'), false);
});

test('legacy overlay single-letter shorthand displays as Control+Letter', () => {
  assert.equal(formatAccelerator('o'), 'Control+O');
  assert.equal(formatAccelerator('p'), 'Control+P');
  assert.equal(formatAccelerator('K'), 'Control+K');
});

test('stored chords keep one canonical display form everywhere', () => {
  assert.equal(formatAccelerator('Control+O'), 'Control+O');
  assert.equal(formatAccelerator('CTRL+F9'), 'Control+F9');
  assert.equal(formatAccelerator('Shift+Control+x'), 'Control+Shift+X');
  assert.equal(formatAccelerator('Shift+Alt+Control+x'), 'Control+Alt+Shift+X');
  assert.equal(formatAccelerator('Control+Shift+P'), 'Control+Shift+P');
  assert.equal(formatAccelerator('Control+Alt+Shift+F9'), 'Control+Alt+Shift+F9');
  assert.equal(formatAccelerator('Alt+F10'), 'Alt+F10');
  assert.equal(formatAccelerator('F9'), 'F9');
});
