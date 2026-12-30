import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { REPO_ROOT, loadPreviewDataset } from './dataset.mjs';
import { createFixtureBackend } from './fixture-backend.mjs';
import { CARD_COLLAPSE_BODY_IDS, CARD_COLLAPSE_STORAGE, THEME_IDS } from './constants.mjs';
import {
  TARGET_ROWS,
  captureFileName,
  cardReadyExpression,
  checksForRow,
  collapseBodyId,
  collapseStorageKey,
  collapseToggleSelector,
  effectiveCollapseId,
  localStorageSeedScript,
  waitForRowExpression,
} from './scenarios.mjs';

test('dataset reuses b580 golden fixtures and preview-only additions', () => {
  const dataset = loadPreviewDataset({ theme: 'classic', now: 1766000000000 });
  assert.equal(dataset.featuresetId, 'b580');
  assert.equal(dataset.channels.health.backend, 'mock');
  assert.equal(dataset.channels['get-capabilities'].waiverAccepted, true);
  assert.equal(dataset.channels['get-capabilities'].deviceKey, 'pci:0x8086:0xe20b@0000:03:00.0');
  assert.equal(dataset.channels['list-devices'].length, 2);
  assert.equal(dataset.channels['telemetry-latest'].t, 1766000000000);
  assert.equal(dataset.channels['telemetry-latest'].sessionGeneration, 1);
  assert.equal(dataset.profilesEnvelope.profiles.length, 2);
  assert.equal(dataset.profilesEnvelope.settings.theme, 'classic');
  assert.equal(dataset.profilesEnvelope.settings.lastSeenChangelogVersion, '1.4.2');
  assert.equal(dataset.profilesEnvelope.settings.activeProfileIds['pci:0x8086:0xe20b@0000:03:00.0'], 'profile-balanced-daily');
  assert.ok(dataset.channels['graphics:get'].supported.frameLimit);
  assert.ok(dataset.channels['arc-sleep-base-cap-get'].frameLimitRange);
  assert.equal(dataset.channels['arc-sleep-state-get'].baseCapFps, 60);
  assert.equal(dataset.channels['postprocess-sharpening:get'].runtimeReady, true);
  assert.equal(dataset.channels['arc-super-resolution:get'].runtimeReady, true);
  assert.ok(dataset.channels['game-catalog-list'].catalog.length >= 3);
  assert.ok(dataset.channels['sysinfo:get'].cpu.name);
  assert.ok(dataset.channels['registry-catalog'].entries.length > 0);
  assert.ok(dataset.sources.length >= 14);
  for (const source of dataset.sources) {
    assert.equal(source.sha256.length, 64);
    assert.ok(fs.existsSync(path.join(REPO_ROOT, source.path)), source.path);
  }
  assert.ok(dataset.sources.some((source) => source.path.endsWith('mock-golden/b580/health.json')));
  assert.ok(dataset.sources.some((source) => source.path.endsWith('renderer-preview/preview-data.json')));
});

