import test from 'node:test';
import assert from 'node:assert/strict';
import { createRunnerActions } from './runner-actions.ts';

test('cancel and journal clear present only the host-issued lease', async () => {
  const calls = [];
  const actions = createRunnerActions({
    stabilityRunCancel: async (...args) => { calls.push(['cancel', ...args]); },
    autoOcJournalClear: async (...args) => { calls.push(['clear', ...args]); },
  }, () => {});
  await actions.clear();
  await actions.cancel('old-run');
  const runnerLease = { runId: 'stability-1', generation: 7 };
  actions.observe({ runId: 'stability-1', runnerLease });
  await actions.cancel('stability-1');
  await actions.clear();
  assert.deepEqual(calls, [
    ['clear'], ['cancel', 'old-run'],
    ['cancel', 'stability-1', { runnerLease }], ['clear', { runnerLease }],
  ]);
});

test('a stale-run refusal is surfaced without concealing the error', async () => {
  const notices = [];
  const error = Error('stale-run:revoked runId=stability-1');
  const actions = createRunnerActions({
    stabilityRunCancel: async () => { throw error; },
    autoOcJournalClear: async () => { throw error; },
  }, (notice) => notices.push(notice));
  actions.observe({ runId: 'stability-1', runnerLease: { runId: 'stability-1', generation: 1 } });
  await assert.rejects(actions.cancel('stability-1'), error);
  await assert.rejects(actions.clear(), error);
  assert.equal(notices.length, 2);
  assert.ok(notices.every((notice) => /stale|recovery/i.test(notice)));
});
