
import test from 'node:test';
import assert from 'node:assert/strict';
import { buildComparison, columnForAction, createApplyFlyin, resetComparisonRows } from './auto-oc-apply-flyin.ts';

// Small DOM fake; no browser, process, or application is launched.
class FakeClassList {
  constructor(host) { this.host = host; }
  names() { return new Set((this.host.className ?? '').split(/\s+/).filter(Boolean)); }
  toggle(name, force) {
    const names = this.names();
    const on = force === undefined ? !names.has(name) : Boolean(force);
    if (on) names.add(name); else names.delete(name);
    this.host.className = [...names].join(' ');
    return on;
  }
  contains(name) { return this.names().has(name); }
}
class FakeElement {
  constructor(tag) {
    this.tag = tag; this.children = []; this.dataset = {}; this.events = {};
    this.hidden = false; this.disabled = false; this.textContent = ''; this.attributes = {};
    this.className = ''; this.classList = new FakeClassList(this); this.focusVisible = false;
  }
  getAttribute(name) { return this.attributes[name] ?? null; }
  matches(selector) { return selector === ':focus-visible' ? this.focusVisible : false; }
  focus() {
    globalThis.document.activeElement = this;
    this.events.focus?.({ type: 'focus', target: this });
  }
  append(...items) { this.children.push(...items); }
  replaceChildren(...items) { this.children = items; }
  setAttribute(name, value) { this.attributes[name] = String(value); this[name] = value; }
  addEventListener(name, callback) { this.events[name] = callback; }
  remove() {}
  contains(node) { return this === node || this.children.some(child => typeof child !== 'string' && child.contains(node)); }
  dispatch(name) { this.events[name]?.({ type: name, target: this }); }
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
function collect(root, predicate, out = []) {
  if (predicate(root)) out.push(root);
  for (const child of root.children ?? []) {
    if (typeof child !== 'string') collect(child, predicate, out);
  }
  return out;
}
const columnNodes = (view, column) => collect(view.panel, node => node.dataset?.column === column);
const linkedNodes = view => collect(view.panel, node => node.classList?.contains('is-linked'));
const linkedColumns = view => [...new Set(linkedNodes(view).map(node => node.dataset.column))];

const COLUMN_ROWS = [
  { id: 'core', label: 'Core', stock: '0 MHz', exact: '+150 MHz', safe: '+125 MHz', safeUnchanged: false },
  { id: 'voltage', label: 'Voltage', stock: '0 mV', exact: '-50 mV', safe: '-25 mV', safeUnchanged: false },
];

const idleReset = (overrides = {}) => ({
  available: true, reason: null, busy: false, done: false, message: null, rows: null, ...overrides,
});

test('VF safer action identifies stock and custom before-test curves without changing its target', () => {
  const stock = [{ voltageV: 0.9, freqMhz: 3210 }];
  const custom = [{ voltageV: 0.88, freqMhz: 3210 }];
  const other = [{ voltageV: 0.87, freqMhz: 3210 }];
  const winner = [{ voltageV: 0.83, freqMhz: 3200 }];
  let choice = null;
  const { view, state, restore } = flyinFixture({ apply(kind) { choice = kind; } }, 'vf');
  try {
    const snapshot = { mode: 'vf', units: { pl: { toDisplay: v => v }, vram: { toDisplay: v => v } },
      baseline: { powerLimitW: null, vfCurve: custom }, vfCurveDefault: stock, preRunVramMhz: null };
    const status = { winner, voltageDeltaMv: 71, winnerVramMhz: null, vramIncluded: false,
      vramTracked: false, vramStepMhz: null, vramFloorMhz: null, winnerMeanMhz: 3200 };
    const safe = find(view.panel, 'auto-oc-flyin-apply-safe');
    for (const [curve, label, note] of [
      [stock, 'Apply safer step (stock)', /stock curve\. No intermediate rung was accepted/i],
      [custom, 'Apply safer step (before-test curve)', /before-test curve\. No intermediate rung was accepted/i],
      [other, 'Apply safer step', null],
    ]) {
      const comparison = buildComparison(snapshot, { ...status, stepBackCurve: curve });
      view.update({ ...state, comparison });
      assert.equal(safe.textContent, label);
      assert.equal(safe.hidden, false);
      assert.equal(safe.disabled, false);
      assert.deepEqual(comparison.safeTarget.vfCurve, curve);
      const warning = find(view.panel, 'auto-oc-flyin-footnote').textContent;
      assert.match(warning, /Safer step not re-tested/);
      if (note) assert.match(warning, note);
      else assert.doesNotMatch(warning, /no intermediate rung was accepted/i);
      choice = null;
      safe.click();
      assert.equal(choice, 'safe');
    }
  } finally { restore(); }
});

function flyinFixture(handlers = {}, mode = 'core') {
  const prior = globalThis.document;
  globalThis.document = { createElement: tag => new FakeElement(tag), activeElement: null };
  const view = createApplyFlyin({ dismiss() {}, apply() {}, retryApply() {}, retryJournal() {}, closeResult() {}, reset() {}, ...handlers });
  const state = { mode, outcome: 'pending', status: '', error: null, preview: false,
    profileActive: false, reset: idleReset(), errorKind: 'none', retryAvailable: false, cleanupPending: false,
    comparison: { rows: COLUMN_ROWS, safeNotes: [], safeAvailable: true, safeDisabledReason: null } };
  view.update(state);
  return { view, state, restore: () => { globalThis.document = prior; } };
}
test('the final reset action is always present, always last, and never a two-step leave', () => {
  const { view, state, restore } = flyinFixture();
  try {
    const units = { vram: { toDisplay: v => v, toRaw: v => v } };
    const states = [
      state,
      { ...state, preview: true },
      { ...state, outcome: 'applying' },
      { ...state, outcome: 'error', errorKind: 'restore-failed', error: 'restore failed', profileActive: true },
      { ...state, reset: idleReset({ done: true, rows: resetComparisonRows(COLUMN_ROWS, { gpuFreqOffsetMhz: 0 }, units) }) },
      { ...state, reset: idleReset({ busy: true, message: 'Recovery is still running' }) },
    ];
    for (const next of states) {
      view.update(next);
      const actions = find(view.panel, 'auto-oc-flyin-actions');
      const last = actions.children[actions.children.length - 1];
      assert.equal(last.className.includes('auto-oc-flyin-reset'), true);
      assert.equal(last.hidden, false);
      assert.equal(last.textContent, 'Reset to Defaults');
    }
    // The two-step leave surface is gone, not merely hidden.
    assert.equal(find(view.panel, 'auto-oc-flyin-leave-recovery'), null);
    assert.equal(find(view.panel, 'auto-oc-flyin-cancel-leave'), null);
    assert.equal(find(view.panel, 'auto-oc-flyin-leave-warning'), null);
  } finally { restore(); }
});

test('Reset to Defaults asks inline first and an unavailable action explains why', () => {
  let resets = 0;
  const { view, state, restore } = flyinFixture({ reset() { resets++; } });
  try {
    const reset = find(view.panel, 'auto-oc-flyin-reset');
    const confirmRow = find(view.panel, 'auto-oc-flyin-reset-confirm-row');
    assert.equal(confirmRow.hidden, true);
    reset.click();
    assert.equal(resets, 0, 'the first click only asks');
    assert.equal(reset.hidden, true);
    assert.equal(confirmRow.hidden, false);
    find(view.panel, 'auto-oc-flyin-reset-cancel').click();
    assert.equal(reset.hidden, false);
    assert.equal(confirmRow.hidden, true);
    assert.equal(resets, 0);
    reset.click();
    find(view.panel, 'auto-oc-flyin-reset-confirm').click();
    assert.equal(resets, 1, 'only the confirmed action runs');
    assert.equal(confirmRow.hidden, true);
    view.update({ ...state, reset: idleReset({ available: false, reason: 'Reset is unavailable in preview - no GPU writes.' }) });
    assert.equal(reset.disabled, true);
    assert.match(find(view.panel, 'auto-oc-flyin-reset-reason').textContent, /preview/);
    reset.click();
    assert.equal(resets, 1, 'a disabled action never runs');
    assert.equal(confirmRow.hidden, true);
  } finally { restore(); }
});

test('an error state with no other action keeps one enabled exit', () => {
  let closes = 0;
  const { view, state, restore } = flyinFixture({ closeResult() { closes++; } });
  try {
    view.update({ ...state, outcome: 'error', errorKind: 'restore-failed', error: 'unavailable',
      reset: idleReset({ available: false, reason: 'Reset is unavailable.' }), retryAvailable: false, cleanupPending: false });
    const close = find(view.panel, 'auto-oc-flyin-close-result');
    assert.equal(close.hidden, false);
    assert.equal(close.disabled, false);
    close.click();
    assert.equal(closes, 1);
    // Any other enabled action hides it - the reset here.
    view.update({ ...state, outcome: 'error', errorKind: 'restore-failed', error: 'unavailable' });
    assert.equal(close.hidden, true);
    // A retry counts as an available action too.
    view.update({ ...state, outcome: 'error', errorKind: 'apply-failed', error: 'unavailable',
      reset: idleReset({ available: false }), retryAvailable: true });
    assert.equal(close.hidden, true);
    // It never appears outside an error state.
    view.update({ ...state, outcome: 'pending' });
    assert.equal(close.hidden, true);
  } finally { restore(); }
});

test('a proven reset paints stock in all three value columns, keeps the table and allows closing', () => {
  const units = { vram: { toDisplay: v => v * 1000, toRaw: v => v / 1000 } };
  const rows = [
    { id: 'core', label: 'Core offset', stock: '+10 MHz', exact: '+150 MHz', safe: '+125 MHz', safeUnchanged: false, applicable: true },
    { id: 'voltage', label: 'Voltage offset', stock: '+5 mV', exact: '-50 mV', safe: 'Same', safeUnchanged: true, applicable: true },
    { id: 'power', label: 'Power limit', stock: '100 W', exact: '120 W', safe: 'Same', safeUnchanged: true, applicable: true },
    { id: 'vram', label: 'VRAM clock', stock: '1000 MHz', exact: '1200 MHz', safe: 'Same', safeUnchanged: true, applicable: true },
    { id: 'vf', label: 'VF curve', stock: '1900 MHz \u00b7 0 mV', exact: '2000 MHz \u00b7 -50 mV', safe: 'Same', safeUnchanged: true, applicable: true },
  ];
  const stock = {
    gpuFreqOffsetMhz: 0, gpuVoltOffsetV: 0, powerLimitW: 100,
    vramFreqOffsetGts: 1, vfCurve: [{ voltageV: 0.8, freqMhz: 1900 }],
  };
  const resetRows = resetComparisonRows(rows, stock, units);
  assert.deepEqual(resetRows.map(row => [row.stock, row.exact, row.safe]), [
    ['0 MHz', '0 MHz', '0 MHz'],
    ['0 mV', '0 mV', '0 mV'],
    ['100 W', '100 W', '100 W'],
    ['1000 MHz', '1000 MHz', '1000 MHz'],
    ['1900 MHz \u00b7 0 mV', '1900 MHz \u00b7 0 mV', '1900 MHz \u00b7 0 mV'],
  ]);
  // An unprovable value is an honest dash, never the pre-reset number.
  const partial = resetComparisonRows(rows, { gpuFreqOffsetMhz: 0 }, units);
  assert.equal(partial[0].exact, '0 MHz');
  for (const row of partial.slice(1)) assert.equal(row.exact, '--');
  assert.deepEqual(resetComparisonRows(rows, null, units).map(row => row.exact), Array(rows.length).fill('--'));

  const { view, state, restore } = flyinFixture();
  try {
    view.update({ ...state, comparison: { ...state.comparison, rows }, reset: idleReset({ done: true, rows: resetRows }) });
    assert.equal(find(view.panel, 'auto-oc-flyin-status').textContent, 'Reset to defaults.');
    const dismiss = find(view.panel, 'auto-oc-flyin-dismiss');
    assert.equal(dismiss.hidden, false);
    assert.equal(dismiss.textContent, 'Close');
    assert.equal(dismiss.disabled, false);
    assert.equal(find(view.panel, 'auto-oc-flyin-table').children.length, 2);
  } finally { restore(); }
});

test('a refused reset keeps the journal visible and never claims stock', () => {
  const { view, state, restore } = flyinFixture();
  try {
    view.update({ ...state, outcome: 'error', errorKind: 'restore-failed',
      error: 'An active profile was found; use Deactivate & Revert.', reset: idleReset() });
    assert.notEqual(find(view.panel, 'auto-oc-flyin-status').textContent, 'Reset to defaults.');
    assert.match(find(view.panel, 'auto-oc-flyin-error').textContent, /active profile/);
    assert.equal(find(view.panel, 'auto-oc-flyin-reset').disabled, false);
    assert.equal(find(view.panel, 'auto-oc-flyin-table').children[1].children[0].children[2].textContent, '+150 MHz');
    assert.equal(find(view.panel, 'auto-oc-flyin-footnote').hidden, false);
  } finally { restore(); }
});

test('a timed-out reset stays aria-busy, shows Recovery is still running and never retries itself', () => {
  let resets = 0;
  const { view, state, restore } = flyinFixture({ reset() { resets++; } });
  try {
    view.update({ ...state, reset: idleReset({ busy: true, message: 'Recovery is still running' }) });
    assert.equal(view.panel.getAttribute('aria-busy'), 'true');
    assert.equal(find(view.panel, 'auto-oc-flyin-status').textContent, 'Recovery is still running');
    const reset = find(view.panel, 'auto-oc-flyin-reset');
    assert.equal(reset.disabled, true);
    assert.equal(reset.getAttribute('aria-busy'), 'true');
    reset.click();
    assert.equal(resets, 0);
  } finally { restore(); }
});

test('the reset action and stock repaint are identical in Overclock and Undervolt modes', () => {
  const units = { vram: { toDisplay: v => v, toRaw: v => v } };
  for (const mode of ['core', 'vf']) {
    const { view, state, restore } = flyinFixture({}, mode);
    try {
      view.update({ ...state, reset: idleReset({
        done: true,
        rows: resetComparisonRows(state.comparison.rows,
          { gpuFreqOffsetMhz: 0, vfCurve: [{ voltageV: 0.8, freqMhz: 1900 }] }, units),
      }) });
      assert.equal(find(view.panel, 'auto-oc-flyin-status').textContent, 'Reset to defaults.', mode);
      assert.equal(find(view.panel, 'auto-oc-flyin-reset').textContent, 'Reset to Defaults', mode);
    } finally { restore(); }
  }
});


test('result comparison is semantic, links the safer warning, and prioritizes tested settings', () => {
  const prior = globalThis.document; globalThis.document = { createElement: tag => new FakeElement(tag), activeElement: null };
  try {
    let choice = null;
    const view = createApplyFlyin({ dismiss() {}, apply(kind) { choice = kind; }, retryApply() {}, reset() {} });
    const comparison = { rows: [{ label: 'Core', stock: '0 MHz', exact: '+150 MHz', safe: '+125 MHz', safeUnchanged: false }],
      safeNotes: ['Not re-tested.'], safeAvailable: true, safeDisabledReason: null };
    view.update({ mode: 'core', comparison, outcome: 'pending', status: '', error: null, preview: false, profileActive: false, reset: idleReset(), errorKind: 'none' });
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
    assert.equal(find(view.panel, 'auto-oc-flyin-reset').hidden, false);
    assert.doesNotMatch(find(view.panel, 'auto-oc-flyin-note').textContent, /dismiss to restore/i);
  } finally { globalThis.document = prior; }
});

test('busy, preview and blocked errors expose truthful state and preserve the reason', () => {
  const prior = globalThis.document; globalThis.document = { createElement: tag => new FakeElement(tag), activeElement: null };
  try {
    const view = createApplyFlyin({ dismiss() {}, apply() {}, retryApply() {}, reset() {} });
    const state = { mode: 'vf', comparison: { rows: [], safeNotes: [], safeAvailable: false, safeDisabledReason: 'No safer step is available.' },
      outcome: 'pending', status: '', error: null, preview: true, profileActive: false, reset: idleReset(), errorKind: 'none' };
    view.update(state);
    assert.equal(find(view.panel, 'auto-oc-flyin-apply-exact').disabled, true);
    assert.match(find(view.panel, 'auto-oc-flyin-note').textContent, /preview/i);
    assert.equal(find(view.panel, 'auto-oc-flyin-dismiss').hidden, false);
    view.update({ ...state, preview: false, outcome: 'applying' });
    assert.equal(view.panel.getAttribute('aria-busy'), 'true');
    view.update({ ...state, preview: false, outcome: 'error', errorKind: 'restore-failed', error: 'Driver refused: detailed reason', profileActive: true });
    assert.equal(find(view.panel, 'auto-oc-flyin-error').textContent, 'Driver refused: detailed reason');
    assert.equal(find(view.panel, 'auto-oc-flyin-retry-restore'), null);
    assert.equal(find(view.panel, 'auto-oc-flyin-reset').hidden, false);
  } finally { globalThis.document = prior; }
});


test('disabled safer option explains why and focus moves when an action becomes unavailable', () => {
  const prior = globalThis.document; globalThis.document = { createElement: tag => new FakeElement(tag), activeElement: null };
  try {
    const view = createApplyFlyin({ dismiss() {}, apply() {}, retryApply() {}, reset() {} });
    const state = { mode: 'core', comparison: { rows: [], safeNotes: [], safeAvailable: false, safeDisabledReason: 'Already at the safest step.' },
      outcome: 'pending', status: '', error: null, preview: false, profileActive: false, reset: idleReset(), errorKind: 'none' };
    view.update(state);
    const reason = find(view.panel, 'auto-oc-flyin-reason');
    const exact = find(view.panel, 'auto-oc-flyin-apply-exact');
    assert.match(reason.textContent, /safest step/);
    assert.equal(find(view.panel, 'auto-oc-flyin-apply-safe').disabled, true);
    exact.focus();
    view.update({ ...state, outcome: 'error', errorKind: 'restore-failed', error: 'Restore unavailable.' });
    assert.equal(globalThis.document.activeElement, find(view.panel, 'auto-oc-flyin-reset'));
    view.panel.focus();
    view.update({ ...state, outcome: 'error', errorKind: 'restore-failed', error: 'Restore unavailable.' });
    assert.equal(globalThis.document.activeElement, find(view.panel, 'auto-oc-flyin-reset'));
  } finally { globalThis.document = prior; }
});


test('a retained journal offers one dedicated retry that never re-applies', () => {
  let journals = 0, applies = 0;
  const { view, state, restore } = flyinFixture({ retryJournal() { journals++; }, retryApply() { applies++; } });
  try {
    view.update({ ...state, outcome: 'error', errorKind: 'save-failed', error: 'Cleanup pending.',
      profileActive: true, retryAvailable: false, cleanupPending: true });
    const retry = find(view.panel, 'auto-oc-flyin-retry-journal');
    assert.equal(retry.hidden, false);
    assert.equal(retry.disabled, false);
    assert.equal(find(view.panel, 'auto-oc-flyin-retry-apply').hidden, true);
    retry.click();
    assert.equal(journals, 1);
    assert.equal(applies, 0);
    view.update({ ...state, outcome: 'pending' });
    assert.equal(retry.hidden, true);
  } finally { restore(); }
});

test('Retry Apply follows the owner verdict: write errors without an active profile', () => {
  let retries = 0;
  const { view, state, restore } = flyinFixture({ retryApply() { retries++; } });
  try {
    view.update({ ...state, outcome: 'error', errorKind: 'restore-failed', error: 'write failed',
      retryAvailable: true, profileActive: false });
    const retry = find(view.panel, 'auto-oc-flyin-retry-apply');
    assert.equal(retry.hidden, false);
    assert.equal(retry.disabled, false);
    retry.click();
    assert.equal(retries, 1);
    view.update({ ...state, outcome: 'error', errorKind: 'restore-failed', error: 'write failed',
      retryAvailable: true, profileActive: true });
    assert.equal(retry.disabled, true);
    view.update({ ...state, outcome: 'error', errorKind: 'restore-failed', error: 'write failed',
      retryAvailable: false, profileActive: false });
    assert.equal(retry.hidden, true);
  } finally { restore(); }
});

test('save and journal errors retain the cause without offering an unsafe retry', () => {
  const prior = globalThis.document; globalThis.document = { createElement: tag => new FakeElement(tag), activeElement: null };
  try {
    const view = createApplyFlyin({ dismiss() {}, apply() {}, retryApply() {}, reset() {} });
    const error = 'Journal could not be cleared. The next boot may attempt recovery.\nDriver detail: access denied.';
    view.update({ mode: 'vf', comparison: { rows: [], safeNotes: [], safeAvailable: true }, outcome: 'error',
      status: 'Cleanup pending.', error, preview: false, profileActive: true, reset: idleReset(), errorKind: 'save-failed' });
    const alert = find(view.panel, 'auto-oc-flyin-error');
    assert.equal(alert.textContent, error);
    assert.ok(view.panel.children.indexOf(alert) < view.panel.children.indexOf(find(view.panel, 'auto-oc-flyin-table-scroll')));
    assert.equal(find(view.panel, 'auto-oc-flyin-retry-apply').hidden, true);
    assert.equal(find(view.panel, 'auto-oc-flyin-reset').hidden, false);
  } finally { globalThis.document = prior; }
});


test('result actions expose a distinct theme-aware focus-visible ring', async () => {
  const { readFile } = await import('node:fs/promises');
  const css = await readFile(new URL('../styles.css', import.meta.url), 'utf8');
  assert.match(css, /\.auto-oc-flyin-actions \.btn:focus-visible\s*\{[^}]*outline:\s*3px solid var\(--text\)/);
  assert.match(css, /\.auto-oc-flyin-actions \.btn:focus-visible\s*\{[^}]*outline-offset:\s*2px/);
});

test('columnForAction maps apply actions to their result column and exits to none', () => {
  assert.equal(columnForAction('exact'), 'tested');
  assert.equal(columnForAction('retry'), 'tested');
  assert.equal(columnForAction('safe'), 'safer');
  assert.equal(columnForAction('exit'), null);
});

test('hovering an apply action links one whole column and leaving clears it', () => {
  const { view, restore } = flyinFixture();
  try {
    const exact = find(view.panel, 'auto-oc-flyin-apply-exact');
    const safe = find(view.panel, 'auto-oc-flyin-apply-safe');
    assert.deepEqual(linkedNodes(view), []);
    exact.dispatch('pointerenter');
    const tested = columnNodes(view, 'tested');
    assert.equal(tested.length, COLUMN_ROWS.length + 1); // header + one cell per row
    assert.ok(tested.every(node => node.classList.contains('is-linked')));
    assert.ok(columnNodes(view, 'safer').every(node => !node.classList.contains('is-linked')));
    exact.dispatch('pointerleave');
    assert.deepEqual(linkedNodes(view), []);
    safe.dispatch('pointerenter');
    assert.ok(columnNodes(view, 'safer').every(node => node.classList.contains('is-linked')));
    assert.ok(columnNodes(view, 'tested').every(node => !node.classList.contains('is-linked')));
    exact.dispatch('pointerenter');
    assert.deepEqual(linkedColumns(view), ['tested']);
    safe.dispatch('pointerleave');
    assert.deepEqual(linkedColumns(view), ['tested']);
    exact.dispatch('pointerleave');
    assert.deepEqual(linkedNodes(view), []);
  } finally { restore(); }
});

test('keyboard focus-visible links the same column and blur clears it', () => {
  const { view, restore } = flyinFixture();
  try {
    const exact = find(view.panel, 'auto-oc-flyin-apply-exact');
    exact.focus();
    assert.deepEqual(linkedNodes(view), []); // pointer-style focus is not focus-visible
    exact.focusVisible = true;
    exact.dispatch('focus');
    assert.ok(columnNodes(view, 'tested').every(node => node.classList.contains('is-linked')));
    exact.dispatch('blur');
    assert.deepEqual(linkedNodes(view), []);
    const safe = find(view.panel, 'auto-oc-flyin-apply-safe');
    safe.focusVisible = true;
    safe.focus();
    assert.deepEqual(linkedColumns(view), ['safer']);
    safe.dispatch('blur');
    assert.deepEqual(linkedNodes(view), []);
  } finally { restore(); }
});

test('exit actions link no value column and clear an active link', () => {
  const { view, restore } = flyinFixture();
  try {
    const exact = find(view.panel, 'auto-oc-flyin-apply-exact');
    const reset = find(view.panel, 'auto-oc-flyin-reset');
    assert.equal(reset.dataset.columnLink, undefined);
    exact.dispatch('pointerenter');
    assert.deepEqual(linkedColumns(view), ['tested']);
    reset.focusVisible = true;
    reset.focus();
    assert.deepEqual(linkedNodes(view), []);
    exact.dispatch('pointerenter');
    reset.dispatch('pointerenter');
    assert.deepEqual(linkedNodes(view), []);
    for (const cls of ['auto-oc-flyin-dismiss', 'auto-oc-flyin-reset']) {
      assert.equal(find(view.panel, cls).dataset.columnLink, undefined);
    }
  } finally { restore(); }
});

test('a re-render keeps the link on the rebuilt column cells', () => {
  const { view, state, restore } = flyinFixture();
  try {
    const exact = find(view.panel, 'auto-oc-flyin-apply-exact');
    exact.dispatch('pointerenter');
    view.update({ ...state, status: 'Applying...' });
    const tested = columnNodes(view, 'tested');
    assert.equal(tested.length, COLUMN_ROWS.length + 1);
    assert.ok(tested.every(node => node.classList.contains('is-linked')));
    assert.deepEqual(linkedColumns(view), ['tested']);
  } finally { restore(); }
});

test('a link clears when its action becomes unavailable', () => {
  const { view, state, restore } = flyinFixture();
  try {
    const exact = find(view.panel, 'auto-oc-flyin-apply-exact');
    exact.dispatch('pointerenter');
    assert.deepEqual(linkedColumns(view), ['tested']);
    view.update({ ...state, outcome: 'error', errorKind: 'restore-failed', error: 'Restore unavailable.', profileActive: true });
    assert.deepEqual(linkedNodes(view), []);
  } finally { restore(); }
});

test('column link styling is one bright shared fill, token-based, transient, and motion-safe', async () => {
  const { readFile } = await import('node:fs/promises');
  const css = await readFile(new URL('../styles.css', import.meta.url), 'utf8');
  assert.doesNotMatch(css, /\.auto-oc-flyin-table \.auto-oc-flyin-tested\s*\{/);
  assert.match(css, /\.auto-oc-flyin-table \[data-column\]\.is-linked\s*\{[^}]*background:\s*color-mix\(in srgb, var\(--accent\) 24%, transparent\)/);
  assert.doesNotMatch(css, /\[data-column="(?:tested|safer)"\]\.is-linked/);
  assert.match(css, /@media \(prefers-reduced-motion: reduce\)\s*\{[\s\S]*?\.auto-oc-flyin-table \[data-column\]\s*\{\s*transition:\s*none;\s*\}/);
});

test('column linking is identical in Overclock and Undervolt modes', () => {
  for (const mode of ['core', 'vf']) {
    const { view, restore } = flyinFixture({}, mode);
    try {
      assert.equal(find(view.panel, 'auto-oc-flyin-badge').textContent, mode === 'core' ? 'Overclock' : 'Undervolt');
      const exact = find(view.panel, 'auto-oc-flyin-apply-exact');
      const safe = find(view.panel, 'auto-oc-flyin-apply-safe');
      exact.dispatch('pointerenter');
      assert.deepEqual(linkedColumns(view), ['tested'], mode);
      exact.dispatch('pointerleave');
      safe.dispatch('pointerenter');
      assert.deepEqual(linkedColumns(view), ['safer'], mode);
      safe.dispatch('pointerleave');
      assert.deepEqual(linkedNodes(view), [], mode);
      exact.focusVisible = true;
      exact.focus();
      assert.deepEqual(linkedColumns(view), ['tested'], mode + ' focus-visible');
      exact.dispatch('blur');
      assert.deepEqual(linkedNodes(view), [], mode + ' blur');
    } finally { restore(); }
  }
});
