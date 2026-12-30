import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

const source = readFileSync(new URL('./recording.ts', import.meta.url), 'utf8');

test('recording hotkey picker shows the shared display form in text and aria label', () => {
  assert.match(source, /import \{ formatAccelerator, HOTKEY_OFF_LABEL, isHotkeyOff \} from '\.\.\/pure\/accelerator\.ts';/);
  assert.match(source, /title: isHotkeyOff\(current\) \? `Set \$\{label\} hotkey` : `Change \$\{label\} hotkey`,/);
  assert.match(source, /'aria-label': `\$\{label\} hotkey: \$\{formatAccelerator\(current\)\}`,\s*text: formatAccelerator\(current\),/);
  assert.doesNotMatch(source, /'aria-label': `\$\{label\} hotkey\$\{|: not set'|text: current,/);
});

test('recording off buttons, note, and quick setup use the shared None label and formatter', () => {
  assert.match(source, /button\(HOTKEY_OFF_LABEL, \(\) => stagePatch\(\{ hotkeys: \{ \[key\]: '' \} as Partial<RecordingSettings\['hotkeys'\]> \}\), 'btn btn-secondary recording-hotkey-none'\),/);
  assert.match(source, /or \$\{HOTKEY_OFF_LABEL\} to turn it off/);
  assert.match(source, /quickSetupItem\('Hotkeys', `\$\{formatAccelerator\(working\.hotkeys\.toggle\)\} \/ \$\{formatAccelerator\(working\.hotkeys\.saveClip\)\} \/ \$\{formatAccelerator\(working\.hotkeys\.screenshot\)\}`\),/);
  assert.doesNotMatch(source, /button\('NONE'|working\.hotkeys\.(?:toggle|saveClip|screenshot) \|\| 'Off'|or NONE to turn it off/);
});

test('recording edits preserve stored accelerator values and the empty-string off sentinel', () => {
  assert.match(source, /stagePatch\(\{ hotkeys: \{ \[key\]: next \} as Partial<RecordingSettings\['hotkeys'\]> \}\);/);
  assert.match(source, /stagePatch\(\{ hotkeys: \{ \[key\]: '' \} as Partial<RecordingSettings\['hotkeys'\]> \}\)/);
  assert.match(source, /showRecordingHotkeyDialog\(label, current\)/);
});