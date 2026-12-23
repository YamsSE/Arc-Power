// Arc Power - M2b/M2C-C apply-on-startup flow (`--apply-profile <id>`) and
// the shared profile-apply flow (tray "Apply active profile").
//
// Electron-free so the whole flow is testable under plain `node --test`
// with MockBackend. Gates: the persisted settings must have waiverAccepted
// (the waiver must also be accepted on the device - seedWaiverState runs
// before this at boot). M17 (B50-class): OC-locked devices
// (caps.overclockingSupported === false - no OC surface, the driver refuses
// the waiver) SKIP both waiver gates - there is no waiver to accept. The
// ocOnBoot gate applies ONLY to the boot path:
// an explicit user action (tray click, renderer Load) skips it but keeps
// the waiver gates. Applies the profile with read-back verification (the
// backend's per-control read-back + the routing layer's delayed re-read);
// on failure applies defaults (resetToDefaults) and reports the fallback -
// never a silent partial apply. The "defaults restored" claim is only ever
// made when a restore actually ran (fallbackApplied !== undefined).
// M4O (decision): the OC-MODE gate NEVER blocks a profile apply - the
// stock/advanced mode is the interactive SLIDER gate only; a saved profile
// applies as saved against the driver's TRUE limits (the extended W/C
// maxes), with the >315 W ceiling refusal + the runtime-capability refusal
// still in place (see applyProfile below).
// M4-D (PERMANENT acceptance): when the apply answers waiver-not-set with a
// PERSISTED acceptance (settings.waiverAccepted), the flow silently re-sets
// the driver waiver and retries the apply ONCE (mirror runApply) before any
// defaults fallback - the logon/tray apply must honor the user's permanent
// consent, never restore defaults over a stale driver waiver.
//
// M2C-C: the apply goes through the ROUTED core (DriverStore runtime for
// values within range, bundled 2023 runtime above 252 W / 90 C) and through
// the elevation-aware apply runner - the boot task runs elevated (/rl
// highest), so its runner applies in-process; a manually-launched
// non-elevated instance fails honestly per control.

import { TRAY_BALLOON_TITLE, trayBalloonForOutcome } from './tray.js';
import { LOCKED_MODE_GUIDANCE } from '../shared/apply-copy.js';
import { heldLock, resetStockVerdict } from '../shared/reset-verdict.js';
import { canonicalProfileById } from './store/profile-identity.js';
import { executeApply, withCapabilityFlags, ocModeRefusal, extendedUnavailableRefusal, extendedRangesFor, tempCapabilityRefusal, tempCapabilityPerControl, isSysmanPrimaryPowerRequest, wcUnitControls, workerLimitsKey, EXTENDED_UNAVAILABLE_MSG, OC_MODE_ADVANCED, applyStateMayHaveChanged } from './apply-routing.js';
import { physicalTargetOf, pnpParts } from './gpu-inventory.js';
import { readWindowsPnpLocationSnapshot, resolvePnpDeviceByLiveLocation } from './windows-pnp-location.js';
// M17c (step-4 N2): the clamp helper for the REFUSAL RECORDING - the
// in-process executeApply clamps profile.settings against
// extendedRangesFor(caps) internally; the recording must use the SAME
// clamped values (the worker import pattern - no cycle: ipc-core never
// imports apply-on-boot).
import { clampSettings } from './ipc-core.js';
import { validateSettingsPayload } from '../renderer/pure/settings.ts';
import { sameVfCurve, rebaseVfCurveToReference } from '../renderer/pure/vf-curve.ts';
import { deviceHardwareKey } from './backend/units.js';
import { isBattlemageGpuName } from '../renderer/pure/hardware-icons.ts';
import { normalizeBattlemageProfileSettings } from '../renderer/pure/profile-compat.ts';
import { withBrokerApplyTransaction } from './apply-lock.js';
import { markTemperatureRefusalCacheUnavailable, recordApplyRefusalsSafely, temperatureRefusalCacheFailure, TEMPERATURE_REFUSAL_CACHE_UNAVAILABLE_MESSAGE } from './apply-refusal-cache-state.js';

function stableTargetMatchesKey(target, expectedKey) {
  if (typeof expectedKey !== 'string' || expectedKey.length === 0) return true;
  if (target?.deviceKey === expectedKey || deviceHardwareKey(target) === expectedKey) return true;

  // During startup refresh the window inventory can persist a PNP-first key
  // while raw IGCL briefly exposes the same physical adapter as PCI/BDF.
  // Reconcile only equivalent physical proofs; never use ordinal or name.
  if (expectedKey.startsWith('pnp:')) {
    const expectedPnp = expectedKey.slice(4).trim().replace(/[\u0000\s]+/g, '').toUpperCase();
    const targetPnp = String(target?.pnpDeviceId ?? target?.osController?.pnpDeviceId ?? '')
      .trim().replace(/[\u0000\s]+/g, '').toUpperCase();
    if (targetPnp.length > 0) return expectedPnp.length > 0 && expectedPnp === targetPnp;

    const expectedPci = pnpParts(expectedPnp);
    if (!expectedPci) return false;
    const normalizePciId = (value) => {
      const text = typeof value === 'number' && Number.isInteger(value)
        ? value.toString(16)
        : typeof value === 'string' ? value.trim().replace(/^0x/i, '') : '';
      return /^[0-9a-f]{1,8}$/i.test(text) ? text.toLowerCase().slice(-4).padStart(4, '0') : null;
    };
    const targetVendor = normalizePciId(target?.pciVendorId ?? target?.osController?.pciVendorId);
    const targetDevice = normalizePciId(target?.pciDeviceId ?? target?.osController?.pciDeviceId);
    if (targetVendor !== expectedPci.ven.slice(2) || targetDevice !== expectedPci.dev.slice(2)) return false;

    // PNP SUBSYS_<device><vendor> maps to IGCL's separate subsystem fields.
    // A zero/absent persisted subsystem is unknown; otherwise compare each
    // subsystem field the raw row actually supplies. Vendor/device remain
    // mandatory, so this never degrades to a name or ordinal match.
    const expectedSubsys = expectedPci.subsys?.toLowerCase() ?? null;
    if (expectedSubsys && expectedSubsys !== '00000000') {
      const targetSubsysVendor = normalizePciId(target?.pciSubsysVendorId ?? target?.osController?.pciSubsysVendorId);
      const targetSubsysId = normalizePciId(target?.pciSubsysId ?? target?.osController?.pciSubsysId);
      if (targetSubsysVendor !== expectedSubsys.slice(4)
        || targetSubsysId !== expectedSubsys.slice(0, 4)) return false;
    }
    return true;
  }
  return expectedKey.startsWith('pci:') && physicalTargetOf(target)?.legacyDeviceKey === expectedKey;
}

/** Any per-control result carrying the waiver-not-set driver answer. */
const hasWaiverNotSet = (result) => Object.values(result?.perControl ?? {})
  .some((p) => p?.errorCode === 'waiver-not-set');

const NON_RECONCILABLE_APPLY_ERRORS = new Set([
  'out-of-range',
  'readback-unstable',
  'unsupported',
  'waiver-not-set',
  'stale-target',
  'device-not-found',
]);

const STARTUP_APPLY_RETRY_DELAY_MS = 500;
const TRANSIENT_STARTUP_APPLY_ERRORS = new Set(['not-ready', 'busy', 'timed-out']);
const APPLY_CONFIGURATION_REFUSALS = new Set(['unsupported', 'out-of-range']);

