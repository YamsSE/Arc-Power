// Verified active-profile deactivation (DOM-free).
//
// Native activation writes BOTH the per-device map (activeProfileIds) and the
// legacy global scalar (activeProfileId), so deactivating one GPU must clear
// only that GPU's entries - and then PROVE the deactivation by re-reading the
// envelope. Both the Auto Tuning recovery card and the Profiles page Active
// switch use this module; toasts stay in the callers.
//
// The renderer exposes no live game-session channel, so an enabled game
// profile bound to a GPU is the conservative stand-in for "a game is using
// this GPU": deactivation is refused while one exists unless restore-time
// re-resolution is proven.

import { deactivationPatch, hasActiveProfiles, resolveActiveProfile } from './pure/active-profile.ts';
import type { GameSettingsRecord, Profile, ProfilesEnvelope } from './types.ts';

/** The smallest host surface deactivation needs; callers pass the bridge. */
export interface ProfileDeactivationApi {
  profilesList(): Promise<ProfilesEnvelope>;
  profilesSettingsSave(patch: Partial<ProfilesEnvelope['settings']>): Promise<unknown>;
  trayRebuild(): Promise<unknown>;
}

export type ProfileDeactivationResult =
  | { ok: true; ocOnBootDisabled: boolean }
  | { ok: false; error: string };

/**
 * Clear the active profile for one GPU (plus its owned legacy scalar) and
 * verify the result. Never applies or resets GPU settings.
 *
 * - the target's per-key mapping and, when it is this GPU's, the scalar are
 *   cleared; every other adapter's mapping and scalar are preserved;
 * - the save is only a success when a re-read resolves NO active profile for
 *   this GPU;
 * - start-at-boot is turned off only when no adapter remains active;
 * - the tray menu is rebuilt once the persisted state is verified.
 */
export async function deactivateProfileOnGpu(
  api: ProfileDeactivationApi,
  deviceKey: string | null,
): Promise<ProfileDeactivationResult> {
  try {
    const envelope = await api.profilesList();
    const patch = deactivationPatch(envelope.settings, envelope.profiles, deviceKey);
    await api.profilesSettingsSave(patch);
    // The proof is scoped to THIS target: another adapter's active profile
    // must never stand in for (or contradict) this one.
    const after = await api.profilesList();
    if (resolveActiveProfile(after.settings, after.profiles, deviceKey) !== null) {
      throw new Error('the profile is still active on this GPU');
    }
    // Match the Profiles-page invariant: with nothing active on any GPU,
    // start-at-boot must be off too.
    let ocOnBootDisabled = false;
    if (!hasActiveProfiles(after.settings, after.profiles)) {
      await api.profilesSettingsSave({ ocOnBoot: false });
      ocOnBootDisabled = true;
    }
    void api.trayRebuild().catch(() => {});
    return { ok: true, ocOnBootDisabled };
  } catch (caught) {
    return { ok: false, error: caught instanceof Error ? caught.message : String(caught) };
  }
}

/**
 * Conservative stand-in for a live game session: the renderer has no live
 * session channel, so a per-game GPU assignment that is enabled (or still
 * points at a tuning profile) for this adapter counts as "a game is using
 * this GPU". The deactivation switch refuses while it is true unless
 * restore-time re-resolution is proven.
 */
export function gameProfileUsesGpu(
  settings: Array<Pick<GameSettingsRecord, 'gpuProfiles'>> | null | undefined,
  deviceKey: string | null,
): boolean {
  if (typeof deviceKey !== 'string' || deviceKey.length === 0 || !Array.isArray(settings)) return false;
  return settings.some((record) => Array.isArray(record?.gpuProfiles)
    && record.gpuProfiles.some((gpu) => gpu?.deviceKey === deviceKey
      && (gpu.enabled === true || (typeof gpu.tuningProfileId === 'string' && gpu.tuningProfileId.length > 0))));
}

/** Refusal copy while a game profile still owns the GPU. */
export const GAME_PROFILE_DEACTIVATION_MESSAGE = 'A game profile is using this GPU. Deactivate after the game exits.';

/** The Active switch's rendered truth: checked ONLY from the persisted
 *  mapping, disabled reasons, and the exact copy for the next action. */
export interface ActiveProfileSwitchInput {
  settings: ProfilesEnvelope['settings'];
  profiles: Profile[];
  profile: Pick<Profile, 'id' | 'name'> & { deviceKey?: string | null };
  /** Canonical key of the profile's target adapter (never the focused GPU
   *  for a keyed profile). */
  targetDeviceKey: string | null;
  targetGpuLabel: string;
  targetAvailable: boolean;
  duplicateId: boolean;
  busy?: boolean;
  pageBusy?: boolean;
  gameProfileActive?: boolean;
  restoreResolvable?: boolean;
}

export interface ActiveProfileSwitchState {
  checked: boolean;
  disabled: boolean;
  busy: boolean;
  busyLabel: 'Applying...' | 'Deactivating...';
  action: 'activate' | 'deactivate';
  ariaLabel: string;
  title: string;
  hint: string | null;
  globalLegacy: boolean;
  refusal: string | null;
}

export const DUPLICATE_ACTIVE_PROFILE_MESSAGE = 'Cannot change the active profile while profile IDs are duplicated. Deleting one removes every profile with that ID.';
export const GPU_NOT_CONNECTED_MESSAGE = 'GPU not connected.';
export const LEGACY_GLOBAL_PROFILE_HINT = 'This legacy profile is active on every GPU. Deactivating clears it on every GPU. GPU settings stay as they are.';

