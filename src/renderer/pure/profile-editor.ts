// Pure validation and merge helpers for editing a saved tuning profile.
// This surface reads cached capabilities only; it never resolves device state.

import { isValidNativeVfCurve, prepareVfCurveForDriver } from './vf-curve.ts';
import { MAX_CURVE_POINTS } from './curve.ts';
import { cardSliderRange, validateSettingsPayload } from './settings.ts';
import { isBattlemageGpuName } from './hardware-icons.ts';
import { effectiveFanModes } from './fan-modes.ts';
import type { Capabilities, DeviceInfo, Profile, Settings } from '../types.ts';

export const PROFILE_EDIT_SETTING_KEYS = [
  'powerLimitW',
  'gpuVoltOffsetV',
  'gpuFreqOffsetMhz',
  'tempLimitC',
  'vramFreqOffsetGts',
  'vramVoltOffsetV',
  'gpuLock',
  'vfCurve',
  'vfCurveResetToDefault',
  'vfCurveProfileStock',
  'vfCurveBaseline',
  'vfCurveStockReference',
  'fanMode',
  'fanCurve',
  'fixedFanPct',
] as const;


const SCALAR_CONTROL_KEYS = [
  'powerLimitW',
  'gpuVoltOffsetV',
  'gpuFreqOffsetMhz',
  'tempLimitC',
  'vramFreqOffsetGts',
  'vramVoltOffsetV',
] as const;

/** Scalar controls rendered in the saved-profile editor - supported only. */
export function profileEditVisibleScalarKeys(caps: Capabilities): string[] {
  return SCALAR_CONTROL_KEYS.filter((key) => profileEditControlSupported(key, caps));
}

/**
 * GPU lock is a GPU-specific control: hide it entirely when the loaded
 * capabilities do not expose it (notably B-series cards, which show no
 * gpuLock UI in Tuning either).
 */
export function profileEditGpuLockVisible(caps: Capabilities): boolean {
  return caps.controls?.gpuLock === true && !!caps.lockRange
    && [caps.lockRange.voltMin, caps.lockRange.voltMax,
      caps.lockRange.freqMin, caps.lockRange.freqMax].every(Number.isFinite);
}

/**
 * Fan mode affordance shared with Tuning: a controllable GPU always shows the
 * Fixed chip so its availability is honest; unsupported Fixed stays visible
 * but disabled. A fanless/read-only GPU renders no editable modes.
 */
export function profileEditFanModeOptions(caps: Capabilities): Array<{ mode: string; supported: boolean }> {
  if (caps.fan?.canControl !== true) return [];
  const modes = effectiveFanModes(caps.fan);
  return [
    ...modes.map((mode) => ({ mode, supported: true })),
    ...(modes.includes('fixed') ? [] : [{ mode: 'fixed', supported: false }]),
  ];
}

/** Resolve a saved fan mode without inventing one for an ambiguous tuple. */
export function profileDraftFanMode(settings: Record<string, unknown>, supportedModes: readonly string[]): string | null {
  if (Object.hasOwn(settings, 'fanMode')) {
    return typeof settings.fanMode === 'string' && supportedModes.includes(settings.fanMode)
      ? settings.fanMode
      : null;
  }
  const hasCurve = Object.hasOwn(settings, 'fanCurve');
  const hasFixed = Object.hasOwn(settings, 'fixedFanPct');
  if (hasCurve === hasFixed) return null;
  if (hasCurve && supportedModes.includes('curve')) return 'curve';
  if (hasFixed && supportedModes.includes('fixed')) return 'fixed';
  return null;
}

/** Produce fan keys only after the user explicitly edits the fan draft. */
export function profileFanSettingsFromDraft(draft: {
  touched: boolean;
  mode: string | null;
  curve: Array<{ t: number; speedPct: number }>;
  fixedFanPct: number;
}): Record<string, unknown> | null {
  if (!draft.touched) return null;
  if (draft.mode === 'auto') return { fanMode: 'auto' };
  if (draft.mode === 'curve') return { fanMode: 'curve', fanCurve: draft.curve.map((point) => ({ ...point })) };
  if (draft.mode === 'fixed') return { fanMode: 'fixed', fixedFanPct: draft.fixedFanPct };
  return {};
}

