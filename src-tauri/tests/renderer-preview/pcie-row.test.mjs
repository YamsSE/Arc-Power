// Rendered Dashboard check for the VRAM-row PCIe pill.
//
// Mounts the REAL renderer in the preview harness: a fixture backend serves
// mocked dataset channels (no Tauri host, no device provider) and Microsoft
// Edge runs headless with software rasterisation (--headless --disable-gpu).
// Assertions run inside the page over the actual DOM, computed style and
// element rectangles. Screenshot evidence from this harness is labelled
// "MOCK — headless Edge preview fixture backend (not WebView2/native proof)".
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { REPO_ROOT, loadPreviewDataset } from './dataset.mjs';
import { stagePreview } from './stage.mjs';
import { startPreviewServer } from './server.mjs';
import {
  buildEdgeLaunchArgs, launchHeadlessEdge, locateEdge, stopEdgeProcess,
  validateCdpWebSocketUrl, waitForCdpPageTarget, waitForDevToolsActivePort,
} from './edge.mjs';

const MOCK_LABEL = 'MOCK \u2014 headless Edge preview fixture backend (not WebView2/native proof)';
const EXPECTED_OS_TEXT = 'PCIe 4.0 x8';
const EXPECTED_OS_TOOLTIP = 'Current: PCIe 4.0 x8. From the last system-info snapshot. The link may downtrain at idle and is not polled live.';
const EXPECTED_X16_TEXT = 'PCIe 4.0 x16';
const EXPECTED_X16_TOOLTIP = 'Current: PCIe 4.0 x16. From the last system-info snapshot. The link may downtrain at idle and is not polled live.';
const EXPECTED_DRIVER_TEXT = 'PCIe 3.0 x8';
const EXPECTED_DRIVER_TOOLTIP = 'Intel driver reports PCIe 3.0 x8 (link status: unknown). One-shot snapshot. It is not polled live.';
const EXPECTED_UNKNOWN_TEXT = 'PCIe -';
// Gen1 is allowed in this existing unknown reason, not in the visible pill label.
const EXPECTED_UNKNOWN_TOOLTIP = 'The reported PCIe link is an unconfirmed Gen1 x1 and was not shown.';
const FORBIDDEN_PCIE_DISPLAY_TEXT = /max|maximum|capability|bandwidth|GB\/s|theoretical/i;
const FUSCHIA = 'rgb(232, 121, 249)';
const LIGHT_FUSCHIA = 'rgb(162, 28, 175)';
const DARK_THEMES = ['classic', 'dark', 'midnight', 'red', 'yellow'];
const ALL_THEMES = ['classic', 'dark', 'midnight', 'light', 'red', 'yellow'];
const CHECK_CHROME_SELECTOR = '[class*="pcie-check"], [data-pcie-check-launch], [data-pcie-check-row], [data-pcie-check-result], [data-pcie-check-dismiss], [data-pcie-check-status]';
const INTEL_PNP = 'PCI\\VEN_8086&DEV_E20B&SUBSYS_00000000';
const DEFAULT_VIEWPORT = { width: 1280, height: 900 };
const VIEWPORTS = [
  { width: 1280, height: 900 },
  { width: 760, height: 900 },
  { width: 360, height: 800 },
];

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

async function pageEvaluate(cdp, expression) {
  const evaluated = await cdp.send('Runtime.evaluate', {
    expression, awaitPromise: true, returnByValue: true,
  });
  if (evaluated.exceptionDetails) {
    throw new Error('In-page probe failed: ' + JSON.stringify(evaluated.exceptionDetails));
  }
  return evaluated.result?.value;
}

