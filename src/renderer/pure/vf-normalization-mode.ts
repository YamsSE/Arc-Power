// Manual VF normalization mode (session-only, renderer pure).
//
// Bounded is the default (MD2): when neither mode flag is sent, the
// native core restores the prior bounded acceptance (MD1). Strict and
// Adaptive are explicit per-session opt-ins for direct manual VF
// applies only. Flags are never persisted (no profile/settings storage
// carries them), never set by search/autotuning paths, and never sent
// on a STOCK reset. Page/device render always resets to bounded.
import type { Settings } from '../types.ts';

export type VfNormalizationMode = 'bounded' | 'strict' | 'adaptive';

/** Session default on every page/device render (MD2). */
export const VF_NORMALIZATION_DEFAULT_MODE: VfNormalizationMode = 'bounded';

export const VF_NORMALIZATION_BOUNDED_SUBTITLE = 'Bounded normalization';
export const VF_NORMALIZATION_STRICT_SUBTITLE = 'Exact only';
export const VF_NORMALIZATION_ADAPTIVE_SUBTITLE = 'Minor downward normalization';

export function vfNormalizationHelpText(mode: VfNormalizationMode): string {
  if (mode === 'adaptive') {
    return 'Adaptive: on edited points the effective frequency may be up to 10 MHz below the requested frequency \u2014 for an overclock request of +50 MHz the effective may be +40 MHz, and for an underclock request of -50 MHz it may be -60 MHz. It is never above the requested frequency, and untouched points are unchanged.';
  }
  if (mode === 'strict') {
    return 'Strict: every point must match the requested frequency and relative voltage exactly.';
  }
  return 'Bounded (default): the driver may normalize a point by up to 10 MHz or 1 mV; the verified effective curve is then adopted as your clean draft.';
}

export function shouldPassVfAdaptiveNormalization(
  mode: VfNormalizationMode,
  resetToDefault: boolean,
): boolean {
  return mode === 'adaptive' && !resetToDefault;
}

/** The shared Settings shape (strict/restore flags now live in types.ts). */
export type VfNormalizationSettings = Settings;

function modeFlagsBlocked(settings: Settings, resetToDefault: boolean): boolean {
  return resetToDefault
    || settings.vfCurveResetToDefault === true
    || settings.vfCurveSearchAdmission === true
    || settings.vfCurveAutoTuned === true;
}

// Return a copy carrying the mode flag for an explicit strict/adaptive
// direct manual VF apply. Bounded (the default) omits BOTH flags, which
// is exactly the S1 Bounded contract. Any pre-existing mode flag is
// stripped unless this call re-derives it for a direct manual apply:
// a VF payload, no STOCK reset, and no search/autotuned marker.
export function withVfNormalizationMode(
  settings: Settings,
  mode: VfNormalizationMode,
  resetToDefault: boolean,
): VfNormalizationSettings {
  const out: VfNormalizationSettings = { ...settings };
  delete out.vfCurveAdaptiveNormalization;
  delete out.vfCurveStrictNormalization;
  // Manual composition can never carry the restore marker: only the
  // validated vfCurveRestoreWrite() plan (or the host journal leg) may.
  delete out.vfCurveRestoreWrite;
  if (!out.vfCurve || modeFlagsBlocked(settings, resetToDefault)) return out;
  if (mode === 'strict') {
    out.vfCurveStrictNormalization = true;
  } else if (mode === 'adaptive') {
    out.vfCurveAdaptiveNormalization = true;
  }
  return out;
}

// Legacy wrapper kept for existing callers: adaptive flag only, never
// the strict flag. New manual-apply composition uses
// withVfNormalizationMode above.
export function withVfAdaptiveNormalization(
  settings: Settings,
  mode: VfNormalizationMode,
  resetToDefault: boolean,
): Settings {
  const out: VfNormalizationSettings = withVfNormalizationMode(settings, mode, resetToDefault);
  delete out.vfCurveStrictNormalization;
  if (mode !== 'adaptive') delete out.vfCurveAdaptiveNormalization;
  return out;
}

export function vfNormalizationInputsDisabled(state: {
  applying: boolean;
  stale: boolean;
  refreshBusy: boolean;
  applyPending?: boolean;
}): boolean {
  return state.applying || state.stale || state.refreshBusy || state.applyPending === true;
}
