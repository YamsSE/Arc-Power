import test from 'node:test';
import assert from 'node:assert/strict';
import { baselineCaptureComplete, applyVerifiedVfResult, verifyResultRestore, baselineRequirements, runDeferredResult, vfResultResponse, applyVfResultStatus, activateResultProfile, vfResultProfileSettings } from './auto-oc-result.ts';
import { isVfCleanupLatched, recordVfCleanupFromEnvelope, recordVfRecoveryReply } from './vf-apply-outcome.ts';

const requested = [{ voltageV: 0.8, freqMhz: 1000 }, { voltageV: 1, freqMhz: 2000 }];
test('written search admission adopts native top verdict but rejects excessive top and cleanup', async () => {
  const target = [{ voltageV: .8, freqMhz: 2000 }, { voltageV: 1, freqMhz: 2500 }, { voltageV: 1.2, freqMhz: 3000 }];
  const baseline = target.map(p => ({ ...p, freqMhz: p.freqMhz - 10 }));
  const readBackCurve = [{ voltageV: .81, freqMhz: 2010 }, { voltageV: 1.05, freqMhz: 2560 }, { voltageV: 1.21, freqMhz: 3010 }];
  const range = { voltageMinV: .4, voltageMaxV: 1.5, freqMinMhz: 0, freqMaxMhz: 4000, maxPoints: 8 };
  const run = (per) => applyVerifiedVfResult({ target, baseline, range, readLive: async () => baseline,
    cleanupPending: () => false, write: async () => vfResultResponse({ result: { ok: true, perControl: { vfCurve: per } } }) });
  const per = { ok: true, driverAdjusted: true, searchAdmission: true, topDeltaMhz: 10, maxFrequencyDeltaMhz: 60, readBackCurve };
  assert.deepEqual(await run(per), readBackCurve);
  await assert.rejects(run({ ...per, topDeltaMhz: 51, readBackCurve: [...readBackCurve.slice(0, 2), { ...readBackCurve[2], freqMhz: 3051 }] }));
  await assert.rejects(run({ ...per, cleanupPending: true }));
});
test('a missing applicable scalar or curve cannot prove a baseline restore', () => {
  const baseline = { gpuFreqOffsetMhz: 0, gpuVoltOffsetV: 0, powerLimitW: 150, vramFreqOffsetGts: 2000, vfCurve: requested };
  const all = { core: true, voltage: true, pl: true, vram: true, curve: true };
  assert.equal(baselineCaptureComplete(baseline, all), true);
  for (const key of ['gpuFreqOffsetMhz', 'gpuVoltOffsetV', 'powerLimitW', 'vramFreqOffsetGts', 'vfCurve']) {
    assert.equal(baselineCaptureComplete({ ...baseline, [key]: null }, all), false, key);
  }
  assert.equal(baselineCaptureComplete({ ...baseline, powerLimitW: NaN }, all), false);
  assert.equal(baselineCaptureComplete({ ...baseline, vfCurve: [requested[1], requested[0]] }, all), false);
  const optional = { core: true, voltage: false, pl: false, vram: false, curve: false };
  assert.equal(baselineCaptureComplete({ ...baseline, gpuVoltOffsetV: null, powerLimitW: null, vramFreqOffsetGts: null, vfCurve: null }, optional), true);
  assert.equal(baselineCaptureComplete({ ...baseline, gpuFreqOffsetMhz: null }, optional), false);
});

test('baseline requirements use enabled controls and ranges, including the VRAM alias', () => {
  const range = { min: 0, max: 100, step: 1 };
  const caps = { controls: { gpuFreqOffset: true, powerLimit: false, vramFreqOffsetGts: true }, ranges: { gpuFreqOffsetMhz: range, powerLimitW: range, vramFreqOffsetGts: range } };
  assert.deepEqual(baselineRequirements(caps, null, false), { core: true, voltage: false, pl: false, vram: true, curve: false });
  const baseline = { gpuFreqOffsetMhz: 0, gpuVoltOffsetV: null, powerLimitW: null, vramFreqOffsetGts: null, vfCurve: null };
  assert.equal(baselineCaptureComplete(baseline, baselineRequirements(caps, null, false)), false);
  assert.equal(baselineCaptureComplete({ ...baseline, vramFreqOffsetGts: 10 }, baselineRequirements(caps, null, false)), true);
  assert.equal(baselineRequirements({ ...caps, vfCurveRange: {} }, null, true).curve, false);
  assert.equal(baselineRequirements({ ...caps, vfCurveRange: {} }, null, false).curve, true);
});

test('adoption enforces the native normalized voltage shape bounds at every point', async () => {
  const range = { voltageMinV: 0.4, voltageMaxV: 1.5, freqMinMhz: 0, freqMaxMhz: 3000, maxPoints: 8 };
  const baseline = [{ voltageV: 0.8, freqMhz: 900 }, { voltageV: 1, freqMhz: 1900 }];
  const apply = (readBackCurve) => applyVerifiedVfResult({ target: requested, baseline, range, readLive: async () => baseline,
    cleanupPending: () => false, write: async () => ({ ok: true, readBackCurve }) });
  await assert.rejects(apply([{ voltageV: 0.5, freqMhz: 1000 }, { voltageV: 0.6, freqMhz: 2000 }]));
  await assert.rejects(apply([{ voltageV: 0.8, freqMhz: 1001 }, { voltageV: 0.81, freqMhz: 2001 }]));
  await assert.rejects(apply([{ voltageV: 0.8, freqMhz: 1001 }, { voltageV: 1.002, freqMhz: 2001 }]));
  await assert.rejects(apply([{ voltageV: 0.8, freqMhz: 1000 }, { voltageV: 1.002, freqMhz: 2000 }]));
  await assert.rejects(apply([{ voltageV: 0.951, freqMhz: 1000 }, { voltageV: 1.151, freqMhz: 2000 }]));
  assert.equal((await apply([{ voltageV: 0.95, freqMhz: 1000 }, { voltageV: 1.151, freqMhz: 2000 }])).length, 2);
  assert.equal((await apply([{ voltageV: 0.875, freqMhz: 1020 }, { voltageV: 1.075, freqMhz: 2020 }])).length, 2);
  assert.equal((await apply([{ voltageV: 0.875, freqMhz: 1020 }, { voltageV: 1.076, freqMhz: 2020 }])).length, 2);
});

