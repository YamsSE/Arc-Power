// About-row build commit: the app-version payload carries the full git
// hash of the tree that produced the binary ('<hash>-dirty' when tracked
// files were modified at build time, 'unknown' when git was unavailable).
// The Settings About card displays a short prefix with the full value as
// the tooltip title. Pure helpers so the formatting is unit-testable.

export const UNKNOWN_BUILD_COMMIT = 'unknown';

/** Deterministic mock fixture (Electron --mock injects the same literal). */
export const MOCK_BUILD_COMMIT = '0123456789abcdef0123456789abcdef01234567';

export function normalizeBuildCommit(value: unknown): string {
  if (typeof value !== 'string') return UNKNOWN_BUILD_COMMIT;
  const trimmed = value.trim();
  return trimmed.length > 0 ? trimmed : UNKNOWN_BUILD_COMMIT;
}

export function displayBuildCommit(value: unknown): { label: string; title: string } {
  const full = normalizeBuildCommit(value);
  return { label: full.length > 12 ? full.slice(0, 12) : full, title: full };
}