const PROBE_EXPRESSION = `
(async () => {
  const deadline = Date.now() + 20000;
  const ready = () => document.querySelector('.device-card .kv[data-label="GPU"]')
    && document.querySelector('.kv[data-label="VRAM"] .dashboard-vram-value')
    && document.querySelector('.kv-live-freq');
  while (Date.now() < deadline && !ready()) await new Promise((resolve) => setTimeout(resolve, 50));
  await new Promise((resolve) => setTimeout(resolve, 150));
  const diagnostics = () => window.__arcPowerPreview?.diagnostics?.() ?? null;
  const FORBIDDEN = ${FORBIDDEN_PCIE_DISPLAY_TEXT};
  const chromeSelector = ${JSON.stringify(CHECK_CHROME_SELECTOR)};
  const rectOf = (node) => {
    if (!node) return null;
    const rect = node.getBoundingClientRect();
    return { left: rect.left, right: rect.right, top: rect.top, bottom: rect.bottom, width: rect.width, height: rect.height };
  };
  const inside = (inner, outer) => Boolean(inner && outer
    && inner.left >= outer.left - 1 && inner.right <= outer.right + 1
    && inner.top >= outer.top - 1 && inner.bottom <= outer.bottom + 1);
  const collectCard = (card) => {
    const gpuRow = card.querySelector('.kv[data-label="GPU"]');
    const vramRow = card.querySelector('.kv[data-label="VRAM"]');
    const value = vramRow ? vramRow.querySelector(':scope > .dashboard-vram-value') : null;
    const pill = value ? value.querySelector(':scope > .pcie-pill') : null;
    const gpuDirectSpans = gpuRow ? [...gpuRow.children].filter((node) => node.tagName === 'SPAN') : [];
    const gpuName = gpuRow ? gpuRow.querySelector(':scope > .kv-gpu-name') : null;
    const valueChildren = value ? [...value.children].map((node) => ({
      tag: node.tagName,
      cls: node.className,
      text: node.textContent,
    })) : [];
    const pillStyle = pill ? getComputedStyle(pill) : null;
    const valueStyle = value ? getComputedStyle(value) : null;
    const cardRect = rectOf(card);
    const valueRect = rectOf(value);
    const pillRect = rectOf(pill);
    const title = pill ? pill.getAttribute('title') : null;
    const aria = pill ? pill.getAttribute('aria-label') : null;
    const textAndTooltip = pill
      ? [pill.textContent ?? '', title ?? '', aria ?? ''].join(' ')
      : '';
    return {
      hidden: Boolean(card.hidden),
      deviceKey: card.dataset.deviceKey ?? null,
      gpuRow: {
        directSpanCount: gpuDirectSpans.length,
        directSpanClasses: gpuDirectSpans.map((node) => node.className),
        childCount: gpuRow ? gpuRow.children.length : 0,
        nameTag: gpuName ? gpuName.tagName : null,
        nameClass: gpuName ? gpuName.className : null,
        nameText: gpuName ? gpuName.textContent : null,
        text: gpuRow ? gpuRow.textContent : null,
        identityCount: gpuRow ? gpuRow.querySelectorAll('.kv-gpu-identity').length : 0,
        legacySuffixCount: gpuRow ? gpuRow.querySelectorAll('.kv-pcie-link').length : 0,
      },
      vramRow: {
        directSpanCount: vramRow ? [...vramRow.children].filter((node) => node.tagName === 'SPAN').length : 0,
        valueCount: vramRow ? vramRow.querySelectorAll(':scope > .dashboard-vram-value').length : 0,
        valueClass: value ? value.className : null,
        valueChildCount: valueChildren.length,
        valueChildren,
        separatorCount: card.querySelectorAll('.dashboard-vram-separator').length,
        pillCount: card.querySelectorAll('.pcie-pill').length,
        legacySuffixCount: card.querySelectorAll('.kv-pcie-link').length,
        rebarPillCount: card.querySelectorAll('.rebar-pill').length,
        valueFlexWrap: valueStyle ? valueStyle.flexWrap : null,
        valueRowGap: valueStyle ? valueStyle.rowGap : null,
        valueColumnGap: valueStyle ? valueStyle.columnGap : null,
      },
      pill: pill ? {
        tag: pill.tagName,
        class: pill.className,
        text: pill.textContent,
        title,
        aria,
        titleEqualsAria: title !== null && title === aria,
        tabindexAttr: pill.getAttribute('tabindex'),
        tabIndex: pill.tabIndex,
        offsetHeight: pill.offsetHeight,
        rect: pillRect,
        cardRect,
        valueRect,
        insideCard: inside(pillRect, cardRect),
        insideValue: inside(pillRect, valueRect),
        insideViewportX: Boolean(pillRect && pillRect.left >= -1 && pillRect.right <= innerWidth + 1),
        forbidden: FORBIDDEN.test(textAndTooltip),
        style: {
          display: pillStyle.display,
          color: pillStyle.color,
          backgroundColor: pillStyle.backgroundColor,
          borderStyle: pillStyle.borderTopStyle,
          borderColor: pillStyle.borderTopColor,
          borderRadius: pillStyle.borderTopLeftRadius,
          boxShadow: pillStyle.boxShadow,
          transitionDuration: pillStyle.transitionDuration,
          whiteSpace: pillStyle.whiteSpace,
          minHeight: pillStyle.minHeight,
          padding: pillStyle.padding,
          fontSize: pillStyle.fontSize,
          fontWeight: pillStyle.fontWeight,
        },
      } : null,
    };
  };
  const reference = document.createElement('span');
  reference.style.cssText = 'position:absolute;visibility:hidden;color:var(--text-muted);background-color:var(--bg-inset);border-color:var(--border-strong);';
  document.body.append(reference);
  const referenceStyle = getComputedStyle(reference);
  const tokenColors = {
    textMuted: referenceStyle.color,
    bgInset: referenceStyle.backgroundColor,
    borderStrong: referenceStyle.borderTopColor,
  };
  reference.remove();
  const cards = [...document.querySelectorAll('.device-card')];
  const visible = document.querySelector('.device-card:not([hidden])') ?? cards[0] ?? null;
  return {
    hash: location.hash,
    theme: document.documentElement.dataset.theme ?? null,
    viewport: { width: innerWidth, height: innerHeight, dpr: devicePixelRatio },
    cardCount: cards.length,
    visibleCard: visible ? collectCard(visible) : null,
    cards: cards.map(collectCard),
    tokenColors,
    chromeCount: document.querySelectorAll(chromeSelector).length,
    checkCalls: diagnostics()?.channelCounts?.['pcie:check-link'] ?? 0,
    checkCopy: /Check PCIe link|Checking PCIe link|Dismiss PCIe link result/.test(document.body.innerText || ''),
    dialogs: document.querySelectorAll('.modal, [role=dialog]').length,
    focusablePillControlCount: document.querySelectorAll('button.pcie-pill, a.pcie-pill, .pcie-pill[tabindex]').length,
    previewDiagnostics: diagnostics(),
    bootErrors: window.__pcieProbeErrors ?? [],
    overflow: {
      docClientWidth: document.documentElement.clientWidth,
      docScrollWidth: document.documentElement.scrollWidth,
      bodyClientWidth: document.body.clientWidth,
      bodyScrollWidth: document.body.scrollWidth,
    },
  };
})()
`;

const THEME_MATRIX_EXPRESSION = `
(async () => {
  const themes = ${JSON.stringify(ALL_THEMES)};
  const original = document.documentElement.dataset.theme;
  const card = document.querySelector('.device-card:not([hidden])') ?? document.querySelector('.device-card');
  const pill = card
    ? card.querySelector('.kv[data-label="VRAM"] .dashboard-vram-value > .pcie-pill')
    : null;
  const out = {};
  for (const theme of themes) {
    document.documentElement.dataset.theme = theme;
    await new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => setTimeout(resolve, 30))));
    const style = pill ? getComputedStyle(pill) : null;
    const ref = document.createElement('span');
    ref.style.cssText = 'position:absolute;visibility:hidden;color:var(--text-muted);background-color:var(--bg-inset);border-color:var(--border-strong);';
    document.body.append(ref);
    const refStyle = getComputedStyle(ref);
    out[theme] = {
      found: Boolean(pill),
      pill: style ? {
        color: style.color,
        backgroundColor: style.backgroundColor,
        borderStyle: style.borderTopStyle,
        borderColor: style.borderTopColor,
        borderRadius: style.borderTopLeftRadius,
        boxShadow: style.boxShadow,
      } : null,
      offsetHeight: pill ? pill.offsetHeight : null,
      tokens: {
        textMuted: refStyle.color,
        bgInset: refStyle.backgroundColor,
        borderStrong: refStyle.borderTopColor,
      },
    };
    ref.remove();
  }
  document.documentElement.dataset.theme = original ?? '';
  return out;
})()
`;

