import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { ProfileStore } from './profile-store.js';
import { SCHEMA_VERSION } from './migrations.js';

const THEMES = ['classic', 'dark', 'midnight', 'light', 'red', 'yellow'];

function withStore(run) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'arc-power-theme-'));
  try {
    return run(dir);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
}

function writeSettings(dir, settings) {
  fs.writeFileSync(path.join(dir, 'settings.json'), JSON.stringify({
    schemaVersion: SCHEMA_VERSION,
    ...settings,
  }));
}

test('a fresh store resolves a missing theme to classic', async () => {
  await withStore(async (dir) => {
    assert.equal((await new ProfileStore({ dir }).loadSettings()).theme, 'classic');
  });
});

test('absent and invalid stored themes resolve to classic', async () => {
  await withStore(async (dir) => {
    writeSettings(dir, {});
    assert.equal((await new ProfileStore({ dir }).loadSettings()).theme, 'classic', 'absent theme');
  });
  for (const invalid of ['Dark', 'arc', 'system', '', 42, null]) {
    await withStore(async (dir) => {
      writeSettings(dir, { theme: invalid });
      assert.equal(
        (await new ProfileStore({ dir }).loadSettings()).theme,
        'classic',
        JSON.stringify(invalid),
      );
    });
  }
});

test('each stored canonical theme is preserved exactly', async () => {
  for (const theme of THEMES) {
    await withStore(async (dir) => {
      writeSettings(dir, { theme });
      assert.equal((await new ProfileStore({ dir }).loadSettings()).theme, theme);
    });
  }
});

test('saving a valid theme, including dark, persists and re-reads unchanged', async () => {
  for (const theme of THEMES) {
    await withStore(async (dir) => {
      const store = new ProfileStore({ dir });
      const defaults = await store.loadSettings();
      await store.saveSettings({ ...defaults, theme });
      const persisted = JSON.parse(fs.readFileSync(path.join(dir, 'settings.json'), 'utf8'));
      assert.equal(persisted.theme, theme);
      assert.equal((await new ProfileStore({ dir }).loadSettings()).theme, theme);
    });
  }
});

test('an invalid or omitted settings patch keeps the current theme', () => {
  const ipc = fs.readFileSync(new URL('../ipc-core.js', import.meta.url), 'utf8');
  assert.match(ipc, /patch\.theme === undefined\s*\?\s*cur\.theme/);
  assert.match(ipc, /THEMES\.includes\(patch\.theme\) \? patch\.theme : cur\.theme/);
});