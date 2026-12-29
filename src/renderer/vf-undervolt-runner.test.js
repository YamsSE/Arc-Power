import test from 'node:test';
import assert from 'node:assert/strict';
import { runVfUndervolt } from './vf-undervolt-runner.ts';
import { buildVfUndervoltPlan, VF_UNDERVOLT_VALIDATION_SEC, VF_UNDERVOLT_VRAM_WINDOW_SEC, VF_UNDERVOLT_WINDOW_SEC } from './pure/vf-undervolt.ts';

const stock = Array.from({ length: 12 }, (_, i) => ({ voltageV: 0.7 + i * 0.02, freqMhz: 500 + i * 200 }));
const copy = (curve) => curve.map((point) => ({ ...point }));

function rig({ failAt = null, fatal = null, mismatchFallback = false, max = 2450, min = 2000, start = 2375, step = 5, stuckAt = null, fatalValidation = false, lateFatal = null, failFirstValidation = false, fatalCandidate = false, cancelFails = false, hangFallback = null, fatalBaseline = false, fatalValidationAt = null, lowChecksAt = null, noChecksAt = null, lowSubmitsAt = null, submitsUnknownAt = null, checksPerPoll = 10, lowChecksInValidation = false, renderFaultAt = null, renderFaultAfterPolls = 2, renderFaultInValidationRetest = false, noopAfterVram = null, tdrRecovery = null, driverFaultAt = null } = {}) {
  let time = 0, vram = start, live = copy(stock), next = 0, event = 0, eventAt = null, validations = 0, curveApplied = false, candidatePolls = 0, curveAtFailure = null, curveWritesAtFailure = null;
  let noopServed = false;
  const runs = new Map(), writes = [], saves = [], cancellations = [], cleared = [], curveWrites = [], restores = [];
  let recoveryProbes = 0;
  const api = {
    capture: async () => ({ stock: copy(stock), live: copy(live), range: { freqMinMhz: 500, freqMaxMhz: 3500 },
      baseline: { gpuFreqOffsetMhz: 0, gpuVoltOffsetV: 0, powerLimitW: 150, vramFreqOffsetGts: start },
      deviceKey: 'fake', mode: 'advanced', powerLimitW: 150, vramMhz: start,
      vram: { supported: true, current: start, range: { min, max, step } }, vramExcluded: false }),
    journal: async () => {}, clearJournal: async () => { cleared.push(true); },
    startSession: async (seconds, options) => { const id = String(++next); const validation = !!options?.validation; runs.set(id, { seconds, validation, validationIndex: validation ? ++validations : 0, start: time, polls: 0, seq: 0, armedVram: vram, armedAt: 0 }); return id; },
    pollSession: async (id) => {
      const run = runs.get(id); if (!run) return null;
      run.polls++;
      // A rung's VRAM changes BEFORE its window boundary is polled, so a fault
      // keyed only on the value would already be visible at the boundary and be
      // (correctly) treated as pre-existing. Arm per run on the value change and
      // report two polls later: the first polls inside the window.
      if (run.armedVram !== vram) { run.armedVram = vram; run.armedAt = run.polls; }
      const inWindow = run.polls >= run.armedAt + 2;
      const renderInWindow = run.polls >= run.armedAt + renderFaultAfterPolls;
      const ring = Array.from({ length: 8 }, (_, i) => ({ s: ++run.seq, l: ['h', 'm', 'l'][i % 3], f: 1000 + i * 120 }));
      const failed = failAt !== null && vram === failAt && inWindow;
      if (failed) { event = 1; eventAt ??= time; curveAtFailure ??= copy(live); curveWritesAtFailure ??= curveWrites.length; }
      const fatalNow = (fatalValidation && run.validation && run.polls >= 3) || (lateFatal?.armed && vram === 2400)
        || (fatalValidationAt !== null && run.validationIndex === fatalValidationAt && run.polls >= 3)
        || (fatalBaseline && !run.validation && run.polls >= 3)
        || (fatalCandidate === true && curveApplied);
      const candidateThermal = fatalCandidate === 'thermal' && curveApplied;
      const candidateArtifact = fatalCandidate === 'artifact' && curveApplied && ++candidatePolls >= 3;
      if (candidateArtifact) eventAt ??= time;
      const softNow = failFirstValidation && run.validationIndex === 1 && run.polls >= 3;
      const terminal = run.validation && time - run.start >= run.seconds * 1000;
      return { state: fatalNow || softNow ? 'aborted' : terminal ? 'completed' : 'running', outcome: fatalNow ? 'tdr' : softNow ? 'artifact' : terminal ? 'passed' : null,
        abortReason: fatalNow ? 'tdr' : softNow ? 'artifact-error' : null,
        // The validation coverage retest runs on a FRESH validation session
        // (validationIndex 2), so a retest-only fault is keyed to that session
        // and to a few polls into it - never to the initial validation window.
        renderFaults: renderFaultAt !== null && vram === renderFaultAt
          && (renderFaultInValidationRetest
            ? run.validation && run.validationIndex >= 2 && run.polls >= 3
            : renderInWindow)
          ? [{ kind: 'gpu-process-exited', at: time, runId: id }] : [],
        // The fake polls once per simulated second; a real memory-bound
        // submission is ~128 ms, so model ~10 submissions per poll. A healthy
        // window needs 185 checks, so a 24 s rung models ~240.
        workloadSubmits: submitsUnknownAt !== null && vram === submitsUnknownAt
          ? null
          : lowSubmitsAt !== null && vram === lowSubmitsAt ? run.polls : run.polls * 10,
        sampleCount: run.polls,
        // A low window is deliberately NONZERO and above the old 47-check
        // criterion (50): it discriminates the overlap-aware requirement.
        artifactChecks: noChecksAt !== null && vram === noChecksAt
          ? 0
          : lowChecksInValidation && run.validation
            ? run.polls * 2
            : lowChecksAt !== null && vram === lowChecksAt
              ? run.polls * 8 : run.polls * checksPerPoll,
        tdrCount: fatalNow || (failed && fatal === 'tdr') ? 1 : 0,
        artifactErrorCount: candidateArtifact || softNow || (failed && !fatal) ? 1 : 0, wheaErrorCount: failed && fatal === 'whea' ? 1 : 0,
        thresholdBreaches: 0, driverFaultCount: driverFaultAt !== null && vram === driverFaultAt && inWindow ? 1 : 0, gpuClockMhz: 1800, gpuVoltageV: null,
        tempC: candidateThermal || (failed && fatal === 'thermal') ? 100 : 60, vramTempC: 70, vramClockMhz: vram,
        workloadUniqueBytes: run.polls * 2e12, vramAllocationComplete: true, curveSamples: ring };
    },
    cancelSession: async () => { cancellations.push(time); if (cancelFails && event) throw new Error('cancel failed'); },
    applyCurve: async (curve) => {
      curveWrites.push(copy(curve)); curveApplied = true;
      // After the ladder has written a VRAM rung, the only apply is the final
      // validation. Simulate a driver no-op that leaves a DIFFERENT curve live.
      if (noopAfterVram !== null && writes.length > 0) {
        const readBack = copy(curve).map((point, index) => ({ ...point, freqMhz: point.freqMhz + (index === curve.length - 1 ? 200 : 0) }));
        live = noopAfterVram === 'normalized'
          // A re-solve outside the 50 MHz per-point adoption allowance but
          // with a LOWER top: the normalized/lower class, not divergence.
          ? copy(curve).map((point, index) => ({ ...point, freqMhz: point.freqMhz - (index === 0 ? 80 : index === curve.length - 1 ? 30 : 5) }))
          : copy(readBack);
        return { ok: true, readBackCurve: readBack, driverAdjusted: false, silentNoop: true, cleanupPending: false, deviceKey: 'fake' };
      }
      live = copy(curve);
      return { ok: true, readBackCurve: copy(curve), driverAdjusted: false, silentNoop: false, cleanupPending: false, deviceKey: 'fake' };
    },
    readCurve: async () => {
      // Once the ladder has written, the validation's first live read looks
      // stale (outside adoption), so it actually calls applyCurve - the state
      // a driver no-op is observed in.
      if (noopAfterVram !== null && writes.length > 0 && !noopServed) {
        noopServed = true;
        return copy(live).map((point, index) => ({ ...point, freqMhz: point.freqMhz + (index === live.length - 1 ? 200 : 0) }));
      }
      return copy(live);
    },
    applyVram: async (value) => { writes.push(value); if (event && hangFallback === 'apply' && value !== failAt) await new Promise(() => {}); if (value !== stuckAt) vram = value; return value; },
    readVram: async () => { if (event && hangFallback === 'read') await new Promise(() => {}); return mismatchFallback && event && vram !== failAt ? vram + 3 : vram; },
    restoreCurve: async () => { restores.push('curve'); live = copy(stock); }, restoreBaseline: async () => { restores.push('baseline'); }, verifyBaseline: async () => true,
    restoreMode: async () => {}, saveProfile: async (value) => { saves.push(value); return { saved: true, activated: true, status: 'success' }; },
    ...(tdrRecovery ? { tdrRecovery: async () => { recoveryProbes += 1; return tdrRecovery(); } } : {}),
    now: () => { time += 1000; return time; },
  };
  return { api, writes, curveWrites, saves, cancellations, cleared, restores, eventAt: () => eventAt, recoveryProbes: () => recoveryProbes,
    curveAtFailure: () => curveAtFailure, curveWritesAtFailure: () => curveWritesAtFailure };
}
const options = { isCancelled: () => false, onStatus: () => {}, sleep: async () => {}, pollMs: 100, deferApply: true };