function hasOnlyConfigurationRefusals(result) {
  const failures = Object.values(result?.perControl ?? {}).filter((per) => per?.ok !== true);
  return failures.length > 0 && failures.every((per) => APPLY_CONFIGURATION_REFUSALS.has(per?.errorCode));
}

/**
 * Startup can race the driver/KMD coming out of session initialization. Retry
 * only those explicitly transient answers; a real refusal must still reach
 * the normal honest notification/fallback path.
 */
export function shouldRetryStartupApply(result) {
  if (!result || result.ok === true || typeof result !== 'object' || applyStateMayHaveChanged(result)) return false;
  const failed = Object.values(result.perControl ?? {}).filter((per) => per?.ok !== true);
  if (failed.length === 0) return false;
  return failed.every((per) => {
    const code = typeof per?.errorCode === 'string' ? per.errorCode : '';
    if (TRANSIENT_STARTUP_APPLY_ERRORS.has(code)) return true;
    if (code !== 'io-failed') return false;
    return /not[- ]?ready|initiali[sz](?:e|ing|ation)|temporar|device.*(?:lost|reset)|kmd.*(?:busy|call)/i.test(String(per?.message ?? ''));
  });
}

function profileValuesMatch(requested, actual, control) {
  if (control === 'vfCurve') return sameVfCurve(requested, actual, 1e-9, 0);
  if (typeof requested === 'number' && Number.isFinite(requested)
    && typeof actual === 'number' && Number.isFinite(actual)) {
    const tolerance = control === 'gpuVoltOffsetV' || control === 'vramVoltOffsetV'
      ? 0.0011
      : control === 'powerLimitW' || control === 'tempLimitC' ? 1.01 : 0.001;
    return Math.abs(requested - actual) <= tolerance;
  }
  if (typeof requested === 'boolean') return actual === requested;
  return typeof requested === 'string' && actual === requested;
}

function sysmanVoltageApplyRequired(settings, control, sysmanPowerLimits) {
  return control === 'gpuVoltOffsetV'
    && typeof settings?.[control] === 'number'
    && Number.isFinite(settings[control])
    && typeof sysmanPowerLimits?.setVoltageOffset === 'function';
}

function sysmanPowerApplyRequired(control, sysmanPowerLimits) {
  return control === 'powerLimitW'
    && typeof sysmanPowerLimits?.setLimits === 'function';
}

const VF_INTENT_KEYS = new Set(['vfCurveBaseline', 'vfCurveStockReference', 'vfCurveResetToDefault', 'vfCurveProfileStock']);

function comparableProfileSettings(settings, state, deviceName = null) {
  if (!validateSettingsPayload(settings)) return null;
  const comparable = Object.fromEntries(Object.entries(settings).filter(([key]) => !VF_INTENT_KEYS.has(key)));
  const reference = settings.vfCurveStockReference ?? settings.vfCurveBaseline;
  if (reference) {
    const fresh = settings.vfCurveStockReference ? state.vfCurveDefault : state.vfCurve;
    const curve = rebaseVfCurveToReference(settings.vfCurve, reference, fresh, {
      voltageMinV: 0, voltageMaxV: 1.5, freqMinMhz: 0, freqMaxMhz: 5000, voltageStepV: .001, maxPoints: 32,
    });
    if (!curve) return null;
    comparable.vfCurve = curve;
  } else if (settings.vfCurveResetToDefault === true) {
    if (!Array.isArray(state.vfCurveDefault)) return null;
    comparable.vfCurve = state.vfCurveDefault;
  } else if (settings.vfCurveProfileStock === true) {
    if (!isBattlemageGpuName(deviceName ?? '')) return null;
    if (!Array.isArray(state.vfCurveDefault)) return null;
    comparable.vfCurve = state.vfCurveDefault;
  }
  return comparable;
}

/**
 * True when every supported OC control already reads stock.
 * Delegates to the ONE shared verdict (src/shared/reset-verdict.js) the
 * broker's reset verification and the Profiles page also use. A controllable
 * fan that is not auto is NOT stock (the classifier owns that rule), and a
 * power/temperature value at the raw driver default is a policy note, never
 * a failure.
 */
export function profileStateIsStock(state, caps) {
  return resetStockVerdict(state, caps).stock;
}

/**
 * True when a device state carries a HELD GPU lock (a non-zero pair; {0,0} is
 * unlocked). The predicate lives in src/shared/reset-verdict.js; this
 * historical export is the same function so no surface can drift.
 */
export { heldLock as heldGpuLockState };

function resetErrorText(err) {
  return err instanceof Error ? err.message : String(err);
}

/** One line per failure the shared verdict reports (controls, lock, VF, fan). */
export function nonStockResetLines(state, caps) {
  return resetStockVerdict(state, caps).failures;
}

/**
 * Read → skip when already stock → reset → verify. Never writes on a
 * failed read. Every failure arm returns a reason (and `locked: true` as
 * outcome metadata when a held GPU lock is indicated by the state or the
 * reason text) so the caller can surface the real cause: a held lock cannot
 * be cleared by resetToDefaults, so there is no retry for it.
 */
export async function resetProfileToStock({ backend, deviceId, caps }) {
  let live = null;
  try { live = await backend.getCurrentSettings(deviceId); } catch (err) {
    return { reset: false, verified: false, state: null, reason: `could not read the current settings before the reset: ${resetErrorText(err)}`, resetPolicyNotes: [] };
  }
  // The mock/older compatibility backend has no reset primitive; leave it
  // unchanged. No ranges are required: a controllable fan that is not auto
  // (or a held lock / VF curve) still counts as not stock, and the shared
  // verdict decides.
  if (typeof backend.resetToDefaults !== 'function') {
    return { reset: false, verified: true, state: live, resetPolicyNotes: [] };
  }
  if (profileStateIsStock(live, caps)) {
    return { reset: false, verified: true, state: live, resetPolicyNotes: resetStockVerdict(live, caps).policyNotes };
  }
  const lockHeld = heldLock(live, caps);
  try { await backend.resetToDefaults(deviceId); } catch (err) {
    const reason = resetErrorText(err);
    // The native recovery and broker verification reasons name a held lock in
    // text; keep the guidance even when no state carries the lock object.
    const locked = lockHeld || /gpuLock/i.test(reason);
    return {
      reset: true,
      verified: false,
      state: null,
      reason: locked ? `${LOCKED_MODE_GUIDANCE} ${reason}` : reason,
      ...(locked ? { locked: true } : {}),
      resetPolicyNotes: [],
    };
  }
  let after = null;
  try { after = await backend.getCurrentSettings(deviceId); } catch (err) {
    const reason = `could not read the settings after the reset: ${resetErrorText(err)}`;
    const locked = lockHeld || /gpuLock/i.test(reason);
    return {
      reset: true,
      verified: false,
      state: null,
      reason: locked ? `${LOCKED_MODE_GUIDANCE} ${reason}` : reason,
      ...(locked ? { locked: true } : {}),
      resetPolicyNotes: [],
    };
  }
  // A held lock cannot be cleared by resetToDefaults (M22: reboot is the only
  // honest unlock; gpuLock {0,0} is never written). Abort before the fan
  // restore exactly like the broker's reset verification.
  const afterVerdict = resetStockVerdict(after, caps);
  if (afterVerdict.lockHeld) {
    const lockReason = afterVerdict.failures.find((line) => line.startsWith('gpuLock:'))
      ?? 'gpuLock: read-back != unlocked (0,0)';
    return {
      reset: true,
      verified: false,
      state: after,
      reason: `${lockReason} ${LOCKED_MODE_GUIDANCE}`,
      locked: true,
      resetPolicyNotes: afterVerdict.policyNotes,
    };
  }
  // ctlOverclockResetToDefault does not touch fan config: restore a
  // controllable fan to auto ONCE, with the broker's exact failure text.
  if (caps?.fan?.canControl === true && typeof after.fanMode === 'string' && after.fanMode !== 'auto'
    && typeof backend.applySettings === 'function') {
    const mode = after.fanMode ?? 'unknown';
    let restoreError = null;
    try {
      const restored = await backend.applySettings(deviceId, { fanMode: 'auto' });
      const per = restored?.perControl?.fanMode;
      if (restored?.ok !== true && per?.ok !== true) {
        restoreError = per?.message ?? per?.errorCode ?? 'the driver refused the fan mode change';
      }
    } catch (err) {
      restoreError = resetErrorText(err);
    }
    if (restoreError !== null) {
      return {
        reset: true,
        verified: false,
        state: after,
        reason: `fan mode is ${mode}, stock is auto; restoring fan to auto failed: ${restoreError}`,
        resetPolicyNotes: afterVerdict.policyNotes,
      };
    }
    after = { ...after, fanMode: 'auto' };
  }
  const verdict = resetStockVerdict(after, caps);
  if (verdict.stock) {
    return { reset: true, verified: true, state: after, resetPolicyNotes: verdict.policyNotes };
  }
  const reason = `reset-to-defaults verification failed: ${verdict.failures.join('; ')}`;
  const locked = lockHeld || verdict.lockHeld || /gpuLock/i.test(reason);
  return {
    reset: true,
    verified: false,
    state: after,
    reason: locked ? `${LOCKED_MODE_GUIDANCE} ${reason}` : reason,
    ...(locked ? { locked: true } : {}),
    resetPolicyNotes: verdict.policyNotes,
  };
}

