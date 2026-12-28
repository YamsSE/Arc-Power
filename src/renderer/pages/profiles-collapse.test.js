import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { el } from '../dom.ts';
import {
  collapsibleSectionBody,
  collapsibleSectionToggleButton,
  setCollapsibleSectionCollapsed,
} from '../components/collapsible-section.ts';
import {
  CARD_COLLAPSE_IDS,
  CARD_COLLAPSE_REGISTRY,
  readCardCollapsed,
  writeCardCollapsed,
} from '../pure/card-collapse.ts';

const profilesSource = readFileSync(new URL('./profiles.ts', import.meta.url), 'utf8');

const SLICE_CARDS = {
  profilesStartAtBoot: {
    storageKey: 'arcpower.profiles.startAtBootCollapsed.v1',
    bodyId: 'profiles-boot-collapse-body',
    name: 'Start at boot',
    pageBodyClass: 'boot-card-body',
    headingCopyClass: 'arc-card-copy',
    toggleClass: 'arc-boot-toggle',
    chevronClass: 'arc-boot-chevron',
  },
  profilesList: {
    storageKey: 'arcpower.profiles.profilesCollapsed.v1',
    bodyId: 'profiles-list-collapse-body',
    name: 'Profiles',
    pageBodyClass: 'profile-list-body',
    headingCopyClass: 'profile-browser-title',
    toggleClass: 'profile-browser-toggle',
    chevronClass: 'profile-browser-chevron',
  },
  profilesInstalledGames: {
    storageKey: 'arcpower.profiles.installedGamesCollapsed.v1',
    bodyId: 'profiles-games-collapse-body',
    name: 'Installed Games',
    pageBodyClass: 'profile-browser-body',
    headingCopyClass: 'profile-browser-title',
    toggleClass: 'profile-browser-toggle',
    chevronClass: 'profile-browser-chevron',
  },
};

function fakeStorage(initial = {}) {
  const map = new Map(Object.entries(initial));
  const writes = [];
  return {
    getItem: (key) => (map.has(key) ? map.get(key) : null),
    setItem: (key, value) => {
      writes.push([key, String(value)]);
      map.set(key, String(value));
    },
    map,
    writes,
  };
}

function withFakeStorage(initial, run) {
  const storage = fakeStorage(initial);
  const previous = Object.getOwnPropertyDescriptor(globalThis, 'localStorage');
  Object.defineProperty(globalThis, 'localStorage', { configurable: true, value: storage });
  try {
    return run(storage);
  } finally {
    if (previous) Object.defineProperty(globalThis, 'localStorage', previous);
    else delete globalThis.localStorage;
  }
}

