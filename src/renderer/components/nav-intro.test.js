import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import {
  NAV_INTRO_CLASS_HINT,
  NAV_INTRO_CLASS_OPENING,
  NAV_INTRO_CLASS_RETRACTING,
  NAV_INTRO_HINT_CLASS,
  runNavIntro,
} from './nav-intro.ts';

class FakeClassList {
  constructor() { this.names = new Set(); }
  add(...names) { for (const name of names) this.names.add(name); }
  remove(...names) { for (const name of names) this.names.delete(name); }
  contains(name) { return this.names.has(name); }
}

class FakeElement {
  constructor(tag = 'div') {
    this.tagName = tag.toUpperCase();
    this.classList = new FakeClassList();
    this.style = {
      values: new Map(),
      setProperty: (key, value) => this.style.values.set(key, value),
      removeProperty: (key) => this.style.values.delete(key),
    };
    this.children = [];
    this.attributes = {};
    this.textContent = '';
    this.className = '';
    this.offsetWidth = 100;
    this.listeners = new Map();
    this.parent = null;
    this.removed = false;
    this.rect = { width: 184, height: 600 };
    this.items = [];
    this.handle = null;
  }
  setAttribute(name, value) { this.attributes[name] = String(value); }
  getAttribute(name) { return this.attributes[name] ?? null; }
  append(...nodes) {
    for (const node of nodes) {
      this.children.push(node);
      if (node && typeof node === 'object') node.parent = this;
    }
  }
  remove() {
    this.removed = true;
    if (this.parent) this.parent.children = this.parent.children.filter((child) => child !== this);
    this.parent = null;
  }
  addEventListener(type, listener) {
    const list = this.listeners.get(type) ?? [];
    list.push(listener);
    this.listeners.set(type, list);
  }
  removeEventListener(type, listener) {
    this.listeners.set(type, (this.listeners.get(type) ?? []).filter((fn) => fn !== listener));
  }
  dispatch(type, event = {}) {
    for (const listener of this.listeners.get(type) ?? []) listener({ type, target: this, ...event });
  }
  querySelectorAll() { return this.items; }
  querySelector() { return this.handle; }
  getBoundingClientRect() { return this.rect; }
}

function listenerHost() {
  const listeners = new Map();
  return {
    addEventListener(type, listener) {
      const list = listeners.get(type) ?? [];
      list.push(listener);
      listeners.set(type, list);
    },
    removeEventListener(type, listener) {
      listeners.set(type, (listeners.get(type) ?? []).filter((fn) => fn !== listener));
    },
    dispatch(type, event = {}) {
      for (const listener of listeners.get(type) ?? []) listener({ type, ...event });
    },
    listenerCount: () => [...listeners.values()].reduce((sum, list) => sum + list.length, 0),
  };
}

function fakeDocument({ theme = 'classic', hidden = false, visibilityState = 'visible', modal = null } = {}) {
  const host = listenerHost();
  return {
    documentElement: { dataset: { theme } },
    hidden,
    visibilityState,
    body: new FakeElement('body'),
    createElement: (tag) => new FakeElement(tag),
    querySelector: () => modal,
    ...host,
  };
}

function fakeWindow({ reducedMotion = false } = {}) {
  let clock = 0;
  let nextId = 1;
  const timers = new Map();
  return {
    matchMedia: (query) => ({ matches: reducedMotion && query.includes('prefers-reduced-motion') }),
    setTimeout(callback, delay) {
      const id = nextId++;
      timers.set(id, { callback, at: clock + delay });
      return id;
    },
    clearTimeout(id) { timers.delete(id); },
    advance(ms) {
      const target = clock + ms;
      for (;;) {
        const due = [...timers.entries()]
          .filter(([, timer]) => timer.at <= target)
          .sort((a, b) => a[1].at - b[1].at || a[0] - b[0]);
        if (!due.length) break;
        const [id, timer] = due[0];
        timers.delete(id);
        clock = timer.at;
        timer.callback();
      }
      clock = target;
    },
    pending: () => timers.size,
  };
}

function fixture(overrides = {}) {
  const doc = fakeDocument(overrides.document);
  const win = fakeWindow(overrides.window);
  const sidebar = new FakeElement('aside');
  if (overrides.rect) sidebar.rect = overrides.rect;
  sidebar.items = overrides.items ?? [new FakeElement('a'), new FakeElement('a')];
  sidebar.handle = new FakeElement('div');
  const saves = [];
  const run = runNavIntro({
    document: doc,
    window: win,
    sidebar,
    currentVersion: overrides.currentVersion ?? '1.4.2',
    seenVersion: overrides.seenVersion,
    compactSidebar: overrides.compactSidebar,
    changelogOpen: overrides.changelogOpen,
    saveSeen: async (version) => { saves.push(version); },
  });
  return { doc, win, sidebar, saves, run };
}