export function profileSettingsMatchCurrentState(settings, state, sysmanPowerLimits = null, deviceName = null) {
  if (!settings || typeof settings !== 'object' || !state || typeof state !== 'object') return false;
  settings = comparableProfileSettings(settings, state, deviceName);
  if (!settings) return false;
  const entries = Object.entries(settings);
  return entries.length > 0 && entries.every(([control, requested]) => (
    !sysmanVoltageApplyRequired(settings, control, sysmanPowerLimits)
      && !sysmanPowerApplyRequired(control, sysmanPowerLimits)
      && Object.prototype.hasOwnProperty.call(state, control)
      && profileValuesMatch(requested, state[control], control)
  ));
}

/**
 * A few IGCL/driver combinations report a transient read-back error even
 * though the write has landed. Startup must not show a failure notification
 * in that case, but it must continue reporting real refusals. Reconcile only
 * failed controls whose live state proves the exact requested value; never
 * turn an unsupported, out-of-range, waiver, or stale-target response into a
 * success.
 */
export function reconcileAppliedProfileResult(result, settings, state, { sysmanPowerLimits = null, deviceName = null } = {}) {
  if (result?.ok === true || !result || typeof result !== 'object' || applyStateMayHaveChanged(result)
    || !settings || typeof settings !== 'object' || !state || typeof state !== 'object') return result;
  settings = comparableProfileSettings(settings, state, deviceName);
  if (!settings) return result;
  const requestedControls = Object.keys(settings);
  const perControlResults = result.perControl ?? {};
  // A partial result is never enough to prove that a whole profile landed.
  // In particular, an elevated worker can return only the control that failed
  // while another requested control was never attempted.
  if (requestedControls.length === 0
    || requestedControls.some((control) => !Object.prototype.hasOwnProperty.call(perControlResults, control)
      || !Object.prototype.hasOwnProperty.call(state, control))) return result;
  const failed = Object.entries(result.perControl ?? {})
    .filter(([, per]) => per?.ok !== true);
  if (failed.length === 0) return result;
  const proven = failed.every(([control, per]) => {
    // The IGCL getter does not expose the separate Alchemist Sysman voltage
    // offset. Never turn a failed Sysman clear/write into a success using an
    // IGCL state that happens to contain zero or the previous offset.
    if (sysmanVoltageApplyRequired(settings, control, sysmanPowerLimits)) return false;
    if (NON_RECONCILABLE_APPLY_ERRORS.has(per?.errorCode)) return false;
    if (!Object.prototype.hasOwnProperty.call(settings, control)
      || !Object.prototype.hasOwnProperty.call(state, control)) return false;
    return profileValuesMatch(settings[control], state[control], control);
  });
  if (!proven) return result;
  const perControl = Object.fromEntries(Object.entries(result.perControl ?? {}).map(([control, per]) => [
    control,
    per?.ok === true ? per : { ...per, ok: true, readBackEqual: true, reconciledFromLiveState: true },
  ]));
  return { ...result, ok: Object.values(perControl).every((per) => per?.ok === true), perControl, reconciledFromLiveState: true };
}
/**
 * M29: explicit session ids remain authoritative; persisted selections resolve
 * by durable PCI/BDF identity and legacy numeric-only settings fall back to
 * the sorted preferred device.
 */
export async function resolveApplyDeviceId(backend, store, explicitDeviceId = null, explicitDeviceKey = undefined, { getPnpLocationSnapshot = readWindowsPnpLocationSnapshot } = {}) {
  let devices = await backend.listDevices();
  if (devices.length === 0) return null;
  const ids = new Set(devices.map((d) => d.id));
  let settings = null;
  try {
    settings = await store.loadSettings();
  } catch {
    // degraded: never fall back on an unreadable store beyond devices[0]
  }
  const key = typeof explicitDeviceKey === 'string'
    ? explicitDeviceKey
    : (typeof settings?.deviceKey === 'string' ? settings.deviceKey : null);
  const writableIdentityRow = (device) => device?.synthetic !== true
    && device?.backendKind !== 'os'
    && device?.identityAmbiguous !== true;
  if (key) {
    let exactMatches = devices.filter((d) => (d.deviceKey ?? deviceHardwareKey(d)) === key
      || d.deviceKeys?.includes?.(key));
    // OS identity enrichment can settle just after the initial backend pass.
    // Re-enumerate once before declaring the saved boot target stale; never
    // convert a miss into an ordinal fallback.
    if (exactMatches.length === 0) {
      try {
        const refreshed = await backend.listDevices();
        if (Array.isArray(refreshed)) {
          devices = refreshed;
          exactMatches = devices.filter((d) => (d.deviceKey ?? deviceHardwareKey(d)) === key
            || d.deviceKeys?.includes?.(key));
        }
      } catch { /* keep the first snapshot and fail closed below */ }
    }
    if (exactMatches.length === 1) return writableIdentityRow(exactMatches[0]) ? exactMatches[0].id : undefined;
    // An exact durable key is only safe when it identifies one current row.
    // Duplicate rows can occur during a raw/PNP refresh; never let the first
    // enumeration entry win merely because it happened to come first.
    if (exactMatches.length > 1) return undefined;
  }
  // Raw boot backends expose PCI/BDF rows while settings may be PNP-first.
  // Require an exact live Windows PNP-instance to BDF bridge; VID/DID/SUBSYS
  // equality alone cannot distinguish a replaced device in the same model.
  if (key) {
    if (pnpParts(key)) {
      const { device } = resolvePnpDeviceByLiveLocation(key, devices, await getPnpLocationSnapshot());
      if (device && writableIdentityRow(device)) return device.id;
      return undefined;
    }
  }
  // A supplied key is identity-sensitive. Never pair it with a different
  // numeric id after reorder/disappearance; fall back to the first current
  // device and let the caller persist that new selection.
  if (key) return undefined;
  if (Number.isInteger(explicitDeviceId) && ids.has(explicitDeviceId)) return explicitDeviceId;
  return devices[0].id;
}