test('fake result apply adopts bounded readback, retries the selected curve, and never writes an exact match', async () => {
  const range = { voltageMinV: 0.5, voltageMaxV: 1.5, freqMinMhz: 0, freqMaxMhz: 3000, maxPoints: 8 };
  const baseline = [{ voltageV: 0.8, freqMhz: 900 }, { voltageV: 1, freqMhz: 1900 }];
  const safe = [{ voltageV: 0.8, freqMhz: 950 }, { voltageV: 1, freqMhz: 1950 }];
  const adopted = [{ voltageV: 0.8, freqMhz: 970 }, { voltageV: 1, freqMhz: 1970 }];
  let live = baseline;
  const writes = [];
  const apply = (target, result) => applyVerifiedVfResult({ target, baseline, range,
    readLive: async () => live, cleanupPending: () => false,
    write: async (curve, previous) => { writes.push({ curve, previous }); return result; } });
  assert.deepEqual(await apply(safe, { ok: true, driverAdjusted: true, readBackCurve: adopted }), adopted);
  assert.deepEqual(writes[0], { curve: safe, previous: baseline });
  await assert.rejects(apply(safe, { ok: false, message: 'refused' }), /refused/);
  assert.deepEqual(await apply(safe, { ok: true, readBackCurve: adopted }), adopted);
  assert.deepEqual(writes.at(-1).curve, safe);
  live = safe;
  const before = writes.length;
  assert.deepEqual(await apply(safe, {}), safe);
  assert.equal(writes.length, before);
});

test('fake result apply fails closed on invalid, missing, refused or cleanup readback', async () => {
  const range = { voltageMinV: 0.5, voltageMaxV: 1.5, freqMinMhz: 0, freqMaxMhz: 3000, maxPoints: 8 };
  const baseline = [{ voltageV: 0.8, freqMhz: 900 }, { voltageV: 1, freqMhz: 1900 }];
  for (const result of [
    { ok: false }, { ok: true, silentNoop: true }, { ok: true, code: 'driver-noop' },
    { ok: true, cleanupPending: true }, { ok: true, vfDiagnostic: { code: 'VF_CLEANUP_PENDING' } },
    { ok: true, activationVerdict: 'refused-upward' }, { ok: true },
    { ok: true, readBackCurve: baseline },
    { ok: true, readBackCurve: [{ voltageV: 1, freqMhz: 1000 }, requested[1]] },
  ]) await assert.rejects(applyVerifiedVfResult({ target: requested, baseline, range,
    readLive: async () => baseline, cleanupPending: () => false, write: async () => result }));
  await assert.rejects(applyVerifiedVfResult({ target: requested, baseline: null, range,
    readLive: async () => baseline, cleanupPending: () => false, write: async () => ({}) }));
  await assert.rejects(applyVerifiedVfResult({ target: requested, baseline, range,
    readLive: async () => baseline, cleanupPending: () => true, write: async () => ({}) }));
  let pending = false;
  await assert.rejects(applyVerifiedVfResult({ target: requested, baseline, range,
    readLive: async () => { pending = true; return requested; }, cleanupPending: () => pending, write: async () => ({}) }));
});

test('fake failed result restore is claimed only after a successful independent verification', async () => {
  let live = 'tuned';
  assert.equal(await verifyResultRestore(async () => { live = 'baseline'; }, async () => live === 'baseline'), true);
  assert.equal(await verifyResultRestore(async () => { live = 'unknown'; }, async () => live === 'baseline'), false);
  assert.equal(await verifyResultRestore(async () => { throw new Error('restore failed'); }, async () => true), false);
  assert.equal(await verifyResultRestore(async () => {}, async () => { throw new Error('unreadable'); }), false);
});

test('deferred controller saves and reports adopted readback after a refused attempt', async () => {
  const range = { voltageMinV: 0.5, voltageMaxV: 1.5, freqMinMhz: 0, freqMaxMhz: 3000, maxPoints: 8 };
  const baseline = [{ voltageV: 0.8, freqMhz: 900 }, { voltageV: 1, freqMhz: 1900 }];
  const adopted = [{ voltageV: 0.8, freqMhz: 1020 }, { voltageV: 1, freqMhz: 2020 }];
  let live = baseline, writes = 0, saved = null, active = null, mode = 'refused';
  const status = { winner: null, voltageDeltaMv: null, winnerVramMhz: null, winnerTargetMv: null,
    voltageMeasured: true, winnerNote: null, profileSaved: false, profileActivated: false, claim: '' };
  const target = { vfCurve: requested, voltOffsetMv: 20, vramMhz: 2400 };
  const run = async () => {
    const chosen = { ...target };
    const result = await runDeferredResult({
      apply: async () => { chosen.vfCurve = await applyVerifiedVfResult({ target: chosen.vfCurve, baseline, range,
        readLive: async () => live, cleanupPending: () => false, write: async () => {
          writes++; if (mode === 'refused') return vfResultResponse({ result: { ok: true, perControl: { vfCurve: { ok: false, message: 'refused' } } } });
          live = adopted; return vfResultResponse({ result: { ok: true, perControl: { vfCurve: { ok: true, driverAdjusted: true, readBackCurve: adopted } } } });
        } }); },
      save: async () => { saved = structuredClone(chosen); },
      activate: () => activateResultProfile('profile', async () => { active = 'profile'; return {}; }, async () => active),
      onSaved: () => applyVfResultStatus(status, chosen, target, 'safe', 'done'),
      restore: async () => { live = baseline; }, verify: async () => live === baseline,
      active: async () => active,
    });
    return result;
  };
  assert.equal((await run()).kind, 'write-error');
  assert.deepEqual(live, baseline);
  mode = 'ok'; assert.equal((await run()).kind, 'success');
  assert.deepEqual(saved.vfCurve, adopted);
  assert.deepEqual(status.winner, adopted);
  assert.equal(status.profileActivated, true);
  assert.match(status.winnerNote, /not re-tested/);
  assert.equal(writes, 2);
});

