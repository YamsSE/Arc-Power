import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import {
  SNOW_FRAME_MS,
  SNOW_REDUCED_MOTION_CAP,
  SNOW_Z_INDEX,
  createSnowLayer,
  createSnowToggle,
  snowFlakeRgb,
  snowFlakeSpec,
  snowParticleCount,
} from './snow.ts';

class FakeContext {
  constructor() {
    this.calls = [];
    this.arcCount = 0;
    this.fillStyles = [];
    this.transform = null;
  }
  clearRect(...args) { this.calls.push(['clearRect', ...args]); }
  setTransform(...args) { this.transform = args; }
  beginPath() { this.calls.push(['beginPath']); }
  arc(x, y, radius) { this.arcCount += 1; this.lastArc = { x, y, radius }; }
  fill() { this.calls.push(['fill']); }
  set fillStyle(value) { this._fillStyle = value; this.fillStyles.push(value); }
  get fillStyle() { return this._fillStyle; }
}

class FakeElement {
  constructor(tag = 'div') {
    this.tagName = tag.toUpperCase();
    this.attributes = {};
    this.children = [];
    this.listeners = new Map();
    this.className = '';
    this.hidden = false;
    this.disabled = false;
    this.title = '';
    this.textContent = '';
  }
  setAttribute(name, value) { this.attributes[name] = String(value); }
  getAttribute(name) { return this.attributes[name] ?? null; }
  append(...nodes) { this.children.push(...nodes); }
  addEventListener(type, listener) {
    const list = this.listeners.get(type) ?? [];
    list.push(listener);
    this.listeners.set(type, list);
  }
  dispatch(type, event = {}) {
    for (const listener of this.listeners.get(type) ?? []) listener({ type, target: this, ...event });
  }
  click() { if (!this.hidden && !this.disabled) this.dispatch('click'); }
}

function fakeSnowDocument({ theme = 'dark', hidden = false } = {}) {
  const listeners = new Map();
  const context = new FakeContext();
  const canvas = {
    className: '',
    attributes: {},
    style: {},
    width: 0,
    height: 0,
    removed: false,
    setAttribute(name, value) { this.attributes[name] = String(value); },
    getContext: () => context,
    remove() { this.removed = true; },
  };
  const doc = {
    documentElement: { dataset: { theme }, clientWidth: 800, clientHeight: 600 },
    body: { appended: [], append(node) { this.appended.push(node); } },
    hidden,
    createElement: (tag) => (tag === 'canvas' ? canvas : new FakeElement(tag)),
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
  };
  return { doc, canvas, context };
}

function fakeSnowWindow({ width = 800, height = 600, dpr = 1, reducedMotion = false } = {}) {
  const frames = [];
  const cancelled = new Set();
  const listeners = new Map();
  let nextId = 1;
  const win = {
    innerWidth: width,
    innerHeight: height,
    devicePixelRatio: dpr,
    frames,
    cancelled,
    matchMedia: (query) => ({ matches: reducedMotion && query.includes('prefers-reduced-motion') }),
    requestAnimationFrame(fn) {
      const id = nextId++;
      frames.push({ id, fn });
      return id;
    },
    cancelAnimationFrame(id) { cancelled.add(id); },
    addEventListener(type, listener) {
      const list = listeners.get(type) ?? [];
      list.push(listener);
      listeners.set(type, list);
    },
    removeEventListener(type, listener) {
      listeners.set(type, (listeners.get(type) ?? []).filter((fn) => fn !== listener));
    },
    dispatch(type) { for (const listener of listeners.get(type) ?? []) listener({ type }); },
    liveFrames: () => frames.filter((frame) => !cancelled.has(frame.id)),
    step(now) {
      const next = frames.shift();
      if (!next) return false;
      if (cancelled.has(next.id)) return win.step(now);
      next.fn(now);
      return true;
    },
  };
  return win;
}

function fakeStorage(initial = {}) {
  const map = new Map(Object.entries(initial));
  return {
    getItem: (key) => (map.has(key) ? map.get(key) : null),
    setItem: (key, value) => map.set(key, String(value)),
    map,
  };
}

test('density clamps by area and caps at 40 for reduced motion', () => {
  assert.equal(snowParticleCount(800, 600), 28, 'small windows keep the floor');
  assert.equal(snowParticleCount(1600, 900), 60);
  assert.equal(snowParticleCount(4000, 3000), 90, 'large windows keep the ceiling');
  assert.equal(snowParticleCount(1600, 900, true), SNOW_REDUCED_MOTION_CAP);
  assert.equal(snowParticleCount(800, 600, true), 28);
  assert.equal(snowParticleCount(0, 600), 0);
  assert.equal(snowParticleCount(Number.NaN, 600), 0);
});

