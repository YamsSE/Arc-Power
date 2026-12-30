import test from 'node:test';
import assert from 'node:assert/strict';
import os from 'node:os';
import path from 'node:path';
import { REPO_ROOT } from './dataset.mjs';
import { EVIDENCE_LABEL, THEME_IDS } from './constants.mjs';
import { parseAndValidate, validateOptions, defaultScreenshotsDir, defaultCopyMatrixEvidenceDir } from './options.mjs';
import {
  COPY_MATRIX_MODE,
  COPY_MATRIX_SURFACES,
  COPY_MATRIX_DEFAULT_CHECK_THEMES,
  assertCopyMatrixSurfaceList,
  getCopyMatrixSurface,
  listCopyMatrixSurfaceIds,
  validateCopyMatrixManifest,
} from './copy-matrix-manifest.mjs';
import {
  buildCopyMatrixManifest,
  buildCopyMatrixSchedule,
  copyMatrixCaptureFileName,
} from './copy-matrix.mjs';
import {
  COPY_CHECK_CATEGORIES,
  buildSurfaceCheckExpression,
  checksOk,
  failedCheckNames,
  interpretSurfaceCheckSnapshot,
} from './copy-matrix-checks.mjs';

const EXPECTED_LABEL = 'renderer preview (fixture backend, software raster) \u2014 not native-host proof';

test('copy-matrix manifest covers the extended route surfaces with visible expected copy', () => {
  assert.equal(validateCopyMatrixManifest(), COPY_MATRIX_SURFACES);
  assert.deepEqual(listCopyMatrixSurfaceIds(), [
    'monitoring', 'profiles', 'arc-sleep', 'graphics',
    'dashboard', 'tuning', 'settings', 'recording', 'overlay', 'rgb', 'tweaks', 'driver-library',
    'tuning-auto-tuning',
  ]);
  assert.deepEqual(COPY_MATRIX_SURFACES.map((surface) => surface.route), [
    'monitoring', 'profiles', 'arc-sleep', 'graphics',
    'dashboard', 'tuning', 'settings', 'recording', 'overlay', 'rgb', 'tweaks', 'driver-library', 'tuning',
  ]);
  for (const surface of COPY_MATRIX_SURFACES) {
    assert.equal(surface.selector, surface.id === 'tuning-auto-tuning' ? '#auto-oc-modal-root' : '#page');
    assert.ok(surface.expectedTexts.length >= 4, surface.id + ' expected copy count');
    assert.ok(surface.expectedTexts.every((item) => typeof item.text === 'string' && item.text.trim().length > 0));
    assert.ok(surface.expectedTexts.some((item) => item.text.length > 3));
    assert.equal(typeof surface.ready, 'string');
    assert.ok(surface.ready.length > 20);
  }
  assert.throws(() => getCopyMatrixSurface('missing'), /Unknown copy-matrix surface/);
  assert.throws(() => assertCopyMatrixSurfaceList([]), /At least one/);
  assert.throws(() => assertCopyMatrixSurfaceList(['monitoring', 'monitoring']), /Duplicate/);
  assert.throws(() => assertCopyMatrixSurfaceList(['nope']), /Unknown copy-matrix surface/);

  const missingTexts = [{ ...COPY_MATRIX_SURFACES[0], expectedTexts: [] }];
  assert.throws(() => validateCopyMatrixManifest(missingTexts), /requires expectedTexts/);
  const duplicateId = [COPY_MATRIX_SURFACES[0], { ...COPY_MATRIX_SURFACES[1], id: COPY_MATRIX_SURFACES[0].id }];
  assert.throws(() => validateCopyMatrixManifest(duplicateId), /Duplicate copy-matrix surface id/);
  const duplicateText = [{
    ...COPY_MATRIX_SURFACES[0],
    expectedTexts: [{ name: 'a', text: 'Same copy' }, { name: 'b', text: 'Same copy' }],
  }];
  assert.throws(() => validateCopyMatrixManifest(duplicateText), /duplicate expected text/);
  const badPrepare = [{ ...COPY_MATRIX_SURFACES[0], prepare: [{ unknownAction: true }] }];
  assert.throws(() => validateCopyMatrixManifest(badPrepare), /unsupported keys/);
});