test('VF VRAM failure falls back to the last passing rung and freshly validates', async () => {
  const { api, writes } = rig({ failAt: 2425 });
  const result = await runVfUndervolt(api, options);
  assert.ok(writes.includes(2400), JSON.stringify({ phase: result.phase, fatal: result.fatal, message: result.message, rows: result.rows.map((r) => ({ state: r.state, detail: r.detail })) }));
  assert.ok(writes.includes(2425));
  assert.equal(writes.at(-1), 2400);
  assert.equal(result.phase, 'completed');
  assert.equal(result.winnerVramMhz, 2400);
  assert.ok(result.rows.some((row) => row.kind === 'validation' && row.state === 'passed'));
});

test('VF result names unusable VRAM rungs when the native grid would move them', async () => {
  const { api } = rig({ min: 2301, max: 2601, step: 10 });
  const result = await runVfUndervolt(api, options);
  assert.equal(result.phase, 'completed', result.fatal ?? result.message);
  assert.match(result.winnerNote ?? '', /native snap changes the device-grid target/i);
});

test('VF failed first VRAM rung retains the captured baseline and reports the reason', async () => {
  const { api, writes } = rig({ failAt: 2400 });
  const result = await runVfUndervolt(api, options);
  assert.equal(result.phase, 'completed', result.fatal ?? result.message);
  assert.equal(result.winnerVramMhz, 2375);
  assert.ok(writes.includes(2375));
  assert.match(result.winnerNote ?? '', /vram.*(failed|artifact|baseline)/i);
});

