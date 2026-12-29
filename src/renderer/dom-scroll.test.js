// Focused scroll-restoration generation/token regression tests. Runs the real
// dom.ts helpers against a small fake DOM, clock, rAF queue, and listener registry.

import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

class FakeClassList {
  constructor(element) {
    this.element = element;
  }
  [Symbol.iterator]() {
    return new Set(this.element.className.split(/\s+/).filter(Boolean))[Symbol.iterator]();
  }
}

class FakeElement {
  constructor(tagName) {
    this.nodeType = 1;
    this.tagName = String(tagName).toUpperCase();
    this.children = [];
    this.parentNode = null;
    this.className = '';
    this.classList = new FakeClassList(this);
    this.attributes = {};
    this.scrollHeight = 0;
    this.scrollWidth = 0;
    this.clientHeight = 400;
    this.clientWidth = 600;
    this._scrollTop = 0;
    this._scrollLeft = 0;
  }
  get id() { return this.attributes.id ?? ''; }
  set id(value) { this.attributes.id = String(value); }
  get parentElement() {
    return this.parentNode && this.parentNode.nodeType === 1 ? this.parentNode : null;
  }
  get isConnected() {
    let current = this;
    while (current.parentElement) current = current.parentElement;
    return current.tagName === 'HTML';
  }
  get scrollTop() { return this._scrollTop; }
  set scrollTop(value) {
    const maximum = Math.max(0, this.scrollHeight - this.clientHeight);
    this._scrollTop = Math.min(maximum, Math.max(0, Number(value) || 0));
  }
  get scrollLeft() { return this._scrollLeft; }
  set scrollLeft(value) {
    const maximum = Math.max(0, this.scrollWidth - this.clientWidth);
    this._scrollLeft = Math.min(maximum, Math.max(0, Number(value) || 0));
  }
  append(...nodes) {
    for (const node of nodes) {
      if (node.parentNode) {
        node.parentNode.children = node.parentNode.children.filter((child) => child !== node);
      }
      node.parentNode = this;
      this.children.push(node);
    }
  }
  replaceChildren(...nodes) {
    for (const child of this.children) child.parentNode = null;
    this.children = [];
    this._scrollTop = 0;
    this._scrollLeft = 0;
    this.append(...nodes);
  }
  contains(node) {
    if (this === node) return true;
    return this.children.some((child) => child.contains(node));
  }
  descendants() {
    const result = [];
    const visit = (node) => {
      for (const child of node.children) {
        result.push(child);
        visit(child);
      }
    };
    visit(this);
    return result;
  }
  matches(selector) {
    if (selector === '*') return true;
    if (selector.startsWith('#')) return this.id === selector.slice(1);
    throw new Error(`Unsupported fake selector: ${selector}`);
  }
  querySelectorAll(selector) {
    return this.descendants().filter((node) => node.matches(selector));
  }
  querySelector(selector) {
    return this.querySelectorAll(selector)[0] ?? null;
  }
}

