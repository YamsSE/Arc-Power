// Arc Power - the Auto Tuning temperature cell.
//
// Every Auto Tuning row can show both temperatures from the same window:
// "core°C | VRAM°C" (for example "65°C | 75°C"), core first. The pair is
// REPORT-ONLY: no window gates on either temperature here.

export interface TempCell {
  text: string;
  title: string;
}

function finite(value: number | null | undefined): number | null {
  return typeof value === 'number' && Number.isFinite(value) ? value : null;
}

/** The core temperature alone ("65°C"), or an em dash when absent. */
export function coreTempCell(coreC: number | null | undefined): TempCell {
  const core = finite(coreC);
  if (core === null) return { text: '—', title: '' };
  return { text: Math.round(core) + '°C', title: 'Core temperature' };
}

/**
 * A row's cell: "core°C | VRAM°C" when both are published.
 *
 * Neither value is ever invented. A missing core keeps the pair shape with an
 * em dash so the ordering stays obvious; a missing VRAM falls back to the
 * core temperature alone.
 */
export function coreVramTempCell(
  coreC: number | null | undefined,
  vramC: number | null | undefined,
): TempCell {
  const core = finite(coreC);
  const vram = finite(vramC);
  const title = 'Core | VRAM temperature';
  if (vram !== null && core !== null) {
    return { text: Math.round(core) + '°C | ' + Math.round(vram) + '°C', title };
  }
  if (vram !== null) {
    return { text: '— | ' + Math.round(vram) + '°C', title: title + ' (core temperature unavailable)' };
  }
  if (core !== null) {
    return { text: Math.round(core) + '°C', title: 'Core temperature (VRAM temperature unavailable)' };
  }
  return { text: '—', title: '' };
}