/**
 * @param {{
 *   backend: import('./backend/backend.interface.js').IOCBackend,
 *   store: import('./store/profile-store.js').ProfileStore,
 *   profileId: string,
 *   deviceKey?: string | null,  // M152: profile-bound physical GPU key
 *   deviceId?: number | null,    // M4-F: explicit target device (default:
 *                                // persisted settings' deviceId ?? devices[0].id)
 *   log?: (s: string) => void,
 *   requireOcOnBoot?: boolean,   // boot path only; explicit actions skip it
 *   oldIgcl?: object,            // M2C-C: bundled-2023-runtime adapter (null in tests that never extend)
  *   applyRunner?: object | null, // M2C-C: elevation-aware apply runner (null = in-process)
  *   skipDefaultsFallback?: boolean,  // M4M: the app-start boot variant -
  *                                    // NEVER restores defaults (keyed on
  *                                    // the SESSION, not the errorCode: the
  *                                    // packaged app is always elevated -
  *                                    // the failure is never an elevation
  *                                    // refusal, yet a live-OC wipe over
  *                                    // any failure stays forbidden)
  * }} ctx
 * @returns {Promise<{
 *   applied: boolean,
 *   reason: string,
 *   fallbackApplied?: boolean,
 *   result?: unknown,
 *   state?: unknown,
 * }>}
 */
export async function applyProfile(options) {
  return withBrokerApplyTransaction(() => applyProfileUnlocked(options), { label: 'apply-profile' });
}