function createFakeEnv(t) {
  const documentElement = new FakeElement('html');
  const body = new FakeElement('body');
  documentElement.append(body);
  const document = {
    documentElement,
    body,
    activeElement: null,
    createElement: (tag) => new FakeElement(tag),
    querySelectorAll(selector) {
      return [documentElement, ...documentElement.descendants()]
        .filter((node) => node.matches(selector));
    },
    querySelector(selector) {
      return this.querySelectorAll(selector)[0] ?? null;
    },
  };

  const listeners = new Map();
  const rafCallbacks = new Map();
  let nextRafId = 1;
  let now = 0;
  const requestAnimationFrame = (callback) => {
    const id = nextRafId++;
    rafCallbacks.set(id, callback);
    return id;
  };
  const cancelAnimationFrame = (id) => rafCallbacks.delete(id);
  const window = {
    addEventListener(name, listener) {
      const entries = listeners.get(name) ?? new Set();
      entries.add(listener);
      listeners.set(name, entries);
    },
    removeEventListener(name, listener) {
      listeners.get(name)?.delete(listener);
    },
    requestAnimationFrame,
    cancelAnimationFrame,
  };

  const restores = [];
  function installGlobal(key, value) {
    const had = Object.prototype.hasOwnProperty.call(globalThis, key);
    const previous = globalThis[key];
    Object.defineProperty(globalThis, key, { configurable: true, writable: true, value });
    restores.push(() => {
      if (had) Object.defineProperty(globalThis, key, { configurable: true, writable: true, value: previous });
      else delete globalThis[key];
    });
  }
  installGlobal('document', document);
  installGlobal('window', window);
  installGlobal('CSS', { escape: (value) => String(value) });
  installGlobal('performance', { now: () => now });
  installGlobal('requestAnimationFrame', requestAnimationFrame);
  installGlobal('cancelAnimationFrame', cancelAnimationFrame);
  t.after(() => {
    while (restores.length) restores.pop()();
  });

  function runRaf(id) {
    const callback = rafCallbacks.get(id);
    if (!callback) return false;
    rafCallbacks.delete(id);
    callback(now);
    return true;
  }

  return {
    document,
    window,
    advanceTo(target) {
      now = target;
      for (const id of [...rafCallbacks.keys()]) runRaf(id);
    },
    setTime(target) { now = target; },
    flushRaf() {
      for (const id of [...rafCallbacks.keys()]) runRaf(id);
    },
    firstRafId() { return [...rafCallbacks.keys()][0] ?? null; },
    getRafCallback(id) { return rafCallbacks.get(id) ?? null; },
    pendingRaf: () => rafCallbacks.size,
    dispatchKey(key, target = document.activeElement ?? document.body) {
      const event = { type: 'keydown', key, target };
      for (const listener of [...(listeners.get('keydown') ?? [])]) listener(event);
    },
    focusIn(element) {
      document.activeElement = element;
      const event = { type: 'focusin', target: element };
      for (const listener of [...(listeners.get('focusin') ?? [])]) listener(event);
    },
    listenerCount(name) {
      if (name !== undefined) return listeners.get(name)?.size ?? 0;
      return [...listeners.values()].reduce((count, entries) => count + entries.size, 0);
    },
  };
}

let moduleSequence = 0;
async function loadDom() {
  return import(`./dom.ts?scroll-restoration-test=${++moduleSequence}`);
}

async function flushMicrotasks() {
  await Promise.resolve();
  await Promise.resolve();
}

function createPage(env) {
  const page = env.document.createElement('main');
  page.id = 'page';
  page.scrollHeight = 2000;
  env.document.body.append(page);
  return page;
}

function appendContent(page, scrollHeight) {
  const content = new FakeElement('div');
  page.append(content);
  page.scrollHeight = scrollHeight;
  return content;
}

function recordTimeline(env, page, timeline, label, extra = {}) {
  const active = env.document.activeElement;
  timeline.push({
    label,
    activeElement: active ? active.id || active.tagName.toLowerCase() : null,
    scrollTop: page.scrollTop,
    scrollLeft: page.scrollLeft,
    pendingRaf: env.pendingRaf(),
    listeners: env.listenerCount(),
    ...extra,
  });
}

test('stale clear/reset cannot restore an old page offset after async content arrives', async (t) => {
  const env = createFakeEnv(t);
  const { clear, resetScrollPositions } = await loadDom();
  const page = createPage(env);
  page.scrollTop = 640;

  clear(page);
  resetScrollPositions(page);
  appendContent(page, 200);
  await flushMicrotasks();
  env.advanceTo(600);
  appendContent(page, 2000);
  env.advanceTo(1201);

  assert.equal(page.scrollTop, 0);
  assert.equal(env.pendingRaf(), 0);
  assert.equal(env.listenerCount(), 0);
});

test('same-page restoration preserves offset 420 beyond 1200ms and then cleans up', async (t) => {
  const env = createFakeEnv(t);
  const { preserveScrollPositions } = await loadDom();
  const page = createPage(env);
  page.scrollTop = 420;

  preserveScrollPositions(page, () => {
    page.replaceChildren();
    appendContent(page, 2000);
  });
  await flushMicrotasks();
  env.advanceTo(600);
  env.advanceTo(1201);

  assert.equal(page.scrollTop, 420);
  assert.equal(env.pendingRaf(), 0);
  assert.equal(env.listenerCount(), 0);
});

