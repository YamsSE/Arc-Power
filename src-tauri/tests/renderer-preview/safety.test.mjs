import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs/promises';
import fsSync from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { REPO_ROOT, loadPreviewDataset } from './dataset.mjs';
import { parseAndValidate, validateOptions, defaultScreenshotsDir } from './options.mjs';
import { buildEdgeLaunchArgs, launchHeadlessEdge, locateEdge, parseDevToolsActivePort, validateCdpWebSocketUrl } from './edge.mjs';
import { startPreviewServer } from './server.mjs';
import { stagePreview, verifyStagedPreview } from './stage.mjs';

test('option validation accepts baseline-expanded defaults and rejects unsafe/invalid combinations', () => {
  const defaults = parseAndValidate(['--allow-headless-edge']);
  assert.equal(defaults.mode, 'baseline');
  assert.equal(defaults.state, 'expanded');
  assert.deepEqual(defaults.states, ['expanded']);
  assert.equal(defaults.prefix, 'before');
  assert.deepEqual(defaults.widths, [1280]);
  assert.deepEqual(defaults.themes, ['classic']);
  assert.equal(defaults.rows.length, 11);
  assert.equal(defaults.outDir, defaultScreenshotsDir());

  const explicit = parseAndValidate(['--allow-headless-edge', '--widths', '1280,760', '--themes', 'classic', '--rows', '1,10,11']);
  assert.deepEqual(explicit.widths, [1280, 760]);
  assert.deepEqual(explicit.rows, [1, 10, 11]);

  assert.throws(() => parseAndValidate(['--widths', '1280']), /allow-headless-edge/);
  assert.throws(() => parseAndValidate(['--allow-headless-edge', '--mode', 'baseline', '--state', 'collapsed']), /expanded states only/);
  assert.throws(() => parseAndValidate(['--allow-headless-edge', '--mode', 'baseline', '--states', 'expanded,collapsed']), /expanded states only/);
  assert.throws(() => parseAndValidate(['--allow-headless-edge', '--mode', 'after', '--states', 'expanded,expanded']), /Duplicate state/);
  assert.throws(() => parseAndValidate(['--allow-headless-edge', '--mode', 'after', '--states', 'expanded,gone']), /Invalid --state/);
  assert.throws(() => parseAndValidate(['--allow-headless-edge', '--widths', '0']), /Invalid viewport width/);
  assert.throws(() => parseAndValidate(['--allow-headless-edge', '--widths', '1280,1280']), /Duplicate viewport width/);
  assert.throws(() => parseAndValidate(['--allow-headless-edge', '--themes', 'neon']), /Unknown theme/);
  assert.throws(() => parseAndValidate(['--allow-headless-edge', '--rows', '12']), /Invalid target row/);
  assert.throws(() => parseAndValidate(['--allow-headless-edge', '--out', path.join(REPO_ROOT, 'src')]), /Refusing --out/);
  assert.throws(() => parseAndValidate(['--allow-headless-edge', '--nope']), /Unknown option/);

  const after = parseAndValidate(['--allow-headless-edge', '--mode', 'after', '--state', 'collapsed', '--collapse-method', 'toggle', '--themes', 'light', '--widths', '760']);
  assert.equal(after.mode, 'after');
  assert.equal(after.state, 'collapsed');
  assert.deepEqual(after.states, ['collapsed']);
  assert.equal(after.prefix, 'after');
  assert.equal(after.collapseMethod, 'toggle');

  const multi = parseAndValidate(['--allow-headless-edge', '--mode', 'after', '--states', 'expanded,collapsed', '--widths', '1280,760', '--themes', 'classic,dark']);
  assert.deepEqual(multi.states, ['expanded', 'collapsed']);
  assert.deepEqual(multi.widths, [1280, 760]);
  assert.deepEqual(multi.themes, ['classic', 'dark']);
});

