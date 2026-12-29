import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import {
  DOCK_COLLAPSED_KEY,
  dockCollapseActive,
  dockCollapseLabel,
  readDockCollapsed,
  writeDockCollapsed,
} from './dock-collapse.ts';

function fakeStorage(initial = {}) {
  const map = new Map(Object.entries(initial));
  const writes = [];
  return {
    getItem: (key) => (map.has(key) ? map.get(key) : null),
    setItem: (key, value) => { writes.push([key, String(value)]); map.set(key, String(value)); },
    map,
    writes,
  };
}

test('dock collapse defaults to expanded and reads only the exact true string', () => {
  assert.equal(DOCK_COLLAPSED_KEY, 'arcpower.dock.collapsed.v1');
  assert.equal(readDockCollapsed(fakeStorage()), false);
  assert.equal(readDockCollapsed(fakeStorage({ [DOCK_COLLAPSED_KEY]: 'true' })), true);
  for (const raw of ['false', '1', 'TRUE', 'True', ' true', 'yes', '']) {
    assert.equal(readDockCollapsed(fakeStorage({ [DOCK_COLLAPSED_KEY]: raw })), false, JSON.stringify(raw));
  }
});

test('dock collapse writes true/false and round-trips', () => {
  const storage = fakeStorage();
  writeDockCollapsed(true, storage);
  assert.deepEqual(storage.writes.at(-1), [DOCK_COLLAPSED_KEY, 'true']);
  assert.equal(readDockCollapsed(storage), true);
  writeDockCollapsed(false, storage);
  assert.equal(readDockCollapsed(storage), false);
});

test('throwing storage is swallowed on both sides', () => {
  const broken = {
    getItem: () => { throw new Error('denied'); },
    setItem: () => { throw new Error('denied'); },
  };
  assert.equal(readDockCollapsed(broken), false);
  assert.doesNotThrow(() => writeDockCollapsed(true, broken));
});

test('classic theme ignores the collapsed state; dock themes honor it', () => {
  assert.equal(dockCollapseActive(true, 'classic'), false);
  assert.equal(dockCollapseActive(false, 'classic'), false);
  for (const theme of ['dark', 'midnight', 'light', 'red', 'yellow']) {
    assert.equal(dockCollapseActive(true, theme), true, theme);
    assert.equal(dockCollapseActive(false, theme), false, theme);
  }
});

test('collapse affordance label flips with the state', () => {
  assert.equal(dockCollapseLabel(false), 'Collapse dock to icons');
  assert.equal(dockCollapseLabel(true), 'Expand dock with labels');
});
const stylesCss = readFileSync(new URL('../styles.css', import.meta.url), 'utf8');
const appSource = readFileSync(new URL('../app.ts', import.meta.url), 'utf8');

function rulesFor(selectorText) {
  const escaped = selectorText.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  const pattern = new RegExp('(?:^|\\n)([^\\n{]*' + escaped + '[^\\n{]*)\\{([^}]*)\\}', 'g');
  const out = [];
  let match;
  while ((match = pattern.exec(stylesCss))) out.push({ selector: match[1].trim(), body: match[2] });
  return out;
}

test('collapsed dock CSS is icon-only, classic-guarded, and keeps the nav scrollable', () => {
  const collapsed = rulesFor('#sidebar').filter((rule) => rule.selector.includes('dock-collapsed'));
  assert.ok(collapsed.some((rule) => /height:\s*54px/.test(rule.body)), 'collapsed dock is 54 px tall');
  assert.ok(collapsed.some((rule) => /padding:\s*6px 8px/.test(rule.body)));
  assert.ok(collapsed.some((rule) => /gap:\s*4px/.test(rule.body)));
  assert.ok(
    collapsed.some((rule) => /width:\s*34px/.test(rule.body) && /height:\s*34px/.test(rule.body)),
    'nav rows become 34x34 icons',
  );
  assert.ok(
    collapsed.some((rule) => /\.sidebar-link-label[^{]*\{[^}]*display:\s*none/.test(rule.selector + '{' + rule.body + '}')),
    'labels are hidden, not removed',
  );
  assert.ok(rulesFor('.sidebar-dock-collapse').length > 0, 'the affordance exists');
  assert.ok(
    rulesFor('html[data-theme="classic"] .sidebar-dock-collapse').some((rule) => /display:\s*none/.test(rule.body)),
    'classic hides the button',
  );
  const navRules = rulesFor('.sidebar-nav');
  assert.ok(navRules.some((rule) => /min-width:\s*0/.test(rule.body)), 'nav is the only min-width:0 scroll child');
  assert.ok(rulesFor('.sidebar-footer-links').some((rule) => /flex:\s*0 0 auto/.test(rule.body)));
  assert.ok(rulesFor('.sidebar-version-group').some((rule) => /flex:\s*0 0 auto/.test(rule.body)));
});

test('app wiring persists the choice, applies it before paint and re-measures instantly', () => {
  assert.match(appSource, /let dockCollapsed = readDockCollapsed\(\);/);
  assert.match(appSource, /classList\.toggle\('dock-collapsed', dockCollapsed\)/);
  assert.match(appSource, /writeDockCollapsed\(next\)/);
  assert.match(appSource, /setDockCollapsed[\s\S]*?syncDockIndicator\(false\)/);
  assert.match(appSource, /createDockCollapseControl\(\)/);
  assert.match(appSource, /snowToggle\.button/);
});
