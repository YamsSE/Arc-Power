import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

// Focused contract for the nav chrome: Option 6 active state without the
// stem rail, the continuous sidebar divider and the balanced footer. Reads
// the real stylesheet so the rules and the theme-token contrast stay pinned.
const stylesCss = readFileSync(new URL('../styles.css', import.meta.url), 'utf8');
const SECTION_START = stylesCss.indexOf('Nav active state (Option 6');
const OPTION_I_START = stylesCss.indexOf('/* Live Monitoring Option I:', SECTION_START);
// Scan only the nav chrome section: the Live Monitoring Option I block is a
// separate dashboard section appended after it, with its own per-metric token
// colours (including the dark/classic #38C5FF hue) that are not nav chrome.
const section = SECTION_START >= 0
  ? stylesCss.slice(stylesCss.lastIndexOf('/*', SECTION_START), OPTION_I_START >= 0 ? OPTION_I_START : undefined)
  : '';
assert.ok(section.length > 0, 'expected the left-rail nav chrome section');
assert.ok(!section.includes('Live Monitoring Option I'), 'nav chrome scan excludes the Option I dashboard block');

function rulesFor(selectorText, source = section) {
  const escaped = selectorText.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  const pattern = new RegExp('(?:^|\\n)([^\\n{]*' + escaped + '[^\\n{]*)\\{([^}]*)\\}', 'g');
  const out = [];
  let match;
  while ((match = pattern.exec(source))) out.push({ selector: match[1].trim(), body: match[2] });
  return out;
}

