import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs/promises';
import path from 'node:path';
import { createHash } from 'node:crypto';
import { REPO_ROOT, loadPreviewDataset } from './dataset.mjs';
import { stagePreview } from './stage.mjs';
import { startPreviewServer } from './server.mjs';
import { locateEdge, launchHeadlessEdge, waitForDevToolsActivePort, waitForCdpPageTarget, stopEdgeProcess } from './edge.mjs';
import { CdpClient } from '../webview2/cdp.mjs';

// Real renderer, fixture backend, headless Edge: not WebView2 or hardware.
const THEMES = ['classic', 'dark', 'midnight', 'light', 'red', 'yellow'];
const METRICS = ['gpu-util', 'temperature', 'power', 'vram'];
// Native Tauri minimum is 980x640; 720/690 cover narrow side-by-side lanes,
// 360 covers the stacked narrow card (and classic's pre-existing sidebar squeeze).
const WIDTHS = [1600, 1280, 980, 740, 720, 690, 360];

const READ_STATE = `(() => {
  const rect = (e) => { const r = e.getBoundingClientRect(); return { left: r.left, top: r.top, right: r.right, bottom: r.bottom, width: r.width, height: r.height }; };
  const docRect = (e) => { const r = e.getBoundingClientRect(); return { left: r.left + window.scrollX, top: r.top + window.scrollY, width: r.width, height: r.height }; };
  const parseColor = (value) => {
    const text = (value || '').trim();
    const rgb = /^rgba?\\(([^)]+)\\)$/.exec(text);
    if (rgb) {
      const parts = rgb[1].split(',').map((part) => parseFloat(part));
      return { r: parts[0], g: parts[1], b: parts[2], a: parts.length > 3 ? parts[3] : 1 };
    }
    const srgb = /^color\\(srgb ([^)]+)\\)$/.exec(text);
    if (srgb) {
      const parts = srgb[1].replaceAll('/', ' ').split(' ').filter(Boolean).map((part) => parseFloat(part));
      return { r: parts[0] * 255, g: parts[1] * 255, b: parts[2] * 255, a: parts.length > 3 ? parts[3] : 1 };
    }
    return null;
  };
  const luminance = (color) => {
    const channel = (value) => { const c = value / 255; return c <= 0.03928 ? c / 12.92 : Math.pow((c + 0.055) / 1.055, 2.4); };
    return 0.2126 * channel(color.r) + 0.7152 * channel(color.g) + 0.0722 * channel(color.b);
  };
  const contrast = (fg, bg) => { const a = luminance(fg); const b = luminance(bg); return (Math.max(a, b) + 0.05) / (Math.min(a, b) + 0.05); };
  const composite = (fg, bg) => ({ r: fg.r * fg.a + bg.r * (1 - fg.a), g: fg.g * fg.a + bg.g * (1 - fg.a), b: fg.b * fg.a + bg.b * (1 - fg.a), a: 1 });
  const lane = document.querySelector('.dashboard-pulse-lane');
  const grid = document.querySelector('.dashboard-pulse-grid');
  const rail = grid.querySelector('.dashboard-pulse-rail');
  const card = document.querySelector('.dashboard-pulse-card');
  const buttons = [...rail.querySelectorAll('button')];
  const metrics = [...grid.querySelectorAll('.dashboard-pulse-metric')];
  const gridStyle = getComputedStyle(grid);
  const panelBg = parseColor(gridStyle.backgroundColor);
  const effectiveBg = (button) => {
    const bg = parseColor(getComputedStyle(button).backgroundColor);
    if (!bg || bg.a === 0) return panelBg;
    return bg.a >= 1 ? bg : composite(bg, panelBg);
  };
  const innerWidth = (() => {
    const r = grid.getBoundingClientRect();
    return r.width - parseFloat(gridStyle.paddingLeft) - parseFloat(gridStyle.paddingRight) - parseFloat(gridStyle.borderLeftWidth) - parseFloat(gridStyle.borderRightWidth);
  })();
  const buttonState = buttons.map((button) => {
    const style = getComputedStyle(button);
    const metric = button.dataset.pulseMetric;
    const metricEl = metrics.find((entry) => entry.dataset.pulseMetric === metric);
    const line = metricEl?.querySelector('.dashboard-sparkline path:not(.dashboard-sparkline-baseline):not(.dashboard-sparkline-area)');
    const dot = button.querySelector('.dashboard-pulse-rail-dot');
    const label = button.querySelector('.dashboard-pulse-rail-label');
    const measure = button.querySelector('.dashboard-pulse-rail-measure');
    const value = button.querySelector('.dashboard-pulse-rail-value');
    const unit = button.querySelector('.dashboard-pulse-rail-unit');
    const bg = effectiveBg(button);
    const transitions = style.transitionDuration.split(',').map((entry) => parseFloat(entry));
    return {
      metric,
      tag: button.tagName,
      type: button.getAttribute('type'),
      pressed: button.getAttribute('aria-pressed'),
      rect: rect(button),
      minHeight: style.minHeight,
      scrollWidth: button.scrollWidth,
      clientWidth: button.clientWidth,
      background: style.backgroundColor,
      backgroundOpaque: bg,
      borderTopWidth: style.borderTopWidth,
      borderRightWidth: style.borderRightWidth,
      borderBottomWidth: style.borderBottomWidth,
      borderLeftWidth: style.borderLeftWidth,
      borderTopColor: style.borderTopColor,
      dotColor: getComputedStyle(dot).backgroundColor,
      metricStroke: line ? getComputedStyle(line).stroke : null,
      label: label?.textContent ?? '',
      value: value?.textContent ?? '',
      unit: unit?.textContent ?? '',
      labelRect: label ? rect(label) : null,
      measureRect: measure ? rect(measure) : null,
      valueRect: value ? rect(value) : null,
      unitRect: unit ? rect(unit) : null,
      labelColor: label ? getComputedStyle(label).color : null,
      valueColor: value ? getComputedStyle(value).color : null,
      unitColor: unit ? getComputedStyle(unit).color : null,
      labelContrast: label ? contrast(parseColor(getComputedStyle(label).color), bg) : 0,
      valueContrast: value ? contrast(parseColor(getComputedStyle(value).color), bg) : 0,
      unitContrast: unit ? contrast(parseColor(getComputedStyle(unit).color), bg) : 0,
      transitionMax: Math.max(...transitions),
    };
  });
  const cardState = metrics.map((metricEl) => {
    const style = getComputedStyle(metricEl);
    const surface = metricEl.querySelector('.dashboard-sparkline-surface');
    const range = metricEl.querySelector('.dashboard-sparkline-range');
    const head = metricEl.querySelector('.dashboard-pulse-metric-head');
    return {
      metric: metricEl.dataset.pulseMetric,
      hidden: metricEl.hidden,
      display: style.display,
      rect: rect(metricEl),
      surface: surface ? rect(surface) : null,
      head: head ? rect(head) : null,
      range: range ? rect(range) : null,
      label: metricEl.querySelector('.dashboard-pulse-label')?.textContent ?? '',
      value: metricEl.querySelector('.dashboard-pulse-value')?.textContent ?? '',
      rangeText: range?.innerText ?? '',
      graphAria: surface?.getAttribute('aria-label') ?? '',
    };
  });
  return {
    theme: document.documentElement.dataset.theme,
    lane: rect(lane),
    grid: rect(grid),
    gridDoc: docRect(grid),
    card: rect(card),
    cardDoc: docRect(card),
    gridStyle: {
      display: gridStyle.display,
      columns: gridStyle.gridTemplateColumns,
      columnGap: parseFloat(gridStyle.columnGap) || 0,
      rowGap: parseFloat(gridStyle.rowGap) || 0,
      paddingLeft: parseFloat(gridStyle.paddingLeft),
      paddingRight: parseFloat(gridStyle.paddingRight),
      borderLeftWidth: parseFloat(gridStyle.borderLeftWidth),
      borderRightWidth: parseFloat(gridStyle.borderRightWidth),
      background: gridStyle.backgroundColor,
      borderRadius: gridStyle.borderTopLeftRadius,
    },
    innerWidth,
    rail: {
      ...rect(rail),
      role: rail.getAttribute('role'),
      ariaLabel: rail.getAttribute('aria-label'),
      columns: getComputedStyle(rail).gridTemplateColumns.split(' ').length,
      template: getComputedStyle(rail).gridTemplateColumns,
      borderRightWidth: getComputedStyle(rail).borderRightWidth,
      borderBottomWidth: getComputedStyle(rail).borderBottomWidth,
    },
    buttons: buttonState,
    cards: cardState,
    visibleMetrics: cardState.filter((entry) => !entry.hidden && entry.display !== 'none' && entry.rect.width > 0).map((entry) => entry.metric),
    overflow: { scrollWidth: document.documentElement.scrollWidth, clientWidth: document.documentElement.clientWidth },
    reducedTransitionMax: Math.max(...buttonState.map((entry) => entry.transitionMax)),
  };
})()`;

