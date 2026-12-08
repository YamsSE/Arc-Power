// Arc Power - M4-F device switch core (renderer). The selectDevice flow is
// a factory (createDeviceSwitcher) so the guard + the best-effort
// telemetry handover + the state resets are unit-testable under plain
// `node --test` (no DOM). app.ts wires the production instance:
//
//   selectDevice(id):
//     guard: one switch in flight (N10) + same-id/unknown-id no-ops;
//     api.telemetryStop(oldId) best-effort (catch -> warn toast);
//     api.telemetryStart(newId) best-effort (catch -> warn toast - the
//       switch MUST always complete);
//     api.getCapabilities(newId) + api.getCurrentSettings(newId) - a read
//       failure keeps the OLD device (the session never renders a
//       half-switched caps/state pair);
//     store.set({ deviceId, caps, state, latestSample: null, lastApply:
//       null }) - the header re-renders via the store subscriber, the
//       monitoring series resets via latestSample null ('-' until the
//       first tick);
//     api.deviceSet(id) (persist) - failure -> warn toast, the SESSION
//       switch stays (N9);
//     onSwitched() - the app re-renders the current page (renderPage).
//
// The waiver is NOT re-prompted on switch (the waiver is per-session
// global; the boot-apply/waiver prompt decision is boot-only).

import type { Capabilities, DeviceState, DeviceInfo, TelemetrySample, VendorDeviceInfo } from './types.ts';
import type { ArcPowerApi } from './arcpower.d.ts';
import type { Store } from './router.ts';
import { deviceHardwareKey } from './pure/device.ts';

export interface DeviceSwitchDeps {
  api: Pick<ArcPowerApi, 'telemetryStop' | 'telemetryStart' | 'getCapabilities' | 'getCurrentSettings' | 'deviceSet'> & Partial<Pick<ArcPowerApi, 'vendorInfo'>>;
  store: Store;
  /** Re-render the current page after the switch lands - and after a
   *  rejected switch to restore the selector to the committed device
   *  (app-level). */
  onSwitched: (id: number | null) => void;
  /** warn toast sink (never throws). */
  warn: (title: string, message: string) => void;
  /** Queue the latest request when a cross-window request races a switch. */
  queueWhileInFlight?: boolean;
}
function errText(err: unknown): string {
  return err instanceof Error ? err.message : String(err);
}
type TelemetryApi = Pick<ArcPowerApi, 'telemetryStop' | 'telemetryStart'>;
type TelemetryStopOptions = { expectReplacement?: boolean };
type TelemetryStartOptions = { completesHandoff?: boolean };

export async function stopTelemetry(
  api: TelemetryApi,
  deviceId: number | null,
  warn: (title: string, message: string) => void,
  options: TelemetryStopOptions = {},
): Promise<void> {
  if (deviceId === null && options.expectReplacement !== true) return;
  try {
    await api.telemetryStop(deviceId, options);
  } catch (err) {
    warn('Telemetry', `Stopping telemetry on device ${deviceId} failed: ${errText(err)}`);
  }
}

export async function startTelemetry(
  api: TelemetryApi,
  deviceId: number | null,
  warn: (title: string, message: string) => void,
  options: TelemetryStartOptions = {},
): Promise<boolean> {
  try {
    await api.telemetryStart(deviceId, options);
    return true;
  } catch (err) {
    warn('Telemetry', `Starting telemetry on device ${deviceId ?? 'none'} failed: ${errText(err)}`);
    return false;
  }
}


export type DeviceStateRead =
  | { ok: true; caps: Capabilities; state: DeviceState }
  | { ok: false; error: string };

/**
 * Read the caps/state pair for one device without throwing. This is the
 * session's rendering surface, so callers decide whether a failure is fatal:
 * a device switch keeps the OLD device, while boot keeps the generic
 * telemetry lane alive (a tuning-only read failure must never abort boot).
 */
export async function readDeviceState(
  api: Pick<ArcPowerApi, 'getCapabilities' | 'getCurrentSettings'>,
  deviceId: number,
): Promise<DeviceStateRead> {
  try {
    const [caps, state] = await Promise.all([
      api.getCapabilities(deviceId),
      api.getCurrentSettings(deviceId),
    ]);
    return { ok: true, caps, state };
  } catch (err) {
    return { ok: false, error: errText(err) };
  }
}

export interface FocusedBootDeps {
  deviceId: number;
  devices: DeviceInfo[];
  api: Pick<ArcPowerApi,
    'getCapabilities' | 'getCurrentSettings' | 'telemetryStart' | 'telemetryLatest' | 'vendorInfo'>;
  /** Start the focused lane plus every secondary dashboard lane. */
  configureTelemetry: (id: number, devices: DeviceInfo[]) => Promise<void> | void;
  /** Store/render the caps+state pair (and run the boot waiver prompt). */
  onCaps: (caps: Capabilities, state: DeviceState) => void;
  /** Feed the hydrated latest sample into the boot subscription. */
  acceptSample: (sample: TelemetrySample) => void;
  /** Record + surface the caps/state failure (it is not fatal). */
  onBootError: (message: string) => void;
  /** Surface a telemetry start failure (it is not fatal). */
  onTelemetryError: (message: string) => void;
}

export interface FocusedBootResult {
  caps: Capabilities | null;
  state: DeviceState | null;
  bootError: string | null;
  telemetryError: string | null;
  telemetryStarted: boolean;
  vendorInfo: VendorDeviceInfo | null;
}

