// Auto Tuning: staged sweep modal opened from the Tuning Controls header.
//
// The surface is an in-app floating dialog above Tuning (not a second OS
// window). The live sweep is locked unless the native gate enables it (debug
// build + ARC_POWER_AUTO_OC_LIVE=1 + elevated); a mock host runs a clearly
// labelled no-write preview. Release builds hide the entry point.
import { el, clear } from '../dom.ts';
import { api } from '../ipc.ts';
import { toast } from './toast.ts';
import type { PageContext } from '../router.ts';
import type {
  ApplyResponse, AutoOcGate, Capabilities, DeviceInfo, DeviceState, Settings, StabilityRunStatus,
  TelemetrySample, VfCurveRange,
} from '../types.ts';
import type { AutoOcJournal, AutoOcJournalVf } from '../arcpower.d.ts';
import { isBattlemageGpuName } from '../pure/hardware-icons.ts';
import { gpuApplyTargetOptions, type ExpectedGpuApplyTarget } from '../pure/gpu-apply-target.ts';
import {
  AUTO_OC_FINAL_VALIDATION_SEC,
  autoOcPowerLimitTarget, autoOcPreflight, autoOcStageRange, autoOcStageSupported, autoOcStageUnits,
  buildAutoOcStagedPlan, coreRunStart,
  type AutoOcFacts, type AutoOcRefusal, type AutoOcSoakStatus, type AutoOcStageName,
  type AutoOcStagePlan, type AutoOcStagedPlan, type AutoOcUnitConversion,
} from '../pure/auto-oc.ts';
import { autoOcPassMark } from '../pure/auto-oc-pass.ts';
import { deactivationPatch, hasActiveProfiles, resolveActiveProfile } from '../pure/active-profile.ts';
import {
  runAutoOc,
  type AutoOcBaseline, type AutoOcJournalEntry, type AutoOcProfile,
  type AutoOcRunApi, type AutoOcRunStep, type AutoOcStatus,
} from '../auto-oc-runner.ts';
import {
  isValidNativeVfCurve, matchesVfCurveReference, type VfCurvePoint,
} from '../pure/vf-curve.ts';
import {
  coreOffsetCurveRefusal,
  selectVfScanPoints, vfCurveRestoreWrite, vfProfileSaveSettings, vfRestoreMatches, vfRestoreResetSettings,
  vfOverclockRowCount,
  VF_SCAN_ABORT_TEMP_C, VF_SCAN_FINAL_SOAK_SEC, VF_SCAN_SETTLE_SEC, VF_SCAN_STEP_SOAK_SEC,
  type VfApplyResponse,
} from '../pure/vf-scan.ts';
import { planVramStage } from '../pure/auto-oc.ts';
import { deviceLimitsOf } from '../pure/device-limits.ts';
import { buildVfUndervoltPlan, VF_UNDERVOLT_SETTLE_SEC, VF_UNDERVOLT_WINDOW_SEC } from '../pure/vf-undervolt.ts';
import { runVfUndervolt, type VfUndervoltApi, type VfUndervoltCapture, type VfUndervoltStatus } from '../vf-undervolt-runner.ts';
import { tuningFinishedCore, tuningFinishedCurve, TUNING_FINISHED_CAVEAT } from '../pure/auto-tuning-copy.ts';
import { vfVoltageLiftCurve } from '../pure/vf-voltage.ts';
import { deviceHardwareKey } from '../pure/device.ts';
import {
  createAutoOcProgressView, type AutoOcProgressView,
} from './auto-oc-progress.ts';
import { autoOcPlannedRows } from '../pure/auto-oc-progress.ts';
import {
  runVfScan, VF_SCAN_MAX_STEPS_PER_POINT, VF_SCAN_PL_SOAK_SEC,
  type VfScanCapture, type VfScanJournalEntry, type VfScanRow, type VfScanRunApi,
  type VfScanStatus, type VfSessionSample,
} from '../vf-scan-runner.ts';

const ROOT_ID = 'auto-oc-modal-root';
const CONTROL_KEY: Record<AutoOcStageName, 'powerLimitW' | 'gpuVoltOffsetV' | 'gpuFreqOffsetMhz' | 'vramFreqOffsetGts'> = {
  pl: 'powerLimitW',
  voltage: 'gpuVoltOffsetV',
  core: 'gpuFreqOffsetMhz',
  vram: 'vramFreqOffsetGts',
};
const IDENTITY_UNITS: AutoOcUnitConversion = { toDisplay: (value) => value, toRaw: (value) => value };
const STAGE_LABEL: Record<AutoOcStageName, string> = {
  pl: 'Power limit',
  voltage: 'Voltage',
  core: 'Core offset',
  vram: 'VRAM clock',
};
const STATE_TEXT: Record<string, string> = {
  pending: 'Waiting', applying: 'Applying', soaking: 'Testing', running: 'Running',
  passed: 'Passed', applied: 'Applied', held: 'Held', failed: 'Failed', skipped: 'Skipped',
};
/** VF live follows the native gate; preview hosts stay write-free. */
const VF_LIVE_SCAN_ENABLED = true;
const VF_LIVE_DISABLED_REASON = 'VF live scan is not enabled in this build.';

interface VfModalFacts {
  range: VfCurveRange | null;
  stock: VfCurvePoint[] | null;
  live: VfCurvePoint[] | null;
  rangeOk: boolean;
  stockOk: boolean;
  liveOk: boolean;
  referenceOk: boolean;
  coreZero: boolean;
  vfSupported: boolean;
  fanAuto: boolean;
  elevated: boolean;
  gateEnabled: boolean;
}
/** The header button is hidden in release builds unless the preview flag is on. */
export function autoOcEntryVisible(gate: AutoOcGate | null): boolean {
  if (!gate) return false;
  if (gate.preview) return true;
  return gate.build === 'dev' || gate.enabled === true;
}

/** The Tuning Controls header's Auto Tuning entry point. */
export function createAutoOcOpenButton(ctx: PageContext): HTMLButtonElement {
  const button = el('button', {
    type: 'button',
    class: 'btn btn-primary btn-sm auto-oc-open',
    text: 'Auto Tuning',
    hidden: true,
    'aria-haspopup': 'dialog',
  });
  button.addEventListener('click', () => showAutoOcModal(ctx, button));
  void api.autoOcGate().then((gate) => {
    button.hidden = !autoOcEntryVisible(gate);
    button.title = gate.enabled
      ? 'Open Auto Tuning'
      : gate.reason;
  }).catch(() => { button.hidden = true; });
  return button;
}

function formatStep(stage: AutoOcStageName, value: number): string {
  if (stage === 'pl') return value + ' W';
  if (stage === 'voltage') return (value > 0 ? '+' : '') + value.toFixed(3) + ' V';
  if (stage === 'vram') return value + ' MHz';
  return (value > 0 ? '+' : '') + value + ' MHz';
}

function formatStageLimit(stage: AutoOcStageName, value: number): string {
  if (stage === 'pl') return (Math.round(value * 10) / 10) + ' W';
  if (stage === 'voltage') return (value > 0 ? '+' : '') + value.toFixed(3) + ' V';
  if (stage === 'vram') return value + ' MHz';
  return (value > 0 ? '+' : '') + value + ' MHz';
}

let activeTeardown: (() => void) | null = null;