async function applyProfileUnlocked({ backend, store, profileId, deviceId = null, deviceKey = undefined, log = () => {}, requireOcOnBoot = false, oldIgcl = null, applyRunner = null, skipDefaultsFallback = false, sysmanPowerLimits = null, getPnpLocationSnapshot = readWindowsPnpLocationSnapshot, getFreshPnpLocationSnapshot = () => readWindowsPnpLocationSnapshot({ fresh: true }) }) {
  const settings = await store.loadSettings();
  if (requireOcOnBoot && settings.ocOnBoot !== true) {
    return { applied: false, reason: 'Start-at-boot is disabled' };
  }

  // Resolve the profile before resolving the target so a per-GPU profile can
  // override the legacy global device selection. This is identity-first: a
  // missing profile key is a stale target, never another GPU by ordinal.
  const profiles = await store.loadProfiles();
  const profile = canonicalProfileById(profiles, profileId);
  if (!profile) {
    return { applied: false, reason: `profile '${profileId}' not found` };
  }
  if (Number.isFinite(profile.settings?.tempLimitC) && temperatureRefusalCacheFailure(backend)) {
    const perControl = Object.fromEntries(Object.keys(profile.settings).map((key) => [key, {
      ok: false,
      errorCode: 'refusal-cache-unavailable',
      message: TEMPERATURE_REFUSAL_CACHE_UNAVAILABLE_MESSAGE,
    }]));
    return {
      applied: false,
      reason: TEMPERATURE_REFUSAL_CACHE_UNAVAILABLE_MESSAGE,
      result: { ok: false, perControl },
      state: null,
      fallbackSkipped: true,
      temperatureRefusalCacheUnavailable: true,
    };
  }
  const profileDeviceKey = typeof profile.deviceKey === 'string' && profile.deviceKey.length > 0
    ? profile.deviceKey
    : null;
  const requestedDeviceKey = profileDeviceKey ?? (typeof deviceKey === 'string' && deviceKey.length > 0 ? deviceKey : undefined);

  let targetDeviceId;
  try {
    targetDeviceId = await resolveApplyDeviceId(backend, store, deviceId, requestedDeviceKey ?? settings.deviceKey, { getPnpLocationSnapshot });
  } catch (err) {
    return { applied: false, reason: `device enumeration failed: ${err.message}` };
  }
  if (targetDeviceId === null) {
    return { applied: false, reason: 'no devices enumerated' };
  }
  if (targetDeviceId === undefined) {
    return { applied: false, reason: 'stale GPU target: the persisted device is no longer enumerated' };
  }
  const deviceId_ = targetDeviceId;
  let targetDeviceKey = null;
  let resolvedTarget = null;
  try {
    // Resolve the row without the write-time proof gate. The proof is derived
    // from this row immediately below and is supplied to the actual apply or
    // elevated worker call; asking getDeviceTarget with only the persisted key
    // would reject a valid boot target before its proof can be constructed.
    const target = typeof backend.getTarget === 'function'
      ? await backend.getTarget(deviceId_)
      : typeof backend.getDeviceTarget === 'function'
        ? await backend.getDeviceTarget(deviceId_, null)
      : (await backend.listDevices()).find((device) => device.id === deviceId_) ?? null;
    resolvedTarget = target ?? null;
    targetDeviceKey = target?.deviceKey ?? (target ? deviceHardwareKey(target) : null);
    const persistedKey = requestedDeviceKey ?? (typeof settings.deviceKey === 'string' ? settings.deviceKey : null);
    if (typeof backend.getDeviceTarget === 'function' && persistedKey && !stableTargetMatchesKey(target, persistedKey)) {
      return { applied: false, reason: 'stale GPU target: the persisted device no longer matches the selected session' };
    }
  } catch (err) {
    return { applied: false, reason: `device target resolution failed: ${err.message}` };
  }

  let caps;
  try {
    caps = await backend.getCapabilities(deviceId_);
  } catch (err) {
    return { applied: false, reason: `capability query failed: ${err.message}` };
  }
  // M17 (B50-class): OC-locked devices (caps.overclockingSupported === false)
  // have NO warranty waiver - the driver refuses ctlOverclockWaiverSet with
  // ERROR_UNSUPPORTED_FEATURE, so a waiver gate there would dead-end every
  // profile apply (boot apply, logon task, --apply-profile, tray "Apply
  // active profile"). BOTH waiver gates are SKIPPED on such devices - the
  // driver's per-control 'unsupported' refusals are the honest floor. OC
  // devices keep the exact persisted-then-device refusal order (the reason
  // texts are pinned in test/apply-on-boot.test.js and test/tray.test.js);
  // the one device-truth gate runs AFTER the caps read, so on OC devices
  // enumeration/caps failures surface before the waiver refusal instead of
  // after (the pins do not depend on that ordering).
  if (caps.overclockingSupported !== false) {
    if (settings.waiverAccepted !== true) {
      return { applied: false, reason: 'Waiver not accepted' };
    }
    if (caps.waiverAccepted !== true) {
      // The driver lost the waiver since the last session - never auto-accept.
      return { applied: false, reason: 'waiver not accepted on the device' };
    }
  }

  // M4O (decision): the OC-mode gate is the INTERACTIVE slider gate
  // ONLY - a profile apply (window boot apply, logon task, --apply-profile,
  // tray "Apply active profile", the Profiles-page Apply button) honors the
  // saved values as the user configured them ("it doesn't matter if the
  // Profile uses Advanced Settings or not"). The stock/advanced mode is an
  // app-side UI safety gate (settings.json; seedOcMode; the backend's caps
  // ranges); the driver's REAL limits ARE the extended ones (the live-
  // verified 315 W KMD ceiling), so the mode must not refuse a saved
  // profile. The CEILING refusal STAYS - a profile ABOVE the extended
  // ceiling (>315 W / >115 C - hand-edited settings, profiles-save never
  // clamps) must still refuse with OC_CEILING_REFUSAL_MSG, NEVER silently
  // clamp to 315 and report ok:true (the "silent clamp reported as applied"
  // class the codebase forbids). The refusal classification is unchanged: a
  // config refusal reports the reason ONLY and never runs the reset-to-
  // defaults fallback (fallbackApplied stays undefined).
  // M17c/M17d: the DEVICE-SCOPED gate thresholds - the caps carry the
  // device identity (pciDeviceId/aibVendor/aibModel), which the
  // ocModeRefusal limits-key resolves from the pure device-limits table
  // with the STOCK/ADVANCED SPLIT (round-1 S1): a profile apply (advanced-
  // gated, OC_MODE_ADVANCED) on a listed card is checked against the
  // per-card KMD ceilings (a770 315/115, a750 270/115 - the probe-verified
  // 2026-08-12 values; the round-3-N3 rule
  // flipped: a profile value in (216, 315] on an a750 REFUSES only above
  // the 270 ceiling, and the a750's (90, 115] TL is the probe-verified KMD
  // ceiling, NOT a refusal); an unlisted card gets the default row (315/
  // 115). Never a silent clamp down to the card's ceiling via caps.ranges
  // (round-2 S8).
  const refusal = ocModeRefusal(OC_MODE_ADVANCED, profile.settings, caps.ranges, caps);
  if (refusal) {
    log(`[apply-on-boot] ceiling refusal (${refusal.mode}): ${refusal.message} (${refusal.controls.join(', ')}) - nothing applied, NO defaults restore`);
    return { applied: false, reason: refusal.message, ocModeRefused: true };
  }

  // M3-C step-5 F1: advanced mode + a NOT-capable bundled 2023 runtime (the
  // future-driver degradation) -> refuse the profile's extended values
  // BEFORE any apply, never a silent 252 W / 90 C clamp reported as applied.
  // Same refusal classification as the mode gate: no defaults-restore
  // fallback, the live OC state survives, and the tray balloon is the
  // reason-specific refusal (fallbackApplied stays undefined).
  // M4O: the gate keys on the RUNTIME capability, NOT the mode-gated
  // caps.extendedRanges flag - the backends only set that flag in advanced
  // mode, so in stock mode it is false even when the bundled 2023 runtime
  // IS capable (the second blocker in the report). The true probe is
  // oldIgcl.isCapable() (mock: createMockOldIgcl -> backend.extendedCapable
  // - the RAW featureset flag, mode-independent). A genuinely not-capable
  // driver still refuses honestly with EXTENDED_UNAVAILABLE_MSG.
  const delegatedAdvancedRuntime = applyRunner?.needsWorker?.() === true;
  const extendedCapable = delegatedAdvancedRuntime
    ? true
    : (oldIgcl ? await oldIgcl.isCapable() : caps.extendedRanges === true);
  const gateCaps = delegatedAdvancedRuntime
    ? { ...caps, extendedRanges: true, extendedControls: { powerLimitW: true, tempLimitC: true } }
    : { ...caps, extendedRanges: extendedCapable };
  let unavailable = extendedUnavailableRefusal(profile.settings, gateCaps, sysmanPowerLimits);
  if (!unavailable && !extendedCapable && !delegatedAdvancedRuntime) {
    const wc = wcUnitControls(profile.settings, caps.ranges)
      .filter((key) => key !== 'powerLimitW'
        || !isSysmanPrimaryPowerRequest(profile.settings, caps.ranges, sysmanPowerLimits));
    if (wc.length > 0) unavailable = { controls: wc, message: EXTENDED_UNAVAILABLE_MSG };
  }
  if (unavailable && Object.keys(profile.settings).every((key) => unavailable.controls.includes(key))) {
    log(`[apply-on-boot] extended-unavailable refusal: ${unavailable.message} (${unavailable.controls.join(', ')}) - nothing applied, NO defaults restore`);
    return { applied: false, reason: unavailable.message, extendedUnavailable: true };
  }

  log(`[apply-on-boot] applying profile '${profile.name}' (${profileId}) to device ${deviceId_}`);
  // F3 instant apply (M2C-B) + M2C-C routing/elevation: ONE attempt, shared
  // with the UI apply path. A non-elevated parent delegates to the elevated
  // self-worker; the boot task runs elevated and applies in-process.
  // M4-D (PERMANENT acceptance): a waiver-not-set answer with a persisted
  // acceptance gets exactly ONE silent re-set + retry (mirror runApply) -
  // the M4-D boot probe that restores the driver waiver runs only in the
  // window path, so the logon/tray apply must honor the permanent consent
  // itself instead of restoring defaults over a stale driver waiver.
  // M17c (round-3 N1): EVERY attempt records into the session
  // refused-ceiling store via the backend's SHARED recording helper (the
  // same store the window path feeds - the packaged EXE applies in-process
  // here). The attempted-settings source: the worker envelope's `refused`
  // map, else the CLAMPED profile settings (step-4 N2 - executeApply
  // clamps profile.settings against extendedRangesFor(caps) internally, so
  // a hand-edited profile value above the caps max must record the CLAMPED
  // value the driver actually saw - a raw pre-clamp value would snap the
  // store at (pre-clamp - step) and mergeIntoRanges would no-op, and the
  // refused value would never degrade). Gate refusals (ocModeRefused /
  // extendedUnavailable) never record (config refusals, not driver
  // ceiling refusals).
  // M50: profile/boot applies share the same pre-clamp learned-ceiling
  // refusal as interactive applies. This must run in the parent before an
  // elevated worker can clamp the profile request down to 90 C.
  const profileClampRanges = extendedRangesFor(caps);
  const capabilityRefusal = tempCapabilityRefusal(profile.settings, profileClampRanges);
  const capabilityControls = capabilityRefusal?.controls ?? [];
  const capabilityPerControl = capabilityRefusal
    ? tempCapabilityPerControl(capabilityRefusal)
    : {};
  let profileState = null;
  try { profileState = await backend.getCurrentSettings(deviceId_); } catch { /* backend normalization remains as a fallback */ }
  const normalizedProfileSettings = normalizeBattlemageProfileSettings(profile.settings, caps, profileState);
  const routedProfileSettings = capabilityControls.length > 0
    ? Object.fromEntries(Object.entries(normalizedProfileSettings).filter(([key]) => !capabilityControls.includes(key)))
    : normalizedProfileSettings;
  // Revalidate raw PNP-bridged targets before either reporting an already-
  // applied no-op or performing a profile write/retry. IGCL listDevices may
  // return its process-cached enumeration; the Windows PNP query bypasses its
  // short cache and verifies the currently present full PNP instance.
  const durableTargetKey = requestedDeviceKey ?? settings.deviceKey;
  const requiresPnpBridge = typeof durableTargetKey === 'string' && pnpParts(durableTargetKey)
    && targetDeviceKey !== durableTargetKey;
  const rawPnpTargetIsCurrent = async () => {
    if (!requiresPnpBridge) return true;
    try {
      const [currentDevices, freshSnapshot] = await Promise.all([
        backend.listDevices(),
        getFreshPnpLocationSnapshot(),
      ]);
      const { device: currentTarget } = resolvePnpDeviceByLiveLocation(durableTargetKey, currentDevices, freshSnapshot);
      return Boolean(currentTarget && currentTarget.id === deviceId_);
    } catch {
      return false;
    }
  };
  if (!await rawPnpTargetIsCurrent()) {
    return { applied: false, reason: 'stale GPU target: the persisted device is no longer enumerated' };
  }
  // A startup apply often runs against a driver that already retained the
  // profile's live values. Do not repeat a native write merely to verify what
  // is already true; this avoids a false boot notification on drivers whose
  // setter reports a transient read-back mismatch for an idempotent write.
  if (capabilityControls.length === 0 && profileSettingsMatchCurrentState(
    normalizedProfileSettings, profileState, sysmanPowerLimits, caps.deviceName,
  )) {
    const perControl = Object.fromEntries(Object.keys(normalizedProfileSettings).map((control) => [
      control,
      { ok: true, readBackEqual: true, alreadyApplied: true },
    ]));
    log('[apply-on-boot] profile already matches the live device state - skipping the redundant startup write');
    return {
      applied: true,
      result: { ok: true, perControl, alreadyApplied: true },
      state: profileState,
      deviceKey: targetDeviceKey,
    };
  }
  const withCapabilityRefusal = (out) => {
    if (!capabilityRefusal) return withCapabilityFlags(out);
    const perControl = {
      ...(out?.result?.perControl ?? {}),
      ...capabilityPerControl,
    };
    return withCapabilityFlags({
      ...(out ?? {}),
      result: {
        ...(out?.result ?? {}),
        ok: Object.values(perControl).every((per) => per?.ok === true),
        perControl,
      },
    });
  };

  const recordRefusals = async (envelope) => {
    const attempted = envelope?.refused ?? envelope?.result?.refused
      ?? clampSettings(profile.settings, extendedRangesFor(caps));
    await recordApplyRefusalsSafely(backend, deviceId_, envelope, attempted, {
      ranges: caps?.ranges ?? null,
      deviceKey: targetDeviceKey,
      physicalTarget: physicalTargetOf(resolvedTarget),
    });
  };
  const attempt = async (waiverAccepted) => {
    if (capabilityRefusal && Object.keys(routedProfileSettings).length === 0) {
      let state = null;
      try { state = await backend.getCurrentSettings(deviceId_); } catch { /* degraded */ }
      return {
        result: { ok: false, perControl: capabilityPerControl },
        state,
        capabilityCeilingRefused: true,
      };
    }
    if (applyRunner?.needsWorker?.()) {
      // S2: the runner request carries the device-side waiver state so the
      // worker's in-memory flag matches what the user accepted. M3-C-E: it
      // carries the persisted ocMode so the worker's gate keys on the real
      // mode (its own caps always report extendedRanges). M4O: it carries
      // profileApply:true so the worker skips the STOCK gate (the profile
      // is the user's own deliberate state) while keeping the ceiling
      // refusal (>315 W never silently clamps).
      let workerResult;
      try {
        workerResult = await applyRunner.apply({
          deviceId: deviceId_,
          deviceKey: targetDeviceKey,
          physicalTarget: physicalTargetOf(resolvedTarget),
          settings: routedProfileSettings,
          profileName: profile.name,
          waiverAccepted,
          // M17d (Run D): the runner request carries the APPLY MODE (the same
          // value ocModeRefusal received here - OC_MODE_ADVANCED: a profile
          // applies as saved, so its W/C values route through the V1 runtime
          // per the V1-call pin; the interactive slider gate never applies to
          // profile applies).
          ocMode: OC_MODE_ADVANCED,
          profileApply: true,
          // M17c (step-4 N6): the parent-resolved limits-key rides the worker
          // request - the worker's gate thresholds must match the parent's
          // (the worker's own caps decode the subsystem only; the parent's
          // finalized caps carry the laptop branch).
          limitsKey: workerLimitsKey(caps),
        });
      } catch (error) {
        if (Number.isFinite(routedProfileSettings?.tempLimitC)) await markTemperatureRefusalCacheUnavailable(backend, error);
        throw error;
      }
      const out = withCapabilityRefusal(workerResult);
      await recordRefusals(out);
      return out;
    }
    // M4O: opts.profileApply:true - executeApply clamps against the
    // driver's TRUE limits (extendedRangesFor) instead of the mode-gated
    // caps.ranges (stock max 252 would silently reduce a saved 300 W
    // profile) and keys its safety-net capability refusal on the runtime
    // probe (oldIgcl.isCapable) instead of caps.extendedRanges.
    // M17d (Run D): ocMode: OC_MODE_ADVANCED - the same mode ocModeRefusal
    // received above, threaded into the split (the V1-call pin: a profile's
    // W/C values route through the bundled 2023 runtime's V1 setters).
    let applied;
    try {
      applied = await executeApply({ backend, oldIgcl, deviceId: deviceId_, deviceKey: targetDeviceKey, physicalTarget: physicalTargetOf(resolvedTarget), settings: routedProfileSettings, log, opts: { profileApply: true, waiverAccepted }, ocMode: OC_MODE_ADVANCED, sysmanPowerLimits });
    } catch (error) {
      if (Number.isFinite(routedProfileSettings?.tempLimitC)) await markTemperatureRefusalCacheUnavailable(backend, error);
      throw error;
    }
    const out = withCapabilityRefusal(applied);
    await recordRefusals(out);
    return out;
  };
  const profileResultOf = (out) => {
    const normalized = withCapabilityFlags(out);
    return {
      ...normalized.result,
      ...(normalized.extendedUnavailable === true ? { extendedUnavailable: true } : {}),
      ...(normalized.extendedUnavailablePartial === true ? { extendedUnavailablePartial: true } : {}),
      ...(normalized.capabilityCeilingRefused === true ? { capabilityCeilingRefused: true } : {}),
      ...(normalized.capabilityCeilingPartial === true ? { capabilityCeilingPartial: true } : {}),
    };
  };
  let result;
  let state = null;
  let extendedUnavailable = false;
  let extendedUnavailablePartial = false;
  let capabilityCeilingRefused = false;
  let capabilityCeilingPartial = false;
  try {
    // A profile must start from a clean slate: reset/verify stock before any
    // profile write so an old offset cannot conflict with a saved VF curve.
    const stock = await resetProfileToStock({ backend, deviceId: deviceId_, caps });
    if (!stock.verified) {
      // The reset's own reason is the diagnostic; the fixed sentence only
      // remains for a reset arm that produced none. A held lock is reported
      // honestly - resetToDefaults cannot clear it, so there is no retry.
      // `locked` is outcome metadata for callers/tests; the user-facing M22
      // copy is already inside `reason`, so no separate tray copy consumes it.
      return {
        applied: false,
        resetFailed: true,
        reason: stock.reason ?? 'reset-to-defaults did not verify; the profile was not applied',
        ...(stock.locked ? { locked: true } : {}),
        ...(stock.resetPolicyNotes?.length ? { resetPolicyNotes: stock.resetPolicyNotes } : {}),
      };
    }
    // Policy notes mean the reset verified but the app's device row differs
    // from the driver's own default. They are not failures. BootApplyDiagnostics
    // is native and privacy-filtered (fixed literals + numeric slots only), so
    // the free-form notes stay in the apply outcome/log rather than that file.
    for (const note of stock.resetPolicyNotes ?? []) log(`[apply-on-boot] reset policy note: ${note}`);
    let effectiveWaiverAccepted = caps.waiverAccepted === true;
    let out = await attempt(effectiveWaiverAccepted);
    result = profileResultOf(out);
    state = out.state;
    extendedUnavailable = out.extendedUnavailable === true;
    extendedUnavailablePartial = out.extendedUnavailablePartial === true;
    capabilityCeilingRefused = out.capabilityCeilingRefused === true;
    capabilityCeilingPartial = out.capabilityCeilingPartial === true;
    // M4-D: the apply answered waiver-not-set while the persisted acceptance
    // is true (settings.json - the user's permanent consent). Silently
    // re-set the driver waiver (in-process on the elevated boot task;
    // runner.waiverAccept on the tray path) and retry the apply ONCE. A
    // declined/unavailable re-set falls through to the honest failure path
    // (never a fake success). Exactly one retry - a second waiver-not-set
    // lands in the defaults restore below, never an endless loop.
    if (!result.ok && !applyStateMayHaveChanged(result) && hasWaiverNotSet(result) && settings.waiverAccepted === true) {
      if (!await rawPnpTargetIsCurrent()) {
        return { applied: false, reason: 'stale GPU target: the persisted device is no longer enumerated' };
      }
      log('[apply-on-boot] apply answered waiver-not-set with a persisted acceptance - silently re-setting the driver waiver and retrying ONCE');
      try {
        if (applyRunner?.needsWorker?.()) {
          await applyRunner.waiverAccept(deviceId_, targetDeviceKey, physicalTargetOf(resolvedTarget));
          await backend.restoreWaiverState(deviceId_, true);
        } else {
          await backend.setWaiverAccepted(deviceId_);
        }
        effectiveWaiverAccepted = true;
        out = await attempt(effectiveWaiverAccepted);
        result = profileResultOf(out);
        state = out.state;
        extendedUnavailable = out.extendedUnavailable === true;
        extendedUnavailablePartial = out.extendedUnavailablePartial === true;
        capabilityCeilingRefused = out.capabilityCeilingRefused === true;
        capabilityCeilingPartial = out.capabilityCeilingPartial === true;
      } catch (err) {
        log(`[apply-on-boot] waiver re-set failed: ${err.message} - falling through to the honest failure path`);
      }
    }
    if (!result.ok && shouldRetryStartupApply(result)) {
      log(`[apply-on-boot] transient driver initialization result - waiting ${STARTUP_APPLY_RETRY_DELAY_MS} ms and retrying ONCE`);
      await new Promise((resolve) => setTimeout(resolve, STARTUP_APPLY_RETRY_DELAY_MS));
      if (!await rawPnpTargetIsCurrent()) {
        return { applied: false, reason: 'stale GPU target: the persisted device is no longer enumerated' };
      }
      try {
        out = await attempt(effectiveWaiverAccepted);
        result = profileResultOf(out);
        state = out.state;
        extendedUnavailable = out.extendedUnavailable === true;
        extendedUnavailablePartial = out.extendedUnavailablePartial === true;
        capabilityCeilingRefused = out.capabilityCeilingRefused === true;
        capabilityCeilingPartial = out.capabilityCeilingPartial === true;
      } catch (err) {
        log(`[apply-on-boot] transient retry threw: ${err.message} - preserving the honest failure result`);
      }
    }
    log(`[apply-on-boot] attempt(s) completed with ${Object.keys(result.perControl).length} per-control result(s)`);
  } catch (err) {
    return { applied: false, reason: `apply threw: ${err.message}` };
  }
  if (!state) {
    try {
      state = await backend.getCurrentSettings(deviceId_);
    } catch {
      // Read-back failure (M2b step-5 NIT 5): degrade to a null state - the
      // outcome is still reported from `result`; never crash the flow.
    }
  }

  const reconciledResult = reconcileAppliedProfileResult(result, profile.settings, state, {
    sysmanPowerLimits,
    deviceName: caps.deviceName,
  });
  if (reconciledResult?.reconciledFromLiveState === true) {
    log('[apply-on-boot] apply reported a read-back failure, but the live device state matches every requested control; treating the profile as applied');
    result = reconciledResult;
  }

  if (applyStateMayHaveChanged(result)) {
    log('[apply-on-boot] uncertain driver state - no retry or defaults restore');
    return {
      applied: false,
      reason: 'Driver state may have changed. Refresh before another apply.',
      stateMayHaveChanged: true,
      fallbackSkipped: true,
      result,
      state,
    };
  }

  if (result.ok === true) {
    log(`[apply-on-boot] applied and read-back verified: ${JSON.stringify(result.perControl)}`);
    return { applied: true, result, state, deviceKey: targetDeviceKey };
  }

  // A per-control capability/range refusal is a configuration outcome, not
  // evidence that the adapter needs a global reset. This includes mixed
  // results where other requested controls already landed. If a true hardware
  // failure is also present, retain the existing reset behavior below.
  if (!skipDefaultsFallback && !extendedUnavailable && !capabilityCeilingRefused
    && hasOnlyConfigurationRefusals(result)) {
    log('[apply-on-boot] configuration refusal - defaults-restore fallback SKIPPED so supported controls remain landed');
    return {
      applied: false,
      reason: 'profile contains unsupported or out-of-range controls',
      result,
      state,
      fallbackSkipped: true,
      configurationRefused: true,
    };
  }

  // Failure -> defaults, never a silent partial apply. Reached either by a
  // non-waiver failure or by the M4-D retry also failing (the retry ran
  // exactly once above - a second waiver-not-set lands here honestly).
  //
  // M4M (F5): the in-app boot apply runs applyRunner-less (in-process ONLY -
  // NEVER the elevated worker, NEVER a UAC at logon). The packaged app is
  // ALWAYS elevated (requireAdministrator - the "unelevated" M4-D2 framing
  // is stale since 1.0.4), so the in-process apply persists on the product
  // path; only the dev tree can be unelevated. The fallback-skip is keyed
  // on the SESSION (skipDefaultsFallback), REGARDLESS of errorCode: an
  // app-start apply must NEVER wipe the live OC state over a failure (an
  if (skipDefaultsFallback || extendedUnavailable || capabilityCeilingRefused) {
    if (extendedUnavailable && !extendedUnavailablePartial && !capabilityCeilingRefused) {
      return {
        applied: false,
        reason: EXTENDED_UNAVAILABLE_MSG,
        result: { ...result, extendedUnavailable: true },
        state,
        fallbackSkipped: true,
        extendedUnavailable: true,
      };
    }
    if (capabilityCeilingRefused && !capabilityCeilingPartial) {
      return {
        applied: false,
        reason: capabilityRefusal?.message ?? 'temperature capability ceiling refused',
        result: { ...result, capabilityCeilingRefused: true },
        state,
        fallbackSkipped: true,
        capabilityCeilingRefused: true,
      };
    }
    if (extendedUnavailablePartial && !skipDefaultsFallback) {
      log('[apply-on-boot] mixed extended capability failure - defaults-restore fallback SKIPPED so available controls remain landed');
    } else if (capabilityCeilingPartial && !skipDefaultsFallback) {
      log('[apply-on-boot] mixed capability ceiling refusal - defaults-restore fallback SKIPPED so available controls remain landed');
    } else if (skipDefaultsFallback) {
      log('[apply-on-boot] boot variant (applyRunner-less, in-process): apply failed - defaults-restore fallback SKIPPED (an app-start apply must never wipe live OC state; logon applies run elevated via the ArcPowerBootApply task)');
    }
    return {
      applied: false,
      reason: extendedUnavailablePartial
        ? 'apply failed; unavailable controls skipped (available controls may have landed)'
        : capabilityCeilingPartial
          ? 'apply failed; capability-ceiling controls skipped (available controls may have landed)'
          : 'apply failed; defaults restore skipped (app-start applies never restore defaults)',
      result,
      state,
      fallbackSkipped: true,
      ...(extendedUnavailable ? { extendedUnavailable: true } : {}),
      ...(capabilityCeilingRefused ? { capabilityCeilingRefused: true } : {}),
    };
  }
  log(`[apply-on-boot] apply failed: ${JSON.stringify(result.perControl)} - restoring defaults`);
  let fallbackApplied = true;
  try {
    if (applyRunner?.needsWorker?.()) {
      const out = await applyRunner.reset(deviceId_, targetDeviceKey, physicalTargetOf(resolvedTarget));
      if (!out.ok) throw new Error('reset via elevated worker failed');
    } else {
      await backend.resetToDefaults(deviceId_);
    }
  } catch (err) {
    fallbackApplied = false;
    log(`[apply-on-boot] defaults restore FAILED: ${err.message}`);
  }
  let afterFallback = null;
  try {
    afterFallback = await backend.getCurrentSettings(deviceId_);
  } catch {
    // Read-back failure (M2b step-5 NIT 5): degrade to a null state - the
    // fallback flag + reason still report the outcome.
  }
  return {
    applied: false,
    reason: 'apply failed; defaults restored',
    fallbackApplied,
    result,
    state: afterFallback,
  };
}