test('VF profile saves the retained VRAM and curve for passing-rung and baseline fallback', async () => {
  for (const [failAt, expected] of [[2425, 2400], [2400, 2375]]) {
    const harness = rig({ failAt });
    const result = await runVfUndervolt(harness.api, { ...options, deferApply: false });
    assert.equal(result.phase, 'completed', result.fatal ?? result.message);
    assert.equal(harness.saves.length, 1);
    assert.equal(harness.saves[0].vramMhz, expected);
    assert.equal(harness.saves[0].powerLimitW, 150);
    assert.deepEqual(harness.saves[0].curve, harness.curveAtFailure());
    assert.equal(harness.curveWrites.length, harness.curveWritesAtFailure());
    assert.deepEqual(harness.restores, []);
  }
});

test('VF fatal TDR, thermal and WHEA win over VRAM fallback', async () => {
  for (const fatal of ['tdr', 'thermal', 'whea']) {
    const { api, writes } = rig({ failAt: 2425, fatal });
    const result = await runVfUndervolt(api, options);
    assert.ok(writes.includes(2425), fatal + ': ' + (result.fatal ?? result.message));
    assert.notEqual(result.phase, 'completed', fatal);
    assert.equal(result.resultReady, false, fatal);
  }
});

const safeTdrPolicy = { state: 'safe', code: null, rebootPending: false, effective: null, observed: null, reasons: [], detail: '' };
const recoveredProbe = () => ({ devicePresent: true, workerBusy: false, tdrPolicy: safeTdrPolicy, settingsReadable: true });