test('copy-matrix options default to 1280/760 classic+dark captures and six-theme 1280 checks', () => {
  const defaults = parseAndValidate(['--allow-headless-edge', '--mode', 'copy-matrix']);
  assert.equal(defaults.mode, COPY_MATRIX_MODE);
  assert.deepEqual(defaults.surfaces, listCopyMatrixSurfaceIds());
  assert.deepEqual(defaults.widths, [1280, 760]);
  assert.deepEqual(defaults.themes, ['classic', 'dark']);
  assert.deepEqual(defaults.checkWidths, [1280]);
  assert.deepEqual(defaults.checkThemes, THEME_IDS);
  assert.deepEqual(defaults.checkThemes, COPY_MATRIX_DEFAULT_CHECK_THEMES);
  assert.equal(defaults.baseHeight, 900);
  assert.equal(defaults.prefix, 'copy');
  assert.equal(defaults.outDir, null);
  assert.equal(defaults.allowHeadlessEdge, true);

  const tempOut = path.join(os.tmpdir(), 'arc-power-copy-matrix-options-test');
  const explicit = parseAndValidate([
    '--allow-headless-edge',
    '--mode', 'copy-matrix',
    '--surfaces', 'monitoring,arc-sleep',
    '--widths', '1280,760',
    '--themes', 'classic',
    '--check-themes', 'classic,light,yellow',
    '--check-widths', '1280',
    '--height', '820',
    '--prefix', 'matrix',
    '--out', tempOut,
  ]);
  assert.deepEqual(explicit.surfaces, ['monitoring', 'arc-sleep']);
  assert.deepEqual(explicit.themes, ['classic']);
  assert.deepEqual(explicit.checkThemes, ['classic', 'light', 'yellow']);
  assert.deepEqual(explicit.checkWidths, [1280]);
  assert.equal(explicit.baseHeight, 820);
  assert.equal(explicit.prefix, 'matrix');
  assert.equal(explicit.outDir, path.resolve(tempOut));

  const evidenceOut = path.join(defaultCopyMatrixEvidenceDir(), 'sample');
  const explicitEvidence = parseAndValidate(['--allow-headless-edge', '--mode', 'copy-matrix', '--out', evidenceOut]);
  assert.equal(explicitEvidence.outDir, path.resolve(evidenceOut));
});

test('copy-matrix option validation fails closed and keeps collapse-row mode intact', () => {
  const base = ['--allow-headless-edge', '--mode', 'copy-matrix'];
  assert.throws(() => parseAndValidate(['--mode', 'copy-matrix']), /allow-headless-edge/);
  assert.throws(() => parseAndValidate([...base, '--surfaces', 'monitoring,monitoring']), /Duplicate copy-matrix surface/);
  assert.throws(() => parseAndValidate([...base, '--surfaces', 'monitoring,nope']), /Unknown copy-matrix surface/);
  assert.throws(() => parseAndValidate([...base, '--widths', '0']), /Invalid viewport width/);
  assert.throws(() => parseAndValidate([...base, '--widths', '1280,1280']), /Duplicate viewport width/);
  assert.throws(() => parseAndValidate([...base, '--themes', 'neon']), /Unknown theme/);
  assert.throws(() => parseAndValidate([...base, '--themes', 'classic,classic']), /Duplicate theme/);
  assert.throws(() => parseAndValidate([...base, '--check-themes', 'neon']), /Unknown theme/);
  assert.throws(() => parseAndValidate([...base, '--check-widths', '1280,1280']), /Duplicate viewport width/);
  assert.throws(() => parseAndValidate([...base, '--height', '100']), /Invalid base viewport height/);
  assert.throws(() => parseAndValidate([...base, '--prefix', 'Bad Prefix']), /Invalid --prefix/);
  assert.throws(() => parseAndValidate([...base, '--state', 'expanded']), /not valid in copy-matrix mode/);
  assert.throws(() => parseAndValidate([...base, '--states', 'expanded']), /not valid in copy-matrix mode/);
  assert.throws(() => parseAndValidate([...base, '--collapse-method', 'toggle']), /not valid in copy-matrix mode/);
  assert.throws(() => parseAndValidate([...base, '--rows', '1']), /not valid in copy-matrix mode/);
  assert.throws(() => parseAndValidate([...base, '--out', path.join(REPO_ROOT, 'src')]), /Refusing --out/);
  assert.throws(() => parseAndValidate([...base, '--nope']), /Unknown option/);
  assert.throws(() => parseAndValidate(['--allow-headless-edge', '--mode', 'copy-matrix', '--height', 'abc']), /Invalid base viewport height/);

  // Existing collapse-row modes keep their defaults and reject copy-matrix-only flags.
  const baseline = parseAndValidate(['--allow-headless-edge']);
  assert.equal(baseline.mode, 'baseline');
  assert.deepEqual(baseline.widths, [1280]);
  assert.deepEqual(baseline.themes, ['classic']);
  assert.equal(baseline.rows.length, 11);
  assert.equal(baseline.outDir, defaultScreenshotsDir());
  assert.throws(() => parseAndValidate(['--allow-headless-edge', '--surfaces', 'monitoring']), /require --mode copy-matrix/);
  assert.throws(() => parseAndValidate(['--allow-headless-edge', '--check-themes', 'classic']), /require --mode copy-matrix/);
  assert.throws(() => parseAndValidate(['--allow-headless-edge', '--mode', 'baseline', '--state', 'collapsed']), /expanded states only/);
  const after = parseAndValidate(['--allow-headless-edge', '--mode', 'after', '--state', 'collapsed', '--collapse-method', 'toggle']);
  assert.equal(after.mode, 'after');
  assert.equal(after.prefix, 'after');
  assert.equal(validateOptions({ ...after, allowHeadlessEdge: true }).mode, 'after');
});

