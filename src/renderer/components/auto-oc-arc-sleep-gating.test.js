import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

const MODAL = new URL('./auto-oc-modal.ts', import.meta.url);
const source = readFileSync(MODAL, 'utf8');

test('Auto Tuning derives Arc Sleep gating from both the snapshot and persisted settings', () => {
    assert.match(source, /autoOcArcSleepGate\s*\(/);
    assert.doesNotMatch(source, /arcSleep\?\.policy === 'adaptive' \|\| arcSleep\?\.status === 'recovery-pending'/);
    const gateCalls = [...source.matchAll(/autoOcArcSleepGate\(\{/g)];
    assert.equal(gateCalls.length, 2, 'refresh and the final fresh snapshot both recompute the gate');
    assert.ok(source.includes('autoOcArcSleepGate({ snapshot: arcSleep, settings: profiles?.settings })'),
        'the initial refresh passes the live snapshot and profiles settings');
    assert.ok(source.includes('snapshot: finalInputs.arcSleep,\n            settings: finalInputs.profiles.settings,'),
        'the final snapshot check passes its own Arc Sleep snapshot and settings');
    assert.ok(source.includes('arcSleepActive = arcSleepGate.active;'));
    assert.ok(source.includes('arcSleepError = arcSleepGate.error;'));
    assert.ok(source.includes('arcSleepActive = finalArcSleepGate.active;'));
    assert.ok(source.includes('arcSleepError = finalArcSleepGate.error;'));
});

test('the modal forwards Arc Sleep error state into facts and the shared preflight', () => {
    assert.match(source, /arcSleepError,\n      stabilityRunning,/);
    assert.match(source, /arcSleepError: facts\.arcSleepError === true,/);
});