const SESSION_PROBE_EXPRESSION = `
(async () => {
  const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
  const deadline = Date.now() + 20000;
  const diagnostics = () => window.__arcPowerPreview?.diagnostics?.() ?? null;
  const calls = () => diagnostics()?.channelCounts?.['pcie:check-link'] ?? 0;
  const ready = () => document.querySelector('.device-card .kv[data-label="GPU"]')
    && document.querySelector('.kv[data-label="VRAM"] .dashboard-vram-value')
    && document.querySelector('.kv-live-freq');
  while (Date.now() < deadline && !ready()) await sleep(50);
  const card = () => document.querySelector('.device-card:not([hidden])') ?? document.querySelector('.device-card');
  const vramRow = () => card()?.querySelector('.kv[data-label="VRAM"]') ?? null;
  const value = () => vramRow()?.querySelector(':scope > .dashboard-vram-value') ?? null;
  const pill = () => value()?.querySelector(':scope > .pcie-pill') ?? null;
  const snap = () => {
    const currentCard = card();
    const currentVram = vramRow();
    const currentValue = value();
    const currentPill = pill();
    const gpuRow = currentCard ? currentCard.querySelector('.kv[data-label="GPU"]') : null;
    const valueChildren = currentValue ? [...currentValue.children].map((node) => ({
      tag: node.tagName, cls: node.className, text: node.textContent,
    })) : [];
    const style = currentPill ? getComputedStyle(currentPill) : null;
    const title = currentPill ? currentPill.getAttribute('title') : null;
    const aria = currentPill ? currentPill.getAttribute('aria-label') : null;
    return {
      calls: calls(),
      chrome: document.querySelectorAll(${JSON.stringify(CHECK_CHROME_SELECTOR)}).length,
      checkCopy: /Check PCIe link|Checking PCIe link|Dismiss PCIe link result/.test(document.body.innerText || ''),
      dialogs: document.querySelectorAll('.modal, [role=dialog]').length,
      gpuDirectSpanCount: gpuRow ? [...gpuRow.children].filter((node) => node.tagName === 'SPAN').length : null,
      gpuIdentityCount: currentCard ? currentCard.querySelectorAll('.kv-gpu-identity').length : null,
      gpuLegacySuffixCount: currentCard ? currentCard.querySelectorAll('.kv-pcie-link').length : null,
      valueDirectSpanCount: currentVram ? [...currentVram.children].filter((node) => node.tagName === 'SPAN').length : null,
      valueChildCount: valueChildren.length,
      valueChildren,
      pillCount: currentCard ? currentCard.querySelectorAll('.pcie-pill').length : null,
      pillTag: currentPill ? currentPill.tagName : null,
      pillClass: currentPill ? currentPill.className : null,
      pillText: currentPill ? currentPill.textContent : null,
      pillTitle: title,
      pillAria: aria,
      titleEqualsAria: title !== null && title === aria,
      pillTabindexAttr: currentPill ? currentPill.getAttribute('tabindex') : null,
      pillTabIndex: currentPill ? currentPill.tabIndex : null,
      pillColor: style ? style.color : null,
      pillBorderStyle: style ? style.borderTopStyle : null,
      pillBoxShadow: style ? style.boxShadow : null,
      pillOffsetHeight: currentPill ? currentPill.offsetHeight : null,
      pillActive: currentPill ? document.activeElement === currentPill : null,
      bridgeMethod: typeof window.arcPower?.pcieCheckLink,
    };
  };
  while (Date.now() < deadline && !(pill() && pill().classList.contains('status-unknown'))) await sleep(20);
  const initialValue = value();
  const initialPill = pill();
  const initial = snap();
  while (Date.now() < deadline && !(pill() && pill().textContent === ${JSON.stringify(EXPECTED_DRIVER_TEXT)})) await sleep(20);
  const afterDriverValue = value();
  const afterDriverPill = pill();
  const afterDriver = snap();
  const valueSameNode = Boolean(initialValue && initialValue === afterDriverValue);
  const pillReplaced = Boolean(initialPill && afterDriverPill && initialPill !== afterDriverPill);
  const singlePillWrapper = Boolean(initialValue && afterDriverValue
    && initialValue.querySelectorAll('.pcie-pill').length === 1
    && afterDriverValue.querySelectorAll('.pcie-pill').length === 1);
  if (card()) {
    card().tabIndex = -1;
    card().focus();
  }
  if (afterDriverPill) {
    afterDriverPill.dispatchEvent(new PointerEvent('pointerover', { bubbles: true }));
    afterDriverPill.dispatchEvent(new MouseEvent('mouseover', { bubbles: true }));
    afterDriverPill.click();
  }
  await sleep(250);
  const afterInteraction = snap();
  await sleep(600);
  const afterIdle = snap();
  location.hash = '#/tuning';
  await sleep(500);
  const tuningCalls = calls();
  location.hash = '#/dashboard';
  while (Date.now() < deadline && !(pill() && pill().textContent === ${JSON.stringify(EXPECTED_DRIVER_TEXT)})) await sleep(30);
  await sleep(200);
  const afterRemount = snap();
  await sleep(1000);
  const afterNoPollWait = snap();
  return {
    initial, afterDriver, valueSameNode, pillReplaced, singlePillWrapper,
    afterInteraction, afterIdle, tuningCalls, afterRemount, afterNoPollWait,
  };
})()
`;

async function openDashboard(dataset, {
  viewports = [DEFAULT_VIEWPORT],
  expression = PROBE_EXPRESSION,
  delayPcieCheckMs = 0,
  screenshot = false,
} = {}) {
  const root = await fs.mkdtemp(path.join(os.tmpdir(), 'arc-power-pcie-pill-'));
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
    const initialViewport = viewports[0];
    const launchArgs = buildEdgeLaunchArgs({
      profileDir, windowSize: initialViewport,
    });
    assert.ok(launchArgs.includes('--headless'));
    assert.ok(launchArgs.includes('--disable-gpu'));
    const launched = launchHeadlessEdge({ edgePath, profileDir, windowSize: initialViewport });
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
    const delayHook = delayPcieCheckMs > 0 ? `
      (() => {
        const realDefine = Object.defineProperty;
        Object.defineProperty = function (target, prop, descriptor) {
          if (target === window && prop === 'arcPower' && descriptor
              && descriptor.value && typeof descriptor.value.pcieCheckLink === 'function') {
            Object.defineProperty = realDefine;
            const original = descriptor.value.pcieCheckLink;
            const wrapped = (request) => {
              const started = Date.now();
              const originalPromise = Promise.resolve(original(request));
              return new Promise((resolve, reject) => {
                originalPromise.then((value) => {
                  const remaining = Math.max(0, ${delayPcieCheckMs} - (Date.now() - started));
                  setTimeout(() => resolve(value), remaining);
                }, (error) => {
                  const remaining = Math.max(0, ${delayPcieCheckMs} - (Date.now() - started));
                  setTimeout(() => reject(error), remaining);
                });
              });
            };
            const clone = { ...descriptor.value, pcieCheckLink: wrapped };
            Object.freeze(clone);
            return realDefine.call(Object, target, prop, { ...descriptor, value: clone });
          }
          return realDefine.call(Object, target, prop, descriptor);
        };
      })();
    ` : '';
    await cdp.send('Page.addScriptToEvaluateOnNewDocument', { source:
      'window.__pcieProbeErrors = []; window.addEventListener("error", (event) => window.__pcieProbeErrors.push(String(event.message))); window.addEventListener("unhandledrejection", (event) => window.__pcieProbeErrors.push("rejection: " + String(event.reason)));' + delayHook });
    await cdp.send('Emulation.setDeviceMetricsOverride', {
      ...initialViewport, deviceScaleFactor: 1, mobile: false,
    });
    await cdp.send('Page.navigate', { url: server.baseUrl + '/renderer/index.html?previewTheme=' + encodeURIComponent(dataset.theme) + '#/dashboard' });
    const ready = await pageEvaluate(cdp, `(async () => {
      const deadline = Date.now() + 20000;
      while (Date.now() < deadline) {
        if (document.querySelector('.device-card .kv[data-label="GPU"]')
            && document.querySelector('.kv[data-label="VRAM"] .dashboard-vram-value')
            && document.querySelector('.kv-live-freq')) return true;
        await new Promise((resolve) => setTimeout(resolve, 50));
      }
      return false;
    })()`);
    if (!ready) throw new Error('dashboard did not become ready');
    const results = [];
    let screenshotData = null;
    for (const viewport of viewports) {
      await cdp.send('Emulation.setDeviceMetricsOverride', {
        width: viewport.width, height: viewport.height, deviceScaleFactor: 1, mobile: false,
      });
      await pageEvaluate(cdp, 'new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => setTimeout(() => resolve(true), 120))))');
      const value = await pageEvaluate(cdp, expression);
      results.push({ viewport, value });
      if (screenshot && viewports.length === 1) {
        const full = await cdp.send('Page.captureScreenshot', { format: 'png', fromSurface: true, captureBeyondViewport: false });
        const scrolled = await pageEvaluate(cdp, `(() => {
          const card = document.querySelector('.device-card:not([hidden])') ?? document.querySelector('.device-card');
          const pill = card ? card.querySelector('.kv[data-label="VRAM"] .dashboard-vram-value > .pcie-pill') : null;
          if (!card || !pill) return false;
          card.scrollIntoView({ block: 'start' });
          window.scrollBy(0, -24);
          const r = pill.getBoundingClientRect();
          if (r.top < 0 || r.bottom > innerHeight) pill.scrollIntoView({ block: 'center', inline: 'nearest' });
          return true;
        })()`);
        if (!scrolled) throw new Error('the PCIe pill could not be scrolled into view');
        await pageEvaluate(cdp, 'new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => setTimeout(() => resolve(true), 120))))');
        const detail = await cdp.send('Page.captureScreenshot', { format: 'png', fromSurface: true, captureBeyondViewport: false });
        const visibility = await pageEvaluate(cdp, `(() => {
          const card = document.querySelector('.device-card:not([hidden])') ?? document.querySelector('.device-card');
          const pill = card ? card.querySelector('.kv[data-label="VRAM"] .dashboard-vram-value > .pcie-pill') : null;
          if (!card || !pill) return null;
          const r = pill.getBoundingClientRect();
          const c = card.getBoundingClientRect();
          return {
            text: pill.textContent, top: r.top, bottom: r.bottom, left: r.left, right: r.right,
            cardRight: c.right, viewport: [innerWidth, innerHeight],
          };
        })()`);
        screenshotData = {
          label: MOCK_LABEL,
          fullBase64: full.data,
          detailBase64: detail.data,
          visibility,
        };
      }
    }
    return { results, screenshot: screenshotData, requests: server.requests.slice(0, 60) };
  } finally {
    await cleanup();
  }
}

