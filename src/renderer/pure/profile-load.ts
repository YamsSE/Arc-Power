// Profile load orchestration (pure, DOM-free).
//
// Extracted from the Profiles page so the reset-then-apply behavior can be
// driven by fakes without a DOM. The page keeps its toasts, waiver retry and
// state updates; these functions own only the decisions that must be truthful:
// a reset counts only when a fresh read proves stock, and the saved settings
// are handed to the one apply unchanged so its per-control read-back decides
// the outcome.
import type {
  ApplyResponse, Capabilities, DeviceInfo, DeviceState, Profile, ProfilesEnvelope, Settings,
} from '../types.ts';
import { normalizeBattlemageProfileSettings } from './profile-compat.ts';
import { gpuApplyTargetOptions } from './gpu-apply-target.ts';

/** The settings one saved profile sends for the target's capabilities. */
export function profileSettingsForCapabilities(settings: Settings, caps: Capabilities | null, currentState: DeviceState | null = null): Settings {
  const out = normalizeBattlemageProfileSettings(settings, caps, currentState);
  const fanKeys = ['fanMode', 'fanCurve', 'fixedFanPct'] as const;
  if (caps?.fan?.canControl !== true) {
    for (const key of fanKeys) delete out[key];
    return out;
  }
  const requestedMode = settings.fanMode ?? (settings.fanCurve ? 'curve' : null);
  if (requestedMode && !caps.fan.modes.includes(requestedMode)) {
    for (const key of fanKeys) delete out[key];
    return out;
  }
  if (settings.fanCurve && !caps.fan.modes.includes('curve')) delete out.fanCurve;
  if (settings.fixedFanPct !== undefined && !caps.fan.modes.includes('fixed')) delete out.fixedFanPct;
  return out;
}

/**
 * The reset step before a profile load. An already-stock target is returned
 * unchanged. Otherwise the host reset runs and its reply counts only when a
 * stock proof holds for the returned state - the reset's own success flag is
 * never the proof. Null means the caller must not apply anything.
 */
export async function verifiedStockResetForProfile(input: {
  deviceId: number;
  caps: Capabilities | null;
  state: DeviceState;
  isStock: (state: DeviceState, caps: Capabilities | null) => boolean;
  resetToDefaults: (deviceId: number) => Promise<{ state?: DeviceState | null } | null | undefined>;
  /** Optional diagnostic hook: called only when a reset ran and was not
   *  verified, with the raw rejection and the returned state (if any). */
  onFailure?: (evidence: { error: unknown; afterState: DeviceState | null }) => void;
}): Promise<DeviceState | null> {
  if (input.isStock(input.state, input.caps)) return input.state;
  let reset: { state?: DeviceState | null } | null | undefined = null;
  let error: unknown = null;
  try { reset = await input.resetToDefaults(input.deviceId); } catch (err) { reset = null; error = err; }
  const resetState = reset?.state ?? null;
  if (resetState && input.isStock(resetState, input.caps)) return resetState;
  input.onFailure?.({ error, afterState: resetState });
  return null;
}

/** The outcome of one profile apply attempt. */
export type ProfileApplyAttemptResult =
  | { kind: 'stale' }
  | { kind: 'applied'; response: ApplyResponse };

/**
 * One apply for a resolved target. The profile list is re-read first: a
 * changed or duplicate row stops the load before any setter. The saved power
 * and voltage values are passed unchanged (only capability-inapplicable
 * controls are dropped), so the host's per-control read-back is the only
 * success claim.
 */
export async function applyProfileOnce(
  attempt: { profile: Profile; deviceId: number; caps: Capabilities | null; state: DeviceState; targetDevice: DeviceInfo },
  deps: {
    listProfiles: () => Promise<ProfilesEnvelope>;
    applySettings: (deviceId: number, settings: Settings, opts: { profileApply: true } & Record<string, unknown>) => Promise<ApplyResponse>;
    isCurrent: (profile: Profile, profiles: Profile[]) => boolean;
  },
): Promise<ProfileApplyAttemptResult> {
  const current = await deps.listProfiles();
  if (!deps.isCurrent(attempt.profile, current.profiles)) return { kind: 'stale' };
  const settingsToApply = profileSettingsForCapabilities(attempt.profile.settings, attempt.caps, attempt.state);
  // Old Auto Tuning VF profiles did not carry the marker; infer it from the
  // name so the apply/activation allowance matches the stored curve.
  if (Array.isArray(settingsToApply.vfCurve)
    && (attempt.profile.name === 'Auto Tuning' || attempt.profile.name.startsWith('Auto OC VFCurve')
      || attempt.profile.name === 'Auto UV' || attempt.profile.name.startsWith('Auto UV VFCurve')
      || attempt.profile.name.startsWith('Auto Tuning (VF '))) {
    settingsToApply.vfCurveAutoTuned = true;
  }
  const response = await deps.applySettings(attempt.deviceId, settingsToApply, {
    profileApply: true, ...gpuApplyTargetOptions(attempt.targetDevice),
  });
  return { kind: 'applied', response };
}
