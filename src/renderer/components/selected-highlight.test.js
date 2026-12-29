import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

const read = (p) => readFileSync(new URL('../' + p, import.meta.url), 'utf8');
const css = read('styles.css');
const overlay = read('advanced-overlay.css');

function block(source, selector) {
  const match = [...source.matchAll(/(?:^|\n)([^{}\n]+)\s*\{([^{}]*)\}/g)]
    .find((m) => m[1].trim() === selector);
  assert.ok(match, 'missing ' + selector);
  return match[2];
}
function declarations(body) {
  return Object.fromEntries([...body.matchAll(/(--[\w-]+):\s*([^;]+);/g)].map((m) => [m[1], m[2].trim()]));
}
test('selected token definitions resolve per theme, including overlay light override', () => {
  for (const source of [css, overlay]) {
    const root = declarations(block(source, ':root'));
    const light = declarations(block(source, '[data-theme="light"]'));
    assert.equal(root['--selected-bg'], 'color-mix(in srgb, var(--accent) 14%, var(--bg-elev))');
    assert.equal(light['--selected-bg'], 'color-mix(in srgb, var(--accent) 12%, var(--bg-elev))');
    for (const part of ['border', 'text', 'marker']) {
      assert.equal(root['--selected-' + part], 'var(--accent)');
      assert.equal(light['--selected-' + part], 'var(--accent-strong)');
    }
  }
});

test('each selected family has a selected-token rule', () => {
  for (const selector of [
    '.driver-library-release.is-selected', '.rgb-profile-row.is-selected',
    '.rgb-preset-tile.is-selected', '.rgb-mode-pill:has(input:checked)',
    '.profile-row.profile-active', '.profile-list-card .profile-row.profile-active',
    '.theme-option.active', '.shared-dropdown-option[aria-selected="true"]',
    '.oc-mode-btn.active', '.display-mode-btn.active', '.telemetry-tracking-toggle.active',
    '.overlay-renderer-option.active', '.overlay-color-dot.active',
    '.game-profile-gpu-switch .active', '.auto-oc-mode-button[aria-pressed="true"]',
    '.intel-driver-tab.is-active', '.sidebar-snow-btn[aria-pressed="true"]',
  ]) {
    const rules = [...css.matchAll(/([^{}]+)\{([^{}]*)\}/g)]
      .filter((m) => m[1].includes(selector) && /--selected-/.test(m[2]));
    assert.ok(rules.length, selector);
  }
  assert.match(overlay, /\.adv-tab[^{}]*\.adv-tab-active\s*\{[^}]*--selected-/);
  assert.match(overlay, /\.adv-oc-mode-btn\.active\s*\{[^}]*--selected-/);
});

test('dropdown keyboard active and hover differ from its selected state', () => {
  const rules = [...css.matchAll(/([^{}]+)\{([^{}]*)\}/g)];
  const hover = rules.find((m) => m[1].includes('.shared-dropdown-option.is-active') && m[1].includes(':hover'));
  const selected = rules.find((m) => m[1].includes('.shared-dropdown-option[aria-selected="true"]') && /--selected-bg/.test(m[2]));
  assert.ok(hover && selected);
  assert.match(hover[1], /:not\(\[aria-selected="true"\]\)/);
  assert.match(hover[2], /background:\s*var\(--bg-inset\)/);
  assert.match(hover[2], /color:\s*var\(--text\)/);
  assert.match(selected[2], /var\(--selected-bg\)/);
  assert.match(selected[2], /inset 3px 0 0 var\(--selected-marker\)/);
});