/**
 * Boot-gated variant (`--apply-profile`): additionally requires ocOnBoot.
 * @param {{
 *   backend: import('./backend/backend.interface.js').IOCBackend,
 *   store: import('./store/profile-store.js').ProfileStore,
 *   profileId: string,
 *   deviceId?: number | null,   // M4-F: explicit target (default: persisted ?? devices[0])
 *   log?: (s: string) => void,
 *   oldIgcl?: object,
 *   applyRunner?: object | null,
 *   sysmanPowerLimits?: object | null, // M17i: the sysman PL2 companion
 *                                      // source - threaded through to the
 *                                      // shared apply (the --apply-profile
 *                                      // branch's companion must land)
 * }} ctx
 * @returns {Promise<{
 *   applied: boolean,
 *   reason: string,
 *   fallbackApplied?: boolean,
 *   result?: unknown,
 *   state?: unknown,
 * }>}
 */
export async function applyProfileOnBoot({ backend, store, profileId, deviceId = null, deviceKey = undefined, log = () => {}, oldIgcl = null, applyRunner = null, sysmanPowerLimits = null }) {
  return applyProfile({ backend, store, profileId, deviceId, deviceKey, log, requireOcOnBoot: true, oldIgcl, applyRunner, sysmanPowerLimits });
}

