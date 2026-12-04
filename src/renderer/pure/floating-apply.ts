// Arc Power - the Tuning page's global Apply (the dirty-only batch).
//
// The per-card Apply buttons stay the precise path; this bar is additive. It
// selects ONLY the controls whose chip state is 'dirty' (plus the VF curve
// when the curve editor is active) and sends them in one applySettings call.
// Fan, GPU Lock and Auto Tuning never ride this payload - their own controls
// own those writes.

import { buildScalarSettings } from './settings.ts';
import type { Settings } from '../types.ts';

export const FLOATING_APPLY_TEXT = 'Apply';
export const FLOATING_APPLY_BUSY_TEXT = 'Applying.';

export interface FloatingApplyKeyOptions {
  /** Lock mode owns its own apply; the global bar is force-hidden. */
  lockMode: boolean;
  /** True when the Core clock card is the VF curve (or a staged STOCK reset). */
  vfActive: boolean;
  /** vfCurveDirty() from the page. */
  curveDirty: boolean;
  /** isPendingControl(key) from the page (the chip state machine + driver). */
  isPending: (key: string) => boolean;
}

/**
 * The dirty keys the global Apply would send. In VF mode the curve replaces
 * the core/voltage offsets, so those two scalar keys are excluded and the
 * pseudo-key 'vfCurve' is counted as one change.
 */
export function floatingApplyKeys(
  controls: readonly string[],
  options: FloatingApplyKeyOptions,
): string[] {
  if (options.lockMode) return [];
  const keys = controls.filter((key) => {
    if (options.vfActive && (key === 'gpuFreqOffsetMhz' || key === 'gpuVoltOffsetV')) return false;
    return options.isPending(key);
  });
  if (options.vfActive && options.curveDirty) keys.push('vfCurve');
  return keys;
}

export function floatingApplySummary(count: number): string {
  return count > 0 ? `${count} pending change${count === 1 ? '' : 's'}` : 'No pending changes';
}

export interface FloatingApplySettingsOptions {
  hiddenNegativeControls?: ReadonlySet<string>;
  /** The native curve payload when keys includes 'vfCurve'. */
  vfCurve?: ReadonlyArray<{ voltageV: number; freqMhz: number }>;
  vfCurveResetToDefault?: boolean;
}

/** Build the one payload from the selected keys; no other control is added. */
export function buildFloatingApplySettings(
  keys: readonly string[],
  values: Record<string, number>,
  options: FloatingApplySettingsOptions = {},
): Settings {
  const scalar: Record<string, number> = {};
  for (const key of keys) {
    if (key === 'vfCurve') continue;
    if (Object.prototype.hasOwnProperty.call(values, key)) scalar[key] = values[key];
  }
  const settings = buildScalarSettings(scalar, { hiddenNegativeControls: options.hiddenNegativeControls });
  if (keys.includes('vfCurve') && options.vfCurve) {
    settings.vfCurve = options.vfCurve.map((point) => ({ ...point }));
    if (options.vfCurveResetToDefault) settings.vfCurveResetToDefault = true;
  }
  return settings;
}

export type FloatingApplyOutcomeKind = 'success' | 'warn' | 'error';

export interface FloatingApplyOutcome {
  kind: FloatingApplyOutcomeKind;
  title: string;
  message: string;
}

interface PerControlOutcome {
  ok?: boolean;
  message?: string;
  errorCode?: string;
  /** The write reached the driver, but no authoritative read-back confirmed it. */
  verification?: 'readback-unavailable' | 'native-active' | 'native-preference' | 'unverified';
}

/**
 * One aggregate toast for a multi-control batch. A partial outcome is never a
 * bare success: the title reads 'N of M applied' and the message names the
 * controls that did not apply. Single-control batches keep the per-control
 * toast and return null here.
 */
export function floatingApplyOutcome(
  requested: readonly string[],
  perControl: Record<string, PerControlOutcome | undefined>,
  labelFor: (key: string) => string = (key) => key,
): FloatingApplyOutcome | null {
  if (requested.length <= 1) return null;
  const applied = requested.filter((key) => perControl[key]?.ok === true);
  const failed = requested.filter((key) => perControl[key]?.ok !== true);
  if (failed.length === 0) {
    return {
      kind: 'success',
      title: 'Changes applied',
      message: `${applied.length} controls applied`,
    };
  }
  // 'unverified' is not a refusal: the driver accepted the write but exposes no
  // authoritative read-back (the Alchemist extended-temperature sentinel). A
  // retry cannot fix it, so an all-unverified batch is a warning, not an error.
  const unverified = (key: string) => perControl[key]?.verification === 'unverified';
  const detail = failed.map((key) => {
    const per = perControl[key];
    const reason = unverified(key) ? 'accepted by the driver but unverified' : per?.message ?? per?.errorCode;
    return reason ? `${labelFor(key)}: ${reason}` : labelFor(key);
  }).join('; ');
  if (applied.length === 0 && failed.every((key) => unverified(key))) {
    return { kind: 'warn', title: 'Changes unverified', message: detail };
  }
  return {
    kind: applied.length === 0 ? 'error' : 'warn',
    title: `${applied.length} of ${requested.length} applied`,
    message: detail,
  };
}
