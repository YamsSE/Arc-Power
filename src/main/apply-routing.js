// Arc Power - M2C-C per-control runtime routing (the shared apply core).
//
// One apply can need BOTH runtimes: values within the DriverStore range
// (PL <= 252 W, TL <= 90 C) go through the DriverStore runtime (the regular
// IOCBackend); PL > 252 / TL > 90 go through the bundled 2023 IGCL runtime
// (old-igcl.js), which the DriverStore runtime clamps client-side. Mixed
// applies split per control.
//
// The momentary-lie lesson applies to BOTH paths: a write that returns
// SUCCESS but whose read-back mismatches may be a non-persisting write
// (non-elevated) or just a lagging read-back (elevated). Every mismatch is
// re-read ONCE after ~400 ms; a match on the delayed read is a real
// persisted write, anything else is an honest per-control failure.
//
// Electron-free - shared by the UI apply path, the tray/boot applies and
// the elevated apply-worker.

import { validateSettingsPayload } from '../renderer/pure/settings.ts';
import { isAlchemistGpuName, isBattlemageGpuName } from '../renderer/pure/hardware-icons.ts';
import { isValidNativeVfCurve } from '../renderer/pure/vf-curve.ts';
import { hasScalarCoreOffsets, repairLegacyScalarProfile } from '../renderer/pure/profile-core-surface.ts';
import { applyOnce } from './apply-once.js';
import { clampAndSnap, nearlyEqual } from './backend/units.js';
import { DRIVER_TEMP_LIMIT_MAX_C, EXTENDED_PL_MAX_W, EXTENDED_TL_MAX_C } from './old-igcl.js';
// M17c: the per-device limits table (the listed rows + the default row).
// The renderer TS imports fine under the packaged Electron (Node 22.21
// type stripping); the pure module carries no runtime TS-only features.
import { A380_PCI_DEVICE_ID, deviceLimitsOf } from '../renderer/pure/device-limits.ts';

export const STD_PL_MAX_W = 252;
export const STD_TL_MAX_C = 90;
// Native Sysman voltage-offset support owns the negative Alchemist path and
// the explicit zero clear. Keep the product's maximum request at -200 mV;
// Battlemage percent units remain on IGCL.
export const ALCHEMIST_NEGATIVE_VOLT_OFFSET_MIN_V = -0.200;
// The A380 guarded V1 power exception policy ceiling (the native
// A380_V1_POWER_POLICY_MAX_W = 75.0 in src-tauri/src/backend/apply_gates.rs).
// The A380 device-limit row carries 66 W stock / 225 W Advanced, but the
// guarded V1 exception owns this 75 W Advanced ceiling; the DEV JS gate mirrors
// it through the raw witness grid instead of inheriting the 225 W row.
export const A380_V1_POWER_POLICY_MAX_W = 75;

const A380_DEVICE_ID_4 = A380_PCI_DEVICE_ID.slice(-4);

/** Normalize a PCI device id to the same last-4-hex-digit form the native
 *  is_a380_pci helper uses. Empty for anything that is not 1-8 hex digits. */
function normalizePciDeviceId(pciDeviceId) {
  if (typeof pciDeviceId !== 'string') return '';
  const text = pciDeviceId.trim().toLowerCase().replace(/^0x/, '');
  if (!/^[0-9a-f]{1,8}$/.test(text)) return '';
  return text.slice(-4).padStart(4, '0');
}

function isA380LimitsKey(limitsKey) {
  return normalizePciDeviceId(limitsKey?.pciDeviceId) === A380_DEVICE_ID_4;
}

/**
 * Native parity for apply_gates::a380_v1_power_ceiling: the largest point on
 * the raw DriverStore min/step grid that does not exceed the 75 W A380 V1
 * policy ceiling. The raw V2 maximum is validated as part of the witness but
 * deliberately does not cap the result.
 * @param {{ units?: string, min?: unknown, max?: unknown, step?: unknown }|null|undefined} range
 * @returns {number|null}
 */
function a380V1PowerCeiling(range) {
  if (!range || range.units !== 'W') return null;
  const { min, max, step } = range;
  if (typeof min !== 'number' || !Number.isFinite(min)
    || typeof max !== 'number' || !Number.isFinite(max)
    || typeof step !== 'number' || !Number.isFinite(step)
    || min < 0 || max <= min || step <= 0) return null;
  if (min > A380_V1_POWER_POLICY_MAX_W) return null;
  const intervals = Math.floor((A380_V1_POWER_POLICY_MAX_W - min) / step);
  if (!Number.isFinite(intervals) || intervals < 0) return null;
  let ceiling = min + intervals * step;
  if (ceiling > A380_V1_POWER_POLICY_MAX_W) ceiling -= step;
  return Number.isFinite(ceiling) && ceiling >= min && ceiling <= A380_V1_POWER_POLICY_MAX_W
    ? ceiling
    : null;
}

/** The A380 Advanced power ceiling from the first valid finalized/witness
 *  range grid, or the named 75 W policy ceiling when none is available. */
function a380AdvancedPowerCeiling(...ranges) {
  for (const range of ranges) {
    const ceiling = a380V1PowerCeiling(range);
    if (ceiling !== null) return ceiling;
  }
  return A380_V1_POWER_POLICY_MAX_W;
}

export function applyStateMayHaveChanged(result) {
  return result?.stateMayHaveChanged === true
    || Object.values(result?.perControl ?? {}).some((per) => per?.stateMayHaveChanged === true);
}

function isNegativeAlchemistVoltage(settings, ranges) {
  return (ranges?.gpuVoltOffsetV?.units === 'V' || ranges?.gpuVoltOffsetV?.units === undefined)
    && typeof settings?.gpuVoltOffsetV === 'number'
    && Number.isFinite(settings.gpuVoltOffsetV)
    && settings.gpuVoltOffsetV < 0;
}

function isNonNegativeAlchemistVoltage(settings, ranges) {
  return ranges?.gpuVoltOffsetV?.units === 'V'
    && typeof settings?.gpuVoltOffsetV === 'number'
    && Number.isFinite(settings.gpuVoltOffsetV)
    && settings.gpuVoltOffsetV >= 0;
}

function isZeroAlchemistVoltage(settings, ranges) {
  return ranges?.gpuVoltOffsetV?.units === 'V'
    && typeof settings?.gpuVoltOffsetV === 'number'
    && Number.isFinite(settings.gpuVoltOffsetV)
    && settings.gpuVoltOffsetV === 0;
}

async function readSysmanVoltageOffset(sysmanPowerLimits, deviceId, physicalTarget) {
  if (!sysmanPowerLimits) return { ok: false, errorCode: 'unsupported', message: 'the sysman voltage offset setter is unavailable' };
  try {
    const result = typeof sysmanPowerLimits.readVoltageOffsetResult === 'function'
      ? await sysmanPowerLimits.readVoltageOffsetResult(deviceId, physicalTarget)
      : typeof sysmanPowerLimits.readVoltageOffset === 'function'
        ? await sysmanPowerLimits.readVoltageOffset(deviceId, physicalTarget)
        : null;
    if (result?.ok === false) return result;
    if (result && Number.isFinite(result.offsetV)) return { ok: true, ...result };
    return { ok: false, errorCode: 'unavailable', message: 'the sysman voltage offset read returned no result (the consumer is unavailable)' };
  } catch (err) {
    return { ok: false, errorCode: 'unavailable', message: err instanceof Error ? err.message : String(err) };
  }
}

async function setSysmanVoltageOffset(sysmanPowerLimits, offsetV, deviceId, physicalTarget, waiverAccepted = false) {
  if (!sysmanPowerLimits || typeof sysmanPowerLimits.setVoltageOffset !== 'function') {
    return { ok: false, errorCode: 'unsupported', message: 'the sysman voltage offset setter is unavailable' };
  }
  try {
    return await sysmanPowerLimits.setVoltageOffset({ offsetV, ...(waiverAccepted === true ? { waiverAccepted: true } : {}) }, deviceId, physicalTarget);
  } catch (err) {
    return { ok: false, errorCode: 'io-failed', message: err instanceof Error ? err.message : String(err) };
  }
}

function verifiedVoltageResult(result, wantedOffsetV) {
  return result?.ok === true && Number.isFinite(result.offsetV)
    && Math.abs(result.offsetV - wantedOffsetV) <= 0.0005;
}

async function ensureSysmanVoltageOffsetZero(sysmanPowerLimits, deviceId, physicalTarget, opts, { sleep, log }) {
  const prior = await readSysmanVoltageOffset(sysmanPowerLimits, deviceId, physicalTarget);
  if (prior.ok === true && Number.isFinite(prior.offsetV) && Math.abs(prior.offsetV) <= 0.0005) {
    return { ok: true };
  }
  if (typeof sysmanPowerLimits?.setVoltageOffset !== 'function') {
    return {
      ok: false,
      errorCode: prior.errorCode ?? 'unavailable',
      message: prior.message ?? 'Sysman voltage state is not verified at 0 V and its clear writer is unavailable',
    };
  }
  const result = await setSysmanVoltageOffsetWithRetry(
    sysmanPowerLimits,
    0,
    deviceId,
    physicalTarget,
    opts.waiverAccepted === true,
    { sleep, log },
  );
  return verifiedVoltageResult(result, 0)
    ? { ok: true }
    : {
      ok: false,
      errorCode: result?.errorCode ?? 'io-failed',
      message: result?.message ?? 'the Sysman voltage offset could not be cleared to 0 V',
      ...(result?.stateMayHaveChanged === true ? { stateMayHaveChanged: true } : {}),
    };
}

async function clearIgclVoltageOffset(backend, deviceId, opts, log) {
  let backendInvoked = false;
  try {
    // applyOnce can also throw before dispatch (for example from logging).
    // Once the backend is invoked, however, a rejection cannot prove that a
    // driver write did not happen, including through the inventory wrapper.
    const trackedBackend = {
      applySettings(...args) {
        backendInvoked = true;
        return backend.applySettings(...args);
      },
    };
    const out = await applyOnce({ backend: trackedBackend, deviceId, settings: { gpuVoltOffsetV: 0 }, opts, log });
    const result = out.result.perControl.gpuVoltOffsetV;
    const message = result?.message ?? 'the IGCL voltage offset could not be verified at 0 V';
    return result?.ok === true && result.readBackEqual === true
      ? { ok: true }
      : {
        ok: false,
        errorCode: result?.errorCode ?? 'io-failed',
        message: result?.stateMayHaveChanged === true && !/state may have changed.*refresh/i.test(message)
          ? `${message} Driver state may have changed; refresh before another apply.` : message,
        ...(result?.stateMayHaveChanged === true ? { stateMayHaveChanged: true } : {}),
      };
  } catch (err) {
    const message = err instanceof Error ? err.message : String(err);
    return {
      ok: false,
      errorCode: 'io-failed',
      message: backendInvoked ? `${message} Driver state may have changed; refresh before another apply.` : message,
      ...(backendInvoked ? { stateMayHaveChanged: true } : {}),
    };
  }
}

/**
 * M17c: resolve the DEVICE-SCOPED gate thresholds from the pure limits
 * table. A LISTED card's thresholds come from its LISTED row; an UNLISTED
 * card gets the DEFAULT row (252/90 stock, 315/115 advanced - today's pins
 * exactly). Null/garbage identity -> the default row. THE
 * M3-C-E PROHIBITION: the thresholds come from the PURE TABLE, never from
 * caps.ranges (a caps-keyed gate would silently clamp on the worker side).
 * M17d (round-1 S1): the thresholds consume the SAME STOCK/ADVANCED SPLIT
 * as the finalize consumers - `advanced` selects the ADVANCED shape (the
 * per-card KMD ceilings: A770 375/115, A750 270/115 - the A750 TL
 * probe-verified 2026-08-12; the round-3-N3 rule
 * FLIPS to "listed-row advanced ceiling = the app-verified KMD ceiling"),
 * the stock shape otherwise (the per-AIB maxes + the TL 90 caps). A
 * listed-card advanced apply of e.g. 250 W on the A750 now PASSES the
 * advanced gate (the 270 ceiling) instead of refusing at the stock 216.
 * The A380 ADVANCED power threshold is the native 75 W guarded V1 policy
 * ceiling (A380_V1_POWER_POLICY_MAX_W), derived from the finalized/witness
 * min/step grid when available - never the 225 W A380 device-limit row.
 * @param {unknown} limitsKey the device identity - the caps object (the
 *   pciDeviceId/aibVendor/aibModel fields) or null (the default row)
 * @param {boolean} advanced whether the ADVANCED (extended) ceiling applies
 * @returns {{ plMax: number, tlMax: number }}
 */
export function deviceGateThresholds(limitsKey, advanced, ranges = null) {
  const identity = limitsKey && typeof limitsKey === 'object'
    ? {
        pciDeviceId: limitsKey.pciDeviceId ?? null,
        aibVendor: limitsKey.aibVendor ?? null,
        aibModel: limitsKey.aibModel ?? null,
      }
    : null;
  const limits = deviceLimitsOf(identity, { advanced: advanced === true });
  if (!limits || !limits.listed) {
    return advanced
      ? { plMax: EXTENDED_PL_MAX_W, tlMax: EXTENDED_TL_MAX_C, listed: false }
      : { plMax: STD_PL_MAX_W, tlMax: STD_TL_MAX_C, listed: false };
  }
  const livePowerMax = ranges?.powerLimitW?.units === 'W'
    && typeof ranges.powerLimitW.max === 'number'
    && Number.isFinite(ranges.powerLimitW.max)
    ? ranges.powerLimitW.max
    : null;
  const tlMax = typeof limits.tempLimitC?.max === 'number' ? limits.tempLimitC.max
    : (advanced ? EXTENDED_TL_MAX_C : STD_TL_MAX_C);
  if (advanced === true && isA380LimitsKey(limitsKey)) {
    return {
      plMax: a380AdvancedPowerCeiling(limitsKey?.driverRanges?.powerLimitW, ranges?.powerLimitW),
      tlMax,
      listed: true,
    };
  }
  return {
    plMax: typeof limits.powerLimitW?.max === 'number' ? limits.powerLimitW.max
      : (livePowerMax ?? (advanced ? EXTENDED_PL_MAX_W : STD_PL_MAX_W)),
    tlMax,
    listed: true,
  };
}

// ---------------------------------------------------------------------------
// M3-C-E - the OC-mode gate (STOCK | ADVANCED), ONE shared pure function.
//
// The gate is an explicit PRE-CLAMP REFUSAL, never a clamp, and it is
// independent of the caps cache (the worker's own backend always reports
// extendedRanges - a caps-keyed gate there would silently clamp, exactly
// the forbidden behavior). It is keyed on the persisted ocMode + the STD
// limits (unit-aware since M4-E: percent-unit ranges are never extended
// values - see ocModeRefusal) and is called BEFORE every clamp in:
//   - ipc-core 'apply-settings'
//   - applyProfile / apply-on-boot (boot + tray)
//   - apply-worker (the request file carries ocMode)
//
// M3-C step-5 F1: a SECOND refusal gate sits after it - the capability
// refusal (extendedUnavailableRefusal). The mode gate ALLOWS PL > 252 /
// TL > 90 in advanced mode, but the value is only writable through the
// bundled 2023 runtime; when that runtime cannot load on the current
// driver (the future-driver degradation EXTENDED_UNAVAILABLE_MSG exists
// for), the clamp layer would silently cap to 252 W / 90 C and report
// ok:true - a false success claim. The capability refusal keys on
// caps.extendedRanges (NOT on the mode - a mode-keyed version would be
// exactly the forbidden caps-keyed gate): the capability probe is
// identical on both sides of the worker boundary (the worker's backend
// derives caps from the same isCapable probe), so it is honest in every
// process. It runs in all four apply paths AFTER getCapabilities and
// BEFORE any clamp:
//   - ipc-core 'apply-settings'
//   - apply-worker
//   - applyProfile / apply-on-boot (boot + tray)
//   - executeApply (apply-routing - the safety net for direct callers)
// ---------------------------------------------------------------------------

export const OC_MODE_STOCK = 'stock';
export const OC_MODE_ADVANCED = 'advanced';
export const OC_MODES = [OC_MODE_STOCK, OC_MODE_ADVANCED];

