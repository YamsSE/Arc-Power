// Headless-Edge renderer-preview capture driver. Launches only the installed
// Microsoft Edge msedge.exe with --headless --disable-gpu, a unique temp
// --user-data-dir, an ephemeral loopback HTTP server, and an ephemeral CDP
// port read from DevToolsActivePort. Never starts, connects to, or inspects
// arc-power-tauri.exe, the native mock host, WebView2, or any user profile.

import crypto from 'node:crypto';
import fs from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { CdpClient } from '../webview2/cdp.mjs';
import { HARNESS_DIR, REPO_ROOT, loadPreviewDataset } from './dataset.mjs';
import { EVIDENCE_LABEL } from './constants.mjs';
import {
  TARGET_ROWS,
  captureFileName,
  cardReadyExpression,
  checksForRow,
  collapseBodyId,
  collapseStorageKey,
  collapseToggleSelector,
  effectiveCollapseId,
  locatorForState,
  locatorSource,
  localStorageSeedScript,
  rootSourceForState,
  waitForRowExpression,
} from './scenarios.mjs';
import { stagePreview } from './stage.mjs';
import { startPreviewServer } from './server.mjs';
import {
  getCdpBrowserInfo,
  launchHeadlessEdge,
  locateEdge,
  stopEdgeProcess,
  waitForCdpPageTarget,
  waitForDevToolsActivePort,
} from './edge.mjs';

export class FatalCaptureError extends Error {}
export class CaptureAttemptError extends Error {}
export class NotFeasibleError extends CaptureAttemptError {}
export class CollapseUnavailableError extends CaptureAttemptError {}