test('fixture backend handles every dataset channel, required boot/page channels, and clones responses', async () => {
  const dataset = loadPreviewDataset({ theme: 'dark' });
  const backend = createFixtureBackend(dataset, { getTheme: () => 'dark' });
  const required = [
    'health', 'list-devices', 'device-get', 'device-preferred-get', 'device-selection-generation-get',
    'get-capabilities', 'get-current-settings', 'mock:list-featuresets', 'profiles-list', 'startup-get',
    'sysinfo:get', 'registry-catalog', 'app-version', 'app:build-info', 'app-elevated', 'recovered-retest-status', 'auto-oc-gate', 'fan-resume:get', 'stability-run-status', 'auto-oc-journal-get', 'boot-apply-outcome',
    'driver-info', 'update:check', 'intel-driver-update-check', 'recording-status', 'recording-settings-get', 'recording-storage-info', 'overlay:get-state', 'advanced-overlay:get-state', 'rtssStartupGet', 'monitors:list', 'overlay-monitors:get', 'overlay-layouts-list', 'driver-monitor-status', 'intel-driver-library', 'intel-driver-release', 'intel-driver-download-status', 'oc-mode-get',
    'telemetry-start', 'telemetry-latest', 'overlay-telemetry-start', 'graphics:get', 'display:get',
    'arc-sleep-base-cap-get', 'arc-sleep-state-get', 'postprocess-sharpening:get',
    'postprocess-sharpening:hotkey-get', 'arc-super-resolution:get', 'driver-monitor-check',
    'games-scan', 'game-catalog-list', 'game-session-latest', 'rgb-profile-list', 'fps-poll',
    'stability-reports-list', 'stability-report-latest', 'vendor-info:get',
  ];
  for (const channel of required) await backend.invoke(channel);
  for (const channel of Object.keys(dataset.channels)) await backend.invoke(channel);
  const envelope = await backend.invoke('profiles-list');
  assert.equal(envelope.settings.theme, 'dark');
  assert.equal(envelope.profiles.length, 2);
  envelope.settings.theme = 'mutated';
  envelope.profiles.length = 0;
  const fresh = await backend.invoke('profiles-list');
  assert.equal(fresh.settings.theme, 'dark');
  assert.equal(fresh.profiles.length, 2);
  assert.equal(backend.diagnostics.unknownChannels.length, 0);
  assert.equal(backend.diagnostics.errors.length, 0);
});

test('fixture backend fails closed on unknown channels and records diagnostics', async () => {
  const dataset = loadPreviewDataset();
  const backend = createFixtureBackend(dataset);
  await assert.rejects(() => backend.invoke('definitely-not-a-channel', 1, 2), /unhandled channel "definitely-not-a-channel"/);
  assert.equal(backend.diagnostics.unknownChannels.length, 1);
  assert.equal(backend.diagnostics.unknownChannels[0].channel, 'definitely-not-a-channel');
  assert.deepEqual(backend.diagnostics.unknownChannels[0].args, [1, 2]);
  assert.equal(backend.diagnostics.errors.length, 1);
});

test('profiles-settings-save merges patches without leaking fixture state across backends', async () => {
  const dataset = loadPreviewDataset();
  const first = createFixtureBackend(dataset);
  const saved = await first.invoke('profiles-settings-save', { ocOnBoot: true, arcSleep: { idleEnabled: true } });
  assert.equal(saved.settings.ocOnBoot, true);
  assert.equal(saved.settings.arcSleep.idleEnabled, true);
  assert.equal(saved.settings.arcSleep.adaptiveMinFps, 60);
  const second = createFixtureBackend(loadPreviewDataset());
  const fresh = await second.invoke('profiles-list');
  assert.equal(fresh.settings.ocOnBoot, false);
  assert.equal(fresh.settings.arcSleep.idleEnabled, false);
});

test('target manifest covers 11 rows with 10 collapse controls and one regression detail', () => {
  assert.equal(TARGET_ROWS.length, 11);
  assert.deepEqual(TARGET_ROWS.map((row) => row.row), [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11]);
  assert.equal(new Set(TARGET_ROWS.map((row) => row.id)).size, 11);
  assert.equal(new Set(TARGET_ROWS.map((row) => row.slug)).size, 11);
  for (const row of TARGET_ROWS) {
    assert.ok(row.selector && row.locator, row.id);
    assert.ok(row.headingSelector, row.id);
    assert.ok(Array.isArray(row.primaryBodyControls) && row.primaryBodyControls.length > 0, row.id);
    assert.ok(row.readyExpanded && row.readyCollapsed, row.id);
    assert.ok(row.headerChecks.length > 0, row.id);
    assert.ok(row.expandedChecks.length > 0, row.id);
    assert.ok(row.collapsedChecks.length > 0, row.id);
    assert.ok(['collapse-control', 'regression-detail'].includes(row.targetKind), row.id);
  }
  const controls = TARGET_ROWS.filter((row) => row.targetKind === 'collapse-control');
  const details = TARGET_ROWS.filter((row) => row.targetKind === 'regression-detail');
  assert.equal(controls.length, 10);
  assert.equal(details.length, 1);
  assert.equal(details[0].row, 11);
  assert.equal(details[0].collapseId, null);
  assert.equal(effectiveCollapseId(details[0]), 'graphicsDisplayEffects');
  assert.match(details[0].note, /not an 11th collapse control/i);
  assert.match(details[0].collapsedNote, /not an 11th collapse control/i);
  for (const row of controls) {
    assert.ok(row.collapseId, row.id);
    assert.ok(collapseStorageKey(row), row.id);
    assert.ok(collapseBodyId(row), row.id);
    assert.ok(collapseToggleSelector(row).startsWith('button[aria-controls="'), row.id);
  }
});