/**
 * Boot the focused device: caps/state -> telemetry -> dashboard lanes ->
 * initial sample -> static vendor info.
 *
 * A caps/state failure is recorded but NEVER aborts the sequence. On a
 * non-Intel adapter the read can only fail through the tuning surface, while
 * the generic telemetry lane (CPU clock, D3DKMT VRAM/utilization, ADL/NVML)
 * and the dashboard do not depend on it. Aborting here was the live defect
 * that left every live metric as "-" on an AMD machine.
 */
export async function bootFocusedDevice(deps: FocusedBootDeps): Promise<FocusedBootResult> {
  const { deviceId } = deps;
  let caps: Capabilities | null = null;
  let state: DeviceState | null = null;
  let bootError: string | null = null;
  let telemetryError: string | null = null;
  let telemetryStarted = false;
  let vendorInfo: VendorDeviceInfo | null = null;

  const read = await readDeviceState(deps.api, deviceId);
  if (read.ok) {
    caps = read.caps;
    state = read.state;
    deps.onCaps(caps, state);
  } else {
    bootError = read.error;
    deps.onBootError(bootError);
  }

  try {
    await deps.api.telemetryStart(deviceId);
    telemetryStarted = true;
    await deps.configureTelemetry(deviceId, deps.devices);
    // Close the startup window where another renderer created the lane
    // before this listener was registered. A snapshot failure is not fatal.
    try {
      const initialSample = await deps.api.telemetryLatest(deviceId);
      if (initialSample) deps.acceptSample(initialSample);
    } catch { /* the live push remains the normal path */ }
  } catch (err) {
    telemetryError = errText(err);
    deps.onTelemetryError(telemetryError);
  }

  try {
    vendorInfo = (await deps.api.vendorInfo(deviceId)) ?? null;
  } catch {
    vendorInfo = null;
  }
  return { caps, state, bootError, telemetryError, telemetryStarted, vendorInfo };
}

// N10: ONE switch at a time - a second selectDevice while a switch is in
// flight is a no-op unless the caller explicitly opts into latest-request
// queueing (the cross-window panel path).
export function createDeviceSwitcher(deps: DeviceSwitchDeps): (id: number) => Promise<void> {
  let inFlight = false;
  let queuedId: number | null = null;

  const switchDevice = async (id: number): Promise<void> => {
    if (inFlight) {
      if (deps.queueWhileInFlight && Number.isInteger(id) && id >= 0) queuedId = id;
      return;
    }
    if (!Number.isInteger(id) || id < 0) return;
    const live = deps.store.get();
    if (id === live.deviceId) return;
    const selected = live.devices.find((d: DeviceInfo) => d.id === id);
    if (!selected) return;
    const hasUnsafeKey = typeof selected.deviceKey !== 'string' || selected.deviceKey.trim().length === 0;
    const duplicateKey = !hasUnsafeKey
      && live.devices.some((device) => device.id !== id && device.deviceKey === selected.deviceKey);
    if (hasUnsafeKey || duplicateKey) {
      deps.warn('GPU selection', 'This GPU has no unique stable identity and cannot be selected safely.');
      return;
    }
    const oldId = live.deviceId;
    inFlight = true;
    try {
      await stopTelemetry(deps.api, oldId, deps.warn, { expectReplacement: true });
      // Best-effort start (M5): the switch always completes.
      await startTelemetry(deps.api, id, deps.warn, { completesHandoff: true });
      // The caps/state pair is the session's rendering surface - a read
      // failure keeps the OLD device (never pair the new deviceId with a
      // stale or missing pair).
      const read = await readDeviceState(deps.api, id);
      if (!read.ok) {
        deps.warn('GPU switch', `Could not read device ${id} state: ${read.error}`);
        // The old owner was stopped before the speculative new-device read.
        // Roll the telemetry handoff back with the selection so the old
        // session does not keep filtering out samples from a stopped owner.
        await stopTelemetry(deps.api, id, deps.warn, { expectReplacement: true });
        await startTelemetry(deps.api, oldId, deps.warn, { completesHandoff: true });
        // The store never committed this pick. Re-render from the committed
        // selection so the hero selector cannot keep showing the rejected
        // device (the live "ACTIVE GPU = iGPU" desync).
        deps.onSwitched(oldId);
        return;
      }
      const { caps, state } = read;
      let vendorInfo = null;
      try {
        vendorInfo = deps.api.vendorInfo ? await deps.api.vendorInfo(id) : null;
      } catch {
        vendorInfo = null;
      }
      // Keep the adapter's own sample when focus changes. The map is updated
      // by the boot-level telemetry subscription, so switching GPU must not
      // blank the overlay/dashboard until the next tick.
      const latestSample = deps.store.get().latestSamples?.[selected.deviceKey ?? deviceHardwareKey(selected)] ?? null;
      deps.store.set({
        deviceId: id,
        caps,
        state,
        // OC mode is global in the backend, but capabilities are refreshed
        // for the newly selected physical adapter. Keep the segmented
        // control and fan/tuning surface aligned with that fresh snapshot;
        // otherwise a two-GPU switch can leave Stock/Advanced visually and
        // behaviorally bound to the previous GPU.
        ocMode: caps.ocMode ?? deps.store.get().ocMode,
        latestSample,
        lastApply: null,
        noIntel: false,
        osGpu: selected.osController ?? null,
        vendorInfo,
      });
      // Persist AFTER the session switch: a deviceSet failure keeps the
      // in-session selection; the next boot resolves the durable fallback.
      try {
        await deps.api.deviceSet({ deviceId: id, deviceKey: selected.deviceKey });
      } catch (err) {
        deps.warn('GPU selection', `The selection could not be saved - the switch stays for this session (${errText(err)})`);
      }
      deps.onSwitched(id);
    } finally {
      inFlight = false;
      const nextId = queuedId;
      queuedId = null;
      if (nextId !== null) void switchDevice(nextId);
    }
  };
  return switchDevice;
}
