import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import {
  NAV_INTRO_TIMING,
  decideNavIntro,
  navIntroHintText,
  navIntroItemDelayMs,
  navIntroOpenAtMs,
  navIntroWaiverDelayMs,
  NAV_INTRO_WAIVER_DELAY_MS,
} from './nav-intro.ts';

const idle = {
  currentVersion: '1.4.2',
  seenVersion: undefined,
  reducedMotion: false,
  modalOpen: false,
  hidden: false,
  navMeasured: true,
};

test('timeline matches the approved motion spec', () => {
  assert.deepEqual(NAV_INTRO_TIMING, {
    retractMs: 320,
    holdMs: 120,
    openMs: 520,
    itemFadeMs: 260,
    itemStaggerMs: 22,
    itemStaggerCap: 6,
    hintAtMs: 620,
    handlePulseMs: 420,
    cleanupMs: 1400,
  });
  assert.equal(navIntroOpenAtMs(), 440);
  assert.equal(NAV_INTRO_TIMING.cleanupMs, 1400);
});

test('the intro waits one second only after a shown waiver decision', () => {
  assert.equal(NAV_INTRO_WAIVER_DELAY_MS, 1000);
  assert.equal(navIntroWaiverDelayMs(true), 1000);
  assert.equal(navIntroWaiverDelayMs(false), 0);
});

test('item stagger is 22 ms and caps after six items', () => {
  assert.deepEqual([0, 1, 2, 3, 4, 5, 6, 9].map(navIntroItemDelayMs), [80, 102, 124, 146, 168, 190, 190, 190]);
  assert.equal(navIntroItemDelayMs(-3), 80);
});

test('hint copy names the direction near the resize handle', () => {
  assert.equal(navIntroHintText('narrow'), 'Drag to narrow');
  assert.equal(navIntroHintText('widen'), 'Drag to widen');
  assert.equal(navIntroHintText(null), null);
});

test('absent marker is the welcome variant with a hint', () => {
  assert.deepEqual(decideNavIntro(idle), { action: 'play', variant: 'welcome', hint: 'narrow', markSeen: false });
  assert.deepEqual(
    decideNavIntro({ ...idle, compactSidebar: true }),
    { action: 'play', variant: 'welcome', hint: 'widen', markSeen: false },
  );
});

test('equal or higher marker skips; lower marker is the update variant without a hint', () => {
  assert.deepEqual(decideNavIntro({ ...idle, seenVersion: '1.4.2' }), { action: 'skip', variant: 'update', hint: null, markSeen: false });
  assert.deepEqual(decideNavIntro({ ...idle, seenVersion: '1.5.0' }), { action: 'skip', variant: 'update', hint: null, markSeen: false });
  assert.deepEqual(decideNavIntro({ ...idle, seenVersion: '2.0.0' }), { action: 'skip', variant: 'update', hint: null, markSeen: false });
  assert.deepEqual(decideNavIntro({ ...idle, seenVersion: '1.4.1' }), { action: 'play', variant: 'update', hint: null, markSeen: false });
  assert.deepEqual(decideNavIntro({ ...idle, seenVersion: '1.3.9', compactSidebar: true }), { action: 'play', variant: 'update', hint: null, markSeen: false });
});

test('invalid markers read as welcome; unusable current versions skip without marking', () => {
  for (const seenVersion of [undefined, null, '', 'garbage', 'v1.2.3', '1.2', 42, {}, [], '0.0.0']) {
    assert.deepEqual(
      decideNavIntro({ ...idle, seenVersion }),
      { action: 'play', variant: 'welcome', hint: 'narrow', markSeen: false },
      'seen=' + String(seenVersion),
    );
  }
  for (const currentVersion of [undefined, null, '', '0.0.0', 'v1.4.2', '1.4', 1.42, {}, []]) {
    assert.deepEqual(
      decideNavIntro({ ...idle, currentVersion, seenVersion: undefined }),
      { action: 'skip', variant: 'welcome', hint: null, markSeen: false },
      'current=' + String(currentVersion),
    );
  }
});

test('reduced motion suppresses the animation but marks the version seen', () => {
  assert.deepEqual(
    decideNavIntro({ ...idle, reducedMotion: true }),
    { action: 'skip', variant: 'welcome', hint: null, markSeen: true },
  );
  assert.deepEqual(
    decideNavIntro({ ...idle, reducedMotion: true, seenVersion: '1.4.1' }),
    { action: 'skip', variant: 'update', hint: null, markSeen: true },
  );
  // An already-seen marker never rewrites.
  assert.deepEqual(
    decideNavIntro({ ...idle, reducedMotion: true, seenVersion: '1.4.2' }),
    { action: 'skip', variant: 'update', hint: null, markSeen: false },
  );
});