test('profile activation retries and refuses when its active mapping cannot be verified', async () => {
  let calls = 0;
  await activateResultProfile('p', async () => { calls++; return {}; }, async () => calls > 1 ? 'p' : null);
  assert.equal(calls, 2);
  await assert.rejects(activateResultProfile('p', async () => ({ message: 'not activated' }), async () => null), /not activated/);
});

test('deferred exact-live result saves without a curve write and preserves no-active-profile save failures', async () => {
  const range = { voltageMinV: 0.5, voltageMaxV: 1.5, freqMinMhz: 0, freqMaxMhz: 3000, maxPoints: 8 };
  let writes = 0, activated = 0, saved = null;
  const apply = async () => applyVerifiedVfResult({ target: requested, baseline: requested, range,
    readLive: async () => requested, cleanupPending: () => false, write: async () => { writes++; return {}; } });
  const result = await runDeferredResult({ apply: async () => { saved = await apply(); }, save: async () => {},
    activate: async () => { activated++; }, restore: async () => {}, verify: async () => true, active: async () => null });
  assert.equal(result.kind, 'success'); assert.equal(writes, 0); assert.equal(activated, 1); assert.deepEqual(saved, requested);
  const failed = await runDeferredResult({ apply: async () => {}, save: async () => { throw new Error('save failed'); },
    activate: async () => { throw new Error('must not activate'); }, restore: async () => { throw new Error('must not restore'); },
    verify: async () => true, active: async () => null });
  assert.deepEqual(failed, { kind: 'save-error', message: 'save failed', profileActive: false, profileUnknown: false });
});

test('deferred controller fails closed on per-control refusal and reports save and restore failures honestly', async () => {
  assert.equal(vfResultResponse({ result: { ok: true, perControl: { vfCurve: { ok: false } } } }).ok, false);
  assert.equal(vfResultResponse({ result: { ok: false, perControl: { vfCurve: { ok: true } } } }).ok, false);
  const result = await runDeferredResult({ apply: async () => { throw new Error('driver refused'); }, save: async () => {}, activate: async () => {},
    restore: async () => {}, verify: async () => false, active: async () => null });
  assert.deepEqual(result, { kind: 'write-error', message: 'driver refused', restored: false, profileActive: false, profileUnknown: false });
  const save = await runDeferredResult({ apply: async () => {}, save: async () => {}, activate: async () => { throw new Error('activation failed'); },
    restore: async () => { throw new Error('must not restore'); }, verify: async () => true, active: async () => { throw new Error('unknown'); } });
  assert.deepEqual(save, { kind: 'save-error', message: 'activation failed', profileActive: true, profileUnknown: true });
});

test('a failed deferred write never restores over an active or unknown profile', async () => {
  for (const active of [async () => 'already-active', async () => { throw new Error('unreadable'); }]) {
    let restored = false;
    const result = await runDeferredResult({ apply: async () => { throw new Error('write failed'); }, save: async () => {},
      activate: async () => {}, restore: async () => { restored = true; }, verify: async () => true, active });
    assert.equal(result.kind, 'write-error');
    assert.equal(result.restored, false);
    assert.equal(restored, false);
  }
});

test('production profile mapping persists the adopted curve and excludes scalar voltage', () => {
  const adopted = [{ voltageV: 0.8, freqMhz: 1020 }, { voltageV: 1, freqMhz: 2020 }];
  const units = { pl: { toDisplay: (n) => n * 2, toRaw: (n) => n / 2 }, vram: { toRaw: (n) => n / 1000 } };
  const result = vfResultProfileSettings({ baseline: { powerLimitW: 150 }, units, vfCurveDefault: requested },
    { vfCurve: adopted, vramMhz: 2400, voltOffsetMv: 30 });
  assert.deepEqual(result.vfCurve, adopted);
  assert.deepEqual(result.vfCurveStockReference, requested);
  assert.equal(result.powerLimitW, 150);
  assert.equal(result.vramFreqOffsetGts, 2.4);
  assert.equal(result.gpuVoltOffsetV, undefined);
  assert.equal(result.vfCurveAutoTuned, true);
});


