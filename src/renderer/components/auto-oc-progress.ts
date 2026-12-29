// Arc Power - Auto Tuning progress dial (DOM).
//
// One instance per modal. `set()` updates the dial in place; the modal never
// rebuilds it, so the rAF spring, the telemetry history and the open Details
// state survive every status emit. One requestAnimationFrame loop owns the
// ring, the window ring and the tray clocks; there is no interval.

import { el } from '../dom.ts';
import type { TelemetrySample } from '../types.ts';
import type { AutoOcRunStep, AutoOcStatus } from '../auto-oc-runner.ts';
import type { AutoOcOffsetStatus, AutoOcStagedPlan } from '../pure/auto-oc.ts';
import {
  autoOcClockText, autoOcCredit, autoOcDialState, autoOcDisplayTotal, autoOcPassTally,
  autoOcPercent, autoOcPlannedRows, autoOcPlannedSeconds, autoOcProgressAriaText,
  autoOcRowLabelParts, autoOcStepText, autoOcTallyText, autoOcWindowRatio, autoOcWindowSeconds,
  type AutoOcProgressAriaState,
} from '../pure/auto-oc-progress.ts';

const SVG_NS = 'http://www.w3.org/2000/svg';
let gradientSeq = 0;

function svgEl(tag: string, attrs: Record<string, string | number>): SVGElement {
  const node = document.createElementNS(SVG_NS, tag);
  for (const [key, value] of Object.entries(attrs)) node.setAttribute(key, String(value));
  return node;
}

export type AutoOcProgressTone = 'idle' | 'running' | 'success' | 'error' | 'warn' | 'neutral';

export interface AutoOcProgressInput {
  plan: AutoOcStagedPlan | null;
  status: AutoOcStatus | null;
  running: boolean;
  cancelled: boolean;
  preview: boolean;
  gateEnabled: boolean;
  gateReason: string;
  refusal: string | null;
  message: string;
  /** The dial denominator override (the search uses a fixed 14-row plan). */
  totalRows?: number;
  /** The active row's expected window in seconds (search rows differ). */
  windowSeconds?: number;
  /** Crash-recovery tri-state of the frequency-offset control. */
  offsetStatus?: AutoOcOffsetStatus;
}

export interface AutoOcProgressView {
  root: HTMLElement;
  detailsBody: HTMLElement;
  /** Update the dial/caption from the current run state. */
  set(input: AutoOcProgressInput, options?: { suppressTransitions?: boolean }): void;
  /** Update one telemetry sample (throttled to 1 Hz leading+trailing). */
  setTelemetry(sample: TelemetrySample | null): void;
  /** Stop every timer and listener. */
  dispose(): void;
}

type MetricId = 'util' | 'temp' | 'core' | 'vram';

interface MetricDef {
  id: MetricId;
  label: string;
  unit: string;
  pick: (sample: TelemetrySample) => number | null;
}

const METRICS: MetricDef[] = [
  { id: 'util', label: 'GPU util', unit: '%', pick: (sample) => finite(sample.utilPct ?? sample.gpuUtilPct) },
  { id: 'temp', label: 'Temperature', unit: '°C', pick: (sample) => finite(sample.tempC) },
  { id: 'core', label: 'Core clock', unit: 'MHz', pick: (sample) => finite(sample.gpuClockMhz) },
  { id: 'vram', label: 'VRAM clock', unit: 'MHz', pick: (sample) => finite(sample.memClockMhz) },
];

function finite(value: unknown): number | null {
  return typeof value === 'number' && Number.isFinite(value) ? value : null;
}

/** Keep a missing value visible for 3 s, then show an honest dash. */
const STALE_AFTER_MS = 3000;
/** Telemetry paints are throttled to 1 Hz, leading + trailing. */
const STATS_MIN_INTERVAL_MS = 1000;
/** Spring: critically damped, settles in about .55 s. */
const SPRING_K = 170;
const SPRING_C = 26;
const SPRING_SUBSTEP = 1 / 120;
const SPRING_MAX_DT = 1 / 30;
const SPRING_SETTLE = 0.05;