test('resetting an inner release list leaves page restoration alive', async (t) => {
  const env = createFakeEnv(t);
  const { clear, resetScrollPositions } = await loadDom();
  const page = createPage(env);
  const oldReleaseList = env.document.createElement('section');
  oldReleaseList.id = 'release-list';
  oldReleaseList.scrollHeight = 1200;
  page.append(oldReleaseList);
  page.scrollTop = 300;
  oldReleaseList.scrollTop = 220;

  clear(page);
  const newReleaseList = env.document.createElement('section');
  newReleaseList.id = 'release-list';
  newReleaseList.scrollHeight = 1200;
  page.append(newReleaseList);
  page.scrollHeight = 2000;
  resetScrollPositions(newReleaseList);
  await flushMicrotasks();
  env.advanceTo(600);

  assert.equal(page.scrollTop, 300);
  assert.equal(newReleaseList.scrollTop, 0);
  assert.equal(env.pendingRaf(), 1);
  assert.equal(env.listenerCount(), 4);

  env.advanceTo(1201);
  assert.equal(page.scrollTop, 300);
  assert.equal(newReleaseList.scrollTop, 0);
  assert.equal(env.pendingRaf(), 0);
  assert.equal(env.listenerCount(), 0);
});

test('first offset wins when the same pane is cleared repeatedly', async (t) => {
  const env = createFakeEnv(t);
  const { clear } = await loadDom();
  const page = createPage(env);
  page.scrollTop = 420;

  clear(page);
  appendContent(page, 2000);
  page.scrollTop = 120;
  clear(page);
  appendContent(page, 2000);
  await flushMicrotasks();
  env.advanceTo(600);
  env.advanceTo(1201);

  assert.equal(page.scrollTop, 420);
  assert.equal(env.pendingRaf(), 0);
  assert.equal(env.listenerCount(), 0);
});

test('a stale frame callback cannot delete newer same-key work or its listeners', async (t) => {
  const env = createFakeEnv(t);
  const { clear, preserveScrollPositions, resetScrollPositions } = await loadDom();
  const page = createPage(env);
  page.scrollTop = 640;
  clear(page);
  appendContent(page, 2000);
  await flushMicrotasks();

  const staleFrameId = env.firstRafId();
  const staleCallback = env.getRafCallback(staleFrameId);
  assert.equal(typeof staleCallback, 'function');
  resetScrollPositions(page);

  page.scrollTop = 420;
  preserveScrollPositions(page, () => {
    page.replaceChildren();
    appendContent(page, 2000);
  });
  await flushMicrotasks();
  const newerFrameId = env.firstRafId();
  assert.notEqual(newerFrameId, staleFrameId);
  assert.equal(env.listenerCount(), 4);

  env.setTime(1300);
  staleCallback();
  assert.equal(env.pendingRaf(), 1);
  assert.equal(env.listenerCount(), 4);

  env.flushRaf();
  assert.equal(page.scrollTop, 420);
  assert.equal(env.pendingRaf(), 0);
  assert.equal(env.listenerCount(), 0);
});
test('Phase 2 different-page render resets scroll before clearing old descendants', () => {
  const source = readFileSync(new URL('./app.ts', import.meta.url), 'utf8');
  const branchStart = source.indexOf('  if (!samePage) {');
  const branchEnd = source.indexOf('  // Shared dropdown menus', branchStart);
  assert.ok(branchStart >= 0 && branchEnd > branchStart, 'different-page branch must be present');
  const branch = source.slice(branchStart, branchEnd);
  const resetAt = branch.indexOf('resetScrollPositions(container);');
  const clearAt = branch.indexOf('clear(container);');
  assert.ok(resetAt >= 0, 'different-page branch must reset scroll positions');
  assert.ok(clearAt >= 0, 'different-page branch must clear old descendants');
  assert.ok(resetAt < clearAt, 'reset must invalidate old descendants before clear detaches them');
});