// In-memory bridge: the production transaction owns planning, writes, profile
// mapping, activation, restoration and journal handling. No host is contacted.
async function resultRig(options = {}) {
  const { createDeferredResultOperations } = await import('../auto-oc-result-operations.ts');
  const baselineCurve = [{ voltageV: .8, freqMhz: 900 }, { voltageV: 1, freqMhz: 1900 }];
  const adjusted = [{ voltageV: .8, freqMhz: 1020 }, { voltageV: 1, freqMhz: 2020 }];
  const identity = { deviceKey: 'gpu', physicalTarget: { pciVendorId: 1, pciDeviceId: 2, bdf: { bus: 1, device: 2, function: 0 } } };
  const unit = { toRaw: n => n, toDisplay: n => n };
  const baseline = { gpuFreqOffsetMhz: 0, gpuVoltOffsetV: 0, powerLimitW: 150, vramFreqOffsetGts: 0, vfCurve: baselineCurve };
  const caps = { deviceName: 'Intel(R) Arc(TM) B580 Graphics', controls: {}, ranges: {}, vfCurveRange: { voltageMinV: .5, voltageMaxV: 1.5, freqMinMhz: 0, freqMaxMhz: 3000, maxPoints: 8 } };
  const snapshot = { baseline, deviceId: 1, deviceKey: 'gpu', expectedTarget: identity, caps, startMode: 'stock',
    units: { core: unit, voltage: unit, pl: unit, vram: unit }, vfCurveDefault: baselineCurve };
  const selected = { coreOffsetMhz: null, voltOffsetMv: 20, powerLimitW: 150, vramMhz: null, vfCurve: requested };
  const status = { winner: null, baselineMeanMhz: 1500, voltageMeasured: true, profileSaved: false, profileActivated: false };
  const state = { live: structuredClone(baseline), profiles: [], active: null, deviceKey: 'gpu', writes: [], journal: true,
    reject: false, rejectProfileValues: false, unreadableProfiles: false, failSave: false, failActivation: false, failJournal: false,
    corruptRestore: false, activationCalls: 0, journalCalls: 0, recoveryCalls: 0, mode: 'stock', latched: false, selectedId: 1, flipAfterRead: false,
    refuseCaptureOnce: false, unstableAfterWrite: false };
  const envelope = () => ({ profiles: structuredClone(state.profiles), settings: { activeProfileId: null, activeProfileIds: state.active ? { [state.deviceKey ?? 'gpu']: state.active } : {} } });
  const api = {
    getCapabilities: async () => ({ ...caps, deviceKey: 'gpu', controls: { vfCurve: true } }),
    getCurrentSettings: async () => { const live = structuredClone(state.live); if (state.flipAfterRead) state.selectedId = 2; return live; },
    ocModeSet: async (mode) => { state.mode = state.failModeRestore && mode === 'stock' ? 'advanced' : mode; return { ocMode: state.mode }; },
    profilesList: async () => { if (state.unreadableProfiles) throw Error('unreadable'); return envelope(); },
    profilesSave: async p => { if (state.failSave) throw Error('save failed'); state.profiles = [structuredClone(p)]; return envelope(); },
    profilesActivateSnapshot: async p => { state.activationCalls++; if (!state.failActivation) state.active = p.id; return { message: 'not activated' }; },
    autoOcJournalClear: async () => { state.journalCalls++; if (state.failJournal) throw Error('journal failure'); state.journal = false; },
  };
  if (options.withRecovery) {
    api.recoveryTransaction = async () => {
      state.recoveryCalls++;
      state.live = { ...state.live, powerLimitW: 66, gpuVoltOffsetV: 0, gpuFreqOffsetMhz: 0 };
      return { status: 'stock-proven', readBackProven: true, journal: 'none',
        activeProfile: 'none', state: structuredClone(state.live) };
    };
  }
  const apply = async (patch) => {
    state.writes.push(structuredClone(patch));
    if (state.activateOnWrite) { state.profiles = [{ id: 'existing', name: 'Existing', deviceKey: 'gpu' }]; state.active = 'existing'; }
    const key = Object.keys(patch).find(k => !['vfCurveBaseline', 'vfCurveSearchAdmission'].includes(k));
    if (state.responseCleanup && patch.vfCurveSearchAdmission) return { result: { ok: true, perControl: { vfCurve: { ok: true, cleanupPending: true, readBackCurve: adjusted } } } };
    if (state.refuseCaptureOnce && patch.vfCurveSearchAdmission) {
      // The host's pre-write capture bracket: no setter, no read-back curve.
      state.refuseCaptureOnce = false;
      return { result: { ok: false, perControl: { vfCurve: { ok: false, errorCode: 'readback-unstable', message: 'The VF capture or core offsets changed; no curve write was sent.' } } } };
    }
    if (state.unstableAfterWrite && patch.vfCurveSearchAdmission) {
      state.unstableAfterWrite = false;
      return { result: { ok: false, perControl: { vfCurve: { ok: false, errorCode: 'readback-unstable', readBackCurve: structuredClone(adjusted), message: 'unstable read-back' } } } };
    }
    if (state.unstableVerifiedRollback && patch.vfCurveSearchAdmission) {
      return { result: { ok: false, perControl: { vfCurve: {
        ok: false, errorCode: 'readback-unstable', deviceKey: 'gpu', cleanupPending: false,
        readBackEqual: false, silentNoop: false, restored: true,
        rollback: { attempted: true, ok: true, setResult: 0, readBackCurve: structuredClone(baselineCurve),
          message: 'the captured LIVE curve was restored and verified' },
        message: 'read-back did not stabilize; the previously applied LIVE curve was restored and verified, so no profile settings were committed',
      } } } };
    }
    if (state.reject && patch.vfCurveSearchAdmission) { state.reject = false; return { result: { ok: true, perControl: { vfCurve: { ok: false, message: 'refused' } } } }; }
    if (state.rejectProfileValues && (patch.powerLimitW !== undefined || patch.gpuVoltOffsetV !== undefined)) {
      const perControl = Object.fromEntries(Object.keys(patch).map(k => [k, { ok: true, readBackEqual: true }]));
      const refused = patch.powerLimitW !== undefined ? 'powerLimitW' : 'gpuVoltOffsetV';
      perControl[refused] = { ok: false, errorCode: 'readback-unverified', stateMayHaveChanged: true,
        message: 'The reset profile control may have changed but its read-back was not verified.' };
      return { result: { ok: true, perControl } };
    }
    if (state.rejectCore && patch.gpuFreqOffsetMhz === 100) return { result: { ok: true, perControl: { gpuFreqOffsetMhz: { ok: false } } } };
    if (state.rejectVram && patch.vramFreqOffsetGts === 10) return { result: { ok: true, perControl: { vramFreqOffsetGts: { ok: false } } } };
    if (state.restoreCleanupFailure && patch.vfCurve && !patch.vfCurveSearchAdmission && !patch.vfCurveResetToDefault) {
      state.live.vfCurve = structuredClone(patch.vfCurve);
      return { result: { ok: false, perControl: { vfCurve: { ok: false, cleanupPending: true } } } };
    }
    if (patch.vfCurveResetToDefault) {
      state.live.vfCurve = structuredClone(patch.vfCurve);
      return { result: { ok: true, perControl: { vfCurve: { ok: true, readBackEqual: true, ...(state.omitCleanup ? {} : { cleanupPending: !state.authoritativeCleanup }) } } } };
    }
    if (patch.vfCurve) {
      state.live.vfCurve = structuredClone(patch.vfCurveSearchAdmission ? adjusted : patch.vfCurve);
      if (state.corruptRestore && !patch.vfCurveSearchAdmission) state.live.vfCurve[0].freqMhz += 10;
    } else Object.assign(state.live, patch);
    const perControl = Object.fromEntries(Object.keys(patch).map(k => [k, { ok: true, readBackEqual: true }]));
    if (patch.vfCurve) perControl.vfCurve.readBackCurve = structuredClone(state.live.vfCurve);
    return { result: { ok: true, perControl } };
  };
  const ops = createDeferredResultOperations({ api, clearJournal: options.clearJournal, currentBinding: () => ({ deviceId: 1, expectedTarget: identity, caps }),
    selection: () => ({ deviceId: state.selectedId, expectedTarget: identity }), applyPatch: apply, applyWithDeadline: apply,
    cleanupPending: () => state.latched, recordCleanup: result => { if (typeof result.cleanupPending === 'boolean') state.latched = result.cleanupPending; }, baselineMeanMhz: () => status.baselineMeanMhz });
  state.live.vfCurveDefault = structuredClone(baselineCurve);
  const run = () => ops.applyResult(snapshot, 'vf', structuredClone(selected), selected, 'exact', status, () => {});
  const runCore = () => { const core = { ...selected, coreOffsetMhz: 100, voltOffsetMv: null, vfCurve: null }; return ops.applyResult(snapshot, 'core', core, core, 'exact', null, () => {}); };
  return { state, snapshot, selected, status, run, runCore, ops, baselineCurve, adjusted };
}