export function profileEditFanCurveText(settings: Record<string, unknown>): string {
  if (!Object.hasOwn(settings, 'fanCurve')) return '';
  return JSON.stringify(settings.fanCurve, null, 2) ?? '';
}

/** Return a wrap target for the profile editor's modal Tab trap, if needed. */
export function profileEditorTabbables(dialog: HTMLElement): HTMLElement[] {
  const candidates = [...dialog.querySelectorAll<HTMLElement>(
    'a[href], area[href], button, input, select, textarea, iframe, object, embed, audio[controls], video[controls], summary, [tabindex], [contenteditable]:not([contenteditable="false"])',
  )].filter((element) => element.tabIndex >= 0 && !element.matches(':disabled')
    && !element.closest('[hidden], [inert]') && element.getClientRects().length > 0
    && element.ownerDocument.defaultView?.getComputedStyle(element).visibility === 'visible');
  // Positive tabindex precedes zero tabindex in the browser's sequential order.
  return candidates.map((element, index) => ({ element, index }))
    .sort((a, b) => (a.element.tabIndex || Infinity) - (b.element.tabIndex || Infinity) || a.index - b.index)
    .map(({ element }) => element);
}

export function profileEditorTabWrapTargetIndex(
  focusableCount: number,
  activeIndex: number | null,
  shiftKey: boolean,
): number | null {
  if (!Number.isInteger(focusableCount) || focusableCount <= 0) return null;
  const lastIndex = focusableCount - 1;
  if (shiftKey && (activeIndex === null || activeIndex === 0)) return lastIndex;
  if (!shiftKey && (activeIndex === null || activeIndex === lastIndex)) return 0;
  return null;
}

export function profileEditorShouldCloseOnEscape(saving: boolean): boolean {
  return !saving;
}

type EditableKey = typeof PROFILE_EDIT_SETTING_KEYS[number];
type EditableSettings = Settings & Record<string, unknown>;

const CAPABILITY_CONTROL_KEYS: Readonly<Record<string, string>> = {
  powerLimitW: 'powerLimit',
  gpuVoltOffsetV: 'gpuVoltOffset',
  gpuFreqOffsetMhz: 'gpuFreqOffset',
  tempLimitC: 'tempLimit',
  vramFreqOffsetGts: 'vramFreqOffset',
  vramVoltOffsetV: 'vramVoltOffset',
};

function sameValue(left: unknown, right: unknown): boolean {
  if (Object.is(left, right)) return true;
  if (Array.isArray(left) || Array.isArray(right)) {
    return Array.isArray(left) && Array.isArray(right)
      && left.length === right.length
      && left.every((value, index) => sameValue(value, right[index]));
  }
  if (typeof left !== 'object' || left === null || typeof right !== 'object' || right === null) return false;
  const leftKeys = Object.keys(left as Record<string, unknown>).sort();
  const rightKeys = Object.keys(right as Record<string, unknown>).sort();
  return leftKeys.length === rightKeys.length
    && leftKeys.every((key, index) => key === rightKeys[index]
      && sameValue((left as Record<string, unknown>)[key], (right as Record<string, unknown>)[key]));
}

function isUnchanged(key: EditableKey, candidate: EditableSettings, original: EditableSettings): boolean {
  return Object.hasOwn(candidate, key) && Object.hasOwn(original, key)
    && sameValue(candidate[key], original[key]);
}

function hasCapabilityControl(key: string, caps: Capabilities): boolean {
  return caps.controls?.[key] === true
    || caps.controls?.[CAPABILITY_CONTROL_KEYS[key] ?? key] === true;
}

export function profileEditControlSupported(key: string, caps: Capabilities): boolean {
  const fanModes = effectiveFanModes(caps.fan);
  if (key === 'fanMode') return caps.fan?.canControl === true;
  if (key === 'fanCurve') return caps.fan?.canControl === true && fanModes.includes('curve');
  if (key === 'fixedFanPct') return caps.fan?.canControl === true && fanModes.includes('fixed');
  if (key === 'gpuLock') return hasCapabilityControl(key, caps) && !!caps.lockRange;
  if (key === 'vfCurveProfileStock') {
    return hasCapabilityControl('vfCurve', caps) && !!caps.vfCurveRange && isBattlemageGpuName(caps.deviceName);
  }
  if (key === 'vfCurve' || key === 'vfCurveResetToDefault'
    || key === 'vfCurveBaseline' || key === 'vfCurveStockReference') {
    return hasCapabilityControl('vfCurve', caps) && !!caps.vfCurveRange;
  }
  if (['powerLimitW', 'gpuVoltOffsetV', 'gpuFreqOffsetMhz', 'tempLimitC', 'vramFreqOffsetGts', 'vramVoltOffsetV'].includes(key)) {
    const range = caps.ranges?.[key];
    return hasCapabilityControl(key, caps) && !!range
      && Number.isFinite(range.min) && Number.isFinite(range.max)
      && Number.isFinite(range.step) && range.step > 0;
  }
  return hasCapabilityControl(key, caps);
}