/** Stock-mode refusal: the value is beyond Intel's standard limit. */
export const OC_MODE_REFUSAL_MSG =
  'This value is above the standard Intel limit and Advanced OC Mode is off. Turn on Advanced OC Mode to apply extended power and temperature limits. Nothing was changed.';
/** Advanced-mode refusal: above the extended ceiling (never clamps). */
export const OC_CEILING_REFUSAL_MSG =
  'This value is above the maximum the GPU can accept. Nothing was changed.';

/** The A-series ceiling copy's control nouns/units (not a hardware value). */
const A_SERIES_CEILING_LABELS = {
  powerLimitW: { label: 'power limit', unit: 'W' },
  tempLimitC: { label: 'temperature limit', unit: 'C' },
};

/** A short card label from the device name ('Intel Arc A380 Graphics' -> 'Arc A380'). */
function aSeriesCardLabel(limitsKey) {
  const name = typeof limitsKey?.deviceName === 'string' ? limitsKey.deviceName.trim() : '';
  const model = /\bA(\d{3,4})\b/i.exec(name);
  if (model) return `Arc A${model[1]}`;
  return name.length > 0 ? name : 'This Arc A-series card';
}

/** A number as the refusal copy prints it (integers stay integers). */
function copyNumber(value) {
  return Number.isInteger(value) ? String(value) : String(Number(value.toFixed(3)));
}

/**
 * The device identity a parent sends to the elevated apply worker
 * (`limitsKey`) and the worker normalizes back: the AIB fields the
 * device-limits table keys on PLUS the display name and PCI vendor the
 * NAMED A-series refusal reads. Without a device name (or an Intel
 * vendor+device pair) the worker's gate can only answer with the generic
 * ceiling text, even though the parent showed the named sentence.
 * @param {{ pciDeviceId?: unknown, pciVendorId?: unknown, aibVendor?: unknown, aibModel?: unknown, deviceName?: unknown }|null|undefined} limitsKey
 * @returns {{ pciDeviceId: unknown, pciVendorId: unknown, aibVendor: unknown, aibModel: unknown, deviceName: unknown }|null}
 */
export function workerLimitsKey(limitsKey) {
  if (!limitsKey || typeof limitsKey !== 'object') return null;
  return {
    pciDeviceId: limitsKey.pciDeviceId ?? null,
    pciVendorId: limitsKey.pciVendorId ?? null,
    aibVendor: limitsKey.aibVendor ?? null,
    aibModel: limitsKey.aibModel ?? null,
    deviceName: limitsKey.deviceName ?? null,
  };
}

/**
 * The NAMED ceiling refusal for an A-series LISTED card: the card, the saved
 * value and the resolved cap all come from the live row/request - the cap is
 * never hardcoded. One sentence per refused control, one closing fact.
 */
function aSeriesCeilingMessage(limitsKey, over, savedValues, capValues) {
  const card = aSeriesCardLabel(limitsKey);
  const sentences = over.map((key) => {
    const { label, unit } = A_SERIES_CEILING_LABELS[key];
    const saved = copyNumber(savedValues[key]);
    const cap = copyNumber(capValues[key]);
    return `${card}: the profile's ${label} is ${saved} ${unit}, above the ${cap} ${unit} Advanced cap for this card. Lower the saved value to ${cap} ${unit} or below, then apply again.`;
  });
  return `${sentences.join(' ')} Nothing was changed.`;
}

/**
 * The OC-mode gate. Returns null when the settings are acceptable in the
 * current mode, else the refusal descriptor { mode, controls, message }.
 * - stock:    any PL > STD_PL_MAX_W (252) or TL > STD_TL_MAX_C (90) refuses
 *             with the mode message;
 * - advanced: PL/TL up to the EXTENDED ceiling are allowed; M21: the
 *             advanced PL ceiling is the sysman-primary 375 W (the
 *             device-scoped row - A770 375 / A750 270 / 315 unlisted - the
 *             >315 W range applies through the sysman pair mechanism as the
 *             PRIMARY write, never a silent clamp); TL up to 115 C;
 *             values above the ceiling refuse with the ceiling message - NEVER
 *             clamped (an above-ceiling write would be silently capped by
 *             the clamp layer, voiding the 400 W probe).
 * M4-E: unit-aware like splitByRuntime / extendedUnavailableRefusal - when
 * the capability ranges are known and a control's units are NOT W/C
 * (percent-unit Battlemage mock: volt/PL/TL as %), the W/C thresholds do
 * not apply at all: percent units have no extended concept (their range max
 * IS the ceiling, and the clamp layer handles out-of-range values), so
 * e.g. a 100% temp limit is never "beyond the standard Intel limit" and a
 * stock-mode percent apply is never refused. The units probe is a device
 * property identical on both sides of the worker boundary (never the
 * extendedRanges flag - the caps-keyed mode gate the plan forbids stays
 * forbidden). Unknown ranges keep the historical threshold behavior.
 * M17c/M17d (round-2 S8 + round-1 S1): the thresholds become DEVICE-SCOPED
 * from the pure limits table (`limitsKey` - the caps object; the call
 * sites always pass the caps they already read) and consume the
 * STOCK/ADVANCED SPLIT: a LISTED card's STOCK thresholds come from its
 * listed STOCK row (per-AIB PL 216/228 W + the probe-pinned Acer 216 W -
 * the 2026-08-12 verdict, the 235 BiFrost documented claim refuted as a
 * stock value on the Acer card; TL 90 C - a profile/boot/
 * tray apply of a value in (216, 315] on a listed card must REFUSE with
 * the ceiling class in stock mode, never silently clamp down to the card's
 * ceiling via caps.ranges); the ADVANCED thresholds are the per-card KMD
 * ceilings (A770 375/115 - M21: the 375 is the sysman-primary ceiling,
 * the 315 is the V1 write range; A750 270/115 - probe-verified 2026-08-12; the
 * round-3-N3 rule FLIPS: a listed-card advanced apply up to the KMD
 * ceiling SUCCEEDS). The DEFAULT
 * row (252/315) is only for unlisted cards. PRE-CLAMP and non-caps-keyed:
 * the thresholds come from the pure table, never caps.ranges (the M3-C-E
 * prohibition).
 * @param {string} ocMode 'stock' | 'advanced'
 * @param {Record<string, unknown>} settings
 * @param {Record<string, { units?: string }>} [ranges]
 * @param {{ pciDeviceId?: string|null, pciVendorId?: string|null, aibVendor?: string|null, aibModel?: string|null, deviceName?: string|null }|null} [limitsKey]
 *   M17c: the device identity (the caps object - the device-limits table
 *   keys on pciDeviceId/aibVendor/aibModel); null/absent -> the default row
 *   (today's thresholds). The NAMED A-series refusal also reads deviceName
 *   (or the PCI vendor+device pair), so the elevated worker's limits-key
 *   carries them too (workerLimitsKey).
 * @returns {{ mode: string, controls: string[], message: string } | null}
 */
export function ocModeRefusal(ocMode, settings, ranges = null, limitsKey = null) {
  if (!settings || typeof settings !== 'object') return null;
  const mode = ocMode === OC_MODE_ADVANCED ? OC_MODE_ADVANCED : OC_MODE_STOCK;
  const { plMax, tlMax, listed } = deviceGateThresholds(limitsKey, mode === OC_MODE_ADVANCED, ranges);
  const isWcUnits = (key) => {
    const units = ranges?.[key]?.units ?? null;
    if (units === null || units === undefined) return true; // unknown -> historical behavior
    return key === 'powerLimitW' ? units === 'W' : units === 'C';
  };
  const over = [];
  if (typeof settings.powerLimitW === 'number' && settings.powerLimitW > plMax && isWcUnits('powerLimitW')) over.push('powerLimitW');
  if (typeof settings.tempLimitC === 'number' && settings.tempLimitC > tlMax && isWcUnits('tempLimitC')) over.push('tempLimitC');
  if (over.length === 0) return null;
  if (mode === OC_MODE_ADVANCED && listed === true
    && isAlchemistGpuName(limitsKey?.deviceName, limitsKey)) {
    // The A-series listed card gets the NAMED refusal; the generic ceiling
    // text remains for non-A-series/unlisted cards.
    return {
      mode,
      controls: over,
      message: aSeriesCeilingMessage(limitsKey, over, settings, { powerLimitW: plMax, tempLimitC: tlMax }),
    };
  }
  return {
    mode,
    controls: over,
    message: mode === OC_MODE_ADVANCED ? OC_CEILING_REFUSAL_MSG : OC_MODE_REFUSAL_MSG,
  };
}

/**
 * Build the per-control failure entries for a gate refusal (the renderer
 * toasts them per control; the message is the mode/ceiling text only).
 * @param {{ controls: string[], message: string }} refusal
 * @returns {Record<string, { ok: boolean, errorCode: string, message: string }>}
 */
export function refusalPerControl(refusal) {
  const perControl = {};
  for (const c of refusal.controls) {
    perControl[c] = { ok: false, errorCode: 'out-of-range', message: refusal.message };
  }
  return perControl;
}

// The per-control failure message when the old runtime cannot load on the
// current driver (future-driver degradation - honest, never a silent cap).
export const EXTENDED_UNAVAILABLE_MSG =
  'extended power/temp limit requires the bundled 2023 IGCL runtime - it failed to load on this driver';

/**
 * Return whether a settings payload contains the one capability-degraded
 * request that Sysman can own: a W-unit powerLimitW above the bundled V1
 * runtime's ceiling. Unknown units are deliberately not eligible for this
 * bypass.
 * @param {Record<string, unknown>} settings
 * @param {Record<string, { units?: string }> | null | undefined} ranges
 * @param {object | null | undefined} sysmanPowerLimits
 * @returns {boolean}
 */
export function isSysmanPrimaryPowerRequest(settings, ranges, sysmanPowerLimits) {
  return Boolean(sysmanPowerLimits)
    && typeof settings?.powerLimitW === 'number'
    && settings.powerLimitW > STD_PL_MAX_W
    && ranges?.powerLimitW?.units === 'W';
}

/**
 * M3-C step-5 F1: advanced-mode CAPABILITY refusal - PL > 252 / TL > 90
 * requested while the bundled 2023 runtime is NOT capable on this driver
 * (caps.extendedRanges false). The OC-mode gate allows those values in
 * advanced mode; without this refusal the clamp layer would silently cap
 * them to 252 W / 90 C and report ok:true - a false success claim (and
 * splitByRuntime never sees the value, so EXTENDED_UNAVAILABLE_MSG is
 * unreachable). The check is unit-aware (M2D): percent-unit ranges
 * (Battlemage mock) are never extended values. A W-unit powerLimitW above
 * EXTENDED_PL_MAX_W may bypass this refusal only when the Sysman primary
 * seam is present; all other W/C values retain the honest refusal.
 * Keyed on the CAPABILITY, never the mode - the capability probe is
 * identical on both sides of the worker boundary, so this is a capability
 * refusal, not the caps-keyed mode gate the plan forbids.
 * @param {Record<string, unknown>} settings
 * @param {{ extendedRanges?: boolean, ranges?: Record<string, { units?: string }> } | null | undefined} caps
 * @param {object | null | undefined} [sysmanPowerLimits]
 * @returns {{ controls: string[], message: string } | null}
 */
export function extendedUnavailableRefusal(settings, caps, sysmanPowerLimits = null) {
  if (!settings || typeof settings !== 'object') return null;
  const ranges = caps?.ranges ?? null;
  const isWcUnits = (key) => {
    const units = ranges?.[key]?.units ?? null;
    if (units === null || units === undefined) return true;
    return key === 'powerLimitW' ? units === 'W' : units === 'C';
  };
  const explicit = caps?.extendedControls;
  if (explicit && typeof explicit === 'object') {
    const over = [];
    if (typeof settings.powerLimitW === 'number' && settings.powerLimitW > STD_PL_MAX_W
      && isWcUnits('powerLimitW')
      && (explicit.powerLimitW !== true
        || (settings.powerLimitW > EXTENDED_PL_MAX_W && !sysmanPowerLimits))
      && !isSysmanPrimaryPowerRequest(settings, ranges, sysmanPowerLimits)) over.push('powerLimitW');
    if (typeof settings.tempLimitC === 'number' && settings.tempLimitC > STD_TL_MAX_C
      && isWcUnits('tempLimitC') && explicit.tempLimitC !== true) over.push('tempLimitC');
    return over.length > 0 ? { controls: over, message: EXTENDED_UNAVAILABLE_MSG } : null;
  }
  const sysmanPrimary = isSysmanPrimaryPowerRequest(settings, ranges, sysmanPowerLimits);
  if (caps?.extendedRanges === true
    && !(typeof settings.powerLimitW === 'number' && settings.powerLimitW > EXTENDED_PL_MAX_W && !sysmanPowerLimits)) return null;
  const over = [];
  if (typeof settings.powerLimitW === 'number' && settings.powerLimitW > EXTENDED_PL_MAX_W
    && isWcUnits('powerLimitW') && !sysmanPowerLimits) over.push('powerLimitW');
  if (typeof settings.powerLimitW === 'number' && settings.powerLimitW > STD_PL_MAX_W
    && isWcUnits('powerLimitW') && !sysmanPrimary) over.push('powerLimitW');
  if (typeof settings.tempLimitC === 'number' && settings.tempLimitC > STD_TL_MAX_C && isWcUnits('tempLimitC')) over.push('tempLimitC');
  if (over.length === 0) return null;
  return { controls: [...new Set(over)], message: EXTENDED_UNAVAILABLE_MSG };
}

/**
 * M17d (Run D - the V1-call pin): the W/C-unit control keys present in a
 * settings payload - the controls the mode-based split routes through the
 * bundled 2023 runtime (V1) when the apply runs in ADVANCED mode (a profile
 * apply is advanced-gated, so ITS W/C values route V1 REGARDLESS of value).
 * Unit-aware like the split (M2D): percent-unit ranges (Battlemage) are
 * never V1-routed controls; unknown ranges keep the historical behavior.
 * Used by the PROFILE-apply capability refusal - on a driver where the
 * bundled 2023 runtime cannot load, an in-range profile W/C value must
 * REFUSE with EXTENDED_UNAVAILABLE_MSG (a capability/config refusal, never
 * the defaults-restore fallback - the "silent wipe over a degradation"
 * class), because the split would route it to a runtime that does not
 * exist instead of silently falling through to the V2 setter (which is
 * exactly the fall-through the pin forbids).
 * @param {Record<string, unknown>} settings
 * @param {Record<string, { units?: string }>} [ranges]
 * @returns {string[]}
 */
export function wcUnitControls(settings, ranges = null) {
  if (!settings || typeof settings !== 'object') return [];
  const isWcUnits = (key) => {
    const units = ranges?.[key]?.units ?? null;
    if (units === null || units === undefined) return true; // unknown -> historical behavior
    return key === 'powerLimitW' ? units === 'W' : units === 'C';
  };
  const out = [];
  if (typeof settings.powerLimitW === 'number' && isWcUnits('powerLimitW')) out.push('powerLimitW');
  if (typeof settings.tempLimitC === 'number' && isWcUnits('tempLimitC')) out.push('tempLimitC');
  return out;
}

/**
 * Per-control failure entries for the extended-unavailable refusal - the
 * same 'unsupported' shape the old runtime reports itself (honest, no
 * read-back claim).
 * @param {string[]} controls
 * @returns {Record<string, { ok: boolean, errorCode: string, message: string }>}
 */
export function extendedUnavailablePerControl(controls) {
  const perControl = {};
  for (const c of controls) {
    perControl[c] = { ok: false, errorCode: 'unsupported', message: EXTENDED_UNAVAILABLE_MSG };
  }
  return perControl;
}

