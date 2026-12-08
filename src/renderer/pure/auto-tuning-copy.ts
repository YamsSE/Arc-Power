// Arc Power - consumer-facing Auto Tuning result copy.
//
// One exact "Tuning Finished" line per mode, followed by one ceiling line.
// The voltage is the delivered/derived effect, never a claimed scalar write.

export const TUNING_FINISHED_CAVEAT = '60 s each step; not a game-stability guarantee';

function signedMv(value: number | null | undefined): string | null {
  if (typeof value !== 'number' || !Number.isFinite(value)) return null;
  return (value >= 0 ? '+' : '') + Math.round(value) + ' mV';
}

function vramText(vramMhz: number | null | undefined): string {
  return typeof vramMhz === 'number' && Number.isFinite(vramMhz)
    ? Math.round(vramMhz) + ' MHz VRAM'
    : 'stock VRAM';
}

function voltageSuffix(voltageMv: number | null | undefined, fallbackMv: number | null): string {
  const text = signedMv(voltageMv) ?? signedMv(fallbackMv);
  return text ? ' @ ' + text : '';
}

export function tuningFinishedCore(coreMhz: number, vramMhz: number | null | undefined, voltageMv = 30): string {
  const core = Math.round(Number.isFinite(coreMhz) ? coreMhz : 0);
  return 'Tuning Finished: Following Settings found as Stable: '
    + (core >= 0 ? '+' : '') + core + ' MHz Core, ' + vramText(vramMhz)
    + voltageSuffix(voltageMv, 30);
}

export function tuningFinishedCurve(curveTopMhz: number | null | undefined, vramMhz: number | null | undefined, voltageMv = 30): string {
  const top = typeof curveTopMhz === 'number' && Number.isFinite(curveTopMhz)
    ? Math.round(curveTopMhz) + ' MHz'
    : 'curve';
  return 'Tuning Finished: Following Settings found as Stable: curve ' + top
    + ', ' + vramText(vramMhz) + voltageSuffix(voltageMv, 30);
}

export function tuningFinishedUndervolt(vramMhz: number | null | undefined, voltageMv: number | null | undefined): string {
  const reduction = typeof voltageMv === 'number' && Number.isFinite(voltageMv)
    ? -Math.abs(voltageMv)
    : null;
  return 'Tuning Finished: Following Settings found as Stable: stock clock, '
    + vramText(vramMhz) + voltageSuffix(reduction, null);
}
