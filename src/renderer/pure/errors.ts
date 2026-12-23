// Arc Power - OcErrorCode -> user-facing message mapping (pure, DOM-free).
// Each code gets a clear, actionable message for a per-control toast.

import type { OcErrorCode } from '../types.ts';
import { LOCKED_MODE_GUIDANCE, POLICY_NOTE_TITLE } from '../../shared/apply-copy.js';
import { heldLock, resetStockVerdict } from '../../shared/reset-verdict.js';

// Re-exported so existing renderer importers keep one M22 source of truth.
export { LOCKED_MODE_GUIDANCE };

/** Only retry a waiver refusal when no control reports an uncertain write. */
export function shouldRetryWaiverApply(result: import('../types.ts').ApplyResult, retryCount: number): boolean {
  const controls = Object.values(result.perControl);
  return !result.ok && retryCount === 0 && result.stateMayHaveChanged !== true
    && !controls.some((control) => control?.stateMayHaveChanged === true)
    && controls.some((control) => control?.errorCode === 'waiver-not-set');
}

export const CONTROL_LABELS: Record<string, string> = {
  powerLimitW: 'Power limit',
  gpuVoltOffsetV: 'Voltage offset',
  // M4-B: the card is named 'Core clock' in BOTH Offset and Clock
  // toggle modes - the mode is the input presentation, not the name.
  gpuFreqOffsetMhz: 'Core clock',
  tempLimitC: 'Temperature limit',
  vramFreqOffsetGts: 'VRAM clock',
  vramVoltOffsetV: 'VRAM voltage offset',
  gpuLock: 'GPU lock',
  vfCurve: 'Custom VF curve',
  fanMode: 'Fan mode',
  fanCurve: 'Fan curve',
  fixedFanPct: 'Fixed fan speed',
  // M8 (the Graphics tab): the 3D-feature controls (the dedicated graphics
  // apply path's per-control toasts).
  frameGenOverride: 'XeSS FG override',
  flipMode: 'Frame sync',
  frameLimit: 'FPS limit',
  lowLatency: 'Low latency',
  scalingMode: 'Scaling mode',
  scalingMethod: 'Scaling method',
  globalVrrMode: 'Variable refresh-rate mode',
  vrrMode: 'Variable refresh-rate mode',
};

const ERROR_MESSAGES: Record<OcErrorCode, string> = {
  'waiver-not-set': 'The warranty waiver is not accepted for this GPU. Accept the waiver and apply again.',
  'out-of-range': 'The value is outside the range supported by this GPU - the slider clamps to the supported range.',
  // M22: the sentence lives in src/shared/apply-copy.js so the tray and the
  // boot path say the same thing as the renderer.
  'locked-mode': LOCKED_MODE_GUIDANCE,
  'reset-required': 'This GPU requires a reset before the value can be applied. Reset the device and apply again.',
  unsupported: 'This control is not supported on this GPU.',
  'unavailable-symbol': 'The IGCL runtime on this driver is missing the API for this control - update the Intel graphics driver.',
  'invalid-argument': 'The driver rejected the value as invalid - update the Intel graphics driver and try again.',
  'permission-denied': 'The driver denied this global setting. Update the Intel graphics driver or apply it from Intel Graphics Software; no value was changed.',
  'driver-adjustment-out-of-range': 'The driver changed the VF curve beyond the supported normalization range. The editor shows the live curve, but the apply was not accepted.',
  'driver-noop': 'IGCL returned success, but the live VF curve stayed unchanged during verification, so the apply was not accepted.',
  'io-failed': 'The GPU driver did not accept the value (read-back mismatch).',
  'driver-adjusted': 'The GPU driver returned a VF curve beyond one reported driver step. The apply was not accepted, and the requested draft remains available for editing.',
  'readback-unverified': 'The current LIVE VF curve could not be verified before the write, so no curve write was sent.',
  'readback-unstable': 'The LIVE VF curve could not be read consistently, so the write could not be verified. Wait for the driver to settle, then read the curve again before another apply.',
  'readback-upward': 'The driver returned a point above the requested curve, so the apply was not accepted. The previous LIVE curve was restored; re-apply within the supported curve.',
  'driver-invalid-readback': 'The driver returned an invalid LIVE VF curve.',
  'cleanup-pending': 'The previous state could not be fully verified after the apply. Refresh, then re-check this setting before applying again.',
  'dependency-failed': 'This control was skipped because a required tuning change did not verify.',
};