test('active nav item keeps the selected pill and drops the stem rail', () => {
  const item = rulesFor('.sidebar-footer-settings.active').find((rule) => /background:\s*var\(--selected-bg\)/.test(rule.body));
  assert.ok(item, 'expected an active sidebar-link rule');
  assert.match(item.body, /border-left:\s*0/);
  assert.match(item.body, /box-shadow:\s*none/);
  assert.match(item.body, /outline:\s*1px solid var\(--selected-border\)/);
  assert.match(item.body, /color:\s*var\(--selected-text\)/);
  assert.match(item.body, /font-weight:\s*600/);

  // The unclipped 3px ::before was a line standing before the pill cap.
  assert.equal(rulesFor('.sidebar-footer-settings.active::before').length, 0);
  assert.doesNotMatch(section, /active::before/);
  assert.doesNotMatch(section, /width:\s*3px/);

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

function enclosingMedia(source, position) {
  const tokens = /@media[^{]*\{|\{|\}/g;
  const stack = [];
  for (const match of source.matchAll(tokens)) {
    if (match.index >= position) break;
    if (match[0] === '}') stack.pop();
    else stack.push(match[0].startsWith('@media') ? match[0] : '{');
  }
  return stack.filter((query) => query.startsWith('@media'));
}

test('classic expanded snow clearance stays classic-only and leaves Option 6 balance in place', () => {
  const option6Links = 'html[data-theme="classic"] #app-body:not([data-sidebar-compact="true"]) .sidebar-footer-links';
  const option6Settings = 'html[data-theme="classic"] #app-body:not([data-sidebar-compact="true"]) .sidebar-footer-settings';
  const links = rulesFor(option6Links);
  const settings = rulesFor(option6Settings);
  assert.equal(links[0].selector, option6Links);
  assert.match(links[0].body, /justify-content:\s*space-between/);
  assert.match(section, /html\[data-theme="classic"\] #app-body:not\(\[data-sidebar-compact="true"\]\) \.sidebar-footer-links \{\s*align-items:\s*center;\s*justify-content:\s*space-between;\s*\}/);
  assert.equal(settings[0].selector, option6Settings);
  assert.match(settings[0].body, /flex:\s*0 1 auto/);
  assert.doesNotMatch(settings[0].body, /min-width:\s*max-content/);
  assert.match(section, /html\[data-theme="classic"\] #app-body:not\(\[data-sidebar-compact="true"\]\) \.sidebar-footer-settings \{ flex: 0 1 auto; \}/);

  const gapSelector = option6Links + ':has(.sidebar-snow-btn:not([hidden]))';
  const gap = rulesFor(gapSelector).find((rule) => rule.selector === gapSelector && /gap:\s*8px/.test(rule.body));
  assert.ok(gap, 'expected the later classic snow gap');

  const reserved = settings.find((rule) => rule.selector === option6Settings && /min-width:\s*max-content/.test(rule.body));
  assert.ok(reserved, 'expected Settings to keep its label width');
  assert.match(reserved.body, /overflow:\s*hidden/);
  assert.ok(section.indexOf(reserved.body) > section.indexOf('{ flex: 0 1 auto; }'));

  const activeSelector = 'html[data-theme="classic"] #app-body:not([data-sidebar-compact="true"]) #sidebar .sidebar-footer-settings.active';
  const ungatedActive = 'html[data-theme="classic"] #app-body #sidebar .sidebar-footer-settings.active';
  const active = rulesFor(activeSelector).find((rule) => rule.selector === activeSelector);
  assert.ok(active, 'expected the expanded-only active Settings clip');
  assert.match(active.body, /overflow:\s*hidden/);
  assert.match(active.body, /z-index:\s*1/);
  assert.equal(
    rulesFor(ungatedActive).filter((rule) => rule.selector === ungatedActive).length,
    0,
    'active Settings overflow must not clip the compact focus tooltip',
  );

  const versionSelector = gapSelector + ' .sidebar-version-group';
  const version = rulesFor(versionSelector).find((rule) => rule.selector === versionSelector);
  assert.ok(version, 'expected the version group to yield before the snow circle');
  assert.match(version.body, /flex:\s*1 1 0/);
  assert.match(version.body, /min-width:\s*24px/);
  assert.doesNotMatch(version.body, /min-width:\s*0/);
  assert.match(version.body, /flex-wrap:\s*wrap/);
  assert.match(version.body, /justify-content:\s*center/);
  assert.doesNotMatch(version.body, /justify-content:\s*flex-end/);
  assert.doesNotMatch(version.body, /overflow:\s*hidden/);

  const labelSelector = gapSelector + ' .sidebar-app-version';
  const label = rulesFor(labelSelector).find((rule) => rule.selector === labelSelector);
  assert.ok(label, 'expected the version label to take its own line');
  assert.match(label.body, /flex:\s*1 1 100%/);
  assert.doesNotMatch(label.body, /flex:\s*1 1 0;/);
  assert.match(label.body, /min-width:\s*0/);
  assert.match(label.body, /overflow:\s*hidden/);
  assert.match(label.body, /text-overflow:\s*ellipsis/);
  assert.match(label.body, /white-space:\s*nowrap/);
  assert.match(label.body, /text-align:\s*center/);

  const updateSelector = gapSelector + ' .sidebar-update-btn';
  const update = rulesFor(updateSelector).find((rule) => rule.selector === updateSelector);
  assert.ok(update, 'expected the update icon to keep its box instead of clipping');
  assert.match(update.body, /flex:\s*0 0 24px/);
  assert.match(update.body, /min-width:\s*24px/);
  assert.doesNotMatch(update.body, /min-width:\s*0/);

  const snowSelector = 'html[data-theme="classic"] #sidebar .sidebar-snow-btn';
  const snow = rulesFor(snowSelector).find((rule) => rule.selector === snowSelector);
  assert.ok(snow, 'expected the classic snow circle to stay above Settings');
  assert.match(snow.body, /position:\s*relative/);
  assert.match(snow.body, /z-index:\s*2/);
  assert.match(snow.body, /flex:\s*0 0 24px/);

  const focus = rulesFor(snowSelector + ':focus-visible').find((rule) => rule.selector === snowSelector + ':focus-visible');
  assert.ok(focus, 'expected the classic snow focus ring to stay inside the circle');
  assert.match(focus.body, /outline-offset:\s*-3px/);

  const app = readFileSync(new URL('../app.ts', import.meta.url), 'utf8');
  assert.match(app, /const SIDEBAR_COMPACT_WIDTH = 175;/);
  assert.doesNotMatch(app, /const SIDEBAR_COMPACT_WIDTH = (?:136|152);/);

  for (const rule of [gap, reserved, active, version, label, update, snow, focus]) {
    assert.match(rule.selector, /^html\[data-theme="classic"\]/, rule.selector);
    assert.doesNotMatch(rule.selector, /dock-collapsed|html:not/);
    const at = section.indexOf(rule.selector + ' {');
    assert.ok(at > section.indexOf('Nav active state (Option 6'), rule.selector);
    assert.ok(enclosingMedia(section, at).some((query) => /min-width:\s*641px/.test(query)), rule.selector);
  }

  const circle = rulesFor('.sidebar-snow-btn', stylesCss).find((rule) => rule.selector === '.sidebar-snow-btn');
  assert.match(circle.body, /flex:\s*0 0 24px/);
  assert.match(circle.body, /width:\s*24px/);
  assert.match(circle.body, /height:\s*24px/);
  assert.match(stylesCss, /\.sidebar-snow-btn svg \{ width: 14px; height: 14px; \}/);
  assert.match(stylesCss, /html:not\(\[data-theme="classic"\]\) #app-body\.dock-collapsed #sidebar \.sidebar-snow-btn,/);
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

function mix(a, b, weight) {
  const x = a.match(/[0-9a-f]{2}/gi).map((v) => parseInt(v, 16));
  const y = b.match(/[0-9a-f]{2}/gi).map((v) => parseInt(v, 16));
  return '#' + x.map((v, i) => Math.round(v * weight + y[i] * (1 - weight)).toString(16).padStart(2, '0')).join('');
}

test('selected text and rail contrast hold in every theme', () => {
  const { root, named } = themeTokens();
  for (const theme of ['classic', 'dark', 'midnight', 'light', 'red', 'yellow']) {
    const tokens = { ...root, ...(named[theme] ?? {}) };
    const surface = mix(tokens['--accent'], tokens['--bg-elev'], theme === 'light' ? 0.12 : 0.14);
    const selected = tokens[theme === 'light' ? '--accent-strong' : '--accent'];
    assert.ok(contrast(selected, surface) >= 4.5, theme + ' selected text');
    assert.ok(contrast(selected, tokens['--bg-elev']) >= 3, theme + ' selected rail');
  }
});

test('main navigation retains aria-current; footer is an acknowledged exception', () => {
  const app = readFileSync(new URL('../app.ts', import.meta.url), 'utf8');
  const mainStart = app.indexOf("el('nav', { class: 'sidebar-nav' }");
  const footerStart = app.indexOf('sidebar-link sidebar-footer-settings', mainStart);
  assert.ok(mainStart >= 0 && footerStart > mainStart);
  const main = app.slice(mainStart, footerStart);
  assert.match(main, /'aria-current': id === active \? 'page' : undefined/);
  const footer = app.slice(footerStart, app.indexOf('snowToggle.button', footerStart));
  assert.doesNotMatch(footer, /aria-current/);
});