test('collapse keys, body ids, and toggle templates mirror the approved card mapping', () => {
  const expected = {
    monitoringStability: 'monitoring-stability-collapse-body',
    monitoringMetrics: 'monitoring-metrics-collapse-body',
    profilesStartAtBoot: 'profiles-boot-collapse-body',
    profilesList: 'profiles-list-collapse-body',
    profilesInstalledGames: 'profiles-games-collapse-body',
    arcSleepRuntime: 'arcsleep-runtime-collapse-body',
    arcSleepIdleCap: 'arcsleep-idle-collapse-body',
    arcSleepLoadAdaptive: 'arcsleep-adaptive-collapse-body',
    arcSleepBaseCap: 'arcsleep-base-cap-collapse-body',
    graphicsDisplayEffects: 'graphics-display-effects-collapse-body',
  };
  assert.deepEqual({ ...CARD_COLLAPSE_BODY_IDS }, expected);
  const source = fs.readFileSync(path.join(REPO_ROOT, 'src/renderer/pure/card-collapse.ts'), 'utf8');
  for (const [id, storageKey] of Object.entries(CARD_COLLAPSE_STORAGE)) {
    assert.ok(source.includes("storageKey: '" + storageKey + "'"), 'missing storage key for ' + id);
    assert.ok(source.includes("bodyId: '" + CARD_COLLAPSE_BODY_IDS[id] + "'"), 'missing body id for ' + id);
  }
  for (const row of TARGET_ROWS) {
    const bodyId = expected[effectiveCollapseId(row)];
    assert.equal(collapseToggleSelector(row), 'button[aria-controls="' + bodyId + '"]', row.id);
    assert.equal(collapseBodyId(row), bodyId, row.id);
  }
});