function assertGpuRowNameOnly(card, message) {
  assert.ok(card, message + ': card exists');
  assert.equal(card.gpuRow.directSpanCount, 1, message + ': GPU row has exactly ONE direct span');
  assert.deepEqual(card.gpuRow.directSpanClasses, ['kv-gpu-name'], message + ': direct span is kv-gpu-name');
  assert.equal(card.gpuRow.childCount, 1, message + ': GPU row contains only the name span');
  assert.equal(card.gpuRow.nameTag, 'SPAN', message + ': GPU name is a span');
  assert.equal(card.gpuRow.nameClass, 'kv-gpu-name');
  assert.ok(String(card.gpuRow.nameText ?? '').length > 0, message + ': GPU name is present');
  assert.equal(card.gpuRow.identityCount, 0, message + ': no .kv-gpu-identity wrapper');
  assert.equal(card.gpuRow.legacySuffixCount, 0, message + ': no .kv-pcie-link suffix');
  assert.doesNotMatch(String(card.gpuRow.text), /@|PCIe/i, message + ': GPU row is the name only');
}

function assertVramSkeleton(card, { expectPill, message }) {
  assert.equal(card.vramRow.directSpanCount, 1, message + ': VRAM row has exactly ONE direct span');
  assert.equal(card.vramRow.valueCount, 1, message + ': one .dashboard-vram-value wrapper');
  assert.match(String(card.vramRow.valueClass), /dashboard-vram-value/, message + ': value class');
  assert.equal(card.vramRow.separatorCount, 0, message + ': no separator span');
  assert.equal(card.vramRow.legacySuffixCount, 0, message + ': no legacy .kv-pcie-link');
  assert.equal(card.vramRow.valueFlexWrap, 'wrap', message + ': VRAM value wraps');
  assert.equal(card.vramRow.valueRowGap, '4px', message + ': row-gap 4px');
  assert.equal(card.vramRow.valueColumnGap, '6px', message + ': column gap 6px');
  const children = card.vramRow.valueChildren;
  assert.equal(children[0].tag, 'SPAN', message + ': first child is the VRAM text span');
  assert.doesNotMatch(children[0].cls, /rebar-pill|pcie-pill/, message + ': first child is text only');
  assert.ok(String(children[0].text ?? '').length > 0, message + ': VRAM text present');
  assert.equal(children[1].tag, 'SPAN', message + ': second child is ReBAR span');
  assert.match(children[1].cls, /(?:^|\s)rebar-pill(?:\s|$)/, message + ': second child is the ReBAR pill');
  const pills = card.vramRow.pillCount;
  if (expectPill) {
    assert.equal(card.vramRow.valueChildCount, 3, message + ': children are [VRAM text, ReBAR pill, PCIe pill]');
    assert.equal(pills, 1, message + ': exactly one .pcie-pill in the card');
    assert.equal(children[2].tag, 'SPAN', message + ': third child is the PCIe pill span');
    assert.match(children[2].cls, /(?:^|\s)pcie-pill(?:\s|$)/, message + ': third child carries .pcie-pill');
    assert.equal(children[2].cls, card.pill.class, message + ': pill class matches child');
    assert.equal(children[2].text, card.pill.text, message + ': pill text matches child');
  } else {
    assert.equal(card.vramRow.valueChildCount, 2, message + ': integrated unknown omits the PCIe pill');
    assert.equal(pills, 0, message + ': no .pcie-pill in the card');
    assert.equal(card.pill, null, message + ': pill model is null');
  }
  assert.equal(card.vramRow.rebarPillCount >= 1, true, message + ': ReBAR pill remains');
}