test('result journal retry uses the runner-owned clear path', async () => {
  let clears = 0;
  const r = await resultRig({ clearJournal: async () => { clears++; } });
  assert.equal(await r.ops.retryJournalClear(), true);
  assert.equal(clears, 1);
  assert.equal(r.state.journalCalls, 0);
});

test('real deferred operations persist adopted readback and accurate status', async () => {
  const r = await resultRig();
  const result = await r.run();
  assert.equal(result.transaction.kind, 'success'); assert.equal(result.journalCleared, true);
  assert.deepEqual(r.state.profiles[0].settings.vfCurve, r.adjusted);
  assert.deepEqual(r.status.winner, r.adjusted);
  assert.equal(r.status.profileActivated, true); assert.equal(r.status.voltageMeasured, false);
  assert.match(r.status.winnerNote, /driver adjusted/);
  assert.equal(r.state.active, r.state.profiles[0].id);
  assert.deepEqual(r.state.writes[0].vfCurveBaseline, r.baselineCurve);
});

test('a proved A770 reset applies and verifies distinct saved power and voltage before profile activation', async () => {
  const r = await resultRig({ withRecovery: true });
  const key = 'pci:0x00008086:0x000056a0@3:0.0';
  r.snapshot.deviceKey = key;
  r.state.deviceKey = key;
  r.snapshot.expectedTarget.deviceKey = key;
  r.snapshot.expectedTarget.physicalTarget.pciDeviceId = '0x000056a0';
  r.snapshot.caps.deviceName = 'Intel Arc A770 Graphics';
  r.snapshot.caps.controls = { powerLimit: true, gpuVoltOffset: true, gpuFreqOffset: true };
  r.snapshot.caps.ranges = { powerLimitW: { units: 'W', step: 1 }, gpuVoltOffsetV: { units: 'V', step: 0.001 } };
  const reset = await r.ops.recoverStock({ deviceId: 1, deviceKey: key,
    expectedTarget: r.snapshot.expectedTarget, journal: { phase: 'applying' } });
  assert.equal(reset.ok, true, reset.message);
  assert.equal(r.state.recoveryCalls, 1);
  assert.deepEqual({ powerLimitW: r.state.live.powerLimitW, gpuVoltOffsetV: r.state.live.gpuVoltOffsetV },
    { powerLimitW: 66, gpuVoltOffsetV: 0 }, 'the fake reset independently proves stock before profile apply');

  const target = { coreOffsetMhz: 0, powerLimitW: 181, voltOffsetMv: -75, vramMhz: null, vfCurve: null };
  const result = await r.ops.applyResult(r.snapshot, 'core', target, target, 'exact', null, () => {});
  assert.equal(result.transaction.kind, 'success', result.transaction.message);
  assert.deepEqual(r.state.writes[0], { gpuVoltOffsetV: -0.075, powerLimitW: 181 });
  assert.deepEqual({ powerLimitW: r.state.live.powerLimitW, gpuVoltOffsetV: r.state.live.gpuVoltOffsetV },
    { powerLimitW: 181, gpuVoltOffsetV: -0.075 }, 'per-control read-back verified both distinct saved values');
  assert.deepEqual({ powerLimitW: r.state.profiles[0].settings.powerLimitW, gpuVoltOffsetV: r.state.profiles[0].settings.gpuVoltOffsetV },
    { powerLimitW: 181, gpuVoltOffsetV: -0.075 });
  assert.equal(r.state.active, r.state.profiles[0].id);
});

test('an uncertain A770 profile control after reset is not saved or reported as applied', async () => {
  const r = await resultRig({ withRecovery: true });
  const key = 'pci:0x00008086:0x000056a0@3:0.0';
  r.snapshot.deviceKey = key;
  r.state.deviceKey = key;
  r.snapshot.expectedTarget.deviceKey = key;
  r.snapshot.expectedTarget.physicalTarget.pciDeviceId = '0x000056a0';
  r.snapshot.caps.controls = { powerLimit: true, gpuVoltOffset: true, gpuFreqOffset: true };
  r.snapshot.caps.ranges = { powerLimitW: { units: 'W', step: 1 }, gpuVoltOffsetV: { units: 'V', step: 0.001 } };
  const reset = await r.ops.recoverStock({ deviceId: 1, deviceKey: key,
    expectedTarget: r.snapshot.expectedTarget, journal: { phase: 'applying' } });
  assert.equal(reset.ok, true);
  r.state.rejectProfileValues = true;
  const target = { coreOffsetMhz: 0, powerLimitW: 181, voltOffsetMv: -75, vramMhz: null, vfCurve: null };
  const result = await r.ops.applyResult(r.snapshot, 'core', target, target, 'exact', null, () => {});
  assert.equal(result.transaction.kind, 'write-error');
  assert.match(result.transaction.message, /powerLimitW/);
  assert.equal(r.state.profiles.length, 0, 'uncertain settings never become an active saved profile');
  assert.equal(r.state.active, null);
  assert.equal(r.state.journal, true, 'the recovery record remains when apply is uncertain');
});

test('a pre-write capture refusal is re-captured and retried once', async () => {
  const r = await resultRig(); r.state.refuseCaptureOnce = true;
  const result = await r.run();
  assert.equal(result.transaction.kind, 'success');
  assert.equal(result.journalCleared, true);
  assert.equal(r.state.profiles.length, 1);
  assert.equal(r.state.writes.filter(p => p.vfCurveSearchAdmission).length, 2);
});