test('VF VRAM TDR re-validates the prior tuple and reports a capped result', async () => {
  const harness = rig({ failAt: 2425, fatal: 'tdr', tdrRecovery: recoveredProbe });
  const result = await runVfUndervolt(harness.api, options);
  assert.equal(result.phase, 'completed', result.fatal ?? result.message);
  assert.equal(result.winnerVramMhz, 2400);
  assert.equal(result.resultReady, true);
  // The failed rung is exercised exactly once (its own window): no retry.
  assert.equal(harness.writes.filter((value) => value === 2425).length, 1);
  assert.ok(!harness.writes.some((value) => value > 2425), 'no ladder continuation past the failed rung');
  const failed = result.rows.find((row) => row.kind === 'vram' && row.vramMhz === 2425);
  assert.equal(failed.state, 'failed');
  assert.ok(failed.causes.some((cause) => cause.kind === 'tdr'), 'the fatal event stays recorded as evidence');
  assert.match(failed.detail, /Fatal hardware event during VRAM 2425 MHz/);
  const retest = result.rows.find((row) => row.kind === 'validation' && /recovery/.test(row.label));
  assert.ok(retest, 'the recovery retest row exists');
  assert.equal(retest.state, 'passed');
  assert.match(result.winnerNote ?? '', /capped at the last verified 2400 MHz/);
  assert.match(result.claim, /capped at 2400 MHz/);
  assert.ok(harness.recoveryProbes() >= 1);
});

test('VF VRAM TDR waits while the recovery worker is busy, then retests', async () => {
  let calls = 0;
  const harness = rig({ failAt: 2425, fatal: 'tdr', tdrRecovery: () => (++calls < 3 ? { ...recoveredProbe(), workerBusy: true } : recoveredProbe()) });
  const result = await runVfUndervolt(harness.api, options);
  assert.equal(result.phase, 'completed', result.fatal ?? result.message);
  assert.equal(harness.recoveryProbes(), calls);
  assert.ok(calls >= 3);
});

test('VF VRAM TDR without a verified device recovery aborts with the fatal reason', async () => {
  const harness = rig({ failAt: 2425, fatal: 'tdr', tdrRecovery: () => ({ ...recoveredProbe(), devicePresent: false }) });
  const result = await runVfUndervolt(harness.api, options);
  assert.equal(result.phase, 'failed');
  assert.equal(result.resultReady, false);
  assert.match(result.fatal ?? '', /Fatal hardware event during VRAM 2425 MHz/);
  assert.match(result.fatal ?? '', /Recovery was not verified/);
  assert.equal(harness.saves.length, 0);
});

test('VF VRAM TDR with an unknown TDR policy aborts instead of retesting', async () => {
  const harness = rig({ failAt: 2425, fatal: 'tdr', tdrRecovery: () => ({ ...recoveredProbe(), tdrPolicy: null }) });
  const result = await runVfUndervolt(harness.api, options);
  assert.equal(result.phase, 'failed');
  assert.match(result.fatal ?? '', /TDR policy state is unknown/);
});

test('VF VRAM TDR recovery retest failure aborts with the fatal reason', async () => {
  const harness = rig({ failAt: 2425, fatal: 'tdr', tdrRecovery: recoveredProbe, failFirstValidation: true });
  const result = await runVfUndervolt(harness.api, options);
  assert.equal(result.phase, 'failed');
  assert.match(result.fatal ?? '', /Fatal hardware event during VRAM 2425 MHz/);
  assert.equal(harness.saves.length, 0);
});

test('VF VRAM TDR salvage keeps the window causes beside the TDR cause', async () => {
  const harness = rig({ failAt: 2425, fatal: 'tdr', driverFaultAt: 2425, tdrRecovery: recoveredProbe });
  const result = await runVfUndervolt(harness.api, options);
  assert.equal(result.phase, 'completed', result.fatal ?? result.message);
  const failed = result.rows.find((row) => row.kind === 'vram' && row.vramMhz === 2425);
  const kinds = failed.causes.map((cause) => cause.kind);
  assert.ok(kinds.includes('driver-fault'), JSON.stringify(kinds));
  assert.ok(kinds.includes('tdr'), JSON.stringify(kinds));
});