/**
 * Map an OcErrorCode to a user-facing message. When a control name is
 * provided the message is prefixed with the control label (used by the
 * per-control toasts).
 */
export function errorMessage(errorCode: OcErrorCode | undefined, control?: string): string {
  if (!errorCode) return '';
  const base = ERROR_MESSAGES[errorCode] ?? 'The apply failed.';
  return control ? `${CONTROL_LABELS[control] ?? control}: ${base}` : base;
}

/** The proof threshold for "the offset is at 0 V" (one product mV step). */
const VOLTAGE_RESTORED_EPSILON_V = 0.0005;

/** The requested voltage offset in whole mV - the app's mV precision. */
function requestedOffsetMv(per: import('../types.ts').PerControlResult | null | undefined): number | null {
  const value = per?.sysmanContext?.requestedOffsetV;
  if (typeof value !== 'number' || !Number.isFinite(value)) return null;
  const mv = Math.round(value * 1000);
  return mv === 0 ? null : mv;
}

/**
 * The honest voltage-offset failure sentence. The strength is chosen by
 * PROOF, never by the existence of a Sysman writer:
 * - strong: a post-rollback read proved the offset clear, or the pre-write
 *   Sysman baseline proved the offset was ALREADY 0 and no rollback was
 *   attempted - the live state IS 0 mV;
 * - weak: a writer ran (`stateMayHaveChanged`) but nothing proved the
 *   offset clear - it MAY now be 0 mV.
 * `igclOffsetCleared` is NOT proof on its own: it only records that the IGCL
 * writer cleared its own offset before the Sysman writer ran, so a failing
 * Sysman write (a verify mismatch in particular) leaves the old offset in
 * place with that flag still set.
 * Null when the voltage evidence supports neither sentence, so gate/waiver
 * refusals and non-voltage controls keep their existing message untouched.
 */
export function voltageNotRestoredText(per: import('../types.ts').PerControlResult | null | undefined): string | null {
  if (!per || per.ok === true) return null;
  const requestedMv = requestedOffsetMv(per);
  if (requestedMv === null) return null;
  const readBackOffsetV = per.rollback?.readBack?.offsetV;
  const rollbackProvenClear = per.rollback?.ok === true
    && typeof readBackOffsetV === 'number' && Number.isFinite(readBackOffsetV)
    && Math.abs(readBackOffsetV) <= VOLTAGE_RESTORED_EPSILON_V;
  const baselineOffsetNative = per.sysmanContext?.baselineOffsetNative;
  const baselineScale = per.sysmanContext?.scale;
  const baselineProvenClear = typeof baselineScale === 'number' && Number.isFinite(baselineScale)
    && typeof baselineOffsetNative === 'number' && Number.isFinite(baselineOffsetNative)
    && Math.abs(baselineOffsetNative) <= VOLTAGE_RESTORED_EPSILON_V;
  const strong = rollbackProvenClear
    || (per.igclOffsetCleared === true && per.rollback?.attempted !== true && baselineProvenClear);
  if (strong) {
    return `Voltage offset is currently 0 mV (stock); the profile's ${requestedMv} mV was not restored. `
      + 'The driver did not accept the write. Refresh, then apply again.';
  }
  if (per.stateMayHaveChanged === true) {
    return `The voltage offset may now be 0 mV instead of the profile's ${requestedMv} mV. Refresh before another apply.`;
  }
  return null;
}

/**
 * M17d (Run C, item 0b): the per-control apply-failure text - the toast
 * surface's ONE preference point. The app-side GATE refusals (ocModeRefusal
 * -> refusalPerControl in main) carry their OWN actionable message (the
 * mode/ceiling text - 'This value is above the maximum the GPU can accept.
 * Nothing was changed.' / the stock-mode text): that message ALWAYS wins.
 * The errorCode mapping (errors.ts ERROR_MESSAGES - e.g. the 'out-of-range'
 * 'slider clamps' text) is the FALLBACK for the DRIVER-shaped refusals (a
 * real driver out-of-range carries errorCode only, no message - the honest
 * mapped text answers). A refusal changes nothing - the 'clamps' lie must
 * never surface for a gate refusal; a driver out-of-range without a message
 * keeps the mapping.
 * @param {import('../types.ts').PerControlResult | null | undefined} per
 * @param {string} [control] the control label key (CONTROL_LABELS)
 * @returns {string}
 */