test('persistent pre-write refusals stop after two native calls (modeled bracket bound)', async () => {
  const baseline = [{ voltageV: 0.8, freqMhz: 900 }, { voltageV: 1, freqMhz: 1900 }];
  const range = { voltageMinV: 0.5, voltageMaxV: 1.5, freqMinMhz: 0, freqMaxMhz: 3000, maxPoints: 8 };
  let nativeCalls = 0;
  let nativeBracketAttempts = 0;
  await assert.rejects(applyVerifiedVfResult({
    target: requested, baseline, range,
    readLive: async () => baseline, cleanupPending: () => false,
    write: async () => {
      nativeCalls++;
      // Model the native contract's worst case: two brackets per call.
      nativeBracketAttempts += 2;
      return { ok: false, code: 'readback-unstable', readBackCurve: null, cleanupPending: false, rollbackPresent: false };
    },
  }));
  // Each native call brackets at most twice: at most four attempts overall.
  assert.equal(nativeCalls, 2);
  assert.equal(nativeBracketAttempts, 4);
});

test('a post-write readback refusal is never silently re-written', async () => {
  const r = await resultRig(); r.state.unstableAfterWrite = true;
  const result = await r.run();
  assert.equal(result.transaction.kind, 'write-error');
  assert.equal(result.transaction.postWriteMismatch, true);
  assert.equal(r.state.writes.filter(p => p.vfCurveSearchAdmission).length, 1);
  assert.equal(r.state.profiles.length, 0);
  assert.equal(r.state.journal, true);
});

test('verified rollback after unstable readback neither rewrites nor offers Retry Apply', async () => {
  const r = await resultRig(); r.state.unstableVerifiedRollback = true;
  const { transaction } = await r.run();
  assert.equal(transaction.kind, 'write-error');
  assert.equal(r.state.writes.filter(p => p.vfCurveSearchAdmission).length, 1);
  assert.equal(transaction.profileActive, false);
  assert.equal(transaction.postWriteMismatch, true); // modal suppresses Retry Apply
  assert.equal(r.state.profiles.length, 0);
});

test('real deferred control refusal retains the journal without automatic restore', async () => {
  const r = await resultRig(); r.state.reject = true;
  const result = await r.run();
  assert.equal(result.transaction.kind, 'write-error'); assert.equal(result.transaction.restored, false);
  assert.equal(r.state.profiles.length, 0); assert.equal(r.state.journal, true);
  assert.equal(r.state.writes.length, 1);
});

test('real exact-live target skips the VF write', async () => {
  const r = await resultRig(); r.state.live.vfCurve = structuredClone(requested);
  const result = await r.run();
  assert.equal(result.transaction.kind, 'success');
  assert.equal(r.state.writes.length, 0);
  assert.deepEqual(r.state.profiles[0].settings.vfCurve, requested);
});

test('a winner already LIVE up to the documented origin drift skips the VF write and saves LIVE', async () => {
  // The Auto Tuning winner is a driver read-back captured at the run's origin;
  // LIVE has since re-solved the common voltage origin. Writing the stale
  // absolute curve would displace it, so the normalized-equal target is
  // already applied and the saved profile carries LIVE.
  const r = await resultRig();
  const driftedLive = requested.map((point) => ({ ...point, voltageV: point.voltageV + 0.08 }));
  r.state.live.vfCurve = structuredClone(driftedLive);
  const result = await r.run();
  assert.equal(result.transaction.kind, 'success');
  assert.equal(r.state.writes.filter((patch) => patch.vfCurveSearchAdmission).length, 0);
  assert.deepEqual(r.state.profiles[0].settings.vfCurve, driftedLive);
});

test('a real voltage edit that no common origin explains is still written', async () => {
  const range = { voltageMinV: 0.5, voltageMaxV: 1.5, freqMinMhz: 0, freqMaxMhz: 3000, maxPoints: 8 };
  const live = [{ voltageV: 0.8, freqMhz: 1000 }, { voltageV: 1, freqMhz: 2000 }];
  // One point moves 5 mV: not a common origin shift, so this is a real edit.
  const target = [{ ...live[0] }, { ...live[1], voltageV: live[1].voltageV + 0.005 }];
  const seen = [];
  const applied = await applyVerifiedVfResult({ target, baseline: live, range,
    readLive: async () => live, cleanupPending: () => false,
    write: async (curve, previous) => { seen.push({ curve, previous }); return { ok: true, readBackCurve: curve }; } });
  assert.deepEqual(seen, [{ curve: target, previous: live }]);
  assert.deepEqual(applied, target);
});

test('a successful fly-in recovery reply clears the VF cleanup latch; failed or unproven replies keep it', () => {
  const key = 'auto-oc-result-flyin-recovery';
  recordVfCleanupFromEnvelope({ cleanupPending: true }, key);
  assert.equal(isVfCleanupLatched(key), true);
  for (const unproven of [null, undefined, {}, { success: false }]) {
    assert.equal(recordVfRecoveryReply(unproven, key).latched, true);
    assert.equal(isVfCleanupLatched(key), true);
  }
  assert.deepEqual(recordVfRecoveryReply({ success: true }, key),
    { deviceKey: key, latched: false, firstDiagnostic: null });
  assert.equal(isVfCleanupLatched(key), false);
});

test('real deferred operations fail closed for save, activation and journal failures', async () => {
  for (const flag of ['failSave', 'failActivation', 'failJournal']) {
    const r = await resultRig(); r.state[flag] = true;
    const result = await r.run();
    if (flag === 'failJournal') { assert.equal(result.transaction.kind, 'success'); assert.equal(result.journalCleared, false); assert.ok(r.state.active); assert.equal(r.state.journalCalls, 2); }
    else { assert.equal(result.transaction.kind, 'save-error'); assert.equal(r.state.writes.filter(p => p.vfCurve && !p.vfCurveSearchAdmission).length, 0); }
    if (flag === 'failActivation') assert.equal(r.state.activationCalls, 2);
    assert.equal(r.state.journal, true);
  }
});

test('real deferred operations refuse to restore over active or unknown profile', async () => {
  for (const unknown of [false, true]) {
    const r = await resultRig(); r.state.reject = true;
    if (unknown) r.state.unreadableProfiles = true;
    else { r.state.profiles = [{ id: 'existing', name: 'Existing', deviceKey: 'gpu' }]; r.state.active = 'existing'; }
    const result = await r.run();
    assert.equal(result.transaction.kind, 'write-error'); assert.equal(result.transaction.restored, false);
    assert.equal(result.transaction.profileActive, true); assert.equal(result.transaction.profileUnknown, unknown);
    assert.equal(r.state.writes.length, 0);
  }
});

