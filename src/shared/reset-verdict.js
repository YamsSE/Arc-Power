// Arc Power - the ONE shared "is the GPU at stock?" verdict.
//
// The broker's reset verification (src/main/ipc-core.js), the boot apply
// (src/main/apply-on-boot.js) and the Profiles page (via
// src/renderer/pure/settings.ts) all answer the same question with this
// classifier, so the three surfaces can never disagree about what "stock"
// means.
//
// Two defaults exist for a control and they are NOT the same number:
//   - the POLICY default (caps.ranges[key].default): the app's device-limits
//     row may cap/widen it (e.g. the merged A380 Advanced device-limit row is
//     225 W; the 75 W ceiling is the guarded V1 policy, not a row);
//   - the RAW DRIVER default (caps.driverRanges[key].default): what the
//     driver itself reports before the policy touches the range.
// A supported control at its policy default is stock. A power/temperature
// control that differs from the policy default but equals the raw driver
// default is a POLICY NOTE, never a failure: the driver is at its own
// default and only the app's row disagrees. Without a raw driver default we
// cannot prove that, so the mismatch stays a FAILURE listing both numbers -
// no silent acceptance.
//
// Dependency-free of app state: it reads only the state/caps objects it is
// given (the pure hardware-family and VF helpers are shared with the apply
// paths so the family rules never fork).

import { isBattlemageGpuName } from '../renderer/pure/hardware-icons.ts';
import { isValidNativeVfCurve } from '../renderer/pure/vf-curve.ts';

const VERDICT_EPS = 1e-6;

/** Controls whose policy default may legitimately differ from the driver's. */
const POLICY_CONTROLS = new Set(['powerLimitW', 'tempLimitC']);

/** caps.ranges keys -> caps.controls keys (the capability map uses the
 *  control's base name without its canonical unit suffix). */
const CONTROL_OF_RANGE = {
  powerLimitW: 'powerLimit',
  tempLimitC: 'tempLimit',
  gpuFreqOffsetMhz: 'gpuFreqOffset',
  gpuVoltOffsetV: 'gpuVoltOffset',
  vramFreqOffsetGts: 'vramFreqOffset',
  vramVoltOffsetV: 'vramVoltOffset',
};

function finiteNumber(value) {
  return typeof value === 'number' && Number.isFinite(value) ? value : null;
}

function formatValue(value, units) {
  return units ? `${value} ${units}` : String(value);
}

function labelOf(key, range) {
  return typeof range?.units === 'string' && range.units.length > 0
    ? `${key} (${range.units})`
    : key;
}

function controlSupported(caps, key) {
  const control = CONTROL_OF_RANGE[key] ?? key;
  return caps?.controls?.[control] !== false;
}

/**
 * True when a device state carries a HELD GPU lock (a non-zero voltage/freq
 * pair; {0,0} is the driver's unlocked reading). A device whose caps deny the
 * lock control never claims a held lock. The ONE predicate shared by the
 * verdict, the boot reset and the renderer's reset-failure text.
 * @param {unknown} state
 * @param {{ controls?: Record<string, boolean | undefined> | null } | null} [caps]
 * @returns {boolean}
 */
export function heldLock(state, caps) {
  if (caps?.controls?.gpuLock === false) return false;
  const lock = state?.gpuLock;
  if (!lock || typeof lock !== 'object') return false;
  return Math.abs(Number(lock.voltageV ?? 0)) > 1e-9
    || Math.abs(Number(lock.freqMhz ?? 0)) > 1e-9;
}

/**
 * The VF read-back verdict. Runs for every device that supports the VF
 * control (not only Battlemage):
 *   - a missing LIVE (or STOCK) table is a failure, never a pass;
 *   - both tables must be valid native tables;
 *   - the point COUNT and every frequency must match;
 *   - Battlemage additionally keeps the mV-spacing comparison (separate
 *     native STOCK/LIVE calls can observe different common voltage origins;
 *     the exact native spacing and frequencies are what a reset must keep).
 */
function vfFailure(state, caps) {
  if (caps?.controls?.vfCurve !== true) return null;
  const stock = state?.vfCurveDefault;
  const live = state?.vfCurve;
  if (!Array.isArray(live) || !Array.isArray(stock)) return 'VF curve: live read-back unavailable';
  const range = caps?.vfCurveRange;
  const valid = (curve) => range && isValidNativeVfCurve(curve, range)
    && curve.every((point) => Number.isSafeInteger(Math.round(point.voltageV * 1000))
      && Math.abs(point.voltageV * 1000 - Math.round(point.voltageV * 1000)) <= VERDICT_EPS
      && Number.isSafeInteger(point.freqMhz));
  if (!valid(stock) || !valid(live)) return 'VF curve: valid STOCK and LIVE read-back unavailable';
  const battlemage = isBattlemageGpuName(caps?.deviceName, caps);
  const sameFrequencies = stock.length === live.length
    && stock.every((point, index) => point.freqMhz === live[index].freqMhz);
  // Separate native STOCK/LIVE calls can observe different common voltage
  // origins on Battlemage. A reset must retain the exact native spacing and
  // frequencies, not that origin.
  const sameSpacing = !battlemage || (stock.length === live.length && stock.every((point, index) =>
    Math.round(point.voltageV * 1000) - Math.round(stock[0].voltageV * 1000)
      === Math.round(live[index].voltageV * 1000) - Math.round(live[0].voltageV * 1000)));
  if (!sameFrequencies || !sameSpacing) {
    return battlemage
      ? 'VF curve: LIVE points do not exactly match STOCK mV/MHz points'
      : 'VF curve: LIVE points do not exactly match STOCK MHz points';
  }
  return null;
}

