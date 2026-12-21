import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

const read = (path) => readFileSync(new URL(path, import.meta.url), 'utf8');
const modal = read('./auto-oc-modal.ts');
const app = read('../app.ts');

function section(text, start, end) {
  const from = text.indexOf(start);
  assert.ok(from >= 0, 'section start exists: ' + start);
  const to = text.indexOf(end, from + start.length);
  assert.ok(to > from, 'section end exists: ' + end);
  return text.slice(from, to);
}

/** Strip the click handlers a render function legitimately installs. */
const withoutClickHandlers = (body) => body.replace(/onClick: \(\) => void (run|runUndervolt)\(\)/g, '');

test('VF cancellation adapter propagates host cancellation errors', () => {
  const adapter = section(modal, 'cancelSession: async (id)', 'applyCurve: async');
  assert.match(adapter, /await runnerActions\.cancel\(id\)/);
  assert.doesNotMatch(adapter, /api\.stabilityRunCancel\(id\)/);
  assert.doesNotMatch(adapter, /\.catch\(/);
});

test('deferred write failure copy is honest and post-write mismatch cannot retry', () => {
  const body = section(modal, "if (transaction.kind === 'write-error') {", '} else {');
  assert.match(body, /The pre-test settings were not automatically restored\./);
  assert.match(body, /transaction\.restored \? ' ' \+ APPLY_FAILED_RESTORED_MESSAGE/);
  assert.match(body, /!transaction\.postWriteMismatch/);
});

test('opening with an interrupted notice never starts a runner', () => {
  const refresh = section(modal, 'async function refresh(requireFresh = false): Promise<boolean> {', 'function applyPatch(');
  const paint = section(modal, 'function paint(): void {', 'function resultLine(');
  const alert = section(modal, 'function interruptedAlertSection(): HTMLElement | null {', 'function paint(): void {');
  for (const body of [refresh, paint, alert]) {
    const bare = withoutClickHandlers(body);
    assert.doesNotMatch(bare, /\brun\(\)/, 'no run() invocation outside a click handler');
    assert.doesNotMatch(bare, /runUndervolt\(/, 'no runUndervolt() invocation outside a click handler');
    assert.doesNotMatch(bare, /stabilityRunStart\(/, 'no Stability start from render');
  }
});

test('the interrupted copy offers only paths that exist and no recovered retest in phase one', () => {
  assert.match(modal, /Retesting recovered settings is not supported yet\./);
  assert.match(modal, /Re-run to continue\./);
  assert.match(modal, /No re-test is offered until the restore is verified\./);
  assert.match(modal, /Re-check GPU/);
  assert.doesNotMatch(modal, /Re-test last verified settings|rows\.push\(retestButton\(/);
  assert.match(modal, /if \(freshPath\) \{\s*rows\.push\(el\('p', \{ class: 'auto-oc-modal-note auto-oc-rerun-note'/);
  // The restored notice stays a quiet status; the failed one is an assertive alert.
  assert.match(modal, /dataset: \{ outcome: 'restored' \},\s*role: 'status'/);
  assert.match(modal, /dataset: \{ outcome: 'failed' \},\s*role: 'alert'/);
  // app.ts points at the recovery card's now host-backed Reset, never at a
  // permanently disabled control.
  assert.match(app, /Open Auto Tuning to re-check or reset this GPU\./);
  assert.doesNotMatch(app, /then Reset before starting again/);
});

test('Re-check is busy-aware, only offered while unavailable, and announces its result', () => {
  const button = section(modal, 'function recheckButton(): HTMLElement | null {', 'async function recheckGpu()');
  assert.match(button, /if \(offsetStatus !== 'unavailable'\) return null;/);
  assert.match(button, /'aria-busy': capsRecheckBusy \? 'true' : undefined/);
  assert.match(button, /disabled: capsRecheckBusy/);
  assert.match(modal, /capsRecheckAnnouncement = autoOcRecheckAnnouncement\(result, offsetStatus\)/);
  // The announced result renders as a status line, and focus handling keeps
  // the button on failure / moves to Run when it disappears.
  assert.match(modal, /class: 'auto-oc-recheck-status', role: 'status'/);
  const focus = section(modal, 'function focusAfterRecheck(): void {', 'function phaseOneRetest()');
  assert.match(focus, /if \(recheck && !\(recheck as HTMLButtonElement\)\.disabled\) \{ recheck\.focus\(\); return; \}/);
  assert.match(focus, /querySelector<HTMLElement>\('\.auto-oc-run'\)/);
  assert.match(focus, /runButton\.focus\(\)/);
});


test('the fly-in final action runs the shared host transaction and never a renderer write', () => {
  assert.match(modal, /reset: \(\) => \{ void resetPendingResult\(\); \}/);
  // The merged kind is chosen from the resolved active mapping; the id is a hint.
  assert.match(modal, /kind: activeId \? 'both' : 'reset'/);
  assert.match(modal, /recoveryTransactionRequest\(\{/);
  assert.match(modal, /await api\.recoveryTransaction\(pending\.snapshot\.deviceId, request\)/);
  // A proven reply repaints the value columns from the authoritative read.
  assert.match(modal, /resetComparisonRows\(pending\.comparison\.rows, reply\?\.state \?\? null, pending\.snapshot\.units\)/);
  // The two-step leave state is gone, not hidden.
  assert.doesNotMatch(modal, /createRecoveryExit|leaveConfirmation|leaveRecovery|cancelLeave/);
});

test('a proven recovery reply clears the VF latch and a latched retry is not offered', () => {
  const reset = section(modal, 'async function resetPendingResult(): Promise<void> {', 'function vfCleanupPendingNow(');
  const success = section(reset, 'if (outcome.success) {', '} else if (ui.busy) {');
  // Only the proven-success branch records the recovery; every refusal,
  // timeout or unproven read keeps the latch.
  assert.match(success, /recordVfRecoveryReply\(outcome, pending\.snapshot\.deviceKey\)/);
  assert.match(success, /syncVfLatchActive\(pending\.snapshot\.deviceKey\)/);
  assert.equal((reset.match(/recordVfRecoveryReply\(/g) ?? []).length, 1);
  const update = section(modal, 'function updatePendingFlyin(): void {', 'function focusPendingFlyin(): void {');
  assert.match(update, /isVfCleanupLatched\(pendingResult\.snapshot\.deviceKey\)/);
});

test('the modal re-reads caps through the bounded helper and the pure tri-state', () => {
  assert.match(modal, /await readAutoOcCapsWithRetry<Capabilities>\(/);
  assert.match(modal, /offsetStatus = autoOcOffsetStatus\(\{/);
  assert.match(modal, /function phaseOneRetest\(\): RetestCandidate \| null \{ return null; \}/);
  assert.match(modal, /const retest = phaseOneRetest\(\)/);
  assert.doesNotMatch(modal, /autoOcRetestCandidate\(\{|autoOcRetestAllowed\(\{|retestTuple\s*=\s*candidate/);
  // A late caps result is never painted for a closed modal or another device.
  assert.match(modal, /if \(closed\) return true;/);
});