test('VF second TDR during the recovery retest names the original salvage', async () => {
  const harness = rig({ failAt: 2425, fatal: 'tdr', tdrRecovery: recoveredProbe, fatalValidationAt: 1 });
  const result = await runVfUndervolt(harness.api, options);
  assert.equal(result.phase, 'failed');
  assert.match(result.fatal ?? '', /Fatal hardware event during VRAM 2425 MHz/);
  assert.match(result.fatal ?? '', /another fatal event/i);
});

test('VF baseline TDR is fatal before any tuning candidate', async () => {
  const { api, curveWrites, writes } = rig({ fatalBaseline: true });
  const result = await runVfUndervolt(api, options);
  assert.equal(result.phase, 'failed');
  assert.match(result.fatal ?? '', /stock is not stable/i);
  assert.deepEqual(curveWrites, []);
  assert.deepEqual(writes, []);
});

test('VF validation retest TDR is fatal', async () => {
  const { api, saves } = rig({ failFirstValidation: true, fatalValidationAt: 2 });
  const result = await runVfUndervolt(api, { ...options, deferApply: false });
  assert.notEqual(result.phase, 'completed');
  assert.equal(result.resultReady, false);
  assert.equal(saves.length, 0);
});

test('VF combined validation TDR never advances to another tuple', async () => {
  const { api, writes } = rig({ max: 2460, fatalValidation: true });
  const result = await runVfUndervolt(api, options);
  assert.ok(writes.includes(2460));
  assert.notEqual(result.phase, 'completed');
  assert.equal(result.resultReady, false);
  assert.equal(result.rows.filter((row) => row.kind === 'validation' && row.label === 'Validation 60 s').length, 1);
});

test('VF candidate TDR stops before any VRAM writes or retest', async () => {
  const { api, writes } = rig({ fatalCandidate: true });
  const result = await runVfUndervolt(api, options);
  assert.notEqual(result.phase, 'completed');
  assert.equal(result.resultReady, false);
  assert.deepEqual(writes, []);
  assert.equal(result.rows.some((row) => row.kind === 'validation' && row.state === 'passed'), false);
});

test('VF candidate thermal abort never retests a different curve', async () => {
  const { api, curveWrites, writes } = rig({ fatalCandidate: 'thermal' });
  const result = await runVfUndervolt(api, options);
  assert.notEqual(result.phase, 'completed');
  assert.equal(curveWrites.length, 1);
  assert.deepEqual(writes, []);
});

test('VF curve-window artifact requests cancellation within one second', async () => {
  const { api, cancellations, eventAt } = rig({ fatalCandidate: 'artifact' });
  await runVfUndervolt(api, options);
  assert.notEqual(eventAt(), null);
  const cancellation = cancellations.find((at) => at >= eventAt());
  assert.ok(cancellation !== undefined && cancellation - eventAt() <= 1000, `event ${eventAt()}, cancellations ${cancellations}`);
});

test('VF late TDR after a passing VRAM rung stops without a fallback write', async () => {
  const lateFatal = { armed: false };
  const { api, writes } = rig({ lateFatal });
  const result = await runVfUndervolt(api, { ...options, onStatus: (status) => {
    if (status.rows.some((row) => row.kind === 'vram' && row.vramMhz === 2400 && row.state === 'passed')) lateFatal.armed = true;
  } });
  assert.equal(lateFatal.armed, true);
  assert.notEqual(result.phase, 'completed');
  assert.deepEqual(writes, [2400]);
});

test('VF validation recovery uses the preceding proven 2450 rung after 2460', async () => {
  const { api, writes } = rig({ max: 2460, failFirstValidation: true });
  const result = await runVfUndervolt(api, options);
  assert.equal(result.phase, 'completed', result.fatal ?? result.message);
  assert.equal(result.winnerVramMhz, 2450);
  assert.equal(writes.at(-1), 2450);
  assert.ok(!writes.includes(2435));
});

test('VF full eight-rung ladder fits within host session limits', async () => {
  const { api, writes } = rig({ max: 2500 });
  const result = await runVfUndervolt(api, options);
  assert.equal(result.phase, 'completed', result.fatal ?? result.message);
  assert.ok(writes.includes(2500));
  assert.ok(writes.includes(2460));
  assert.equal(result.winnerVramMhz, 2500);
});