function assertPillGeometry(pill, message) {
  assert.equal(pill.tag, 'SPAN', message + ': pill is a span, not a button');
  assert.equal(pill.tabindexAttr, null, message + ': no tabindex attribute');
  assert.equal(pill.tabIndex, -1, message + ': not in the tab order');
  assert.match(pill.style.display, /^(?:inline-)?flex$/, message + ': inline-flex pill (blockified as a flex item)');
  assert.equal(pill.style.whiteSpace, 'nowrap', message + ': text never breaks inside the pill');
  assert.equal(pill.style.boxShadow, 'none', message + ': no glow/shadow');
  assert.equal(pill.style.transitionDuration, '0s', message + ': no transition');
  assert.equal(pill.style.minHeight, '18px', message + ': supporting-grid min-height 18px');
  assert.equal(pill.style.padding, '2px 6px', message + ': supporting-grid padding 2px 6px');
  assert.equal(pill.style.fontSize, '10px', message + ': supporting-grid font-size 10px');
  assert.equal(pill.style.fontWeight, '650', message + ': pill weight 650');
  assert.ok(pill.offsetHeight <= 20, message + ': pill height <= 20px, got ' + pill.offsetHeight);
  const radius = Number.parseFloat(pill.style.borderRadius);
  assert.ok(Number.isFinite(radius) && radius >= pill.offsetHeight / 2,
    message + ': capsule radius ' + pill.style.borderRadius + ' >= height/2 (' + pill.offsetHeight / 2 + ')');
  assert.equal(pill.insideCard, true, message + ': pill stays inside the card');
  assert.equal(pill.insideValue, true, message + ': pill stays inside the VRAM value wrapper');
  assert.equal(pill.insideViewportX, true, message + ': pill stays within the viewport horizontally');
  assert.doesNotMatch(pill.text, /@/, message + ': no @ prefix');
  assert.doesNotMatch(pill.text, /gen/i, message + ': no Gen prefix in the visible label');
  assert.doesNotMatch(pill.text, FORBIDDEN_PCIE_DISPLAY_TEXT, message + ': no forbidden pill text');
  assert.doesNotMatch(String(pill.title), FORBIDDEN_PCIE_DISPLAY_TEXT, message + ': no forbidden title');
  assert.doesNotMatch(String(pill.aria), FORBIDDEN_PCIE_DISPLAY_TEXT, message + ': no forbidden aria');
  assert.equal(pill.forbidden, false, message + ': in-page forbidden regex');
}

function assertPill(pill, { state, text, tooltip, message }) {
  assert.ok(pill, message + ': pill exists');
  assert.equal(pill.class, 'pcie-pill status-' + state, message + ': exact state class');
  assert.equal(pill.text, text, message + ': exact label text');
  assert.equal(pill.title, tooltip, message + ': exact tooltip');
  assert.equal(pill.aria, tooltip, message + ': exact aria-label');
  assert.equal(pill.titleEqualsAria, true, message + ': title == aria-label always');
  assert.equal(pill.style.borderStyle, state === 'known' ? 'solid' : 'dashed', message + ': border style');
  assertPillGeometry(pill, message);
}

function assertCleanDiagnostics(observed, { expectedCalls, message }) {
  assert.equal(observed.chromeCount, 0, message + ': no .pcie-check-* chrome');
  assert.equal(observed.checkCalls, expectedCalls, message + ': pcie:check-link call count');
  assert.equal(observed.checkCopy, false, message + ': no one-shot driver-check copy');
  assert.equal(observed.dialogs, 0, message + ': no PCIe dialog');
  assert.equal(observed.focusablePillControlCount, 0, message + ': pill is never a focusable control');
  assert.deepEqual(
    (observed.previewDiagnostics?.errors ?? []).filter((entry) => /pcie/i.test(String(entry))),
    [],
    message + ': no PCIe fixture channel errors',
  );
  assert.deepEqual(observed.bootErrors ?? [], [], message + ': no renderer errors');
}

function assertNoHorizontalOverflow(observed, message) {
  assert.ok(observed.overflow.docScrollWidth <= observed.overflow.docClientWidth,
    message + ': doc scrollWidth <= clientWidth');
  assert.ok(observed.overflow.bodyScrollWidth <= observed.overflow.bodyClientWidth,
    message + ': body scrollWidth <= clientWidth');
}

/** Eligible discrete Intel B580 fixture row plus an OS PCIe snapshot. */
function eligibleIntelDataset(osPcie, { theme = 'classic', integrated = false, singleDevice = false } = {}) {
  const dataset = loadPreviewDataset({ repoRoot: REPO_ROOT, theme });
  const intel = dataset.channels['list-devices'][0];
  intel.deviceKeys = [...(intel.deviceKeys ?? []), 'pnp:' + INTEL_PNP];
  if (integrated) intel.integrated = true;
  if (singleDevice) dataset.channels['list-devices'] = [intel];
  const controllers = dataset.channels['sysinfo:get'].videoControllers;
  controllers[0] = {
    ...controllers[0],
    pnpDeviceId: INTEL_PNP,
    locationInfo: 'PCI bus ' + intel.bdf.bus + ', device ' + intel.bdf.device + ', function ' + intel.bdf.function,
    pcie: osPcie,
  };
  return { dataset, intel };
}

/** One-shot driver reply fixture: kind status with a current 3x8 link and max 4x8. */
function driverStatusReply(intel, overrides = {}) {
  return {
    v: 1,
    kind: 'status',
    target: {
      deviceKey: intel.deviceKey,
      bdf: { domain: null, bus: intel.bdf.bus, device: intel.bdf.device, function: intel.bdf.function },
      driverVersion: intel.driverVersion,
      generation: 1,
    },
    current: { gen: 3, width: 8 },
    max: { gen: 4, width: 8 },
    status: 'unknown',
    reason: null,
    source: 'sysman',
    snapshot: true,
    capturedAt: 1700000000000,
    ...overrides,
  };
}