test('Edge launch args are headless, software-raster, temp-profile, ephemeral-port only', () => {
  const profileDir = path.join(os.tmpdir(), 'arc-power-preview-unit-profile');
  const args = buildEdgeLaunchArgs({ profileDir, windowSize: { width: 1280, height: 900 } });
  assert.ok(args.includes('--headless'));
  assert.ok(args.includes('--disable-gpu'));
  assert.ok(args.includes(`--user-data-dir=${profileDir}`));
  assert.ok(args.includes('--remote-debugging-port=0'));
  assert.ok(args.includes('--disable-backgrounding-occluded-windows'));
  assert.ok(args.includes('--disable-renderer-backgrounding'));
  assert.ok(args.includes('--disable-background-timer-throttling'));
  assert.equal(args.filter((arg) => arg.startsWith('--remote-debugging-port=')).length, 1);
  assert.ok(!args.some((arg) => /^--remote-debugging-port=(?!0$)/.test(arg)));
  assert.ok(!args.some((arg) => /arc-power-tauri|webview/i.test(arg)));
  assert.throws(() => buildEdgeLaunchArgs({ profileDir: 'relative-profile' }), /absolute temporary profileDir/);
  assert.throws(() => buildEdgeLaunchArgs({ profileDir, initialUrl: 'https://example.com' }), /Unsupported initial URL/);
  assert.throws(() => launchHeadlessEdge({
    edgePath: path.join(os.tmpdir(), 'arc-power-tauri.exe'),
    profileDir,
    windowSize: { width: 1280, height: 900 },
  }), /Refusing to launch non-Edge/);
});

test('Edge location picks the newest versioned msedge.exe under static roots', () => {
  const root = 'C:\\Fake\\Microsoft\\EdgeCore';
  const v158 = path.join(root, '158.0.4370.61');
  const v159 = path.join(root, '159.0.4402.55');
  const existing = new Set([root, path.join(v158, 'msedge.exe'), path.join(v159, 'msedge.exe')]);
  const dirs = [
    { name: '158.0.4370.61', isDirectory: () => true },
    { name: '159.0.4402.55', isDirectory: () => true },
    { name: 'not-a-dir', isDirectory: () => false },
  ];
  const found = locateEdge({
    roots: [root],
    existsSync: (candidate) => existing.has(candidate),
    readdirSync: () => dirs,
  });
  assert.equal(found.exe, path.join(v159, 'msedge.exe'));
  assert.equal(found.version, '159.0.4402.55');
  assert.throws(() => locateEdge({ roots: ['C:\\Missing'], existsSync: () => false, readdirSync: () => [] }), /not found/);
});

test('DevToolsActivePort parsing and CDP URL validation stay loopback and port-scoped', () => {
  assert.deepEqual(parseDevToolsActivePort('54321\n/devtools/browser/abc\n'), { port: 54321, browserPath: '/devtools/browser/abc' });
  assert.throws(() => parseDevToolsActivePort('not-a-port\n/devtools/browser/abc'), /invalid port/);
  assert.throws(() => parseDevToolsActivePort('54321'), /incomplete/);
  assert.equal(validateCdpWebSocketUrl('ws://127.0.0.1:54321/devtools/page/x', 54321), 'ws://127.0.0.1:54321/devtools/page/x');
  assert.equal(validateCdpWebSocketUrl('ws://localhost:54321/devtools/page/x', 54321), 'ws://127.0.0.1:54321/devtools/page/x');
  assert.throws(() => validateCdpWebSocketUrl('ws://example.com:54321/devtools/page/x', 54321), /loopback/);
  assert.throws(() => validateCdpWebSocketUrl('ws://127.0.0.1:54322/devtools/page/x', 54321), /port mismatch/);
  assert.throws(() => validateCdpWebSocketUrl('http://127.0.0.1:54321/devtools/page/x', 54321), /must use ws/);
});