export function createAutoOcProgressView(headingId: string): AutoOcProgressView {
  const uid = 'autoOc' + (++gradientSeq);
  const headId = headingId;
  const sweepId = 'sweepGrad' + uid;
  const bezelId = 'bezelGrad' + uid;

  const defs = svgEl('defs', {});
  const sweep = svgEl('linearGradient', { id: sweepId, x1: '0', y1: '0', x2: '1', y2: '1' });
  sweep.append(
    svgEl('stop', { offset: '0%', 'stop-color': 'var(--accent)' }),
    svgEl('stop', { offset: '100%', 'stop-color': 'var(--accent-strong)' }),
  );
  const bezel = svgEl('linearGradient', { id: bezelId, x1: '0', y1: '0', x2: '1', y2: '1' });
  bezel.append(
    svgEl('stop', { offset: '0%', 'stop-color': 'var(--border-strong)', 'stop-opacity': '0.55' }),
    svgEl('stop', { offset: '100%', 'stop-color': 'var(--border-strong)', 'stop-opacity': '0.08' }),
  );
  defs.append(sweep, bezel);

  const bezelBody = svgEl('circle', { class: 'auto-oc-dial-bezel', cx: 100, cy: 100, r: 92, fill: 'none', 'stroke-width': 12, stroke: `url(#${bezelId})` });
  const bezelLine = svgEl('circle', { class: 'auto-oc-dial-bezel-line', cx: 100, cy: 100, r: 85, fill: 'none', 'stroke-width': 1 });
  const track = svgEl('circle', { class: 'auto-oc-dial-track', cx: 100, cy: 100, r: 78, fill: 'none', 'stroke-width': 8 });
  const arc = svgEl('circle', {
    class: 'auto-oc-dial-arc', cx: 100, cy: 100, r: 78, fill: 'none', 'stroke-width': 8,
    pathLength: 100, 'stroke-dasharray': '100 100', 'stroke-dashoffset': 'calc(100 - var(--p))',
    'stroke-linecap': 'round', transform: 'rotate(-90 100 100)', stroke: `url(#${sweepId})`,
  });
  const shimmer = svgEl('circle', {
    class: 'auto-oc-dial-shimmer', cx: 100, cy: 100, r: 78, fill: 'none', 'stroke-width': 8,
    pathLength: 100, 'stroke-dasharray': '6 94', 'stroke-dashoffset': 0,
    transform: 'rotate(-90 100 100)',
  });
  const windowTrack = svgEl('circle', { class: 'auto-oc-dial-window-track', cx: 100, cy: 100, r: 58, fill: 'none', 'stroke-width': 2 });
  const windowRing = svgEl('circle', {
    class: 'auto-oc-dial-window', cx: 100, cy: 100, r: 58, fill: 'none', 'stroke-width': 2,
    pathLength: 100, 'stroke-dasharray': '100 100', 'stroke-dashoffset': 'calc(100 - var(--w))',
    'stroke-linecap': 'round', transform: 'rotate(-90 100 100)',
  });
  const tipRot = svgEl('g', { class: 'auto-oc-dial-tip-rot', transform: 'rotate(-90 100 100)' });
  const tip = svgEl('circle', { class: 'auto-oc-dial-tip', cx: 100, cy: 22, r: 3.6 });
  tipRot.append(tip);

  const svg = svgEl('svg', {
    class: 'auto-oc-dial-svg', viewBox: '0 0 200 200', width: 176, height: 176,
    'aria-hidden': 'true', focusable: 'false',
  });
  svg.append(defs, bezelBody, bezelLine, track, arc, shimmer, windowTrack, windowRing, tipRot);

  const percentNumber = el('span', { class: 'auto-oc-dial-number', text: '0' });
  const dialCount = el('span', { class: 'auto-oc-dial-count', text: '0 / 0' });
  const dialCenter = el('div', { class: 'auto-oc-dial-center' }, [
    el('span', { class: 'auto-oc-dial-percent' }, [
      percentNumber,
      el('span', { class: 'auto-oc-dial-sign', 'aria-hidden': 'true', text: '%' }),
    ]),
    dialCount,
  ]);
  const dial = el('div', {
    class: 'auto-oc-dial',
    role: 'progressbar',
    'aria-valuemin': '0',
    'aria-valuemax': '100',
    'aria-valuenow': '0',
    'aria-valuetext': 'Not started',
    'aria-labelledby': headId,
  }, [svg, dialCenter]);

  const chip = el('span', { class: 'auto-oc-chip', hidden: true });
  const head = el('p', {
    class: 'auto-oc-caption-head', id: headId, role: 'status', 'aria-live': 'polite', text: 'Ready',
  });
  const subText = el('span', { class: 'auto-oc-caption-text' });
  const countdown = el('span', { class: 'auto-oc-caption-countdown' });
  const sub = el('p', { class: 'auto-oc-caption-sub', 'aria-hidden': 'true' }, [subText, countdown]);
  const subDetailBody = el('p', { class: 'auto-oc-full-detail-text', text: '' });
  const subDetail = el('details', { class: 'auto-oc-full-detail auto-oc-caption-detail', hidden: true }, [
    el('summary', { class: 'auto-oc-full-detail-summary', text: 'Details' }),
    subDetailBody,
  ]);
  const step = el('p', { class: 'auto-oc-step', 'aria-hidden': 'true', text: '—' });

  const band = el('div', { class: 'auto-oc-band' }, [
    dial,
    el('div', { class: 'auto-oc-band-text' }, [
      chip,
      el('div', { class: 'auto-oc-caption' }, [head, sub]),
      subDetail,
      step,
    ]),
  ]);

  const tileCells = new Map<MetricId, { value: HTMLElement; unit: HTMLElement; tile: HTMLElement }>();
  const tiles = el('div', { class: 'auto-oc-tiles', role: 'group', 'aria-label': 'Live GPU telemetry' });
  for (const metric of METRICS) {
    const value = el('span', { class: 'auto-oc-tile-value', text: '—' });
    const unit = el('span', { class: 'auto-oc-tile-unit', text: metric.unit, 'aria-hidden': 'true' });
    const tile = el('div', { class: 'auto-oc-tile', dataset: { metric: metric.id } }, [
      el('span', { class: 'auto-oc-tile-label', text: metric.label }),
      el('span', { class: 'auto-oc-tile-readout' }, [value, unit]),
    ]);
    tileCells.set(metric.id, { value, unit, tile });
    tiles.append(tile);
  }
  for (const cell of tileCells.values()) {
    cell.value.title = 'Telemetry unavailable';
    cell.tile.dataset.missing = 'true';
  }

  const detailsBody = el('div', { class: 'auto-oc-details-body' });
  const details = el('details', { class: 'auto-oc-details' }, [
    el('summary', { class: 'auto-oc-details-summary', text: 'Details' }),
    detailsBody,
  ]);

  const body = el('div', { class: 'auto-oc-body' }, [tiles, details]);

  const tally = el('span', { class: 'auto-oc-tray-tally', text: '—' });
  const elapsedText = el('span', { class: 'auto-oc-tray-clock auto-oc-tray-elapsed', text: 'elapsed 0:00' });
  const estText = el('span', { class: 'auto-oc-tray-clock auto-oc-tray-est', text: 'est. —' });
  const trayElapsed = el('span', { class: 'auto-oc-tray-elapsed' }, [elapsedText]);
  const trayEst = el('span', { class: 'auto-oc-tray-est' }, [estText]);
  const tray = el('div', { class: 'auto-oc-tray' }, [tally, trayElapsed, trayEst]);

  const root = el('section', {
    class: 'auto-oc-progress',
    dataset: { tone: 'idle', pace: 'idle', zero: 'true' },
  }, [band, body, tray]);
  root.style.setProperty('--p', '0');
  root.style.setProperty('--w', '0');

  // ---- telemetry --------------------------------------------------------
  const lastGood = new Map<MetricId, { value: number; at: number }>();
  let pendingSample: TelemetrySample | null = null;
  let pendingTimer: number | null = null;
  let lastStatsPaint = 0;
  let statsTimer: number | null = null;

  const showValue = (id: MetricId, value: number, unit: string): void => {
    const cell = tileCells.get(id);
    if (!cell) return;
    cell.value.textContent = String(Math.round(value));
    cell.unit.textContent = unit;
    cell.unit.hidden = false;
    cell.tile.dataset.missing = 'false';
    cell.value.classList.remove('auto-oc-tile-missing');
    cell.value.removeAttribute('title');
  };
  const showMissing = (id: MetricId): void => {
    const cell = tileCells.get(id);
    if (!cell) return;
    cell.value.textContent = '—';
    cell.unit.hidden = true;
    cell.tile.dataset.missing = 'true';
    cell.value.classList.add('auto-oc-tile-missing');
    cell.value.title = 'Telemetry unavailable';
  };
  const paintStats = (now: number): void => {
    lastStatsPaint = now;
    const sample = pendingSample;
    pendingSample = null;
    for (const metric of METRICS) {
      const fresh = sample ? metric.pick(sample) : null;
      if (fresh !== null) {
        lastGood.set(metric.id, { value: fresh, at: now });
        showValue(metric.id, fresh, metric.unit);
        continue;
      }
      const last = lastGood.get(metric.id);
      if (last && now - last.at <= STALE_AFTER_MS) {
        showValue(metric.id, last.value, metric.unit);
        continue;
      }
      showMissing(metric.id);
    }
    // A trailing paint can land after the expiry tick stopped itself; fresh
    // values need it back so they still go stale on time.
    if (anyFreshStats(now)) ensureStatsTimer();
  };
  const scheduleStatsPaint = (now: number): void => {
    const since = now - lastStatsPaint;
    if (since >= STATS_MIN_INTERVAL_MS) {
      paintStats(now);
      return;
    }
    if (pendingTimer !== null) return;
    pendingTimer = window.setTimeout(() => {
      pendingTimer = null;
      paintStats(Date.now());
    }, Math.max(0, STATS_MIN_INTERVAL_MS - since));
  };
  // The 1 Hz expiry tick is only useful while a tile still shows a kept
  // value. It used to run for the whole modal lifetime; now it starts with
  // live telemetry and stops itself (or on hide) once nothing can go stale.
  const anyFreshStats = (now: number): boolean => {
    for (const last of lastGood.values()) if (now - last.at <= STALE_AFTER_MS) return true;
    return false;
  };
  const stopStatsTimer = (): void => {
    if (statsTimer === null) return;
    window.clearInterval(statsTimer);
    statsTimer = null;
  };
  const ensureStatsTimer = (): void => {
    if (statsTimer !== null || document.visibilityState !== 'visible') return;
    statsTimer = window.setInterval(() => {
      if (pendingTimer !== null) return;
      const now = Date.now();
      for (const metric of METRICS) {
        const last = lastGood.get(metric.id);
        if (last && now - last.at > STALE_AFTER_MS) showMissing(metric.id);
      }
      if (!anyFreshStats(now)) stopStatsTimer();
    }, 1000);
  };

  // ---- run state + spring ----------------------------------------------
  let input: AutoOcProgressInput | null = null;
  let wasRunning = false;
  let latch = 0;
  let lastResolved = -1;
  let lastAria = '';
  let lastTone: AutoOcProgressTone | null = null;
  let activeKey = '';
  let windowStart = Date.now();
  let flashTimer: number | null = null;
  let runStamp: number | null = null;
  let renderedPercent = -1;
  let renderedCount = '';
  let renderedTip = Number.NEGATIVE_INFINITY;
  let renderedElapsed = '';
  let renderedEst = '';
  let zeroState = true;
  let linecap = 'round';

  let x = 0;
  let v = 0;
  let target = 0;
  let lastFrame = 0;
  let frame: number | null = null;
  let snapped = false;

  // Per-set resolved values: the step list is filtered once per status emit,
  // never once per animation frame.
  let cachedResolved = 0;
  let cachedTotal = 0;
  let cachedPlannedSeconds: number | null = null;
  let cachedWindowSeconds = 0;
  // Last values written to the DOM, so a settled frame stops re-writing the
  // same style/attribute and invalidating style for nothing.
  let renderedP = Number.NaN;
  let renderedW = '';
  let renderedWindowVisibility = '';

  // One MediaQueryList for the component's life: matchMedia was allocated on
  // every frame before, and the change listener below already owns updates.
  const motionQuery = window.matchMedia('(prefers-reduced-motion: reduce)');
  const prefersReduced = (): boolean => motionQuery.matches;
  const isRunning = (): boolean => input?.running === true || input?.status?.phase === 'running';

  const setTone = (tone: AutoOcProgressTone): void => {
    root.dataset.tone = tone;
    if (tone !== lastTone) {
      lastTone = tone;
      if (tone === 'warn' && input?.running === true) {
        if (flashTimer !== null) window.clearTimeout(flashTimer);
        flashTimer = window.setTimeout(() => {
          flashTimer = null;
          if (input?.running === true) root.dataset.tone = 'running';
        }, 600);
      }
    }
  };

  const activeRow = (): AutoOcRunStep | null => {
    const status = input?.status;
    if (!status || status.activeIndex < 0) return null;
    return status.steps[status.activeIndex] ?? null;
  };

  const windowExpected = (row: AutoOcRunStep): number => {
    const override = input?.windowSeconds;
    if (typeof override === 'number' && override > 0) return override;
    return autoOcWindowSeconds(row, input?.plan ?? null);
  };

  /** Re-derive the values that only change when the run status changes. */
  const refreshRunCaches = (): void => {
    const status = input?.status ?? null;
    cachedResolved = status?.steps
      ? status.steps.filter((row) => row.state === 'passed' || row.state === 'failed').length
      : 0;
    cachedTotal = input?.totalRows ?? autoOcPlannedRows(input?.plan ?? null).total;
    cachedPlannedSeconds = autoOcPlannedSeconds(input?.plan ?? null);
    const row = isRunning() && !input?.cancelled ? activeRow() : null;
    cachedWindowSeconds = row && (row.state === 'soaking' || row.state === 'applying')
      ? windowExpected(row)
      : 0;
  };

  const creditNow = (): { fraction: number; percent: number; resolved: number; total: number; applied: boolean } => {
    const applied = input?.status?.applied === true;
    const running = isRunning();
    let activeFraction = 0;
    if (running && !input?.cancelled && cachedWindowSeconds > 0) {
      activeFraction = Math.min(1, Math.max(0, (Date.now() - windowStart) / (cachedWindowSeconds * 1000)));
    }
    const credit = autoOcCredit({ resolved: cachedResolved, total: cachedTotal, activeFraction, applied });
    return { fraction: credit.fraction, percent: credit.percent, resolved: cachedResolved, total: cachedTotal, applied };
  };

  const paintFrame = (now: number): void => {
    const state = input;
    const running = isRunning();
    const reduced = prefersReduced();
    const credit = creditNow();
    const nextTarget = credit.fraction * 100;
    target = nextTarget;
    const settled = Math.abs(target - x) < SPRING_SETTLE && Math.abs(v) < SPRING_SETTLE;
    if (reduced) {
      x = target;
      v = 0;
    } else if (!settled) {
      const dt = lastFrame === 0 ? 0 : Math.min(SPRING_MAX_DT, Math.max(0, (now - lastFrame) / 1000));
      let remaining = dt;
      let steps = 0;
      while (remaining > 0 && steps < 4) {
        const step = Math.min(SPRING_SUBSTEP, remaining);
        const accel = -SPRING_K * (x - target) - SPRING_C * v;
        v += accel * step;
        x += v * step;
        remaining -= step;
        steps += 1;
      }
      if (Math.abs(target - x) < SPRING_SETTLE && Math.abs(v) < SPRING_SETTLE) {
        x = target;
        v = 0;
      }
    }
    lastFrame = now;

    // Ring / bar-free centre stack. A numeric shadow replaces the per-frame
    // style READ; the 0.05 threshold keeps the old write cadence.
    if (!Number.isFinite(renderedP) || Math.abs(x - renderedP) >= 0.05) {
      renderedP = x;
      root.style.setProperty('--p', x.toFixed(2));
    }
    const shownPercent = credit.applied ? 100 : Math.min(99, Math.floor(x + 1e-9));
    if (shownPercent !== renderedPercent) {
      renderedPercent = shownPercent;
      percentNumber.textContent = String(shownPercent);
    }
    // A terminal run reads n / n: the planned upper bound is not a count the
    // finished run can still fill. The percent above keeps the planned total
    // (and its 99 % cap), so n / n never implies success.
    const countText = credit.resolved + ' / '
      + autoOcDisplayTotal(credit.resolved, credit.total, state?.status?.phase);
    if (countText !== renderedCount) {
      renderedCount = countText;
      dialCount.textContent = countText;
    }
    const zero = x <= 0.01;
    if (zero !== zeroState) {
      zeroState = zero;
      root.dataset.zero = zero ? 'true' : 'false';
    }
    const cap = x >= 99.5 ? 'butt' : 'round';
    if (cap !== linecap) {
      linecap = cap;
      arc.setAttribute('stroke-linecap', cap);
    }
    const deg = -90 + 3.6 * Math.min(x, credit.applied ? 100 : 99.4);
    // Compare the attribute text itself: a numeric shadow can go stale, the
    // DOM is the source of truth and the write is cheap.
    const tipText = 'rotate(' + deg.toFixed(2) + ' 100 100)';
    if (tipRot.getAttribute('transform') !== tipText) {
      renderedTip = deg;
      tipRot.setAttribute('transform', tipText);
    }
    if (credit.resolved !== lastResolved) {
      lastResolved = credit.resolved;
      dial.setAttribute('aria-valuenow', String(credit.percent));
    }
    const ariaState: AutoOcProgressAriaState = credit.applied
      ? 'complete'
      : state?.status?.phase === 'failed' ? 'failed'
        : credit.resolved > 0 ? 'running' : 'idle';
    const ariaText = autoOcProgressAriaText(credit.resolved, credit.total, ariaState, credit.percent);
    if (ariaText !== lastAria) {
      lastAria = ariaText;
      dial.setAttribute('aria-valuetext', ariaText);
    }

    // Window ring + countdown (per frame; quantized under reduced motion).
    // The running condition is the same one creditNow uses - the ring must not
    // disagree with the percent when the phase (not the flag) says running.
    const row = running && !state?.cancelled ? activeRow() : null;
    if (row && (row.state === 'soaking' || row.state === 'applying')) {
      const expected = cachedWindowSeconds;
      const elapsedMs = Date.now() - windowStart;
      let ratio = autoOcWindowRatio(elapsedMs, expected);
      if (reduced && expected > 0) ratio = Math.floor(ratio * expected) / expected;
      const widthText = (ratio * 100).toFixed(1);
      if (widthText !== renderedW) {
        renderedW = widthText;
        root.style.setProperty('--w', widthText);
      }
      const visibility = ratio > 0 ? 'visible' : 'hidden';
      if (visibility !== renderedWindowVisibility) {
        renderedWindowVisibility = visibility;
        windowRing.setAttribute('visibility', visibility);
      }
      if (row.state === 'soaking' && expected > 0) {
        const left = Math.max(0, Math.ceil(expected - elapsedMs / 1000));
        const text = ' · ' + left + ' s left';
        if (countdown.textContent !== text) countdown.textContent = text;
      } else if (countdown.textContent !== '') {
        countdown.textContent = '';
      }
    } else {
      if (renderedW !== '0') {
        renderedW = '0';
        root.style.setProperty('--w', '0');
      }
      if (renderedWindowVisibility !== 'hidden') {
        renderedWindowVisibility = 'hidden';
        windowRing.setAttribute('visibility', 'hidden');
      }
      if (countdown.textContent !== '') countdown.textContent = '';
    }

    // Tray clocks.
    const startedAt = state?.status && Number.isFinite(state.status.startedAt) && state.status.startedAt > 0
      ? state.status.startedAt
      : runStamp;
    if (running && startedAt === null) runStamp = Date.now();
    const startMs = startedAt ?? runStamp;
    if (running && startMs !== null) {
      const elapsed = Math.max(0, (Date.now() - startMs) / 1000);
      const elapsedStr = 'elapsed ' + autoOcClockText(elapsed);
      if (elapsedStr !== renderedElapsed) {
        renderedElapsed = elapsedStr;
        elapsedText.textContent = elapsedStr;
      }
      const planned = cachedPlannedSeconds;
      const estStr = planned === null
        ? 'est. —'
        : 'est. ' + autoOcClockText(Math.max(0, planned - elapsed));
      if (estStr !== renderedEst) {
        renderedEst = estStr;
        estText.textContent = estStr;
      }
    } else if (!state || !state.status) {
      // Idle: the clocks are zeroed. Terminal states freeze their last value.
      if (renderedElapsed !== 'elapsed 0:00') {
        renderedElapsed = 'elapsed 0:00';
        elapsedText.textContent = 'elapsed 0:00';
      }
      if (renderedEst !== 'est. —') {
        renderedEst = 'est. —';
        estText.textContent = 'est. —';
      }
    }

    // The loop keeps running only while a run is in flight or the spring is
    // still travelling; idle/terminal states produce zero frames.
    const needsFrames = running || Math.abs(target - x) >= SPRING_SETTLE || Math.abs(v) >= SPRING_SETTLE;
    if (needsFrames && frame === null) {
      frame = window.requestAnimationFrame(stepFrame);
    } else if (!needsFrames && frame !== null) {
      window.cancelAnimationFrame(frame);
      frame = null;
    }
  };

  const stepFrame = (now: number): void => {
    frame = null;
    if (document.visibilityState !== 'visible') return;
    paintFrame(now);
  };

  const startLoop = (): void => {
    if (frame !== null) return;
    if (document.visibilityState !== 'visible') return;
    frame = window.requestAnimationFrame(stepFrame);
  };

  const describeTone = (status: AutoOcStatus | null, running: boolean, cancelled: boolean, preview: boolean, gateEnabled: boolean, gateReason: string, refusal: string | null, message: string, offsetStatus?: AutoOcOffsetStatus): void => {
    const state = autoOcDialState({
      running,
      cancelled,
      preview,
      gateEnabled,
      gateReason,
      refusal,
      message,
      offsetStatus,
      status: status
        ? {
          phase: status.phase,
          applied: status.applied,
          message: status.message,
          failure: status.failure,
          activeIndex: status.activeIndex,
          steps: status.steps,
        }
        : null,
    });
    if (head.textContent !== state.head) head.textContent = state.head;
    if (subText.textContent !== state.sub) subText.textContent = state.sub;
    if (state.subDetail) {
      subDetail.hidden = false;
      if (subDetailBody.textContent !== state.subDetail) subDetailBody.textContent = state.subDetail;
      subText.title = state.subDetail;
    } else {
      subDetail.hidden = true;
      subDetailBody.textContent = '';
      subText.title = '';
    }
    setTone(state.tone);
  };

  const paintLabels = (status: AutoOcStatus | null, running: boolean): void => {
    const row = running && status ? (status.activeIndex >= 0 ? status.steps[status.activeIndex] ?? null : null) : null;
    const parts = autoOcRowLabelParts(row);
    if (parts) {
      chip.hidden = false;
      chip.textContent = parts.chip.toUpperCase() + ' · ' + parts.value;
      chip.dataset.tone = /^Stepping back/.test(input?.message ?? '') ? 'warn' : 'active';
    } else {
      chip.hidden = true;
      chip.textContent = '';
      delete chip.dataset.tone;
    }
    step.textContent = autoOcStepText(
      cachedResolved,
      autoOcDisplayTotal(cachedResolved, cachedTotal, input?.status?.phase),
    );
    tally.textContent = autoOcTallyText(autoOcPassTally(status?.steps ?? null));
    if (!status) {
      tally.textContent = '—';
      step.textContent = '—';
    }
  };

  const set = (next: AutoOcProgressInput, options: { suppressTransitions?: boolean } = {}): void => {
    void options;
    input = next;
    // One pass over the step list per status emit; the per-frame path reads
    // these cached numbers.
    refreshRunCaches();
    const status = next.status;
    const running = isRunning();
    const was = wasRunning;
    wasRunning = running;
    if (running && !was) {
      // New run: reset the latch, the snap and the elapsed stamp.
      latch = 0;
      runStamp = Date.now();
      lastResolved = -1;
      x = 0;
      v = 0;
      snapped = false;
      renderedPercent = -1;
      renderedCount = '';
      renderedTip = Number.NEGATIVE_INFINITY;
      renderedElapsed = '';
      renderedEst = '';
      renderedP = Number.NaN;
    }
    const credit = creditNow();
    if (running && credit.resolved < latch) {
      // Monotonic while in flight (the credit math already includes the row).
    }
    latch = Math.max(latch, credit.resolved);
    const active = status && status.activeIndex >= 0 ? status.steps[status.activeIndex] : null;
    const key = active ? status!.activeIndex + ':' + active.stage + ':' + active.state : '';
    if (key !== activeKey) {
      activeKey = key;
      windowStart = Date.now();
    }
    describeTone(status, running, next.cancelled, next.preview, next.gateEnabled, next.gateReason, next.refusal, next.message, next.offsetStatus);
    paintLabels(status, running);
    root.dataset.pace = running && !next.cancelled ? 'in-flight' : 'idle';
    const nextTarget = credit.fraction * 100;
    if (!snapped) {
      // First set after creation: jump to the target, never animate history.
      snapped = true;
      x = nextTarget;
      v = 0;
      target = nextTarget;
      lastFrame = 0;
    }
    startLoop();
    if (frame === null && document.visibilityState === 'visible') paintFrame(performance.now());
  };

  const setTelemetry = (sample: TelemetrySample | null): void => {
    pendingSample = sample;
    scheduleStatsPaint(Date.now());
    // Live values need the 1 Hz expiry tick; no telemetry means nothing to expire.
    if (sample) ensureStatsTimer();
  };

  const onVisibility = (): void => {
    if (document.visibilityState !== 'visible') {
      if (frame !== null) { window.cancelAnimationFrame(frame); frame = null; }
      stopStatsTimer();
      return;
    }
    lastFrame = 0;
    startLoop();
    if (anyFreshStats(Date.now())) ensureStatsTimer();
  };
  document.addEventListener('visibilitychange', onVisibility);
  const onMotion = (): void => { lastFrame = 0; startLoop(); };
  motionQuery.addEventListener('change', onMotion);

  const dispose = (): void => {
    if (frame !== null) { window.cancelAnimationFrame(frame); frame = null; }
    if (statsTimer !== null) { window.clearInterval(statsTimer); statsTimer = null; }
    if (pendingTimer !== null) { window.clearTimeout(pendingTimer); pendingTimer = null; }
    if (flashTimer !== null) { window.clearTimeout(flashTimer); flashTimer = null; }
    document.removeEventListener('visibilitychange', onVisibility);
    motionQuery.removeEventListener('change', onMotion);
  };

  return { root, detailsBody, set, setTelemetry, dispose };
}