test('the real Dashboard renders the VRAM PCIe pill, keeps the GPU name only, and prefers the OS snapshot', async () => {
  const { dataset, intel } = eligibleIntelDataset({
    currentSpeed: 4, currentWidth: 8, maxSpeed: 4, maxWidth: 16,
  });
  // A valid driver reply is registered too: the OS snapshot must win while the
  // one automatic one-shot call is still made.
  dataset.channels['pcie:check-link'] = driverStatusReply(intel);
  const observed = await openDashboard(dataset, { screenshot: true });
  const result = observed.results[0].value;
  assert.ok(result.visibleCard, 'a visible GPU card rendered: ' + JSON.stringify(result.previewDiagnostics));
  assert.equal(result.theme, 'classic');
  assert.deepEqual(result.viewport, { width: 1280, height: 900, dpr: 1 });
  assertCleanDiagnostics(result, { expectedCalls: 1, message: 'OS-priority mount' });
  assertNoHorizontalOverflow(result, 'OS-priority mount');
  const card = result.visibleCard;
  assertGpuRowNameOnly(card, 'OS-priority card');
  assertVramSkeleton(card, { expectPill: true, message: 'OS-priority card' });
  assertPill(card.pill, {
    state: 'known', text: EXPECTED_OS_TEXT, tooltip: EXPECTED_OS_TOOLTIP, message: 'OS-priority pill',
  });
  assert.equal(card.pill.style.color, FUSCHIA, 'known pill uses the dark-theme fuchsia');
  assert.notEqual(card.pill.style.backgroundColor, 'rgba(0, 0, 0, 0)', 'known pill has a tinted background');
  assert.notEqual(card.pill.style.borderColor, 'rgba(0, 0, 0, 0)', 'known pill has a mixed border');
  assert.doesNotMatch(card.pill.text, /x16/i, 'the higher OS maximum is never shown');
  for (const other of result.cards) {
    assert.equal(other.gpuRow.directSpanCount, 1, 'every GPU row has one direct span');
    assert.equal(other.gpuRow.identityCount, 0, 'every GPU row has no wrapper');
    assert.equal(other.gpuRow.legacySuffixCount, 0, 'every GPU row has no inline suffix');
  }
  // Keep the rendered evidence: new capture names, never overwrite old files.
  assert.ok(observed.screenshot, 'screenshot captured');
  assert.equal(observed.screenshot.label, MOCK_LABEL);
  const artifactsDir = path.resolve(REPO_ROOT, 'artifacts');
  await fs.mkdir(artifactsDir, { recursive: true });
  const previewPath = path.join(artifactsDir, 'pcie-pill-dashboard-preview.png');
  let previewExists = true;
  try { await fs.access(previewPath); } catch { previewExists = false; }
  if (!previewExists) await fs.writeFile(previewPath, Buffer.from(observed.screenshot.fullBase64, 'base64'));
  const previewPng = await fs.readFile(previewPath);
  assert.deepEqual([...previewPng.subarray(0, 8)], [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a], 'PNG signature');
  assert.equal(previewPng.readUInt32BE(16), 1280, 'preview PNG width');
  assert.equal(previewPng.readUInt32BE(20), 900, 'preview PNG height');
  assert.ok(previewPng.length > 10000, 'the screenshot is a real PNG capture');
  const visibility = observed.screenshot.visibility;
  assert.ok(visibility, 'the scrolled detail view reports the pill');
  assert.equal(visibility.text, EXPECTED_OS_TEXT, 'the detail view shows the exact pill text');
  assert.ok(visibility.top >= 0 && visibility.bottom <= visibility.viewport[1],
    'the PCIe pill is fully inside the captured viewport: ' + JSON.stringify(visibility));
  assert.ok(visibility.left >= 0 && visibility.right <= visibility.viewport[0], JSON.stringify(visibility));
  assert.ok(visibility.right <= visibility.cardRight + 1, 'the pill stays inside the card');
  const detailPath = path.join(artifactsDir, 'pcie-pill-dashboard-detail.png');
  let detailExists = true;
  try { await fs.access(detailPath); } catch { detailExists = false; }
  if (!detailExists) await fs.writeFile(detailPath, Buffer.from(observed.screenshot.detailBase64, 'base64'));
  const detailPng = await fs.readFile(detailPath);
  assert.deepEqual([...detailPng.subarray(0, 8)], [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a], 'detail PNG signature');
  assert.equal(detailPng.readUInt32BE(16), 1280);
  assert.equal(detailPng.readUInt32BE(20), 900);
  assert.ok(detailPng.length > 10000, 'the detail screenshot is a real PNG capture');
});

test('a valid current x16 OS link renders PCIe 4.0 x16 without maximum wording', async () => {
  const { dataset, intel } = eligibleIntelDataset({
    currentSpeed: 4, currentWidth: 16, maxSpeed: 5, maxWidth: 16,
  });
  dataset.channels['pcie:check-link'] = driverStatusReply(intel);
  const observed = await openDashboard(dataset);
  const result = observed.results[0].value;
  assertCleanDiagnostics(result, { expectedCalls: 1, message: 'x16 mount' });
  const card = result.visibleCard;
  assertGpuRowNameOnly(card, 'x16 card');
  assertVramSkeleton(card, { expectPill: true, message: 'x16 card' });
  assertPill(card.pill, {
    state: 'known', text: EXPECTED_X16_TEXT, tooltip: EXPECTED_X16_TOOLTIP, message: 'x16 pill',
  });
  assert.equal(card.pill.style.color, FUSCHIA);
  assert.doesNotMatch(String(card.pill.text) + String(card.pill.title) + String(card.pill.aria), /5\.0/i,
    'the higher generation is never substituted for current');
});

test('an unknown discrete GPU renders the dashed PCIe - pill with the neutral OS reason as title and aria-label', async () => {
  const { dataset, intel } = eligibleIntelDataset({ reason: 'uncorroborated-gen1x1' });
  dataset.channels['pcie:check-link'] = driverStatusReply(intel, { current: null, max: null });
  const observed = await openDashboard(dataset);
  const result = observed.results[0].value;
  assertCleanDiagnostics(result, { expectedCalls: 1, message: 'unknown mount' });
  assertNoHorizontalOverflow(result, 'unknown mount');
  const card = result.visibleCard;
  assertGpuRowNameOnly(card, 'unknown card');
  assertVramSkeleton(card, { expectPill: true, message: 'unknown card' });
  assertPill(card.pill, {
    state: 'unknown', text: EXPECTED_UNKNOWN_TEXT, tooltip: EXPECTED_UNKNOWN_TOOLTIP, message: 'unknown pill',
  });
  assert.equal(card.pill.style.color, result.tokenColors.textMuted, 'unknown pill uses --text-muted');
  assert.equal(card.pill.style.backgroundColor, result.tokenColors.bgInset, 'unknown pill uses --bg-inset');
  assert.equal(card.pill.style.borderColor, result.tokenColors.borderStrong, 'unknown pill uses --border-strong');
  assert.equal(card.pill.style.borderStyle, 'dashed', 'unknown pill border is dashed');
});

test('a proven integrated GPU omits the unknown pill but still shows a validated known link', async () => {
  {
    const { dataset, intel } = eligibleIntelDataset(
      { reason: 'uncorroborated-gen1x1' },
      { integrated: true, singleDevice: true },
    );
    dataset.channels['pcie:check-link'] = driverStatusReply(intel);
    const observed = await openDashboard(dataset);
    const result = observed.results[0].value;
    assertCleanDiagnostics(result, { expectedCalls: 0, message: 'integrated unknown mount' });
    assert.equal(result.cardCount, 1, 'single integrated card');
    const card = result.visibleCard;
    assertGpuRowNameOnly(card, 'integrated unknown card');
    assertVramSkeleton(card, { expectPill: false, message: 'integrated unknown card' });
    assert.equal(card.pill, null, 'integrated unknown omits the pill');
  }
  {
    const { dataset, intel } = eligibleIntelDataset(
      { currentSpeed: 4, currentWidth: 8, maxSpeed: 4, maxWidth: 16 },
      { integrated: true, singleDevice: true },
    );
    dataset.channels['pcie:check-link'] = driverStatusReply(intel);
    const observed = await openDashboard(dataset);
    const result = observed.results[0].value;
    assertCleanDiagnostics(result, { expectedCalls: 0, message: 'integrated known mount' });
    const card = result.visibleCard;
    assertGpuRowNameOnly(card, 'integrated known card');
    assertVramSkeleton(card, { expectPill: true, message: 'integrated known card' });
    assertPill(card.pill, {
      state: 'known', text: EXPECTED_OS_TEXT, tooltip: EXPECTED_OS_TOOLTIP, message: 'integrated known pill',
    });
    assert.equal(card.pill.style.color, FUSCHIA, 'integrated known pill uses the same fuchsia pill');
  }
});