test('real deferred operations report an unverified restore', async () => {
  const r = await resultRig();
  // A scalar refusal after the VF write leaves a changed curve to restore.
  r.selected.vramMhz = 10;
  r.state.corruptRestore = true;
  const old = r.state;
  old.rejectVram = true;
  const result = await r.run();
  assert.equal(result.transaction.kind, 'write-error');
  assert.equal(result.transaction.restored, false);
});


test('real core result checks each per-control response before saving', async () => {
  const r = await resultRig(); r.state.rejectCore = true;
  const result = await r.runCore();
  assert.equal(result.transaction.kind, 'write-error');
  assert.equal(result.transaction.restored, false);
  assert.equal(r.state.profiles.length, 0);
});

test('real VF result checks cleanup latch and captured identity before a curve write', async () => {
  for (const flag of ['latched', 'flipAfterRead']) {
    const r = await resultRig(); r.state[flag] = true;
    const result = await r.run();
    assert.equal(result.transaction.kind, 'write-error');
    assert.equal(r.state.writes.some(p => p.vfCurveSearchAdmission), false);
    assert.equal(r.state.profiles.length, 0);
  }
});


test('a cleanup-pending device response latches and prevents saving', async () => {
  const r = await resultRig(); r.state.responseCleanup = true;
  const result = await r.run();
  assert.equal(result.transaction.kind, 'write-error');
  assert.equal(r.state.latched, true);
  assert.equal(r.state.profiles.length, 0);
  assert.equal(r.state.journal, true);
});


test('a refused write does not attempt OC mode restoration', async () => {
  const r = await resultRig(); r.state.reject = true;
  const result = await r.run();
  assert.equal(result.transaction.kind, 'write-error');
  assert.equal(result.transaction.restored, false);
  assert.deepEqual(r.state.live.vfCurve, r.baselineCurve);
  assert.equal(r.state.journal, true);
});


test('a different GPU identity is rejected before the mode or settings change', async () => {
  const r = await resultRig(); r.state.selectedId = 2;
  await assert.rejects(r.run(), /GPU identity changed or is unavailable/);
  assert.equal(r.state.mode, 'stock'); assert.equal(r.state.writes.length, 0);
});


test('pending recovery remains blocked for active, unknown and inactive profile states', async () => {
  const r = await resultRig();
  r.state.profiles = [{ id: 'existing', name: 'Existing', deviceKey: 'gpu' }]; r.state.active = 'existing';
  assert.equal((await r.ops.recoverPendingResult(r.snapshot)).kind, 'blocked');
  r.state.unreadableProfiles = true;
  assert.equal((await r.ops.recoverPendingResult(r.snapshot)).kind, 'blocked');
  r.state.unreadableProfiles = false; r.state.active = null;
  assert.equal((await r.ops.recoverPendingResult(r.snapshot)).kind, 'blocked');
  assert.equal(r.state.writes.length, 0); assert.equal(r.state.journalCalls, 0);
});

test('pending recovery remains blocked even if the VF latch is cleared externally', async () => {
  const r = await resultRig(); r.state.latched = true;
  assert.equal((await r.ops.recoverPendingResult(r.snapshot)).kind, 'blocked');
  r.state.latched = false;
  assert.equal((await r.ops.recoverPendingResult(r.snapshot)).kind, 'blocked');
  assert.equal(r.state.writes.length, 0); assert.equal(r.state.journalCalls, 0);
});

test('a VF cleanup response cannot report automatic restore just because baseline already matches', async () => {
  const r = await resultRig(); r.state.responseCleanup = true;
  const result = await r.run();
  assert.equal(result.transaction.kind, 'write-error');
  assert.equal(result.transaction.restored, false);
  assert.equal(r.state.journal, true);
  assert.equal(r.state.writes.filter(p => !p.vfCurveSearchAdmission).length, 0);
});


test('stock recovery is unavailable regardless of profile and latch states', async () => {
  const r = await resultRig(); r.state.latched = true;
  r.state.profiles = [{ id: 'existing', name: 'Existing', deviceKey: 'gpu' }]; r.state.active = 'existing';
  assert.equal((await r.ops.recoverStock(r.snapshot)).ok, false);
  r.state.active = null; r.state.unreadableProfiles = true;
  assert.equal((await r.ops.recoverStock(r.snapshot)).ok, false);
  r.state.unreadableProfiles = false; r.state.latched = false;
  assert.equal((await r.ops.recoverStock(r.snapshot)).ok, false);
  assert.equal(r.state.writes.length, 0); assert.equal(r.state.journalCalls, 0);
});

test('stock recovery refuses writes when a profile activates concurrently', async () => {
  const r = await resultRig(); const attempt = r.ops.recoverStock(r.snapshot);
  r.state.profiles = [{ id: 'existing', name: 'Existing', deviceKey: 'gpu' }]; r.state.active = 'existing';
  assert.equal((await attempt).ok, false); assert.equal(r.state.writes.length, 0); assert.equal(r.state.journalCalls, 0);
});

test('baseline recovery refuses writes when a profile activates concurrently', async () => {
  const r = await resultRig(); const attempt = r.ops.recoverPendingResult(r.snapshot);
  r.state.profiles = [{ id: 'existing', name: 'Existing', deviceKey: 'gpu' }]; r.state.active = 'existing';
  assert.equal((await attempt).kind, 'blocked'); assert.equal(r.state.writes.length, 0); assert.equal(r.state.journalCalls, 0);
});

test('result apply checks for active or unknown profile before changing mode or writing', async () => {
  for (const unknown of [false, true]) {
    const r = await resultRig();
    if (unknown) r.state.unreadableProfiles = true;
    else { r.state.profiles = [{ id: 'existing', name: 'Existing', deviceKey: 'gpu' }]; r.state.active = 'existing'; }
    const result = await r.run();
    assert.equal(result.transaction.kind, 'write-error');
    assert.equal(r.state.mode, 'stock'); assert.equal(r.state.writes.length, 0);
  }
});


