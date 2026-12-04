// Arc Power - stock reset planning for Auto Tuning.
//
// The reset is a safe-direction write: zero core offsets, write the driver
// STOCK VF curve, restore the default PL/VRAM values and stock OC mode. This
// pure planner decides what actually needs a write; the modal performs the
// bounded verify/clear sequence.

export interface RestoreDefaultsLive {
  vfCurveDefault?: unknown;
  gpuFreqOffsetMhz?: number | null;
  gpuVoltOffsetV?: number | null;
  powerLimitW?: number | null;
  vramFreqOffsetGts?: number | null;
}

export interface RestoreDefaultsRanges {
  powerLimitW?: { default?: number | null } | null;
  vramFreqOffsetGts?: { default?: number | null } | null;
}

export interface RestoreDefaultsPlan {
  zeroOffsets: boolean;
  resetCurve: boolean;
  scalars: { powerLimitW?: number; vramFreqOffsetGts?: number };
  mode: 'stock';
  changed: string[];
}

function finite(value: unknown): number | null {
  const number = Number(value);
  return Number.isFinite(number) ? number : null;
}

export function buildRestoreDefaultsPlan(
  live: RestoreDefaultsLive | null | undefined,
  ranges: RestoreDefaultsRanges | null | undefined,
): RestoreDefaultsPlan {
  const frequency = finite(live?.gpuFreqOffsetMhz) ?? 0;
  const voltage = finite(live?.gpuVoltOffsetV) ?? 0;
  const zeroOffsets = Math.abs(frequency) > 1e-9 || Math.abs(voltage) > 1e-9;
  const resetCurve = Array.isArray(live?.vfCurveDefault) && live.vfCurveDefault.length >= 2;
  const powerDefault = finite(ranges?.powerLimitW?.default);
  const vramDefault = finite(ranges?.vramFreqOffsetGts?.default);
  const scalars: RestoreDefaultsPlan['scalars'] = {};
  if (powerDefault !== null) scalars.powerLimitW = powerDefault;
  if (vramDefault !== null) scalars.vramFreqOffsetGts = vramDefault;
  const changed: string[] = [];
  if (zeroOffsets) changed.push('core offsets');
  if (resetCurve) changed.push('VF curve');
  if (scalars.powerLimitW !== undefined) changed.push('power limit');
  if (scalars.vramFreqOffsetGts !== undefined) changed.push('VRAM clock');
  changed.push('OC mode');
  return { zeroOffsets, resetCurve, scalars, mode: 'stock', changed };
}