test('Phase 2 reset→clear navigation invalidates queued page and descendant offsets before microtasks', async (t) => {
  const env = createFakeEnv(t);
  const { clear, preserveScrollPositions, resetScrollPositions } = await loadDom();
  const page = createPage(env);
  page.scrollWidth = 2000;
  const oldContent = appendContent(page, 2000);
  const oldReleaseList = env.document.createElement('section');
  oldReleaseList.id = 'release-list';
  oldReleaseList.scrollHeight = 1200;
  oldReleaseList.scrollWidth = 1000;
  oldContent.append(oldReleaseList);
  const oldFocus = env.document.createElement('button');
  oldFocus.id = 'old-route-focus';
  oldContent.append(oldFocus);
  env.document.activeElement = oldFocus;
  page.scrollTop = 640;
  page.scrollLeft = 120;
  oldReleaseList.scrollTop = 220;
  oldReleaseList.scrollLeft = 40;
  const timeline = [];
  recordTimeline(env, page, timeline, 'pre-navigation', { releaseListTop: oldReleaseList.scrollTop });

  // Queue restoration for the old route, then navigate before its microtask.
  preserveScrollPositions(page, () => {
    page.replaceChildren();
    const mounted = appendContent(page, 2000);
    page.scrollWidth = 2000;
    const newReleaseList = env.document.createElement('section');
    newReleaseList.id = 'release-list';
    newReleaseList.scrollHeight = 1200;
    newReleaseList.scrollWidth = 1000;
    mounted.append(newReleaseList);
  });
  resetScrollPositions(page);
  assert.equal(page.scrollTop, 0);
  assert.equal(page.scrollLeft, 0);
  clear(page);
  env.document.activeElement = env.document.body;
  recordTimeline(env, page, timeline, 'post-navigation');
  assert.equal(page.scrollTop, 0);
  assert.equal(page.scrollLeft, 0);
  assert.equal(env.pendingRaf(), 0);
  assert.equal(env.listenerCount(), 0);

  const asyncContent = appendContent(page, 200);
  const asyncReleaseList = env.document.createElement('section');
  asyncReleaseList.id = 'release-list';
  asyncReleaseList.scrollHeight = 1200;
  asyncReleaseList.scrollWidth = 1000;
  asyncContent.append(asyncReleaseList);
  await flushMicrotasks();
  env.advanceTo(600);
  recordTimeline(env, page, timeline, 'async-mount', { releaseListTop: asyncReleaseList.scrollTop });
  assert.equal(page.scrollTop, 0);
  assert.equal(page.scrollLeft, 0);
  assert.equal(asyncReleaseList.scrollTop, 0);
  assert.equal(asyncReleaseList.scrollLeft, 0);

  appendContent(page, 2000);
  page.scrollWidth = 2000;
  env.advanceTo(1400);
  recordTimeline(env, page, timeline, 'post-1400ms', { releaseListTop: asyncReleaseList.scrollTop });
  assert.equal(page.scrollTop, 0);
  assert.equal(page.scrollLeft, 0);
  assert.equal(asyncReleaseList.scrollTop, 0);
  assert.equal(asyncReleaseList.scrollLeft, 0);
  assert.equal(env.pendingRaf(), 0);
  assert.equal(env.listenerCount(), 0);
  t.diagnostic(`different-page timeline: ${JSON.stringify(timeline)}`);
});

test('Phase 2 unchanged-hash same-page repaint preserves prior offsets beyond 1200ms', async (t) => {
  const env = createFakeEnv(t);
  const { preserveScrollPositions } = await loadDom();
  const page = createPage(env);
  page.scrollWidth = 2000;
  const content = appendContent(page, 2000);
  const settingsControl = env.document.createElement('button');
  settingsControl.id = 'settings-control';
  content.append(settingsControl);
  env.document.activeElement = settingsControl;
  page.scrollTop = 420;
  page.scrollLeft = 80;
  const timeline = [];
  recordTimeline(env, page, timeline, 'pre-repaint');

  preserveScrollPositions(page, () => {
    page.replaceChildren();
    const nextContent = appendContent(page, 2000);
    page.scrollWidth = 2000;
    const nextControl = env.document.createElement('button');
    nextControl.id = 'settings-control';
    nextContent.append(nextControl);
  });
  recordTimeline(env, page, timeline, 'post-repaint');
  await flushMicrotasks();
  env.advanceTo(600);
  recordTimeline(env, page, timeline, 'async-mount');
  assert.equal(page.scrollTop, 420);
  assert.equal(page.scrollLeft, 80);

  env.advanceTo(1400);
  recordTimeline(env, page, timeline, 'post-1400ms');
  assert.ok(page.scrollHeight - page.clientHeight > 420, 'content must be tall enough for a non-vacuous offset');
  assert.equal(page.scrollTop, 420);
  assert.equal(page.scrollLeft, 80);
  assert.equal(env.pendingRaf(), 0);
  assert.equal(env.listenerCount(), 0);
  t.diagnostic(`unchanged-hash timeline: ${JSON.stringify(timeline)}`);
});