export function applyFailureText(per: import('../types.ts').PerControlResult | null | undefined, control?: string): string {
  if (control === 'gpuVoltOffsetV') {
    const notRestored = voltageNotRestoredText(per);
    if (notRestored) return notRestored;
  }
  if (typeof per?.message === 'string' && per.message.length > 0) return per.message;
  return errorMessage(per?.errorCode, control);
}

/**
 * The message for a write the driver accepted but could not verify.
 *
 * finalize() rewrites an unverified thermal result's message to the generic
 * "the driver refused the change" line, which is both wrong (nothing was
 * refused) and unactionable. Prefer a composed diagnostic when one survived;
 * otherwise state the one useful action: refresh once the driver settles.
 */
export function unverifiedApplyText(per: import('../types.ts').PerControlResult | null | undefined): string {
  const message = typeof per?.message === 'string' ? per.message.trim() : '';
  if (message && !/^The GPU driver refused the change/.test(message)) return message;
  return 'The driver accepted the change, but its read-back could not confirm it. '
    + 'The value may or may not be applied; refresh after the driver settles, then re-check this setting.';
}

export interface ResetFailureEvidence {
  /** The reset rejection (Error, string or anything thrown). */
  error?: unknown;
  /** The device state read BEFORE the reset (a held lock shows here). */
  beforeState?: unknown;
  /** The device state read AFTER the reset, when one was returned. */
  afterState?: unknown;
  caps?: {
    ranges?: Record<string, { default?: number | null }>;
    controls?: Record<string, boolean | undefined>;
  } | null;
}

/**
 * True when a device state carries a HELD GPU lock (a non-zero voltage/freq
 * pair - {0,0} is the driver's unlocked/dynamic reading). The predicate
 * lives in src/shared/reset-verdict.js; this historical export is the same
 * function so the renderer, boot reset and verdict cannot drift.
 */
export { heldLock as heldGpuLock };

/** The reason text of a rejection, verbatim; '' when nothing was thrown. */
function resetErrorText(error: unknown): string {
  if (error === null || error === undefined || error === '') return '';
  if (error instanceof Error) return error.message;
  if (typeof error === 'string') return error;
  return String(error);
}

/**
 * The failure body for a profile load whose reset-to-stock did not verify.
 * The rejection reason is kept VERBATIM, then the shared verdict's failures
 * verbatim, then POLICY NOTES (`Policy note: ...` - the app's device row
 * disagreeing with the driver's own default is not a failure), and the M22
 * lock guidance only when a lock is held (state or reason; never twice).
 * The fixed sentence is only the last resort - it never replaces a reason.
 */
export function resetFailureText({ error, beforeState, afterState, caps }: ResetFailureEvidence): string {
  const reason = resetErrorText(error);
  const verdict = afterState ? resetStockVerdict(afterState, caps) : null;
  const lockHeld = heldLock(beforeState, caps) || verdict?.lockHeld === true || /gpuLock/i.test(reason);
  const parts: string[] = [];
  if (reason) parts.push(reason);
  if (verdict && verdict.failures.length > 0) parts.push(verdict.failures.join('; '));
  for (const note of verdict?.policyNotes ?? []) parts.push(`${POLICY_NOTE_TITLE}: ${note}`);
  if (lockHeld && !reason.includes(LOCKED_MODE_GUIDANCE)) parts.push(LOCKED_MODE_GUIDANCE);
  if (parts.length === 0) {
    return 'The reset to stock could not be verified; no profile settings were written.';
  }
  return parts.join(' ');
}

/** Prefer a possibly changed voltage state over a simultaneous clock refusal. */
export function offsetResetFailureText(
  frequency: import('../types.ts').PerControlResult | undefined,
  voltage: import('../types.ts').PerControlResult | undefined,
): string {
  const voltageUncertain = voltage?.ok === false && voltage.stateMayHaveChanged === true;
  const failing = voltageUncertain ? voltage : frequency?.ok === false ? frequency : voltage?.ok === false
    ? voltage : { ok: false, errorCode: 'locked-mode' as const };
  const control = voltageUncertain || failing === voltage ? 'gpuVoltOffsetV' : 'gpuFreqOffsetMhz';
  const message = applyFailureText(failing, control);
  return failing.stateMayHaveChanged === true && !/state may have changed.*refresh/i.test(message)
    ? `${message} Driver state may have changed; refresh before another apply.` : message;
}
