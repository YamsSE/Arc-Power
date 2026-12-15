// Shared sample geometry for the four Dashboard telemetry sparklines.
// Samples can omit individual metrics, so every metric must keep its position
// on the lane's complete sample axis instead of compressing missing values.
// Missing values are never invented: no-data lanes draw nothing, gaps break
// the line, and a lone finite sample renders as a visible dash at its x.

export interface DashboardTelemetryPoint {
  t: number;
  value: number | null | undefined;
}

export interface DashboardSparklineSummary {
  total: number;
  finiteCount: number;
  firstFiniteIndex: number | null;
  lastFiniteIndex: number | null;
  hasLeadingMissing: boolean;
  hasInternalGap: boolean;
  hasTrailingMissing: boolean;
  state: 'no-data' | 'singleton' | 'partial' | 'complete';
}

export interface DashboardSparklinePaths {
  line: string;
  area: string;
  summary: DashboardSparklineSummary;
}

function isFiniteValue(value: number | null | undefined): value is number {
  return typeof value === 'number' && Number.isFinite(value);
}

/** Summarize one metric's samples on the lane's shared axis. */
export function dashboardSparklineSummary(
  points: readonly DashboardTelemetryPoint[],
): DashboardSparklineSummary {
  const total = points.length;
  let finiteCount = 0;
  let firstFiniteIndex: number | null = null;
  let lastFiniteIndex: number | null = null;
  for (let index = 0; index < total; index++) {
    if (isFiniteValue(points[index].value)) {
      finiteCount += 1;
      if (firstFiniteIndex === null) firstFiniteIndex = index;
      lastFiniteIndex = index;
    }
  }
  let hasInternalGap = false;
  if (firstFiniteIndex !== null && lastFiniteIndex !== null) {
    for (let index = firstFiniteIndex; index <= lastFiniteIndex; index++) {
      if (!isFiniteValue(points[index].value)) { hasInternalGap = true; break; }
    }
  }
  const state: DashboardSparklineSummary['state'] = finiteCount === 0
    ? 'no-data'
    : finiteCount === 1
      ? 'singleton'
      : finiteCount === total
        ? 'complete'
        : 'partial';
  return {
    total,
    finiteCount,
    firstFiniteIndex,
    lastFiniteIndex,
    hasLeadingMissing: firstFiniteIndex !== null && firstFiniteIndex > 0,
    hasInternalGap,
    hasTrailingMissing: lastFiniteIndex !== null && lastFiniteIndex < total - 1,
    state,
  };
}

export function dashboardSparklinePaths(
  points: readonly DashboardTelemetryPoint[],
  min: number,
  max: number,
  width = 120,
  top = 4,
  bottom = 34,
): DashboardSparklinePaths {
  const summary = dashboardSparklineSummary(points);
  if (summary.finiteCount === 0) return { line: '', area: '', summary };

  const valueSpan = Math.max(0.001, max - min);
  const segments: Array<Array<{ x: number; y: number }>> = [];
  let segment: Array<{ x: number; y: number }> = [];

  const flush = (): void => {
    if (segment.length) segments.push(segment);
    segment = [];
  };

  for (let index = 0; index < points.length; index++) {
    const point = points[index];
    if (!isFiniteValue(point.value)) {
      flush();
      continue;
    }
    const x = points.length <= 1 ? width / 2 : (index / (points.length - 1)) * width;
    const y = Math.max(top, Math.min(bottom, bottom - ((point.value - min) / valueSpan) * (bottom - top)));
    segment.push({ x, y });
  }
  flush();

  // An isolated finite sample renders as a dash at least 2 units long in the
  // 120-unit viewBox (scaled with `width` so responsive geometry stays aligned
  // in ratio terms); the line's round caps make it a visible dot-dash. No area
  // fill is drawn for singletons.
  const halfDash = Math.max(0.5, width / 120);
  const line = segments.map((values) => {
    const first = values[0];
    if (values.length === 1) {
      let dashStart = Math.max(0, first.x - halfDash);
      let dashEnd = dashStart + halfDash * 2;
      if (dashEnd > width) {
        dashEnd = width;
        dashStart = Math.max(0, width - halfDash * 2);
      }
      return `M ${dashStart.toFixed(1)} ${first.y.toFixed(1)} L ${dashEnd.toFixed(1)} ${first.y.toFixed(1)}`;
    }
    return `M ${first.x.toFixed(1)} ${first.y.toFixed(1)} L ${values.slice(1).map((point) => `${point.x.toFixed(1)} ${point.y.toFixed(1)}`).join(' L ')}`;
  }).join(' ');

  const area = segments
    .filter((values) => values.length > 1)
    .map((values) => {
      const first = values[0];
      const last = values[values.length - 1];
      const trace = values.slice(1).map((point) => `${point.x.toFixed(1)} ${point.y.toFixed(1)}`).join(' L ');
      return `M ${first.x.toFixed(1)} ${bottom} L ${first.x.toFixed(1)} ${first.y.toFixed(1)} L ${trace} L ${last.x.toFixed(1)} ${bottom} Z`;
    })
    .join(' ');

  return { line, area, summary };
}

/**
 * First index where every eligible sensor is finite, for one GPU lane's
 * displayed window ("start graphs together"). Eligible = series with at
 * least one finite value; all-missing sensors never block. Falls back to 0
 * (full window, never blank) when there is no common-finite index, when only
 * the final sample is common, when nothing is eligible, or when the window
 * has at most one sample. View-only: callers slice their points; raw
 * history is never mutated by this helper.
 */
export function dashboardSharedStartIndex(
  series: readonly (readonly DashboardTelemetryPoint[])[],
): number {
  const total = series[0]?.length ?? 0;
  if (total <= 1 || series.length === 0) return 0;
  const eligible = series.filter((points) => points.some((point) => isFiniteValue(point.value)));
  if (eligible.length === 0) return 0;
  for (let index = 0; index < total; index++) {
    if (eligible.every((points) => isFiniteValue(points[index]?.value))) {
      return total - index >= 2 ? index : 0;
    }
  }
  return 0;
}

/** Return the finite sample nearest to a normalized lane-wide X position. */
export function nearestDashboardTelemetryPoint(
  points: readonly DashboardTelemetryPoint[],
  ratio: number,
): DashboardTelemetryPoint | null {
  if (points.length === 0) return null;
  const index = points.length <= 1 ? 0 : Math.round(Math.min(1, Math.max(0, ratio)) * (points.length - 1));
  for (let distance = 0; distance < points.length; distance++) {
    const before = index - distance;
    const after = index + distance;
    if (before >= 0) {
      const point = points[before];
      if (isFiniteValue(point.value)) return point;
    }
    if (distance > 0 && after < points.length) {
      const point = points[after];
      if (isFiniteValue(point.value)) return point;
    }
  }
  return null;
}

/**
 * Exact-index lookup for hover: the sample at the rounded index for `ratio`,
 * or null when that sample is missing/non-finite. Unlike
 * nearestDashboardTelemetryPoint this never substitutes a neighbour's value.
 */
export function dashboardTelemetryPointAt(
  points: readonly DashboardTelemetryPoint[],
  ratio: number,
): DashboardTelemetryPoint | null {
  if (points.length === 0) return null;
  const index = points.length <= 1 ? 0 : Math.round(Math.min(1, Math.max(0, ratio)) * (points.length - 1));
  const point = points[index];
  return point && isFiniteValue(point.value) ? point : null;
}