test('VF small adjacent rung cannot pass when readback did not move', async () => {
  const { api, writes } = rig({ start: 2449.8, max: 2450, step: 0.2, stuckAt: 2450 });
  const result = await runVfUndervolt(api, options);
  assert.ok(writes.includes(2450), 'the target must not be mistaken for an already-held value');
  assert.notEqual(result.rows.find((row) => row.kind === 'vram' && row.vramMhz === 2450)?.state, 'passed');
});

test('VF failed fallback readback retains recovery evidence and blocks result', async () => {
  const { api, cleared } = rig({ failAt: 2425, mismatchFallback: true });
  const result = await runVfUndervolt(api, options);
  assert.notEqual(result.phase, 'completed');
  assert.equal(result.resultReady, false);
  assert.equal(result.cleanupPending, true);
  assert.equal(cleared.length, 0);
});

test('VF failed artifact cancellation never writes a fallback and keeps recovery evidence', async () => {
  const { api, writes, cleared } = rig({ failAt: 2425, cancelFails: true });
  const result = await runVfUndervolt(api, options);
  assert.notEqual(result.phase, 'completed');
  assert.equal(result.cleanupPending, true);
  assert.equal(result.resultReady, false);
  assert.equal(writes.at(-1), 2425);
  assert.equal(cleared.length, 0);
});

test('VF fallback readback timeout retains recovery evidence without racing restore', { timeout: 300 }, async () => {
  const { api, cleared, restores } = rig({ failAt: 2425, hangFallback: 'read' });
  const result = await runVfUndervolt(api, { ...options, vramTimeoutMs: 10 });
  assert.notEqual(result.phase, 'completed');
  assert.equal(result.cleanupPending, true);
  assert.equal(result.resultReady, false);
  assert.equal(cleared.length, 0);
  assert.deepEqual(restores, []);
});

test('VF fallback write timeout retains recovery evidence without racing restore', { timeout: 300 }, async () => {
  const { api, writes, cleared, restores } = rig({ failAt: 2425, hangFallback: 'apply' });
  const result = await runVfUndervolt(api, { ...options, vramTimeoutMs: 10 });
  assert.equal(writes.at(-1), 2400);
  assert.notEqual(result.phase, 'completed');
  assert.equal(result.cleanupPending, true);
  assert.equal(result.resultReady, false);
  assert.equal(cleared.length, 0);
  assert.deepEqual(restores, []);
});

test('VF low-coverage VRAM rung is a screen pass with advisory probe evidence', async () => {
  const { api } = rig({ lowChecksAt: 2425 });
  const result = await runVfUndervolt(api, options);
  assert.equal(result.phase, 'completed', result.fatal ?? result.message);
  const row = result.rows.find((entry) => entry.kind === 'vram' && entry.vramMhz === 2425);
  // The 12 s VRAM rung is a screen: a probe shortfall is advisory and never
  // surfaced as an error, demotion or step-back. The 60 s validation is proof.
  assert.equal(row?.state, 'passed', JSON.stringify(row));
  assert.deepEqual(row?.causes ?? [], []);
  assert.doesNotMatch(row?.detail ?? '', /low coverage|not verified|Coverage unverified/i);
  // Discriminating: the window did record a nonzero check delta, and it is
  // above the old (wrong) 47-check unit, yet below the overlap-aware 185.
  assert.ok(row?.probeEvidence, JSON.stringify(row));
  assert.equal(row.probeEvidence.covered, false);
  assert.ok(row.probeEvidence.checks >= 47 && row.probeEvidence.checks < 185,
    JSON.stringify(row.probeEvidence));
  assert.equal(result.winnerVramMhz, 2450);
});

test('VF VRAM rung with enough checks but too few submissions is a screen pass', async () => {
  const { api } = rig({ lowSubmitsAt: 2425, checksPerPoll: 20 });
  const result = await runVfUndervolt(api, options);
  assert.equal(result.phase, 'completed', result.fatal ?? result.message);
  const row = result.rows.find((entry) => entry.kind === 'vram' && entry.vramMhz === 2425);
  assert.equal(row?.state, 'passed', JSON.stringify(row));
  assert.ok(row.probeEvidence.checks >= 185, JSON.stringify(row.probeEvidence));
  assert.ok(row.probeEvidence.submits < 188, JSON.stringify(row.probeEvidence));
  assert.match(row.probeEvidence.coverageReason ?? '', /submissions/i);
});

