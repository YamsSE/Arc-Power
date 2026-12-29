// Arc Power - Christmas snow season + preference (pure, DOM-free).
//
// The season is local time from Nov 1 00:00 through Feb 1 23:59:59.999
// inclusive (Feb 2 00:00 is already out). The stored preference only mutes
// the effect; it never extends the season.
export const SNOW_PREFERENCE_KEY = 'arcpower.snow.enabled.v1';

type Reader = Pick<Storage, 'getItem'>;
type Writer = Pick<Storage, 'setItem'>;

/** True inside the Christmas season, in the machine's local time. */
export function isChristmasSeason(now: Date): boolean {
  if (!(now instanceof Date) || Number.isNaN(now.getTime())) return false;
  const month = now.getMonth();
  if (month === 10 || month === 11 || month === 0) return true; // Nov, Dec, Jan
  return month === 1 && now.getDate() === 1; // Feb 1, all day
}

/** In season and not explicitly disabled ('0'); absent/garbage stays on. */
export function resolveSnowPreference(stored: unknown, now: Date): boolean {
  return isChristmasSeason(now) && stored !== '0';
}

export function readSnowPreference(storage: Reader = localStorage): string | null {
  try {
    return storage.getItem(SNOW_PREFERENCE_KEY);
  } catch {
    return null;
  }
}

export function writeSnowPreference(enabled: boolean, storage: Writer = localStorage): void {
  try {
    storage.setItem(SNOW_PREFERENCE_KEY, enabled ? '1' : '0');
  } catch {
    // Storage unavailable: the effect keeps its session state.
  }
}
