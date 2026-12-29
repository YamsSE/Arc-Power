// Isolated Auto Tune Result capture: no app, preload, native host or GPU.
import fs from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import crypto from 'node:crypto';
import { fileURLToPath } from 'node:url';
import { build, stop as stopEsbuild } from 'esbuild';
import { CdpClient } from '../webview2/cdp.mjs';
import { startPreviewServer } from './server.mjs';
import { locateEdge, launchHeadlessEdge, stopEdgeProcess, waitForDevToolsActivePort, waitForCdpPageTarget } from './edge.mjs';
import { EVIDENCE_LABEL } from './result-preview-fixture.mjs';

const here = path.dirname(fileURLToPath(import.meta.url));
const root = path.resolve(here, '../../..');
const output = path.join(root, 'docs/agent-reference/auto-tune-result-preview-review-2');
if (!process.argv.includes('--allow-headless-edge')) throw new Error('Explicit --allow-headless-edge is required');
const temp = await fs.mkdtemp(path.join(os.tmpdir(), 'arc-result-preview-'));
const stage = path.join(temp, 'stage');
const profile = path.join(temp, 'edge-profile');
let server, child, cdp;
const captures = [];
let completed = false;
try {
  // Refuse to overwrite any existing evidence directory.
  await fs.mkdir(output);
  await fs.mkdir(stage); await fs.mkdir(profile);
  await fs.copyFile(path.join(root, 'src/renderer/styles.css'), path.join(stage, 'styles.css'));
  await fs.writeFile(path.join(stage, 'index.html'), `<!doctype html><html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><meta http-equiv="Content-Security-Policy" content="default-src 'self'; script-src 'self'; style-src 'self';"><link rel="stylesheet" href="/styles.css"><title>Result fixture preview</title></head><body><main id="preview-root" class="auto-oc-modal-overlay"></main><script src="/result.js"></script></body></html>`);
  await build({ entryPoints: [path.join(here, 'result-preview-entry.mjs')], outfile: path.join(stage, 'result.js'),
    bundle: true, platform: 'browser', format: 'iife', target: 'chrome109', logLevel: 'silent' });
  await stopEsbuild();
  server = await startPreviewServer(stage);
  const edge = locateEdge();
  const launch = launchHeadlessEdge({ edgePath: edge.exe, profileDir: profile, windowSize: { width: 900, height: 720 } });
  child = launch.child;
  const port = await waitForDevToolsActivePort(profile, { child });
  const page = await waitForCdpPageTarget(port.port);
  cdp = await CdpClient.connect(page.webSocketDebuggerUrl);
  const errors = [];
  cdp.on('Runtime.exceptionThrown', e => errors.push(e.exceptionDetails?.text ?? 'exception'));
  await cdp.send('Page.enable'); await cdp.send('Runtime.enable');
  await cdp.send('Page.navigate', { url: server.baseUrl + '/index.html' });
  await cdp.waitFor('typeof window.__resultPreviewSetState === "function"');
  for (const [name, state, width, height, focus] of [
    ['undervolt-normal-900.png', 'normal', 900, 720, true],
    ['recovery-unverified-900.png', 'recovery', 900, 720, false],
    ['undervolt-narrow-360.png', 'normal', 360, 800, false],
    ['busy-900.png', 'busy', 900, 720, false],
  ]) {
    await cdp.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile: false });
    await cdp.evaluate(`window.__resultPreviewSetState(${JSON.stringify(state)}); document.activeElement?.blur(); true`);
    if (focus) {
      await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Tab', code: 'Tab', windowsVirtualKeyCode: 9 });
      await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Tab', code: 'Tab', windowsVirtualKeyCode: 9 });
    }
    await cdp.evaluate('new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(() => resolve(true))))');
    const proof = await cdp.evaluate(`(() => { const p = document.querySelector('.auto-oc-flyin'); const t = document.querySelector('.auto-oc-flyin-table'); const l = document.querySelector('.auto-oc-flyin-leave-recovery'); const e = document.querySelector('.auto-oc-flyin-error'); const r=p.getBoundingClientRect(); return { title: p.querySelector('h2').textContent, table: t.tagName, panelWidth: r.width, scrollWidth: p.scrollWidth, clientWidth: p.clientWidth, leaveVisible: !l.hidden, error: e.hidden ? null : e.textContent, busy: p.getAttribute('aria-busy'), focus: document.activeElement?.className, focusVisible: document.activeElement?.matches(':focus-visible') ?? false, outlineWidth: getComputedStyle(document.activeElement).outlineWidth, outlineColor: getComputedStyle(document.activeElement).outlineColor, panelBackground: getComputedStyle(p).backgroundColor, warning: document.querySelector('.auto-oc-flyin-footnote').textContent, denied: window.__resultPreviewDiagnostics().deniedInvocations }; })()`);
    if (proof.table !== 'TABLE' || proof.denied !== 0 || proof.scrollWidth > proof.clientWidth || !proof.leaveVisible) throw new Error('Result preview assertion failed: ' + JSON.stringify(proof));
    if (proof.warning !== 'Safer step not re-tested') throw new Error('Safer-step warning is not present exactly once');
    if (focus && (!proof.focusVisible || !String(proof.focus).includes('auto-oc-flyin-apply-exact') || parseFloat(proof.outlineWidth) < 3)) {
      throw new Error('Keyboard focus-visible proof failed: ' + JSON.stringify(proof));
    }
    if (state === 'recovery' && !/unverified/i.test(proof.error ?? '')) throw new Error('Recovery is not labelled unverified');
    if (state === 'busy' && proof.busy !== 'true') throw new Error('Busy state not exposed');
    const response = await cdp.send('Page.captureScreenshot', { format: 'png', fromSurface: true, captureBeyondViewport: false });
    const data = Buffer.from(response.data, 'base64');
    const dimensions = { width: data.readUInt32BE(16), height: data.readUInt32BE(20) };
    if (dimensions.width !== width || dimensions.height !== height) throw new Error('Screenshot dimensions differ from viewport');
    await fs.writeFile(path.join(output, name), data, { flag: 'wx' });
    captures.push({ label: EVIDENCE_LABEL, file: name, state, width, height, sha256: crypto.createHash('sha256').update(data).digest('hex'), proof });
  }
  if (errors.length) throw new Error('Renderer exceptions: ' + JSON.stringify(errors));
  await fs.writeFile(path.join(output, 'manifest.json'), JSON.stringify({ label: EVIDENCE_LABEL,
    method: 'Production createApplyFlyin and styles.css, isolated fixture without preload/native bridge; headless Edge --disable-gpu; ephemeral loopback and CDP; temporary profile.',
    edgeVersion: edge.version, captures }, null, 2) + '\n', { flag: 'wx' });
  completed = true;
} finally {
  cdp?.close();
  if (child) await stopEdgeProcess(child);
  if (server) await server.close();
  await stopEsbuild();
  await fs.rm(temp, { recursive: true, force: true });
}
if (completed) console.log(JSON.stringify({ label: EVIDENCE_LABEL, output, captures }, null, 2));