/** Return true only for a finite learned ceiling on the finite range grid. */
function isValidLearnedTempCeiling(learnedMax, range) {
  if (typeof learnedMax !== 'number' || !Number.isFinite(learnedMax)
    || typeof range?.min !== 'number' || !Number.isFinite(range.min)
    || typeof range.max !== 'number' || !Number.isFinite(range.max)
    || range.max < range.min
    || typeof range.step !== 'number' || !Number.isFinite(range.step)
    || range.step <= 0
    || learnedMax < range.min
    || learnedMax > EXTENDED_TL_MAX_C) return false;

  const gridIndex = (learnedMax - range.min) / range.step;
  if (!Number.isFinite(gridIndex)) return false;
  const snapped = range.min + Math.round(gridIndex) * range.step;
  if (!Number.isFinite(snapped)) return false;
  const scale = Math.max(1, Math.abs(learnedMax), Math.abs(snapped), Math.abs(range.min));
  const tolerance = Number.EPSILON * 16 * scale;
  return Math.abs(learnedMax - snapped) <= tolerance;
}
/**
 * M4O: the clamp ranges for PROFILE applies - the driver's TRUE limits
 * (the extended W/C maxes, NOT the
 * mode-gated caps.ranges (stock mode caps max at 252 W / 90 C - clamping a
 * profile there would silently reduce a saved 300 W profile to 252 W, the
 * "silent reduction reported as applied" class the codebase forbids).
 *
 * M21 (F3): the W max is DEVICE-SCOPED to the ADVANCED row's ceiling
 * (deviceLimitsOf(limitsKey, { advanced: true }) -> 375 W on the A770 /
 * 270 W on the A750 / the 315 W default row for unlisted cards) so a 350 W
 * A770 profile passes the clamp and reaches the sysman-primary write
 * instead of a silent 315 W clamp. The M4O contract stays: an above-ceiling
 * (>375 W on the A770) profile still refuses via ocModeRefusal BEFORE this
 * clamp. The A380 is the exception: its ADVANCED power max is the 75 W
 * guarded V1 policy ceiling from the finalized/witness grid, never the
 * 225 W device-limit row.
 *
 * Overrides ONLY when the range key exists with the matching unit: a
 * W-unit device without a tempLimitC key yields undefined for it (no own
 * keys are added - the conditional spread never invents a key); percent-
 * unit devices (Battlemage) keep their own ranges (their max IS the ceiling
 * and splitByRuntime never routes them to the 2023 runtime).
 * `learnedCeilings` is an explicit session/native ceiling marker emitted by
 * the backends' refused-ceiling store; the range max alone cannot distinguish
 * an ordinary Stock 90 C shape from a learned 90 C ceiling.
 * @param {{ ranges?: Record<string, { units?: string, min?: number, max?: number }>, pciDeviceId?: string | null, aibVendor?: string | null, aibModel?: string | null, extendedRanges?: boolean, learnedCeilings?: Record<string, number> } | null | undefined} caps
 * @returns {Record<string, unknown>}
 */
export function extendedRangesFor(caps) {
  const ranges = caps?.ranges ?? null;
  if (!ranges) return {};
  const out = { ...ranges };
  const pl = ranges.powerLimitW;
  if (pl && pl.units === 'W') {
    // M21: the device-scoped ADVANCED ceiling (the caps identity resolves
    // the listed row; an unlisted card keeps the 315 W default row).
    const advanced = deviceLimitsOf({
      pciDeviceId: caps.pciDeviceId ?? null,
      aibVendor: caps.aibVendor ?? null,
      aibModel: caps.aibModel ?? null,
    }, { advanced: true });
    const plMax = isA380LimitsKey(caps)
      // Native parity: the A380 ADVANCED power ceiling is the guarded V1
      // policy ceiling (75 W) on the finalized/witness min/step grid, never
      // the 225 W device-limit row.
      ? a380AdvancedPowerCeiling(caps?.driverRanges?.powerLimitW, pl)
      : typeof advanced?.powerLimitW?.max === 'number'
        ? advanced.powerLimitW.max
        // A listed device can intentionally omit an app-defined Advanced
        // ceiling. Preserve the driver's live range instead of replacing it
        // with the generic 315 W unlisted-card ceiling.
        : advanced?.listed === true
          ? pl.max
          : EXTENDED_PL_MAX_W;
    out.powerLimitW = { ...pl, max: plMax };
  }
  const tl = ranges.tempLimitC;
  if (tl && tl.units === 'C') {
    // M50: the range max alone is ambiguous: ordinary Stock caps also expose
    // 90 C. Only the explicit backend marker may preserve a lower learned or
    // native/session ceiling; malformed or off-grid markers are ignored.
    const learnedMax = caps?.learnedCeilings?.tempLimitC;
    const hasLearnedCeiling = isValidLearnedTempCeiling(learnedMax, tl);
    out.tempLimitC = { ...tl, max: hasLearnedCeiling ? learnedMax : EXTENDED_TL_MAX_C };
  }
  const volt = ranges.gpuVoltOffsetV;
  if (volt && volt.units === 'V') {
    // Profile/worker applies use the driver's true ranges rather than the
    // stock UI ranges; keep the same Alchemist Sysman safety floor there so
    // a hand-edited profile cannot request below -200 mV.
    out.gpuVoltOffsetV = { ...volt, min: ALCHEMIST_NEGATIVE_VOLT_OFFSET_MIN_V };
  }
  return out;
}

/**
 * Refuse a Celsius request that exceeds the effective range already exposed
 * by the backend. This MUST run before clampAndSnap: clamping would turn a
 * request such as 115 C into a successful 90 C write after the driver has
 * learned that 90 C is its ceiling.
 * @param {Record<string, unknown>} settings
 * @param {Record<string, { units?: string, max?: unknown }> | null | undefined} ranges
 * @returns {{ controls: string[], capabilityCeiling: number, message: string } | null}
 */
export function tempCapabilityRefusal(settings, ranges = null) {
  const value = settings?.tempLimitC;
  const range = ranges?.tempLimitC;
  if (typeof value !== 'number' || !Number.isFinite(value)
    || !range || range.units !== 'C'
    || typeof range.min !== 'number' || !Number.isFinite(range.min)
    || typeof range.max !== 'number' || !Number.isFinite(range.max)
    || range.max < range.min
    || value <= range.max) return null;
  return {
    controls: ['tempLimitC'],
    capabilityCeiling: range.max,
    message: `temperature limit ${value} °C exceeds the effective capability ceiling of ${range.max} °C. Nothing was changed.`,
  };
}

/**
 * Build the per-control result for a learned/native capability refusal.
 * @param {{ controls: string[], capabilityCeiling: number, message: string }} refusal
 * @returns {Record<string, { ok: false, errorCode: string, capabilityCeiling: number, message: string }>}
 */
export function tempCapabilityPerControl(refusal) {
  return Object.fromEntries(refusal.controls.map((control) => [control, {
    ok: false,
    errorCode: 'out-of-range',
    capabilityCeiling: refusal.capabilityCeiling,
    message: refusal.message,
  }]));
}
/**
 * Classify native capability markers without coercing malformed values.
 * A marker is valid only when it is an own finite-number property on a
 * per-control result. The status distinguishes no marker, valid markers,
 * malformed markers, and a mixture of both.
 * @param {unknown} perControl
 * @returns {{ status: 'absent'|'valid'|'invalid'|'mixed', validControls: string[], invalidControls: string[], controls: string[] }}
 */
export function classifyCapabilityMarkers(perControl) {
  if (!perControl || typeof perControl !== 'object' || Array.isArray(perControl)) {
    return { status: 'absent', validControls: [], invalidControls: [], controls: [] };
  }
  const validControls = [];
  const invalidControls = [];
  const controls = Object.keys(perControl);
  for (const control of controls) {
    const result = perControl[control];
    if (!result || typeof result !== 'object' || !Object.prototype.hasOwnProperty.call(result, 'capabilityCeiling')) continue;
    if (result.ok === false && result.errorCode === 'out-of-range'
      && typeof result.capabilityCeiling === 'number' && Number.isFinite(result.capabilityCeiling)) {
      validControls.push(control);
    } else {
      invalidControls.push(control);
    }
  }
  const status = validControls.length > 0
    ? (invalidControls.length > 0 ? 'mixed' : 'valid')
    : (invalidControls.length > 0 ? 'invalid' : 'absent');
  return { status, validControls, invalidControls, controls };
}

/**
 * Normalize an apply envelope at a process boundary. Capability flags are
 * derived solely from valid native markers, so malformed markers neither
 * become capability refusals nor leak stale flags from an upstream process.
 * Partial means another per-control result was present beside a refused
 * capability control.
 * @param {Record<string, unknown>} envelope
 * @returns {Record<string, unknown>}
 */
export function withCapabilityFlags(envelope) {
  if (!envelope || typeof envelope !== 'object' || Array.isArray(envelope)) return envelope;
  const { capabilityCeilingRefused: _refused, capabilityCeilingPartial: _partial, ...rest } = envelope;
  const classification = classifyCapabilityMarkers(rest.result?.perControl);
  if (classification.validControls.length === 0) return rest;
  return {
    ...rest,
    capabilityCeilingRefused: true,
    ...(classification.controls.length > classification.validControls.length
      ? { capabilityCeilingPartial: true }
      : {}),
  };
}

// The momentary-lie re-read delay (default 400 ms, injectable in tests).
export const DELAYED_VERIFY_MS = 400;

// M19 THE BOUNDED FRESH-SPAWN RETRY (the Acer-tool mechanism): when the
// proxy answers the instant not-ready verdict, the helper was NOT up (the
// boot's warm is fire-and-forget; the request paths never connect). The
// M17o2 live evidence: a FRESH process's ze init ALWAYS succeeds (5/5,
// even 2 s after a write) - the Acer Predator tool applies its profile
// 300/300 instantly by spawning a fresh helper per apply. So the
// companion fires the proxy's warm() (the only spawn+connect path) and
// retries the set within this bound before falling to the V2-clamp.
export const NOT_READY_RETRY_BOUND_MS = 2500;
// The poll cadence of the bounded retry loop (the set answers the instant
// not-ready verdict until the fresh helper's socket + ready line land).
export const NOT_READY_RETRY_POLL_MS = 400;

const defaultSleep = (ms) => new Promise((r) => setTimeout(r, ms));

/**
 * M204: a voltage write can hit the same detached-helper startup gap as the
 * Sysman power-limit companion. The old path returned its first `not-ready`
 * verdict directly, so the first Alchemist undervolt click could fail even
 * though the helper became ready moments later. Warm once, then retry only
 * that transient class within the same bounded window used by the power
 * companion. Real capability, waiver, target, and read-back failures remain
 * immediate and honest.
 */
async function setSysmanVoltageOffsetWithRetry(
  sysmanPowerLimits,
  offsetV,
  deviceId,
  physicalTarget,
  waiverAccepted = false,
  { sleep = defaultSleep, log = () => {} } = {},
) {
  let result = await setSysmanVoltageOffset(sysmanPowerLimits, offsetV, deviceId, physicalTarget, waiverAccepted);
  if (result?.errorCode !== 'not-ready' || result?.stateMayHaveChanged === true || typeof sysmanPowerLimits?.warm !== 'function') return result;

  try {
    void Promise.resolve(sysmanPowerLimits.warm()).catch(() => { /* the bounded retries carry the honest verdict */ });
  } catch { /* a synchronous warm failure is covered by the bounded retries */ }
  const deadline = Date.now() + NOT_READY_RETRY_BOUND_MS;
  while (Date.now() < deadline) {
    await sleep(NOT_READY_RETRY_POLL_MS);
    result = await setSysmanVoltageOffset(sysmanPowerLimits, offsetV, deviceId, physicalTarget, waiverAccepted);
    if (result?.errorCode !== 'not-ready' || result?.stateMayHaveChanged === true) {
      log(result?.ok === true
        ? `[apply] Sysman voltage offset: helper became ready and landed ${offsetV.toFixed(3)} V`
        : `[apply] Sysman voltage offset: helper became ready but returned ${result?.errorCode ?? 'unknown'}`);
      return result;
    }
  }
  log(`[apply] Sysman voltage offset: not-ready persisted across the ${NOT_READY_RETRY_BOUND_MS} ms fresh-helper retry bound`);
  return result;
}

/**
 * Split one Settings payload into the DriverStore-runtime part and the
 * extended (2023-runtime) part, per control. Null/absent values are dropped.
 *
 * M2D: the split is unit-aware - the 2023 runtime speaks W/C only. When the
 * capability ranges are known and a control's units are NOT W/C (percent-unit
 * Battlemage mock: volt/PL/TL as %), a numerically large value (e.g. a 100%
 * temp limit) can never be an extended-range request: it goes to the
 * DriverStore runtime like any other percent value. Unknown ranges (no caps
 * available) keep the historical threshold behavior.
 *
 * M17d (Run D - THE V1-CALL PIN, the user directive, ALCHEMIST FAMILY-WIDE):
 * the split becomes MODE-BASED for the W/C controls. In ADVANCED mode the
 * W-unit powerLimitW + the C-unit tempLimitC ALWAYS route to the extended
 * (V1) part - the bundled 2023 runtime's ctlOverclockPowerLimitSet (mW) /
 * ctlOverclockTemperatureLimitSet (C); in STOCK mode they route to the
 * driverstore part (V2 - as today). THE BUG IT FIXES (real-hardware
 * evidence, the 2026-08-12 A750 probe): the threshold-based split routed
 * PL/TL to the extended runtime ONLY when the value > 252 W / 90 C - an
 * ADVANCED apply of e.g. 250 W on the A750 (whose KMD ceiling is 270) fell
 * through to the DriverStore path, whose props max is 216 on the Acer A750,
 * and the driver refused 0x44000004; the probe proved 250 AND 270 W apply
 * ONLY through the V1 mW setters. Non-W/C controls (percent-unit Battlemage,
 * volt, freq, vram...) route exactly as before (the units check unchanged).
 * `mode` is optional: absent (null/undefined) -> the threshold-based split
 * paths always pass the mode (the same value ocModeRefusal receives at the
 * same site - the persisted ocMode for interactive applies, OC_MODE_ADVANCED
 * for profile applies; never caps/extendedRanges, the M3-C-E prohibition).
 * @param {Record<string, unknown>} settings
 * @param {Record<string, { units?: string }>} [ranges]
 * @param {string|null} [mode] OC_MODE_STOCK | OC_MODE_ADVANCED (absent ->
 *   the historical threshold behavior)
 * @param {object|null} [sysmanPowerLimits] the optional W-unit companion
 * @param {object|null} [limitsKey] device identity used to distinguish a
 *   listed card's stock PL ceiling from the generic 252 W threshold
 * @returns {{ driverstore: Record<string, unknown>, extended: Record<string, unknown> }}
 */
export function splitByRuntime(settings, ranges = null, mode = null, sysmanPowerLimits = null, limitsKey = null) {
  const driverstore = {};
  const extended = {};
  const isWcUnits = (key) => {
    const units = ranges?.[key]?.units ?? null;
    if (units === null || units === undefined) return true; // unknown -> historical behavior
    return key === 'powerLimitW' ? units === 'W' : units === 'C';
  };
  const isWcControl = (key) => key === 'powerLimitW' || key === 'tempLimitC';
  // Advanced mode uses the V1 writer only when the requested PL is outside
  // the selected card's stock DriverStore ceiling. This preserves the A750
  // 250 W probe path (its stock ceiling is 216/228 W) while keeping an A770
  // request of exactly 252 W on the working DriverStore path. Calls without
  // an identity retain the historical all-advanced-W behavior for backwards
  // compatibility with older direct callers.
  const advancedPowerThreshold = mode === OC_MODE_ADVANCED && limitsKey !== null && limitsKey !== undefined
    ? deviceGateThresholds(limitsKey, false).plMax
    : STD_PL_MAX_W;
  for (const [key, value] of Object.entries(settings)) {
    if (value === null || value === undefined) continue;
    const advancedWControl = mode === OC_MODE_ADVANCED
      && key === 'powerLimitW' && isWcUnits(key)
      && (limitsKey === null || limitsKey === undefined || value > advancedPowerThreshold);
    const advancedTempControl = mode === OC_MODE_ADVANCED
      && key === 'tempLimitC' && isWcUnits(key) && value > STD_TL_MAX_C;
    if (advancedWControl || advancedTempControl) {
      if (!(key === 'powerLimitW' && isSysmanPrimaryPowerRequest(settings, ranges, sysmanPowerLimits))) {
        extended[key] = value;
      }
    } else if (mode === OC_MODE_STOCK && isWcControl(key) && isWcUnits(key)) driverstore[key] = value;
    else if (key === 'powerLimitW' && value > STD_PL_MAX_W && isWcUnits('powerLimitW')) extended[key] = value;
    else if (key === 'tempLimitC' && value > STD_TL_MAX_C && isWcUnits('tempLimitC')) extended[key] = value;
    else driverstore[key] = value;
  }
  return { driverstore, extended };
}

