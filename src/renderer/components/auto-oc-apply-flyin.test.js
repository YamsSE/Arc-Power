
import test from 'node:test';
import assert from 'node:assert/strict';
import { createApplyFlyin, createRecoveryExit } from './auto-oc-apply-flyin.ts';

// Small DOM fake; no browser, process, or application is launched.
class FakeElement {
  constructor(tag) { this.tag = tag; this.children = []; this.dataset = {}; this.events = {}; this.hidden = false; this.disabled = false; this.textContent = ''; this.attributes = {}; }
  getAttribute(name) { return this.attributes[name] ?? null; }
  focus() { globalThis.document.activeElement = this; }
  append(...items) { this.children.push(...items); }
  replaceChildren(...items) { this.children = items; }
  setAttribute(name, value) { this.attributes[name] = String(value); this[name] = value; }
  addEventListener(name, callback) { this.events[name] = callback; }
  remove() {}
  contains(node) { return this === node || this.children.some(child => typeof child !== 'string' && child.contains(node)); }
  click() { if (!this.hidden && !this.disabled) { this.focus(); this.events.click?.(); } }
}
globalThis.HTMLButtonElement = FakeElement;
function find(root, cls) {
  if (root.className?.split(' ').includes(cls)) return root;
  for (const child of root.children ?? []) {
    if (typeof child !== 'string') { const found = find(child, cls); if (found) return found; }
  }
  return null;
}
test('recovery exit requires confirmation, offers no dead retry/reset controls, and cancels cleanly', () => {
  const prior = globalThis.document; globalThis.document = { createElement: tag => new FakeElement(tag) };
  try {
    let left = 0;
    let view;
    const state = { mode: 'vf', outcome: 'error', status: '', error: 'profile state unknown', preview: false,
      profileActive: true, errorKind: 'restore-failed', leaveConfirmation: false,
      comparison: { rows: [], safeNotes: [], safeAvailable: false } };
    const update = () => { state.leaveConfirmation = exit.confirmation; view.update(state); };
    const exit = createRecoveryExit(() => { left++; }, update);
    view = createApplyFlyin({ dismiss() {}, apply() {}, retryApply() {},
      leaveRecovery() { exit.request(); },
      cancelLeave() { exit.cancel(); }
    });
    update();
    assert.equal(find(view.panel, 'auto-oc-flyin-retry-restore'), null);
    assert.equal(find(view.panel, 'auto-oc-flyin-reset'), null);
    const leave = find(view.panel, 'auto-oc-flyin-leave-recovery');
    const cancel = find(view.panel, 'auto-oc-flyin-cancel-leave');
    leave.click(); assert.equal(leave.textContent, 'Leave without restoring');
    cancel.click(); assert.equal(leave.textContent, 'Leave for recovery'); assert.equal(left, 0);
    assert.equal(globalThis.document.activeElement, leave);
    leave.click(); leave.click(); assert.equal(left, 1);
  } finally { globalThis.document = prior; }
});


test('result comparison is semantic, links the safer warning, and prioritizes tested settings', () => {
  const prior = globalThis.document; globalThis.document = { createElement: tag => new FakeElement(tag), activeElement: null };
  try {
    let choice = null;
    const view = createApplyFlyin({ dismiss() {}, apply(kind) { choice = kind; }, retryApply() {}, leaveRecovery() {}, cancelLeave() {} });
    const comparison = { rows: [{ label: 'Core', stock: '0 MHz', exact: '+150 MHz', safe: '+125 MHz', safeUnchanged: false }],
      safeNotes: ['Not re-tested.'], safeAvailable: true, safeDisabledReason: null };
    view.update({ mode: 'core', comparison, outcome: 'pending', status: '', error: null, preview: false, profileActive: false, leaveConfirmation: false, errorKind: 'none' });
    const table = find(view.panel, 'auto-oc-flyin-table');
    assert.equal(table.tag, 'table');
    assert.deepEqual(table.children[0].children[0].children.map(cell => cell.textContent), ['Setting', 'Before test', 'Tested', 'Safer step']);
    assert.equal(table.children[1].children[0].children[0].getAttribute('scope'), 'row');
    const exact = find(view.panel, 'auto-oc-flyin-apply-exact'), safe = find(view.panel, 'auto-oc-flyin-apply-safe');
    assert.match(exact.className, /btn-primary/); assert.doesNotMatch(safe.className, /btn-primary/);
    assert.match(safe.getAttribute('aria-describedby'), /auto-oc-flyin-safe-warning/);
    assert.equal(find(view.panel, 'auto-oc-flyin-footnote').textContent, 'Safer step not re-tested');
    assert.equal(table.children[0].children[0].children[3].getAttribute('aria-describedby'), 'auto-oc-flyin-safe-warning');
    exact.click(); assert.equal(choice, 'exact');
    safe.click(); assert.equal(choice, 'safe');
    assert.equal(find(view.panel, 'auto-oc-flyin-leave-recovery').hidden, false);
    assert.doesNotMatch(find(view.panel, 'auto-oc-flyin-note').textContent, /dismiss to restore/i);
  } finally { globalThis.document = prior; }
});