test('flake spec stays inside the approved ranges', () => {
  const smallest = snowFlakeSpec(() => 0, 1000, 500);
  assert.deepEqual(smallest, { x: 0, y: 0, radius: 0.7, opacity: 0.15, fallSpeed: 14, swayPhase: 0, swayAmplitude: 6 });
  const largest = snowFlakeSpec(() => 0.999999, 1000, 500);
  assert.ok(largest.x > 999 && largest.x < 1000);
  assert.ok(largest.y > 499 && largest.y < 500);
  assert.ok(largest.radius > 2.1 && largest.radius <= 2.2);
  assert.ok(largest.opacity > 0.44 && largest.opacity <= 0.45);
  assert.ok(largest.fallSpeed > 49 && largest.fallSpeed <= 50);
  assert.ok(largest.swayAmplitude > 15 && largest.swayAmplitude <= 16);
});

test('flake colour follows the theme', () => {
  assert.equal(snowFlakeRgb('light'), '82,96,140');
  for (const theme of ['dark', 'classic', 'midnight', 'red', 'yellow']) {
    assert.equal(snowFlakeRgb(theme), '239,241,255', theme);
  }
});

test('one fixed click-through canvas is mounted and lays out only when enabled', () => {
  const { doc, canvas } = fakeSnowDocument();
  const win = fakeSnowWindow({ width: 1000, height: 500, dpr: 3 });
  const layer = createSnowLayer({ document: doc, window: win });
  assert.equal(doc.body.appended.length, 1);
  assert.equal(canvas.className, 'snow-canvas');
  assert.equal(canvas.attributes['aria-hidden'], 'true');
  assert.equal(canvas.width, 0, 'a disabled layer allocates no backing store');
  assert.equal(canvas.height, 0);
  assert.equal(layer.isEnabled(), false);
  layer.setEnabled(true);
  assert.equal(canvas.width, 2000, 'DPR is capped at 2');
  assert.equal(canvas.height, 1000);
  layer.setEnabled(false);
  assert.equal(SNOW_Z_INDEX, 35);
});

test('resize while disabled keeps the backing store at zero', () => {
  const { doc, canvas } = fakeSnowDocument();
  const win = fakeSnowWindow({ width: 1000, height: 500, dpr: 2 });
  const layer = createSnowLayer({ document: doc, window: win });
  win.dispatch('resize');
  assert.equal(canvas.width, 0);
  assert.equal(canvas.height, 0);
  layer.setEnabled(true);
  assert.equal(canvas.width, 2000);
  win.innerWidth = 800;
  win.innerHeight = 600;
  win.dispatch('resize');
  assert.equal(canvas.width, 1600, 'an enabled layer still follows resizes');
  assert.equal(canvas.height, 1200);
  layer.destroy();
});

test('animated lifecycle: 30 fps throttle, pause on hidden, cancel when off', () => {
  const { doc, context } = fakeSnowDocument();
  const win = fakeSnowWindow({ width: 800, height: 600 });
  const layer = createSnowLayer({ document: doc, window: win });

  layer.setEnabled(true);
  assert.equal(win.liveFrames().length, 1);
  win.step(0);
  assert.equal(context.arcCount, 28);
  const drawn = context.arcCount;
  win.step(16);
  assert.equal(context.arcCount, drawn, 'a frame inside the 33 ms budget skips drawing');
  win.step(34);
  assert.ok(context.arcCount > drawn, 'the next due frame draws');

  doc.hidden = true;
  doc.dispatch('visibilitychange');
  assert.equal(win.liveFrames().length, 0, 'hidden document pauses the loop');
  doc.hidden = false;
  doc.dispatch('visibilitychange');
  assert.equal(win.liveFrames().length, 1, 'visible document resumes');

  const clearsBefore = context.calls.filter((call) => call[0] === 'clearRect').length;
  layer.setEnabled(false);
  assert.equal(win.liveFrames().length, 0, 'off cancels rAF');
  assert.ok(context.calls.filter((call) => call[0] === 'clearRect').length > clearsBefore);

  layer.setEnabled(true);
  assert.equal(win.liveFrames().length, 1);
  assert.equal(SNOW_FRAME_MS, 33);
});

test('reduced motion draws one static frame capped at 40 and redraws on resize', () => {
  const { doc, context } = fakeSnowDocument();
  const win = fakeSnowWindow({ width: 1600, height: 900, reducedMotion: true });
  const layer = createSnowLayer({ document: doc, window: win });
  layer.setEnabled(true);
  assert.equal(win.frames.length, 0, 'no animation loop under reduced motion');
  assert.equal(context.arcCount, 40);
  context.arcCount = 0;
  win.innerWidth = 800;
  win.innerHeight = 600;
  win.dispatch('resize');
  assert.equal(context.arcCount, 28, 'resize repaints the static frame');
});

