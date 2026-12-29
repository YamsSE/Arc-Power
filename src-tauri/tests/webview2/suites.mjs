// CDP suite definitions for the agreed WebView2 subset:
//   dashboard, tuning (apply/waiver/fan), monitoring, profiles.
//
// scroll-restoration is opt-in. It is not part of that subset, and verify.mjs
// excludes it from --suites all. A zero #page range fails the step; it is not
// skipped, clamped, or resized.
//
// Every assertion runs in the page through Runtime.evaluate. Steps that need
// main-process visibility (tray rebuild counters, FPS poll counters, window-op
// counters, hotkey probes) are retired - see
// docs/agent-reference/ui-verify-coverage.md.

function q(value) {
  return JSON.stringify(value);
}

async function installFreshInstrumentation(cdp) {
  return cdp.send('Page.addScriptToEvaluateOnNewDocument', { source: `(() => {
    window.__freshReload = crypto.randomUUID();
    const freeze = Object.freeze;
    window.__restoreFreshFreeze = () => { Object.freeze = freeze; };
    Object.freeze = function(value) {
      if (value && typeof value === 'object' && typeof value.getCurrentSettings === 'function'
          && typeof value.autoOcGate === 'function') return value;
      return freeze(value);
    };
  })()` });
}

/** Restore the current mock document as well as future documents, even when
 * a fault-injection scenario throws. A failed cleanup is always reported. */
async function cleanupFreshInstrumentation(cdp, identifier) {
  const errors = [];
  try { await cdp.evaluate(`(() => { window.__restoreFreshBridge?.(); window.__restoreFreshFreeze?.(); })()`); }
  catch (error) { errors.push(`restore: ${error.message}`); }
  try { await cdp.send('Page.removeScriptToEvaluateOnNewDocument', { identifier }); }
  catch (error) { errors.push(`remove: ${error.message}`); }
  try {
    await cdp.reload();
    await cdp.waitFor(`window.arcPower && Object.isFrozen(window.arcPower) && !window.__freshReload`,
      { timeoutMs: 20000, description: 'uninstrumented bridge after reload' });
  } catch (error) { errors.push(`reload: ${error.message}`); }
  if (errors.length) throw new Error('Fresh-admission instrumentation cleanup failed: ' + errors.join('; '));
}

async function goto(ctx, page) {
  await ctx.cdp.evaluate(`location.hash = '#/${page}'`);
  await ctx.cdp.waitFor(`location.hash === '#/${page}'`, { timeoutMs: 5000, description: `#/${page}` });
}

async function text(ctx, selector) {
  return ctx.cdp.evaluate(`(document.querySelector(${q(selector)})?.textContent ?? '').trim()`);
}

async function clearToasts(ctx) {
  await ctx.cdp.evaluate(`document.querySelectorAll('.toast').forEach((toast) => toast.remove())`);
}

async function clickButtonByText(ctx, rootSelector, label) {
  return ctx.cdp.evaluate(`(() => {
    const root = document.querySelector(${q(rootSelector)}) ?? document;
    const button = Array.from(root.querySelectorAll('button')).find((candidate) => (candidate.textContent ?? '').trim() === ${q(label)} && !candidate.disabled);
    if (!button) return false;
    button.click();
    return true;
  })()`);
}

async function readSlider(ctx, control) {
  return ctx.cdp.evaluate(`(() => {
    const card = document.querySelector('.oc-card[data-control=${q(control)}]');
    const input = card?.querySelector('input[type="range"]');
    if (!input) return null;
    return {
      min: input.min === '' ? null : Number(input.min),
      max: input.max === '' ? null : Number(input.max),
      value: Number(input.value),
      readout: card.querySelector('.oc-value')?.textContent ?? '',
    };
  })()`);
}

function nextSliderValue(slider) {
  if (!slider || !Number.isFinite(slider.value)) return null;
  const up = slider.value + 10;
  if (slider.max !== null && Number.isFinite(slider.max) && up > slider.max) return slider.value - 10;
  return up;
}

async function setRange(ctx, control, value) {
  return ctx.cdp.evaluate(`(() => {
    const card = document.querySelector('.oc-card[data-control=${q(control)}]');
    const input = card?.querySelector('input[type="range"]');
    if (!input) return null;
    input.value = ${q(String(value))};
    input.dispatchEvent(new Event('input', { bubbles: true }));
    return card.querySelector('.oc-value')?.textContent ?? '';
  })()`);
}

const VISIBLE_APPLY = `(() => {
  const button = document.querySelector('.floating-apply');
  return !!button && button.hidden !== true;
})()`;

async function clickApply(ctx) {
  return ctx.cdp.evaluate(`(() => {
    const button = document.querySelector('.floating-apply');
    if (!button || button.hidden) return false;
    button.click();
    return true;
  })()`);
}

function profileRow(name) {
  return `Array.from(document.querySelectorAll('.profile-row')).find((row) => (row.querySelector('.profile-name')?.textContent ?? '').trim() === ${q(name)})`;
}

async function clickProfileRowButton(ctx, name, label) {
  return ctx.cdp.evaluate(`(() => {
    const row = ${profileRow(name)};
    if (!row) return false;
    const button = Array.from(row.querySelectorAll('button')).find((candidate) => (candidate.textContent ?? '').trim() === ${q(label)});
    if (!button) return false;
    button.click();
    return true;
  })()`);
}

const SCROLL_VIEWPORT = { width: 1280, height: 820, deviceScaleFactor: 1, mobile: false };
const SCROLL_OBSERVATION_MS = 1400;
const SETTINGS_READY = '#settings-root .settings-shortcut-card';
const PROFILES_READY = '#profiles-root .profile-list-card';
let scrollSuiteSerial = 0;

function scrollSuiteToken() {
  scrollSuiteSerial += 1;
  return `s${Date.now().toString(36)}${scrollSuiteSerial}${Math.random().toString(36).slice(2, 8)}`;
}

function settingsScrollHash() {
  return `#/settings?scroll-suite=${scrollSuiteToken()}`;
}

