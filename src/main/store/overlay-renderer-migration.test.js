// The overlay renderer id is persisted in settings.json. Before the overlay
// was named Arc Power Overlay it was stored as 'capframex'; an upgraded build
// must read that value as the same overlay and rewrite the canonical id without
// ever falling back to RTSS (which would show a different HUD).

import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { ProfileStore } from './profile-store.js';
import { SCHEMA_VERSION } from './migrations.js';

function withStore(run) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'arc-power-overlay-migration-'));
  try {
    return run(dir);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
}

test('a stored legacy renderer id keeps the Arc Power Overlay selected', async () => {
  await withStore(async (dir) => {
    fs.writeFileSync(path.join(dir, 'settings.json'), JSON.stringify({
      schemaVersion: SCHEMA_VERSION,
      overlayEnabled: true,
      overlayRenderer: 'capframex',
    }));
    const loaded = await new ProfileStore({ dir }).loadSettings();
    assert.equal(loaded.overlayEnabled, true, 'the enabled HUD is not dropped');
    assert.equal(loaded.overlayRenderer, 'arcpower', 'the legacy id resolves to the Arc Power Overlay');
  });
});

test('new writes persist the canonical renderer id', async () => {
  await withStore(async (dir) => {
    const store = new ProfileStore({ dir });
    const defaults = await store.loadSettings();
    await store.saveSettings({ ...defaults, overlayRenderer: 'arcpower' });
    let persisted = JSON.parse(fs.readFileSync(path.join(dir, 'settings.json'), 'utf8'));
    assert.equal(persisted.overlayRenderer, 'arcpower');

    // A stale writer that still sends the legacy id is canonicalized instead of
    // silently switching the user back to RTSS.
    await store.saveSettings({ ...(await store.loadSettings()), overlayRenderer: 'capframex' });
    persisted = JSON.parse(fs.readFileSync(path.join(dir, 'settings.json'), 'utf8'));
    assert.equal(persisted.overlayRenderer, 'arcpower');
    assert.equal((await store.loadSettings()).overlayRenderer, 'arcpower');
  });
});