export function activeProfileSwitchState(input: ActiveProfileSwitchInput): ActiveProfileSwitchState {
  const checked = resolveActiveProfile(input.settings, input.profiles, input.targetDeviceKey)?.id === input.profile.id;
  const action: 'activate' | 'deactivate' = checked ? 'deactivate' : 'activate';
  const busy = input.busy === true;
  const gameBlocks = checked && input.gameProfileActive === true && input.restoreResolvable !== true;
  const globalLegacy = checked
    && (input.profile.deviceKey ?? null) === null
    && typeof input.settings?.activeProfileId === 'string'
    && input.settings.activeProfileId === input.profile.id;
  const gpu = input.targetGpuLabel || 'this GPU';
  const refusal = gameBlocks ? GAME_PROFILE_DEACTIVATION_MESSAGE : null;
  const reason = input.duplicateId
    ? DUPLICATE_ACTIVE_PROFILE_MESSAGE
    : !input.targetAvailable
      ? GPU_NOT_CONNECTED_MESSAGE
      : refusal;
  const hint = globalLegacy ? LEGACY_GLOBAL_PROFILE_HINT : null;
  const actionTitle = checked
    ? (globalLegacy
      ? 'Deactivate globally; this legacy profile is active on every GPU. GPU settings stay as they are.'
      : `Deactivate on ${gpu} - GPU settings stay as they are.`)
    : `Apply this profile and make it active on ${gpu}`;
  return {
    checked,
    disabled: reason !== null || busy || input.pageBusy === true,
    busy,
    busyLabel: checked ? 'Deactivating...' : 'Applying...',
    action,
    ariaLabel: `${checked ? 'Deactivate' : 'Activate'} ${input.profile.name} on ${gpu}`,
    title: reason ?? actionTitle,
    hint,
    globalLegacy,
    refusal,
  };
}

export type ProfileToggleDecision =
  | { kind: 'activate' }
  | { kind: 'deactivate' }
  | { kind: 'refuse'; message: string };

/**
 * The Active switch's write decision. Activation is never blocked by a game
 * profile (it is today's load path); deactivation is refused conservatively
 * until restore-time re-resolution is proven.
 */
export function profileToggleDecision(input: {
  wantActive: boolean;
  gameProfileActive?: boolean;
  restoreResolvable?: boolean;
}): ProfileToggleDecision {
  if (input.wantActive) return { kind: 'activate' };
  if (input.gameProfileActive === true && input.restoreResolvable !== true) {
    return { kind: 'refuse', message: GAME_PROFILE_DEACTIVATION_MESSAGE };
  }
  return { kind: 'deactivate' };
}

export type ActiveProfileToggleOutcome = 'activated' | 'deactivated' | 'refused' | 'failed' | 'busy';

/** The page-level write guard shared by every Active switch. */
export interface ProfileWriteGuard {
  inFlight: boolean;
}

/** Everything the Active switch's write needs, injected so the ON/OFF split
 *  is testable without a DOM: ON can only reach activate(), OFF only
 *  deactivate(). Neither path can apply or reset GPU settings by itself. */
export interface ActiveProfileToggleDeps {
  /** Today's load path: apply the profile, then activate it. */
  activate(): Promise<void>;
  deactivate(): Promise<ProfileDeactivationResult>;
  /** Re-read the persisted envelope; the switch only changes after this. */
  refresh(): Promise<void>;
  trayRebuild(): Promise<unknown>;
  toast(tone: 'success' | 'error' | 'warn', title: string, message: string): void;
  gameProfileActive?: boolean;
  restoreResolvable?: boolean;
  globalLegacy?: boolean;
  /** Page-level write guard. When provided the runner refuses overlap and
   *  ALWAYS releases it before the final synchronous repaint. */
  guard?: ProfileWriteGuard;
  /** Synchronous repaint used after the guard is released; every refresh()
   *  above rendered while the guard was still held. */
  render?: () => void;
}

/**
 * One Active-switch write. Never flips UI state itself: every branch ends in
 * refresh(), and the caller renders the switch from that re-read. When a
 * guard is supplied it is held for the whole write and released in a finally
 * that repaints once more, so the final DOM never inherits a held guard.
 */
export async function runActiveProfileToggle(
  wantActive: boolean,
  deps: ActiveProfileToggleDeps,
): Promise<ActiveProfileToggleOutcome> {
  const guard = deps.guard;
  if (guard?.inFlight === true) return 'busy';
  if (guard) guard.inFlight = true;
  try {
    if (wantActive) {
      try {
        await deps.activate();
      } finally {
        // The applied settings may still have changed even when activation
        // failed, so the tray and the row are refreshed either way.
        void Promise.resolve().then(() => deps.trayRebuild()).catch(() => {});
        await deps.refresh();
      }
      return 'activated';
    }
    const decision = profileToggleDecision({
      wantActive,
      gameProfileActive: deps.gameProfileActive,
      restoreResolvable: deps.restoreResolvable,
    });
    if (decision.kind === 'refuse') {
      deps.toast('warn', 'Game profile active', decision.message);
      await deps.refresh();
      return 'refused';
    }
    const result = await deps.deactivate();
    if (!result.ok) {
      deps.toast('error', 'Profile could not be deactivated', result.error);
      await deps.refresh();
      return 'failed';
    }
    deps.toast('success', 'Profile deactivated', deps.globalLegacy
      ? 'The global legacy profile selection was cleared and this GPU\'s mapping was removed. GPU settings unchanged.'
      : 'GPU settings unchanged.');
    await deps.refresh();
    return 'deactivated';
  } finally {
    if (guard) {
      guard.inFlight = false;
      // refresh() rendered while the guard was still held; render once more
      // so the switches are enabled in the final DOM.
      deps.render?.();
    }
  }
}

