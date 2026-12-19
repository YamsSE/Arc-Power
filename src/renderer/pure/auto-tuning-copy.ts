// Arc Power - consumer-facing Auto Tuning result copy.
//
// One compact result line per mode, followed by one window line. The voltage
// is the delivered/derived effect, never a claimed scalar write.

import { AUTO_OC_CORE_SOAK_SEC, AUTO_OC_FINAL_VALIDATION_SEC, AUTO_OC_PL_SOAK_SEC, AUTO_OC_VOLT_SOAK_SEC, AUTO_OC_VRAM_SOAK_SEC } from './auto-oc.ts';
import { VF_UNDERVOLT_VALIDATION_SEC, VF_UNDERVOLT_WINDOW_SEC } from './vf-undervolt.ts';

/**
 * The real per-step windows, read from the planners' own constants so the
 * copy cannot drift: PL and voltage 5 s each, core 20 s, VRAM 8 s, and the
 * final stability test 60 s.
 */
const SHORT_STAGE_WINDOWS = AUTO_OC_PL_SOAK_SEC === AUTO_OC_VOLT_SOAK_SEC
  ? AUTO_OC_PL_SOAK_SEC + ' s PL/voltage'
  : AUTO_OC_PL_SOAK_SEC + ' s PL · ' + AUTO_OC_VOLT_SOAK_SEC + ' s voltage';

export const TUNING_FINISHED_CAVEAT = 'Windows ' + SHORT_STAGE_WINDOWS + ' · '
  + AUTO_OC_CORE_SOAK_SEC + ' s core · ' + AUTO_OC_VRAM_SOAK_SEC + ' s VRAM · '
  + AUTO_OC_FINAL_VALIDATION_SEC + ' s final; not a game-stability guarantee';

/** The Undervolt walk: one 24 s candidate window, then the 60 s validation. */
export const UNDERVOLT_FINISHED_CAVEAT = 'Windows ' + VF_UNDERVOLT_WINDOW_SEC + ' s per candidate · '
  + VF_UNDERVOLT_VALIDATION_SEC + ' s validation; not a game-stability guarantee';

function signedMv(value: number | null | undefined): string | null {
  if (typeof value !== 'number' || !Number.isFinite(value)) return null;
  return (value >= 0 ? '+' : '') + Math.round(value) + ' mV';
}

function vramText(vramMhz: number | null | undefined): string {
  return typeof vramMhz === 'number' && Number.isFinite(vramMhz)
    ? Math.round(vramMhz) + ' MHz VRAM'
    : 'stock VRAM';
}

/** The voltage field, omitted entirely when no voltage was read. */
function voltagePart(voltageMv: number | null | undefined): string {
  const text = signedMv(voltageMv);
  return text ? ' · ' + text : '';
}

export function tuningFinishedCore(coreMhz: number, vramMhz: number | null | undefined, voltageMv: number | null = null): string {
  const core = Math.round(Number.isFinite(coreMhz) ? coreMhz : 0);
  return 'Tuning Finished · ' + (core >= 0 ? '+' : '') + core + ' MHz core · '
    + vramText(vramMhz) + voltagePart(voltageMv);
}

export function tuningFinishedCurve(curveTopMhz: number | null | undefined, vramMhz: number | null | undefined, voltageMv: number | null = null): string {
  const top = typeof curveTopMhz === 'number' && Number.isFinite(curveTopMhz)
    ? Math.round(curveTopMhz) + ' MHz'
    : 'curve';
  return 'Tuning Finished · curve ' + top + ' · ' + vramText(vramMhz) + voltagePart(voltageMv);
}

export function tuningFinishedUndervolt(vramMhz: number | null | undefined, voltageMv: number | null | undefined): string {
  const reduction = typeof voltageMv === 'number' && Number.isFinite(voltageMv)
    ? -Math.abs(voltageMv)
    : null;
  return 'Tuning Finished · stock clock · ' + vramText(vramMhz) + voltagePart(reduction);
}