test('the one-shot driver reply replaces the unknown pill in place once per session without polling or focusability', async () => {
  const { dataset, intel } = eligibleIntelDataset({ reason: 'uncorroborated-gen1x1' });
  dataset.channels['pcie:check-link'] = driverStatusReply(intel);
  const observed = await openDashboard(dataset, {
    expression: SESSION_PROBE_EXPRESSION,
    delayPcieCheckMs: 1200,
  });
  const session = observed.results[0].value;
  const initial = session.initial;
  assert.equal(initial.calls, 1, 'initial: the automatic one-shot call was made once');
  assert.equal(initial.pillText, EXPECTED_UNKNOWN_TEXT, 'initial: unknown pill before the driver reply');
  assert.equal(initial.pillClass, 'pcie-pill status-unknown');
  assert.equal(initial.pillBorderStyle, 'dashed');
  assert.equal(initial.pillTitle, EXPECTED_UNKNOWN_TOOLTIP);
  assert.equal(initial.pillAria, EXPECTED_UNKNOWN_TOOLTIP);
  assert.equal(initial.titleEqualsAria, true);
  for (const value of [initial.pillText, initial.pillTitle, initial.pillAria]) {
    assert.doesNotMatch(value, FORBIDDEN_PCIE_DISPLAY_TEXT, 'initial: no forbidden pill wording');
  }
  assert.equal(initial.gpuDirectSpanCount, 1);
  assert.equal(initial.gpuIdentityCount, 0);
  assert.equal(initial.gpuLegacySuffixCount, 0);
  assert.equal(initial.valueDirectSpanCount, 1);
  assert.equal(initial.valueChildCount, 3);
  assert.equal(initial.pillCount, 1);
  assert.equal(initial.chrome, 0);
  assert.equal(initial.checkCopy, false);
  assert.equal(initial.dialogs, 0);
  assert.equal(initial.bridgeMethod, 'function');

  const afterDriver = session.afterDriver;
  assert.equal(afterDriver.calls, 1, 'after driver: still exactly one pcie:check-link call');
  assert.equal(session.valueSameNode, true, 'the driver refresh mutates the existing VRAM value wrapper in place');
  assert.equal(session.pillReplaced, true, 'the unknown pill node is replaced by the known pill node');
  assert.equal(session.singlePillWrapper, true, 'single pill in a single wrapper after refresh');
  assert.equal(afterDriver.pillText, EXPECTED_DRIVER_TEXT, 'driver-sourced known text');
  assert.equal(afterDriver.pillClass, 'pcie-pill status-known', 'driver-sourced link uses the same known pill');
  assert.equal(afterDriver.pillBorderStyle, 'solid');
  assert.equal(afterDriver.pillTitle, EXPECTED_DRIVER_TOOLTIP, 'source only appears in the tooltip');
  assert.equal(afterDriver.pillAria, EXPECTED_DRIVER_TOOLTIP);
  assert.equal(afterDriver.titleEqualsAria, true);
  assert.equal(afterDriver.pillColor, FUSCHIA, 'driver-sourced pill is the same fuchsia');
  assert.equal(afterDriver.pillBoxShadow, 'none');
  assert.equal(afterDriver.pillOffsetHeight <= 20, true, 'driver pill height <= 20px');
  assert.equal(afterDriver.pillTabindexAttr, null);
  assert.equal(afterDriver.pillTabIndex, -1);
  assert.equal(afterDriver.valueChildCount, 3);
  assert.equal(afterDriver.valueChildren[2].cls, 'pcie-pill status-known');
  assert.equal(afterDriver.pillCount, 1, 'still exactly one pill in the card');
  assert.equal(afterDriver.gpuDirectSpanCount, 1);
  assert.equal(afterDriver.gpuIdentityCount, 0);
  assert.equal(afterDriver.gpuLegacySuffixCount, 0);
  assert.doesNotMatch(afterDriver.pillText, /gen/i, 'driver known label has no Gen prefix');
  assert.doesNotMatch(afterDriver.pillText, /x4|x16/i, 'the maximum is never inline');
  assert.doesNotMatch(afterDriver.pillText, FORBIDDEN_PCIE_DISPLAY_TEXT);
  assert.doesNotMatch(String(afterDriver.pillTitle), FORBIDDEN_PCIE_DISPLAY_TEXT);
  assert.doesNotMatch(String(afterDriver.pillAria), FORBIDDEN_PCIE_DISPLAY_TEXT);

  for (const stage of ['afterInteraction', 'afterIdle']) {
    const snap = session[stage];
    assert.equal(snap.calls, 1, stage + ': no extra call on hover/focus/click');
    assert.equal(snap.pillText, EXPECTED_DRIVER_TEXT, stage + ': pill text unchanged');
    assert.equal(snap.pillActive, false, stage + ': clicking the pill does not focus it');
    assert.equal(snap.chrome, 0, stage + ': no pcie-check chrome');
    assert.equal(snap.checkCopy, false, stage + ': no driver-check copy');
    assert.equal(snap.dialogs, 0, stage + ': no dialog');
    assert.equal(snap.pillTabindexAttr, null, stage + ': still not focusable');
  }
  assert.equal(session.tuningCalls, 1, 'leaving the Dashboard does not re-call the channel');
  for (const stage of ['afterRemount', 'afterNoPollWait']) {
    const snap = session[stage];
    assert.equal(snap.calls, 1, stage + ': one automatic call per session across remount and wait');
    assert.equal(snap.pillText, EXPECTED_DRIVER_TEXT, stage + ': driver link survives the remount');
    assert.equal(snap.pillClass, 'pcie-pill status-known');
    assert.equal(snap.pillTitle, EXPECTED_DRIVER_TOOLTIP, stage + ': exact driver tooltip after remount');
    assert.equal(snap.pillAria, EXPECTED_DRIVER_TOOLTIP);
    assert.equal(snap.titleEqualsAria, true);
    assert.equal(snap.valueChildCount, 3, stage + ': still [VRAM, ReBAR, PCIe]');
    assert.equal(snap.pillCount, 1, stage + ': remount renders one pill, never duplicates');
    assert.equal(snap.gpuDirectSpanCount, 1);
    assert.equal(snap.gpuIdentityCount, 0);
    assert.equal(snap.chrome, 0);
    assert.equal(snap.dialogs, 0);
  }
});