test('busy, preview and blocked errors expose truthful state and preserve the reason', () => {
  const prior = globalThis.document; globalThis.document = { createElement: tag => new FakeElement(tag), activeElement: null };
  try {
    const view = createApplyFlyin({ dismiss() {}, apply() {}, retryApply() {}, leaveRecovery() {}, cancelLeave() {} });
    const state = { mode: 'vf', comparison: { rows: [], safeNotes: [], safeAvailable: false, safeDisabledReason: 'No safer step is available.' },
      outcome: 'pending', status: '', error: null, preview: true, profileActive: false, leaveConfirmation: false, errorKind: 'none' };
    view.update(state);
    assert.equal(find(view.panel, 'auto-oc-flyin-apply-exact').disabled, true);
    assert.match(find(view.panel, 'auto-oc-flyin-note').textContent, /preview/i);
    assert.equal(find(view.panel, 'auto-oc-flyin-dismiss').hidden, false);
    view.update({ ...state, preview: false, outcome: 'applying' });
    assert.equal(view.panel.getAttribute('aria-busy'), 'true');
    view.update({ ...state, preview: false, outcome: 'error', errorKind: 'restore-failed', error: 'Driver refused: detailed reason', profileActive: true });
    assert.equal(find(view.panel, 'auto-oc-flyin-error').textContent, 'Driver refused: detailed reason');
    assert.equal(find(view.panel, 'auto-oc-flyin-retry-restore'), null);
    assert.equal(find(view.panel, 'auto-oc-flyin-reset'), null);
    assert.equal(find(view.panel, 'auto-oc-flyin-leave-recovery').hidden, false);
  } finally { globalThis.document = prior; }
});


test('disabled safer option explains why and focus moves when an action becomes unavailable', () => {
  const prior = globalThis.document; globalThis.document = { createElement: tag => new FakeElement(tag), activeElement: null };
  try {
    const view = createApplyFlyin({ dismiss() {}, apply() {}, retryApply() {}, leaveRecovery() {}, cancelLeave() {} });
    const state = { mode: 'core', comparison: { rows: [], safeNotes: [], safeAvailable: false, safeDisabledReason: 'Already at the safest step.' },
      outcome: 'pending', status: '', error: null, preview: false, profileActive: false, leaveConfirmation: false, errorKind: 'none' };
    view.update(state);
    const reason = find(view.panel, 'auto-oc-flyin-reason');
    const exact = find(view.panel, 'auto-oc-flyin-apply-exact');
    assert.match(reason.textContent, /safest step/);
    assert.equal(find(view.panel, 'auto-oc-flyin-apply-safe').disabled, true);
    exact.focus();
    view.update({ ...state, outcome: 'error', errorKind: 'restore-failed', error: 'Restore unavailable.' });
    assert.equal(globalThis.document.activeElement, find(view.panel, 'auto-oc-flyin-leave-recovery'));
    view.panel.focus();
    view.update({ ...state, outcome: 'error', errorKind: 'restore-failed', error: 'Restore unavailable.' });
    assert.equal(globalThis.document.activeElement, find(view.panel, 'auto-oc-flyin-leave-recovery'));
  } finally { globalThis.document = prior; }
});


test('save and journal errors retain the cause without offering an unsafe retry', () => {
  const prior = globalThis.document; globalThis.document = { createElement: tag => new FakeElement(tag), activeElement: null };
  try {
    const view = createApplyFlyin({ dismiss() {}, apply() {}, retryApply() {}, leaveRecovery() {}, cancelLeave() {} });
    const error = 'Journal could not be cleared. The next boot may attempt recovery.\nDriver detail: access denied.';
    view.update({ mode: 'vf', comparison: { rows: [], safeNotes: [], safeAvailable: true }, outcome: 'error',
      status: 'Cleanup pending.', error, preview: false, profileActive: true, leaveConfirmation: false, errorKind: 'save-failed' });
    const alert = find(view.panel, 'auto-oc-flyin-error');
    assert.equal(alert.textContent, error);
    assert.ok(view.panel.children.indexOf(alert) < view.panel.children.indexOf(find(view.panel, 'auto-oc-flyin-table-scroll')));
    assert.equal(find(view.panel, 'auto-oc-flyin-retry-apply').hidden, true);
    assert.equal(find(view.panel, 'auto-oc-flyin-leave-recovery').hidden, false);
  } finally { globalThis.document = prior; }
});


test('result actions expose a distinct theme-aware focus-visible ring', async () => {
  const { readFile } = await import('node:fs/promises');
  const css = await readFile(new URL('../styles.css', import.meta.url), 'utf8');
  assert.match(css, /\.auto-oc-flyin-actions \.btn:focus-visible\s*\{[^}]*outline:\s*3px solid var\(--text\)/);
  assert.match(css, /\.auto-oc-flyin-actions \.btn:focus-visible\s*\{[^}]*outline-offset:\s*2px/);
});