/**
 * Pure gating predicate (main-side mirror of the renderer helper): true when
 * the settings contain an extended-range value (PL > 252 W or TL > 90 C)
 * that needs the confirm dialog before applying. When `ranges` is given,
 * the check is unit-aware (M2D): percent-unit ranges (Battlemage mock) are
 * never extended - the real hardware path always passes W/C ranges.
 * @param {Record<string, unknown>} settings
 * @param {Record<string, { units?: string }>} [ranges]
 * @returns {boolean}
 */
export function requiresExtendedRange(settings, ranges = null) {
  if (!settings || typeof settings !== 'object') return false;
  const plRange = ranges?.powerLimitW;
  const tlRange = ranges?.tempLimitC;
  return (typeof settings.powerLimitW === 'number' && settings.powerLimitW > STD_PL_MAX_W && (!plRange || plRange.units === 'W'))
    || (typeof settings.tempLimitC === 'number' && settings.tempLimitC > STD_TL_MAX_C && (!tlRange || tlRange.units === 'C'));
}

/**
 * M17f: the SYSMAN COMPANION - runs AFTER the IGCL power-limit write
 * (driverstore V2 or the bundled-2023-runtime V1 - both route through
 * applySettingsRouted). The IGCL powerLimit control writes the SUSTAINED
 * (PL1) limit only; the burst/boost (PL2) limit is a separate domain. The
 * companion syncs the pair (sustained = the requested value TOO -
 * idempotent with the IGCL PL1 write - plus burst = the requested value)
 * through the injectable sysman consumer (src/main/sysman/power-limits.js).
 *
 * BEST-EFFORT by contract (the plan's round-1 N5 fold): the IGCL read-back
 * stays the CANONICAL verification - a sysman failure NEVER fails the
 * apply when the IGCL write verified. The verdicts surface in the log:
 *   - refused / ERROR_NOT_AVAILABLE -> the KMD-ARBITRATION note (the GPU
 *     under overclocking blocks the sysman power-limit write - the M2b
 *     2026-08-05 experiment's ERROR_NOT_AVAILABLE class);
 *   - accepted-but-no-movement -> the FIRMWARE-PINNED note (the write was
 *     accepted but the burst read-back did not move - the A750 'draw stays
 *     180 W' class);
 *   - moved -> the sync verified (PL1 + PL2 both land on the request).
 * M17n THE V2-CLAMP FALLBACK (round-1 S6 - the user's original M17h
 * design returns as the fallback): the sysman set on the INSTANT
 * 'not-ready' errorCode ONLY (the other failure classes - helper-failed /
 * io-failed / timeout - keep the M17f log-only contract - they are NOT
 * instant) triggers THE V2-CLAMP WRITE - applyOnce { powerLimitW:
 * Math.min(requestedW, ceilingW) } (the driverstore V2 path - no ze - no
 * window - instant: PL2 = min(requested, the driver max)). THE CLAMP IS
 * ADVANCED-MODE-GATED (round-1 S2 - clampAdvanced = the V1-call pin's
 * domain, where the primary write did NOT touch the burst domain; in
 * STOCK mode the not-ready verdict stays the best-effort log - the
 * primary write already landed both limits).
 * M21 (the >315 sysman-PRIMARY case): for a >315 W apply the sysman write
 * IS the primary write (the V1 setter refuses >315 - it would silent-clamp
 * to 315 - and the V2-clamp would silently reduce to 252). The routed
 * block passes `sysmanPrimary: true`, the companion's verdict becomes the
 * perControl, and the movement check gains a DELAYED RE-READ: when the
 * immediate burst read-back did not move, the companion sleeps
 * `delayedVerifyMs` then re-reads BOTH the sysman pair and the backend
 * getCurrentSettings state before the honest verdict - a lagging read-back
 * must not fail a persisted >315 write, and a write that genuinely did not
 * land still fails honestly. The <=315 path's immediate verdict is
 * UNCHANGED.
 * @param {{
 *   sysmanPowerLimits?: { setLimits: (l: { sustainedW: number, burstW: number }, deviceId?: number, physicalTarget?: object|null) => Promise<{ ok: boolean, errorCode?: string, message?: string }>, readLimits?: (deviceId?: number, physicalTarget?: object|null) => Promise<{ burstW?: number | null } | null>, warm?: () => Promise<void> } | null, // M19: the proxy's warm seam (the fresh-spawn retry's trigger; absent on the mock/not-ready stubs)
 *   requestedW: number,
 *   log?: (s: string) => void,
 *   sleep?: (ms: number) => Promise<void>, // M19: the retry-loop poll seam (default the real sleep); M21: also the delayed re-read seam
 *   delayedVerifyMs?: number, // M21: the >315 sysman-primary delayed re-read delay (default DELAYED_VERIFY_MS)
 *   backend?: import('./backend/backend.interface.js').IOCBackend | null, // M17n the V2-clamp deps (round-1 S6); M21: also the delayed re-read's getCurrentSettings source
 *   deviceId?: number,
 *   physicalTarget?: object|null, // M163: parent-validated PCI/BDF proof for the selected adapter
 *   limitsKey?: { pciDeviceId?: string | null, aibVendor?: string | null, aibModel?: string | null } | null,
 *   clampAdvanced?: boolean, // M17n the S2 gate: extended.powerLimitW !== undefined && <= EXTENDED_PL_MAX_W (M21: the <=315 advanced case only)
 *   extendedW?: boolean, // M21: the NOT-READY GATE DECOUPLE - the extended-W-CONTROL gate (extended.powerLimitW !== undefined at the routed block); the warm()-retry runs on it (a STOCK apply keeps the instant best-effort log); ABSENT -> the legacy clampAdvanced gate (the direct-call tests)
 *   sysmanPrimary?: boolean, // M21: the >315 sysman-PRIMARY case - the verdict IS the perControl + the delayed re-read applies
 *   oldIgcl?: { setPowerLimitW: (w: number) => Promise<{ ok: boolean, errorCode?: string, message?: string, readBackEqual?: boolean }> } | null | undefined, // M17n round-2 S1: the re-V1 seam (the clamp branch re-applies the request AFTER the both-limits V2 write)
 * }} deps
 * @returns {Promise<{ landed: boolean, ceilingW?: number, valueW?: number, requestedW?: number, errorCode?: string, message?: string } | null>}
 *   M17n the note-or-null for the applySettingsRouted sysman-companion
 *   block to fold in: null = ONLY the no-sysman-seam case (unreachable -
 *   the routed block is gated); the clamp verdict
 *   { landed: true, ceilingW, valueW, requestedW } / { landed: false };
 *   the ready case { landed: true, valueW: requested }
 *   (the shape the note already carries - a no-op replace).
 *   M21 RETURN-CONTRACT EXTENSION: the failure classes now return
 *   { landed: false, errorCode, message } instead of null - the errorCode
 *   from the sysman set answer where one exists ('ERROR_NOT_AVAILABLE' for
 *   the KMD-arbitration refusal, 'not-ready' for the persistent not-ready,
 *   'io-failed' for threw/no-movement). Never throws.
 */
export async function runSysmanCompanion({ sysmanPowerLimits, requestedW, log = () => {}, backend = null, deviceId = 0, deviceKey = null, physicalTarget = null, limitsKey = null, clampAdvanced = false, extendedW, sysmanPrimary = false, oldIgcl = null, sleep = defaultSleep, delayedVerifyMs = DELAYED_VERIFY_MS }) {
  if (!sysmanPowerLimits) return null;
  let res;
  try {
    // M163: both the session id and the parent-validated physical proof ride
    // to Sysman. The real helper uses the BDF proof to choose its power
    // domain; the mock keeps the same call contract and scopes by device id.
    res = await sysmanPowerLimits.setLimits({ sustainedW: requestedW, burstW: requestedW }, deviceId, physicalTarget);
  } catch (err) {
    const msg = err instanceof Error ? err.message : String(err);
    log(`[apply] sysman companion: threw (${msg}) - best-effort only, the IGCL read-back stays the canonical verification`);
    return { landed: false, errorCode: 'io-failed', message: msg };
  }
  if (!res || res.ok !== true) {
    let msg = res?.message ?? res?.errorCode ?? 'unknown';
    let refused = res?.errorCode === 'ERROR_NOT_AVAILABLE'
      || (typeof msg === 'string' && msg.includes('NOT_AVAILABLE'));
    // M21: the NOT-READY GATE DECOUPLE - the warm()-retry runs whenever
    // the extended-W-CONTROL gate holds (backend && warm && extendedW; a
    // STOCK-mode apply keeps the instant best-effort log, the ADVANCED
    // <=315 path keeps its retry exactly as today). `extendedW` ABSENT
    // falls back to the legacy clampAdvanced gate (the direct-call tests
    // pass clampAdvanced only). The V2-CLAMP fallback below STAYS gated on
    // clampAdvanced: for >315 (clampAdvanced false) a persistent not-ready
    // returns the honest { landed: false, errorCode: 'not-ready' } - never
    // a silent 252 clamp.
    if (res?.errorCode === 'not-ready' && (extendedW ?? clampAdvanced) && backend
      && typeof sysmanPowerLimits.warm === 'function') {
      const deadline = Date.now() + NOT_READY_RETRY_BOUND_MS;
      // The warm: spawn the fresh detached helper + connect (fire-and-
      // forget - the retry loop below is the bounded wait; a warm racing
      // the boot's own warm shares ONE connect via the in-flight latch,
      // never a double-spawn).
      try { void sysmanPowerLimits.warm(); } catch { /* best effort */ }
      let retried = null;
      while (Date.now() < deadline) {
        await sleep(NOT_READY_RETRY_POLL_MS);
        try {
          retried = await sysmanPowerLimits.setLimits({ sustainedW: requestedW, burstW: requestedW }, deviceId, physicalTarget);
        } catch {
          retried = null;
        }
        if (retried?.ok === true) break;
        if (retried && retried.errorCode !== 'not-ready') break; // a real failure class - stop retrying
      }
      if (retried?.ok === true) {
        log(`[apply] sysman companion: not-ready -> the FRESH helper landed the set (PL2 = ${requestedW} W exactly, the Acer-tool mechanism) - no clamp needed`);
        res = retried;
      } else if (retried && retried.errorCode !== 'not-ready') {
        // The loop stopped on a REAL failure class (the stop condition
        // above) - the refused/failed handling below must run on the TRUE
        // verdict, not the stale first not-ready (which would wrongly fire
        // the V2-clamp on e.g. the KMD-arbitration refusal class).
        res = retried;
        msg = res?.message ?? res?.errorCode ?? 'unknown';
        refused = res?.errorCode === 'ERROR_NOT_AVAILABLE'
          || (typeof msg === 'string' && msg.includes('NOT_AVAILABLE'));
      } else {
        log(`[apply] sysman companion: not-ready persisted across the ${NOT_READY_RETRY_BOUND_MS} ms fresh-spawn retry bound - falling to the V2-clamp`);
      }
    }
    if (!res || res.ok !== true) {
      // M17n THE INSTANT 'not-ready' TRIGGER -> THE V2-CLAMP FALLBACK
      // (round-1 S6): the set answered the proxy's instant not-ready verdict
      // - the sysman layer is NOT coming up in this session (the user's
      // measured pattern) - so the apply must NOT wait: the V2 driverstore
      // write at min(requested, the driver ceiling) lands PL2 = the driver
      // max instantly (no ze, no window). The clamp is ADVANCED-MODE-GATED
      // (round-1 S2): the V1 write set PL1 only, so the burst domain needs
      // the fallback; in STOCK mode the primary V2 write already landed both
      // limits - the not-ready verdict stays the best-effort log. M21: for
      // >315 (clampAdvanced false) the clamp NEVER fires - the persistent
      // not-ready returns the honest { landed: false, errorCode: 'not-ready'
      // } (a clamp would silently reduce the request to 252 - forbidden).
    if (res?.errorCode === 'not-ready' && clampAdvanced && backend) {
      // The DriverStore ceiling: the device-limits STOCK row's PL max (the
      // same source runV2Companion uses - 252 a770 / 216 Acer a750 / 228
      // LE / 252 unlisted).
      const ceilingW = deviceLimitsOf(limitsKey ?? null, { advanced: false })?.powerLimitW?.max ?? STD_PL_MAX_W;
      const valueW = Math.min(requestedW, ceilingW);
      try {
        const out = await applyOnce({ backend, deviceId, settings: { powerLimitW: valueW }, opts: {}, log });
        const per = out.result.perControl?.powerLimitW;
        if (per?.ok === true && per.readBackEqual !== false) {
          // M17n ROUND-2 S1 (the live probe caught the PL1 CLOBBER): the V2
          // write above is the 'both-limits' write - it just OVERWROTE PL1
          // (the V1's requested value) with the clamp value (the live
          // read-back showed PL1 252 / PL2 252 after the clamp). RE-APPLY
          // the V1 so PL1 ends at the REQUESTED value: the final = PL1 =
          // requested + PL2 = min(requested, ceiling). The re-V1 is
          // IDEMPOTENT with the primary V1 write (same value - its burst
          // effect can only keep-or-lower toward the ceiling, never raise
          // above the clamp's value - the 11:26 + Arm-B evidence). The
          // re-V1's own ALWAYS-delayed verification stays (the only trusted
          // read-back; its ~400 ms keeps the not-ready path's total ~800-
          // 900 ms < the 1 s criterion - the elapsed measured live).
          // The re-V1 FAILURE degrades the note to the honest { landed:
          // false } - the clamp may have landed PL2 but PL1 is UNCERTAIN
          // (no '(set)' claim).
          let reV1;
          if (oldIgcl && typeof oldIgcl.setPowerLimitW === 'function') {
            try {
              reV1 = await oldIgcl.setPowerLimitW(requestedW, deviceId, deviceKey, physicalTarget);
            } catch (err) {
              log(`[apply] sysman companion: the V2-CLAMP wrote PL2 = ${valueW} W but the re-V1 (PL1 = ${requestedW} W) threw (${err instanceof Error ? err.message : String(err)}) - PL1 is uncertain - the honest { landed: false } (no '(set)' claim)`);
              return { landed: false };
            }
          }
          if (reV1?.ok === true && reV1.readBackEqual !== false) {
            log(`[apply] sysman companion: the helper is NOT ready - THE V2-CLAMP wrote PL2 = ${valueW} W (min(${requestedW} W requested, the ${ceilingW} W driver ceiling)) via the driverstore fallback + the re-V1 re-applied PL1 = ${requestedW} W (the both-limits write overwrote it) - the apply never waited`);
            // M17o: the clamp note carries the REQUESTED burst (the
            // read-out's promise sentence: 'it will be raised to <requestedW>
            // W automatically when the sysman layer finishes initializing' -
            // the auto-upgrade intent flow lands the exact value at init).
            return { landed: true, ceilingW, valueW, requestedW };
          }
          log(`[apply] sysman companion: the helper is NOT ready - the V2-CLAMP wrote PL2 = ${valueW} W but the re-V1 (PL1 = ${requestedW} W) did not verify (${reV1?.errorCode ?? reV1?.message ?? (oldIgcl ? 'unknown' : 'no oldIgcl seam')}) - PL1 is uncertain - the honest { landed: false } (no '(set)' claim)`);
          return { landed: false };
        }
        log(`[apply] sysman companion: the helper is NOT ready - the V2-CLAMP write failed (${per?.errorCode ?? per?.message ?? 'unknown'}) - PL2 stayed - best-effort only, the IGCL read-back stays the canonical verification`);
        return { landed: false };
      } catch (err) {
        log(`[apply] sysman companion: the helper is NOT ready - the V2-CLAMP write threw (${err instanceof Error ? err.message : String(err)}) - PL2 stayed - best-effort only, the IGCL read-back stays the canonical verification`);
        return { landed: false };
      }
    }
    if (res?.errorCode === 'not-ready') {
      // M21: the persistent not-ready without the clamp gate (>315: the
      // honest refusal - never a silent 252 clamp; STOCK: the instant
      // best-effort class). The errorCode-bearing shape folds into the
      // pl2Note ONLY for the >315 sysman-primary case.
      log(`[apply] sysman companion: not-ready (${msg}) - the honest { landed: false, errorCode: 'not-ready' } (never a silent clamp)`);
      return { landed: false, errorCode: 'not-ready', message: res?.message ?? msg };
    }
    log(refused
      ? `[apply] sysman companion: REFUSED (${msg}) - the KMD-arbitration note (the GPU under overclocking blocks the sysman power-limit write); the IGCL read-back stays the canonical verification`
      : `[apply] sysman companion: failed (${msg}) - best-effort only, the IGCL read-back stays the canonical verification`);
    return { landed: false, errorCode: refused ? (typeof res?.errorCode === 'string' ? res.errorCode : 'ERROR_NOT_AVAILABLE') : (typeof res?.errorCode === 'string' ? res.errorCode : 'io-failed'), message: msg };
    }
  }
  // The movement verdict: re-read the burst - accepted-but-no-movement is
  // the firmware-pinned note (a DIFFERENT honest outcome from a refusal).
  let moved = false;
  try {
    const after = await sysmanPowerLimits.readLimits?.(deviceId, physicalTarget);
    moved = after !== null && after !== undefined
      && typeof after.burstW === 'number' && Math.abs(after.burstW - requestedW) <= 1;
  } catch {
    moved = false;
  }
  if (moved) {
    log(`[apply] sysman companion: PL1 + PL2 = ${requestedW} W (the burst read-back verified - the PL2 sync landed)`);
    // M17n: the sysman-READY case is UNCHANGED ({ landed: true, valueW:
    // requested } - the same shape the pl2Note already carries in the
    // landed paths; the fold-in replaces a same-shaped note with itself).
    return { landed: true, valueW: requestedW };
  }
  if (sysmanPrimary) {
    // M21 (R2-F4 + R4-F6): the >315 sysman-PRIMARY delayed re-read - the
    // immediate verdict cannot ride a lagging read-back (a persisted >315
    // write must not fail on it): sleep the routed delay, then re-read
    // BOTH the sysman pair and the backend getCurrentSettings state before
    // the honest verdict.
    await sleep(delayedVerifyMs);
    let moved2 = false;
    try {
      const after2 = await sysmanPowerLimits.readLimits?.(deviceId, physicalTarget);
      moved2 = after2 !== null && after2 !== undefined
        && typeof after2.burstW === 'number' && Math.abs(after2.burstW - requestedW) <= 1;
    } catch {
      moved2 = false;
    }
    let backendMatched = false;
    if (backend && typeof backend.getCurrentSettings === 'function') {
      try {
        const st = await backend.getCurrentSettings(deviceId);
        backendMatched = st !== null && st !== undefined
          && typeof st.powerLimitW === 'number' && Math.abs(st.powerLimitW - requestedW) <= 1;
      } catch {
        backendMatched = false;
      }
    }
    if (moved2 || backendMatched) {
      log(`[apply] sysman companion: the ${delayedVerifyMs} ms delayed re-read verified the persisted ${requestedW} W pair (the sysman-primary write landed - the read-back lagged)`);
      return { landed: true, valueW: requestedW };
    }
    log(`[apply] sysman companion: the sysman-primary write did NOT land - the delayed re-read of both the sysman pair and the backend state still mismatches - the honest failure (the IGCL read-back stays the canonical verification)`);
    return { landed: false, errorCode: 'io-failed', message: 'the sysman write did not persist (the delayed re-read of the sysman pair and the backend state still mismatched)' };
  }
  log(`[apply] sysman companion: the write was ACCEPTED but the burst read-back did not move - the firmware-pinned note (the KMD enforces its own budget); the IGCL read-back stays the canonical verification`);
  return { landed: false, errorCode: 'io-failed', message: 'the write was accepted but the burst read-back did not move - the firmware-pinned class (the KMD enforces its own budget)' };
}

