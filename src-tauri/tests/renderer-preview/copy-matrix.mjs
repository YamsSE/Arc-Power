// Copy-matrix capture and verification driver for the isolated renderer
// preview harness. Uses the staged real renderer + fixture backend, headless
// Edge with software rasterisation, an ephemeral loopback server, and a temp
// profile. It never launches or inspects a native host, a compatibility
// view, or any GPU surface.

import crypto from 'node:crypto';
import fs from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { CdpClient } from '../webview2/cdp.mjs';
import { REPO_ROOT, loadPreviewDataset } from './dataset.mjs';
import { EVIDENCE_LABEL, THEME_IDS } from './constants.mjs';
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
import {
  COPY_MATRIX_MODE,
  COPY_MATRIX_MAX_CAPTURE_HEIGHT,
  COPY_MATRIX_SURFACES,
  getCopyMatrixSurface,
  validateCopyMatrixManifest,
} from './copy-matrix-manifest.mjs';
import {
  buildSurfaceCheckExpression,
  checksOk,
  failedCheckNames,
  interpretSurfaceCheckSnapshot,
} from './copy-matrix-checks.mjs';

export class CopyMatrixFatalError extends Error {}
export class CopyMatrixAttemptError extends Error {}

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

export function copyMatrixCaptureFileName(surface, { theme, width, prefix = 'copy' } = {}) {
  const definition = typeof surface === 'string' ? getCopyMatrixSurface(surface) : surface;
  if (!definition || typeof definition.slug !== 'string' || !/^[a-z0-9][a-z0-9-]*$/.test(definition.slug)) {
    throw new Error('Invalid copy-matrix surface for capture filename');
  }
  if (!THEME_IDS.includes(theme)) throw new Error('Invalid capture theme: ' + theme);
  if (!Number.isInteger(width) || width < 320) throw new Error('Invalid capture width: ' + width);
  if (typeof prefix !== 'string' || !/^[a-z0-9][a-z0-9-]*$/.test(prefix)) throw new Error('Invalid capture prefix: ' + prefix);
  return prefix + '-' + definition.slug + '-' + theme + '-' + width + '.png';
}

function uniqueInOrder(values) {
  const seen = new Set();
  const result = [];
  for (const value of values) {
    if (seen.has(value)) continue;
    seen.add(value);
    result.push(value);
  }
  return result;
}

/**
 * Resolve the loaded (theme, width) combinations and matrix entries. Capture
 * combinations and check combinations are unioned: every loaded combination
 * runs the automated checks, while only capture combinations write PNG files.
 */
export function buildCopyMatrixSchedule(options, { surfaces = COPY_MATRIX_SURFACES } = {}) {
  validateCopyMatrixManifest(surfaces);
  const selectedIds = options.surfaces ?? surfaces.map((surface) => surface.id);
  const selected = selectedIds.map((id) => surfaces.find((surface) => surface.id === id) ?? getCopyMatrixSurface(id, surfaces));
  const captureThemes = options.themes ?? [];
  const captureWidths = options.widths ?? [];
  const checkThemes = options.checkThemes ?? [];
  const checkWidths = options.checkWidths ?? [];
  const captureKeys = new Set();
  for (const theme of captureThemes) for (const width of captureWidths) captureKeys.add(theme + '::' + width);
  const checkKeys = new Set();
  for (const theme of checkThemes) for (const width of checkWidths) checkKeys.add(theme + '::' + width);
  const themes = uniqueInOrder([...captureThemes, ...checkThemes]);
  const widths = uniqueInOrder([...captureWidths, ...checkWidths]);
  const combos = [];
  for (const theme of themes) {
    for (const width of widths) {
      const key = theme + '::' + width;
      const capture = captureKeys.has(key);
      const inCheckMatrix = checkKeys.has(key);
      if (!capture && !inCheckMatrix) continue;
      combos.push({ theme, width, capture, inCheckMatrix });
    }
  }
  const matrixEntries = [];
  let expectedCaptureCount = 0;
  let checkMatrixEntryCount = 0;
  for (const combo of combos) {
    for (const surface of selected) {
      const fileName = combo.capture
        ? copyMatrixCaptureFileName(surface, { theme: combo.theme, width: combo.width, prefix: options.prefix ?? 'copy' })
        : null;
      matrixEntries.push({
        surface: surface.id,
        route: surface.route,
        page: surface.page,
        label: surface.label,
        theme: combo.theme,
        width: combo.width,
        capture: combo.capture,
        inCheckMatrix: combo.inCheckMatrix,
        fileName,
      });
      if (combo.capture) expectedCaptureCount += 1;
      if (combo.inCheckMatrix) checkMatrixEntryCount += 1;
    }
  }
  return {
    surfaces: selected,
    combos,
    matrixEntries,
    expectedCaptureCount,
    checkMatrixEntryCount,
  };
}