test('copy-matrix schedule captures 52 PNGs and checks all six themes at 1280 for every surface', () => {
  const options = parseAndValidate(['--allow-headless-edge', '--mode', 'copy-matrix']);
  const schedule = buildCopyMatrixSchedule(options);
  assert.equal(schedule.surfaces.length, COPY_MATRIX_SURFACES.length);
  assert.equal(schedule.surfaces.length, 13);
  assert.equal(schedule.combos.length, 8);
  assert.equal(schedule.matrixEntries.length, COPY_MATRIX_SURFACES.length * 8);
  assert.equal(schedule.matrixEntries.length, 104);
  assert.equal(schedule.expectedCaptureCount, COPY_MATRIX_SURFACES.length * 4);
  assert.equal(schedule.expectedCaptureCount, 52);
  assert.equal(schedule.checkMatrixEntryCount, COPY_MATRIX_SURFACES.length * 6);
  assert.equal(schedule.checkMatrixEntryCount, 78);

  const byKey = new Map(schedule.combos.map((combo) => [combo.theme + '::' + combo.width, combo]));
  assert.deepEqual(byKey.get('classic::1280'), { theme: 'classic', width: 1280, capture: true, inCheckMatrix: true });
  assert.deepEqual(byKey.get('classic::760'), { theme: 'classic', width: 760, capture: true, inCheckMatrix: false });
  assert.deepEqual(byKey.get('dark::1280'), { theme: 'dark', width: 1280, capture: true, inCheckMatrix: true });
  assert.deepEqual(byKey.get('dark::760'), { theme: 'dark', width: 760, capture: true, inCheckMatrix: false });
  for (const theme of ['midnight', 'light', 'red', 'yellow']) {
    assert.deepEqual(byKey.get(theme + '::1280'), { theme, width: 1280, capture: false, inCheckMatrix: true });
    assert.equal(byKey.has(theme + '::760'), false);
  }

  const captures = schedule.matrixEntries.filter((entry) => entry.capture);
  assert.equal(captures.length, 52);
  assert.equal(new Set(captures.map((entry) => entry.fileName)).size, 52);
  for (const theme of ['classic', 'dark']) {
    for (const width of [1280, 760]) {
      for (const surface of COPY_MATRIX_SURFACES) {
        const entry = schedule.matrixEntries.find((candidate) => candidate.surface === surface.id && candidate.theme === theme && candidate.width === width);
        assert.ok(entry);
        assert.equal(entry.capture, true);
        assert.equal(entry.fileName, 'copy-' + surface.slug + '-' + theme + '-' + width + '.png');
      }
    }
  }
  const checkAt1280 = schedule.matrixEntries.filter((entry) => entry.inCheckMatrix && entry.width === 1280);
  assert.equal(checkAt1280.length, 78);
  for (const theme of THEME_IDS) {
    for (const surface of COPY_MATRIX_SURFACES) {
      const entry = checkAt1280.find((candidate) => candidate.surface === surface.id && candidate.theme === theme);
      assert.ok(entry, 'missing 1280 check for ' + surface.id + ' ' + theme);
      assert.equal(entry.capture, theme === 'classic' || theme === 'dark');
    }
  }

  const subset = buildCopyMatrixSchedule({ ...options, surfaces: ['graphics'], widths: [1280], themes: ['classic'], checkWidths: [1280], checkThemes: ['light'] });
  assert.equal(subset.matrixEntries.length, 2);
  assert.equal(subset.expectedCaptureCount, 1);
  assert.equal(subset.matrixEntries.find((entry) => entry.theme === 'light').fileName, null);
});

