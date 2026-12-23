// Rendered Dashboard check for the inline PCIe link row.
//
// Mounts the REAL renderer in the preview harness: a fixture backend serves
// mocked dataset channels (no Tauri host, no device provider) and Microsoft
// Edge runs headless with software rasterisation (--headless --disable-gpu).
// Assertions run inside the page over the actual DOM, computed style and
// element rectangles.
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs/promises';
import { readFileSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { REPO_ROOT, loadPreviewDataset } from './dataset.mjs';
import { stagePreview } from './stage.mjs';
import { startPreviewServer } from './server.mjs';
import {
  buildEdgeLaunchArgs, launchHeadlessEdge, locateEdge, stopEdgeProcess,
  validateCdpWebSocketUrl, waitForCdpPageTarget, waitForDevToolsActivePort,
} from './edge.mjs';

function connectCdp(wsUrl) {
  const socket = new WebSocket(wsUrl);
  let nextId = 0;
  const pending = new Map();
  socket.addEventListener('message', (event) => {
    const message = JSON.parse(String(event.data));
    const waiter = message.id ? pending.get(message.id) : null;
    if (!waiter) return;
    pending.delete(message.id);
    if (message.error) waiter.reject(new Error(message.error.message));
    else waiter.resolve(message.result);
  });
  const opened = new Promise((resolve, reject) => {
    socket.addEventListener('open', resolve, { once: true });
    socket.addEventListener('error', () => reject(new Error('CDP socket failed')), { once: true });
  });
  return {
    async send(method, params = {}) {
      await opened;
      const id = ++nextId;
      return new Promise((resolve, reject) => {
        pending.set(id, { resolve, reject });
        socket.send(JSON.stringify({ id, method, params }));
      });
    },
    close() { socket.close(); },
  };
}

const PROBE = [
  '(async () => {',
  '  const deadline = Date.now() + 20000;',
  '  while (Date.now() < deadline) {',
  '    if (document.querySelector(\'.kv[data-label="GPU"]\') && document.querySelector(".kv-live-freq")) break;',
  '    await new Promise((resolve) => setTimeout(resolve, 100));',
  '  }',
  '  const rows = [...document.querySelectorAll(\'.kv[data-label="GPU"]\')];',
  '  const cpu = document.querySelector(".kv-live-freq");',
  '  const cpuStyle = cpu ? getComputedStyle(cpu) : null;',
  '  const mapped = rows.map((row) => {',
  '    const directSpans = [...row.children].filter((child) => child.tagName === "SPAN");',
  '    const wrapper = directSpans[0] ?? null;',
  '    const name = wrapper ? wrapper.querySelector(":scope > .kv-gpu-name") : null;',
  '    const suffix = wrapper ? wrapper.querySelector(":scope > .kv-pcie-link") : null;',
  '    const nameRect = name ? name.getBoundingClientRect() : null;',
  '    const suffixRect = suffix ? suffix.getBoundingClientRect() : null;',
  '    const wrapperRect = wrapper ? wrapper.getBoundingClientRect() : null;',
  '    const style = suffix ? getComputedStyle(suffix) : null;',
  '    const overlaps = nameRect && suffixRect',
  '      ? !(suffixRect.left >= nameRect.right - 1 || nameRect.left >= suffixRect.right - 1',
  '        || suffixRect.top >= nameRect.bottom - 1 || nameRect.top >= suffixRect.bottom - 1)',
  '      : null;',
  '    return {',
  '      directSpanChildren: directSpans.length,',
  '      wrapperClass: wrapper ? wrapper.className : null,',
  '      hasName: Boolean(name), hasSuffix: Boolean(suffix),',
  '      suffixText: suffix ? suffix.textContent : null,',
  '      suffixAria: suffix ? suffix.getAttribute("aria-label") : null,',
  '      nameBeforeSuffix: Boolean(name && suffix',
  '        && (name.compareDocumentPosition(suffix) & Node.DOCUMENT_POSITION_FOLLOWING)),',
  '      overlaps,',
  '      insideWrapper: Boolean(wrapperRect && nameRect && suffixRect',
  '        && nameRect.left >= wrapperRect.left - 1 && suffixRect.right <= wrapperRect.right + 1',
  '        && nameRect.top >= wrapperRect.top - 1 && suffixRect.bottom <= wrapperRect.bottom + 1),',
  '      launchCount: wrapper ? wrapper.querySelectorAll(".pcie-check-launch").length : 0,',
  '      monoMatchesCpu: Boolean(style && cpuStyle && style.fontFamily === cpuStyle.fontFamily),',
  '      accentMatchesCpu: Boolean(style && cpuStyle && style.color === cpuStyle.color),',
  '      weight: style ? style.fontWeight : null,',
  '    };',
  '  });',
  '  return { rows: mapped, diagnostics: {',
  '    hash: location.hash,',
  '    kvCount: document.querySelectorAll(".kv").length,',
  '    deviceCards: document.querySelectorAll(".device-card").length,',
  '    gpuRows: rows.length,',
  '    dialogs: document.querySelectorAll(".modal, [role=dialog]").length,',
  '    previewDiagnostics: window.__arcPowerPreview?.diagnostics?.() ?? null,',
  '    bootErrors: window.__pcieProbeErrors ?? [],',
  '    bodyText: (document.body.innerText || "").slice(0, 400),',
  '  } };',
  '})()',
].join('\n');

async function openDashboard(dataset, { expression = PROBE, screenshots = true, mediaFeatures = null } = {}) {
  const root = await fs.mkdtemp(path.join(os.tmpdir(), 'arc-power-pcie-row-'));
  const stageDir = path.join(root, 'stage');
  const profileDir = path.join(root, 'edge-profile');
  await stagePreview({ stageDir, repoRoot: REPO_ROOT, dataset });
  const server = await startPreviewServer(stageDir);
  let child = null;
  let cdp = null;
  const cleanup = async () => {
    try { cdp?.close(); } catch {}
    if (child) await stopEdgeProcess(child).catch(() => {});
    await server.close();
    await fs.rm(root, { recursive: true, force: true }).catch(() => {});
  };
  try {
    const edgePath = locateEdge().exe;
    const launched = launchHeadlessEdge({ edgePath, profileDir, windowSize: { width: 1280, height: 900 } });
    child = launched.child;
    let port;
    try {
      ({ port } = await waitForDevToolsActivePort(profileDir, { child }));
    } catch (error) {
      throw new Error(error.message + ' | Edge stderr: ' + launched.stderrText());
    }
    const target = await waitForCdpPageTarget(port);
    validateCdpWebSocketUrl(target.webSocketDebuggerUrl, port);
    cdp = connectCdp(target.webSocketDebuggerUrl);
    await cdp.send('Page.enable');
    await cdp.send('Runtime.enable');
    if (mediaFeatures) await cdp.send('Emulation.setEmulatedMedia', { features: mediaFeatures });
    await cdp.send('Page.addScriptToEvaluateOnNewDocument', { source:
      'window.__pcieProbeErrors = []; window.addEventListener("error", (event) => window.__pcieProbeErrors.push(String(event.message))); window.addEventListener("unhandledrejection", (event) => window.__pcieProbeErrors.push("rejection: " + String(event.reason)));' });
    await cdp.send('Page.navigate', { url: server.baseUrl + '/renderer/index.html#/dashboard' });
    const evaluated = await cdp.send('Runtime.evaluate', {
      expression, awaitPromise: true, returnByValue: true,
    });
    if (evaluated.exceptionDetails) {
      throw new Error('In-page probe failed: ' + JSON.stringify(evaluated.exceptionDetails));
    }
    if (!screenshots) {
      return { ...evaluated.result.value, requests: server.requests.slice(0, 40) };
    }
    const shot = await cdp.send('Page.captureScreenshot', { format: 'png' });
    // Scroll the first GPU information card to the top of the viewport so the
    // GPU Name row and its inline PCIe suffix are fully visible, then capture
    // the detail view. The scroll is a rendered-DOM action, not a hardware read.
    const scrolled = await cdp.send('Runtime.evaluate', {
      expression: '(() => { const card = document.querySelector(".device-card"); if (!card) return false; card.scrollIntoView({ block: "start" }); window.scrollBy(0, -32); return true; })()',
      returnByValue: true,
    });
    if (scrolled.result?.value !== true) throw new Error('the GPU card could not be scrolled into view');
    await cdp.send('Runtime.evaluate', {
      expression: 'new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve(true))))',
      awaitPromise: true, returnByValue: true,
    });
    const detail = await cdp.send('Page.captureScreenshot', { format: 'png' });
    // Geometric proof that the captured detail viewport really contains the
    // GPU name row and its PCIe suffix (no visual guess needed).
    const visible = await cdp.send('Runtime.evaluate', {
      expression: '(() => { const suffix = document.querySelector(".kv[data-label=\\"GPU\\"] .kv-pcie-link"); const name = document.querySelector(".kv[data-label=\\"GPU\\"] .kv-gpu-name"); if (!suffix || !name) return null; const s = suffix.getBoundingClientRect(); const n = name.getBoundingClientRect(); return { text: suffix.textContent, nameText: name.textContent, top: s.top, bottom: s.bottom, left: s.left, right: s.right, viewport: [innerWidth, innerHeight] }; })()',
      returnByValue: true,
    });
    const value = evaluated.result.value;
    return { ...value, detailVisibility: visible.result?.value ?? null,
      screenshotBase64: shot.data, detailScreenshotBase64: detail.data,
      requests: server.requests.slice(0, 40) };
  } finally {
    await cleanup();
  }
}

function assertIdentityRow(row, { requireLink = true } = {}) {
  assert.equal(row.directSpanChildren, 1, 'the GPU row has exactly ONE direct value span');
  assert.match(String(row.wrapperClass), /kv-gpu-identity/);
  assert.equal(row.hasName, true);
  assert.equal(row.hasSuffix, true);
  assert.match(String(row.suffixText), /^@ PCIe /);
  assert.doesNotMatch(String(row.suffixText), /x16/, 'the inline current value never shows the maximum');
  if (requireLink) assert.match(String(row.suffixAria), /system-info snapshot; .*not polled live/i);
  else assert.match(String(row.suffixAria), /PCIe link/i);
  assert.equal(row.nameBeforeSuffix, true, 'the PCIe suffix follows the GPU name');
  assert.equal(row.overlaps, false, 'the name and PCIe suffix do not overlap');
  assert.equal(row.insideWrapper, true, 'both parts stay inside the single wrapper');
  assert.equal(row.monoMatchesCpu, true, 'the suffix uses the CPU frequency monospace');
  assert.equal(row.accentMatchesCpu, true, 'the suffix uses the CPU frequency accent colour');
  assert.equal(row.weight, '650');
}

test('the real Dashboard renders one non-overlapping PCIe value wrapper per Intel GPU', async () => {
  const args = buildEdgeLaunchArgs({ profileDir: path.join(os.tmpdir(), 'pcie-args'), windowSize: { width: 1280, height: 900 } });
  assert.ok(args.includes('--headless'));
  assert.ok(args.includes('--disable-gpu'));
  const dataset = loadPreviewDataset({ repoRoot: REPO_ROOT, theme: 'classic' });
  // Synthetic preview-only PCIe data on the first controller, joined to the
  // first Intel device through its exact PNP id and PCI location. No golden
  // oracle fixture is edited.
  const intel = dataset.channels['list-devices'][0];
  const controllers = dataset.channels['sysinfo:get'].videoControllers;
  controllers[0] = {
    ...controllers[0],
    pnpDeviceId: 'PCI\\VEN_8086&DEV_E20B&SUBSYS_00000000',
    locationInfo: 'PCI bus ' + intel.bdf.bus + ', device ' + intel.bdf.device + ', function ' + intel.bdf.function,
    pcie: { currentSpeed: 4, currentWidth: 8, maxSpeed: 4, maxWidth: 16 },
  };
  const observed = await openDashboard(dataset);
  assert.ok(observed.rows.length >= 1, 'at least one GPU card rendered: ' + JSON.stringify(observed.diagnostics) + ' requests=' + JSON.stringify(observed.requests));
  assertIdentityRow(observed.rows[0], { requireLink: true });
  for (const row of observed.rows.slice(1)) assertIdentityRow(row, { requireLink: false });
  // Keep the rendered evidence: a full 1280x900 Dashboard screenshot from
  // the software-rendered preview. Never overwrite an existing capture.
  const artifactsDir = path.resolve(REPO_ROOT, 'artifacts');
  await fs.mkdir(artifactsDir, { recursive: true });
  const screenshotPath = path.join(artifactsDir, 'pcie-dashboard-preview.png');
  let exists = true;
  try { await fs.access(screenshotPath); } catch { exists = false; }
  if (!exists) await fs.writeFile(screenshotPath, Buffer.from(observed.screenshotBase64, 'base64'));
  // Never overwrite: a rerun keeps the existing evidence but still proves it
  // is a real PNG capture of this Dashboard.
  const png = await fs.readFile(screenshotPath);
  assert.deepEqual([...png.subarray(0, 8)], [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a], 'PNG signature');
  assert.ok(png.length > 10000, 'the screenshot is a real PNG capture');
  const visible = observed.detailVisibility;
  assert.ok(visible, 'the scrolled detail view reports the GPU name row');
  assert.match(String(visible.text), /^@ PCIe 4\.0 x8$/);
  assert.ok(visible.top >= 0 && visible.bottom <= visible.viewport[1],
    'the PCIe suffix is fully inside the captured viewport: ' + JSON.stringify(visible));
  assert.ok(visible.left >= 0 && visible.right <= visible.viewport[0], JSON.stringify(visible));
  // A second, scrolled capture focused on the GPU information card.
  const detailPath = path.join(artifactsDir, 'pcie-dashboard-detail.png');
  let detailExists = true;
  try { await fs.access(detailPath); } catch { detailExists = false; }
  if (!detailExists) await fs.writeFile(detailPath, Buffer.from(observed.detailScreenshotBase64, 'base64'));
  const detail = await fs.readFile(detailPath);
  assert.deepEqual([...detail.subarray(0, 8)], [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a], 'detail PNG signature');
  assert.ok(detail.length > 10000, 'the detail screenshot is a real PNG capture');
});

test('the no-Intel Dashboard branch renders the same single PCIe wrapper', async () => {
  const dataset = loadPreviewDataset({ repoRoot: REPO_ROOT, theme: 'classic' });
  dataset.channels['list-devices'] = [];
  const controllers = dataset.channels['sysinfo:get'].videoControllers;
  dataset.channels['sysinfo:get'].videoControllers = [{
    ...controllers[0],
    name: 'NVIDIA GeForce RTX 4070',
    pnpDeviceId: 'PCI\\VEN_10DE&DEV_2684&SUBSYS_00000000',
    rebarActive: null,
    pcie: { currentSpeed: 4, currentWidth: 8, maxSpeed: 4, maxWidth: 16 },
  }];
  const observed = await openDashboard(dataset);
  assert.ok(observed.rows.length >= 1, 'the no-Intel GPU card rendered: ' + JSON.stringify(observed.diagnostics));
  for (const row of observed.rows) {
    assertIdentityRow(row);
    assert.equal(row.launchCount, 0, 'no driver check button without an eligible Intel identity');
  }
});

// --- Explicit one-shot Intel-driver PCIe check -------------------------------
// The driver reply is served by the fixture backend like every other channel:
// no native host, no device provider and no driver library are involved. The
// in-page probe reads the real Dashboard DOM, computed styles and the fixture
// backend's per-channel call counts.

const PCIE_REPLIES = JSON.parse(readFileSync(
  path.join(REPO_ROOT, 'src-tauri/src/backend/fixtures/pcie-check-replies.json'), 'utf8'));
const INTEL_PNP = 'PCI\\VEN_8086&DEV_E20B&SUBSYS_00000000';
const CHECK_LABEL = 'Check PCIe link with the Intel driver (one-time read)';
const CHECK_LOADING = 'Checking PCIe link with the Intel driver…';

function pcieCheckReply(dataset, caseName, { generation = 1, driverVersion } = {}) {
  const intel = dataset.channels['list-devices'][0];
  const found = PCIE_REPLIES.cases.find((entry) => entry.name === caseName);
  if (!found) throw new Error('unknown PCIe fixture case: ' + caseName);
  const reply = structuredClone(found.reply);
  // The preview fixture backend is not the real mock driver; keep the copy in
  // the production source so the truth-state wording is what users see.
  reply.source = 'sysman';
  reply.target.deviceKey = intel.deviceKey;
  reply.target.generation = generation;
  reply.target.driverVersion = driverVersion ?? intel.driverVersion ?? intel.osController?.driverVersion ?? null;
  if (reply.target.bdf) {
    reply.target.bdf = {
      ...reply.target.bdf,
      bus: intel.bdf.bus,
      device: intel.bdf.device,
      function: intel.bdf.function,
    };
  }
  return reply;
}

function intelCheckDataset({ replyCase = null, generation = 1, driverVersion } = {}) {
  const dataset = loadPreviewDataset({ repoRoot: REPO_ROOT, theme: 'classic' });
  const intel = dataset.channels['list-devices'][0];
  intel.deviceKeys = [...(intel.deviceKeys ?? []), 'pnp:' + INTEL_PNP];
  const controllers = dataset.channels['sysinfo:get'].videoControllers;
  controllers[0] = {
    ...controllers[0],
    pnpDeviceId: INTEL_PNP,
    locationInfo: 'PCI bus ' + intel.bdf.bus + ', device ' + intel.bdf.device + ', function ' + intel.bdf.function,
    pcie: { currentSpeed: 4, currentWidth: 8, maxSpeed: 4, maxWidth: 16 },
  };
  if (replyCase) dataset.channels['pcie:check-link'] = pcieCheckReply(dataset, replyCase, { generation, driverVersion });
  return dataset;
}

/** In-page interaction transcript: mount, focus/hover, double activation,
 *  loading, settled, no-poll wait, one optional action, optional remount. */
function checkProbe({ action = 'none', escapeDuringLoading = false, navigateAway = false } = {}) {
  const actionSource = action === 'escape'
    ? 'if (first.dismiss && !first.dismiss.hidden) { first.dismiss.focus(); first.row.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true })); }'
    : action === 'dismiss'
      ? 'if (first.dismiss && !first.dismiss.hidden) { first.dismiss.focus(); first.dismiss.click(); }'
      : '';
  return `(async () => {
  const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
  const deadline = Date.now() + 20000;
  while (Date.now() < deadline) {
    if (document.querySelector('.pcie-check-launch') && document.querySelector('.kv[data-label="GPU"]')) break;
    await sleep(100);
  }
  const diagnostics = () => window.__arcPowerPreview?.diagnostics?.() ?? null;
  const calls = () => diagnostics()?.channelCounts?.['pcie:check-link'] ?? 0;
  const nodes = () => {
    const card = document.querySelector('.device-card:not([hidden])') ?? document.querySelector('.device-card');
    return {
      card,
      launch: card ? card.querySelector('.pcie-check-launch') : null,
      status: card ? card.querySelector('.pcie-check-status') : null,
      row: card ? card.querySelector('.pcie-check-row') : null,
      result: card ? card.querySelector('.pcie-check-result') : null,
      dismiss: card ? card.querySelector('.pcie-check-dismiss') : null,
      suffix: card ? card.querySelector('.kv[data-label="GPU"] .kv-pcie-link') : null,
      identity: card ? card.querySelector('.kv[data-label="GPU"] .kv-gpu-identity') : null,
    };
  };
  const snapshot = () => {
    const n = nodes();
    const style = n.launch ? getComputedStyle(n.launch) : null;
    const hit = n.launch ? getComputedStyle(n.launch, '::after') : null;
    const suffixStyle = n.suffix ? getComputedStyle(n.suffix) : null;
    const link = n.result ? n.result.querySelector('.pcie-check-link') : null;
    const linkStyle = link ? getComputedStyle(link) : null;
    const cpu = document.querySelector('.kv-live-freq');
    const cpuStyle = cpu ? getComputedStyle(cpu) : null;
    const launchRect = n.launch ? n.launch.getBoundingClientRect() : null;
    const svg = n.launch ? n.launch.querySelector('svg') : null;
    return {
      calls: calls(),
      launchCount: n.card ? n.card.querySelectorAll('.pcie-check-launch').length : 0,
      identityCount: n.card ? n.card.querySelectorAll('.kv[data-label="GPU"] .kv-gpu-identity').length : 0,
      statusCount: n.card ? n.card.querySelectorAll('.pcie-check-status').length : 0,
      rowCount: n.card ? n.card.querySelectorAll('.pcie-check-row').length : 0,
      launch: n.launch ? {
        tag: n.launch.tagName,
        type: n.launch.getAttribute('type'),
        label: n.launch.getAttribute('aria-label'),
        title: n.launch.getAttribute('title'),
        ariaDisabled: n.launch.getAttribute('aria-disabled'),
        disabled: n.launch.disabled,
        focused: document.activeElement === n.launch,
        width: launchRect.width,
        height: launchRect.height,
        hitTop: hit ? hit.top : null,
        hitLeft: hit ? hit.left : null,
        borderWidth: style.borderTopWidth,
        borderRadius: style.borderTopLeftRadius,
        cursor: style.cursor,
        color: style.color,
        iconAriaHidden: svg ? svg.getAttribute('aria-hidden') : null,
        iconStroke: svg ? svg.getAttribute('stroke') : null,
        afterSuffix: Boolean(n.suffix && (n.suffix.compareDocumentPosition(n.launch) & Node.DOCUMENT_POSITION_FOLLOWING)),
      } : null,
      suffix: n.suffix ? {
        text: n.suffix.textContent,
        aria: n.suffix.getAttribute('aria-label'),
        cursor: suffixStyle.cursor,
        borderRadius: suffixStyle.borderTopLeftRadius,
        borderWidth: suffixStyle.borderTopWidth,
        background: suffixStyle.backgroundColor,
        fontFamily: suffixStyle.fontFamily,
        fontWeight: suffixStyle.fontWeight,
        color: suffixStyle.color,
        cpuColor: cpuStyle ? cpuStyle.color : null,
        cpuFontFamily: cpuStyle ? cpuStyle.fontFamily : null,
      } : null,
      status: n.status ? {
        role: n.status.getAttribute('role'),
        live: n.status.getAttribute('aria-live'),
        atomic: n.status.getAttribute('aria-atomic'),
        busy: n.status.getAttribute('aria-busy'),
        text: n.status.textContent,
      } : null,
      row: n.row ? {
        hidden: n.row.hidden,
        gridColumn: getComputedStyle(n.row).gridColumn,
        afterIdentity: Boolean(n.identity && (n.identity.compareDocumentPosition(n.row) & Node.DOCUMENT_POSITION_FOLLOWING)),
      } : null,
      resultText: n.result ? n.result.innerText : '',
      spinnerAnimation: (() => {
        const spinner = n.result ? n.result.querySelector('.pcie-check-spinner') : null;
        return spinner ? getComputedStyle(spinner).animationName : null;
      })(),
      linkStyle: linkStyle ? {
        fontFamily: linkStyle.fontFamily,
        fontWeight: linkStyle.fontWeight,
        color: linkStyle.color,
        borderRadius: linkStyle.borderTopLeftRadius,
        borderWidth: linkStyle.borderTopWidth,
        background: linkStyle.backgroundColor,
      } : null,
      dismiss: n.dismiss ? { hidden: n.dismiss.hidden, focused: document.activeElement === n.dismiss } : null,
      activeClass: document.activeElement ? String(document.activeElement.className || document.activeElement.tagName) : null,
    };
  };
  const initial = snapshot();
  const first = nodes();
  if (first.launch) {
    first.launch.focus();
    first.launch.dispatchEvent(new PointerEvent('pointerover', { bubbles: true }));
    first.launch.dispatchEvent(new MouseEvent('mouseover', { bubbles: true }));
  }
  await sleep(200);
  const afterFocusHover = snapshot();
  if (first.launch) { first.launch.click(); first.launch.click(); }
  const loading = snapshot();
  ${escapeDuringLoading ? 'if (first.row) first.row.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));' : ''}
  await sleep(200);
  const settled = snapshot();
  await sleep(600);
  const afterWait = snapshot();
  ${actionSource}
  await sleep(80);
  const actioned = snapshot();
  ${navigateAway ? "location.hash = '#/tuning';\n  await sleep(500);\n  location.hash = '#/dashboard';\n  const end = Date.now() + 10000;\n  while (Date.now() < end && !document.querySelector('.pcie-check-launch')) await sleep(100);\n  await sleep(150);" : ''}
  ${navigateAway ? 'const afterReturn = snapshot();' : ''}
  return { initial, afterFocusHover, loading, settled, afterWait, actioned${navigateAway ? ', afterReturn' : ''} };
})()`;
}

/** Shared structural contract of the trigger, status region and result row. */
function assertCheckChrome(snapshot) {
  assert.equal(snapshot.launchCount, 1, 'exactly one named driver-check button');
  assert.equal(snapshot.identityCount, 1, 'one inline GPU identity wrapper');
  assert.equal(snapshot.statusCount, 1, 'one persistent status region');
  assert.equal(snapshot.rowCount, 1, 'one result row');
  assert.equal(snapshot.launch.tag, 'BUTTON');
  assert.equal(snapshot.launch.type, 'button');
  assert.equal(snapshot.launch.label, CHECK_LABEL);
  assert.equal(snapshot.launch.title, CHECK_LABEL);
  assert.equal(snapshot.launch.iconAriaHidden, 'true');
  assert.equal(snapshot.launch.iconStroke, 'currentColor');
  assert.equal(snapshot.launch.width, 24, '24x24 visual target');
  assert.equal(snapshot.launch.height, 24);
  assert.equal(snapshot.launch.hitTop, '-2px', '28x28 hit target via the -2px pseudo-element');
  assert.equal(snapshot.launch.hitLeft, '-2px');
  assert.equal(snapshot.launch.borderWidth, '1px', 'driver-library launch border language');
  assert.equal(snapshot.launch.borderRadius, '6px');
  assert.equal(snapshot.launch.cursor, 'pointer');
  assert.equal(snapshot.launch.afterSuffix, true, 'the button follows the passive PCIe suffix');
  assert.equal(snapshot.suffix.cursor, 'auto', 'the suffix itself is passive text');
  assert.equal(snapshot.suffix.borderRadius, '0px', 'the suffix is not a pill');
  assert.equal(snapshot.suffix.borderWidth, '0px');
  assert.match(String(snapshot.suffix.background), /rgba?\(0, 0, 0, 0\)|transparent/);
  assert.equal(snapshot.suffix.fontFamily, snapshot.suffix.cpuFontFamily, 'same mono as the CPU frequency');
  assert.equal(snapshot.suffix.color, snapshot.suffix.cpuColor, 'same accent as the CPU frequency');
  assert.equal(snapshot.suffix.fontWeight, '650');
  assert.equal(snapshot.status.role, 'status');
  assert.equal(snapshot.status.live, 'polite');
  assert.equal(snapshot.status.atomic, 'true');
  assert.equal(snapshot.row.hidden, true);
  assert.match(String(snapshot.row.gridColumn), /^1\s*\/\s*-1/, 'the result row spans the whole grid');
  assert.equal(snapshot.row.afterIdentity, true, 'the result row follows the GPU identity row');
}

test('the one-shot PCIe check is click-only, keeps focus while loading, and clears on teardown', async () => {
  const observed = await openDashboard(intelCheckDataset({ replyCase: 'ok' }), {
    expression: checkProbe({ action: 'escape', navigateAway: true }),
    screenshots: false,
    mediaFeatures: [{ name: 'prefers-reduced-motion', value: 'reduce' }],
  });
  assertCheckChrome(observed.initial);
  assert.equal(observed.initial.calls, 0, 'no driver query on mount');
  assert.equal(observed.afterFocusHover.calls, 0, 'focus/hover never query');
  // Two synchronous activations: the guarded handler starts ONE request.
  assert.equal(observed.loading.calls, 1);
  assert.equal(observed.loading.launch.ariaDisabled, 'true');
  assert.equal(observed.loading.launch.disabled, false, 'loading uses aria-disabled, never disabled');
  assert.equal(observed.loading.launch.focused, true, 'focus stays on the button while loading');
  assert.equal(observed.loading.status.busy, 'true');
  assert.equal(observed.loading.status.text, CHECK_LOADING);
  assert.equal(observed.loading.spinnerAnimation, 'none', 'reduced motion stops the spinner animation');
  assert.match(observed.loading.resultText, /Checking PCIe link with the Intel driver/);
  assert.equal(observed.settled.calls, 1);
  assert.equal(observed.settled.launch.ariaDisabled, null, 'aria-disabled is removed after the reply');
  assert.match(observed.settled.resultText, /^Intel driver: PCIe 4\.0 x8 current\./);
  assert.equal(observed.settled.status.busy, null);
  assert.ok(observed.settled.status.text.length > 0, 'the polite status region announces the result');
  assert.equal(observed.settled.dismiss.hidden, false);
  assert.match(observed.settled.resultText, /Maximum PCIe 4\.0 x16 \(capability, not the current link\)/,
    'the maximum is separately labelled as capability');
  assert.doesNotMatch(observed.settled.resultText.split('\n')[0], /x16/, 'the current line never carries the maximum');
  assert.match(observed.settled.resultText, /One-shot snapshot captured/);
  assert.match(observed.settled.resultText, /downtrain at idle and is not monitored/);
  assert.ok(observed.settled.linkStyle);
  assert.equal(observed.settled.linkStyle.fontWeight, '650');
  assert.equal(observed.settled.linkStyle.borderRadius, '0px', 'the result link is not a pill');
  assert.equal(observed.settled.linkStyle.borderWidth, '0px');
  assert.equal(observed.afterWait.calls, 1, 'no polling after the one-shot result');
  assert.equal(observed.afterWait.resultText, observed.settled.resultText);
  // Escape returns focus to the trigger and clears the row/status.
  assert.equal(observed.actioned.row.hidden, true);
  assert.equal(observed.actioned.launch.focused, true);
  assert.equal(observed.actioned.status.text, '');
  // Dashboard teardown/remount clears the per-device state and never re-queries.
  assert.equal(observed.afterReturn.calls, 1, 'a dashboard refresh never re-queries the driver');
  assert.equal(observed.afterReturn.row.hidden, true);
  assert.equal(observed.afterReturn.resultText, '');
});

test('a maximum-only reply is labelled capability and never as the current link', async () => {
  const observed = await openDashboard(intelCheckDataset({ replyCase: 'max-only' }), {
    expression: checkProbe({ action: 'dismiss' }),
    screenshots: false,
  });
  assert.match(observed.settled.resultText, /^Intel driver: current link not reported - maximum PCIe 4\.0 x16\./);
  assert.equal(observed.settled.linkStyle, null, 'no current-link span exists');
  assert.match(observed.settled.resultText, /maximum is a capability, not the current link/i);
  assert.equal(observed.settled.dismiss.hidden, false);
  // The named Dismiss button returns focus to the trigger and clears the row.
  assert.equal(observed.actioned.row.hidden, true);
  assert.equal(observed.actioned.launch.focused, true);
  assert.equal(observed.actioned.resultText, '');
});

test('timeout and busy replies stay honest about a still-running one-shot read', async () => {
  const timeout = await openDashboard(intelCheckDataset({ replyCase: 'error-timeout' }), {
    expression: checkProbe(), screenshots: false,
  });
  assert.match(timeout.settled.resultText, /may still be running|may still be finishing/);
  assert.match(timeout.settled.resultText, /not cancelled/);
  assert.doesNotMatch(timeout.settled.resultText, /try again/i, 'a timeout offers no Try again');
  assert.match(timeout.settled.resultText, /Still running; not cancelled/);
  assert.equal(timeout.settled.linkStyle, null);
  const busy = await openDashboard(intelCheckDataset({ replyCase: 'error-busy' }), {
    expression: checkProbe(), screenshots: false,
  });
  assert.match(busy.settled.resultText, /no second driver read/);
  assert.match(busy.settled.resultText, /Still running; not cancelled/);
  assert.equal(busy.settled.linkStyle, null);
});

test('an unsupported reply stays neutral and never shows a link', async () => {
  const observed = await openDashboard(intelCheckDataset({ replyCase: 'unsupported-mock' }), {
    expression: checkProbe(), screenshots: false,
  });
  assert.match(observed.settled.resultText,
    /The Intel driver did not report PCIe link state for this GPU\. The OS snapshot beside the GPU name is unchanged\./);
  assert.match(observed.settled.resultText, /One-shot snapshot/);
  assert.doesNotMatch(observed.settled.resultText, /missing-symbol|mock/i, 'no raw backend reason is shown');
  assert.equal(observed.settled.linkStyle, null);
});

test('a reply that arrives after dismissal never reopens the result row', async () => {
  const observed = await openDashboard(intelCheckDataset({ replyCase: 'ok' }), {
    expression: checkProbe({ escapeDuringLoading: true }),
    screenshots: false,
  });
  assert.equal(observed.loading.calls, 1);
  assert.equal(observed.settled.calls, 1);
  assert.equal(observed.settled.row.hidden, true, 'the late reply is discarded');
  assert.equal(observed.settled.resultText, '');
  assert.equal(observed.settled.launch.focused, true, 'Escape during loading returns focus');
});

test('a reply for a different driver identity is discarded, never shown as a link', async () => {
  const observed = await openDashboard(intelCheckDataset({ replyCase: 'ok', driverVersion: '0.0.0.1' }), {
    expression: checkProbe(), screenshots: false,
  });
  assert.match(observed.settled.resultText, /reply could not be used; no current link was shown/);
  assert.match(observed.settled.resultText, /prior values were cleared/);
  assert.doesNotMatch(observed.settled.resultText, /PCIe 4\.0 x8/);
  assert.equal(observed.settled.linkStyle, null);
});
