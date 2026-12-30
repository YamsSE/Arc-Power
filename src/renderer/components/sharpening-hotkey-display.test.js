import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

const source = readFileSync(new URL('./sharpening.ts', import.meta.url), 'utf8');

test('Scale hotkey controls use the shared accelerator formatter and off label', () => {
  assert.match(source, /import \{ formatAccelerator, HOTKEY_OFF_LABEL, isHotkeyOff \} from '\.\.\/pure\/accelerator\.ts';/);
  assert.match(source, /text: hotkeyBusy \? 'Saving\.\.\.' : `Hotkey: \$\{formatAccelerator\(hotkey\?\.accelerator \?\? 'Alt\+F10'\)\}`/);
  assert.match(source, /class: 'btn btn-secondary recording-hotkey-none', type: 'button', text: HOTKEY_OFF_LABEL,/);
  assert.match(source, /disabled: hotkeyBusy \|\| isHotkeyOff\(hotkey\?\.accelerator \?\? 'Alt\+F10'\),/);
  assert.doesNotMatch(source, /text: 'NONE'|hotkey\?\.accelerator === 'None'/);
});

test('Scale hotkey warnings and toasts use the display form without changing stored values', () => {
  assert.match(source, /Could not register Scale shortcut \$\{formatAccelerator\(hotkey\.accelerator\)\}\./);
  assert.match(source, /`\$\{formatAccelerator\(hotkey\.accelerator\)\} starts or stops the selected window\.`/);
  assert.match(source, /Could not register \$\{formatAccelerator\(hotkey\.accelerator\)\}\./);
  // Persistence boundaries keep the raw accelerators / 'None' sentinel.
  assert.match(source, /postprocessSharpeningHotkeySet\('None'\)/);
  assert.match(source, /postprocessSharpeningHotkeySet\(next\)/);
  assert.match(source, /showRecordingHotkeyDialog\('Scale', hotkey\?\.accelerator \?\? 'Alt\+F10', \{ requireModifier: true \}\)/);
});