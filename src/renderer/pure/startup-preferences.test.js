import test from 'node:test';
import assert from 'node:assert/strict';
import { createIpcHandlers } from '../../main/ipc-core.js';
import { launchPreferenceCheckbox, launchPreferenceState, saveLaunchPreference } from './startup-preferences.ts';

test('launch and profile startup intents stay independent through the shared registration', async () => {
  for (const order of ['launch-first', 'profile-first']) {
    let settings = { startWithWindows: false, ocOnBoot: false, activeProfileId: 'p1', activeProfileIds: {} };
    let registered = false;
    let fail = false;
    const handlers = createIpcHandlers({
      backend: {}, emit: () => {},
      store: {
        async loadSettings() { return structuredClone(settings); },
        async loadProfiles() { return [{ id: 'p1', settings: {} }]; },
        async saveSettings(next) { settings = structuredClone(next); },
      },
      startup: {
        registrationMode: 'task',
        async get() { return { valueExists: registered, registration: 'task' }; },
        async set(value) { if (fail) throw new Error('registration denied'); registered = value; },
      },
    }).handlers;
    const launch = (value) => saveLaunchPreference((patch) => handlers['profiles-settings-save'](patch), value);
    const profile = (value) => handlers['profiles-settings-save']({ ocOnBoot: value });
    const state = async () => launchPreferenceState(settings.startWithWindows, await handlers['startup-get']());

    if (order === 'launch-first') { await launch(true); await profile(true); }
    else {
      await profile(true);
      assert.equal((await state()).checked, false, 'profile-owned registration is not launch intent');
      await launch(true);
    }
    assert.equal((await state()).checked, true);
    assert.equal(registered, true);
    await launch(false);
    assert.equal(settings.ocOnBoot, true);
    assert.equal(registered, true);
    assert.equal((await state()).checked, false);
    await launch(true);
    await profile(false);
    assert.equal(settings.startWithWindows, true);
    assert.equal(registered, true);
    await launch(false);
    assert.equal(registered, false);

    fail = true;
    await assert.rejects(launch(true), /registration denied/);
    assert.equal(settings.startWithWindows, true, 'task failure can occur after persistence');
    assert.equal((await state()).status, 'unverified');
    assert.equal((await state()).checked, true);
    assert.equal(launchPreferenceState(true, null).status, 'unknown');
    assert.equal(launchPreferenceState(false, { startWithWindows: false, applyOnBoot: false }, true).status, 'profile-unverified');
  }
  // Exercise the actual checkbox factory without a browser or any system I/O.
  const oldDocument = globalThis.document;
  try {
    globalThis.document = { createElement() {
      return { dataset: {}, checked: false, disabled: false, listeners: {},
        setAttribute(name) { if (name === 'checked' || name === 'disabled') this[name] = true; },
        addEventListener(name, listener) { this.listeners[name] = listener; } };
    } };
    let changed;
    const profileOwned = launchPreferenceState(false, { startWithWindows: false, applyOnBoot: true }, true);
    const checkbox = launchPreferenceCheckbox(profileOwned.checked, true, false, (value) => { changed = value; });
    assert.equal(checkbox.checked, false);
    checkbox.checked = true;
    checkbox.listeners.change({ target: checkbox });
    assert.equal(changed, true);
    const unknown = launchPreferenceCheckbox(true, false, false, () => {});
    assert.equal(unknown.indeterminate, true);
    assert.equal(unknown.disabled, true);
  } finally { globalThis.document = oldDocument; }
});

