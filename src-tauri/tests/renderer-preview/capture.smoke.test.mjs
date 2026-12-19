import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { parseAndValidate } from './options.mjs';
import { runCapture, sha256Hex, parsePngDimensions } from './capture-lib.mjs';

const enabled = process.env.ARC_PREVIEW_ENABLE_EDGE_CAPTURE === '1';

test('opt-in headless Edge capture smoke (expanded + collapsed via real toggle, temp output)', { skip: enabled ? false : 'set ARC_PREVIEW_ENABLE_EDGE_CAPTURE=1 to launch headless Edge', timeout: 180000 }, async () => {
  const outDir = await fs.mkdtemp(path.join(os.tmpdir(), 'arc-power-preview-smoke-out-'));
  try {
    const options = parseAndValidate([
      '--allow-headless-edge',
      '--mode', 'after',
      '--states', 'expanded,collapsed',
      '--collapse-method', 'toggle',
      '--widths', '1280',
      '--themes', 'classic',
      '--rows', '1',
      '--out', outDir,
    ]);
    const report = await runCapture(options);
    assert.equal(report.captures.length, 2);
    assert.equal(report.notFeasible.length, 0);
    assert.equal(report.failures.length, 0);
    assert.ok(report.edge.product);
    assert.ok(report.edge.userAgent);
    assert.match(report.edge.userAgent, /Edg\/|Chrome\//);
    assert.ok(report.edge.launchArgs.includes('--headless'));
    assert.ok(report.edge.launchArgs.includes('--disable-gpu'));
    assert.ok(report.edge.launchArgs.some((arg) => arg === '--remote-debugging-port=0'));
    assert.ok(!report.edge.launchArgs.some((arg) => /^--user-data-dir=(?!<unique-temp-profile>)/.test(arg)));
    assert.equal(report.isolation.tempRootCleaned, true);

    const expanded = report.captures.find((capture) => capture.state === 'expanded');
    const collapsed = report.captures.find((capture) => capture.state === 'collapsed');
    assert.ok(expanded && collapsed);
    assert.equal(expanded.fileName, 'after-01-monitoring-stability-expanded-classic-1280.png');
    assert.equal(collapsed.fileName, 'after-01-monitoring-stability-collapsed-classic-1280.png');
    assert.equal(expanded.targetKind, 'collapse-control');
    assert.equal(expanded.dpr, 1);
    assert.equal(expanded.evidenceLabel, 'renderer preview (fixture backend, software raster) — not native-host proof');
    assert.equal(expanded.interaction.method, 'toggle');
    assert.equal(expanded.interaction.clicked, true);
    assert.ok(expanded.interaction.steps.includes('collapsed') && expanded.interaction.steps.includes('expanded'));
    assert.equal(expanded.interaction.finalStorageValue, 'false');
    assert.ok(expanded.interaction.persistence.some((entry) => entry.after === 'collapsed' && entry.value === 'true'));
    assert.ok(expanded.interaction.persistence.some((entry) => entry.after === 'expanded' && entry.value === 'false'));
    assert.equal(collapsed.interaction.method, 'toggle');
    assert.equal(collapsed.interaction.finalStorageValue, 'true');
    assert.equal(collapsed.reExpand.passed, true);
    assert.equal(collapsed.reExpand.storageValue, 'false');
    assert.equal(collapsed.reExpand.primaryControlsVisible, true);
    assert.ok(collapsed.checks.some((check) => check.name === 're-expand controls usable and persistence confirmed'));
    assert.ok(collapsed.checks.some((check) => check.name === 'toggle collapsed state, Expand label, right chevron'));
    assert.ok(collapsed.checks.some((check) => check.name === 'collapse body hidden (hidden + is-hidden + zero height/no rects)'));

    for (const capture of [expanded, collapsed]) {
      const filePath = path.join(outDir, capture.fileName);
      const buffer = await fs.readFile(filePath);
      assert.equal(capture.sha256, sha256Hex(buffer));
      assert.deepEqual(parsePngDimensions(buffer), capture.png);
      assert.ok(capture.png.width > 200 && capture.png.height > 32);
      assert.ok(capture.checks.every((check) => check.ok));
    }
    assert.deepEqual(report.diagnostics.unknownChannels, []);
    assert.deepEqual(report.diagnostics.pageExceptions, []);
    assert.deepEqual(report.diagnostics.consoleErrors, []);
  } finally {
    await fs.rm(outDir, { recursive: true, force: true });
  }
});
