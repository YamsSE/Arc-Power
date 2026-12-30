import test from 'node:test';
import assert from 'node:assert/strict';

// Fake DOM sized for arc-sleep.ts + dom.ts el() + components/collapsible-section.ts.
// Enough tree, classList, attribute, dataset, listener, focus and selector plumbing
// to run the real page render/toggle/device-update paths without a browser.

const INTERACTIVE_TAGS = new Set(['BUTTON', 'INPUT', 'SELECT', 'TEXTAREA', 'A']);
const COLLAPSED_CHEVRON = '\u25B8';
const EXPANDED_CHEVRON = '\u25BE';

const CARDS = [
  {
    id: 'arcSleepRuntime',
    bodyId: 'arcsleep-runtime-collapse-body',
    storageKey: 'arcpower.arcsleep.runtimeCollapsed.v1',
    name: 'Runtime summary',
  },
  {
    id: 'arcSleepIdleCap',
    bodyId: 'arcsleep-idle-collapse-body',
    storageKey: 'arcpower.arcsleep.idleCapCollapsed.v1',
    name: 'Idle Cap',
    subtitle: 'Save power during input inactivity.',
    switchLabel: 'Enable Idle Cap',
    fieldCount: 2,
  },
  {
    id: 'arcSleepLoadAdaptive',
    bodyId: 'arcsleep-adaptive-collapse-body',
    storageKey: 'arcpower.arcsleep.loadAdaptiveCollapsed.v1',
    name: 'Load Adaptive',
    subtitle: 'Adjust the frame cap to your GPU workload.',
    switchLabel: 'Enable Load Adaptive',
    fieldCount: 3,
  },
  {
    id: 'arcSleepBaseCap',
    bodyId: 'arcsleep-base-cap-collapse-body',
    storageKey: 'arcpower.arcsleep.baseCapCollapsed.v1',
    name: 'Base FPS Cap',
  },
];

const BASE_CAP_SUBTITLE = 'Set the normal frame cap shared with Graphics. Arc Sleep temporarily adjusts the active cap while its policies are active.';

class ClassList {
  constructor(owner) {
    this.owner = owner;
  }
  tokens() {
    return this.owner._className.split(/\s+/).filter(Boolean);
  }
  write(tokens) {
    this.owner.className = [...new Set(tokens)].join(' ');
  }
  add(...names) {
    this.write([...this.tokens(), ...names]);
  }
  remove(...names) {
    this.write(this.tokens().filter((name) => !names.includes(name)));
  }
  contains(name) {
    return this.tokens().includes(name);
  }
  toggle(name, force) {
    const want = force === undefined ? !this.contains(name) : !!force;
    if (want) this.add(name);
    else this.remove(name);
    return want;
  }
  get value() {
    return this.tokens().join(' ');
  }
}

function tokenizeSelector(selector) {
  const normalized = selector.trim().replace(/\s*>\s*/g, ' > ');
  const tokens = [];
  let current = '';
  let bracketDepth = 0;
  let quote = null;
  for (const ch of normalized) {
    if (quote) {
      current += ch;
      if (ch === quote) quote = null;
      continue;
    }
    if (ch === '"' || ch === "'") {
      quote = ch;
      current += ch;
      continue;
    }
    if (ch === '[') {
      bracketDepth += 1;
      current += ch;
      continue;
    }
    if (ch === ']') {
      bracketDepth -= 1;
      current += ch;
      continue;
    }
    if (/\s/.test(ch) && bracketDepth === 0) {
      if (current) {
        tokens.push(current);
        current = '';
      }
      continue;
    }
    current += ch;
  }
  if (current) tokens.push(current);
  return tokens;
}