function validRangeValue(value: unknown, range: Capabilities['ranges'][string] | undefined): boolean {
  if (typeof value !== 'number' || !Number.isFinite(value) || !range
    || !Number.isFinite(range.min) || !Number.isFinite(range.max)
    || !Number.isFinite(range.step) || range.step <= 0
    || value < range.min || value > range.max) return false;
  const position = (value - range.min) / range.step;
  return Math.abs(position - Math.round(position)) <= 1e-6;
}

function validLock(value: unknown, caps: Capabilities): boolean {
  if (typeof value !== 'object' || value === null) return false;
  const lock = value as { voltageV?: unknown; freqMhz?: unknown };
  if (typeof lock.voltageV !== 'number' || !Number.isFinite(lock.voltageV)
    || typeof lock.freqMhz !== 'number' || !Number.isFinite(lock.freqMhz)) return false;
  if (lock.voltageV === 0 && lock.freqMhz === 0) return true;
  const range = caps.lockRange;
  return !!range
    && Number.isFinite(range.voltMin) && Number.isFinite(range.voltMax)
    && Number.isFinite(range.freqMin) && Number.isFinite(range.freqMax)
    && (lock.voltageV === 0 || validRangeValue(lock.voltageV, { min: range.voltMin, max: range.voltMax, step: 0.001, default: 0, units: 'V' }))
    && (lock.freqMhz === 0 || validRangeValue(lock.freqMhz, { min: range.freqMin, max: range.freqMax, step: 1, default: 0, units: 'MHz' }));
}

function validCurve(points: unknown, caps: Capabilities): boolean {
  const range = caps.vfCurveRange;
  if (!range || !isValidNativeVfCurve(points as Array<{ voltageV: number; freqMhz: number }> | null, range)) return false;
  return prepareVfCurveForDriver(points as Array<{ voltageV: number; freqMhz: number }>, range) !== null;
}

function validFanCurve(points: unknown, caps: Capabilities): boolean {
  if (!Array.isArray(points) || points.length < 2
    || points.length > Math.min(MAX_CURVE_POINTS, Math.floor(caps.fan?.maxCurvePoints || MAX_CURVE_POINTS))) return false;
  return points.every((point, index) => {
    if (!point || typeof point !== 'object') return false;
    const item = point as { t?: unknown; speedPct?: unknown };
    return typeof item.t === 'number' && Number.isFinite(item.t) && item.t >= 20 && item.t <= 100
      && typeof item.speedPct === 'number' && Number.isFinite(item.speedPct)
      && item.speedPct >= 0 && item.speedPct <= 100
      && (index === 0 || item.t > (points[index - 1] as { t: number }).t);
  });
}

/**
 * Fan controls are applied in order: table, fixed speed, then mode. Reject
 * payloads that carry controls for a different mode, otherwise a saved editor
 * edit can rewrite an inactive custom table before switching to Auto/fixed.
 */
function fanTupleError(candidate: EditableSettings): string | null {
  const hasCurve = Object.hasOwn(candidate, 'fanCurve');
  const hasFixedSpeed = Object.hasOwn(candidate, 'fixedFanPct');
  switch (candidate.fanMode) {
    case 'auto':
      return hasCurve || hasFixedSpeed
        ? 'Auto fan mode cannot include a custom fan curve/table or fixed fan speed.'
        : null;
    case 'curve':
      if (!hasCurve) return 'Curve fan mode requires a custom fan curve/table.';
      return hasFixedSpeed ? 'Curve fan mode cannot include a fixed fan speed.' : null;
    case 'fixed':
      if (!hasFixedSpeed) return 'Fixed fan mode requires a fixed fan speed.';
      return hasCurve ? 'Fixed fan mode cannot include a custom fan curve/table.' : null;
    default:
      // With no explicit mode, the apply path infers curve/fixed from the
      // payload. Supplying both leaves the final mode ambiguous.
      return candidate.fanMode === undefined && hasCurve && hasFixedSpeed
        ? 'A fan curve/table and fixed fan speed cannot be combined without a matching mode.'
        : null;
  }
}

