import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import {
  createRecoveredRetestFlow, createRecoveredRetestNotice, RECOVERED_RETEST_CONFIRM,
  RECOVERED_RETEST_LABEL, recoveredRetestMessage,
} from '../../src/renderer/recovered-retest.ts';
import type {
  RecoveredRetestStatus, StartRecoveredRetestResult,
} from '../../src/renderer/arcpower.d.ts';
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


function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>(done => { resolve = done; });
  return { promise, resolve };
}

test('an available offer renders exactly one action and a duplicate click is inert', async () => {
  const started = deferred<StartRecoveredRetestResult>();
  let starts = 0;
  let status: RecoveredRetestStatus = { state: 'available', offerId: 'offer', revision: 'rev' };
  const notices: { message: string; action?: { label: string } }[] = [];
  const refresh = createRecoveredRetestFlow({
    read: async () => status,
    start: () => { starts++; return started.promise; },
    render: notice => notices.push(notice),
    confirm: () => true,
    schedule: () => {},
  });
  await refresh();
  assert.equal(notices.at(-1)?.action?.label, RECOVERED_RETEST_LABEL);
  const action = notices.at(-1)!.action as unknown as { run: () => Promise<void> };
  const first = action.run();
  const second = action.run();
  // The claim is taken before the confirmation await, so the second click is
  // already inert even before the first start reaches the bridge.
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(starts, 1, 'a duplicate click never starts twice');
  status = { state: 'in_progress', phase: 'running' };
  started.resolve({ outcome: 'started' });
  await Promise.all([first, second]);
  assert.equal(notices.at(-1)?.action, undefined, 'a running phase offers no action');
  assert.match(notices.at(-1)?.message ?? '', /running/);
});

test('a superseded offer is never submitted and stale replies are ignored', async () => {
  let status: RecoveredRetestStatus = { state: 'available', offerId: 'one', revision: 'r1' };
  let starts = 0;
  const notices: { message: string; action?: { run: () => Promise<void> } }[] = [];
  const refresh = createRecoveredRetestFlow({
    read: async () => status,
    start: async () => { starts++; return { outcome: 'rejected', status: { state: 'stale' } }; },
    render: notice => notices.push(notice),
    confirm: () => true,
    schedule: () => {},
  });
  await refresh();
  const stale = notices.at(-1)!.action!;
  status = { state: 'available', offerId: 'two', revision: 'r2' };
  await refresh();
  await stale.run();
  assert.equal(starts, 0, 'the old offer is inert after a newer status');

  // Two overlapping reads: the slow first answer must not replace the second.
  const first = deferred<RecoveredRetestStatus>();
  const second = deferred<RecoveredRetestStatus>();
  const replies = [first.promise, second.promise];
  let index = 0;
  const ordered: string[] = [];
  const racing = createRecoveredRetestFlow({
    read: () => replies[index++],
    start: async () => ({ outcome: 'rejected', status: { state: 'stale' } }),
    render: notice => ordered.push(notice.message),
    schedule: () => {},
  });
  const slow = racing();
  const fast = racing();
  second.resolve({ state: 'stale' });
  await fast;
  first.resolve({ state: 'available', offerId: 'late', revision: 'late' });
  await slow;
  assert.equal(ordered.length, 1, 'only the newest reply renders');
  assert.match(ordered[0], /out of date/);
});

test('blocked, unavailable, consumed and settled states never offer an action', async () => {
  const statuses: RecoveredRetestStatus[] = [
    { state: 'blocked', reason: 'recovery_pending' },
    { state: 'blocked', reason: 'gate_candidateEligible_unproven' },
    { state: 'unavailable', reason: 'no_proven_candidate' },
    { state: 'consumed' }, { state: 'stale' }, { state: 'committed' },
    { state: 'in_progress', phase: 'applying' },
    { state: 'recovery_blocked', reason: 'restore_verified_pending_clear' },
  ];
  for (const status of statuses) {
    const notices: { message: string; action?: unknown }[] = [];
    const refresh = createRecoveredRetestFlow({
      read: async () => status,
      start: async () => ({ outcome: 'rejected', status }),
      render: notice => notices.push(notice),
      schedule: () => {},
    });
    await refresh();
    assert.equal(notices.at(-1)?.action, undefined, JSON.stringify(status));
    assert.ok((notices.at(-1)?.message ?? '').length > 10, JSON.stringify(status));
  }
});

test('the confirmation describes an unverified historical candidate and both outcomes', async () => {
  assert.match(RECOVERED_RETEST_CONFIRM, /UNVERIFIED HISTORICAL/);
  assert.match(RECOVERED_RETEST_CONFIRM, /passes[\s\S]*kept/);
  assert.match(RECOVERED_RETEST_CONFIRM, /restore the settings captured just before/);
  assert.doesNotMatch(RECOVERED_RETEST_CONFIRM, /successfully (recovered|validated)|is verified/i);
  let starts = 0;
  const notices: { message: string }[] = [];
  const refresh = createRecoveredRetestFlow({
    read: async () => ({ state: 'available', offerId: 'offer', revision: 'rev' }),
    start: async () => { starts++; return { outcome: 'started' }; },
    render: notice => notices.push(notice),
    confirm: () => false,
    schedule: () => {},
  });
  await refresh();
  const action = notices.at(-1) as unknown as { action: { run: () => Promise<void> } };
  await action.action.run();
  assert.equal(starts, 0, 'a declined confirmation starts nothing');
});
