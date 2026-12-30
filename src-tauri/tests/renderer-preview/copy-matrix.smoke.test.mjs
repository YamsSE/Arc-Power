import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { parseAndValidate } from './options.mjs';
import { runCopyMatrix, sha256Hex } from './copy-matrix.mjs';
import { COPY_CHECK_CATEGORIES } from './copy-matrix-checks.mjs';
import { COPY_MATRIX_SURFACES } from './copy-matrix-manifest.mjs';
import { EVIDENCE_LABEL } from './constants.mjs';

const enabled = process.env.ARC_PREVIEW_ENABLE_EDGE_CAPTURE === '1';

test('opt-in headless Edge copy-matrix smoke (extended route surfaces, 52 captures, 104 checked combinations)', { skip: enabled ? false : 'set ARC_PREVIEW_ENABLE_EDGE_CAPTURE=1 to launch headless Edge', timeout: 360000 }, async () => {
  const outDir = await fs.mkdtemp(path.join(os.tmpdir(), 'arc-power-copy-matrix-smoke-out-'));
  try {
    const options = parseAndValidate([
      '--allow-headless-edge',
      '--mode', 'copy-matrix',
      '--out', outDir,
    ]);
    const report = await runCopyMatrix(options);
    assert.equal(report.mode, 'copy-matrix');
    assert.equal(report.evidenceLabel, EVIDENCE_LABEL);
    const surfaceIds = COPY_MATRIX_SURFACES.map((surface) => surface.id);
    assert.equal(surfaceIds.length, 13);
    assert.equal(report.surfaces.length, surfaceIds.length);
    assert.deepEqual(report.surfaces.map((surface) => surface.id), surfaceIds);
    assert.equal(report.captures.length, surfaceIds.length * 4);
    assert.equal(report.matrix.length, surfaceIds.length * 8);
    assert.equal(report.failures.length, 0, JSON.stringify(report.failures, null, 2));
    assert.equal(report.totals.checksFailed, 0, JSON.stringify(report.failures, null, 2));
    assert.equal(report.edge.launchArgs.includes('--headless'), true);
    assert.equal(report.edge.launchArgs.includes('--disable-gpu'), true);
    assert.ok(report.edge.launchArgs.includes('--remote-debugging-port=0'));
    assert.ok(!report.edge.launchArgs.some((arg) => /^--user-data-dir=(?!<unique-temp-profile>)/.test(arg)));
    assert.equal(report.isolation.tempRootCleaned, true);
    assert.deepEqual(report.diagnostics.unknownChannels, []);
    assert.deepEqual(report.diagnostics.pageExceptions, []);
    assert.deepEqual(report.diagnostics.consoleErrors, []);
    assert.deepEqual(report.diagnostics.logErrors, []);

    for (const entry of report.matrix) {
      assert.equal(entry.ok, true, JSON.stringify({ surface: entry.surface, theme: entry.theme, width: entry.width, checks: entry.checks }, null, 2));
      assert.deepEqual(entry.checks.map((check) => check.category), COPY_CHECK_CATEGORIES);
      assert.ok(entry.checks.every((check) => check.ok));
    }
    for (const capture of report.captures) {
      assert.equal(capture.evidenceLabel, EVIDENCE_LABEL);
      assert.ok(capture.png.width > 200 && capture.png.height > 100);
      assert.equal(capture.dpr, 1);
      const buffer = await fs.readFile(path.join(outDir, capture.fileName));
      assert.equal(capture.sha256, sha256Hex(buffer));
      assert.equal(buffer.readUInt32BE(16), capture.png.width);
      assert.equal(buffer.readUInt32BE(20), capture.png.height);
      assert.equal(capture.fileName, 'copy-' + capture.slug + '-' + capture.theme + '-' + capture.width + '.png');
    }
    for (const theme of ['classic', 'dark']) {
      for (const width of [1280, 760]) {
        for (const surface of surfaceIds) {
          const capture = report.captures.find((entry) => entry.surface === surface && entry.theme === theme && entry.width === width);
          assert.ok(capture, 'missing capture ' + surface + ' ' + theme + ' ' + width);
        }
      }
    }
    for (const theme of ['classic', 'dark', 'midnight', 'light', 'red', 'yellow']) {
      for (const surface of surfaceIds) {
        const entry = report.matrix.find((candidate) => candidate.surface === surface && candidate.theme === theme && candidate.width === 1280);
        assert.ok(entry, 'missing 1280 checks ' + surface + ' ' + theme);
        assert.equal(entry.inCheckMatrix, true);
        assert.ok(entry.checks.every((check) => check.ok));
      }
    }

    const manifest = JSON.parse(await fs.readFile(path.join(outDir, 'manifest.json'), 'utf8'));
    const writtenReport = JSON.parse(await fs.readFile(path.join(outDir, 'report.json'), 'utf8'));
    assert.equal(manifest.evidenceLabel, EVIDENCE_LABEL);
    assert.equal(writtenReport.evidenceLabel, EVIDENCE_LABEL);
    assert.equal(manifest.captures.length, surfaceIds.length * 4);
    assert.equal(writtenReport.matrix.length, surfaceIds.length * 8);
    assert.equal(manifest.captures[0].evidenceLabel, EVIDENCE_LABEL);
    assert.equal(manifest.captures[0].png.width, report.captures[0].png.width);
    assert.equal(manifest.captures[0].sha256, report.captures[0].sha256);
  } finally {
    await fs.rm(outDir, { recursive: true, force: true });
  }
});