const phase2FocusScenarios = [
  {
    label: 'Tab',
    dispatch(env, target) {
      env.document.activeElement = target;
      env.dispatchKey('Tab', target);
    },
  },
  {
    label: 'focusin',
    dispatch(env, target) { env.focusIn(target); },
  },
];

for (const scenario of phase2FocusScenarios) {
  for (const timing of ['before microtask flush', 'during frame restoration']) {
    test(`Phase 2 ${scenario.label} ${timing} cancels old restoration without canceling newer work`, async (t) => {
      const env = createFakeEnv(t);
      const { clear, preserveScrollPositions } = await loadDom();
      const page = createPage(env);
      page.scrollWidth = 2000;
      page.scrollTop = 640;
      page.scrollLeft = 120;
      clear(page);
      const content = appendContent(page, 2000);
      page.scrollWidth = 2000;
      const focusTarget = env.document.createElement('button');
      focusTarget.id = `${scenario.label}-focus-target`;
      content.append(focusTarget);
      let staleCallback = null;

      if (timing === 'during frame restoration') {
        await flushMicrotasks();
        assert.equal(env.pendingRaf(), 1);
        staleCallback = env.getRafCallback(env.firstRafId());
        assert.equal(typeof staleCallback, 'function');
        env.setTime(100);
      }

      scenario.dispatch(env, focusTarget);
      // Model the browser's own focus scroll. Restoration must not replace it
      // with the stale route offset or continuously force the page back to top.
      page.scrollTop = 90;
      page.scrollLeft = 30;
      const timeline = [];
      recordTimeline(env, page, timeline, 'input-cancelled');
      await flushMicrotasks();
      env.advanceTo(600);
      recordTimeline(env, page, timeline, 'after-old-frames');
      assert.equal(page.scrollTop, 90);
      assert.equal(page.scrollLeft, 30);
      assert.equal(env.pendingRaf(), 0);
      assert.equal(env.listenerCount(), 0);
      assert.equal(env.listenerCount('focusin'), 0);

      page.scrollTop = 420;
      page.scrollLeft = 80;
      preserveScrollPositions(page, () => {
        page.replaceChildren();
        appendContent(page, 2000);
        page.scrollWidth = 2000;
      });
      await flushMicrotasks();
      assert.equal(env.pendingRaf(), 1);
      assert.equal(env.listenerCount(), 4);
      assert.equal(env.listenerCount('focusin'), 1);
      if (staleCallback) {
        staleCallback();
        assert.equal(env.pendingRaf(), 1);
        assert.equal(env.listenerCount(), 4);
        assert.equal(env.listenerCount('focusin'), 1);
      }

      env.advanceTo(700);
      recordTimeline(env, page, timeline, 'newer-work-frame');
      assert.equal(page.scrollTop, 420);
      assert.equal(page.scrollLeft, 80);
      env.advanceTo(1801);
      recordTimeline(env, page, timeline, 'newer-work-idle');
      assert.equal(page.scrollTop, 420);
      assert.equal(page.scrollLeft, 80);
      assert.equal(env.pendingRaf(), 0);
      assert.equal(env.listenerCount(), 0);
      assert.equal(env.listenerCount('focusin'), 0);
      t.diagnostic(`${scenario.label} ${timing} timeline: ${JSON.stringify(timeline)}`);
    });
  }
}
