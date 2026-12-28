import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
const css = readFileSync(new URL('../styles.css', import.meta.url), 'utf8');
function enclosingMedia(position) {
  const tokens = /@media[^\{]*\{|\{|\}/g;
  const stack = [];
  for (const match of css.matchAll(tokens)) {
    if (match.index >= position) break;
    if (match[0] === '}') stack.pop();
    else stack.push(match[0].startsWith('@media') ? match[0] : '{');
  }
  return stack.filter(x => x.startsWith('@media'));
}
test('profile and games spacing uses shared list selector and deliberate 14px rhythm', () => {
  assert.match(css, /Design choice: 14px card-rhythm gap, not a measured overlap minimum/);
  assert.match(css, /#profiles-list-collapse-body > \.profile-browser-toolbar \+ \.profile-list,\s*#profiles-games-collapse-body > \.profile-browser-actions \+ \.game-catalog-grid\s*\{\s*margin-top:\s*14px;/);
  assert.doesNotMatch(css, /(?:settings-hotkeys-row|recording-hotkey-row)[^{]*\{[^}]*margin-top:\s*14px/);
});
test('classic structural restore and option 6 geometry only apply above the dock breakpoint', () => {
  const markers = [
    'html[data-theme="classic"] #app-body {',
    'html[data-theme="classic"] #shell {',
    'html[data-theme="classic"] .sidebar-brand { display: flex;',
    'html[data-theme="classic"] .sidebar-app-version { display: block;',
    'html[data-theme="classic"] .sidebar-resize-handle { display: block;',
    'html[data-theme="classic"] #sidebar { position: relative; z-index: 36;',
    'html[data-theme="classic"] #sidebar { border-right: 0; overflow: hidden;',
    'html[data-theme="classic"] #sidebar .sidebar-nav {',
    'html[data-theme="classic"] #app-body:not([data-sidebar-compact="true"]) .sidebar-footer-links {',
  ];
  for (const marker of markers) {
    const pos = css.indexOf(marker);
    assert.notEqual(pos, -1, marker);
    assert.ok(enclosingMedia(pos).some(x => /min-width:\s*641px/.test(x)), marker);
  }
  assert.match(css, /@media\s*\(max-width:\s*640px\)/);
  assert.match(css, /\.recording-hotkey\s*\{[^}]*flex:\s*0 0 auto;[^}]*max-width:\s*100%/s);
  const stack = css.indexOf('.profile-list-mode .profile-row { grid-template-columns: minmax(0, 1fr); grid-template-rows: auto; }');
  assert.ok(stack > css.indexOf('grid-template-columns: minmax(190px, 1.1fr) minmax(120px, 1fr) auto;'), 'narrow rule must follow the base grid');
  assert.ok(enclosingMedia(stack).some(x => /max-width:\s*700px/.test(x)));
  assert.match(css, /\.profile-list-mode \.profile-info,\s*\.profile-list-mode \.profile-chips,\s*\.profile-list-mode \.profile-actions\s*\{\s*grid-column:\s*1;\s*grid-row:\s*auto;\s*justify-content:\s*flex-start;/);
  assert.doesNotMatch(css, /\.profile-list-mode \.profile-row\s*\{\s*flex-wrap:\s*wrap/);
});

test('classic intro transforms are limited to sidebar widths, preserving the narrow centered dock', () => {
  for (const phase of ['retracting', 'opening']) {
    const selector = 'html[data-theme="classic"] #sidebar.nav-intro-' + phase + ' {';
    const position = css.indexOf(selector);
    assert.ok(position >= 0, selector);
    assert.ok(enclosingMedia(position).some(x => /min-width:\s*641px/.test(x)), selector);
    const block = css.slice(position, css.indexOf('}', position));
    assert.match(block, /transform:\s*translateX\(/);
  }
  assert.match(css, /#sidebar\s*\{[^}]*position:\s*fixed;[^}]*left:\s*50%;[^}]*transform:\s*translateX\(-50%\)/s);
});