function sleep(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

export function parsePngDimensions(buffer) {
  const signature = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
  if (!Buffer.isBuffer(buffer) || buffer.length < 24 || !buffer.subarray(0, 8).equals(signature)) {
    throw new Error('Capture output is not a PNG');
  }
  return { width: buffer.readUInt32BE(16), height: buffer.readUInt32BE(20) };
}

export function sha256Hex(buffer) {
  return crypto.createHash('sha256').update(buffer).digest('hex');
}

function metricsExpression(row, state) {
  const locator = locatorForState(row, state);
  return '(() => {' +
    ' const page = document.getElementById("page");' +
    ' if (page) page.scrollTop = 0;' +
    ' window.scrollTo(0, 0);' +
    ' const locate = ' + locatorSource(locator) + ';' +
    ' const elements = locate();' +
    ' if (!elements || elements.length === 0) return { ok: false, reason: "target locator not found" };' +
    ' const rects = elements.map((el) => { const r = el.getBoundingClientRect(); return { left: r.left, top: r.top, right: r.right, bottom: r.bottom, width: r.width, height: r.height }; });' +
    ' const left = Math.min(...rects.map((r) => r.left));' +
    ' const top = Math.min(...rects.map((r) => r.top));' +
    ' const right = Math.max(...rects.map((r) => r.right));' +
    ' const bottom = Math.max(...rects.map((r) => r.bottom));' +
    ' const pageRect = page && page.getBoundingClientRect ? page.getBoundingClientRect() : null;' +
    ' const neededHeight = Math.ceil((pageRect ? pageRect.top : 0) + (page ? page.scrollHeight : document.documentElement.scrollHeight) + 32);' +
    ' return {' +
    ' ok: true,' +
    ' rect: { left, top, right, bottom, width: right - left, height: bottom - top },' +
    ' innerWidth, innerHeight, neededHeight, elementCount: elements.length,' +
    ' scrollX: window.scrollX, scrollY: window.scrollY' +
    ' };' +
    ' })()';
}

function collapseStateExpression(row) {
  const bodyId = collapseBodyId(row);
  const toggleSelector = collapseToggleSelector(row);
  const key = collapseStorageKey(row);
  const rootExpr = rootSourceForState(row, 'expanded');
  return '(() => {' +
    ' const root = ' + rootExpr + ';' +
    ' if (!root) return { ok: false, reason: "root-not-found" };' +
    ' const toggle = root.querySelector(' + JSON.stringify(toggleSelector) + ');' +
    ' const body = document.getElementById(' + JSON.stringify(bodyId) + ');' +
    ' const key = ' + JSON.stringify(key) + ';' +
    ' const chevron = toggle && toggle.querySelector(".collapsible-section-chevron");' +
    ' return {' +
    ' ok: !!(toggle && body), rootPresent: true, togglePresent: !!toggle, bodyPresent: !!body,' +
    ' expanded: toggle ? toggle.getAttribute("aria-expanded") === "true" : false,' +
    ' ariaExpanded: toggle ? toggle.getAttribute("aria-expanded") : null,' +
    ' ariaLabel: toggle ? (toggle.getAttribute("aria-label") || null) : null,' +
    ' chevron: chevron ? chevron.textContent.trim() : null,' +
    ' hidden: body ? body.hidden === true : null,' +
    ' isHidden: body ? body.classList.contains("is-hidden") : null,' +
    ' bodyRects: body ? body.getClientRects().length : -1,' +
    ' bodyHeight: body ? body.getBoundingClientRect().height : -1,' +
    ' storageKey: key,' +
    ' storageValue: key ? localStorage.getItem(key) : null' +
    ' };' +
    ' })()';
}

function clickToggleExpression(row) {
  const toggleSelector = collapseToggleSelector(row);
  const rootExpr = rootSourceForState(row, 'expanded');
  return '(() => {' +
    ' const root = ' + rootExpr + ';' +
    ' const toggle = root ? root.querySelector(' + JSON.stringify(toggleSelector) + ') : null;' +
    ' if (!toggle) return false;' +
    ' toggle.click();' +
    ' return true;' +
    ' })()';
}

function checksEvaluationExpression(row, state, rect, checkExpr) {
  const bodyId = collapseBodyId(row);
  const toggleSelector = collapseToggleSelector(row);
  return '(() => {' +
    ' const root = ' + rootSourceForState(row, 'expanded') + ';' +
    ' const visible = (el) => { if (!el) return false; if (el.getClientRects().length === 0) return false; const r = el.getBoundingClientRect(); if (r.width <= 0 || r.height <= 0) return false; const style = getComputedStyle(el); return style.display !== "none" && style.visibility !== "hidden"; };' +
    ' const text = (el) => (typeof el === "string" ? el.trim() : (el && el.textContent ? el.textContent.trim() : ""));' +
    ' const toggle = root ? root.querySelector(' + JSON.stringify(toggleSelector) + ') : null;' +
    ' const body = document.getElementById(' + JSON.stringify(bodyId) + ');' +
    ' const heading = root ? root.querySelector(' + JSON.stringify(row.headingSelector) + ') : null;' +
    ' const clipRect = ' + JSON.stringify(rect) + ';' +
    ' return !!(' + checkExpr + ');' +
    ' })()';
}

function primaryControlsVisibleExpression(row) {
  const rootExpr = rootSourceForState(row, 'expanded');
  return '(() => {' +
    ' const root = ' + rootExpr + ';' +
    ' if (!root) return false;' +
    ' const visible = (el) => { if (!el) return false; if (el.getClientRects().length === 0) return false; const r = el.getBoundingClientRect(); if (r.width <= 0 || r.height <= 0) return false; const style = getComputedStyle(el); return style.display !== "none" && style.visibility !== "hidden"; };' +
    ' const selectors = ' + JSON.stringify(row.primaryBodyControls) + ';' +
    ' return selectors.every((sel) => { const els = [...root.querySelectorAll(sel)]; return els.length > 0 && els.every((el) => visible(el)); });' +
    ' })()';
}

async function setViewport(cdp, width, height) {
  await cdp.send('Emulation.setDeviceMetricsOverride', {
    width,
    height,
    deviceScaleFactor: 1,
    mobile: false,
  });
}

async function settle(cdp) {
  await cdp.evaluate('new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve(true))))');
  await cdp.evaluate('document.fonts ? document.fonts.ready.then(() => true) : true');
}

async function assertVisibleAndClean(cdp, state, phase) {
  const visibility = await cdp.evaluate('document.visibilityState');
  if (visibility !== 'visible') throw new FatalCaptureError('document.visibilityState was "' + visibility + '" during ' + phase + '; expected "visible"');
  const hidden = await cdp.evaluate('document.hidden === true');
  if (hidden) throw new FatalCaptureError('document.hidden was true during ' + phase);
  const diagnostics = await cdp.evaluate('window.__arcPowerPreview?.diagnostics?.() ?? null');
  if (!diagnostics) throw new FatalCaptureError('Preview fixture diagnostics are unavailable (window.__arcPowerPreview missing)');
  if (Array.isArray(diagnostics.unknownChannels) && diagnostics.unknownChannels.length > 0) {
    throw new FatalCaptureError('Unhandled preview fixture channel(s): ' + diagnostics.unknownChannels.map((item) => item.channel).join(', '));
  }
  if (state.pageExceptions.length > 0) throw new FatalCaptureError('Page exception: ' + state.pageExceptions[0].text);
  if (state.logErrors.length > 0) throw new FatalCaptureError('Browser log error: ' + state.logErrors[0].text);
  if (state.consoleErrors.length > 0) throw new FatalCaptureError('Console error: ' + state.consoleErrors[0].text);
  return diagnostics;
}

async function waitForBootComplete(state, baselineCount, timeoutMs = 20000) {
  const deadline = Date.now() + timeoutMs;
  for (;;) {
    if (state.bootMarkers.length > baselineCount) return;
    if (state.pageExceptions.length > 0) throw new FatalCaptureError('Boot page exception: ' + state.pageExceptions[0].text);
    if (state.logErrors.length > 0) throw new FatalCaptureError('Boot browser log error: ' + state.logErrors[0].text);
    if (Date.now() >= deadline) {
      throw new FatalCaptureError('Timed out waiting for renderer boot-complete marker (console: ' + state.consoleMessages.slice(-4).map((entry) => entry.text).join(' | ') + ')');
    }
    await sleep(100);
  }
}

function deriveBrowserMetadata(browserInfo, edge) {
  const userAgent = String(browserInfo['User-Agent'] ?? '');
  const product = String(browserInfo.Browser ?? '');
  const chromiumMatch = /Chrome\/([\d.]+)/.exec(userAgent);
  const edgeMatch = /Edg\/([\d.]+)/.exec(userAgent) ?? /Edg\/([\d.]+)/.exec(product);
  return {
    executable: edge.exe,
    versionDirectory: edge.version,
    product,
    userAgent,
    chromiumVersion: chromiumMatch ? chromiumMatch[1] : null,
    edgeVersion: edgeMatch ? edgeMatch[1] : null,
    protocolVersion: browserInfo['Protocol-Version'] ?? null,
  };
}

function sanitizeLaunchArgs(args, profileDir) {
  return args.map((arg) => arg === '--user-data-dir=' + profileDir ? '--user-data-dir=<unique-temp-profile>' : arg);
}

function stateMatches(descriptor, state) {
  if (!descriptor || !descriptor.ok) return false;
  if (state === 'expanded') {
    return descriptor.expanded === true && descriptor.hidden === false && descriptor.isHidden === false && descriptor.bodyRects > 0 && descriptor.bodyHeight > 0;
  }
  return descriptor.expanded === false && descriptor.hidden === true && descriptor.isHidden === true && descriptor.bodyRects === 0 && descriptor.bodyHeight === 0;
}

async function readCollapseState(cdp, row) {
  return cdp.evaluate(collapseStateExpression(row));
}

async function waitForCollapseState(cdp, row, expectedState, timeoutMs = 5000) {
  const deadline = Date.now() + timeoutMs;
  let last = null;
  for (;;) {
    last = await readCollapseState(cdp, row);
    if (stateMatches(last, expectedState)) return last;
    if (Date.now() >= deadline) {
      throw new CaptureAttemptError('Row ' + row.row + ' did not reach ' + expectedState + ' state: ' + JSON.stringify(last));
    }
    await sleep(50);
  }
}

async function runPrepare(cdp, row) {
  if (!Array.isArray(row.prepare)) return;
  for (const action of row.prepare) {
    if (action.waitFor) {
      try {
        await cdp.waitFor(action.waitFor, { timeoutMs: 15000, description: 'row ' + row.row + ' prepare wait' });
      } catch (error) {
        throw new CaptureAttemptError('Row ' + row.row + ' prepare wait failed: ' + error.message);
      }
    }
    if (action.click) {
      const clicked = await cdp.evaluate('(() => { const el = document.querySelector(' + JSON.stringify(action.click) + '); if (!el) return false; el.click(); return true; })()');
      if (!clicked) throw new CaptureAttemptError('Row ' + row.row + ' prepare click target missing: ' + action.click);
    }
  }
}

async function waitForCardReady(cdp, row) {
  try {
    await cdp.waitFor(cardReadyExpression(row), { timeoutMs: 15000, description: 'row ' + row.row + ' card ready' });
  } catch (error) {
    throw new CaptureAttemptError('Row ' + row.row + ' card did not render: ' + error.message);
  }
}

async function waitForRowReady(cdp, row, state) {
  try {
    await cdp.waitFor(waitForRowExpression(row, state), { timeoutMs: 15000, description: 'row ' + row.row + ' ' + state + ' ready' });
  } catch (error) {
    throw new CaptureAttemptError('Row ' + row.row + ' ' + state + ' ready check failed: ' + error.message);
  }
}

async function clickAndConfirm(cdp, row, expectedState, key, interaction) {
  const clicked = await cdp.evaluate(clickToggleExpression(row));
  if (!clicked) throw new CaptureAttemptError('Row ' + row.row + ' toggle click failed (toggle missing)');
  interaction.clicked = true;
  const descriptor = await waitForCollapseState(cdp, row, expectedState);
  interaction.steps.push(expectedState);
  if (key) {
    const expectedValue = expectedState === 'collapsed' ? 'true' : 'false';
    if (descriptor.storageValue !== expectedValue) {
      throw new CaptureAttemptError('Row ' + row.row + ' toggle persistence failed: ' + key + '=' + JSON.stringify(descriptor.storageValue) + ' expected "' + expectedValue + '"');
    }
    interaction.persistence.push({ after: expectedState, key, value: descriptor.storageValue });
  }
  return descriptor;
}

async function performToggleInteraction(cdp, row, targetState) {
  const key = collapseStorageKey(row);
  const interaction = { method: 'toggle', targetState, clicked: false, steps: [], persistence: [], storageKey: key, finalStorageValue: null };
  const initial = await readCollapseState(cdp, row);
  if (!initial.ok) throw new CaptureAttemptError('Row ' + row.row + ' collapse target missing before interaction: ' + JSON.stringify(initial));
  if (!initial.expanded) await clickAndConfirm(cdp, row, 'expanded', key, interaction);
  if (targetState === 'expanded') {
    await clickAndConfirm(cdp, row, 'collapsed', key, interaction);
    await clickAndConfirm(cdp, row, 'expanded', key, interaction);
  } else {
    await clickAndConfirm(cdp, row, 'collapsed', key, interaction);
  }
  const finalState = await readCollapseState(cdp, row);
  interaction.finalStorageValue = finalState.storageValue;
  return interaction;
}

async function prepareByStorage(cdp, row, targetState) {
  const key = collapseStorageKey(row);
  const interaction = { method: 'storage', targetState, seeded: true, fallbackClicked: false, steps: [], persistence: [], storageKey: key, finalStorageValue: null };
  let current = await readCollapseState(cdp, row);
  if (!current.ok) throw new CaptureAttemptError('Row ' + row.row + ' collapse target missing with seeded storage: ' + JSON.stringify(current));
  if (!stateMatches(current, targetState)) {
    const clicked = await cdp.evaluate(clickToggleExpression(row));
    if (!clicked) throw new CaptureAttemptError('Row ' + row.row + ' fallback toggle click failed');
    interaction.fallbackClicked = true;
    current = await waitForCollapseState(cdp, row, targetState);
    interaction.steps.push('fallback-click:' + targetState);
    if (key) {
      const expectedValue = targetState === 'collapsed' ? 'true' : 'false';
      if (current.storageValue !== expectedValue) {
        throw new CaptureAttemptError('Row ' + row.row + ' fallback toggle persistence failed: ' + key + '=' + JSON.stringify(current.storageValue) + ' expected "' + expectedValue + '"');
      }
      interaction.persistence.push({ after: targetState, key, value: current.storageValue });
    }
  } else if (key) {
    if (targetState === 'collapsed' && current.storageValue !== 'true') {
      throw new CaptureAttemptError('Row ' + row.row + ' seeded collapsed storage key mismatch: ' + key + '=' + JSON.stringify(current.storageValue));
    }
    if (targetState === 'expanded' && current.storageValue === 'true') {
      throw new CaptureAttemptError('Row ' + row.row + ' expanded state still has collapsed storage key true: ' + key);
    }
  }
  interaction.finalStorageValue = current.storageValue;
  return interaction;
}

async function verifyReExpand(cdp, row, key) {
  const clicked = await cdp.evaluate(clickToggleExpression(row));
  if (!clicked) throw new CaptureAttemptError('Row ' + row.row + ' re-expand toggle click failed');
  const descriptor = await waitForCollapseState(cdp, row, 'expanded');
  if (key && descriptor.storageValue !== 'false') {
    throw new CaptureAttemptError('Row ' + row.row + ' re-expand persistence failed: ' + key + '=' + JSON.stringify(descriptor.storageValue) + ' expected "false"');
  }
  try {
    await cdp.waitFor(waitForRowExpression(row, 'expanded'), { timeoutMs: 10000, description: 'row ' + row.row + ' re-expanded ready' });
  } catch (error) {
    throw new CaptureAttemptError('Row ' + row.row + ' re-expand ready check failed: ' + error.message);
  }
  const controlsVisible = await cdp.evaluate(primaryControlsVisibleExpression(row));
  if (controlsVisible !== true) throw new CaptureAttemptError('Row ' + row.row + ' body controls are not visible after re-expand');
  await settle(cdp);
  return {
    passed: true,
    storageKey: key,
    storageValue: descriptor.storageValue,
    primaryControlsVisible: true,
    controlSelectors: row.primaryBodyControls,
  };
}

async function fitViewportAndLocate(cdp, row, state, width, baseHeight) {
  let metrics = await cdp.evaluate(metricsExpression(row, state));
  if (!metrics.ok) throw new NotFeasibleError('Row ' + row.row + ' locator not found: ' + (metrics.reason ?? 'unknown'));
  for (let attempt = 0; attempt < 4; attempt += 1) {
    const fitsHeight = metrics.neededHeight <= metrics.innerHeight && metrics.rect.top >= 0 && metrics.rect.bottom <= metrics.innerHeight;
    if (fitsHeight) break;
    const desired = Math.min(8000, Math.max(baseHeight, metrics.neededHeight, Math.ceil(metrics.rect.bottom + 24)));
    if (desired <= metrics.innerHeight) break;
    await setViewport(cdp, width, desired);
    await settle(cdp);
    metrics = await cdp.evaluate(metricsExpression(row, state));
    if (!metrics.ok) throw new NotFeasibleError('Row ' + row.row + ' locator disappeared while fitting viewport');
  }
  if (metrics.rect.width <= 0 || metrics.rect.height <= 0) {
    throw new NotFeasibleError('Row ' + row.row + ' target has zero size (' + metrics.rect.width + 'x' + metrics.rect.height + ')');
  }
  if (metrics.rect.top < -1 || metrics.rect.bottom > metrics.innerHeight + 2) {
    throw new NotFeasibleError('Row ' + row.row + ' target does not fit the fitted viewport (top=' + metrics.rect.top + ', bottom=' + metrics.rect.bottom + ', height=' + metrics.innerHeight + ')');
  }
  return metrics;
}

export async function runCapture(options, { repoRoot = REPO_ROOT, edgeScanner = locateEdge } = {}) {
  const startedAt = new Date().toISOString();
  const states = options.states ?? [options.state ?? 'expanded'];
  const tempRoot = await fs.mkdtemp(path.join(os.tmpdir(), 'arc-power-preview-'));
  const stageDir = path.join(tempRoot, 'stage');
  const profileDir = path.join(tempRoot, 'edge-profile');
  await fs.mkdir(profileDir, { recursive: true });
  let server = null;
  let child = null;
  let cdp = null;
  let stderrText = () => '';
  const cleanupErrors = [];
  let report = null;
  const state = { consoleMessages: [], consoleErrors: [], logErrors: [], pageExceptions: [], bootMarkers: [] };
  const selectedRows = TARGET_ROWS.filter((row) => options.rows.includes(row.row));
  const collapseKeys = [...new Set(selectedRows.map((row) => collapseStorageKey(row)).filter(Boolean))];
  let navigationSeq = 0;

  try {
    await fs.mkdir(options.outDir, { recursive: true });
    const dataset = loadPreviewDataset({ repoRoot });
    const stage = await stagePreview({ stageDir, repoRoot, dataset });
    server = await startPreviewServer(stageDir);
    const edge = edgeScanner();
    const launch = launchHeadlessEdge({
      edgePath: edge.exe,
      profileDir,
      windowSize: { width: options.widths[0], height: options.baseHeight },
      initialUrl: 'about:blank',
    });
    child = launch.child;
    stderrText = launch.stderrText;
    const activePort = await waitForDevToolsActivePort(profileDir, { child, timeoutMs: 20000 });
    const browserInfo = await getCdpBrowserInfo(activePort.port);
    const pageTarget = await waitForCdpPageTarget(activePort.port, { timeoutMs: 15000 });
    cdp = await CdpClient.connect(pageTarget.webSocketDebuggerUrl, { timeoutMs: 15000 });

    cdp.on('Runtime.consoleAPICalled', (params) => {
      const text = (params.args ?? []).map((arg) => arg?.value ?? arg?.description ?? '').join(' ');
      const entry = { type: params.type, text };
      state.consoleMessages.push(entry);
      if (params.type === 'error') state.consoleErrors.push(entry);
      if (text.includes('[renderer] boot complete')) state.bootMarkers.push(entry);
    });
    cdp.on('Runtime.exceptionThrown', (params) => {
      const details = params.exceptionDetails ?? {};
      state.pageExceptions.push({
        text: details.exception?.description ?? details.text ?? 'uncaught page exception',
        url: details.url ?? null,
        lineNumber: details.lineNumber ?? null,
        columnNumber: details.columnNumber ?? null,
      });
    });
    cdp.on('Log.entryAdded', (params) => {
      const entry = params.entry ?? {};
      if (entry.level === 'error') state.logErrors.push({ source: entry.source ?? null, text: entry.text ?? '', url: entry.url ?? null });
    });

    await cdp.send('Page.enable');
    await cdp.send('Runtime.enable');
    await cdp.send('Log.enable').catch(() => {});

    const browser = deriveBrowserMetadata(browserInfo, edge);
    const captures = [];
    const notFeasible = [];
    const failures = [];
    const baseUrl = server.baseUrl;

    for (const theme of options.themes) {
      for (const width of options.widths) {
        for (const captureState of states) {
          await setViewport(cdp, width, options.baseHeight);
          const bootBaseline = state.bootMarkers.length;
          const seedState = options.collapseMethod === 'toggle' ? 'expanded' : captureState;
          let seedScriptId = null;
          try {
            const script = await cdp.send('Page.addScriptToEvaluateOnNewDocument', {
              source: localStorageSeedScript({ state: seedState, collapseKeys }),
            });
            seedScriptId = script.identifier;
            const url = baseUrl + '/renderer/index.html?theme=' + encodeURIComponent(theme) +
              '&previewTheme=' + encodeURIComponent(theme) +
              '&previewCaptureWidth=' + width +
              '&previewCaptureState=' + captureState +
              '&previewCaptureSeq=' + (++navigationSeq) + '#/dashboard';
            await cdp.send('Page.navigate', { url });
            await waitForBootComplete(state, bootBaseline);
          } finally {
            if (seedScriptId) await cdp.send('Page.removeScriptToEvaluateOnNewDocument', { identifier: seedScriptId }).catch(() => {});
          }
          await settle(cdp);
          await assertVisibleAndClean(cdp, state, 'boot ' + theme + ' ' + width + ' ' + captureState);

          let currentRoute = 'dashboard';
          for (const row of selectedRows) {
            const fileName = captureFileName(row, { prefix: options.prefix, state: captureState, theme, width });
            try {
              await setViewport(cdp, width, options.baseHeight);
              await settle(cdp);
              if (row.route !== currentRoute) {
                currentRoute = row.route;
                await cdp.evaluate('(() => { const target = "#/" + ' + JSON.stringify(row.route) + '; if (window.location.hash !== target) window.location.hash = target; return window.location.hash; })()');
                await settle(cdp);
              }
              await runPrepare(cdp, row);
              await waitForCardReady(cdp, row);
              if (row.id === 'monitoring-metrics') {
                await cdp.waitFor('!!document.querySelector("section.telemetry-metrics-card")', { timeoutMs: 10000, description: 'monitoring metrics mounted' });
                await cdp.evaluate('window.__arcPowerPreview.emitTelemetryHistory?.() ?? 0');
                await settle(cdp);
              }

              let interaction = null;
              if (options.collapseMethod === 'toggle') {
                interaction = await performToggleInteraction(cdp, row, captureState);
              } else {
                interaction = await prepareByStorage(cdp, row, captureState);
              }
              await waitForRowReady(cdp, row, captureState);
              await settle(cdp);
              await assertVisibleAndClean(cdp, state, 'row ' + row.row + ' before capture');

              const metrics = await fitViewportAndLocate(cdp, row, captureState, width, options.baseHeight);
              await settle(cdp);
              if (row.id === 'monitoring-metrics' && captureState === 'expanded') {
                try {
                  await cdp.waitFor('(() => { const cs = [...document.querySelectorAll("canvas.telemetry-metric-sparkline")]; if (cs.length < 4) return false; const painted = cs.filter((c) => { const ctx = c.getContext("2d"); if (!ctx) return false; const data = ctx.getImageData(0, 0, c.width, c.height).data; for (let i = 3; i < data.length; i += 4) if (data[i] !== 0) return true; return false; }); return painted.length >= 3; })()', { timeoutMs: 5000, description: 'metrics sparklines painted' });
                } catch (error) {
                  throw new CaptureAttemptError('Row 2 metrics sparkline paint check failed: ' + error.message);
                }
              }
              const rect = metrics.rect;
              const clip = {
                x: Math.max(0, Math.round(rect.left)),
                y: Math.max(0, Math.round(rect.top)),
                width: Math.max(1, Math.round(rect.width)),
                height: Math.max(1, Math.round(rect.height)),
                scale: 1,
              };
              const checkResults = [];
              for (const check of checksForRow(row, captureState)) {
                const result = await cdp.evaluate(checksEvaluationExpression(row, captureState, rect, check.expr));
                if (result !== true) {
                  const descriptor = await readCollapseState(cdp, row).catch(() => null);
                  throw new CaptureAttemptError('Row ' + row.row + ' check failed (' + captureState + '): ' + check.name + ' state=' + JSON.stringify(descriptor));
                }
                checkResults.push({ name: check.name, ok: true });
              }
              await assertVisibleAndClean(cdp, state, 'row ' + row.row + ' after checks');
              await settle(cdp);

              const { data } = await cdp.send('Page.captureScreenshot', {
                format: 'png',
                fromSurface: true,
                captureBeyondViewport: false,
                clip,
              });
              const buffer = Buffer.from(data, 'base64');
              const png = parsePngDimensions(buffer);
              if (png.width !== clip.width || png.height !== clip.height) {
                throw new FatalCaptureError('Row ' + row.row + ' PNG dimensions ' + png.width + 'x' + png.height + ' did not match clip ' + clip.width + 'x' + clip.height);
              }

              let reExpand = null;
              if (captureState === 'collapsed') {
                reExpand = await verifyReExpand(cdp, row, collapseStorageKey(row));
                await assertVisibleAndClean(cdp, state, 'row ' + row.row + ' re-expand');
                checkResults.push({ name: 're-expand controls usable and persistence confirmed', ok: true });
              }
              if (interaction) {
                checkResults.push({ name: 'toggle state/persistence confirmation (' + interaction.method + ')', ok: true });
              }

              const filePath = path.join(options.outDir, fileName);
              await fs.writeFile(filePath, buffer);
              const relativeFromRepo = path.relative(repoRoot, filePath).replace(/\\/g, '/');
              const diagnostics = await assertVisibleAndClean(cdp, state, 'row ' + row.row + ' after capture');
              const viewportHeight = Math.round(metrics.innerHeight);
              captures.push({
                row: row.row,
                id: row.id,
                slug: row.slug,
                page: row.page,
                route: row.route,
                label: row.label,
                targetKind: row.targetKind,
                selector: captureState === 'collapsed' && row.collapsedSelector ? row.collapsedSelector : row.selector,
                collapseId: row.collapseId,
                stateCollapseId: effectiveCollapseId(row),
                collapseStorageKey: row.collapseId ? collapseStorageKey(row) : null,
                stateCollapseStorageKey: collapseStorageKey(row),
                collapseBodyId: collapseBodyId(row),
                collapseToggleTemplate: collapseToggleSelector(row),
                note: captureState === 'collapsed' ? (row.collapsedNote ?? row.note ?? null) : (row.note ?? null),
                state: captureState,
                mode: options.mode,
                theme,
                width,
                dpr: 1,
                viewport: { width, height: viewportHeight, baseHeight: options.baseHeight, deviceScaleFactor: 1 },
                clip,
                rect: { left: rect.left, top: rect.top, width: rect.width, height: rect.height },
                fileName,
                path: relativeFromRepo.startsWith('..') ? filePath : relativeFromRepo,
                bytes: buffer.length,
                sha256: sha256Hex(buffer),
                png,
                checks: checkResults,
                interaction,
                reExpand,
                fixtureMode: dataset.fixtureMode,
                evidenceLabel: EVIDENCE_LABEL,
                edge: { product: browser.product, userAgent: browser.userAgent, edgeVersion: browser.edgeVersion, chromiumVersion: browser.chromiumVersion },
                timestamp: new Date().toISOString(),
                fixtureChannels: Object.keys(diagnostics.channelCounts ?? {}).sort(),
              });
            } catch (error) {
              if (error instanceof FatalCaptureError) throw error;
              if (state.pageExceptions.length > 0) throw new FatalCaptureError('Page exception during row ' + row.row + ': ' + state.pageExceptions[0].text);
              if (state.logErrors.length > 0) throw new FatalCaptureError('Browser log error during row ' + row.row + ': ' + state.logErrors[0].text);
              if (state.consoleErrors.length > 0) throw new FatalCaptureError('Console error during row ' + row.row + ': ' + state.consoleErrors[0].text);
              failures.push({
                row: row.row,
                id: row.id,
                slug: row.slug,
                page: row.page,
                label: row.label,
                selector: captureState === 'collapsed' && row.collapsedSelector ? row.collapsedSelector : row.selector,
                state: captureState,
                theme,
                width,
                fileName,
                status: 'failed',
                reason: error instanceof Error ? error.message : String(error),
                timestamp: new Date().toISOString(),
              });
              // Leave the shared card usable for the next row if a shared-card interaction failed mid-state.
              try {
                const desc = await readCollapseState(cdp, row);
                if (desc && desc.ok && captureState === 'expanded' && !desc.expanded) {
                  await cdp.evaluate(clickToggleExpression(row));
                  await waitForCollapseState(cdp, row, 'expanded', 3000);
                }
              } catch { /* best effort for subsequent rows */ }
            }
          }
        }
      }
    }

    const finalDiagnostics = await assertVisibleAndClean(cdp, state, 'final');
    const expectedTotal = options.rows.length * options.widths.length * options.themes.length * states.length;
    if (captures.length + notFeasible.length + failures.length !== expectedTotal) {
      throw new FatalCaptureError('Capture accounting mismatch: ' + captures.length + ' captured + ' + notFeasible.length + ' not_feasible + ' + failures.length + ' failed != ' + expectedTotal);
    }

    report = {
      harness: 'renderer-preview',
      version: 2,
      mode: options.mode,
      state: states[0],
      states,
      prefix: options.prefix,
      evidenceLabel: EVIDENCE_LABEL,
      startedAt,
      completedAt: new Date().toISOString(),
      edge: {
        ...browser,
        launchArgs: sanitizeLaunchArgs(launch.args, profileDir),
      },
      viewport: {
        widths: options.widths,
        baseHeight: options.baseHeight,
        deviceScaleFactor: 1,
        adaptiveHeightForCardClip: true,
        themes: options.themes,
        states,
      },
      fixture: {
        mode: dataset.fixtureMode,
        featuresetId: dataset.featuresetId,
        goldenSource: dataset.goldenSource,
        sources: dataset.sources,
      },
      captures,
      notFeasible,
      failures,
      diagnostics: {
        pageExceptions: state.pageExceptions,
        consoleErrors: state.consoleErrors,
        logErrors: state.logErrors,
        unknownChannels: finalDiagnostics.unknownChannels ?? [],
        channelCounts: finalDiagnostics.channelCounts ?? {},
        consoleMessageCount: state.consoleMessages.length,
      },
      isolation: {
        edgeProcess: 'installed Microsoft Edge msedge.exe, --headless --disable-gpu, unique temp --user-data-dir',
        cdpPort: 'ephemeral (DevToolsActivePort, --remote-debugging-port=0)',
        httpServer: 'loopback 127.0.0.1:0 serving only the staged preview',
        nativeHostTouched: false,
        webviewProcessTouched: false,
        arcPowerUserDataTouched: false,
        gpuProbeTouched: false,
        tempRootCleaned: false,
      },
      staged: {
        appJsBytes: stage.appJsBytes,
        verification: stage.verification,
      },
      collapseMethod: options.collapseMethod,
    };
    return report;
  } catch (error) {
    if (error instanceof FatalCaptureError || error instanceof CaptureAttemptError) {
      if (stderrText()) error.message += '\nEdge stderr tail: ' + stderrText().slice(-2000);
    }
    throw error;
  } finally {
    try { cdp?.close(); } catch { /* ignore */ }
    try { await stopEdgeProcess(child); } catch (error) { cleanupErrors.push('stopEdge: ' + error.message); }
    try { if (server) await server.close(); } catch (error) { cleanupErrors.push('server: ' + error.message); }
    for (let attempt = 0; attempt < 6; attempt += 1) {
      try {
        await fs.rm(tempRoot, { recursive: true, force: true });
        break;
      } catch (error) {
        if (attempt === 5) cleanupErrors.push('temp cleanup: ' + error.message);
        await sleep(150);
      }
    }
    if (report) report.isolation.tempRootCleaned = cleanupErrors.length === 0;
    if (cleanupErrors.length > 0) console.error('[renderer-preview] cleanup warnings:', cleanupErrors.join('; '));
  }
}

export async function listHarnessFiles() {
  const entries = await fs.readdir(HARNESS_DIR, { withFileTypes: true });
  return entries.filter((entry) => entry.isFile()).map((entry) => entry.name).sort();
}