test('the no-Intel Dashboard branch renders the same VRAM PCIe pill structure and never calls pcie:check-link', async () => {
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
  // Registered so any unwanted call would succeed and still be counted.
  dataset.channels['pcie:check-link'] = {
    v: 1, kind: 'unsupported', target: { deviceKey: '', bdf: null, driverVersion: null, generation: 0 },
    reason: 'not-intel', source: 'sysman', snapshot: true, capturedAt: 1700000000000,
  };
  const observed = await openDashboard(dataset);
  const result = observed.results[0].value;
  assertCleanDiagnostics(result, { expectedCalls: 0, message: 'no-Intel mount' });
  const card = result.visibleCard;
  assertGpuRowNameOnly(card, 'no-Intel card');
  assertVramSkeleton(card, { expectPill: true, message: 'no-Intel card' });
  assertPill(card.pill, {
    state: 'known', text: EXPECTED_OS_TEXT, tooltip: EXPECTED_OS_TOOLTIP, message: 'no-Intel pill',
  });
  assert.equal(card.pill.style.color, FUSCHIA);
});

test('a driver reply without current or a link-error reply keeps the honest unknown PCIe pill', async () => {
  for (const [name, overrides] of [
    ['no current', { current: null, max: null }],
    ['link-error', { status: 'link-error' }],
  ]) {
    const { dataset, intel } = eligibleIntelDataset({ reason: 'uncorroborated-gen1x1' });
    dataset.channels['pcie:check-link'] = driverStatusReply(intel, overrides);
    const observed = await openDashboard(dataset);
    const result = observed.results[0].value;
    assertCleanDiagnostics(result, { expectedCalls: 1, message: name + ' mount' });
    const card = result.visibleCard;
    assertGpuRowNameOnly(card, name + ' card');
    assertVramSkeleton(card, { expectPill: true, message: name + ' card' });
    assertPill(card.pill, {
      state: 'unknown', text: EXPECTED_UNKNOWN_TEXT, tooltip: EXPECTED_UNKNOWN_TOOLTIP, message: name + ' pill',
    });
    assert.equal(card.pill.style.color, result.tokenColors.textMuted, name + ': muted text');
    assert.equal(card.pill.style.backgroundColor, result.tokenColors.bgInset, name + ': inset background');
    assert.equal(card.pill.style.borderStyle, 'dashed', name + ': dashed border');
  }
});

test('computed pill colors resolve fuchsia in all dark themes and #A21CAF in light', async () => {
  {
    const { dataset, intel } = eligibleIntelDataset({
      currentSpeed: 4, currentWidth: 8, maxSpeed: 4, maxWidth: 16,
    });
    dataset.channels['pcie:check-link'] = driverStatusReply(intel);
    const observed = await openDashboard(dataset, { expression: THEME_MATRIX_EXPRESSION });
    const matrix = observed.results[0].value;
    for (const theme of ALL_THEMES) {
      const entry = matrix[theme];
      assert.ok(entry?.found, theme + ': known pill exists');
      assert.equal(entry.pill.borderStyle, 'solid', theme + ': known border is solid');
      assert.notEqual(entry.pill.backgroundColor, 'rgba(0, 0, 0, 0)', theme + ': tinted background');
      assert.equal(entry.pill.boxShadow, 'none', theme + ': no glow/shadow');
      assert.ok(Number.parseFloat(entry.pill.borderRadius) >= entry.offsetHeight / 2,
        theme + ': capsule radius');
      const expected = theme === 'light' ? LIGHT_FUSCHIA : FUSCHIA;
      assert.equal(entry.pill.color, expected, theme + ': computed fuchsia color');
    }
    for (const theme of DARK_THEMES) {
      assert.equal(matrix[theme].pill.color, FUSCHIA, theme + ': dark fuchsia');
    }
    assert.equal(matrix.light.pill.color, LIGHT_FUSCHIA, 'light #A21CAF');
  }
  {
    const { dataset, intel } = eligibleIntelDataset({ reason: 'uncorroborated-gen1x1' });
    dataset.channels['pcie:check-link'] = driverStatusReply(intel, { current: null, max: null });
    const observed = await openDashboard(dataset, { expression: THEME_MATRIX_EXPRESSION });
    const matrix = observed.results[0].value;
    for (const theme of ALL_THEMES) {
      const entry = matrix[theme];
      assert.ok(entry?.found, theme + ': unknown pill exists');
      assert.equal(entry.pill.borderStyle, 'dashed', theme + ': unknown border is dashed');
      assert.equal(entry.pill.color, entry.tokens.textMuted, theme + ': --text-muted');
      assert.equal(entry.pill.backgroundColor, entry.tokens.bgInset, theme + ': --bg-inset');
      assert.equal(entry.pill.borderColor, entry.tokens.borderStrong, theme + ': --border-strong');
      assert.equal(entry.pill.boxShadow, 'none', theme + ': no glow/shadow');
    }
  }
});

test('the pill wraps inside the card without clipping or overflow at 1280x900, 760x900 and 360x800', async () => {
  {
    const { dataset, intel } = eligibleIntelDataset({
      currentSpeed: 4, currentWidth: 8, maxSpeed: 4, maxWidth: 16,
    });
    dataset.channels['pcie:check-link'] = driverStatusReply(intel);
    const observed = await openDashboard(dataset, { viewports: VIEWPORTS });
    assert.equal(observed.results.length, 3);
    for (const { viewport, value } of observed.results) {
      const message = 'known ' + viewport.width + 'x' + viewport.height;
      assert.deepEqual(value.viewport, { width: viewport.width, height: viewport.height, dpr: 1 });
      assertCleanDiagnostics(value, { expectedCalls: 1, message });
      assertNoHorizontalOverflow(value, message);
      const card = value.visibleCard;
      assertGpuRowNameOnly(card, message);
      assertVramSkeleton(card, { expectPill: true, message });
      assertPill(card.pill, {
        state: 'known', text: EXPECTED_OS_TEXT, tooltip: EXPECTED_OS_TOOLTIP, message,
      });
      assert.equal(card.pill.style.color, FUSCHIA, message + ': fuchsia');
    }
  }
  {
    const { dataset, intel } = eligibleIntelDataset({ reason: 'uncorroborated-gen1x1' }, { theme: 'light' });
    dataset.channels['pcie:check-link'] = driverStatusReply(intel, { current: null, max: null });
    const observed = await openDashboard(dataset, { viewports: VIEWPORTS });
    assert.equal(observed.results.length, 3);
    for (const { viewport, value } of observed.results) {
      const message = 'light unknown ' + viewport.width + 'x' + viewport.height;
      assert.equal(value.theme, 'light');
      assertCleanDiagnostics(value, { expectedCalls: 1, message });
      assertNoHorizontalOverflow(value, message);
      const card = value.visibleCard;
      assertGpuRowNameOnly(card, message);
      assertVramSkeleton(card, { expectPill: true, message });
      assertPill(card.pill, {
        state: 'unknown', text: EXPECTED_UNKNOWN_TEXT, tooltip: EXPECTED_UNKNOWN_TOOLTIP, message,
      });
      assert.equal(card.pill.style.color, value.tokenColors.textMuted, message + ': muted');
      assert.equal(card.pill.style.backgroundColor, value.tokenColors.bgInset, message + ': inset');
    }
  }
});