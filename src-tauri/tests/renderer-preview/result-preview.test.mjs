import test from 'node:test';
import assert from 'node:assert/strict';
import { resultPreviewFixture, createResultPreviewBackend } from './result-preview-fixture.mjs';

test('result fixture exposes truthful states and denies every bridge channel', async () => {
  const backend = createResultPreviewBackend();
  await assert.rejects(backend.invoke('apply-settings', {}), /denied/);
  await assert.rejects(backend.invoke('unknown-channel'), /denied/);
  assert.equal(backend.attempts.length, 2);
  assert.equal(resultPreviewFixture('normal').comparison.rows.length > 0, true);
  assert.match(resultPreviewFixture('recovery').error, /unverified/i);
  assert.throws(() => resultPreviewFixture('other'), /Unknown/);
});


test('result preview uses production view and denies tuning or recovery actions', async () => {
  const { readFile } = await import('node:fs/promises');
  const source = await readFile(new URL('./result-preview-entry.mjs', import.meta.url), 'utf8');
  assert.match(source, /src\/renderer\/components\/auto-oc-apply-flyin\.ts/);
  assert.match(source, /createApplyFlyin\(/);
  assert.doesNotMatch(source, /preload\.cjs|app\.ts|ipc\.ts/);
  assert.match(source, /Fixture denies tuning writes/);
  assert.match(source, /Fixture denies recovery writes/);
});