test('VF VRAM rung with unknown submissions is covered by checks alone (and says so)', async () => {
  const { api } = rig({ submitsUnknownAt: 2425 });
  const result = await runVfUndervolt(api, options);
  assert.equal(result.phase, 'completed', result.fatal ?? result.message);
  const row = result.rows.find((entry) => entry.kind === 'vram' && entry.vramMhz === 2425);
  assert.equal(row?.state, 'passed', JSON.stringify(row));
  assert.equal(row.probeEvidence.submissionsKnown, false);
  assert.equal(row.probeEvidence.submits, null);
});

test('VF unknown submissions with a low check count stays a screen pass', async () => {
  const { api } = rig({ lowChecksAt: 2425, submitsUnknownAt: 2425 });
  const result = await runVfUndervolt(api, options);
  const row = result.rows.find((entry) => entry.kind === 'vram' && entry.vramMhz === 2425);
  assert.equal(row?.state, 'passed', JSON.stringify(row));
  assert.equal(row.probeEvidence.covered, false);
  assert.equal(row.probeEvidence.submissionsKnown, false);
});

test('VF artifact at rung N demotes rung N-1 until the final validation re-proves it', async () => {
  const seen = [];
  const { api } = rig({ failAt: 2425 });
  const result = await runVfUndervolt(api, { ...options, onStatus: (status) => {
    const row = status.rows.find((entry) => entry.kind === 'vram' && entry.vramMhz === 2400);
    if (row) seen.push(row.state + '|' + row.detail);
  } });
  assert.equal(result.phase, 'completed', result.fatal ?? result.message);
  assert.ok(seen.some((entry) => entry.startsWith('unverified|') && /Demoted/.test(entry)),
    JSON.stringify(seen));
  assert.equal(result.winnerVramMhz, 2400);
  const demoted = result.rows.find((entry) => entry.kind === 'vram' && entry.vramMhz === 2400);
  assert.equal(demoted?.state, 'passed');
  assert.match(demoted?.detail ?? '', /Re-proven by the final 60 s validation/);
});

test('VF VRAM rows carry probe provenance (checks, rate, cycle, oracle)', async () => {
  const { api } = rig({ max: 2450 });
  const result = await runVfUndervolt(api, options);
  assert.equal(result.phase, 'completed', result.fatal ?? result.message);
  const row = result.rows.find((entry) => entry.kind === 'vram' && entry.state === 'passed');
  assert.ok(row?.probeEvidence, JSON.stringify(row));
  assert.ok(row.probeEvidence.checks > 0);
  assert.ok(row.probeEvidence.checkRate > 0);
  assert.equal(row.probeEvidence.requiredChecks, 185);
  assert.equal(row.probeEvidence.requiredSubmits, 188);
  assert.equal(row.probeEvidence.bandsPerCheck, 4);
  assert.equal(row.probeEvidence.computeOracle, 'not-measured');
  const validation = result.rows.find((entry) => entry.kind === 'validation' && entry.state === 'passed');
  assert.ok(validation?.probeEvidence, JSON.stringify(validation));
});

test('VF WebView2 GPU-process exit marks the rung unverified and stops the ladder', async () => {
  const { api, writes } = rig({ renderFaultAt: 2425, max: 2500 });
  const result = await runVfUndervolt(api, options);
  const row = result.rows.find((entry) => entry.kind === 'vram' && entry.vramMhz === 2425);
  assert.equal(row?.state, 'unverified', JSON.stringify(row));
  assert.equal(row?.renderFault?.kind, 'gpu-process-exited');
  assert.ok(!writes.includes(2450), JSON.stringify(writes));
  assert.equal(result.phase, 'completed', result.fatal ?? result.message);
  assert.equal(result.winnerVramMhz, 2400);
});