test('existing selection semantics and documented exceptions remain in source', () => {
  const rgb = read('pages/rgb.ts'), profiles = read('pages/profiles.ts');
  const app = read('app.ts'), editor = read('components/overlay-editor-card.ts');
  assert.match(app, /aria-current/);
  assert.match(read('components/dropdown.ts'), /aria-selected/);
  for (const path of ['pages/driver-library.ts', 'pages/settings.ts', 'components/segmented-control.ts', 'pages/graphics.ts', 'pages/monitoring.ts', 'components/snow.ts', 'components/auto-oc-modal.ts']) assert.match(read(path), /aria-pressed/, path);
  for (const path of ['pages/profiles.ts', 'pages/rgb.ts', 'pages/recording.ts', 'components/intel-driver-update-dialog.ts', 'advanced-overlay.html']) assert.match(read(path), /aria-selected/, path);
  assert.match(rgb, /type:\s*'radio'/);
  assert.match(profiles, /role:\s*'switch'[\s\S]{0,150}aria-checked/);
  assert.match(rgb, /class: 'rgb-profile-row' \+ \(isSelected/);
  assert.match(profiles, /profile-view-toggle/);
  assert.match(app, /sidebar-footer-settings/);
  assert.match(editor, /overlay-color-dot/);
});

test('operational, binary, and chart exemptions are still present', () => {
  for (const selector of ['.arc-card-status', '.rebar-pill.status-', '.pcie-pill.status-', '.settings-checkbox:checked', '.profile-active-switch', '.vf-curve-dot-selected', '.fan-dot-selected']) assert.ok(css.includes(selector), selector);
});


// The badge colors are composited explicitly: a translucent badge over a
// selected tint is not equivalent to an opaque background.
function rgb(hex) {
  assert.match(hex, /^#[0-9a-f]{6}$/i);
  return hex.slice(1).match(/../g).map((v) => parseInt(v, 16));
}
function luminance(c) {
  const v = c.map((n) => { n /= 255; return n <= 0.04045 ? n / 12.92 : ((n + 0.055) / 1.055) ** 2.4; });
  return 0.2126 * v[0] + 0.7152 * v[1] + 0.0722 * v[2];
}
function contrast(a, b) {
  const [lo, hi] = [luminance(a), luminance(b)].sort((x, y) => x - y);
  return (hi + .05) / (lo + .05);
}
function mix(a, b, weight) { return a.map((v, i) => v * weight + b[i] * (1 - weight)); }
test('selected text, markers, and opaque badge colors pass six-theme contrast', () => {
  const root = declarations(block(css, ':root'));
  for (const theme of ['classic', 'dark', 'midnight', 'light', 'red', 'yellow']) {
    const t = { ...root, ...(theme === 'dark' ? {} : declarations(block(css, '[data-theme="' + theme + '"]'))) };
    const accent = rgb(t['--accent']), elev = rgb(t['--bg-elev']), inset = rgb(t['--bg-inset']);
    const selected = rgb(t[theme === 'light' ? '--accent-strong' : '--accent']);
    const tint = mix(accent, elev, theme === 'light' ? .12 : .14);
    for (const [label, value, threshold] of [
      ['selected text', contrast(selected, tint), 4.5],
      ['selected marker', contrast(selected, elev), 3],
      ['badge text', contrast(selected, elev), 4.5],
      ['GPU badge text', contrast(rgb(t['--text-muted']), inset), 4.5],
      ['nested muted text', contrast(rgb(t['--text-muted']), tint), 4.5],
    ]) assert.ok(value >= threshold, theme + ' ' + label + ': ' + value.toFixed(2));
  }
  for (const selector of [
    '.rgb-preset-tile.is-selected .badge',
    '.rgb-profile-row.is-selected .badge',
    '.profile-list-card .profile-row.profile-active .profile-badge',
  ]) {
    const rule = [...css.matchAll(/([^{}]+)\{([^{}]*)\}/g)].find((m) =>
      m[1].includes(selector) && /background:\s*var\(--bg-elev\)/.test(m[2]));
    assert.ok(rule, selector + ' opaque background');
    assert.match(rule[2], /color:\s*var\(--selected-text\)/);
  }
  assert.match(css, /\.rgb-preset-tile\.is-selected \.rgb-preset-name\s*\{[^}]*color:\s*var\(--selected-text\)/);
  assert.match(css, /\.profile-gpu-badge\s*\{[^}]*color:\s*var\(--text-muted\)/);
});


test('selected explanatory and conditional text use readable muted color', () => {
  for (const selector of [
    '.profile-row.profile-active .profile-active-reason',
    '.shared-dropdown-option.is-disabled[aria-selected="true"]',
    '.overlay-renderer-option.active small',
  ]) {
    const rule = [...css.matchAll(/([^{}]+)\{([^{}]*)\}/g)]
      .find((m) => m[1].includes(selector) && /color:\s*var\(--text-muted\)/.test(m[2]));
    assert.ok(rule, selector);
  }
  assert.match(css, /\.shared-dropdown-option\.is-disabled:hover:not\(\[aria-selected="true"\]\)/);
});

test('disabled and playing RGB opacity are explicit distinct states', () => {
  assert.match(css, /\.rgb-preset-tile:disabled\s*\{[^}]*opacity:\s*0\.55/);
  assert.match(css, /\.rgb-is-playing\s+\.rgb-profiles-section\s*\{[^}]*opacity:\s*0\.6/);
  // The enabled text contrast checks above do not certify these opacity states.
});


test('tab and legacy renderer labels retain canonical selected emphasis', () => {
  assert.match(css, /\.overlay-renderer-option\.active strong\s*\{[^}]*color:\s*var\(--selected-text\)/);
  assert.match(css, /#app \.rgb-tab\.active,\s*#app \.recording-tab\.active\s*\{[^}]*border-bottom:\s*2px solid var\(--selected-border\)/);
  assert.doesNotMatch(css, /html\[data-theme="(?:dark|classic|light)"\]\s+#app\s+\.oc-mode-btn\.active/);
});


test('state-bearing controls retain both state values and updates', () => {
  const dropdown = read('components/dropdown.ts');
  assert.match(dropdown, /option\.setAttribute\('aria-selected', index === selected \? 'true' : 'false'\)/);
  assert.match(dropdown, /aria-activedescendant/);
  const segmented = read('components/segmented-control.ts');
  assert.match(segmented, /button\.setAttribute\('aria-pressed', active \? 'true' : 'false'\)/);
  const settings = read('pages/settings.ts');
  assert.match(settings, /'aria-pressed': persisted\.theme === t \? 'true' : 'false'/);
  assert.match(settings, /setAttribute\('aria-pressed', String\(b\.dataset\.themeOption === active\)\)/);
  const driver = read('pages/driver-library.ts');
  assert.match(driver, /'aria-pressed': String\(isSelected\)/);
  const rgb = read('pages/rgb.ts');
  assert.match(rgb, /'aria-pressed': String\(selectedPresetId === preset\.id\)/);
  assert.match(rgb, /role: 'tab', 'aria-selected': String\(activeTab === tab\.id\)/);
  const profile = read('pages/profiles.ts');
  assert.match(profile, /role: 'switch',[\s\S]{0,150}'aria-checked': switchState\.checked \? 'true' : 'false'/);
  const overlay = read('advanced-overlay.html');
  assert.match(overlay, /adv-tab-active active[^>]+aria-selected="true"/);
  assert.match(overlay, /data-tab="fan"[^>]+aria-selected="false"/);
});

test('exempt semantic status, checked controls, and graph points retain their styling', () => {
  assert.match(css, /\.arc-card-status\.is-active\s*\{[^}]*color:\s*var\(--success\)/);
  assert.match(css, /\.settings-checkbox:checked\s*\{[^}]*var\(--accent-strong\)/);
  assert.match(css, /\.fan-dot-selected\s*\{\s*background:\s*var\(--accent\)/);
  assert.match(css, /\.tuning-control-surface \.vf-curve-dot-selected\s*\{\s*background:\s*var\(--text\)/);
});


test('selected controls retain a separate visible keyboard focus ring', () => {
  for (const selector of [
    '#app :is(', '#app-body #sidebar .sidebar-nav .sidebar-link.active:focus-visible',
    '#app-body #sidebar .sidebar-footer-settings.active:focus-visible',
    '#app-body #sidebar .sidebar-snow-btn[aria-pressed="true"]:focus-visible',
    '.rgb-mode-pill:has(input:checked:focus-visible)',
  ]) assert.ok(css.includes(selector), selector);
  assert.match(css, /inset 0 0 0 2px var\(--bg-elev\),\s*inset 0 0 0 4px var\(--selected-marker\)/);
  assert.match(css, /\.shared-dropdown-option\.is-active\[aria-selected="true"\]\s*\{[^}]*inset 0 0 0 2px var\(--selected-border\)/);
  assert.match(overlay, /\.adv-oc-mode-btn\.active:focus-visible/);
  assert.match(overlay, /inset 0 0 0 2px var\(--bg-elev\),\s*inset 0 0 0 4px var\(--selected-marker\)/);
});


test('selected overlay swatch uses the theme marker for its 2px indicator', () => {
  assert.match(css, /\.overlay-color-dot\.active\s*\{\s*outline:\s*2px solid var\(--selected-border\)/);
  assert.match(css, /#app :is\([^}]*\.overlay-color-dot\.active[^}]*\):focus-visible/);
  const root = declarations(block(css, ':root'));
  for (const theme of ['classic', 'dark', 'midnight', 'light', 'red', 'yellow']) {
    const t = { ...root, ...(theme === 'dark' ? {} : declarations(block(css, '[data-theme="' + theme + '"]'))) };
    const marker = rgb(t[theme === 'light' ? '--accent-strong' : '--accent']);
    assert.ok(contrast(marker, rgb(t['--bg-elev'])) >= 3, theme + ' swatch indicator against editor surface');
  }
});
