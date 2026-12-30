import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

const read = (name) => readFileSync(new URL(name, import.meta.url), 'utf8');
const settings = read('./settings.ts');
const overlay = read('./overlay-settings.ts');
const dialog = read('../components/recording-hotkey-dialog.ts');

test('Settings, Overlay settings, and the hotkey dialog use the one accelerator helper', () => {
  for (const source of [settings, overlay, dialog]) {
    assert.match(source, /from '.*pure\/accelerator\.ts'/);
    assert.match(source, /\bformatAccelerator\b/);
  }
  assert.doesNotMatch(settings, /const displayHotkey|CONTROL\+|text: 'NONE'/);
  assert.doesNotMatch(overlay, /displayOverlayHotkey|CTRL \+/);
});

test('Settings hotkeys show the display form in text, aria labels, off buttons, and toasts', () => {
  assert.match(settings, /text: formatAccelerator\(current\),\s*'aria-label': `\$\{row\.label\} hotkey: \$\{formatAccelerator\(current\)\}`,/);
  assert.match(settings, /class: 'btn btn-secondary recording-hotkey-none', type: 'button', text: HOTKEY_OFF_LABEL,/);
  assert.match(settings, /Works from any window\. Click a key to change it, or \$\{HOTKEY_OFF_LABEL\} to turn it off\./);
  assert.match(settings, /isHotkeyOff\(value\) \? 'Shortcut turned off\.' : `Set to \$\{formatAccelerator\(value\)\}\.`/);
});

test('Overlay shortcut inputs keep display text and aria labels in sync across saves', () => {
  assert.match(overlay, /'aria-label': `HUD overlay hotkey: \$\{formatAccelerator\(persisted\.hotkeyLetter\)\}`,\s*text: formatAccelerator\(persisted\.hotkeyLetter\),/);
  assert.match(overlay, /'aria-label': `Advanced overlay hotkey: \$\{formatAccelerator\(persisted\.advHotkeyLetter\)\}`,\s*text: formatAccelerator\(persisted\.advHotkeyLetter\),/);
  assert.match(overlay, /class: 'overlay-hotkey-none', text: HOTKEY_OFF_LABEL,/);
  assert.match(overlay, /disabled: isHotkeyOff\(persisted\.hotkeyLetter\)/);
  assert.match(overlay, /disabled: isHotkeyOff\(persisted\.advHotkeyLetter\)/);
  assert.match(overlay, /function paintOverlayHotkeyButton\([\s\S]*?input\.textContent = display;[\s\S]*?input\.setAttribute\('aria-label', `\$\{label\} hotkey: \$\{display\}`\);/);
  assert.match(overlay, /paintOverlayHotkeyButton\(input, 'HUD overlay', v\);/);
  assert.match(overlay, /paintOverlayHotkeyButton\(input, 'Advanced overlay', v\);/);
  assert.match(overlay, /isHotkeyOff\(v\) \? 'The HUD overlay shortcut is off\.' : `The overlay toggles with \$\{formatAccelerator\(v\)\}\.`/);
  assert.match(overlay, /isHotkeyOff\(v\) \? 'The advanced overlay shortcut is off\.' : `The panel toggles with \$\{formatAccelerator\(v\)\}\.`/);
  assert.match(overlay, /The \$\{formatAccelerator\(persisted\.hotkeyLetter\)\} shortcut could not be registered/);
  assert.match(overlay, /The \$\{formatAccelerator\(persisted\.advHotkeyLetter\)\} hotkey could not be registered/);
});

test('Recording hotkey dialog hints and captured values use the canonical Control naming', () => {
  assert.match(dialog, /text: current \? formatAccelerator\(current\) : 'Waiting\.\.\.'/);
  assert.match(dialog, /value\.textContent = formatAccelerator\(accelerator\);/);
  assert.match(dialog, /finish\(accelerator\);/);
  assert.match(dialog, /with Control, Alt, or Shift/);
  assert.match(dialog, /Add Control, Alt, or Shift to a letter or number/);
  assert.doesNotMatch(dialog, /\bCtrl\b/);
});