const hintOf = (sidebar) => sidebar.children.find((child) => child.className === NAV_INTRO_HINT_CLASS) ?? null;

test('classic nav plays the full timeline and marks the version only at the end', async () => {
  const { win, sidebar, saves, run } = fixture();
  assert.equal(run.decision.action, 'play');
  assert.equal(run.decision.variant, 'welcome');
  assert.equal(run.decision.hint, 'narrow');
  assert.equal(sidebar.classList.contains(NAV_INTRO_CLASS_RETRACTING), true);
  assert.equal(sidebar.classList.contains(NAV_INTRO_CLASS_OPENING), false);
  assert.deepEqual(saves, [], 'nothing is written while the intro plays');

  win.advance(439);
  assert.equal(sidebar.classList.contains(NAV_INTRO_CLASS_OPENING), false);
  win.advance(1);
  assert.equal(sidebar.classList.contains(NAV_INTRO_CLASS_RETRACTING), false);
  assert.equal(sidebar.classList.contains(NAV_INTRO_CLASS_OPENING), true);
  assert.equal(hintOf(sidebar), null);

  win.advance(180); // 620 ms
  const hint = hintOf(sidebar);
  assert.ok(hint, 'hint appears near the resize handle');
  assert.equal(hint.textContent, 'Drag to narrow');
  assert.equal(hint.getAttribute('aria-hidden'), 'true');
  assert.equal(sidebar.classList.contains(NAV_INTRO_CLASS_HINT), true);

  win.advance(779);
  assert.deepEqual(saves, []);
  win.advance(1); // 1400 ms
  assert.deepEqual(saves, ['1.4.2']);
  assert.equal(sidebar.classList.contains(NAV_INTRO_CLASS_OPENING), false);
  assert.equal(hint.removed, true);
  assert.equal(win.pending(), 0);
  await run.promise;
});

test('compact sidebar hints widen instead of narrow', () => {
  const { win, sidebar } = fixture({ compactSidebar: true });
  win.advance(620);
  assert.equal(hintOf(sidebar)?.textContent, 'Drag to widen');
});

test('update variant has no hint', () => {
  const { win, sidebar } = fixture({ seenVersion: '1.4.1' });
  assert.equal(sidebar.classList.contains(NAV_INTRO_CLASS_RETRACTING), true);
  win.advance(1400);
  assert.equal(hintOf(sidebar), null);
  assert.equal(sidebar.classList.contains(NAV_INTRO_CLASS_HINT), false);
});

test('reduced motion marks immediately and never animates', async () => {
  const { win, sidebar, saves, run } = fixture({ window: { reducedMotion: true } });
  assert.equal(run.decision.action, 'skip');
  assert.equal(run.decision.markSeen, true);
  assert.deepEqual(saves, ['1.4.2']);
  assert.equal(sidebar.classList.contains(NAV_INTRO_CLASS_RETRACTING), false);
  assert.equal(win.pending(), 0);
  await run.promise;
});

test('reduced motion does not consume the marker when the intro is deferred', async () => {
  const cases = [
    { document: { modal: new FakeElement('div') } },
    { document: { hidden: true } },
    { rect: { width: 0, height: 0 } },
  ];
  for (const overrides of cases) {
    const { run, saves } = fixture({ ...overrides, window: { reducedMotion: true } });
    assert.equal(run.decision.action, 'skip');
    assert.equal(run.decision.markSeen, false);
    assert.deepEqual(saves, []);
    await run.promise;
  }
});

test('modal, hidden document and zero-size nav defer without marking', async () => {
  const cases = [
    { document: { modal: new FakeElement('div') } },
    { document: { hidden: true } },
    { document: { visibilityState: 'hidden' } },
    { rect: { width: 0, height: 0 } },
  ];
  for (const overrides of cases) {
    const { win, sidebar, saves, run } = fixture(overrides);
    assert.equal(run.decision.action, 'skip');
    assert.equal(run.decision.markSeen, false);
    assert.deepEqual(saves, []);
    assert.equal(sidebar.classList.contains(NAV_INTRO_CLASS_RETRACTING), false);
    assert.equal(win.pending(), 0);
    await run.promise;
  }
});

test('an open changelog dialog defers the intro', () => {
  const { run, saves } = fixture({ changelogOpen: true });
  assert.equal(run.decision.action, 'skip');
  assert.deepEqual(saves, []);
});