function unchangedGroup(keys: EditableKey[], candidate: EditableSettings, original: EditableSettings): boolean {
  return keys.every((key) => {
    if (!Object.hasOwn(candidate, key) && !Object.hasOwn(original, key)) return true;
    return isUnchanged(key, candidate, original);
  });
}

export type ProfileEditValidation =
  | { ok: true }
  | { ok: false; error: string };

/** Stable, explicit refusal message used by saved-profile cards and tests. */
export function profileEditUnavailableReason(
  profile: Pick<Profile, 'deviceKey' | 'deviceName'>,
  selectedDeviceKey: string | null,
  selectedDeviceId: number | null,
  uniqueSelectedDevice: DeviceInfo | null,
): string | null {
  if (typeof profile.deviceKey !== 'string' || profile.deviceKey.length === 0) {
    return 'This legacy profile has no saved GPU owner and cannot be edited safely.';
  }
  if (!selectedDeviceKey || profile.deviceKey !== selectedDeviceKey) {
    return `Switch to ${profile.deviceName || 'the profile owner GPU'} to edit this profile.`;
  }
  if (!uniqueSelectedDevice || uniqueSelectedDevice.identityAmbiguous === true
    || uniqueSelectedDevice.synthetic === true || uniqueSelectedDevice.backendKind === 'os'
    || uniqueSelectedDevice.id !== selectedDeviceId
    || uniqueSelectedDevice.deviceKey !== profile.deviceKey) {
    return 'The owning physical GPU is not uniquely selected; refresh the GPU list before editing.';
  }
  return null;
}

/**
 * Validate only against the already-loaded caps. An unchanged, unsupported
 * legacy value is allowed through unchanged so it is retained rather than
 * silently discarded; changing or adding it is refused.
 */