test('scenario checks cover expanded/collapsed header, body, controls, and row 11 regression rules', () => {
  for (const row of TARGET_ROWS) {
    const expanded = checksForRow(row, 'expanded');
    const collapsed = checksForRow(row, 'collapsed');
    const expandedNames = expanded.map((check) => check.name);
    const collapsedNames = collapsed.map((check) => check.name);
    assert.ok(expandedNames.includes('toggle exists with exact aria-controls and is the only interactive heading control'), row.id);
    assert.ok(expandedNames.includes('toggle expanded state, Collapse label, down chevron'), row.id);
    assert.ok(expandedNames.includes('collapse body visible (no hidden/is-hidden, non-zero height)'), row.id);
    assert.ok(expandedNames.includes('expected body controls visible'), row.id);
    assert.ok(collapsedNames.includes('toggle exists with exact aria-controls and is the only interactive heading control'), row.id);
    assert.ok(collapsedNames.includes('toggle collapsed state, Expand label, right chevron'), row.id);
    assert.ok(collapsedNames.includes('collapse body hidden (hidden + is-hidden + zero height/no rects)'), row.id);
    assert.ok(collapsedNames.includes('body controls not visually present'), row.id);
    for (const headerCheck of row.headerChecks) {
      assert.ok(expandedNames.includes(headerCheck.name), row.id + ': ' + headerCheck.name);
      assert.ok(collapsedNames.includes(headerCheck.name), row.id + ': ' + headerCheck.name);
    }
    for (const check of [...expanded, ...collapsed]) {
      assert.doesNotThrow(() => new Function('root', 'body', 'toggle', 'heading', 'visible', 'text', 'clipRect', 'document', 'localStorage', 'getComputedStyle', 'return (' + check.expr + ');'), row.id + ': ' + check.name);
    }
    assert.doesNotThrow(() => new Function('document', 'localStorage', 'getComputedStyle', 'window', 'return (' + cardReadyExpression(row) + ');'), row.id + ': cardReady');
    for (const state of ['expanded', 'collapsed']) {
      assert.doesNotThrow(() => new Function('document', 'localStorage', 'getComputedStyle', 'window', 'return (' + waitForRowExpression(row, state) + ');'), row.id + ': wait ' + state);
    }
  }
  const headers = {
    1: 'Stability status badge visible in header',
    2: 'Metrics GPU count badge visible in header',
    3: 'Start at boot status badge visible in header',
    5: 'Installed Games count visible in header',
    9: 'Base FPS GPU chip visible in header',
    10: 'Display Effects eyebrow visible in header',
    11: 'Display Effects eyebrow visible in header',
  };
  for (const [rowNumber, checkName] of Object.entries(headers)) {
    const row = TARGET_ROWS.find((candidate) => candidate.row === Number(rowNumber));
    assert.ok(checksForRow(row, 'collapsed').some((check) => check.name === checkName), rowNumber);
  }
  const row11 = TARGET_ROWS.find((row) => row.row === 11);
  const row11Collapsed = checksForRow(row11, 'collapsed').map((check) => check.name);
  assert.ok(row11Collapsed.includes('Inner feature grid hidden inside collapsed body'));
  assert.ok(row11Collapsed.includes('Inner window panel hidden inside collapsed body'));
  const row2 = TARGET_ROWS.find((row) => row.row === 2);
  assert.ok(checksForRow(row2, 'expanded').some((check) => check.name === 'Metrics sparkline canvases sized and painted'));
  const row1 = TARGET_ROWS.find((row) => row.row === 1);
  assert.ok(checksForRow(row1, 'expanded').some((check) => check.name === 'Stability stress dialog direct sibling'));
  const loadContainment = checksForRow(row1, 'expanded').find((check) => check.name === 'Stability Load/GPU dropdowns contained in card box');
  assert.ok(loadContainment, 'row 1 must fail closed when the compact Load dropdown overflows the card');
  assert.ok(loadContainment.expr.includes('.stability-lab-load-profile'));
  assert.ok(loadContainment.expr.includes('.stability-lab-device'));
  assert.ok(loadContainment.expr.includes('getBoundingClientRect'));
  assert.ok(loadContainment.expr.includes('B580'));
});

test('capture filenames and localStorage seeding are stable and preview-scoped', () => {
  const row = TARGET_ROWS[0];
  assert.equal(captureFileName(row, { prefix: 'before', state: 'expanded', theme: 'classic', width: 1280 }), 'before-01-monitoring-stability-expanded-classic-1280.png');
  assert.equal(captureFileName(row, { prefix: 'after', state: 'collapsed', theme: 'dark', width: 1280 }), 'after-01-monitoring-stability-collapsed-dark-1280.png');
  assert.equal(captureFileName(row, { prefix: 'after', state: 'expanded', theme: 'classic', width: 760 }), 'after-01-monitoring-stability-expanded-classic-760.png');
  assert.throws(() => captureFileName(row, { width: 1 }));
  const expandedScript = localStorageSeedScript({ state: 'expanded', collapseKeys: [CARD_COLLAPSE_STORAGE.monitoringStability] });
  assert.match(expandedScript, /localStorage\.removeItem\("arcpower\.monitoring\.stabilityCollapsed\.v1"\)/);
  const collapsedScript = localStorageSeedScript({ state: 'collapsed', collapseKeys: Object.values(CARD_COLLAPSE_STORAGE) });
  assert.match(collapsedScript, /localStorage\.setItem\("arcpower\.graphics\.displayEffectsCollapsed\.v1", "true"\)/);
  assert.ok(THEME_IDS.includes('classic'));
});