/** Open the Auto Tuning modal; an existing instance is removed first. */
export function showAutoOcModal(ctx: PageContext, trigger?: HTMLElement | null): void {
  activeTeardown?.();
  document.getElementById(ROOT_ID)?.remove();
  for (const stale of document.querySelectorAll('.auto-oc-modal-overlay')) stale.remove();

  const previouslyFocused = trigger
    ?? (document.activeElement instanceof HTMLElement ? document.activeElement : null);

  let gate: AutoOcGate | null = null;
  let facts: AutoOcFacts | null = null;
  let plan: AutoOcStagedPlan | null = null;
  let refusal: AutoOcRefusal | null = null;
  let device: DeviceInfo | null = null;
  let caps: Capabilities | null = null;
  let deviceKey = '';
  let deviceName = '';
  let expectedTarget: ExpectedGpuApplyTarget | null = null;
  // Captured once, before the first sweep. A sweep promotes the GPU to
  // advanced; re-reading the mode afterwards would capture that promotion and
  // a second sweep would never restore stock.
  let previousMode: 'stock' | 'advanced' | null = null;
  // The LIVE mode read immediately before the promotion of THIS run. The
  // restore re-applies this, never a hard-coded stock: a GPU can hold applied
  // raw tuning with no active profile.
  let runStartMode: 'stock' | 'advanced' | null = null;
  let activeProfileId: string | null = null;
  let stockPower: number | null = null;
  let stockTemp: number | null = null;
  let stockFan: string | null = null;
  let baseline: AutoOcBaseline = {
    gpuFreqOffsetMhz: null, gpuVoltOffsetV: null, powerLimitW: null, vramFreqOffsetGts: null,
  };
  let units: Record<AutoOcStageName, AutoOcUnitConversion> = {
    pl: IDENTITY_UNITS, voltage: IDENTITY_UNITS, core: IDENTITY_UNITS, vram: IDENTITY_UNITS,
  };
  let preview = false;
  let loading = true;
  let error: string | null = null;
  let running = false;
  let cancelled = false;
  let status: AutoOcStatus | null = null;
  let lastProfile: AutoOcProfile | null = null;
  let lastMessage = '';
  let scanMode: 'core' | 'vf' = 'core';
  let vfTargetMode: 'overclock' | 'undervolt' = 'overclock';
  let undervoltStatus: VfUndervoltStatus | null = null;
  let undervoltRun = false;
  let undervoltCancelled = false;
  let currentState: DeviceState | null = null;
  let vfPoints: ReturnType<typeof selectVfScanPoints> = [];
  let vfRefusal: AutoOcRefusal | null = null;
  let vfStatus: VfScanStatus | null = null;
  let vfLastProfile: Settings | null = null;
  // The dial is created ONCE and updated in place; paint() only re-appends it.
  let progressView: AutoOcProgressView | null = null;
  let progressPlan: AutoOcStagedPlan | null = null;
  let stepTbody: HTMLElement | null = null;
  let stepTable: HTMLElement | null = null;
  let progressMode = '';
  let progressPhase: AutoOcStatus['phase'] | null = null;
  let progressHadProfile = false;
  let lastTelemetrySample: TelemetrySample | null = null;
  let telemetryUnsub: (() => void) | null = null;
  let telemetryDeviceId: number | null = null;

  const titleId = 'auto-oc-modal-title';
  const overlay = el('div', { class: 'auto-oc-modal-overlay', id: ROOT_ID });
  const panel = el('div', {
    class: 'auto-oc-modal',
    role: 'dialog',
    'aria-modal': 'true',
    'aria-labelledby': titleId,
    tabindex: '-1',
  });
  const header = el('div', { class: 'auto-oc-modal-header' });
  const body = el('div', { class: 'auto-oc-modal-body' });
  const actions = el('div', { class: 'auto-oc-modal-actions' });
  const closeButton = el('button', {
    type: 'button',
    class: 'btn btn-ghost btn-sm auto-oc-close',
    text: 'Close',
    'aria-label': 'Close Auto Tuning',
    onClick: () => requestClose(),
  });
  panel.append(header, body, actions);
  overlay.append(panel);
  document.body.append(overlay);

  function close(): void {
    activeTeardown = null;
    document.removeEventListener('keydown', onKeyDown, true);
    stopTelemetry();
    progressView?.dispose();
    progressView = null;
    progressMode = '';
    stepTbody = null;
    stepTable = null;
    overlay.remove();
    previouslyFocused?.focus();
  }

  function requestClose(): void {
    if (running) {
      cancelled = true;
      lastMessage = 'Cancelling after the current step…';
      paint();
      return;
    }
    close();
  }

  function onKeyDown(event: KeyboardEvent): void {
    if (event.key === 'Escape') {
      event.preventDefault();
      event.stopPropagation();
      requestClose();
      return;
    }
    if (event.key !== 'Tab') return;
    const focusable = Array.from(panel.querySelectorAll<HTMLElement>(
      'button:not([disabled]), [href], input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])',
    )).filter((node) => node.offsetParent !== null || node === document.activeElement);
    if (focusable.length === 0) { event.preventDefault(); panel.focus(); return; }
    const first = focusable[0];
    const last = focusable[focusable.length - 1];
    const current = document.activeElement;
    if (event.shiftKey && (current === first || !panel.contains(current))) {
      event.preventDefault();
      last.focus();
    } else if (!event.shiftKey && (current === last || !panel.contains(current))) {
      event.preventDefault();
      first.focus();
    }
  }

  activeTeardown = close;
  document.addEventListener('keydown', onKeyDown, true);

  function stagePlan(stage: AutoOcStageName): AutoOcStagePlan | null {
    return plan?.stages.find((entry) => entry.stage === stage) ?? null;
  }

  function vfRangeOk(range: VfCurveRange | null | undefined): range is VfCurveRange {
    return !!range
      && Number.isFinite(range.voltageMinV) && Number.isFinite(range.voltageMaxV)
      && Number.isFinite(range.freqMinMhz) && Number.isFinite(range.freqMaxMhz)
      && range.voltageMinV <= range.voltageMaxV && range.freqMinMhz <= range.freqMaxMhz
      && Number.isFinite(range.maxPoints) && range.maxPoints >= 2;
  }

  function vfFactsNow(): VfModalFacts | null {
    if (!facts) return null;
    const range = caps?.vfCurveRange ?? null;
    const stock = currentState?.vfCurveDefault ?? null;
    const live = currentState?.vfCurve ?? null;
    const rangeOk = vfRangeOk(range);
    const stockOk = rangeOk && isValidNativeVfCurve(stock, range);
    const liveOk = rangeOk && isValidNativeVfCurve(live, range);
    return {
      range,
      stock,
      live,
      rangeOk,
      stockOk,
      liveOk,
      referenceOk: stockOk && liveOk && matchesVfCurveReference(stock, live),
      coreZero: (currentState?.gpuFreqOffsetMhz ?? 0) === 0
        && (currentState?.gpuVoltOffsetV ?? 0) === 0,
      vfSupported: caps?.controls?.vfCurve === true,
      fanAuto: !facts.fanControl || facts.fanMode === 'auto',
      elevated: gate?.elevated === true,
      gateEnabled: gate?.enabled === true,
    };
  }

  function vfRefusalMessage(vf: VfModalFacts): AutoOcRefusal | null {
    if (!facts) return { code: 'no-gpu', message: 'No GPU is selected.' };
    if (!facts.battlemage) return { code: 'not-b-series', message: 'VF Auto Tuning is available on Intel Arc B-series graphics only.' };
    if (facts.integrated || facts.mobile) return { code: 'integrated-mobile', message: 'VF Auto Tuning does not run on integrated, mobile or hybrid graphics.' };
    if (!vf.vfSupported) return { code: 'no-vf-curve', message: 'This GPU does not expose a writable VF curve.' };
    if (!vf.rangeOk) return { code: 'no-vf-range', message: 'The VF curve range is unavailable.' };
    if (!vf.stockOk) return { code: 'invalid-stock', message: 'The driver STOCK VF curve is not a valid native table.' };
    if (!vf.liveOk) return { code: 'invalid-live', message: 'The live VF curve is not a valid native table.' };
    if (!vf.referenceOk) return { code: 'reference-mismatch', message: 'The live VF curve does not match the STOCK reference. Refresh the curve first.' };
    if (!vf.coreZero) return { code: 'core-offsets', message: 'Reset both core offsets to zero before the VF scan.' };
    if (!vf.fanAuto && !preview) return { code: 'fan-not-auto', message: 'Set the fan to Auto before the VF scan.' };
    if (facts.activeProfile) return { code: 'manual-profile-active', message: 'Deactivate the saved profile on this GPU before the VF scan.' };
    if (facts.arcSleepActive) return { code: 'arc-sleep-active', message: 'Stop Arc Sleep before the VF scan.' };
    if (facts.stabilityRunning) return { code: 'stability-active', message: 'Wait for the active Stability Lab run to finish.' };
    if (!preview) {
      if (!vf.elevated) return { code: 'not-elevated', message: 'VF Auto Tuning needs an elevated Arc Power host.' };
      if (!vf.gateEnabled) return { code: 'gate', message: gate?.reason ?? 'Auto Tuning is not enabled for this host.' };
    }
    return null;
  }

  /** The pure planner owns the raw <-> display conversion (unit-tested). */
  function buildPlanFrom(capabilities: Capabilities | null, state: DeviceState | null, name: string): AutoOcStagedPlan {
    return buildAutoOcStagedPlan(capabilities, state, name);
  }

  async function refresh(): Promise<void> {
    loading = true;
    error = null;
    const stored = ctx.store.get();
    device = stored.devices?.find((row) => row.id === stored.deviceId) ?? null;
    caps = stored.caps ?? null;
    deviceKey = device?.deviceKey ?? caps?.deviceKey ?? '';
    deviceName = caps?.deviceName ?? device?.name ?? '';
    expectedTarget = gpuApplyTargetOptions(device).expectedTarget ?? null;
    previousMode ??= stored.ocMode ?? 'stock';
    let state: DeviceState | null = stored.state ?? null;
    try {
      if (device) state = await api.getCurrentSettings(device.id).catch(() => state);
      currentState = state;
      const [gateResult, profiles, arcSleep, stability, health] = await Promise.all([
        api.autoOcGate(),
        api.profilesList(),
        api.arcSleepStateGet().catch(() => null),
        api.stabilityRunStatus().catch(() => null),
        api.health().catch(() => null),
      ]);
      gate = gateResult;
      preview = health?.backend === 'mock' || gateResult.preview === true;
      // Per-key map first, then the legacy scalar only when the row belongs to
      // this GPU - never show another adapter's profile as active here.
      activeProfileId = resolveActiveProfile(profiles.settings, profiles.profiles, deviceKey || null)?.id ?? null;
      stockPower = typeof state?.powerLimitW === 'number' ? state.powerLimitW : null;
      stockTemp = typeof state?.tempLimitC === 'number' ? state.tempLimitC : null;
      stockFan = state?.fanMode ?? null;
      baseline = {
        gpuFreqOffsetMhz: typeof state?.gpuFreqOffsetMhz === 'number' ? state.gpuFreqOffsetMhz : null,
        gpuVoltOffsetV: typeof state?.gpuVoltOffsetV === 'number' ? state.gpuVoltOffsetV : null,
        powerLimitW: typeof state?.powerLimitW === 'number' ? state.powerLimitW : null,
        vramFreqOffsetGts: typeof state?.vramFreqOffsetGts === 'number' ? state.vramFreqOffsetGts : null,
      };
      units = {
        pl: autoOcStageUnits('pl', caps, deviceName),
        voltage: autoOcStageUnits('voltage', caps, deviceName),
        core: IDENTITY_UNITS,
        vram: autoOcStageUnits('vram', caps, deviceName),
      };
      plan = buildPlanFrom(caps, state, deviceName);
      progressPlan = plan;
      facts = {
        battlemage: isBattlemageGpuName(deviceName, device ?? undefined),
        integrated: device?.integrated === true,
        mobile: device?.mobile === true,
        offsetSupported: caps?.controls?.gpuFreqOffset === true,
        offsetRange: caps?.ranges?.gpuFreqOffsetMhz
          ? { min: caps.ranges.gpuFreqOffsetMhz.min, max: caps.ranges.gpuFreqOffsetMhz.max, step: caps.ranges.gpuFreqOffsetMhz.step }
          : null,
        liveOffsetMhz: typeof state?.gpuFreqOffsetMhz === 'number' ? state.gpuFreqOffsetMhz : null,
        fanControl: caps?.fan?.canControl === true,
        fanMode: state?.fanMode ?? null,
        activeProfile: activeProfileId !== null,
        arcSleepActive: arcSleep?.policy === 'adaptive' || arcSleep?.status === 'recovery-pending',
        stabilityRunning: stability?.state === 'running',
        powerLimitSupported: autoOcStageSupported(caps, 'pl'),
        voltageSupported: autoOcStageSupported(caps, 'voltage'),
      };
      refusal = !expectedTarget && !preview
        ? { code: 'identity', message: 'This GPU could not be identified unambiguously for a native apply.' }
        : autoOcPreflight(facts);
      startTelemetry();
      // The core sweep shares the driver tuning surface with the VF curve: a
      // custom curve cannot survive a nonzero core offset, so it must be stock.
      if (!preview && !refusal) {
        const curveBlock = coreOffsetCurveRefusal(state?.vfCurveDefault, state?.vfCurve);
        if (curveBlock) refusal = curveBlock;
      }
      const vf = vfFactsNow();
      vfPoints = vf && vf.rangeOk && vf.stockOk && vf.range
        ? selectVfScanPoints(vf.stock, vf.range)
        : [];
      vfRefusal = vf ? vfRefusalMessage(vf) : { code: 'no-gpu', message: 'No GPU is selected.' };
    } catch (caught) {
      error = caught instanceof Error ? caught.message : String(caught);
    }
    loading = false;
    paint();
  }

  function applyPatch(patch: Settings): Promise<ApplyResponse> {
    if (!device) throw new Error('No GPU is selected.');
    return api.applySettings(device.id, patch, expectedTarget ? { expectedTarget } : undefined);
  }

  /**
   * Put the captured pre-run VF curve back EXACTLY.
   *
   * A core sweep never writes a curve, so this never asks the driver to reset
   * to its STOCK default: the captured points are written absolutely, with the
   * current LIVE curve as the reference. The driver only accepts a curve write
   * while both core offsets are zero, so the offsets are cleared first and put
   * back afterwards (the offsets wrote fine on top of an applied curve during
   * the VF scan).
   */
  async function restoreCapturedCurve(captured: VfCurvePoint[]): Promise<void> {
    if (!device) throw new Error('No GPU is selected.');
    const before = await api.getCurrentSettings(device.id).catch(() => null);
    if (!before) throw new Error('The live settings could not be read, so the pre-run VF curve was not restored.');
    const first = vfCurveRestoreWrite(captured, before);
    if (first.satisfied) return;
    const frequency = typeof before.gpuFreqOffsetMhz === 'number' ? before.gpuFreqOffsetMhz : null;
    const voltage = typeof before.gpuVoltOffsetV === 'number' ? before.gpuVoltOffsetV : null;
    let live = before;
    const clear: Settings = {};
    if (first.clearOffsets.gpuFreqOffsetMhz !== undefined) clear.gpuFreqOffsetMhz = 0;
    if (first.clearOffsets.gpuVoltOffsetV !== undefined) clear.gpuVoltOffsetV = 0;
    if (Object.keys(clear).length > 0) {
      await applyPatch(clear);
      const cleared = await api.getCurrentSettings(device.id).catch(() => null);
      if (!cleared) throw new Error('The core offsets could not be verified at zero before the VF curve restore.');
      live = cleared;
    }
    // Recompute against the curve the driver reports AFTER the offsets were
    // cleared: clearing them can itself re-solve the live curve.
    const plan = vfCurveRestoreWrite(captured, live);
    if (!plan.satisfied) {
      if (!plan.write) throw new Error('The captured pre-run VF curve is not a valid restore target.');
      const response = await applyPatch(plan.write);
      const control = response?.result?.perControl?.vfCurve;
      if (response?.result?.ok !== true || control?.ok !== true) {
        throw new Error('The driver did not accept the pre-run VF curve: '
          + JSON.stringify(control ?? response?.result ?? response));
      }
      const after = await api.getCurrentSettings(device.id).catch(() => null);
      if (!vfRestoreMatches(after?.vfCurve ?? null, captured)) {
        throw new Error('The pre-run VF curve did not read back after the restore write.');
      }
    }
    // Put the offsets back only after the curve is in place.
    const restore: Settings = {};
    if (clear.gpuFreqOffsetMhz !== undefined && frequency !== null) restore.gpuFreqOffsetMhz = frequency;
    if (clear.gpuVoltOffsetV !== undefined && voltage !== null) restore.gpuVoltOffsetV = voltage;
    if (Object.keys(restore).length > 0) await applyPatch(restore);
  }

  async function applyBaselineRestore(captured: AutoOcBaseline): Promise<void> {
    // The curve goes first: a scalar offset write can re-solve the curve, and
    // a curve write requires the offsets at zero.
    if (captured.vfCurve && captured.vfCurve.length >= 2) {
      await restoreCapturedCurve(captured.vfCurve);
    }
    const patch: Settings = {};
    if (captured.gpuFreqOffsetMhz !== null) patch.gpuFreqOffsetMhz = captured.gpuFreqOffsetMhz;
    if (captured.gpuVoltOffsetV !== null) patch.gpuVoltOffsetV = captured.gpuVoltOffsetV;
    if (captured.powerLimitW !== null) patch.powerLimitW = captured.powerLimitW;
    if (captured.vramFreqOffsetGts !== null && captured.vramFreqOffsetGts !== undefined) {
      patch.vramFreqOffsetGts = captured.vramFreqOffsetGts;
    }
    if (Object.keys(patch).length === 0) return;
    const response = await applyPatch(patch);
    for (const key of Object.keys(patch)) {
      const control = response?.result?.perControl?.[key];
      if (response?.result?.ok !== true || control?.ok !== true || control?.readBackEqual !== true) {
        throw new Error('The driver did not verify the restored ' + key + '.');
      }
    }
  }

  async function verifyBaselineMatches(captured: AutoOcBaseline): Promise<boolean> {
    if (!device) return false;
    const live = await api.getCurrentSettings(device.id);
    if (!baselineMatches(live, captured)) return false;
    if (captured.vfCurve && captured.vfCurve.length >= 2) {
      return vfRestoreMatches(live?.vfCurve ?? null, captured.vfCurve);
    }
    return true;
  }

  type ModalJournalEntry = {
    phase: AutoOcJournalEntry['phase'] | 'completed';
    stage: AutoOcJournalEntry['stage'] | 'vf' | 'validate';
    target: number | null;
    lastVerifiedMhz: number;
    vf?: AutoOcJournalVf | null;
  };

  /** v1 for scalar/core runs, v2 + the VF block for every VF write. */
  async function writeJournal(runId: string, startedAt: string, entry: ModalJournalEntry): Promise<void> {
    const vf = entry.vf ?? null;
    const journal: AutoOcJournal = {
      schemaVersion: vf ? 2 : 1,
      runId,
      deviceKey,
      phase: entry.phase,
      attempt: 0,
      targetMhz: vf ? 0 : entry.stage === 'core' && entry.target !== null ? Math.round(entry.target) : 0,
      lastVerifiedMhz: vf ? 0 : Math.round(entry.lastVerifiedMhz),
      stockPowerLimit: stockPower,
      stockTempLimit: stockTemp,
      stockFanMode: stockFan,
      stockVoltOffsetRaw: baseline.gpuVoltOffsetV,
      stockFreqOffsetMhz: baseline.gpuFreqOffsetMhz,
      stockVramFreqOffset: baseline.vramFreqOffsetGts ?? null,
      startedAt,
      updatedAt: new Date().toISOString(),
    };
    if (entry.stage) journal.stage = entry.stage;
    if (entry.target !== null) journal.target = entry.target;
    if (vf) journal.vf = vf;
    await api.autoOcJournalWrite(journal);
  }

  function previewApi(): AutoOcRunApi {
    const polls = new Map<string, number>();
    let previewMs = Date.now();
    const previewClock = (): number => { previewMs += 5000; return previewMs; };
    let soak = 0;
    let previewVram = currentState?.vramFreqOffsetGts ?? null;
    return {
      journal: async () => {},
      clearJournal: async () => {},
      applyControl: async (stage, value) => {
        if (stage === 'vram') previewVram = units.vram.toRaw(value);
      },
      startSoak: async (seconds: number) => {
        // Preview: no real wait; the per-stage duration is still shown in the plan.
        soak += 1;
        const id = seconds > AUTO_OC_FINAL_VALIDATION_SEC ? 'preview-long-' + soak : 'preview-' + soak;
        polls.set(id, 0);
        return id;
      },
      pollSoak: async (runId): Promise<(AutoOcSoakStatus & { state?: 'running' | 'completed' | 'aborted' }) | null> => {
        const count = (polls.get(runId) ?? 0) + 1;
        polls.set(runId, count);
        if (runId.startsWith('preview-long-')) {
          return {
            state: 'running', sampleCount: count, artifactChecks: count * 2,
            thresholdBreaches: 0, tdrCount: 0, artifactErrorCount: 0,
            whea: { errorCount: 0 }, metrics: { currentTempC: 60, vramClockMhz: previewVram },
          };
        }
        if (count < 2) {
          return { state: 'running', sampleCount: count, artifactChecks: 0, metrics: { currentTempC: 58 + (count % 3) } };
        }
        // The simulated soak always performs artifact readback checks, so the
        // preview exercises the "no checks, no pass" gate with real proof.
        return {
          state: 'completed', outcome: 'passed', sampleCount: 12,
          thresholdBreaches: 0, tdrCount: 0, artifactErrorCount: 0, artifactChecks: 20,
          whea: { errorCount: 0 }, metrics: { currentTempC: 62, vramClockMhz: previewVram },
        };
      },
      cancelSoak: async () => {},
      readVram: async () => {
        return previewVram === null ? null : units.vram.toDisplay(previewVram);
      },
      saveProfile: async (profile) => {
        lastProfile = profile;
        return { saved: true, activated: true, status: 'preview' };
      },
      restoreBaseline: async () => {},
      verifyBaseline: async () => true,
      restoreMode: async () => 'stock',
      setMode: async (mode) => mode,
      // Preview only: a fast clock keeps the simulated windows short. The
      // continuous core session no longer completes after a couple of polls,
      // so a real clock would make the preview wait the full 20 s per step.
      now: previewClock,
    };
  }

  /**
   * Every GPU write this modal makes is bounded. The native apply is
   * synchronous inside the host, so a wedged driver used to leave the promise
   * pending forever: the runner never reached its fatal path, the journal was
   * never restored, and the sweep appeared to hang. A deadline turns that into
   * an Err the runner already knows how to unwind.
   */
  // Defence in depth. The host owns the real deadline (10 s by default,
  // `ARC_POWER_APPLY_DEADLINE_MS`, and it never abandons the write), so this
  // sits above it and only catches a wedged renderer/bridge transport.
  const GPU_WRITE_DEADLINE_MS = 15_000;
  async function applyWithDeadline(patch: Settings) {
    let timer: ReturnType<typeof setTimeout> | undefined;
    const deadline = new Promise<never>((_resolve, reject) => {
      timer = setTimeout(() => reject(new Error(
        'The GPU write did not answer within ' + GPU_WRITE_DEADLINE_MS / 1000
        + ' s; the driver may be wedged. Restoring the pre-sweep settings.')), GPU_WRITE_DEADLINE_MS);
    });
    try {
      return await Promise.race([applyPatch(patch), deadline]);
    } finally {
      if (timer !== undefined) clearTimeout(timer);
    }
  }

  function liveApi(runId: string, startedAt: string, pushed: StabilityRunStatus[]): AutoOcRunApi {
    // The status channel returns null once a run is finalised, so the last
    // non-null status (usually the pushed terminal event) is the only proof.
    const lastSoak = new Map<string, AutoOcSoakStatus & { state: 'running' | 'completed' | 'aborted' }>();
    return {
      journal: async (entry: AutoOcJournalEntry) => {
        await writeJournal(runId, startedAt, entry);
      },
      clearJournal: async () => { await api.autoOcJournalClear(); },
      applyControl: async (stage, value) => {
        const key = CONTROL_KEY[stage];
        const raw = units[stage].toRaw(value);
        const response = await applyWithDeadline({ [key]: raw } as Settings);
        const control = response?.result?.perControl?.[key];
        if (response?.result?.ok !== true || control?.ok !== true || control?.readBackEqual !== true) {
          throw new Error('The driver did not verify ' + STAGE_LABEL[stage].toLowerCase() + ' '
            + formatStep(stage, value) + ': ' + JSON.stringify(control ?? response?.result ?? response));
        }
      },
      startSoak: async (seconds: number, options?: { probeInterval?: number }) => {
        const run = await api.stabilityRunStart({
          deviceKey, cadenceMs: 600, durationSec: seconds,
          ...(options?.probeInterval === undefined ? {} : { probeInterval: options.probeInterval }),
        });
        return run.runId;
      },
      pollSoak: async (runId) => {
        const cached = lastSoak.get(runId) ?? null;
        // Once terminal, never downgrade: a later null/running poll cannot take
        // the proof away.
        if (cached && cached.state !== 'running') return cached;
        const polled = await api.stabilityRunStatus(runId).catch(() => null);
        // An id the host no longer tracks answers `state: 'unknown'`, never
        // null. Treat it as "no data" (the cached/pushed proof still wins)
        // instead of mapping it to 'running' and stalling the step forever.
        const livePoll = polled && polled.state !== 'unknown' ? polled : null;
        const terminalPush = pushed
          .filter((entry) => entry.runId === runId && (entry.state === 'completed' || entry.state === 'aborted'))
          .pop() ?? null;
        const latest = terminalPush ?? livePoll ?? cached;
        if (!latest) return null;
        const state: 'running' | 'completed' | 'aborted' = latest.state === 'aborted'
          ? 'aborted'
          : latest.state === 'completed' ? 'completed' : 'running';
        const status = {
          state,
          outcome: latest.outcome,
          sampleCount: latest.sampleCount,
          thresholdBreaches: latest.thresholdBreaches,
          abortReason: latest.abortReason,
          metrics: latest.metrics,
          whea: latest.whea,
          sysman: latest.sysman ?? null,
          driverFaultCount: latest.driverFaultCount ?? 0,
          tdrCount: latest.tdrCount ?? 0,
          artifactErrorCount: latest.artifactErrorCount ?? 0,
          artifactChecks: latest.artifactChecks ?? 0,
          renderFaults: latest.renderFaults ?? null,
          abortDetails: latest.abortDetails ?? null,
        };
        lastSoak.set(runId, status);
        return status;
      },
      cancelSoak: async (runId) => { await api.stabilityRunCancel(runId); },
      readVram: async () => {
        if (!device) return null;
        const live = await api.getCurrentSettings(device.id).catch(() => null);
        return typeof live?.vramFreqOffsetGts === 'number' && Number.isFinite(live.vramFreqOffsetGts)
          ? units.vram.toDisplay(live.vramFreqOffsetGts)
          : null;
      },
      saveProfile: async (profile) => {
        const settings: Settings = { gpuFreqOffsetMhz: profile.gpuFreqOffsetMhz, fanMode: 'auto' };
        if (profile.powerLimitW !== undefined) settings.powerLimitW = units.pl.toRaw(profile.powerLimitW);
        if (profile.gpuVoltOffsetV !== undefined) settings.gpuVoltOffsetV = units.voltage.toRaw(profile.gpuVoltOffsetV);
        if (profile.vramFreqOffsetGts !== undefined) {
          settings.vramFreqOffsetGts = units.vram.toRaw(profile.vramFreqOffsetGts);
        }
        const mhz = profile.gpuFreqOffsetMhz;
        const id = await profileIdFor(
          'Auto OC',
          'auto-oc-' + safeProfileKey(),
          (candidate) => candidate.name === 'Auto Tuning' && !candidate.id.endsWith('-vf'),
        );
        // The profile is bound to the adapter it was measured on and keeps a
        // stable name/id, so a re-run updates the same row.
        const envelope = await api.profilesSave({
          id,
          name: 'Auto OC',
          settings,
          ocOnBoot: false,
          ...(deviceKey ? { deviceKey } : {}),
          ...(deviceName ? { deviceName } : {}),
        });
        lastProfile = profile;
        const saved = (envelope.profiles ?? []).find((candidate) => candidate.id === id) ?? null;
        if (!saved || !device) return { saved: true, activated: false, status: 'missing' };
        const activation = await api.profilesActivateSnapshot(saved, device.id, deviceKey);
        return {
          saved: true,
          activated: activation.status === 'success' && activation.committed === true,
          status: activation.status,
          message: activation.message,
        };
      },
      restoreBaseline: applyBaselineRestore,
      verifyBaseline: verifyBaselineMatches,
      restoreMode: async () => {
        // Restore the mode observed before THIS run's promotion. A GPU can
        // hold applied raw tuning with no active profile; forcing stock here
        // would silently demote it.
        const mode = runStartMode ?? previousMode ?? 'stock';
        if (device) await api.ocModeSet(mode, device.id, deviceKey);
        return mode;
      },
      preserveCurve: async () => {
        // Best effort only. The core offset and the VF curve share ONE driver
        // tuning surface, so a non-zero core offset re-solves the curve: this
        // re-applies the captured points, but the driver may immediately
        // re-solve them again for the applied offset. The run therefore only
        // promises that no reset-to-default is ever sent, not a byte-identical
        // curve on a shared surface.
        if (baseline.vfCurve && baseline.vfCurve.length >= 2) await restoreCapturedCurve(baseline.vfCurve);
      },
      curveRefusal: async () => {
        // Read fresh: a VF profile can be applied after this modal opened, and
        // the live curve is the only truth for what the core sweep would meet.
        if (!device) return null;
        const freshState = await api.getCurrentSettings(device.id).catch(() => null);
        return coreOffsetCurveRefusal(freshState?.vfCurveDefault ?? null, freshState?.vfCurve ?? null)?.message ?? null;
      },
      stabilityActive: async () => {
        // A FOREIGN run that is still running would collide with the sweep.
        // A terminal-but-active slot is joined by cancelSoak after every soak.
        const current = await api.stabilityRunStatus().catch(() => null);
        return current?.state === 'running';
      },
      setMode: async (mode) => {
        if (!device) throw new Error('No GPU is selected.');
        const result = await api.ocModeSet(mode, device.id, deviceKey);
        return result.ocMode;
      },
      now: () => Date.now(),
    };
  }

  function cloneVf(curve: readonly VfCurvePoint[]): VfCurvePoint[] {
    return curve.map((point) => ({ voltageV: point.voltageV, freqMhz: point.freqMhz }));
  }

  function vfPlTargets(): {
    current: number | null;
    max: number | null;
    fallback: number | null;
    source: 'caps' | 'device-limits' | null;
  } {
    const pl = stagePlan('pl');
    const current = pl && typeof pl.current === 'number' && Number.isFinite(pl.current) ? pl.current : null;
    const capsMax = pl
      ? pl.skipReason === null && pl.steps.length > 0
        ? pl.steps[pl.steps.length - 1]
        : pl.skipReason === 'at-ceiling' && typeof pl.current === 'number' && Number.isFinite(pl.current)
          ? pl.current
          : null
      : null;
    const deviceMax = deviceLimitsOf({
      pciDeviceId: caps?.pciDeviceId ?? null,
      aibVendor: caps?.aibVendor ?? null,
      aibModel: caps?.aibModel ?? null,
    }, { advanced: true })?.powerLimitW?.max;
    const deviceTarget = typeof deviceMax === 'number' && Number.isFinite(deviceMax) ? deviceMax : null;
    // The honest ceiling is the DRIVER-accepted maximum. The documented
    // device-limits row (A770 375 W) must never plan above what the driver
    // clamps at apply time (this card: 247.4 W), so the target is the lower
    // of the two; requested/effective only diverge on a real apply clamp.
    const requested = autoOcPowerLimitTarget(deviceTarget, capsMax);
    return {
      current,
      max: requested,
      fallback: requested !== null && capsMax !== null && capsMax < requested - 1e-9 ? capsMax : null,
      source: requested !== null && deviceTarget !== null && Math.abs(requested - deviceTarget) < 1e-9
        ? 'device-limits'
        : requested !== null ? 'caps' : null,
    };
  }

  function buildVfCapture(simulate = false): VfScanCapture | null {
    if (!caps || !currentState || !plan) return null;
    const range = caps.vfCurveRange;
    const stock = currentState.vfCurveDefault;
    const live = currentState.vfCurve;
    if (!vfRangeOk(range) || !isValidNativeVfCurve(stock, range) || !isValidNativeVfCurve(live, range)) return null;
    const pl = vfPlTargets();
    return {
      live: cloneVf(live),
      stock: cloneVf(stock),
      range,
      powerLimitW: pl.current,
      powerLimitMaxW: pl.max,
      powerLimitFallbackW: pl.fallback,
      fanControl: simulate ? false : caps.fan?.canControl === true,
      fanMode: simulate ? 'auto' : currentState.fanMode,
      mode: previousMode ?? 'stock',
      targetMode: 'overclock',
      vram: {
        supported: autoOcStageSupported(caps, 'vram'),
        current: typeof currentState?.vramFreqOffsetGts === 'number'
          ? units.vram.toDisplay(currentState.vramFreqOffsetGts)
          : null,
        range: autoOcStageRange('vram', caps, deviceName),
      },
      baseline: { ...baseline },
      deviceKey,
      deviceName,
    };
  }

  function buildUndervoltCapture(): VfUndervoltCapture | null {
    if (!caps || !currentState || !plan) return null;
    const range = caps.vfCurveRange;
    const stock = currentState.vfCurveDefault;
    const live = currentState.vfCurve;
    if (!vfRangeOk(range) || !isValidNativeVfCurve(stock, range) || !isValidNativeVfCurve(live, range)) return null;
    return {
      stock: cloneVf(stock),
      live: cloneVf(live),
      range: { freqMinMhz: Number(range.freqMinMhz), freqMaxMhz: Number(range.freqMaxMhz) },
      baseline: { ...baseline },
      deviceKey,
      mode: previousMode ?? 'stock',
      powerLimitW: typeof currentState.powerLimitW === 'number' && Number.isFinite(currentState.powerLimitW)
        ? units.pl.toDisplay(currentState.powerLimitW)
        : null,
      vramMhz: typeof currentState.vramFreqOffsetGts === 'number' && Number.isFinite(currentState.vramFreqOffsetGts)
        ? units.vram.toDisplay(currentState.vramFreqOffsetGts)
        : null,
      vram: {
        supported: autoOcStageSupported(caps, 'vram'),
        current: typeof currentState?.vramFreqOffsetGts === 'number'
          ? units.vram.toDisplay(currentState.vramFreqOffsetGts)
          : null,
        range: autoOcStageRange('vram', caps, deviceName),
      },
    };
  }

  function safeProfileKey(): string {
    const raw = deviceKey.trim().length > 0 ? deviceKey.trim() : 'gpu';
    return raw.replace(/[^A-Za-z0-9._-]+/g, '-').replace(/^-+|-+$/g, '').slice(0, 96) || 'gpu';
  }

  /** Reuse an existing profile with the same name (or a legacy id) so a
   *  re-run updates it instead of creating a duplicate. */
  async function profileIdFor(
    name: string,
    fallback: string,
    legacy: (profile: { id: string; name: string; deviceKey?: string | null }) => boolean,
  ): Promise<string> {
    const envelope = await api.profilesList().catch(() => null);
    const list = envelope?.profiles ?? [];
    const owned = list.filter((profile) => !deviceKey || !profile.deviceKey || profile.deviceKey === deviceKey);
    const sameName = owned.find((profile) => profile.name === name);
    if (sameName) return sameName.id;
    const old = owned.find(legacy);
    return old?.id ?? fallback;
  }

  function vfApplyResponse(response: ApplyResponse): VfApplyResponse {
    const per = response?.result?.perControl?.vfCurve;
    return {
      ok: response?.result?.ok === true && per?.ok === true,
      code: per?.errorCode ?? null,
      silentNoop: per?.silentNoop === true,
      readBackEqual: per?.readBackEqual === true,
      normalized: per?.normalized === true,
      readBackCurve: Array.isArray(per?.readBackCurve) ? per.readBackCurve : null,
      message: typeof per?.message === 'string' && per.message.length > 0 ? per.message : null,
    };
  }

  function vfSampleFromStatus(
    latest: StabilityRunStatus,
    telemetry: TelemetrySample | null,
  ): VfSessionSample {
    const clock = Math.max(
      Number.isFinite(latest.metrics?.gpuClockMhz) ? latest.metrics?.gpuClockMhz as number : Number.NEGATIVE_INFINITY,
      Number.isFinite(telemetry?.gpuClockMhz) ? telemetry?.gpuClockMhz as number : Number.NEGATIVE_INFINITY,
    );
    const temperature = Number.isFinite(latest.metrics?.currentTempC)
      ? latest.metrics?.currentTempC as number
      : (typeof telemetry?.tempC === 'number' ? telemetry.tempC : null);
    return {
      state: latest.state === 'aborted' ? 'aborted' : latest.state === 'completed' ? 'completed' : 'running',
      outcome: latest.outcome,
      sampleCount: latest.sampleCount,
      artifactChecks: latest.artifactChecks,
      tdrCount: latest.tdrCount ?? 0,
      artifactErrorCount: latest.artifactErrorCount ?? 0,
      wheaErrorCount: latest.whea?.errorCount ?? null,
      wheaBaselineErrorCount: latest.whea?.baselineErrorCount ?? null,
      sysman: latest.sysman ?? null,
      driverFaultCount: latest.driverFaultCount ?? 0,
      thresholdBreaches: latest.thresholdBreaches ?? 0,
      tempC: temperature,
      gpuClockMhz: Number.isFinite(clock) ? clock : null,
      vramClockMhz: Number.isFinite(latest.metrics?.vramClockMhz)
        ? latest.metrics?.vramClockMhz as number
        : (typeof telemetry?.memClockMhz === 'number' ? telemetry.memClockMhz : null),
    };
  }

  async function pollVfSession(
    runId: string,
    pushed: StabilityRunStatus[],
    terminals: Map<string, VfSessionSample>,
  ): Promise<VfSessionSample | null> {
    // The pushed terminal event is the strongest proof and arrives even when
    // the polling channel has already finalized to null.
    const pushedTerminal = pushed
      .filter((entry) => entry.runId === runId && (entry.state === 'completed' || entry.state === 'aborted'))
      .pop();
    if (pushedTerminal) {
      const sample = vfSampleFromStatus(pushedTerminal, null);
      terminals.set(runId, sample);
      return sample;
    }
    const cached = terminals.get(runId);
    if (cached) return cached;
    let latest: StabilityRunStatus | null = null;
    try { latest = await api.stabilityRunStatus(runId); } catch { latest = null; }
    // `state: 'unknown'` is the host saying "no such run", not a live sample.
    if (!latest || latest.state === 'unknown') return null;
    const telemetry = device ? await api.telemetryLatest(device.id).catch(() => null) : null;
    const sample = vfSampleFromStatus(latest, telemetry);
    if (sample.state !== 'running') terminals.set(runId, sample);
    return sample;
  }

  function liveVfApi(runId: string, startedAt: string, pushed: StabilityRunStatus[]): VfScanRunApi {
    const terminals = new Map<string, VfSessionSample>();
    return {
      capture: async () => {
        const captured = buildVfCapture();
        if (!captured) throw new Error('The VF capture is not valid for this GPU.');
        return captured;
      },
      journal: async (entry: VfScanJournalEntry) => { await writeJournal(runId, startedAt, entry); },
      clearJournal: async () => { await api.autoOcJournalClear(); },
      applyPowerLimit: async (watts) => {
        const response = await applyPatch({ powerLimitW: units.pl.toRaw(watts) });
        const control = response?.result?.perControl?.powerLimitW;
        if (response?.result?.ok !== true || control?.ok !== true || control?.readBackEqual !== true) {
          throw new Error('The driver did not verify power limit ' + watts + ' W.');
        }
      },
      readPowerLimit: async () => {
        if (!device) return null;
        const live = await api.getCurrentSettings(device.id);
        return typeof live?.powerLimitW === 'number' && Number.isFinite(live.powerLimitW)
          ? units.pl.toDisplay(live.powerLimitW)
          : null;
      },
      applyCurve: async (curve, previous) => {
        // Auto Tuning owns this curve: accept the driver's own re-solve within
        // the ±50 MHz top allowance instead of the strict manual-profile rule.
        const response = await applyPatch({
          vfCurve: curve, vfCurveBaseline: previous, vfCurveSearchAdmission: true,
        });
        return vfApplyResponse(response);
      },
      applyVram: async (mhz) => {
        const raw = units.vram.toRaw(mhz);
        const response = await applyPatch({ vramFreqOffsetGts: raw });
        const control = response?.result?.perControl?.vramFreqOffsetGts;
        if (response?.result?.ok !== true || control?.ok !== true || control?.readBackEqual !== true) {
          throw new Error('The driver did not verify VRAM ' + mhz + ' MHz.');
        }
        const live = await api.getCurrentSettings(device!.id).catch(() => null);
        return typeof live?.vramFreqOffsetGts === 'number' && Number.isFinite(live.vramFreqOffsetGts)
          ? units.vram.toDisplay(live.vramFreqOffsetGts)
          : mhz;
      },
      readVram: async () => {
        if (!device) return null;
        const live = await api.getCurrentSettings(device.id).catch(() => null);
        return typeof live?.vramFreqOffsetGts === 'number' && Number.isFinite(live.vramFreqOffsetGts)
          ? units.vram.toDisplay(live.vramFreqOffsetGts)
          : null;
      },
      restoreCurve: async (curve) => {
        // The read-back is the truth: a rejected/no-op setter (or one that
        // throws) that already reads back the stock curve is restored. Only a
        // missing/mismatched read-back is a restore failure.
        let applied: VfApplyResponse | null = null;
        let setterDetail: string | null = null;
        try {
          applied = vfApplyResponse(await applyPatch(vfRestoreResetSettings(curve)));
        } catch (error) {
          setterDetail = error instanceof Error ? error.message : String(error);
        }
        if (!device) throw new Error('No GPU is selected.');
        let live: DeviceState | null = null;
        let readDetail: string | null = null;
        try {
          live = await api.getCurrentSettings(device.id);
        } catch (error) {
          readDetail = error instanceof Error ? error.message : String(error);
        }
        if (live?.vfCurve && vfRestoreMatches(live.vfCurve, curve)) return;
        const detail = [
          applied?.code ? 'setter: ' + applied.code : null,
          setterDetail,
          readDetail ? 'read-back: ' + readDetail : null,
        ].filter((line): line is string => !!line).join('; ');
        throw new Error('The absolute VF restore did not read back the stock curve'
          + (detail ? ' (' + detail + ')' : '') + '.');
      },
      restoreBaseline: applyBaselineRestore,
      verifyBaseline: verifyBaselineMatches,
      restoreMode: async () => {
        if (device) await api.ocModeSet('stock', device.id, deviceKey);
      },
      setMode: async (mode) => {
        if (!device) throw new Error('No GPU is selected.');
        const result = await api.ocModeSet(mode, device.id, deviceKey);
        return result.ocMode;
      },
      saveProfile: async (settings) => {
        // The persisted core path stores the RAW power-limit unit; the
        // status/UI keep the display profile.
        const payload = vfProfileSaveSettings(
          settings,
          (watts) => units.pl.toRaw(watts),
          (mhz) => units.vram.toRaw(mhz),
        );
        const id = await profileIdFor(
          'Auto OC VFCurve',
          'auto-oc-vfcurve-' + safeProfileKey(),
          (candidate) => candidate.id.endsWith('-vf'),
        );
        const envelope = await api.profilesSave({
          id,
          name: 'Auto OC VFCurve',
          settings: payload,
          ocOnBoot: false,
          ...(deviceKey ? { deviceKey } : {}),
          ...(deviceName ? { deviceName } : {}),
        });
        vfLastProfile = settings;
        const saved = (envelope.profiles ?? []).find((candidate) => candidate.id === id) ?? null;
        if (!saved || !device) return { saved: true, activated: false, status: 'missing' };
        const activation = await api.profilesActivateSnapshot(saved, device.id, deviceKey);
        return {
          saved: true,
          activated: activation.status === 'success' && activation.committed === true,
          status: activation.status,
          message: activation.message,
        };
      },
      startStability: async (seconds) => {
        const run = await api.stabilityRunStart({ deviceKey, cadenceMs: 600, durationSec: seconds });
        return run.runId;
      },
      pollStability: async (runId) => pollVfSession(runId, pushed, terminals),
      cancelStability: async (runId) => { await api.stabilityRunCancel(runId); },
      readCurve: async () => {
        if (!device) return null;
        const live = await api.getCurrentSettings(device.id);
        return live?.vfCurve ? cloneVf(live.vfCurve) : null;
      },
      now: () => Date.now(),
    };
  }

  function previewVfApi(): VfScanRunApi {
    const captured = buildVfCapture(true);
    if (!captured) throw new Error('The VF preview has no valid curve.');
    let live = cloneVf(captured.live);
    let clock = 0;
    let maxClock = Math.max(...live.map((point) => point.freqMhz));
    let liveVram = captured.vram?.current ?? null;
    let runs = 0;
    let plPolls = 0;
    const updateClock = (): void => {
      maxClock = Math.max(...live.map((point) => point.freqMhz));
    };
    return {
      capture: async () => ({ ...captured, live: cloneVf(live), stock: cloneVf(captured.stock) }),
      journal: async () => {},
      clearJournal: async () => {},
      applyPowerLimit: async () => {},
      readPowerLimit: async () => captured.powerLimitMaxW ?? captured.powerLimitW,
      applyCurve: async (curve) => {
        live = cloneVf(curve);
        updateClock();
        return { ok: true, readBackEqual: true, readBackCurve: cloneVf(curve) };
      },
      applyVram: async (mhz) => { liveVram = mhz; return mhz; },
      readVram: async () => liveVram,
      restoreCurve: async (curve) => { live = cloneVf(curve); updateClock(); },
      restoreBaseline: async () => {},
      verifyBaseline: async () => true,
      restoreMode: async () => {},
      setMode: async (mode) => mode,
      saveProfile: async (settings) => {
        vfLastProfile = settings;
        return { saved: true, activated: true, status: 'preview' };
      },
      startStability: async (seconds) => {
        runs += 1;
        return seconds === VF_SCAN_PL_SOAK_SEC ? 'vf-preview-pl' : 'vf-preview-scan-' + runs;
      },
      pollStability: async (runId) => {
        if (runId === 'vf-preview-pl') {
          plPolls += 1;
          if (plPolls < 2) {
            return {
              state: 'running', outcome: null, sampleCount: plPolls, artifactChecks: 0,
              tdrCount: 0, artifactErrorCount: 0, wheaErrorCount: 0, thresholdBreaches: 0,
              tempC: 60, gpuClockMhz: maxClock,
            };
          }
          return {
            state: 'completed', outcome: 'passed', sampleCount: 12, artifactChecks: 20,
            tdrCount: 0, artifactErrorCount: 0, wheaErrorCount: 0, thresholdBreaches: 0,
            tempC: 62, gpuClockMhz: maxClock,
          };
        }
        return {
          state: 'running', outcome: null, sampleCount: 1,
          artifactChecks: Math.floor(clock / 1000) + 1,
          tdrCount: 0, artifactErrorCount: 0, wheaErrorCount: 0, thresholdBreaches: 0,
          tempC: 58 + ((clock / 1000) % 5), gpuClockMhz: maxClock, vramClockMhz: liveVram,
        };
      },
      cancelStability: async () => {},
      readCurve: async () => cloneVf(live),
      now: () => { clock += 1000; return clock; },
    };
  }

  function baselineMatches(live: DeviceState | null, captured: AutoOcBaseline): boolean {
    if (!live) return false;
    const tolerance = (key: 'powerLimitW' | 'gpuVoltOffsetV' | 'gpuFreqOffsetMhz' | 'vramFreqOffsetGts'): number => {
      const step = Number(caps?.ranges?.[key]?.step ?? 0);
      const fallback = key === 'gpuFreqOffsetMhz' || key === 'vramFreqOffsetGts' ? 0 : key === 'powerLimitW' ? 1 : 0.001;
      return Math.max(Math.abs(step > 0 && Number.isFinite(step) ? step : fallback) / 2, 1e-6);
    };
    const same = (value: number | null, target: number | null | undefined,
      key: 'powerLimitW' | 'gpuVoltOffsetV' | 'gpuFreqOffsetMhz' | 'vramFreqOffsetGts'): boolean => {
      if (target === null || target === undefined) return true;
      if (value === null || !Number.isFinite(value)) return false;
      return Math.abs(value - target) <= tolerance(key);
    };
    return same(live.powerLimitW, captured.powerLimitW, 'powerLimitW')
      && same(live.gpuVoltOffsetV, captured.gpuVoltOffsetV, 'gpuVoltOffsetV')
      && same(live.gpuFreqOffsetMhz, captured.gpuFreqOffsetMhz, 'gpuFreqOffsetMhz')
      && same(live.vramFreqOffsetGts, captured.vramFreqOffsetGts, 'vramFreqOffsetGts');
  }

  async function run(): Promise<void> {
    if (running || !plan || !facts || !device) return;
    if (!preview && (!gate?.enabled || refusal || !expectedTarget)) return;
    running = true;
    cancelled = false;
    status = null;
    lastProfile = null;
    lastMessage = preview ? 'Preview: simulating the staged sweep (no GPU writes).' : 'Starting the staged sweep…';
    paint();
    let runPlan = plan;
    let unsubscribe: (() => void) | null = null;
    const pushed: StabilityRunStatus[] = [];
    try {
      if (!preview) {
        // Everything before the runner starts is a "pre-run" step: the journal
        // does not exist yet, so a failure here must undo the OC-mode promotion
        // instead of leaving the GPU in advanced mode.
        // Read the LIVE mode and the LIVE curve before ANY write. The curve can
        // become custom after this modal opened (a VF apply elsewhere); the
        // decision owns the promotion so a refusal cannot leave advanced mode
        // behind or reach the runner's restore path.
        const [liveModeResult, freshState] = await Promise.all([
          api.ocModeGet(device.id).catch(() => null),
          api.getCurrentSettings(device.id).catch(() => null),
        ]);
        const start = coreRunStart({
          preview,
          preflight: refusal,
          stockCurve: freshState?.vfCurveDefault,
          liveCurve: freshState?.vfCurve,
          liveMode: liveModeResult?.ocMode === 'advanced'
            ? 'advanced'
            : liveModeResult?.ocMode === 'stock' ? 'stock' : null,
          previousMode,
        });
        runStartMode = start.mode;
        if (start.refusal) {
          // Report the refusal only: no waiver, no mode write, no journal.
          refusal = start.refusal;
          lastMessage = start.refusal.message;
          paint();
          return;
        }
        const promotes = start.promoteTo !== null;
        try {
          const waiver = await api.waiverAccept(device.id, expectedTarget ?? undefined);
          if (waiver?.accepted !== true) throw new Error('The OC waiver was not accepted.');
          if (start.promoteTo) await api.ocModeSet(start.promoteTo, device.id, deviceKey);
          const freshCaps = await api.getCapabilities(device.id);
          const freshState = await api.getCurrentSettings(device.id);
          caps = freshCaps;
          units = {
            pl: autoOcStageUnits('pl', freshCaps, deviceName),
            voltage: autoOcStageUnits('voltage', freshCaps, deviceName),
            core: IDENTITY_UNITS,
            vram: autoOcStageUnits('vram', freshCaps, deviceName),
          };
          runPlan = buildPlanFrom(freshCaps, freshState, deviceName);
          baseline = {
            gpuFreqOffsetMhz: typeof freshState?.gpuFreqOffsetMhz === 'number' ? freshState.gpuFreqOffsetMhz : baseline.gpuFreqOffsetMhz,
            gpuVoltOffsetV: typeof freshState?.gpuVoltOffsetV === 'number' ? freshState.gpuVoltOffsetV : baseline.gpuVoltOffsetV,
            powerLimitW: typeof freshState?.powerLimitW === 'number' ? freshState.powerLimitW : baseline.powerLimitW,
            vramFreqOffsetGts: typeof freshState?.vramFreqOffsetGts === 'number'
              ? freshState.vramFreqOffsetGts : baseline.vramFreqOffsetGts,
            // A core sweep never writes a curve, so the applied curve is part
            // of the tuple this run must return unchanged.
            vfCurve: Array.isArray(freshState?.vfCurve) && freshState.vfCurve.length >= 2
              ? freshState.vfCurve.map((point) => ({ voltageV: point.voltageV, freqMhz: point.freqMhz }))
              : null,
          };
          // The journal's "stock" fields are the same pre-sweep snapshot.
          stockPower = typeof freshState?.powerLimitW === 'number' ? freshState.powerLimitW : stockPower;
          stockTemp = typeof freshState?.tempLimitC === 'number' ? freshState.tempLimitC : stockTemp;
          stockFan = freshState?.fanMode ?? stockFan;
          unsubscribe = api.onStabilityStatus((entry) => pushed.push(entry));
        } catch (caught) {
          unsubscribe?.();
          unsubscribe = null;
          if (promotes) {
            try { await api.ocModeSet(runStartMode ?? 'stock', device.id, deviceKey); } catch { /* best effort */ }
          }
          throw caught;
        }
      }
      const runId = 'auto-oc-' + Date.now().toString(36);
      const startedAt = new Date().toISOString();
      const runner = preview ? previewApi() : liveApi(runId, startedAt, pushed);
      progressPlan = runPlan;
      progressPhase = 'running';
      progressHadProfile = false;
      const final = await runAutoOc(runPlan, baseline, runner, {
        isCancelled: () => cancelled,
        onStatus: (next) => {
          status = next;
          lastMessage = next.message;
          // Repaint only when the structure changes (run start/stop, result
          // block). Everything else is an in-place dial/table update so the
          // 480 ms ease is actually visible.
          const hasProfile = next.profile !== null && next.profile !== undefined;
          if (next.phase !== progressPhase || hasProfile !== progressHadProfile) {
            progressPhase = next.phase;
            progressHadProfile = hasProfile;
            paint();
            return;
          }
          syncProgress(next);
          renderStepRows(next.steps);
        },
        sleep: (ms) => new Promise((resolve) => setTimeout(resolve, ms)),
        pollMs: preview ? 40 : 2000,
      });
      status = final;
      lastMessage = final.message;
      if (preview) toast('info', 'Preview finished', 'No GPU writes were made.');
      else if (final.applied) {
        toast('success', 'Auto Tuning applied', 'Verified settings active; profile saved.');
        if (device) {
          try {
            const [freshState, freshCaps, modeResult] = await Promise.all([
              api.getCurrentSettings(device.id),
              api.getCapabilities(device.id),
              api.ocModeGet(device.id),
            ]);
            ctx.store.set({
              state: freshState,
              caps: freshCaps,
              ocMode: modeResult?.ocMode === 'advanced' ? 'advanced' : 'stock',
              lastApply: { ok: true, at: Date.now(), detail: final.message },
            });
          } catch { /* the refresh below will catch up */ }
        }
      }
      // The restore verdict wins over the phase: a completed sweep whose
      // restore could not be verified must never claim "restored".
      else if (!final.restored) toast('error', 'Auto Tuning restore failed', final.message);
      else if (final.phase === 'completed') toast('info', 'Auto Tuning complete', 'No tuned settings were kept; the pre-sweep settings were restored.');
      else if (final.phase === 'cancelled') toast('info', 'Auto Tuning cancelled', 'The pre-sweep settings were restored.');
      else toast('error', 'Auto Tuning stopped', final.message);
    } catch (caught) {
      lastMessage = caught instanceof Error ? caught.message : String(caught);
      toast('error', 'Auto Tuning could not run', lastMessage);
    } finally {
      unsubscribe?.();
      running = false;
      void refresh();
    }
  }

  async function runVf(): Promise<void> {
    if (running || !device || !facts || !caps || !currentState) return;
    if (!preview && !VF_LIVE_SCAN_ENABLED) {
      // A future build can deliberately close the VF gate; this live-enabled
      // build keeps the native-gated path executable.
      lastMessage = VF_LIVE_DISABLED_REASON;
      paint();
      return;
    }
    if (!preview && (vfRefusal || gate?.enabled !== true || gate.elevated !== true || expectedTarget === null)) return;
    if (preview && vfPoints.length === 0) return;
    running = true;
    cancelled = false;
    vfStatus = null;
    vfLastProfile = null;
    lastMessage = preview ? 'Preview: simulating the VF scan (no GPU writes).' : 'Starting the VF scan…';
    paint();
    let unsubscribe: (() => void) | null = null;
    const pushed: StabilityRunStatus[] = [];
    try {
      if (!preview) {
        // Live pre-run: waiver, advanced-mode promotion and a fresh capture.
        // A failure before the journal exists rolls the mode back.
        const promotes = previousMode !== 'advanced';
        try {
          const waiver = await api.waiverAccept(device.id, expectedTarget ?? undefined);
          if (waiver?.accepted !== true) throw new Error('The OC waiver was not accepted.');
          await api.ocModeSet('advanced', device.id, deviceKey);
          const freshCaps = await api.getCapabilities(device.id);
          const freshState = await api.getCurrentSettings(device.id);
          caps = freshCaps;
          currentState = freshState;
          units = {
            pl: autoOcStageUnits('pl', freshCaps, deviceName),
            voltage: autoOcStageUnits('voltage', freshCaps, deviceName),
            core: IDENTITY_UNITS,
            vram: autoOcStageUnits('vram', freshCaps, deviceName),
          };
          plan = buildPlanFrom(freshCaps, freshState, deviceName);
          vfPoints = vfRangeOk(freshCaps.vfCurveRange)
            && isValidNativeVfCurve(freshState.vfCurveDefault, freshCaps.vfCurveRange)
            ? selectVfScanPoints(freshState.vfCurveDefault, freshCaps.vfCurveRange)
            : [];
          baseline = {
            gpuFreqOffsetMhz: typeof freshState?.gpuFreqOffsetMhz === 'number' ? freshState.gpuFreqOffsetMhz : baseline.gpuFreqOffsetMhz,
            gpuVoltOffsetV: typeof freshState?.gpuVoltOffsetV === 'number' ? freshState.gpuVoltOffsetV : baseline.gpuVoltOffsetV,
            powerLimitW: typeof freshState?.powerLimitW === 'number' ? freshState.powerLimitW : baseline.powerLimitW,
            vramFreqOffsetGts: typeof freshState?.vramFreqOffsetGts === 'number'
              ? freshState.vramFreqOffsetGts : baseline.vramFreqOffsetGts,
          };
          stockPower = typeof freshState?.powerLimitW === 'number' ? freshState.powerLimitW : stockPower;
          stockTemp = typeof freshState?.tempLimitC === 'number' ? freshState.tempLimitC : stockTemp;
          stockFan = freshState?.fanMode ?? stockFan;
          unsubscribe = api.onStabilityStatus((entry) => pushed.push(entry));
        } catch (caught) {
          unsubscribe?.();
          unsubscribe = null;
          if (promotes) {
            try { await api.ocModeSet(previousMode ?? 'stock', device.id, deviceKey); } catch { /* best effort */ }
          }
          throw caught;
        }
      }
      const runId = 'auto-oc-vf-' + Date.now().toString(36);
      const startedAt = new Date().toISOString();
      const runner = preview ? previewVfApi() : liveVfApi(runId, startedAt, pushed);
      const final = await runVfScan(runner, {
        isCancelled: () => cancelled,
        onStatus: (next) => { vfStatus = next; lastMessage = next.message; paint(); },
        sleep: preview ? async () => {} : (ms) => new Promise((resolve) => setTimeout(resolve, ms)),
        pollMs: preview ? 1 : 1000,
      });
      vfStatus = final;
      lastMessage = final.message;
      if (preview) toast('info', 'Preview finished', 'No GPU writes were made.');
      else if (final.applied) {
        toast('success', 'Auto Tuning applied', 'Verified curve active; profile saved.');
        if (device) {
          try {
            const [freshState, freshCaps, modeResult] = await Promise.all([
              api.getCurrentSettings(device.id),
              api.getCapabilities(device.id),
              api.ocModeGet(device.id),
            ]);
            ctx.store.set({
              state: freshState,
              caps: freshCaps,
              ocMode: modeResult?.ocMode === 'advanced' ? 'advanced' : 'stock',
              lastApply: { ok: true, at: Date.now(), detail: final.message },
            });
          } catch { /* the refresh below will catch up */ }
        }
      }
      else if (!final.restored) toast('error', 'VF Auto Tuning restore failed', final.message);
      else if (final.phase === 'completed') {
        toast('info', 'VF Auto Tuning complete', final.message);
      } else if (final.phase === 'cancelled') toast('info', 'VF Auto Tuning cancelled', 'The pre-sweep settings were restored.');
      else toast('error', 'VF Auto Tuning stopped', final.message);
    } catch (caught) {
      lastMessage = caught instanceof Error ? caught.message : String(caught);
      toast('error', preview ? 'VF preview could not run' : 'VF Auto Tuning could not run', lastMessage);
    } finally {
      unsubscribe?.();
      running = false;
      void refresh();
    }
  }

  function modeControl(): HTMLElement {
    const group = el('div', {
      class: 'auto-oc-mode',
      role: 'group',
      'aria-label': 'Auto Tuning scope',
    });
    for (const [mode, label] of [['core', 'Core offset'], ['vf', 'VF curve']] as const) {
      group.append(el('button', {
        type: 'button',
        class: 'auto-oc-mode-button',
        text: label,
        'aria-pressed': scanMode === mode ? 'true' : 'false',
        dataset: { mode },
        disabled: running,
        onClick: () => {
          if (running || scanMode === mode) return;
          scanMode = mode;
          paint();
        },
      }));
    }
    return group;
  }

  function vfTargetModeControl(): HTMLElement {
    const group = el('div', { class: 'auto-oc-mode', role: 'group', 'aria-label': 'VF target mode' });
    for (const [mode, label] of [['overclock', 'Overclock'], ['undervolt', 'Undervolt']] as const) {
      group.append(el('button', {
        type: 'button',
        class: 'auto-oc-mode-button',
        text: label,
        'aria-pressed': vfTargetMode === mode ? 'true' : 'false',
        dataset: { targetMode: mode },
        disabled: running,
        title: '',
        onClick: () => {
          if (running || vfTargetMode === mode) return;
          undervoltStatus = null;
          vfTargetMode = mode;
          paint();
        },
      }));
    }
    return group;
  }

  function vfRowLabel(row: VfScanRow): string {
    if (row.kind === 'pl') return 'Power limit';
    if (row.kind === 'baseline') return 'Stock baseline';
    if (row.kind === 'voltage') return 'Curve voltage';
    if (row.kind === 'validate') return row.label ?? 'Validation';
    if (row.kind === 'vram') {
      return 'VRAM ' + Math.round(row.target ?? 0) + ' MHz';
    }
    return 'Point #' + ((row.pointIndex ?? 0) + 1) + ' · ' + Math.round((row.voltageV ?? 0) * 1000) + ' mV';
  }

  function vfTargetText(row: VfScanRow): string {
    if (row.target === null || !Number.isFinite(row.target)) return '—';
    if (row.kind === 'voltage') return (row.target >= 0 ? '+' : '') + Math.round(row.target) + ' mV in curve';
    if (row.kind === 'vram') return Math.round(row.target) + ' MHz';
    if (row.kind === 'pl') return (Math.round(row.target * 10) / 10) + ' W';
    if (row.kind === 'point' && row.effectiveMhz !== null && row.effectiveMhz !== undefined
      && row.effectiveMhz !== row.target) {
      return Math.round(row.target) + ' → ' + Math.round(row.effectiveMhz) + ' MHz';
    }
    return Math.round(row.target) + ' MHz';
  }

  function vfCurveDeltaLines(curve: VfCurvePoint[], stockCurve: VfCurvePoint[]): string[] {
    const lines: string[] = [];
    const length = Math.min(curve.length, stockCurve.length);
    for (let index = 0; index < length; index += 1) {
      const frequency = curve[index].freqMhz - stockCurve[index].freqMhz;
      const millivolts = Math.round((curve[index].voltageV - stockCurve[index].voltageV) * 1000);
      if (frequency === 0 && millivolts === 0) continue;
      lines.push('#' + (index + 1) + ' ' + stockCurve[index].freqMhz + ' → ' + curve[index].freqMhz
        + ' MHz · ' + (millivolts >= 0 ? '+' : '') + millivolts + ' mV');
    }
    return lines.length > 0 ? lines : ['No curve delta from STOCK.'];
  }

  function vfResultLine(run: VfScanStatus | null, simulation: boolean): string {
    if (simulation) return 'Preview only — simulated, no GPU writes.';
    if (!run) return '';
    if (run.applied) {
      const curve = run.profile?.vfCurve ?? run.finalCurve ?? [];
      const topMhz = curve.length > 0 ? Math.max(...curve.map((point) => point.freqMhz)) : null;
      return tuningFinishedCurve(topMhz, run.vramEffectiveMhz, 30);
    }
    const parts = [
      run.profileSaved ? 'Profile saved' : run.profile ? 'Profile not saved' : 'No profile',
      run.restored ? 'settings restored' : 'restore NOT verified',
      run.validated ? 'final 60 s validated' : 'validation not passed',
    ];
    if (run.restored && !run.journalCleared) parts.push('journal retained');
    if (!run.modeRestored) parts.push('OC mode not restored');
    return parts.join(' · ');
  }


  function uvPlanRows(): Array<{ id: string; kind: 'baseline' | 'candidate' | 'vram' | 'validation'; offset: number | null; vramMhz: number | null; label: string }> {
    if (undervoltStatus) return undervoltStatus.rows;
    const capture = buildUndervoltCapture();
    const vramPlan = planVramStage(capture?.vram ?? { supported: false, current: null, range: null });
    const steps = vramPlan.skipReason === null ? vramPlan.steps : [];
    return buildVfUndervoltPlan(undefined, steps);
  }

  function uvSteps(): AutoOcRunStep[] {
    return uvPlanRows().map((row, index) => {
      const result = undervoltStatus?.rows[index] ?? null;
      const state = result?.state ?? 'pending';
      const uvValue = row.kind === 'baseline'
        ? 'BASELINE' + (row.label.includes('retry') ? ' 2' : '')
        : row.kind === 'candidate'
          ? 'STEP ' + row.label.replace(/^UV\s*/, '')
          : row.kind === 'vram'
            ? 'VRAM ' + Math.round(row.vramMhz ?? 0) + ' MHz'
            : 'VALIDATION 60 s';
      return {
        stage: 'core',
        value: result?.meanClockMhz ?? row.offset ?? row.vramMhz ?? 0,
        state: (state === 'skipped' ? 'pending' : state) as AutoOcRunStep['state'],
        label: row.label,
        chip: 'UV',
        chipValue: uvValue,
        detail: result?.detail,
        tempC: result?.tempC ?? null,
      };
    });
  }

  function syncUndervoltProgress(): void {
    const view = ensureProgressView('undervolt');
    const details = view.root.querySelector('.auto-oc-details');
    if (details instanceof HTMLElement) details.hidden = false;
    const active = undervoltStatus?.activeIndex ?? -1;
    const row = active >= 0 ? undervoltStatus?.rows[active] : null;
    const windowSeconds = row && row.kind === 'validation'
      ? 60 : VF_UNDERVOLT_WINDOW_SEC;
    view.set({
      plan: null,
      status: {
        phase: undervoltStatus?.phase ?? (undervoltRun ? 'running' : 'idle'),
        steps: uvSteps(),
        activeIndex: active,
        applied: undervoltStatus?.profileActivated === true,
        message: undervoltStatus?.message ?? '',
        failure: undervoltStatus?.fatal
          ? { stage: 'core', at: 0, outcome: 'undervolt', detail: undervoltStatus.fatal }
          : null,
      } as unknown as AutoOcStatus,
      running: undervoltRun,
      cancelled: false,
      preview,
      gateEnabled: gate?.enabled === true,
      gateReason: gate?.reason ?? '',
      refusal: null,
      message: undervoltStatus?.message ?? '',
      totalRows: uvPlanRows().length,
      windowSeconds,
    }, { suppressTransitions: true });
  }

  function paintUndervolt(): void {
    const view = ensureProgressView('undervolt');
    body.append(el('div', { class: 'auto-oc-modal-section auto-oc-progress-section' }, [view.root]));
    syncUndervoltProgress();
    body.append(el('p', { class: 'auto-oc-modal-note', text: 'Power limit: stock (not raised in Undervolt).' }));

    const table = el('table', { class: 'auto-oc-table auto-oc-uv-table' });
    table.append(el('thead', {}, [el('tr', {}, [
      el('th', { scope: 'col', text: 'Row' }),
      el('th', { scope: 'col', text: 'Mean' }),
      el('th', { scope: 'col', text: 'Peak' }),
      el('th', { scope: 'col', text: 'Voltage' }),
      el('th', { scope: 'col', text: '°C' }),
      el('th', { scope: 'col', text: 'Pass' }),
    ])]));
    const tbody = el('tbody');
    const results = undervoltStatus?.rows ?? uvPlanRows().map((row) => ({
      id: row.id, kind: row.kind, offset: row.offset, vramMhz: row.vramMhz, label: row.label,
      state: 'pending' as const, detail: '', meanClockMhz: null, maxClockMhz: null,
      spreadMhz: null, measuredVoltageV: null, voltageDeltaMv: null,
      tempC: null, samples: 0, artifactChecks: 0, curve: null,
    }));
    for (const row of results) {
      const mark = row.state === 'passed' ? '✓' : row.state === 'failed' ? '✗' : '—';
      tbody.append(el('tr', { dataset: { state: row.state } }, [
        el('td', { text: row.label }),
        el('td', { class: 'auto-oc-value', text: row.meanClockMhz !== null ? Math.round(row.meanClockMhz) + ' MHz' : '—' }),
        el('td', { class: 'auto-oc-value', text: row.maxClockMhz !== null ? Math.round(row.maxClockMhz) + ' MHz' : '—' }),
        el('td', {
          class: 'auto-oc-value auto-oc-uv-evidence',
          title: row.samples > 0 ? row.samples + ' samples / ' + row.artifactChecks + ' checks' : '',
          text: row.kind === 'vram'
            ? (row.vramMhz !== null ? Math.round(row.vramMhz) + ' MHz' : '—')
            : row.voltageDeltaMv !== null
              ? '-' + Math.abs(Math.round(row.voltageDeltaMv)) + ' mV in curve'
                + (row.measuredVoltageV !== null ? ' (measured)' : ' (derived)')
              : '—',
        }),
        el('td', { text: row.tempC !== null ? Math.round(row.tempC) + ' °C' : '—' }),
        el('td', { class: 'auto-oc-health auto-oc-pass', dataset: { pass: row.state === 'passed' ? 'pass' : row.state === 'failed' ? 'fail' : 'neutral' }, title: row.detail }, [
          el('span', { text: mark, 'aria-label': row.state }),
        ]),
      ]));
    }
    table.append(tbody);
    view.detailsBody.replaceChildren(table);

    if (undervoltStatus?.claim) {
      body.append(el('div', { class: 'auto-oc-modal-section auto-oc-result' }, [
        el('p', { class: 'auto-oc-profile', text: undervoltStatus.claim }),
        el('p', { class: 'auto-oc-modal-note', text: TUNING_FINISHED_CAVEAT }),
        ...(undervoltStatus.winnerNote
          ? [el('p', { class: 'auto-oc-modal-note', text: undervoltStatus.winnerNote })]
          : []),
      ]));
    }
    if (undervoltStatus?.fatal) {
      body.append(el('p', { class: 'auto-oc-refusal', role: 'status', text: 'Aborted: ' + undervoltStatus.fatal }));
    }

    actions.append(el('button', {
      type: 'button', class: 'btn btn-ghost btn-sm', text: 'Refresh', disabled: undervoltRun, onClick: () => void refresh(),
    }));
    actions.append(restoreDefaultsButton());
    if (undervoltRun) {
      actions.append(el('button', {
        type: 'button', class: 'btn btn-danger btn-sm auto-oc-cancel', text: 'Cancel undervolt',
        onClick: () => { undervoltCancelled = true; paint(); },
      }));
    } else {
      actions.append(el('button', {
        type: 'button', class: 'btn btn-primary btn-sm auto-oc-run auto-oc-uv-run',
        text: preview ? 'Run undervolt preview' : 'Run undervolt',
        title: 'Walk the VF rungs downward and validate the best voltage reduction',
        disabled: !preview && !(gate?.enabled === true && gate.elevated === true),
        onClick: () => void runUndervolt(),
      }));
      actions.append(closeButtonRow());
    }
    focusFirst();
  }

  function previewUndervolt(): void {
    const vram = typeof currentState?.vramFreqOffsetGts === 'number'
      ? units.vram.toDisplay(currentState.vramFreqOffsetGts) : 2475;
    const capture = buildUndervoltCapture();
    const vramPlan = planVramStage(capture?.vram ?? { supported: false, current: null, range: null });
    const vramSteps = vramPlan.skipReason === null ? vramPlan.steps : [];
    const plan = buildVfUndervoltPlan(undefined, vramSteps);
    const rows = plan.map((row, index) => ({
      id: row.id, kind: row.kind, offset: row.offset, vramMhz: row.vramMhz, label: row.label,
      state: 'passed' as const,
      detail: row.kind === 'baseline' ? 'Baseline window recorded.'
        : row.kind === 'candidate' ? 'Held the stock clock at ' + Math.min(100, index * 20) + ' mV less (derived).'
          : row.kind === 'vram' ? 'VRAM step held the 8 s window.'
            : 'Validation held the clock.',
      meanClockMhz: 1890, maxClockMhz: 1910, spreadMhz: 20,
      measuredVoltageV: null, voltageDeltaMv: row.kind === 'candidate' ? -Math.min(100, index * 20) : null,
      tempC: 61, samples: 12, artifactChecks: 20, curve: null,
    }));
    undervoltStatus = {
      phase: 'completed', rows, activeIndex: -1, baselineMeanMhz: 1890, noiseMhz: 50, anchorIndex: 5,
      winner: null, winnerMeanMhz: 1890, voltageDeltaMv: -100, voltageMeasured: false,
      boundReached: true, limitFound: false,
      winnerNote: 'Deepest tested: 5 candidates; the walk bound was reached.',
      profileSaved: true, profileActivated: true, activationStatus: 'success', activationMessage: null,
      journalCleared: true, restored: false, fatal: null,
      claim: 'Tuning Finished: Following Settings found as Stable: stock clock, '
        + Math.round(vram) + ' MHz VRAM @ -100 mV',
      message: 'Preview only — simulated, no GPU writes.',
    };
  }

  async function runUndervolt(): Promise<void> {
    if (undervoltRun || !device) return;
    if (preview) {
      previewUndervolt();
      paint();
      return;
    }
    const capture = buildUndervoltCapture();
    if (!capture) {
      lastMessage = 'The VF capture is not valid for this GPU.';
      paint();
      return;
    }
    undervoltRun = true;
    undervoltCancelled = false;
    undervoltStatus = null;
    lastMessage = 'Starting the VF Undervolt…';
    paint();
    const runId = 'vf-undervolt-' + Date.now().toString(36);
    const startedAt = new Date().toISOString();
    const uvApi: VfUndervoltApi = {
      capture: async () => capture,
      journal: async (entry) => {
        await writeJournal(runId, startedAt, {
          phase: entry.phase, stage: 'vf', target: null, lastVerifiedMhz: 0,
          vf: {
            pointIndex: -1,
            pointVoltageV: 0,
            targetFreqMhz: Number((entry.requested ?? capture.stock)[(entry.requested ?? capture.stock).length - 1].freqMhz),
            voltageTrialMv: 0,
            step: 0,
            stockCurve: capture.stock.map((p) => ({ ...p })),
            restoreCurve: capture.stock.map((p) => ({ ...p })),
            verifiedCurve: (entry.verified ?? entry.requested ?? capture.stock).map((p) => ({ ...p })),
          },
        });
      },
      clearJournal: async () => { await api.autoOcJournalClear(); },
      startSession: async (seconds) => {
        const run = await api.stabilityRunStart({ deviceKey, cadenceMs: 600, durationSec: seconds });
        return run.runId;
      },
      pollSession: async (id) => {
        const [latest, telemetry] = await Promise.all([
          api.stabilityRunStatus(id).catch(() => null),
          device ? api.telemetryLatest(device.id).catch(() => null) : Promise.resolve(null),
        ]);
        // `state: 'unknown'` is the host saying "no such run", not a live sample.
        if (!latest || latest.state === 'unknown') return null;
        const total = Number(latest.whea?.errorCount ?? 0);
        const base = Number(latest.whea?.baselineErrorCount ?? 0);
        return {
          state: latest.state,
          outcome: latest.outcome,
          abortReason: latest.abortReason,
          sampleCount: latest.sampleCount,
          artifactChecks: latest.artifactChecks,
          tdrCount: latest.tdrCount,
          artifactErrorCount: latest.artifactErrorCount,
          wheaErrorCount: Math.max(0, total - base),
          wheaAvailable: latest.whea?.available !== false && !latest.whea?.error,
          sysmanAvailable: latest.sysman?.available !== false && !latest.sysman?.error,
          sysmanError: latest.sysman?.error ?? null,
          driverFaultCount: latest.driverFaultCount ?? 0,
          thresholdBreaches: latest.thresholdBreaches,
          tempC: latest.metrics?.currentTempC ?? null,
          gpuClockMhz: latest.metrics?.gpuClockMhz ?? null,
          gpuVoltageV: telemetry?.gpuVoltageV ?? null,
          powerW: latest.metrics?.powerW ?? telemetry?.powerW ?? null,
        };
      },
      cancelSession: async (id) => { await api.stabilityRunCancel(id).catch(() => undefined); },
      applyCurve: async (curve, previous) => {
        const response = await applyPatch({
          vfCurve: curve, vfCurveBaseline: previous, vfCurveSearchAdmission: true,
        });
        const applied = vfApplyResponse(response);
        return { ok: applied.ok === true, readBackCurve: applied.readBackCurve ?? null, code: applied.code ?? null, message: applied.message ?? null };
      },
      readCurve: async () => {
        if (!device) return capture.stock.map((p) => ({ ...p }));
        const live = await api.getCurrentSettings(device.id).catch(() => null);
        return Array.isArray(live?.vfCurve) ? live.vfCurve.map((p) => ({ voltageV: p.voltageV, freqMhz: p.freqMhz })) : capture.stock.map((p) => ({ ...p }));
      },
      applyVram: async (mhz) => {
        if (!device) throw new Error('No GPU is selected.');
        const raw = units.vram.toRaw(mhz);
        const response = await applyPatch({ vramFreqOffsetGts: raw });
        const control = response?.result?.perControl?.vramFreqOffsetGts;
        if (response?.result?.ok !== true || control?.ok !== true || control?.readBackEqual !== true) {
          throw new Error('The driver did not verify VRAM ' + mhz + ' MHz.');
        }
        const live = await api.getCurrentSettings(device.id).catch(() => null);
        return typeof live?.vramFreqOffsetGts === 'number' && Number.isFinite(live.vramFreqOffsetGts)
          ? units.vram.toDisplay(live.vramFreqOffsetGts)
          : mhz;
      },
      readVram: async () => {
        if (!device) return null;
        const live = await api.getCurrentSettings(device.id).catch(() => null);
        return typeof live?.vramFreqOffsetGts === 'number' && Number.isFinite(live.vramFreqOffsetGts)
          ? units.vram.toDisplay(live.vramFreqOffsetGts)
          : null;
      },
      restoreCurve: async (stock) => {
        const response = await applyPatch(vfRestoreResetSettings(stock));
        void response;
      },
      restoreBaseline: applyBaselineRestore,
      verifyBaseline: verifyBaselineMatches,
      restoreMode: async () => { if (device) await api.ocModeSet(previousMode ?? 'stock', device.id, deviceKey); },
      saveProfile: async ({ curve, powerLimitW, vramMhz }) => {
        if (!device) return { saved: false, activated: false, status: 'error', message: 'No GPU is selected.' };
        await api.ocModeSet('advanced', device.id, deviceKey).catch(() => undefined);
        const payload = vfProfileSaveSettings({
          vfCurve: curve,
          vfCurveStockReference: capture.stock,
          powerLimitW: powerLimitW ?? undefined,
          vramFreqOffsetGts: vramMhz ?? undefined,
        }, (watts) => units.pl.toRaw(watts), (mhz) => units.vram.toRaw(mhz));
        const id = await profileIdFor(
          'Auto UV VFCurve',
          'auto-uv-vfcurve-' + safeProfileKey(),
          (candidate) => candidate.id.includes('-vf-') || candidate.name.startsWith('Auto Tuning (VF '),
        );
        const envelope = await api.profilesSave({
          id,
          name: 'Auto UV VFCurve',
          settings: payload,
          ocOnBoot: false,
          ...(deviceKey ? { deviceKey } : {}),
          ...(deviceName ? { deviceName } : {}),
        });
        const saved = (envelope.profiles ?? []).find((candidate) => candidate.id === id) ?? null;
        if (!saved) return { saved: true, activated: false, status: 'missing', message: 'The profile was saved but could not be re-read.' };
        const activation = await api.profilesActivateSnapshot(saved, device.id, deviceKey);
        return {
          saved: true,
          activated: activation.status === 'success' && activation.committed === true,
          status: activation.status,
          message: activation.message,
        };
      },
      now: () => Date.now(),
    };
    try {
      const final = await runVfUndervolt(uvApi, {
        isCancelled: () => undervoltCancelled,
        onStatus: (next) => {
          const previous = undervoltStatus;
          const settled = (rows: typeof next.rows) => rows.filter((row) => row.state !== 'pending').length;
          const phaseChanged = previous?.phase !== next.phase;
          const rowChanged = !previous
            || settled(next.rows) !== settled(previous.rows)
            || next.activeIndex !== previous.activeIndex;
          undervoltStatus = next;
          lastMessage = next.message;
          if (phaseChanged || rowChanged) paint();
          else syncUndervoltProgress();
        },
        sleep: (ms) => new Promise((resolve) => setTimeout(resolve, ms)),
        pollMs: 1000,
      });
      undervoltStatus = final;
      lastMessage = final.claim || final.message;
      if (final.fatal) toast('error', 'VF Undervolt aborted', final.fatal);
      else if (final.phase === 'cancelled') toast('info', 'VF Undervolt cancelled', 'The pre-sweep tuple was restored.');
      else toast('success', 'VF Undervolt complete', final.claim);
    } catch (caught) {
      lastMessage = caught instanceof Error ? caught.message : String(caught);
      toast('error', 'VF Undervolt could not run', lastMessage);
    } finally {
      undervoltRun = false;
      void refresh();
    }
  }

  function vfOverclockTotalRows(): number {
    const capture = buildVfCapture();
    if (!capture) return vfOverclockRowCount(vfPoints.length, 0);
    const vramPlan = planVramStage(capture.vram ?? { supported: false, current: null, range: null });
    const vramRows = vramPlan.skipReason === null ? vramPlan.steps.length : 0;
    return vfOverclockRowCount(vfPoints.length, vramRows);
  }

  function vfProgressStep(row: VfScanRow): AutoOcRunStep {
    const state: AutoOcRunStep['state'] = row.state === 'running' || row.state === 'applied'
      ? 'soaking'
      : row.state === 'held' ? 'failed'
        : row.state === 'skipped' ? 'pending'
          : row.state as AutoOcRunStep['state'];
    const observed = row.observedMhz ?? row.target ?? 0;
    const common = { state, detail: row.detail ?? undefined, tempC: row.tempC };
    if (row.kind === 'pl') {
      return { ...common, stage: 'pl', value: row.target ?? 0, chip: 'power limit' };
    }
    if (row.kind === 'baseline') {
      return {
        ...common, stage: 'core', value: observed,
        label: 'stock baseline', chip: 'VF baseline', chipValue: Math.round(observed) + ' MHz',
      };
    }
    if (row.kind === 'voltage') {
      return {
        ...common, stage: 'voltage',
        value: (row.effectiveShiftMv ?? row.target ?? 0) / 1000,
        chip: 'curve voltage',
      };
    }
    if (row.kind === 'vram') {
      return {
        ...common, stage: 'vram', value: row.observedMemMhz ?? row.target ?? 0,
        chip: 'VRAM',
      };
    }
    if (row.kind === 'validate') {
      return {
        ...common, stage: 'core', value: observed, finalValidation: true,
        label: 'full tuple', chip: 'combined validation', chipValue: '60 s',
      };
    }
    const pointNo = (row.pointIndex ?? 0) + 1;
    return {
      ...common, stage: 'core', value: observed,
      label: 'point #' + pointNo, chip: 'VF point #' + pointNo,
      chipValue: Math.round(observed) + ' MHz',
    };
  }

  function syncVfProgress(): void {
    const view = ensureProgressView('vf-overclock');
    const details = view.root.querySelector('.auto-oc-details');
    const rows = vfStatus?.rows ?? [];
    if (details instanceof HTMLElement) details.hidden = rows.length === 0;
    const active = vfStatus?.activeRow ?? -1;
    const activeKind = active >= 0 ? rows[active]?.kind ?? null : null;
    const windowSeconds = activeKind === 'validate' ? VF_SCAN_FINAL_SOAK_SEC
      : activeKind === 'vram' ? VF_SCAN_STEP_SOAK_SEC
        : activeKind === 'pl' ? VF_SCAN_PL_SOAK_SEC
          : VF_SCAN_STEP_SOAK_SEC;
    view.set({
      plan: null,
      status: {
        phase: vfStatus?.phase ?? 'idle',
        steps: rows.map(vfProgressStep),
        activeIndex: active,
        applied: vfStatus?.applied === true,
        message: vfStatus?.message ?? '',
        failure: vfStatus?.failure
          ? { stage: 'core', at: 0, outcome: vfStatus.failure.outcome, detail: vfStatus.failure.detail }
          : null,
      } as unknown as AutoOcStatus,
      running,
      cancelled,
      preview,
      gateEnabled: gate?.enabled === true,
      gateReason: gate?.reason ?? '',
      refusal: null,
      message: lastMessage || vfStatus?.message || '',
      totalRows: rows.length > 0 ? rows.length : vfOverclockTotalRows(),
      windowSeconds,
    }, { suppressTransitions: true });
  }

  function paintVf(): void {
    const vf = vfFactsNow();
    if (!vf || !facts) {
      body.append(el('p', { class: 'auto-oc-modal-note', text: 'No GPU is selected.' }));
      return;
    }
    const checks: Array<{ label: string; ok: boolean; optional?: boolean }> = [
      { label: 'B-series GPU', ok: facts.battlemage },
      { label: 'Discrete GPU', ok: !facts.integrated && !facts.mobile },
      { label: 'VF curve', ok: vf.vfSupported },
      { label: 'Curve range', ok: vf.rangeOk },
      { label: 'STOCK curve', ok: vf.stockOk },
      { label: 'Live curve', ok: vf.liveOk },
      { label: 'Curve reference', ok: vf.referenceOk },
      { label: 'Zero core offsets', ok: vf.coreZero },
      { label: 'Fan Auto', ok: vf.fanAuto, optional: preview },
      { label: 'No active profile', ok: !facts.activeProfile },
      { label: 'Arc Sleep idle', ok: !facts.arcSleepActive },
      { label: 'Stability Lab idle', ok: !facts.stabilityRunning },
      { label: 'Elevated host', ok: vf.elevated, optional: preview },
      { label: 'Live gate', ok: vf.gateEnabled, optional: preview },
    ];
    body.append(preflightSection(checks, vfRefusal, 'VF preflight checks', 'Not needed for preview'));
    if (!preview && !VF_LIVE_SCAN_ENABLED) {
      body.append(el('p', { class: 'auto-oc-vf-disabled', role: 'status', text: VF_LIVE_DISABLED_REASON }));
    }

    body.append(vfTargetModeControl());
    if (vfTargetMode === 'undervolt') {
      paintUndervolt();
      return;
    }
    body.append(el('p', { class: 'auto-oc-modal-note', text: 'VF curve target: up to 3350 MHz.' }));
    const progress = ensureProgressView('vf-overclock');
    body.append(el('div', { class: 'auto-oc-modal-section auto-oc-progress-section' }, [progress.root]));
    syncVfProgress();
    if (vfStatus && vfStatus.rows.length > 0) {
      const table = el('table', { class: 'auto-oc-table' });
      table.append(el('thead', {}, [
        el('tr', {}, [
          el('th', { scope: 'col', text: 'Point' }),
          el('th', { scope: 'col', text: 'Target' }),
          el('th', { scope: 'col', text: 'Observed / Δ' }),
          el('th', { scope: 'col', text: 'Result' }),
          el('th', { scope: 'col', text: '°C' }),
          el('th', { scope: 'col', text: 'Pass' }),
        ]),
      ]));
      const tbody = el('tbody');
      for (const row of vfStatus.rows) {
        tbody.append(el('tr', { dataset: { state: row.state } }, [
          el('td', { text: vfRowLabel(row) }),
          el('td', { class: 'auto-oc-value', text: vfTargetText(row) }),
          el('td', {
            class: 'auto-oc-value',
            text: row.kind === 'voltage'
              ? (row.effectiveShiftMv !== null && row.effectiveShiftMv !== undefined
                ? (row.effectiveShiftMv >= 0 ? '+' : '') + row.effectiveShiftMv + ' mV effective'
                : '—')
              : row.kind === 'vram'
                ? (row.observedMemMhz !== null && row.observedMemMhz !== undefined
                  ? Math.round(row.observedMemMhz) + ' MHz'
                    + (row.deltaMemMhz !== null && row.deltaMemMhz !== undefined
                      ? ' · ' + (row.deltaMemMhz >= 0 ? '+' : '') + row.deltaMemMhz
                      : '')
                  : '—')
                : row.observedMhz !== null
                  ? row.observedMhz + ' MHz · ' + (row.deltaMhz !== null && row.deltaMhz >= 0 ? '+' : '') + (row.deltaMhz ?? 0)
                  : '—',
            title: row.kind === 'voltage'
              ? 'Effective curve voltage from the driver read-back'
              : row.kind === 'vram'
                ? 'Observed memory clock, informational only (delta vs stock VRAM)'
                : 'Observed session clock, informational only (delta vs STOCK baseline)',
          }),
          el('td', {
            text: (STATE_TEXT[row.state] ?? row.state)
              + (row.samples !== null && row.artifactChecks !== null
                ? ' · ' + row.samples + ' samples / ' + row.artifactChecks + ' checks'
                : ''),
            title: row.detail ?? '',
          }),
          el('td', { text: typeof row.tempC === 'number' ? row.tempC + ' °C' : '—' }),
          (() => {
            const mark = autoOcPassMark(row.state, {
              wheaCount: row.health.wheaCount,
              tdrCount: row.health.tdrCount,
              artifactErrorCount: row.health.artifactErrorCount,
              thresholdBreaches: row.health.thresholdBreaches,
              tempC: row.tempC,
            });
            return el('td', {
              class: 'auto-oc-health auto-oc-pass',
              dataset: { pass: mark.state },
              title: mark.title,
            }, [
              el('span', {
                class: mark.state === 'fail' ? 'text-error' : '',
                text: mark.glyph,
                'aria-label': mark.title,
                role: 'img',
              }),
            ]);
          })(),
        ]));
      }
      table.append(tbody);
      progress.detailsBody.replaceChildren(table);
    } else {
      progress.detailsBody.replaceChildren();
    }

    if (vfStatus?.applied) {
      body.append(el('div', { class: 'auto-oc-modal-section auto-oc-result' }, [
        el('p', { class: 'auto-oc-profile', text: tuningFinishedCurve(
          Math.max(...(vfStatus.profile?.vfCurve ?? vfStatus.finalCurve ?? []).map((point) => point.freqMhz)),
          vfStatus.vramEffectiveMhz,
          30,
        ) }),
        el('p', { class: 'auto-oc-modal-note', text: TUNING_FINISHED_CAVEAT }),
      ]));
    } else if (vfStatus) {
      body.append(el('p', { class: 'auto-oc-modal-note', text: vfResultLine(vfStatus, preview) }));
    }
  }

  function paintVfActions(): void {
    if (vfTargetMode === 'undervolt') return;
    actions.append(el('button', {
      type: 'button',
      class: 'btn btn-ghost btn-sm', text: 'Refresh', disabled: running, onClick: () => void refresh(),
    }));
    actions.append(restoreDefaultsButton());
    if (activeProfileId && !running && !preview) {
      actions.append(el('button', {
        type: 'button', class: 'btn btn-ghost btn-sm auto-oc-deactivate', text: 'Deactivate profile', onClick: () => void deactivateProfile(),
      }));
    }
    if (running) {
      actions.append(el('button', {
        type: 'button', class: 'btn btn-danger btn-sm auto-oc-cancel',
        text: cancelled ? 'Cancelling…' : 'Cancel and restore',
        onClick: () => { cancelled = true; lastMessage = 'Cancelling after the current step…'; paint(); },
      }));
      return;
    }
    const enabled = preview
      ? vfPoints.length > 0 && !vfRefusal
      : VF_LIVE_SCAN_ENABLED && gate?.enabled === true && !vfRefusal && expectedTarget !== null;
    actions.append(el('button', {
      type: 'button',
      class: 'btn btn-primary btn-sm auto-oc-run',
      text: preview ? 'Run preview' : 'Run Auto Tuning',
      title: preview
        ? 'Simulate the VF scan with no GPU writes'
        : VF_LIVE_SCAN_ENABLED
          ? 'Apply and stress-test the VF scan on this GPU'
          : VF_LIVE_DISABLED_REASON,
      disabled: !enabled,
      onClick: () => void runVf(),
    }));
    actions.append(closeButtonRow());
  }

  /** One summary line + a collapsed disclosure for the full check list. */
  function preflightSection(
    checks: Array<{ label: string; ok: boolean; optional?: boolean }>,
    refusal: AutoOcRefusal | null,
    ariaLabel = 'Preflight checks',
    optionalTitle = 'Optional stage not exposed - skipped',
  ): HTMLElement {
    const blocking = checks.filter((check) => !check.ok && !check.optional);
    const optional = checks.filter((check) => !check.ok && check.optional);
    const passed = checks.length - blocking.length - optional.length;
    const named = blocking.slice(0, 3).map((check) => check.label).join(', ')
      + (blocking.length > 3 ? ' +' + (blocking.length - 3) + ' more' : '');
    const summary = blocking.length > 0
      ? 'Preflight ⚠ ' + blocking.length + ' blocking check' + (blocking.length === 1 ? '' : 's') + ' · ' + named
      : optional.length > 0
        ? 'Preflight ✓ ' + passed + ' of ' + checks.length + ' · ' + optional.length + ' optional skipped'
        : 'Preflight ✓ All checks passed';
    const listId = 'auto-oc-preflight-' + Math.random().toString(36).slice(2, 9);
    const chevron = el('span', { class: 'auto-oc-preflight-chevron', 'aria-hidden': 'true' });
    const toggle = el('button', {
      type: 'button',
      class: 'auto-oc-preflight-toggle',
      'aria-expanded': 'false',
      'aria-controls': listId,
      onClick: () => {
        const open = toggle.getAttribute('aria-expanded') === 'true';
        toggle.setAttribute('aria-expanded', open ? 'false' : 'true');
        checklist.hidden = open;
      },
    }, [
      el('span', {
        class: 'auto-oc-preflight-summary',
        dataset: { state: blocking.length > 0 ? 'blocking' : 'ok' },
        text: summary,
      }),
      chevron,
    ]);
    const checklist = el('ul', { class: 'auto-oc-checks', id: listId, hidden: true, 'aria-label': ariaLabel });
    for (const check of checks) {
      const state = check.ok ? 'true' : check.optional ? 'optional' : 'false';
      checklist.append(el('li', {
        class: 'auto-oc-check',
        dataset: { ok: state },
        title: check.ok ? 'Ready' : check.optional ? optionalTitle : 'Not ready',
      }, [
        el('span', { class: 'auto-oc-check-mark', 'aria-hidden': 'true', text: check.ok ? '✓' : check.optional ? '–' : '✗' }),
        el('span', { text: check.label }),
      ]));
    }
    const section = el('div', { class: 'auto-oc-modal-section auto-oc-preflight' }, [toggle, checklist]);
    // The refusal sentence is shown only when the summary cannot name the
    // reason (identity/gate refusals are not checklist rows).
    if (blocking.length === 0 && refusal) {
      section.append(el('p', { class: 'auto-oc-refusal', role: 'status', text: refusal.message }));
    }
    return section;
  }

  function restoreDefaultsButton(): HTMLButtonElement {
    return el('button', {
      type: 'button',
      class: 'btn btn-ghost btn-sm auto-oc-restore-defaults',
      text: 'Restore Default Settings',
      title: 'Restore the stock VF curve, zero core offsets, default PL/VRAM and stock OC mode',
      disabled: running || undervoltRun,
      onClick: () => void resetToDefaults(),
    });
  }

  async function resetToDefaults(): Promise<void> {
    if (!device || running || undervoltRun) return;
    const changed: string[] = [];
    try {
      const live = await api.getCurrentSettings(device.id);
      const stock = live?.vfCurveDefault ?? currentState?.vfCurveDefault ?? null;
      const frequency = Number(live?.gpuFreqOffsetMhz ?? 0);
      const voltage = Number(live?.gpuVoltOffsetV ?? 0);
      if (Math.abs(frequency) > 1e-9 || Math.abs(voltage) > 1e-9) {
        const response = await applyPatch({ gpuFreqOffsetMhz: 0, gpuVoltOffsetV: 0 });
        if (response?.result?.ok !== true) throw new Error('the driver did not accept zero core offsets');
        const after = await api.getCurrentSettings(device.id);
        if (Math.abs(Number(after?.gpuFreqOffsetMhz ?? 1)) > 1e-9
          || Math.abs(Number(after?.gpuVoltOffsetV ?? 1)) > 1e-9) {
          throw new Error('the zero core offsets did not read back');
        }
        changed.push('core offsets');
      }
      if (stock && Array.isArray(stock) && stock.length >= 2) {
        const response = await applyPatch({ vfCurve: stock, vfCurveResetToDefault: true });
        if (response?.result?.ok !== true) throw new Error('the driver did not accept the stock VF reset');
        const after = await api.getCurrentSettings(device.id);
        if (!after?.vfCurve || !vfRestoreMatches(after.vfCurve, stock)) {
          throw new Error('the stock VF curve did not read back');
        }
        changed.push('VF curve');
      }
      const plDefault = caps?.ranges?.powerLimitW?.default;
      const vramDefault = caps?.ranges?.vramFreqOffsetGts?.default;
      const scalar: Settings = {};
      if (typeof plDefault === 'number' && Number.isFinite(plDefault)) scalar.powerLimitW = plDefault;
      if (typeof vramDefault === 'number' && Number.isFinite(vramDefault)) scalar.vramFreqOffsetGts = vramDefault;
      if (Object.keys(scalar).length > 0) {
        const response = await applyPatch(scalar);
        if (response?.result?.ok !== true) throw new Error('the driver did not accept the default PL/VRAM values');
        const after = await api.getCurrentSettings(device.id);
        if (typeof plDefault === 'number' && Number.isFinite(plDefault)
          && Math.abs(Number(after?.powerLimitW ?? NaN) - plDefault) > 0.5) {
          throw new Error('the default power limit did not read back');
        }
        if (typeof vramDefault === 'number' && Number.isFinite(vramDefault)
          && Math.abs(Number(after?.vramFreqOffsetGts ?? NaN) - vramDefault) > 0.5) {
          throw new Error('the default VRAM clock did not read back');
        }
        if (scalar.powerLimitW !== undefined) changed.push('power limit');
        if (scalar.vramFreqOffsetGts !== undefined) changed.push('VRAM clock');
      }
      await api.ocModeSet('stock', device.id, deviceKey);
      changed.push('OC mode');
      await api.autoOcJournalClear();
      await refresh();
      toast('success', 'Restored default settings',
        changed.length > 0 ? 'Restored ' + changed.join(', ') + '.' : 'The GPU was already at stock defaults.');
    } catch (caught) {
      toast('error', 'Restore Default Settings failed', caught instanceof Error ? caught.message : String(caught));
    }
  }

  function paint(): void {
    // The badge is the MODE only; gate/run state lives in the preflight, the
    // gate reason, the disabled Run button and the progress chip.
    const badgeMode = scanMode === 'core'
      ? 'CORE OFFSET'
      : vfTargetMode === 'overclock'
        ? 'VF OVERCLOCK'
        : 'VF UNDERVOLT';
    const badgeData = scanMode === 'core'
      ? 'core'
      : vfTargetMode === 'overclock'
        ? 'vf-overclock'
        : 'vf-undervolt';
    clear(header);
    header.append(
      el('div', { class: 'auto-oc-modal-heading' }, [
        el('h2', { class: 'auto-oc-modal-title', id: titleId, text: 'Auto Tuning' }),
      ]),
      el('div', { class: 'auto-oc-modal-header-actions' }, [
        el('span', { class: 'auto-oc-badge', dataset: { mode: badgeData }, text: badgeMode }),
      ]),
    );

    clear(body);
    clear(actions);

    if (loading) {
      body.append(el('p', { class: 'auto-oc-modal-note', text: 'Reading the Auto Tuning preflight…' }));
      actions.append(closeButtonRow());
      focusFirst();
      return;
    }
    if (error) {
      body.append(
        el('p', { class: 'text-error', text: error }),
        el('button', { type: 'button', class: 'btn btn-ghost btn-sm', text: 'Retry', onClick: () => void refresh() }),
      );
      actions.append(closeButtonRow());
      focusFirst();
      return;
    }
    if (!device || !facts || !plan) {
      body.append(el('p', { class: 'auto-oc-modal-note', text: 'No GPU is selected.' }));
      actions.append(closeButtonRow());
      focusFirst();
      return;
    }

    body.append(modeControl());
    if (scanMode === 'vf') {
      paintVf();
      paintVfActions();
      focusFirst();
      return;
    }

    // 1. Preflight: compact chips. PL and voltage are OPTIONAL stages (an
    // unsupported one is skipped), the rest are gates.
    const checks: Array<{ label: string; ok: boolean; optional?: boolean }> = [
      { label: 'B-series GPU', ok: facts.battlemage },
      { label: 'Discrete GPU', ok: !facts.integrated && !facts.mobile },
      { label: 'Core offset', ok: facts.offsetSupported && facts.offsetRange !== null },
      { label: 'Power limit', ok: facts.powerLimitSupported === true, optional: true },
      { label: 'Voltage', ok: facts.voltageSupported === true, optional: true },
      { label: 'Stock core', ok: facts.liveOffsetMhz === 0 },
      { label: 'Fan Auto', ok: !facts.fanControl || facts.fanMode === 'auto' },
      { label: 'No active profile', ok: !facts.activeProfile },
      { label: 'Arc Sleep idle', ok: !facts.arcSleepActive },
      { label: 'Stability Lab idle', ok: !facts.stabilityRunning },
    ];
    body.append(preflightSection(checks, refusal));
    if (!preview && gate) body.append(el('p', { class: 'auto-oc-gate', text: gate.reason }));

    // 3. Progress: the dial is cached and updated in place; the audit table
    // lives behind the Details disclosure and keeps updating during the run.
    const progress = ensureProgressView();
    body.append(el('div', { class: 'auto-oc-modal-section auto-oc-progress-section' }, [progress.root]));
    renderStepRows(status?.steps ?? []);
    syncProgress(status, { suppressTransitions: true });

    // 4. Result: one exact Tuning Finished line + one ceiling line.
    if (status?.applied) {
      const profile = status.profile ?? lastProfile;
      body.append(el('div', { class: 'auto-oc-modal-section auto-oc-result' }, [
        el('p', { class: 'auto-oc-profile', text: tuningFinishedCore(
          profile?.gpuFreqOffsetMhz ?? 0,
          profile?.vramFreqOffsetGts ?? null,
          profile?.gpuVoltOffsetV !== undefined ? Math.round(profile.gpuVoltOffsetV * 1000) : 30,
        ) }),
        el('p', { class: 'auto-oc-modal-note', text: TUNING_FINISHED_CAVEAT }),
      ]));
    } else if (status) {
      body.append(el('p', { class: 'auto-oc-modal-note', text: resultLine(status, preview) }));
    }

    // 5. Actions.
    actions.append(el('button', {
      type: 'button',
      class: 'btn btn-ghost btn-sm', text: 'Refresh', disabled: running, onClick: () => void refresh(),
    }));
    actions.append(restoreDefaultsButton());
    // The preview is write-free, so it must not offer a real settings write.
    if (activeProfileId && !running && !preview) {
      actions.append(el('button', {
        type: 'button', class: 'btn btn-ghost btn-sm auto-oc-deactivate', text: 'Deactivate profile', onClick: () => void deactivateProfile(),
      }));
    }
    if (running) {
      actions.append(el('button', {
        type: 'button', class: 'btn btn-danger btn-sm auto-oc-cancel',
        text: cancelled ? 'Cancelling…' : 'Cancel and restore',
        onClick: () => { cancelled = true; lastMessage = 'Cancelling after the current step…'; paint(); },
      }));
    } else {
      // A blocking preflight disables the button in every mode. The mock's
      // write-free preview used to bypass it, which let the UI say "Blocked"
      // and still offer a run.
      const enabled = !refusal && (preview || (gate?.enabled === true && expectedTarget !== null));
      actions.append(el('button', {
        type: 'button',
        class: 'btn btn-primary btn-sm auto-oc-run',
        text: preview ? 'Run preview' : 'Run Auto Tuning',
        title: preview
          ? 'Simulate the staged sweep with no GPU writes'
          : 'Apply and stress-test each Auto Tuning step on this GPU',
        disabled: !enabled,
        onClick: () => void run(),
      }));
      actions.append(closeButtonRow());
    }
    focusFirst();
  }

  /** One line: what the run saved and whether the settings came back. */
  function resultLine(run: AutoOcStatus | null, simulation: boolean): string {
    if (simulation) return 'Preview only — simulated, no GPU writes.';
    if (!run) return '';
    if (run.applied) {
      return 'Profile saved · verified settings active · OC mode advanced'
        + (run.finalValidatedMhz !== null ? ' · core +' + run.finalValidatedMhz + ' MHz' : '')
        + (typeof run.vramEffectiveMhz === 'number'
          ? ' · VRAM ' + run.vramEffectiveMhz + ' MHz'
            + (run.vramValidated
              ? ' confirmed'
              : run.stages.find((stage) => stage.stage === 'vram')?.state === 'held'
                ? ' (stock — no step confirmed)'
                : '')
          : '');
    }
    const parts = [
      run.profileSaved ? 'Profile saved' : run.profile ? 'Profile not saved' : 'No profile found',
      run.restored ? 'settings restored' : 'restore NOT verified',
    ];
    if (run.validated) parts.push('final 60 s validated');
    if (run.restored && !run.journalCleared) parts.push('journal retained');
    if (!run.modeRestored) parts.push('OC mode not restored');
    return parts.join(' · ');
  }

  function closeButtonRow(): HTMLElement {
    // The single shared Close (auto-oc-close); the header no longer repeats it.
    return closeButton;
  }

  /** "217 W → 325.5 W · 1 step · 5 s test" / "0 → +150 MHz · 6 steps · 20 s test". */
  function stageStepsText(stage: AutoOcStagePlan): string {
    if (stage.stage === 'vram') {
      return (stage.current ?? 0) + ' → ' + (stage.limit ?? stage.current ?? 0) + ' MHz in '
        + stage.stepSize + ' MHz steps (' + stage.soakSeconds + ' s each)';
    }
    const last = stage.steps[stage.steps.length - 1];
    return formatStageLimit(stage.stage, stage.current ?? 0) + ' → ' + formatStageLimit(stage.stage, last)
      + ' · ' + stage.steps.length + ' step' + (stage.steps.length === 1 ? '' : 's')
      + ' · ' + stage.soakSeconds + ' s test';
  }

  function stepRow(step: AutoOcRunStep): HTMLElement {
    const mark = autoOcPassMark(step.state, {
      wheaCount: step.wheaCount,
      tdrCount: step.tdrCount,
      artifactCount: step.artifactCount,
      tempC: step.tempC,
    });
    const observation = step.stage === 'vram' && typeof step.observedMemMhz === 'number'
      ? ' · ' + Math.round(step.observedMemMhz) + ' MHz observed'
        + (typeof step.deltaMemMhz === 'number'
          ? ' (' + (step.deltaMemMhz >= 0 ? '+' : '') + step.deltaMemMhz + ')'
          : '')
      : '';
    return el('tr', { dataset: { state: step.state } }, [
      el('td', {
        text: step.tableLabel ?? (STAGE_LABEL[step.stage] + (step.finalValidation ? ' · final' : '')),
      }),
      el('td', { class: 'auto-oc-value', text: formatStep(step.stage, step.value) }),
      el('td', {
        text: (STATE_TEXT[step.state] ?? step.state) + observation,
        title: step.state === 'failed' ? step.detail ?? '' : '',
      }),
      el('td', { text: typeof step.tempC === 'number' ? step.tempC + ' °C' : '—' }),
      el('td', {
        class: 'auto-oc-health auto-oc-pass',
        dataset: { pass: mark.state },
        title: mark.state === 'neutral' ? mark.title : (step.detail || mark.title),
      }, [
        el('span', {
          class: mark.state === 'fail' ? 'text-error' : '',
          text: mark.glyph,
          'aria-label': mark.title,
          role: 'img',
        }),
      ]),
    ]);
  }

  /** The step table is built once; only its rows are replaced. */
  function buildStepTable(): { table: HTMLElement; tbody: HTMLElement } {
    const table = el('table', { class: 'auto-oc-table' });
    table.append(el('thead', {}, [
      el('tr', {}, [
        el('th', { scope: 'col', text: 'Stage' }),
        el('th', { scope: 'col', text: 'Value' }),
        el('th', { scope: 'col', text: 'Result' }),
        el('th', { scope: 'col', text: '°C' }),
        el('th', { scope: 'col', text: 'Pass' }),
      ]),
    ]));
    const tbody = el('tbody');
    table.append(tbody);
    return { table, tbody };
  }

  function renderStepRows(steps: readonly AutoOcRunStep[]): void {
    if (!stepTbody) return;
    if (stepTable && progressView && stepTable.parentElement !== progressView.detailsBody) {
      progressView.detailsBody.replaceChildren(stepTable);
    }
    const rows = steps.map((step) => stepRow(step));
    stepTbody.replaceChildren(...rows);
  }

  function ensureProgressView(mode = 'core'): AutoOcProgressView {
    if (progressView && progressMode !== mode) {
      // A mode switch must stop the old rAF loop before the new view mounts.
      progressView.dispose();
      progressView = null;
      stepTbody = null;
      stepTable = null;
    }
    if (!progressView) {
      progressMode = mode;
      progressView = createAutoOcProgressView('auto-oc-progress-head');
      const built = buildStepTable();
      stepTbody = built.tbody;
      stepTable = built.table;
      progressView.detailsBody.append(built.table);
      if (lastTelemetrySample) progressView.setTelemetry(lastTelemetrySample);
    }
    return progressView;
  }

  function syncProgress(
    run: AutoOcStatus | null,
    options: { suppressTransitions?: boolean } = {},
  ): void {
    const view = ensureProgressView('core');
    const details = view.root.querySelector('.auto-oc-details');
    if (details instanceof HTMLElement) details.hidden = false;
    if (stepTable && stepTable.parentElement !== view.detailsBody) view.detailsBody.replaceChildren(stepTable);
    view.set({
      plan: progressPlan ?? plan,
      status: run,
      running,
      cancelled,
      preview,
      gateEnabled: gate?.enabled === true,
      gateReason: gate?.reason ?? '',
      refusal: refusal?.message ?? null,
      message: lastMessage || run?.message || '',
      // Validation isolation rows are emitted dynamically; never let the dial
      // denominator lag behind the audit rows.
      totalRows: Math.max(autoOcPlannedRows(progressPlan ?? plan).total, run?.steps.length ?? 0),
    }, options);
  }

  function telemetryMatches(sample: TelemetrySample): boolean {
    if (!device) return false;
    if (device.identityAmbiguous === true) return false;
    const sampleKeys = [sample.deviceKey, ...(Array.isArray(sample.deviceKeys) ? sample.deviceKeys : [])]
      .filter((key): key is string => typeof key === 'string' && key.trim().length > 0);
    if (sampleKeys.length > 0) {
      // Same physical-identity match app.ts uses for the dashboard samples.
      const ownKeys = [device.deviceKey, ...(Array.isArray(device.deviceKeys) ? device.deviceKeys : []), deviceHardwareKey(device)]
        .filter((key): key is string => typeof key === 'string' && key.trim().length > 0);
      return sampleKeys.some((key) => ownKeys.includes(key));
    }
    return Number.isInteger(sample.deviceId) && sample.deviceId === device.id;
  }

  function pushTelemetry(sample: TelemetrySample | null): void {
    if (sample) lastTelemetrySample = sample;
    progressView?.setTelemetry(sample);
  }

  function startTelemetry(): void {
    if (!device) return;
    if (telemetryDeviceId === device.id) return;
    telemetryUnsub?.();
    telemetryUnsub = null;
    telemetryDeviceId = device.id;
    // One read for the first frame, then the shared push stream.
    void api.telemetryLatest(device.id)
      .then((sample) => { if (sample && telemetryMatches(sample)) pushTelemetry(sample); })
      .catch(() => { /* stats stay honestly unavailable */ });
    telemetryUnsub = api.onTelemetrySample((sample) => {
      if (telemetryMatches(sample)) pushTelemetry(sample);
    });
  }

  function stopTelemetry(): void {
    telemetryUnsub?.();
    telemetryUnsub = null;
    telemetryDeviceId = null;
  }

  function focusFirst(): void {
    // Keep keyboard focus inside the dialog without stealing it on every
    // progress repaint. A disabled primary action cannot take focus, so fall
    // back to the dialog itself (tabindex="-1") instead of leaving focus
    // behind the overlay.
    if (panel.contains(document.activeElement)) return;
    const target = panel.querySelector<HTMLElement>(
      '.auto-oc-run:not([disabled]), .auto-oc-cancel:not([disabled]), .auto-oc-close:not([disabled])',
    );
    (target ?? panel).focus();
  }

  function deactivateProfile(): void {
    void (async () => {
      try {
        // Native activation writes the per-key map AND the legacy scalar, so
        // deactivating this GPU must clear both when they are this GPU's.
        // Every other adapter's mapping - and a scalar that belongs to another
        // adapter - is preserved.
        const envelope = await api.profilesList();
        const patch = deactivationPatch(envelope.settings, envelope.profiles, deviceKey || null);
        await api.profilesSettingsSave(patch);
        // Match the Profiles-page invariant: with nothing active on any GPU,
        // start-at-boot must be off too.
        const after = await api.profilesList();
        if (!hasActiveProfiles(after.settings, after.profiles)) {
          await api.profilesSettingsSave({ ocOnBoot: false });
        }
        void api.trayRebuild().catch(() => {});
        toast('success', 'Profile deactivated', 'The saved profile contents are unchanged.');
        await refresh();
      } catch (caught) {
        toast('error', 'Profile could not be deactivated', caught instanceof Error ? caught.message : String(caught));
      }
    })();
  }

  paint();
  void refresh();
}
