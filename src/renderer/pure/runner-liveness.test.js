import test from 'node:test';
import assert from 'node:assert/strict';
import { createRunnerLiveness } from './runner-liveness.ts';

const lease = { runId: 'run-1', generation: 4 };
const challenge = { challengeId: 'challenge-1', ...lease, issuedAtMs: 1000, deadlineMs: 2000 };
const status = { runId: lease.runId, runnerLease: lease, livenessChallenge: challenge };

test('owned runner answers a challenge immediately without claiming stability', async () => {
  const answers = [];
  const failures = [];
  const runner = createRunnerLiveness(async (ack) => { answers.push(ack); return { accepted: true }; }, (reason) => failures.push(reason), () => 1100);
  runner.beginStart();
  runner.adopt(status);
  runner.observe(status);
  await Promise.resolve();
  assert.deepEqual(answers, [{ challengeId: 'challenge-1', ...lease }]);
  assert.deepEqual(failures, []);
});

test('late and duplicate challenges are not answered; a host refusal is surfaced', async () => {
  let now = 1100;
  const answers = [];
  const failures = [];
  const runner = createRunnerLiveness(async (ack) => { answers.push(ack); return { accepted: false, reason: 'expired' }; }, (reason) => failures.push(reason), () => now);
  runner.beginStart();
  runner.adopt({ runId: lease.runId, runnerLease: lease });
  runner.observe(status);
  runner.observe(status);
  await Promise.resolve();
  assert.equal(answers.length, 1);
  assert.deepEqual(failures, ['expired']);
  now = 3000;
  runner.observe({ ...status, livenessChallenge: { ...challenge, challengeId: 'challenge-2' } });
  assert.equal(answers.length, 1);
  assert.deepEqual(failures, ['expired', 'expired']);
});

test('no challenge or an unowned challenge produces no ack; a start-race is buffered', async () => {
  const answers = [];
  const runner = createRunnerLiveness(async (ack) => { answers.push(ack); return { accepted: true }; }, () => {}, () => 1100);
  runner.observe(status);
  runner.beginStart();
  runner.observe({ runId: lease.runId, runnerLease: lease });
  assert.equal(answers.length, 0);
  runner.observe(status);
  assert.equal(answers.length, 0);
  runner.adopt({ runId: 'other-run', runnerLease: { runId: 'other-run', generation: 4 } });
  assert.equal(answers.length, 0);
  runner.beginStart();
  runner.observe(status);
  runner.adopt({ runId: lease.runId, runnerLease: lease });
  await Promise.resolve();
  assert.deepEqual(answers, [{ challengeId: 'challenge-1', ...lease }]);
});

test('bridge failure is surfaced without answering again', async () => {
  const failures = [];
  let calls = 0;
  const runner = createRunnerLiveness(() => { calls++; throw Error('unavailable'); }, (reason) => failures.push(reason), () => 1100);
  runner.beginStart();
  runner.adopt({ runId: lease.runId, runnerLease: lease });
  runner.observe(status);
  runner.observe(status);
  assert.equal(calls, 1);
  assert.deepEqual(failures, ['unavailable']);
});
