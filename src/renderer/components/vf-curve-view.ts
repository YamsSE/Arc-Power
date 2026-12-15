// Shared VF-curve plot renderer.
//
// The Tuning page and the saved-profile editor draw the SAME voltage/frequency
// grid and curve. Keeping the SVG construction here avoids a second graph
// implementation; interaction handlers stay with each surface.

import { svgEl } from '../dom.ts';
import type { VfCurvePoint } from '../pure/vf-curve.ts';
import type { VfCurveRange } from '../types.ts';

export interface VfCurveViewport {
  voltageMinV: number;
  voltageMaxV: number;
}

export type VfCurvePlotSource = 'live' | 'stock-reference' | 'draft' | 'draft-unverified' | 'unavailable';

export function vfCurvePointPosition(
  point: VfCurvePoint,
  viewport: VfCurveViewport,
  bounds: VfCurveRange,
): { xPct: number; yPct: number } {
  const voltageSpan = viewport.voltageMaxV - viewport.voltageMinV;
  const frequencySpan = bounds.freqMaxMhz - bounds.freqMinMhz;
  const xPct = voltageSpan === 0 ? 0 : ((point.voltageV - viewport.voltageMinV) / voltageSpan) * 100;
  const yPct = frequencySpan === 0 ? 0 : 100 - ((point.freqMhz - bounds.freqMinMhz) / frequencySpan) * 100;
  return { xPct, yPct };
}

/** Render the shared IGS-style 5 x 5 chart grid and the VF polyline. */
export function renderVfCurvePlot(
  svg: SVGSVGElement,
  points: VfCurvePoint[],
  viewport: VfCurveViewport,
  bounds: VfCurveRange,
  source: VfCurvePlotSource = 'live',
  requested?: VfCurvePoint[] | null,
): void {
  svg.replaceChildren();
  svg.setAttribute('viewBox', '0 0 100 100');
  svg.setAttribute('preserveAspectRatio', 'none');
  svg.append(svgEl('rect', { x: 0, y: 0, width: 100, height: 100, class: 'vf-curve-plot' }));

  const gridColumns = 5;
  const gridRows = 4;
  for (let i = 0; i <= gridColumns; i += 1) {
    const x = 100 * i / gridColumns;
    const y = 100 * i / gridRows;
    svg.append(
      svgEl('line', { x1: x, y1: 0, x2: x, y2: 100, class: `vf-curve-grid${i === 0 || i === gridColumns ? ' vf-curve-grid-edge' : ''}` }),
      ...(i <= gridRows ? [svgEl('line', { x1: 0, y1: y, x2: 100, y2: y, class: `vf-curve-grid${i === 0 || i === gridRows ? ' vf-curve-grid-edge' : ''}` })] : []),
    );
  }

  const polyline = points
    .map((point) => {
      const position = vfCurvePointPosition(point, viewport, bounds);
      return `${position.xPct},${position.yPct}`;
    })
    .join(' ');
  const lineSourceClass = source === 'stock-reference'
    ? ' vf-curve-line-reference'
    : source === 'draft-unverified'
      ? ' vf-curve-line-unverified'
      : '';
  svg.append(svgEl('polyline', { points: polyline, class: `vf-curve-line${lineSourceClass}` }));
  // Retained requested curve: dashed overlay, read-only. Plotting never
  // mutates the submitted/native arrays.
  if (requested && requested.length) {
    const requestedPolyline = requested
      .map((point) => {
        const position = vfCurvePointPosition(point, viewport, bounds);
        return `${position.xPct},${position.yPct}`;
      })
      .join(' ');
    svg.append(svgEl('polyline', { points: requestedPolyline, class: 'vf-curve-line vf-curve-line-requested' }));
  }
}
