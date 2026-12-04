export const MAX_PROFILE_ID_LENGTH = 256;

/** JavaScript-compatible eligibility shared by save, tray and apply paths. */
export function isValidProfileId(id) {
  return typeof id === 'string'
    && id.length > 0
    && id.length <= MAX_PROFILE_ID_LENGTH
    && !/\s/u.test(id);
}

/** Preserve ECMAScript String.trim semantics for any saved profile name. */
export function normalizeProfileName(name) {
  if (typeof name !== 'string') return null;
  const normalized = name.trim();
  return normalized.length > 0 ? normalized : null;
}

/** Resolve duplicate legacy IDs consistently with the active-profile map: last row wins. */
export function canonicalProfileById(profiles, id) {
  if (!isValidProfileId(id) || !Array.isArray(profiles)) return null;
  for (let index = profiles.length - 1; index >= 0; index -= 1) {
    if (profiles[index]?.id === id) return profiles[index];
  }
  return null;
}