/**
 * M17g: THE V2 COMPANION (the PL2-on-advanced fix - the 180 W mystery
 * resolution). The DriverStore V2 setter (the STOCK path) writes BOTH
 * package limits (PL1 + PL2 - the user's observation); the bundled
 * 2023-runtime V1 setter (the ADVANCED path - the V1-call pin) writes PL1
 * ONLY, so an advanced-mode apply leaves the burst (PL2) domain at its
 * stock level and the enforced draw follows PL2 (the A750 'draw stays
 * 180 W' class). The companion issues ONE best-effort V2 write of the
 * same value through the SAME applyOnce the driverstore block uses - the
 * driver's own acceptance is the gate (NO pre-check against caps.ranges:
 * the advanced caps show the KMD ceiling 315/270, never the DriverStore
 * acceptance 252/216 - a pre-check would be vacuous).
 *
 * BEST-EFFORT by contract (the sysman-companion precedent): the V1
 * read-back stays the CANONICAL verification - the companion NEVER fails
 * the apply and NEVER touches perControl. The verdicts:
 *   - ok -> the burst domain follows per the stock-path behavior;
 *   - refused (0x44000004 -> the canonical 'out-of-range' class - the
 *     value above the DriverStore ceiling) -> the PL2-PINNED NOTE (round-1
 *     N4 wording) - the V1 write still applied the sustained (PL1) limit;
 *   - any other failure (io-failed / silent-noop) -> best-effort log only;
 *     the SILENT-NOOP case is UNDETECTABLE via IGCL (PL2 is invisible to
 *     IGCL - the M17f premise) - the movement verdict stays the sysman
 *     read-back where the layer works, documented.
 * @param {{
 *   backend: import('./backend/backend.interface.js').IOCBackend,
 *   deviceId: number,
 *   requestedW: number,
 *   opts?: Record<string, unknown>,
 *   log?: (s: string) => void,
 *   limitsKey?: { pciDeviceId?: string | null, aibVendor?: string | null, aibModel?: string | null } | null,
 * }} deps
 * @returns {Promise<{ landed: boolean, ceilingW?: number }>} the verdict
 *   the pl2Note rides on (the ceiling only when the write was REFUSED)
 */
export async function runV2Companion({ backend, deviceId, requestedW, opts = {}, log = () => {}, limitsKey = null }) {
  // The DriverStore ceiling for the note: the device-limits STOCK row's PL
  // max (the per-AIB documented ceiling - A750 ASRock/Acer 216, A770 LE
  // 228) with the 252 default for unlisted cards (the same source the
  // stock slider exposes - the note never invents a ceiling).
  const ceilingW = deviceLimitsOf(limitsKey ?? null, { advanced: false })?.powerLimitW?.max ?? STD_PL_MAX_W;
  try {
    const out = await applyOnce({ backend, deviceId, settings: { powerLimitW: requestedW }, opts, log });
    const per = out.result.perControl?.powerLimitW;
    if (per?.ok === true && per.readBackEqual !== false) {
      log(`[apply] V2 companion: the PL2 burst write landed (the burst domain follows per the stock-path behavior)`);
      return { landed: true };
    }
    if (per?.ok === false && per?.errorCode === 'out-of-range') {
      // 0x44000004 class - the value above the DriverStore ceiling (e.g.
      // 300 W on the A770, 250 W on the Acer A750). The PL2-PINNED NOTE
      // (round-1 N4): never a failed apply - the V1 read-back stays the
      // canonical verification; the sustained (PL1) limit IS set.
      log(`[apply] V2 companion: REFUSED - the burst limit (PL2) stays at its CURRENT value - the V2 setter refuses above the driver ceiling (${ceilingW} W) - the sustained limit (PL1) is set`);
      return { landed: false, ceilingW };
    }
    log(`[apply] V2 companion: failed (${per?.errorCode ?? per?.message ?? 'unknown'}) - best-effort only, the V1 read-back stays the canonical verification (the burst may not have moved; the movement verdict stays the sysman read-back where the layer works)`);
    return { landed: false };
  } catch (err) {
    log(`[apply] V2 companion: threw (${err instanceof Error ? err.message : String(err)}) - best-effort only, the V1 read-back stays the canonical verification`);
    return { landed: false };
  }
}

/**
 * A failed per-control result can be a non-persisting write (the momentary
 * lie) rather than a real refusal: the shape is SUCCESS from the setter with
 * a read-back mismatch (silentNoop) or a generic io-failed read-back
 * mismatch. Hard errors (out-of-range, waiver-not-set, ...) are definite
 * failures and never re-read.
 * @param {{ ok: boolean, readBackEqual?: boolean, errorCode?: string, silentNoop?: boolean }} per
 * @returns {boolean}
 */
export function isMomentaryLieCandidate(per) {
  if (!per || per.ok !== false) return false;
  if (per.stateMayHaveChanged === true) return false;
  if (per.readBackEqual === true) return false;
  if (per.errorCode && per.errorCode !== 'io-failed') return false;
  return per.silentNoop === true || per.errorCode === 'io-failed';
}

/**
 * Apply a Settings payload with per-control runtime routing.
 *
 * - driverstore controls: one instant attempt via applyOnce (the F3
 *   instant-apply core); any momentary-lie candidate is re-read once after
 *   `delayedVerifyMs` - a match upgrades the control to ok.
 * - extended controls: routed to the bundled 2023 runtime (oldIgcl), which
 *   performs its own delayed verification. If the old runtime is not
 *   capable, the control fails honestly with EXTENDED_UNAVAILABLE_MSG.
 *
 * @param {{
 *   backend: import('./backend/backend.interface.js').IOCBackend,
 *   oldIgcl: {
 *     isCapable: () => Promise<boolean>,
 *     setPowerLimitW: (w: number, deviceId?: number, deviceKey?: string|null, physicalTarget?: object|null) => Promise<{ ok: boolean, errorCode?: string, message?: string, readBackEqual?: boolean }>,
 *     setTempLimitC: (c: number, deviceId?: number, deviceKey?: string|null, physicalTarget?: object|null) => Promise<{ ok: boolean, errorCode?: string, message?: string, readBackEqual?: boolean }>,
 *   },
 *   deviceId: number,
 *   physicalTarget?: object|null, // M163: physical proof forwarded to the V1 runtime and Sysman companion
 *   settings: Record<string, unknown>,
 *   opts?: Record<string, unknown>,
 *   log?: (s: string) => void,
 *   delayedVerifyMs?: number,
 *   sleep?: (ms: number) => Promise<void>,
 *   ranges?: Record<string, { units?: string }> | null, // M2D: unit-aware split
 *   mode?: string | null, // M17d (Run D): OC_MODE_STOCK | OC_MODE_ADVANCED -
 *                         // the V1-call pin (splitByRuntime's mode routing);
 *                         // absent -> the historical threshold split
 *   sysmanPowerLimits?: object | null, // M17f: the sysman PL2 companion
 *   limitsKey?: { pciDeviceId?: string | null, aibVendor?: string | null, aibModel?: string | null } | null, // M17g: the caps identity for the V2 companion's ceiling note (the device-limits STOCK row's PL max - the DriverStore ceiling; absent -> the 252 default)
 * }} deps
 * @returns {Promise<{
 *   result: { ok: boolean, perControl: Record<string, { ok: boolean, errorCode?: string, message?: string, readBackEqual?: boolean, silentNoop?: boolean }>, pl2Note: { landed: boolean, ceilingW?: number, valueW?: number } | null },
 *   attempts: number,
 * }>}
 */