test('deferral wins over reduced motion: a blocked intro never consumes the marker', () => {
  for (const blocker of [{ modalOpen: true }, { hidden: true }, { navMeasured: false }]) {
    assert.deepEqual(
      decideNavIntro({ ...idle, reducedMotion: true, ...blocker }),
      { action: 'skip', variant: 'welcome', hint: null, markSeen: false },
      JSON.stringify(blocker),
    );
  }
  // Reduced motion marks only when the intro could otherwise have played.
  assert.deepEqual(
    decideNavIntro({ ...idle, reducedMotion: true }),
    { action: 'skip', variant: 'welcome', hint: null, markSeen: true },
  );
});

test('modal, hidden document and unmeasured nav defer without marking', () => {
  for (const blocker of [{ modalOpen: true }, { hidden: true }, { navMeasured: false }]) {
    assert.deepEqual(
      decideNavIntro({ ...idle, ...blocker }),
      { action: 'skip', variant: 'welcome', hint: null, markSeen: false },
      JSON.stringify(blocker),
    );
    assert.deepEqual(
      decideNavIntro({ ...idle, ...blocker, seenVersion: '1.4.1' }),
      { action: 'skip', variant: 'update', hint: null, markSeen: false },
      JSON.stringify(blocker),
    );
  }
});

const stylesCss = readFileSync(new URL('../styles.css', import.meta.url), 'utf8');

function cssRulesFor(selectorText) {
  const escaped = selectorText.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  const pattern = new RegExp('(?:^|\\n)([^\\n{]*' + escaped + '[^\\n{]*)\\{([^}]*)\\}', 'g');
  const out = [];
  let match;
  while ((match = pattern.exec(stylesCss))) out.push({ selector: match[1].trim(), body: match[2] });
  return out;
}

function cssBodiesFor(selectorText) {
  const rules = cssRulesFor(selectorText);
  assert.ok(rules.length > 0, 'missing CSS rule for ' + selectorText);
  return rules.map((rule) => rule.body).join('\n');
}

test('CSS intro timings stay bound to NAV_INTRO_TIMING', () => {
  const retract = cssBodiesFor('html[data-theme="classic"] #sidebar.nav-intro-retracting');
  assert.match(retract, new RegExp('transition:\\s*transform\\s+' + NAV_INTRO_TIMING.retractMs + 'ms'));
  const opening = cssBodiesFor('html[data-theme="classic"] #sidebar.nav-intro-opening');
  assert.match(opening, new RegExp('transform\\s+' + NAV_INTRO_TIMING.openMs + 'ms'));
  assert.match(opening, new RegExp('nav-intro-item-in\\s+' + NAV_INTRO_TIMING.itemFadeMs + 'ms'));
  assert.match(opening, new RegExp('var\\(--nav-intro-i, 0\\)\\s*\\*\\s*' + NAV_INTRO_TIMING.itemStaggerMs + 'ms'));
  const pulse = cssBodiesFor('.sidebar-resize-handle::after');
  assert.match(pulse, new RegExp('nav-intro-handle-pulse\\s+' + NAV_INTRO_TIMING.handlePulseMs + 'ms'));
});

test('the handle pulse selector can match the real sibling structure', () => {
  const pulseRules = cssRulesFor('.sidebar-resize-handle::after')
    .filter((rule) => rule.selector.includes('nav-intro-hint-visible'));
  assert.equal(pulseRules.length, 1);
  assert.match(pulseRules[0].selector, /#sidebar\.nav-intro-hint-visible\s*\+\s*\.sidebar-resize-handle::after/);
  // #app-body holds sidebar then shell (index.html), and the handle is
  // inserted directly before shell (app.ts), so it is the sidebar's adjacent
  // sibling and the '+' combinator is the one that can match.
  const appSource = readFileSync(new URL('../app.ts', import.meta.url), 'utf8');
  assert.match(appSource, /body\.insertBefore\(handle, shell\)/);
  const indexHtml = readFileSync(new URL('../index.html', import.meta.url), 'utf8');
  assert.match(indexHtml, /<aside id="sidebar"><\/aside>\s*<main id="shell">/);
});