class FakeElement {
  constructor(tagName) {
    this.tagName = String(tagName).toUpperCase();
    this.attributes = {};
    this.children = [];
    this.listeners = new Map();
    this.className = '';
    this.dataset = {};
    this.hidden = false;
    this._textContent = '';
    this.style = {};
    this.scrollHeight = 320;
    this.offsetHeight = 10;
  }
  get classList() {
    const self = this;
    const tokens = () => self.className.split(/\s+/).filter(Boolean);
    const write = (set) => { self.className = [...set].join(' '); };
    return {
      contains: (name) => tokens().includes(name),
      add: (...names) => { const current = new Set(tokens()); for (const name of names) current.add(name); write(current); },
      remove: (...names) => { const current = new Set(tokens()); for (const name of names) current.delete(name); write(current); },
      toggle: (name, force) => {
        const current = new Set(tokens());
        const shouldSet = force === undefined ? !current.has(name) : Boolean(force);
        if (shouldSet) current.add(name);
        else current.delete(name);
        write(current);
        return shouldSet;
      },
    };
  }
  setAttribute(name, value) {
    this.attributes[name] = String(value);
    if (name === 'hidden') this.hidden = true;
  }
  getAttribute(name) {
    return Object.hasOwn(this.attributes, name) ? this.attributes[name] : null;
  }
  hasAttribute(name) {
    return Object.hasOwn(this.attributes, name);
  }
  removeAttribute(name) {
    delete this.attributes[name];
    if (name === 'hidden') this.hidden = false;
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
  set title(value) { this.attributes.title = String(value); }
  get title() { return this.attributes.title ?? ''; }
  set textContent(value) {
    this._textContent = String(value);
  }
  get textContent() {
    return this._textContent + this.children.map((child) => (typeof child === 'string' ? child : child.textContent)).join('');
  }
  addEventListener(name, listener) {
    this.listeners.set(name, [...(this.listeners.get(name) ?? []), listener]);
  }
  append(...children) {
    for (const child of children) {
      if (child === null || child === undefined) continue;
      this.children.push(child);
    }
  }
  contains(node) {
    if (this === node) return true;
    return this.children.some((child) => child && typeof child === 'object' && child.contains?.(node));
  }
  querySelector(selector) {
    if (!selector.startsWith('.')) throw new Error('FakeElement only supports class selectors: ' + selector);
    const needle = selector.slice(1);
    const walk = (node) => {
      for (const child of node.children) {
        if (!child || typeof child !== 'object') continue;
        if (child.classList.contains(needle)) return child;
        const found = walk(child);
        if (found) return found;
      }
      return null;
    };
    return walk(this);
  }
  focus() {
    if (globalThis.document) globalThis.document.activeElement = this;
  }
  click() {
    for (const listener of this.listeners.get('click') ?? []) {
      listener({ target: this, currentTarget: this });
    }
  }
}

function withFakeDocument(run, reducedMotion = true) {
  const previous = Object.getOwnPropertyDescriptor(globalThis, 'document');
  const previousMatchMedia = Object.getOwnPropertyDescriptor(globalThis, 'matchMedia');
  const fakeDocument = {
    activeElement: null,
    createElement: (tagName) => new FakeElement(tagName),
  };
  Object.defineProperty(globalThis, 'document', { configurable: true, value: fakeDocument });
  Object.defineProperty(globalThis, 'matchMedia', {
    configurable: true,
    value: (query) => ({
      matches: reducedMotion && String(query).includes('prefers-reduced-motion'),
      media: String(query),
      addEventListener() {},
      removeEventListener() {},
    }),
  });
  try {
    return run(fakeDocument);
  } finally {
    if (previous) Object.defineProperty(globalThis, 'document', previous);
    else delete globalThis.document;
    if (previousMatchMedia) Object.defineProperty(globalThis, 'matchMedia', previousMatchMedia);
    else delete globalThis.matchMedia;
  }
}

function sourceRegion(startMarker, endMarker) {
  const start = profilesSource.indexOf(startMarker);
  assert.ok(start >= 0, 'missing start marker: ' + startMarker);
  const end = profilesSource.indexOf(endMarker, start + startMarker.length);
  assert.ok(end > start, 'missing end marker: ' + endMarker);
  return profilesSource.slice(start, end);
}

function matchingCloseIndex(text, openIndex) {
  const closers = { ')': '(', '}': '{', ']': '[' };
  const stack = [text[openIndex]];
  const modeStack = [];
  let mode = 'code';
  let i = openIndex + 1;
  while (i < text.length) {
    const ch = text[i];
    const next = text[i + 1];
    if (mode === 'sq') {
      if (ch === '\\') { i += 2; continue; }
      if (ch === "'") mode = modeStack.pop();
      i += 1;
      continue;
    }
    if (mode === 'dq') {
      if (ch === '\\') { i += 2; continue; }
      if (ch === '"') mode = modeStack.pop();
      i += 1;
      continue;
    }
    if (mode === 'tpl') {
      if (ch === '\\') { i += 2; continue; }
      if (ch === '`') { mode = modeStack.pop(); i += 1; continue; }
      if (ch === '$' && next === '{') {
        stack.push('${');
        modeStack.push('tpl');
        mode = 'code';
        i += 2;
        continue;
      }
      i += 1;
      continue;
    }
    if (ch === '/' && next === '/') {
      const newline = text.indexOf('\n', i + 2);
      i = newline === -1 ? text.length : newline + 1;
      continue;
    }
    if (ch === '/' && next === '*') {
      const end = text.indexOf('*/', i + 2);
      i = end === -1 ? text.length : end + 2;
      continue;
    }
    if (ch === "'") { modeStack.push('code'); mode = 'sq'; i += 1; continue; }
    if (ch === '"') { modeStack.push('code'); mode = 'dq'; i += 1; continue; }
    if (ch === '`') { modeStack.push('code'); mode = 'tpl'; i += 1; continue; }
    if (ch === '(' || ch === '{' || ch === '[') {
      stack.push(ch);
      i += 1;
      continue;
    }
    if (ch === ')' || ch === '}' || ch === ']') {
      if (ch === '}' && stack[stack.length - 1] === '${') {
        stack.pop();
        mode = modeStack.pop();
        i += 1;
        continue;
      }
      const open = stack.pop();
      assert.equal(open, closers[ch], 'mismatched delimiter at offset ' + i);
      if (stack.length === 0) return i;
      i += 1;
      continue;
    }
    i += 1;
  }
  throw new Error('unterminated call');
}

function callAt(text, marker) {
  const markerIndex = text.indexOf(marker);
  assert.ok(markerIndex >= 0, 'missing call marker: ' + marker);
  const openIndex = marker.includes('(')
    ? markerIndex + marker.indexOf('(')
    : text.indexOf('(', markerIndex + marker.length);
  assert.ok(openIndex >= 0, 'missing open paren for: ' + marker);
  const endIndex = matchingCloseIndex(text, openIndex);
  return text.slice(markerIndex, endIndex + 1);
}

test('profiles slice targets the three registered card ids and body ids', () => {
  for (const [id, expected] of Object.entries(SLICE_CARDS)) {
    assert.ok(CARD_COLLAPSE_IDS.includes(id), id);
    assert.equal(CARD_COLLAPSE_REGISTRY[id].storageKey, expected.storageKey, id);
    assert.equal(CARD_COLLAPSE_REGISTRY[id].bodyId, expected.bodyId, id);
  }
});

test('profiles page imports the shared collapsible helpers and card-collapse store', () => {
  assert.match(profilesSource, /import \{ collapsibleSectionBody, collapsibleSectionToggleButton, setCollapsibleSectionCollapsed \} from '\.\.\/components\/collapsible-section\.ts';/);
  assert.match(profilesSource, /import \{ readCardCollapsed, writeCardCollapsed \} from '\.\.\/pure\/card-collapse\.ts';/);
});

test('Start at boot card root, heading, toggle and body use the collapsible-card contract', () => {
  const bootRegion = sourceRegion(
    "let bootCollapsed = readCardCollapsed('profilesStartAtBoot');",
    '// Active state is per physical GPU',
  );
  assert.match(bootRegion, /let bootCollapsed = readCardCollapsed\('profilesStartAtBoot'\);/);

  const bootCardBlock = callAt(
    bootRegion,
    "el('section', { class: 'card boot-card arc-surface-card collapsible-card' }",
  );
  const bootHeadingBlock = callAt(
    bootCardBlock,
    "el('div', { class: 'arc-card-heading arc-boot-heading collapsible-section-heading collapsible-card-heading' }",
  );
  const bootToggleBlock = callAt(bootRegion, 'collapsibleSectionToggleButton');
  const bootBodyBlock = callAt(bootRegion, 'collapsibleSectionBody');

  assert.match(bootToggleBlock, /name: 'Start at boot'/);
  assert.match(bootToggleBlock, /controlsId: 'profiles-boot-collapse-body'/);
  assert.match(bootToggleBlock, /collapsed: bootCollapsed/);
  assert.match(bootToggleBlock, /eyebrow: \{ text: 'PROFILE AUTOMATION', className: 'arc-section-kicker' \}/);
  assert.match(bootToggleBlock, /title: \{ text: 'Start at boot', className: 'card-title' \}/);
  assert.match(bootToggleBlock, /trailing: \{ text: 'Apply the active profile automatically when Arc Power starts\. This is independent of Start with Windows, which only launches Arc Power\.', className: 'arc-card-subtitle' \}/);
  assert.match(bootToggleBlock, /setCollapsibleSectionCollapsed\(bootBody, bootToggle, 'Start at boot', bootCollapsed,\s*\{\s*mode: 'animated',\s*animate: true,\s*hiddenAtRest: true,\s*persist: \(\) => writeCardCollapsed\('profilesStartAtBoot', bootCollapsed\),\s*\}\)/);
  assert.doesNotMatch(bootToggleBlock, /renderList\s*\(/);
  assert.doesNotMatch(bootToggleBlock, /arc-card-status/);

  assert.match(bootHeadingBlock, /bootToggle,\s*el\('span', \{ class: `arc-card-status\$\{applyOnBoot \? ' is-active' : ''\}`, text: applyOnBoot \? 'ENABLED' : 'DISABLED' \}\),/);
  assert.ok(bootHeadingBlock.indexOf('bootToggle,') < bootHeadingBlock.indexOf('arc-card-status'));

  assert.match(bootBodyBlock, /id: 'profiles-boot-collapse-body'/);
  assert.match(bootBodyBlock, /className: `boot-card-body collapsible-card-body\$\{bootCollapsed \? ' is-hidden' : ''\}`/);
  assert.match(bootBodyBlock, /hidden: bootCollapsed/);
  assert.equal((bootBodyBlock.match(/bootCollapsed/g) ?? []).length, 2, 'only className and hidden depend on bootCollapsed; body children stay in the DOM');

  const bootRowIndex = bootBodyBlock.indexOf("el('div', { class: 'boot-row arc-setting-row' }");
  const bootReasonIndex = bootBodyBlock.indexOf('boot-reason');
  const bootHintCount = (bootBodyBlock.match(/card-note boot-hint/g) ?? []).length;
  assert.ok(bootRowIndex >= 0, 'boot checkbox row stays inside the collapse body');
  assert.ok(bootReasonIndex > bootRowIndex, 'reason note follows the checkbox row');
  assert.equal(bootHintCount, 2, 'existing startup and mismatch hints stay inside the body');
  assert.match(bootBodyBlock, /class: 'boot-checkbox'/);
  assert.match(bootBodyBlock, /onchange: \(ev: Event\) => void onBootToggle\(\(ev\.target as HTMLInputElement\)\.checked\)/);
  assert.match(bootBodyBlock, /class: `card-note boot-reason is-\$\{bootCopy\.reason\}`, role: 'status'/);
  assert.ok(bootCardBlock.includes('bootToggle') && bootCardBlock.includes('bootBody'));
  assert.doesNotMatch(bootBodyBlock, /arc-card-status/);
});

test('Profiles list card wraps the toolbar and list in the collapse body with no badge or collapsible rows', () => {
  const listRegion = sourceRegion(
    "let listCollapsed = readCardCollapsed('profilesList');",
    '\n    clear(root);',
  );
  assert.match(listRegion, /let listCollapsed = readCardCollapsed\('profilesList'\);/);

  const listCardBlock = callAt(
    listRegion,
    "el('section', { class: 'card profile-browser profile-list-card arc-surface-card collapsible-card' }",
  );
  const listHeadingBlock = callAt(
    listCardBlock,
    "el('div', { class: 'profile-browser-head collapsible-section-heading collapsible-card-heading' }",
  );
  const listToggleBlock = callAt(listRegion, 'collapsibleSectionToggleButton');
  const listBodyBlock = callAt(listRegion, 'collapsibleSectionBody');

  assert.match(listToggleBlock, /name: 'Profiles'/);
  assert.match(listToggleBlock, /controlsId: 'profiles-list-collapse-body'/);
  assert.match(listToggleBlock, /collapsed: listCollapsed/);
  assert.match(listToggleBlock, /title: \{ text: 'Profiles', className: 'card-title' \}/);
  assert.match(listToggleBlock, /trailing: \{ text: 'Each profile shows the physical GPU it belongs to\.', className: 'card-note' \}/);
  assert.match(listToggleBlock, /setCollapsibleSectionCollapsed\(listBody, listToggle, 'Profiles', listCollapsed,\s*\{\s*mode: 'animated',\s*animate: true,\s*hiddenAtRest: true,\s*persist: \(\) => writeCardCollapsed\('profilesList', listCollapsed\),\s*\}\)/);
  assert.doesNotMatch(listToggleBlock, /renderList\s*\(/);
  assert.doesNotMatch(listToggleBlock, /arc-card-status|profile-browser-count/);
  assert.match(listHeadingBlock, /listToggle,/);
  assert.doesNotMatch(listHeadingBlock, /arc-card-status|profile-browser-count|el\('span'/);

  assert.match(listBodyBlock, /id: 'profiles-list-collapse-body'/);
  assert.match(listBodyBlock, /className: `profile-list-body collapsible-card-body\$\{listCollapsed \? ' is-hidden' : ''\}`/);
  assert.match(listBodyBlock, /hidden: listCollapsed/);
  assert.equal((listBodyBlock.match(/listCollapsed/g) ?? []).length, 2, 'only className and hidden depend on listCollapsed');

  assert.match(listBodyBlock, /children:\s*\[\s*el\('div', \{ class: 'profile-browser-toolbar'/);
  assert.match(listBodyBlock, /class: 'btn btn-primary btn-sm profile-create', text: 'Add Profile \+', onClick: \(\) => void onCreate\(\)/);
  const toolbarOrder = ['profile-create', 'profile-export', 'profile-import', "text: 'Show'", "text: 'Sort'", 'profile-view-toggle'];
  let toolbarAt = -1;
  for (const marker of toolbarOrder) {
    const at = listBodyBlock.indexOf(marker);
    assert.ok(at > toolbarAt, 'toolbar order missing ' + marker);
    toolbarAt = at;
  }
  const statusAt = listBodyBlock.indexOf('profile-transfer-status');
  assert.ok(statusAt > listBodyBlock.indexOf('profile-view-toggle'), 'status follows the view toggle');
  assert.ok(statusAt < listBodyBlock.indexOf('profile-empty'), 'status stays inside the toolbar');
  assert.match(listBodyBlock, /profileTransferButtonState\(transferBusy\)/);
  assert.match(listBodyBlock, /PROFILE_TRANSFER_EXPORT_ARIA/);
  assert.match(listBodyBlock, /PROFILE_TRANSFER_IMPORT_ARIA/);
  assert.match(listBodyBlock, /PROFILE_TRANSFER_EXPORT_TITLE/);
  assert.match(listBodyBlock, /PROFILE_TRANSFER_IMPORT_TITLE/);
  assert.match(listBodyBlock, /dataset:\s*\{\s*transferMode:/);
  assert.match(listBodyBlock, /class: 'profile-transfer-status sr-only'/);
  assert.match(listBodyBlock, /role: 'status'/);
  assert.match(listBodyBlock, /'aria-live': 'polite'/);
  assert.match(listBodyBlock, /'aria-disabled': transferButtons\.exportButton\.ariaDisabled \? 'true' : undefined/);
  assert.match(listBodyBlock, /'aria-disabled': transferButtons\.importButton\.ariaDisabled \? 'true' : undefined/);
  assert.match(listBodyBlock, /is-busy/);
  assert.doesNotMatch(listBodyBlock, /(?<!aria-)disabled:/);
  assert.match(listBodyBlock, /text: 'Show'/);
  assert.match(listBodyBlock, /ariaLabel: 'Show profiles'/);
  assert.match(listBodyBlock, /text: 'Sort'/);
  assert.match(listBodyBlock, /ariaLabel: 'Sort profiles'/);
  assert.match(listBodyBlock, /class: 'profile-view-toggle'/);
  assert.match(listBodyBlock, /text: 'Grid'/);
  assert.match(listBodyBlock, /text: 'List'/);
  assert.match(listBodyBlock, /profile-empty/);
  assert.match(listBodyBlock, /profile-list profile-cards/);

  const toolbarIndex = listBodyBlock.indexOf('profile-browser-toolbar');
  const emptyIndex = listBodyBlock.indexOf('profile-empty');
  const rowsIndex = listBodyBlock.indexOf('profile-list profile-cards');
  assert.ok(toolbarIndex >= 0 && emptyIndex > toolbarIndex && rowsIndex > toolbarIndex, 'toolbar is first in the list body');

  const profileRowBlock = sourceRegion(
    'const profileRow = (p: Profile, active: boolean, deviceKey: string | null): HTMLElement => {',
    'const settingRow =',
  );
  assert.doesNotMatch(profileRowBlock, /collaps(?:ible|ed)|readCardCollapsed|writeCardCollapsed/);
});

test('Installed Games card moves actions into the body, omits the count until loaded and keeps modeToggle/notice outside', () => {
  const gamesRegion = sourceRegion(
    "let gamesCollapsed = readCardCollapsed('profilesInstalledGames');",
    'const openGameDetail = async',
  );
  assert.match(gamesRegion, /let gamesCollapsed = readCardCollapsed\('profilesInstalledGames'\);/);
  assert.match(gamesRegion, /const gamesCountLoaded = gameCatalogLoaded && !gameCatalogLoading && !gameCatalogSession\.loading && !gameCatalogSession\.scanLoading;/);

  const gamesCardBlock = callAt(
    gamesRegion,
    "el('section', { class: 'card profile-browser game-catalog-browser collapsible-card' }",
  );
  const gamesHeadingBlock = callAt(
    gamesCardBlock,
    "el('div', { class: 'profile-browser-head collapsible-section-heading collapsible-card-heading' }",
  );
  const gamesToggleBlock = callAt(gamesRegion, 'collapsibleSectionToggleButton');
  const gamesBodyBlock = callAt(gamesRegion, 'collapsibleSectionBody');

  assert.match(gamesToggleBlock, /name: 'Installed Games'/);
  assert.match(gamesToggleBlock, /controlsId: 'profiles-games-collapse-body'/);
  assert.match(gamesToggleBlock, /collapsed: gamesCollapsed/);
  assert.match(gamesToggleBlock, /title: \{ text: 'Installed Games', className: 'card-title' \}/);
  assert.match(gamesToggleBlock, /trailing: \{ text: 'Installed games remain here even when they are not running\.', className: 'card-note' \}/);
  assert.match(gamesToggleBlock, /setCollapsibleSectionCollapsed\(gamesBody, gamesToggle, 'Installed Games', gamesCollapsed,\s*\{\s*mode: 'animated',\s*animate: true,\s*hiddenAtRest: true,\s*persist: \(\) => writeCardCollapsed\('profilesInstalledGames', gamesCollapsed\),\s*\}\)/);
  assert.doesNotMatch(gamesToggleBlock, /renderGameCatalog\s*\(/);
  assert.doesNotMatch(gamesToggleBlock, /arc-card-status|profile-browser-count/);

  assert.match(gamesHeadingBlock, /gamesToggle,\s*gamesCountLoaded\s*\?\s*el\('span', \{ class: 'arc-card-status profile-browser-count', text: `\$\{gameCatalog\.length\} game\$\{gameCatalog\.length === 1 \? '' : 's'\}` \}\)\s*:\s*null,/);
  assert.ok(gamesHeadingBlock.indexOf('gamesToggle,') < gamesHeadingBlock.indexOf('profile-browser-count'));
  assert.doesNotMatch(gamesHeadingBlock, /profile-browser-actions|game-catalog-add|game-catalog-scan|game-catalog-refresh/);

  assert.match(gamesBodyBlock, /id: 'profiles-games-collapse-body'/);
  assert.match(gamesBodyBlock, /className: `profile-browser-body collapsible-card-body\$\{gamesCollapsed \? ' is-hidden' : ''\}`/);
  assert.match(gamesBodyBlock, /hidden: gamesCollapsed/);
  assert.equal((gamesBodyBlock.match(/gamesCollapsed/g) ?? []).length, 2, 'only className and hidden depend on gamesCollapsed');

  assert.match(gamesBodyBlock, /children:\s*\[\s*el\('div', \{ class: 'profile-browser-actions' \}/);
  assert.match(gamesBodyBlock, /class: 'btn btn-primary btn-sm game-catalog-add', text: 'Manually Add Game', onclick: \(\) => void addGameManually\(\)/);
  assert.match(gamesBodyBlock, /class: 'btn btn-ghost btn-sm game-catalog-scan', text: 'Scan for Games', onclick: \(\) => void scanGameCatalog\(\)/);
  assert.match(gamesBodyBlock, /class: 'btn btn-ghost btn-sm game-catalog-refresh', text: 'Refresh', onclick: \(\) => void scanGameCatalog\(\)/);
  assert.doesNotMatch(gamesBodyBlock, /profile-export|profile-import|profilesExportFile|profilesImportFile/);
  const addIndex = gamesBodyBlock.indexOf('game-catalog-add');
  const scanIndex = gamesBodyBlock.indexOf('game-catalog-scan');
  const refreshIndex = gamesBodyBlock.indexOf('game-catalog-refresh');
  const errorIndex = gamesBodyBlock.indexOf('game-catalog-empty');
  const gridIndex = gamesBodyBlock.indexOf('game-catalog-grid');
  assert.ok(addIndex >= 0 && addIndex < scanIndex && scanIndex < refreshIndex, 'game action order is preserved');
  assert.ok(errorIndex > refreshIndex && gridIndex > refreshIndex, 'catalog grid/loading/empty/error follow the actions');

  const modeIndex = gamesRegion.indexOf('root.append(modeToggle());');
  const attentionIndex = gamesRegion.indexOf('if (attentionNotice) root.append(attentionNotice);');
  const cardIndex = gamesRegion.indexOf("root.append(el('section', { class: 'card profile-browser game-catalog-browser collapsible-card' }");
  assert.ok(modeIndex >= 0 && attentionIndex > modeIndex && cardIndex > attentionIndex, 'mode toggle and attention notice stay outside the card');
  assert.doesNotMatch(gamesCardBlock, /modeToggle\(|gameAttentionNotice\(|game-catalog-attention/);
});

test('builds only read persisted collapse state and only toggle persist writes it', () => {
  const renderListBlock = sourceRegion('const renderList = (): void => {', 'const openProfileEditor = async');
  const renderGamesBlock = sourceRegion('const renderGameCatalog = (): void => {', 'const openGameDetail = async');

  assert.equal((renderListBlock.match(/readCardCollapsed\(/g) ?? []).length, 2);
  assert.equal((renderGamesBlock.match(/readCardCollapsed\(/g) ?? []).length, 1);
  assert.equal((profilesSource.match(/readCardCollapsed\(/g) ?? []).length, 3);
  const bootReadIndex = renderListBlock.indexOf("readCardCollapsed('profilesStartAtBoot')");
  const listReadIndex = renderListBlock.indexOf("readCardCollapsed('profilesList')");
  assert.ok(bootReadIndex >= 0 && bootReadIndex < renderListBlock.indexOf('collapsibleSectionBody', bootReadIndex));
  assert.ok(listReadIndex >= 0 && listReadIndex < renderListBlock.indexOf('collapsibleSectionBody', listReadIndex));
  const gamesReadIndex = renderGamesBlock.indexOf("readCardCollapsed('profilesInstalledGames')");
  assert.ok(gamesReadIndex >= 0 && gamesReadIndex < renderGamesBlock.indexOf('collapsibleSectionBody', gamesReadIndex));

  const writeCalls = profilesSource.match(/writeCardCollapsed\(/g) ?? [];
  const persistWrites = profilesSource.match(/persist: \(\) => writeCardCollapsed\(/g) ?? [];
  assert.equal(writeCalls.length, 3, 'writeCardCollapsed is called exactly once per card');
  assert.equal(persistWrites.length, 3, 'every write is inside the toggle persist callback');
});

test('existing rebuild paths still re-render and therefore reapply persisted collapse state', () => {
  assert.match(sourceRegion('const refresh = async', 'const renderList ='), /renderList\(\);/);
  assert.match(sourceRegion('const importProfiles =', 'const modeToggle ='), /renderList\(\);/);
  const exportBlock = sourceRegion('const exportProfiles =', 'const importProfiles =');
  const importBlock = sourceRegion('const importProfiles =', 'const modeToggle =');
  assert.match(exportBlock, /if \(transferBusy\) return;/);
  assert.match(exportBlock, /profileTransferMockToast\('export'\)/);
  assert.match(exportBlock, /api\.profilesExportFile\(\)/);
  assert.doesNotMatch(exportBlock, /profilesExport\(/);
  assert.doesNotMatch(exportBlock, /renderList\(/);
  assert.match(importBlock, /if \(transferBusy\) return;/);
  assert.match(importBlock, /profileTransferMockToast\('import'\)/);
  assert.match(importBlock, /api\.profilesImportFile\(\)/);
  assert.match(importBlock, /profileTransferImportOutcome\(/);
  assert.doesNotMatch(importBlock, /profilesImport\(/);
  assert.doesNotMatch(profilesSource, /createObjectURL/);
  assert.doesNotMatch(profilesSource, /new Blob/);
  assert.doesNotMatch(profilesSource, /link\.download/);
  assert.doesNotMatch(profilesSource, /input\.type = 'file'/);
  assert.doesNotMatch(profilesSource, /Arc-Power-Profile\.json/);
  assert.doesNotMatch(profilesSource, /Nothing to import/);
  assert.doesNotMatch(profilesSource, /The file contains no profiles\./);
  assert.doesNotMatch(profilesSource, /No profiles applied/);
  assert.match(sourceRegion('const modeToggle =', 'const syncGameCatalogSession ='), /renderList\(\);/);
  assert.match(sourceRegion('const scanGameCatalog = async', 'const addGameManually ='), /renderGameCatalog\(\);/);
  assert.match(sourceRegion('const addGameManually = async', 'const openGameView ='), /renderGameCatalog\(\);/);
  assert.match(sourceRegion('const openGameView = (', 'const refresh = async'), /renderGameCatalog\(\);/);
  assert.match(sourceRegion('const renderGameDetail =', 'const scanGameCatalog ='), /renderGameCatalog\(\);/);
});

test('existing Profiles and game catalog selectors remain present', () => {
  const selectors = [
    'card boot-card arc-surface-card collapsible-card',
    'card profile-browser profile-list-card arc-surface-card collapsible-card',
    'card profile-browser game-catalog-browser collapsible-card',
    'profile-browser-head collapsible-section-heading collapsible-card-heading',
    'profile-browser-toolbar',
    'profile-browser-actions',
    'profile-view-toggle',
    'profile-filter',
    'profile-filter-label',
    'profile-empty',
    'profile-list profile-cards',
    'profile-grid',
    'profile-list-mode',
    'profile-create',
    'profile-row',
    'profile-edit-button',
    'profile-gpu-badge',
    'game-catalog-card',
    'game-catalog-grid',
    'game-catalog-artwork',
    'game-catalog-copy',
    'game-catalog-empty',
    'game-catalog-add',
    'game-catalog-scan',
    'game-catalog-refresh',
    'game-catalog-attention',
    'game-profile-detail',
    'game-profile-back',
    'game-catalog-browser',
    'boot-checkbox',
    'boot-reason',
    'boot-row arc-setting-row',
    'arc-card-status',
    'arc-section-kicker',
  ];
  for (const selector of selectors) {
    assert.ok(profilesSource.includes(selector), 'missing selector: ' + selector);
  }
});

test('collapsed persisted state renders hidden body, is-hidden, aria-expanded=false and chevron without writing', () => {
  withFakeDocument((fakeDocument) => {
    for (const [id, card] of Object.entries(SLICE_CARDS)) {
      withFakeStorage({ [card.storageKey]: 'true' }, (storage) => {
        const collapsed = readCardCollapsed(id);
        assert.equal(collapsed, true, id);
        assert.equal(storage.writes.length, 0, id + ' read must not write');

        const body = collapsibleSectionBody({
          id: card.bodyId,
          className: card.pageBodyClass + ' collapsible-card-body' + (collapsed ? ' is-hidden' : ''),
          hidden: collapsed,
          children: [],
        });
        let next = collapsed;
        const toggle = collapsibleSectionToggleButton({
          name: card.name,
          controlsId: card.bodyId,
          collapsed,
          toggleClass: card.toggleClass,
          headingCopyClass: card.headingCopyClass,
          chevronClass: card.chevronClass,
          title: { text: card.name, className: 'card-title' },
          onToggle: () => {
            next = !next;
            setCollapsibleSectionCollapsed(body, toggle, card.name, next, {
              mode: 'animated',
              animate: true,
              hiddenAtRest: true,
              persist: () => writeCardCollapsed(id, next),
            });
          },
        });

        assert.equal(storage.writes.length, 0, id + ' build must not write');
        assert.equal(body.getAttribute('id'), card.bodyId, id);
        assert.ok(body.className.includes(card.pageBodyClass), id);
        assert.ok(body.className.includes('collapsible-card-body'), id);
        assert.ok(body.className.includes('is-hidden'), id);
        assert.equal(body.hidden, true, id);
        assert.equal(body.getAttribute('hidden'), '', id);
        assert.equal(toggle.getAttribute('aria-controls'), card.bodyId, id);
        assert.equal(toggle.getAttribute('aria-expanded'), 'false', id);
        assert.equal(toggle.getAttribute('aria-label'), 'Expand ' + card.name, id);
        assert.equal(toggle.getAttribute('title'), 'Expand ' + card.name, id);
        const chevron = toggle.querySelector('.collapsible-section-chevron');
        assert.ok(chevron, id + ' has chevron');
        assert.equal(chevron.textContent, '\u25B8', id);

        const interactiveTags = new Set(['BUTTON', 'INPUT', 'SELECT', 'TEXTAREA', 'A', 'LABEL']);
        const checkDescendants = (node) => {
          for (const child of node.children) {
            if (!child || typeof child !== 'object') continue;
            assert.equal(interactiveTags.has(child.tagName), false, id + ' toggle has interactive descendant ' + child.tagName);
            assert.equal((child.listeners.get('click') ?? []).length, 0, id + ' toggle descendant has click handler');
            checkDescendants(child);
          }
        };
        checkDescendants(toggle);

        toggle.click();
        assert.equal(storage.writes.length, 1, id + ' toggle writes once');
        assert.deepEqual(storage.writes[0], [card.storageKey, 'false'], id);
        assert.equal(body.hidden, false, id);
        assert.equal(body.classList.contains('is-hidden'), false, id);
        assert.equal(toggle.getAttribute('aria-expanded'), 'true', id);
        assert.equal(toggle.getAttribute('aria-label'), 'Collapse ' + card.name, id);
        assert.equal(toggle.getAttribute('title'), 'Collapse ' + card.name, id);
        assert.equal(chevron.textContent, '\u25BE', id);
        assert.equal(fakeDocument.activeElement, null, id);

        toggle.click();
        assert.equal(storage.writes.length, 2, id + ' toggle writes again');
        assert.deepEqual(storage.writes[1], [card.storageKey, 'true'], id);
        assert.equal(body.hidden, true, id);
        assert.equal(body.classList.contains('is-hidden'), true, id);
        assert.equal(toggle.getAttribute('aria-expanded'), 'false', id);
        assert.equal(chevron.textContent, '\u25B8', id);
      });
    }
  });
});

test('status and count badges stay siblings outside the toggle and visible while the body is collapsed', () => {
  withFakeDocument(() => {
    withFakeStorage({}, () => {
      const bootCollapsed = readCardCollapsed('profilesStartAtBoot');
      const bootBody = collapsibleSectionBody({
        id: SLICE_CARDS.profilesStartAtBoot.bodyId,
        className: 'boot-card-body collapsible-card-body',
        hidden: bootCollapsed,
        children: [el('div', { class: 'boot-row arc-setting-row' })],
      });
      const bootToggle = collapsibleSectionToggleButton({
        name: 'Start at boot',
        controlsId: SLICE_CARDS.profilesStartAtBoot.bodyId,
        collapsed: bootCollapsed,
        toggleClass: SLICE_CARDS.profilesStartAtBoot.toggleClass,
        headingCopyClass: SLICE_CARDS.profilesStartAtBoot.headingCopyClass,
        chevronClass: SLICE_CARDS.profilesStartAtBoot.chevronClass,
        title: { text: 'Start at boot', className: 'card-title' },
        onToggle: () => {},
      });
      const bootHeading = el('div', { class: 'arc-card-heading arc-boot-heading collapsible-section-heading collapsible-card-heading' }, [
        bootToggle,
        el('span', { class: 'arc-card-status', text: 'DISABLED' }),
      ]);
      const bootBadge = bootHeading.children[1];
      assert.equal(bootBadge.getAttribute('hidden'), null);
      assert.equal(bootToggle.contains(bootBadge), false);
      assert.equal(bootBody.contains(bootBadge), false);

      const gamesBody = collapsibleSectionBody({
        id: SLICE_CARDS.profilesInstalledGames.bodyId,
        className: 'profile-browser-body collapsible-card-body is-hidden',
        hidden: true,
        children: [el('div', { class: 'profile-browser-actions' })],
      });
      const gamesToggle = collapsibleSectionToggleButton({
        name: 'Installed Games',
        controlsId: SLICE_CARDS.profilesInstalledGames.bodyId,
        collapsed: true,
        toggleClass: SLICE_CARDS.profilesInstalledGames.toggleClass,
        headingCopyClass: SLICE_CARDS.profilesInstalledGames.headingCopyClass,
        chevronClass: SLICE_CARDS.profilesInstalledGames.chevronClass,
        title: { text: 'Installed Games', className: 'card-title' },
        onToggle: () => {},
      });
      const countBadge = el('span', { class: 'arc-card-status profile-browser-count', text: '3 games' });
      const gamesHeading = el('div', { class: 'profile-browser-head collapsible-section-heading collapsible-card-heading' }, [
        gamesToggle,
        countBadge,
      ]);
      assert.equal(gamesHeading.children[1], countBadge);
      assert.equal(countBadge.getAttribute('hidden'), null);
      assert.equal(gamesToggle.contains(countBadge), false);
      assert.equal(gamesBody.contains(countBadge), false);
      assert.equal(gamesBody.getAttribute('hidden'), '');
    });
  });
});

test('every slice card animates in the shared animated mode and restores hidden only at rest', () => {
  withFakeDocument(() => {
    withFakeStorage({}, (storage) => {
      for (const [id, card] of Object.entries(SLICE_CARDS)) {
        const body = collapsibleSectionBody({
          id: card.bodyId,
          className: card.pageBodyClass + ' collapsible-card-body',
          hidden: false,
          children: [],
        });
        let next = false;
        const toggle = collapsibleSectionToggleButton({
          name: card.name,
          controlsId: card.bodyId,
          collapsed: next,
          toggleClass: card.toggleClass,
          headingCopyClass: card.headingCopyClass,
          chevronClass: card.chevronClass,
          title: { text: card.name, className: 'card-title' },
          onToggle: () => {
            next = !next;
            setCollapsibleSectionCollapsed(body, toggle, card.name, next, {
              mode: 'animated',
              animate: true,
              hiddenAtRest: true,
              persist: () => writeCardCollapsed(id, next),
            });
          },
        });
        const chevron = toggle.querySelector('.collapsible-section-chevron');
        const settle = () => {
          for (const listener of body.listeners.get('transitionend') ?? []) listener({ target: body, propertyName: 'height' });
        };

        toggle.click();
        assert.equal(body.hidden, false, id + ': hidden lifts while the height transition runs');
        assert.equal(body.classList.contains('is-hidden'), false, id);
        assert.equal(body.classList.contains('is-collapsed'), true, id);
        assert.equal(body.style.height, '0px', id);
        assert.equal(toggle.getAttribute('aria-expanded'), 'false', id);
        assert.equal(chevron.textContent, '▸', id);
        assert.deepEqual(storage.writes.at(-1), [card.storageKey, 'true'], id);
        settle();
        assert.equal(body.hidden, true, id + ': transitionend settles hidden');
        assert.equal(body.classList.contains('is-hidden'), true, id);
        assert.equal(body.style.height, '', id);

        toggle.click();
        assert.equal(body.hidden, false, id);
        assert.equal(body.classList.contains('is-collapsed'), false, id);
        assert.equal(body.style.height, '320px', id);
        assert.equal(toggle.getAttribute('aria-expanded'), 'true', id);
        assert.equal(chevron.textContent, '▾', id);
        assert.deepEqual(storage.writes.at(-1), [card.storageKey, 'false'], id);
        settle();
        assert.equal(body.classList.contains('is-hidden'), false, id);
        assert.equal(body.style.height, '', id);
      }
    });
  }, false);
});
