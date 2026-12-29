import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { RECORDING_SECTION_IDS, readRecordingSectionCollapsed, writeRecordingSectionCollapsed } from './recording-sections.ts';
import { collapsibleSectionBody, collapsibleSectionToggleButton } from '../components/collapsible-section.ts';

function fakeStorage(initial = {}) {
  const map = new Map(Object.entries(initial));
  return {
    getItem: (k) => (map.has(k) ? map.get(k) : null),
    setItem: (k, v) => { map.set(k, String(v)); },
    map,
  };
}

test('recording section ids match the helper export exactly', () => {
  assert.deepEqual([...RECORDING_SECTION_IDS], ['capture', 'quality', 'replay', 'files', 'audio']);
});

test('recording sections default to expanded', () => {
  const storage = fakeStorage();
  for (const id of RECORDING_SECTION_IDS) assert.equal(readRecordingSectionCollapsed(id, storage), false, id);
});

test('recording section collapse round-trips per section', () => {
  const storage = fakeStorage();
  for (const id of RECORDING_SECTION_IDS) {
    writeRecordingSectionCollapsed(id, true, storage);
    assert.equal(readRecordingSectionCollapsed(id, storage), true, id);
  }
  for (const id of RECORDING_SECTION_IDS) assert.equal(storage.map.get(`arcpower.recording.${id}Collapsed.v1`), 'true', id);
  writeRecordingSectionCollapsed('quality', false, storage);
  assert.equal(readRecordingSectionCollapsed('quality', storage), false);
  assert.equal(readRecordingSectionCollapsed('capture', storage), true);
  assert.equal(readRecordingSectionCollapsed('audio', storage), true);
});

test('garbage stored recording values read as expanded, never collapsed', () => {
  for (const raw of ['1', 'yes', 'TRUE', 'collapsed', '']) {
    const storage = fakeStorage({ 'arcpower.recording.captureCollapsed.v1': raw });
    assert.equal(readRecordingSectionCollapsed('capture', storage), false, raw);
  }
});

test('unavailable storage falls back to expanded and swallows writes', () => {
  const broken = {
    getItem: () => { throw new Error('denied'); },
    setItem: () => { throw new Error('denied'); },
  };
  assert.equal(readRecordingSectionCollapsed('audio', broken), false);
  assert.doesNotThrow(() => writeRecordingSectionCollapsed('audio', true, broken));
});

// Minimal DOM for components/collapsible-section.ts: dom.ts el() only needs
// createElement plus attribute, text, child and listener plumbing.
class FakeElement {
  constructor(tagName) {
    this.tagName = tagName.toUpperCase();
    this.attributes = {};
    this.children = [];
    this.listeners = new Map();
    this.className = '';
    this.dataset = {};
    this._textContent = '';
  }
  setAttribute(name, value) { this.attributes[name] = String(value); }
  getAttribute(name) { return Object.hasOwn(this.attributes, name) ? this.attributes[name] : null; }
  addEventListener(name, listener) { this.listeners.set(name, listener); }
  append(...children) { this.children.push(...children); }
  set textContent(value) { this._textContent = String(value); }
  get textContent() { return this._textContent; }
}

test('collapsible section toggle aria-controls names its collapse body', () => {
  const hadDocument = 'document' in globalThis;
  const previousDocument = globalThis.document;
  globalThis.document = { createElement: (tagName) => new FakeElement(tagName) };
  try {
    const body = collapsibleSectionBody({
      id: 'recording-capture-collapse-body',
      className: 'recording-collapse-body recording-panel',
      hidden: true,
      children: [],
    });
    const toggle = collapsibleSectionToggleButton({
      name: 'Capture Controls',
      controlsId: body.getAttribute('id'),
      collapsed: true,
      toggleClass: 'recording-section-toggle',
      headingCopyClass: 'recording-section-heading-copy',
      chevronClass: 'recording-section-chevron',
      title: { text: 'Record or save a moment', className: 'recording-panel-title' },
      onToggle: () => {},
    });
    assert.equal(body.getAttribute('id'), 'recording-capture-collapse-body');
    assert.equal(body.getAttribute('hidden'), '');
    assert.equal(toggle.getAttribute('aria-controls'), body.getAttribute('id'));
    assert.equal(toggle.getAttribute('aria-expanded'), 'false');
    assert.equal(toggle.getAttribute('aria-label'), 'Expand Capture Controls');
  } finally {
    if (hadDocument) globalThis.document = previousDocument;
    else delete globalThis.document;
  }
});

test('every recording panel pairs its toggle aria-controls with its collapse body id in recording.ts', () => {
  const source = readFileSync(new URL('../pages/recording.ts', import.meta.url), 'utf8');
  const toggleIds = [...source.matchAll(/controlsId: 'recording-(\w+)-collapse-body'/g)].map((m) => m[1]);
  const bodyIds = [...source.matchAll(/recordingCollapseBody\('(\w+)'/g)].map((m) => m[1]);
  assert.deepEqual([...toggleIds].sort(), [...RECORDING_SECTION_IDS].sort());
  assert.deepEqual([...bodyIds].sort(), [...RECORDING_SECTION_IDS].sort());
  assert.ok(source.includes("id: 'recording-' + id + '-collapse-body'"), 'body helper derives its id from the shared id template');
});