export function validateProfileEditSettings(
  candidateValue: unknown,
  caps: Capabilities,
  originalValue: unknown = {},
): ProfileEditValidation {
  if (!candidateValue || typeof candidateValue !== 'object' || Array.isArray(candidateValue)
    || !originalValue || typeof originalValue !== 'object' || Array.isArray(originalValue)) {
    return { ok: false, error: 'Profile tuning settings must be an object.' };
  }
  const candidate = candidateValue as EditableSettings;
  const original = originalValue as EditableSettings;
  const fanModes = effectiveFanModes(caps.fan);
  const validationCandidate = { ...candidate } as Record<string, unknown>;
  for (const key of ['vfCurve', 'vfCurveResetToDefault', 'vfCurveProfileStock', 'vfCurveBaseline', 'vfCurveStockReference'] as const) {
    if (isUnchanged(key, candidate, original)) delete validationCandidate[key];
  }
  if (!validateSettingsPayload(validationCandidate)) {
    return { ok: false, error: 'Enter valid finite values and well-formed curve data.' };
  }

  for (const key of PROFILE_EDIT_SETTING_KEYS) {
    if (!Object.hasOwn(candidate, key)) continue;
    const unchanged = isUnchanged(key, candidate, original);
    if (unchanged && ['vfCurve', 'vfCurveResetToDefault', 'vfCurveProfileStock', 'vfCurveBaseline', 'vfCurveStockReference'].includes(key)) continue;
    if (unchanged && !profileEditControlSupported(key, caps)) continue;
    // An older profile can contain a fan mode that the current driver no
    // longer exposes. Its disabled option stays preserved until explicitly
    // replaced with one of the currently supported modes.
    if (unchanged && key === 'fanMode'
      && typeof candidate.fanMode === 'string' && !fanModes.includes(candidate.fanMode)) continue;
    if (!profileEditControlSupported(key, caps)) return { ok: false, error: `${key} is not supported by the currently selected GPU.` };
    if (key === 'fixedFanPct') {
      if (!fanModes.includes('fixed') || !validRangeValue(candidate[key], { min: 0, max: 100, step: 1, default: 0, units: '%' })) {
        return { ok: false, error: 'Fixed fan speed must be an integer from 0 to 100% on a GPU with fixed-fan support.' };
      }
    } else if (['powerLimitW', 'gpuVoltOffsetV', 'gpuFreqOffsetMhz', 'tempLimitC', 'vramFreqOffsetGts', 'vramVoltOffsetV'].includes(key)) {
      if (!unchanged && !validRangeValue(candidate[key], cardSliderRange(caps, key) ?? caps.ranges[key])) {
        return { ok: false, error: `${key} must be within the selected GPU's supported range and step.` };
      }
    } else if (key === 'gpuLock') {
      if (!unchanged && !validLock(candidate[key], caps)) return { ok: false, error: 'GPU lock values must fit the selected GPU lock range and step.' };
    } else if (key === 'fanMode') {
      if (typeof candidate[key] !== 'string' || !fanModes.includes(candidate[key])) {
        return { ok: false, error: 'This fan mode is not supported by the selected GPU.' };
      }
    } else if (key === 'fanCurve') {
      if (!validFanCurve(candidate[key], caps)) {
        return { ok: false, error: `Fan curves need 2 to ${Math.min(MAX_CURVE_POINTS, Math.floor(caps.fan.maxCurvePoints || MAX_CURVE_POINTS))} points with increasing temperatures and speeds from 0 to 100%.` };
      }
    } else if (key === 'vfCurve' || key === 'vfCurveBaseline' || key === 'vfCurveStockReference') {
      if (!validCurve(candidate[key], caps)) return { ok: false, error: 'VF points must fit the selected GPU curve range and point grid.' };
    } else if (key === 'vfCurveResetToDefault' || key === 'vfCurveProfileStock') {
      if (candidate[key] !== true) return { ok: false, error: `${key} must be enabled explicitly.` };
    }
  }

  const fanError = fanTupleError(candidate);
  const fanKeys: EditableKey[] = ['fanMode', 'fanCurve', 'fixedFanPct'];
  if (fanError && !unchangedGroup(fanKeys, candidate, original)) {
    return { ok: false, error: fanError };
  }

  const lock = candidate.gpuLock;
  const lockActive = !!lock && (lock.voltageV !== 0 || lock.freqMhz !== 0);
  const coreOffsetsNonzero = (candidate.gpuVoltOffsetV ?? 0) !== 0 || (candidate.gpuFreqOffsetMhz ?? 0) !== 0;
  const lockKeys: EditableKey[] = ['gpuLock', 'gpuVoltOffsetV', 'gpuFreqOffsetMhz'];
  if (lockActive && coreOffsetsNonzero && !unchangedGroup(lockKeys, candidate, original)) {
    return { ok: false, error: 'A non-zero GPU lock cannot be combined with non-zero core voltage or frequency offsets. Clear the offsets or unlock first.' };
  }

  const profileStockKeys: EditableKey[] = ['vfCurveProfileStock', 'gpuVoltOffsetV', 'gpuFreqOffsetMhz'];
  if (candidate.vfCurveProfileStock === true
    && ((candidate.gpuVoltOffsetV ?? 0) !== 0 || (candidate.gpuFreqOffsetMhz ?? 0) !== 0)
    && !unchangedGroup(profileStockKeys, candidate, original)) {
    return { ok: false, error: 'The stock VF-curve intent cannot be combined with non-zero core offsets.' };
  }

  return { ok: true };
}

/**
 * Merge the editor's complete known-control snapshot into the stored settings.
 * Known controls absent from `edited` are explicitly unset. Unknown/future
 * settings and all hidden VF data remain unchanged.
 */
export function mergeEditedProfileSettings(previous: Settings, edited: Settings): Settings {
  const next: Record<string, unknown> = { ...(previous as Record<string, unknown>) };
  const vfKeys = ['vfCurve', 'vfCurveResetToDefault', 'vfCurveProfileStock', 'vfCurveBaseline', 'vfCurveStockReference'];
  for (const key of PROFILE_EDIT_SETTING_KEYS) if (!vfKeys.includes(key)) delete next[key];
  for (const [key, value] of Object.entries(edited)) if (!vfKeys.includes(key)) next[key] = value;
  return next as Settings;
}