function wait(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

async function waitUntil(deadlineMs) {
  const remaining = deadlineMs - Date.now();
  if (remaining > 0) await wait(remaining);
}

function formatScrollMetrics(metrics) {
  if (!metrics) return 'missing';
  return `scrollTop=${metrics.scrollTop}, scrollLeft=${metrics.scrollLeft}, scrollHeight=${metrics.scrollHeight}, clientHeight=${metrics.clientHeight}, maxTop=${metrics.maxTop}`;
}

function assertPositiveRange(metrics, where) {
  if (!metrics || !(metrics.maxTop > 0)) {
    throw new Error(`${where}: #page scroll range is not positive (${formatScrollMetrics(metrics)})`);
  }
}

function assertExactlyZero(metrics, where, offset) {
  assertPositiveRange(metrics, where);
  if (metrics.scrollTop !== 0 || metrics.scrollLeft !== 0) {
    const restored = typeof offset === 'number' && Math.abs(metrics.scrollTop - offset) <= 1
      ? `; returned to captured offset ${offset}`
      : '';
    throw new Error(`${where}: #page scrollTop and scrollLeft must be exactly 0${restored} (${formatScrollMetrics(metrics)})`);
  }
}

function assertNearOffset(metrics, where, offset) {
  assertPositiveRange(metrics, where);
  if (!(metrics.maxTop > offset)) {
    throw new Error(`${where}: #page maxTop must be greater than captured offset ${offset} (${formatScrollMetrics(metrics)})`);
  }
  if (Math.abs(metrics.scrollTop - offset) > 1 || metrics.scrollLeft !== 0) {
    throw new Error(`${where}: #page scrollTop must be within 1px of ${offset} and scrollLeft 0 (${formatScrollMetrics(metrics)})`);
  }
}

async function withScrollViewport(ctx, run) {
  await ctx.cdp.send('Emulation.setDeviceMetricsOverride', SCROLL_VIEWPORT, ctx.timeoutMs);
  const frames = await ctx.cdp.evaluate(
    'new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve(true))))',
    { timeoutMs: ctx.timeoutMs },
  );
  if (frames !== true) throw new Error('two animation frames did not complete after setDeviceMetricsOverride');
  try {
    return await run();
  } finally {
    await ctx.cdp.send('Emulation.clearDeviceMetricsOverride', {}, ctx.timeoutMs).catch(() => {});
  }
}

async function measurePage(ctx) {
  const metrics = await ctx.cdp.evaluate(`(() => {
    const page = document.getElementById('page');
    if (!page) return null;
    return {
      scrollTop: page.scrollTop,
      scrollLeft: page.scrollLeft,
      scrollHeight: page.scrollHeight,
      clientHeight: page.clientHeight,
      maxTop: page.scrollHeight - page.clientHeight,
    };
  })()`, { timeoutMs: ctx.timeoutMs });
  if (!metrics) throw new Error('#page is missing');
  return metrics;
}

async function waitForSelector(ctx, selector) {
  const found = await ctx.cdp.waitFor(`!!document.querySelector(${q(selector)})`, {
    timeoutMs: ctx.timeoutMs,
    description: selector,
  });
  if (!found) throw new Error(`ready selector never appeared: ${selector}`);
}

async function assignLocationHash(ctx, hash) {
  await ctx.cdp.evaluate(`location.hash = ${q(hash)}`);
  const assignedAt = Date.now();
  await ctx.cdp.waitFor(`location.hash === ${q(hash)}`, {
    timeoutMs: ctx.timeoutMs,
    description: hash,
  });
  return assignedAt;
}

async function openReady(ctx, hash, selector) {
  const assignedAt = await assignLocationHash(ctx, hash);
  await waitForSelector(ctx, selector);
  const metrics = await measurePage(ctx);
  assertPositiveRange(metrics, `${hash} after ${selector}`);
  return { assignedAt, readyAt: Date.now(), metrics };
}

async function captureSettingsOffset(ctx) {
  const opened = await openReady(ctx, '#/settings', SETTINGS_READY);
  await waitUntil(opened.readyAt + SCROLL_OBSERVATION_MS);
  const applied = await ctx.cdp.evaluate(`(() => {
    const page = document.getElementById('page');
    if (!page) throw new Error('#page is missing');
    const maxTop = page.scrollHeight - page.clientHeight;
    if (!(maxTop > 0)) {
      throw new Error('#page scroll range is not positive (scrollTop=' + page.scrollTop + ', scrollLeft=' + page.scrollLeft + ', scrollHeight=' + page.scrollHeight + ', clientHeight=' + page.clientHeight + ', maxTop=' + maxTop + ')');
    }
    const target = Math.min(400, maxTop);
    page.scrollLeft = 0;
    page.scrollTop = target;
    return {
      target,
      scrollTop: page.scrollTop,
      scrollLeft: page.scrollLeft,
      scrollHeight: page.scrollHeight,
      clientHeight: page.clientHeight,
      maxTop: page.scrollHeight - page.clientHeight,
    };
  })()`, { timeoutMs: ctx.timeoutMs });
  if (!(applied.scrollTop > 0) || applied.scrollTop !== applied.target || applied.scrollLeft !== 0) {
    throw new Error(`applied #page scrollTop must be > 0 and equal ${applied.target} with scrollLeft 0 (${formatScrollMetrics(applied)})`);
  }
  return applied.scrollTop;
}

function assertReturnedToOffset(metrics, where, offset) {
  assertPositiveRange(metrics, where);
  if (Math.abs(metrics.scrollTop - offset) > 1 || metrics.scrollLeft !== 0) {
    throw new Error(`${where}: #page scrollTop must be within 1px of ${offset} and scrollLeft 0 (${formatScrollMetrics(metrics)})`);
  }
}

async function observeZero(ctx, where, offset, deadlineMs) {
  let metrics = await measurePage(ctx);
  assertExactlyZero(metrics, where, offset);
  while (Date.now() < deadlineMs) {
    await wait(Math.min(100, deadlineMs - Date.now()));
    metrics = await measurePage(ctx);
    assertExactlyZero(metrics, where, offset);
  }
  return metrics;
}

async function watchHistoryDestination(ctx, direction, hash, selector, where, offset) {
  await ctx.cdp.evaluate(direction === 'back' ? 'history.back()' : 'history.forward()');
  await ctx.cdp.waitFor(`location.hash === ${q(hash)}`, {
    timeoutMs: ctx.timeoutMs,
    description: `${where} hash ${hash}`,
  });
  const navigatedAt = Date.now();
  await waitForSelector(ctx, selector);
  return observeZero(ctx, where, offset, navigatedAt + SCROLL_OBSERVATION_MS);
}

async function waitForReplacedSettings(ctx, token) {
  const found = await ctx.cdp.waitFor(`(() => {
    const root = document.getElementById('settings-root');
    return !!document.querySelector(${q(SETTINGS_READY)}) && !!root && root.__scrollSuiteToken !== ${q(token)};
  })()`, {
    timeoutMs: ctx.timeoutMs,
    description: 'replaced #settings-root',
  });
  if (!found) throw new Error('ready selector never appeared or #settings-root was not replaced');
  const metrics = await measurePage(ctx);
  assertPositiveRange(metrics, 'replaced #settings-root');
  return metrics;
}

async function assertFocusinStaysZero(ctx, token, assignedAt) {
  const deadline = assignedAt + SCROLL_OBSERVATION_MS;
  let replaced = false;
  for (;;) {
    const state = await ctx.cdp.evaluate(`(() => {
      const page = document.getElementById('page');
      const root = document.getElementById('settings-root');
      if (!page) return null;
      const ready = !!document.querySelector(${q(SETTINGS_READY)});
      return {
        scrollTop: page.scrollTop,
        scrollLeft: page.scrollLeft,
        scrollHeight: page.scrollHeight,
        clientHeight: page.clientHeight,
        maxTop: page.scrollHeight - page.clientHeight,
        ready,
        replaced: !!root && root.__scrollSuiteToken !== ${q(token)},
      };
    })()`, { timeoutMs: ctx.timeoutMs });
    if (!state) throw new Error('input-cancel focusin: #page is missing');
    if (state.scrollTop !== 0 || state.scrollLeft !== 0) {
      throw new Error(`input-cancel focusin: #page scroll must stay exactly 0 (${formatScrollMetrics(state)})`);
    }
    if (state.ready && state.replaced) {
      replaced = true;
      assertPositiveRange(state, 'input-cancel focusin after replaced #settings-root');
    }
    if (replaced && Date.now() >= deadline) return state;
    if (!replaced && Date.now() >= assignedAt + ctx.timeoutMs) {
      throw new Error(`input-cancel focusin: ready selector never appeared or #settings-root was not replaced (${formatScrollMetrics(state)})`);
    }
    await wait(100);
  }
}

export const SUITES = {
  'recovered-retest': {
    description: 'Mock-only recovered retest status, reload and fail-closed start',
    steps: [{
      name: 'retest-variants-and-reload',
      async run(ctx) {
        const fixtures = [
          ['available', 'ready to re-apply and test'], ['recovery_pending', 'recovery is pending'],
          ['authority_unproven', 'authority could not be established'],
          ['reconciliation_required', 'until recovery is reconciled'],
          ['device_unavailable', 'device is unavailable'], ['no_proven_candidate', 'No proven settings'],
          ['not_supported', 'not supported yet'], ['consumed', 'no longer available'], ['stale', 'out of date'],
        ];
        for (const [fixture, expected] of fixtures) {
          ctx.setRecoveredRetestFixture(fixture);
          const loaded = new Promise(resolve => {
            const off = ctx.cdp.on('Page.loadEventFired', () => { off(); resolve(); });
          });
          await ctx.cdp.send('Page.reload');
          await loaded;
          if (fixture === 'not_supported') {
            await ctx.cdp.waitFor(`typeof window.arcPower?.recoveredRetestStatus === 'function' && !!document.querySelector('.card-grid .device-card')`,
              { timeoutMs: ctx.timeoutMs, description: 'bridge and ordinary startup ready' });
            const status = await ctx.cdp.evaluate('window.arcPower.recoveredRetestStatus()');
            if (status.state !== 'unavailable' || status.reason !== 'not_supported') throw new Error('unsupported fixture status missing');
            const displayed = await ctx.cdp.evaluate(`Array.from(document.querySelectorAll('.toast')).some(t => (t.textContent ?? '').includes(${q(expected)}))`);
            if (displayed) throw new Error('unsupported status appeared on ordinary startup');
          } else {
            await ctx.cdp.waitFor(`Array.from(document.querySelectorAll('.toast')).some(t => (t.textContent ?? '').includes(${q(expected)}))`,
              { timeoutMs: ctx.timeoutMs, description: `retest ${fixture} after reload` });
          }
          const actions = await ctx.cdp.evaluate(`Array.from(document.querySelectorAll('button.toast-action')).filter(b => (b.textContent ?? '').trim() === 'Re-test recovered settings').length`);
          if (fixture === 'available' ? actions !== 1 : actions !== 0) throw new Error(`retest action count ${actions} for ${fixture}`);
        }
        // The mock host has no start interception point for the renderer's
        // click closure, so the bridge is exercised directly: the stale
        // revision is refused and the current identity is rejected by the mock
        // host. One-shot click gating and the exact request payload are proven
        // by the renderer unit test, not here.
        const results = await ctx.cdp.evaluate(`Promise.all([
          window.arcPower.startRecoveredRetest({offerId:'mock-offer',revision:'old'}),
          window.arcPower.startRecoveredRetest({offerId:'mock-offer',revision:'mock-revision'}),
          window.arcPower.startRecoveredRetest({offerId:'mock-offer',revision:'mock-revision'})])`);
        if (results.some(result => result.outcome !== 'rejected') || results[0].status.state !== 'stale') {
          throw new Error(`retest rejection mismatch: ${JSON.stringify(results)}`);
        }
        return 'all nine statuses read on reload; only available renders one CTA; ordinary unsupported startup stays quiet; stale identity and repeated start reject (the mock cannot observe the click closure)';
      },
    }],
  },
  dashboard: {
    description: 'Shell chrome, dashboard cards and the live Performance Pulse',
    steps: [
      {
        name: 'shell-chrome',
        async run(ctx) {
          await ctx.cdp.waitFor(`document.querySelectorAll('.sidebar-nav .sidebar-link').length === 8`, { timeoutMs: 20000, description: '8 sidebar nav links' });
          const brand = await text(ctx, '.sidebar-brand');
          if (!brand.includes('Arc Power')) throw new Error(`sidebar brand is '${brand}' (expected the Arc Power wordmark)`);
          const logo = await ctx.cdp.evaluate(`(() => {
            const image = document.querySelector('.sidebar-brand img.sidebar-brand-logo');
            return image ? { complete: image.complete, width: image.naturalWidth, height: image.naturalHeight } : null;
          })()`);
          if (!logo || !logo.complete || logo.width <= 0 || logo.height <= 0) {
            throw new Error(`the sidebar app mark is missing or not loaded: ${JSON.stringify(logo)}`);
          }
          const boot = ctx.boot ?? { appeared: false };
          return `8 nav links; brand '${brand.trim()}'; app mark ${logo.width}x${logo.height}; boot waiver prompt ${boot.appeared ? `shown and closed via ${boot.closedWith}` : 'not shown'}`;
        },
      },
      {
        name: 'version-line',
        async run(ctx) {
          await ctx.cdp.waitFor(`(document.querySelector('.sidebar-app-version')?.textContent ?? '').trim().length > 0`, { timeoutMs: 10000, description: 'sidebar app version line' });
          const version = await text(ctx, '.sidebar-app-version');
          if (!/^\d+\.\d+\.\d+/.test(version)) throw new Error(`sidebar version line is '${version}' (expected a semver display)`);
          return `sidebar version '${version}'`;
        },
      },
      {
        name: 'dashboard-cards',
        async run(ctx) {
          await ctx.cdp.waitFor(`!!document.querySelector('.card-grid .device-card')`, { timeoutMs: 15000, description: 'dashboard GPU device card' });
          const titles = await ctx.cdp.evaluate(`Array.from(document.querySelectorAll('.card-grid > .card .card-title')).map((title) => (title.textContent ?? '').trim())`);
          if (titles[0] !== 'CPU & Memory') throw new Error(`the first card-grid card is '${titles[0] ?? 'none'}' (expected 'CPU & Memory')`);
          const gpuTitle = await text(ctx, '.device-card .card-title');
          // Multi-GPU sessions number the card ('GPU 1'), so accept both shapes.
          if (!/^GPU( \d+)?$/.test(gpuTitle)) throw new Error(`the device card title is '${gpuTitle}' (expected 'GPU' or 'GPU <n>')`);
          return `card-grid titles: ${titles.join(' | ')}`;
        },
      },
      {
        name: 'retired-chrome-absent',
        async run(ctx) {
          const probe = await ctx.cdp.evaluate(`(() => ({
            pci: document.body.textContent.includes('PCI\\\\'),
            statusDot: !!document.querySelector('.gpu-header .status-dot'),
            serviceStatus: document.body.textContent.includes('Service Status'),
            igs: document.body.textContent.includes('IGS'),
          }))()`);
          if (probe.pci) throw new Error('a PCI ID is still rendered somewhere in the UI');
          if (probe.statusDot) throw new Error('the retired header status dot is back');
          if (probe.serviceStatus) throw new Error('the retired "Service Status" label is back');
          if (probe.igs) throw new Error('IGS is surfaced again as a status item');
          return 'no PCI ID, no status dot, no Service Status/IGS label';
        },
      },
      {
        name: 'sysinfo-card',
        async run(ctx) {
          await ctx.cdp.waitFor(`!!document.querySelector('.sysinfo-card')`, { timeoutMs: 10000, description: 'CPU & Memory card' });
          const rows = await ctx.cdp.evaluate(`Object.fromEntries(Array.from(document.querySelectorAll('.sysinfo-card .kv')).map((row) => [row.getAttribute('data-label'), (row.textContent ?? '').trim()]))`);
          if (rows.CPU !== 'Intel(R) Core(TM) i7-14700K') throw new Error(`CPU row is '${rows.CPU}' (expected the sysinfo fixture name)`);
          if (!/^G\.Skill 32 GB DDR5 @ \d+ MHz$/.test(rows.Memory ?? '')) throw new Error(`Memory row is '${rows.Memory}' (expected 'G.Skill 32 GB DDR5 @ <n> MHz')`);
          return `CPU '${rows.CPU}'; Memory '${rows.Memory}'; Mainboard '${rows.Mainboard ?? '-'}'`;
        },
      },
      {
        name: 'performance-pulse',
        async run(ctx) {
          await ctx.cdp.waitFor(`document.querySelectorAll('.dashboard-pulse-lane').length > 0`, { timeoutMs: 15000, description: 'Performance Pulse lane' });
          const lanes = await ctx.cdp.evaluate(`document.querySelectorAll('.dashboard-pulse-lane').length`);
          const labels = await ctx.cdp.evaluate(`Array.from(document.querySelectorAll('.dashboard-pulse-metric')).map((metric) => (metric.querySelector('.dashboard-pulse-label')?.textContent ?? '').trim())`);
          const expected = Array.from({ length: lanes }, () => ['GPU utilization', 'GPU temperature', 'GPU power', 'VRAM in use']).flat();
          if (labels.join(',') !== expected.join(',')) throw new Error(`pulse metrics are '${labels.join(',')}' (expected '${expected.join(',')}')`);
          const art = await ctx.cdp.evaluate(`Array.from(document.querySelectorAll('.dashboard-pulse-lane')).every((lane) => {
            const image = lane.querySelector('.dashboard-pulse-visual > .dashboard-retail-art-slot img.dashboard-retail-art-asset');
            return !!image && /\\/gpu\\/[a-z0-9-]+\\.webp$/i.test(image.getAttribute('src') ?? '');
          })`);
          if (!art) throw new Error('a Performance Pulse lane is missing its GPU retail artwork slot');
          const values = await ctx.cdp.evaluate(`Array.from(document.querySelectorAll('.dashboard-pulse-metric')).map((metric) => [metric.dataset.pulseMetric, (metric.querySelector('.dashboard-pulse-value')?.textContent ?? '').trim()])`);
          if (values.some(([, value]) => value === '')) throw new Error('a Performance Pulse metric rendered no value node');
          return `${lanes} pulse lane(s); metrics ${labels.join(', ')}; values ${values.map(([id, value]) => `${id}=${value}`).join(' ')}; retail artwork present`;
        },
      },
      {
        name: 'performance-pulse-live',
        async run(ctx) {
          // The Electron mock pinned GPU utilization at 42. The native mock may
          // not have delivered telemetry samples yet, so pin the numeric
          // contract instead of the fixture constant and report the gap.
          const deadline = Date.now() + 10000;
          let util = '-';
          while (Date.now() < deadline) {
            util = await ctx.cdp.evaluate(`(document.querySelector('.dashboard-pulse-metric[data-pulse-metric="gpu-util"] .dashboard-pulse-value')?.textContent ?? '').trim()`);
            if (util !== '' && util !== '-') break;
            await new Promise((resolve) => setTimeout(resolve, 200));
          }
          const numeric = Number(util);
          if (util === '-' || !Number.isFinite(numeric)) {
            return { skip: `GPU utilization stayed '${util}' - the native mock has not delivered telemetry samples yet (the Electron mock pinned 42)` };
          }
          if (numeric < 0 || numeric > 100) throw new Error(`GPU utilization ${util} is outside 0..100`);
          return `GPU utilization ${util} within 0..100`;
        },
      },
      {
        name: 'theme-boot',
        async run(ctx) {
          const theme = await ctx.cdp.evaluate(`document.documentElement.dataset.theme ?? ''`);
          if (!['classic', 'dark', 'light', 'red', 'yellow', 'midnight'].includes(theme)) throw new Error(`boot theme attribute is '${theme}' (expected a known theme id)`);
          const background = await ctx.cdp.evaluate(`getComputedStyle(document.documentElement).getPropertyValue('--bg').trim()`);
          if (!background) throw new Error('the --bg theme token is empty');
          if (theme === 'classic' && background.toLowerCase() !== '#070a1c') throw new Error(`classic --bg is '${background}' (expected '#070a1c')`);
          return `theme '${theme}', --bg '${background}'`;
        },
      },
    ],
  },

  'auto-preflight': {
    description: 'Auto Tuning passing Undervolt preflight',
    steps: [{
      name: 'undervolt-passing-preflight',
      async run(ctx) {
        await goto(ctx, 'tuning');
        await ctx.cdp.waitFor(`document.querySelector('.auto-oc-open:not([hidden])')`, { timeoutMs: 15000 });
        await ctx.cdp.evaluate(`document.querySelector('.auto-oc-open').click()`);
        await ctx.cdp.waitFor(`document.querySelector('.auto-oc-mode-button[data-mode="vf"]')`, { timeoutMs: 15000 });
        await ctx.cdp.evaluate(`document.querySelector('.auto-oc-mode-button[data-mode="vf"]').click()`);
        const state = await ctx.cdp.evaluate(`(() => ({
          summary: document.querySelector('.auto-oc-preflight-summary')?.textContent,
          kind: document.querySelector('.auto-oc-preflight-summary')?.dataset.state,
          disabled: document.querySelector('.auto-oc-uv-run')?.disabled,
        }))()`);
        if (state.kind !== 'ok' || state.disabled !== false) throw new Error(`passing UV preflight disagrees with CTA: ${JSON.stringify(state)}`);
        return JSON.stringify(state);
      },
    }, {
      name: 'overclock-nonzero-offset-blocked',
      async run(ctx) {
        const applied = await ctx.cdp.evaluate(`(async () => {
          const api = window.arcPower;
          const [health, devices] = await Promise.all([api.health(), api.listDevices()]);
          if (health.backend !== 'mock' || devices[0]?.backendKind !== 'mock') throw Error('host or device is not mock');
          await api.waiverAccept(0);
          await api.applySettings(0, { gpuFreqOffsetMhz: 25 });
          return (await api.getCurrentSettings(0)).gpuFreqOffsetMhz;
        })()`);
        if (applied !== 25) throw new Error(`mock offset readback is ${JSON.stringify(applied)}`);
        await ctx.cdp.evaluate(`document.querySelector('.auto-oc-mode-button[data-mode="core"]').click()`);
        await ctx.cdp.evaluate(`Array.from(document.querySelectorAll('button')).find(b => b.textContent.trim() === 'Refresh' && !b.disabled)?.click()`);
        await ctx.cdp.waitFor(`document.querySelector('.auto-oc-preflight-summary')?.textContent?.includes('Stock core')`, { timeoutMs: 15000 });
        const blocked = await ctx.cdp.evaluate(`({summary: document.querySelector('.auto-oc-preflight-summary')?.textContent, disabled: document.querySelector('.auto-oc-run')?.disabled})`);
        if (!blocked.disabled || !blocked.summary.includes('Zero core offsets')) throw new Error(`nonzero offset was not blocked: ${JSON.stringify(blocked)}`);
        const restored = await ctx.cdp.evaluate(`(async () => { await window.arcPower.applySettings(0, { gpuFreqOffsetMhz: 0 }); return (await window.arcPower.getCurrentSettings(0)).gpuFreqOffsetMhz; })()`);
        if (restored !== 0) throw new Error(`mock offset cleanup failed: ${JSON.stringify(restored)}`);
        return JSON.stringify(blocked);
      },
    }],
  },

  'auto-fresh-admission': {
    description: 'Mock-only post-consent fresh-admission fault injection',
    steps: [{
      name: 'fresh-reads-before-writes',
      async run(ctx) {
        // The production bridge is frozen. Only in this isolated mock test,
        // leave that one object mutable so its reads/writes can be instrumented.
        const installed = await installFreshInstrumentation(ctx.cdp);
        try {
          const records = [];
          for (const scenario of ['state-error', 'caps-error', 'voltage', 'curve', 'late-voltage', 'late-curve', 'uv-state-error', 'uv-voltage', 'valid', 'final-voltage', 'final-curve-missing', 'final-curve-invalid', 'final-vf-unsupported', 'final-range-missing', 'final-range-invalid', 'final-state-error', 'final-caps-error', 'final-state-null', 'final-caps-null', 'final-gate', 'final-not-elevated', 'final-profile', 'final-sleep', 'final-stability', 'final-journal', 'final-valid']) {
            const previous = await ctx.cdp.evaluate(`window.__freshReload ?? null`);
            await ctx.cdp.reload();
            await ctx.cdp.waitFor(`window.__freshReload && window.__freshReload !== ${q(previous)}`, { timeoutMs: 20000 });
            await ctx.cdp.waitFor(`document.querySelectorAll('.card-grid .device-card').length > 0 || document.querySelectorAll('.oc-card').length >= 4`, { timeoutMs: 20000 });
            const setup = await ctx.cdp.evaluate(`(async () => {
              const api = window.arcPower;
              const [health, devices] = await Promise.all([api.health(), api.listDevices()]);
              if (health.backend !== 'mock' || devices[0]?.backendKind !== 'mock' || Object.isFrozen(api)) return false;
              const original = Object.fromEntries(['getCurrentSettings','getCapabilities','autoOcGate','health','registryCatalog','waiverAccept','ocModeSet','autoOcJournalWrite','applySettings','ocModeGet','profilesList','arcSleepStateGet','stabilityRunStatus','autoOcJournalGet'].map(k => [k,api[k]]));
              window.__restoreFreshBridge = () => { for (const [name, method] of Object.entries(original)) api[name] = method; };
              const test = window.__freshAdmissionTest = { armed: false, promoted: false, finalReads: 0, stateReads: 0, writes: [], modeTargets: [], deviceKey: devices[0].deviceKey, scenario: ${q(scenario)} };
              api.getCurrentSettings = async id => {
                if (test.armed) test.stateReads++;
                if (test.armed && (test.scenario === 'state-error' || test.scenario === 'uv-state-error')) throw Error('injected state read failure');
                if (test.promoted) {
                  test.finalReads++;
                  if (test.scenario === 'final-state-error') throw Error('injected final state failure');
                  if (test.scenario === 'final-state-null') return null;
                }
                const state = await original.getCurrentSettings(id);
                const result = { ...state, fanMode: 'auto' };
                if (test.armed && (test.scenario === 'voltage' || test.scenario === 'uv-voltage' || (test.scenario === 'late-voltage' && test.stateReads >= 2))) result.gpuVoltOffsetV = 0.05;
                if (test.armed && (test.scenario === 'curve' || (test.scenario === 'late-curve' && test.stateReads >= 2))) result.vfCurve = state.vfCurve.map((p,i) => i === 1 ? {...p, freqMhz: p.freqMhz + 10} : p);
                if (test.promoted && test.scenario === 'final-voltage') result.gpuVoltOffsetV = 0.05;
                if (test.promoted && test.scenario === 'final-curve-missing') result.vfCurve = null;
                if (test.promoted && test.scenario === 'final-curve-invalid') result.vfCurve = [{voltageV: 0.8, freqMhz: 1000}];
                return result;
              };
              api.getCapabilities = async id => {
                if (test.armed && test.scenario === 'caps-error') throw Error('injected caps read failure');
                if (test.promoted && test.scenario === 'final-caps-error') throw Error('injected final caps failure');
                if (test.promoted && test.scenario === 'final-caps-null') return null;
                const caps = await original.getCapabilities(id);
                if (test.promoted && test.scenario === 'final-vf-unsupported') return { ...caps, controls: { ...caps.controls, vfCurve: false } };
                if (test.promoted && test.scenario === 'final-range-missing') return { ...caps, vfCurveRange: null };
                if (test.promoted && test.scenario === 'final-range-invalid') return { ...caps, vfCurveRange: { ...caps.vfCurveRange, maxPoints: 1 } };
                return caps;
              };
              // Simulate renderer live admission while the verified host remains mock-only.
              api.health = async () => ({ ...(await original.health()), backend: 'test-live' });
              api.autoOcGate = async () => ({ ...(await original.autoOcGate()), enabled: !(test.promoted && test.scenario === 'final-gate'), elevated: !(test.promoted && test.scenario === 'final-not-elevated'), preview: false, build: 'dev' });
              api.profilesList = async () => {
                const profiles = await original.profilesList();
                return test.promoted && test.scenario === 'final-profile'
                  ? { ...profiles, settings: { ...profiles.settings, activeProfileId: 'test-active' }, profiles: [{ id: 'test-active', deviceKey: devices[0].deviceKey }] }
                  : profiles;
              };
              api.arcSleepStateGet = async () => test.promoted && test.scenario === 'final-sleep'
                ? { ...(await original.arcSleepStateGet()), policy: 'adaptive', status: 'adaptive' } : original.arcSleepStateGet();
              api.stabilityRunStatus = async () => test.promoted && test.scenario === 'final-stability' ? { state: 'running' } : original.stabilityRunStatus();
              api.autoOcJournalGet = async () => test.promoted && test.scenario === 'final-journal'
                ? { runId: 'other-sweep', phase: 'soaking', stage: 'core' } : original.autoOcJournalGet();
              api.registryCatalog = async () => { const result = await original.registryCatalog(); test.armed = true; return { ...result, tdrPolicy: null }; };
              for (const name of ['waiverAccept','ocModeSet','autoOcJournalWrite','applySettings']) {
                api[name] = async () => { test.writes.push(name); throw Error('mock write sentinel'); };
              }
              if (test.scenario.startsWith('final-')) {
                api.ocModeGet = async () => ({ ocMode: 'stock' });
                api.waiverAccept = async () => { test.writes.push('waiverAccept'); return { accepted: true }; };
                api.ocModeSet = async (mode, id, key) => { test.writes.push('ocModeSet:' + mode); test.modeTargets.push({ mode, id, key }); test.promoted = mode === 'advanced'; return { ocMode: mode }; };
              }
              return true;
            })()`);
            if (!setup) throw new Error('test bridge unavailable or host is not mock');
            await goto(ctx, 'tuning');
            await ctx.cdp.waitFor(`document.querySelector('.auto-oc-open:not([hidden])')`, { timeoutMs: 15000 });
            await ctx.cdp.evaluate(`document.querySelector('.auto-oc-open').click()`);
            if (scenario.startsWith('uv-')) {
              await ctx.cdp.waitFor(`document.querySelector('.auto-oc-mode-button[data-mode="vf"]')`, { timeoutMs: 15000 });
              await ctx.cdp.evaluate(`document.querySelector('.auto-oc-mode-button[data-mode="vf"]').click()`);
            }
            await ctx.cdp.waitFor(`document.querySelector('.auto-oc-run') && !document.querySelector('.auto-oc-run').disabled`, { timeoutMs: 15000 });
            await ctx.cdp.evaluate(`document.querySelector('.auto-oc-run').click()`);
            if (scenario === 'final-valid') {
              await ctx.cdp.waitFor(`window.__freshAdmissionTest.writes.includes('autoOcJournalWrite')`, { timeoutMs: 15000, description: 'valid final snapshot reaches journal sentinel' });
            } else if (scenario.startsWith('final-')) {
              await ctx.cdp.waitFor(`window.__freshAdmissionTest.writes.includes('ocModeSet:stock')`, { timeoutMs: 15000, description: scenario + ' restores promotion' });
            } else if (scenario === 'valid') {
              await ctx.cdp.waitFor(`window.__freshAdmissionTest.writes.length > 0`, { timeoutMs: 15000, description: 'valid snapshot reaching waiver sentinel' });
            } else if (scenario.endsWith('-error')) {
              await ctx.cdp.waitFor(`document.body.innerText.includes('Could not read Auto Tuning preflight')`, { timeoutMs: 15000, description: scenario });
            } else {
              await ctx.cdp.waitFor(`document.querySelector('.auto-oc-run')?.disabled === true`, { timeoutMs: 15000, description: scenario });
            }
            const result = await ctx.cdp.evaluate(`({writes: window.__freshAdmissionTest.writes, stateReads: window.__freshAdmissionTest.stateReads, finalReads: window.__freshAdmissionTest.finalReads, modeTargets: window.__freshAdmissionTest.modeTargets, deviceKey: window.__freshAdmissionTest.deviceKey})`);
            const { writes } = result;
            if (scenario.startsWith('late-') && result.stateReads < 2) throw new Error(`${scenario}: second state read was not reached`);
            if (scenario.startsWith('final-') && !writes.includes('ocModeSet:advanced')) throw new Error(`${scenario}: promotion was not reached`);
            if (scenario.startsWith('final-') && !scenario.endsWith('caps-error') && result.finalReads < 1) throw new Error(`${scenario}: final state read was not reached`);
            if (scenario.startsWith('final-') && result.modeTargets.some(target => target.id !== 0 || target.key !== result.deviceKey)) throw new Error(`${scenario}: mode operation changed target: ${JSON.stringify(result.modeTargets)}`);
            if (scenario.startsWith('final-') && scenario !== 'final-valid'
                ? writes.join(',') !== 'waiverAccept,ocModeSet:advanced,ocModeSet:stock'
                : scenario === 'final-valid' ? !writes.includes('autoOcJournalWrite')
                  : scenario === 'valid' ? writes.join(',') !== 'waiverAccept' : writes.length !== 0) {
              throw new Error(`${scenario}: unexpected writes ${JSON.stringify(writes)}`);
            }
            records.push({ scenario, stateReads: result.stateReads, finalReads: result.finalReads, writes });
          }
          return JSON.stringify(records);
        } finally {
          await cleanupFreshInstrumentation(ctx.cdp, installed.identifier);
        }
      },
    }],
  },

  'auto-fresh-cleanup-failure': {
    description: 'Mock bridge cleanup after an injected scenario error',
    steps: [{
      name: 'instrumentation-cleaned-after-failure',
      async run(ctx) {
        const installed = await installFreshInstrumentation(ctx.cdp);
        let expectedFailure = false;
        try {
          await ctx.cdp.reload();
          await ctx.cdp.waitFor(`window.__freshReload && window.arcPower`, { timeoutMs: 20000 });
          const mocked = await ctx.cdp.evaluate(`(async () => {
            const api = window.arcPower;
            const health = await api.health();
            if (health.backend !== 'mock' || Object.isFrozen(api)) return false;
            const original = api.health;
            window.__restoreFreshBridge = () => { api.health = original; };
            api.health = async () => ({ backend: 'injected' });
            return (await api.health()).backend === 'injected';
          })()`);
          if (!mocked) throw new Error('mock instrumentation setup failed');
          throw new Error('intentional scenario failure');
        } catch (error) {
          if (error.message !== 'intentional scenario failure') throw error;
          expectedFailure = true;
        } finally {
          await cleanupFreshInstrumentation(ctx.cdp, installed.identifier);
        }
        const clean = await ctx.cdp.evaluate(`(async () => ({ frozen: Object.isFrozen(window.arcPower), backend: (await window.arcPower.health()).backend, injected: !!window.__freshReload }))()`);
        if (!expectedFailure || !clean.frozen || clean.backend !== 'mock' || clean.injected) throw new Error(`cleanup failed: ${JSON.stringify(clean)}`);
        return 'intentional failure unwound to a frozen, uninstrumented mock bridge';
      },
    }],
  },

  tuning: {
    description: 'Tuning controls, apply/waiver gate and the inline fan editor',
    steps: [
      {
        name: 'tuning-controls',
        async run(ctx) {
          await goto(ctx, 'tuning');
          await ctx.cdp.waitFor(`document.querySelectorAll('.oc-card').length >= 4`, { timeoutMs: 15000, description: 'tuning control cards' });
          const title = await text(ctx, '.page-title');
          if (title !== 'Tuning') throw new Error(`page title is '${title}' (expected 'Tuning')`);
          const pl = await text(ctx, '.oc-card[data-control="powerLimitW"] .oc-sysman-limits');
          // The sysman PL1/PL2 read-out is a driver-detail line; assert it only
          // when this host renders it.
          if (pl && !/PL1\s+\d+(\.\d+)?\s*W\s*\/\s*PL2\s+\d+(\.\d+)?\s*W/.test(pl)) throw new Error(`power-limit PL1/PL2 read-out is '${pl}'`);
          const cards = await ctx.cdp.evaluate(`Array.from(document.querySelectorAll('.oc-card')).map((card) => card.getAttribute('data-control')).filter(Boolean)`);
          return `title 'Tuning'; ${cards.length} control cards (${cards.join(', ')}); PL read-out ${pl ? `'${pl}'` : 'absent in this host build'}`;
        },
      },
      {
        name: 'mode-row',
        async run(ctx) {
          const state = await ctx.cdp.evaluate(`(() => {
            const row = document.querySelector('.oc-mode-row');
            return {
              stock: Array.from(row?.querySelectorAll('.oc-mode-btn') ?? []).some((button) => button.textContent.trim() === 'Stock'),
              advanced: Array.from(row?.querySelectorAll('.oc-mode-btn') ?? []).some((button) => button.textContent.trim() === 'Advanced'),
              save: (row?.querySelector('.profile-save-btn')?.textContent ?? '').trim(),
            };
          })()`);
          // Battlemage (the default mock) has one native tuning surface, so the
          // legacy Stock/Advanced pills are intentionally hidden there.
          if ((state.stock || state.advanced) && !(state.stock && state.advanced)) throw new Error(`the OC-mode pills are partially rendered (${JSON.stringify(state)})`);
          if (!state.save) throw new Error('the Save as Profile action is missing from the mode row');
          await ctx.cdp.evaluate(`location.hash = '#/overclocking'`);
          await ctx.cdp.waitFor(`(document.querySelector('.page-title')?.textContent ?? '').trim() === 'Tuning' && document.querySelectorAll('.oc-card').length >= 4`, { timeoutMs: 8000, description: '#/overclocking alias to land on Tuning' });
          await ctx.cdp.evaluate(`location.hash = '#/tuning'`);
          const modeDetail = state.stock && state.advanced ? 'Stock/Advanced pills present' : 'Stock/Advanced pills hidden (Battlemage single tuning surface)';
          return `${modeDetail}; profile action '${state.save}'; '#/overclocking' alias lands on Tuning`;
        },
      },
      {
        name: 'apply-waiver',
        async run(ctx) {
          const slider = await readSlider(ctx, 'powerLimitW');
          if (!slider) throw new Error('the power-limit slider did not render');
          const next = nextSliderValue(slider);
          if (next === null || next === slider.value) throw new Error(`cannot derive a different slider value from ${JSON.stringify(slider)}`);
          await setRange(ctx, 'powerLimitW', next);
          await ctx.cdp.waitFor(VISIBLE_APPLY, { timeoutMs: 5000, description: 'floating Apply after a dirty slider' });
          const stateValue = () => ctx.cdp.evaluate(`window.arcPower.getCurrentSettings(0).then((state) => state.powerLimitW)`);
          const before = await stateValue();
          if (!(await clickApply(ctx))) throw new Error('the floating Apply button was not clickable');
          const outcomeExpression = `(() => {
            const title = document.querySelector('.modal .modal-title')?.textContent ?? '';
            if (title === 'Warranty waiver') return 'waiver';
            return document.querySelector('.toast-success') ? 'applied' : false;
          })()`;
          const outcome = await ctx.cdp.waitFor(outcomeExpression, { timeoutMs: 10000, description: 'waiver dialog or apply toast' });
          // The UI shows W while getCurrentSettings returns the percent-shaped
          // raw value on Battlemage: compare the slider and driver read-outs,
          // and use the raw state only to prove that something changed.
          const assertApplied = async (label) => {
            await ctx.cdp.waitFor(`!!document.querySelector('.toast-success')`, { timeoutMs: 10000, description: `${label} success toast` });
            const applied = await ctx.cdp.evaluate(`(() => {
              const card = document.querySelector('.oc-card[data-control=powerLimitW]');
              return {
                readout: Number.parseFloat(card?.querySelector('.oc-value')?.textContent ?? ''),
                driver: Number.parseFloat(card?.querySelector('.oc-driver-value')?.textContent ?? ''),
              };
            })()`);
            if (!Number.isFinite(applied.readout) || !Number.isFinite(applied.driver) || Math.abs(applied.readout - applied.driver) > 1) {
              throw new Error(`${label}: driver read-out ${JSON.stringify(applied)} does not match the slider read-out after the apply`);
            }
            const after = await stateValue();
            if (after === before) throw new Error(`${label}: the raw driver state did not change (${before}) after a successful apply`);
            return applied;
          };

          let detail;
          if (outcome === 'waiver') {
            await clearToasts(ctx);
            await ctx.cdp.evaluate(`document.querySelector('.modal button.btn-ghost')?.click()`);
            await ctx.cdp.waitFor(`!document.querySelector('.modal')`, { timeoutMs: 5000, description: 'waiver dialog to close on Cancel' });
            const afterCancel = await stateValue();
            if (afterCancel !== before) throw new Error(`Cancel still changed the driver state: ${before} -> ${afterCancel}`);
            await clickApply(ctx);
            await ctx.cdp.waitFor(`document.querySelector('.modal .modal-title')?.textContent === 'Warranty waiver'`, { timeoutMs: 8000, description: 'waiver dialog to reopen' });
            await clearToasts(ctx);
            await ctx.cdp.evaluate(`document.querySelector('.modal button.btn-danger')?.click()`);
            await ctx.cdp.waitFor(`!document.querySelector('.modal')`, { timeoutMs: 5000, description: 'waiver dialog to close on Accept' });
            const applied = await assertApplied('accepted apply');
            detail = `first apply prompted the waiver dialog; Cancel kept the state at ${before}; Accept applied ${applied.readout} W (driver ${applied.driver} W)`;
          } else {
            const applied = await assertApplied('apply');
            detail = `waiver already accepted at boot; apply was dialog-free (${applied.readout} W)`;
          }

          await clearToasts(ctx);
          const second = await readSlider(ctx, 'powerLimitW');
          const nextSecond = nextSliderValue(second);
          if (nextSecond === null || nextSecond === second?.value) throw new Error(`cannot derive a second slider value from ${JSON.stringify(second)}`);
          await setRange(ctx, 'powerLimitW', nextSecond);
          await ctx.cdp.waitFor(VISIBLE_APPLY, { timeoutMs: 5000, description: 'floating Apply before the second apply' });
          if (!(await clickApply(ctx))) throw new Error('the second Apply click did not register');
          await ctx.cdp.waitFor(`!!document.querySelector('.toast-success')`, { timeoutMs: 10000, description: 'second apply success toast' });
          if (await ctx.cdp.evaluate(`!!document.querySelector('.modal')`)) throw new Error('the second apply re-opened the waiver dialog');
          return `${detail}; a second apply was dialog-free`;
        },
      },      {
        name: 'fan-editor',
        async run(ctx) {
          await ctx.cdp.evaluate(`location.hash = '#/fan'`);
          await ctx.cdp.waitFor(`(document.querySelector('.page-title')?.textContent ?? '').trim() === 'Tuning' && !!document.querySelector('.fan-card')`, { timeoutMs: 10000, description: '#/fan lands on Tuning with the fan card' });
          const chips = await ctx.cdp.evaluate(`Array.from(document.querySelectorAll('.fan-mode-toggle .chip')).map((chip) => ({ label: (chip.textContent ?? '').trim(), disabled: chip.disabled }))`);
          if (!chips.some((chip) => chip.label === 'Fixed')) throw new Error(`the always-rendered Fixed chip is missing (${JSON.stringify(chips)})`);
          const dots = await ctx.cdp.evaluate(`document.querySelectorAll('.fan-dot').length`);
          if (dots === 0) {
            return { skip: `fan card rendered (${chips.map((chip) => chip.label).join('/')}) but this featureset exposes no editable curve dots` };
          }
          if (!(await clickButtonByText(ctx, '#page', 'Remove point'))) {
            return { skip: `${dots} fan dots rendered but no enabled Remove point button - the curve is saturated or read-only` };
          }
          await ctx.cdp.waitFor(`document.querySelectorAll('.fan-dot').length === ${dots - 1}`, { timeoutMs: 5000, description: 'fan point removal' });
          if (!(await clickButtonByText(ctx, '#page', 'Add point'))) throw new Error('the Add point button is missing after a removal');
          await ctx.cdp.waitFor(`document.querySelectorAll('.fan-dot').length === ${dots}`, { timeoutMs: 5000, description: 'fan point re-add' });
          return `fan editor round trip ${dots} -> ${dots - 1} -> ${dots} points; modes ${chips.map((chip) => `${chip.label}${chip.disabled ? '(disabled)' : ''}`).join('/')}`;
        },
      },
    ],
  },

  monitoring: {
    description: 'Telemetry panels, readout labels/values and live graph canvases',
    steps: [
      {
        name: 'telemetry-panels',
        async run(ctx) {
          await goto(ctx, 'monitoring');
          await ctx.cdp.waitFor(`document.querySelectorAll('.telemetry-panel').length > 0`, { timeoutMs: 20000, description: 'telemetry panels' });
          const titles = await ctx.cdp.evaluate(`Array.from(document.querySelectorAll('.telemetry-panel-title')).map((title) => (title.textContent ?? '').trim())`);
          const counts = await ctx.cdp.evaluate(`(() => ({
            gpu: document.querySelectorAll('.telemetry-panel[data-telemetry-panel^="gpu-"]:not([data-telemetry-panel^="gpu-memory-"])').length,
            memory: document.querySelectorAll('.telemetry-panel[data-telemetry-panel^="gpu-memory-"]').length,
          }))()`);
          if (counts.memory !== counts.gpu) throw new Error(`GPU/GPU-memory panels are not paired: ${JSON.stringify(counts)}`);
          return `${titles.length} panel(s): ${titles.join(', ')}; GPU panels ${counts.gpu}${counts.gpu === 0 ? ' (none in this host build)' : ''}`;
        },
      },
      {
        name: 'gpu-memory-pairing',
        async run(ctx) {
          const counts = await ctx.cdp.evaluate(`(() => ({
            gpu: document.querySelectorAll('.telemetry-panel[data-telemetry-panel^="gpu-"]:not([data-telemetry-panel^="gpu-memory-"])').length,
            memory: document.querySelectorAll('.telemetry-panel[data-telemetry-panel^="gpu-memory-"]').length,
            pairs: Array.from(document.querySelectorAll('.telemetry-gpu-pair')).map((pair) => pair.querySelectorAll('.telemetry-panel').length),
          }))()`);
          if (counts.gpu === 0) return { skip: 'no GPU telemetry panels rendered by this host build - GPU/memory pairing not asserted' };
          if (counts.memory !== counts.gpu) throw new Error(`GPU/GPU-memory panels are not paired: ${JSON.stringify(counts)}`);
          if (counts.pairs.length !== counts.gpu || counts.pairs.some((size) => size !== 2)) throw new Error(`each GPU must own one GPU/memory card pair: ${JSON.stringify(counts.pairs)}`);
          return `${counts.gpu} GPU/memory pair(s), each with 2 panels`;
        },
      },
      {
        name: 'panel-collapse',
        async run(ctx) {
          const head = `document.querySelector('.telemetry-panel-head')`;
          await ctx.cdp.evaluate(`${head}.click()`);
          await ctx.cdp.waitFor(`document.querySelector('.telemetry-panel-body')?.hidden === true`, { timeoutMs: 5000, description: 'metric panel to collapse' });
          await ctx.cdp.evaluate(`${head}.click()`);
          await ctx.cdp.waitFor(`document.querySelector('.telemetry-panel-body')?.hidden === false`, { timeoutMs: 5000, description: 'metric panel to expand' });
          return 'metric panel header toggles collapse/expand';
        },
      },
      {
        name: 'readout-labels',
        async run(ctx) {
          const labels = await ctx.cdp.evaluate(`(() => {
            const read = (group) => Array.from(document.querySelectorAll('#mon-readout-' + group + ' .stat-label')).map((label) => (label.textContent ?? '').trim());
            return { cpu: read('cpu'), gpu: read('gpu'), memory: read('gpu-memory') };
          })()`);
          if (labels.cpu.join(',') !== 'Util,Core Frequency,Temperature,Power') {
            throw new Error(`monitoring CPU group order is '${labels.cpu.join(',')}' (expected 'Util,Core Frequency,Temperature,Power')`);
          }
          if (labels.gpu.length) {
            for (const want of ['Util', 'Core clock', 'Temperature', 'Power']) {
              if (!labels.gpu.includes(want)) throw new Error(`monitoring GPU group is missing '${want}' (${labels.gpu.join(',')})`);
            }
          }
          if (labels.memory.length && !labels.memory.includes('VRAM in use')) throw new Error(`monitoring GPU-memory group is missing 'VRAM in use' (${labels.memory.join(',')})`);
          if ([...labels.gpu, ...labels.memory].some((label) => label === 'Utilization' || label === 'GPU memory')) throw new Error('the retired Utilization/GPU memory labels are back');
          return `CPU '${labels.cpu.join(',')}' | GPU '${labels.gpu.join(',') || '(absent)'}' | GPU memory '${labels.memory.join(',') || '(absent)'}'`;
        },
      },
      {
        name: 'readout-values',
        async run(ctx) {
          // The Electron mock pinned CPU Util 42 / 4.3 GHz / 3.0 GB / 0.652 V.
          // Only assert those when samples actually arrive; a native mock with
          // no telemetry renders the honest '-' and is reported as a skip.
          const deadline = Date.now() + 15000;
          let util = null;
          while (Date.now() < deadline) {
            util = await ctx.cdp.evaluate(`Array.from(document.querySelectorAll('#mon-readout-cpu .stat-tile')).find((tile) => (tile.querySelector('.stat-label')?.textContent ?? '').trim() === 'Util')?.querySelector('.stat-value')?.textContent ?? null`);
            if (util !== null && util !== '-') break;
            await new Promise((resolve) => setTimeout(resolve, 200));
          }
          if (util === null || util === '-') {
            return { skip: `CPU Util stayed '${util ?? '(missing)'}' - the native mock delivered no telemetry samples, so the value pins (42 / 4.3 GHz / 3.0 GB / 0.652 V) are not asserted` };
          }
          if (util !== '42') throw new Error(`CPU Util tile is '${util}' (expected '42')`);
          const values = await ctx.cdp.evaluate(`(() => {
            const tile = (group, label) => Array.from(document.querySelectorAll('#mon-readout-' + group + ' .stat-tile')).find((candidate) => (candidate.querySelector('.stat-label')?.textContent ?? '').trim() === label);
            const read = (group, label) => ({ value: tile(group, label)?.querySelector('.stat-value')?.textContent ?? null, unit: tile(group, label)?.querySelector('.stat-unit')?.textContent ?? null });
            return { cpuFreq: read('cpu', 'Core Frequency'), vram: read('gpu-memory', 'VRAM in use'), voltage: read('gpu', 'Voltage') };
          })()`);
          const live = (field) => field.value !== null && field.value !== '-';
          if (live(values.cpuFreq) && (values.cpuFreq.value !== '4.3' || values.cpuFreq.unit !== 'GHz · base 5.6 GHz')) throw new Error(`CPU Core Frequency tile is '${JSON.stringify(values.cpuFreq)}' (expected '4.3' 'GHz · base 5.6 GHz')`);
          if (live(values.vram) && values.vram.value !== '3.0') throw new Error(`VRAM in use tile is '${values.vram.value}' (expected '3.0' GB)`);
          if (live(values.voltage) && values.voltage.value !== '0.652') throw new Error(`Voltage tile is '${values.voltage.value}' (expected '0.652' V)`);
          return `CPU Util 42; Core Frequency ${values.cpuFreq.value ?? '(absent)'} ${values.cpuFreq.unit ?? ''}; VRAM ${values.vram.value ?? '(absent)'} GB; Voltage ${values.voltage.value ?? '(absent)'} V`;
        },
      },
      {
        name: 'live-canvases',
        async run(ctx) {
          await ctx.cdp.waitFor(`(() => {
            const canvases = Array.from(document.querySelectorAll('.telemetry-metric canvas.telemetry-metric-sparkline'));
            return canvases.length > 0 && canvases.every((canvas) => canvas.width > 0 && canvas.height > 0);
          })()`, { timeoutMs: 25000, description: 'sized live sparkline canvases' });
          const snapshot = await ctx.cdp.evaluate(`(() => ({
            metrics: document.querySelectorAll('.telemetry-metric').length,
            canvases: document.querySelectorAll('.telemetry-metric canvas.telemetry-metric-sparkline').length,
            fps: !!document.querySelector('#mon-readout-fps') || !!document.querySelector('.telemetry-panel[data-telemetry-panel="fps"]') || !!document.querySelector('.mon-fps-note') || !!document.querySelector('.mon-fps-tile'),
          }))()`);
          if (snapshot.metrics !== snapshot.canvases) throw new Error(`only ${snapshot.canvases}/${snapshot.metrics} metrics have a sparkline canvas`);
          if (snapshot.fps) throw new Error('the retired FPS & frame pacing surface is back on Monitoring');
          return `${snapshot.canvases} per-metric canvases sized from live telemetry; no FPS card`;
        },
      },
    ],
  },

  profiles: {
    description: 'Profile browser, create/load/activate and delete round trip',
    steps: [
      {
        name: 'profiles-browser',
        async run(ctx) {
          await goto(ctx, 'profiles');
          await ctx.cdp.waitFor(`!!document.querySelector('.profile-create')`, { timeoutMs: 10000, description: 'profile create button' });
          await ctx.cdp.waitFor(`!!document.querySelector('.boot-checkbox')`, { timeoutMs: 10000, description: 'start-at-boot checkbox' });
          const controls = await ctx.cdp.evaluate(`(() => ({
            filters: document.querySelectorAll('.profile-filter').length,
            viewToggles: document.querySelectorAll('.profile-view-toggle button').length,
            bootDisabled: document.querySelector('.boot-checkbox')?.disabled ?? null,
          }))()`);
          if (controls.filters < 2) throw new Error(`the profile browser renders ${controls.filters} filter(s) (expected Show + Sort)`);
          if (controls.viewToggles !== 2) throw new Error(`the profile browser renders ${controls.viewToggles} view toggle(s) (expected Grid + List)`);
          return `filters ${controls.filters}; view toggles ${controls.viewToggles}; start-at-boot ${controls.bootDisabled ? 'gated (waiver unaccepted)' : 'enabled'}`;
        },
      },
      {
        name: 'profile-create',
        async run(ctx) {
          await ctx.cdp.evaluate(`document.querySelector('.profile-create')?.click()`);
          await ctx.cdp.waitFor(`!!document.querySelector('.modal-input')`, { timeoutMs: 5000, description: 'create-profile modal' });
          await ctx.cdp.evaluate(`(() => {
            const input = document.querySelector('.modal-input');
            input.value = 'cdp profile';
            input.dispatchEvent(new Event('input', { bubbles: true }));
          })()`);
          await ctx.cdp.evaluate(`document.querySelector('.modal button.btn-primary')?.click()`);
          await ctx.cdp.waitFor(`!!(${profileRow('cdp profile')})`, { timeoutMs: 8000, description: 'created profile row' });
          const created = await ctx.cdp.evaluate(`window.arcPower.profilesList().then((envelope) => envelope.profiles.find((profile) => profile.name === 'cdp profile') ?? null)`);
          if (!created?.id) throw new Error('the created profile did not appear in profilesList');
          return `created '${created.name}' (${created.id}) on ${created.deviceKey ?? 'no device key'}`;
        },
      },
      {
        name: 'profile-load',
        async run(ctx) {
          await clearToasts(ctx);
          if (!(await clickProfileRowButton(ctx, 'cdp profile', 'Load'))) throw new Error('the profile Load button did not click');
          const outcomeExpression = `(() => {
            const title = document.querySelector('.modal .modal-title')?.textContent ?? '';
            if (title === 'Warranty waiver') return 'waiver';
            if (document.querySelector('.profile-row.profile-active')) return 'active';
            if (Array.from(document.querySelectorAll('.toast')).some((toast) => (toast.textContent ?? '').includes('Profile activation not updated'))) return 'activation-refused';
            if (document.querySelector('.toast-success')) return 'toast';
            return false;
          })()`;
          let outcome = await ctx.cdp.waitFor(outcomeExpression, { timeoutMs: 12000, description: 'profile load outcome' });
          if (outcome === 'waiver') {
            await ctx.cdp.evaluate(`document.querySelector('.modal button.btn-danger')?.click()`);
            await ctx.cdp.waitFor(`!document.querySelector('.modal')`, { timeoutMs: 5000, description: 'waiver dialog to close' });
            outcome = await ctx.cdp.waitFor(outcomeExpression, { timeoutMs: 12000, description: 'profile load outcome after accepting the waiver' });
          }
          if (outcome === 'activation-refused') {
            return { skip: 'profile load surfaced "Profile activation not updated" - this mock host does not support activation, so the active-slot pins are not asserted' };
          }
          await ctx.cdp.waitFor(`!!document.querySelector('.profile-row.profile-active')`, { timeoutMs: 12000, description: 'active profile highlight' });
          const activation = await ctx.cdp.evaluate(`window.arcPower.profilesList().then((envelope) => {
            const row = envelope.profiles.find((profile) => profile.name === 'cdp profile');
            return row ? { id: row.id, deviceKey: row.deviceKey, map: envelope.settings.activeProfileIds?.[row.deviceKey] ?? null, scalar: envelope.settings.activeProfileId ?? null } : null;
          })`);
          if (!activation) throw new Error('the profile disappeared during load');
          if (activation.map !== activation.id) throw new Error(`the per-GPU active slot is ${JSON.stringify(activation.map)} (expected '${activation.id}')`);
          if (activation.scalar !== activation.id) throw new Error(`the legacy activeProfileId is '${activation.scalar}' (expected '${activation.id}')`);
          return `loaded; activeProfileIds['${activation.deviceKey}'] = '${activation.id}' (+ legacy scalar); row highlighted`;
        },
      },
      {
        name: 'profile-delete',
        async run(ctx) {
          if (!(await clickProfileRowButton(ctx, 'cdp profile', 'Delete'))) throw new Error('the profile Delete button did not click');
          await ctx.cdp.waitFor(`!!document.querySelector('.modal button.btn-danger')`, { timeoutMs: 5000, description: 'delete confirmation' });
          await ctx.cdp.evaluate(`document.querySelector('.modal button.btn-danger')?.click()`);
          await ctx.cdp.waitFor(`!(${profileRow('cdp profile')})`, { timeoutMs: 8000, description: 'profile row to disappear' });
          return 'delete confirmed; the row is gone';
        },
      },
    ],
  },

  'scroll-restoration': {
    description: 'Opt-in #page cross-page reset, same-page restore, hash history, and input cancel',
    steps: [
      {
        name: 'cross-page-reset',
        async run(ctx) {
          return withScrollViewport(ctx, async () => {
            const offset = await captureSettingsOffset(ctx);
            const assignedAt = await assignLocationHash(ctx, '#/profiles');
            await waitForSelector(ctx, PROFILES_READY);
            const atReady = await measurePage(ctx);
            assertExactlyZero(atReady, 'cross-page-reset at profiles ready', offset);
            await waitUntil(assignedAt + SCROLL_OBSERVATION_MS);
            const settled = await measurePage(ctx);
            assertExactlyZero(settled, `cross-page-reset at >=${SCROLL_OBSERVATION_MS}ms`, offset);
            return `profiles reset to 0,0 after settings offset ${offset} (${formatScrollMetrics(settled)})`;
          });
        },
      },
      {
        name: 'same-page-restore',
        async run(ctx) {
          return withScrollViewport(ctx, async () => {
            const offset = await captureSettingsOffset(ctx);
            const token = scrollSuiteToken();
            const hash = settingsScrollHash();
            await ctx.cdp.evaluate(`(() => {
              const root = document.getElementById('settings-root');
              if (!root) throw new Error('#settings-root missing before same-page navigation');
              root.__scrollSuiteToken = ${q(token)};
            })()`, { timeoutMs: ctx.timeoutMs });
            const assignedAt = await assignLocationHash(ctx, hash);
            const atReady = await waitForReplacedSettings(ctx, token);
            assertNearOffset(atReady, 'same-page-restore at ready', offset);
            await waitUntil(assignedAt + SCROLL_OBSERVATION_MS);
            const settled = await measurePage(ctx);
            assertNearOffset(settled, `same-page-restore at >=${SCROLL_OBSERVATION_MS}ms`, offset);
            return `same-page restore held ${offset}px on a replaced #settings-root (${formatScrollMetrics(settled)})`;
          });
        },
      },
      {
        name: 'hash-back-forward',
        async run(ctx) {
          return withScrollViewport(ctx, async () => {
            const offset = await captureSettingsOffset(ctx);
            const settingsHash = await ctx.cdp.evaluate('location.hash', { timeoutMs: ctx.timeoutMs });
            if (settingsHash !== '#/settings') throw new Error(`hash-back-forward expected #/settings before leaving, got ${settingsHash}`);
            await assignLocationHash(ctx, '#/profiles');
            await waitForSelector(ctx, PROFILES_READY);
            const profilesAtEntry = await measurePage(ctx);
            assertExactlyZero(profilesAtEntry, 'hash-back-forward profiles entry', offset);
            await watchHistoryDestination(ctx, 'back', settingsHash, SETTINGS_READY, 'hash-back-forward settings after back', offset);
            const profiles = await watchHistoryDestination(ctx, 'forward', '#/profiles', PROFILES_READY, 'hash-back-forward profiles after forward', offset);
            return `back/forward stayed at 0,0; settings did not restore ${offset}px (${formatScrollMetrics(profiles)})`;
          });
        },
      },
      {
        name: 'input-cancel',
        async run(ctx) {
          return withScrollViewport(ctx, async () => {
            const offset = await captureSettingsOffset(ctx);
            const cancelToken = scrollSuiteToken();
            const cancelHash = settingsScrollHash();
            await ctx.cdp.evaluate(`(() => {
              const page = document.getElementById('page');
              const root = document.getElementById('settings-root');
              const ready = document.querySelector(${q(SETTINGS_READY)});
              if (!page || !root || !ready) throw new Error('settings not ready before focusin cancel');
              if (!(page.scrollTop > 0) || page.scrollTop !== ${JSON.stringify(offset)}) {
                throw new Error('settings is not holding offset ' + ${JSON.stringify(offset)} + ' (scrollTop=' + page.scrollTop + ', scrollLeft=' + page.scrollLeft + ', scrollHeight=' + page.scrollHeight + ', clientHeight=' + page.clientHeight + ', maxTop=' + (page.scrollHeight - page.clientHeight) + ')');
              }
              const button = document.querySelector('#sidebar button') || document.querySelector('#titlebar button');
              if (!button || !button.isConnected) throw new Error('no already connected button to focus');
              root.__scrollSuiteToken = ${q(cancelToken)};
              location.hash = ${q(cancelHash)};
              if (!button.isConnected) throw new Error('button disconnected before focus');
              button.focus();
              page.scrollTop = 0;
              page.scrollLeft = 0;
            })()`, { timeoutMs: ctx.timeoutMs });
            const cancelAssignedAt = Date.now();
            await assertFocusinStaysZero(ctx, cancelToken, cancelAssignedAt);

            const keepToken = scrollSuiteToken();
            const keepHash = settingsScrollHash();
            await ctx.cdp.evaluate(`(() => {
              const page = document.getElementById('page');
              const root = document.getElementById('settings-root');
              const ready = document.querySelector(${q(SETTINGS_READY)});
              if (!page || !root || !ready) throw new Error('settings not ready before non-cancelling key');
              const maxTop = page.scrollHeight - page.clientHeight;
              if (!(maxTop > 0)) {
                throw new Error('settings scroll range is not positive (scrollTop=' + page.scrollTop + ', scrollLeft=' + page.scrollLeft + ', scrollHeight=' + page.scrollHeight + ', clientHeight=' + page.clientHeight + ', maxTop=' + maxTop + ')');
              }
              page.scrollLeft = 0;
              page.scrollTop = ${JSON.stringify(offset)};
              if (!(page.scrollTop > 0) || page.scrollTop !== ${JSON.stringify(offset)}) {
                throw new Error('settings is not holding offset ' + ${JSON.stringify(offset)} + ' (scrollTop=' + page.scrollTop + ', scrollLeft=' + page.scrollLeft + ', scrollHeight=' + page.scrollHeight + ', clientHeight=' + page.clientHeight + ', maxTop=' + (page.scrollHeight - page.clientHeight) + ')');
              }
              root.__scrollSuiteToken = ${q(keepToken)};
              location.hash = ${q(keepHash)};
              window.dispatchEvent(new KeyboardEvent('keydown', { key: 'a', bubbles: true, cancelable: true }));
              page.scrollTop = 0;
              page.scrollLeft = 0;
            })()`, { timeoutMs: ctx.timeoutMs });
            const keepAssignedAt = Date.now();
            await waitForReplacedSettings(ctx, keepToken);
            await waitUntil(keepAssignedAt + SCROLL_OBSERVATION_MS);
            const settled = await measurePage(ctx);
            assertReturnedToOffset(settled, 'input-cancel non-listed key a', offset);
            return `focusin kept #page at 0; key a restored ${offset}px (${formatScrollMetrics(settled)})`;
          });
        },
      },
    ],
  },
};
