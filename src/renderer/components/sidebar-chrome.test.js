import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

// Focused contract for the left-rail nav chrome: Option 6 active state,
// the continuous sidebar divider and the balanced footer. Reads the real
// stylesheet so the rules and the theme-token contrast stay pinned.
const stylesCss = readFileSync(new URL('../styles.css', import.meta.url), 'utf8');
const SECTION_START = stylesCss.indexOf('Nav active state (Option 6');
const section = SECTION_START >= 0 ? stylesCss.slice(stylesCss.lastIndexOf('/*', SECTION_START)) : '';
assert.ok(section.length > 0, 'expected the left-rail nav chrome section');

function rulesFor(selectorText, source = section) {
  const escaped = selectorText.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  const pattern = new RegExp('(?:^|\\n)([^\\n{]*' + escaped + '[^\\n{]*)\\{([^}]*)\\}', 'g');
  const out = [];
  let match;
  while ((match = pattern.exec(source))) out.push({ selector: match[1].trim(), body: match[2] });
  return out;
}

test('active nav item is a transparent 3 px accent rail with accent text', () => {
  const item = rulesFor('.sidebar-footer-settings.active').find((rule) => /background:\s*transparent/.test(rule.body));
  assert.ok(item, 'expected an active sidebar-link rule');
  assert.match(item.body, /border-left:\s*0/);
  assert.match(item.body, /box-shadow:\s*none/);
  assert.match(item.body, /color:\s*var\(--accent\)/);
  assert.match(item.body, /font-weight:\s*600/);

  const rail = rulesFor('.sidebar-footer-settings.active::before')[0];
  assert.ok(rail, 'expected the rail pseudo-element');
  assert.match(rail.body, /position:\s*absolute/);
  assert.match(rail.body, /inset-block:\s*0/);
  assert.match(rail.body, /width:\s*3px/);
  assert.match(rail.body, /background:\s*var\(--accent\)/);

  // No hard-coded hue anywhere in the new section: every colour is a token.
  for (const rule of rulesFor('', section)) {
    assert.doesNotMatch(rule.body, /#[0-9a-fA-F]{3,8}\b/, rule.selector);
  }
});

test('active state keeps a non-colour cue and the old pill is retired', () => {
  assert.ok(rulesFor('.sidebar-link-label').some((rule) => /font-weight:\s*600/.test(rule.body)));
  const indicator = rulesFor('.dock-active-indicator')[0];
  assert.ok(indicator, 'expected the sliding indicator override');
  assert.match(indicator.body, /display:\s*none\s*!important/);
});

test('divider belongs to the non-scrolling gutter, not the sidebar', () => {
  const sidebar = rulesFor('html[data-theme="classic"] #sidebar')[0];
  assert.ok(sidebar);
  assert.match(sidebar.body, /border-right:\s*0/);
  assert.match(sidebar.body, /overflow:\s*hidden/);

  const handle = rulesFor('html[data-theme="classic"] .sidebar-resize-handle')[0];
  assert.ok(handle, 'expected the classic resize gutter rule');
  assert.match(handle.body, /border-left:\s*1px solid var\(--border\)/);

  const nav = rulesFor('html[data-theme="classic"] #sidebar .sidebar-nav')[0];
  assert.ok(nav, 'expected the classic nav scroller');
  assert.match(nav.body, /flex:\s*1 1 auto/);
  assert.match(nav.body, /min-height:\s*0/);
  assert.match(nav.body, /overflow-y:\s*auto/);

  const footer = rulesFor('html[data-theme="classic"] #sidebar .sidebar-footer')[0];
  assert.ok(footer);
  assert.match(footer.body, /flex:\s*0 0 auto/);
});

test('footer keeps Settings | Snow | Version evenly spaced', () => {
  const links = rulesFor('html[data-theme="classic"] #app-body:not([data-sidebar-compact="true"]) .sidebar-footer-links')[0];
  assert.ok(links, 'expected the expanded classic footer rule');
  assert.match(links.body, /justify-content:\s*space-between/);
  assert.match(links.body, /align-items:\s*center/);

  const settings = rulesFor('html[data-theme="classic"] #app-body:not([data-sidebar-compact="true"]) .sidebar-footer-settings')[0];
  assert.ok(settings);
  assert.match(settings.body, /flex:\s*0 1 auto/);

  const version = rulesFor('html[data-theme="classic"] #app-body:not([data-sidebar-compact="true"]) .sidebar-version-group')[0];
  assert.ok(version);
  assert.match(version.body, /margin-left:\s*0/);
});

// ---- theme coverage: the active text and rail clear WCAG on every surface --
function themeTokens() {
  const root = {};
  const named = {};
  const pattern = /(?:^|\n)([^{}\n]+)\{([^{}]*)\}/g;
  let match;
  while ((match = pattern.exec(stylesCss))) {
    const selector = match[1].trim();
    const body = match[2];
    const target = selector === ':root' ? root
      : /^\[data-theme="([a-z]+)"\]$/.exec(selector) ? (named[/^\[data-theme="([a-z]+)"\]$/.exec(selector)[1]] ??= {})
      : null;
    if (!target) continue;
    for (const declaration of body.split(';')) {
      const [name, value] = declaration.split(':').map((part) => part?.trim());
      if (name?.startsWith('--') && value) target[name] = value;
    }
  }
  return { root, named };
}

function luminance(hex) {
  const channels = hex.replace('#', '').match(/.{2}/g).map((pair) => parseInt(pair, 16) / 255)
    .map((value) => (value <= 0.04045 ? value / 12.92 : ((value + 0.055) / 1.055) ** 2.4));
  return 0.2126 * channels[0] + 0.7152 * channels[1] + 0.0722 * channels[2];
}

function contrast(a, b) {
  const [high, low] = [luminance(a), luminance(b)].sort((x, y) => y - x);
  return (high + 0.05) / (low + 0.05);
}

test('active text and rail contrast hold in every theme', () => {
  const { root, named } = themeTokens();
  for (const theme of ['classic', 'dark', 'midnight', 'light', 'red', 'yellow']) {
    const tokens = { ...root, ...(named[theme] ?? {}) };
    const surface = tokens['--chrome-bg'] ?? tokens['--bg-elev'];
    assert.match(surface, /^#[0-9a-fA-F]{6}$/, theme + ' surface');
    const text = theme === 'light' ? tokens['--accent-strong'] : tokens['--accent'];
    assert.ok(contrast(text, surface) >= 4.5, theme + ' active text contrast ' + contrast(text, surface).toFixed(2));
    assert.ok(contrast(tokens['--accent'], surface) >= 3, theme + ' rail contrast ' + contrast(tokens['--accent'], surface).toFixed(2));
  }
});
