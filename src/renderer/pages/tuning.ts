// Arc Power - Tuning page. Supported GPU controls and fan settings share a
// single page, with each control applying its own staged value.
//
// M2C-B F3 (instant apply): ONE attempt per control, zero waiting, no
// progress UI, no cancellation, no retry note. Refusals (incl. the silent
// no-op) toast the actionable message composed in main.
//
// M2C-B B5: the chip + floating Apply use the APPLIED reference (per-
// `result.ok` control -> the applied value), so they clear immediately even
// when the driver read-back lags; the no-op toast suppression still
// compares against the pre-apply driver read-back.
//
// M3-C-D (double-dialog decision): there is NO per-apply extended-range
// confirm on this page - in Advanced mode the mode-enable confirm already
// warned; in Stock mode the shared oc-mode gate refuses extended values
// with a toast (the slider max is pinned to the standard limit anyway).
//
// M3-C-F (dynamic refresh): after an apply EVERY card refreshes from the
// fresh device state - the "Driver:" readout (previously built once at
// render - the stale part that forced the leave-and-return dance), the
// slider, the chips. The page onUpdate refreshes the cards in place when
// the store's state slot changes (apply from any path / profile load /
// tray apply), and fully re-renders only when the capability surface
// changes (mode toggle / featureset swap). The refresh decision lives in
// the pure helpers ocStateChanged / ocCapsChanged (unit-tested).
//
// M3-C-G: the per-card Stock/Medium/Max preset chips are REMOVED (the pure
// computePresets stays for other consumers). M9: the chip state machine
// (pure/chip.ts) drives the per-control chip: 'none' (pristine - the hidden
// attribute, invisible via the CSS [hidden] fix), green "Applied" while the
// current value equals the last applied value, 'dirty' (the per-card Apply
// button - the old warn "Unapplied" chip is GONE). "Reset to default" stays.
//
// M4-B: (1) the offset ranges mirror into the negative half-plane (the UI
// math is range-driven - no special-casing); (2) the GPU-frequency-offset
// card's Offset/Clock segmented toggle (Wattman-style) shipped here - the
// Clock mode is REMOVED in M17e (the pure/clock.ts helpers died with it;
// the offset presentation is the only mode - the Offset|Lock toggle
// replaces the freq toggle in Run B); (3) the gpuLock editor card ships in
// the Advanced section (Voltage + Frequency inputs + Apply/Reset, gated on
// caps.controls.gpuLock - the backend apply paths already existed);
// (4) expert-row texts are honest: gpuLock = "Editing available",
// vfCurve/VRAM rows = "Editing available" when their native apply path exists.
//
// M4-D: the Advanced (expert) section renders ONLY rows whose
// control is SUPPORTED on the device (caps.controls[row.control] === true -
// the IGCL-keyed caps key, M4-D review F1) - the "Unsupported on this GPU"
// rows are REMOVED entirely (they said nothing the empty space could not);
// supported-but-M5 rows keep their honest note.

import { el, clear, svgEl } from '../dom.ts';
import type { Page, PageContext } from '../router.ts';
import { consumeFanViewRequest, currentPage } from '../router.ts';
import { tuningVfCurveSupported } from '../pure/tuning-surface.ts';
import { readTuningSectionCollapsed, writeTuningSectionCollapsed } from '../pure/tuning-sections.ts';
import { api } from '../ipc.ts';
import { snapToRange, normalizedPosition, formatControlValue, formatControlDriverValue, controlDisplay, controlDisplayRange, controlValueFromDisplay, controlValueToDisplay, isOffGrid } from '../pure/slider.ts';
import { chipState } from '../pure/chip.ts';
import { STABILITY_TEST_NAME } from '../pure/stability-copy.ts';
import { FLOATING_APPLY_TEXT, FLOATING_APPLY_BUSY_TEXT, buildFloatingApplySettings, floatingApplyKeys, floatingApplyOutcome, floatingApplySummary } from '../pure/floating-apply.ts';
import { applyFailureText, CONTROL_LABELS, shouldRetryWaiverApply, offsetResetFailureText, unverifiedApplyText, voltageNotRestoredText } from '../pure/errors.ts';
import { buildScalarSettings, validateSettingsPayload, isNoopApply, isControlDirtyVsApplied, isScalarDirtyVsApplied, driverSyncState, ocStateChanged, ocCapsChanged, cardSliderRange, parseGpuLockInput, formatLockPair, gpuLockToastPair, clampGpuLock, formatLockRange, fanStateSignature, tuningStateIsStock, GPU_LOCK_VOLT_MAX_V, GPU_LOCK_FREQ_MAX_MHZ } from '../pure/settings.ts';
import { resetStockIsProven } from '../pure/auto-tuning-reset.ts';
import {
  resetReadStillTargets,
  runTuningReset,
  tuningResetAvailability,
  TUNING_RESET_BUSY_LABEL,
  TUNING_RESET_CONFIRM_BODY,
  TUNING_RESET_CONFIRM_LABEL,
  TUNING_RESET_CONFIRM_TITLE,
  TUNING_RESET_LABEL,
} from '../tuning-reset.ts';
import { formatPlReadout } from '../pure/pl-readout.ts';
import { ensureWaiver } from '../components/waiver-dialog.ts';
import { showAdvancedModeConfirm } from '../components/confirm-dialog.ts';
import { showConfirmModal } from '../components/modal-dialog.ts';
import { toast } from '../components/toast.ts';
import { buildDeviceSelect } from '../components/device-select.ts';
import { paintOcChip } from '../components/paint-oc-chip.ts';
import { pageHero, gpuFocusSide } from '../components/page-hero.ts';
import { AUTO_OC_ENTRY_NOTE_ID, createAutoOcOpenButton } from '../components/auto-oc-modal.ts';
import { collapsibleSectionBody, collapsibleSectionToggleButton, paintCollapsibleSectionToggle, setCollapsibleSectionCollapsed } from '../components/collapsible-section.ts';
import { selectDevice } from '../app.ts';
import { activeDeviceLabel } from '../pure/device.ts';
import { gpuApplyTargetOptions } from '../pure/gpu-apply-target.ts';
import { renderFanEditor, updateFanReadout, currentFanSignature, currentFanEditorMode, fanEditorDraftDirty } from './fan-editor.ts';
import { isAlchemistGpuName, isBattlemageGpuName } from '../pure/hardware-icons.ts';
import { adoptVerifiedEffective, countNormalizedVfPoints, discardVfCurveDraft, observeVfCurveSnapshot, snapshotVfCurve, verifiedVfCurveApplySnapshot, vfCurveEditorContextIsCurrent, vfCurveVoltageOriginShiftMv } from '../pure/vf-curve-recovery.ts';
import { classifyVfApplyOutcome, isVfCleanupLatched, recordVfVerifiedStockRecovery } from '../pure/vf-apply-outcome.ts';
import { vfCurveVoltageViewport } from '../pure/vf-curve-viewport.ts';
import { VF_NORMALIZATION_ADAPTIVE_SUBTITLE, VF_NORMALIZATION_BOUNDED_SUBTITLE, VF_NORMALIZATION_DEFAULT_MODE, VF_NORMALIZATION_STRICT_SUBTITLE, vfNormalizationHelpText, vfNormalizationInputsDisabled, withVfNormalizationMode } from '../pure/vf-normalization-mode.ts';
import type { VfNormalizationSettings } from '../pure/vf-normalization-mode.ts';
import type { VfNormalizationMode } from '../pure/vf-normalization-mode.ts';
import { renderVfCurvePlot } from '../components/vf-curve-view.ts';
import { createScalarSliderRangeInput } from '../components/scalar-slider.ts';
import { createSegmentedControl, type SegmentedControl } from '../components/segmented-control.ts';
import type { VfCurvePoint } from '../pure/vf-curve.ts';
import {
  VF_EDITOR_MAX_POINTS,
  isValidNativeVfCurve,
  moveVfPoint,
  hasLinkedVfTerminalPlateau,
  normalizeVfCurvePoints,
  selectVfCurveEditorCurve,
  shouldCommitVfCurveRefresh,
  sameVfCurve,
  vfCurvePointLabel,
  vfVoltageMv,
} from '../pure/vf-curve.ts';
// M4-H (B): the profiles page's prompt modal + id generator + the
// settingsFromState helper, reused by the "Save as Profile" card (the
// profiles page's own create/save flows stay).
import { activeProfileForGpu, captureProfileSettings, newProfileId, profileGpuIdentity, promptModal } from './profiles.ts';
import type { RangeInfo, Capabilities, DeviceInfo, DeviceState, OcMode, Profile, Settings, PowerLimitsRead, StabilityRunStatus, VoltageOffsetRead, TelemetrySample } from '../types.ts';
import {
  TUNING_SOAK_CONTROLS,
  TUNING_SOAK_DURATION_SEC,
  TUNING_SOAK_POLL_MS,
  TUNING_SOAK_PROBE_INTERVAL,
  TUNING_SOAK_REVERT_GRACE_MS,
  TUNING_STRESS_TEST_OPT_IN_LABEL,
  advanceTuningSupervise,
  attachTuningSuperviseRun,
  beginTuningSupervise,
  dismissTuningSupervise,
  idleTuningSupervise,
  lockApplyNeedsSoak,
  loseTuningSupervise,
  markTuningSuperviseReset,
  refuseTuningSupervise,
  requestTuningSuperviseRevert,
  tuningPayloadIsStock,
  tuningRevertRead,
  tuningSoakTrigger,
  tuningStressTestShouldRun,
  tuningSuperviseAccepts,
  tuningSuperviseAutoResetGeneration,
  tuningSuperviseBlocksWrites,
  tuningSuperviseRevertedTuning,
  tuningSuperviseView,
  type TuningSuperviseActionId,
  type TuningSuperviseState,
} from '../pure/tuning-supervise.ts';
import { AUTO_OC_CADENCE_MS, AUTO_OC_FINAL_VALIDATION_SEC } from '../pure/auto-oc.ts';

// The pure refresh-signature helpers live in pure/settings.ts (unit-tested
// there); this page re-exports them so the import surface stays local.
export { ocStateChanged, ocCapsChanged } from '../pure/settings.ts';

// Display order only - support comes from caps.ranges, limits from the ranges.
// M25: vramFreqOffsetGts moved here from the Advanced section (Battlemage
// only - filtered by supportedScalars when caps.ranges[key] exists).
const CONTROL_ORDER = ['gpuFreqOffsetMhz', 'vramFreqOffsetGts', 'gpuVoltOffsetV', 'powerLimitW', 'tempLimitC'];
// M4J (D): the EXPERT_CONTROLS row list is REMOVED with the M4-B expert
// section - the Advanced section now renders ONLY the VRAM clock editor on
// devices whose supportedControls carry vramFreqOffset (Battlemage); the
// vfCurve + vramVoltOffset rows are gone, and the gpuLock editor dies with
// the section on Alchemist (a770 has no vramFreqOffset - documented:
// profiles can still apply gpuLock via the state machinery).

// M2C-C first-apply elevation explanation: shown right before the UAC prompt
// (a short toast - the prompt itself is the OS's, this explains why).
export const ELEVATION_TOAST_TEXT = 'Administrator approval is needed to apply GPU settings.';
export const ELEVATION_CANCELED_TEXT = 'Apply requires administrator approval.';

// ---------------------------------------------------------------------------
// Page (per-render mutable state hoisted so onUpdate can refresh in place -
// only one page renders at a time, same pattern as the dashboard)
// ---------------------------------------------------------------------------

function supportedScalars(caps: Capabilities): string[] {
  return CONTROL_ORDER.filter((k) => {
    const range = caps.ranges[k];
    // A capability range is the source of support; the visible unit is
    // converted below for Battlemage while the apply value stays raw.
    return range !== undefined;
  });
}

let values: Record<string, number> = {};
let currentState: DeviceState | null = null;
let applied: Record<string, number> = {};
// Compatibility state for legacy callers that temporarily suppress a negative
// V-unit read-back. Normal Alchemist rendering exposes the supported range.
let hiddenNegativeControls = new Set<string>();
/**
 * Controls whose value the LAST supervised re-read could not answer.
 *
 * A supervised revert re-reads the driver because the cards paint from
 * `values`/`applied`, which outlive a render. A control the read did not
 * answer is painted as unknown ('—'), never as the pre-revert applied value -
 * and it is never offered for Apply. The set is cleared by the next render or
 * any fresh state snapshot.
 */
let unknownControls = new Set<string>();
let lastRenderedCaps: Capabilities | null = null;
let lastRenderedOcMode: OcMode | null = null;
let renderCaps: Capabilities | null = null;

// M17e: the M4-B Offset/Clock mode machinery is REMOVED (freqMode /
// baseClock / setFreqMode / the pure/clock.ts helpers died with the Clock
// mode - the offset presentation is the only mode; the Offset|Lock toggle
// replaces the freq card's mode toggle in Run B).
// M17e (Run B): the freq card's Offset|Lock mode - the gpuLock editor
// renders INSIDE the freq card in Lock mode (the standalone M17d card is
// folded in); the mode switch resets the other side IN THE DRAFT (Lock ->
// the offsets draft 0; Offset -> the lock drafts (0,0)); the lock apply
// zeroes the offsets; the offset apply REFUSES while a real lock is held
// (M22 - the offset applies carry no lock, the lock editor's 0/0 is the
// offset reset).
let lockMode = false;
// M4-B: the automatic waiver re-prompt + single retry counter - the
// driver can lose the waiver while settings.json still says accepted; the
// first apply then fails with waiver-not-set and re-prompts + retries once.
// Reset on every successful apply.
let waiverRetryCount = 0;
const cards = new Map<string, HTMLElement>();
const valueNodes = new Map<string, HTMLElement>();
const valueInputs = new Map<string, HTMLInputElement>();
const driverNodes = new Map<string, HTMLElement>();
// M4-B step-5 F2: the card's meta range line - refreshCard keeps it in sync
// with the slider range (the caption describes the CURRENT slider).
const rangeNodes = new Map<string, HTMLElement>();
const chipNodes = new Map<string, HTMLElement>();
// Compact staged-diff and per-control result readouts. They stay inside each
// card so a long tuning session does not require guessing which control was
// actually applied.
const diffNodes = new Map<string, HTMLElement>();
const resultNodes = new Map<string, HTMLElement>();
let dismissResultExplanation: (() => void) | null = null;
// The Tuning header's Active-profile tag has no push channel: re-read it when
// the page becomes visible again, and release the listener on leave.
let profileTagVisibilityCleanup: (() => void) | null = null;
let resultExplanationId = 0;
// M9: the per-card Apply button (the chip state machine) - visible ONLY
// while that card is dirty; clicking it applies THAT card only.
const chipApplyNodes = new Map<string, HTMLButtonElement>();
// M17d (Run D): the gpuLock card's current-lock read-out (in-place refresh
// target - the same pattern as the slider driver lines; (0,0) = Dynamic).
let lockCurrentNode: HTMLElement | null = null;
// M17e (Run B): the lock editor's Apply button - its enabled state mirrors
// the DIRTY semantics (enabled when the typed pair differs from the driver
// lock - the isControlDirtyVsApplied pair compare; disabled otherwise).
let lockApplyBtn: HTMLButtonElement | null = null;
// The GPU-lock row's opt-in box. Hidden while its editor is CLEAN: an opt-in
// for a write that cannot happen is noise, and the flag itself is shared.
let lockOptInToggle: HTMLElement | null = null;
// M17e: the last successfully-applied gpuLock pair (the per-control applied
// reference for the lock editor's dirty judgment - the B5 pattern: the chip
// clears even while the driver read-back lags).
let appliedLock: { voltageV: number; freqMhz: number } | null = null;
let vfCurveMode = false;
// Session-only manual normalization mode: bounded by default on every
// device/page render (MD2); strict/adaptive are explicit session
// opt-ins. Never persisted, and changing it alone never marks dirty.
let vfNormalizationMode: VfNormalizationMode = VF_NORMALIZATION_DEFAULT_MODE;
let vfCurveSupported = false;
let vfCurveDraft: Array<{ voltageV: number; freqMhz: number }> = [];
let vfCurveApplied: Array<{ voltageV: number; freqMhz: number }> = [];
// `vfCurveDraft` is the compact editor representation. A valid STOCK reset
// can contain more points than the editor displays, so retain that native
// payload separately until the user edits the display or applies it.
let vfCurveNativeApplyDraft: Array<{ voltageV: number; freqMhz: number }> | null = null;
// Stable requested-vs-effective display state (MD4): the submitted curve
// is deep-copied at submit time and retained ONLY as a dashed
// display-only overlay after a verified normalized adopt (the verified
// effective curve is then the clean draft/applied curve); the solid
// line comes from verified effective data (or the live draft while
// editing). The overlay is cleared explicitly, on refresh, and on
// discard; cleanliness never depends on clearing it.
let vfCurveRequested: Array<{ voltageV: number; freqMhz: number }> | null = null;
let vfCurveVerifiedEffective: Array<{ voltageV: number; freqMhz: number }> | null = null;
let vfCurveApplyPending = false;
let vfCurveDefaultDisplay: Array<{ voltageV: number; freqMhz: number }> | null = null;
let vfCurveDefault: Array<{ voltageV: number; freqMhz: number }> | null = null;
let vfCurveDisplaySource: 'live' | 'stock-reference' | 'draft' | 'draft-unverified' | 'unavailable' = 'unavailable';
let vfCurveWasApplied = false;
// A driver curve changed while this editor was mounted. Keep the visible
// snapshot (including a staged STOCK reset payload) intact for inspection,
// but require an explicit read before allowing any curve operation.
let vfCurveStale = false;
let vfCurveObservedLive: DeviceState['vfCurve'] = null;
let vfLatchActive = false;
let vfCurveObservedStock: DeviceState['vfCurveDefault'] = null;
let vfCurveRefreshBusy = false;
let vfCurveRefreshGeneration = 0;
let vfCurvePageGeneration = 0;
let updateVfCurveEditorNote: (() => void) | null = null;
let activeVfEditingCleanup: (() => void) | null = null;
let redrawVfCurveEditor: (() => void) | null = null;
// M17f: the power-limit card's sysman PL1/PL2 read-out line - the
// Level Zero Sysman layer's sustained (PL1) + burst (PL2) limits. The
// freshness = per-apply (the apply paths re-fetch) + one-shot at render
// (boot); the element text is 'PL1 210 W / PL2 210 W' when the layer
// answers, the honest 'PL1 - / PL2 -' when absent.
let sysmanLimitsNode: HTMLElement | null = null;
// Ignore an older asynchronous read when an apply or GPU switch has already
// requested a newer one. Without this guard, the boot read can finish after
// an apply and overwrite the fresh PL1/PL2 line with the old value.
let sysmanRefreshToken = 0;
// The legacy Sysman voltage offset is a separate read-back source from the
// IGCL-backed DeviceState. Ignore an older helper response after a device
// switch or a full page reset.
let sysmanVoltageRefreshToken = 0;
// M17g: the PER-DEVICE SESSION-tracked last-applied PL2 - fed ONLY from
// the apply envelope's pl2Note (the '(set)' fallback when the sysman layer
// is absent; the boot one-shot + the profile/tray applies never feed it -
// they show the sysman read or '-'; session-scoped, never persisted).
// M17n (round-1 S1): the entry carries the LANDED FLAG (no longer
// discarded at the feed) - pl-readout.ts branches the sentence on it (the
// clamp class's value-accurate sentence vs the refused class's kept
// sentence).
const pl2SetByDevice = new Map<number, { landed: boolean; valueW: number; ceilingW?: number; requestedW?: number }>();
let tuningTelemetryNodes: { fan: HTMLElement; temperature: HTMLElement; power: HTMLElement } | null = null;
let fanEditorHost: HTMLElement | null = null;
// Collapsible sections (persisted via pure/tuning-sections.ts, default
// expanded): the Tuning Controls body and the fan-curve editor block are
// independent - neither toggle reads or writes the other's state. The
// fan mode row + fan Apply live OUTSIDE the fan collapse body (fan-editor.ts),
// and the global Apply bar lives outside the controls collapse body (below),
// so collapsing never strands an Apply. Collapsing only toggles classes /
// ARIA on the existing DOM - it never re-renders, so slider, typed and
// curve drafts survive a collapse/expand round trip untouched.
let tuningControlsBody: HTMLElement | null = null;
let tuningControlsToggle: HTMLButtonElement | null = null;
let fanSectionToggle: HTMLButtonElement | null = null;
let fanSectionBody: HTMLElement | null = null;
let fanHeadingModeNode: HTMLElement | null = null;
let fanPendingDotNode: HTMLElement | null = null;
let fanPendingSrNode: HTMLElement | null = null;
let fanStoreMode: string | null = null;
let fanDraftEventWired = false;
let tuningControlsCollapsedState = false;
let fanEditorCollapsedState = false;
let applying = false;
/**
 * The ONE write slot for this page.
 *
 * `applying` is only the UI mirror: the module is re-entered on every render,
 * so `resetPageState` used to clear it while an apply was still awaiting the
 * waiver - a second click then started a second write. The OWNER TOKEN below
 * survives renders and is released only by the operation that took it.
 */
type TuningWriteKind = 'apply' | 'lock' | 'reset';
interface TuningWriteOwner { token: number; kind: TuningWriteKind; deviceId: number; deviceKey: string; }
let writeOwner: TuningWriteOwner | null = null;
let writeOwnerSeq = 0;
/** The CURRENT render's busy painter (re-bound on every render). */
let busyUi: ((busy: boolean) => void) | null = null;

/**
 * General "Reset to Defaults" (the host recovery transaction). The busy flag
 * and its notice survive renders like the write slot; the painter below is
 * rebound per render and dies with the page.
 */
let generalResetBusy = false;
/** The honest tail of the last reset, kept only for the device it ran on. */
let generalResetNotice: { deviceId: number; text: string } | null = null;
let generalResetPaint: (() => void) | null = null;

/** Take the write slot, or null when another operation owns it. */
function claimTuningWrite(kind: TuningWriteKind, deviceId: number, deviceKey: string): number | null {
  if (writeOwner !== null) return null;
  writeOwner = { token: ++writeOwnerSeq, kind, deviceId, deviceKey };
  applying = true;
  busyUi?.(true);
  return writeOwner.token;
}

/**
 * Flush a reset that settled while another operation owned the write slot.
 *
 * A refused start settles INSIDE the apply that opened it, so the auto-reset
 * must wait for that apply to release the slot. The generation gate still
 * applies, and resetSupervisedTuning re-checks its own guards.
 */
function flushPendingSuperviseReset(): void {
  const pending = superviseAutoResetPending;
  superviseAutoResetPending = null;
  if (!pending || writeOwner !== null) return;
  const generation = tuningSuperviseAutoResetGeneration(pending, superviseAutoResetGeneration);
  if (generation === null) return;
  superviseAutoResetGeneration = generation;
  void resetSupervisedTuning();
}

/** Release the slot only for the token that took it. */
function releaseTuningWrite(token: number): boolean {
  if (writeOwner === null || writeOwner.token !== token) return false;
  writeOwner = null;
  applying = false;
  busyUi?.(false);
  flushPendingSuperviseReset();
  return true;
}

let viewContainer: HTMLElement | null = null;
// The global Apply bar's trigger + summary (one per rendered page surface).
let applyBtn: HTMLButtonElement | null = null;
let pendingSummaryNode: HTMLElement | null = null;
let floatingActionsNode: HTMLElement | null = null;
let vfLockHintNode: HTMLElement | null = null;

// The Apply card's opt-in stress test. Session-only: no settings store owns a
// tuning preference, and a session flag can never turn itself back on for the
// user. OFF by default, so an apply is apply-only (no run, no window, no
// validation claim) unless the user ticks the box.
let stressTestOptIn = false;

// B4b: the supervised manual-apply window. It owns NO durability: B2's native
// owner writes the manual lease before the apply and clears it when a
// validation run passes. This page only starts the validation stress test (the
// same window Auto Tuning's final validation runs), reports the host's verdict,
// and serializes writes while the window is open.
let supervise: TuningSuperviseState = idleTuningSupervise();
/**
 * Every tuning write this page starts. A settled banner describes the tuple of
 * ITS write generation: a later write (even an apply-only one that opens no
 * window) retires it instead of letting an old "validated" verdict describe a
 * tuning that is no longer applied.
 */
let tuningWriteGeneration = 0;
let superviseGeneration = 0;
let supervisePollToken = 0;
let superviseTick: ReturnType<typeof setInterval> | null = null;
let superviseHost: HTMLElement | null = null;
let supervisePaintedHost: HTMLElement | null = null;
let superviseCtx: PageContext | null = null;
let superviseResetBusy = false;
/**
 * The last write generation whose settled FAILED test already exercised the
 * bound reset by itself. One auto-reset per generation: a repaint or a later
 * poll must not re-issue the same reset.
 */
let superviseAutoResetGeneration = -1;
/** A settled resetPrompt verdict whose auto-reset is waiting for the write
 *  slot to be released (a refused start settles inside its own apply). */
let superviseAutoResetPending: TuningSuperviseState | null = null;
/**
 * Set when a supervised revert's driver re-read FAILED: the store still holds
 * the pre-revert snapshot, so the next render of this GPU must re-read instead
 * of painting that cache as the current hardware state.
 */
let supervisedRevertReadFailed: { deviceId: number; deviceKey: string; writeGeneration: number } | null = null;
let supervisePaintKey = '';
let superviseTitleNode: HTMLElement | null = null;
let superviseMessageNode: HTMLElement | null = null;
let superviseProgressNode: HTMLElement | null = null;
let superviseProgressFill: HTMLElement | null = null;

function updateTuningTelemetry(sample: TelemetrySample | null): void {
  if (!tuningTelemetryNodes) return;
  const rpm = sample?.fanRpm?.[0];
  const temperature = sample?.tempC;
  const power = sample?.powerW;
  tuningTelemetryNodes.fan.textContent = Number.isFinite(rpm)
    ? `${Math.round(rpm as number).toLocaleString('en-US')} RPM`
    : '— RPM';
  tuningTelemetryNodes.temperature.textContent = Number.isFinite(temperature)
    ? `${Math.round(temperature as number)} °C`
    : '— °C';
  tuningTelemetryNodes.power.textContent = Number.isFinite(power)
    ? `${Math.round(power as number)} W`
    : '— W';
}

function editableNumber(value: number, range: RangeInfo, decimalsOverride?: number): string {
  const decimals = decimalsOverride ?? (Number.isInteger(range.step)
    ? 0
    : Math.min(6, String(range.step).split('.')[1]?.length ?? 3));
  return value.toFixed(decimals);
}

function controlRangeText(key: string, range: RangeInfo, deviceName: string): string {
  const display = controlDisplay(key, range, deviceName);
  const visible = controlDisplayRange(key, range, deviceName);
  const number = (value: number) => {
    if (!Number.isFinite(value)) return '-';
    if (display.decimals === 0) return String(Math.round(value));
    // Range math can produce values such as 0.0010000000000000009. Keep
    // enough precision for the visible control while removing binary-float
    // noise from the caption.
    const precision = Math.min(6, Math.max(3, display.decimals));
    return value.toFixed(precision).replace(/\.?0+$/, '');
  };
  return `${number(visible.min)} – ${number(visible.max)} ${display.units} · step ${number(visible.step)}`;
}

function resetPageState(state: DeviceState, caps: Capabilities) {
  dismissResultExplanation?.();
  values = {};
  applied = {};
  hiddenNegativeControls = new Set<string>();
  unknownControls = new Set<string>();
  currentState = state;
  lastRenderedCaps = caps;
  renderCaps = caps;
  // The write slot SURVIVES a re-render: an in-flight apply keeps the page
  // busy, and only its own token can release it.
  applying = writeOwner !== null;
  busyUi = null;
  generalResetPaint = null;
  applyBtn = null;
  pendingSummaryNode = null;
  floatingActionsNode = null;
  vfLockHintNode = null;
  // M17f (step-4 N1): `lockMode` is NOT reset here - it is the same
  // module-level session state. A caps-change re-render mid-Lock-mode must
  // keep the mode; renderTuningSurface re-applies the presentation from it.
  appliedLock = null;
  vfCurveMode = false;
  vfNormalizationMode = VF_NORMALIZATION_DEFAULT_MODE;
  vfCurveSupported = false;
  vfCurveDraft = [];
  vfCurveApplied = [];
  vfCurveNativeApplyDraft = null;
  vfCurveRequested = null;
  vfCurveVerifiedEffective = null;
  vfCurveApplyPending = false;
  vfCurveDefaultDisplay = null;
  vfCurveDefault = null;
  vfCurveDisplaySource = 'unavailable';
  vfCurveWasApplied = false;
  vfCurveStale = false;
  vfCurveObservedLive = null;
  vfCurveObservedStock = null;
  // Device switch / re-render RE-DERIVES the latch from the shared
  // per-device store; it never clears it (refresh/read/render cannot).
  syncVfLatchActive(caps.deviceKey ?? null);
  vfCurveRefreshBusy = false;
  vfCurveRefreshGeneration += 1;
  vfCurvePageGeneration += 1;
  updateVfCurveEditorNote = null;
  activeVfEditingCleanup?.();
  activeVfEditingCleanup = null;
  redrawVfCurveEditor = null;
  cards.clear();
  valueNodes.clear();
  valueInputs.clear();
  driverNodes.clear();
  rangeNodes.clear();
  chipNodes.clear();
  diffNodes.clear();
  resultNodes.clear();
  chipApplyNodes.clear();
  lockCurrentNode = null;
  lockApplyBtn = null;
  lockOptInToggle = null;
  sysmanRefreshToken += 1;
  sysmanVoltageRefreshToken += 1;
  sysmanLimitsNode = null;
  tuningTelemetryNodes = null;
  fanEditorHost = null;
  // Collapse refs die with the DOM; the persisted STATES survive (they are
  // re-read from storage on the next render).
  tuningControlsBody = null;
  tuningControlsToggle = null;
  fanSectionToggle = null;
  fanSectionBody = null;
  fanHeadingModeNode = null;
  fanPendingDotNode = null;
  fanPendingSrNode = null;
  viewContainer = null;
  // The DOM is thrown away, never the window: a running stress test survives a
  // caps-change re-render (and a navigation away), so only the host reference
  // resets here and renderTuningSurface repaints from the live state.
  superviseHost = null;
  supervisePaintedHost = null;
  supervisePaintKey = '';
  superviseTitleNode = null;
  superviseMessageNode = null;
  superviseProgressNode = null;
  superviseProgressFill = null;
}