export function buildCopyMatrixManifest(report) {
  if (!report || typeof report !== 'object' || report.mode !== COPY_MATRIX_MODE) {
    throw new Error('buildCopyMatrixManifest requires a copy-matrix report');
  }
  return {
    harness: report.harness,
    version: report.version,
    mode: report.mode,
    evidenceLabel: report.evidenceLabel,
    startedAt: report.startedAt,
    completedAt: report.completedAt,
    edge: report.edge,
    viewport: report.viewport,
    fixture: report.fixture,
    surfaces: report.surfaces,
    captures: report.captures.map((capture) => ({
      surface: capture.surface,
      route: capture.route,
      page: capture.page,
      theme: capture.theme,
      width: capture.width,
      fileName: capture.fileName,
      path: capture.path,
      bytes: capture.bytes,
      sha256: capture.sha256,
      png: capture.png,
      clip: capture.clip,
      viewport: capture.viewport,
      checks: capture.checks,
      evidenceLabel: capture.evidenceLabel,
      timestamp: capture.timestamp,
    })),
    totals: report.totals,
    diagnostics: report.diagnostics,
    isolation: report.isolation,
    staged: report.staged,
    output: report.output,
  };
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

async function waitForBootComplete(state, baselineCount, timeoutMs = 20000) {
  const deadline = Date.now() + timeoutMs;
  for (;;) {
    if (state.bootMarkers.length > baselineCount) return;
    if (state.pageExceptions.length > 0) throw new CopyMatrixFatalError('Boot page exception: ' + state.pageExceptions[0].text);
    if (state.logErrors.length > 0) throw new CopyMatrixFatalError('Boot browser log error: ' + state.logErrors[0].text);
    if (Date.now() >= deadline) {
      throw new CopyMatrixFatalError('Timed out waiting for renderer boot-complete marker (console: ' + state.consoleMessages.slice(-4).map((entry) => entry.text).join(' | ') + ')');
    }
    await sleep(100);
  }
}

async function assertVisibleAndClean(cdp, state, phase) {
  const visibility = await cdp.evaluate('document.visibilityState');
  if (visibility !== 'visible') throw new CopyMatrixFatalError('document.visibilityState was "' + visibility + '" during ' + phase + '; expected "visible"');
  const hidden = await cdp.evaluate('document.hidden === true');
  if (hidden) throw new CopyMatrixFatalError('document.hidden was true during ' + phase);
  const diagnostics = await cdp.evaluate('window.__arcPowerPreview?.diagnostics?.() ?? null');
  if (!diagnostics) throw new CopyMatrixFatalError('Preview fixture diagnostics are unavailable (window.__arcPowerPreview missing)');
  if (Array.isArray(diagnostics.unknownChannels) && diagnostics.unknownChannels.length > 0) {
    throw new CopyMatrixFatalError('Unhandled preview fixture channel(s): ' + diagnostics.unknownChannels.map((item) => item.channel).join(', '));
  }
  if (state.pageExceptions.length > 0) throw new CopyMatrixFatalError('Page exception: ' + state.pageExceptions[0].text);
  if (state.logErrors.length > 0) throw new CopyMatrixFatalError('Browser log error: ' + state.logErrors[0].text);
  if (state.consoleErrors.length > 0) throw new CopyMatrixFatalError('Console error: ' + state.consoleErrors[0].text);
  return diagnostics;
}

function layoutExpression(surface) {
  return '(() => {' +
    ' window.scrollTo(0, 0);' +
    ' const page = document.getElementById("page");' +
    ' if (page) page.scrollTop = 0;' +
    ' const root = document.querySelector(' + JSON.stringify(surface.selector) + ');' +
    ' if (!root) return { ok: false, reason: "surface root not found" };' +
    ' const rect = root.getBoundingClientRect();' +
    ' return {' +
    ' ok: true, innerWidth, innerHeight,' +
    ' rect: { left: rect.left, top: rect.top, right: rect.right, bottom: rect.bottom, width: rect.width, height: rect.height },' +
    ' scrollWidth: root.scrollWidth, clientWidth: root.clientWidth,' +
    ' scrollHeight: root.scrollHeight, clientHeight: root.clientHeight' +
    ' };' +
    ' })()';
}

async function runPrepareActions(cdp, surface) {
  if (!Array.isArray(surface.prepare)) return;
  for (const action of surface.prepare) {
    if (action.waitFor) {
      try {
        await cdp.waitFor(action.waitFor, { timeoutMs: 15000, description: 'copy-matrix ' + surface.id + ' prepare wait' });
      } catch (error) {
        throw new CopyMatrixAttemptError('Surface ' + surface.id + ' prepare wait failed: ' + error.message);
      }
    }
    if (action.click) {
      const clicked = await cdp.evaluate('(() => { const el = document.querySelector(' + JSON.stringify(action.click) + '); if (!el) return false; el.click(); return true; })()');
      if (!clicked) throw new CopyMatrixAttemptError('Surface ' + surface.id + ' prepare click target missing: ' + action.click);
    }
    if (action.emitTelemetryHistory) {
      await cdp.evaluate('window.__arcPowerPreview?.emitTelemetryHistory?.() ?? 0');
    }
  }
}

async function fitViewportForSurface(cdp, surface, width, baseHeight) {
  let layout = await cdp.evaluate(layoutExpression(surface));
  if (!layout || !layout.ok) throw new CopyMatrixAttemptError('Surface ' + surface.id + ' root not found: ' + (layout?.reason ?? 'unknown'));
  for (let attempt = 0; attempt < 6; attempt += 1) {
    if (layout.scrollHeight <= layout.clientHeight + 1) break;
    const deficit = layout.scrollHeight - layout.clientHeight;
    const desired = Math.min(COPY_MATRIX_MAX_CAPTURE_HEIGHT, Math.max(baseHeight, layout.innerHeight + deficit + 2));
    if (desired <= layout.innerHeight) break;
    await setViewport(cdp, width, desired);
    await settle(cdp);
    layout = await cdp.evaluate(layoutExpression(surface));
    if (!layout || !layout.ok) throw new CopyMatrixAttemptError('Surface ' + surface.id + ' root disappeared while fitting capture height');
  }
  if (layout.scrollHeight > layout.clientHeight + 1) {
    throw new CopyMatrixAttemptError('Surface ' + surface.id + ' still requires vertical scroll after adaptive capture height (scrollHeight=' + layout.scrollHeight + ', clientHeight=' + layout.clientHeight + ')');
  }
  if (layout.rect.width <= 0 || layout.rect.height <= 0) {
    throw new CopyMatrixAttemptError('Surface ' + surface.id + ' has zero capture size');
  }
  return layout;
}

async function captureSurface(cdp, surface, { theme, width, baseHeight, outDir, prefix }) {
  const layout = await fitViewportForSurface(cdp, surface, width, baseHeight);
  await settle(cdp);
  const rect = layout.rect;
  const clip = {
    x: Math.max(0, Math.round(rect.left)),
    y: Math.max(0, Math.round(rect.top)),
    width: Math.max(1, Math.round(rect.width)),
    height: Math.max(1, Math.round(rect.height)),
    scale: 1,
  };
  const { data } = await cdp.send('Page.captureScreenshot', {
    format: 'png',
    fromSurface: true,
    captureBeyondViewport: false,
    clip,
  });
  const buffer = Buffer.from(data, 'base64');
  const png = parsePngDimensions(buffer);
  if (png.width !== clip.width || png.height !== clip.height) {
    throw new CopyMatrixFatalError('Surface ' + surface.id + ' PNG dimensions ' + png.width + 'x' + png.height + ' did not match clip ' + clip.width + 'x' + clip.height);
  }
  const fileName = copyMatrixCaptureFileName(surface, { theme, width, prefix });
  const filePath = path.join(outDir, fileName);
  await fs.writeFile(filePath, buffer);
  return {
    fileName,
    filePath,
    buffer,
    png,
    clip,
    viewport: { width, height: Math.round(layout.innerHeight), baseHeight, deviceScaleFactor: 1 },
  };
}

export async function runCopyMatrix(options, { repoRoot = REPO_ROOT, edgeScanner = locateEdge } = {}) {
  const startedAt = new Date().toISOString();
  validateCopyMatrixManifest();
  const schedule = buildCopyMatrixSchedule(options);
  const tempRoot = await fs.mkdtemp(path.join(os.tmpdir(), 'arc-power-copy-matrix-stage-'));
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
  let navigationSeq = 0;
  const outDir = options.outDir ?? await fs.mkdtemp(path.join(os.tmpdir(), 'arc-power-copy-matrix-'));

  try {
    await fs.mkdir(outDir, { recursive: true });
    const dataset = loadPreviewDataset({ repoRoot });
    const stage = await stagePreview({ stageDir, repoRoot, dataset });
    server = await startPreviewServer(stageDir);
    const edge = edgeScanner();
    const launch = launchHeadlessEdge({
      edgePath: edge.exe,
      profileDir,
      windowSize: { width: options.widths?.[0] ?? 1280, height: options.baseHeight },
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
    const baseUrl = server.baseUrl;
    const matrix = [];
    const captures = [];
    const failures = [];

    // Boot on the dashboard, then navigate per surface after boot completes:
    // pages without onUpdate (e.g. RGB) render once at module init before the
    // device/caps store lands, so a hash navigation after boot re-renders them
    // with the loaded fixture state.
    const bootRoute = 'dashboard';
    for (const combo of schedule.combos) {
      const { theme, width } = combo;
      await setViewport(cdp, width, options.baseHeight);
      const bootBaseline = state.bootMarkers.length;
      const url = baseUrl + '/renderer/index.html?theme=' + encodeURIComponent(theme) +
        '&previewTheme=' + encodeURIComponent(theme) +
        '&previewCaptureWidth=' + width +
        '&previewCaptureSeq=' + (++navigationSeq) + '#/' + bootRoute;
      await cdp.send('Page.navigate', { url });
      await waitForBootComplete(state, bootBaseline);
      await settle(cdp);
      await assertVisibleAndClean(cdp, state, 'boot ' + theme + ' ' + width);

      let currentRoute = bootRoute;
      for (const surface of schedule.surfaces) {
        const scheduled = schedule.matrixEntries.find((entry) => entry.surface === surface.id && entry.theme === theme && entry.width === width);
        const fileName = scheduled?.fileName ?? null;
        const entryBase = {
          surface: surface.id,
          route: surface.route,
          page: surface.page,
          label: surface.label,
          theme,
          width,
          capture: combo.capture,
          inCheckMatrix: combo.inCheckMatrix,
        };
        try {
          await setViewport(cdp, width, options.baseHeight);
          await settle(cdp);
          if (surface.route !== currentRoute) {
            currentRoute = surface.route;
            await cdp.evaluate('(() => { const target = "#/" + ' + JSON.stringify(surface.route) + '; if (window.location.hash !== target) window.location.hash = target; return window.location.hash; })()');
            await settle(cdp);
          }
          try {
            await cdp.waitFor(surface.ready, { timeoutMs: 20000, description: 'copy-matrix surface ' + surface.id + ' ready' });
          } catch (error) {
            throw new CopyMatrixAttemptError('Surface ' + surface.id + ' did not become ready: ' + error.message);
          }
          await runPrepareActions(cdp, surface);
          await settle(cdp);
          await assertVisibleAndClean(cdp, state, 'surface ' + surface.id + ' ' + theme + ' ' + width + ' before checks');

          const snapshot = await cdp.evaluate(buildSurfaceCheckExpression(surface));
          const checks = interpretSurfaceCheckSnapshot(surface, snapshot);
          const afterDiagnostics = await assertVisibleAndClean(cdp, state, 'surface ' + surface.id + ' ' + theme + ' ' + width + ' after checks');

          let captureInfo = null;
          if (combo.capture) {
            captureInfo = await captureSurface(cdp, surface, {
              theme,
              width,
              baseHeight: options.baseHeight,
              outDir,
              prefix: options.prefix,
            });
            await setViewport(cdp, width, options.baseHeight);
            await settle(cdp);
          }

          const ok = checksOk(checks);
          const now = new Date().toISOString();
          const sha = captureInfo ? sha256Hex(captureInfo.buffer) : null;
          const relativeFromRepo = captureInfo ? path.relative(repoRoot, captureInfo.filePath).replace(/\\/g, '/') : '';
          const fixtureChannels = Object.keys(afterDiagnostics.channelCounts ?? {}).sort();
          matrix.push({
            ...entryBase,
            status: ok ? 'ok' : 'check-failed',
            ok,
            fileName: captureInfo ? captureInfo.fileName : null,
            captured: Boolean(captureInfo),
            png: captureInfo ? captureInfo.png : null,
            sha256: sha,
            bytes: captureInfo ? captureInfo.buffer.length : null,
            checks,
            fixtureChannels,
            timestamp: now,
          });
          if (captureInfo) {
            captures.push({
              surface: surface.id,
              slug: surface.slug,
              route: surface.route,
              page: surface.page,
              label: surface.label,
              selector: surface.selector,
              theme,
              width,
              mode: options.mode,
              dpr: 1,
              viewport: captureInfo.viewport,
              clip: captureInfo.clip,
              fileName: captureInfo.fileName,
              path: relativeFromRepo && !relativeFromRepo.startsWith('..') ? relativeFromRepo : captureInfo.filePath,
              bytes: captureInfo.buffer.length,
              sha256: sha,
              png: captureInfo.png,
              checks,
              fixtureMode: dataset.fixtureMode,
              evidenceLabel: EVIDENCE_LABEL,
              edge: { product: browser.product, userAgent: browser.userAgent, edgeVersion: browser.edgeVersion, chromiumVersion: browser.chromiumVersion },
              timestamp: now,
              fixtureChannels,
            });
          }
          if (!ok) {
            failures.push({
              surface: surface.id,
              route: surface.route,
              page: surface.page,
              theme,
              width,
              fileName: captureInfo ? captureInfo.fileName : null,
              status: 'check-failed',
              failedChecks: failedCheckNames(checks),
              checks,
              timestamp: now,
            });
          }
        } catch (error) {
          if (error instanceof CopyMatrixFatalError) throw error;
          if (state.pageExceptions.length > 0) throw new CopyMatrixFatalError('Page exception during surface ' + surface.id + ': ' + state.pageExceptions[0].text);
          if (state.logErrors.length > 0) throw new CopyMatrixFatalError('Browser log error during surface ' + surface.id + ': ' + state.logErrors[0].text);
          if (state.consoleErrors.length > 0) throw new CopyMatrixFatalError('Console error during surface ' + surface.id + ': ' + state.consoleErrors[0].text);
          failures.push({
            surface: surface.id,
            route: surface.route,
            page: surface.page,
            label: surface.label,
            theme,
            width,
            fileName: fileName ?? null,
            status: 'failed',
            reason: error instanceof Error ? error.message : String(error),
            timestamp: new Date().toISOString(),
          });
          matrix.push({
            ...entryBase,
            status: 'failed',
            ok: false,
            fileName: fileName ?? null,
            captured: false,
            png: null,
            sha256: null,
            bytes: null,
            checks: [],
            reason: error instanceof Error ? error.message : String(error),
            timestamp: new Date().toISOString(),
          });
        }
      }
    }

    const finalDiagnostics = await assertVisibleAndClean(cdp, state, 'final');
    if (matrix.length !== schedule.matrixEntries.length) {
      throw new CopyMatrixFatalError('Copy-matrix accounting mismatch: ' + matrix.length + ' entries != ' + schedule.matrixEntries.length + ' scheduled');
    }
    if (captures.length + failures.filter((failure) => failure.status === 'failed').length < schedule.expectedCaptureCount) {
      throw new CopyMatrixFatalError('Copy-matrix capture accounting mismatch: ' + captures.length + ' captured + failed < ' + schedule.expectedCaptureCount + ' expected');
    }
    const allChecks = matrix.flatMap((entry) => entry.checks ?? []);
    const checksPassed = allChecks.filter((check) => check.ok === true).length;
    const checksFailed = allChecks.filter((check) => check.ok !== true).length;
    report = {
      harness: 'renderer-preview',
      version: 2,
      mode: options.mode,
      evidenceLabel: EVIDENCE_LABEL,
      startedAt,
      completedAt: new Date().toISOString(),
      edge: {
        ...browser,
        launchArgs: sanitizeLaunchArgs(launch.args, profileDir),
      },
      viewport: {
        captureWidths: options.widths,
        captureThemes: options.themes,
        checkWidths: options.checkWidths,
        checkThemes: options.checkThemes,
        baseHeight: options.baseHeight,
        deviceScaleFactor: 1,
        adaptiveHeightForSurfaceCapture: true,
        loadedCombinations: schedule.combos,
      },
      fixture: {
        mode: dataset.fixtureMode,
        featuresetId: dataset.featuresetId,
        goldenSource: dataset.goldenSource,
        sources: dataset.sources,
      },
      surfaces: schedule.surfaces.map((surface) => ({
        id: surface.id,
        slug: surface.slug,
        route: surface.route,
        page: surface.page,
        label: surface.label,
        selector: surface.selector,
        expectedTexts: surface.expectedTexts.map((item) => ({ name: item.name ?? item.text, text: item.text })),
      })),
      matrix,
      captures,
      failures,
      totals: {
        surfaces: schedule.surfaces.length,
        expectedMatrixEntries: schedule.matrixEntries.length,
        matrixEntries: matrix.length,
        expectedCheckMatrixEntries: schedule.checkMatrixEntryCount,
        expectedCaptures: schedule.expectedCaptureCount,
        captures: captures.length,
        checksPassed,
        checksFailed,
        failures: failures.length,
      },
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
      output: {
        dir: outDir,
        manifestFile: 'manifest.json',
        reportFile: 'report.json',
      },
    };
  } catch (error) {
    if (error instanceof CopyMatrixFatalError || error instanceof CopyMatrixAttemptError) {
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

  const manifest = buildCopyMatrixManifest(report);
  await fs.writeFile(path.join(outDir, 'report.json'), JSON.stringify(report, null, 2) + '\n');
  await fs.writeFile(path.join(outDir, 'manifest.json'), JSON.stringify(manifest, null, 2) + '\n');
  return report;
}