/**
 * M4M (F5): the IN-APP boot variant (window path - the app launched from
 * the HKCU Run value). Runs the boot-gated shared flow with applyRunner:
 * null (in-process ONLY - NEVER the elevated worker, no UAC at logon) and
 * the defaults-restore fallback SKIPPED regardless of errorCode (an
 * app-start apply must never wipe the live OC state over a failure - the
 * packaged app is always elevated, only the dev tree can be unelevated).
 * @param {{
 *   backend: import('./backend/backend.interface.js').IOCBackend,
 *   store: import('./store/profile-store.js').ProfileStore,
 *   profileId: string,
 *   deviceId?: number | null,   // M4-F: explicit target (default: persisted ?? devices[0])
 *   log?: (s: string) => void,
 *   oldIgcl?: object,
 * }} ctx
 * @returns {Promise<{
 *   applied: boolean,
 *   reason: string,
 *   fallbackSkipped?: boolean,
 *   result?: unknown,
 *   state?: unknown,
 * }>}
 */
export async function applyProfileBoot({ backend, store, profileId, deviceId = null, deviceKey = undefined, log = () => {}, oldIgcl = null, sysmanPowerLimits = null, getPnpLocationSnapshot = readWindowsPnpLocationSnapshot, getFreshPnpLocationSnapshot = () => readWindowsPnpLocationSnapshot({ fresh: true }) }) {
  return applyProfile({
    backend, store, profileId, deviceId, deviceKey, log,
    requireOcOnBoot: true,
    oldIgcl,
    applyRunner: null,
    skipDefaultsFallback: true,
    sysmanPowerLimits,
    getPnpLocationSnapshot,
    getFreshPnpLocationSnapshot,
  });
}