test('loopback preview server serves only the staged directory over an ephemeral port', async () => {
  const tempRoot = await fs.mkdtemp(path.join(os.tmpdir(), 'arc-power-preview-server-test-'));
  const stageDir = path.join(tempRoot, 'stage');
  await fs.mkdir(path.join(stageDir, 'renderer'), { recursive: true });
  await fs.writeFile(path.join(stageDir, 'renderer', 'index.html'), '<!doctype html><title>ok</title>');
  await fs.writeFile(path.join(tempRoot, 'outside-secret.txt'), 'TOP-SECRET');
  let server = null;
  try {
    server = await startPreviewServer(stageDir);
    assert.ok(server.port > 0 && server.port < 65536);
    assert.equal(server.host, '127.0.0.1');
    assert.match(server.baseUrl, /^http:\/\/127\.0\.0\.1:\d+$/);
    const ok = await fetch(`${server.baseUrl}/renderer/index.html`);
    assert.equal(ok.status, 200);
    assert.match(await ok.text(), /<title>ok<\/title>/);
    const traversal = await fetch(`${server.baseUrl}/%2e%2e/outside-secret.txt`);
    assert.ok([403, 404].includes(traversal.status), `unexpected traversal status ${traversal.status}`);
    assert.ok(!(await traversal.text()).includes('TOP-SECRET'));
    const post = await fetch(`${server.baseUrl}/renderer/index.html`, { method: 'POST' });
    assert.equal(post.status, 405);
    const missing = await fetch(`${server.baseUrl}/missing.js`);
    assert.equal(missing.status, 404);
  } finally {
    if (server) await server.close();
    await fs.rm(tempRoot, { recursive: true, force: true });
  }
});

test('staged preview preserves CSP, external same-origin scripts, and real preload/app bundle', async () => {
  const tempRoot = await fs.mkdtemp(path.join(os.tmpdir(), 'arc-power-preview-stage-test-'));
  const stageDir = path.join(tempRoot, 'stage');
  try {
    const dataset = loadPreviewDataset();
    const staged = await stagePreview({ stageDir, dataset });
    assert.ok(staged.appJsBytes > 50000);
    const verification = await verifyStagedPreview(stageDir);
    assert.match(verification.csp, /default-src 'self'/);
    assert.match(verification.csp, /script-src 'self'/);
    assert.ok(verification.scriptSrcs.includes('./theme-bootstrap.js'));
    assert.ok(verification.scriptSrcs.includes('./out/app.js'));
    const html = await fs.readFile(path.join(stageDir, 'renderer', 'index.html'), 'utf8');
    assert.ok(!/<script(?![^>]*\bsrc=)[^>]*>/i.test(html), 'index.html must not contain inline scripts');
    assert.ok(fsSync.existsSync(path.join(stageDir, 'assets', 'ArcPowerIcon.png')));
    assert.ok(fsSync.existsSync(path.join(stageDir, 'renderer', 'assets', 'game-cover-fallback.png')));
    assert.ok(fsSync.existsSync(path.join(stageDir, 'renderer', 'styles.css')));
    const bundle = await fs.readFile(path.join(stageDir, 'renderer', 'out', 'app.js'), 'utf8');
    assert.ok(bundle.includes('arcPower'));
    assert.ok(bundle.includes('stability-lab-panel'));
    assert.ok(bundle.includes('postprocess-suite-card'));
    assert.ok(!bundle.includes('node:fs'));
  } finally {
    await fs.rm(tempRoot, { recursive: true, force: true });
  }
});

test('harness source code stays free of native-host, fixed-port, and user-profile references', async () => {
  const harnessDir = path.dirname(fileURLToPath(import.meta.url));
  const files = (await fs.readdir(harnessDir)).filter((name) => name.endsWith('.mjs') && !name.endsWith('.test.mjs'));
  assert.ok(files.length >= 10);
  for (const name of files) {
    const raw = await fs.readFile(path.join(harnessDir, name), 'utf8');
    const code = raw.split(/\r?\n/).filter((line) => !line.trim().startsWith('//') && !line.trim().startsWith('*') && !/from '\.\.\/webview2\/cdp\.mjs'/.test(line)).join('\n');
    assert.ok(!/arc-power-tauri/i.test(code), `${name} references arc-power-tauri`);
    assert.ok(!/webview2/i.test(code), `${name} references WebView2`);
    assert.ok(!/ArcPowerTauriCache|%APPDATA%|\\AppData\\/i.test(code), `${name} references user app data`);
    assert.ok(!/9222|9347/.test(code), `${name} contains a fixed CDP port`);
    assert.ok(!/--remote-debugging-port=(?!0\b)/.test(code), `${name} contains a non-ephemeral remote-debugging-port`);
    assert.ok(!/https:\/\//.test(code), `${name} references an external https URL`);
  }
});