export async function applySettingsRouted({ backend, oldIgcl, deviceId, deviceKey = null, physicalTarget = null, settings, opts = {}, log = () => {}, delayedVerifyMs = DELAYED_VERIFY_MS, sleep = defaultSleep, ranges = null, mode = null, sysmanPowerLimits = null, limitsKey = null }) {
  const intentKeys = ['vfCurveBaseline', 'vfCurveStockReference', 'vfCurveResetToDefault', 'vfCurveProfileStock'];
  if (settings.vfCurveProfileStock === true) {
    return { result: { ok: false, perControl: { vfCurve: {
      ok: false, errorCode: 'invalid-argument', message: 'STOCK profile intent must be resolved before runtime routing.',
    } }, pl2Note: null }, attempts: 1 };
  }
  if (intentKeys.some((key) => key in settings) && !validateSettingsPayload(settings)) {
    return { result: { ok: false, perControl: Object.fromEntries(Object.keys(settings).filter((key) => !intentKeys.includes(key)).map((key) => [key, {
      ok: false, errorCode: 'out-of-range', message: 'Invalid VF reference metadata. No settings were written.',
    }])), pl2Note: null }, attempts: 1 };
  }
  const negativeAlchemistVoltage = isNegativeAlchemistVoltage(settings, ranges);
  const nonNegativeAlchemistVoltage = isNonNegativeAlchemistVoltage(settings, ranges);
  const zeroAlchemistVoltage = isZeroAlchemistVoltage(settings, ranges);
  // The legacy Sysman target API is the only working negative-voltage path on
  // Alchemist. Remove that one control before the IGCL apply so the V2 setter
  // can never emit the old io-failed/unsupported write. Percent-unit
  // Battlemage voltage is deliberately left in the normal DriverStore path.
  const runtimeSettings = negativeAlchemistVoltage || zeroAlchemistVoltage
    ? Object.fromEntries(Object.entries(settings).filter(([key]) => key !== 'gpuVoltOffsetV'))
    : settings;
  const { driverstore: allDriverstore, extended } = splitByRuntime(runtimeSettings, ranges, mode, sysmanPowerLimits, limitsKey);
  // M181: on Alchemist in Advanced mode, an exact 90 C request may still
  // need the bundled owner. The DriverStore surface is the stock ceiling and
  // can be stale/unavailable while the V1/current-runtime pair owns the
  // boundary value. Route it only when the bundled temperature capability is
  // actually present; an unavailable bundled runtime keeps 90 C on the
  // ordinary DriverStore path.
  if (mode === OC_MODE_ADVANCED
    && ranges?.tempLimitC?.units === 'C'
    && runtimeSettings.tempLimitC === STD_TL_MAX_C
    && oldIgcl && typeof oldIgcl.isTempCapable === 'function') {
    let tempCapable = false;
    try { tempCapable = await oldIgcl.isTempCapable(deviceId); } catch { /* keep DriverStore ownership */ }
    if (tempCapable && Object.prototype.hasOwnProperty.call(allDriverstore, 'tempLimitC')) {
      extended.tempLimitC = allDriverstore.tempLimitC;
      delete allDriverstore.tempLimitC;
    }
  }
  // M41: keep fan/VF writes after the extended W/C phase. The driver has
  // different ownership/order rules for those controls in Advanced mode.
  const hasExtendedControls = mode === OC_MODE_ADVANCED && Object.keys(extended).length > 0;
  const fanKeys = new Set(['fanMode', 'fanCurve', 'fixedFanPct', 'vfCurve', 'vfCurveResetToDefault', 'vfCurveBaseline', 'vfCurveStockReference']);
  const driverstore = {};
  const postFanDriverstore = {};
  for (const [key, value] of Object.entries(allDriverstore)) {
    if (hasExtendedControls && fanKeys.has(key)) postFanDriverstore[key] = value;
    else driverstore[key] = value;
  }
  const perControl = {};

  const applyDriverstore = async (controls) => {
    if (Object.keys(controls).length === 0) return;
    log(`[apply] driverstore controls: [${Object.keys(controls).join(', ')}] (single attempt)`);
    const out = await applyOnce({ backend, deviceId, settings: controls, opts, log });
    Object.assign(perControl, out.result.perControl);

    const candidates = Object.keys(controls).filter((k) => isMomentaryLieCandidate(perControl[k]));
    if (candidates.length > 0) {
      log(`[apply] delayed re-read for [${candidates.join(', ')}] after ${delayedVerifyMs} ms (the momentary-lie guard)`);
      await sleep(delayedVerifyMs);
      let state = null;
      try { state = await backend.getCurrentSettings(deviceId); } catch { /* degraded re-read */ }
      if (state) {
        for (const key of candidates) {
          const wanted = controls[key];
          const got = state[key];
          if (typeof wanted === 'number' && typeof got === 'number' && nearlyEqual(got, wanted)) {
            log(`[apply] delayed re-read MATCHED ${key} (${got}) - write persisted`);
            perControl[key] = { ok: true, readBackEqual: true };
          }
        }
      }
    }
  };

  const activeLock = settings.gpuLock
    && (settings.gpuLock.voltageV !== 0 || settings.gpuLock.freqMhz !== 0);
  let lockPriorVoltage = null;
  if (activeLock && !negativeAlchemistVoltage && !nonNegativeAlchemistVoltage && sysmanPowerLimits) {
    // Establish the legacy Sysman state before touching the lock. This keeps
    // a lock-only request from landing while an unknown Sysman undervolt may
    // still be active underneath it.
    lockPriorVoltage = await readSysmanVoltageOffset(sysmanPowerLimits, deviceId, physicalTarget);
    if (lockPriorVoltage.ok !== true) {
      return {
        result: {
          ok: false,
          perControl: {
            gpuLock: {
              ok: false,
              errorCode: lockPriorVoltage.errorCode ?? 'unavailable',
              message: lockPriorVoltage.message ?? 'a readable Sysman voltage state is required before GPU lock can be applied',
            },
          },
          pl2Note: null,
        },
        attempts: 1,
      };
    }
  }

  // A non-negative V-unit request is owned by the canonical IGCL writer.
  // Clear a stale legacy Sysman undervolt BEFORE that write: on drivers (and
  // in the mock's shared state mirror) a later Sysman zero-clear can otherwise
  // overwrite the positive IGCL value that just applied.
  let sysmanVoltageCleanupFailure = null;
  if (nonNegativeAlchemistVoltage && !zeroAlchemistVoltage) {
    const clear = await ensureSysmanVoltageOffsetZero(sysmanPowerLimits, deviceId, physicalTarget, opts, { sleep, log });
    if (!clear.ok) sysmanVoltageCleanupFailure = clear;
    log(clear.ok
      ? '[apply] Sysman voltage was verified at 0 V before the positive IGCL voltage request'
      : `[apply] Sysman voltage zero-clear did not verify (${clear.message}) - the IGCL voltage write is blocked`);
  }

  // A zero request resets both writers. The IGCL clear is verified before
  // the Sysman clear is attempted; either failure remains visible to callers.
  if (zeroAlchemistVoltage) {
    const igclClear = await clearIgclVoltageOffset(backend, deviceId, opts, log);
    const sysmanClear = igclClear.stateMayHaveChanged === true
      ? { ok: false, errorCode: 'dependency-failed', message: 'Sysman voltage clear skipped because the IGCL clear left uncertain state.' }
      : await ensureSysmanVoltageOffsetZero(sysmanPowerLimits, deviceId, physicalTarget, opts, { sleep, log });
    if (igclClear.ok && sysmanClear.ok) {
      perControl.gpuVoltOffsetV = { ok: true, readBackEqual: true };
    } else {
      const failures = [igclClear, sysmanClear].filter((result) => !result.ok);
      perControl.gpuVoltOffsetV = {
        ok: false,
        errorCode: failures[0].errorCode,
        message: `${failures.map((result) => result.message).join('; ')}${igclClear.ok ? ' The IGCL voltage offset was cleared first; driver state may have changed. Refresh before another apply.' : ''}`,
        ...(igclClear.ok || failures.some((result) => result.stateMayHaveChanged === true) ? { stateMayHaveChanged: true } : {}),
      };
    }
  }

  const driverstoreForApply = sysmanVoltageCleanupFailure || zeroAlchemistVoltage
    ? Object.fromEntries(Object.entries(driverstore).filter(([key]) => key !== 'gpuVoltOffsetV'))
    : driverstore;
  if (sysmanVoltageCleanupFailure) perControl.gpuVoltOffsetV = sysmanVoltageCleanupFailure;
  await applyDriverstore(driverstoreForApply);

  // Some Alchemist driver packages expose the Celsius control in the V2
  // capability table but refuse the actual V2 write. Give that failed
  // Celsius transaction one identity-bound fallback through the bundled
  // runtime before surfacing the refusal. Successful V2 writes and every
  // other control keep their original single-attempt path.
  if (Object.prototype.hasOwnProperty.call(driverstore, 'tempLimitC')
    && perControl.tempLimitC?.ok !== true
    && perControl.tempLimitC?.errorCode === 'io-failed'
    && oldIgcl
    && typeof oldIgcl.isTempCapable === 'function'
    && typeof oldIgcl.setTempLimitC === 'function') {
    let tempCapable = false;
    try { tempCapable = await oldIgcl.isTempCapable(deviceId); } catch { /* keep the V2 refusal */ }
    if (tempCapable) {
      const legacy = await oldIgcl.setTempLimitC(driverstore.tempLimitC, deviceId, deviceKey, physicalTarget);
      if (legacy?.ok === true) perControl.tempLimitC = legacy;
    }
  }

  if (activeLock && !negativeAlchemistVoltage && !nonNegativeAlchemistVoltage && sysmanPowerLimits) {
    // Lock-only payloads also have to remove a legacy Sysman undervolt. Do
    // not claim the lock is clean when the prior Sysman state cannot be read;
    // that would leave an unknown voltage writer active underneath the lock.
    if (lockPriorVoltage.offsetV < -0.0005) {
      const clear = await setSysmanVoltageOffsetWithRetry(
        sysmanPowerLimits,
        0,
        deviceId,
        physicalTarget,
        opts.waiverAccepted === true,
        { sleep, log },
      );
      if (!verifiedVoltageResult(clear, 0)) {
        perControl.gpuLock = { ok: false, errorCode: clear.errorCode ?? 'io-failed', message: clear.message ?? 'the Sysman voltage offset could not be cleared while GPU lock is active', ...(clear.stateMayHaveChanged === true ? { stateMayHaveChanged: true } : {}) };
      }
    }
  } else if (negativeAlchemistVoltage) {
    const wantedOffsetV = Math.max(ALCHEMIST_NEGATIVE_VOLT_OFFSET_MIN_V, settings.gpuVoltOffsetV);
    const lock = settings.gpuLock;
    const lockNonZero = lock && (lock.voltageV !== 0 || lock.freqMhz !== 0);
    if (lockNonZero) {
      // A non-zero GPU lock owns the frequency/voltage pair. Clear any stale
      // Sysman undervolt instead of applying the negative request after the
      // backend has normalized the lock payload to zero offsets.
      const prior = await readSysmanVoltageOffset(sysmanPowerLimits, deviceId, physicalTarget);
      const clear = await setSysmanVoltageOffsetWithRetry(
        sysmanPowerLimits,
        0,
        deviceId,
        physicalTarget,
        opts.waiverAccepted === true,
        { sleep, log },
      );
      if (clear.ok !== true || (clear.offsetV !== undefined && !verifiedVoltageResult(clear, 0))) {
        perControl.gpuVoltOffsetV = { ok: false, errorCode: clear.errorCode ?? 'io-failed', message: clear.message ?? 'the Sysman voltage offset could not be cleared while GPU lock is active', ...(clear.stateMayHaveChanged === true ? { stateMayHaveChanged: true } : {}) };
      } else {
        perControl.gpuVoltOffsetV = { ok: true, readBackEqual: true };
      }
      if (prior.ok === false && clear.ok !== true) {
        log(`[apply] negative Alchemist voltage skipped because GPU lock is active and the stale Sysman offset could not be cleared (${prior.message ?? prior.errorCode ?? 'unavailable'})`);
      }
    } else {
      const igclClear = typeof sysmanPowerLimits?.setVoltageOffset === 'function'
        ? await clearIgclVoltageOffset(backend, deviceId, opts, log)
        : { ok: true };
      if (!igclClear.ok) {
        perControl.gpuVoltOffsetV = igclClear;
        log(`[apply] negative Sysman voltage write blocked because the IGCL clear did not verify (${igclClear.message})`);
      } else {
        const result = await setSysmanVoltageOffsetWithRetry(
          sysmanPowerLimits,
          wantedOffsetV,
          deviceId,
          physicalTarget,
          opts.waiverAccepted === true,
          { sleep, log },
        );
        if (verifiedVoltageResult(result, wantedOffsetV)) {
          // The cap is a NOTE on a successful write, never a failure: the
          // request was reduced to the Alchemist apply-path floor.
          const floorNote = wantedOffsetV !== settings.gpuVoltOffsetV
            ? `requested ${settings.gpuVoltOffsetV.toFixed(3)} V, applied ${wantedOffsetV.toFixed(3)} V (the Alchemist apply-path floor)`
            : null;
          perControl.gpuVoltOffsetV = { ok: true, readBackEqual: true, ...(floorNote ? { message: floorNote } : {}) };
          if (floorNote) log(`[apply] negative Alchemist voltage was capped: ${floorNote}`);
        } else {
          // The Sysman setter may already carry the driver-uncertain warning
          // (sysman_voltage partial_failure). Append only the cleared-first
          // fact in that case so "state may have changed" appears once; the
          // native twin is services.rs::igcl_cleared_note.
          const detail = result?.message ?? 'the Sysman voltage offset setter did not return an exact finite read-back';
          const cleared = typeof sysmanPowerLimits?.setVoltageOffset === 'function';
          perControl.gpuVoltOffsetV = {
            ok: false,
            errorCode: result?.errorCode ?? 'io-failed',
            message: `${detail}${cleared ? (/state may have changed.*refresh/i.test(detail) ? ' The IGCL voltage offset was cleared first.' : ' The IGCL voltage offset was cleared first; driver state may have changed. Refresh before another apply.') : ''}`,
            ...(result?.stateMayHaveChanged === true || cleared ? { stateMayHaveChanged: true } : {}),
          };
        }
      }
    }
  }

  if (Object.keys(extended).length > 0) {
    log(`[apply] extended controls: [${Object.keys(extended).join(', ')}] via the bundled 2023 IGCL runtime`);
    const missingLegacyTarget = typeof deviceKey !== 'string' && deviceId != null && deviceId !== 0;
    // M41: deterministic Acer-compatible order - temperature before power,
    // independent of payload key insertion order.
    const extendedEntries = ['tempLimitC', 'powerLimitW']
      .filter((key) => Object.prototype.hasOwnProperty.call(extended, key))
      .map((key) => [key, extended[key]]);
    for (const [key, value] of extendedEntries) {
      // M45: a secondary device must carry the physical PCI/BDF proof
      // derived by physicalTargetOf(). Never let a missing legacy identity
      // fall through to OldIgcl's primary-device behavior.
      if (missingLegacyTarget) {
        perControl[key] = {
          ok: false,
          errorCode: 'unsupported',
          message: 'extended power/temp limit cannot establish the requested PCI/BDF target with the bundled 2023 IGCL runtime',
        };
        continue;
      }
      // M21: the >315 sysman-PRIMARY gate - the V1 write must NEVER receive
      // a >315 value (oldIgcl.setPowerLimitW silent-clamps to
      // EXTENDED_PL_RANGE 315 and reports { ok: true, readBackEqual: true }
      // - the forbidden silent clamp). The >315 powerLimitW is SKIPPED here
      // entirely (perControl.powerLimitW stays undefined - the sysman
      // companion block below fills it with the sysman verdict). tempLimitC
      // keeps the V1 path (the 115 C ceiling is unchanged).
      if (key === 'powerLimitW' && value > EXTENDED_PL_MAX_W) continue;
      // M17d (step-4 N2): a NULL oldIgcl must never throw (the advanced-
      // mode + null-oldIgcl construct would TypeError on setPowerLimitW,
      // surfacing as 'apply threw: ...') - the honest per-control
      // 'unsupported' refusal, the same shape the runtime itself reports
      // when it cannot load.
      let per;
      if (oldIgcl && key === 'tempLimitC' && typeof oldIgcl.isTempCapable === 'function'
        && !(await oldIgcl.isTempCapable())) {
        per = { ok: false, errorCode: 'unsupported', message: EXTENDED_UNAVAILABLE_MSG };
      } else if (oldIgcl) {
        per = key === 'powerLimitW'
          ? await oldIgcl.setPowerLimitW(value, deviceId, deviceKey, physicalTarget)
          : await oldIgcl.setTempLimitC(value, deviceId, deviceKey, physicalTarget);
      } else {
        per = { ok: false, errorCode: 'unsupported', message: EXTENDED_UNAVAILABLE_MSG };
      }
      // M180/M181/M182/M185: OldIgcl owns the bundled setter. Its V1
      // temperature getter is not authoritative when it reports the stock
      // sentinel, so the active identity-routed getter is probed below. A
      // finite native result is authoritative, including stock 90 C: a
      // persistent finite mismatch means the requested value was not
      // verified and must remain an honest failure. Only zero/null remains
      // explicitly unavailable after the bounded retry.
      const hasBundledReadBack = per && Object.prototype.hasOwnProperty.call(per, 'readBackValue');
      const bundledReadBack = hasBundledReadBack
        && typeof per.readBackValue === 'number'
        && Number.isFinite(per.readBackValue)
        && per.readBackValue > 0;
      const markReadBackUnavailable = (result, sentinel = null) => {
        const marked = { ok: true, readBackEqual: true };
        Object.defineProperty(marked, 'readBackUnavailable', {
          value: true,
          enumerable: false,
          configurable: true,
        });
        if (sentinel !== null && sentinel !== undefined) {
          Object.defineProperty(marked, 'readBackSentinel', {
            value: sentinel,
            enumerable: false,
            configurable: true,
          });
        }
        return marked;
      };
      if (key === 'tempLimitC') {
        const bundledMatches = bundledReadBack && nearlyEqual(per.readBackValue, value);
        if (!bundledMatches) {
          // A successful setter can be followed by a zero/null or stock-90
          // bundled read-back on Alchemist. Probe the identity-routed legacy
          // getter when available; it is authoritative when it reports the
          // requested value and a stock 90 C result is only a sentinel for an
          // extended request.
          const looksLikeReadBackFailure = per?.readBackUnavailable === true
            || Object.prototype.hasOwnProperty.call(per ?? {}, 'readBackSentinel')
            || Object.prototype.hasOwnProperty.call(per ?? {}, 'readBackValue')
            || /read-back/i.test(String(per?.message ?? ''));
          const canProbeLegacy = (typeof backend?.getExtendedTemperatureLimitC === 'function'
            || typeof backend?.getCurrentSettings === 'function')
            && (per?.ok === true || (per?.ok === false
              && per?.errorCode === 'io-failed' && per?.readBackEqual === false
              && looksLikeReadBackFailure));
          let legacyReadBack = null;
          if (canProbeLegacy) {
            const readLegacy = async () => {
              try {
                if (typeof backend?.getExtendedTemperatureLimitC === 'function') {
                  return await backend.getExtendedTemperatureLimitC(deviceId);
                }
                return (await backend.getCurrentSettings(deviceId))?.tempLimitC ?? null;
              } catch { return null; }
            };
            legacyReadBack = await readLegacy();
            // The legacy getter can briefly expose the stock/zero sentinel
            // while the accepted V1 write settles. Retry once after the same
            // bounded verification delay used by the native writer. A second
            // sentinel remains explicitly unavailable; it never becomes a
            // guessed success.
            const legacySentinel = legacyReadBack === null
              || (typeof legacyReadBack === 'number' && Number.isFinite(legacyReadBack)
                && (legacyReadBack <= 0 || legacyReadBack === DRIVER_TEMP_LIMIT_MAX_C));
            if (legacySentinel) {
              await sleep(delayedVerifyMs);
              const delayedLegacyReadBack = await readLegacy();
              if (!(delayedLegacyReadBack === null
                || (typeof delayedLegacyReadBack === 'number' && Number.isFinite(delayedLegacyReadBack)
                  && (delayedLegacyReadBack <= 0 || delayedLegacyReadBack === DRIVER_TEMP_LIMIT_MAX_C)))) {
                legacyReadBack = delayedLegacyReadBack;
              }
            }
          }
          const setterReadBackUnavailable = per?.ok === true
            && (per?.readBackUnavailable === true
              || Object.prototype.hasOwnProperty.call(per ?? {}, 'readBackSentinel'));
          if (setterReadBackUnavailable
            && typeof legacyReadBack === 'number' && Number.isFinite(legacyReadBack)
            && nearlyEqual(legacyReadBack, value)) {
            // A successful native write plus an identity-routed getter that
            // agrees is the strongest available verification. Preserve the
            // value while clearing the unavailable marker.
            per = { ok: true, readBackEqual: true, readBackValue: legacyReadBack };
          } else if (setterReadBackUnavailable) {
            // Old IGCL's setter is authoritative for Alchemist temperature
            // writes. Its bundled getter can return 88/90 or another stale
            // sentinel even after a successful 90–115 C write. Do not turn
            // that known non-authoritative surface into an artificial
            // out-of-range failure.
            per = markReadBackUnavailable(per, legacyReadBack ?? per?.readBackSentinel ?? null);
          } else if (typeof legacyReadBack === 'number' && Number.isFinite(legacyReadBack)
            && nearlyEqual(legacyReadBack, value)) {
            per = { ok: true, readBackEqual: true };
            Object.defineProperty(per, 'readBackValue', {
              value: legacyReadBack,
              enumerable: false,
              configurable: true,
            });
          } else if (typeof legacyReadBack === 'number' && Number.isFinite(legacyReadBack)
            && legacyReadBack === DRIVER_TEMP_LIMIT_MAX_C
            && value > DRIVER_TEMP_LIMIT_MAX_C
            && (per?.ok === true || per?.errorCode === 'io-failed')) {
            // The current IGCL V1 and V2 temperature getters both report the
            // driver's stock ceiling on the affected Alchemist package. The
            // bundled V1 setter can nevertheless return SUCCESS for an
            // extended request, leaving the control unchanged at 90 C. This
            // is a native capability refusal (confirmed by the direct V2
            // ERROR_CORE_OVERCLOCK_TEMPERATURE_OUTSIDE_RANGE probe), not an
            // unavailable getter and never a successful 104 C apply.
            per = {
              ok: false,
              errorCode: 'out-of-range',
              readBackEqual: false,
              capabilityCeiling: DRIVER_TEMP_LIMIT_MAX_C,
              readBackValue: legacyReadBack,
              message: `Intel graphics driver/runtime kept the temperature limit at ${legacyReadBack} °C; requested ${value} °C is refused by the active driver. Nothing was changed.`,
            };
          } else if (typeof legacyReadBack === 'number' && Number.isFinite(legacyReadBack)
            && legacyReadBack > 0
            && (per?.ok === true || per?.errorCode === 'io-failed')) {
            per = {
              ok: false,
              errorCode: 'io-failed',
              readBackEqual: false,
              readBackValue: legacyReadBack,
              message: `extended temperature limit: authoritative read-back ${legacyReadBack} != requested ${value}`,
            };
          } else {
            const stockSentinel = legacyReadBack === DRIVER_TEMP_LIMIT_MAX_C
              || (typeof legacyReadBack === 'number' && Number.isFinite(legacyReadBack) && legacyReadBack <= 0);
            const unavailable = legacyReadBack === null || !Number.isFinite(legacyReadBack);
            const bundledSentinel = per?.readBackUnavailable === true
              || !hasBundledReadBack
              || per?.readBackValue === 0
              || per?.readBackValue === DRIVER_TEMP_LIMIT_MAX_C;
            const extendedSentinel = value >= DRIVER_TEMP_LIMIT_MAX_C
              && (stockSentinel || (unavailable && bundledSentinel));
            if (extendedSentinel && (per?.ok === true || per?.errorCode === 'io-failed')) {
              per = markReadBackUnavailable(per, legacyReadBack ?? (hasBundledReadBack ? per.readBackValue : null));
            }
          }
        }
      }
      perControl[key] = per;
    }
    // M17d (Run E): the V1-path G2 mirror - the DriverStore runtime's own
    // applySettings clears the stale in-memory waiver flag when a write
    // answers waiver-not-set (igcl-backend.js + the mock mirror), but the
    // bundled 2023 runtime is a SEPARATE adapter whose waiver-not-set
    // answers never touched the backend flag. Without this routed-level
    // mirror the renderer's fresh-caps re-prompt (M4-D F5) is dead on every
    // V1-routed apply - the driver truth stays hidden behind a stale
    // "accepted" caps flag. restoreWaiverState(false) NEVER accepts
    // anything - it only clears the stale flag (re-acceptance still runs
    // through the explicit waiver-accept path).
    if (Object.values(perControl).some((p) => p?.errorCode === 'waiver-not-set')) {
      log('[apply] extended-path waiver-not-set - clearing the stale in-memory waiver flag (the V1-path G2 mirror)');
      try { await backend.restoreWaiverState(deviceId, false); } catch { /* best effort */ }
    }
  }
  await applyDriverstore(postFanDriverstore);


  // M17g: THE V2 COMPANION + the pl2Note (the PL2-on-advanced fix + the
  // PL1/PL2 read-out's tracking source). After BOTH routed blocks have
  // run + verified, the companion issues ONE best-effort V2 write of the
  // same value so the burst (PL2) domain follows the advanced-mode apply
  // (the V1 write sets PL1 only - the 180 W mystery). The pl2Note rides
  // the envelope for EVERY W-unit powerLimitW apply in BOTH modes:
  //   - STOCK: the primary V2 write's verdict is the note ('landed: true' -
  //     both limits landed per the stock-path behavior; the perControl
  //     ok already verified it). The companion NEVER fires in stock mode
  //     (the driverstore block itself wrote the value - a perControl-only
  //     gate would fire a REDUNDANT second V2 write on every stock apply);
  //   - ADVANCED: the companion verdict (landed / refused -> the ceiling
  //     note with ceilingW = the DriverStore ceiling).
  // The emission gate is precise: ONLY when `typeof settings.powerLimitW
  // === 'number'` AND the units gate holds (the mirror of the sysman gate
  // below - the b580 percent device never emits) AND the IGCL write
  // verified (a failed PL1 write never lands a companion write that leaves
  // the pair inconsistent, and never feeds a dishonest '(set)').
  // THE ORDER IS PINNED: the V2 companion runs FIRST, the M17f sysman
  // companion SECOND (both best-effort, both write the same burst value;
  // the sysman's sustained write is idempotent with the V1 write - either
  // order is correct, one is pinned so the implementer never invents a
  // dependency).
  const plUnits = ranges?.powerLimitW?.units;
  const wUnits = plUnits === undefined || plUnits === 'W';
  let pl2Note = null;
  if (typeof settings.powerLimitW === 'number' && wUnits && perControl.powerLimitW?.ok === true) {
    if (extended.powerLimitW !== undefined) {
      // ADVANCED: the V2 companion (the gate rides ALL FOUR apply paths
      // for free: in-process runApply, the elevated worker, boot,
      // profile). POWERLIMIT-ONLY - tempLimitC never rides the companion.
      // The note is built in the PINNED shape order ({ landed, ceilingW?,
      // valueW } - round-2 N2) so the envelope pins can deepEqual it.
      const verdict = await runV2Companion({ backend, deviceId, requestedW: settings.powerLimitW, opts, log, limitsKey });
      pl2Note = { landed: verdict.landed, ...(verdict.ceilingW !== undefined ? { ceilingW: verdict.ceilingW } : {}), valueW: settings.powerLimitW };
    } else {
      // STOCK: the primary V2 write's verdict (the perControl ok already
      // verified it - both limits landed per the stock-path behavior).
      pl2Note = { landed: true, valueW: settings.powerLimitW };
    }
  }

  // M17f: THE SYSMAN COMPANION - after BOTH routed paths (the driverstore
  // V2 write + the extended V1 write) have run + verified, sync the PL2
  // burst domain. Gated on the IGCL power-limit control's VERIFIED result:
  // a failed PL1 write must never land a sysman burst write that leaves the
  // pair inconsistent (burst = the request while sustained stayed). The
  // companion is best-effort - it never touches perControl (the IGCL
  // read-back stays the canonical verification; a sysman failure is logged,
  // never a failed apply).
  // M17f (step-4 S1): the companion is UNITS-GATED on the REAL path too
  // (the mock seam's percent gate mirrors this) - the sysman layer reads +
  // writes WATTS regardless of the IGCL units, so a PERCENT-unit PL apply
  // (Battlemage: the '100 %' slider) must NEVER land a 100 W absolute
  // zesPowerSetLimits that could lower the enforced limit below stock
  // while the verdict logs 'verified'. SKIP when the units are DEFINED and
  // NOT 'W'; the IGCL write itself still verifies via its read-back.
  // M17n (round-1 S6): the runSysmanCompanion SIGNATURE EXTENSION - the
  // clamp deps (backend, deviceId, limitsKey) + the clampAdvanced gate
  // (the V1-call pin's domain) + the note-or-null return the block folds
  //   in: the V2-CLAMP verdict (the instant 'not-ready' trigger) REPLACES
  //   any earlier note - incl. the M17g refused note, which the clamp's
  //   landed note supersedes (the precedence pinned); the ready case's
  //   { landed: true, valueW: requested } is the shape the note already
  //   carries (a no-op replace); null = the M17f log-only classes (the note
  //   stays untouched).
  //   M17n ROUND-2 S1: the clamp branch gains the oldIgcl seam - the
  //   both-limits V2 clamp write overwrites PL1, so the branch RE-APPLIES
  //   the V1 (oldIgcl.setPowerLimitW(requestedW)) after the clamp; the
  //   re-V1 failure degrades the note to the honest { landed: false }.
  // M21 (the >315 sysman-PRIMARY case): the fire-gate becomes
  // `typeof settings.powerLimitW === 'number' && sysmanPowerLimits &&
  // wUnits` with the V1-ok requirement applying ONLY to <=315. For a
  // >315 powerLimitW (sysmanPrimary - the V1 write was SKIPPED above, so
  // perControl.powerLimitW is undefined) the sysman write IS the PRIMARY
  // write and its verdict IS the perControl: landed -> { ok: true,
  // readBackEqual: true }; landed:false -> { ok: false, errorCode, message
  // } from the extended contract; sysmanPowerLimits absent -> the honest
  // { ok: false, errorCode: 'unsupported', message: EXTENDED_UNAVAILABLE_MSG
  // } (state UNTOUCHED - never a clamp). THE pl2Note FOLD GATE (R4-F3):
  // the fold discriminates SHAPES, not modes - the SUCCESS shape
  // ({ landed: true, valueW } - incl. the clamp verdict
  // { landed: true, ceilingW, valueW, requestedW }) folds in ALL modes;
  // the ERRORCODE-LESS { landed: false } clamp-failure verdict folds in ALL
  // modes; ONLY the NEW errorCode-bearing { landed: false, errorCode,
  // message } shapes fold when extended.powerLimitW > EXTENDED_PL_MAX_W (a
  // <=315 errorCode-bearing failure class leaves the pl2Note UNTOUCHED -
  // the STOCK not-ready pin keeps { landed: true, valueW }).
  const sysmanPrimary = mode !== OC_MODE_STOCK
    && isSysmanPrimaryPowerRequest(settings, ranges, sysmanPowerLimits);
  if (sysmanPrimary) {
    if (sysmanPowerLimits && wUnits) {
      const sysmanNote = await runSysmanCompanion({
        sysmanPowerLimits,
        requestedW: settings.powerLimitW,
        log,
        backend,
        deviceId,
        deviceKey,
        physicalTarget,
        limitsKey,
        clampAdvanced: false, // >315 NEVER fires the V2-CLAMP (it would silently reduce to 252)
        extendedW: true,
        sysmanPrimary: true,
        oldIgcl,
        sleep,
        delayedVerifyMs,
      });
      if (sysmanNote?.landed === true) {
        perControl.powerLimitW = { ok: true, readBackEqual: true };
      } else if (sysmanNote) {
        perControl.powerLimitW = { ok: false, errorCode: sysmanNote.errorCode ?? 'io-failed', message: sysmanNote.message ?? 'the sysman power-limit write did not land' };
      } else {
        perControl.powerLimitW = { ok: false, errorCode: 'io-failed', message: 'the sysman power-limit write did not land' };
      }
      // The fold: EVERY sysmanPrimary shape folds (the sysman verdict owns
      // the note + the perControl for >315).
      if (sysmanNote) pl2Note = sysmanNote;
    } else if (!sysmanPowerLimits) {
      // The honest capability refusal - never a clamp, state untouched.
      perControl.powerLimitW = { ok: false, errorCode: 'unsupported', message: EXTENDED_UNAVAILABLE_MSG };
      log(`[apply] sysman companion: >${EXTENDED_PL_MAX_W} W requested but the sysman layer is ABSENT - the honest 'unsupported' refusal (never a silent clamp)`);
    }
  } else if (typeof settings.powerLimitW === 'number' && perControl.powerLimitW?.ok === true && sysmanPowerLimits && wUnits) {
    const sysmanNote = await runSysmanCompanion({
      sysmanPowerLimits,
      requestedW: settings.powerLimitW,
      log,
      backend,
      deviceId,
      deviceKey,
      physicalTarget,
      limitsKey,
      // M21: the clampAdvanced computation is PINNED (R2-F3): the V2-CLAMP
      // fires ONLY for an extended control AT OR BELOW the V1 write range
      // (extended.powerLimitW <= EXTENDED_PL_MAX_W) - the >315 case NEVER
      // fires it (a persistent >315 not-ready must refuse honestly, never
      // a silent 252).
      clampAdvanced: extended.powerLimitW !== undefined && extended.powerLimitW <= EXTENDED_PL_MAX_W,
      extendedW: extended.powerLimitW !== undefined,
      sysmanPrimary: false,
      oldIgcl,
      sleep,
      delayedVerifyMs,
    });
    // THE pl2Note FOLD GATE (M21): the SUCCESS shape + the ERRORCODE-LESS
    // failure shape fold in ALL modes; an errorCode-bearing failure class
    // (the M21 extension) leaves the pl2Note UNTOUCHED for <=315 (this
    // branch is unreachable for >315 - the sysmanPrimary branch owns it).
    if (sysmanNote && (sysmanNote.landed === true || sysmanNote.errorCode === undefined)) pl2Note = sysmanNote;
  } else if (typeof settings.powerLimitW === 'number' && perControl.powerLimitW?.ok === true && sysmanPowerLimits && plUnits !== 'W') {
    log(`[apply] sysman companion: SKIPPED - the powerLimitW units are '${plUnits}' (the sysman layer is W-only; the percent apply stays IGCL-verified)`);
  }

  const ok = Object.keys(perControl).length === 0
    ? true
    : Object.values(perControl).every((p) => p.ok === true);
  return { result: { ok, perControl, pl2Note }, attempts: 1 };
}