test('VF WebView2 GPU-process exit during the VRAM coverage retest is never adopted as a pass', async () => {
  // A zero-check VRAM window is retested (a probe shortfall alone is advisory).
  // The fault lands inside that 12 s retest, never in the first window.
  const { api } = rig({ noChecksAt: 2425, renderFaultAt: 2425, renderFaultAfterPolls: 20 });
  const result = await runVfUndervolt(api, options);
  const row = result.rows.find((entry) => entry.kind === 'vram' && entry.vramMhz === 2425);
  assert.equal(row?.state, 'unverified', JSON.stringify(row));
  assert.ok(row?.causes?.some((cause) => cause.kind === 'render-fault'), JSON.stringify(row));
  const retest = result.rows.find((entry) => String(entry.id).startsWith('vram-retest'));
  assert.equal(retest?.renderFault?.kind, 'gpu-process-exited', JSON.stringify(retest));
  assert.match(retest?.detail ?? '', /WebView2|refused/i);
  assert.equal(result.winnerVramMhz, 2400, 'the faulting rung is never the saved tuple');
});

test('VF WebView2 GPU-process exit during the validation coverage retest refuses the result', async () => {
  const { api } = rig({ lowChecksInValidation: true, renderFaultAt: 2450, renderFaultInValidationRetest: true });
  const result = await runVfUndervolt(api, options);
  assert.notEqual(result.phase, 'completed');
  assert.equal(result.resultReady, false);
  const validation = result.rows.find((entry) => entry.kind === 'validation' && entry.renderFault);
  assert.equal(validation?.state, 'unverified', JSON.stringify(validation));
  assert.match(validation?.detail ?? '', /during the coverage retest/i);
});

test('VF driver no-op with a normalized/lower live curve is classified and validated', async () => {
  const { api } = rig({ max: 2400, noopAfterVram: 'normalized' });
  const result = await runVfUndervolt(api, options);
  assert.equal(result.phase, 'completed', result.fatal ?? result.message);
  const validation = result.rows.find((entry) => entry.kind === 'validation');
  assert.equal(validation?.state, 'passed', JSON.stringify(validation));
  assert.match(validation?.detail ?? '', /normalized\/lower solution/);
});

test('VF driver no-op with a divergent curve never consumes the VRAM ladder', async () => {
  const { api, writes } = rig({ max: 2400, noopAfterVram: 'divergent' });
  const result = await runVfUndervolt(api, options);
  assert.notEqual(result.phase, 'completed');
  assert.equal(result.resultReady, false);
  const validation = result.rows.find((entry) => entry.kind === 'validation');
  assert.equal(validation?.state, 'unverified', JSON.stringify(validation));
  assert.match(validation?.detail ?? '', /VF-apply state/);
  assert.ok(writes.every((value) => value >= 2400), JSON.stringify(writes));
});

test('VF plan runs 12 s VRAM rungs and keeps the 60 s final validation', () => {
  const rows = buildVfUndervoltPlan(3, [2400, 2425]);
  assert.equal(VF_UNDERVOLT_VRAM_WINDOW_SEC, 12);
  assert.equal(VF_UNDERVOLT_VALIDATION_SEC, 60);
  assert.equal(VF_UNDERVOLT_WINDOW_SEC, 24);
  for (const row of rows.filter((entry) => entry.kind === 'vram')) assert.equal(row.seconds, 12, row.id);
  assert.equal(rows.find((entry) => entry.kind === 'candidate')?.seconds, 24);
  assert.equal(rows.find((entry) => entry.kind === 'validation')?.seconds, 60);
});

test('VF VRAM rung reports the 12 s screen window', async () => {
  const { api } = rig({ max: 2400 });
  const result = await runVfUndervolt(api, options);
  assert.equal(result.phase, 'completed', result.fatal ?? result.message);
  const row = result.rows.find((entry) => entry.kind === 'vram' && entry.state === 'passed');
  assert.match(row?.detail ?? '', /held the 12 s window/);
});

test('VF requests cancellation within one second of a fresh artifact', async () => {
  const { api, cancellations, eventAt } = rig({ failAt: 2425 });
  await runVfUndervolt(api, options);
  assert.notEqual(eventAt(), null);
  const afterEvent = cancellations.find((at) => at >= eventAt());
  assert.ok(afterEvent !== undefined && afterEvent - eventAt() <= 1000, `event ${eventAt()}, cancellations ${cancellations}`);
});
