import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createRecoveredRetestNotice, recoveredRetestMessage } from '../../src/renderer/recovered-retest.ts';
import type { RecoveredRetestStatus } from '../../src/renderer/arcpower.d.ts';
// @ts-expect-error - shared role table is plain JavaScript.
import { TAURI_ROLE_CHANNELS } from '../../src/shared/tauri-roles.js';

test('takeover without interruptedRun and interrupted recovery each read fresh status', async () => {
  let reads = 0;
  const messages: string[] = [];
  const notice = createRecoveredRetestNotice(async () => { reads++; return { state: 'stale' }; }, message => messages.push(message));
  await notice({ takeover: 'settled', settled: true });
  await notice({ recovery: 'restored', interruptedRun: { runId: 'r', deviceKey: 'd', mode: 'core' } });
  assert.equal(reads, 2);
  assert.equal(messages.length, 2);
  const app = readFileSync(new URL('../../src/renderer/app.ts', import.meta.url), 'utf8');
  assert.match(app, /void refreshRecoveredRetest\(\);/);
  assert.match(app, /onRenderProcessRestarted\?\.\(\(payload\) => \{\s*void refreshRecoveredRetest\(payload\)/);
});

test('ordinary startup reads but suppresses unsupported status; recovery notices display it', async () => {
  let reads = 0;
  const messages: string[] = [];
  const notice = createRecoveredRetestNotice(async () => {
    reads++;
    return { state: 'unavailable', reason: 'not_supported' };
  }, message => messages.push(message));
  await notice();
  assert.equal(reads, 1);
  assert.deepEqual(messages, []);
  await notice({ takeover: 'settled', settled: true });
  await notice({ recovery: 'restored', interruptedRun: { runId: 'r', deviceKey: 'd', mode: 'core' } });
  assert.equal(reads, 3);
  assert.equal(messages.length, 2);
  assert.ok(messages.every(message => message.includes('not supported yet')));
});

test('ordinary startup still shows other host statuses', async () => {
  const messages: string[] = [];
  const notice = createRecoveredRetestNotice(async () => ({ state: 'blocked', reason: 'recovery_pending' }), message => messages.push(message));
  await notice();
  assert.match(messages[0], /recovery is pending/);
});

test('all status variants render explanatory text without an action', () => {
  const statuses: RecoveredRetestStatus[] = [
    { state: 'available', offerId: 'offer', revision: 'rev' },
    ...(['recovery_pending', 'authority_unproven', 'reconciliation_required', 'device_unavailable'] as const).map(reason => ({ state: 'blocked' as const, reason })),
    ...(['no_proven_candidate', 'not_supported'] as const).map(reason => ({ state: 'unavailable' as const, reason })),
    { state: 'consumed' }, { state: 'stale' },
  ];
  for (const status of statuses) {
    const message = recoveredRetestMessage(status);
    assert.equal(typeof message, 'string');
    assert.ok(message.length > 10, JSON.stringify(status));
    assert.doesNotMatch(message, /successfully (recovered|validated)/i);
  }
  const source = readFileSync(new URL('../../src/renderer/recovered-retest.ts', import.meta.url), 'utf8');
  assert.doesNotMatch(source, /createElement\(['"]button|\.startRecoveredRetest\(/);
});

test('interrupted modal cannot offer or arm the legacy recovered retest', () => {
  const modal = readFileSync(new URL('../../src/renderer/components/auto-oc-modal.ts', import.meta.url), 'utf8');
  assert.doesNotMatch(modal, /rows\.push\(retestButton\(/);
  assert.doesNotMatch(modal, /retestTuple\s*=\s*candidate/);
});

test('recovered retest channels are limited to the main role', () => {
  const contract = JSON.parse(readFileSync(new URL('../generated/bridge-contract.json', import.meta.url), 'utf8'));
  for (const channel of ['recovered-retest-status', 'recovered-retest-start']) {
    assert.ok(contract.roleChannels.main.includes(channel));
    for (const channels of Object.values(TAURI_ROLE_CHANNELS) as string[][]) assert.ok(!channels.includes(channel));
    for (const [role, channels] of Object.entries(contract.roleChannels)) {
      if (role !== 'main') assert.ok(!(channels as string[]).includes(channel));
    }
  }
});