const UNKNOWN_STATE = `(() => {
  const parseColor = (value) => {
    const text = (value || '').trim();
    const rgb = /^rgba?\\(([^)]+)\\)$/.exec(text);
    if (rgb) {
      const parts = rgb[1].split(',').map((part) => parseFloat(part));
      return { r: parts[0], g: parts[1], b: parts[2], a: parts.length > 3 ? parts[3] : 1 };
    }
    const srgb = /^color\\(srgb ([^)]+)\\)$/.exec(text);
    if (srgb) {
      const parts = srgb[1].replaceAll('/', ' ').split(' ').filter(Boolean).map((part) => parseFloat(part));
      return { r: parts[0] * 255, g: parts[1] * 255, b: parts[2] * 255, a: parts.length > 3 ? parts[3] : 1 };
    }
    return null;
  };
  const luminance = (color) => {
    const channel = (value) => { const c = value / 255; return c <= 0.03928 ? c / 12.92 : Math.pow((c + 0.055) / 1.055, 2.4); };
    return 0.2126 * channel(color.r) + 0.7152 * channel(color.g) + 0.0722 * channel(color.b);
  };
  const contrast = (fg, bg) => { const a = luminance(fg); const b = luminance(bg); return (Math.max(a, b) + 0.05) / (Math.min(a, b) + 0.05); };
  const composite = (fg, bg) => ({ r: fg.r * fg.a + bg.r * (1 - fg.a), g: fg.g * fg.a + bg.g * (1 - fg.a), b: fg.b * fg.a + bg.b * (1 - fg.a), a: 1 });
  const panelBg = parseColor(getComputedStyle(document.querySelector('.dashboard-pulse-grid')).backgroundColor);
  return [...document.querySelectorAll('.dashboard-pulse-rail-button')].map((button) => {
    const value = button.querySelector('.dashboard-pulse-rail-value');
    const rawBg = parseColor(getComputedStyle(button).backgroundColor);
    const bg = !rawBg || rawBg.a === 0 ? panelBg : rawBg.a >= 1 ? rawBg : composite(rawBg, panelBg);
    const color = parseColor(getComputedStyle(value).color);
    return {
      metric: button.dataset.pulseMetric,
      text: value.textContent,
      className: value.className,
      color: getComputedStyle(value).color,
      background: getComputedStyle(button).backgroundColor,
      contrast: contrast(color, bg),
    };
  });
})()`;