function matchesSimple(node, simple) {
  if (!node || !node.tagName || node.tagName === '#TEXT') return false;
  if (simple === '*') return true;
  let rest = simple;
  const tag = /^[a-zA-Z][a-zA-Z0-9-]*/.exec(rest);
  if (tag) {
    if (node.tagName !== tag[0].toUpperCase()) return false;
    rest = rest.slice(tag[0].length);
  }
  while (rest.length > 0) {
    if (rest.startsWith('.')) {
      const match = /^\.([a-zA-Z0-9_-]+)/.exec(rest);
      if (!match || !node.classList.contains(match[1])) return false;
      rest = rest.slice(match[0].length);
    } else if (rest.startsWith('#')) {
      const match = /^#([a-zA-Z0-9_-]+)/.exec(rest);
      if (!match || node.getAttribute('id') !== match[1]) return false;
      rest = rest.slice(match[0].length);
    } else if (rest.startsWith('[')) {
      const match = /^\[([a-zA-Z0-9_:-]+)(?:=(?:"([^"]*)"|'([^']*)'|([^\]]*)))?\]/.exec(rest);
      if (!match) return false;
      const attr = match[1];
      const expected = match[2] ?? match[3] ?? match[4];
      if (!Object.hasOwn(node.attributes, attr)) return false;
      if (expected !== undefined && node.attributes[attr] !== expected) return false;
      rest = rest.slice(match[0].length);
    } else {
      return false;
    }
  }
  return true;
}

function matchesComplex(node, tokens) {
  if (!tokens.length) return false;
  const last = tokens[tokens.length - 1];
  if (last === '>' || !matchesSimple(node, last)) return false;
  if (tokens.length === 1) return true;
  const rest = tokens.slice(0, -1);
  if (rest[rest.length - 1] === '>') {
    return !!node.parentElement && matchesComplex(node.parentElement, rest.slice(0, -1));
  }
  let ancestor = node.parentElement;
  while (ancestor) {
    if (matchesComplex(ancestor, rest)) return true;
    ancestor = ancestor.parentElement;
  }
  return false;
}

function createTextNode(text) {
  const node = new FakeElement('#text');
  node._textContent = String(text);
  return node;
}

class FakeElement {
  constructor(tagName) {
    this.tagName = String(tagName).toUpperCase();
    this.attributes = {};
    this.children = [];
    this.listeners = new Map();
    this.dataset = new Proxy({}, {
      set: (target, prop, value) => {
        target[prop] = String(value);
        const attr = 'data-' + String(prop).replace(/[A-Z]/g, (match) => '-' + match.toLowerCase());
        this.attributes[attr] = String(value);
        return true;
      },
      deleteProperty: (target, prop) => {
        delete target[prop];
        const attr = 'data-' + String(prop).replace(/[A-Z]/g, (match) => '-' + match.toLowerCase());
        delete this.attributes[attr];
        return true;
      },
    });
    this._className = '';
    this._textContent = '';
    this.classList = new ClassList(this);
    this.parentNode = null;
    this.scrollTop = 0;
    this.scrollLeft = 0;
    this.scrollHeight = 320;
    this.offsetHeight = 10;
    this.style = {};
    this.value = '';
    this.checked = false;
    this.isConnected = false;
  }
  get parentElement() {
    return this.parentNode;
  }
  get className() {
    return this._className;
  }
  set className(value) {
    this._className = String(value);
    this.attributes.class = this._className;
  }
  get id() {
    return Object.hasOwn(this.attributes, 'id') ? this.attributes.id : '';
  }
  set id(value) {
    this.attributes.id = String(value);
  }
  get hidden() {
    return Object.hasOwn(this.attributes, 'hidden');
  }
  set hidden(value) {
    if (value) this.attributes.hidden = '';
    else delete this.attributes.hidden;
  }
  get disabled() {
    return Object.hasOwn(this.attributes, 'disabled');
  }
  set disabled(value) {
    if (value) this.attributes.disabled = '';
    else delete this.attributes.disabled;
  }
  get title() {
    return Object.hasOwn(this.attributes, 'title') ? this.attributes.title : '';
  }
  set title(value) {
    this.attributes.title = String(value);
  }
  get valueAsNumber() {
    return Number(this.value);
  }
  get textContent() {
    if (!this.children.length) return this._textContent;
    return this._textContent + this.children.map((child) => child.textContent).join('');
  }
  set textContent(value) {
    for (const child of this.children) child.parentNode = null;
    this.children = [];
    this._textContent = String(value);
  }
  setAttribute(name, value) {
    const text = String(value);
    if (name === 'class') {
      this.className = text;
      return;
    }
    this.attributes[name] = text;
    if (name === 'value') this.value = text;
  }
  getAttribute(name) {
    if (name === 'class') return this._className;
    return Object.hasOwn(this.attributes, name) ? this.attributes[name] : null;
  }
  hasAttribute(name) {
    return Object.hasOwn(this.attributes, name);
  }
  removeAttribute(name) {
    delete this.attributes[name];
  }
  toggleAttribute(name, force) {
    const next = force === undefined ? !this.hasAttribute(name) : Boolean(force);
    if (next) this.setAttribute(name, '');
    else this.removeAttribute(name);
    return next;
  }
  getBoundingClientRect() {
    return { left: 0, top: 0, right: 120, bottom: 40, width: 120, height: 40 };
  }
  addEventListener(name, listener) {
    if (!this.listeners.has(name)) this.listeners.set(name, []);
    this.listeners.get(name).push(listener);
  }
  removeEventListener(name, listener) {
    this.listeners.set(name, (this.listeners.get(name) ?? []).filter((fn) => fn !== listener));
  }
  dispatchEvent(name, event = {}) {
    const payload = { type: name, target: this, currentTarget: this, preventDefault() {}, ...event };
    for (const listener of [...(this.listeners.get(name) ?? [])]) listener(payload);
    return payload;
  }
  click() {
    this.dispatchEvent('click');
  }
  focus() {
    fakeDocument.activeElement = this;
  }
  append(...nodes) {
    for (const node of nodes) {
      const child = typeof node === 'string' ? createTextNode(node) : node;
      if (child.parentNode) {
        const siblings = child.parentNode.children;
        const index = siblings.indexOf(child);
        if (index >= 0) siblings.splice(index, 1);
      }
      child.parentNode = this;
      this.children.push(child);
    }
  }
  replaceChildren(...nodes) {
    for (const child of this.children) child.parentNode = null;
    this.children = [];
    this.append(...nodes);
  }
  remove() {
    if (!this.parentNode) return;
    const siblings = this.parentNode.children;
    const index = siblings.indexOf(this);
    if (index >= 0) siblings.splice(index, 1);
    this.parentNode = null;
  }
  replaceWith(...nodes) {
    const parent = this.parentNode;
    if (!parent) return;
    const index = parent.children.indexOf(this);
    if (index < 0) return;
    for (const node of nodes) {
      if (node.parentNode) {
        const siblings = node.parentNode.children;
        const siblingIndex = siblings.indexOf(node);
        if (siblingIndex >= 0) siblings.splice(siblingIndex, 1);
      }
      node.parentNode = parent;
    }
    parent.children.splice(index, 1, ...nodes);
    this.parentNode = null;
  }
  contains(node) {
    if (!node) return false;
    if (this === node) return true;
    return this.children.some((child) => child.contains(node));
  }
  querySelectorAll(selector) {
    const chains = selector.split(',').map((part) => tokenizeSelector(part)).filter((tokens) => tokens.length);
    const results = [];
    const visit = (node) => {
      for (const child of node.children) {
        if (child.tagName === '#TEXT') continue;
        if (chains.some((tokens) => matchesComplex(child, tokens))) results.push(child);
        visit(child);
      }
    };
    visit(this);
    return results;
  }
  querySelector(selector) {
    return this.querySelectorAll(selector)[0] ?? null;
  }
  closest(selector) {
    const tokens = tokenizeSelector(selector);
    let current = this;
    while (current) {
      if (current.tagName !== '#TEXT' && matchesComplex(current, tokens)) return current;
      current = current.parentNode;
    }
    return null;
  }
}

function walk(root) {
  const found = [];
  const visit = (node) => {
    for (const child of node.children) {
      if (child.tagName === '#TEXT') continue;
      found.push(child);
      visit(child);
    }
  };
  visit(root);
  return found;
}

const fakeDocument = {
  activeElement: null,
  documentElement: null,
  createElement: (tagName) => new FakeElement(tagName),
};

const api = {
  arcSleepStateGet: async () => defaultSnapshot(),
  profilesList: async () => ({ settings: { arcSleep: {} } }),
  profilesSettingsSave: async (patch) => ({ settings: { arcSleep: patch.arcSleep } }),
  arcSleepBaseCapGet: async () => defaultGraphicsState(),
  graphicsApply: async () => ({
    perControl: { frameLimit: { ok: true } },
    graphicsState: { values: { frameLimit: { enabled: true, value: 60 } } },
  }),
};

const fakeWindow = {
  arcPower: api,
  setTimeout: () => 1,
  clearTimeout: () => {},
};

globalThis.document = fakeDocument;
globalThis.window = fakeWindow;

// At-rest tests run under reduced motion so the shared animated mode
// settles synchronously; the animation test flips this off around its run.
let reducedMotion = true;
globalThis.matchMedia = (query) => ({
  matches: reducedMotion && String(query).includes('prefers-reduced-motion'),
  media: String(query),
  addEventListener() {},
  removeEventListener() {},
});

async function withReducedMotion(matches, run) {
  reducedMotion = Boolean(matches);
  try {
    return await run();
  } finally {
    reducedMotion = true;
  }
}

const { arcSleepPage } = await import('./arc-sleep.ts');

function defaultSnapshot(overrides = {}) {
  return {
    status: 'ready',
    message: '',
    activeLimiter: 'igcl',
    rtssAvailable: true,
    baseFrameLimit: true,
    baseCapFps: 60,
    effectiveCapFps: 60,
    currentFrameLimitFps: 60,
    frameLimitEffectiveNow: true,
    policy: null,
    diagnostics: { gpuUtilPct: 50, reportedFps: 60, fpsStatus: 'ready', fastAdjustmentApplied: false },
    ...overrides,
  };
}

function defaultGraphicsState(overrides = {}) {
  return {
    supported: { frameLimit: true },
    frameLimitRange: { min: 30, max: 300, step: 1, default: 60 },
    values: { frameLimit: { enabled: false, value: 60 } },
    frameLimitSource: 'igcl',
    frameLimitLiveChange: true,
    ...overrides,
  };
}

function createState() {
  return {
    deviceId: 0,
    devices: [
      { id: 0, name: 'Arc B580', deviceKey: 'B580', synthetic: false, backendKind: 'igcl' },
      { id: 1, name: 'Arc A770', deviceKey: 'A770', synthetic: false, backendKind: 'igcl' },
    ],
  };
}

function createStorage(initial = {}) {
  const map = new Map(Object.entries(initial));
  const reads = [];
  const writes = [];
  return {
    getItem(key) {
      reads.push(key);
      return map.has(key) ? map.get(key) : null;
    },
    setItem(key, value) {
      const text = String(value);
      writes.push([key, text]);
      map.set(key, text);
    },
    map,
    reads,
    writes,
  };
}

function installStorage(storage) {
  const previous = Object.getOwnPropertyDescriptor(globalThis, 'localStorage');
  Object.defineProperty(globalThis, 'localStorage', { value: storage, configurable: true, writable: true });
  return () => {
    if (previous) Object.defineProperty(globalThis, 'localStorage', previous);
    else delete globalThis.localStorage;
  };
}

async function flush() {
  for (let i = 0; i < 5; i += 1) await new Promise((resolve) => setImmediate(resolve));
}

async function renderPage({
  collapsed = [],
  storage = createStorage(),
  state = createState(),
  snapshot = defaultSnapshot(),
  graphicsState = defaultGraphicsState(),
  settings = {},
  profilesListImpl,
  graphicsApplyImpl,
  baseCapGetImpl,
} = {}) {
  for (const id of collapsed) {
    const card = CARDS.find((candidate) => candidate.id === id);
    storage.map.set(card.storageKey, 'true');
  }
  const restoreStorage = installStorage(storage);
  const calls = { profilesSettingsSave: [], graphicsApply: [], baseCapGet: [] };
  api.arcSleepStateGet = async () => (typeof snapshot === 'function' ? snapshot() : snapshot);
  api.profilesList = profilesListImpl ?? (async () => ({ settings: { arcSleep: { ...settings } } }));
  api.profilesSettingsSave = async (patch) => {
    calls.profilesSettingsSave.push(patch);
    return { settings: { arcSleep: patch.arcSleep } };
  };
  api.arcSleepBaseCapGet = async (deviceId, deviceKey) => {
    calls.baseCapGet.push([deviceId, deviceKey]);
    if (baseCapGetImpl) return baseCapGetImpl(deviceId, deviceKey);
    return graphicsState;
  };
  api.graphicsApply = async (...args) => {
    calls.graphicsApply.push(args);
    if (graphicsApplyImpl) return graphicsApplyImpl(...args);
    return {
      perControl: { frameLimit: { ok: true } },
      graphicsState: { values: { frameLimit: { enabled: true, value: 74 } } },
    };
  };
  const container = new FakeElement('main');
  container.isConnected = true;
  fakeDocument.activeElement = null;
  const ctx = { store: { get: () => state } };
  arcSleepPage.render(container, ctx);
  await flush();
  return {
    container,
    storage,
    state,
    ctx,
    calls,
    restore() {
      arcSleepPage.leave();
      restoreStorage();
    },
  };
}

async function withPage(options, run) {
  const rendered = await renderPage(options);
  try {
    await run(rendered);
  } finally {
    rendered.restore();
  }
}

function cardFor(container, bodyId) {
  const body = container.querySelector('#' + bodyId);
  assert.ok(body, 'expected collapse body #' + bodyId);
  const card = body.parentElement;
  assert.ok(card, 'expected collapse body #' + bodyId + ' to have a card parent');
  const heading = card.querySelector('.collapsible-card-heading');
  assert.ok(heading, 'expected heading in card for #' + bodyId);
  const toggle = heading.querySelector('.collapsible-section-toggle');
  assert.ok(toggle, 'expected toggle in heading for #' + bodyId);
  return { body, card, heading, toggle };
}

function sortedClasses(node) {
  return node.className.split(/\s+/).filter(Boolean).sort();
}

function interactiveDescendants(node) {
  return walk(node).filter((child) => INTERACTIVE_TAGS.has(child.tagName));
}

test('Arc Sleep hero stays outside collapsible cards and the page has exactly four collapsible cards', async () => {
  await withPage({}, async ({ container }) => {
    const hero = container.querySelector('.arc-sleep-hero');
    assert.ok(hero);
    assert.equal(hero.classList.contains('collapsible-card'), false);
    assert.equal(hero.closest('.collapsible-card'), null);
    assert.equal(hero.querySelectorAll('.collapsible-card').length, 0);
    assert.equal(hero.querySelector('.collapsible-section-toggle'), null);
    assert.equal(hero.querySelector('.page-title')?.textContent, 'Arc Sleep');

    const cards = container.querySelectorAll('.collapsible-card');
    assert.equal(cards.length, 4);
    for (const card of cards) {
      assert.equal(card.tagName, 'SECTION');
      assert.equal(card.classList.contains('card'), true);
      assert.equal(card.classList.contains('arc-sleep-hero'), false);
    }

    const runtime = container.querySelector('.arc-sleep-runtime.collapsible-card');
    assert.ok(runtime);
    assert.deepEqual(sortedClasses(runtime), ['arc-sleep-runtime', 'card', 'collapsible-card'].sort());

    const panels = container.querySelectorAll('.arc-sleep-panel.collapsible-card');
    assert.equal(panels.length, 3);
    assert.deepEqual(sortedClasses(panels[0]), ['arc-sleep-panel', 'card', 'collapsible-card'].sort());
    assert.deepEqual(sortedClasses(panels[1]), ['arc-sleep-panel', 'card', 'collapsible-card'].sort());
    assert.deepEqual(sortedClasses(panels[2]), ['arc-sleep-base-cap', 'arc-sleep-panel', 'card', 'collapsible-card'].sort());
  });
});

test('Runtime summary card uses the exact title and keeps summary, status, and diagnostics inside its body', async () => {
  await withPage({}, async ({ container, storage }) => {
    const cardSpec = CARDS[0];
    const { body, card, heading, toggle } = cardFor(container, cardSpec.bodyId);
    assert.deepEqual(sortedClasses(heading), ['arc-sleep-runtime-heading', 'collapsible-card-heading', 'collapsible-section-heading'].sort());
    assert.equal(card.children[0], heading);
    assert.equal(card.children[1], body);
    assert.equal(heading.children.length, 1);
    assert.equal(heading.children[0], toggle);

    assert.equal(toggle.getAttribute('aria-controls'), cardSpec.bodyId);
    assert.equal(toggle.getAttribute('aria-expanded'), 'true');
    assert.equal(toggle.getAttribute('aria-label'), 'Collapse Runtime summary');
    assert.equal(toggle.title, 'Collapse Runtime summary');
    assert.equal(toggle.querySelector('.card-title')?.textContent, 'Runtime summary');
    assert.equal(heading.textContent.replace(/[\u25B8\u25BE]/g, '').trim(), 'Runtime summary');
    assert.equal(heading.querySelector('.collapsible-section-trailing'), null);
    assert.equal(heading.querySelector('.card-note'), null);
    assert.equal(heading.querySelector('.collapsible-section-heading-copy')?.children.length, 1);

    assert.equal(body.id, cardSpec.bodyId);
    assert.deepEqual(sortedClasses(body), ['arc-sleep-runtime-body', 'collapsible-card-body'].sort());
    assert.equal(body.hidden, false);
    assert.equal(body.hasAttribute('hidden'), false);
    assert.equal(body.classList.contains('is-hidden'), false);
    assert.equal(body.children.length, 4);

    const [summary, status, diagnostics, actions] = body.children;
    assert.equal(summary.className, 'arc-sleep-summary');
    assert.equal(summary.getAttribute('data-arc-sleep-caps'), '');
    assert.equal(summary.children.length, 3);
    assert.deepEqual(summary.querySelectorAll('strong').map((node) => node.textContent), ['IGCL', '60 FPS', '60 FPS']);

    assert.equal(status.className, 'arc-sleep-status');
    assert.equal(status.getAttribute('data-arc-sleep-status'), '');
    assert.equal(status.getAttribute('role'), 'status');
    assert.equal(status.textContent, 'Ready for input inactivity or GPU load changes.');

    assert.equal(diagnostics.className, 'arc-sleep-diagnostics');
    assert.equal(diagnostics.getAttribute('data-arc-sleep-diagnostics'), '');
    assert.equal(diagnostics.getAttribute('role'), null, 'static diagnostics are not a live region');
    assert.equal(diagnostics.getAttribute('aria-live'), 'off');
    assert.match(diagnostics.textContent, /^GPU 50\.0% · RTSS 60 FPS - /);

    assert.equal(actions.className, 'arc-sleep-runtime-actions');
    assert.equal(actions.getAttribute('data-arc-sleep-runtime-actions'), '');
    assert.equal(actions.hidden, true, 'retry action stays hidden for a healthy ready snapshot');
    const retry = actions.querySelector('[data-arc-sleep-retry]');
    assert.ok(retry);
    assert.equal(retry.hidden, true);
    assert.equal(retry.textContent, 'Save policies to retry');

    assert.equal(storage.writes.length, 0);
  });
});

test('Idle Cap and Load Adaptive cards use their body ids and move enable switches into the first body row', async () => {
  await withPage({}, async ({ container }) => {
    for (const cardSpec of [CARDS[1], CARDS[2]]) {
      const { body, card, heading, toggle } = cardFor(container, cardSpec.bodyId);
      assert.deepEqual(sortedClasses(card), ['arc-sleep-panel', 'card', 'collapsible-card'].sort());
      assert.deepEqual(
        sortedClasses(heading),
        ['arc-sleep-panel-heading', 'collapsible-card-heading', 'collapsible-section-heading'].sort(),
      );
      assert.equal(card.children[0], heading);
      assert.equal(card.children[1], body);

      assert.equal(toggle.getAttribute('aria-controls'), cardSpec.bodyId);
      assert.equal(toggle.getAttribute('aria-expanded'), 'true');
      assert.equal(toggle.getAttribute('aria-label'), 'Collapse ' + cardSpec.name);
      assert.equal(toggle.querySelector('.card-title')?.textContent, cardSpec.name);
      const subtitle = toggle.querySelector('.collapsible-section-trailing');
      assert.ok(subtitle);
      assert.equal(subtitle.textContent, cardSpec.subtitle);
      assert.equal(subtitle.classList.contains('card-note'), true);

      assert.equal(body.id, cardSpec.bodyId);
      assert.deepEqual(sortedClasses(body), ['arc-sleep-panel-body', 'collapsible-card-body'].sort());
      assert.equal(body.hidden, false);
      assert.equal(body.classList.contains('is-hidden'), false);
      assert.equal(body.children.length, 3);

      const [switchRow, fields, note] = body.children;
      assert.equal(switchRow.tagName, 'LABEL');
      assert.equal(switchRow.classList.contains('arc-sleep-field'), true);
      assert.equal(switchRow.classList.contains('arc-sleep-panel-enable'), true);
      assert.match(switchRow.textContent, /Enabled/);

      const input = switchRow.querySelector('input.arc-sleep-toggle[role="switch"]');
      assert.ok(input);
      assert.equal(input.classList.contains('arc-sleep-toggle'), true);
      assert.equal(input.getAttribute('role'), 'switch');
      assert.equal(input.getAttribute('aria-label'), cardSpec.switchLabel);
      assert.equal(switchRow.contains(input), true);
      assert.equal(input.parentElement, switchRow);
      assert.equal(heading.contains(input), false);
      assert.equal(toggle.contains(input), false);
      assert.equal(toggle.contains(switchRow), false);
      assert.ok((input.listeners.get('change') ?? []).length > 0, 'switch keeps its change handler');

      assert.equal(fields.className, 'arc-sleep-fields');
      assert.equal(fields.querySelectorAll('label.arc-sleep-field').length, cardSpec.fieldCount);
      assert.equal(note.className, 'arc-sleep-panel-note');
      assert.ok(note.textContent.length > 0);
      assert.equal(toggle.contains(fields), false);
    }
  });
});

test('Base FPS Cap keeps the GPU chip as a non-interactive heading sibling and moves enable/controls/actions into the body', async () => {
  await withPage({}, async ({ container }) => {
    const cardSpec = CARDS[3];
    const card = container.querySelector('[data-arc-sleep-base-cap]');
    assert.ok(card);
    assert.equal(card.getAttribute('data-arc-sleep-base-cap'), '');
    assert.deepEqual(sortedClasses(card), ['arc-sleep-base-cap', 'arc-sleep-panel', 'card', 'collapsible-card'].sort());

    const { body, heading, toggle } = cardFor(container, cardSpec.bodyId);
    assert.deepEqual(
      sortedClasses(heading),
      ['arc-sleep-cap-heading', 'collapsible-card-heading', 'collapsible-section-heading'].sort(),
    );
    assert.equal(card.children[0], heading);
    assert.equal(card.children[1], body);
    assert.equal(heading.children.length, 2);
    assert.equal(heading.children[0], toggle);

    const chip = heading.children[1];
    assert.equal(chip.tagName, 'SPAN');
    assert.equal(chip.classList.contains('arc-sleep-cap-device'), true);
    assert.equal(chip.textContent, 'Arc B580');
    assert.equal(chip.title, 'Arc B580');
    assert.equal(toggle.contains(chip), false);
    assert.equal(INTERACTIVE_TAGS.has(chip.tagName), false);

    assert.equal(toggle.getAttribute('aria-controls'), cardSpec.bodyId);
    assert.equal(toggle.getAttribute('aria-expanded'), 'true');
    assert.equal(toggle.getAttribute('aria-label'), 'Collapse Base FPS Cap');
    assert.equal(toggle.querySelector('.card-title')?.textContent, 'Base FPS Cap');
    const subtitle = toggle.querySelector('.collapsible-section-trailing');
    assert.ok(subtitle);
    assert.equal(subtitle.textContent, BASE_CAP_SUBTITLE);
    assert.equal(subtitle.classList.contains('card-note'), true);
    assert.equal(heading.querySelector('input'), null);
    assert.equal(heading.querySelector('.arc-sleep-cap-enable'), null);
    assert.equal(heading.querySelectorAll('button').length, 1);

    assert.equal(body.id, cardSpec.bodyId);
    assert.deepEqual(sortedClasses(body), ['arc-sleep-base-cap-body', 'collapsible-card-body'].sort());
    assert.equal(body.hidden, false);
    assert.equal(body.classList.contains('is-hidden'), false);
    assert.equal(body.children.length, 3);

    const [enableLabel, control, bottom] = body.children;
    assert.equal(enableLabel.tagName, 'LABEL');
    assert.equal(enableLabel.classList.contains('arc-sleep-cap-enable'), true);
    assert.match(enableLabel.textContent, /Enabled/);
    const enabled = enableLabel.querySelector('input.arc-sleep-base-toggle[role="switch"]');
    assert.ok(enabled);
    assert.equal(enabled.getAttribute('role'), 'switch');
    assert.equal(enabled.getAttribute('aria-label'), 'Enable Base FPS Cap');
    assert.equal(enableLabel.contains(enabled), true);
    assert.equal(heading.contains(enabled), false);
    assert.equal(toggle.contains(enabled), false);

    assert.equal(control.className, 'arc-sleep-cap-control');
    const range = control.querySelector('input[type="range"]');
    assert.ok(range);
    assert.equal(range.getAttribute('aria-label'), 'Base FPS Cap value');
    assert.equal(control.querySelector('.graphics-fps-value')?.textContent, '60 FPS');
    assert.deepEqual(control.querySelectorAll('.arc-sleep-cap-range > span').map((node) => node.textContent), ['30 FPS', '300 FPS']);

    assert.equal(bottom.className, 'arc-sleep-cap-bottom');
    const status = bottom.querySelector('[data-arc-sleep-base-cap-status]');
    assert.ok(status);
    assert.equal(status.getAttribute('role'), 'status');
    assert.equal(
      status.textContent,
      "Uses the selected GPU's adapter-wide IGCL frame limit. This driver reports live changes, so Arc Sleep can adjust it while a game runs.",
    );
    const actions = bottom.querySelector('.arc-sleep-base-cap-actions');
    assert.ok(actions);
    const actionButtons = actions.querySelectorAll('button');
    assert.equal(actionButtons.length, 2);
    assert.equal(actionButtons[0].textContent, 'Retry check');
    assert.equal(actionButtons[1].textContent, 'Apply Base Cap');
    assert.equal(body.contains(status), true);
    assert.equal(body.contains(actions), true);
  });
});

test('each card reads only its own persisted collapse key and renders the collapsed first paint', async () => {
  for (const collapsedCard of CARDS) {
    await withPage({ collapsed: [collapsedCard.id] }, async ({ container, storage }) => {
      for (const cardSpec of CARDS) {
        const { body, toggle } = cardFor(container, cardSpec.bodyId);
        const collapsed = cardSpec.id === collapsedCard.id;
        assert.equal(body.hidden, collapsed, cardSpec.id + ': body.hidden');
        assert.equal(body.hasAttribute('hidden'), collapsed, cardSpec.id + ': hidden attribute');
        assert.equal(body.classList.contains('is-hidden'), collapsed, cardSpec.id + ': is-hidden');
        assert.equal(toggle.getAttribute('aria-expanded'), String(!collapsed), cardSpec.id + ': aria-expanded');
        assert.equal(toggle.getAttribute('aria-label'), (collapsed ? 'Expand ' : 'Collapse ') + cardSpec.name, cardSpec.id + ': aria-label');
        assert.equal(toggle.title, (collapsed ? 'Expand ' : 'Collapse ') + cardSpec.name, cardSpec.id + ': title');
        const chevron = toggle.querySelector('.collapsible-section-chevron');
        assert.ok(chevron);
        assert.equal(chevron.textContent, collapsed ? COLLAPSED_CHEVRON : EXPANDED_CHEVRON, cardSpec.id + ': chevron');
      }
      assert.equal(storage.writes.length, 0, 'build must not write collapse storage');
      for (const cardSpec of CARDS) {
        assert.ok(storage.reads.includes(cardSpec.storageKey), cardSpec.id + ': build must read its state key');
      }
    });
  }
});

test('cards default expanded and only the exact stored string "true" collapses', async () => {
  const storage = createStorage({
    [CARDS[0].storageKey]: 'TRUE',
    [CARDS[1].storageKey]: '1',
    [CARDS[2].storageKey]: 'false',
    [CARDS[3].storageKey]: '',
  });
  await withPage({ storage }, async ({ container }) => {
    for (const cardSpec of CARDS) {
      const { body, toggle } = cardFor(container, cardSpec.bodyId);
      assert.equal(body.hidden, false, cardSpec.id);
      assert.equal(body.classList.contains('is-hidden'), false, cardSpec.id);
      assert.equal(toggle.getAttribute('aria-expanded'), 'true', cardSpec.id);
      assert.equal(toggle.querySelector('.collapsible-section-chevron')?.textContent, EXPANDED_CHEVRON, cardSpec.id);
    }
    assert.equal(storage.writes.length, 0);
  });
});

test('toggling each card persists its exact key and hides/shows the body without rebuilding DOM', async () => {
  await withPage({}, async ({ container, storage }) => {
    for (const cardSpec of CARDS) {
      const { body, card, heading, toggle } = cardFor(container, cardSpec.bodyId);
      const chevron = toggle.querySelector('.collapsible-section-chevron');
      const liveNode = cardSpec.id === 'arcSleepRuntime'
        ? body.querySelector('[data-arc-sleep-status]')
        : cardSpec.id === 'arcSleepBaseCap'
          ? body.querySelector('[data-arc-sleep-base-cap-status]')
          : body.querySelector('input.arc-sleep-toggle');
      assert.ok(liveNode, cardSpec.id + ': expected live node inside body');
      const writesBefore = storage.writes.length;
      const elementCountBefore = container.querySelectorAll('*').length;
      const toggleBefore = toggle;

      toggle.click();

      assert.equal(storage.writes.length, writesBefore + 1);
      assert.deepEqual(storage.writes[storage.writes.length - 1], [cardSpec.storageKey, 'true']);
      assert.equal(body.hidden, true);
      assert.equal(body.hasAttribute('hidden'), true);
      assert.equal(body.classList.contains('is-hidden'), true);
      assert.equal(toggle.getAttribute('aria-expanded'), 'false');
      assert.equal(toggle.getAttribute('aria-label'), 'Expand ' + cardSpec.name);
      assert.equal(chevron.textContent, COLLAPSED_CHEVRON);

      const afterCollapse = cardFor(container, cardSpec.bodyId);
      assert.equal(afterCollapse.card, card);
      assert.equal(afterCollapse.heading, heading);
      assert.equal(afterCollapse.body, body);
      assert.equal(afterCollapse.toggle, toggleBefore);
      assert.equal(body.contains(liveNode), true);
      assert.equal(container.querySelectorAll('*').length, elementCountBefore, 'collapse must not rebuild DOM');

      toggle.click();

      assert.equal(storage.writes.length, writesBefore + 2);
      assert.deepEqual(storage.writes[storage.writes.length - 1], [cardSpec.storageKey, 'false']);
      assert.equal(body.hidden, false);
      assert.equal(body.hasAttribute('hidden'), false);
      assert.equal(body.classList.contains('is-hidden'), false);
      assert.equal(toggle.getAttribute('aria-expanded'), 'true');
      assert.equal(toggle.getAttribute('aria-label'), 'Collapse ' + cardSpec.name);
      assert.equal(chevron.textContent, EXPANDED_CHEVRON);
      assert.equal(cardFor(container, cardSpec.bodyId).body, body);
      assert.equal(cardFor(container, cardSpec.bodyId).toggle, toggleBefore);
      assert.equal(body.contains(liveNode), true);
      assert.equal(container.querySelectorAll('*').length, elementCountBefore, 'expand must not rebuild DOM');
    }
  });
});

test('Base FPS Cap device-change rebuild reads the persisted collapse choice without writing and keeps the live status node', async () => {
  await withPage({}, async ({ container, storage, state, ctx, calls }) => {
    const cardSpec = CARDS[3];
    const oldCard = container.querySelector('[data-arc-sleep-base-cap]');
    assert.ok(oldCard);
    const oldStatus = oldCard.querySelector('[data-arc-sleep-base-cap-status]');
    assert.ok(oldStatus);
    const oldBody = oldCard.querySelector('#' + cardSpec.bodyId);
    const oldToggle = oldCard.querySelector('.collapsible-section-toggle');
    assert.ok(oldBody);
    assert.ok(oldToggle);

    oldToggle.click();
    assert.equal(storage.writes.length, 1);
    assert.deepEqual(storage.writes[0], [cardSpec.storageKey, 'true']);

    const writesBeforeUpdate = storage.writes.length;
    const readsBeforeUpdate = storage.reads.filter((key) => key === cardSpec.storageKey).length;

    state.deviceId = 1;
    arcSleepPage.onUpdate(container, ctx);
    await flush();

    const newCard = container.querySelector('[data-arc-sleep-base-cap]');
    assert.ok(newCard);
    assert.notEqual(newCard, oldCard);
    assert.equal(oldCard.parentNode, null);
    assert.ok(newCard.parentElement);
    assert.equal(newCard.parentElement.classList.contains('arc-sleep-panels'), true);
    assert.equal(newCard.querySelector('.arc-sleep-cap-device')?.textContent, 'Arc A770');
    assert.equal(newCard.querySelector('.arc-sleep-cap-device')?.title, 'Arc A770');

    const newBody = newCard.querySelector('#' + cardSpec.bodyId);
    const newToggle = newCard.querySelector('.collapsible-section-toggle');
    assert.ok(newBody);
    assert.ok(newToggle);
    assert.notEqual(newBody, oldBody);
    assert.equal(newBody.hidden, true);
    assert.equal(newBody.hasAttribute('hidden'), true);
    assert.equal(newBody.classList.contains('is-hidden'), true);
    assert.equal(newToggle.getAttribute('aria-expanded'), 'false');
    assert.equal(newToggle.getAttribute('aria-label'), 'Expand Base FPS Cap');
    assert.equal(newToggle.querySelector('.collapsible-section-chevron')?.textContent, COLLAPSED_CHEVRON);

    assert.equal(storage.writes.length, writesBeforeUpdate, 'device rebuild must not write collapse storage');
    const readsAfterUpdate = storage.reads.filter((key) => key === cardSpec.storageKey).length;
    assert.ok(readsAfterUpdate > readsBeforeUpdate, 'device rebuild must re-read collapse storage');
    assert.equal(calls.baseCapGet.some(([deviceId, deviceKey]) => deviceId === 1 && deviceKey === 'A770'), true);

    const newStatus = newCard.querySelector('[data-arc-sleep-base-cap-status]');
    assert.equal(newStatus, oldStatus, 'live base cap status node is reused across rebuilds');
    assert.equal(newBody.contains(newStatus), true);

    newToggle.click();
    assert.equal(storage.writes[storage.writes.length - 1][0], cardSpec.storageKey);
    assert.equal(storage.writes[storage.writes.length - 1][1], 'false');
    assert.equal(newBody.hidden, false);
    assert.equal(newToggle.getAttribute('aria-expanded'), 'true');
    assert.equal(newCard.querySelector('[data-arc-sleep-base-cap-status]'), oldStatus);
  });
});

test('Base FPS Cap enable switch stays an unapplied draft control inside the body with Apply hidden when clean', async () => {
  await withPage({}, async ({ container }) => {
    const cardSpec = CARDS[3];
    const { body, toggle } = cardFor(container, cardSpec.bodyId);
    const enabled = body.querySelector('input.arc-sleep-base-toggle');
    const range = body.querySelector('input[type="range"]');
    const actionButtons = body.querySelectorAll('.arc-sleep-base-cap-actions button');
    const apply = actionButtons[actionButtons.length - 1];
    assert.ok(enabled);
    assert.ok(range);
    assert.ok(apply);
    assert.equal(apply.textContent, 'Apply Base Cap');
    assert.equal(enabled.disabled, false);
    assert.equal(range.disabled, true);
    assert.equal(apply.hidden, true);
    assert.equal(apply.hasAttribute('hidden'), true);

    enabled.checked = true;
    enabled.dispatchEvent('change');
    assert.equal(apply.hidden, false);
    assert.equal(apply.hasAttribute('hidden'), false);
    assert.equal(apply.disabled, false);
    assert.equal(range.disabled, false);

    toggle.click();
    assert.equal(body.hidden, true);
    assert.equal(apply.closest('#' + cardSpec.bodyId), body);
    assert.equal(body.contains(apply), true);
    assert.equal(toggle.getAttribute('aria-expanded'), 'false');
  });
});

test('Idle Cap switch change still auto-saves while living inside the body', async () => {
  await withPage({}, async ({ container, calls }) => {
    const idle = container.querySelector('input.arc-sleep-toggle[aria-label="Enable Idle Cap"]');
    assert.ok(idle);
    assert.equal(idle.disabled, false);
    idle.checked = true;
    idle.dispatchEvent('change');
    const saveState = container.querySelector('[data-arc-sleep-save-state]');
    assert.equal(saveState.textContent, 'Saving...');
    await flush();
    assert.equal(calls.profilesSettingsSave.length, 1);
    assert.equal(calls.profilesSettingsSave[0].arcSleep.idleEnabled, true);
    assert.equal(saveState.textContent, 'Saved');
  });
});

test('no heading or toggle contains interactive controls besides the toggle itself', async () => {
  await withPage({}, async ({ container }) => {
    for (const cardSpec of CARDS) {
      const { heading, toggle } = cardFor(container, cardSpec.bodyId);
      assert.deepEqual(interactiveDescendants(heading), [toggle], cardSpec.id + ': heading interactive controls');
      assert.deepEqual(interactiveDescendants(toggle), [], cardSpec.id + ': interactive descendants inside toggle');
      assert.equal(walk(heading).some((node) => node.tagName === 'INPUT'), false, cardSpec.id + ': no input in heading');
    }
    const base = cardFor(container, CARDS[3].bodyId);
    const chip = base.heading.querySelector('.arc-sleep-cap-device');
    assert.ok(chip);
    assert.equal(chip.tagName, 'SPAN');
    assert.equal(base.toggle.contains(chip), false);
  });
});

test('save and runtime status keep status announcements while static diagnostics stay quiet', async () => {
  await withPage({}, async ({ container }) => {
    const save = container.querySelector('[data-arc-sleep-save-state]');
    const status = container.querySelector('[data-arc-sleep-status]');
    const diagnostics = container.querySelector('[data-arc-sleep-diagnostics]');
    const baseStatus = container.querySelector('[data-arc-sleep-base-cap-status]');
    assert.equal(save.getAttribute('role'), 'status');
    assert.equal(status.getAttribute('role'), 'status');
    assert.equal(baseStatus.getAttribute('role'), 'status');
    assert.equal(diagnostics.getAttribute('role'), null);
    assert.equal(diagnostics.getAttribute('aria-live'), 'off');
  });
});

test('repeated identical status polls do not rewrite the status live region', async () => {
  const originalSetTimeout = fakeWindow.setTimeout;
  let poll = null;
  fakeWindow.setTimeout = (callback, delay) => {
    if (delay === 2500) poll = callback;
    return 1;
  };
  try {
    await withPage({}, async ({ container }) => {
      const status = container.querySelector('[data-arc-sleep-status]');
      assert.ok(status);
      assert.ok(poll, 'initial poll scheduled the next refresh');
      let writes = 0;
      const initial = status.textContent;
      Object.defineProperty(status, 'textContent', {
        configurable: true,
        get: () => initial,
        set: () => { writes += 1; },
      });
      await poll();
      assert.equal(writes, 0, 'identical status text is not written again');
      await poll();
      assert.equal(writes, 0, 'poll keeps the status live region quiet');
    });
  } finally {
    fakeWindow.setTimeout = originalSetTimeout;
  }
});

test('Idle Cap copy explains controller input and next-tick resume of the normal cap', async () => {
  await withPage({}, async ({ container }) => {
    const note = container.querySelector('#arcsleep-idle-collapse-body .arc-sleep-panel-note');
    assert.ok(note);
    assert.match(note.textContent, /Controller input does not reset idle/);
    assert.match(note.textContent, /Keyboard or mouse input resumes your normal cap on the next policy tick\./);
    assert.match(note.textContent, /Idle Cap takes priority over Load Adaptive\./);
  });
});

test('Base Cap footer notes the RTSS global limiter is application-wide as well as the IGCL profile scope', async () => {
  await withPage({}, async ({ container }) => {
    const footerNote = container.querySelector('.arc-sleep-footer .card-note');
    assert.ok(footerNote);
    assert.match(footerNote.textContent, /RTSS global frame limiter is application-wide\./);
    assert.match(footerNote.textContent, /adapter-wide 3D profile/);
    assert.match(footerNote.textContent, /Base FPS Cap is shared with Graphics\./);
  });
});

test('existing Arc Sleep layout classes and live selectors are preserved', async () => {
  await withPage({}, async ({ container }) => {
    assert.ok(container.querySelector('[data-arc-sleep-save-state]'));
    assert.ok(container.querySelector('.arc-sleep-hero'));
    assert.ok(container.querySelector('[data-arc-sleep-caps]'));
    assert.ok(container.querySelector('[data-arc-sleep-status]'));
    assert.ok(container.querySelector('[data-arc-sleep-diagnostics]'));

    const panels = container.querySelector('.arc-sleep-panels');
    assert.ok(panels);
    assert.equal(panels.children.length, 3);
    assert.equal(panels.children[2].classList.contains('arc-sleep-base-cap'), true);
    assert.equal(container.querySelectorAll('.arc-sleep-fields').length, 2);
    assert.equal(container.querySelectorAll('input.arc-sleep-number').length, 5);
    assert.equal(container.querySelectorAll('input.arc-sleep-toggle').length, 2);
    assert.equal(container.querySelectorAll('[data-arc-sleep-base-cap-status]').length, 1);
    assert.ok(container.querySelector('.arc-sleep-footer'));
  });
});

test('every card animates in the shared animated mode and restores hidden only at rest', async () => {
  await withReducedMotion(false, () => withPage({}, async ({ container, storage }) => {
    for (const cardSpec of CARDS) {
      const { body, toggle } = cardFor(container, cardSpec.bodyId);
      const chevron = toggle.querySelector('.collapsible-section-chevron');
      const settle = () => body.dispatchEvent('transitionend', { propertyName: 'height' });

      toggle.click();
      assert.equal(body.hidden, false, cardSpec.id + ': hidden lifts while the height transition runs');
      assert.equal(body.classList.contains('is-hidden'), false, cardSpec.id);
      assert.equal(body.classList.contains('is-collapsed'), true, cardSpec.id);
      assert.equal(body.style.height, '0px', cardSpec.id);
      assert.equal(toggle.getAttribute('aria-expanded'), 'false', cardSpec.id);
      assert.equal(chevron.textContent, '▸', cardSpec.id);
      assert.deepEqual(storage.writes.at(-1), [cardSpec.storageKey, 'true'], cardSpec.id);
      settle();
      assert.equal(body.hidden, true, cardSpec.id + ': transitionend settles hidden');
      assert.equal(body.classList.contains('is-hidden'), true, cardSpec.id);
      assert.equal(body.style.height, '', cardSpec.id);

      toggle.click();
      assert.equal(body.hidden, false, cardSpec.id);
      assert.equal(body.classList.contains('is-collapsed'), false, cardSpec.id);
      assert.equal(body.style.height, '320px', cardSpec.id);
      assert.equal(toggle.getAttribute('aria-expanded'), 'true', cardSpec.id);
      assert.equal(chevron.textContent, '▾', cardSpec.id);
      assert.deepEqual(storage.writes.at(-1), [cardSpec.storageKey, 'false'], cardSpec.id);
      settle();
      assert.equal(body.classList.contains('is-hidden'), false, cardSpec.id);
      assert.equal(body.style.height, '', cardSpec.id);
    }
  }));
});

function externalChangeSnapshot(overrides = {}) {
  return defaultSnapshot({
    status: 'external-change',
    message: 'The IGCL frame limit changed outside Arc Power; Arc Sleep paused; the saved recovery journal is protected. Apply the Base FPS Cap or Resume to reclaim control.',
    activeLimiter: 'igcl',
    limiterRoute: 'igcl',
    rtssAvailable: true,
    limiterDeviceName: 'Mock Arc B580 Graphics (fixture) 12GB GDDR6',
    limiterDeviceKey: 'gpu-a',
    baseFrameLimit: { enabled: true, value: 60 },
    baseCapFps: 60,
    effectiveCapFps: 60,
    currentFrameLimitFps: 90,
    frameLimitEffectiveNow: false,
    policy: 'idle',
    idleEnabled: true,
    adaptiveEnabled: false,
    baseCapEnabled: true,
    limiterPaused: true,
    journalProtected: true,
    protectedLimiter: {
      source: 'igcl',
      deviceKey: 'gpu-a',
      deviceName: 'Mock Arc B580 Graphics (fixture) 12GB GDDR6',
    },
    diagnostics: { gpuUtilPct: 50, reportedFps: 60, fpsStatus: 'idle-priority', fastAdjustmentApplied: false },
    ...overrides,
  });
}

test('Base-only enabled says Base FPS Cap is active with Idle and Load Adaptive off', async () => {
  const snapshot = defaultSnapshot({
    status: 'ready',
    policy: null,
    idleEnabled: false,
    adaptiveEnabled: false,
    baseCapEnabled: true,
    limiterRoute: 'igcl',
    limiterPaused: false,
    journalProtected: false,
    protectedLimiter: null,
  });
  await withPage({ snapshot, settings: { idleEnabled: false, adaptiveEnabled: false } }, async ({ container }) => {
    const status = container.querySelector('[data-arc-sleep-status]');
    assert.equal(status.textContent, 'Base FPS Cap is active. Idle Cap and Load Adaptive are off.');
    assert.doesNotMatch(status.textContent, /Arc Sleep is disabled|Ready for input inactivity/);
    const summary = container.querySelector('.arc-sleep-summary');
    assert.deepEqual(summary.querySelectorAll('strong').map((node) => node.textContent), ['IGCL', '60 FPS', '60 FPS']);
  });
});

test('legacy disabled snapshot with an enabled Base Cap also reports Base FPS Cap active', async () => {
  const snapshot = defaultSnapshot({
    status: 'disabled',
    policy: null,
    baseFrameLimit: { enabled: true, value: 90 },
    baseCapFps: 90,
    effectiveCapFps: 90,
    currentFrameLimitFps: 90,
  });
  await withPage({ snapshot, settings: { idleEnabled: false, adaptiveEnabled: false } }, async ({ container }) => {
    const status = container.querySelector('[data-arc-sleep-status]');
    assert.equal(status.textContent, 'Base FPS Cap is active. Idle Cap and Load Adaptive are off.');
  });
});

test('paused IGCL external-change identifies IGCL + protectedLimiter and offers a clean Resume', async () => {
  let current = externalChangeSnapshot();
  let appliedArgs = null;
  await withPage({
    snapshot: () => current,
    graphicsState: defaultGraphicsState({ values: { frameLimit: { enabled: true, value: 60 } } }),
    graphicsApplyImpl: (...args) => {
      appliedArgs = args;
      current = defaultSnapshot({
        status: 'idle',
        policy: 'idle',
        idleEnabled: true,
        adaptiveEnabled: false,
        baseCapEnabled: true,
        limiterRoute: 'igcl',
        limiterPaused: false,
        journalProtected: false,
        protectedLimiter: null,
      });
      return {
        perControl: { frameLimit: { ok: true, source: 'igcl' } },
        graphicsState: { values: { frameLimit: { enabled: true, value: 60 } } },
      };
    },
  }, async ({ container, calls }) => {
    const status = container.querySelector('[data-arc-sleep-status]');
    const statusText = status.textContent;
    assert.ok(statusText.includes('The IGCL frame limit changed outside Arc Power (Mock Arc B580 Graphics (fixture) 12GB GDDR6); Arc Sleep paused; the saved recovery journal is protected. Apply the Base FPS Cap or Resume to reclaim control.'), statusText);
    assert.ok(!statusText.includes('released control'));
    const summary = container.querySelector('.arc-sleep-summary');
    assert.deepEqual(summary.querySelectorAll('strong').map((node) => node.textContent), ['IGCL · Paused', '60 FPS', 'Paused']);
    const diagnostics = container.querySelector('[data-arc-sleep-diagnostics]');
    assert.ok(diagnostics.textContent.includes('Control paused for Mock Arc B580 Graphics (fixture) 12GB GDDR6'));
    assert.ok(diagnostics.textContent.includes('the IGCL frame limit changed outside Arc Power'));
    assert.ok(diagnostics.textContent.includes('The recovery journal is protected. Apply the Base FPS Cap or Resume to reclaim control.'));

    const baseStatus = container.querySelector('[data-arc-sleep-base-cap-status]');
    assert.ok(baseStatus.textContent.includes('The IGCL frame limit is paused on Mock Arc B580 Graphics (fixture) 12GB GDDR6'));
    assert.ok(baseStatus.textContent.includes('Resume Arc Sleep to reclaim control.'));

    const apply = container.querySelector('.arc-sleep-base-apply');
    assert.ok(apply);
    assert.equal(apply.hidden, false, 'Resume stays visible even when the Base panel has no draft changes');
    assert.equal(apply.disabled, false);
    assert.equal(apply.textContent, 'Resume Arc Sleep');

    apply.click();
    await flush();
    assert.equal(calls.graphicsApply.length, 1);
    assert.deepEqual(appliedArgs, [0, { frameLimit: { enabled: true, value: 60 } }, 'B580']);
    assert.equal(status.textContent, 'Idle Cap is active.');
    assert.equal(apply.hidden, true, 'Resume hides once control is reclaimed');
    assert.equal(container.querySelector('[data-arc-sleep-base-cap-status]').textContent, 'Arc Sleep resumed control.');
  });
});

test('paused RTSS external-change reports RTSS · Paused and Reclaim Control', async () => {
  const snapshot = externalChangeSnapshot({
    activeLimiter: 'rtss',
    limiterRoute: 'rtss',
    limiterDeviceName: null,
    limiterDeviceKey: null,
    protectedLimiter: { source: 'rtss', deviceKey: null, deviceName: null },
    rtssAvailable: true,
    policy: 'idle',
    idleEnabled: true,
  });
  await withPage({
    snapshot,
    graphicsState: defaultGraphicsState({
      frameLimitSource: 'rtss',
      values: { frameLimit: { enabled: true, value: 60 } },
    }),
  }, async ({ container }) => {
    const summary = container.querySelector('.arc-sleep-summary');
    assert.deepEqual(summary.querySelectorAll('strong').map((node) => node.textContent), ['RTSS · Paused', '60 FPS', 'Paused']);
    const status = container.querySelector('[data-arc-sleep-status]');
    assert.ok(status.textContent.includes('The RTSS frame limit changed outside Arc Power; Arc Sleep paused; the saved recovery journal is protected. Apply the Base FPS Cap or Resume to reclaim control.'), status.textContent);
    assert.ok(!status.textContent.includes('IGCL'));
    const baseStatus = container.querySelector('[data-arc-sleep-base-cap-status]');
    assert.ok(baseStatus.textContent.includes('The RTSS frame limit is paused; the recovery journal is protected. Resume Arc Sleep to reclaim control.'), baseStatus.textContent);
    const apply = container.querySelector('.arc-sleep-base-apply');
    assert.equal(apply.hidden, false);
    assert.equal(apply.disabled, false);
    assert.equal(apply.textContent, 'Resume Arc Sleep');
  });
});

test('invalid recovery-pending journal gives honest copy and retry affordances', async () => {
  const snapshot = defaultSnapshot({
    status: 'recovery-pending',
    message: 'The saved FPS limiter recovery record is invalid; Arc Sleep paused to avoid changing an unverified cap.',
    activeLimiter: 'igcl',
    limiterRoute: 'igcl',
    rtssAvailable: true,
    limiterDeviceName: 'Arc B580',
    limiterDeviceKey: 'gpu-a',
    baseFrameLimit: { enabled: true, value: 60 },
    baseCapFps: 60,
    effectiveCapFps: 60,
    policy: null,
    idleEnabled: false,
    adaptiveEnabled: false,
    baseCapEnabled: true,
    limiterPaused: true,
    journalProtected: true,
    protectedLimiter: { source: 'igcl', deviceKey: 'gpu-a', deviceName: 'Arc B580' },
    diagnostics: { gpuUtilPct: null, reportedFps: null, fpsStatus: 'disabled', fastAdjustmentApplied: false },
  });
  await withPage({ snapshot, settings: { idleEnabled: false, adaptiveEnabled: false } }, async ({ container, calls }) => {
    const status = container.querySelector('[data-arc-sleep-status]');
    assert.ok(status.textContent.startsWith('The saved FPS limiter recovery record is invalid; Arc Sleep paused to avoid changing an unverified cap.'), status.textContent);
    assert.ok(status.textContent.includes('Save policies or Apply the Base FPS Cap to retry.'));
    const diagnostics = container.querySelector('[data-arc-sleep-diagnostics]');
    assert.ok(diagnostics.textContent.includes('The saved recovery record is invalid'));
    assert.ok(diagnostics.textContent.includes('Save policies or Apply the Base FPS Cap to discard it and retry.'));

    const runtimeActions = container.querySelector('[data-arc-sleep-runtime-actions]');
    assert.equal(runtimeActions.hidden, false);
    const retry = container.querySelector('[data-arc-sleep-retry]');
    assert.equal(retry.hidden, false);
    assert.equal(retry.disabled, false);
    assert.equal(retry.textContent, 'Save policies to retry');

    const apply = container.querySelector('.arc-sleep-base-apply');
    assert.equal(apply.hidden, false, 'explicit Base Cap Apply is visible for recovery retry');
    assert.equal(apply.disabled, false);
    assert.equal(apply.textContent, 'Apply Base Cap');
    const baseStatus = container.querySelector('[data-arc-sleep-base-cap-status]');
    assert.ok(baseStatus.textContent.includes('Recovery is pending for the IGCL frame limit on Arc B580'));
    assert.ok(baseStatus.textContent.includes('Apply the Base FPS Cap or Save policies to retry.'));

    retry.click();
    await flush();
    assert.equal(calls.profilesSettingsSave.length, 1, 'retry saves the current policies');
    assert.deepEqual(calls.profilesSettingsSave[0].arcSleep, {
      idleEnabled: false,
      adaptiveEnabled: false,
      idleAfterSeconds: 300,
      idleFps: 30,
      adaptiveMinFps: 60,
      adaptiveMaxFps: 144,
      adaptiveTargetLoadPct: 85,
    });
    assert.equal(calls.graphicsApply.length, 0);
    assert.equal(container.querySelector('[data-arc-sleep-save-state]').textContent, 'Saved');
  });
});

test('recovery-pending without a controller message still says journal protected and offers retry', async () => {
  const snapshot = defaultSnapshot({
    status: 'recovery-pending',
    message: null,
    activeLimiter: 'rtss',
    limiterRoute: 'rtss',
    limiterPaused: true,
    journalProtected: true,
    protectedLimiter: { source: 'rtss', deviceKey: null, deviceName: null },
    policy: null,
    idleEnabled: false,
    adaptiveEnabled: false,
    baseCapEnabled: false,
    baseFrameLimit: null,
    baseCapFps: null,
    effectiveCapFps: null,
    diagnostics: { gpuUtilPct: null, reportedFps: null, fpsStatus: 'disabled', fastAdjustmentApplied: false },
  });
  await withPage({ snapshot }, async ({ container }) => {
    const status = container.querySelector('[data-arc-sleep-status]');
    assert.ok(status.textContent.includes('Arc Sleep is recovering the previous frame limit; the recovery journal is protected. Save policies or Apply the Base FPS Cap to retry.'), status.textContent);
    assert.ok(!status.textContent.includes('Restoring the previous frame limit...'));
    assert.equal(container.querySelector('[data-arc-sleep-retry]').hidden, false);
    assert.equal(container.querySelector('.arc-sleep-base-apply').hidden, false);
  });
});

test('elevation-required explains administrator access and keeps controller retry when available', async () => {
  const unelevated = defaultSnapshot({
    status: 'elevation-required',
    message: 'Arc Power needs administrator access to manage Arc Sleep and the Base FPS Cap. Restart Arc Power as administrator.',
    activeLimiter: null,
    limiterRoute: null,
    rtssAvailable: false,
    limiterDeviceName: null,
    limiterDeviceKey: null,
    baseFrameLimit: null,
    baseCapFps: null,
    effectiveCapFps: null,
    currentFrameLimitFps: null,
    frameLimitEffectiveNow: false,
    policy: null,
    idleEnabled: false,
    adaptiveEnabled: false,
    baseCapEnabled: false,
    limiterPaused: false,
    journalProtected: false,
    protectedLimiter: null,
    diagnostics: { gpuUtilPct: null, reportedFps: null, fpsStatus: 'gpu-unavailable', fastAdjustmentApplied: false },
  });
  await withPage({
    snapshot: unelevated,
    baseCapGetImpl: async () => { throw new Error('Arc Power needs administrator access to manage Arc Sleep and the Base FPS Cap. Restart Arc Power as administrator.'); },
  }, async ({ container }) => {
    const status = container.querySelector('[data-arc-sleep-status]');
    assert.ok(status.textContent.includes('administrator access'));
    assert.ok(status.textContent.includes('Restart Arc Power as administrator.'));
    const diagnostics = container.querySelector('[data-arc-sleep-diagnostics]');
    assert.equal(diagnostics.textContent, 'Restart Arc Power as administrator to manage Arc Sleep and the Base FPS Cap.');
    assert.equal(container.querySelector('[data-arc-sleep-runtime-actions]').hidden, true, 'unelevated host has no controller retry');
    const baseStatus = container.querySelector('[data-arc-sleep-base-cap-status]');
    assert.ok(baseStatus.textContent.includes('FPS limiter status unavailable: Arc Power needs administrator access'));
    assert.equal(container.querySelector('.arc-sleep-base-cap-actions button').textContent, 'Retry check');
    assert.equal(container.querySelector('.arc-sleep-base-cap-actions button').hidden, false);
  });

  const transient = defaultSnapshot({
    ...unelevated,
    idleEnabled: true,
    limiterPaused: true,
    activeLimiter: 'igcl',
    limiterRoute: 'igcl',
    rtssAvailable: true,
    baseFrameLimit: { enabled: true, value: 60 },
    baseCapFps: 60,
    effectiveCapFps: 60,
    baseCapEnabled: true,
  });
  await withPage({
    snapshot: transient,
    settings: { idleEnabled: true, adaptiveEnabled: false },
    graphicsState: defaultGraphicsState({ values: { frameLimit: { enabled: true, value: 60 } } }),
  }, async ({ container, calls }) => {
    const diagnostics = container.querySelector('[data-arc-sleep-diagnostics]');
    assert.ok(diagnostics.textContent.includes('Restart Arc Power as administrator; if already elevated, Save policies or Apply the Base FPS Cap to retry.'), diagnostics.textContent);
    const runtimeActions = container.querySelector('[data-arc-sleep-runtime-actions]');
    assert.equal(runtimeActions.hidden, false);
    const retry = container.querySelector('[data-arc-sleep-retry]');
    assert.equal(retry.hidden, false);
    assert.equal(retry.disabled, false);
    const apply = container.querySelector('.arc-sleep-base-apply');
    assert.equal(apply.hidden, false);
    assert.equal(apply.disabled, false);
    assert.equal(apply.textContent, 'Apply Base Cap');
    assert.ok(container.querySelector('[data-arc-sleep-base-cap-status]').textContent.includes('Administrator access is required. Restart Arc Power as administrator, or Apply the Base FPS Cap to retry.'));
    retry.click();
    await flush();
    assert.equal(calls.profilesSettingsSave.length, 1);
  });
});

test('error status shows the controller error and actionable diagnostics', async () => {
  await withPage({
    snapshot: defaultSnapshot({
      status: 'error',
      message: 'Could not save the limiter state.',
      activeLimiter: 'igcl',
      limiterRoute: 'igcl',
      idleEnabled: false,
      adaptiveEnabled: false,
      baseCapEnabled: false,
      limiterPaused: false,
      journalProtected: false,
      protectedLimiter: null,
    }),
  }, async ({ container }) => {
    const status = container.querySelector('[data-arc-sleep-status]');
    assert.equal(status.textContent, 'Could not save the limiter state.');
    const diagnostics = container.querySelector('[data-arc-sleep-diagnostics]');
    assert.ok(diagnostics.textContent.includes('paused after an error'));
    assert.ok(diagnostics.textContent.includes('Save policies or Apply the Base FPS Cap to retry.'));
    assert.equal(container.querySelector('[data-arc-sleep-runtime-actions]').hidden, true);
  });

  await withPage({
    snapshot: defaultSnapshot({ status: 'error', message: null }),
  }, async ({ container }) => {
    const status = container.querySelector('[data-arc-sleep-status]');
    assert.ok(status.textContent.includes('Arc Sleep encountered an error.'));
    assert.ok(status.textContent.includes('save policies or apply the Base FPS Cap to retry.'));
  });
});
