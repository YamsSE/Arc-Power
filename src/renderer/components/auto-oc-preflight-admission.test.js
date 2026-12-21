import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { composeAutoOcAdmissionRefusal } from '../pure/auto-oc.ts';
const MODAL = new URL('./auto-oc-modal.ts', import.meta.url);
const source = readFileSync(MODAL, 'utf8');
/** The modal's admission decision: core first, then the shared predicates. */
function admissionRefusal(shared, core) {
    return (retest) => composeAutoOcAdmissionRefusal(core, shared, !!retest?.vfCurve);
}
const invalidLive = { code: 'invalid-live', message: 'Live VF curve is not a valid table.' };
const referenceMismatch = { code: 'reference-mismatch', message: 'Live VF curve differs from STOCK. Refresh it first.' };
const customCurve = { code: 'vf-curve-custom', message: 'Custom VF curve blocks Core Offset. Reset the curve to stock first.' };
const notStock = { code: 'not-stock', message: 'Reset the GPU to stock (0 MHz) first.' };
const noElevation = { code: 'not-elevated', message: 'VF Auto Tuning needs an elevated Arc Power host.' };
test('a shared predicate blocks even when the core preflight passes', () => {
    assert.deepEqual(admissionRefusal(invalidLive, null)(null), invalidLive);
    assert.deepEqual(admissionRefusal(noElevation, null)(null), noElevation);
    assert.equal(admissionRefusal(null, null)(null), null);
});
test('the core refusal keeps first-refusal priority', () => {
    assert.deepEqual(admissionRefusal(invalidLive, notStock)(null), notStock);
});
test('a VF retest is exempt only from the two curve-divergence refusals', () => {
    const retest = { vfCurve: [{ voltageV: 0.8, freqMhz: 1000 }, { voltageV: 0.9, freqMhz: 1800 }] };
    assert.equal(admissionRefusal(null, customCurve)(retest), null);
    assert.deepEqual(admissionRefusal(referenceMismatch, customCurve)(retest), referenceMismatch);
    assert.deepEqual(admissionRefusal(referenceMismatch, null)(retest), referenceMismatch);
    assert.deepEqual(admissionRefusal(invalidLive, customCurve)(retest), invalidLive);
    assert.deepEqual(admissionRefusal(referenceMismatch, notStock)(retest), notStock);
    assert.deepEqual(admissionRefusal(noElevation, customCurve)(retest), noElevation);
    // Without a retest candidate the divergence still blocks (a fresh run).
    assert.deepEqual(admissionRefusal(referenceMismatch, customCurve)(null), customCurve);
    assert.deepEqual(admissionRefusal(referenceMismatch, null)(null), referenceMismatch);
});
test('both the pre-consent and the post-consent admission use the composed refusal', () => {
    assert.equal([...source.matchAll(/admissionRefusal\(retest\)/g)].length, 4, 'pre-consent, post-refresh, latest state, and final snapshot');
    assert.doesNotMatch(source, /refusal\?\.code === 'vf-curve-custom'/);
    const refreshAt = source.indexOf('await refresh(true);', source.indexOf('async function run(): Promise<void>'));
    const freshAt = source.indexOf('const freshRefusal = admissionRefusal(retest)');
    const runningAt = source.indexOf('running = true;', source.indexOf('async function run(): Promise<void>'));
    assert.ok(refreshAt > 0 && freshAt > refreshAt && runningAt > freshAt, 'fresh check sits between refresh and writes');
    const finalAt = source.indexOf('const finalRefusal = admissionRefusal(retest)');
    const runnerAt = source.indexOf('const final = await runAutoOc(', runningAt);
    assert.ok(finalAt > runningAt && runnerAt > finalAt, 'final snapshot check precedes the sweep runner');
});
test('the Overclock checklist composes the shared rows and the OC-only rows', () => {
    assert.match(source, /\.\.\.\(sharedPreflight\?\.rows \?\? \[\]\)/);
    assert.match(source, /\.\.\.evaluateAutoOcStageRows\(\{/);
    // The summary is derived from effective admission, not from the row count alone.
    assert.match(source, /preflightSection\(\s*checks, admissionRefusal\(\),/);
});
test('the VF capture path reuses the shared range predicate', () => {
    assert.match(source, /vfCurveRangeValid\(range\)/);
    assert.doesNotMatch(source, /function vfRangeOk\(/);
});