test('Live Monitoring Option I keeps a four-button rail beside one selected graph across themes and viewports', { timeout: 180000 }, async () => {
  const root = await fs.mkdtemp(path.join(process.env.TEMP || process.env.TMP, 'arc-pulse-preview-'));
  const stage = path.join(root, 'stage');
  const profile = path.join(root, 'profile');
  let server, child, cdp;
  const results = [];
  const consoleErrors = [];
  const logErrors = [];
  try {
    const dataset = loadPreviewDataset({ repoRoot: REPO_ROOT, theme: 'dark' });
    dataset.channels['telemetry-latest'].powerW = 21.7;
    const baseSample = dataset.channels['telemetry-latest'];
    const liveSample = {
      ...baseSample,
      t: baseSample.t + 60000,
      gpuUtilPct: 77,
      utilPct: 77,
      tempC: 52,
      powerW: 33.3,
      gpuMemUsedBytes: 4.5 * (1024 ** 3),
    };
    const unknownSample = {
      ...baseSample,
      t: baseSample.t + 120000,
      gpuUtilPct: null,
      utilPct: null,
      tempC: null,
      powerW: null,
      gpuMemUsedBytes: null,
    };
    const restoreSample = { ...liveSample, t: baseSample.t + 180000 };
    await stagePreview({ stageDir: stage, repoRoot: REPO_ROOT, dataset });
    server = await startPreviewServer(stage);
    child = launchHeadlessEdge({ edgePath: locateEdge().exe, profileDir: profile, windowSize: { width: 1600, height: 900 } }).child;
    const { port } = await waitForDevToolsActivePort(profile, { child, timeoutMs: 20000 });
    cdp = await CdpClient.connect((await waitForCdpPageTarget(port)).webSocketDebuggerUrl);
    await cdp.send('Page.enable');
    await cdp.send('Runtime.enable');
    await cdp.send('Log.enable');
    cdp.on('Runtime.consoleAPICalled', (params) => {
      if (params.type !== 'error') return;
      consoleErrors.push((params.args || []).map((arg) => arg.value ?? arg.description ?? '').join(' '));
    });
    cdp.on('Runtime.exceptionThrown', (params) => {
      consoleErrors.push(params.exceptionDetails?.exception?.description ?? params.exceptionDetails?.text ?? 'renderer exception');
    });
    cdp.on('Log.entryAdded', ({ entry }) => {
      if (entry?.level === 'error') logErrors.push(entry.text);
    });
    await cdp.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-reduced-motion', value: 'reduce' }] });
    await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1600, height: 900, deviceScaleFactor: 1, mobile: false });
    await cdp.send('Page.navigate', { url: server.baseUrl + '/renderer/index.html?theme=dark&previewTheme=dark#/dashboard' });
    await cdp.waitFor('document.querySelectorAll(".dashboard-pulse-metric").length >= 4 && document.querySelectorAll(".dashboard-pulse-rail-button").length === 4', { timeoutMs: 25000 });
    await cdp.evaluate('document.fonts.ready.then(() => true)');
    await cdp.evaluate('window.__arcPowerPreview?.emitTelemetryHistory?.(); true');
    await cdp.evaluate('new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve(true))))');

    // 1. Default state: GPU utilization is active and only its graph is visible.
    const initial = await cdp.evaluate(READ_STATE);
    assert.equal(initial.theme, 'dark');
    assert.equal(initial.rail.role, 'group');
    assert.match(initial.rail.ariaLabel, /metrics/i);
    assert.equal(initial.buttons.length, 4);
    assert.deepEqual(initial.buttons.map((button) => button.metric), METRICS);
    assert.deepEqual(initial.buttons.map((button) => button.tag), ['BUTTON', 'BUTTON', 'BUTTON', 'BUTTON']);
    assert.deepEqual(initial.buttons.map((button) => button.type), ['button', 'button', 'button', 'button']);
    assert.deepEqual(initial.buttons.map((button) => button.pressed), ['true', 'false', 'false', 'false']);
    assert.deepEqual(initial.visibleMetrics, ['gpu-util']);
    for (const [index, button] of initial.buttons.entries()) {
      const card = initial.cards[index];
      assert.equal(button.metric, card.metric);
      assert.ok(button.label.length > 0 && button.value.length > 0 && button.unit.length > 0);
      assert.equal(button.value, card.value, 'rail shows the live metric value');
      assert.ok(parseFloat(button.minHeight) >= 44, JSON.stringify(button));
      assert.ok(button.rect.height >= 44, JSON.stringify(button));
      assert.equal(button.dotColor, button.metricStroke, button.metric + ' dot matches chart series colour');
      assert.equal(button.transitionMax, 0, 'prefers-reduced-motion disables rail transitions');
      if (index === 0) {
        assert.equal(card.hidden, false);
        assert.equal(card.display, 'block');
        assert.ok(card.surface && card.surface.width > 380 && card.surface.height >= 100, JSON.stringify(card));
        assert.ok(card.head && card.head.width > 0 && card.range && card.range.width > 0);
        assert.match(card.rangeText, /Min/);
        assert.match(card.rangeText, /Max/);
        assert.match(card.graphAria, /GPU utilization plot/i);
      } else {
        assert.equal(card.hidden, true);
        assert.equal(card.display, 'none');
      }
    }
    assert.equal(initial.gridStyle.display, 'grid');
    assert.equal(initial.gridStyle.columns.split(' ').length, 2);
    assert.equal(initial.gridStyle.columnGap, 14);
    assert.equal(initial.rail.borderRightWidth, '1px');
    const wideInner = initial.innerWidth;
    assert.ok(initial.rail.width / wideInner >= 0.28 && initial.rail.width / wideInner <= 0.30, 'rail is 29% of the panel inner width');
    const initialGraph = initial.cards[0].surface;
    const initialGraphContainer = initial.cards[0].rect;
    const expectedContainerShare = 1 - initial.rail.width / wideInner - initial.gridStyle.columnGap / wideInner;
    assert.ok(Math.abs(initialGraphContainer.width / wideInner - expectedContainerShare) < 0.01, 'graph container is the 1fr remainder');
    assert.ok(initialGraph.width > initial.rail.width * 2, 'graph is more than twice the rail width');

    // 2. Clicking another rail item switches the single visible graph and aria state.
    // No global resize is dispatched: the SVG uses a fixed viewBox and scales.
    const interaction = await cdp.evaluate(`(async () => {
      const raf = () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve(true))));
      const buttons = [...document.querySelectorAll('.dashboard-pulse-rail-button')];
      const cards = [...document.querySelectorAll('.dashboard-pulse-metric')];
      const press = async (index) => {
        buttons[index].click();
        await raf();
        const card = cards[index];
        const surface = card.querySelector('.dashboard-sparkline-surface').getBoundingClientRect();
        const range = card.querySelector('.dashboard-sparkline-range');
        return {
          index,
          metric: card.dataset.pulseMetric,
          pressed: buttons.map((button) => button.getAttribute('aria-pressed')),
          visible: cards.filter((entry) => !entry.hidden && getComputedStyle(entry).display !== 'none' && entry.getBoundingClientRect().width > 0).map((entry) => entry.dataset.pulseMetric),
          hiddenStates: cards.map((entry) => entry.hidden),
          graph: { width: surface.width, height: surface.height },
          label: card.querySelector('.dashboard-pulse-label')?.textContent ?? '',
          rangeText: range?.innerText ?? '',
          graphAria: card.querySelector('.dashboard-sparkline-surface')?.getAttribute('aria-label') ?? '',
        };
      };
      const sequence = [];
      for (const index of [2, 3, 1, 0]) sequence.push(await press(index));
      return sequence;
    })()`);
    const expectedSequence = [
      { index: 2, metric: 'power', label: 'GPU power' },
      { index: 3, metric: 'vram', label: 'VRAM in use' },
      { index: 1, metric: 'temperature', label: 'GPU temperature' },
      { index: 0, metric: 'gpu-util', label: 'GPU utilization' },
    ];
    for (const [i, step] of interaction.entries()) {
      const expected = expectedSequence[i];
      assert.equal(step.metric, expected.metric);
      assert.equal(step.label, expected.label);
      assert.deepEqual(step.visible, [expected.metric]);
      assert.deepEqual(step.hiddenStates, METRICS.map((metric) => metric !== expected.metric));
      assert.deepEqual(step.pressed, METRICS.map((_, index) => String(index === expected.index)));
      assert.ok(step.graph.width > 380 && step.graph.height >= 100, JSON.stringify(step));
      assert.match(step.rangeText, /Min/, expected.metric + ' range shows Min after switch');
      assert.match(step.rangeText, /Max/, expected.metric + ' range shows Max after switch');
      assert.ok(step.graphAria.endsWith(expected.label + ' plot'), expected.metric + ' graph aria updates after switch: ' + step.graphAria);
    }

    // 3. Keyboard activation (Enter + Space) and focus-visible ring.
    await cdp.evaluate('document.querySelector(\'.dashboard-pulse-rail-button[data-pulse-metric="temperature"]\').focus(); true');
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Enter', code: 'Enter', windowsVirtualKeyCode: 13, nativeVirtualKeyCode: 13, text: '\r' });
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Enter', code: 'Enter', windowsVirtualKeyCode: 13, nativeVirtualKeyCode: 13 });
    const afterEnter = await cdp.evaluate(`new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => {
      const active = document.activeElement;
      const style = active ? getComputedStyle(active) : null;
      resolve({
        pressed: [...document.querySelectorAll('.dashboard-pulse-rail-button')].map((button) => button.getAttribute('aria-pressed')),
        visible: [...document.querySelectorAll('.dashboard-pulse-metric')].filter((card) => !card.hidden && getComputedStyle(card).display !== 'none').map((card) => card.dataset.pulseMetric),
        active: active?.dataset?.pulseMetric ?? null,
        outlineStyle: style?.outlineStyle ?? '',
        outlineWidth: style?.outlineWidth ?? '',
        outlineColor: style?.outlineColor ?? '',
      });
    })))`);
    assert.equal(afterEnter.active, 'temperature');
    assert.deepEqual(afterEnter.pressed, ['false', 'true', 'false', 'false']);
    assert.deepEqual(afterEnter.visible, ['temperature']);
    assert.equal(afterEnter.outlineStyle, 'solid');
    assert.equal(afterEnter.outlineWidth, '2px');
    assert.notEqual(afterEnter.outlineColor, 'rgba(0, 0, 0, 0)');
    await cdp.evaluate('document.querySelector(\'.dashboard-pulse-rail-button[data-pulse-metric="power"]\').focus(); true');
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: ' ', code: 'Space', windowsVirtualKeyCode: 32, nativeVirtualKeyCode: 32, text: ' ' });
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: ' ', code: 'Space', windowsVirtualKeyCode: 32, nativeVirtualKeyCode: 32 });
    const afterSpace = await cdp.evaluate(`new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve({
      pressed: [...document.querySelectorAll('.dashboard-pulse-rail-button')].map((button) => button.getAttribute('aria-pressed')),
      visible: [...document.querySelectorAll('.dashboard-pulse-metric')].filter((card) => !card.hidden && getComputedStyle(card).display !== 'none').map((card) => card.dataset.pulseMetric),
      active: document.activeElement?.dataset?.pulseMetric ?? null,
    }))))`);
    assert.equal(afterSpace.active, 'power');
    assert.deepEqual(afterSpace.pressed, ['false', 'false', 'true', 'false']);
    assert.deepEqual(afterSpace.visible, ['power']);

    // 4. Rail values are live: a new telemetry sample updates rail and graph values.
    const live = await cdp.evaluate(`(async () => {
      const raf = () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve(true))));
      const read = () => Object.fromEntries([...document.querySelectorAll('.dashboard-pulse-rail-button')].map((button) => [button.dataset.pulseMetric, button.querySelector('.dashboard-pulse-rail-value').textContent]));
      const heads = () => Object.fromEntries([...document.querySelectorAll('.dashboard-pulse-metric')].map((card) => [card.dataset.pulseMetric, card.querySelector('.dashboard-pulse-value')?.textContent ?? '']));
      const before = read();
      window.__arcPowerPreview.emit('telemetry:sample', ${JSON.stringify(liveSample)});
      await raf();
      return { before, after: read(), heads: heads() };
    })()`);
    assert.equal(live.before.power, '21.7');
    assert.equal(live.after['gpu-util'], '77');
    assert.equal(live.after.temperature, '52');
    assert.equal(live.after.power, '33.3');
    assert.equal(live.after.vram, '4.5');
    assert.deepEqual(live.after, live.heads);

    // 5. Themes and viewports: token colours, selected/unselected styling, contrast, geometry.
    const captureDir = process.env.ARC_PULSE_CAPTURE_DIR;
    if (captureDir) await fs.mkdir(captureDir, { recursive: true });
    for (const width of WIDTHS) {
      const height = width <= 480 ? 800 : 900;
      await cdp.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile: false });
      for (const theme of THEMES) {
        await cdp.evaluate(`(async () => {
          document.documentElement.dataset.theme = ${JSON.stringify(theme)};
          document.querySelector('.dashboard-pulse-rail-button[data-pulse-metric="gpu-util"]').click();
          if (document.activeElement instanceof HTMLElement) document.activeElement.blur();
          document.querySelector('.dashboard-pulse-card').scrollIntoView({ block: 'start' });
          await new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve(true))));
          return true;
        })()`);
        const actual = await cdp.evaluate(READ_STATE);
        results.push({ width, height, ...actual });
        assert.equal(actual.theme, theme);
        assert.equal(actual.rail.role, 'group');
        assert.match(actual.rail.ariaLabel, /metrics/i);
        assert.equal(actual.buttons.length, 4);
        assert.deepEqual(actual.buttons.map((button) => button.metric), METRICS);
        assert.deepEqual(actual.buttons.map((button) => button.pressed), ['true', 'false', 'false', 'false']);
        assert.deepEqual(actual.visibleMetrics, ['gpu-util']);
        assert.ok(actual.overflow.scrollWidth <= actual.overflow.clientWidth + 1, JSON.stringify({ theme, width, overflow: actual.overflow }));
        assert.equal(actual.reducedTransitionMax, 0);
        const visible = actual.cards.find((card) => card.metric === 'gpu-util');
        assert.ok(visible.surface && visible.surface.width > 0 && visible.surface.height > 0, JSON.stringify({ theme, width, visible }));
        const inner = actual.innerWidth;
        for (const [index, button] of actual.buttons.entries()) {
          const card = actual.cards[index];
          const label = theme + ' ' + width + ' ' + button.metric;
          assert.ok(button.label.length > 0 && button.value.length > 0);
          assert.equal(button.value, card.value, label + ' rail value matches metric value');
          assert.ok(parseFloat(button.minHeight) >= 44, label + ' min-height');
          assert.ok(button.rect.height >= 44, label + ' rendered height');
          assert.ok(button.rect.width >= 64, label + ' button width ' + button.rect.width.toFixed(1));
          if (inner >= 250) assert.ok(button.rect.width >= 120, label + ' readable button width ' + button.rect.width.toFixed(1));
          assert.ok(button.scrollWidth <= button.clientWidth + 1, label + ' button content does not overflow');
          for (const key of ['labelRect', 'measureRect', 'valueRect', 'unitRect']) {
            const box = button[key];
            assert.ok(box, label + ' ' + key + ' exists');
            assert.ok(box.left >= button.rect.left - 0.5 && box.right <= button.rect.right + 0.5 && box.top >= button.rect.top - 0.5 && box.bottom <= button.rect.bottom + 0.5, label + ' ' + key + ' stays inside button: ' + JSON.stringify({ box, button: button.rect }));
          }
          assert.ok(button.labelRect.width >= 24, label + ' label track not collapsed: ' + button.labelRect.width.toFixed(1));
          assert.ok(button.measureRect.width >= 20, label + ' value track not collapsed: ' + button.measureRect.width.toFixed(1));
          assert.equal(button.dotColor, button.metricStroke, label + ' dot matches chart colour');
          assert.ok(button.labelContrast >= 4.5, label + ' label contrast ' + button.labelContrast.toFixed(2));
          assert.ok(button.valueContrast >= 4.5, label + ' value contrast ' + button.valueContrast.toFixed(2));
          assert.ok(button.unitContrast >= 4.5, label + ' unit contrast ' + button.unitContrast.toFixed(2));
          assert.equal(button.transitionMax, 0);
          if (index === 0) {
            assert.equal(button.pressed, 'true');
            assert.equal(button.borderTopWidth, '1px');
            assert.equal(button.borderRightWidth, '1px');
            assert.equal(button.borderBottomWidth, '1px');
            assert.equal(button.borderLeftWidth, '1px');
            assert.notEqual(button.borderTopColor, 'rgba(0, 0, 0, 0)', theme + ' selected border visible');
            assert.ok(button.backgroundOpaque && button.backgroundOpaque.a === 1);
            assert.notEqual(button.background, 'rgba(0, 0, 0, 0)', theme + ' selected tint visible');
          } else {
            assert.equal(button.pressed, 'false');
            assert.equal(button.borderTopWidth, '1px');
            assert.equal(button.borderTopColor, 'rgba(0, 0, 0, 0)', theme + ' unselected border transparent');
            assert.equal(button.background, 'rgba(0, 0, 0, 0)', theme + ' unselected background transparent');
            assert.equal(card.hidden, true);
            assert.equal(card.display, 'none');
          }
        }
        assert.equal(actual.buttons[0].backgroundOpaque.a, 1);
        const columns = actual.gridStyle.columns.split(' ');
        const railShare = actual.rail.width / inner;
        const containerShare = visible.rect.width / inner;
        const surfaceShare = visible.surface.width / inner;
        if (columns.length === 2) {
          // Side layout: rail stays 29% and the graph gets the 1fr remainder.
          assert.equal(actual.gridStyle.display, 'grid');
          assert.equal(actual.gridStyle.columnGap, 14);
          assert.equal(actual.rail.borderRightWidth, '1px');
          assert.ok(railShare >= 0.28 && railShare <= 0.30, theme + ' ' + width + ' side rail share ' + railShare.toFixed(4));
          assert.ok(visible.surface.width >= actual.rail.width, theme + ' ' + width + ' graph never narrower than rail');
          assert.ok(Math.abs(containerShare - (1 - railShare - actual.gridStyle.columnGap / inner)) < 0.01, theme + ' ' + width + ' container derived share ' + containerShare.toFixed(4));
          assert.ok(containerShare >= 0.65, theme + ' ' + width + ' container share ' + containerShare.toFixed(4));
          assert.ok(surfaceShare >= 0.60, theme + ' ' + width + ' surface share ' + surfaceShare.toFixed(4));
          if (width >= 1280) {
            assert.ok(containerShare >= 0.67, theme + ' ' + width + ' container share ' + containerShare.toFixed(4));
            assert.ok(surfaceShare >= 0.63, theme + ' ' + width + ' surface share ' + surfaceShare.toFixed(4));
          }
          assert.ok(visible.rect.left >= actual.rail.right + actual.gridStyle.columnGap - 1);
          assert.ok(visible.surface.height >= 100, theme + ' ' + width + ' graph height ' + visible.surface.height);
        } else {
          // Stacked layout: rail above the graph, both spanning the grid content.
          assert.equal(columns.length, 1, theme + ' ' + width + ' narrow layout stacks rail above graph');
          assert.equal(actual.gridStyle.display, 'grid');
          assert.equal(actual.rail.borderBottomWidth, '1px');
          assert.ok(Math.abs(actual.rail.width - inner) <= 1, theme + ' ' + width + ' stacked rail spans grid content');
          assert.equal(actual.rail.columns, inner < 250 ? 1 : 2, theme + ' ' + width + ' rail columns ' + actual.rail.columns + ' inner ' + inner.toFixed(1));
          assert.ok(visible.rect.top >= actual.rail.bottom - 1, theme + ' ' + width + ' metric sits below the rail');
          assert.ok(visible.surface.width >= inner - 1, theme + ' ' + width + ' stacked graph fills content ' + visible.surface.width + '/' + inner);
          assert.ok(visible.surface.width >= Math.min(180, inner) - 1, theme + ' ' + width + ' graph meets floor ' + visible.surface.width);
          assert.ok(visible.surface.height >= 70, theme + ' ' + width + ' narrow graph height ' + visible.surface.height);
        }
        if (captureDir) {
          const viewport = (await cdp.send('Page.captureScreenshot', { format: 'png', fromSurface: true, captureBeyondViewport: false })).data;
          await fs.writeFile(path.join(captureDir, theme + '-' + width + '-headless-edge-mock.png'), Buffer.from(viewport, 'base64'));
          if (width === 1600) {
            const clip = {
              x: Math.max(0, Math.floor(actual.cardDoc.left - 2)),
              y: Math.max(0, Math.floor(actual.cardDoc.top - 2)),
              width: Math.ceil(actual.cardDoc.width + 4),
              height: Math.ceil(actual.cardDoc.height + 4),
              scale: 1,
            };
            const cardShot = (await cdp.send('Page.captureScreenshot', { format: 'png', fromSurface: true, captureBeyondViewport: true, clip })).data;
            await fs.writeFile(path.join(captureDir, theme + '-1600-card-headless-edge-mock.png'), Buffer.from(cardShot, 'base64'));
          }
          if (width === 360) {
            await cdp.evaluate("document.querySelector('.dashboard-pulse-metric:not([hidden])').scrollIntoView({ block: 'end' }); new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve(true))))");
            const lower = (await cdp.send('Page.captureScreenshot', { format: 'png', fromSurface: true, captureBeyondViewport: false })).data;
            await fs.writeFile(path.join(captureDir, theme + '-360-lower-headless-edge-mock.png'), Buffer.from(lower, 'base64'));
          }
        }
      }
    }

    // 6. Unknown-state rail values keep >=4.5:1 contrast in every theme (O2).
    await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1600, height: 900, deviceScaleFactor: 1, mobile: false });
    const unknownResults = [];
    for (const theme of THEMES) {
      await cdp.evaluate(`(async () => {
        document.documentElement.dataset.theme = ${JSON.stringify(theme)};
        document.querySelector('.dashboard-pulse-rail-button[data-pulse-metric="gpu-util"]').click();
        if (document.activeElement instanceof HTMLElement) document.activeElement.blur();
        await new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve(true))));
        window.__arcPowerPreview.emit('telemetry:sample', ${JSON.stringify(unknownSample)});
        await new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve(true))));
        return true;
      })()`);
      const unknown = await cdp.evaluate(UNKNOWN_STATE);
      assert.equal(unknown.length, 4);
      for (const entry of unknown) {
        assert.equal(entry.text, '-', theme + ' unknown rail value ' + entry.metric);
        assert.match(entry.className, /\btext-unknown\b/, theme + ' unknown class ' + entry.metric);
        assert.ok(entry.contrast >= 4.5, theme + ' unknown ' + entry.metric + ' contrast ' + entry.contrast.toFixed(2));
      }
      unknownResults.push({ theme, values: unknown });
      await cdp.evaluate(`(async () => {
        window.__arcPowerPreview.emit('telemetry:sample', ${JSON.stringify(restoreSample)});
        await new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve(true))));
        return true;
      })()`);
    }

    assert.deepEqual(consoleErrors, [], 'no renderer console errors');
    assert.deepEqual(logErrors, [], 'no CSP or browser log errors');
    if (captureDir) {
      const css = await fs.readFile(path.join(REPO_ROOT, 'src/renderer/styles.css'));
      await fs.writeFile(path.join(captureDir, 'measurements.json'), JSON.stringify({
        label: 'Headless Edge mock fixture, not WebView2, native app, or hardware',
        repoRoot: REPO_ROOT,
        cssSha256: createHash('sha256').update(css).digest('hex'),
        fixtureNote: 'Preview-only synthetic powerW=21.7 then emitted live sample powerW=33.3 and an unknown-state sample; renderer selects one GPU lane even when badge reports multiple GPUs.',
        widths: WIDTHS,
        themes: THEMES,
        initial,
        interaction,
        keyboard: { afterEnter, afterSpace },
        live,
        unknown: unknownResults,
        results,
      }, null, 2) + '\n');
    }
  } finally {
    try { cdp?.close(); } catch {}
    if (child) await stopEdgeProcess(child).catch(() => {});
    if (server) await server.close().catch(() => {});
    await fs.rm(root, { recursive: true, force: true }).catch(() => {});
  }
});