test('already-seen versions skip without writing', () => {
  for (const seenVersion of ['1.4.2', '2.0.0']) {
    const { run, saves } = fixture({ seenVersion });
    assert.equal(run.decision.action, 'skip');
    assert.deepEqual(saves, []);
  }
});

test('dock themes get no intro', async () => {
  for (const theme of ['dark', 'midnight', 'light', 'red', 'yellow']) {
    const { win, sidebar, saves, run } = fixture({ document: { theme } });
    assert.equal(sidebar.classList.contains(NAV_INTRO_CLASS_RETRACTING), false, theme);
    assert.deepEqual(saves, [], theme);
    assert.equal(win.pending(), 0, theme);
    await run.promise;
  }
});

test('Escape, pointerdown on the nav and explicit cancel never mark', async () => {
  {
    const { doc, win, sidebar, saves, run } = fixture();
    doc.dispatch('keydown', { key: 'Escape' });
    assert.equal(sidebar.classList.contains(NAV_INTRO_CLASS_RETRACTING), false);
    assert.equal(win.pending(), 0);
    win.advance(2000);
    assert.deepEqual(saves, []);
    await run.promise;
  }
  {
    const { win, sidebar, saves, run } = fixture();
    sidebar.dispatch('pointerdown');
    win.advance(2000);
    assert.deepEqual(saves, []);
    await run.promise;
  }
  {
    const { win, sidebar, saves, run } = fixture();
    win.advance(620);
    run.cancel(); // theme change mid-play
    assert.equal(sidebar.classList.contains(NAV_INTRO_CLASS_OPENING), false);
    assert.equal(sidebar.classList.contains(NAV_INTRO_CLASS_HINT), false);
    win.advance(2000);
    assert.deepEqual(saves, []);
    await run.promise;
  }
});

test('a failed marker save warns but never rejects the intro promise', async () => {
  const warnings = [];
  const doc = fakeDocument();
  const win = fakeWindow();
  const sidebar = new FakeElement('aside');
  sidebar.items = [];
  const run = runNavIntro({
    document: doc,
    window: win,
    sidebar,
    currentVersion: '1.4.2',
    saveSeen: () => Promise.reject(new Error('ipc down')),
    onWarning: (message) => warnings.push(message),
  });
  win.advance(1400);
  await run.promise;
  await Promise.resolve();
  assert.equal(warnings.length, 1);
  assert.match(warnings[0], /navIntroSeenVersion/);
});

test('the intro runner never starts a tuning run', () => {
  const source = readFileSync(new URL('./nav-intro.ts', import.meta.url), 'utf8');
  // The modal probe may name the auto-oc modal root, but nothing here may
  // import or drive the tuning runner.
  assert.doesNotMatch(source, /import[^\n]*auto-oc|from '.*autoOc/i);
  assert.doesNotMatch(source, /startRun|runAutoOc|autoOcRun|showAutoOcModal|applySettings|gpuApply/i);
});
test('boot wiring starts the intro after version/theme and gates only the changelog fetch path', () => {
  const source = readFileSync(new URL('../app.ts', import.meta.url), 'utf8');
  assert.match(source, /navIntroSeenVersion = env\.settings\.navIntroSeenVersion/);
  assert.match(source, /api\.profilesSettingsSave\(\{ navIntroSeenVersion: version \}\)/);
  assert.match(source, /startNavIntro\(bootAppVersion, navIntroSeenVersion, firstPaint\)/);
  assert.match(source, /void runBootChangelog\([^)]*firstPaint, navIntroDone\)/);
  assert.match(source, /await beforeDialog;/);
  // Detached: boot never awaits the intro itself.
  assert.doesNotMatch(source, /await startNavIntro\(/);
  assert.doesNotMatch(source, /navIntroSeenVersion[^\n]*lastSeenChangelogVersion|lastSeenChangelogVersion[^\n]*navIntroSeenVersion/);
});

test('the intro waits for a shown waiver decision plus one beat', () => {
  const source = readFileSync(new URL('../app.ts', import.meta.url), 'utf8');
  const intro = source.slice(source.indexOf('async function startNavIntro'), source.indexOf('let changelogBootStarted'));
  assert.match(intro, /await bootWaiverSettled;/);
  assert.match(intro, /navIntroWaiverDelayMs\(bootWaiverShown\)/);
  // The flag is raised only around the real boot prompt, before it awaits.
  assert.match(source, /bootWaiverShown = true;\s*void \(async \(\) => \{\s*try \{\s*const decision = await promptWaiverAtBoot/);
});
