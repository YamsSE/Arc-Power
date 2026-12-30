import test from 'node:test';
import assert from 'node:assert/strict';
import { autoOcArcSleepGate, autoOcCoreOffsetCapability, autoOcCoreOffsetUsable, autoOcRowBlocks, autoOcPreflight, composeAutoOcAdmissionRefusal, evaluateAutoOcSharedPreflight, evaluateAutoOcStageRows, readAutoOcFreshInputs, } from './auto-oc.ts';
import { autoOcLiveRunAllowed } from './auto-oc-gate.ts';
import { evaluateVfCurveTables, vfCurveRangeValid, vfRestoreMatches, } from './vf-scan.ts';
import { matchesVfCurveReference } from './vf-curve.ts';
const RANGE = {
    voltageMinV: 0.6,
    voltageMaxV: 1.4,
    freqMinMhz: 500,
    freqMaxMhz: 2600,
    maxPoints: 10,
};
const STOCK = [
    { voltageV: 0.8, freqMhz: 1000 },
    { voltageV: 0.9, freqMhz: 1800 },
    { voltageV: 1.0, freqMhz: 2400 },
];
const LIVE = STOCK.map((point) => ({ ...point }));
/** The 14 shared rows, in the exact order both tabs must render. */
const SHARED_ROWS = [
    ['b-series', 'B-series GPU'],
    ['discrete', 'Discrete GPU'],
    ['vf-curve', 'VF curve'],
    ['curve-range', 'Curve range'],
    ['stock-curve', 'STOCK curve'],
    ['live-curve', 'Live curve'],
    ['curve-reference', 'Curve reference'],
    ['zero-core-offsets', 'Zero core offsets'],
    ['fan-auto', 'Fan Auto'],
    ['no-active-profile', 'No active profile'],
    ['arc-sleep-idle', 'Arc Sleep idle'],
    ['stability-idle', 'Stability test idle'],
    ['elevated-host', 'Elevated host'],
    ['live-gate', 'Live gate'],
];
function baseInput(overrides = {}) {
    return {
        battlemage: true,
        autoTuningModel: 'B580',
        integrated: false,
        mobile: false,
        capsReadable: true,
        vfSupported: true,
        vfRange: RANGE,
        stockCurve: STOCK.map((point) => ({ ...point })),
        liveCurve: LIVE.map((point) => ({ ...point })),
        freqOffsetMhz: 0,
        voltOffsetV: 0,
        fanControl: true,
        fanMode: 'auto',
        activeProfile: false,
        arcSleepActive: false,
        arcSleepError: false,
        stabilityRunning: false,
        gate: { enabled: true, elevated: true },
        preview: false,
        cleanupPending: false,
        ...overrides,
    };
}
function row(input, id) {
    const found = evaluateAutoOcSharedPreflight(input).rows.find((entry) => entry.id === id);
    assert.ok(found, 'row ' + id + ' is present');
    return found;
}
test('vfCurveRangeValid rejects absent and malformed ranges', () => {
    assert.equal(vfCurveRangeValid(RANGE), true);
    assert.equal(vfCurveRangeValid(null), false);
    assert.equal(vfCurveRangeValid(undefined), false);
    assert.equal(vfCurveRangeValid({ ...RANGE, voltageMinV: Number.NaN }), false);
    assert.equal(vfCurveRangeValid({ ...RANGE, voltageMinV: 1.5 }), false);
    assert.equal(vfCurveRangeValid({ ...RANGE, freqMinMhz: 2601 }), false);
    assert.equal(vfCurveRangeValid({ ...RANGE, maxPoints: 1 }), false);
    assert.equal(vfCurveRangeValid({ ...RANGE, maxPoints: Number.POSITIVE_INFINITY }), false);
});
test('evaluateVfCurveTables never passes an absent, short or malformed curve', () => {
    const matching = evaluateVfCurveTables(RANGE, STOCK, LIVE);
    assert.deepEqual(matching, { rangeOk: true, stockOk: true, liveOk: true, referenceOk: true });
    assert.equal(evaluateVfCurveTables(null, STOCK, LIVE).stockOk, false);
    assert.equal(evaluateVfCurveTables(RANGE, null, LIVE).stockOk, false);
    assert.equal(evaluateVfCurveTables(RANGE, [], LIVE).stockOk, false);
    assert.equal(evaluateVfCurveTables(RANGE, [{ voltageV: 0.8, freqMhz: 1000 }], LIVE).stockOk, false);
    assert.equal(evaluateVfCurveTables(RANGE, [{ voltageV: Number.NaN, freqMhz: 1000 }, { voltageV: 0.9, freqMhz: 1800 }], LIVE).stockOk, false);
    assert.equal(evaluateVfCurveTables(RANGE, STOCK, [{ voltageV: 0.8, freqMhz: 1000 }, { voltageV: 0.7, freqMhz: 1800 }]).liveOk, false);
    // Out of the declared range is malformed, not merely divergent.
    assert.equal(evaluateVfCurveTables(RANGE, STOCK, [{ voltageV: 0.8, freqMhz: 1000 }, { voltageV: 1.5, freqMhz: 1800 }]).liveOk, false);
});
test('curve reference uses matchesVfCurveReference, not the looser restore match', () => {
    // A common 200 mV origin shift: the reference contract accepts it, the
    // restore comparison (a 150 mV tolerance) does not. The preflight must
    // follow the reference contract.
    const shifted = LIVE.map((point) => ({ ...point, voltageV: point.voltageV + 0.2 }));
    assert.equal(matchesVfCurveReference(STOCK, shifted), true);
    assert.equal(vfRestoreMatches(shifted, STOCK), false);
    assert.equal(evaluateVfCurveTables(RANGE, STOCK, shifted).referenceOk, true);
    const divergent = LIVE.map((point, index) => index === 1 ? { ...point, freqMhz: point.freqMhz + 100 } : { ...point });
    assert.equal(evaluateVfCurveTables(RANGE, STOCK, divergent).referenceOk, false);
});
test('VF retest exempts only a valid reference mismatch, never a simultaneous blocker', () => {
    const divergent = LIVE.map((point, index) => index === 1 ? { ...point, freqMhz: point.freqMhz + 100 } : { ...point });
    const mismatch = baseInput({ liveCurve: divergent });
    assert.equal(evaluateAutoOcSharedPreflight(mismatch).refusal?.code, 'reference-mismatch');
    assert.equal(evaluateAutoOcSharedPreflight(mismatch, true).refusal, null);
    assert.equal(evaluateAutoOcSharedPreflight({ ...mismatch, voltOffsetV: 0.05 }, true).refusal?.code, 'core-offsets');
    assert.equal(composeAutoOcAdmissionRefusal(null, evaluateAutoOcSharedPreflight(mismatch, true).refusal, true), null);
    assert.equal(composeAutoOcAdmissionRefusal({ code: 'vf-curve-custom', message: 'custom' }, evaluateAutoOcSharedPreflight({ ...mismatch, voltOffsetV: 0.05 }, true).refusal, true)?.code, 'core-offsets');
    assert.equal(evaluateAutoOcSharedPreflight({ ...mismatch, activeProfile: true }, true).refusal?.code, 'manual-profile-active');
    assert.equal(evaluateAutoOcSharedPreflight({ ...mismatch, liveCurve: null }, true).refusal?.code, 'invalid-live');
});
test('fresh admission fails closed on rejected reads and changed voltage or curve', async () => {
    const makeApi = () => ({
        getCurrentSettings: async () => ({ gpuFreqOffsetMhz: 0, gpuVoltOffsetV: 0, vfCurveDefault: STOCK, vfCurve: LIVE }),
        getCapabilities: async () => ({ vfCurveRange: RANGE }),
        autoOcGate: async () => ({ enabled: true, elevated: true }),
        profilesList: async () => ({ settings: {}, profiles: [] }),
        arcSleepStateGet: async () => ({ policy: null, status: 'disabled' }),
        stabilityRunStatus: async () => null,
        health: async () => ({ backend: 'mock' }),
        autoOcJournalGet: async () => null,
    });
    for (const method of ['getCurrentSettings', 'getCapabilities', 'autoOcGate', 'profilesList', 'arcSleepStateGet', 'stabilityRunStatus', 'health', 'autoOcJournalGet']) {
        const api = makeApi();
        api[method] = async () => { throw new Error('unavailable'); };
        await assert.rejects(() => readAutoOcFreshInputs(api, 0), /unavailable/, method);
    }
    for (const method of ['getCurrentSettings', 'getCapabilities', 'autoOcGate', 'profilesList', 'arcSleepStateGet', 'health', 'stabilityRunStatus', 'autoOcJournalGet']) {
        const api = makeApi();
        api[method] = async () => undefined;
        await assert.rejects(() => readAutoOcFreshInputs(api, 0), /unavailable/, method + ' missing payload');
    }
    for (const [method, value] of [
        ['stabilityRunStatus', { state: 'unknown' }],
        ['arcSleepStateGet', { status: 'unavailable', policy: null }],
        ['arcSleepStateGet', { policy: null }],
    ]) {
        const api = makeApi();
        api[method] = async () => value;
        await assert.rejects(() => readAutoOcFreshInputs(api, 0), /unavailable/, method + ' unproven status');
    }
    for (const [change, expected] of [
        [{ gpuVoltOffsetV: 0.05 }, 'core-offsets'],
        [{ vfCurve: LIVE.map((point, index) => index === 1 ? { ...point, freqMhz: point.freqMhz + 100 } : point) }, 'reference-mismatch'],
    ]) {
        const api = makeApi();
        const state = await api.getCurrentSettings();
        api.getCurrentSettings = async () => ({ ...state, ...change });
        const fresh = await readAutoOcFreshInputs(api, 0);
        const refusal = evaluateAutoOcSharedPreflight(baseInput({ freqOffsetMhz: fresh.state.gpuFreqOffsetMhz, voltOffsetV: fresh.state.gpuVoltOffsetV, stockCurve: fresh.state.vfCurveDefault, liveCurve: fresh.state.vfCurve })).refusal;
        assert.equal(refusal?.code, expected);
    }
    const fresh = await readAutoOcFreshInputs(makeApi(), 0);
    assert.equal(evaluateAutoOcSharedPreflight(baseInput({ freqOffsetMhz: fresh.state.gpuFreqOffsetMhz, voltOffsetV: fresh.state.gpuVoltOffsetV, stockCurve: fresh.state.vfCurveDefault, liveCurve: fresh.state.vfCurve })).refusal, null);
});
test('Arc Sleep error status is accepted by the fresh read so admission can refuse clearly', async () => {
    const api = {
        getCurrentSettings: async () => ({ gpuFreqOffsetMhz: 0, gpuVoltOffsetV: 0, vfCurveDefault: STOCK, vfCurve: LIVE }),
        getCapabilities: async () => ({ vfCurveRange: RANGE }),
        autoOcGate: async () => ({ enabled: true, elevated: true }),
        profilesList: async () => ({ settings: { arcSleep: { idleEnabled: false, adaptiveEnabled: false }, arcSleepJournal: null }, profiles: [] }),
        arcSleepStateGet: async () => ({ status: 'error', policy: null, message: 'Restore failed' }),
        stabilityRunStatus: async () => null,
        health: async () => ({ backend: 'mock' }),
        autoOcJournalGet: async () => null,
    };
    const fresh = await readAutoOcFreshInputs(api, 0);
    assert.equal(fresh.arcSleep.status, 'error');
    const gate = autoOcArcSleepGate({ snapshot: fresh.arcSleep, settings: fresh.profiles.settings });
    assert.deepEqual(gate, { active: false, error: true });
});
test('any enabled Arc Sleep policy, recovery state, or journal blocks even when released', () => {
    const disabledSettings = { arcSleep: { idleEnabled: false, adaptiveEnabled: false }, arcSleepJournal: null };
    const cases = [
        [{ snapshot: { status: 'ready', policy: null }, settings: { arcSleep: { idleEnabled: true } } }, true, false],
        [{ snapshot: { status: 'ready', policy: null }, settings: { arcSleep: { adaptiveEnabled: true } } }, true, false],
        [{ snapshot: { status: 'idle', policy: 'idle' }, settings: disabledSettings }, true, false],
        [{ snapshot: { status: 'adaptive', policy: 'adaptive' }, settings: null }, true, false],
        [{ snapshot: { status: 'ready', policy: null }, settings: { arcSleepJournal: { pending: null } } }, true, false],
        [{ snapshot: { status: 'recovery-pending', policy: null }, settings: disabledSettings }, true, false],
        [{ snapshot: { status: 'external-change', policy: null }, settings: null }, true, false],
        [{ snapshot: { status: 'error', policy: null }, settings: disabledSettings }, false, true],
        [{ snapshot: { status: 'disabled', policy: null }, settings: disabledSettings }, false, false],
        [{ snapshot: { status: 'ready', policy: null }, settings: disabledSettings }, false, false],
        [{ snapshot: null, settings: null }, false, false],
    ];
    for (const [input, active, error] of cases) {
        const gate = autoOcArcSleepGate(input);
        assert.deepEqual(gate, { active, error }, JSON.stringify(input));
    }
});
test('Arc Sleep error and active statuses are distinct refusals in both preflights', () => {
    const coreFacts = {
        battlemage: true, autoTuningModel: 'B580', integrated: false, mobile: false,
        offsetSupported: true, offsetRange: { min: -100, max: 200 }, liveOffsetMhz: 0,
        fanControl: true, fanMode: 'auto', activeProfile: false,
        arcSleepActive: false, arcSleepError: false, stabilityRunning: false,
    };
    const errorRefusal = autoOcPreflight({ ...coreFacts, arcSleepError: true });
    assert.equal(errorRefusal?.code, 'arc-sleep-error');
    assert.match(errorRefusal?.message ?? '', /^Arc Sleep reported an error\./);
    assert.ok((errorRefusal?.message ?? '').length <= 90, 'error refusal stays within the short-summary limit');
    assert.equal(autoOcPreflight({ ...coreFacts, arcSleepActive: true })?.code, 'arc-sleep-active');
    assert.equal(autoOcPreflight(coreFacts), null);

    const errorInput = baseInput({ arcSleepError: true });
    const errorShared = evaluateAutoOcSharedPreflight(errorInput);
    assert.equal(errorShared.refusal?.code, 'arc-sleep-error');
    assert.match(errorShared.refusal?.message ?? '', /^Arc Sleep reported an error\./);
    const errorRow = errorShared.rows.find((entry) => entry.id === 'arc-sleep-idle');
    assert.equal(errorRow?.state, 'not-ready');
    assert.equal(errorRow?.label, 'Arc Sleep error');

    const activeInput = baseInput({ arcSleepActive: true });
    const activeShared = evaluateAutoOcSharedPreflight(activeInput);
    assert.equal(activeShared.refusal?.code, 'arc-sleep-active');
    assert.equal(activeShared.rows.find((entry) => entry.id === 'arc-sleep-idle')?.state, 'not-ready');
    assert.equal(activeShared.rows.find((entry) => entry.id === 'arc-sleep-idle')?.label, 'Arc Sleep idle');
});
test('the shared checklist is exactly the fourteen rows in order and can all pass', () => {
    const result = evaluateAutoOcSharedPreflight(baseInput());
    assert.deepEqual(result.rows.map((entry) => [entry.id, entry.label]), SHARED_ROWS);
    assert.ok(result.rows.every((entry) => entry.state === 'ready'), 'every row is ready');
    assert.equal(result.refusal, null);
});
test('each shared row independently blocks admission', () => {
    const cases = [
        ['b-series', { battlemage: false }, 'not-b-series'],
        ['discrete', { integrated: true }, 'integrated-mobile'],
        ['vf-curve', { vfSupported: false }, 'no-vf-curve'],
        ['curve-range', { vfRange: null }, 'no-vf-range'],
        ['stock-curve', { stockCurve: null }, 'invalid-stock'],
        ['live-curve', { liveCurve: null }, 'invalid-live'],
        ['curve-reference', { liveCurve: LIVE.map((point, index) => index === 2 ? { ...point, freqMhz: point.freqMhz - 50 } : { ...point }) }, 'reference-mismatch'],
        ['zero-core-offsets', { voltOffsetV: 0.05 }, 'core-offsets'],
        ['fan-auto', { fanMode: 'manual' }, 'fan-not-auto'],
        ['no-active-profile', { activeProfile: true }, 'manual-profile-active'],
        ['arc-sleep-idle', { arcSleepActive: true }, 'arc-sleep-active'],
        ['stability-idle', { stabilityRunning: true }, 'stability-active'],
        ['elevated-host', { gate: { enabled: true, elevated: false } }, 'not-elevated'],
        ['live-gate', { gate: { enabled: false, elevated: true } }, 'gate'],
    ];
    for (const [id, override, code] of cases) {
        const input = baseInput(override);
        const result = evaluateAutoOcSharedPreflight(input);
        assert.notEqual(row(input, id).state, 'ready', id + ' is not ready');
        assert.equal(result.refusal?.code, code, id + ' refusal code');
    }
});
test('a mobile adapter blocks Discrete GPU', () => {
    assert.equal(row(baseInput({ mobile: true }), 'discrete').state, 'not-ready');
});
test('zero core offsets requires BOTH offsets readable and zero', () => {
    assert.equal(row(baseInput({ freqOffsetMhz: 25, voltOffsetV: 0 }), 'zero-core-offsets').state, 'not-ready');
    assert.equal(row(baseInput({ freqOffsetMhz: 0, voltOffsetV: 0.05 }), 'zero-core-offsets').state, 'not-ready');
    assert.equal(row(baseInput({ freqOffsetMhz: 0, voltOffsetV: null }), 'zero-core-offsets').state, 'unknown');
    assert.equal(row(baseInput({ freqOffsetMhz: null, voltOffsetV: 0 }), 'zero-core-offsets').state, 'unknown');
    assert.equal(evaluateAutoOcSharedPreflight(baseInput({ freqOffsetMhz: null, voltOffsetV: 0 })).refusal?.code, 'core-offsets-unknown');
});
test('unreadable capabilities are Unknown, never unsupported', () => {
    const input = baseInput({ capsReadable: false, vfRange: null });
    for (const id of ['vf-curve', 'curve-range', 'stock-curve', 'live-curve', 'curve-reference']) {
        assert.equal(row(input, id).state, 'unknown', id);
    }
    assert.equal(row(input, 'vf-curve').state, 'unknown');
});
test('an unavailable gate is Unknown on a live host and skipped in preview', () => {
    assert.equal(row(baseInput({ gate: null }), 'elevated-host').state, 'unknown');
    assert.equal(row(baseInput({ gate: null }), 'live-gate').state, 'unknown');
    assert.equal(evaluateAutoOcSharedPreflight(baseInput({ gate: null })).refusal?.code, 'not-elevated');
    const preview = baseInput({ gate: null, preview: true });
    assert.equal(row(preview, 'elevated-host').state, 'skipped');
    assert.equal(row(preview, 'live-gate').state, 'skipped');
});
test('preview exempts only Fan Auto, Elevated host and Live gate', () => {
    const input = baseInput({ preview: true, fanMode: 'manual', gate: { enabled: false, elevated: false } });
    assert.equal(row(input, 'fan-auto').state, 'skipped');
    assert.equal(row(input, 'elevated-host').state, 'skipped');
    assert.equal(row(input, 'live-gate').state, 'skipped');
    assert.equal(evaluateAutoOcSharedPreflight(input).refusal, null);
    // The VF predicates are never exempt in preview.
    const badCurve = baseInput({ preview: true, liveCurve: null });
    assert.equal(row(badCurve, 'live-curve').state, 'unknown');
    assert.equal(evaluateAutoOcSharedPreflight(badCurve).refusal?.code, 'invalid-live');
});
test('effective admission honors only the preview fan exemption', () => {
    const coreFacts = {
        battlemage: true, autoTuningModel: 'B580', integrated: false, mobile: false,
        offsetSupported: true, offsetRange: { min: -100, max: 200 }, liveOffsetMhz: 0,
        fanControl: true, fanMode: 'manual', activeProfile: false,
        arcSleepActive: false, stabilityRunning: false,
    };
    const evaluate = (preview, core = coreFacts, sharedOverrides = {}) => {
        const shared = evaluateAutoOcSharedPreflight(baseInput({ preview, fanMode: 'manual', ...sharedOverrides }));
        const refusal = composeAutoOcAdmissionRefusal(autoOcPreflight(core, preview), shared.refusal, false);
        return { shared, refusal, allowed: autoOcLiveRunAllowed({ preview, refusal, gateEnabled: true, hasTarget: true }) };
    };
    const preview = evaluate(true);
    assert.equal(preview.shared.rows.find((entry) => entry.id === 'fan-auto').state, 'skipped');
    assert.equal(preview.refusal, null);
    assert.equal(preview.allowed, true);
    const live = evaluate(false);
    assert.equal(live.shared.rows.find((entry) => entry.id === 'fan-auto').state, 'not-ready');
    assert.equal(live.refusal?.code, 'fan-not-auto');
    assert.equal(live.allowed, false);
    const profile = evaluate(true, { ...coreFacts, activeProfile: true }, { activeProfile: true });
    assert.equal(profile.refusal?.code, 'manual-profile-active');
    assert.equal(profile.allowed, false);
    const missingCurve = evaluate(true, coreFacts, { liveCurve: null });
    assert.equal(missingCurve.refusal?.code, 'invalid-live');
    assert.equal(missingCurve.allowed, false);
    assert.equal(autoOcPreflight(coreFacts)?.code, 'fan-not-auto', 'default callers remain live-safe');
});
test('the cleanup latch refuses before the table checks', () => {
    assert.equal(evaluateAutoOcSharedPreflight(baseInput({ cleanupPending: true })).refusal?.code, 'vf-cleanup-pending');
});
test('core offset capability needs support, a range and a finite positive maximum', () => {
    assert.equal(autoOcCoreOffsetCapability({ capsReadable: false, supported: true, range: { min: -100, max: 200 } }), null);
    assert.equal(autoOcCoreOffsetCapability({ capsReadable: true, supported: false, range: { min: -100, max: 200 } }), false);
    assert.equal(autoOcCoreOffsetCapability({ capsReadable: true, supported: true, range: null }), false);
    assert.equal(autoOcCoreOffsetCapability({ capsReadable: true, supported: true, range: { min: -100, max: 0 } }), false);
    assert.equal(autoOcCoreOffsetCapability({ capsReadable: true, supported: true, range: { min: -100, max: Number.POSITIVE_INFINITY } }), false);
    assert.equal(autoOcCoreOffsetCapability({ capsReadable: true, supported: true, range: { min: -100, max: 200 } }), true);
    assert.equal(autoOcCoreOffsetUsable(true, { min: -100, max: 200 }), true);
});
function stageRows(overrides = {}) {
    return evaluateAutoOcStageRows({
        capsReadable: true,
        offsetSupported: true,
        offsetRange: { min: -100, max: 200, step: 5 },
        powerLimitSupported: true,
        voltageSupported: true,
        liveOffsetMhz: 0,
        interruptedBlocked: false,
        ...overrides,
    });
}
function stageRow(overrides, label) {
    const found = stageRows(overrides).find((entry) => entry.label === label);
    assert.ok(found, label + ' is present');
    return found;
}
test('the Overclock-only rows are Core offset, Power limit, Voltage, Stock core', () => {
    assert.deepEqual(stageRows().map((entry) => entry.label), ['Core offset', 'Power limit', 'Voltage', 'Stock core']);
    assert.ok(stageRows().every((entry) => entry.state === 'ready'));
});
test('the Core offset row matches the finite-positive-max admission predicate', () => {
    const cases = [
        [{ capsReadable: false }, 'unknown'],
        [{ offsetSupported: false }, 'not-ready'],
        [{ offsetRange: null }, 'not-ready'],
        [{ offsetRange: { min: -100, max: 0 } }, 'not-ready'],
        [{ offsetRange: { min: -100, max: Number.POSITIVE_INFINITY } }, 'not-ready'],
        [{ offsetRange: { min: -100, max: 200 } }, 'ready'],
    ];
    for (const [override, state] of cases) {
        assert.equal(stageRow(override, 'Core offset').state, state, JSON.stringify(override));
    }
});
test('Power limit and Voltage are skipped only when the stage is unsupported', () => {
    assert.equal(stageRow({ powerLimitSupported: false }, 'Power limit').state, 'skipped');
    assert.equal(stageRow({ voltageSupported: false }, 'Voltage').state, 'skipped');
    assert.equal(stageRow({ powerLimitSupported: false }, 'Power limit').optional, true);
    // Unreadable capabilities are unknown, not "unsupported".
    assert.equal(stageRow({ capsReadable: false }, 'Power limit').state, 'unknown');
    assert.equal(stageRow({ capsReadable: false }, 'Voltage').state, 'unknown');
    assert.equal(autoOcRowBlocks(stageRow({ capsReadable: false }, 'Power limit')), false, 'optional unknown does not block');
});
test('Stock core is unknown when unreadable and blocks on a nonzero offset', () => {
    assert.equal(stageRow({ liveOffsetMhz: null }, 'Stock core').state, 'unknown');
    assert.equal(stageRow({ liveOffsetMhz: Number.NaN }, 'Stock core').state, 'unknown');
    assert.equal(stageRow({ liveOffsetMhz: 25 }, 'Stock core').state, 'not-ready');
    assert.equal(stageRow({ liveOffsetMhz: 0 }, 'Stock core').state, 'ready');
    assert.equal(autoOcRowBlocks(stageRow({ liveOffsetMhz: null }, 'Stock core')), true);
});
test('an interrupted restore adds the conditional Pre-sweep restore row', () => {
    assert.equal(stageRows({ interruptedBlocked: true }).length, 5);
    assert.equal(stageRow({ interruptedBlocked: true }, 'Pre-sweep restore verified').state, 'not-ready');
});
test('row blocking follows the state semantics', () => {
    assert.equal(autoOcRowBlocks({ label: 'x', state: 'ready' }), false);
    assert.equal(autoOcRowBlocks({ label: 'x', state: 'skipped' }), false);
    assert.equal(autoOcRowBlocks({ label: 'x', state: 'not-ready' }), true);
    assert.equal(autoOcRowBlocks({ label: 'x', state: 'unknown' }), true);
    assert.equal(autoOcRowBlocks({ label: 'x', state: 'unknown', optional: true }), false);
});