test('theme refresh repaints with the light flake colour', () => {
  const { doc, context } = fakeSnowDocument();
  const win = fakeSnowWindow({ width: 1600, height: 900, reducedMotion: true });
  const layer = createSnowLayer({ document: doc, window: win });
  layer.setEnabled(true);
  doc.documentElement.dataset.theme = 'light';
  layer.refreshTheme();
  assert.match(context.fillStyles.at(-1), /^rgba\(82,96,140,/);
});

function withFakeGlobalDocument(run) {
  const prior = globalThis.document;
  globalThis.document = { createElementNS: (_ns, tag) => new FakeElement(tag) };
  try {
    return run();
  } finally {
    globalThis.document = prior;
  }
}

test('snow toggle is hidden off-season and toggles aria-pressed in season', () => {
  withFakeGlobalDocument(() => {
    const storage = fakeStorage();
    const doc = { createElement: (tag) => new FakeElement(tag) };
    const changes = [];
    let now = new Date('2026-07-01T12:00:00');
    const toggle = createSnowToggle({ document: doc, storage, now: () => now, onChange: (value) => changes.push(value) });
    assert.equal(toggle.button.hidden, true, 'off-season button is hidden (not focusable, no space)');
    assert.equal(toggle.button.getAttribute('aria-pressed'), 'false');
    toggle.button.click();
    assert.equal(storage.map.size, 0, 'off-season clicks do nothing');

    now = new Date('2026-12-24T12:00:00');
    assert.equal(toggle.refresh(now), true);
    assert.equal(toggle.button.hidden, false);
    assert.equal(toggle.button.getAttribute('aria-pressed'), 'true');
    assert.equal(toggle.button.getAttribute('aria-label'), 'Snow effect');
    assert.equal(toggle.button.title, 'Snow effect');

    toggle.button.click();
    assert.equal(storage.map.get('arcpower.snow.enabled.v1'), '0');
    assert.equal(toggle.button.getAttribute('aria-pressed'), 'false');
    toggle.button.click();
    assert.equal(storage.map.get('arcpower.snow.enabled.v1'), '1');
    assert.equal(toggle.button.getAttribute('aria-pressed'), 'true');
    assert.deepEqual(changes, [false, true]);
  });
});

test('an explicit stored off preference stays off in season', () => {
  withFakeGlobalDocument(() => {
    const storage = fakeStorage({ 'arcpower.snow.enabled.v1': '0' });
    const doc = { createElement: (tag) => new FakeElement(tag) };
    const toggle = createSnowToggle({ document: doc, storage, now: () => new Date('2027-01-05T08:00:00') });
    assert.equal(toggle.button.hidden, false);
    assert.equal(toggle.button.getAttribute('aria-pressed'), 'false');
  });
});

const stylesCss = readFileSync(new URL('../styles.css', import.meta.url), 'utf8');

function rulesFor(selectorText) {
  const escaped = selectorText.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  const pattern = new RegExp('(?:^|\\n)([^\\n{]*' + escaped + '[^\\n{]*)\\{([^}]*)\\}', 'g');
  const out = [];
  let match;
  while ((match = pattern.exec(stylesCss))) out.push({ selector: match[1].trim(), body: match[2] });
  return out;
}

test('snow CSS stays behind chrome and above the page', () => {
  const canvas = rulesFor('.snow-canvas').find((rule) => /position:\s*fixed/.test(rule.body));
  assert.ok(canvas, 'expected a .snow-canvas rule');
  assert.match(canvas.body, /inset:\s*0/);
  assert.match(canvas.body, /z-index:\s*35/);
  assert.match(canvas.body, /pointer-events:\s*none/);
  assert.ok(rulesFor('#sidebar').some((rule) => /z-index:\s*40/.test(rule.body)), 'dock stays above snow');
  assert.ok(rulesFor('.titlebar').some((rule) => /z-index:\s*36/.test(rule.body)), 'titlebar chrome stays above snow');
  assert.ok(
    rulesFor('html[data-theme="classic"] #sidebar').some((rule) => /z-index:\s*36/.test(rule.body)),
    'classic sidebar chrome stays above snow',
  );
  const hidden = rulesFor('.sidebar-snow-btn[hidden]');
  assert.ok(hidden.some((rule) => /display:\s*none/.test(rule.body)), 'hidden snow button takes no space');
});
