import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import {
  CARD_COLLAPSE_IDS,
  CARD_COLLAPSE_REGISTRY,
  readCardCollapsed,
  writeCardCollapsed,
} from './card-collapse.ts';

const EXPECTED = {
  monitoringStability: { storageKey: 'arcpower.monitoring.stabilityCollapsed.v1', bodyId: 'monitoring-stability-collapse-body' },
  monitoringMetrics: { storageKey: 'arcpower.monitoring.metricsCollapsed.v1', bodyId: 'monitoring-metrics-collapse-body' },
  profilesStartAtBoot: { storageKey: 'arcpower.profiles.startAtBootCollapsed.v1', bodyId: 'profiles-boot-collapse-body' },
  profilesList: { storageKey: 'arcpower.profiles.profilesCollapsed.v1', bodyId: 'profiles-list-collapse-body' },
  profilesInstalledGames: { storageKey: 'arcpower.profiles.installedGamesCollapsed.v1', bodyId: 'profiles-games-collapse-body' },
  arcSleepRuntime: { storageKey: 'arcpower.arcsleep.runtimeCollapsed.v1', bodyId: 'arcsleep-runtime-collapse-body' },
  arcSleepIdleCap: { storageKey: 'arcpower.arcsleep.idleCapCollapsed.v1', bodyId: 'arcsleep-idle-collapse-body' },
  arcSleepLoadAdaptive: { storageKey: 'arcpower.arcsleep.loadAdaptiveCollapsed.v1', bodyId: 'arcsleep-adaptive-collapse-body' },
  arcSleepBaseCap: { storageKey: 'arcpower.arcsleep.baseCapCollapsed.v1', bodyId: 'arcsleep-base-cap-collapse-body' },
  graphicsDisplayEffects: { storageKey: 'arcpower.graphics.displayEffectsCollapsed.v1', bodyId: 'graphics-display-effects-collapse-body' },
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

test('registry covers exactly the 10 target cards with keys and body ids', () => {
  assert.equal(CARD_COLLAPSE_IDS.length, 10);
  assert.deepEqual([...CARD_COLLAPSE_IDS].sort(), Object.keys(EXPECTED).sort());
  assert.deepEqual(Object.keys(CARD_COLLAPSE_REGISTRY).sort(), Object.keys(EXPECTED).sort());
  for (const [id, expected] of Object.entries(EXPECTED)) {
    assert.equal(CARD_COLLAPSE_REGISTRY[id].storageKey, expected.storageKey, id);
    assert.equal(CARD_COLLAPSE_REGISTRY[id].bodyId, expected.bodyId, id);
  }
});

test('every card defaults to expanded when no preference is stored', () => {
  const storage = fakeStorage();
  for (const id of CARD_COLLAPSE_IDS) {
    assert.equal(readCardCollapsed(id, storage), false, id);
  }
});

test("only the exact stored string 'true' reads as collapsed", () => {
  for (const id of CARD_COLLAPSE_IDS) {
    const key = CARD_COLLAPSE_REGISTRY[id].storageKey;
    assert.equal(readCardCollapsed(id, fakeStorage({ [key]: 'true' })), true, id);
    for (const raw of ['false', '1', 'yes', 'TRUE', 'True', 'true ', ' collapsed', '']) {
      assert.equal(readCardCollapsed(id, fakeStorage({ [key]: raw })), false, `${id}: ${JSON.stringify(raw)}`);
    }
  }
});

test('writes store true/false and round-trip per card key', () => {
  const storage = fakeStorage();
  for (const id of CARD_COLLAPSE_IDS) {
    const key = CARD_COLLAPSE_REGISTRY[id].storageKey;
    writeCardCollapsed(id, true, storage);
    assert.equal(storage.map.get(key), 'true', id);
    assert.equal(readCardCollapsed(id, storage), true, id);
    writeCardCollapsed(id, false, storage);
    assert.equal(storage.map.get(key), 'false', id);
    assert.equal(readCardCollapsed(id, storage), false, id);
  }
});

test('writes are isolated to the requested card key', () => {
  const storage = fakeStorage();
  writeCardCollapsed('monitoringStability', true, storage);
  assert.equal(readCardCollapsed('monitoringStability', storage), true);
  assert.equal(readCardCollapsed('monitoringMetrics', storage), false);
  assert.equal(readCardCollapsed('graphicsDisplayEffects', storage), false);
});

test('reads never write to storage', () => {
  let setItemCalls = 0;
  const storage = {
    getItem: (key) => (key === CARD_COLLAPSE_REGISTRY.monitoringStability.storageKey ? 'true' : null),
    setItem: () => {
      setItemCalls += 1;
      throw new Error('read must not write');
    },
  };
  for (const id of CARD_COLLAPSE_IDS) {
    readCardCollapsed(id, storage);
  }
  assert.equal(setItemCalls, 0);
});

test('throwing storage is swallowed on read and write and falls back to expanded', () => {
  const brokenRead = {
    getItem: () => {
      throw new Error('storage denied');
    },
  };
  for (const id of CARD_COLLAPSE_IDS) {
    assert.equal(readCardCollapsed(id, brokenRead), false, id);
  }
  const brokenWrite = {
    setItem: () => {
      throw new Error('quota exceeded');
    },
  };
  for (const id of CARD_COLLAPSE_IDS) {
    assert.doesNotThrow(() => writeCardCollapsed(id, true, brokenWrite), id);
  }
});

const stylesCss = readFileSync(new URL('../styles.css', import.meta.url), 'utf8');

function escapeRegExp(text) {
  return text.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
}

function ruleFor(selectorText) {
  const pattern = new RegExp(`(?:^|\\n)[^\\n{]*${escapeRegExp(selectorText)}[^\\n{]*\\{([^}]*)\\}`);
  const match = pattern.exec(stylesCss);
  assert.ok(match, `expected CSS rule containing ${selectorText}`);
  return { selector: match[0].slice(0, match[0].indexOf('{')).trim(), body: match[1] };
}

test('collapsible-card base rule is an additive flex frame without inert effects or frame overrides', () => {
  const { body } = ruleFor('.collapsible-card');
  assert.match(body, /display:\s*flex/);
  assert.match(body, /flex-direction:\s*column/);
  assert.match(body, /gap:\s*0/);
  assert.match(body, /min-width:\s*0/);
  assert.match(body, /padding:\s*0/);
  assert.match(body, /overflow:\s*hidden/);
  assert.match(body, /position:\s*relative/);
  assert.match(body, /--cc-pad-x:\s*16px/);
  assert.match(body, /--cc-pad-y:\s*12px/);
  assert.doesNotMatch(body, /(?:^|[;\s])(?:transform|filter|backdrop-filter|contain)\s*:/);
  assert.doesNotMatch(body, /(?:^|[;\s])(?:border|border-radius|background|box-shadow)\s*:/);
  const pageOverride = ruleFor('#page .collapsible-card');
  assert.match(pageOverride.body, /padding:\s*0/);
});

test('collapsible-card heading reserves the chevron track and lays out the shared toggle/copy', () => {
  const heading = ruleFor('.collapsible-card-heading').body;
  assert.match(heading, /position:\s*relative/);
  assert.match(heading, /flex-wrap:\s*wrap/);
  assert.match(heading, /align-items:\s*flex-start/);
  assert.match(heading, /min-height:\s*44px/);
  assert.match(heading, /margin:\s*0/);
  assert.match(heading, /border-bottom:\s*0/);
  assert.match(
    heading,
    /padding:\s*var\(--cc-pad-y\)\s+calc\(var\(--cc-pad-x\)\s*\+\s*34px\)\s+var\(--cc-pad-y\)\s+var\(--cc-pad-x\)/,
  );
  assert.doesNotMatch(heading, /\btransition\s*:/);
  assert.doesNotMatch(heading, /\bbackground(?:-color)?\s*:/);

  const toggle = ruleFor('.collapsible-card-heading > .collapsible-section-toggle').body;
  assert.match(toggle, /flex:\s*1 1 auto/);
  assert.match(toggle, /min-width:\s*0/);
  assert.match(toggle, /padding:\s*0/);

  const copy = ruleFor('.collapsible-card-heading .collapsible-section-heading-copy').body;
  assert.match(copy, /min-width:\s*0/);
  const title = ruleFor('.collapsible-card-heading .collapsible-section-heading-copy .card-title').body;
  assert.match(title, /min-width:\s*0/);
  assert.match(title, /white-space:\s*normal/);
  assert.match(title, /overflow-wrap:\s*anywhere/);

  const chevron = ruleFor('.collapsible-card-heading .collapsible-section-chevron').body;
  assert.match(chevron, /position:\s*absolute/);
  assert.match(chevron, /right:\s*var\(--cc-pad-x\)/);
  assert.match(chevron, /top:\s*(?:11px|calc\(var\(--cc-pad-y\)\s*-\s*1px\))/);
});

test('body divider is rendered only when expanded and hidden beats display rules', () => {
  const body = ruleFor('.collapsible-card-body').body;
  assert.doesNotMatch(body, /border-top/);
  assert.match(body, /padding:\s*14px var\(--cc-pad-x\) 16px/);

  const expanded = ruleFor('.collapsible-card-body:not([hidden])').body;
  assert.match(expanded, /border-top:\s*1px solid color-mix\(in srgb,\s*var\(--border\)/);

  const hidden = ruleFor('.collapsible-card-body[hidden]');
  assert.match(hidden.selector, /\.collapsible-card-body\.is-hidden/);
  assert.match(hidden.body, /display:\s*none/);
  assert.ok(
    stylesCss.indexOf('.collapsible-card-body[hidden]') > stylesCss.indexOf('.telemetry-metrics { display: grid'),
    'hidden rule must follow the page display rule it overrides',
  );
});

test('page-scoped inset tokens use existing card roots and content layers avoid the fixed stress dialog', () => {
  const scoped = [
    ['.collapsible-card.stability-lab-panel', '14px'],
    ['.collapsible-card.telemetry-metrics-card', '14px'],
    ['.collapsible-card.arc-sleep-runtime', '20px'],
    ['.collapsible-card.arc-sleep-panel', '20px'],
    ['.collapsible-card.postprocess-suite-card', '18px'],
    ['.collapsible-card.boot-card', '16px'],
    ['.collapsible-card.profile-list-card', '16px'],
    ['.collapsible-card.game-profile-target-card', '16px'],
    ['.collapsible-card.profile-use-card', '16px'],
  ];
  for (const [selectorText, value] of scoped) {
    const { body } = ruleFor(selectorText);
    assert.match(body, new RegExp(`--cc-pad-x:\\s*${value}`), selectorText);
  }

  const bodyContent = ruleFor('.collapsible-card-body > :not(.stress-dialog)').body;
  assert.match(bodyContent, /position:\s*relative/);
  assert.match(bodyContent, /z-index:\s*1/);
  assert.doesNotMatch(stylesCss, /\.collapsible-card\s*>\s*\*/);
  assert.match(ruleFor('.stress-dialog').body, /position:\s*fixed/);
});

test('shared collapsible-section paint stays additive and unmodified', () => {
  const sharedBaseSelectors = [
    '.collapsible-section-heading',
    '.collapsible-section-toggle',
    '.collapsible-section-heading-copy',
    '.collapsible-section-chevron',
  ];
  for (const selector of sharedBaseSelectors) {
    const count = (stylesCss.match(new RegExp(`(?:^|\\n)${escapeRegExp(selector)} \\{`, 'g')) ?? []).length;
    assert.equal(count, 1, `${selector} base rule must be declared exactly once`);
  }
  assert.ok(
    stylesCss.includes('.collapsible-section-heading { flex-wrap: wrap; border-radius: var(--radius-card) var(--radius-card) 0 0; transition: background-color .14s ease, box-shadow .14s ease; }'),
    'shared heading rule must stay intact',
  );
  assert.ok(
    stylesCss.includes('.collapsible-section-toggle {'),
    'shared toggle rule must stay intact',
  );
  assert.ok(
    stylesCss.includes('.collapsible-section-heading:has(.collapsible-section-toggle:hover)'),
    'shared hover paint must stay intact',
  );
  assert.ok(
    stylesCss.includes('@media (prefers-reduced-motion: reduce) {\n  .collapsible-section-heading, .collapsible-section-chevron { transition: none; }\n}'),
    'shared reduced-motion rule must stay intact',
  );
  const cardStart = stylesCss.indexOf('.collapsible-card {');
  const sharedReducedEnd = stylesCss.indexOf('.tuning-section-heading {');
  assert.ok(cardStart > 0 && sharedReducedEnd > cardStart, 'new block must sit after the shared section block');
});

function ruleInCss(source, selectorText) {
  const pattern = new RegExp(`(?:^|\\n)[^\\n{]*${escapeRegExp(selectorText)}[^\\n{]*\\{([^}]*)\\}`);
  const match = pattern.exec(source);
  assert.ok(match, `expected CSS rule containing ${selectorText}`);
  return { selector: match[0].slice(0, match[0].indexOf('{')).trim(), body: match[1] };
}

function atRuleBlocks(source, header) {
  const blocks = [];
  let from = 0;
  while (true) {
    const start = source.indexOf(header, from);
    if (start < 0) break;
    const open = source.indexOf('{', start);
    assert.ok(open > start, `expected opening brace for ${header}`);
    let depth = 0;
    let end = -1;
    for (let i = open; i < source.length; i += 1) {
      if (source[i] === '{') depth += 1;
      else if (source[i] === '}') {
        depth -= 1;
        if (depth === 0) { end = i; break; }
      }
    }
    assert.ok(end > open, `unclosed CSS block ${header}`);
    blocks.push({ start, end, body: source.slice(open + 1, end) });
    from = end + 1;
  }
  return blocks;
}

function atRuleBlockContaining(header, needle) {
  const matches = atRuleBlocks(stylesCss, header).filter((block) => block.body.includes(needle));
  assert.equal(matches.length, 1, `expected one ${header} block containing ${needle}`);
  return matches[0];
}

test('Arc Sleep panel grid starts items so a collapsed card stays header-height', () => {
  const { body } = ruleFor('.arc-sleep-panels');
  assert.match(body, /align-items:\s*start/);
  assert.match(body, /grid-template-columns:\s*1fr 1fr/);
  assert.match(ruleFor('.arc-sleep-base-cap').body, /grid-column:\s*1\s*\/\s*-1/);
});

test('compact Stability controls keep flexible equal columns, one-line labels and full-width controls', () => {
  assert.match(
    ruleFor('.stability-lab-controls').body,
    /grid-template-columns:\s*minmax\(120px,\s*1\.5fr\)\s+repeat\(2,\s*minmax\(85px,\s*\.7fr\)\)\s+auto/,
  );

  const compact = atRuleBlockContaining('@media (max-width: 1100px)', '.stability-lab-controls');
  assert.match(
    ruleInCss(compact.body, '.stability-lab-controls').body,
    /grid-template-columns:\s*repeat\(2,\s*minmax\(0,\s*1fr\)\)/,
  );

  const label = ruleInCss(compact.body, '.stability-lab-controls label');
  assert.match(label.body, /min-width:\s*0/);
  assert.match(label.body, /white-space:\s*nowrap/);

  const control = ruleInCss(compact.body, '.stability-lab-controls input');
  assert.match(control.body, /width:\s*100%/);
  assert.match(control.body, /min-width:\s*0/);

  const actions = ruleInCss(compact.body, '.stability-lab-actions');
  assert.match(actions.body, /grid-column:\s*1\s*\/\s*-1/);
  assert.match(actions.body, /flex-wrap:\s*wrap/);
});

test('compact Metrics body drops sideways inset inside the narrow monitoring container', () => {
  const compact = atRuleBlockContaining(
    '@container monitoring-metrics (max-width: 360px)',
    '.collapsible-card.telemetry-metrics-card > .collapsible-card-body',
  );
  const override = ruleInCss(compact.body, '.collapsible-card.telemetry-metrics-card > .collapsible-card-body');
  assert.match(override.body, /padding-inline:\s*0/);
  assert.match(ruleFor('.collapsible-card.telemetry-metrics-card').body, /--cc-pad-x:\s*14px/);
  assert.match(ruleFor('.collapsible-card-body').body, /padding:\s*14px var\(--cc-pad-x\) 16px/);
  assert.ok(
    compact.start > stylesCss.indexOf('.collapsible-card-body {'),
    'compact override must sit after the shared body rule',
  );
});

test('Display Effects feature grid and panel headings stack at 920px and override the two-column heading', () => {
  assert.match(
    ruleFor('.postprocess-feature-grid').body,
    /grid-template-columns:\s*repeat\(2,\s*minmax\(0,\s*1fr\)\)/,
  );
  const baseHeadingIndex = stylesCss.indexOf('.postprocess-feature-panel .sharpening-card-heading {');
  assert.ok(baseHeadingIndex > 0, 'expected two-column Display Effects panel heading rule');
  assert.match(
    ruleInCss(stylesCss.slice(baseHeadingIndex), '.postprocess-feature-panel .sharpening-card-heading').body,
    /grid-template-columns:\s*minmax\(0,\s*1fr\)\s+minmax\(180px,\s*42%\)/,
  );

  const compact = atRuleBlockContaining('@media (max-width: 920px)', '.postprocess-feature-grid');
  assert.ok(compact.start > baseHeadingIndex, 'compact block must follow the two-column heading rule');

  assert.match(
    ruleInCss(compact.body, '.postprocess-feature-grid').body,
    /grid-template-columns:\s*minmax\(0,\s*1fr\)/,
  );
  const heading = ruleInCss(compact.body, '.postprocess-feature-panel .sharpening-card-heading');
  assert.match(heading.body, /grid-template-columns:\s*minmax\(0,\s*1fr\)/);
  assert.match(heading.body, /gap:\s*8px/);
  assert.match(
    ruleInCss(compact.body, '.postprocess-feature-panel .sharpening-card-control').body,
    /width:\s*100%/,
  );
});

test('compact Stability Load dropdown stays inside its column while desktop row is untouched', () => {
  assert.match(
    ruleFor('.stability-lab-controls').body,
    /grid-template-columns:\s*minmax\(120px,\s*1\.5fr\)\s+repeat\(2,\s*minmax\(85px,\s*\.7fr\)\)\s+auto/,
  );

  const compact = atRuleBlockContaining('@media (max-width: 1100px)', '.stability-lab-controls');
  const label = ruleInCss(compact.body, '.stability-lab-controls label');
  assert.match(label.body, /grid-template-columns:\s*minmax\(0,\s*1fr\)/);
  assert.match(label.body, /min-width:\s*0/);
  assert.match(label.body, /white-space:\s*nowrap/);

  const load = ruleInCss(compact.body, '.stability-lab-controls .stability-lab-load-profile');
  assert.match(load.body, /width:\s*100%/);
  assert.match(load.body, /min-width:\s*0/);
  assert.match(load.body, /max-width:\s*100%/);

  const children = ruleInCss(compact.body, '.stability-lab-controls label > *');
  assert.match(children.body, /min-width:\s*0/);
  assert.match(children.body, /max-width:\s*100%/);
});

test('collapsible-card bodies carry the shared animated mode and reduced-motion opt-out', () => {
  const body = ruleFor('.collapsible-card-body').body;
  assert.match(body, /overflow:\s*hidden/);
  assert.match(body, /transition:\s*height \.2s ease-in-out, opacity \.2s ease-in-out/);

  const collapsed = ruleFor('.collapsible-card-body.is-collapsed').body;
  assert.match(collapsed, /height:\s*0/);
  assert.match(collapsed, /opacity:\s*0/);

  const reduced = atRuleBlockContaining('@media (prefers-reduced-motion: reduce)', '.collapsible-card-body');
  assert.match(ruleInCss(reduced.body, '.collapsible-card-body').body, /transition:\s*none/);
});

test('every collapsible-card heading shares the originals hover, focus-visible and active paint', () => {
  for (const state of [':hover', ':focus-visible', ':active']) {
    assert.ok(
      stylesCss.includes(`.collapsible-section-heading:has(.collapsible-section-toggle${state})`),
      'shared heading paint must cover ' + state,
    );
    assert.ok(
      stylesCss.includes(`.collapsible-section-toggle${state} .collapsible-section-chevron`),
      'shared chevron paint must cover ' + state,
    );
  }
});

test('Display Effects header repaints the shared hover/focus/active tint above its gradient', () => {
  for (const [state, tint] of [[':hover', '6'], [':focus-visible', '9'], [':active', '12']]) {
    const { body } = ruleFor(`.postprocess-suite-header:has(.collapsible-section-toggle${state})`);
    assert.match(
      body,
      new RegExp(`linear-gradient\\(color-mix\\(in srgb, var\\(--accent\\) ${tint}%, transparent\\), color-mix\\(in srgb, var\\(--accent\\) ${tint}%, transparent\\)\\)`),
      'hover layer carries the shared ' + state + ' token',
    );
    assert.match(body, /linear-gradient\(112deg, rgba\(41, 110, 220, \.12\), rgba\(69, 157, 139, \.035\)\)/, 'decorative gradient stays underneath');
  }
});

test('every rollout card uses the shared animated mode with hidden restored at rest', () => {
  const rolloutSources = [
    new URL('../pages/monitoring.ts', import.meta.url),
    new URL('../pages/profiles.ts', import.meta.url),
    new URL('../pages/arc-sleep.ts', import.meta.url),
    new URL('../components/sharpening.ts', import.meta.url),
  ];
  const expectedSetters = [2, 3, 3, 1];
  let setters = 0;
  rolloutSources.forEach((url, index) => {
    const source = readFileSync(url, 'utf8');
    assert.doesNotMatch(source, /mode: 'instant'/, url.pathname + ': no card keeps the instant mode');
    const animated = source.match(/mode: 'animated'/g) ?? [];
    assert.equal(animated.length, expectedSetters[index], url.pathname + ': one animated setter per card builder');
    assert.equal((source.match(/animate: true/g) ?? []).length, animated.length, url.pathname + ': every setter animates the height');
    assert.equal((source.match(/hiddenAtRest: true/g) ?? []).length, animated.length, url.pathname + ': every setter restores hidden at rest');
    assert.equal((source.match(/persist: \(\) => writeCardCollapsed\(/g) ?? []).length, animated.length, url.pathname + ': persistence stays on the setter');
    assert.match(source, /collapsible-section-heading collapsible-card-heading/, url.pathname + ': heading keeps the shared hover paint');
    setters += animated.length;
  });
  // Arc Sleep shares one panel() builder between Idle Cap and Load Adaptive,
  // so 9 setter call sites cover the 10 registry cards.
  assert.equal(setters, 9);
  assert.equal(CARD_COLLAPSE_IDS.length, 10);
});