/**
 * Full in-process apply (the elevated path / the apply-worker): clamp to the
 * capability ranges, run the routed core, then read the fresh device state
 * for the caller (the renderer refreshes from it; IGS may change OC state
 * between runs). Electron-free.
 * @param {{
 *   backend: import('./backend/backend.interface.js').IOCBackend,
 *   oldIgcl: object,
 *   deviceId: number,
 *   settings: Record<string, unknown>,
 *   opts?: Record<string, unknown>,
 *   log?: (s: string) => void,
 *   delayedVerifyMs?: number,
 *   sleep?: (ms: number) => Promise<void>,
 *   ocMode?: string | null, // M17d (Run D): the OC mode the apply runs under
 *                           // (the same value the caller's ocModeRefusal
 *                           // received) - threaded into splitByRuntime via
 *                           // applySettingsRouted (the V1-call pin)
 *   sysmanPowerLimits?: object | null, // M17f: the sysman PL2 companion
 *                           // consumer - forwarded to applySettingsRouted
 * }} deps
 * @returns {Promise<{ result: { ok: boolean, perControl: Record<string, unknown> }, state: object | null }>}
 */
export async function executeApply({ backend, oldIgcl, deviceId, deviceKey: expectedDeviceKey = null, physicalTarget = null, settings, opts = {}, log = () => {}, delayedVerifyMs, sleep, ocMode = null, sysmanPowerLimits = null }) {
  if (typeof backend.assertDeviceTarget === 'function' && typeof expectedDeviceKey === 'string') {
    await backend.assertDeviceTarget(deviceId, expectedDeviceKey, physicalTarget);
  }
  const caps = await backend.getCapabilities(deviceId);
  let profileStockReset = false;
  if (settings?.vfCurveProfileStock === true) {
    if (opts.profileApply !== true) {
      let state = null;
      try { state = await backend.getCurrentSettings(deviceId); } catch { /* honest null */ }
      return { result: { ok: false, perControl: { vfCurve: {
        ok: false, errorCode: 'invalid-argument', message: 'The saved STOCK VF intent is only valid when loading a profile.',
      } } }, state };
    }
    if (!isBattlemageGpuName(caps?.deviceName, caps)) {
      let state = null;
      try { state = await backend.getCurrentSettings(deviceId); } catch { /* honest null */ }
      return { result: { ok: false, perControl: { vfCurve: {
        ok: false, errorCode: 'unsupported', message: 'This profile requests a Battlemage STOCK VF reset, which this GPU does not support.',
      } } }, state };
    }
    if (hasScalarCoreOffsets(settings)) {
      let state = null;
      try { state = await backend.getCurrentSettings(deviceId); } catch { /* honest null */ }
      return { result: { ok: false, perControl: { vfCurve: {
        ok: false, errorCode: 'invalid-argument', message: 'A STOCK VF profile cannot include nonzero core offsets.',
      } } }, state };
    }
    let state = null;
    try { state = await backend.getCurrentSettings(deviceId); } catch { /* honest null */ }
    if (!isValidNativeVfCurve(state?.vfCurveDefault, caps?.vfCurveRange)) {
      return { result: { ok: false, perControl: { vfCurve: {
        ok: false, errorCode: 'readback-unverified', message: 'The driver STOCK VF curve could not be read and verified. No profile settings were written.',
      } } }, state };
    }
    settings = {
      ...settings,
      vfCurve: state.vfCurveDefault.map((point) => ({ voltageV: point.voltageV, freqMhz: point.freqMhz })),
      vfCurveResetToDefault: true,
    };
    delete settings.vfCurveProfileStock;
    profileStockReset = true;
  }
  // Repair the old scalar-profile capture before splitting runtime phases.
  // Genuine custom curves and malformed references retain their normal guards.
  if (opts.profileApply === true && isBattlemageGpuName(caps?.deviceName, caps)
    && validateSettingsPayload(settings)
    && isValidNativeVfCurve(settings.vfCurveStockReference, caps?.vfCurveRange)) {
    settings = repairLegacyScalarProfile(settings);
  }
  // M30: an OS-only inventory entry is a valid read/telemetry target but is
  // never a write target. This guard sits before Sysman/IGCL routing so a
  // profile, tray apply, boot apply, or elevated worker cannot touch a
  // different adapter as a fallback.
  if (caps?.overclockingSupported === false) {
    const perControl = {};
    for (const key of Object.keys(settings ?? {})) {
      perControl[key] = { ok: false, errorCode: 'unsupported', message: 'overclocking is not supported on this GPU' };
    }
    let state = null;
    try { state = await backend.getCurrentSettings(deviceId); } catch { /* honest null */ }
    return { result: { ok: Object.keys(perControl).length === 0, perControl }, state };
  }
  // Direct callers (including the elevated worker) must receive the same
  // explicit Stock/Advanced refusal as the IPC/profile entry points. Keep
  // the null mode legacy path unchanged: older callers intentionally use the
  // threshold split without a persisted mode.
  if (ocMode === OC_MODE_STOCK || ocMode === OC_MODE_ADVANCED) {
    const modeRefusal = ocModeRefusal(ocMode, settings, caps?.ranges ?? null, caps);
    if (modeRefusal) {
      const perControl = refusalPerControl(modeRefusal);
      let state = null;
      try { state = await backend.getCurrentSettings(deviceId); } catch { /* degraded */ }
      return { result: { ok: false, perControl }, state };
    }
  }
  // M50: OldIgcl can select a unique legacy handle from the PNP vendor/device
  // pair even when Windows cannot provide a usable BDF (-1:-1.-1 on some
  // Intel runtimes). Prefer the exact PCI/BDF key, then pass the durable PNP
  // key; never fall back to an unkeyed primary handle for a proven target.
  const deviceKey = typeof physicalTarget?.legacyDeviceKey === 'string'
    ? physicalTarget.legacyDeviceKey
    : typeof physicalTarget?.pnpDeviceId === 'string' && physicalTarget.pnpDeviceId.length > 0
      ? `pnp:${physicalTarget.pnpDeviceId}`
      : typeof expectedDeviceKey === 'string' && expectedDeviceKey.length > 0
        ? expectedDeviceKey
        : null;
  const sysmanPrimaryRequest = isSysmanPrimaryPowerRequest(settings, caps.ranges, sysmanPowerLimits);
  const clampRanges = opts.profileApply === true || sysmanPrimaryRequest
    ? extendedRangesFor(caps)
    : caps.ranges;
  // Real Alchemist drivers often report the IGCL voltage range with a
  // non-negative floor even though the working legacy Sysman target API can
  // accept negative offsets. Give the routed negative path its explicit
  // canonical floor before clampAndSnap; Battlemage percent units do not
  // enter this branch.
  const effectiveClampRanges = caps.ranges?.gpuVoltOffsetV?.units === 'V'
    ? {
        ...clampRanges,
        gpuVoltOffsetV: {
          ...clampRanges.gpuVoltOffsetV,
          min: ALCHEMIST_NEGATIVE_VOLT_OFFSET_MIN_V,
        },
      }
    : clampRanges;
  const capabilityRefusal = tempCapabilityRefusal(settings, clampRanges);
  const capabilityControls = capabilityRefusal?.controls ?? [];
  const capabilityPerControl = capabilityRefusal
    ? tempCapabilityPerControl(capabilityRefusal)
    : {};
  const capabilityRoutedSettings = capabilityControls.length > 0
    ? Object.fromEntries(Object.entries(settings).filter(([key]) => !capabilityControls.includes(key)))
    : settings;
  // M3-C/M46: the runtime-write capability is independent from the
  // mode-selected display ranges. An installed DLL can still fail ctlInit
  // with ERROR_KMD_CALL; values above the DriverStore ceiling refuse before
  // any clamp, while in-range values remain writable through the normal
  // DriverStore path. M47 exempts only a W-unit Sysman-primary >315 W value.
  const runtimeCapable = oldIgcl
    ? await oldIgcl.isCapable()
    : caps.extendedRanges === true;
  const unavailable = extendedUnavailableRefusal(
    capabilityRoutedSettings,
    { ...caps, extendedRanges: runtimeCapable },
    sysmanPowerLimits,
  );
  const unavailableControls = unavailable?.controls ?? [];
  // A mixed payload may contain a Sysman-primary power control alongside a
  // V1-only control. Refuse only unavailable controls and still route the
  // controls whose writer is available; an all-refused payload is a no-op.
  const refusedControls = [...new Set([...capabilityControls, ...unavailableControls])];
  const routedSettings = refusedControls.length > 0
    ? Object.fromEntries(Object.entries(capabilityRoutedSettings).filter(([key]) => !unavailableControls.includes(key)))
    : capabilityRoutedSettings;
  if (Object.keys(routedSettings).length === 0 && (capabilityRefusal || unavailableControls.length > 0)) {
    const perControl = {
      ...capabilityPerControl,
      ...(unavailable ? extendedUnavailablePerControl(unavailable.controls) : {}),
    };
    log(`[apply] capability refusal: ${Object.keys(perControl).join(', ')} - nothing applied`);
    let state = null;
    try { state = await backend.getCurrentSettings(deviceId); } catch { /* degraded */ }
    return withCapabilityFlags({
      result: { ok: false, perControl },
      state,
      ...(unavailable ? { extendedUnavailable: true } : {}),
    });
  }
  const partialUnavailable = unavailableControls.length > 0;
  const partialCapability = capabilityControls.length > 0;
  if (partialUnavailable) {
    log(`[apply] mixed extended capability: routing available controls; refusing unavailable controls (${unavailableControls.join(', ')})`);
  }
  if (partialCapability) {
    log(`[apply] mixed capability ceiling: routing available controls; refusing ${capabilityControls.join(', ')}`);
  }
  // The pre-clamp voltage request, kept so a request the Alchemist
  // apply-path floor reduces can report the honest requested/applied pair
  // (a successful write WITH a note, never a failure).
  const requestedVoltOffsetV = typeof routedSettings.gpuVoltOffsetV === 'number'
    && Number.isFinite(routedSettings.gpuVoltOffsetV)
    ? routedSettings.gpuVoltOffsetV
    : null;
  const clamped = {};
  for (const [key, value] of Object.entries(routedSettings)) {
    if (value === null || value === undefined) continue;
    const range = effectiveClampRanges[key];
    clamped[key] = range && typeof value === 'number'
      ? clampAndSnap(value, range)
      : value;
  }
  // A stock-intent profile can be loaded while a different scalar profile is
  // active. Clear both Battlemage core offsets first when this profile
  // explicitly records them at zero, so the native VF reset is not rejected
  // by the driver's shared tuning-surface dependency check.
  if (profileStockReset && clamped.gpuFreqOffsetMhz === 0 && clamped.gpuVoltOffsetV === 0) {
    const clear = await applyOnce({ backend, deviceId, settings: { gpuFreqOffsetMhz: 0, gpuVoltOffsetV: 0 }, opts, log });
    const clearPerControl = clear.result?.perControl ?? {};
    if (['gpuFreqOffsetMhz', 'gpuVoltOffsetV'].some((key) => clearPerControl[key]?.ok !== true
      || clearPerControl[key]?.readBackEqual !== true)) {
      let state = null;
      try { state = await backend.getCurrentSettings(deviceId); } catch { /* degraded */ }
      return withCapabilityFlags({
        result: {
          ok: false,
          perControl: {
            ...clearPerControl,
            vfCurve: {
              ok: false,
              errorCode: 'dependency-failed',
              message: 'The saved STOCK VF curve was not restored because both core offsets could not first be verified at zero.',
            },
          },
        },
        state,
      });
    }
  }
  // If the real bundled runtime is installed but cannot initialize, keep
  // Advanced active for the UI while routing <=252 W / <=90 C through
  // DriverStore. A Sysman-primary >315 W request stays Advanced so the
  // existing primary split can reach Sysman instead of being forced Stock.
  // Test/null adapters without an installation seam retain the explicit
  // unsupported V1 result rather than silently changing semantics.
  const routeMode = ocMode === OC_MODE_ADVANCED
    && oldIgcl
    && runtimeCapable === false
    && !sysmanPrimaryRequest
    && typeof oldIgcl.isAvailable === 'function'
    && oldIgcl.isAvailable() === true
    ? OC_MODE_STOCK
    : ocMode;
  const out = await applySettingsRouted({ backend, oldIgcl, deviceId, deviceKey, physicalTarget, settings: clamped, opts, log, delayedVerifyMs, sleep, ranges: effectiveClampRanges, mode: routeMode, sysmanPowerLimits, limitsKey: { pciDeviceId: caps.pciDeviceId ?? null, aibVendor: caps.aibVendor ?? null, aibModel: caps.aibModel ?? null } });
  {
    // The clamp above may have reduced a negative request to the Alchemist
    // apply-path floor before the routed writer ever saw it. Report the
    // user's requested value beside the applied one - the write succeeded.
    const appliedVoltOffsetV = typeof clamped.gpuVoltOffsetV === 'number' ? clamped.gpuVoltOffsetV : null;
    const per = out.result.perControl.gpuVoltOffsetV;
    // A held lock owns the voltage/frequency pair: its branch only clears a
    // stale Sysman offset (and reports ok with no message), so the floor note
    // would claim a -0.200 V write that never happened.
    const lockRequested = Boolean(settings.gpuLock) && typeof settings.gpuLock === 'object'
      && (Math.abs(Number(settings.gpuLock.voltageV ?? 0)) > 1e-9
        || Math.abs(Number(settings.gpuLock.freqMhz ?? 0)) > 1e-9);
    if (requestedVoltOffsetV !== null
      && !lockRequested
      && requestedVoltOffsetV < ALCHEMIST_NEGATIVE_VOLT_OFFSET_MIN_V
      && caps.ranges?.gpuVoltOffsetV?.units === 'V'
      && appliedVoltOffsetV !== null
      && appliedVoltOffsetV >= ALCHEMIST_NEGATIVE_VOLT_OFFSET_MIN_V - 1e-9
      && per?.ok === true
      && typeof per.message !== 'string') {
      out.result.perControl.gpuVoltOffsetV = {
        ...per,
        message: `requested ${requestedVoltOffsetV.toFixed(3)} V, applied ${appliedVoltOffsetV.toFixed(3)} V (the Alchemist apply-path floor)`,
      };
    }
  }
  let state = null;
  try { state = await backend.getCurrentSettings(deviceId); } catch { /* degraded */ }
  // DriverStore exposes the stock temperature surface. The extended
  // transaction can provide a more specific finite read-back; use it for
  // both a verified success and a finite mismatch so the page shows the
  // actual driver value when a requested extended write cannot be verified.
  const tempResult = out.result.perControl?.tempLimitC;
  if (state && tempResult && Object.prototype.hasOwnProperty.call(clamped, 'tempLimitC')) {
    const finiteReadBack = typeof tempResult.readBackValue === 'number'
      && Number.isFinite(tempResult.readBackValue);
    if (finiteReadBack) {
      state.tempLimitC = tempResult.readBackValue;
      state.tempLimitCReadBackUnavailable = false;
      state.tempLimitCReadBackSource = tempResult.readBackSource === 'accepted-write' ? 'accepted-write' : 'native';
    } else if (tempResult.ok === true) {
      // Keep an explicit unavailable marker only when no finite native
      // source was exposed. The renderer can then distinguish this case
      // from an actual finite current-driver value such as 90 C.
      // An accepted-write value is the explicit setpoint cache used when the
      // native getter exposes a stock sentinel. It is still marked as a
      // getter limitation for diagnostics, but the control itself is usable.
      state.tempLimitCReadBackUnavailable = tempResult.readBackUnavailable === true
        && !Number.isFinite(tempResult.readBackValue);
    }
  }
  if ((isNegativeAlchemistVoltage(clamped, effectiveClampRanges)
    || isZeroAlchemistVoltage(clamped, effectiveClampRanges))
    && out.result.perControl.gpuVoltOffsetV?.ok === true
    && sysmanPowerLimits) {
    // A zero request is a real command, not a request to restore the last
    // negative offset. The legacy Sysman getter can briefly return its stale
    // cached negative value immediately after the verified clear, so do not
    // overwrite the canonical zero with that second read. Negative requests
    // still use the helper read-back so the UI reports the driver's exact
    // applied value.
    if (isZeroAlchemistVoltage(clamped, effectiveClampRanges)) {
      if (state) state.gpuVoltOffsetV = 0;
    } else {
      const readBack = await readSysmanVoltageOffset(sysmanPowerLimits, deviceId, physicalTarget);
      if (readBack.ok === true && state && Number.isFinite(readBack.offsetV)) state.gpuVoltOffsetV = readBack.offsetV;
    }
  }
  if (partialUnavailable || partialCapability) {
    const perControl = {
      ...out.result.perControl,
      ...capabilityPerControl,
      ...(unavailable ? extendedUnavailablePerControl(unavailable.controls) : {}),
    };
    return withCapabilityFlags({
      result: {
        ...out.result,
        ok: Object.values(perControl).every((per) => per?.ok === true),
        perControl,
      },
      state,
      ...(partialUnavailable ? { extendedUnavailable: true, extendedUnavailablePartial: true } : {}),
    });
  }
  return withCapabilityFlags({ result: out.result, state });
}

/**
 * A no-op old-runtime adapter (the DEFAULT for tests and mock mode): not
 * capable, setters answer with the honest unavailable message. Never loads
 * the DLL.
 */
export function createNullOldIgcl() {
  return {
    isCapable: async () => false,
    isTempCapable: async () => false,
    setPowerLimitW: async () => ({ ok: false, errorCode: 'unsupported', readBackEqual: false, message: EXTENDED_UNAVAILABLE_MSG }),
    setTempLimitC: async () => ({ ok: false, errorCode: 'unsupported', readBackEqual: false, message: EXTENDED_UNAVAILABLE_MSG }),
    close: async () => {},
  };
}
