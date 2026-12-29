import test from 'node:test';
import assert from 'node:assert/strict';
import { existsSync, rmSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { buildHostEnv, createMockRoot, launchHost } from './launch.mjs';

test('mock child paths are unique, pre-created, bounded, and cannot be overridden', async () => {
  const roots = [createMockRoot(), createMockRoot()];
  try {
    const parent = { APPDATA: 'real', localappdata: 'real', TEMP: 'real', Path: 'toolchain', RID_MOCK_LOG_DIR: 'real', WEBVIEW2_USER_DATA_FOLDER: 'real' };
    const original = { ...parent };
    const environments = roots.map((root) => buildHostEnv(root, parent, { appdata: 'unsafe', ARC_POWER_TAURI_MOCK_ROOT: 'unsafe', TMP: 'unsafe' }));
    assert.deepEqual(parent, original);
    assert.notEqual(environments[0].APPDATA, environments[1].APPDATA);
    for (const [index, env] of environments.entries()) {
      assert.equal(env.ARC_POWER_TAURI_MOCK_ROOT, roots[index]);
      assert.equal(env.APPDATA, path.join(roots[index], 'Roaming'));
      assert.equal(env.LOCALAPPDATA, path.join(roots[index], 'Local'));
      assert.ok(existsSync(env.APPDATA) && existsSync(env.LOCALAPPDATA));
      assert.equal(env.TEMP, os.tmpdir());
      assert.equal(env.TMP, os.tmpdir());
      assert.equal(env.Path, 'toolchain');
      assert.equal(env.RID_MOCK_LOG_DIR, undefined);
      assert.equal(env.WEBVIEW2_USER_DATA_FOLDER, undefined);
      assert.equal(env.appdata, undefined);
      assert.equal(env.localappdata, undefined);
    }
    let childEnv;
    await assert.rejects(launchHost({ exe: 'unused', port: 9347, mockRoot: roots[0],
      extraEnv: { APPDATA: 'unsafe' }, spawnFn: (_exe, _args, options) => {
        childEnv = options.env;
        throw new Error('fake spawn');
      } }), /fake spawn/);
    assert.equal(childEnv.APPDATA, path.join(roots[0], 'Roaming'));
    assert.equal(childEnv.LOCALAPPDATA, path.join(roots[0], 'Local'));
    assert.equal(childEnv.ARC_POWER_TAURI_MOCK_ROOT, roots[0]);
    let spawned = false;
    await assert.rejects(launchHost({ exe: 'unused', port: 9347, mockRoot: path.join(roots[0], 'nested'), spawnFn: () => { spawned = true; } }));
    assert.equal(spawned, false);
  } finally {
    for (const root of roots) rmSync(root, { recursive: true, force: true });
  }
});
