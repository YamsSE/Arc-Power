// Shared fan-curve graph rendering.
//
// The Tuning page's fan editor and the saved-profile editor both draw the same
// 0-100% grid, polyline, RPM ceiling line and right-side axis. Interaction
// (dragging, readouts, presets) stays with each surface so this extraction
// cannot change the live fan apply behaviour.

import { el, svgEl } from '../dom.ts';
import {
  curveDomain,
  tempToX,
  rpmMarkerY,
  fanSpeedTicks,
  type CurveDomain,
  type CurvePoint,
} from '../pure/curve.ts';

/** The right-side 0-100% axis aligned to the horizontal grid lines. */
export function fanAxis(): HTMLElement {
  return el('div', { class: 'fan-yaxis' }, fanSpeedTicks().map((tick) => {
    const label = el('span', { class: 'fan-yaxis-tick', text: `${tick.pct}%` });
    label.style.top = `${tick.y}%`;
    if (tick.y === 0) label.classList.add('fan-yaxis-tick-edge-top');
    if (tick.y === 100) label.classList.add('fan-yaxis-tick-edge-bottom');
    return label;
  }));
}

/** Draw the fan curve plot (grid, polyline, max-RPM line). */
export function fanCurvePlot(
  points: CurvePoint[],
  maxRpm: number,
  interactive: boolean,
  domain: CurveDomain = curveDomain(points),
): HTMLElement {
  const svg = svgEl('svg', {
    viewBox: '0 0 100 100',
    preserveAspectRatio: 'none',
    class: 'fan-svg',
  });
  svg.append(svgEl('rect', { x: 0, y: 0, width: 100, height: 100, class: 'fan-grid-bg' }));
  for (let i = 0; i <= 4; i++) {
    const y = i * 25;
    svg.append(svgEl('line', { x1: 0, y1: y, x2: 100, y2: y, class: 'fan-grid-h' }));
  }
  for (let i = 0; i <= 4; i++) {
    const x = i * 25;
    svg.append(svgEl('line', { x1: x, y1: 0, x2: x, y2: 100, class: 'fan-grid-v' }));
  }
  if (points.length >= 2) {
    const d = points
      .map((point, index) => `${index === 0 ? 'M' : 'L'}${tempToX(point.t, domain).toFixed(2)},${(100 - point.speedPct).toFixed(2)}`)
      .join(' ');
    svg.append(svgEl('path', { d, class: 'fan-polyline' }));
  }
  if (maxRpm > 0) {
    const y = rpmMarkerY(100, maxRpm);
    svg.append(svgEl('line', { x1: 0, y1: y, x2: 100, y2: y, class: 'fan-maxline' }));
  }
  const node = svg as unknown as HTMLElement;
  if (interactive) node.dataset['interactive'] = '1';
  return node;
}
