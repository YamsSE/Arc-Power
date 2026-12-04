const { test } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

test('legacy removal shows preserve-and-guide and closes without retry or side effects', async () => {
  const source = fs.readFileSync(path.join(__dirname, '../../src/renderer/setup.js'), 'utf8');
  const backend = fs.readFileSync(path.join(__dirname, '../src/native_uninstall_handoff.rs'), 'utf8');
  const guidance = backend.match(/Err\("(Automatic removal is unavailable[^"\n]+)"\.into\(\)\)/)?.[1];
  assert.ok(guidance, 'the actual native refusal supplies guidance');
  const elements = new Map();
  const element = id => {
    if (!elements.has(id)) elements.set(id, { textContent: '', value: '', hidden: false, disabled: false,
      listeners: {}, addEventListener(name, fn) { this.listeners[name] = fn; } });
    return elements.get(id);
  };
  const calls = [];
  const document = { body: { dataset: {} }, getElementById: element, querySelector: () => element('titlebar'), addEventListener() {} };
  const window = { __arcSetupMode: 'uninstall', __TAURI__: { core: { invoke: async command => {
    calls.push(command);
    if (command === 'setup_state') return { version: '1' };
    if (command === 'setup_uninstall') throw guidance;
    if (command !== 'setup_close') throw new Error('unexpected side effect');
  } } } };
  vm.runInNewContext(source, { document, window, setTimeout, clearTimeout });
  for (let i = 0; i < 8; i++) await Promise.resolve();
  const copy = element('lede').textContent;
  for (const term of [/unavailable/i, /files/i, /registration/i, /profiles/i, /recordings/i, /previous attempts/i, /support/i]) assert.match(copy, term);
  assert.doesNotMatch(copy, /has been removed|successfully removed/i);
  element('primary-button').listeners.click();
  for (let i = 0; i < 8; i++) await Promise.resolve();
  assert.equal(element('error').textContent, guidance);
  assert.equal(element('primary-button').textContent, 'CLOSE');
  element('primary-button').listeners.click();
  for (let i = 0; i < 8; i++) await Promise.resolve();
  assert.deepEqual(calls, ['setup_state', 'setup_uninstall', 'setup_close']);
});