/**
 * Classify a device read-back as stock or not.
 *
 * @param {unknown} state the device state (getCurrentSettings read-back)
 * @param {unknown} caps the device capabilities (ranges/controls/driverRanges/
 *   vfCurveRange/deviceName/fan)
 * @returns {{ stock: boolean, failures: string[], policyNotes: string[], lockHeld: boolean }}
 *   `stock` is true exactly when `failures` is empty; policy notes never make
 *   it false.
 */
export function resetStockVerdict(state, caps) {
  const failures = [];
  const policyNotes = [];
  if (!state || typeof state !== 'object' || Array.isArray(state)) {
    return { stock: false, failures: ['device state read-back unavailable'], policyNotes, lockHeld: false };
  }
  const ranges = caps?.ranges && typeof caps.ranges === 'object' ? caps.ranges : {};
  const driverRanges = caps?.driverRanges && typeof caps.driverRanges === 'object' ? caps.driverRanges : {};

  const lockHeld = heldLock(state, caps);
  if (lockHeld) {
    failures.push(`gpuLock: read-back ${Number(state.gpuLock.voltageV ?? 0)}V/${Number(state.gpuLock.freqMhz ?? 0)}MHz != unlocked (0,0)`);
  }

  for (const [key, range] of Object.entries(ranges)) {
    if (!range || typeof range !== 'object') continue;
    if (!controlSupported(caps, key)) continue;
    const live = state[key];
    const raw = driverRanges[key];
    const policyDefault = finiteNumber(range.default);
    const rawDefault = finiteNumber(raw?.default);
    const units = typeof range.units === 'string' ? range.units : '';
    // A control the state does not mention at all was never read: it can
    // neither prove non-stock nor be reported. A PRESENT key with a null/
    // undefined value IS an unreadable read-back and fails below. (The VF
    // table is the exception - a supported VF control with a missing live
    // curve is always a failure.)
    if (!Object.prototype.hasOwnProperty.call(state, key)) continue;
    if (!Number.isFinite(live)) {
      const fallback = policyDefault ?? rawDefault;
      failures.push(fallback === null
        ? `${key}: read-back ${String(live)} is not finite`
        : `${key}: read-back ${String(live)} != default ${fallback}`);
      continue;
    }
    // The driver's live acceptance window: the raw driver range when the
    // native caps carry it, else the (policy-shaped) capability range.
    const min = finiteNumber(raw?.min) ?? finiteNumber(range.min);
    const max = finiteNumber(raw?.max) ?? finiteNumber(range.max);
    if (min !== null && max !== null && (live < min - VERDICT_EPS || live > max + VERDICT_EPS)) {
      failures.push(`${key}: read-back ${live} outside driver range [${min}, ${max}]`);
      continue;
    }
    if (policyDefault === null) {
      // No policy default to compare against: the raw driver default is the
      // only available witness.
      if (rawDefault !== null && Math.abs(live - rawDefault) > VERDICT_EPS) {
        failures.push(`${key}: read-back ${live} != driver default ${rawDefault}`);
      }
      continue;
    }
    if (Math.abs(live - policyDefault) <= VERDICT_EPS) continue;
    if (POLICY_CONTROLS.has(key)) {
      if (rawDefault !== null && Math.abs(live - rawDefault) <= VERDICT_EPS) {
        // The driver sits at its own default; only the app's policy row
        // disagrees. Name the live value, the policy value and why.
        policyNotes.push(`${labelOf(key, range)}: live ${formatValue(live, units)}, policy ${formatValue(policyDefault, units)} - the app's device-limits row caps or widens this control for this card; the driver reports its own default, so this is not a failure.`);
        continue;
      }
      failures.push(rawDefault === null
        ? `${key}: read-back ${formatValue(live, units)} != default ${formatValue(policyDefault, units)} (raw driver default unavailable)`
        : `${key}: read-back ${formatValue(live, units)} != default ${formatValue(policyDefault, units)} (driver default ${formatValue(rawDefault, units)})`);
      continue;
    }
    failures.push(`${key}: read-back ${formatValue(live, units)} != default ${formatValue(policyDefault, units)}`);
  }

  // A controllable fan must be auto. A missing fan mode cannot prove
  // non-stock (the driver may simply not expose it), so it is not a claim.
  if (caps?.fan?.canControl === true
    && typeof state.fanMode === 'string' && state.fanMode !== 'auto') {
    failures.push(`fanMode: read-back ${state.fanMode} != stock auto`);
  }

  const vf = vfFailure(state, caps);
  if (vf) failures.push(vf);

  return { stock: failures.length === 0, failures, policyNotes, lockHeld };
}