// --- Collapsible sections (Tweaks pattern, tweaks.ts tweakCard): the
// shared builder/paint/animated-setter/body live in
// components/collapsible-section.ts; the thin adapters below only pin
// the Tuning animated mode. Behaviour is unchanged: symmetric 200ms
// height + opacity, display:none (is-hidden on the inner) only at rest,
// aria-expanded flips in the click handler, focus is rescued out of a
// collapsing body onto its toggle, and prefers-reduced-motion settles
// now. Persistence stays in the click handlers
// (pure/tuning-sections.ts); collapsing never touches drafts.
function paintTuningSectionToggle(toggle: HTMLButtonElement | null, name: string, collapsed: boolean): void {
  paintCollapsibleSectionToggle(toggle, name, collapsed);
}

function setTuningSectionCollapsed(
  body: HTMLElement | null,
  toggle: HTMLButtonElement | null,
  name: string,
  collapsed: boolean,
  animate: boolean,
): void {
  setCollapsibleSectionCollapsed(body, toggle, name, collapsed, { mode: 'animated', animate });
}

// The whole Fan Curve section collapses as one unit. Because the mode row
// hides with it, the heading carries the active mode ("Fan Curve \u2014
// Manual") plus a pending-changes dot while the editor draft differs from
// its last applied state - derived live from fan-editor.ts, never from
// remembered clicks. The store fanMode is the fallback for the read-only /
// no-editor states. Collapsing never touches the draft itself.
const FAN_MODE_LABELS: Record<string, string> = { auto: 'Auto', curve: 'Manual', fixed: 'Fixed' };

function fanModeLabel(): string {
  const mode = currentFanEditorMode() ?? fanStoreMode;
  return mode ? (FAN_MODE_LABELS[mode] ?? mode) : '';
}

function fanToggleName(): string {
  const label = fanModeLabel();
  return label ? `Fan Curve \u2014 ${label}` : 'Fan Curve';
}

function paintFanHeadingState(): void {
  const label = fanModeLabel();
  if (fanHeadingModeNode) fanHeadingModeNode.textContent = label ? ` \u2014 ${label}` : '';
  const dirty = fanEditorDraftDirty();
  if (fanPendingDotNode) fanPendingDotNode.hidden = !dirty;
  if (fanPendingSrNode) fanPendingSrNode.hidden = !dirty;
  paintTuningSectionToggle(fanSectionToggle, fanToggleName(), fanEditorCollapsedState);
}

function applyFanEditorCollapseState(animate = false): void {
  setTuningSectionCollapsed(fanSectionBody, fanSectionToggle, fanToggleName(), fanEditorCollapsedState, animate);
}

function vfCurveDirty(): boolean {
  return vfCurveNativeApplyDraft !== null
    || JSON.stringify(vfCurveDraft) !== JSON.stringify(vfCurveApplied);
}

function vfRequestedOverlayActive(): boolean {
  return vfCurveRequested !== null && vfCurveVerifiedEffective !== null
    && !sameVfCurve(vfCurveRequested, vfCurveVerifiedEffective, 0, 0);
}

/** Re-derive the page latch flag from the shared per-device store. This is
 *  a READ of native-reported state only: it never clears a latch, so a
 *  refresh/read/render/device-switch can neither resurrect nor erase it. */
function syncVfLatchActive(deviceKey?: string | null): boolean {
  const key = typeof deviceKey === 'string' && deviceKey.length > 0 ? deviceKey : renderCaps?.deviceKey ?? null;
  vfLatchActive = isVfCleanupLatched(key);
  return vfLatchActive;
}

function canApplyVfCurve(): boolean {
  const latchBlocks = syncVfLatchActive() && vfCurveNativeApplyDraft === null;
  return !vfCurveApplyPending && !latchBlocks && !vfCurveStale && !vfCurveRefreshBusy && (vfCurveNativeApplyDraft !== null
    || vfCurveDisplaySource === 'live'
    || vfCurveDisplaySource === 'draft'
    || vfCurveDisplaySource === 'draft-unverified');
}

function canEditVfCurve(): boolean {
  return !applying && !vfCurveStale && !vfCurveRefreshBusy && (vfCurveDisplaySource === 'live'
    || vfCurveDisplaySource === 'draft'
    || vfCurveDisplaySource === 'draft-unverified');
}

function isPendingControl(key: string): boolean {
  // A control the last supervised re-read could not answer has no honest value
  // to apply: it is never offered as a pending change.
  if (currentState === null || unknownControls.has(key)) return false;
  if (key === 'gpuFreqOffsetMhz' && vfCurveSupported
    && (vfCurveMode || vfCurveNativeApplyDraft !== null)) {
    return vfCurveDirty();
  }
  const rawDriverValue = currentState?.[key as keyof DeviceState];
  const driverValue = hiddenNegativeControls.has(key) && key === 'gpuVoltOffsetV'
    && typeof rawDriverValue === 'number' && rawDriverValue < 0 && !(key in applied) ? 0 : rawDriverValue;
  return chipState(key, values, applied, driverValue, true) === 'dirty';
}

/** True when the Core clock card owns the VF curve instead of the offset. */
function vfApplyActive(): boolean {
  return vfCurveSupported && (vfCurveMode || vfCurveNativeApplyDraft !== null);
}

function floatingApplyKeysNow(): string[] {
  // Without a current driver read there is no honest pending change to send.
  if (currentState === null) return [];
  return floatingApplyKeys(Object.keys(values), {
    lockMode,
    vfActive: vfApplyActive(),
    curveDirty: vfCurveDirty(),
    isPending: isPendingControl,
  });
}

function updateFloating(): void {
  const count = floatingApplyKeysNow().length;
  const pending = count > 0;
  const vfLatched = syncVfLatchActive();
  const vfCustomBlocked = vfLatched && vfCurveNativeApplyDraft === null && vfApplyActive() && vfCurveDirty();
  const vfStagedStock = vfLatched && vfCurveNativeApplyDraft !== null;
  if (floatingActionsNode) {
    floatingActionsNode.classList.toggle('is-clean', !pending);
    floatingActionsNode.classList.toggle('has-pending', pending);
    // Hidden when clean and in Lock mode (the lock editor owns its own apply).
    floatingActionsNode.hidden = !pending || lockMode;
  }
  if (pendingSummaryNode) {
    pendingSummaryNode.textContent = floatingApplySummary(count);
    pendingSummaryNode.classList.toggle('has-pending', pending);
  }
  if (vfLockHintNode) {
    vfLockHintNode.hidden = !vfCustomBlocked;
    if (vfCustomBlocked) vfLockHintNode.textContent = 'Locked until stock is recovered';
  }
  if (!applyBtn) return;
  applyBtn.hidden = !pending;
  // A supervised stress test owns the tuning surface until it settles.
  const blocked = applying || tuningSuperviseBlocksWrites(supervise);
  // While the VF cleanup latch is active a custom curve Apply stays visible
  // but DISABLED (never looks clickable-successful); the staged-stock
  // confirmation is the one enabled path, explicitly labelled as such.
  applyBtn.disabled = blocked || vfCustomBlocked;
  // The opt-in can never be flipped mid-apply or while a window owns the
  // surface: the flag the bridge received and every rendered box must agree.
  for (const input of stressTestToggleInputs()) input.disabled = blocked;
  applyBtn.textContent = applying ? FLOATING_APPLY_BUSY_TEXT
    : vfStagedStock ? 'Apply stock curve' : FLOATING_APPLY_TEXT;
}

/** Every rendered opt-in box (the Apply row + the GPU-lock row). Queried,
 *  never bookkept: a re-render replaces the nodes, and the shared flag is the
 *  only state that survives. */
function stressTestToggleInputs(): HTMLInputElement[] {
  return Array.from(document.querySelectorAll<HTMLInputElement>('.tuning-stress-toggle input'));
}

/**
 * The opt-in "Run stress test after apply" toggle.
 *
 * The Apply row and the GPU-lock editor row share ONE session flag: whichever
 * box the user ticks, both read it, and the apply paths read that flag (never
 * a DOM node) when they compose the payload.
 */
function buildStressTestOptInToggle(): HTMLElement {
  const input = el('input', {
    type: 'checkbox',
    onChange: (event: Event) => {
      stressTestOptIn = (event.target as HTMLInputElement).checked === true;
      for (const node of stressTestToggleInputs()) node.checked = stressTestOptIn;
      updateFloating();
    },
  }) as HTMLInputElement;
  input.checked = stressTestOptIn;
  input.disabled = applying || tuningSuperviseBlocksWrites(supervise);
  return el('label', {
    class: 'tuning-stress-toggle',
    title: `After this apply, run the ${TUNING_SOAK_DURATION_SEC} s ${STABILITY_TEST_NAME} - the same window Auto Tuning's final stability test runs. It reverts to your last verified tuning on any failure. Leave it off to apply only: no stability test run, no countdown window, no validation claim.`,
  }, [
    input,
    el('span', { class: 'tuning-stress-toggle-label', text: TUNING_STRESS_TEST_OPT_IN_LABEL }),
  ]);
}

function setCardResult(key: string, ok: boolean, text: string, warning: boolean | 'neutral' = false, explanation?: string, explanationLabel = 'Explain Intel curve result'): void {
  const node = resultNodes.get(key);
  if (!node) return;
  dismissResultExplanation?.();
  node.hidden = false;
  node.className = `tuning-card-result ${warning === 'neutral' ? 'result-neutral' : warning ? 'text-warn' : ok ? 'result-ok' : 'result-error'}`;
  node.textContent = text;
  if (key === 'gpuFreqOffsetMhz' && text.endsWith('· Adjusted by Intel')) {
    explanation = text.startsWith('Already active')
      ? 'This request previously produced the LIVE curve shown by Intel’s driver. That verified result is still active; no new curve write was sent.'
      : 'Intel’s driver adjusted the requested points. The curve shows the validated LIVE values returned by the driver.';
  }
  if (!explanation) return;
  const id = `tuning-result-explanation-${++resultExplanationId}`;
  const info = el('button', { class: 'tuning-result-info', type: 'button', text: 'ⓘ', 'aria-label': explanationLabel, 'aria-describedby': id });
  // A top-layer app popover avoids the control surface's clipping and stays
  // readable when the card sits at either edge of a narrow viewport.
  const tooltip = el('span', { class: 'tuning-result-tooltip', id, role: 'tooltip', popover: 'manual', text: explanation });
  node.append(info, tooltip);
  let hovered = false;
  let tooltipHovered = false;
  let focused = false;
  let focusFrame: number | null = null;
  let observer: MutationObserver | null = null;
  let observerFrame: number | null = null;
  const dismiss = () => {
    if (focusFrame !== null) window.cancelAnimationFrame(focusFrame);
    focusFrame = null;
    if (observerFrame !== null) window.cancelAnimationFrame(observerFrame);
    observerFrame = null;
    if (tooltip.matches(':popover-open')) tooltip.hidePopover();
    observer?.disconnect();
    observer = null;
    window.removeEventListener('keydown', escape);
    window.removeEventListener('scroll', dismiss, true);
    window.removeEventListener('resize', dismiss);
    window.removeEventListener('hashchange', dismiss);
    if (dismissResultExplanation === dismiss) dismissResultExplanation = null;
  };
  const escape = (event: KeyboardEvent) => { if (event.key === 'Escape') dismiss(); };
  const show = () => {
    if (tooltip.matches(':popover-open')) return;
    dismissResultExplanation?.();
    tooltip.showPopover();
    const anchor = info.getBoundingClientRect();
    const box = tooltip.getBoundingClientRect();
    const left = Math.max(8, Math.min(anchor.left, window.innerWidth - box.width - 8));
    const top = anchor.bottom + box.height + 6 <= window.innerHeight - 8
      ? anchor.bottom + 6 : Math.max(8, anchor.top - box.height - 6);
    tooltip.style.left = `${left}px`;
    tooltip.style.top = `${top}px`;
    dismissResultExplanation = dismiss;
    window.addEventListener('keydown', escape);
    window.addEventListener('scroll', dismiss, true);
    window.addEventListener('resize', dismiss);
    window.addEventListener('hashchange', dismiss);
    // Observe only the node that owns the icon: a document-wide observer fired
    // on every HUD mutation and forced getClientRects() each time. The rAF
    // debounce collapses a batch of row rebuilds into one check.
    observer = new MutationObserver(() => {
      if (observerFrame !== null) return;
      observerFrame = window.requestAnimationFrame(() => {
        observerFrame = null;
        if (!info.isConnected || !info.getClientRects().length) dismiss();
      });
    });
    observer.observe(node, { childList: true, subtree: true, attributes: true, attributeFilter: ['hidden'] });
  };
  const maybeDismiss = () => {
    // Allow the pointer to cross the small gap into the explanation itself.
    window.setTimeout(() => { if (!hovered && !tooltipHovered && !focused) dismiss(); }, 100);
  };
  info.addEventListener('pointerenter', () => { hovered = true; show(); });
  info.addEventListener('pointerleave', () => { hovered = false; maybeDismiss(); });
  info.addEventListener('focus', () => {
    focused = true;
    dismissResultExplanation?.();
    dismissResultExplanation = dismiss;
    window.addEventListener('keydown', escape);
    // Focus can scroll the icon into view. Let that scroll finish before
    // opening, so its queued event cannot immediately dismiss the tooltip.
    focusFrame = window.requestAnimationFrame(() => {
      focusFrame = null;
      if (focused && info.isConnected && info.getClientRects().length) show();
    });
  });
  info.addEventListener('blur', () => {
    focused = false;
    if (focusFrame !== null) window.cancelAnimationFrame(focusFrame);
    focusFrame = null;
    maybeDismiss();
  });
  tooltip.addEventListener('pointerenter', () => { tooltipHovered = true; });
  tooltip.addEventListener('pointerleave', () => { tooltipHovered = false; maybeDismiss(); });
}

/** M9: the shared chip state machine (pure/chip.ts) drives the per-card
 *  status + the per-card Apply button: 'none' (pristine or unsupported -
 *  the hidden attribute, invisible via the CSS [hidden] fix), 'applied'
 *  (the green chip), 'dirty' (the Apply button - the old "Unapplied" warn
 *  chip is GONE). Every rendered card is supported, so the machine's
 *  supported flag is always true here. */
function refreshChip(key: string) {
  const chip = chipNodes.get(key);
  if (!chip) return;
  // An unreadable control can prove nothing about the driver, so it never
  // shows the green "Applied" chip nor offers its own Apply.
  if (currentState === null || unknownControls.has(key)) {
    paintOcChip(chip, chipApplyNodes.get(key) ?? null, 'none');
    const unknownCurveReset = cards.get(key)?.querySelector<HTMLButtonElement>('[data-vf-reset]');
    if (unknownCurveReset) unknownCurveReset.disabled = true;
    updateFloating();
    return;
  }
  if (key === 'gpuFreqOffsetMhz' && vfCurveSupported
    && (vfCurveMode || vfCurveNativeApplyDraft !== null)) {
    const curveReset = cards.get(key)?.querySelector<HTMLButtonElement>('[data-vf-reset]');
    if (curveReset) curveReset.disabled = applying || vfCurveDefault === null || vfCurveStale || vfCurveRefreshBusy;
    const dirty = vfCurveDirty();
    // MD4: the Applied chip is never eligible during vfCurveApplyPending.
    // After a verified adopt it becomes eligible again even while the
    // display-only requested overlay remains visible (draft === applied).
    const appliedEligible = !dirty && vfCurveWasApplied && !vfCurveApplyPending;
    paintOcChip(chip, chipApplyNodes.get(key) ?? null, dirty ? 'dirty' : appliedEligible ? 'applied' : 'none');
    const curveApply = chipApplyNodes.get(key);
    if (curveApply) {
      const vfCustomBlocked = syncVfLatchActive() && vfCurveNativeApplyDraft === null;
      curveApply.disabled = applying || vfCurveStale || vfCurveRefreshBusy || vfCustomBlocked;
      curveApply.textContent = vfCurveNativeApplyDraft !== null && vfLatchActive ? 'Apply stock curve' : 'Apply';
      curveApply.title = vfCustomBlocked
        ? 'Locked until stock is recovered'
        : vfCurveStale
          ? 'Refresh the VF curve from the driver before applying.'
          : vfCurveRefreshBusy ? 'Wait for the VF curve refresh to finish before applying.' : '';
    }
    updateFloating();
    return;
  }
  const rawDriverValue = currentState?.[key as keyof DeviceState];
  const driverValue = hiddenNegativeControls.has(key) && key === 'gpuVoltOffsetV'
    && typeof rawDriverValue === 'number' && rawDriverValue < 0 && !(key in applied) ? 0 : rawDriverValue;
  const state = chipState(key, values, applied, driverValue, true);
  paintOcChip(chip, chipApplyNodes.get(key) ?? null, state);
  updateFloating();
}

/** M17f: format the sysman limits read-out - 'PL1 210 W / PL2 210 W' when
 *  the layer answers, the honest 'PL1 - / PL2 -' when absent/garbage.
 *  M17g: the read-out falls back to the session-tracked '(set)' value
 *  (the apply envelope's pl2Note) when the sysman layer is absent - the
 *  PL2 line shows the last-applied value marked '(set)' (with the honest
 *  ceiling sentence when the V2 companion was refused), '-' only when
 *  NOTHING was applied in the session AND the sysman is absent.
 *  M17n (round-1 S1): the LANDED FLAG branches the sentence - the clamp
 *  class (landed + ceilingW) renders the value-accurate sentence, the
 *  refused class (landed false + ceilingW) keeps its sentence.
 *  M17o: the clamp class's requestedW drives the promise sentence ('it
 *  will be raised to <requestedW> W automatically when the sysman layer
 *  finishes initializing' when valueW < requestedW). */
function formatSysmanLimits(limits: PowerLimitsRead | null, set: { landed?: boolean; valueW: number; ceilingW?: number; requestedW?: number } | undefined, enforcedW: number | null | undefined): string {
  return formatPlReadout(limits, set, enforcedW);
}

/** M17f: refresh the power-limit card's PL2 read-out from the sysman layer
 *  (per-apply + the boot one-shot; a failure keeps the honest '-' line).
 *  M17f (step-4 N2): DEVICE-SCOPED - the deviceId threads into the read
 *  (the domain is per-device; a null deviceId = no device - nothing to
 *  read). M17g: the '(set)' fallback rides the per-device session state
 *  (fed ONLY from the apply envelope's pl2Note). */
async function refreshSysmanLimits(deviceId: number | null): Promise<void> {
  if (!sysmanLimitsNode || deviceId === null || isBattlemageGpuName(renderCaps?.deviceName ?? '')) return;
  const token = ++sysmanRefreshToken;
  const targetNode = sysmanLimitsNode;
  let limits: PowerLimitsRead | null = null;
  try {
    limits = await api.powerLimitsRead(deviceId);
  } catch {
    limits = null;
  }
  if (token !== sysmanRefreshToken || targetNode !== sysmanLimitsNode) return;
  const powerRange = renderCaps?.ranges?.powerLimitW;
  const enforced = typeof currentState?.powerLimitW === 'number' && Number.isFinite(currentState.powerLimitW)
    ? (powerRange
      ? controlValueToDisplay(currentState.powerLimitW as number, 'powerLimitW', powerRange, renderCaps?.deviceName ?? '')
      : (currentState.powerLimitW as number))
    : null;
  targetNode.textContent = formatSysmanLimits(limits, pl2SetByDevice.get(deviceId), enforced);
}

/** Refresh the Alchemist negative-voltage Driver read-out from Sysman. The
 * normal IGCL state intentionally has no reliable negative-offset read-back,
 * so using only getCurrentSettings() leaves a successful -mV apply looking
 * like "Driver: unavailable". Battlemage percent-unit controls stay on their
 * normal backend state and never call this legacy-voltage channel. */
async function refreshSysmanVoltageOffset(ctx: PageContext, deviceId: number | null, preserveAppliedZero = false): Promise<void> {
  const range = renderCaps?.ranges?.gpuVoltOffsetV;
  if (deviceId === null || !range || range.units !== 'V') return;
  const token = ++sysmanVoltageRefreshToken;
  let result: VoltageOffsetRead | null = null;
  try {
    result = await api.voltageOffsetRead(deviceId);
  } catch {
    result = null;
  }
  if (token !== sysmanVoltageRefreshToken || ctx.store.get().deviceId !== deviceId) return;
  if (result?.ok !== true || typeof result.offsetV !== 'number' || !Number.isFinite(result.offsetV) || !currentState) return;
  // A successful zero apply is an explicit Sysman clear. Do not let a
  // delayed/stale helper read re-introduce the previous negative offset after
  // the canonical apply path has already verified 0 V.
  if (preserveAppliedZero
    && typeof currentState.gpuVoltOffsetV === 'number'
    && Number.isFinite(currentState.gpuVoltOffsetV)
    && currentState.gpuVoltOffsetV >= -0.0005) return;
  // The helper owns the legacy negative Alchemist path only. A positive
  // V-unit value already comes from the canonical IGCL state; overlaying a
  // Sysman zero/negative read here makes a successful positive apply appear
  // to have reverted (especially after page re-entry). Keep the IGCL value
  // whenever it is a finite positive read-back and let the helper seed only
  // an unknown/zero/negative state.
  if (typeof currentState.gpuVoltOffsetV === 'number'
    && Number.isFinite(currentState.gpuVoltOffsetV)
    && currentState.gpuVoltOffsetV > 0.0005) return;
  const key = 'gpuVoltOffsetV';
  const sliderRange = cardSliderRange(renderCaps, key);
  if (!sliderRange) return;
  // Do not overwrite a value the user started editing while the helper read
  // was in flight. A null IGCL state is not a draft, so the first successful
  // Sysman read is allowed to seed the slider from the actual driver value.
  const preserveDraft = typeof currentState.gpuVoltOffsetV === 'number'
    && Number.isFinite(currentState.gpuVoltOffsetV)
    && isPendingControl(key);
  currentState = { ...currentState, gpuVoltOffsetV: result.offsetV };
  hiddenNegativeControls.delete(key);
  if (!preserveDraft) values[key] = snapToRange(result.offsetV, sliderRange);
  ctx.store.set({ state: currentState });
  refreshCard(key);
}

/** M17d (Run D): refresh the gpuLock card's current-driver-lock read-out
 *  from the module-level state (the (0,0) pair = 'Dynamic (unlocked)'). */
function refreshLockReadout(): void {
  if (!lockCurrentNode) return;
  lockCurrentNode.textContent = currentState === null
    ? 'Lock: unavailable'
    : `Lock: ${formatLockPair(currentState.gpuLock ?? null)}`;
}

/** M17e (Run B): refresh the lock editor's dirty semantics - the Apply
 *  button enables only when the TYPED pair differs from the driver lock
 *  (the isControlDirtyVsApplied pair compare against the applied reference,
 *  falling back to the driver state - the same B5 pattern the scalar cards
 *  use). A pristine editor (typed == driver lock) disables the button. */
function refreshLockEditor(): void {
  if (!lockApplyBtn) return;
  // Without a current read there is nothing to judge the typed pair against.
  if (currentState === null) {
    lockApplyBtn.disabled = true;
    if (lockOptInToggle) lockOptInToggle.hidden = true;
    return;
  }
  const voltageInput = cards.get('gpuFreqOffsetMhz')?.querySelector<HTMLInputElement>('input[data-lock-field="voltageV"]');
  const freqInput = cards.get('gpuFreqOffsetMhz')?.querySelector<HTMLInputElement>('input[data-lock-field="freqMhz"]');
  if (!voltageInput || !freqInput) return;
  const parsed = parseGpuLockInput(voltageInput.value, freqInput.value);
  const appliedRef: Record<string, unknown> = appliedLock ? { gpuLock: appliedLock } : {};
  const dirty = parsed.ok
    && isControlDirtyVsApplied('gpuLock', { gpuLock: parsed.pair }, currentState, appliedRef);
  lockApplyBtn.disabled = !dirty || applying;
  // The Lock row's opt-in is only meaningful while the editor is DIRTY: with a
  // clean editor there is no write to validate, so the checkbox is hidden
  // instead of offering a stress test for nothing.
  if (lockOptInToggle) lockOptInToggle.hidden = !dirty;
}

/** M3-C-F: refresh ONE card in place from the current values + fresh state:
 *  slider, value readout, the "Driver:" readout, the chip. M4-B step-5 F1:
 *  the range derives from the CLAMPED exposure (same helper as buildCard) -
 *  the raw caps must never re-widen the slider after build (the M2C-A F3
 *  guard). M17e: the M4-B Clock-mode presentation is REMOVED - the freq
 *  card slides/reads out the OFFSET directly (the offset stays the only
 *  mode; pure/clock.ts died with it). */
function refreshCard(key: string) {
  const caps = renderCaps;
  if (!caps) return;
  const range = cardSliderRange(caps, key);
  if (!range) return;
  // A control the supervised re-read could not answer is painted as UNKNOWN:
  // the pre-revert applied value is never shown as if it were the hardware.
  if (currentState === null || unknownControls.has(key)) {
    const unknownValueNode = valueNodes.get(key);
    const unknownDriverNode = driverNodes.get(key);
    const unknownDiffNode = diffNodes.get(key);
    const unknownInput = cards.get(key)?.querySelector<HTMLInputElement>('input[type="range"]');
    const unknownValueInput = valueInputs.get(key);
    if (unknownValueNode) unknownValueNode.textContent = '—';
    if (unknownDriverNode) unknownDriverNode.textContent = 'Driver unavailable';
    if (unknownDiffNode) {
      unknownDiffNode.textContent = 'Driver unavailable';
      unknownDiffNode.className = 'tuning-diff is-unavailable';
    }
    if (unknownInput) unknownInput.disabled = true;
    if (unknownValueInput) {
      unknownValueInput.value = '';
      unknownValueInput.disabled = true;
    }
    refreshChip(key);
    return;
  }
  const value = values[key];
  const sliderRange = range;
  const displayRange = controlDisplayRange(key, sliderRange, caps.deviceName);
  const displayValue = controlValueToDisplay(value, key, sliderRange, caps.deviceName);
  const input = cards.get(key)?.querySelector<HTMLInputElement>(`input[type="range"]`);
  const fill = cards.get(key)?.querySelector<HTMLElement>('.oc-track-fill');
  const valueNode = valueNodes.get(key);
  const driverNode = driverNodes.get(key);
  const rangeNode = rangeNodes.get(key);
  const valueInput = valueInputs.get(key);
  const rawDriver = currentState?.[key as keyof DeviceState];
  const tempReadBackUnavailable = key === 'tempLimitC' && currentState?.tempLimitCReadBackUnavailable === true;
  const driverText = tempReadBackUnavailable
    ? 'accepted · driver read-back unavailable'
    : formatControlDriverValue(typeof rawDriver === 'number' ? rawDriver : null, key, sliderRange, caps.deviceName);
  const display = controlDisplay(key, sliderRange, caps.deviceName);
  if (input) {
    input.min = String(displayRange.min);
    input.max = String(displayRange.max);
    input.step = String(displayRange.step);
    input.value = String(snapToRange(displayValue, displayRange));
    // Re-enable an editor the unknown branch disabled: this card has a value.
    input.disabled = false;
  }
  if (valueInput) {
    valueInput.min = String(displayRange.min);
    valueInput.max = String(displayRange.max);
    valueInput.step = String(displayRange.step);
    valueInput.value = editableNumber(snapToRange(displayValue, displayRange), displayRange, display.decimals);
    valueInput.disabled = false;
  }
  if (fill) fill.style.width = `${normalizedPosition(displayValue, displayRange) * 100}%`;
  if (valueNode) valueNode.textContent = formatControlValue(value, key, sliderRange, caps.deviceName);
  // The meta range caption describes the CURRENT slider (the offset range
  // the card was built with - the en-dash caption format is shared).
  if (rangeNode) rangeNode.textContent = controlRangeText(key, sliderRange, caps.deviceName);
  // The "Driver:" readout always reflects the FRESH state - never built once
  // at render (the stale part that forced the leave-and-return dance).
  if (driverNode) {
    driverNode.textContent = driverText;
  }
  const diffNode = diffNodes.get(key);
  if (diffNode) {
    // M179: `applied` deliberately remains the source for apply/chip dirty
    // behavior, but it is not a driver read-back. This label compares the
    // editable draft directly with the current authoritative read, so an
    // external change or an unavailable extended-temperature getter cannot
    // masquerade as "In sync" after a successful request.
    const sync = tempReadBackUnavailable ? 'unavailable' : driverSyncState(value, rawDriver);
    diffNode.textContent = sync === 'in-sync'
      ? 'In sync'
      : sync === 'unavailable'
        ? (tempReadBackUnavailable ? 'Applied · driver read-back unavailable' : 'Driver unavailable')
        : `${driverText} → ${formatControlValue(value, key, sliderRange, caps.deviceName)}`;
    diffNode.className = `tuning-diff${sync === 'mismatch' ? ' is-pending' : ''}${sync === 'unavailable' ? ' is-unavailable' : ''}`;
  }
  refreshChip(key);
}

