// Active-profile resolution and deactivation (pure, DOM-free).
//
// Native activation writes BOTH the per-device map (`activeProfileIds`) and
// the legacy global scalar (`activeProfileId`). Resolution must therefore
// prefer the map, fall back to the scalar only when the row belongs to this
// GPU, and never present another adapter's profile as active here.
//
// This module is the sole implementation: pages/profiles.ts delegates here
// (its activeProfileForGpu / validActiveProfiles / deletedProfileWasActive
// exports are thin wrappers kept for existing importers).

import type { Profile, ProfilesEnvelope } from '../types.ts';

export type ActiveProfileSettings = ProfilesEnvelope['settings'];

const MAX_PROFILE_ID_LENGTH = 256;

/** Profile IDs are stored verbatim; whitespace breaks the startup round trip. */
function isValidProfileId(id: unknown): id is string {
  return typeof id === 'string' && id.length > 0 && id.length <= MAX_PROFILE_ID_LENGTH && !/\s/u.test(id);
}

/** The valid, non-empty per-device active-profile map. */
export function activeProfileMap(settings: ActiveProfileSettings | null | undefined): Record<string, string> {
  const value = settings?.activeProfileIds;
  if (!value || typeof value !== 'object' || Array.isArray(value)) return {};
  return Object.fromEntries(
    Object.entries(value).filter(([key, id]) => Boolean(key) && typeof id === 'string' && id.length > 0),
  ) as Record<string, string>;
}

/** Duplicate legacy IDs resolve to the last-saved row (native canonical policy). */
export function canonicalProfileById(profiles: Profile[], id: string | null | undefined): Profile | null {
  if (!isValidProfileId(id)) return null;
  for (let index = profiles.length - 1; index >= 0; index -= 1) {
    if (profiles[index]?.id === id) return profiles[index];
  }
  return null;
}

/** A keyless row is a legacy profile usable on any adapter; a keyed row only
 *  matches its own adapter. */
export function profileMatchesGpu(profile: Profile, deviceKey: string | null): boolean {
  const profileKey = profile.deviceKey ?? null;
  return profileKey === null ? deviceKey === null || deviceKey.length > 0 : profileKey === deviceKey;
}

/** The canonical active row for this GPU: per-key map first, then the legacy
 *  scalar only when that row belongs to this GPU. */
export function resolveActiveProfile(
  settings: ActiveProfileSettings | null | undefined,
  profiles: Profile[],
  deviceKey: string | null,
): Profile | null {
  const mapped = deviceKey ? activeProfileMap(settings)[deviceKey] : undefined;
  if (mapped) {
    const profile = canonicalProfileById(profiles, mapped);
    if (profile && profileMatchesGpu(profile, deviceKey)) return profile;
  }
  const legacy = canonicalProfileById(profiles, settings?.activeProfileId ?? null);
  return legacy && profileMatchesGpu(legacy, deviceKey) ? legacy : null;
}

export function resolveActiveProfileId(
  settings: ActiveProfileSettings | null | undefined,
  profiles: Profile[],
  deviceKey: string | null,
): string | null {
  return resolveActiveProfile(settings, profiles, deviceKey)?.id ?? null;
}

/** Every active row across adapters, deduplicated like the Profiles page. */
export function validActiveProfiles(
  settings: ActiveProfileSettings | null | undefined,
  profiles: Profile[],
): Profile[] {
  const active: Profile[] = [];
  const seenIds = new Set<string>();
  const seenKeys = new Set<string>();
  for (const [deviceKey, profileId] of Object.entries(activeProfileMap(settings))) {
    const profile = canonicalProfileById(profiles, profileId);
    if (!profile || seenIds.has(profile.id)) continue;
    const profileKey = profile.deviceKey ?? null;
    if (profileKey !== null && profileKey !== deviceKey) continue;
    const effectiveKey = profileKey ?? deviceKey;
    if (seenKeys.has(effectiveKey)) continue;
    seenIds.add(profile.id);
    seenKeys.add(effectiveKey);
    active.push(profile);
  }
  const legacy = canonicalProfileById(profiles, settings?.activeProfileId ?? null);
  if (legacy && !seenIds.has(legacy.id)) {
    const legacyKey = legacy.deviceKey ?? null;
    if (legacyKey === null || !seenKeys.has(legacyKey)) active.push(legacy);
  }
  return active;
}

/** True when any adapter still has an active profile (the ocOnBoot invariant). */
export function hasActiveProfiles(
  settings: ActiveProfileSettings | null | undefined,
  profiles: Profile[],
): boolean {
  return validActiveProfiles(settings, profiles).length > 0;
}

export interface DeactivationPatch {
  /** Every other adapter's mapping is preserved. */
  activeProfileIds: Record<string, string>;
  /** Present (null) only when the legacy scalar belongs to this GPU. */
  activeProfileId?: null;
}

/**
 * Settings patch that deactivates this GPU only.
 *
 * The scalar is cleared when it equals this GPU's per-key id (native writes
 * both) or the id this GPU resolves to. A scalar that belongs to another
 * adapter is preserved.
 */
export function deactivationPatch(
  settings: ActiveProfileSettings | null | undefined,
  profiles: Profile[],
  deviceKey: string | null,
): DeactivationPatch {
  const map = { ...activeProfileMap(settings) };
  const perKey = deviceKey ? map[deviceKey] : undefined;
  if (deviceKey) delete map[deviceKey];
  const resolved = resolveActiveProfileId(settings, profiles, deviceKey);
  const scalar = typeof settings?.activeProfileId === 'string' && settings.activeProfileId.length > 0
    ? settings.activeProfileId
    : null;
  const patch: DeactivationPatch = { activeProfileIds: map };
  if (scalar !== null) {
    const scalarProfile = canonicalProfileById(profiles, scalar);
    const scalarKey = scalarProfile ? (scalarProfile.deviceKey ?? null) : null;
    // A scalar bound to ANOTHER adapter is not ours to clear.
    const boundElsewhere = scalarProfile !== null && scalarKey !== null && scalarKey !== deviceKey;
    // A keyless (legacy) row is globally active, so it becomes this GPU's
    // active profile again the moment the per-key entry is gone - it must be
    // cleared with this GPU, not left behind.
    const owned = scalar === perKey
      || scalar === resolved
      || (scalarProfile !== null && scalarKey === null);
    if (!boundElsewhere && owned) patch.activeProfileId = null;
  }
  return patch;
}

/** True when the given profile id is the active scalar or any per-key
 *  active profile (the Profiles page deletion and boot checks). */
export function deletedProfileWasActive(
  id: string,
  settings: ActiveProfileSettings | null | undefined,
): boolean {
  return settings?.activeProfileId === id || Object.values(activeProfileMap(settings)).includes(id);
}