// A stale target is rejected before any hardware write. Only that outcome is
// eligible for one retry after the OS identity snapshot has settled. Check the
// current boot intent again so a deferred lookup cannot revive an old profile.
export async function retryBootAfterIdentity({ outcome, waitForIdentity, isStillActive, apply }) {
  if (outcome?.stateMayHaveChanged === true || applyStateMayHaveChanged(outcome?.result)) return outcome;
  if (!['stale GPU target: the persisted device is no longer enumerated', 'no devices enumerated'].includes(outcome?.reason)) return outcome;
  try {
    if (!await waitForIdentity() || !await isStillActive()) return outcome;
  } catch {
    return outcome;
  }
  return apply();
}

/**
 * M2b `--apply-profile <id>` CLI flow (no window, tray only). Runs the
 * boot-gated apply and owns the tray lifecycle: exactly ONE tray is created
 * (it keeps the app alive in this mode) and reused for the outcome balloon -
 * never two Tray instances (M2b review F2). The balloon claims "defaults
 * restored" ONLY when a restore actually ran (fallbackApplied !== undefined);
 * gate refusals balloon too, with the same reason-specific messages as the
 * tray click path (M2b step-5 NIT 1) - never a false "defaults restored".
 * @param {{
 *   backend: import('./backend/backend.interface.js').IOCBackend,
 *   store: import('./store/profile-store.js').ProfileStore,
 *   profileId: string,
 *   deviceId?: number | null,   // M4-F: explicit target (default: persisted ?? devices[0])
 *   setupTray: () => Promise<{ displayBalloon: (o: { title: string, content: string }) => void }>,
 *   log?: (s: string) => void,
 *   oldIgcl?: object,
 *   sysmanPowerLimits?: object | null, // M17f: the sysman PL2 companion
 * }} ctx
 * @returns {Promise<{
 *   applied: boolean,
 *   reason: string,
 *   fallbackApplied?: boolean,
 *   result?: unknown,
 *   state?: unknown,
 * }>}
 */
export async function runApplyOnStartup({ backend, store, profileId, deviceId = null, setupTray, log = () => {}, oldIgcl = null, sysmanPowerLimits = null }) {
  let out;
  try {
    out = await applyProfileOnBoot({ backend, store, profileId, deviceId, log, oldIgcl, sysmanPowerLimits });
  } catch (err) {
    out = { applied: false, reason: err.message };
  }
  const tray = await setupTray();
  if (out.applied) {
    log(`[apply-on-boot] applied profile '${profileId}'`);
    return out;
  }
  log(`[apply-on-boot] NOT applied: ${out.reason}`);
  // NIT 1: refusal outcomes balloon on the boot path too (the tray exists) -
  // same reason-specific messages as the tray click path (main.js); the
  // balloon never claims "defaults restored" unless a restore actually ran.
  const profiles = await store.loadProfiles().catch(() => []);
  const name = canonicalProfileById(profiles, profileId)?.name ?? profileId;
  const content = trayBalloonForOutcome(out, name);
  if (content) {
    try {
      tray.displayBalloon({ title: TRAY_BALLOON_TITLE, content });
    } catch {
      // tray may be unavailable in some sessions
    }
    log(`[apply-on-boot] tray balloon sent: ${content}`);
  }
  return out;
}