// ---------------------------------------------------------------------------
// B4b: the supervised manual-apply window
//
// An opted-in apply that lands a tuning control is followed by ONE short
// validation stress test. The native side owns durability (B2's manual lease:
// written before the apply, cleared when a validation run passes), so nothing
// here journals, clears or restores on its own - this page starts the run,
// paints the honest countdown, and reports what the host actually answered.
// ---------------------------------------------------------------------------

/** The focused GPU's physical key, resolved the same way the apply resolves
 *  its origin (the adapter row first, the capability surface as fallback). */
function focusedDeviceKey(store: ReturnType<PageContext['store']['get']> | null): string {
  if (!store) return '';
  const row = store.devices?.find((device) => device.id === store.deviceId) ?? null;
  return row?.deviceKey ?? store.caps?.deviceKey ?? '';
}

/**
 * True when the focused adapter is still THIS physical target (id AND key).
 *
 * The numeric id alone is not identity: a device switch can reuse it, so every
 * post-await ownership check compares the key too (a missing key on either side
 * falls back to the id).
 */
function targetStillFocused(
  store: ReturnType<PageContext['store']['get']> | null,
  deviceId: number,
  deviceKey: string,
): boolean {
  if (!store || store.deviceId !== deviceId) return false;
  const nowKey = focusedDeviceKey(store);
  if (deviceKey.length === 0 || nowKey.length === 0) return true;
  return nowKey === deviceKey;
}

/**
 * Re-read the driver and repaint the Tuning cards after a supervised revert.
 *
 * The cards paint from `values`/`applied`, which outlive a render, and the
 * host's revert changes the HARDWARE without pushing a store update - so the
 * cards kept showing the pre-revert applied values (e.g. the VRAM clock still
 * reading "2484 MHz Applied") even across a tab switch, because the store
 * cache was stale too. This re-reads getCurrentSettings + capabilities for the
 * ORIGINATING adapter, publishes the fresh snapshot to the store (so a tab or
 * card switch renders the hardware state, never the cache) and repaints every
 * control:
 *  - resetStockIsProven decides whether the read PROVES stock, and the controls
 *    then paint their stock display;
 *  - every applied marker from the reverted write is cleared (a marker the
 *    hardware no longer matches must never keep a green "Applied" chip);
 *  - a failed (or partially unreadable) read paints unknown - never the old
 *    applied value.
 *
 * Bound to the window's own write generation and physical adapter: a newer
 * write, a device switch, or a re-render for another GPU owns its own paint.
 */
async function reReadTuningAfterSupervisedRevert(
  target: { deviceId: number | null; deviceKey: string; writeGeneration: number },
): Promise<void> {
  const ctx = superviseCtx;
  const deviceId = target.deviceId;
  if (!ctx || deviceId === null) return;
  if (!targetStillFocused(ctx.store.get(), deviceId, target.deviceKey)) return;
  const writeGeneration = target.writeGeneration;
  let freshCaps: Capabilities | null = null;
  let freshState: DeviceState | null = null;
  try {
    [freshCaps, freshState] = await Promise.all([
      api.getCapabilities(deviceId),
      api.getCurrentSettings(deviceId),
    ]);
  } catch {
    freshCaps = null;
    freshState = null;
  }
  // The page moved on while the read was in flight: that surface owns its own
  // state, and a stale read must not overwrite it. A newer write retires the
  // failed-read retry too - it described the tuple that write replaced.
  if (writeGeneration !== tuningWriteGeneration) {
    if (supervisedRevertReadFailed?.writeGeneration === writeGeneration) supervisedRevertReadFailed = null;
    return;
  }
  if (!targetStillFocused(ctx.store.get(), deviceId, target.deviceKey)) return;
  // A reindexed id must never borrow another adapter's capabilities.
  if (freshCaps && target.deviceKey.length > 0
    && (freshCaps.deviceKey ?? '').length > 0 && freshCaps.deviceKey !== target.deviceKey) {
    freshCaps = null;
    freshState = null;
  }
  const caps = renderCaps;
  if (!caps) {
    // No page snapshot to paint against: publish what was read and let the
    // next render build the cards from it.
    if (freshState) {
      supervisedRevertReadFailed = null;
      ctx.store.set({ ...(freshCaps ? { caps: freshCaps } : {}), state: freshState });
    }
    return;
  }
  if (freshCaps !== null && freshState !== null && ocCapsChanged(caps, freshCaps)) {
    // A different capability surface needs a full re-render (ranges/units
    // change): publish it and let the caps-change path rebuild the page.
    supervisedRevertReadFailed = null;
    ctx.store.set({ caps: freshCaps, state: freshState });
    return;
  }
  // The write this window opened is over: nothing it applied is authoritative
  // any more, so no marker survives (a control that still matches the driver
  // reads as pristine again, never as "Applied").
  applied = {};
  appliedLock = null;
  vfCurveNativeApplyDraft = null;
  vfCurveRequested = null;
  vfCurveVerifiedEffective = null;
  vfCurveWasApplied = false;
  unknownControls = new Set<string>();
  if (freshState === null) {
    // Unknown, never stale: with no read there is no current value to show.
    // The store still holds the pre-revert snapshot, so remember that this
    // device's next render must re-read instead of painting that cache.
    supervisedRevertReadFailed = { deviceId, deviceKey: target.deviceKey, writeGeneration };
    currentState = null;
    for (const key of Object.keys(values)) refreshCard(key);
    refreshLockReadout();
    refreshLockEditor();
    updateFloating();
    return;
  }
  supervisedRevertReadFailed = null;
  const state = freshState;
  const controls = supportedScalars(caps);
  const read = tuningRevertRead(
    state as unknown as Record<string, unknown>,
    freshCaps ?? caps,
    controls,
    { curve: caps.controls.vfCurve === true },
  );
  currentState = state;
  for (const key of controls) {
    const range = cardSliderRange(caps, key);
    const raw = read.values[key] ?? null;
    if (!range || raw === null) {
      // This control was unreadable in THIS read: unknown, not the old value.
      unknownControls.add(key);
      continue;
    }
    // A POSITIVE stock proof (resetStockIsProven) lets the control paint its
    // stock target: the read-back is within the proof's tolerance of the
    // driver default Reset writes. An unproven read paints the read-back
    // exactly as read. Both come from THIS read - never a remembered value.
    const stockTarget = read.stock && typeof range.default === 'number' && Number.isFinite(range.default)
      ? range.default
      : raw;
    values[key] = snapToRange(stockTarget, range);
    if (key === 'gpuVoltOffsetV') hiddenNegativeControls.delete(key);
  }
  if (read.readable && vfCurveSupported && caps.vfCurveRange) {
    const bounds = caps.vfCurveRange;
    const maxPoints = Math.min(VF_EDITOR_MAX_POINTS, Math.max(2, bounds.maxPoints));
    const nativeStock = Array.isArray(state.vfCurveDefault) && isValidNativeVfCurve(state.vfCurveDefault, bounds)
      ? state.vfCurveDefault.map((point) => ({ ...point }))
      : null;
    const selection = selectVfCurveEditorCurve(state.vfCurve, nativeStock, bounds);
    vfCurveDefault = nativeStock;
    vfCurveDefaultDisplay = nativeStock ? normalizeVfCurvePoints(nativeStock, bounds, maxPoints) : null;
    vfCurveDraft = normalizeVfCurvePoints(selection.points, bounds, maxPoints);
    vfCurveApplied = vfCurveDraft.map((point) => ({ ...point }));
    vfCurveNativeApplyDraft = null;
    vfCurveDisplaySource = selection.source;
    vfCurveWasApplied = false;
    vfCurveStale = false;
    const battlemage = isBattlemageGpuName(caps.deviceName);
    vfCurveObservedLive = observeVfCurveSnapshot(null, state.vfCurve, bounds, battlemage).points;
    vfCurveObservedStock = nativeStock;
    redrawVfCurveEditor?.();
    updateVfCurveEditorNote?.();
  }
  // Publish the fresh snapshot: a tab/card switch re-renders THIS, never the
  // pre-revert cache.
  ctx.store.set({ state });
  for (const key of new Set([...Object.keys(values), ...controls])) refreshCard(key);
  refreshLockReadout();
  refreshLockEditor();
  updateFloating();
}

function paintSupervise(): void {
  // The general reset shares this window's write block: repaint it whenever
  // the supervised phase opens or settles.
  generalResetPaint?.();
  const host = superviseHost;
  if (!host) return;
  const store = superviseCtx?.store.get() ?? null;
  // The banner speaks only for its ORIGINATING GPU and write generation: a
  // device switch or a later write hides it instead of misattributing it.
  const view = tuningSuperviseView(supervise, Date.now(), store
    ? { deviceId: store.deviceId ?? null, deviceKey: focusedDeviceKey(store), writeGeneration: tuningWriteGeneration }
    : null);
  if (!view.visible) {
    host.hidden = true;
    if (supervisePaintedHost === host) {
      host.replaceChildren();
      supervisePaintedHost = null;
      supervisePaintKey = '';
      superviseTitleNode = null;
      superviseMessageNode = null;
      superviseProgressNode = null;
      superviseProgressFill = null;
    }
    return;
  }
  host.hidden = false;
  // Rebuild only when the STRUCTURE changes (phase, tone, action set); the
  // per-second countdown updates the text nodes in place so the buttons keep
  // their focus and the progress bar keeps its transition.
  const key = [
    view.tone,
    view.title,
    view.validated ? 'validated' : 'unvalidated',
    view.actions.map((action) => action.id + ':' + action.label).join('|'),
    view.progress === null ? 'static' : 'progress',
  ].join('§');
  if (key !== supervisePaintKey || supervisePaintedHost !== host) {
    supervisePaintKey = key;
    supervisePaintedHost = host;
    host.dataset.tone = view.tone;
    host.dataset.validated = view.validated ? 'true' : 'false';
    const title = el('strong', {
      class: 'tuning-supervise-title',
      // The phase is announced; the per-second countdown is not.
      'aria-live': 'polite',
    });
    const message = el('p', { class: 'tuning-supervise-message' });
    const progressFill = el('span', { class: 'tuning-supervise-progress-fill' });
    const progress = view.progress === null ? null : el('div', {
      class: 'tuning-supervise-progress',
      role: 'progressbar',
      'aria-valuemin': '0',
      'aria-valuemax': '100',
    }, [progressFill]);
    host.replaceChildren(
      el('div', { class: 'tuning-supervise-copy' }, [
        title,
        message,
        ...(progress ? [progress] : []),
      ]),
      el('div', { class: 'tuning-supervise-actions' }, view.actions.map((action) => el('button', {
        type: 'button',
        class: 'btn btn-sm ' + (action.tone === 'danger'
          ? 'btn-danger'
          : action.tone === 'primary' ? 'btn-primary' : 'btn-ghost'),
        text: action.label,
        dataset: { supervise: action.id },
        disabled: superviseResetBusy,
        onClick: () => runSuperviseAction(action.id),
      }))),
    );
    superviseTitleNode = title;
    superviseMessageNode = message;
    superviseProgressNode = progress;
    superviseProgressFill = progressFill;
  }
  if (superviseTitleNode) superviseTitleNode.textContent = view.title;
  if (superviseMessageNode) superviseMessageNode.textContent = view.message;
  if (superviseProgressNode) {
    const pct = Math.round((view.progress ?? 0) * 100);
    superviseProgressNode.setAttribute('aria-valuenow', String(pct));
    if (superviseProgressFill) superviseProgressFill.style.width = pct + '%';
  }
}

function stopSuperviseTick(): void {
  if (superviseTick === null) return;
  clearInterval(superviseTick);
  superviseTick = null;
}

/** The countdown ticks only while the window is open; text-only repaints. */
function startSuperviseTick(): void {
  if (superviseTick !== null) return;
  superviseTick = setInterval(() => {
    if (supervise.phase !== 'soaking') {
      stopSuperviseTick();
      return;
    }
    paintSupervise();
  }, 500);
}

/** Toast the settled verdict exactly once, in the tone it deserves. */
function announceSupervise(state: TuningSuperviseState): void {
  const view = tuningSuperviseView(state, Date.now());
  if (state.phase === 'kept') toast('success', view.title, view.message);
  else if (state.phase === 'reverted') toast('warn', view.title, view.message);
  else if (state.phase === 'revert-failed') toast('error', view.title, view.message);
  else if (state.phase === 'unsoaked') toast(state.resetPrompt ? 'error' : 'info', view.title, view.message);
}

/**
 * Retire a SETTLED verdict when a newer write lands.
 *
 * The banner describes the tuple of ITS write generation: once another write
 * (even an apply-only one that opens no window) replaces that tuple, an old
 * "validated" verdict must not keep describing it. A RUNNING window is left
 * alone - it still guards its own tuning.
 */
function retireSettledSupervise(): void {
  // A newer write supersedes any deferred reset for the tuple it replaces.
  superviseAutoResetPending = null;
  if (supervise.phase === 'idle' || supervise.phase === 'soaking') return;
  supervise = idleTuningSupervise();
  paintSupervise();
}

/** Settle the window: repaint, release the write lock, announce the verdict. */
function settleSupervise(state: TuningSuperviseState): void {
  supervise = state;
  stopSuperviseTick();
  paintSupervise();
  updateFloating();
  announceSupervise(state);
  // A settle that PUT THE TUNING BACK (the host's revert to LKG/stock, or the
  // verified manual reset that markTuningSuperviseReset settles here) leaves
  // the cards painted from the pre-window tuple. Re-read the driver and
  // repaint from the hardware - the applied markers are gone with the write.
  if (tuningSuperviseRevertedTuning(state)) void reReadTuningAfterSupervisedRevert(state);
  // A settled FAILED test (a failed host revert, or a non-pass that still
  // offers the reset) is exactly what "Reset to defaults" is for: exercise it
  // ONCE for this write generation instead of only painting a button. The
  // reset keeps every guard (originating deviceId+deviceKey, no other write
  // owner, stock proof before claiming) and is never issued for a run that
  // asked for no recovery (onAbort 'none').
  const resetGeneration = tuningSuperviseAutoResetGeneration(state, superviseAutoResetGeneration);
  if (resetGeneration === null) return;
  if (writeOwner !== null) {
    // The apply that opened this window still owns the write slot (a refused
    // start settles inside it): defer to the release, never reset under it.
    superviseAutoResetPending = state;
    return;
  }
  superviseAutoResetGeneration = resetGeneration;
  void resetSupervisedTuning();
}

/**
 * Start the supervised stress test after a landed, opted-in tuning apply.
 *
 * Bound to the apply's ORIGINATING device and to a fresh generation: every
 * start reply, poll and reset is compared against that binding, so a stale
 * answer can never move a newer window.
 */
async function startSupervisedSoak(deviceId: number, deviceKey: string): Promise<void> {
  const generation = ++superviseGeneration;
  const token = ++supervisePollToken;
  stopSuperviseTick();
  supervise = beginTuningSupervise({
    deviceId, deviceKey, generation,
    // The write that opened this window: a later write retires the verdict.
    writeGeneration: tuningWriteGeneration,
    // The supervised run ASKS the host to restore the last verified tuning on
    // any non-pass; a terminal that reports no revert is then a contract
    // violation, and the banner says so.
    onAbort: 'restore-lkg',
  });
  startSuperviseTick();
  paintSupervise();
  updateFloating();
  if (deviceKey.trim().length === 0) {
    settleSupervise(refuseTuningSupervise(supervise, `this GPU could not be identified for a native ${STABILITY_TEST_NAME}`));
    return;
  }
  const owns = (): boolean => token === supervisePollToken && supervise.generation === generation;
  let started: StabilityRunStatus | null = null;
  try {
    started = await api.stabilityRunStart({
      deviceKey,
      // The Auto Tuning final validation's own cadence and window: the opt-in
      // is literally that 60 s validation applied to the user's manual tuning
      // (the shorter 30 s window let a marginal VRAM tuning pass by luck).
      cadenceMs: AUTO_OC_CADENCE_MS,
      durationSec: AUTO_OC_FINAL_VALIDATION_SEC,
      // One render-integrity readback per submission - the cadence the final
      // validation's combined session uses. The native default (8) gave ~1
      // check/s, which a 1/64-per-check corruption can pass by luck and poison
      // the LKG.
      probeInterval: TUNING_SOAK_PROBE_INTERVAL,
      // The host restores the last verified tuning on any non-pass and clears
      // the manual lease it wrote for this apply when the run passes.
      onAbort: 'restore-lkg',
      validation: true,
      // This supervised window is the same 60 s final validation Auto Tuning
      // runs, so it asks for the autonomous profile too.
      loadProfile: 'autonomous',
    });
  } catch (caught) {
    if (!owns() || supervise.phase !== 'soaking') return;
    const refused = refuseTuningSupervise(supervise, caught);
    // A refused start has NO run to revert, and the write already landed: its
    // settled state offers the verified reset, which settleSupervise exercises
    // once for this write generation (it re-reads and proves stock first).
    settleSupervise(refused);
    return;
  }
  if (!owns() || supervise.phase !== 'soaking') return;
  const runId = typeof started?.runId === 'string' && started.runId.length > 0 ? started.runId : null;
  if (runId === null) {
    settleSupervise(loseTuningSupervise(supervise, `the host did not return a ${STABILITY_TEST_NAME} run id`));
    return;
  }
  // The START reply must name THIS GPU BEFORE its run id is adopted: a reply
  // for another adapter would otherwise be owned here, and "Revert now" would
  // be sent to that run.
  const startedKey = typeof started?.target?.deviceKey === 'string' ? started.target.deviceKey : null;
  if (startedKey !== null && startedKey.length > 0 && startedKey !== deviceKey) {
    settleSupervise(loseTuningSupervise(supervise,
      `the host started this ${STABILITY_TEST_NAME} on a different GPU`));
    return;
  }
  // The start reply is also a status: it names the window the host is really
  // running (`effectiveDurationSec`), which the countdown counts down.
  supervise = attachTuningSuperviseRun(supervise, runId, Date.now(), started?.effectiveDurationSec);
  // ...and a run the host already settled (a refused workload, an immediate
  // not-stressing abort) must not paint a fresh clean-window promise.
  // Receipt-to-receipt timing can include transport latency; it is not an exact host interval.
  const first = advanceTuningSupervise(supervise, started ?? null, performance.now());
  if (first.phase !== 'soaking') {
    settleSupervise(first);
    return;
  }
  supervise = first;
  paintSupervise();
  void pollSupervisedSoak(runId, { deviceId, deviceKey, generation }, token);
}

/** Poll the window's own run until it settles (or the bounded deadline). */
async function pollSupervisedSoak(
  runId: string,
  binding: { deviceId: number; deviceKey: string; generation: number },
  token: number,
): Promise<void> {
  const owns = (): boolean => token === supervisePollToken
    && supervise.phase === 'soaking'
    && supervise.runId === runId;
  let deadline = Date.now() + (TUNING_SOAK_DURATION_SEC + 20) * 1000;
  /**
   * The host's restore can take up to ~20 s AFTER the terminal, so a pending
   * revert is never left to the nominal deadline: it extends the budget every
   * poll until it settles (a slow revert must not read as "unknown").
   */
  const widenForPendingRevert = (): void => {
    if (supervise.revert?.revertState !== 'pending' && supervise.revertRequested !== true) return;
    deadline = Math.max(deadline, Date.now() + TUNING_SOAK_REVERT_GRACE_MS);
  };
  while (Date.now() < deadline) {
    await new Promise<void>((resolve) => { setTimeout(resolve, TUNING_SOAK_POLL_MS); });
    if (!owns()) return;
    widenForPendingRevert();
    let status: StabilityRunStatus | null = null;
    try {
      status = await api.stabilityRunStatus(runId);
    } catch {
      status = null;
    }
    if (!owns()) return;
    // A reply that no longer belongs to this window stops the loop; the window
    // itself is already settled or owned by a newer apply.
    if (!tuningSuperviseAccepts(supervise, runId, binding)) return;
    if (!status) continue;
    // The settling interval is receipt-to-receipt, can include transport latency,
    // and must not be described as an exact host sampling interval.
    const next = advanceTuningSupervise(supervise, status, performance.now());
    if (next === supervise) continue;
    if (next.phase !== 'soaking') {
      settleSupervise(next);
      return;
    }
    supervise = next;
    widenForPendingRevert();
    paintSupervise();
  }
  if (!owns()) return;
  settleSupervise(loseTuningSupervise(supervise, `the host stopped answering this ${STABILITY_TEST_NAME} run`));
}

/** "Revert now": ask the host to end the stress test; its abort policy restores. */
async function requestSuperviseRevert(runId: string): Promise<void> {
  try {
    await api.stabilityRunCancel(runId);
  } catch (caught) {
    if (supervise.runId === runId && supervise.phase === 'soaking') {
      toast('error', 'Revert request failed', caught instanceof Error ? caught.message : String(caught));
    }
    return;
  }
  if (supervise.runId !== runId || supervise.phase !== 'soaking') return;
  supervise = requestTuningSuperviseRevert(supervise);
  paintSupervise();
}

/**
 * Recover a tuning the host did not restore.
 *
 * Bound to the ORIGINATING device (never the focused one) and announced only
 * after ResetResponse.state reads stock - the same read-back gate the profiles
 * page uses before it writes a profile.
 */
async function resetSupervisedTuning(): Promise<void> {
  const target = supervise;
  const deviceId = target.deviceId;
  const offered = target.phase === 'revert-failed'
    || (target.phase === 'unsoaked' && target.resetPrompt);
  if (!offered || deviceId === null || superviseResetBusy || writeOwner !== null) return;
  // The reset acts on the tuple of ITS OWN write generation: a newer write
  // retires this verdict, so a stale Reset button must not reset a newer tuple.
  if (target.writeGeneration !== tuningWriteGeneration) {
    toast('info', 'Reset not needed', 'A newer tuning write replaced the one this reset was offered for.');
    return;
  }
  // The proof needs a PHYSICAL identity; an unidentified adapter can never be
  // proven stock.
  if (target.deviceKey.trim().length === 0) {
    toast('error', 'Reset to defaults not available',
      'This GPU could not be identified, so its stock values cannot be proven.');
    return;
  }
  // The reset is bound to the ORIGINATING device, never to whatever the page
  // has focused now: re-resolve the same physical adapter by id AND key.
  const ctx = superviseCtx;
  const resolveOrigin = () => (ctx?.store.get().devices ?? [])
    .find((row) => row.id === deviceId && row.deviceKey === target.deviceKey) ?? null;
  if (!resolveOrigin()) {
    toast('error', 'Reset to defaults not available',
      'The GPU this tuning was applied to is no longer present. Reconnect it before resetting.');
    return;
  }
  const token = claimTuningWrite('reset', deviceId, target.deviceKey);
  if (token === null) return;
  superviseResetBusy = true;
  paintSupervise();
  try {
    // The capabilities of the SAME physical adapter, read BEFORE the write: a
    // reindexed id or a missing key must never borrow another GPU's defaults.
    const freshCaps = await api.getCapabilities(deviceId).catch(() => null);
    if (!freshCaps || (freshCaps.deviceKey ?? '').length === 0 || freshCaps.deviceKey !== target.deviceKey) {
      throw new Error('the capabilities of this GPU could not be re-read for the stock proof');
    }
    // Re-resolve the origin immediately BEFORE dispatch: the store can move
    // while the caps read was in flight.
    if (!resolveOrigin()) throw new Error('the GPU this tuning was applied to is no longer present');
    const response = await api.resetToDefaults(deviceId);
    const state = response?.state ?? null;
    // A verdict needs the read-back AND a POSITIVE stock proof over every
    // control this GPU exposes (a missing PL/VRAM read or an ACTIVE lock is
    // unproven, not stock).
    const curveSupported = freshCaps.controls?.vfCurve === true;
    if (!state || !resetStockIsProven(state as unknown as Record<string, unknown>, freshCaps, { curve: curveSupported })) {
      toast('error', 'Reset to defaults not verified',
        'The driver did not report stock tuning after the reset. Check each control before the next apply.');
      return;
    }
    // A newer apply owns the page by now: never let this reply touch it.
    if (supervise.generation !== target.generation || supervise.deviceId !== deviceId) return;
    const store = ctx?.store.get() ?? null;
    if (ctx && store && store.deviceId === deviceId && focusedDeviceKey(store) === target.deviceKey) {
      currentState = state;
      ctx.store.set({
        state,
        lastApply: { ok: true, at: Date.now(), detail: 'Reset to defaults (stock verified)' },
      });
    }
    // resetStockIsProven passed above: this proven-stock reset is an
    // allowed clearance for the shared latch store (never a UI-only bypass
    // on a read/refresh/render).
    const wasVfLatched = isVfCleanupLatched(target.deviceKey);
    recordVfVerifiedStockRecovery(target.deviceKey);
    syncVfLatchActive(target.deviceKey);
    supervise = markTuningSuperviseReset(supervise,
      'Reset to defaults verified stock values on this GPU');
    stopSuperviseTick();
    paintSupervise();
    updateFloating();
    // The verified reset ends this window as 'reverted': re-read and repaint
    // the cards from the hardware, clearing the applied markers of the write
    // the reset replaced (the reset reply alone leaves them on screen).
    void reReadTuningAfterSupervisedRevert(supervise);
    toast('success', 'Reset to defaults', wasVfLatched
      ? 'The driver reports stock tuning on this GPU. Stock VF curve applied — VF editing unlocked.'
      : 'The driver reports stock tuning on this GPU.');
  } catch (caught) {
    toast('error', 'Reset to defaults failed', caught instanceof Error ? caught.message : String(caught));
  } finally {
    superviseResetBusy = false;
    releaseTuningWrite(token);
    paintSupervise();
  }
}

function runSuperviseAction(id: TuningSuperviseActionId): void {
  if (id === 'reset') {
    void resetSupervisedTuning();
    return;
  }
  if (id === 'dismiss') {
    supervise = dismissTuningSupervise(supervise);
    paintSupervise();
    return;
  }
  if (supervise.phase !== 'soaking') return;
  if (id === 'cancel') {
    // Closing the banner does NOT release the tuning: the host run keeps
    // guarding it, so Apply stays refused until the window settles.
    supervise = dismissTuningSupervise(supervise);
    paintSupervise();
    toast('info', STABILITY_TEST_NAME + ' continues',
      'The stability test still guards this tuning; Apply stays disabled until it settles.');
    return;
  }
  const runId = supervise.runId;
  if (runId === null) {
    toast('info', STABILITY_TEST_NAME + ' starting', 'Wait for the stability test to start before reverting.');
    return;
  }
  void requestSuperviseRevert(runId);
}