test('a dangling active profile mapping is unknown and cannot authorize recovery', async () => {
  const r = await resultRig(); r.state.active = 'missing';
  assert.equal((await r.ops.recoverPendingResult(r.snapshot)).kind, 'blocked');
  assert.equal((await r.ops.recoverStock(r.snapshot)).ok, false);
  assert.equal(r.state.writes.length, 0); assert.equal(r.state.journalCalls, 0);
});


test('stock recovery does not clear a latch on an absent native cleanup verdict', async () => {
  const r = await resultRig(); r.state.latched = true; r.state.omitCleanup = true;
  assert.equal((await r.ops.recoverStock(r.snapshot)).ok, false);
  assert.equal(r.state.latched, true); assert.equal(r.state.journalCalls, 0);
});


test('deferred recovery and stock reset perform no writes even when profiles appear inactive', async () => {
  const r = await resultRig();
  const outcome = await r.ops.recoverPendingResult(r.snapshot);
  assert.notEqual(outcome.kind, 'restored');
  assert.equal((await r.ops.recoverStock(r.snapshot)).ok, false);
  assert.equal(r.state.writes.length, 0); assert.equal(r.state.journalCalls, 0);
});

test('VF restore response records cleanup before rejection and a matching baseline cannot prove recovery', async () => {
  const r = await resultRig(); r.state.restoreCleanupFailure = true;
  r.state.live.vfCurve = structuredClone(requested);
  await assert.rejects(r.ops.restoreCapturedCurve(r.baselineCurve), /pre-run VF curve/);
  assert.equal(r.state.latched, true);
  assert.deepEqual(r.state.live.vfCurve, r.baselineCurve);
  assert.equal(await r.ops.verifyBaselineMatches(r.snapshot.baseline), false);
  assert.equal(r.state.journalCalls, 0);
});


test('restore response updates the real VF cleanup latch for true, false and absent flags', async () => {
  const { createDeferredResultOperations } = await import('../auto-oc-result-operations.ts');
  const { isVfCleanupLatched, recordVfCleanupFromEnvelope } = await import('./vf-apply-outcome.ts');
  const key = 'fake-restore-envelope-test';
  const base = [{ voltageV: .8, freqMhz: 900 }, { voltageV: 1, freqMhz: 1900 }];
  const other = [{ voltageV: .8, freqMhz: 1000 }, { voltageV: 1, freqMhz: 2000 }];
  let curve, flag, ok;
  const binding = { deviceId: 1, expectedTarget: { deviceKey: key }, caps: { deviceKey: key } };
  const ops = createDeferredResultOperations({
    api: { getCurrentSettings: async () => ({ vfCurve: curve, gpuFreqOffsetMhz: 0, gpuVoltOffsetV: 0 }) },
    currentBinding: () => binding, selection: () => ({ deviceId: 1, expectedTarget: binding.expectedTarget }),
    applyPatch: async patch => { curve = structuredClone(patch.vfCurve); return { result: { ok, perControl: { vfCurve: {
      ok, ...(flag === undefined ? {} : { cleanupPending: flag }),
    } } } }; },
    applyWithDeadline: async () => { throw Error('unexpected'); }, cleanupPending: isVfCleanupLatched,
    recordCleanup: (result, deviceKey) => recordVfCleanupFromEnvelope({
      ok: result.ok, errorCode: result.code ?? undefined, cleanupPending: result.cleanupPending ?? undefined,
      vfDiagnostic: result.vfDiagnostic ?? null,
    }, deviceKey),
    baselineMeanMhz: () => null,
  });
  recordVfCleanupFromEnvelope({ cleanupPending: false }, key);
  curve = other; flag = true; ok = false;
  await assert.rejects(ops.restoreCapturedCurve(base)); assert.equal(isVfCleanupLatched(key), true);
  curve = other; flag = undefined; ok = false;
  await assert.rejects(ops.restoreCapturedCurve(base)); assert.equal(isVfCleanupLatched(key), true);
  curve = other; flag = false; ok = true;
  await ops.restoreCapturedCurve(base); assert.equal(isVfCleanupLatched(key), false);
});


test('core activation keeps the captured curve but clears the journal once the mapping is proven', async () => {
  const r = await resultRig();
  const result = await r.runCore();
  assert.equal(result.transaction.kind, 'success'); assert.equal(result.journalCleared, true);
  assert.match(result.curveWarning, /activated profile owns the VF curve/);
  assert.doesNotMatch(result.curveWarning, /exclusive access|not restored/);
  assert.equal(r.state.writes.some(p => p.vfCurve), false);
  assert.equal(r.state.journalCalls, 1); assert.equal(r.state.journal, false);
  assert.equal(r.state.active, r.state.profiles[0].id);
  assert.equal(r.state.profiles[0].deviceName, 'Intel(R) Arc(TM) B580 Graphics',
    'the saved profile carries the owner label the profiles page renders');
});

test('a retained journal after a core apply is reported and retried without re-applying', async () => {
  const r = await resultRig(); r.state.failJournal = true;
  const result = await r.runCore();
  assert.equal(result.transaction.kind, 'success'); assert.equal(result.journalCleared, false);
  assert.match(result.curveWarning, /activated profile owns the VF curve/);
  assert.equal(r.state.journalCalls, 2); assert.equal(r.state.journal, true);
  const writes = r.state.writes.length;
  r.state.failJournal = false;
  assert.equal(await r.ops.retryJournalClear(), true);
  assert.equal(r.state.journalCalls, 3); assert.equal(r.state.journal, false);
  assert.equal(r.state.writes.length, writes);
  r.state.failJournal = true;
  assert.equal(await r.ops.retryJournalClear(), false);
  assert.equal(r.state.journalCalls, 5);
});

test('blocked recovery never writes even if the selected device changes concurrently', async () => {
  const r = await resultRig();
  const a = r.ops.recoverPendingResult(r.snapshot), b = r.ops.recoverStock(r.snapshot);
  r.state.selectedId = 2;
  assert.equal((await a).kind, 'blocked'); assert.equal((await b).ok, false);
  assert.equal(r.state.writes.length, 0); assert.equal(r.state.journalCalls, 0);
});