test('copy capture filenames are stable and reject invalid coordinates', () => {
  assert.equal(copyMatrixCaptureFileName('monitoring', { theme: 'classic', width: 1280 }), 'copy-monitoring-classic-1280.png');
  assert.equal(copyMatrixCaptureFileName('arc-sleep', { theme: 'dark', width: 760, prefix: 'matrix' }), 'matrix-arc-sleep-dark-760.png');
  assert.equal(copyMatrixCaptureFileName(COPY_MATRIX_SURFACES[3], { theme: 'classic', width: 1280 }), 'copy-graphics-classic-1280.png');
  assert.throws(() => copyMatrixCaptureFileName('monitoring', { theme: 'neon', width: 1280 }), /Invalid capture theme/);
  assert.throws(() => copyMatrixCaptureFileName('monitoring', { theme: 'classic', width: 200 }), /Invalid capture width/);
  assert.throws(() => copyMatrixCaptureFileName('monitoring', { theme: 'classic', width: 1280, prefix: 'Bad Prefix' }), /Invalid capture prefix/);
  assert.throws(() => copyMatrixCaptureFileName('nope', { theme: 'classic', width: 1280 }), /Unknown copy-matrix surface/);
});

test('copy check snapshots interpret text-presence, overflow, and truncation failures', () => {
  const surface = {
    id: 'sample',
    selector: '#page',
    expectedTexts: [
      { name: 'title', text: 'Sample title' },
      { name: 'note', text: 'Sample note' },
    ],
  };
  const clean = {
    rootFound: true,
    viewport: { innerWidth: 1280, innerHeight: 900 },
    root: { selector: '#page', clientWidth: 1280, scrollWidth: 1280, rect: { left: 0, right: 1280, width: 1280, height: 800 } },
    textPresence: { expected: 2, matched: 2, missing: [] },
    overflow: [],
    truncation: [],
  };
  const cleanChecks = interpretSurfaceCheckSnapshot(surface, clean);
  assert.deepEqual(cleanChecks.map((check) => check.category), COPY_CHECK_CATEGORIES);
  assert.deepEqual(cleanChecks.map((check) => check.name), ['expected copy visible', 'no horizontal overflow', 'no clipped or truncated text']);
  assert.ok(cleanChecks.every((check) => check.ok));
  assert.equal(checksOk(cleanChecks), true);
  assert.deepEqual(failedCheckNames(cleanChecks), []);

  const missing = interpretSurfaceCheckSnapshot(surface, {
    ...clean,
    textPresence: { expected: 2, matched: 1, missing: [{ name: 'note', text: 'Sample note' }] },
  });
  assert.equal(missing[0].ok, false);
  assert.equal(missing[0].details.matched, 1);
  assert.deepEqual(missing[0].details.missing, [{ name: 'note', text: 'Sample note' }]);
  assert.equal(missing[1].ok, true);
  assert.deepEqual(failedCheckNames(missing), ['expected copy visible']);

  const overflow = interpretSurfaceCheckSnapshot(surface, {
    ...clean,
    overflow: [{ kind: 'element-outside-surface-bounds', tag: 'span', className: 'copy', text: 'Sample note' }],
  });
  assert.equal(overflow[1].ok, false);
  assert.equal(overflow[1].details.violations.length, 1);
  assert.equal(checksOk(overflow), false);

  const truncation = interpretSurfaceCheckSnapshot(surface, {
    ...clean,
    truncation: [{ kind: 'element-text-clipped', tag: 'p', className: 'page-subtitle', text: 'Sample note' }],
  });
  assert.equal(truncation[2].ok, false);
  assert.equal(truncation[2].details.violations[0].kind, 'element-text-clipped');

  const missingRoot = interpretSurfaceCheckSnapshot(surface, { rootFound: false });
  assert.ok(missingRoot.every((check) => check.ok === false));
  assert.ok(missingRoot.every((check) => /surface root not found/.test(check.details.reason)));

  const expression = buildSurfaceCheckExpression(surface);
  assert.match(expression, /#page/);
  assert.match(expression, /Sample title/);
  assert.match(expression, /textPresence/);
  assert.match(expression, /document\.documentElement\.scrollWidth/);
  assert.match(expression, /webkitLineClamp/);
});

test('copy-matrix report and manifest keep the fixture-software evidence label', () => {
  assert.equal(EVIDENCE_LABEL, EXPECTED_LABEL);
  const capture = {
    surface: 'monitoring',
    slug: 'monitoring',
    route: 'monitoring',
    page: 'Monitoring',
    label: 'Monitoring page',
    selector: '#page',
    theme: 'classic',
    width: 1280,
    mode: 'copy-matrix',
    dpr: 1,
    viewport: { width: 1280, height: 900, baseHeight: 900, deviceScaleFactor: 1 },
    clip: { x: 0, y: 0, width: 1280, height: 800, scale: 1 },
    fileName: 'copy-monitoring-classic-1280.png',
    path: 'C:/temp/copy-monitoring-classic-1280.png',
    bytes: 1234,
    sha256: 'a'.repeat(64),
    png: { width: 1280, height: 800 },
    checks: [],
    fixtureMode: 'preview fixture backend',
    evidenceLabel: EVIDENCE_LABEL,
    edge: { product: 'HeadlessEdg', userAgent: 'Chrome', edgeVersion: '1', chromiumVersion: '1' },
    timestamp: '2026-12-30T00:00:00.000Z',
    fixtureChannels: ['health'],
  };
  const report = {
    harness: 'renderer-preview',
    version: 2,
    mode: COPY_MATRIX_MODE,
    evidenceLabel: EVIDENCE_LABEL,
    startedAt: '2026-12-30T00:00:00.000Z',
    completedAt: '2026-12-30T00:00:01.000Z',
    edge: { product: 'HeadlessEdg', userAgent: 'Chrome', launchArgs: ['--headless'] },
    viewport: { captureWidths: [1280, 760], captureThemes: ['classic', 'dark'], checkWidths: [1280], checkThemes: THEME_IDS },
    fixture: { mode: 'preview fixture backend' },
    surfaces: [{ id: 'monitoring' }],
    matrix: [],
    captures: [capture],
    failures: [],
    totals: { captures: 1 },
    diagnostics: { unknownChannels: [] },
    isolation: { tempRootCleaned: true },
    staged: { appJsBytes: 1 },
    output: { dir: 'C:/temp', manifestFile: 'manifest.json', reportFile: 'report.json' },
  };
  const manifest = buildCopyMatrixManifest(report);
  assert.equal(manifest.mode, COPY_MATRIX_MODE);
  assert.equal(manifest.evidenceLabel, EXPECTED_LABEL);
  assert.equal(manifest.captures.length, 1);
  assert.equal(manifest.captures[0].evidenceLabel, EXPECTED_LABEL);
  assert.deepEqual(manifest.captures[0].png, { width: 1280, height: 800 });
  assert.equal(manifest.captures[0].sha256, 'a'.repeat(64));
  assert.equal(manifest.output.reportFile, 'report.json');
  assert.throws(() => buildCopyMatrixManifest({ mode: 'after' }), /requires a copy-matrix report/);
});