export const tuningPage: Page = {
  id: 'tuning',

  render(container: HTMLElement, ctx: PageContext) {
    const s = ctx.store.get();
    // The supervised window outlives any single render; its reset action uses
    // the shared store, never a captured device selection.
    superviseCtx = ctx;
    // Fan draft edits (mode switch / drag / preset) repaint the fan
    // heading mode + pending dot without a store round trip.
    if (!fanDraftEventWired) {
      fanDraftEventWired = true;
      document.addEventListener('arcpower:fan-draft-changed', () => paintFanHeadingState());
    }
    const caps = s.caps;
    const state = s.state;
    clear(container);
    lastRenderedOcMode = s.ocMode;
    resetPageState(state as DeviceState, caps as Capabilities);

    // Consume any legacy #/fan deep-link so it cannot affect a later render.
    consumeFanViewRequest();

    // The deviceId-null guard runs FIRST: on the no-Intel path both
    // deviceId and caps/state are null, and the honest answer is 'No GPU
    // available.' - never a perpetual 'Loading device capabilities…' (the
    // caps fetch can never land on that path). When a deviceId IS set the
    // caps guard still covers the transient boot window.
    if (s.deviceId === null) {
      container.append(el('p', { class: 'page-subtitle', text: 'No GPU available.' }));
      return;
    }
    if (!caps || !state) {
      container.append(el('p', { class: 'page-subtitle', text: 'Loading device capabilities…' }));
      return;
    }

    // M25: the Advanced (Expert) section is REMOVED - VRAM clock now lives
    // in the main card stack (CONTROL_ORDER) on Battlemage devices.
    vfCurveSupported = tuningVfCurveSupported(caps);
    vfCurveMode = false;
    vfNormalizationMode = VF_NORMALIZATION_DEFAULT_MODE;
    // Segmented-control handles for this render (lock / VF-curve / OC mode):
    // buildCard assigns the lock + VF controls, the mode row assigns the OC
    // control; the presentation/apply paths below sync them via setValue /
    // setDisabled instead of querySelectorAll toggles.
    let lockModeControl: SegmentedControl<'offset' | 'lock'> | null = null;
    let vfModeControl: SegmentedControl<'offset' | 'curve'> | null = null;
    let ocModeControl: SegmentedControl<OcMode> | null = null;
    const curveBounds = caps.vfCurveRange ?? {
      voltageMinV: 0.4, voltageMaxV: 1.5, freqMinMhz: 400, freqMaxMhz: 4300, maxPoints: 32,
    };
    const vfEditorMaxPoints = Math.min(VF_EDITOR_MAX_POINTS, Math.max(2, curveBounds.maxPoints));
    // Keep the driver's STOCK table byte-for-shape in a separate slot. The
    // compact editor may display a lossy ten-point projection, but Battlemage
    // reset must send the native count/order/range unchanged.
    vfCurveDefault = Array.isArray(state.vfCurveDefault)
      && isValidNativeVfCurve(state.vfCurveDefault, curveBounds)
      ? state.vfCurveDefault.map((point) => ({ ...point }))
      : null;
    vfCurveDefaultDisplay = vfCurveDefault
      ? normalizeVfCurvePoints(vfCurveDefault, curveBounds, vfEditorMaxPoints)
      : null;
    // LIVE is the current-curve source. If that read is temporarily
    // unavailable but the independent STOCK read is valid, show STOCK as a
    // labelled reference instead of opening an empty editor. The reference
    // is not treated as current LIVE and cannot be edited or sent to IGCL.
    const initialCurve = selectVfCurveEditorCurve(state.vfCurve, vfCurveDefault, curveBounds);
    vfCurveDisplaySource = initialCurve.source;
    vfCurveDraft = normalizeVfCurvePoints(initialCurve.points, curveBounds, vfEditorMaxPoints);
    vfCurveApplied = vfCurveDraft.map((point) => ({ ...point }));
    if (vfCurveDisplaySource === 'live') vfCurveVerifiedEffective = snapshotVfCurve(vfCurveDraft, curveBounds);
    vfCurveNativeApplyDraft = null;
    vfCurveObservedLive = observeVfCurveSnapshot(null, state.vfCurve, curveBounds, isBattlemageGpuName(caps.deviceName)).points;
    vfCurveObservedStock = observeVfCurveSnapshot(null, state.vfCurveDefault, curveBounds, isBattlemageGpuName(caps.deviceName)).points;
    let vfViewportAnchor = vfCurveObservedLive?.map(point => ({ ...point })) ?? null;
    let vfViewport = vfCurveVoltageViewport(vfViewportAnchor, vfCurveApplied, curveBounds, isBattlemageGpuName(caps.deviceName));
    const updateVfViewport = (live: VfCurvePoint[] | null | undefined): void => {
      if (!vfViewportAnchor && isValidNativeVfCurve(live, curveBounds)) {
        vfViewportAnchor = live!.map(point => ({ ...point }));
      }
      vfViewport = vfCurveVoltageViewport(vfViewportAnchor, live ?? null, curveBounds, isBattlemageGpuName(caps.deviceName));
    };

    // M17e (Run B): the gpuLock-capable freq card's Lock-mode editor element
    // references - created inside buildCard (the freq-card branch), read by
    // setLockMode + the apply path (declared here so the closures resolve).
    let lockVoltageInput: HTMLInputElement | null = null;
    let lockFreqInput: HTMLInputElement | null = null;
    // The card's lock support flag (a card WITHOUT lock support - b580 -
    // shows the offset card with NO toggle; the lock editor + the atomic
    // payload compositions are gated on it).
    const lockSupported = caps.controls.gpuLock === true;

    const controls = supportedScalars(caps);
    // Slider state: start from the driver's current values, snapped to step.
    for (const key of controls) {
      const cur = state[key as keyof DeviceState];
      // Use the exposed UI range, not the raw backend range. This keeps a
      // temporarily hidden negative V-unit driver value from becoming a
      // negative slider draft or readout.
      const exposedRange = cardSliderRange(caps, key) ?? caps.ranges[key];
      values[key] = snapToRange(typeof cur === 'number' ? cur : exposedRange.default, exposedRange);
    }
    // A supervised revert whose driver re-read FAILED left this device's store
    // snapshot stale. Never paint that cache as the hardware state: every
    // control starts unknown, and the retry below replaces it with the read.
    const retrySupervisedRead = supervisedRevertReadFailed !== null
      && supervisedRevertReadFailed.deviceId === s.deviceId
      && supervisedRevertReadFailed.writeGeneration === tuningWriteGeneration
      && (supervisedRevertReadFailed.deviceKey.length === 0
        || supervisedRevertReadFailed.deviceKey === focusedDeviceKey(s));
    // A retry that a newer write retired is dropped, not replayed.
    if (supervisedRevertReadFailed !== null && !retrySupervisedRead) supervisedRevertReadFailed = null;
    if (retrySupervisedRead) {
      currentState = null;
      unknownControls = new Set(controls);
    }

    const stageVfCurveReset = (): boolean => {
      if (applying || !vfCurveSupported || !vfCurveDefault || vfCurveStale || vfCurveRefreshBusy) return false;
      vfCurveNativeApplyDraft = vfCurveDefault.map((point) => ({ ...point }));
      vfCurveRequested = null;
      vfCurveDraft = vfCurveDefaultDisplay
        ? vfCurveDefaultDisplay.map((point) => ({ ...point }))
        : normalizeVfCurvePoints(vfCurveDefault, curveBounds, vfEditorMaxPoints);
      vfCurveWasApplied = false;
      redrawVfCurveEditor?.();
      refreshCard('gpuFreqOffsetMhz');
      updateVfCurveEditorNote?.();
      updateFloating();
      return true;
    };

    const resetAllBtn = el('button', {
      class: 'btn btn-ghost btn-sm',
      text: 'Reset to default',
      onClick: () => {
        if (applying) return;
        if (vfCurveRefreshBusy && vfCurveSupported && vfCurveMode) {
          toast('info', 'VF curve refresh in progress', 'Wait for the driver read to finish before resetting the VF curve.');
          return;
        }
        applied = {};
        for (const key of controls) {
          const range = cardSliderRange(caps, key);
          if (!range) continue;
          values[key] = snapToRange(range.default, range);
          hiddenNegativeControls.delete(key);
          const card = cards.get(key);
          const slider = card?.querySelector<HTMLInputElement>('input[type="range"]');
          if (slider) slider.value = String(values[key]);
        }
        if (vfCurveSupported && vfCurveMode) {
          if (vfCurveStale) {
            toast('info', 'VF curve snapshot is stale', 'Refresh from driver before resetting the VF curve.');
          } else if (vfCurveRefreshBusy) {
            toast('info', 'VF curve refresh in progress', 'Wait for the driver read to finish before resetting the VF curve.');
          } else if (!stageVfCurveReset()) {
            // Do not leave an earlier custom/reset payload attached to a
            // global reset when the driver's current STOCK table is absent.
            vfCurveNativeApplyDraft = null;
            const selection = selectVfCurveEditorCurve(
              currentState?.vfCurve,
              vfCurveDefault ?? currentState?.vfCurveDefault,
              curveBounds,
            );
            vfCurveDisplaySource = selection.source;
            vfCurveDraft = normalizeVfCurvePoints(selection.points, curveBounds, vfEditorMaxPoints);
            vfCurveApplied = vfCurveDraft.map((point) => ({ ...point }));
            vfCurveWasApplied = false;
            redrawVfCurveEditor?.();
            updateVfCurveEditorNote?.();
          }
        }
        for (const key of controls) refreshCard(key);
      },
    });
    // Global Apply: dirty-only, one transaction. It is additive to the
    // per-card buttons and explicitly excludes fan, GPU Lock and Auto Tuning.
    if (controls.length > 0) {
      applyBtn = el('button', {
        class: 'btn btn-primary floating-apply',
        text: FLOATING_APPLY_TEXT,
        hidden: true,
        title: 'Apply the pending power limit, temperature, core/VRAM offsets and VF curve in one transaction. Fan, GPU Lock and Auto Tuning are not included - use their own controls.',
        onClick: () => {
          if (applying) return;
          void apply(ctx);
        },
      });
    }
    pendingSummaryNode = el('span', {
      class: 'tuning-pending-summary',
      text: 'No pending changes',
      'aria-live': 'polite',
    });
    vfLockHintNode = el('span', {
      class: 'vf-lock-hint',
      text: 'Locked until stock is recovered',
      role: 'status',
      hidden: true,
    });
    floatingActionsNode = el('div', { class: 'graphics-general-actions tuning-general-actions is-clean' }, [
      // The opt-in stress test lives here, left of the pending summary, and
      // renders ONLY while a change is pending (the whole bar is hidden when
      // clean and in Lock mode).
      ...(applyBtn ? [buildStressTestOptInToggle() as Node] : []),
      pendingSummaryNode,
      vfLockHintNode,
      ...(applyBtn ? [applyBtn as Node] : []),
      resetAllBtn,
    ]);
    const generalActions = floatingActionsNode;
    const setBusy = (busy: boolean) => {
      // The DOM painter for the CURRENT render; the write OWNER is the
      // authority (applying only mirrors it, and an owner keeps the page busy
      // across a re-render).
      applying = busy || writeOwner !== null;
      vfModeControl?.setDisabled(busy);
      // M9: the per-card Apply buttons share the busy state (disabled while
      // any apply is in flight - the same reentry guard as the floating one).
      for (const b of chipApplyNodes.values()) b.disabled = busy;
      resetAllBtn.disabled = busy;
      generalResetPaint?.();
      redrawVfCurveEditor?.();
      updateVfCurveEditorNote?.();
      refreshCard('gpuFreqOffsetMhz');
      updateFloating();
    };
    // The claim/release paths paint through THIS render's setBusy.
    busyUi = setBusy;
    applying = writeOwner !== null;

    const drawVfCurve = (svg: SVGSVGElement): void => {
      if (vfRequestedOverlayActive() && vfCurveDisplaySource === 'draft' && vfCurveDraft.length > 0) {
        // Editing after a normalized adopt: solid is the user's unapplied
        // draft edits; dashed stays the display-only requested overlay.
        renderVfCurvePlot(svg, vfCurveDraft, vfViewport, curveBounds, 'draft', vfCurveRequested);
      } else if (vfRequestedOverlayActive()) {
        renderVfCurvePlot(svg, vfCurveVerifiedEffective!, vfViewport, curveBounds, 'live', vfCurveRequested);
      } else {
        renderVfCurvePlot(svg, vfCurveDraft, vfViewport, curveBounds, vfCurveDisplaySource);
      }
    };

    const buildVfCurveEditor = (): HTMLElement => {
      const host = el('div', { class: 'vf-curve-editor', hidden: !vfCurveMode });
      const svg = svgEl('svg', { class: 'vf-curve-svg', role: 'img', 'aria-label': 'Voltage-frequency curve editor' });
      const dotsLayer = el('div', { class: 'vf-curve-dots' });
      const plot = el('div', { class: 'vf-curve-plot-host' }, [svg, dotsLayer]);
      const freqMid = Math.round((curveBounds.freqMaxMhz + curveBounds.freqMinMhz) / 2);
      const stage = el('div', { class: 'vf-curve-stage', 'aria-label': 'Voltage-frequency curve grid' }, [
        el('div', { class: 'vf-curve-y-axis', 'aria-hidden': 'true' }, [
          el('span', { text: `${Math.round(curveBounds.freqMaxMhz)} MHz` }),
          el('span', { text: `${freqMid} MHz` }),
          el('span', { text: `${Math.round(curveBounds.freqMinMhz)} MHz` }),
        ]),
        plot,
      ]);
      let hoverReadout: HTMLElement | null = null;
      let readoutVisible = false;
      let dragActive = false;
      let dragMoved = false;
      let editingIdx: number | null = null;
      let selectedIdx = Math.max(0, vfCurveDraft.length - 1);
      let readoutIdx = selectedIdx;
      let pointerInsideReadout = false;
      let committingText = false;
      const readoutContains = (node: EventTarget | null): boolean => {
        if (!hoverReadout || !node || !(node instanceof Node)) return false;
        return node === hoverReadout || hoverReadout.contains(node);
      };
      const showReadout = (index: number, editable: boolean): void => {
        const point = vfCurveDraft[index];
        if (!hoverReadout || !point) return;
        readoutIdx = index;
        selectedIdx = index;
        dotsLayer.querySelectorAll<HTMLElement>('.vf-curve-dot').forEach((dot, dotIndex) => {
          dot.classList.toggle('vf-curve-dot-selected', dotIndex === index);
        });
        const canEdit = editable && canEditVfCurve();
        hoverReadout.classList.toggle('vf-curve-readout-editing', canEdit);
        const label = hoverReadout.querySelector<HTMLElement>('.vf-curve-readout-label');
        const voltageInput = hoverReadout.querySelector<HTMLInputElement>('input[data-readout-field="voltage"]');
        const frequencyInput = hoverReadout.querySelector<HTMLInputElement>('input[data-readout-field="frequency"]');
        const textFocused = committingText || hoverReadout.contains(document.activeElement);
        if (label && !textFocused) {
          const sourcePrefix = vfCurveDisplaySource === 'stock-reference' ? 'STOCK reference · ' : '';
          label.textContent = `${sourcePrefix}${vfCurvePointLabel(point, index, vfViewportAnchor?.[0]?.voltageV)}`;
        }
        if (voltageInput && document.activeElement !== voltageInput) voltageInput.value = String(vfVoltageMv(point.voltageV));
        if (frequencyInput && document.activeElement !== frequencyInput) frequencyInput.value = String(Math.round(point.freqMhz));
        if (voltageInput) voltageInput.readOnly = !canEditVfCurve();
        if (frequencyInput) frequencyInput.readOnly = !canEditVfCurve();
        hoverReadout.dataset['idx'] = String(index);
        const xPct = ((point.voltageV - vfViewport.voltageMinV) / (vfViewport.voltageMaxV - vfViewport.voltageMinV)) * 100;
        const yPct = 100 - ((point.freqMhz - curveBounds.freqMinMhz) / (curveBounds.freqMaxMhz - curveBounds.freqMinMhz)) * 100;
        hoverReadout.hidden = false;
        // Keep the text editor anchored while typing or committing a value.
        if (textFocused) {
          readoutVisible = true;
          return;
        }
        const layerRect = dotsLayer.getBoundingClientRect();
        if (layerRect.width > 0 && layerRect.height > 0) {
          const box = hoverReadout.getBoundingClientRect();
          const dotX = (layerRect.width * xPct) / 100;
          const dotY = (layerRect.height * yPct) / 100;
          const below = dotY - 8 - box.height < 0 && dotY + 10 + box.height <= layerRect.height;
          hoverReadout.classList.toggle('vf-curve-readout-below', below);
          hoverReadout.style.left = `${Math.min(Math.max(box.width / 2, dotX), layerRect.width - box.width / 2)}px`;
          hoverReadout.style.top = `${dotY}px`;
        } else {
          hoverReadout.classList.remove('vf-curve-readout-below');
          hoverReadout.style.left = `${xPct}%`;
          hoverReadout.style.top = `${yPct}%`;
        }
        readoutVisible = true;
      };
      const hideReadout = (): void => {
        if (hoverReadout) hoverReadout.hidden = true;
        readoutVisible = false;
        pointerInsideReadout = false;
      };
      const stopEditing = (): void => {
        editingIdx = null;
        activeVfEditingCleanup?.();
        activeVfEditingCleanup = null;
      };
      const startEditing = (index: number): void => {
        if (!canEditVfCurve()) return;
        activeVfEditingCleanup?.();
        editingIdx = index;
        const guard = (event: PointerEvent): void => {
          if (event.target instanceof Element && event.target.closest('.vf-curve-dots')) return;
          stopEditing();
          hideReadout();
        };
        document.addEventListener('pointerdown', guard);
        activeVfEditingCleanup = () => document.removeEventListener('pointerdown', guard);
        showReadout(index, true);
      };
      const resetReadout = (): void => {
        dragActive = false;
        dragMoved = false;
        stopEditing();
        hideReadout();
      };
      // Commit text-field edits only after the user finishes the value. The
      // old oninput path clamped every keystroke and then wrote the clamped
      // value back into the field, so deleting/retyping a number made the
      // point jump and made multi-digit values nearly impossible to enter.
      const onEditPoint = (index: number, raw: number, input: HTMLInputElement, field: 'voltage' | 'frequency'): void => {
        if (!canEditVfCurve()) return;
        const editorPosition = hoverReadout?.getBoundingClientRect();
        if (input.value.trim() === '' || !Number.isFinite(raw)) {
          const point = vfCurveDraft[index];
          if (point) input.value = String(field === 'voltage' ? vfVoltageMv(point.voltageV) : Math.round(point.freqMhz));
          showReadout(index, true);
          return;
        }
        const point = vfCurveDraft[index];
        if (!point) return;
        const nextVoltage = field === 'voltage' ? raw / 1000 : point.voltageV;
        const nextFrequency = field === 'frequency' ? raw : point.freqMhz;
        vfCurveNativeApplyDraft = null;
        vfCurveDraft = moveVfPoint(vfCurveDraft, index, nextVoltage, nextFrequency, curveBounds,
          vfCurveDefault?.length === vfCurveDraft.length && hasLinkedVfTerminalPlateau(vfCurveDefault, curveBounds, isBattlemageGpuName(caps.deviceName)));
        vfCurveDisplaySource = 'draft';
        // Redraw both the line and the point together. Updating only the dot
        // left the SVG curve behind, which made a valid edit look broken.
        selectedIdx = index;
        readoutIdx = index;
        committingText = true;
        try {
          redraw();
        } finally {
          committingText = false;
        }
        // A completed edit displays the exact accepted value while retaining
        // the same input, focus and click target.
        const accepted = vfCurveDraft[index];
        if (accepted) input.value = String(field === 'voltage' ? vfVoltageMv(accepted.voltageV) : Math.round(accepted.freqMhz));
        updateVfCurveEditorNote?.();
        refreshChip('gpuFreqOffsetMhz');
        
        // Pending-status text can also change the card's layout. Preserve the
        // editor's screen position so the next field remains under the pointer.
        if (hoverReadout && editorPosition) {
          const currentPosition = hoverReadout.getBoundingClientRect();
          hoverReadout.style.left = `${parseFloat(hoverReadout.style.left) + editorPosition.left - currentPosition.left}px`;
          hoverReadout.style.top = `${parseFloat(hoverReadout.style.top) + editorPosition.top - currentPosition.top}px`;
        }
      };
      const renderDots = (): void => {
        const focusedDotIdx = dotsLayer.contains(document.activeElement)
          ? Number((document.activeElement as HTMLElement).dataset['idx'] ?? -1) : null;
        dotsLayer.querySelectorAll('.vf-curve-dot').forEach((dot) => dot.remove());
        vfCurveDraft.forEach((point, index) => {
          const xPct = ((point.voltageV - vfViewport.voltageMinV) / (vfViewport.voltageMaxV - vfViewport.voltageMinV)) * 100;
          const yPct = 100 - ((point.freqMhz - curveBounds.freqMinMhz) / (curveBounds.freqMaxMhz - curveBounds.freqMinMhz)) * 100;
          const dot = el('div', {
            class: `vf-curve-dot${index === selectedIdx ? ' vf-curve-dot-selected' : ''}${vfCurveDisplaySource === 'stock-reference' ? ' vf-curve-dot-reference' : ''}${vfCurveStale ? ' vf-curve-dot-reference' : ''}`,
            role: vfCurveDisplaySource === 'stock-reference' || vfCurveStale ? 'img' : 'button',
            tabindex: vfCurveDisplaySource === 'stock-reference' || vfCurveStale ? '-1' : '0',
            'aria-label': `${vfCurveStale ? 'Stale snapshot point' : vfCurveDisplaySource === 'stock-reference' ? 'STOCK reference point' : 'Point'} ${index + 1}: ${vfCurvePointLabel(point, index, vfViewportAnchor?.[0]?.voltageV)}`,
            dataset: { idx: String(index) },
          });
          dot.style.left = `${xPct}%`;
          dot.style.top = `${yPct}%`;
          dot.addEventListener('pointerover', () => {
            if (editingIdx === null) showReadout(index, false);
          });
          dot.addEventListener('pointerout', (event: PointerEvent) => {
            if (dragActive || editingIdx !== null) return;
            if (readoutContains(event.relatedTarget) || pointerInsideReadout) return;
            hideReadout();
          });
          dot.addEventListener('keydown', (event: KeyboardEvent) => {
            if (!canEditVfCurve()) return;
            const point = vfCurveDraft[index];
            if (!point) return;
            if (event.key === 'Enter') {
              event.preventDefault();
              startEditing(index);
              hoverReadout?.querySelector<HTMLInputElement>('input[data-readout-field="voltage"]')?.focus();
              return;
            }
            const voltStepV = curveBounds.voltageStepV && curveBounds.voltageStepV > 0 ? curveBounds.voltageStepV : 0.01;
            let voltage = point.voltageV;
            let frequency = point.freqMhz;
            if (event.key === 'ArrowUp') frequency += 1;
            else if (event.key === 'ArrowDown') frequency -= 1;
            else if (event.key === 'ArrowRight') voltage += voltStepV;
            else if (event.key === 'ArrowLeft') voltage -= voltStepV;
            else return;
            event.preventDefault();
            const linkPlateau = vfCurveDefault?.length === vfCurveDraft.length
              && hasLinkedVfTerminalPlateau(vfCurveDefault, curveBounds, isBattlemageGpuName(caps.deviceName));
            vfCurveNativeApplyDraft = null;
            vfCurveDraft = moveVfPoint(vfCurveDraft, index, voltage, frequency, curveBounds, linkPlateau);
            vfCurveDisplaySource = 'draft';
            selectedIdx = index;
            readoutIdx = index;
            redraw();
            updateVfCurveEditorNote?.();
            refreshChip('gpuFreqOffsetMhz');
            showReadout(index, true);
          });
          dot.addEventListener('pointerdown', (event: PointerEvent) => {
            // Commit to the old point before the selected index changes.
            const focusedInput = document.activeElement;
            if (focusedInput instanceof HTMLInputElement && readoutContains(focusedInput)) {
              focusedInput.dispatchEvent(new Event('change', { bubbles: true }));
              focusedInput.blur();
            }
            event.preventDefault();
            if (!canEditVfCurve()) {
              showReadout(index, false);
              return;
            }
            vfCurveDraft = normalizeVfCurvePoints(vfCurveDraft, curveBounds, vfEditorMaxPoints);
            selectedIdx = index;
            readoutIdx = index;
            dragActive = true;
            dragMoved = false;
            const startX = event.clientX;
            const startY = event.clientY;
            readoutVisible = true;
            showReadout(index, false);
            const rect = plot.getBoundingClientRect();
            const onMove = (moveEvent: PointerEvent): void => {
              if (!canEditVfCurve()) return;
              if (!dragMoved && (Math.abs(moveEvent.clientX - startX) > 4 || Math.abs(moveEvent.clientY - startY) > 4)) dragMoved = true;
              if (!dragMoved || !rect.width || !rect.height) return;
              const xPct = Math.min(100, Math.max(0, ((moveEvent.clientX - rect.left) / rect.width) * 100));
              const yPct = Math.min(100, Math.max(0, ((moveEvent.clientY - rect.top) / rect.height) * 100));
              const voltage = vfViewport.voltageMinV + (xPct / 100) * (vfViewport.voltageMaxV - vfViewport.voltageMinV);
              const frequency = curveBounds.freqMaxMhz - (yPct / 100) * (curveBounds.freqMaxMhz - curveBounds.freqMinMhz);
              vfCurveNativeApplyDraft = null;
              vfCurveDraft = moveVfPoint(vfCurveDraft, index, voltage, frequency, curveBounds,
                vfCurveDefault?.length === vfCurveDraft.length && hasLinkedVfTerminalPlateau(vfCurveDefault, curveBounds, isBattlemageGpuName(caps.deviceName)));
              vfCurveDisplaySource = 'draft';
              redraw();
              updateVfCurveEditorNote?.();
              refreshChip('gpuFreqOffsetMhz');
              
            };
            const onUp = (): void => {
              window.removeEventListener('pointermove', onMove);
              window.removeEventListener('pointerup', onUp);
              dragActive = false;
              if (dragMoved) {
                hideReadout();
                stopEditing();
              } else {
                startEditing(index);
              }
            };
            window.addEventListener('pointermove', onMove);
            window.addEventListener('pointerup', onUp);
          });
          dotsLayer.append(dot);
        });
        if (focusedDotIdx !== null && focusedDotIdx >= 0) {
          dotsLayer.querySelector<HTMLElement>(`.vf-curve-dot[data-idx="${focusedDotIdx}"]`)?.focus({ preventScroll: true });
        }
        if (!hoverReadout) {
          hoverReadout = el('div', { class: 'vf-curve-readout', hidden: true }, [
          el('span', { class: 'vf-curve-readout-label' }),
          el('div', { class: 'vf-curve-readout-fields' }, [
            el('label', { class: 'vf-curve-readout-field' }, [
              el('span', { class: 'vf-curve-readout-field-label', text: 'Voltage (mV)' }),
              el('input', {
                type: 'number',
                class: 'vf-curve-readout-input',
                dataset: { readoutField: 'voltage' },
                min: vfVoltageMv(curveBounds.voltageMinV),
                max: vfVoltageMv(curveBounds.voltageMaxV),
                step: Math.max(1, Math.round((curveBounds.voltageStepV ?? 0.001) * 1000)),
                onchange: (event: Event) => onEditPoint(Number(hoverReadout?.dataset['idx'] ?? 0), Number((event.target as HTMLInputElement).value), event.target as HTMLInputElement, 'voltage'),
                'aria-label': 'Voltage in millivolts',
              }),
            ]),
            el('label', { class: 'vf-curve-readout-field' }, [
              el('span', { class: 'vf-curve-readout-field-label', text: 'Frequency (MHz)' }),
              el('input', {
                type: 'number',
                class: 'vf-curve-readout-input',
                dataset: { readoutField: 'frequency' },
                min: Math.round(curveBounds.freqMinMhz),
                max: Math.round(curveBounds.freqMaxMhz),
                // IGS exposes 1 MHz point-edit granularity even when IGCL's
                // advertised writer step is coarser; the driver normalizes
                // a submitted curve and the stable read-back gate verifies it.
                step: 1,
                onchange: (event: Event) => onEditPoint(Number(hoverReadout?.dataset['idx'] ?? 0), Number((event.target as HTMLInputElement).value), event.target as HTMLInputElement, 'frequency'),
              }),
            ]),
          ]),
        ]);
        hoverReadout.addEventListener('pointerenter', () => { pointerInsideReadout = true; });
        hoverReadout.addEventListener('pointerleave', () => {
          pointerInsideReadout = false;
          if (editingIdx === null && !hoverReadout?.contains(document.activeElement)) hideReadout();
        });
        hoverReadout.addEventListener('focusout', (event: FocusEvent) => {
          if (readoutContains(event.relatedTarget) || pointerInsideReadout || editingIdx !== null) return;
          hideReadout();
        });
        hoverReadout.addEventListener('keydown', (event: KeyboardEvent) => {
          if (event.key !== 'Enter' || !(event.target instanceof HTMLInputElement)) return;
          event.preventDefault();
          event.target.dispatchEvent(new Event('change', { bubbles: true }));
        });
        dotsLayer.append(hoverReadout);
        }
        if (readoutVisible) showReadout(editingIdx ?? readoutIdx, editingIdx !== null);
      };
      const pointCountNode = el('span', { class: 'chip', text: `${vfCurveDraft.length} driver points` });
      const addPointButton = el('button', {
        class: 'btn btn-ghost btn-sm',
        text: 'Add point',
        title: 'The driver requires the current number of voltage points.',
        disabled: true,
      });
      const removePointButton = el('button', {
        class: 'btn btn-ghost btn-sm',
        text: 'Remove point',
        title: 'The driver requires the current number of voltage points.',
        disabled: true,
      });
      const redraw = (): void => {
        pointCountNode.textContent = vfCurveDisplaySource === 'stock-reference'
          ? `${vfCurveDraft.length} STOCK reference points`
          : vfCurveDisplaySource === 'draft-unverified'
            ? `${vfCurveDraft.length} unverified draft points`
            : `${vfCurveDraft.length} driver points`;
        host.classList.toggle('vf-curve-stock-reference', vfCurveDisplaySource === 'stock-reference');
        // The simplified Battlemage table is a driver-owned native shape:
        // changing its count creates a payload the write API refuses.
        addPointButton.disabled = true;
        removePointButton.disabled = true;
        drawVfCurve(svg);
        host.querySelectorAll<HTMLElement>('.vf-curve-axis span').forEach((label, index) => {
          const edge = index === 0 ? vfViewport.voltageMinV : vfViewport.voltageMaxV;
          const ref = vfViewportAnchor?.[0]?.voltageV;
          const rel = ref !== undefined ? Math.round((edge - ref) * 1000) : null;
          label.textContent = rel !== null ? `Δ${rel > 0 ? '+' : ''}${rel} mV` : `${vfVoltageMv(edge)} mV`;
        });
        renderDots();
        updateVfCurveEditorNote?.();
      };
      redrawVfCurveEditor = redraw;
      redraw();
      const vfRuntimeRefusal = caps.controlStatus?.vfCurve?.state === 'runtime-refused'
        ? caps.controlStatus.vfCurve.reason
        : null;
      const vfProbeNote = vfRuntimeRefusal
        ? ` The initial IGCL curve-read probe was refused: ${vfRuntimeRefusal}. Applying performs fresh stable curve checks before any write.`
        : '';
      // Keep the instructions and everything above the chart independent of
      // draft/read-back status so editing cannot move the plotting surface.
      const curveHelpLead = el('p', { class: 'vf-curve-help-lead', text: `Hover a point for values; click to edit voltage or frequency. Voltage ${vfVoltageMv(curveBounds.voltageMinV)}–${vfVoltageMv(curveBounds.voltageMaxV)} mV · frequency ${Math.round(curveBounds.freqMinMhz)}–${Math.round(curveBounds.freqMaxMhz)} MHz.` });
      const curveHelpNode = el('div', { class: 'card-note vf-curve-help' }, [
        curveHelpLead,
        el('ul', { class: 'vf-curve-help-constraints', 'aria-label': 'Curve apply constraints' }, [
          el('li', { text: 'point count fixed' }),
          el('li', { text: 'zero offsets required' }),
          el('li', { text: 'no curve + offsets together' }),
        ]),
      ]);
      if (hasLinkedVfTerminalPlateau(vfCurveDefault, curveBounds, isBattlemageGpuName(caps.deviceName))) {
        curveHelpLead.textContent += ' The final two points share a linked frequency plateau: editing either frequency moves both points.';
      }
      const curveNoteNode = el('p', { class: 'card-note vf-curve-status', role: 'status' });
      const vfNormalizationStatusId = 'vf-normalization-status';
      const vfNormalizationStatusNode = el('p', {
        class: 'card-note vf-normalization-status', role: 'status', id: vfNormalizationStatusId,
        text: vfNormalizationHelpText(vfNormalizationMode),
      });
      const boundedNormalizationRadio = el('input', {
        type: 'radio', name: 'vf-normalization-mode', value: 'bounded',
        'aria-describedby': vfNormalizationStatusId,
      });
      const strictNormalizationRadio = el('input', {
        type: 'radio', name: 'vf-normalization-mode', value: 'strict',
        'aria-describedby': vfNormalizationStatusId,
      });
      const adaptiveNormalizationRadio = el('input', {
        type: 'radio', name: 'vf-normalization-mode', value: 'adaptive',
        'aria-describedby': vfNormalizationStatusId,
      });
      boundedNormalizationRadio.checked = vfNormalizationMode === 'bounded';
      strictNormalizationRadio.checked = vfNormalizationMode === 'strict';
      adaptiveNormalizationRadio.checked = vfNormalizationMode === 'adaptive';
      const onVfNormalizationMode = (mode: VfNormalizationMode) => (): void => {
        vfNormalizationMode = mode;
        vfNormalizationStatusNode.textContent = vfNormalizationHelpText(mode);
        updateVfCurveEditorNote?.();
      };
      boundedNormalizationRadio.addEventListener('change', onVfNormalizationMode('bounded'));
      strictNormalizationRadio.addEventListener('change', onVfNormalizationMode('strict'));
      adaptiveNormalizationRadio.addEventListener('change', onVfNormalizationMode('adaptive'));
      const vfLatchModeNote = el('p', {
        class: 'card-note vf-latch-mode-note', role: 'status', hidden: true,
        text: "Bounded / Adaptive doesn't unlock VF while cleanup is pending.",
      });
      const vfNormalizationGroup = el('fieldset', { class: 'vf-normalization-group' }, [
        el('legend', { text: 'Normalization' }),
        el('label', { class: 'vf-normalization-option' }, [
          boundedNormalizationRadio,
          el('span', { class: 'vf-normalization-name', text: 'Bounded' }),
          el('span', { class: 'vf-normalization-subtitle', text: VF_NORMALIZATION_BOUNDED_SUBTITLE }),
        ]),
        el('label', { class: 'vf-normalization-option' }, [
          strictNormalizationRadio,
          el('span', { class: 'vf-normalization-name', text: 'Strict' }),
          el('span', { class: 'vf-normalization-subtitle', text: VF_NORMALIZATION_STRICT_SUBTITLE }),
        ]),
        el('label', { class: 'vf-normalization-option' }, [
          adaptiveNormalizationRadio,
          el('span', { class: 'vf-normalization-name', text: 'Adaptive' }),
          el('span', { class: 'vf-normalization-subtitle', text: VF_NORMALIZATION_ADAPTIVE_SUBTITLE }),
        ]),
        vfNormalizationStatusNode,
        vfLatchModeNote,
      ]);
      const vfLatchTitleNode = el('span', { class: 'vf-latch-title', text: 'VF cleanup pending — custom curve locked' });
      const vfLatchBodyNode = el('span', {
        class: 'vf-latch-body',
        text: "Arc Power is waiting for a verified stock recovery. Your draft is kept, but Apply won't write a custom curve.",
      });
      const vfLatchStageButton = el('button', {
        class: 'btn btn-ghost btn-sm',
        text: 'Stage stock recovery',
        onClick: () => { resetAllBtn.click(); updateVfCurveEditorNote?.(); updateFloating(); },
      });
      const vfLatchBannerNode = el('div', { class: 'vf-latch-banner', hidden: true }, [
        el('span', { class: 'vf-latch-text' }, [vfLatchTitleNode, vfLatchBodyNode]),
        vfLatchStageButton,
      ]);
      let refreshOriginNote = '';
      const refreshCurveButton = el('button', {
        class: 'btn btn-ghost btn-sm',
        text: 'Refresh from driver',
        title: 'Read the current LIVE and STOCK curves. This is unavailable while the curve editor has an unapplied draft.',
        disabled: vfCurveDirty(),
      });
      const discardCurveButton = el('button', {
        class: 'btn btn-ghost btn-sm',
        text: 'Discard draft and refresh',
        title: 'Discard pending VF edits and read the latest driver curves.',
        hidden: true,
      });
      const useEffectiveButton = el('button', {
        class: 'btn btn-ghost btn-sm',
        text: 'Clear requested overlay',
        title: 'Clear the dashed requested overlay. The verified effective curve is already your clean draft.',
        hidden: true,
      });
    const refreshCurveFromDriver = async (): Promise<void> => {
        if (vfCurveDirty()) {
          toast('info', 'VF curve draft kept', 'Apply or discard the pending curve change before refreshing from the driver.');
          return;
        }
        if (applying || vfCurveRefreshBusy || !caps.vfCurveRange) return;
        const initial = ctx.store.get();
        const deviceId = initial.deviceId;
        if (deviceId === null) return;
        const requestedDeviceKey = initial.devices.find((device) => device.id === deviceId)?.deviceKey ?? null;
        const requestedPageGeneration = vfCurvePageGeneration;
        const refreshContextIsCurrent = (): boolean => {
          const current = ctx.store.get();
          const currentDeviceKey = current.devices.find((device) => device.id === current.deviceId)?.deviceKey ?? null;
          return vfCurveEditorContextIsCurrent(deviceId, current.deviceId, requestedDeviceKey,
            currentDeviceKey, currentPage() === 'tuning', requestedPageGeneration, vfCurvePageGeneration);
        };
        const refreshGeneration = ++vfCurveRefreshGeneration;
        vfCurveRefreshBusy = true;
        refreshCurveButton.disabled = true;
        refreshCurveButton.textContent = 'Reading…';
        refreshCard('gpuFreqOffsetMhz');
        
        updateVfCurveEditorNote?.();
        try {
          const fresh = await api.getCurrentSettings(deviceId);
          if (!refreshContextIsCurrent()) return;
          const latest = ctx.store.get();
          const currentDeviceKey = latest.devices.find((device) => device.id === latest.deviceId)?.deviceKey ?? null;
          if (!shouldCommitVfCurveRefresh(
            deviceId,
            latest.deviceId,
            requestedDeviceKey,
            currentDeviceKey,
            vfCurveDirty(),
            refreshGeneration,
            vfCurveRefreshGeneration,
          )) {
            if (latest.deviceId === deviceId && currentDeviceKey === requestedDeviceKey && vfCurveDirty()) {
              toast('info', 'VF curve draft kept', 'The curve changed while the driver read was in progress, so the refresh result was discarded.');
            }
            return;
          }
          const nativeStock = Array.isArray(fresh?.vfCurveDefault)
            && isValidNativeVfCurve(fresh.vfCurveDefault, caps.vfCurveRange)
            ? fresh.vfCurveDefault.map((point) => ({ ...point }))
            : null;
          const liveValid = Array.isArray(fresh?.vfCurve)
            && isValidNativeVfCurve(fresh.vfCurve, caps.vfCurveRange);
          if (!liveValid) {
            toast('error', 'VF curve refresh failed', 'The driver did not return a valid LIVE curve. The displayed snapshot was kept unchanged.');
            return;
          }
          const maxPoints = Math.min(VF_EDITOR_MAX_POINTS, caps.vfCurveRange.maxPoints);
          const originShift = vfCurveVoltageOriginShiftMv(vfCurveApplied, fresh.vfCurve,
            caps.vfCurveRange, isBattlemageGpuName(caps.deviceName));
          const liveChanged = observeVfCurveSnapshot(vfCurveApplied, fresh.vfCurve,
            caps.vfCurveRange, isBattlemageGpuName(caps.deviceName)).changed;
          refreshOriginNote = originShift !== null && originShift !== 0
            ? ` The driver changed its voltage reference by ${originShift > 0 ? '+' : ''}${originShift} mV. Frequencies and relative curve spacing are unchanged; this chart shows the new driver coordinates.`
            : '';
          vfCurveDefault = nativeStock;
          updateVfViewport(fresh.vfCurve);
          vfCurveDefaultDisplay = nativeStock
            ? normalizeVfCurvePoints(nativeStock, caps.vfCurveRange, maxPoints)
            : null;
          const selection = selectVfCurveEditorCurve(fresh.vfCurve, nativeStock, caps.vfCurveRange);
          vfCurveDraft = normalizeVfCurvePoints(selection.points, caps.vfCurveRange, maxPoints);
          vfCurveApplied = vfCurveDraft.map((point) => ({ ...point }));
          vfCurveNativeApplyDraft = null;
          vfCurveRequested = null;
          vfCurveDisplaySource = selection.source;
          vfCurveWasApplied = selection.source === 'live';
          vfCurveStale = false;
          vfCurveObservedLive = observeVfCurveSnapshot(null, fresh.vfCurve, caps.vfCurveRange, isBattlemageGpuName(caps.deviceName)).points;
          if (selection.source === 'live') vfCurveVerifiedEffective = snapshotVfCurve(fresh.vfCurve, caps.vfCurveRange);
          vfCurveObservedStock = nativeStock;
          // Refresh the store's VF fields too, so the next scalar-only state
          // update does not compare this fresh chart against an older stored
          // curve and immediately mark it stale again. Scalar editor drafts
          // live separately in `values`, so keep the current scalar state.
          const refreshedState = {
            ...(latest.state ?? currentState ?? fresh),
            vfCurve: fresh.vfCurve,
            vfCurveDefault: fresh.vfCurveDefault,
          };
          currentState = refreshedState;
          unknownControls = new Set<string>();
          ctx.store.set({ state: refreshedState });
          redrawVfCurveEditor?.();
          refreshCard('gpuFreqOffsetMhz');
          
          if (liveChanged) toast('success', 'VF curve refreshed', nativeStock
            ? 'The editor now shows the latest LIVE curve and STOCK reset reference.'
            : 'The editor now shows the latest LIVE curve. The driver did not provide a STOCK reset reference.');
        } catch (error) {
          if (!refreshContextIsCurrent()) return;
          const detail = error instanceof Error ? error.message : String(error);
          toast('error', 'VF curve refresh failed', detail);
        } finally {
          if (refreshContextIsCurrent() && refreshGeneration === vfCurveRefreshGeneration) {
            vfCurveRefreshBusy = false;
            refreshCurveButton.textContent = 'Refresh from driver';
            refreshCurveButton.disabled = vfCurveDirty();
            refreshCard('gpuFreqOffsetMhz');
            
            updateVfCurveEditorNote?.();
          }
        }
      };
      refreshCurveButton.addEventListener('click', () => void refreshCurveFromDriver());
      discardCurveButton.addEventListener('click', () => {
        if (applying || !vfCurveDirty() || vfCurveRefreshBusy) return;
        const discarded = discardVfCurveDraft(vfCurveApplied);
        vfCurveDraft = discarded.draft;
        vfCurveNativeApplyDraft = discarded.nativeApplyDraft;
        vfCurveRequested = null;
        redrawVfCurveEditor?.();
        refreshCard('gpuFreqOffsetMhz');
        updateVfCurveEditorNote?.();
        updateFloating();
        void refreshCurveFromDriver();
      });
      useEffectiveButton.addEventListener('click', () => {
        if (applying || vfCurveRefreshBusy || !vfCurveVerifiedEffective) return;
        // MD4: clearing the overlay only clears the overlay. The verified
        // effective curve already became the clean draft at adopt time,
        // so cleanliness never depends on this button and any later
        // draft edits are left untouched.
        vfCurveRequested = null;
        redrawVfCurveEditor?.();
        updateVfCurveEditorNote?.();
        refreshCard('gpuFreqOffsetMhz');
      });
      const updateNote = (): void => {
        const latchedNow = syncVfLatchActive(caps.deviceKey ?? null);
        const stagedStock = vfCurveNativeApplyDraft !== null;
        vfLatchBannerNode.hidden = !latchedNow;
        vfLatchModeNote.hidden = !latchedNow;
        if (latchedNow && stagedStock) {
          vfLatchTitleNode.textContent = 'Stock curve staged — not written yet';
          vfLatchBodyNode.textContent = 'Nothing has been written to the GPU. Press “Apply stock curve” to confirm writing stock.';
          vfLatchStageButton.textContent = 'Stock staged';
          vfLatchStageButton.disabled = true;
        } else if (latchedNow) {
          vfLatchTitleNode.textContent = 'VF cleanup pending — custom curve locked';
          vfLatchBodyNode.textContent = "Arc Power is waiting for a verified stock recovery. Your draft is kept, but Apply won't write a custom curve.";
          vfLatchStageButton.textContent = 'Stage stock recovery';
          vfLatchStageButton.disabled = applying || vfCurveStale || vfCurveRefreshBusy;
        }
        const normalizationDisabled = vfNormalizationInputsDisabled({
          applying, stale: vfCurveStale, refreshBusy: vfCurveRefreshBusy, applyPending: vfCurveApplyPending,
        });
        boundedNormalizationRadio.disabled = normalizationDisabled;
        strictNormalizationRadio.disabled = normalizationDisabled;
        adaptiveNormalizationRadio.disabled = normalizationDisabled;
        if (vfCurveDisplaySource !== 'live' || vfCurveStale) refreshOriginNote = '';
        refreshCurveButton.disabled = applying || vfCurveDirty() || vfCurveRefreshBusy;
        discardCurveButton.hidden = !vfCurveDirty();
        discardCurveButton.disabled = applying || vfCurveRefreshBusy;
        if (vfCurveStale) {
          curveNoteNode.textContent = `The driver’s LIVE or STOCK curve changed while this page was open. This chart and any staged reset are preserved as a snapshot, but are stale and cannot be edited, applied, or reset.${vfCurveDirty() ? ' Discard draft and refresh to load the current curves.' : ' Refresh from driver to load current curves.'}${vfProbeNote}`;
        } else if (vfCurveNativeApplyDraft !== null) {
          curveNoteNode.textContent = `STOCK reset staged \u2014 not yet applied. Apply will write the driver STOCK curve and repeat the safety checks.${vfProbeNote}`;
        } else if (vfCurveDisplaySource === 'stock-reference') {
          curveNoteNode.textContent = `LIVE VF curve is unavailable. Showing the driver's STOCK curve for reference. Editing is paused until LIVE can be read; Reset to default can still be staged and Apply will repeat the safety checks.${vfProbeNote}`;
        } else if (vfCurveDisplaySource === 'draft-unverified') {
          curveNoteNode.textContent = `LIVE VF read-back is unavailable or unstable. This chart shows your unverified draft, not a confirmed current driver curve. Apply requires a fresh stable read before writing.${vfProbeNote}`;
        } else if (vfCurveDisplaySource === 'draft') {
          curveNoteNode.textContent = `This chart shows your unapplied VF curve draft. Apply reads the current LIVE curve again before writing.${vfProbeNote}`;
        } else if (vfCurveDisplaySource === 'unavailable') {
          curveNoteNode.textContent = `No valid LIVE or STOCK curve could be read. The editor is not inventing curve points; refresh GPU state before editing or applying.${vfProbeNote}`;
        } else {
          curveNoteNode.textContent = vfProbeNote.trim();
        }
        if (vfCurveDisplaySource === 'live' && !vfCurveStale) curveNoteNode.textContent += refreshOriginNote;
        if (vfCurveApplyPending) {
          curveNoteNode.textContent = 'Applying — requested curve pending verification; not yet applied.'
            + (curveNoteNode.textContent ? ' ' + curveNoteNode.textContent : '');
        }
        useEffectiveButton.hidden = !vfRequestedOverlayActive();
        useEffectiveButton.disabled = applying || vfCurveRefreshBusy || vfCurveStale || vfCurveApplyPending;
        if (!vfCurveStale && vfRequestedOverlayActive()) {
          if (vfCurveDirty()) {
            curveNoteNode.textContent += ' Dashed: requested (display-only); solid: your unapplied draft.';
          } else {
            const normalizedCount = countNormalizedVfPoints(vfCurveRequested, vfCurveVerifiedEffective);
            curveNoteNode.textContent += ' Solid: driver accepted · Dashed: requested'
              + (normalizedCount > 0 ? ' — ' + normalizedCount + (normalizedCount === 1 ? ' point normalized.' : ' points normalized.') : '.')
              + ' The verified effective curve is your clean applied draft.';
          }
        }
      };
      updateVfCurveEditorNote = updateNote;
      host.append(
        curveHelpNode,
        vfNormalizationGroup,
        el('div', { class: 'vf-curve-point-count' }, [pointCountNode]),
        stage,
        el('div', { class: 'vf-curve-axis' }, [
          el('span', { text: `${vfVoltageMv(curveBounds.voltageMinV)} mV` }),
          el('span', { text: `${vfVoltageMv(curveBounds.voltageMaxV)} mV` }),
        ]),
        el('div', { class: 'vf-curve-actions' }, [
          addPointButton,
          removePointButton,
        ]),
        el('div', { class: 'vf-curve-actions' }, [refreshCurveButton, discardCurveButton, useEffectiveButton]),
        vfLatchBannerNode,
        curveNoteNode,
      );
      updateNote();
      return host;
    };

    const setVfCurveMode = (mode: 'offset' | 'curve'): void => {
      if (applying) return;
      vfCurveMode = mode === 'curve';
      const card = cards.get('gpuFreqOffsetMhz');
      card?.querySelector<HTMLElement>('.oc-slider-row')?.toggleAttribute('hidden', vfCurveMode);
      card?.querySelector<HTMLElement>('.oc-meta')?.toggleAttribute('hidden', vfCurveMode);
      const editor = card?.querySelector<HTMLElement>('.vf-curve-editor');
      if (editor) editor.hidden = !vfCurveMode;
      card?.querySelector<HTMLElement>('.card-title')?.replaceChildren(document.createTextNode(vfCurveMode ? 'Voltage-Frequency Curve' : (CONTROL_LABELS.gpuFreqOffsetMhz ?? 'Core clock')));
      vfModeControl?.setValue(mode);
      refreshChip('gpuFreqOffsetMhz');
      
    };

    const buildCard = (key: string): HTMLElement => {
      // F3 PT clamp (M2C-A) / M2C-C extended ranges: the temp-limit range is
      // pinned to 90 C max unless the device reports extended ranges (then
      // the backend already says 115 C); the power slider is pinned to 252 W
      // unless extended - sliders never exceed what the current mode allows.
      // M3-C-E: in stock mode the backend caps carry no extendedRanges, so
      // the sliders stay within the standard limits by construction.
      // M4-B step-5 F1: derived via cardSliderRange - the SAME helper the
      // refresh path uses, so the clamp survives every in-place refresh.
      const range: RangeInfo = cardSliderRange(caps, key) as RangeInfo;
      // M17e: the M4-B Clock-mode presentation is REMOVED - the slider
      // range is the offset range, always (the offset stays the only mode).
      const sliderRange = range;
      const display = controlDisplay(key, sliderRange, caps.deviceName);
      const displayRange = controlDisplayRange(key, sliderRange, caps.deviceName);
      const rawDriver = state[key as keyof DeviceState];
      const driverRaw = typeof rawDriver === 'number' ? rawDriver : null;
      const driverValue = driverRaw;
      const driverText = key === 'tempLimitC' && state.tempLimitCReadBackUnavailable === true
        ? 'accepted · driver read-back unavailable'
        : formatControlDriverValue(driverValue, key, sliderRange, caps.deviceName);
      const offGrid = isOffGrid(driverValue, sliderRange);

      // M17e (Run B): the LOCK-MODE editor - rendered INSIDE the freq card
      // (the M17d standalone buildLockCard is folded in; the .gpu-lock-editor
      // + .gpu-lock-current classes survive so the M17d read-out pins keep
      // working). Only on gpuLock-capable cards (b580 renders the offset
      // card with NO toggle + NO editor).
      let lockEditorEl: HTMLElement | null = null;
      let lockCurrentLine: HTMLElement | null = null;
      let vfCurveEditorEl: HTMLElement | null = null;
      if (key === 'gpuFreqOffsetMhz' && vfCurveSupported) vfCurveEditorEl = buildVfCurveEditor();
      if (key === 'gpuFreqOffsetMhz' && lockSupported) {
        const lockBounds = caps.lockRange;
        const lockVoltMax = Number.isFinite(lockBounds?.voltMax) ? (lockBounds?.voltMax as number) : GPU_LOCK_VOLT_MAX_V;
        const lockFreqMax = Number.isFinite(lockBounds?.freqMax) ? (lockBounds?.freqMax as number) : GPU_LOCK_FREQ_MAX_MHZ;
        lockVoltageInput = el('input', {
          type: 'number',
          // The min stays 0 (the S2 (0,0)-unlock bypass: a positive
          // voltMin must never make the unlock pair unreachable) - the
          // non-zero pair clamps to the range on apply.
          min: '0',
          max: String(lockVoltMax),
          step: '0.001',
          value: '0',
          dataset: { lockField: 'voltageV' },
          title: `Absolute lock voltage (V). 0 = don't touch voltage (the driver keeps the stock voltage at the locked frequency).`,
        });
        lockFreqInput = el('input', {
          type: 'number',
          min: '0',
          max: String(lockFreqMax),
          step: '1',
          value: '0',
          dataset: { lockField: 'freqMhz' },
          title: 'Absolute lock frequency (MHz).',
        });
        lockCurrentLine = el('div', { class: 'gpu-lock-current' });
        lockApplyBtn = el('button', {
          class: 'btn btn-primary btn-sm',
          text: 'Apply',
        }) as HTMLButtonElement;
        const resetToDynamic = (): void => {
          if (lockVoltageInput) lockVoltageInput.value = '0';
          if (lockFreqInput) lockFreqInput.value = '0';
          refreshLockEditor();
        };
        const applyLock = async (): Promise<void> => {
          if (tuningSuperviseBlocksWrites(supervise)) {
            toast('info', STABILITY_TEST_NAME + ' in progress',
              'Wait for the stability test to settle before writing the GPU lock.');
            return;
          }
          const live = ctx.store.get();
          const deviceId = live.deviceId;
          if (deviceId === null || !caps) return;
          const selectedDevice = live.devices.find((device) => device.id === deviceId) ?? null;
          // M4-B step-5 F3: parse + validate FIRST - empty/whitespace fields
          // are rejected before conversion (Number('') === 0 would silently
          // apply the legal 0 V / 0 MHz pair); non-numeric fields too. M22:
          // the 0 V / 0 MHz pair is no longer the UNLOCK - it is the CORE +
          // VOLTAGE OFFSET RESET (a 0/0 apply sends the offset-reset payload,
          // NEVER a gpuLock write) - the parse gate stays (an empty field
          // would typo a 0 and reset the offsets).
          if (!lockVoltageInput || !lockFreqInput) return;
          const parsed = parseGpuLockInput(lockVoltageInput.value, lockFreqInput.value);
          if (!parsed.ok) {
            toast('error', 'Fixed Clock / Voltage Lock', 'Voltage and frequency must be numbers.');
            return;
          }
          // M17e (N8): the renderer clamps the typed pair to caps.lockRange
          // (the clampGpuLock mirror - the (0,0) bypass included) so the
          // payload the card sends is the pair the driver will receive;
          // main's applyLock stays the authoritative gate.
          const clamped = clampGpuLock(parsed.pair, caps.lockRange);
          // M22 (the user-directed 0/0 semantics): a 0 V / 0 MHz CLAMPED pair
          // is the OFFSET RESET - the payload is { gpuFreqOffsetMhz: 0,
          // gpuVoltOffsetV: 0 } with NO gpuLock key. A {0,0} GpuLockSet write
          // on driver 32.0.101.8974 is a LOCK-MODE SWITCH (idle pinned
          // 300 MHz, offsets inert, persists until reboot) - never a no-op
          // unlock - so {0,0} is NEVER written to the driver from any product
          // path. A non-zero clamped pair keeps the atomic lock payload
          // (probed working: {0.9 V/2000} locks at 2001 MHz).
          const isOffsetReset = clamped.voltageV === 0 && clamped.freqMhz === 0;
          // Same waiver gate as every apply path (read LIVE from the store).
          // M17 (B50-class): OC-locked devices have no waiver - skipped.
          // Ownership + the write slot in ONE pre-await step: the waiver
          // dialog below awaits, so two clicks could both pass a guard that
          // only read `applying` and then both write the lock. The token
          // survives a re-render.
          if (writeOwner !== null) return;
          const targetKey = selectedDevice?.deviceKey ?? '';
          const lockOwner = claimTuningWrite('lock', deviceId, targetKey);
          if (lockOwner === null) {
            toast('info', 'Apply in progress', 'Wait for the current write to finish.');
            return;
          }
          retireSettledSupervise();
          tuningWriteGeneration += 1;
          try {
            const decision = await ensureWaiver(deviceId, live.caps?.waiverAccepted === true, caps.deviceName || 'this GPU', live.caps?.overclockingSupported !== false, selectedDevice);
            // Ownership by PHYSICAL identity after the await.
            if (!targetStillFocused(ctx.store.get(), deviceId, targetKey)) {
              toast('info', 'Apply cancelled', 'The selected GPU changed before the write.');
              return;
            }
            if (decision === 'cancelled') {
              toast('info', 'Apply cancelled', 'The warranty waiver must be accepted before overclocking.');
              return;
            }
            {
              const cur = ctx.store.get();
              if (cur.caps && cur.caps.waiverAccepted !== true) {
                ctx.store.set({ caps: { ...cur.caps, waiverAccepted: true } });
              }
            }
            // M17e (S1c)/M22: the ATOMIC LOCK payload - the offsets zero RIDE
            // ALONG so the driver never sits in the lock-vs-offset fight
            // (IN_VOLTAGE_LOCKED_MODE); PL/TL NEVER ride the payload (the
            // user's rule - their cards stay independent). The 0/0 RESET
            // payload carries the offset keys ONLY - the gpuLock key never
            // rides an offset/0/0 apply (the M22 lock-mode-switch rule).
            // The bridge flag decides whether the native owner writes the
            // durable manual-apply lease at all. A { 0/0 } offset RESET is
            // stock-equalling, so it never asks for one.
            const lockStressTest = tuningStressTestShouldRun(
              stressTestOptIn,
              lockApplyNeedsSoak(clamped) ? ['gpuLock'] : [],
            );
            const { result, state: fresh } = await api.applySettings(deviceId, isOffsetReset
              ? { gpuFreqOffsetMhz: 0, gpuVoltOffsetV: 0 }
              : { gpuLock: clamped, gpuFreqOffsetMhz: 0, gpuVoltOffsetV: 0 },
            { ...gpuApplyTargetOptions(selectedDevice), stressTest: lockStressTest });
            const per = result.perControl.gpuLock;
            // A landed LOCK is a high-risk tuning write: its supervision starts
            // from the LANDED RESPONSE FIRST, before any UI/store update that a
            // GPU switch during the write would make wrong.
            const lockLanded = lockApplyNeedsSoak(clamped) ? ['gpuLock'] : [];
            if (!isOffsetReset && per?.ok === true && tuningStressTestShouldRun(lockStressTest, lockLanded)) {
              void startSupervisedSoak(deviceId, targetKey);
            }
            // Nothing below may publish THIS GPU's state onto another GPU's
            // view: the result belongs to the target the write was sent to.
            if (!targetStillFocused(ctx.store.get(), deviceId, targetKey)) {
              ctx.store.set({
                lastApply: {
                  ok: isOffsetReset ? result.ok : per?.ok === true,
                  at: Date.now(),
                  detail: (per?.ok ? 'Fixed Clock / Voltage Lock applied' : (per?.message ?? 'GPU lock failed'))
                    + ' (the selected GPU changed)',
                },
              });
              toast('info', 'Applied', 'The selected GPU changed during the write; the result was not published to this view.');
              return;
            }
            if (fresh) {
              currentState = fresh;
              ctx.store.set({ state: fresh });
            }
            // S4-F3: the detail keys on per?.ok - the lock-while-locked
            // pair change REFUSES the zero-offset companions (the M22
            // mirror) so result.ok may be false while the lock itself
            // landed (perControl.gpuLock.ok true) - the success toast keys
            // on per?.ok, the record must agree (nothing reads lastApply
            // today - M16 - but the record must never contradict the toast).
            let lastDetail = per?.ok ? 'Fixed Clock / Voltage Lock applied' : (per?.message ?? 'GPU lock failed');
            if (isOffsetReset) {
              // M22: the 0/0 RESET success gate - the offset-reset payload
              // carries NO gpuLock key, so the gate must NOT read
              // result.perControl.gpuLock (a 0/0 apply would carry no entry
              // and every apply would route into the failure branch). Gate
              // on the OFFSET per-control entries - both ok -> the offsets
              // reset; a refusal (apply-while-locked - the driver's
              // IN_VOLTAGE_LOCKED_MODE refusal, mirrored by the mock with
              // the 'locked-mode' errorCode) renders the locked-mode toast.
              const perFreq = result.perControl['gpuFreqOffsetMhz'];
              const perVolt = result.perControl['gpuVoltOffsetV'];
              if (perFreq?.ok && perVolt?.ok) {
                // M22: the appliedLock sync is KEPT for the reset - the
                // editor's dirty semantics need it (appliedLock =
                // fresh?.gpuLock ?? {0,0} - the reset produced the unlocked
                // state, so the editor returns pristine) or the editor would
                // never stop reading dirty after a reset.
                appliedLock = fresh?.gpuLock ?? { voltageV: 0, freqMhz: 0 };
                // The reset landed the offsets 0 - the editor inputs re-sync
                // to the applied (0,0) pair (the M17e N2 honesty: never a
                // stale typed value next to the read-out).
                if (lockVoltageInput) lockVoltageInput.value = '0';
                if (lockFreqInput) lockFreqInput.value = '0';
                values['gpuFreqOffsetMhz'] = snapToRange(0, caps.ranges['gpuFreqOffsetMhz']);
                values['gpuVoltOffsetV'] = snapToRange(0, caps.ranges['gpuVoltOffsetV']);
                applied['gpuFreqOffsetMhz'] = 0;
                applied['gpuVoltOffsetV'] = 0;
                toast('success', 'Core + voltage offsets reset', 'The core and voltage offsets are back to 0; the GPU lock API was never written.');
                ctx.store.set({ caps: { ...caps, waiverAccepted: true } });
                lastDetail = 'Core + voltage offsets reset';
              } else {
                // S4-F2: never assume at least one per-control entry exists
                // - a pre-backend gate refusal (ocModeRefusal /
                // extendedUnavailable - unreachable today: those refuse W/C
                // controls only and the offset-reset payload carries none)
                // would leave both entries absent; fall back to the
                // locked-mode class so the toast body is never empty.
                const detail = offsetResetFailureText(perFreq, perVolt);
                toast('error', 'Core + voltage offsets reset failed', detail);
                const freshCaps = await api.getCapabilities(deviceId);
                ctx.store.set({ caps: freshCaps });
                lastDetail = detail;
              }
            } else if (per?.ok) {
              // M4-B step-5 F4: report the pair the DRIVER received - the
              // read-back pair when the fresh envelope carried one (main
              // clamped the typed values), else the locally clamped pair.
              const appliedPair = gpuLockToastPair(clamped, fresh?.gpuLock, caps.lockRange);
              appliedLock = fresh?.gpuLock ?? appliedPair;
              // M17e (round-2 N2): the APPLIED pair re-syncs the editor
              // inputs - the driver received the CLAMPED pair (a typed
              // 9.9 V lands 1.5 V), so the inputs must show 1.5, never the
              // silently-lying 9.9 next to the honest read-out line; the
              // re-synced editor also stops reading dirty (typed ==
              // applied -> the Apply button disables).
              if (lockVoltageInput) lockVoltageInput.value = String(appliedPair.voltageV);
              if (lockFreqInput) lockFreqInput.value = String(appliedPair.freqMhz);
              // The atomic lock zeroed the offsets - the slider drafts
              // follow AND the applied reference follows (the driver's
              // offsets ARE 0 now - a stale pre-lock applied ref would
              // leave the floating apply falsely dirty after a mode flip
              // back).
              values['gpuFreqOffsetMhz'] = snapToRange(0, caps.ranges['gpuFreqOffsetMhz']);
              values['gpuVoltOffsetV'] = snapToRange(0, caps.ranges['gpuVoltOffsetV']);
              applied['gpuFreqOffsetMhz'] = 0;
              applied['gpuVoltOffsetV'] = 0;
              toast('success', 'Fixed Clock / Voltage Lock applied', formatLockPair(appliedPair));
              ctx.store.set({ caps: { ...caps, waiverAccepted: true } });
            } else {
              toast('error', 'Fixed Clock / Voltage Lock failed', applyFailureText(per, 'gpuLock'));
              const freshCaps = await api.getCapabilities(deviceId);
              ctx.store.set({ caps: freshCaps });
            }
            ctx.store.set({
              lastApply: {
                // S5-F1: ok keys on per?.ok - the lock-while-locked pair
                // change refuses the zero-offset companions (the M22
                // mirror) so result.ok may be false while the lock itself
                // landed (perControl.gpuLock.ok true); the success toast
                // gates on per?.ok, the record's ok must agree (nothing
                // reads lastApply today - M16 - but it must never
                // contradict the toast).
                ok: isOffsetReset ? result.ok : per?.ok === true,
                at: Date.now(),
                detail: lastDetail,
              },
            });
            // Only refresh the read-out on a NON-NULL fresh envelope - a
            // refused/null-state apply keeps the previous line (the driver
            // state is unknown, never "unlocked").
            if (fresh) refreshLockReadout();
            refreshLockEditor();
            refreshCard('gpuFreqOffsetMhz');
            refreshCard('gpuVoltOffsetV');
            
            void refreshSysmanLimits(deviceId);
            const zeroOffsetResetApplied = isOffsetReset
              && result.perControl.gpuVoltOffsetV?.ok === true;
            if (zeroOffsetResetApplied && currentState) {
              currentState = { ...currentState, gpuVoltOffsetV: 0 };
              ctx.store.set({ state: currentState });
            }
            void refreshSysmanVoltageOffset(ctx, deviceId, zeroOffsetResetApplied);
          } catch (err) {
            const msg = err instanceof Error ? err.message : String(err);
            ctx.store.set({ lastApply: { ok: false, at: Date.now(), detail: msg } });
            toast('error', 'Fixed Clock / Voltage Lock failed', msg);
          } finally {
            releaseTuningWrite(lockOwner);
          }
        };
        lockApplyBtn.addEventListener('click', () => {
          if (writeOwner !== null) return;
          void applyLock();
        });
        lockVoltageInput.addEventListener('input', refreshLockEditor);
        lockFreqInput.addEventListener('input', refreshLockEditor);
        lockEditorEl = el('div', { class: 'gpu-lock-editor', hidden: !lockMode }, [
          el('p', {
            class: 'gpu-lock-warning',
            text: 'Warning: gpuLock seems to fully ignore in-place Power Limits and CAN draw up to 400W. Only use if you know what you are doing',
          }),
          el('div', { class: 'gpu-lock-fields' }, [
            el('label', { class: 'gpu-lock-field' }, [
              el('span', { class: 'gpu-lock-label', text: 'Voltage (V)' }),
              lockVoltageInput,
            ]),
            el('label', { class: 'gpu-lock-field' }, [
              el('span', { class: 'gpu-lock-label', text: 'Frequency (MHz)' }),
              lockFreqInput,
            ]),
          ]),
          // M17f (the round-5 fold - the user addition): the lock editor
          // DISPLAYS ITS RANGE - the per-GPU bounds from caps.lockRange
          // (the live values; the DOCUMENTED fallback text when the range
          // is absent - the same fallback the clamp uses; the honest
          // 'Range: -' when no range resolves). The inputs' max attrs
          // bind the same range (the clamp already enforces - the display
          // makes the range visible before an apply); the format follows
          // the .oc-range meta-line pattern.
          el('div', {
            class: 'gpu-lock-range',
            text: formatLockRange(caps.lockRange),
          }),
          el('div', { class: 'gpu-lock-actions' }, [
            // The lock apply is a tuning write too, so it carries the same
            // opt-in (the floating row is hidden while Lock mode owns the
            // card). Ticking either box opts BOTH apply paths in.
            buildStressTestOptInToggle(),
            lockApplyBtn,
            el('button', {
              class: 'btn btn-ghost btn-sm',
              text: 'Reset to Dynamic',
              // M22: the button only DRAFTS the inputs (never applies), but
              // the wording was reworded with the new 0/0 semantics - a 0/0
              // apply is the CORE + VOLTAGE OFFSET RESET (never a gpuLock
              // unlock - the {0,0} write is the 8974 lock-mode switch).
              title: 'Reset the editor inputs to 0 V / 0 MHz (applies a core + voltage offset reset)',
              onClick: resetToDynamic,
            }),
          ]),
          lockCurrentLine,
        ]);
        // The row's opt-in, captured so the clean-editor rule can hide it.
        lockOptInToggle = lockEditorEl.querySelector<HTMLElement>('.tuning-stress-toggle');
      }

      const valueInput = el('input', {
        type: 'number',
        class: 'oc-value-input',
        min: String(displayRange.min),
        max: String(displayRange.max),
        step: String(displayRange.step),
        value: editableNumber(controlValueToDisplay(values[key], key, sliderRange, caps.deviceName), displayRange, display.decimals),
        'aria-label': `${CONTROL_LABELS[key] ?? key} value`,
        onchange: (e: Event) => {
          const raw = Number((e.target as HTMLInputElement).value);
          if (!Number.isFinite(raw)) {
            refreshCard(key);
            return;
          }
          hiddenNegativeControls.delete(key);
          values[key] = snapToRange(controlValueFromDisplay(raw, key, sliderRange, caps.deviceName), sliderRange);
          refreshCard(key);
        },
      }) as HTMLInputElement;
      const valueField = el('div', { class: 'oc-value-field' }, [
        valueInput,
        el('span', { class: 'oc-value-unit', text: display.units === 'C' ? '°C' : display.units }),
      ]);
      // Keep the legacy text readout in the DOM for existing UI verification
      // and accessibility probes; the editable field is the visible control.
      const valueText = el('span', { class: 'oc-value', text: formatControlValue(values[key], key, sliderRange, caps.deviceName), 'aria-hidden': 'true' });
      // R11: the freq card's Offset|Lock and Offset|VF-Curve segmented
      // toggles via the shared helper (bespoke root/button classes, dataset
      // keys and lock titles preserved; no label span - the hand-rolled
      // buttons carried bare text).
      const lockControlForCard = key === 'gpuFreqOffsetMhz' && lockSupported
        ? createSegmentedControl<'offset' | 'lock'>({
            value: lockMode ? 'lock' : 'offset',
            ariaLabel: 'Core clock mode',
            rootClass: 'oc-mode-toggle oc-lock-mode-toggle',
            buttonClass: 'oc-mode-btn oc-lock-mode-btn',
            datasetName: 'lockMode',
            noLabelSpan: true,
            noButtonAriaLabel: true,
            options: [
              {
                value: 'offset',
                label: 'Offset',
                // M22: "the offset apply unlocks" is DEAD - an offset
                // apply while a REAL lock is held REFUSES (the driver's
                // IN_VOLTAGE_LOCKED_MODE; the lock stays until reboot).
                title: 'Set the frequency as an offset (the lock apply zeroes the offsets; applying offsets while a lock is held is refused)',
              },
              {
                value: 'lock',
                label: 'Lock',
                title: 'Lock the GPU to an absolute voltage/frequency pair (switching resets the offsets to 0)',
              },
            ],
            onChange: (mode) => setLockMode(mode),
          })
        : null;
      if (lockControlForCard) lockModeControl = lockControlForCard;
      const vfControlForCard = key === 'gpuFreqOffsetMhz' && vfCurveSupported
        ? createSegmentedControl<'offset' | 'curve'>({
            value: vfCurveMode ? 'curve' : 'offset',
            ariaLabel: 'Core clock mode',
            rootClass: 'oc-mode-toggle oc-vf-mode-toggle',
            buttonClass: 'oc-mode-btn oc-vf-mode-btn',
            datasetName: 'vfMode',
            noLabelSpan: true,
            noButtonAriaLabel: true,
            noButtonTitle: true,
            options: [
              { value: 'offset', label: 'Offset' },
              { value: 'curve', label: 'VF-Curve' },
            ],
            // setVfCurveMode refuses while an apply is running; revert the
            // helper's flipped active state to the module mode on refusal.
            onChange: (mode) => {
              setVfCurveMode(mode);
              if ((mode === 'curve') !== vfCurveMode) vfModeControl?.setValue(vfCurveMode ? 'curve' : 'offset');
            },
          })
        : null;
      if (vfControlForCard) vfModeControl = vfControlForCard;
      const card = el('section', { class: 'card oc-card', dataset: { control: key } }, [
        el('div', { class: 'oc-card-head' }, [
          el('h2', { class: 'card-title', text: CONTROL_LABELS[key] ?? key }),
          el('div', { class: 'oc-card-head-meta' }, [
            el('span', { class: 'oc-driver', title: offGrid ? 'Off-grid value reported by the driver (snap applies on move)' : undefined },
              [el('span', { class: 'oc-driver-label', text: 'Driver: ' }), el('span', { class: 'oc-driver-value', text: driverText })]),
            el('span', { class: 'tuning-diff', text: 'In sync' }),
          ]),
        ]),
        el('div', { class: 'oc-slider-row' }, [
          el('div', { class: 'oc-slider' }, [
            el('div', { class: 'oc-track-fill' }),
            createScalarSliderRangeInput({
              key,
              caps,
              value: values[key],
              ariaLabel: CONTROL_LABELS[key] ?? key,
              onInput: (next) => {
                hiddenNegativeControls.delete(key);
                values[key] = next;
                refreshCard(key);
              },
            }),
          ]),
          valueField,
          valueText,
        ]),
        ...(vfCurveEditorEl ? [vfCurveEditorEl] : []),
        // M17e (Run B): the Offset|Lock segmented toggle replaces the M4-B
        // Offset/Clock toggle on the freq card - ONLY on gpuLock-capable
        // cards (a card WITHOUT lock support - b580 - shows the offset card
        // with NO toggle). Lock mode renders the gpuLock editor INSIDE the
        // card; switching modes resets the other side in the DRAFT.
        ...(lockControlForCard
          ? [el('div', { class: 'oc-freq-mode-row' }, [lockControlForCard.element])]
          : []),
        ...(vfControlForCard
          ? [el('div', { class: 'oc-freq-mode-row' }, [vfControlForCard.element])]
          : []),
        // M3-C-G: the preset chips are gone - the meta row is the range line
        // only (single line; the freed space makes the tab more compact).
        el('div', { class: 'oc-meta' }, [
          el('span', { class: 'oc-range', text: controlRangeText(key, sliderRange, caps.deviceName) }),
          ...(key === 'gpuVoltOffsetV' && caps.ranges?.gpuVoltOffsetV?.units === 'V'
            && isAlchemistGpuName(caps.deviceName, caps)
            ? [el('p', {
                class: 'card-note voltage-offset-warning',
                text: 'Warning: Negative Voltage may introduce unwanted behavior.',
              })]
            : []),
          ...(key === 'gpuFreqOffsetMhz' && lockSupported && caps.controlStatus?.gpuLock?.reason
            ? [el('span', { class: 'oc-control-status', text: caps.controlStatus.gpuLock.reason })]
            : []),
          // M17f: the power-limit card's sysman PL1/PL2 read-out line - the
          // Level Zero Sysman layer's limits when it answers, the honest
          // 'PL1 - / PL2 -' when absent (the burst/PL2 domain is invisible
          // to IGCL - the sysman layer is the read-out's source).
          ...(key === 'powerLimitW' && !isBattlemageGpuName(caps.deviceName)
            ? [el('span', {
                class: 'oc-sysman-limits',
                text: 'PL1 - / PL2 -',
                title: 'The sustained (PL1) + burst (PL2) power limits reported by the Level Zero Sysman layer',
              })]
            : []),
        ]),
        // M17e (Run B): the gpuLock editor NESTED inside the freq card (the
        // M17d standalone card is folded in; visible ONLY in Lock mode).
        ...(lockEditorEl ? [lockEditorEl] : []),
        el('div', { class: 'oc-card-actions' }, [
          el('span', { class: 'tuning-card-result', hidden: true }),
          el('span', { class: 'chip oc-chip-status', hidden: true }),
          // M9: the per-card Apply button (the chip state machine) - a
          // small-chip button visible ONLY while this card is dirty; it
          // applies THAT card only (the single-control payload through the
          // same apply machinery - the waiver gate + the elevation toast +
          // the busy state included).
          el('button', {
            class: 'chip chip-btn oc-chip-apply',
            hidden: true,
            text: 'Apply',
            onClick: () => {
              if (applying) return;
              void apply(ctx, key === 'gpuFreqOffsetMhz' && vfCurveSupported
                && vfCurveMode ? 'vfCurve' : key);
            },
          }),
          el('button', {
            class: 'btn btn-ghost btn-sm',
            text: 'Reset to default',
            'data-vf-reset': key === 'gpuFreqOffsetMhz' ? '' : undefined,
            disabled: applying || (key === 'gpuFreqOffsetMhz' && vfCurveSupported && vfCurveMode && (vfCurveDefault === null || vfCurveStale || vfCurveRefreshBusy)),
            title: key === 'gpuFreqOffsetMhz' && vfCurveSupported && vfCurveMode && vfCurveStale
              ? 'Refresh the VF curve from the driver before resetting.'
              : key === 'gpuFreqOffsetMhz' && vfCurveSupported && vfCurveMode && vfCurveRefreshBusy
                ? 'Wait for the VF curve refresh to finish before resetting.'
              : key === 'gpuFreqOffsetMhz' && vfCurveSupported && vfCurveMode && vfCurveDefault === null
                ? 'The driver stock VF curve is unavailable.'
              : undefined,
            onClick: () => {
              if (applying) return;
              if (key === 'gpuFreqOffsetMhz' && vfCurveSupported && vfCurveMode && vfCurveRefreshBusy) {
                toast('info', 'VF curve refresh in progress', 'Wait for the driver read to finish before resetting the VF curve.');
                return;
              }
              if (key === 'gpuFreqOffsetMhz' && vfCurveSupported && vfCurveMode && (vfCurveStale || !vfCurveDefault)) return;
              // M17e: the M4-B Clock-mode reset branch is REMOVED (the
              // mode died) - the default is the range default, always.
              values[key] = snapToRange(range.default, range);
              hiddenNegativeControls.delete(key);
              if (key === 'gpuFreqOffsetMhz' && vfCurveSupported && vfCurveMode) {
                // Battlemage reset is a draft-only replacement from the
                // selected adapter's immutable driver STOCK curve. LIVE is
                // deliberately never used as a reset fallback.
                if (!stageVfCurveReset()) return;
                if (vfCurveEditorEl) redrawVfCurveEditor?.();
              }
              refreshCard(key);
            },
          }),
        ]),
      ]);

      // The Battlemage Core Clock keeps Offset / VF Curve beside its title,
      // matching the compact control layout. Alchemist cards retain their
      // existing Lock and curve selectors because both modes can be present.
      if (key === 'gpuFreqOffsetMhz' && vfCurveSupported && !lockSupported) {
        const modeRow = card.querySelector<HTMLElement>('.oc-freq-mode-row:has(.oc-vf-mode-toggle)');
        const title = card.querySelector<HTMLElement>('.oc-card-head .card-title');
        if (modeRow && title) title.after(modeRow);
      }

      valueNodes.set(key, valueText);
      valueInputs.set(key, valueInput);
      driverNodes.set(key, card.querySelector<HTMLElement>('.oc-driver-value') as HTMLElement);
      rangeNodes.set(key, card.querySelector<HTMLElement>('.oc-range') as HTMLElement);
      diffNodes.set(key, card.querySelector<HTMLElement>('.tuning-diff') as HTMLElement);
      resultNodes.set(key, card.querySelector<HTMLElement>('.tuning-card-result') as HTMLElement);
      chipNodes.set(key, card.querySelector<HTMLElement>('.oc-chip-status') as HTMLElement);
      chipApplyNodes.set(key, card.querySelector<HTMLButtonElement>('.oc-chip-apply') as HTMLButtonElement);
      cards.set(key, card);
      if (lockEditorEl && lockCurrentLine) {
        lockCurrentNode = lockCurrentLine;
        refreshLockReadout();
        refreshLockEditor();
      }
      refreshCard(key);
      return card;
    };

    // M17f (step-4 N1): the Lock-mode PRESENTATION re-applier - SHARED by
    // setLockMode (the runtime toggle) and renderTuningSurface (a full re-render
    // rebuilds the surface from the CURRENT module-level lockMode - the
    // volt card + the offset slider hidden + the 'GPU Lock' title flip).
    // The M17f card-replacement toggle's three effects + the Lock-mode
    // draft semantics live here so a re-render mid-Lock-mode can never
    // leave the mixed editor+slider surface with the reverted title.
    const applyLockPresentation = (): void => {
      const card = cards.get('gpuFreqOffsetMhz');
      // External sync: keep the segmented control's active/aria-pressed with
      // the module lockMode (covers the re-render re-apply in
      // renderTuningSurface as well as the runtime setLockMode toggle).
      lockModeControl?.setValue(lockMode ? 'lock' : 'offset');
      const editor = card?.querySelector<HTMLElement>('.gpu-lock-editor');
      if (editor) editor.hidden = !lockMode;
      // M17f: the CARD-REPLACEMENT toggle - the offset slider row + the
      // whole voltage-offset card are DISPLAYED ONLY in Offset mode.
      const sliderRow = card?.querySelector<HTMLElement>('.oc-slider-row');
      if (sliderRow) sliderRow.hidden = lockMode;
      const voltCard = cards.get('gpuVoltOffsetV');
      if (voltCard) voltCard.hidden = lockMode;
      // M20: the FREQ card's .oc-meta row (the "0 – 300 MHz · step 1" range
      // caption) hides in Lock mode too - the range describes the offset
      // slider that Lock mode replaces. SCOPED to the freq card only - the
      // power-limit card's .oc-meta (with the .oc-sysman-limits PL1/PL2
      // span) and the VRAM editor's .oc-meta are never touched.
      const meta = card?.querySelector<HTMLElement>('.oc-meta');
      if (meta) meta.hidden = lockMode;
      // M17f (round-3 N4): the card TITLE flips with the mode - a
      // CARD-TITLE ELEMENT MUTATION, never CONTROL_LABELS (shared by the
      // toasts + the profiles page - it must not change).
      const titleNode = card?.querySelector<HTMLElement>('.card-title');
      if (titleNode) {
        titleNode.textContent = lockMode ? 'GPU Lock' : (CONTROL_LABELS['gpuFreqOffsetMhz'] ?? 'Core clock');
      }
      if (lockMode) {
        // Lock mode: the offsets draft 0 (the user's rule - only GPU Lock
        // OR Core Offset & Voltage works at a time).
        values['gpuFreqOffsetMhz'] = snapToRange(0, caps.ranges['gpuFreqOffsetMhz']);
        values['gpuVoltOffsetV'] = snapToRange(0, caps.ranges['gpuVoltOffsetV']);
        refreshCard('gpuFreqOffsetMhz');
        refreshCard('gpuVoltOffsetV');
        // S4/N7: the typed-pair prefill comes from the driver's current
        // lock (or (0,0) when the driver holds none).
        const cur = currentState?.gpuLock && typeof currentState.gpuLock === 'object'
          ? currentState.gpuLock
          : { voltageV: 0, freqMhz: 0 };
        if (lockVoltageInput) lockVoltageInput.value = String(cur.voltageV);
        if (lockFreqInput) lockFreqInput.value = String(cur.freqMhz);
      } else {
        // Offset mode: the lock drafts (0,0) - in the DRAFT, never applied.
        if (lockVoltageInput) lockVoltageInput.value = '0';
        if (lockFreqInput) lockFreqInput.value = '0';
      }
      if (floatingActionsNode) floatingActionsNode.hidden = lockMode;
    };

    // M17e (Run B): flip the freq card between Offset and Lock presentation.
    // Switching to Lock resets the freq/volt offsets to 0 IN THE DRAFT (the
    // mutual-exclusion rule) + prefills the editor from the driver's current
    // lock (or (0,0)); switching back drafts the lock (0,0) (never applied).
    // M17f (the USER ADDITION - the card-REPLACEMENT toggle): Lock mode
    // REPLACES the card content - the Core-Offset SLIDER row is hidden and
    // the separate Voltage-Offset CARD is NOT DISPLAYED AT ALL (the Core
    // Clock card shows EITHER the offset sliders OR the lock editor); the
    // card TITLE flips to 'GPU Lock' in Lock mode and stays 'Core clock'
    // (lowercase c - CONTROL_LABELS, shared by the toasts + profiles, is
    // never changed) in Offset mode.
    const setLockMode = (mode: 'offset' | 'lock') => {
      if (lockMode === (mode === 'lock')) return;
      lockMode = mode === 'lock';
      applyLockPresentation();
      refreshLockEditor();
      refreshLockReadout();
      updateFloating();
    };

    // M4J (D): the VRAM clock editor card (Advanced section - Battlemage
    // ONLY: the section renders when caps.controls.vramFreqOffset is true).
    // A slider + Apply + read-back over caps.ranges.vramFreqOffsetGts - the
    // REAL apply path (igcl-backend applyScalar('vramFreqOffset') ->
    // ctlOverclockVramMemSpeedLimitSetV2, read back via GetV2; the mock
    // apply/read-back parity) - editor-only work: the backend surface
    // already existed. The M4-B gpuLock editor is REMOVED (the section dies
    // on Alchemist - documented: profiles can still apply gpuLock via the
    // state machinery).
    // M25: buildVramEditor REMOVED - VRAM clock now lives in the main card
    // stack (CONTROL_ORDER) via buildCard on Battlemage devices.

    // M17e (Run B): the M17d STANDALONE Fixed Clock / Voltage Lock card is
    // REMOVED - the gpuLock editor is folded INSIDE the freq card's Lock
    // mode (the buildCard branch above - the Offset|Lock toggle + the
    // atomic applies + the caps.lockRange inputs + the new rule note).

    // --- M3-C-E: the OC-mode segmented toggle (near the top) ---------------
    const setMode = async (mode: OcMode): Promise<void> => {
      const live = ctx.store.get();
      const previousMode = live.ocMode;
      const deviceId = live.deviceId;
      const selectedDevice = live.devices.find((device) => device.id === deviceId) ?? null;
      const deviceKey = selectedDevice?.deviceKey ?? null;
      if (mode === previousMode || deviceId === null) return;
      if (isBattlemageGpuName(caps.deviceName)) {
        // Battlemage uses one native tuning surface. Do not send the legacy
        // global Stock/Advanced write even if an old renderer or stale DOM
        // event tries to invoke it.
        return;
      }
      if (mode === 'advanced') {
        // M3-C-D disclaimer: enabling Advanced warns about beyond-standard
        // limits, card/driver/PSU dependence, and the BiFrost 300 W profile.
        let accepted = false;
        try {
          ({ accepted } = await api.advancedModeAcceptedGet());
        } catch {
          accepted = false;
        }
        if (accepted !== true) {
          const confirmed = await showAdvancedModeConfirm(caps.deviceName || 'this GPU');
          if (!confirmed) return;
          try {
            await api.advancedModeAcceptedSet();
          } catch {
            toast('warn', 'Advanced OC Mode', 'The confirmation could not be saved - it will be asked again.');
          }
        }
      }
      try {
        // The setter's reply is authoritative for the mode that actually
        // landed. A caps re-read can still derive the old mode (stale scalar
        // fallback or a delegated get), which left the toast saying "disabled"
        // while the segmented control switched back.
        const setResult = await api.ocModeSet(mode, deviceId, deviceKey);
        // Mode changes invalidate both capability ranges and the live
        // read-back. Pair them from the same device before rendering.
        const [freshCaps, freshState] = await Promise.all([
          api.getCapabilities(deviceId),
          api.getCurrentSettings(deviceId),
        ]);
        const current = ctx.store.get();
        const currentDevice = current.devices.find((device) => device.id === deviceId) ?? null;
        if (current.deviceId !== deviceId || currentDevice !== selectedDevice
          || currentDevice?.deviceKey !== deviceKey) return;
        ctx.store.set({ ocMode: setResult.ocMode ?? freshCaps.ocMode ?? mode, caps: freshCaps, state: freshState });
        if (mode === 'advanced') {
          toast('info', 'Advanced OC Mode enabled', 'Extended power/temperature limits are now available.');
        } else {
          toast('info', 'Advanced OC Mode disabled', 'Only Intel-standard limits are available.');
        }
      } catch (err) {
        // ocModeSet changes backend state before the paired reads complete.
        // Roll it back when either read fails so the renderer and backend do
        // not silently disagree about the active mode.
        let rolledBack = false;
        try {
          await api.ocModeSet(previousMode, deviceId, deviceKey, mode);
          rolledBack = true;
        } catch {
          // Keep the honest failure toast below; the backend may need a fresh
          // mode read on the next normal boot.
        }
        const detail = err instanceof Error ? err.message : String(err);
        toast('error', 'OC mode could not be changed', rolledBack
          ? `${detail} (the previous mode was restored)`
          : `${detail} (the previous mode could not be restored)`);
      }
    };
    // M4-I (E2): the compact Save-as-Profile button (btn-sm, in the mode
    // row right of the GPU selector - the old full-width card is REMOVED).
    // The button reads "Save as Profile" when no profile is applied,
    // "Override Profile" when activeProfileId is set (api.profilesList()).
    // M4N (C): the ACTIVE-PROFILE TAG - the M4M "Currently selected
    // profile" CARD is REMOVED; the tag is a small chip next to the save
    // button showing the loaded profile's name, ONLY while one is selected
    // (the same refreshLabel flow fills/removes it - one env fetch, both
    // the button label and the tag).
    // Click -> the shared promptModal (prefilled with the applied profile's
    // name on override) -> settingsFromState + validateSettingsPayload ->
    // profilesSave({ id: newProfileId() | the ACTIVE id, name, settings,
    // ocOnBoot: <the active profile's OWN ocOnBoot on override, false on
    // create> }) - never silently zero an at-boot profile's flag (N2) ->
    // success toast + trayRebuild.
    const saveProfileBtn = el('button', { class: 'btn btn-ghost btn-sm profile-save-btn', text: 'Save as Profile' }) as HTMLButtonElement;
    const profileTagRow = el('div', { class: 'profile-tag-row' }, [saveProfileBtn]);
    let activeProfileTag: HTMLElement | null = null;
    // Re-run the tag's authoritative read after a host reset: the mapping can
    // change without a visibility event or a save.
    let refreshProfileTag: (() => Promise<void>) | null = null;
    {
      const refreshLabel = async (): Promise<void> => {
        try {
          const env = await api.profilesList();
          const currentGpu = profileGpuIdentity(ctx.store.get());
          const active = activeProfileForGpu(env.settings, env.profiles, currentGpu.key);
          saveProfileBtn.textContent = active ? 'Override Profile' : 'Save as Profile';
          // M4N (C): the tag mirrors the button's label truth - present
          // with 'Profile: <name>' while an active profile exists, absent
          // otherwise (the row holds just the button).
          if (active) {
            if (!activeProfileTag || !activeProfileTag.isConnected) {
              activeProfileTag = el('span', {
                class: 'chip active-profile-tag',
                text: `Profile: ${active.name}`,
                title: 'Currently selected profile',
              });
              profileTagRow.prepend(activeProfileTag);
            } else {
              activeProfileTag.textContent = `Profile: ${active.name}`;
            }
          } else {
            activeProfileTag?.remove();
            activeProfileTag = null;
          }
        } catch {
          // degraded: keep the current label + tag (the click re-reads anyway)
        }
      };
      refreshProfileTag = refreshLabel;
      profileTagVisibilityCleanup?.();
      const onProfileTagVisibility = (): void => {
        if (document.visibilityState === 'visible') void refreshLabel();
      };
      document.addEventListener('visibilitychange', onProfileTagVisibility);
      profileTagVisibilityCleanup = () => document.removeEventListener('visibilitychange', onProfileTagVisibility);
      void refreshLabel();
      saveProfileBtn.addEventListener('click', () => {
        void (async () => {
          let active: Profile | null = null;
          try {
            const env = await api.profilesList();
            const currentGpu = profileGpuIdentity(ctx.store.get());
            active = activeProfileForGpu(env.settings, env.profiles, currentGpu.key);
          } catch {
            // degraded: fall back to the create flow (never a wrong override)
          }
          const title = active ? 'Override Profile' : 'Save as Profile';
          const name = await promptModal(title, active?.name ?? '');
          if (!name) return;
          const capture = await captureProfileSettings(ctx);
          if (!capture) return;
          const { settings, gpu: currentGpu } = capture;
          if (!validateSettingsPayload(settings)) {
            toast('error', 'Could not save profile', 'The settings payload failed validation - this is a bug.');
            return;
          }
          try {
            await api.profilesSave({
              id: active?.id ?? newProfileId(),
              name,
              settings,
              ocOnBoot: active?.ocOnBoot ?? false,
              deviceKey: currentGpu.key,
              deviceName: currentGpu.label,
            });
            toast('success', active ? 'Profile overridden' : 'Profile saved', name);
            void api.trayRebuild().catch(() => {});
            // M4N (C): the save may have changed the ACTIVE profile (an
            // override renames it) - re-fetch the button label + the tag (a
            // create with no active slot leaves the tag absent).
            void refreshLabel();
          } catch (err) {
            toast('error', 'Profile save failed', err instanceof Error ? err.message : String(err));
          }
        })();
      });
    }

    // Keep the OC mode choice for devices that support it and keep the
    // profile action in the page toolbar. Fan editing now lives directly
    // inside the Tuning surface, so there is no secondary view switch.
    const ocModeToggle = !isBattlemageGpuName(caps.deviceName)
      ? createSegmentedControl<OcMode>({
          value: s.ocMode,
          ariaLabel: 'OC mode',
          rootClass: 'oc-mode-toggle',
          buttonClass: 'oc-mode-btn',
          datasetName: 'ocMode',
          noLabelSpan: true,
          noButtonAriaLabel: true,
          noButtonTitle: true,
          options: [
            { value: 'stock', label: 'Stock' },
            { value: 'advanced', label: 'Advanced' },
          ],
          // setMode can refuse (device gone, Battlemage guard, Advanced
          // confirm cancelled, backend failure): the helper flips active
          // optimistically, so revert to the store's authoritative mode
          // whenever the store did not land on the clicked value. On
          // success the store set re-renders this page with a fresh control.
          onChange: async (mode) => {
            await setMode(mode);
            const liveMode = ctx.store.get().ocMode;
            if (liveMode !== mode) ocModeControl?.setValue(liveMode);
          },
        })
      : null;
    if (ocModeToggle) ocModeControl = ocModeToggle;
    // --- General Reset to Defaults: host-coordinated recovery transaction ---
    // The host owns admission, this GPU's profile reconciliation, the journal
    // disposition and the stock read-back proof. The renderer only asks: a
    // host that cannot run the transaction disables the action with the
    // visible reason below instead of falling back to an unguarded
    // api.resetToDefaults write that could desynchronize an active profile.
    const generalResetButton = el('button', {
      type: 'button',
      class: 'btn btn-ghost btn-sm tuning-reset-defaults',
      text: TUNING_RESET_LABEL,
      'aria-describedby': 'tuning-reset-reason',
    }) as HTMLButtonElement;
    const generalResetReason = el('span', {
      id: 'tuning-reset-reason',
      class: 'tuning-control-description tuning-reset-reason',
      hidden: true,
      text: '',
    });
    const generalResetCol = el('div', { class: 'oc-mode-col tuning-reset-col' }, [
      generalResetButton,
      generalResetReason,
    ]);
    const resetDeviceNow = (): DeviceInfo | null => {
      const live = ctx.store.get();
      return live.devices.find((row) => row.id === live.deviceId) ?? null;
    };
    const resetAvailabilityNow = () => tuningResetAvailability({
      bridge: api,
      mockOrPreview: ctx.store.get().health?.backend === 'mock',
      expectedTarget: gpuApplyTargetOptions(resetDeviceNow()).expectedTarget ?? null,
      writeBusy: writeOwner !== null || tuningSuperviseBlocksWrites(supervise),
    });
    const paintGeneralReset = (): void => {
      const availability = resetAvailabilityNow();
      const busy = generalResetBusy;
      generalResetButton.textContent = busy ? TUNING_RESET_BUSY_LABEL : TUNING_RESET_LABEL;
      generalResetButton.disabled = busy || !availability.available;
      generalResetButton.setAttribute('aria-busy', busy ? 'true' : 'false');
      const focusedId = ctx.store.get().deviceId;
      const notice = generalResetNotice && generalResetNotice.deviceId === focusedId
        ? generalResetNotice.text
        : null;
      const reason = notice ?? (busy ? null : availability.reason);
      generalResetReason.textContent = reason ?? '';
      generalResetReason.hidden = !reason;
      generalResetButton.title = reason
        ?? 'Restore driver defaults through the host recovery transaction.';
    };
    generalResetPaint = paintGeneralReset;
    generalResetButton.addEventListener('click', () => {
      if (generalResetBusy) return;
      generalResetNotice = null;
      paintGeneralReset();
      void (async () => {
        const deviceId = ctx.store.get().deviceId;
        if (deviceId === null) return;
        // Bind every step of THIS reset to the device it was invoked on: a
        // focus switch behind the confirmation dialog must never pair one
        // adapter's id with another's identity hint.
        const resetDevice = (): DeviceInfo | null => {
          const live = ctx.store.get();
          return live.devices.find((row) => row.id === deviceId) ?? null;
        };
        // The physical key the write was claimed on: the post-reply read must
        // still be THAT adapter before it is published or trusted as proof.
        let claimedDeviceKey = '';
        const result = await runTuningReset({
          api,
          deviceId,
          deviceKey: resetDevice()?.deviceKey ?? ctx.store.get().caps?.deviceKey ?? '',
          resolveDevice: resetDevice,
          mockOrPreview: ctx.store.get().health?.backend === 'mock',
          confirm: () => {
            const target = resetDevice();
            return showConfirmModal({
              title: TUNING_RESET_CONFIRM_TITLE,
              subtitle: target?.name ?? caps.deviceName ?? undefined,
              body: TUNING_RESET_CONFIRM_BODY,
              confirmLabel: TUNING_RESET_CONFIRM_LABEL,
              confirmClass: 'btn btn-danger',
            });
          },
          isWriteBusy: () => writeOwner !== null || tuningSuperviseBlocksWrites(supervise),
          claimWrite: () => {
            const live = ctx.store.get();
            const key = resetDevice()?.deviceKey ?? live.caps?.deviceKey ?? '';
            const token = claimTuningWrite('reset', deviceId, key);
            if (token === null) return null;
            claimedDeviceKey = key;
            return () => { releaseTuningWrite(token); };
          },
          onBusy: (busy) => {
            generalResetBusy = busy;
            generalResetPaint?.();
          },
          announce: (tone, title, message) => toast(tone, title, message),
          refresh: async (id) => {
            const [freshState, freshCaps, modeResult] = await Promise.all([
              api.getCurrentSettings(id),
              api.getCapabilities(id),
              api.ocModeGet(id).catch(() => null),
            ]);
            // A device switch while the reset was in flight: the session id
            // alone is not identity (it can be reused), so require the same
            // physical key the write was claimed on before publishing - and
            // therefore before onProvenStock can clear the VF latch.
            const live = ctx.store.get();
            if (!resetReadStillTargets({
              focusedDeviceId: live.deviceId,
              focusedDeviceKey: focusedDeviceKey(live),
              expectedDeviceId: id,
              expectedDeviceKey: claimedDeviceKey,
            })) return null;
            ctx.store.set({
              state: freshState,
              caps: freshCaps,
              ...(modeResult ? { ocMode: modeResult.ocMode === 'advanced' ? 'advanced' : 'stock' } : {}),
            });
            return { state: freshState, caps: freshCaps };
          },
          onProvenStock: (freshState, freshCaps) => {
            const key = freshCaps.deviceKey ?? resetDevice()?.deviceKey ?? '';
            if (!key) return;
            const curve = freshCaps.controls?.vfCurve === true;
            // The same POSITIVE stock proof the supervised reset requires:
            // an unproven read never clears the shared VF cleanup latch.
            if (!resetStockIsProven(freshState as unknown as Record<string, unknown>, freshCaps, { curve })) return;
            recordVfVerifiedStockRecovery(key);
            syncVfLatchActive(key);
            updateFloating();
          },
        });
        // The host may have deactivated this GPU's profile: re-read the
        // mapping so the toolbar tag and the Save/Override label cannot stay
        // stale (a plain reset is refreshed too - it is the same read).
        if (result.kind === 'success') void refreshProfileTag?.();
        // A timeout that has not settled keeps its notice: the host worker
        // still owns the flight and a retry must wait for it.
        const notice = result.kind === 'success' || result.kind === 'cancelled'
          ? null
          : result.kind === 'timeout' && result.settled
            ? 'Recovery settled. Verify the settings before further tuning.'
            : result.message || null;
        generalResetNotice = notice === null ? null : { deviceId, text: notice };
        generalResetPaint?.();
      })().catch((caught) => {
        toast('error', 'Reset to defaults failed', caught instanceof Error ? caught.message : String(caught));
      });
    });
    paintGeneralReset();
    // --- end General Reset to Defaults ---

    const modeRow = el('div', { class: 'oc-mode-row' }, [
      // Battlemage has one native tuning surface, so the legacy global
      // Stock/Advanced control is hidden there. Alchemist-only and mixed
      // configurations keep the control when the focused adapter is A-series.
      ...(ocModeToggle
        ? [el('div', { class: 'oc-mode-col oc-mode-col-mode' }, [
            el('span', { class: 'oc-mode-label', text: 'OC mode' }),
            ocModeToggle.element,
          ])]
        : []),
      el('div', { class: 'profile-save-col' }, [profileTagRow]),
      generalResetCol,
    ]);

    const metric = (key: 'fan' | 'temperature' | 'power', label: string): HTMLElement => {
      const value = el('strong', { class: 'tuning-telemetry-value', text: '—' });
      if (!tuningTelemetryNodes) tuningTelemetryNodes = { fan: value, temperature: value, power: value };
      tuningTelemetryNodes[key] = value;
      return el('div', { class: `tuning-telemetry-metric tuning-telemetry-${key}` }, [
        el('span', { class: 'tuning-telemetry-label', text: label }),
        value,
      ]);
    };
    const telemetryStrip = el('section', { class: 'tuning-telemetry-strip', 'aria-label': 'Live GPU telemetry' }, [
      metric('fan', 'Fan speed'),
      metric('temperature', 'GPU temperature'),
      metric('power', 'GPU power'),
    ]);
    updateTuningTelemetry(ctx.store.get().latestSample);

    const renderTuningSurface = (): void => {
      if (!viewContainer) return;
      clear(viewContainer);
      const controlOrder = ['gpuFreqOffsetMhz', 'vramFreqOffsetGts', 'powerLimitW', 'gpuVoltOffsetV', 'tempLimitC'];
      const orderedControls = controlOrder.filter((key) => controls.includes(key));
      fanEditorHost = el('div', { class: 'tuning-fan-editor-host', 'aria-label': 'Fan tuning and hibernation settings' });
      renderFanEditor(fanEditorHost, ctx);
      // Two INDEPENDENT collapsible sections. Each toggle flips + persists
      // only its own state (default expanded). Collapsing never re-renders:
      // the bodies below are the same DOM the controls/editor already built,
      // so drafts (slider, typed value, curve points) survive untouched.
      tuningControlsCollapsedState = readTuningSectionCollapsed('controls');
      fanEditorCollapsedState = readTuningSectionCollapsed('fanEditor');
      // The Auto Tuning entry (note or button) is built first so a visible
      // availability note can be referenced as the toggle's description.
      // It stays a SIBLING of the toggle in the heading actions: the
      // aria-label keeps the toggle's accessible name ("Collapse Tuning
      // Controls") unpolluted, and the note is never a nested control.
      const autoOcEntry = createAutoOcOpenButton(ctx);
      const autoOcNote = autoOcEntry.querySelector<HTMLElement>('.auto-oc-entry-note');
      const controlsToggle = collapsibleSectionToggleButton({
        name: 'Tuning Controls',
        controlsId: 'tuning-controls-collapse-body',
        collapsed: tuningControlsCollapsedState,
        toggleClass: 'tuning-section-toggle',
        headingCopyClass: 'tuning-section-heading-copy',
        chevronClass: 'tuning-section-chevron',
        title: { text: 'Tuning Controls', className: 'card-title tuning-section-title', wrapText: true },
        trailing: { text: 'Only controls and ranges supported by this GPU are shown.', className: 'tuning-control-description' },
        describedBy: autoOcNote && !autoOcNote.hidden ? AUTO_OC_ENTRY_NOTE_ID : null,
        onToggle: () => {
          tuningControlsCollapsedState = !tuningControlsCollapsedState;
          writeTuningSectionCollapsed('controls', tuningControlsCollapsedState);
          setTuningSectionCollapsed(tuningControlsBody, tuningControlsToggle, 'Tuning Controls', tuningControlsCollapsedState, true);
        },
      });
      tuningControlsToggle = controlsToggle;
      fanStoreMode = ctx.store.get().state?.fanMode ?? null;
      const fanHeadingModeNodeLocal = el('span', { class: 'fan-heading-mode', text: '' });
      fanHeadingModeNode = fanHeadingModeNodeLocal;
      const fanPendingDot = el('span', { class: 'tuning-pending-dot', hidden: true, title: 'Unapplied fan changes', 'aria-hidden': 'true' });
      fanPendingDotNode = fanPendingDot;
      const fanPendingSr = el('span', { class: 'tuning-section-sr-only', hidden: true, text: ' unapplied changes' });
      fanPendingSrNode = fanPendingSr;
      const fanToggle = collapsibleSectionToggleButton({
        name: fanToggleName(),
        controlsId: 'fan-section-collapse-body',
        collapsed: fanEditorCollapsedState,
        toggleClass: 'tuning-section-toggle',
        headingCopyClass: 'tuning-section-heading-copy',
        chevronClass: 'tuning-section-chevron',
        title: { text: 'Fan Curve', className: 'card-title tuning-section-title', wrapText: true, extra: [fanHeadingModeNodeLocal, fanPendingDot, fanPendingSr] },
        trailing: { text: 'Fan mode and curve settings for this GPU.', className: 'tuning-control-description' },
        onToggle: () => {
          fanEditorCollapsedState = !fanEditorCollapsedState;
          writeTuningSectionCollapsed('fanEditor', fanEditorCollapsedState);
          applyFanEditorCollapseState(true);
        },
      });
      fanSectionToggle = fanToggle;
      // M25: the Advanced (VRAM overclocking) section is REMOVED - VRAM now
      // lives in the main card stack (CONTROL_ORDER) below Core-Offset on
      // Battlemage devices. The gpuLock editor + vfCurve/vramVoltOffset rows
      // are gone per the user (profiles can still apply those values via the
      // state machinery - documented).
      tuningControlsBody = collapsibleSectionBody({ id: 'tuning-controls-collapse-body', className: 'tuning-collapse-body', children: [
        el('div', { class: 'tuning-collapse-inner' }, [
          controls.length > 0
            ? el('div', {
                class: `card-stack oc-stack${isAlchemistGpuName(caps.deviceName, caps) ? ' oc-stack-alchemist-power-half' : ''}`,
              }, orderedControls.map(buildCard))
            : el('div', { class: 'card', text: 'No overclocking controls are available on this device.' }),
        ]),
      ] });
      const controlsHeading = el('h2', { class: 'tuning-section-heading' }, [controlsToggle]);
      const controlSurface = el('section', { class: 'card tuning-control-surface', 'aria-label': 'Tuning Controls' }, [
        el('div', { class: 'tuning-control-heading collapsible-section-heading' }, [
          controlsHeading,
          el('div', { class: 'tuning-control-heading-actions' }, [
            // Auto Tuning opens an in-app floating modal. The entry point is
            // present in every build kind; the native gate decides live runs.
            // It stays a SIBLING of the heading toggle: two independent
            // controls, never a nested button.
            autoOcEntry,
          ]),
        ]),
        tuningControlsBody,
        // Global Apply stays OUTSIDE the collapsible body, in its existing
        // slot directly above the fan section: collapsing Tuning Controls
        // can never hide a pending Apply (the bar itself is display:none
        // while clean, exactly as before). The old footer row is gone.
        generalActions,
      ]);
      // The fan editor is its own section (same flat surface + heading
      // grammar as Tuning Controls, reusing the tuning-control-surface class
      // so the scoped fan-card CSS keeps applying). The WHOLE section
      // collapses as one unit - mode row, curve editor, Arc Hibernation
      // Fix and the fan Apply button - leaving only this heading: the
      // heading suffix + pending dot (paintFanHeadingState) carry the
      // active mode and unapplied-change signal while collapsed.
      fanSectionBody = collapsibleSectionBody({ id: 'fan-section-collapse-body', className: 'tuning-collapse-body', children: [
        el('div', { class: 'tuning-collapse-inner' }, [fanEditorHost]),
      ] });
      const fanHeading = el('h2', { class: 'tuning-section-heading' }, [fanToggle]);
      const fanSection = el('section', { class: 'card tuning-control-surface tuning-fan-section', 'aria-label': 'Fan Curve' }, [
        el('div', { class: 'tuning-control-heading tuning-fan-heading collapsible-section-heading' }, [fanHeading]),
        fanSectionBody,
      ]);
      // B4b: the supervised window renders inside the control surface, above
      // the heading (order 0), and repaints from the live state on every
      // render - a caps change or navigation must not lose a running stress
      // test.
      superviseHost = el('section', {
        class: 'card tuning-supervise',
        hidden: true,
        'aria-label': STABILITY_TEST_NAME + ' (supervised tuning)',
      });
      controlSurface.prepend(superviseHost);
      paintSupervise();
      viewContainer.append(controlSurface, fanSection);
      // Restore the persisted collapse states on this fresh DOM (no
      // animation - a re-render must land in its settled state).
      setTuningSectionCollapsed(tuningControlsBody, tuningControlsToggle, 'Tuning Controls', tuningControlsCollapsedState, false);
      applyFanEditorCollapseState(false);
      paintFanHeadingState();
      lockCurrentNode = viewContainer.querySelector<HTMLElement>('.gpu-lock-current');
      // M17f: the power-limit card's sysman read-out - the boot one-shot
      // fetch (per-apply refreshes happen in the apply paths).
      sysmanLimitsNode = viewContainer.querySelector<HTMLElement>('.oc-sysman-limits');
      // M17f (step-4 N1): a FULL RE-RENDER (caps change - an OC-mode
      // toggle / featureset swap / device switch) must re-apply the Lock
      // presentation from the CURRENT lockMode - the volt card + the
      // offset slider hidden + the 'GPU Lock' title + the drafts/prefill
      // (the module-level lockMode survives resetPageState).
      applyLockPresentation();
      refreshLockReadout();
      refreshLockEditor();
      void refreshSysmanLimits(ctx.store.get().deviceId);
      void refreshSysmanVoltageOffset(ctx, ctx.store.get().deviceId);
    };

    // B4b (shipped): the supervised manual-apply window is the validation
    // stress test (Auto Tuning's 60 s final-validation window) started by
    // `startSupervisedSoak` once an opted-in tuning
    // write lands (see the block above `tuningPage`). It owns NO recovery: B2's native lease is the
    // durability, so this apply never journals and never restores on its own.
    // M9: `only` - the per-card apply path: the SAME machinery (waiver
    // gate, elevation toast, busy state, per-control toasts + the applied
    // reference) with a single-control payload `{ [key]: value }`.
    const apply = async (ctx: PageContext, only?: string) => {
      // The OWNER, not the UI mirror: a re-render must not free the slot.
      if (writeOwner !== null) return;
      // B4b: the open window owns the tuning surface until it settles, so a
      // second apply can never race the host's validation/revert decision.
      if (tuningSuperviseBlocksWrites(supervise)) {
        toast('info', STABILITY_TEST_NAME + ' in progress',
          'Wait for the stability test to settle before applying again.');
        return;
      }
      // Keyboard activation can reach Apply without a native input blur.
      const editingInput = document.activeElement;
      if ((!only || only === 'vfCurve') && vfCurveMode
        && editingInput instanceof HTMLInputElement && editingInput.matches('.vf-curve-readout-input')) {
        editingInput.dispatchEvent(new Event('change', { bubbles: true }));
      }
      const live = ctx.store.get();
      const deviceId = live.deviceId;
      if (deviceId === null || !caps) return;
      const selectedDevice = live.devices.find((device) => device.id === deviceId) ?? null;
      const requestedDeviceKey = selectedDevice?.deviceKey ?? null;
      const applyGeneration = vfCurvePageGeneration;
      const applyContextIsCurrent = (): boolean => {
        const current = ctx.store.get();
        const currentDeviceKey = current.devices.find((device) => device.id === current.deviceId)?.deviceKey ?? null;
        return vfCurveEditorContextIsCurrent(deviceId, current.deviceId, requestedDeviceKey,
          currentDeviceKey, currentPage() === 'tuning', applyGeneration, vfCurvePageGeneration);
      };
      if (vfCurveRefreshBusy && (only === 'vfCurve' || (vfCurveSupported && (vfCurveMode || vfCurveNativeApplyDraft !== null)))) {
        toast('info', 'VF curve refresh in progress', 'Wait for the driver read to finish before applying or resetting the VF curve.');
        return;
      }
      if (vfCurveStale && (only === 'vfCurve' || (vfCurveSupported && (vfCurveMode || vfCurveNativeApplyDraft !== null)))) {
        toast('info', 'VF curve snapshot is stale', 'Refresh from driver before applying or resetting the VF curve.');
        return;
      }
      // M17e (S1c)/M22: the ATOMIC payload compositions. The OFFSET applies
      // (the per-card chips for gpuFreqOffsetMhz / gpuVoltOffsetV AND the
      // floating apply in Offset mode) carry the OFFSETS ONLY - the M17e-era
      // (0,0) gpuLock companion is REMOVED because on driver 32.0.101.8974 a
      // {0,0} GpuLockSet write is NOT a no-op unlock - it switches the driver
      // into a LOCK MODE (idle pinned 300 MHz, offsets inert, persists until
      // reboot); IGS/Arc OC Tool never write the lock API, which is exactly
      // why their offsets work. The OFFSET payloads now match them. Power
      // Limit + Temp Limit NEVER ride the payload (the user's rule - the
      // lock apply never resets them and their applies never touch the
      // lock). The LOCK apply is composed by the lock editor itself (the
      // lock-mode branch - the floating apply is force-hidden in Lock mode).
      if (only === 'vfCurve' && !canApplyVfCurve()) {
        if (vfLatchActive && vfCurveNativeApplyDraft === null) {
          toast('error', 'VF cleanup pending — custom curve locked', 'Stage stock recovery in the VF banner, apply stock, then retry.');
          return;
        }
        if (vfCurveStale) {
          toast('info', 'VF curve snapshot is stale', 'Refresh from driver before applying this curve.');
          return;
        }
        toast('info', 'LIVE VF curve unavailable', 'The STOCK curve is shown as a reference. A verified LIVE curve or an explicit STOCK reset is required before applying.');
        return;
      }
      let settings: VfNormalizationSettings;
      const vfCurveApplyPayload = (): Array<{ voltageV: number; freqMhz: number }> => (
        vfCurveNativeApplyDraft ?? vfCurveDraft
      ).map((point) => ({ ...point }));
      if (only === 'vfCurve') {
        settings = {
          vfCurve: vfCurveApplyPayload(),
          ...(vfCurveNativeApplyDraft !== null ? { vfCurveResetToDefault: true } : {}),
        };
      } else if (only !== undefined) {
        settings = buildScalarSettings({ [only]: values[only] }, { hiddenNegativeControls });
      } else {
        // Global Apply: dirty-only. The per-card buttons still send their
        // precise single control; this batch sends exactly the controls the
        // chip state machine reports dirty, plus the curve when it is active.
        const keys = floatingApplyKeysNow();
        if (keys.length === 0) {
          toast('info', 'No pending changes', 'Adjust a control before applying.');
          return;
        }
        const curveRequested = keys.includes('vfCurve');
        if (curveRequested && !canApplyVfCurve()) {
          if (vfLatchActive && vfCurveNativeApplyDraft === null) {
            toast('error', 'VF cleanup pending — custom curve locked', 'Stage stock recovery in the VF banner, apply stock, then retry.');
          } else if (vfCurveStale) {
            toast('info', 'VF curve snapshot is stale', 'Refresh from driver before applying this curve.');
          } else {
            toast('info', 'LIVE VF curve unavailable', 'The STOCK curve is shown as a reference. A verified LIVE curve or an explicit STOCK reset is required before applying.');
          }
          return;
        }
        settings = buildFloatingApplySettings(keys, values, {
          hiddenNegativeControls,
          vfCurve: curveRequested ? vfCurveApplyPayload() : undefined,
          vfCurveResetToDefault: curveRequested && vfCurveNativeApplyDraft !== null,
        });
        if (Object.keys(settings).length === 0) {
          toast('info', 'No pending changes', 'Adjust a control before applying.');
          return;
        }
      }
      if (settings.vfCurve && vfCurveNativeApplyDraft === null
        && (vfCurveDisplaySource === 'live' || vfCurveDisplaySource === 'draft')
        && isValidNativeVfCurve(vfCurveObservedLive, curveBounds)
        && isValidNativeVfCurve(vfCurveApplied, curveBounds)
        && vfCurveApplied.length === settings.vfCurve.length) {
        // Carry the untouched LIVE before-image so the setter can preserve
        // explicit voltage edits against its fresh native voltage origin.
        settings.vfCurveBaseline = vfCurveApplied.map((point) => ({ ...point }));
      }
      // Session-only manual mode flags (MD2): bounded omits both flags
      // (the S1 Bounded contract); explicit strict/adaptive ride this
      // direct manual payload only (never a STOCK reset). Profile/
      // search/Auto Tuning paths never compose settings here, so they
      // can never carry a flag, and manual composition strips any
      // restore marker so this path can never take the restore verdict.
      settings = withVfNormalizationMode(
        settings, vfNormalizationMode, vfCurveNativeApplyDraft !== null,
      );
      if (!validateSettingsPayload(settings)) {
        toast('error', 'Apply aborted', 'The settings payload failed validation - this is a bug.');
        return;
      }
      const requestedKeys = Object.keys(settings)
        .filter((key) => key !== 'vfCurveBaseline' && key !== 'vfCurveResetToDefault'
          && key !== 'vfCurveAdaptiveNormalization' && key !== 'vfCurveStrictNormalization');
      const batchToast = only === undefined && requestedKeys.length > 1;
      // The opt-in stress test, resolved ONCE and sent to the native owner:
      // it writes the durable manual-apply lease ONLY when this is true, so an
      // apply-only write (toggle off, reset to default, or a stock-equalling
      // payload) leaves no lease behind - no boot restore, no Auto Tuning
      // block. The same boolean gates the post-write window below.
      const stressTestRequest = tuningStressTestShouldRun(
        stressTestOptIn,
        requestedKeys.filter((key) => TUNING_SOAK_CONTROLS.includes(key)),
        tuningPayloadIsStock(settings as unknown as Record<string, unknown>, {
          defaults: Object.fromEntries(Object.entries(caps.ranges).map(([key, range]) => [key, range.default])),
          stockCurve: vfCurveDefault,
        }),
      );
      const applyOptions = { ...gpuApplyTargetOptions(selectedDevice), stressTest: stressTestRequest };
      const deviceName = caps.deviceName || 'this GPU';
      let retryAfterWaiver = false;
      // Take the ONE write slot BEFORE the first await (the waiver dialog):
      // a re-render in between cannot hand the slot to a second click.
      const ownerToken = claimTuningWrite('apply', deviceId, requestedDeviceKey ?? '');
      if (ownerToken === null) {
        toast('info', 'Apply in progress', 'Wait for the current write to finish.');
        return;
      }
      vfCurveApplyPending = true;
      // MD4 pending accuracy: repaint now so the editor never claims
      // 'Applied' (or a verified overlay) for a still-pending request.
      updateVfCurveEditorNote?.();
      refreshChip('gpuFreqOffsetMhz');
      // A newer write retires an older SETTLED verdict before it starts, and
      // every write claims the next generation: a settled banner from an older
      // write must not keep describing a tuple this write replaces.
      retireSettledSupervise();
      tuningWriteGeneration += 1;
      try {
        // M3-C review F4: the waiver gate reads the LIVE store's caps, never
        // the render-closure caps - an in-session acceptance (this session's
        // waiver-accept) must not re-prompt on the next apply. The closure
        // caps lag until a re-render (the post-apply store update is a
        // content-only caps change that does not re-render the page).
        // M17 (B50-class): OC-locked devices (overclockingSupported === false)
        // have no waiver - the gate is skipped (uniform with every apply path;
        // unreachable today on no-OC devices, but the guard keeps the whole
        // waiver surface uniform).
        const decision = await ensureWaiver(deviceId, live.caps?.waiverAccepted === true, deviceName, live.caps?.overclockingSupported !== false, selectedDevice);
        // Ownership by PHYSICAL identity after the await: a GPU switch (or a
        // reindexed id) must not receive this write's result.
        if (!applyContextIsCurrent() || !targetStillFocused(ctx.store.get(), deviceId, requestedDeviceKey ?? '')) return;
        if (decision === 'cancelled') {
          toast('info', 'Apply cancelled', 'The warranty waiver must be accepted before overclocking.');
          return;
        }
        // M4-A: an in-page acceptance patches the store caps IMMEDIATELY (not
        // only post-apply) - the dashboard's waiver health row flips green on
        // the next caps-change re-render, and stays green even if the apply
        // below then fails/throws.
        {
          const cur = ctx.store.get();
          if (cur.caps && cur.caps.waiverAccepted !== true) {
            ctx.store.set({ caps: { ...cur.caps, waiverAccepted: true } });
          }
        }
        // M3-C-D: no per-apply extended-range confirm - the mode gate in main
        // is the honesty (stock refuses, advanced already warned at enable).
        // M2C-C: a non-elevated product app delegates the apply to the
        // elevated self-worker (one UAC prompt) - explain BEFORE the prompt.
        // M4-D2: the distributed EXE requests administrator access; retain the
        // worker path for development and legacy non-elevated sessions.
        if (ctx.store.get().workerApply && !ctx.store.get().elevated) {
          toast('info', 'Administrator approval needed', ELEVATION_TOAST_TEXT);
        }
        // M2b-B no-op suppression compares against the PRE-apply state: a
        // control whose value already equals the driver read-back stays
        // silent on success.
        const before = currentState;
        // Deep-copy the submitted curve BEFORE it leaves the editor: the
        // retained requested (dashed) curve must never alias the payload.
        if (settings.vfCurve) vfCurveRequested = settings.vfCurve.map((point) => ({ ...point }));
        const { result, state: fresh } = await api.applySettings(deviceId, settings, applyOptions);
        // A LANDED opted-in write starts its BOUND run HERE - before any page
        // context guard. Supervision belongs to the apply's origin (the device
        // captured at admission), so a page that went stale while the write was
        // in flight still gets the run the write asked for.
        if (stressTestRequest === true) {
          const landed = tuningSoakTrigger(
            settings as unknown as Record<string, unknown>,
            result.perControl,
            (key) => isNoopApply(key, settings, before as DeviceState),
            fresh ? tuningStateIsStock(fresh, caps) : null,
          );
          if (tuningStressTestShouldRun(stressTestRequest, landed)) {
            void startSupervisedSoak(deviceId, requestedDeviceKey ?? '');
          }
        }
        if (!applyContextIsCurrent()) return;
        // M1 risk note: IGS may change OC state - refresh after every apply.
        // M3-C-F: EVERY card refreshes from the fresh state in place (the
        // "Driver:" readout, the slider, the chips) - no navigation needed.
        // M3-C review F2: only store a NON-NULL fresh state - a refusal
        // envelope's null state must never null the store's device state
        // (the page would render 'Loading device capabilities…' forever and
        // The refusal envelope may not contain a fresh state.
        if (fresh) {
          currentState = fresh;
          // A negative Sysman undervolt can extend the V/F curve and make the
          // IGCL frequency-offset getter report a derived positive value. When
          // this payload did not request a frequency offset, keep the user's
          // current value so the derived value is never shown as a core clock
          // or captured by a profile save.
          if (!('gpuFreqOffsetMhz' in settings)) {
            const priorOffset = before?.gpuFreqOffsetMhz;
            if (typeof priorOffset === 'number' && Number.isFinite(priorOffset)) {
              fresh.gpuFreqOffsetMhz = priorOffset;
            }
          }
          // Update our native comparison references before publishing our own
          // verified apply result. A following state push must compare against
          // this LIVE result rather than the old editor's before-image.
          if (result.perControl.vfCurve?.ok) {
            const verifiedLive = result.perControl.vfCurve.readBackCurve ?? fresh.vfCurve;
            const battlemage = isBattlemageGpuName(caps.deviceName);
            vfCurveObservedLive = observeVfCurveSnapshot(vfCurveObservedLive ?? null, verifiedLive, curveBounds, battlemage).points;
            vfCurveObservedStock = observeVfCurveSnapshot(vfCurveObservedStock ?? null, fresh.vfCurveDefault, curveBounds, battlemage).points;
          }
          ctx.store.set({ state: fresh });
        }
        const zeroVoltageApplied = settings.gpuVoltOffsetV === 0
          && result.perControl.gpuVoltOffsetV?.ok === true;
        if (zeroVoltageApplied && currentState) {
          currentState = { ...currentState, gpuVoltOffsetV: 0 };
          ctx.store.set({ state: currentState });
        }
        // M3-A: record the last-apply outcome (honest: ok with what
        // changed / failed with the first error). M16: the dashboard OC
        // status row no longer displays this record (the row derives its
        // stock-state verdict from the live driver read-back) - the store
        // slot is kept because the apply paths still record it (M16 review
        // nit 1), it feeds the boot-fetch outcome mapping in app.ts, and
        // nothing in the UI reads it anymore.
        {
          const changed = Object.entries(result.perControl)
            .filter(([k, per]) => per.ok && !isNoopApply(k, settings, before as DeviceState))
            .map(([k]) => CONTROL_LABELS[k] ?? k);
          const failed = Object.entries(result.perControl)
            .filter(([, per]) => !per.ok)
            .map(([k, per]) => `${CONTROL_LABELS[k] ?? k}: ${per.verification === 'unverified'
              ? 'accepted by the driver but unverified'
              : per.message ?? per.errorCode ?? 'failed'}`)
            .join('; ');
          ctx.store.set({
            lastApply: {
              ok: result.ok,
              at: Date.now(),
              detail: result.ok
                ? (changed.length > 0 ? `${changed.join(', ')} applied` : 'OC apply ok (nothing changed)')
                : failed,
            },
          });
        }
        for (const [key, per] of Object.entries(result.perControl)) {
          const range = caps.ranges[key];
          const vfOutcome = key === 'vfCurve'
            ? classifyVfApplyOutcome(per, settings.vfCurve, per.readBackCurve, requestedDeviceKey)
            : null;
          let vfStockUnlockToast = false;
          if (vfOutcome?.latched) {
            syncVfLatchActive(requestedDeviceKey);
            updateVfCurveEditorNote?.();
            updateFloating();
          }
          // ok:true with cleanupPending:true (latched reset whose post-verify
          // failed) is a FAILURE presentation: never 'Applied', never unlocked.
          if (!per.ok || vfOutcome?.latched) {
            if (key === 'vfCurve' && isValidNativeVfCurve(per.readBackCurve, curveBounds) && applyContextIsCurrent()) {
              vfCurveVerifiedEffective = per.readBackCurve.map((point) => ({ ...point }));
            }
            // Keep the requested draft on a failed or unverified write.
            // F3 instant: refusals carry the composed actionable message;
            // hard errors keep the errorCode mapping (M17d item 0b: the
            // preference is the shared applyFailureText - the per-control
            // message wins, the errorCode mapping is the driver-shaped
            // fallback - never the 'clamps' lie for a gate refusal).
            const driverAdjustedCurve = key === 'vfCurve'
              && per.errorCode === 'driver-adjusted';
            const driverKeptCurve = key === 'vfCurve' && per.errorCode === 'driver-noop';
            let keptNotice = 'Intel kept the current curve';
            if (driverKeptCurve && isValidNativeVfCurve(per.readBackCurve, curveBounds)) {
              const requested = settings.vfCurve;
              const baseline = settings.vfCurveBaseline ?? before?.vfCurve;
              if (requested && baseline && requested.length === baseline.length && requested.length === per.readBackCurve.length
                && requested.every((point, index) => point.voltageV === baseline[index].voltageV)) {
                const edited = requested.flatMap((point, index) => point.freqMhz !== baseline[index].freqMhz ? [index] : []);
                const kept = new Set(edited.map(index => per.readBackCurve![index].freqMhz));
                if (kept.size === 1) keptNotice = `Intel kept ${[...kept][0]} MHz`;
              }
            }
            // 'unverified' means the driver accepted the write but exposes no
            // authoritative read-back for it (the bundled Alchemist thermal
            // getter reports its stock sentinel). That is not a refusal and a
            // retry cannot confirm it, so it renders as a warning with the one
            // useful action (refresh once the driver settles) - never as a
            // hard failure the user cannot act on.
            const unverified = per.verification === 'unverified';
            // A voltage failure that proves (or leaves possible) a 0 mV
            // offset must never keep a stale green 'Applied' chip: the
            // applied reference is no longer what the driver reports.
            const notRestoredVoltage = key === 'gpuVoltOffsetV' ? voltageNotRestoredText(per) : null;
            if (notRestoredVoltage) delete applied[key];
            if (unverified) {
              toast('warn', `${CONTROL_LABELS[key] ?? key} unverified`, unverifiedApplyText(per));
            } else if (vfOutcome?.rejectText) {
              toast('error', 'VF curve not applied', vfOutcome.rejectText);
            } else if (!driverKeptCurve) {
              toast(
                driverAdjustedCurve ? 'warn' : 'error',
                driverAdjustedCurve ? 'Driver adjusted VF curve' : `${CONTROL_LABELS[key] ?? key} failed`,
                applyFailureText(per, key),
              );
            }
            setCardResult(
              key === 'vfCurve' ? 'gpuFreqOffsetMhz' : key,
              false,
              unverified ? 'Unverified' : driverKeptCurve ? keptNotice : driverAdjustedCurve ? 'Draft kept; LIVE differs' : 'Not applied',
              unverified ? 'neutral' : driverKeptCurve ? 'neutral' : driverAdjustedCurve,
              vfOutcome?.rejectText ?? notRestoredVoltage ?? (unverified
                ? 'The driver accepted the write but its read-back could not confirm it. The value may or may not be applied; refresh after the driver settles and re-check this card.'
                : driverKeptCurve ? 'Intel’s driver kept the current LIVE curve. Your requested draft is still editable; it has not been confirmed as applied.' : undefined),
              notRestoredVoltage ? 'Explain voltage result' : 'Explain Intel curve result',
            );
          } else {
            // B5(a): a control that applied becomes the APPLIED reference -
            // its chip clears and the button hides even while the driver
            // read-back lags. (b) The toast still needs a REAL change vs
            // the pre-apply read-back.
            const wanted = settings[key as keyof typeof settings];
            if (typeof wanted === 'number') applied[key] = wanted;
            if (key === 'vfCurve' && Array.isArray(settings.vfCurve)) {
              // IGCL may adjust a successful write. Show the validated stable
              // LIVE result as the applied curve so the old draft is not
              // submitted again on the next apply.
              const readBackCurve = Array.isArray(per.readBackCurve)
                ? per.readBackCurve
                : currentState?.vfCurve;
              const verifiedCurve = verifiedVfCurveApplySnapshot(per.ok && vfOutcome?.adopt === true, applyContextIsCurrent(), readBackCurve, curveBounds);
              if (verifiedCurve) {
                const adoption = adoptVerifiedEffective(vfCurveRequested, verifiedCurve, curveBounds);
                vfCurveVerifiedEffective = adoption.effective;
                updateVfViewport(verifiedCurve);
                if (Array.isArray(fresh?.vfCurveDefault) && isValidNativeVfCurve(fresh.vfCurveDefault, curveBounds)) {
                  vfCurveDefault = fresh.vfCurveDefault.map(point => ({ ...point }));
                  vfCurveDefaultDisplay = normalizeVfCurvePoints(vfCurveDefault, curveBounds, vfEditorMaxPoints);
                }
                vfCurveApplied = normalizeVfCurvePoints(verifiedCurve, curveBounds, vfEditorMaxPoints);
                // MD4: draft := applied := verified effective (in editor
                // projection), so a normalized adopt is immediately clean
                // and the Applied chip is eligible. The requested curve
                // survives only as the dashed display-only overlay.
                vfCurveDraft = vfCurveApplied.map((point) => ({ ...point }));
                vfCurveDisplaySource = 'live';
                vfCurveRequested = adoption.requestedOverlay
                  ? adoption.requestedOverlay.map((point) => ({ ...point }))
                  : null;
                vfCurveObservedLive = verifiedCurve;
                vfCurveObservedStock = observeVfCurveSnapshot(vfCurveObservedStock ?? null, fresh?.vfCurveDefault, curveBounds, isBattlemageGpuName(caps.deviceName)).points;
                // The native state broadcast may precede this response and
                // freeze the before-image. Our verified success supersedes it.
                vfCurveStale = false;
                vfCurveNativeApplyDraft = null;
                vfCurveWasApplied = per.alreadyActive !== true;
                redrawVfCurveEditor?.();
              }
              // Verified staged-stock success is the ONE in-page clearance:
              // it requires an adopted verified snapshot (verifiedCurve),
              // the explicit stock-reset payload, and no authoritative
              // cleanupPending:true. An absent boolean alone never clears.
              if (verifiedCurve && settings.vfCurveResetToDefault === true
                && vfOutcome?.adopt === true && per.cleanupPending !== true) {
                vfStockUnlockToast = isVfCleanupLatched(requestedDeviceKey ?? caps.deviceKey ?? null);
                recordVfVerifiedStockRecovery(requestedDeviceKey ?? per.deviceKey ?? caps.deviceKey ?? null);
              }
              syncVfLatchActive(requestedDeviceKey ?? caps.deviceKey ?? null);
              updateVfCurveEditorNote?.();
              updateFloating();
              if (vfStockUnlockToast && !batchToast) {
                toast('success', 'Stock VF curve applied — VF editing unlocked', '');
              } else if (vfOutcome?.notice && !batchToast) {
                toast('info', 'VF curve applied', vfOutcome.notice);
              }
            }
            // M17e/M22: the (0,0) unlock entries RODE the M17e-era offset
            // applies - that companion is REMOVED (a {0,0} GpuLockSet write
            // switches the 8974 driver into a lock mode, it never unlocks),
            // so the offset applies can no longer reach this reference; the
            // LOCK editor's own apply path owns the appliedLock sync.
            const adjustedVfCurve = key === 'vfCurve' && (per.normalized === true || per.alreadyActive === true);
            if (!isNoopApply(key, settings, before as DeviceState) && !adjustedVfCurve && !batchToast && !vfStockUnlockToast) {
              const detail = typeof wanted === 'number' && range
                ? formatControlValue(wanted, key, range, caps.deviceName)
                : '';
              toast(
                'success',
                `${CONTROL_LABELS[key] ?? key} applied`,
                detail,
              );
            }
            setCardResult(
              key === 'vfCurve' ? 'gpuFreqOffsetMhz' : key,
              !(key === 'vfCurve' && per.alreadyActive === true),
              key === 'vfCurve' && per.alreadyActive === true ? 'Already active · Adjusted by Intel' : adjustedVfCurve
                ? 'Applied · Adjusted by Intel' : isNoopApply(key, settings, before as DeviceState)
                ? 'No change'
                : 'Applied',
              key === 'vfCurve' && per.alreadyActive === true ? 'neutral' : false,
            );
            // per.ok && no-op -> silent (M2b-B): nothing changed, no toast.
          }
        }
        // The IGCL fresh state cannot carry a negative Alchemist Sysman
        // offset. Read it through the dedicated helper before the final card
        // refresh so the Driver line reflects the actual applied value.
        await refreshSysmanVoltageOffset(ctx, deviceId, zeroVoltageApplied);
        if (!applyContextIsCurrent()) return;
        for (const key of controls) refreshCard(key);
        refreshLockReadout();
        refreshLockEditor();
        
        // M17g: the PL2 '(set)' session state - fed ONLY from the apply
        // envelope's pl2Note (the note fires on EVERY W-unit powerLimitW
        // apply in both modes; a payload without powerLimitW never emits).
        // Per-device (a device switch keeps its own entry); the boot
        // one-shot + the profile/tray applies never feed it - they show
        // the sysman read or '-'.
        // M17n (round-1 S1): the LANDED FLAG rides into the session state
        // (no longer discarded) - the read-out branches the sentence on it
        // (the clamp class's value-accurate sentence keyed on valueW; the
        // refused class keeps its sentence).
        if (result.pl2Note && typeof result.pl2Note.valueW === 'number') {
          pl2SetByDevice.set(deviceId, {
            landed: result.pl2Note.landed === true,
            valueW: result.pl2Note.valueW,
            ...(typeof result.pl2Note.ceilingW === 'number' ? { ceilingW: result.pl2Note.ceilingW } : {}),
            ...(typeof result.pl2Note.requestedW === 'number' ? { requestedW: result.pl2Note.requestedW } : {}),
          });
        }
        // M17f: the PL2 read-out freshness = per-apply - refresh the sysman
        // line after every apply (the power limit may have moved the burst
        // domain via the companion sync; the '(set)' fallback re-renders
        // from the session state just fed).
        // Wait for the fresh read before resolving the apply flow. This keeps
        // the visible PL1/PL2 line from briefly (or permanently, when a
        // verifier samples immediately) showing the boot value after a new
        // power-limit apply.
        if (!isBattlemageGpuName(caps.deviceName)) await refreshSysmanLimits(deviceId);
        if (!applyContextIsCurrent()) return;
        if (!result.ok) {
          // The waiver may have been lost on the device (e.g. driver reset).
          const freshCaps = await api.getCapabilities(deviceId);
          if (!applyContextIsCurrent()) return;
          ctx.store.set({ caps: freshCaps });
          // M4-B: a waiver-not-set failure must not dead-end the
          // first apply with a confusing error - re-prompt the waiver dialog
          // AUTOMATICALLY (the store flag was just refreshed, so the dialog
          // shows) and retry ONCE. Never a loop; on success the counter
          // resets, so a later driver-side loss still gets its own retry.
          if (shouldRetryWaiverApply(result, waiverRetryCount)) {
            waiverRetryCount += 1;
            const live2 = ctx.store.get();
            const decision = await ensureWaiver(deviceId, live2.caps?.waiverAccepted === true, deviceName, live2.caps?.overclockingSupported !== false, selectedDevice);
            if (!applyContextIsCurrent()) return;
            if (decision === 'accepted') {
              // The store caps flag must be patched BEFORE the retry - the
              // retry re-enters the pre-apply waiver gate, which reads the
              // store flag; without the patch it would re-show the dialog
              // (the user just accepted - no second prompt).
              const cur3 = ctx.store.get();
              if (cur3.caps && cur3.caps.waiverAccepted !== true) {
                ctx.store.set({ caps: { ...cur3.caps, waiverAccepted: true } });
              }
              retryAfterWaiver = true;
            }
          }
        } else {
          waiverRetryCount = 0;
          ctx.store.set({ caps: { ...caps, waiverAccepted: true } });
        }
        // One aggregate outcome for a multi-control batch. Per-control
        // failures already toasted and kept their drafts; a partial batch
        // must never read as a bare success.
        if (only === undefined && batchToast && !retryAfterWaiver) {
          const outcome = floatingApplyOutcome(requestedKeys, result.perControl, (key) => CONTROL_LABELS[key] ?? key);
          if (outcome) toast(outcome.kind, outcome.title, outcome.message);
        }
      } catch (err) {
        if (!applyContextIsCurrent()) return;
        // M2C-C: a declined/denied UAC prompt surfaces here with the honest
        // message (Apply requires administrator approval).
        const msg = err instanceof Error ? err.message : String(err);
        ctx.store.set({ lastApply: { ok: false, at: Date.now(), detail: msg } });
        if (only !== undefined) setCardResult(only === 'vfCurve' ? 'gpuFreqOffsetMhz' : only, false, 'Not applied');
        if (msg.includes('administrator approval') || msg.includes('Administrator approval')) {
          toast('error', 'Apply requires administrator approval', msg);
        } else {
          toast('error', 'Apply failed', msg);
        }
      } finally {
        // Release ONLY our own token: a stale reply can never free a slot a
        // newer operation owns, and a stale page never keeps Apply wedged.
        vfCurveApplyPending = false;
        releaseTuningWrite(ownerToken);
      }
      // Release busy before re-entering, retaining the original card scope.
      if (retryAfterWaiver && applyContextIsCurrent()) await apply(ctx, only);
    };

    const tuningSubtitle = controls.length === 0
      ? 'Review live GPU telemetry and fan behavior for this device.'
      : 'Adjust GPU limits and fan behavior. Changes apply when you choose Apply.';
    // Keep focused-GPU selection in the page hero, alongside the active
    // adapter context. The shared selector still owns stable physical-GPU
    // routing and intentionally disappears for a single-device session.
    const deviceSelect = buildDeviceSelect(ctx.store, (id) => void selectDevice(id));
    const tuningHero = pageHero({
      kicker: 'GPU CONTROL',
      title: 'Tuning',
      subtitle: tuningSubtitle,
      heroClass: 'arc-page-hero tuning-page-hero',
      side: gpuFocusSide({
        sideClass: 'arc-page-hero-side tuning-gpu-selector arc-gpu-focus',
        deviceSelect,
        fallbackLabel: activeDeviceLabel(ctx.store.get().devices),
      }),
    });

    // The tuning controls and the fan editor are two sibling sections in
    // one page stack (see renderTuningSurface), each independently
    // collapsible.
    viewContainer = el('div', { class: 'tuning-view' });
    container.append(
      tuningHero,
      el('div', { class: 'arc-page-toolbar' }, [modeRow]),
      telemetryStrip,
      viewContainer,
    );
    renderTuningSurface();
    // Retry the supervised revert's read now that the cards exist: the store
    // cache this render started from was pre-revert (see retrySupervisedRead).
    if (retrySupervisedRead && supervisedRevertReadFailed !== null) {
      void reReadTuningAfterSupervisedRevert(supervisedRevertReadFailed);
    }
  },

  // The router calls this on navigation and the app calls it when the window
  // is hidden/minimized. Stop the countdown repaint, invalidate every in-flight
  // supervised poll, release the VF editor's window listeners and close the
  // open explanation tooltip - a detached page must not keep painting.
  leave() {
    stopSuperviseTick();
    generalResetPaint = null;
    supervisePollToken += 1;
    activeVfEditingCleanup?.();
    activeVfEditingCleanup = null;
    dismissResultExplanation?.();
    profileTagVisibilityCleanup?.();
    profileTagVisibilityCleanup = null;
  },

  onUpdate(container: HTMLElement, ctx: PageContext) {
    const s = ctx.store.get();
    updateTuningTelemetry(s.latestSample);
    const snapshotUnavailable = !s.caps || !s.state;
    if (viewContainer) {
      viewContainer.toggleAttribute('inert', snapshotUnavailable);
      viewContainer.setAttribute('aria-busy', String(snapshotUnavailable));
      viewContainer.style.opacity = snapshotUnavailable ? '0.65' : '';
    }
    if (snapshotUnavailable) return;
    fanStoreMode = s.state?.fanMode ?? null;
    paintFanHeadingState();
    // M3-C-F: a mode toggle / featureset swap changed the capability
    // SURFACE - full re-render (ranges/units change; the in-place refresh
    // cannot). Content comparison: the page's own post-apply caps re-set
    // ({ ...caps, waiverAccepted }) is NOT a surface change.
    if (ocCapsChanged(lastRenderedCaps, s.caps) || lastRenderedOcMode !== s.ocMode) {
      tuningPage.render(container, ctx);
      return;
    }
    updateFanReadout(container, ctx);
    // M24: preserve an in-progress curve draft on the user's own apply, but
    // refresh the embedded editor when an external fan-state push changes it.
    const currentSig = currentFanSignature();
    const storeSig = fanStateSignature(s.state);
    if (currentSig !== null && currentSig !== storeSig && fanEditorHost) {
      renderFanEditor(fanEditorHost, ctx);
      // The re-render recreated the editor (the collapse body around the
      // host survives): re-land it in the persisted state, settled, and
      // repaint the heading mode from the refreshed editor.
      applyFanEditorCollapseState(false);
      paintFanHeadingState();
      updateFanReadout(container, ctx);
    }
    // M3-C-F: refresh the cards IN PLACE when the store's state slot changed
    // (an apply / profile load / external state change while this page is
    // current) - no full rebuild, no navigation.
    if (ocStateChanged(currentState, s.state)) {
      currentState = s.state;
      // A fresh store snapshot answers every control again.
      unknownControls = new Set<string>();
      if (vfCurveSupported && s.caps?.vfCurveRange) {
        const battlemage = isBattlemageGpuName(s.caps.deviceName);
        const liveObservation = observeVfCurveSnapshot(vfCurveObservedLive ?? null, s.state?.vfCurve, s.caps.vfCurveRange, battlemage);
        const stockObservation = observeVfCurveSnapshot(vfCurveObservedStock ?? null, s.state?.vfCurveDefault, s.caps.vfCurveRange, battlemage);
        vfCurveObservedLive = liveObservation.points;
        vfCurveObservedStock = stockObservation.points;
        if (liveObservation.changed || stockObservation.changed) {
          // Never replace the displayed curve or the native STOCK reset
          // payload from a background push. Those coordinates may be stale
          // relative to the driver by the time a user applies them, so freeze
          // the snapshot and require an explicit clean refresh first.
          vfCurveStale = true;
          redrawVfCurveEditor?.();
        } else {
          // Scalar-only DeviceState updates must not touch the curve editor.
          // A raw VF change is intentionally refreshed only by the explicit
          // read action in the curve card.
        }
      }
      // Re-sync slider values from the driver for controls that were never
      // applied in this render (external state changes - profile load, tray
      // apply). Controls with an applied reference keep the user's position
      // (the B5 lag behavior: the chip reflects the applied value).
      for (const key of Object.keys(values)) {
        if (key in applied) continue;
        const raw = currentState?.[key as keyof DeviceState];
        // M4-B step-5 F1: the restore snap goes through the CLAMPED range
        // too - a raw (drift-wide) range would snap values[key] beyond the
        // exposed slider max and a subsequent apply would send it.
        const range = cardSliderRange(s.caps, key);
        if (typeof raw === 'number' && range) {
          if (key === 'gpuVoltOffsetV') hiddenNegativeControls.delete(key);
          values[key] = snapToRange(raw, range);
        }
      }
      for (const key of cards.keys()) refreshCard(key);
      // M17d (Run D): the gpuLock card's current-lock read-out refreshes
      // in place too (a tray apply / profile load can change the driver
      // lock while this page is current). M17e: the lock editor's dirty
      // semantics follow the fresh driver lock as well.
      refreshLockReadout();
      refreshLockEditor();
      
    }
  },
};
