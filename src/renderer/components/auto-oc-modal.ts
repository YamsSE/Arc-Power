// Auto Tuning: staged sweep modal opened from the Tuning Controls header.
//
// The surface is an in-app floating dialog above Tuning (not a second OS
// window). The entry point renders in every build kind; the live sweep is
// locked unless the native gate enables it (elevation on a real host). A mock
// host runs a clearly labelled no-write preview.
import { createDeferredResultOperations } from '../auto-oc-result-operations.ts';
import { el, clear } from '../dom.ts';
import { api } from '../ipc.ts';
import { toast } from './toast.ts';
import { trapTabKey } from './modal-dialog.ts';
import type { PageContext } from '../router.ts';
import type {
  ApplyResponse, AutoOcGate, Capabilities, DeviceInfo, DeviceState, RecoveryTransactionReply,
  Settings, StabilityLoadProfile, StabilityRunStatus, StabilityTdrPolicy, TelemetrySample,
} from '../types.ts';
import type { AutoOcJournal, AutoOcJournalVf } from '../arcpower.d.ts';
import { isBattlemageGpuName } from '../pure/hardware-icons.ts';
import { gpuApplyTargetOptions, type ExpectedGpuApplyTarget } from '../pure/gpu-apply-target.ts';
import {
  AUTO_OC_CADENCE_MS, AUTO_OC_FINAL_VALIDATION_SEC, AUTO_OC_FREQUENCY_UNAVAILABLE_MESSAGE,
  AUTO_OC_PREVIEW_CLOCK_STEP_MS,
  autoOcArcSleepGate, autoOcOffsetStatus, autoOcPreflight, autoOcRecheckAnnouncement,
  autoOcRecoveryRefusal, autoOcRetestPlan, autoOcStageRange, autoOcStageSupported,
  autoOcRowBlocks, autoOcStageUnits, buildAutoOcStagedPlan, composeAutoOcAdmissionRefusal, coreRunStart,
  evaluateAutoOcSharedPreflight, evaluateAutoOcStageRows,
  formatStageValue, hostClassOf,
  preferSettledSoak, normalizeWheaRecords, readAutoOcCapsWithRetry, readAutoOcFreshInputs,
  type AutoOcFacts, type AutoOcOffsetStatus, type AutoOcPreflightRow, type AutoOcPreflightState,
  type AutoOcRefusal, type AutoOcSharedPreflight, type AutoOcSoakStatus,
  type AutoOcStageName, type AutoOcStagePlan, type AutoOcStagedPlan, type AutoOcUnitConversion,
  type HostSegmentWarning, type HostVerdictReason,
} from '../pure/auto-oc.ts';
import { autoOcPassMark } from '../pure/auto-oc-pass.ts';
import { isVfCleanupLatched, recordVfCleanupFromEnvelope, recordVfRecoveryReply } from '../pure/vf-apply-outcome.ts';
import {
  sweepJournalInterruptedNotice,
  type InterruptedVerifiedSummary, type RetestCandidate,
} from '../pure/auto-oc-interrupted.ts';
import { formatAutoTuningSummary, formatRowFailure } from '../pure/window-verdict.ts';
import { formatValidationRowFailure } from '../pure/validation-terminal.ts';
import { toWindowStatus } from '../pure/window-status.ts';
import { createRunnerLiveness } from '../pure/runner-liveness.ts';
import { createRunnerActions } from '../pure/runner-actions.ts';
import { coreVramTempCell } from '../pure/temp-display.ts';
import {
  AUTO_TUNING_UNSUPPORTED_NOTE, autoOcEntryVisible, autoOcLiveRunAllowed, autoTuningModelOf,
} from '../pure/auto-oc-gate.ts';
import { resolveActiveProfile } from '../pure/active-profile.ts';
import { deactivateProfileOnGpu } from '../profile-deactivation.ts';
import {
  autoOcRevertLabel, autoOcValidationRun, runAutoOc,
  type AutoOcBaseline, type AutoOcJournalEntry, type AutoOcProfile,
  type AutoOcRunApi, type AutoOcRunStep, type AutoOcStatus,
} from '../auto-oc-runner.ts';
import {
  isValidNativeVfCurve, type VfCurvePoint,
} from '../pure/vf-curve.ts';
import {
  coreOffsetCurveRefusal, evaluateVfCurveTables, vfCurveRangeValid,
  vfProfileSaveSettings, vfRestoreMatches, vfRestoreResetSettings,
  type VfCurveTableFacts,
} from '../pure/vf-scan.ts';
import { planVramStage } from '../pure/auto-oc.ts';
import { AUTO_UV_TARGETS_MV, VF_UNDERVOLT_TARGET_MV, buildVfUndervoltPlan, VF_UNDERVOLT_VALIDATION_SEC, VF_UNDERVOLT_VRAM_WINDOW_SEC, VF_UNDERVOLT_WINDOW_SEC, vfUndervoltCandidatesFor, type VfCurveCoverage, type VfCurveSample } from '../pure/vf-undervolt.ts';
import { vfDerivedVoltageDeltaMv, vfUndervoltAnchor } from '../pure/vf-voltage.ts';
import { runVfUndervolt, formatVfUndervoltClockDiagnostics, type VfArtifactFailure, type VfUndervoltApi, type VfUndervoltCapture, type VfUndervoltStatus } from '../vf-undervolt-runner.ts';
import { tuningFinishedCore, tuningFinishedUndervolt, TUNING_FINISHED_CAVEAT, UNDERVOLT_FINISHED_CAVEAT } from '../pure/auto-tuning-copy.ts';
import {
  autoTuningRecoveryAction, tuningIsStock,
  RECOVERY_BUSY_LABEL, RECOVERY_CONFIRM_LABEL,
  type RecoveryKind, type TuningStockFacts,
} from '../pure/auto-tuning-reset.ts';
import {
  RECOVERY_IDENTITY_MESSAGE, RECOVERY_SETTLE_DELAYS_MS,
  RECOVERY_TRANSACTION_HELP, RECOVERY_UNAVAILABLE_MESSAGE,
  recoveryReplyOutcome, recoveryReplyUiState, recoveryTransactionAvailable,
  recoveryTransactionRequest,
} from '../pure/auto-oc-recovery-transaction.ts';
import { deviceHardwareKey } from '../pure/device.ts';
import {
  createAutoOcProgressView, type AutoOcProgressView,
} from './auto-oc-progress.ts';
import {
  APPLY_FAILED_RESTORED_MESSAGE, DEVICE_CHANGED_MESSAGE, FLYIN_RESET_PREVIEW_REASON,
  buildComparison, cloneSnapshotValue, createApplyFlyin, resetComparisonRows,
  type ApplyFlyinErrorKind, type ApplyFlyinView,
  type PendingResult, type ResetFlyinState, type RunSnapshot,
} from './auto-oc-apply-flyin.ts';
import { appliedTuningProfile, type TuningComparison, type TuningTarget } from '../pure/auto-tuning-apply.ts';
import { vfResultResponse } from '../pure/auto-oc-result.ts';
import { applyVerifiedCurveWrite } from '../vf-retest-apply.ts';
import { autoOcPlannedRows } from '../pure/auto-oc-progress.ts';
import type { TdrRecoveryProbe } from '../pure/tdr-salvage.ts';
import {
  TDR_DEV_UNKNOWN_NOTE, TDR_REVERT_ENTRY_ID,
  beginTdrGateAttempt, createTdrGateAttemptState, runTdrGateRevert,
  settleTdrGateAttempt, tdrGatePanelLines, tdrPolicyGate, type TdrGate,
} from '../pure/tdr-policy.ts';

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
  unverified: 'Unverified',
};

/** One short sentence for every blocked-until-verified surface (CD2). */
const BLOCKED_UNTIL_VERIFIED =
  'Blocked until the interrupted restore is verified. Seek support before further tuning.';

/**
 * The cleanup-pending warning, never duplicated: the runner's own sentence
 * wins when it already put one into the status message; otherwise the fixed
 * copy. A run that kept its tuple applied but could not clear the recovery
 * journal may be rolled back on the next boot, so it is never a silent
 * success.
 */
const CLEANUP_PENDING_NOTE =
  'Cleanup pending: the recovery journal is still set - the next boot may restore the pre-sweep settings.';
function cleanupPendingLine(message: string | null | undefined): string {
  const text = (message ?? '').trim();
  const at = text.search(/cleanup pending/i);
  return at >= 0 ? text.slice(at) : CLEANUP_PENDING_NOTE;
}

let fullDetailSeq = 0;

/**
 * An error whose visible first line is the short summary and whose full
 * driver payload rides after it as diagnostic detail. Existing plumbing
 * (failure detail, restoreError, activationMessage, fatal) carries the
 * whole message into Details/toast diagnostics, while every render-side
 * summary shows only the first line — the payload is preserved, never
 * displayed as the summary.
 */
function driverFailureError(summary: string, payload: unknown): Error {
  let diagnostic = '';
  try { diagnostic = JSON.stringify(payload) ?? ''; } catch { diagnostic = ''; }
  return new Error(diagnostic ? summary + '\n' + diagnostic : summary);
}

/**
 * A modal paragraph showing only the short summary (120-char cap, or the
 * caller's fixed visible sentence). When the full text differs, it stays
 * one keyboard activation away in a native Details disclosure referenced
 * by `aria-describedby` — never hover-only, never clipped away (CD3).
 */
function summarizedParagraph(
  full: string,
  attrs: { class?: string; role?: string; visible?: string } = {},
): HTMLElement {
  const visible = attrs.visible ?? formatAutoTuningSummary(full);
  if (visible === full) {
    return el('p', { class: attrs.class, role: attrs.role, text: visible });
  }
  const detailId = 'auto-oc-full-detail-' + (++fullDetailSeq);
  return el('div', { class: 'auto-oc-summary' }, [
    el('p', {
      class: attrs.class, role: attrs.role, text: visible,
      title: full, 'aria-describedby': detailId,
    }),
    el('details', { class: 'auto-oc-full-detail' }, [
      el('summary', { class: 'auto-oc-full-detail-summary', text: 'Details' }),
      el('p', { class: 'auto-oc-full-detail-text', id: detailId, text: full }),
    ]),
  ]);
}

// ---- Host failure-taxonomy presentation --------------------------------

/** The native status fields the host may add to one Stability window (S1/S2).
 *  Typed loosely on purpose: an older host simply omits them, and an unknown
 *  shape is dropped rather than guessed. */
interface HostTaxonomyCarrier {
  verdictClass?: unknown;
  verdictReasons?: unknown;
  missingMetrics?: unknown;
  freshSampleCount?: unknown;
  segmentWarning?: unknown;
  segmentSummary?: unknown;
}

function hostReasonOf(value: unknown): HostVerdictReason | null {
  if (typeof value === 'string') {
    const code = value.trim();
    return code.length > 0 ? { code, class: null } : null;
  }
  if (!value || typeof value !== 'object') return null;
  const raw = value as { code?: unknown; class?: unknown };
  const code = typeof raw.code === 'string' ? raw.code : null;
  const klass = typeof raw.class === 'string' ? raw.class : null;
  return code === null && klass === null ? null : { code, class: klass };
}

function hostSegmentOf(value: unknown): HostSegmentWarning | null {
  if (!value || typeof value !== 'object') return null;
  const raw = value as Record<string, unknown>;
  const warning: HostSegmentWarning = {};
  if (typeof raw.mode === 'string' && raw.mode.length > 0) warning.mode = raw.mode;
  if (typeof raw.verdict === 'string' && raw.verdict.length > 0) warning.verdict = raw.verdict;
  if (typeof raw.failingGate === 'string' && raw.failingGate.length > 0) warning.failingGate = raw.failingGate;
  if (typeof raw.segmentIndex === 'number' && Number.isFinite(raw.segmentIndex)) warning.segmentIndex = raw.segmentIndex;
  return Object.keys(warning).length > 0 ? warning : null;
}

/**
 * Forward the host failure taxonomy into AutoOcSoakStatus ADDITIVELY.
 *
 * A legacy status carries none of these fields and yields an EMPTY patch, so
 * spreading it leaves the adapter's existing shape byte-identical. When the
 * host did publish them, every field is kept (never dropped) and
 * `segmentSummary` - the native name - is mapped to the renderer's shared
 * `segmentWarning` shape. Values are validated, never invented.
 */
export type AutoOcHostTaxonomyPatch = Omit<Partial<AutoOcSoakStatus>, 'state'>;

export function autoOcHostTaxonomyFields(status: HostTaxonomyCarrier | null | undefined): AutoOcHostTaxonomyPatch {
  const fields: AutoOcHostTaxonomyPatch = {};
  if (!status || typeof status !== 'object') return fields;
  const verdictClass = hostClassOf(status.verdictClass);
  if (verdictClass !== null) fields.verdictClass = verdictClass;
  if (Array.isArray(status.verdictReasons)) {
    fields.verdictReasons = status.verdictReasons
      .map((reason) => hostReasonOf(reason))
      .filter((reason): reason is HostVerdictReason => reason !== null);
  }
  if (Array.isArray(status.missingMetrics)) {
    fields.missingMetrics = status.missingMetrics
      .filter((metric): metric is string => typeof metric === 'string' && metric.trim().length > 0);
  }
  if (typeof status.freshSampleCount === 'number' && Number.isFinite(status.freshSampleCount)) {
    fields.freshSampleCount = status.freshSampleCount;
  }
  const segment = hostSegmentOf(status.segmentWarning) ?? hostSegmentOf(status.segmentSummary);
  if (segment) fields.segmentWarning = segment;
  return fields;
}

/** Strip a leading "Unverified:"/"host note:" marker: the row states it once. */
function hostNoteTextOf(text: string | null | undefined): string {
  return String(text ?? '').replace(/^\s*(unverified|host note)\s*:\s*/i, '').trim();
}

export type AutoOcTableRowView = {
  state: string; stage: string; value: string; result: string;
  temp: { text: string; title: string }; pass: string; glyph: string;
  detail: string; passLabel: string;
};

/**
 * One audit-table row for an Auto Tuning step.
 *
 * A benign host note on a PASSED row stays visible as one short line in the
 * result cell (the pass mark, dial tone and resolved count are untouched); the
 * row keeps only the highest-class reason while the title/details carry every
 * reason the host published. An inconclusive host stop is an explicit
 * "Unverified" row, never a colorless waiting mark.
 */
export function autoOcStepRowView(step: AutoOcRunStep): AutoOcTableRowView {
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
  // The window's own load evidence (checks/s, unique GB/s, frames in flight)
  // rides the row so a validated-looking window that was not stressing the
  // GPU is visibly not a pass.
  const load = typeof step.evidence === 'string' && step.evidence.length > 0
    ? ' · ' + step.evidence
    : '';
  // Every step row reports BOTH temperatures from its window; a row with no
  // VRAM reading falls back to core-only.
  const temp = coreVramTempCell(step.tempC, step.vramTempC);
  const stage = step.tableLabel ?? (STAGE_LABEL[step.stage] + (step.finalValidation ? ' · stability test' : ''));
  const failure = step.state === 'failed' || step.state === 'unverified'
    ? formatRowFailure(step.tableLabel ?? (stage + ' ' + formatStageValue(step.stage, step.value)),
      step.state, step.causes ?? [], step.detail ?? '') : null;
  const hostNote = step.state === 'passed' && step.hostNote === true
    ? hostNoteTextOf(step.causes?.[0]?.text) || 'host-reported benign condition'
    : null;
  const unverified = step.state === 'unverified';
  const unverifiedNote = hostNoteTextOf(step.causes?.[0]?.text) || 'the host window was inconclusive';
  const detailText = step.detail ?? '';
  const noteInDetail = hostNote !== null && detailText.toLowerCase().includes(hostNote.toLowerCase());
  return {
    state: step.state,
    stage,
    value: formatStageValue(step.stage, step.value),
    result: unverified
      ? (STATE_TEXT.unverified ?? 'Unverified') + ': ' + unverifiedNote + '.'
      : failure?.text ?? ((STATE_TEXT[step.state] ?? step.state) + observation + load
        + (hostNote !== null ? ' · Host note: ' + hostNote : '')),
    temp, pass: mark.state, glyph: mark.glyph,
    detail: failure?.detail
      ?? ([detailText, hostNote !== null && !noteInDetail ? 'Host note: ' + hostNote : '']
        .filter(Boolean).join(' · ') || mark.title),
    passLabel: unverified ? 'Unverified' : mark.title,
  };
}

export function autoOcTableRow(row: AutoOcTableRowView): HTMLElement {
  return el('tr', { dataset: { state: row.state }, title: row.detail }, [
    el('td', { text: row.stage }),
    el('td', { class: 'auto-oc-value', text: row.value }),
    el('td', { text: row.result, title: row.detail }),
    el('td', { text: row.temp.text, title: row.temp.title }),
    el('td', { class: 'auto-oc-health auto-oc-pass', dataset: { pass: row.pass }, title: row.detail }, [
      el('span', { class: row.pass === 'fail' ? 'text-error' : '', text: row.glyph,
        'aria-label': row.passLabel, role: 'img' }),
    ]),
  ]);
}

/** Id of the unsupported-model note in the Tuning Controls header. The
 *  heading toggle references it via aria-describedby (sibling pattern: the
 *  note stays outside the toggle button, so it never becomes a nested
 *  interactive element nor part of the toggle's accessible name). */
export const AUTO_OC_ENTRY_NOTE_ID = 'auto-oc-entry-note';
/**
 * The Tuning Controls header's Auto Tuning entry point.
 *
 * Auto Tuning is offered on Intel Arc B570 and B580 only. Every other family
 * keeps the row honest: the button is hidden and a one-line note names the
 * requirement, so the feature never disappears without an explanation. An
 * unresolved adapter (no name/caps yet) shows neither - unknown is not
 * "unsupported".
 */
export function createAutoOcOpenButton(ctx: PageContext): HTMLElement {
  const stored = ctx.store.get();
  const device = stored.devices?.find((row) => row.id === stored.deviceId) ?? null;
  const deviceName = stored.caps?.deviceName ?? device?.name ?? '';
  const hasIdentity = deviceName.trim() !== '';
  const model = autoTuningModelOf(deviceName, stored.caps ?? device ?? undefined);
  const button = el('button', {
    type: 'button',
    class: 'btn btn-primary btn-sm auto-oc-open',
    text: 'Auto Tuning',
    hidden: true,
    'aria-haspopup': 'dialog',
  });
  button.addEventListener('click', () => showAutoOcModal(ctx, button));
  const note = el('p', {
    id: AUTO_OC_ENTRY_NOTE_ID,
    class: 'auto-oc-entry-note',
    text: AUTO_TUNING_UNSUPPORTED_NOTE,
    hidden: model !== null || !hasIdentity,
  });
  if (model === null && hasIdentity) return el('div', { class: 'auto-oc-entry' }, [note]);
  void api.autoOcGate().then((gate) => {
    button.hidden = !autoOcEntryVisible(gate);
    button.title = gate.enabled
      ? 'Open Auto Tuning'
      : formatAutoTuningSummary(gate.reason);
  }).catch(() => { button.hidden = true; });
  return el('div', { class: 'auto-oc-entry' }, [note, button]);
}

function formatStageLimit(stage: AutoOcStageName, value: number): string {
  if (stage === 'pl') return (Math.round(value * 10) / 10) + ' W';
  if (stage === 'voltage') return (value > 0 ? '+' : '') + value.toFixed(3) + ' V';
  if (stage === 'vram') return value + ' MHz';
  return (value > 0 ? '+' : '') + value + ' MHz';
}

let activeTeardown: (() => void) | null = null;
/** True while the OPEN modal owns a GPU write (run, undervolt or recovery). */
let activeWriteInFlight: (() => boolean) | null = null;
/** The in-flight write guard of one modal instance (cleared on close). */
let writeInFlight: (() => boolean) | null = null;

/** Open the Auto Tuning modal; an existing instance is removed first. */
/** What the host tells a rebuilt renderer about the Auto Tuning run its
 *  process death interrupted. 'failed' means the pre-sweep restore could
 *  NOT be verified: the modal opens stopped, shows a persistent alert and
 *  blocks every start until a verified reset/recovery clears the journal.
 *  'restored' means the settings are back; the modal still opens stopped
 *  on the interrupted tab, never mid-run. */
export interface AutoOcInterruptedNotice {
  runId: string;
  mode: 'core' | 'vf';
  outcome: 'restored' | 'failed';
  error?: string;
  /** UNTRUSTED verified summary from the restart notice; validated by
   *  autoOcRetestCandidate before any retest is offered. Absent on an old
   *  host payload - which degrades to no retest. */
  verified?: InterruptedVerifiedSummary | null;
}

export interface AutoOcModalOptions {
  initialMode?: 'core' | 'vf';
  interrupted?: AutoOcInterruptedNotice;
}

export function showAutoOcModal(
  ctx: PageContext,
  trigger?: HTMLElement | null,
  options?: AutoOcModalOptions,
): void {
  // A write owns its modal: replacing it mid-apply would orphan a recovery
  // whose reply still lands on the old instance.
  if (activeWriteInFlight?.() === true) return;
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
  const runnerActions = createRunnerActions(api, (message) => toast('warn', 'Auto Tuning recovery', message));
  let scanMode: 'core' | 'vf' = options?.initialMode ?? 'core';
  // Optional VRAM stage, ON by default for every run this modal opens.
  // Per-open state only: never persisted, so reopening always starts
  // checked; the explicit choice is shared by both tabs and survives
  // redraws/refreshes while the modal stays open.
  let includeVram = true;
  // The interrupted-run notice from a renderer rebuild (see
  // AutoOcInterruptedNotice). Cleared by refresh() once no journal remains
  // pending, i.e. a verified reset/recovery has happened.
  let interrupted: AutoOcInterruptedNotice | null = options?.interrupted ?? null;
  /** True while a failed restore is unverified: starts are blocked and the
   *  preflight must not claim Ready. */
  function interruptedBlocked(): boolean {
    return interrupted?.outcome === 'failed';
  }
  /** A pending sweep journal belongs to the selected GPU (fail closed: an
   *  unreadable journal read keeps the last known value). */
  let pendingJournalForGpu = false;
  /** The last capabilities read could not prove the live control. */
  let capsUnverified = false;
  /** True while the bounded caps re-read is in flight (Re-check GPU). */
  let capsRecheckBusy = false;
  /** The automatic open-time re-read has run (it runs at most once). */
  let capsRecheckDone = false;
  /** role=status result of the last Re-check GPU action. */
  let capsRecheckAnnouncement: string | null = null;
  /** Crash-recovery tri-state of the frequency-offset control. */
  let offsetStatus: AutoOcOffsetStatus = 'supported';
  /** The environment the last device read observed (the capability facts). */
  let arcSleepActive = false;
  let arcSleepError = false;
  let stabilityRunning = false;
  /** Set by close(): an in-flight caps re-read must not paint afterwards. */
  let closed = false;
  let undervoltStatus: VfUndervoltStatus | null = null;
  let undervoltRun = false;
  let undervoltCancelled = false;
  // Recovery card (Deactivate / Reset / merged) is one state machine on both
  // tabs. `recoveryBusyKind` only names which label to show while it runs.
  let recoveryBusy = false;
  let recoveryBusyKind: Exclude<RecoveryKind, 'none'> | null = null;
  let recoveryPending: RecoveryKind | null = null;
  /** Set while a timed-out transaction is still being waited on: the host
   *  worker owns the flight, so the UI stays busy and offers no retry. */
  let recoveryNotice: string | null = null;
  /** A timeout whose bounded journal re-read did not settle: the notice and
   *  the run block stay until the journal settles or the user acts. */
  let recoveryUnsettled = false;
  /** The host can run the native recovery transaction: the bridge method
   *  exists and this is not a mock/preview host (which refuses every write). */
  function recoverySupported(): boolean {
    return recoveryTransactionAvailable(api, preview);
  }
  /**
   * The ONE modal operation guard: a run, the Undervolt sweep and a recovery
   * write are mutually exclusive from preflight/consent through the final
   * refresh, so a second CTA (or a dismissal) can never race them. It is
   * released only by the operation that took it.
   */
  type ModalOperation = 'run' | 'undervolt' | 'recovery' | 'result';
  let operation: { kind: ModalOperation; token: number } | null = null;
  let operationSeq = 0;
  function claimOperation(kind: ModalOperation): number | null {
    if (operation !== null || loading) return null;
    operation = { kind, token: ++operationSeq };
    return operation.token;
  }
  function releaseOperation(token: number): void {
    if (operation?.token === token) operation = null;
  }
  /** A pending TDR check owns the decision until the user answers it. */
  function tdrDecisionPending(): boolean {
    return tdrGateBusy || tdrState.gate !== null;
  }
  /** ONE immutable physical target captured by a merged recovery action. */
  interface RecoveryTarget {
    deviceId: number;
    deviceKey: string;
    expectedTarget: ExpectedGpuApplyTarget | null;
  }
  let currentState: DeviceState | null = null;
  /**
   * The ONE deferred result awaiting a decision. Set exactly once per
   * successful run, after the runner's final status is assigned, and cleared
   * only by a verified restore, a verified apply or a proven reset. While it
   * exists the fly-in is the modal's only interactive surface.
   */
  let pendingResult: PendingResult | null = null;
  /** Built once per modal instance; never rebuilt by paint(). */
  let flyin: ApplyFlyinView | null = null;
  let focusBeforeFlyin: HTMLElement | null = null;
  let pendingApplyChoice: 'exact' | 'safe' = 'exact';
  let pendingErrorKind: ApplyFlyinErrorKind = 'none';
  let pendingProfileActive = false;
  let pendingStatusLine = '';
  /** A safe Apply retry exists for the last error (no active profile). */
  let pendingRetryAvailable = false;
  /** The committed tuple is kept but the recovery journal is still set. */
  let pendingCleanupPending = false;
  /** The fly-in's final Reset to Defaults state; null before a transaction. */
  let pendingReset: ResetFlyinState | null = null;
  let vfRefusal: AutoOcRefusal | null = null;
  /** The last shared preflight evaluation (rows + refusal); painted as-is. */
  let sharedPreflight: AutoOcSharedPreflight | null = null;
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
  // TDR policy gate (spec A3). The verdict is read from the existing
  // registry-catalog reply; no new bridge method exists for it.
  // Attempt-owned gate state (token, verdict, revert status, last verdict).
  // Every mutation is ownership-guarded in `pure/tdr-policy.ts`.
  const tdrState = createTdrGateAttemptState();
  // `override` is false when the decision came from a verified revert that
  // left the policy safe: the start continues, but nothing was overridden.
  let tdrGatePending: ((allow: boolean, override?: boolean) => void) | null = null;
  let tdrGateBusy = false;
  // Non-blocking "policy unknown (dev build)" note; never a fabricated safe.
  let tdrGateNote: string | null = null;
  // "Proceed anyway" evidence: recorded in the journal entry and named in the
  // completion summary. Renderer-side only (no bridge change).
  let tdrOverride: { verdict: StabilityTdrPolicy | null; at: number; mode: 'core' | 'vf' } | null = null;

  /**
   * Read-only post-TDR recovery probe for the runners' bounded salvage.
   *
   * Device presence and settings readability are re-read LIVE; the TDR policy
   * is the verdict the start gate already resolved (or a fresh catalog read) -
   * never a fabricated safe. A pending host revert means the recovery worker
   * still owns the device, so the runner keeps waiting instead of writing.
   */
  async function tdrRecoveryProbe(): Promise<TdrRecoveryProbe | null> {
    if (!device) return { devicePresent: false, workerBusy: recoveryBusy || recoveryUnsettled, tdrPolicy: tdrState.lastVerdict };
    const [live, run, catalog] = await Promise.all([
      api.getCurrentSettings(device.id).catch(() => null),
      api.stabilityRunStatus().catch(() => null),
      tdrState.lastVerdict ? Promise.resolve(null) : api.registryCatalog().catch(() => null),
    ]);
    return {
      devicePresent: live !== null,
      workerBusy: recoveryBusy || recoveryUnsettled || run?.revertState === 'pending',
      tdrPolicy: tdrState.lastVerdict ?? catalog?.tdrPolicy ?? null,
      settingsReadable: live !== null,
    };
  }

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
    // A pending result owns the overlay: Close dismisses the fly-in (which
    // restores the pre-run tuple) instead of tearing the modal down.
    if (pendingResult !== null) { void dismissPendingResult(); return; }
    // A write or a sweep is bound to this instance: never tear it down
    // mid-air (Escape only ASKS a sweep to stop, see requestClose).
    if (operation !== null || recoveryBusy || running || undervoltRun) return;
    closed = true;
    writeInFlight = null;
    activeWriteInFlight = null;
    // A pending TDR gate must not outlive the modal: closing it is a refusal.
    settleTdrGateAttempt(tdrState);
    tdrGatePending?.(false);
    tdrGatePending = null;
    tdrGateBusy = false;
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
    // Escape on the fly-in is a dismissal request, never an Auto Tuning close.
    if (pendingResult !== null) { void dismissPendingResult(); return; }
    // An open operation keeps its guard: Escape only ASKS a sweep to stop and
    // never releases the guard while the Undervolt sweep is unwinding (it
    // still has to restore the pre-sweep tuple and start its final refresh).
    if (operation !== null) {
      if (undervoltRun && !undervoltCancelled) {
        undervoltCancelled = true;
        lastMessage = 'Cancelling after the current step...';
        paint();
      } else if (running && !cancelled) {
        cancelled = true;
        lastMessage = 'Cancelling after the current step...';
        paint();
      }
      return;
    }
    if (recoveryBusy) return;
    close();
  }

  function onKeyDown(event: KeyboardEvent): void {
    // ONE capture-phase owner: while the fly-in is open it delegates every
    // key and the modal's own Escape/Tab branch never also runs.
    if (pendingResult !== null) {
      if (event.key === 'Escape') {
        event.preventDefault();
        event.stopPropagation();
        void dismissPendingResult();
        return;
      }
      if (event.key === 'Tab' && flyin) {
        trapTabKey(flyin.panel, event, { visibleOnly: true });
      }
      return;
    }
    if (event.key === 'Escape') {
      event.preventDefault();
      event.stopPropagation();
      requestClose();
      return;
    }
    trapTabKey(panel, event, { visibleOnly: true });
  }

  activeTeardown = close;
  document.addEventListener('keydown', onKeyDown, true);

  // ---- Deferred result fly-in -------------------------------------------
  //
  // A successful deferred run leaves the tested tuple LIVE and UNSAVED. The
  // fly-in offers three decisions (dismiss/restore, apply exact, apply one
  // safer step); every GPU write stays in this modal and is bound to the
  // immutable RunSnapshot, never to a later device selection.

  /** A write target captured from the snapshot (or the live selection). */
  interface WriteBinding {
    deviceId: number;
    expectedTarget: ExpectedGpuApplyTarget | null;
    caps: Capabilities | null;
  }

  function currentBinding(): WriteBinding | null {
    return device ? { deviceId: device.id, expectedTarget, caps } : null;
  }

  const resultOps = createDeferredResultOperations({
    api, currentBinding,
    clearJournal: () => runnerActions.clear(),
    selection: () => ({ deviceId: device?.id ?? null, expectedTarget }),
    applyPatch, applyWithDeadline,
    cleanupPending: isVfCleanupLatched,
    recordCleanup: (result, key) => recordVfCleanupFromEnvelope({
      ok: result.ok === true, errorCode: result.code ?? undefined,
      vfDiagnostic: result.vfDiagnostic ?? null, deviceKey: result.deviceKey ?? key,
      cleanupPending: result.cleanupPending ?? undefined,
    }, key || null),
    baselineMeanMhz: () => undervoltStatus?.baselineMeanMhz,
  });
  const { activeProfileIdFor, restoreCapturedCurve, applyBaselineRestore, verifyBaselineMatches } = resultOps;
  const safeProfileKey = (key = deviceKey) => resultOps.safeProfileKey(key);
  const profileIdFor: typeof resultOps.profileIdFor = (name, fallback, legacy, key = deviceKey) =>
    resultOps.profileIdFor(name, fallback, legacy, key);

  function isFocusableNode(node: HTMLElement | null): node is HTMLElement {
    if (!node || !node.isConnected) return false;
    if ((node as HTMLButtonElement).disabled === true) return false;
    return node.matches('button, [href], input, select, textarea, [tabindex]');
  }

  function ensureFlyin(): ApplyFlyinView {
    if (flyin) return flyin;
    flyin = createApplyFlyin({
      dismiss: () => dismissPendingResult(),
      apply: (kind) => { void applyPendingResult(kind); },
      retryApply: () => { void applyPendingResult(pendingApplyChoice); },
      retryJournal: () => { void retryJournalClear(); },
      closeResult: () => closePendingResult(),
      reset: () => { void resetPendingResult(); },
    });
    return flyin;
  }

  /** The final action's state before any transaction. Availability comes
   *  from the bridge surface, the host kind and the frozen physical target -
   *  never from a hope that the write will work. */
  function pendingResetIdle(): ResetFlyinState {
    const reason = preview
      ? FLYIN_RESET_PREVIEW_REASON
      : !recoveryTransactionAvailable(api, preview)
        ? RECOVERY_UNAVAILABLE_MESSAGE
        : !pendingResult?.snapshot.expectedTarget
          ? RECOVERY_IDENTITY_MESSAGE
          : null;
    return { available: reason === null, reason, busy: false, done: false, message: null, rows: null };
  }

  /** Re-derive the latch-gated fly-in actions (the modal's counterpart of
   *  tuning.ts syncVfLatchActive). This is a READ: it never clears a latch. */
  function syncVfLatchActive(deviceKey?: string | null): boolean {
    const latched = isVfCleanupLatched(deviceKey);
    if (latched) pendingRetryAvailable = false;
    return latched;
  }

  function updatePendingFlyin(): void {
    if (!pendingResult || !flyin) return;
    flyin.update({
      mode: pendingResult.snapshot.mode,
      comparison: pendingResult.comparison,
      outcome: pendingResult.outcome,
      status: pendingStatusLine,
      error: pendingResult.error,
      preview,
      profileActive: pendingProfileActive,
      reset: pendingReset ?? pendingResetIdle(),
      errorKind: pendingErrorKind,
      // A VF cleanup latch blocks the next VF write, so Retry Apply is not
      // offered while it is active: the host Reset is the only path out.
      retryAvailable: pendingRetryAvailable
        && !(pendingResult.snapshot.mode === 'vf' && isVfCleanupLatched(pendingResult.snapshot.deviceKey)),
      cleanupPending: pendingCleanupPending,
    });
  }

  function focusPendingFlyin(): void {
    if (!flyin) return;
    const safe = flyin.panel.querySelector<HTMLElement>('.auto-oc-flyin-apply-safe:not([disabled])');
    const exact = flyin.panel.querySelector<HTMLElement>('.auto-oc-flyin-apply-exact:not([disabled])');
    const closePreview = flyin.panel.querySelector<HTMLElement>('.auto-oc-flyin-dismiss:not([disabled]):not([hidden])');
    const reset = flyin.panel.querySelector<HTMLElement>('.auto-oc-flyin-reset:not([disabled]):not([hidden])');
    (exact ?? safe ?? closePreview ?? reset ?? flyin.panel).focus();
  }

  function openPendingFlyin(): void {
    if (!pendingResult) return;
    const view = ensureFlyin();
    if (view.layer.parentElement !== overlay) overlay.append(view.layer);
    view.show();
    if (!pendingResult.flyinShown) {
      pendingResult.flyinShown = true;
      focusBeforeFlyin = document.activeElement instanceof HTMLElement ? document.activeElement : null;
      // The Auto Tuning panel is inert background while the result is open.
      panel.inert = true;
      panel.setAttribute('aria-hidden', 'true');
    }
    updatePendingFlyin();
    focusPendingFlyin();
  }

  function teardownPendingFlyin(preferPanel = false): void {
    pendingReset = null;
    flyin?.hide();
    panel.inert = false;
    panel.removeAttribute('aria-hidden');
    const previous = focusBeforeFlyin;
    focusBeforeFlyin = null;
    // After a dismissal the panel wins: the run button may be disabled, so
    // focus must land somewhere that can actually take it.
    if (!preferPanel && isFocusableNode(previous)) previous.focus();
    else panel.focus();
  }

  function pendingBusy(): boolean {
    return pendingResult?.outcome === 'applying' || pendingResult?.outcome === 'restoring';
  }

  /** Set exactly once, at the completion point AFTER the final status. */
  function offerPendingResult(snapshot: RunSnapshot, result: AutoOcStatus | VfUndervoltStatus): void {
    if (pendingResult !== null) return;
    pendingResult = {
      snapshot,
      comparison: buildComparison(snapshot, result),
      outcome: 'pending',
      error: null,
      flyinShown: false,
    };
    pendingReset = null;
    pendingApplyChoice = 'exact';
    pendingErrorKind = 'none';
    pendingProfileActive = false;
    pendingStatusLine = '';
    pendingRetryAvailable = false;
    pendingCleanupPending = false;
    openPendingFlyin();
  }

  /** Dismiss: close a preview or a proven reset only. A LIVE result is never
   *  discarded by a dismissal - the recovery path it used to enter cannot
   *  restore it and would destroy the review state - so Escape/Close are
   *  inert there and the fly-in's own actions stay the only way out. */
  async function dismissPendingResult(): Promise<void> {
    const pending = pendingResult;
    if (!pending || pendingBusy() || operation !== null || pendingReset?.busy) return;
    if (!preview && !pendingReset?.done) return;
    pendingResult = null;
    pendingErrorKind = 'none';
    pendingStatusLine = '';
    pendingRetryAvailable = false;
    pendingCleanupPending = false;
    teardownPendingFlyin();
  }

  /** Apply the exact or the one-step-safer target from the frozen comparison. */
  async function applyPendingResult(kind: 'exact' | 'safe'): Promise<void> {
    const pending = pendingResult;
    if (!pending || pendingBusy() || operation !== null || preview || pendingProfileActive || pendingReset?.busy || pendingReset?.done) return;
    const selected = kind === 'safe' ? pending.comparison.safeTarget : pending.comparison.exactTarget;
    if (!selected) return;
    const target: TuningTarget = { ...selected, vfCurve: selected.vfCurve?.map((point) => ({ ...point })) ?? null };
    const snapshot = pending.snapshot;
    if (!resultOps.matchesSnapshot(snapshot)) {
      pending.error = DEVICE_CHANGED_MESSAGE;
      pendingErrorKind = 'restore-failed';
      pendingStatusLine = 'Recovery unverified.';
      updatePendingFlyin();
      return;
    }
    pendingApplyChoice = kind;
    const token = claimOperation('result');
    if (token === null) return;
    pending.outcome = 'applying';
    pending.error = null;
    pendingErrorKind = 'none';
    pendingStatusLine = 'Applying...';
    pendingRetryAvailable = false;
    pendingCleanupPending = false;
    updatePendingFlyin();
    let phase: 'write' | 'save' = 'write';
    try {
      const { transaction, journalCleared, curveWarning } = await resultOps.applyResult(
        snapshot, pending.comparison.mode, target, selected, kind, undervoltStatus, () => {
          pendingStatusLine = 'Restoring the pre-test settings...';
          updatePendingFlyin();
        });
      if (transaction.kind !== 'success') {
        pending.outcome = 'error';
        if (transaction.kind === 'write-error') {
          pendingProfileActive = transaction.profileActive;
          // A post-write mismatch may deterministically re-write the hardware.
          pendingRetryAvailable = !transaction.profileActive && !transaction.postWriteMismatch;
          pending.error = transaction.message + (transaction.restored ? ' ' + APPLY_FAILED_RESTORED_MESSAGE : ' The pre-test settings were not automatically restored.')
            + (isVfCleanupLatched(snapshot.deviceKey) ? ' VF cleanup is pending; no automatic recovery is available.' : '');
          if (transaction.profileActive) pending.error += transaction.profileUnknown
            ? ' Active profile state is unknown. Automatic restore was not attempted.'
            : ' A profile is active. Automatic restore was not attempted.';
          pendingErrorKind = transaction.restored ? 'apply-failed' : 'restore-failed';
          pendingStatusLine = transaction.restored ? 'Not applied.' : 'Restore not verified.';
        } else {
          pendingProfileActive = transaction.profileActive;
          pendingRetryAvailable = !transaction.profileActive;
          pending.error = transaction.message + (transaction.profileUnknown ? ' The active profile could not be verified.'
            : pendingProfileActive ? ' The profile is active on this GPU.' : '');
          pendingErrorKind = 'save-failed';
          pendingStatusLine = 'Profile not activated.';
        }
        updatePendingFlyin();
        return;
      }
      phase = 'save';
      // Save + activation are verified. Bookkeeping is the immediate path's:
      // the modal's status now reports the applied profile.
      if (pending.comparison.mode === 'core') {
        if (status) {
          // The profile is applied and activated: the curve note is a
          // warning delivered separately, never a "not applied" verdict.
          status.applied = true;
          // The summary must describe what was APPLIED: after a safe apply the
          // deferred exact profile would still claim the tested tuple.
          // AutoOcProfile (display units) - the paint path renders it directly.
          status.profile = appliedTuningProfile(target);
        }
        if (!journalCleared) {
          // The tuple is committed; only the journal cleanup failed. Keeping
          // the result (and saying so) is the only honest option - a retained
          // journal rolls the GPU back at the next boot. The fly-in keeps a
          // dedicated retry for the clear.
          if (status) status.applied = false;
          pendingCleanupPending = true;
          pending.outcome = 'error';
          pending.error = 'The settings are applied, but the recovery journal could not be cleared. Retry clearing the journal, or use Reset to Defaults to run the host recovery. The journal remains set until the host clears it.';
          pendingErrorKind = 'save-failed';
          pendingProfileActive = true;
          pendingStatusLine = 'Cleanup pending.';
          updatePendingFlyin();
          return;
        }
        pendingResult = null;
        teardownPendingFlyin();
        void refresh();
        const title = kind === 'safe' ? 'Safe Auto Tune applied' : 'Auto Tuning applied';
        if (curveWarning) toast('info', title, curveWarning);
        // The one-step-safer tuple was never re-tested: only the exact tuple
        // the run validated may be called verified.
        else if (kind === 'safe') toast('success', title, 'Safer settings applied and profile saved. The safer step was not re-tested.');
        else toast('success', title, 'Verified settings active and profile saved.');
      } else {
        if (!journalCleared) {
          pendingCleanupPending = true;
          pending.outcome = 'error';
          pending.error = 'The settings are applied, but the recovery journal could not be cleared. Retry clearing the journal, or use Reset to Defaults to run the host recovery. The journal remains set until the host clears it.';
          pendingErrorKind = 'save-failed';
          pendingProfileActive = true;
          pendingStatusLine = 'Cleanup pending.';
          updatePendingFlyin();
          return;
        }
        pendingResult = null;
        teardownPendingFlyin();
        void refresh();
        toast('success', kind === 'safe' ? 'Safe Auto Tune applied' : 'Auto Tuning applied',
          kind === 'safe'
            ? 'Safer curve applied and profile saved. The safer step was not re-tested.'
            : 'Verified curve active and profile saved.');
      }
    } catch (caught) {
      const message = caught instanceof Error ? caught.message : String(caught);
      pending.outcome = 'error';
      if (phase === 'write') {
        // An unexpected controller failure has no reliable active-profile
        // verdict. Never restore over a potentially active profile.
        pendingProfileActive = true;
        pendingRetryAvailable = false;
        pending.error = message + ' The active profile and pre-test settings could not be verified. Automatic restore was not attempted.';
        pendingErrorKind = 'restore-failed';
        pendingStatusLine = 'Restore not verified.';
      } else {
        // The write was good; never auto-restore a saved profile.
        const active = await activeProfileIdFor(snapshot.deviceKey).catch(() => undefined);
        // An unreadable list is UNKNOWN, never "nothing active": fail closed.
        pendingProfileActive = active === undefined ? true : active !== null;
        pendingRetryAvailable = !pendingProfileActive;
        pending.error = message + (pendingProfileActive ? ' The profile is active on this GPU.' : '');
        pendingErrorKind = 'save-failed';
        pendingStatusLine = 'Profile not activated.';
      }
      updatePendingFlyin();
    } finally {
      releaseOperation(token);
    }
  }

  /** Retry the recovery-journal clear for a committed result. The applied
   *  tuple is never re-written; only the bookkeeping is re-attempted. */
  async function retryJournalClear(): Promise<void> {
    const pending = pendingResult;
    if (!pending || !flyin || pendingBusy() || operation !== null || pendingReset?.busy || !pendingCleanupPending) return;
    const token = claimOperation('result');
    if (token === null) return;
    pending.outcome = 'applying';
    pending.error = null;
    pendingErrorKind = 'none';
    pendingStatusLine = 'Clearing the recovery journal...';
    updatePendingFlyin();
    try {
      const cleared = await resultOps.retryJournalClear();
      if (!cleared) {
        pending.outcome = 'error';
        pending.error = 'The recovery journal could not be cleared. The settings are applied. The journal remains set until the host clears it.';
        pendingErrorKind = 'save-failed';
        pendingStatusLine = 'Cleanup pending.';
        updatePendingFlyin();
        return;
      }
      pendingCleanupPending = false;
      pendingRetryAvailable = false;
      pendingResult = null;
      teardownPendingFlyin();
      void refresh();
      toast('success', 'Recovery journal cleared', 'The applied settings are kept.');
    } finally {
      releaseOperation(token);
    }
  }

  /** Leave the result review without a GPU write. The fly-in only offers it
   *  when every other action is unavailable, so an error state is never a
   *  dead end; a retained journal resurfaces as the interrupted block. */
  function closePendingResult(): void {
    if (!pendingResult || pendingBusy() || operation !== null || pendingReset?.busy) return;
    pendingResult = null;
    pendingErrorKind = 'none';
    pendingStatusLine = '';
    pendingRetryAvailable = false;
    pendingCleanupPending = false;
    teardownPendingFlyin();
    void refresh();
  }

  /**
   * Final action: run the host-coordinated recovery transaction for this
   * exact result. The renderer never writes - the host proves stock, reconciles
   * this GPU's profile and clears the exact journal record under one
   * admission. The renderer's target/profile read is a HINT only.
   */
  async function resetPendingResult(): Promise<void> {
    const pending = pendingResult;
    if (!pending || !flyin || pendingBusy() || operation !== null) return;
    if (pendingReset?.busy || pendingReset?.done) return;
    const base = pendingReset ?? pendingResetIdle();
    if (!base.available) return;
    const token = claimOperation('recovery');
    if (token === null) return;
    try {
      // Choose the merged kind only when this GPU really has an active
      // mapping; its id rides as a hint the host re-derives and re-checks.
      const resolved = await activeProfileIdFor(pending.snapshot.deviceKey).catch(() => undefined);
      const activeId = resolved === undefined ? activeProfileId : resolved;
      const request = recoveryTransactionRequest({
        kind: activeId ? 'both' : 'reset',
        expectedTarget: pending.snapshot.expectedTarget,
        activeProfileId: activeId,
      });
      if (!request) {
        pending.error = RECOVERY_IDENTITY_MESSAGE;
        pendingErrorKind = 'restore-failed';
        pendingStatusLine = 'Recovery unverified.';
        updatePendingFlyin();
        return;
      }
      pendingReset = { ...base, busy: true, message: null };
      pending.error = null;
      pendingErrorKind = 'none';
      pendingStatusLine = 'Running the host recovery...';
      updatePendingFlyin();
      let reply: RecoveryTransactionReply | null = null;
      try {
        reply = await api.recoveryTransaction(pending.snapshot.deviceId, request);
      } catch (caught) {
        pendingReset = { ...base, busy: false };
        pending.error = caught instanceof Error ? caught.message : String(caught);
        pendingErrorKind = 'restore-failed';
        pendingStatusLine = 'Recovery unverified.';
        updatePendingFlyin();
        return;
      }
      // The host is the only authority: republish its fresh read so every
      // page (and this modal's next refresh) sees the post-recovery state.
      await publishRecoveryRead(pending.snapshot.deviceId);
      const outcome = recoveryReplyOutcome(reply);
      const ui = recoveryReplyUiState(outcome);
      if (outcome.success) {
        // The host proved stock and settled the journal: this is the one reply
        // allowed to clear the shared VF cleanup latch. A refusal, timeout or
        // unproven read never reaches this branch and never clears it.
        recordVfRecoveryReply(outcome, pending.snapshot.deviceKey);
        syncVfLatchActive(pending.snapshot.deviceKey);
        pendingReset = {
          ...base, busy: false, done: true, message: null,
          rows: resetComparisonRows(pending.comparison.rows, reply?.state ?? null, pending.snapshot.units),
        };
        pending.outcome = 'pending';
        pending.error = null;
        pendingErrorKind = 'none';
        pendingProfileActive = false;
        pendingStatusLine = '';
        updatePendingFlyin();
        toast(outcome.tone, outcome.title, outcome.message);
        void refresh();
      } else if (ui.busy) {
        // The host worker still owns the flight, the gates and the journal:
        // stay busy, show the notice and never re-issue the transaction.
        pendingReset = { ...base, busy: true, message: ui.notice };
        updatePendingFlyin();
        toast(outcome.tone, outcome.title, outcome.message);
        const settled = await waitForRecoveryToSettle();
        if (closed || pendingResult !== pending) return;
        if (settled) {
          pendingReset = { ...base, busy: false };
          pending.error = 'The recovery worker has settled. Verify the settings before further tuning.';
          pendingErrorKind = 'restore-failed';
          pendingStatusLine = 'Recovery unverified.';
        } else {
          // Do not leave the fly-in busy forever: the bounded window is over,
          // so the user gets the controls back with an honest warning. Apply
          // stays guarded (restore-failed) - only the reset can be retried.
          pendingReset = { ...base, busy: false, message: 'The recovery worker did not settle in time. Re-check the GPU before retrying.' };
          pendingErrorKind = 'restore-failed';
          pendingStatusLine = 'Recovery unverified.';
        }
        updatePendingFlyin();
        void refresh();
      } else {
        pendingReset = { ...base, busy: false };
        pending.error = outcome.message;
        pendingErrorKind = 'restore-failed';
        pendingStatusLine = 'Recovery unverified.';
        updatePendingFlyin();
        toast(outcome.tone, outcome.title, outcome.message);
      }
    } finally {
      releaseOperation(token);
    }
  }

  /** The VF cleanup latch for the selected GPU (a non-row blocker). */
  function vfCleanupPendingNow(): boolean {
    return isVfCleanupLatched(
      expectedTarget?.deviceKey
      ?? (deviceKey.length > 0 ? deviceKey : null)
      ?? caps?.deviceKey
      ?? device?.deviceKey
      ?? null,
    );
  }

  /**
   * The ONE shared preflight evaluation for both tabs. The Undervolt checklist,
   * the Overclock checklist, the summary and both admission decisions all read
   * this result, so they can never disagree.
   */
  function sharedPreflightNow(allowRetestReferenceMismatch = false): AutoOcSharedPreflight | null {
    if (!facts) return null;
    return evaluateAutoOcSharedPreflight({
      battlemage: facts.battlemage,
      autoTuningModel: facts.autoTuningModel,
      integrated: facts.integrated,
      mobile: facts.mobile,
      capsReadable: caps !== null && !capsUnverified,
      vfSupported: caps?.controls?.vfCurve === true,
      vfRange: caps?.vfCurveRange ?? null,
      stockCurve: currentState?.vfCurveDefault ?? null,
      liveCurve: currentState?.vfCurve ?? null,
      freqOffsetMhz: currentState?.gpuFreqOffsetMhz,
      voltOffsetV: currentState?.gpuVoltOffsetV,
      fanControl: facts.fanControl,
      fanMode: facts.fanMode,
      activeProfile: facts.activeProfile,
      arcSleepActive: facts.arcSleepActive,
      arcSleepError: facts.arcSleepError === true,
      stabilityRunning: facts.stabilityRunning,
      gate: gate ? { enabled: gate.enabled === true, elevated: gate.elevated === true, reason: gate.reason ?? null } : null,
      preview,
      cleanupPending: vfCleanupPendingNow(),
    }, allowRetestReferenceMismatch);
  }

  /** The STOCK/LIVE/range table predicates (also used by result recovery). */
  function curveTableFactsNow(): VfCurveTableFacts | null {
    if (!facts) return null;
    return evaluateVfCurveTables(
      caps?.vfCurveRange ?? null,
      currentState?.vfCurveDefault ?? null,
      currentState?.vfCurve ?? null,
    );
  }

  /**
   * The composed admission refusal: the existing core/recovery decision plus
   * every shared preflight predicate. A VF retest may run while its verified
   * custom curve is live, so only the two curve-divergence refusals are exempt
   * for it - invalid or missing curve data and every other refusal still
   * block, and a fresh (non-retest) divergent curve blocks.
   */
  function admissionRefusal(retest: RetestCandidate | null = null): AutoOcRefusal | null {
    const shared = retest?.vfCurve ? sharedPreflightNow(true) : sharedPreflight;
    return composeAutoOcAdmissionRefusal(refusal, shared?.refusal ?? null, !!retest?.vfCurve);
  }

  // ---- Crash-recovery capability state --------------------------------

  /** Recompute the frequency-offset tri-state from caps + crash context. */
  function updateOffsetStatus(): void {
    const range = caps?.ranges?.gpuFreqOffsetMhz ?? null;
    offsetStatus = autoOcOffsetStatus({
      readOk: caps !== null && !capsUnverified,
      supported: caps?.controls?.gpuFreqOffset === true,
      range: range ? { min: range.min, max: range.max, step: range.step } : null,
      crashContext: interrupted !== null,
      pendingJournal: pendingJournalForGpu,
    });
  }

  /**
   * The ONE place a live capability payload becomes the modal's derived state
   * (units, plan, facts, refusal, VF refusal). refresh() and the bounded
   * Re-check both come through here, so a fresh read can never update one
   * surface while leaving another stale.
   */
  function applyCapabilities(capabilities: Capabilities | null, state: DeviceState | null): void {
    caps = capabilities;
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
      autoTuningModel: autoTuningModelOf(deviceName, caps ?? device ?? undefined),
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
      arcSleepActive,
      arcSleepError,
      stabilityRunning,
      powerLimitSupported: autoOcStageSupported(caps, 'pl'),
      voltageSupported: autoOcStageSupported(caps, 'voltage'),
    };
    refusal = !expectedTarget && !preview
      ? { code: 'identity', message: 'GPU could not be identified for a native write.' }
      : autoOcPreflight(facts, preview);
    // Unreadable is not unsupported, and it is not a start: the tri-state
    // blocks admission (Run and VF) instead of letting stale cached caps
    // claim a working control the dial already calls unavailable.
    refusal = autoOcRecoveryRefusal(offsetStatus, refusal);
    // The core sweep shares the driver tuning surface with the VF curve: a
    // custom curve cannot survive a nonzero core offset, so it must be stock.
    if (!preview && !refusal) {
      const curveBlock = coreOffsetCurveRefusal(state?.vfCurveDefault, state?.vfCurve);
      if (curveBlock) refusal = curveBlock;
    }
    // ONE shared evaluation feeds both checklists, both summaries and both
    // admission decisions (the Overclock run and the Undervolt run).
    sharedPreflight = sharedPreflightNow();
    vfRefusal = sharedPreflight ? sharedPreflight.refusal : { code: 'no-gpu', message: 'No GPU is selected.' };
  }

  /**
   * Re-read this GPU's capabilities with the bounded retry (0/250/750 ms).
   * Aborts when the modal closes or the selected device changes; a late
   * result is discarded and never painted. On success the modal is rebuilt
   * from the fresh payload and the focused device's store caps are updated;
   * on failure the caps are marked unverified.
   */
  async function readCapsBounded(): Promise<'ok' | 'failed' | 'aborted'> {
    if (!device) return 'failed';
    const requestedDeviceId = device.id;
    const requestedDeviceKey = deviceKey;
    const aborted = (): boolean => {
      if (closed) return true;
      const live = ctx.store.get();
      const selected = live.devices?.find((row) => row.id === requestedDeviceId) ?? null;
      return live.deviceId !== requestedDeviceId || (selected?.deviceKey ?? '') !== requestedDeviceKey;
    };
    capsRecheckBusy = true;
    const result = await readAutoOcCapsWithRetry<Capabilities>({
      read: () => api.getCapabilities(requestedDeviceId),
      sleep: (ms) => new Promise((resolve) => setTimeout(resolve, ms)),
      aborted,
    });
    capsRecheckBusy = false;
    if (result.ok) {
      capsUnverified = false;
      caps = result.value;
      deviceName = caps.deviceName ?? device?.name ?? deviceName;
      // The store is the shared capability source for the focused GPU only.
      if (ctx.store.get().deviceId === requestedDeviceId) ctx.store.set({ caps: result.value });
      return 'ok';
    }
    if (result.aborted) return 'aborted';
    capsUnverified = true;
    return 'failed';
  }

  /** Re-check GPU: only offered while the offset control is unavailable. */
  function recheckButton(): HTMLElement | null {
    if (offsetStatus !== 'unavailable') return null;
    return el('button', {
      type: 'button',
      class: 'btn btn-ghost btn-sm auto-oc-recheck',
      text: capsRecheckBusy ? 'Re-checking...' : 'Re-check GPU',
      disabled: capsRecheckBusy || running || undervoltRun || recoveryBusy || operation !== null || undefined,
      'aria-busy': capsRecheckBusy ? 'true' : undefined,
      onClick: () => void recheckGpu(),
    });
  }

  async function recheckGpu(): Promise<void> {
    if (capsRecheckBusy || running || undervoltRun || recoveryBusy || operation !== null) return;
    capsRecheckAnnouncement = null;
    // Render the busy state before the bounded read starts (aria-busy).
    capsRecheckBusy = true;
    paint();
    const result = await readCapsBounded();
    capsRecheckBusy = false;
    if (result === 'aborted') {
      if (!closed) paint();
      return;
    }
    updateOffsetStatus();
    applyCapabilities(caps, currentState);
    // The user's re-check also re-reads the journal once: only a confirmed
    // settled record releases a timeout block.
    await settleRecoveryNotice();
    capsRecheckAnnouncement = autoOcRecheckAnnouncement(result, offsetStatus);
    paint();
    focusAfterRecheck();
  }

  /** Focus stays on Re-check on failure; when the button disappeared the Run
   *  control is the next honest stop. */
  function focusAfterRecheck(): void {
    const recheck = body.querySelector<HTMLElement>('.auto-oc-recheck');
    if (recheck && !(recheck as HTMLButtonElement).disabled) { recheck.focus(); return; }
    const runButton = actions.querySelector<HTMLElement>('.auto-oc-run');
    if (runButton && !(runButton as HTMLButtonElement).disabled) { runButton.focus(); return; }
    if (panel.contains(document.activeElement)) return;
    panel.focus();
  }

  // This modal's retest derives a tuple for the runner, so it never acts on
  // the untrusted restart notice. The host-owned recovered-settings offer is
  // presented by the recovered-retest status flow (offerId/revision), not here.
  function phaseOneRetest(): RetestCandidate | null { return null; }

  /**
   * The ONE admission decision for the Undervolt CTA and its handler.
   *
   * The rendered disabled state and the handler's gate answer the same
   * question: the model (B570/B580), the core preflight refusal (`not-stock`,
   * `manual-profile-active`, `unsupported-model`, `not-b-series`, identity),
   * the VF-specific refusal, the recovery owner and the resolved native apply
   * target. A refusal the page only RENDERS is not an admission test.
   */
  function undervoltAdmission(): { ok: boolean; reason: string | null; target: ExpectedGpuApplyTarget | null } {
    if (interruptedBlocked()) {
      return {
        ok: false,
        reason: BLOCKED_UNTIL_VERIFIED,
        target: expectedTarget,
      };
    }
    // A recovery owns the GPU: the CTA is disabled with the reason instead of
    // looking available while the handler silently refuses.
    if (recoveryOwnsModal()) {
      return {
        ok: false,
        reason: 'Recovery is running on this GPU. The Undervolt test is unavailable until it finishes.',
        target: expectedTarget,
      };
    }
    const blocked = admissionRefusal();
    const ok = autoOcLiveRunAllowed({
      preview, refusal: blocked, gateEnabled: gate?.enabled === true, hasTarget: expectedTarget !== null,
    });
    return { ok, reason: ok ? null : blocked?.message ?? null, target: expectedTarget };
  }

  /** Same physical apply target (deviceKey + PCI/BDF), never a re-resolved one. */
  function sameApplyTarget(a: ExpectedGpuApplyTarget | null, b: ExpectedGpuApplyTarget | null): boolean {
    if (a === null || b === null) return a === b;
    return a.deviceKey === b.deviceKey
      && a.physicalTarget.pciVendorId === b.physicalTarget.pciVendorId
      && a.physicalTarget.pciDeviceId === b.physicalTarget.pciDeviceId
      && a.physicalTarget.bdf.bus === b.physicalTarget.bdf.bus
      && a.physicalTarget.bdf.device === b.physicalTarget.bdf.device
      && a.physicalTarget.bdf.function === b.physicalTarget.bdf.function;
  }

  /** The pure planner owns the raw <-> display conversion (unit-tested). */
  function buildPlanFrom(capabilities: Capabilities | null, state: DeviceState | null, name: string): AutoOcStagedPlan {
    return buildAutoOcStagedPlan(capabilities, state, name, { includeVram });
  }

  async function refresh(requireFresh = false): Promise<boolean> {
    // A recovery write owns the modal's state until it settles; a concurrent
    // refresh would read a half-applied tuple and paint it as current.
    if (recoveryBusy) return false;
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
    let succeeded = false;
    try {
      if (requireFresh && !device) throw new Error('No GPU is selected.');
      const requestedDevice = device;
      const requestedKey = deviceKey;
      const fresh = requireFresh && requestedDevice ? await readAutoOcFreshInputs(api, requestedDevice.id) : null;
      if (fresh) {
        const selected = ctx.store.get();
        const currentDevice = selected.devices?.find((row) => row.id === selected.deviceId) ?? null;
        if (selected.deviceId !== requestedDevice?.id || currentDevice?.deviceKey !== requestedKey) {
          throw new Error('GPU changed during the preflight refresh.');
        }
        caps = fresh.caps;
        deviceName = fresh.caps.deviceName ?? requestedDevice?.name ?? '';
        capsUnverified = false;
        state = fresh.state;
      } else if (device) state = await api.getCurrentSettings(device.id).catch(() => state);
      currentState = state;
      const [gateResult, profiles, arcSleep, stability, health] = fresh
        ? [fresh.gate, fresh.profiles, fresh.arcSleep, fresh.stability, fresh.health] as const
        : await Promise.all([
        api.autoOcGate(),
        api.profilesList(),
        api.arcSleepStateGet().catch(() => null),
        api.stabilityRunStatus().catch(() => null),
        api.health().catch(() => null),
        ]);
      gate = gateResult;
      preview = health?.backend === 'mock' || gateResult.preview === true;
      const arcSleepGate = autoOcArcSleepGate({ snapshot: arcSleep, settings: profiles?.settings });
      arcSleepActive = arcSleepGate.active;
      arcSleepError = arcSleepGate.error;
      stabilityRunning = stability?.state === 'running';
      // A retained sweep journal keeps every start blocked across
      // close/reopen — manual header opens included — on either tab. The
      // modal's OWN active run is excluded (its journal is expected), and
      // a manual lease never blocks (see sweepJournalInterruptedNotice).
      // The block clears only when no journal remains pending (a verified
      // reset/recovery cleared it); an unreadable read keeps prior state.
      // A pending result's journal is NOT an interrupted run: it is the
      // deferred tuple awaiting the fly-in's decision.
      if (!running && !undervoltRun && pendingResult === null) {
        const pendingJournal = fresh ? fresh.journal : await api.autoOcJournalGet()
          .then((journal) => journal)
          .catch(() => undefined);
        if (pendingJournal !== undefined) {
          // One global journal record: a pending one is never assumed to
          // belong to another GPU (fail closed for the tri-state).
          pendingJournalForGpu = pendingJournal !== null;
          if (pendingJournal === null && recoveryUnsettled) {
            // The worker's decision is durable: the record is gone.
            recoveryUnsettled = false;
            recoveryNotice = null;
          }
          const notice = sweepJournalInterruptedNotice(pendingJournal);
          if (notice && interrupted?.runId !== notice.runId) {
            interrupted = { ...notice, verified: null };
          } else if (notice && interrupted?.outcome === 'restored') {
            // A different record supersedes the verified summary; the same
            // run keeps it (the notice itself carries no proof).
            interrupted = { ...notice, verified: interrupted.runId === notice.runId ? interrupted.verified : null };
          }
          if (!notice && pendingJournal === null && interrupted?.outcome === 'failed') {
            interrupted = null;
          }
        }
      }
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
      // Open-time caps recovery: an interrupted notice or a missing first
      // read is exactly when the cached caps cannot be trusted. ONE bounded
      // re-read (0/250/750 ms), abortable on close/device change; on failure
      // the caps stay unverified and the UI says "unavailable".
      if (!capsRecheckDone && device && (interrupted !== null || caps === null)) {
        capsRecheckDone = true;
        await readCapsBounded();
      }
      updateOffsetStatus();
      applyCapabilities(caps, state);
      startTelemetry();
      succeeded = true;
    } catch (caught) {
      error = caught instanceof Error ? caught.message : String(caught);
    }
    loading = false;
    paint();
    return succeeded;
  }

  type RunnerLease = { runId: string; generation: number };

  function applyPatch(
    patch: Settings,
    binding: WriteBinding | null = currentBinding(),
    runnerLease?: RunnerLease,
  ): Promise<ApplyResponse> {
    if (!binding) throw new Error('No GPU is selected.');
    const opts = {
      ...(binding.expectedTarget ? { expectedTarget: binding.expectedTarget } : {}),
      ...(runnerLease ? { runnerLease } : {}),
    };
    return api.applySettings(binding.deviceId, patch,
      Object.keys(opts).length > 0 ? opts : undefined);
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
    // Evidence for an accepted blocked gate. The native journal accepts and
    // persists these optional fields; an older journal omits them.
    if (tdrOverride) {
      journal.tdrPolicyOverride = true;
      journal.tdrPolicy = tdrOverride.verdict;
    }
    await api.autoOcJournalWrite(journal);
  }

  function previewApi(): AutoOcRunApi {
    const polls = new Map<string, number>();
    let previewMs = Date.now();
    const previewClock = (): number => { previewMs += AUTO_OC_PREVIEW_CLOCK_STEP_MS; return previewMs; };
    let soak = 0;
    let previewVram = currentState?.vramFreqOffsetGts ?? null;
    return {
      journal: async () => {},
      clearJournal: async () => {},
      applyControl: async (stage, value) => {
        if (stage === 'vram') previewVram = units.vram.toRaw(value);
      },
      applyVerifiedCurve: async () => {},
      tdrRecovery: async () => null,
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
        // Monotonic synthetic evidence. The window verdict derives its
        // throughput from the CUMULATIVE unique-bytes delta and refuses a pass
        // without one, and every counter delta must stay positive across
        // windows of the same preview session. 2 TB per poll over the
        // multi-second preview window is far above the 50 GB/s floor.
        const evidence = {
          sampleCount: count,
          artifactChecks: count * 2,
          workloadUniqueBytes: count * 2_000_000_000_000,
          vramAllocationComplete: true,
          thresholdBreaches: 0, tdrCount: 0, artifactErrorCount: 0,
          whea: { errorCount: 0 },
        };
        if (runId.startsWith('preview-long-')) {
          return {
            state: 'running', ...evidence,
            metrics: { currentTempC: 60, vramTempC: 72, vramClockMhz: previewVram },
          };
        }
        if (count < 2) {
          return { state: 'running', ...evidence, metrics: { currentTempC: 58 + (count % 3), vramTempC: 72 } };
        }
        // The simulated soak always performs artifact readback checks, so the
        // preview exercises the "no checks, no pass" gate with real proof.
        return {
          state: 'completed', outcome: 'passed', ...evidence,
          metrics: { currentTempC: 62, vramTempC: 72, vramClockMhz: previewVram },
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
  async function applyWithDeadline(
    patch: Settings,
    binding: WriteBinding | null = currentBinding(),
    runnerLease?: RunnerLease,
  ) {
    let timer: ReturnType<typeof setTimeout> | undefined;
    const deadline = new Promise<never>((_resolve, reject) => {
      // No restore claim here: the deadline only gives up on THIS write.
      // Whether anything is restored is the caller's decision, reported by
      // its own restore verdict.
      timer = setTimeout(() => reject(new Error(
        'GPU write unanswered in ' + GPU_WRITE_DEADLINE_MS / 1000
        + ' s. The driver may be wedged.')), GPU_WRITE_DEADLINE_MS);
    });
    try {
      return await Promise.race([applyPatch(patch, binding, runnerLease), deadline]);
    } finally {
      if (timer !== undefined) clearTimeout(timer);
    }
  }

  function liveApi(runId: string, startedAt: string, pushed: StabilityRunStatus[], liveness: ReturnType<typeof createRunnerLiveness>): AutoOcRunApi {
    // The status channel returns null once a run is finalised, so the last
    // non-null status (usually the pushed terminal event) is the only proof.
    const lastSoak = new Map<string, AutoOcSoakStatus & { state: 'running' | 'completed' | 'aborted' }>();
    // The newest host-issued runner lease. Every sweep apply presents it, so a
    // takeover's revocation refuses a stale write instead of letting it land.
    let runnerLease: RunnerLease | null = null;
    const noteRunnerLease = (status: { runnerLease?: { runId?: unknown; generation?: unknown } | null } | null | undefined): void => {
      const lease = status?.runnerLease;
      const generation = Number(lease?.generation);
      if (lease && typeof lease.runId === 'string' && lease.runId.length > 0
        && Number.isFinite(generation) && generation >= 1) {
        runnerLease = { runId: lease.runId, generation };
      }
    };
    return {
      journal: async (entry: AutoOcJournalEntry) => {
        await writeJournal(runId, startedAt, entry);
      },
      clearJournal: async () => { await runnerActions.clear(); },
      applyControl: async (stage, value) => {
        const key = CONTROL_KEY[stage];
        const raw = units[stage].toRaw(value);
        const response = await applyWithDeadline({ [key]: raw } as Settings,
          currentBinding(), runnerLease ?? undefined);
        const control = response?.result?.perControl?.[key];
        if (response?.result?.ok !== true || control?.ok !== true || control?.readBackEqual !== true) {
          throw driverFailureError('The driver did not verify ' + STAGE_LABEL[stage].toLowerCase() + ' '
            + formatStageValue(stage, value) + '.', control ?? response?.result ?? response);
        }
      },
      // Crash-recovery VF retest only: the injected helper owns the journal
      // ordering (never the request as verified), the cleanup-latch record and
      // the read-back proof; this closure owns the real native IO.
      tdrRecovery: () => tdrRecoveryProbe(),
      applyVerifiedCurve: async (curve) => {
        if (!device) throw new Error('No GPU is selected.');
        const fresh = await api.getCurrentSettings(device.id);
        const liveCurve = Array.isArray(fresh?.vfCurve) ? fresh!.vfCurve! : null;
        const stockCurve = Array.isArray(fresh?.vfCurveDefault) ? fresh!.vfCurveDefault! : null;
        if (!liveCurve || !stockCurve) {
          throw new Error('The VF curve could not be read before the retest. Nothing was written.');
        }
        const outcome = await applyVerifiedCurveWrite({
          requested: curve.map((point) => ({ ...point })),
          live: liveCurve.map((point) => ({ ...point })),
          range: caps?.vfCurveRange ?? null,
          deviceKey: deviceKey.length > 0 ? deviceKey : null,
          write: async (requested, previous) => {
            // A curve write is only accepted with both core offsets at zero;
            // the journal written first restores the scalars AND the curve.
            const coreOffset = Number(fresh?.gpuFreqOffsetMhz ?? 0);
            const voltOffset = Number(fresh?.gpuVoltOffsetV ?? 0);
            if (coreOffset !== 0 || voltOffset !== 0) {
              const zeroed = await applyWithDeadline({ gpuFreqOffsetMhz: 0, gpuVoltOffsetV: 0 },
                currentBinding(), runnerLease ?? undefined);
              if (zeroed?.result?.ok !== true) {
                throw new Error('The core offsets could not be cleared for the VF retest.');
              }
            }
            const response = await applyWithDeadline({
              vfCurve: requested,
              vfCurveBaseline: previous,
              vfCurveSearchAdmission: true,
            }, currentBinding(), runnerLease ?? undefined);
            return vfResultResponse(response);
          },
          journal: async (phase, verifiedCurve) => {
            await writeJournal(runId, startedAt, {
              phase, stage: 'vf', target: null, lastVerifiedMhz: 0,
              vf: {
                pointIndex: -1, pointVoltageV: 0,
                targetFreqMhz: Math.max(...verifiedCurve.map((point) => point.freqMhz)),
                voltageTrialMv: 0, step: 0,
                stockCurve: stockCurve.map((point) => ({ ...point })),
                restoreCurve: liveCurve.map((point) => ({ ...point })),
                verifiedCurve: verifiedCurve.map((point) => ({ ...point })),
              },
            });
          },
        });
        if (!outcome.ok) throw new Error(outcome.message);
      },
      startSoak: async (seconds: number, options?: { probeInterval?: number; validation?: boolean; loadProfile?: StabilityLoadProfile }) => {
        liveness.beginStart();
        const run = await api.stabilityRunStart({
          deviceKey, cadenceMs: AUTO_OC_CADENCE_MS, durationSec: seconds,
          // The runner owns recovery, so the host never reverts this run.
          onAbort: 'none',
          // `validation:true` ONLY for the runner's explicit fixed-tuple
          // validation start, and only on a genuinely safe, un-overridden TDR
          // gate. Intermediate stages, the shared VRAM session and multi-tuple
          // validation sessions stay unmarked.
          validation: options?.validation === true
            && autoOcValidationRun(tdrOverride, tdrState.lastVerdict),
          ...(options?.probeInterval === undefined ? {} : { probeInterval: options.probeInterval }),
          ...(options?.loadProfile === undefined ? {} : { loadProfile: options.loadProfile }),
        });
        noteRunnerLease(run);
        runnerActions.observe(run);
        liveness.adopt(run);
        return run.runId;
      },
      pollSoak: async (runId) => {
        const cached = lastSoak.get(runId) ?? null;
        const polled = await api.stabilityRunStatus(runId).catch(() => null);
        if (polled) liveness.observe(polled);
        if (polled) runnerActions.observe(polled);
        // An id the host no longer tracks answers `state: 'unknown'`, never
        // null. Treat it as "no data" (the cached/pushed proof still wins)
        // instead of mapping it to 'running' and stalling the step forever.
        const livePoll = polled && polled.state !== 'unknown' ? polled : null;
        const terminalPush = pushed
          .filter((entry) => entry.runId === runId && (entry.state === 'completed' || entry.state === 'aborted'))
          .pop() ?? null;
        const push = terminalPush as
          (AutoOcSoakStatus & { state: 'running' | 'completed' | 'aborted' }) | null;
        const polledStatus = livePoll as
          (AutoOcSoakStatus & { state: 'running' | 'completed' | 'aborted' }) | null;
        // A pending push must never outrank a settled poll for the same run.
        const preferCandidate = (
          a: (AutoOcSoakStatus & { state: 'running' | 'completed' | 'aborted' }) | null,
          b: (AutoOcSoakStatus & { state: 'running' | 'completed' | 'aborted' }) | null,
        ): (AutoOcSoakStatus & { state: 'running' | 'completed' | 'aborted' }) | null => {
          if (!a) return b;
          if (!b) return a;
          const confirmed = (value: AutoOcSoakStatus): boolean =>
            value.revertState === 'reverted' || value.revertState === 'failed';
          if (confirmed(b) && !confirmed(a)) return b;
          return a.revertState === 'pending' && b.revertState !== 'pending' ? b : a;
        };
        const later = preferCandidate(push, polledStatus);
        // First terminal proof wins, EXCEPT a terminal whose revert was still
        // pending: a later settled result must replace it.
        const latest = preferSettledSoak(cached, later);
        if (!latest) return null;
        noteRunnerLease(latest);
        if (latest === cached) return cached;
        const state: 'running' | 'completed' | 'aborted' = latest.state === 'aborted'
          ? 'aborted'
          : latest.state === 'completed' ? 'completed' : 'running';
        const status = {
          ...toWindowStatus(latest), state,
          // Host taxonomy (S1/S2) forwarded explicitly: a legacy status adds
          // nothing, a native one keeps every field and gains segmentWarning.
          ...autoOcHostTaxonomyFields(latest),
          // Retain the adapter's nullable recovery contract.
          revertState: latest.revertState ?? null,
          reverted: latest.reverted ?? null,
          revertTarget: latest.revertTarget ?? null,
          revertError: latest.revertError ?? null,
        };
        lastSoak.set(runId, status);
        // Once a terminal status is cached with its recovery settled, the raw
        // pushed entries for this run are no longer needed: lastSoak is what
        // preferSettledSoak keeps returning. Keep them while a revert is still
        // pending so a later settled push can replace it.
        if (status.state !== 'running' && status.revertState !== 'pending') {
          for (let index = pushed.length - 1; index >= 0; index -= 1) {
            if (pushed[index].runId === runId) pushed.splice(index, 1);
          }
        }
        return status;
      },
      cancelSoak: async (runId) => { await runnerActions.cancel(runId); },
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

  function buildUndervoltCapture(): VfUndervoltCapture | null {
    if (!caps || !currentState || !plan) return null;
    const range = caps.vfCurveRange;
    const stock = currentState.vfCurveDefault;
    const live = currentState.vfCurve;
    if (!vfCurveRangeValid(range) || !isValidNativeVfCurve(stock, range) || !isValidNativeVfCurve(live, range)) return null;
    return {
      stock: cloneVf(stock),
      live: cloneVf(live),
      // The full native range: the runner judges a driver re-solve against the
      // driver's own contract (voltage/frequency limits, grid, point cap).
      range: {
        voltageMinV: Number(range.voltageMinV),
        voltageMaxV: Number(range.voltageMaxV),
        freqMinMhz: Number(range.freqMinMhz),
        freqMaxMhz: Number(range.freqMaxMhz),
        ...(Number.isFinite(range.voltageStepV) ? { voltageStepV: Number(range.voltageStepV) } : {}),
        ...(Number.isFinite(range.frequencyStepMhz) ? { frequencyStepMhz: Number(range.frequencyStepMhz) } : {}),
        maxPoints: Number(range.maxPoints),
      },
      baseline: { ...baseline },
      deviceKey,
      mode: previousMode ?? 'stock',
      powerLimitW: typeof currentState.powerLimitW === 'number' && Number.isFinite(currentState.powerLimitW)
        ? units.pl.toDisplay(currentState.powerLimitW)
        : null,
      vramMhz: typeof currentState.vramFreqOffsetGts === 'number' && Number.isFinite(currentState.vramFreqOffsetGts)
        ? units.vram.toDisplay(currentState.vramFreqOffsetGts)
        : null,
      vramExcluded: !includeVram,
      vram: {
        supported: includeVram && autoOcStageSupported(caps, 'vram'),
        current: typeof currentState?.vramFreqOffsetGts === 'number'
          ? units.vram.toDisplay(currentState.vramFreqOffsetGts)
          : null,
        range: autoOcStageRange('vram', caps, deviceName),
      },
    };
  }

  /**
   * The one TDR start gate (spec A3). Both start paths call this BEFORE any
   * plan, candidate or apply:
   *
   * * a `safe` verdict with nothing pending resolves `true`;
   * * a blocked verdict renders the inline panel and resolves only from
   *   "Proceed anyway" (`true`) or Cancel/Close (`false`);
   * * a catalog that cannot be read fails closed; no timeout or exception can
   *   fall through to a start;
   * * a host with NO `tdrPolicy` is the documented dev-only bypass: an
   *   explicit "policy unknown (dev build)" note, never a fabricated safe.
   */
  async function requireSafeTdrPolicy(): Promise<boolean> {
    if (tdrGateBusy) return false;
    tdrGateBusy = true;
    // A new start is a new gate attempt: any revert still in flight for an
    // older attempt must not resolve it.
    beginTdrGateAttempt(tdrState);
    // The catalog read is the ONLY await before a start may be authorized.
    // Capturing the attempt token here means a verdict that lands after the
    // modal closed (close() settles the attempt) can never resolve this gate
    // true and start a sweep with no window.
    const attempt = tdrState.attempt;
    tdrGateNote = null;
    let policy: StabilityTdrPolicy | null = null;
    try {
      const catalog = await api.registryCatalog();
      policy = catalog?.tdrPolicy ?? null;
    } catch (caught) {
      if (attempt !== tdrState.attempt) return false;
      const message = caught instanceof Error ? caught.message : String(caught);
      const verdict: StabilityTdrPolicy = {
        state: 'unknown',
        code: 'tdr-policy-unknown',
        rebootPending: false,
        effective: null,
        observed: null,
        reasons: [message],
        detail: 'The TDR policy could not be read (' + message + '). Long-run tuning stays blocked until it can be assessed.',
      };
      tdrState.lastVerdict = verdict;
      return publishTdrGate(tdrPolicyGate(verdict), scanMode);
    }
    // A stale read owns nothing: no verdict write, no panel, no start.
    if (attempt !== tdrState.attempt) return false;
    if (!policy) {
      // Electron/mock dev brokers publish no verdict at all. The live native
      // host always does, so a release build that lost it fails closed.
      const devHost = preview || gate?.build !== 'release';
      if (devHost) {
        tdrState.lastVerdict = null;
        tdrGateNote = TDR_DEV_UNKNOWN_NOTE;
        tdrGateBusy = false;
        paint();
        return true;
      }
      return publishTdrGate(tdrPolicyGate(null), scanMode);
    }
    tdrState.lastVerdict = policy;
    const decided = tdrPolicyGate(policy);
    if (!decided.blocked) {
      tdrGateBusy = false;
      return true;
    }
    return publishTdrGate(decided, scanMode);
  }

  /** Render the blocked panel and keep the start waiting for a decision. */
  function publishTdrGate(decided: TdrGate, mode: 'core' | 'vf'): Promise<boolean> {
    tdrState.gate = decided;
    const pendingMode = mode;
    paint();
    return new Promise<boolean>((resolve) => {
      tdrGatePending = (allow, override = allow) => {
        tdrGatePending = null;
        tdrGateBusy = false;
        // This attempt is settled. The token moves so a revert whose
        // rate-delayed reply is still in flight cannot resolve the NEXT gate.
        settleTdrGateAttempt(tdrState);
        if (allow && override) {
          tdrOverride = { verdict: tdrState.lastVerdict, at: Date.now(), mode: pendingMode };
        }
        paint();
        resolve(allow);
      };
    });
  }

  function paintTdrGate(decided: TdrGate): void {
    const panel = el('div', {
      class: 'auto-oc-modal-section auto-oc-tdr-gate',
      role: 'alert',
      dataset: { tdrGate: decided.blocked ? 'blocked' : 'clear', tdrCode: decided.code ?? '' },
    });
    // Every line, including the restart note, is derived from the RESOLVED
    // gate; a revert only adds its bare status line, so an `unknown` verdict
    // never renders a restart claim.
    for (const line of tdrGatePanelLines(tdrState)) {
      panel.append(summarizedParagraph(line.text, {
        class: line.kind === 'headline' ? 'auto-oc-refusal' : 'auto-oc-modal-note',
        role: line.status ? 'status' : undefined,
      }));
    }
    // One line naming the ABORT POLICY, not the gate verdict: a failed
    // validation may hand recovery to the host, and the user must know which
    // settings come back if it does.
    panel.append(el('p', {
      class: 'auto-oc-modal-note auto-oc-tdr-abort-policy',
      dataset: { tdrAbortPolicy: 'true' },
      text: scanMode === 'vf'
        ? 'A failed validation restores the stock curve, or ends failed if unverified.'
        : 'A failed validation restores pre-sweep settings, or ends failed if unverified.',
    }));
    if (tdrState.error) {
      panel.append(summarizedParagraph(tdrState.error, { class: 'auto-oc-refusal', role: 'status' }));
    }
    body.append(panel);
    const revertInFlight = tdrState.revertInFlight === tdrState.attempt;
    if (decided.offerRevert && !tdrState.revertDone) {
      actions.append(el('button', {
        type: 'button',
        class: 'btn btn-ghost btn-sm auto-oc-tdr-revert',
        text: 'Revert TDR delay',
        disabled: revertInFlight || undefined,
        onClick: () => void revertTdrDelay(),
      }));
    }
    actions.append(el('button', {
      type: 'button',
      class: 'btn btn-primary btn-sm auto-oc-tdr-proceed',
      text: 'Proceed anyway',
      onClick: () => tdrGatePending?.(true),
    }));
    actions.append(el('button', {
      type: 'button',
      class: 'btn btn-ghost btn-sm auto-oc-tdr-cancel',
      text: 'Cancel',
      onClick: () => tdrGatePending?.(false),
    }));
  }

  /**
   * Revert the consented `tdr-delay` tweak through the existing apply path.
   *
   * The owning attempt, its gate and the pending resolver are captured BEFORE
   * any await. `runTdrGateRevert` re-checks ownership immediately after the
   * outer await and again in its catch before ANY mutation, so a stale
   * success, a stale catalog result or a stale rejection changes nothing on a
   * newer attempt's panel.
   */
  async function revertTdrDelay(): Promise<void> {
    if (!tdrState.gate) return;
    const pending = tdrGatePending;
    const run = runTdrGateRevert(tdrState, {
      entryId: TDR_REVERT_ENTRY_ID,
      revert: (entryId) => api.registryApply(entryId, 'revert'),
      readPolicy: async () => (await api.registryCatalog())?.tdrPolicy ?? null,
      // Reached only while this attempt still owns the gate and the fresh
      // verdict is fully safe: continue the start with no override.
      onUnblock: () => {
        if (pending) pending(true, false);
        else paint();
      },
    });
    // The helper marks the attempt before its first await, so this paint
    // disables the revert button for the duration.
    paint();
    const outcome = await run;
    // Stale completions changed no state and the newer attempt owns the panel.
    // Unblocked already painted via its resolver; only apply a resolved gate.
    if (outcome === 'failed' || outcome === 'blocked') paint();
  }

  function tdrOverrideSuffix(): string {
    return tdrOverride ? ' TDR policy override was recorded for this run.' : '';
  }

  async function run(): Promise<void> {
    const retest = phaseOneRetest();
    // One operation at a time, and never while the preflight is still loading.
    if (running || recoveryBusy || recoveryUnsettled || !plan || !facts || !device || tdrGateBusy
      || loading || operation !== null || pendingResult !== null) return;
    if (interruptedBlocked()) {
      lastMessage = BLOCKED_UNTIL_VERIFIED;
      toast('error', 'Auto Tuning blocked', lastMessage);
      paint();
      return;
    }
    // A VF retest deliberately runs with a custom curve live (the verified
    // tuple IS the curve), so only its curve-divergence refusal is not a
    // start block; invalid/missing curve data and every other refusal remain.
    const runRefusal = admissionRefusal(retest);
    if (!autoOcLiveRunAllowed({
      preview, refusal: runRefusal, gateEnabled: gate?.enabled === true, hasTarget: expectedTarget !== null,
    })) return;
    const admittedTarget = expectedTarget;
    tdrOverride = null;
    // The guard is held from the preflight through the TDR consent AND the
    // final refresh: a second CTA (or a dismissal) cannot race the sweep.
    const runToken = claimOperation('run');
    if (runToken === null) return;
    // The TDR policy gate runs before any plan, candidate or apply. A false
    // answer stops here; no code below this line is reachable without it.
    if (!(await requireSafeTdrPolicy())) { releaseOperation(runToken); return; }
    // The consent can wait on the user: RE-RESOLVE the live row and re-run the
    // preflight - a cached refusal/expectedTarget is not evidence.
    const refreshed = await refresh(true);
    // refresh() re-reads the preflight: the same retest exception applies,
    // and a fresh divergent curve (reference-mismatch) now blocks.
    const freshRefusal = admissionRefusal(retest);
    if (!refreshed || interruptedBlocked() || recoveryOwnsModal() || !sameApplyTarget(expectedTarget, admittedTarget)
      || !plan || !facts || !device || !autoOcLiveRunAllowed({
      preview, refusal: freshRefusal, gateEnabled: gate?.enabled === true, hasTarget: expectedTarget !== null,
    })) {
      lastMessage = freshRefusal?.message
        ?? 'GPU changed during TDR confirmation.';
      paint();
      releaseOperation(runToken);
      return;
    }
    running = true;
    runnerActions.reset();
    cancelled = false;
    status = null;
    lastProfile = null;
    lastMessage = preview ? 'Preview: simulating the staged sweep (no GPU writes).' : 'Starting the staged sweep...';
    paint();
    let runPlan = plan;
    // The fresh read the run's baseline comes from; the snapshot clones it.
    let runFreshState: DeviceState | null = null;
    let unsubscribe: (() => void) | null = null;
    // Terminal Stability pushes for pollSoak's terminal proof. The Details
    // table is fed by the runner status (onStatus), never by this array, so
    // entries are dropped once pollSoak has folded them into its run cache.
    const pushed: StabilityRunStatus[] = [];
    const liveness = createRunnerLiveness(
      (ack) => api.stabilityRunLivenessAck(ack),
      () => {
        cancelled = true;
        toast('warn', 'Auto Tuning recovery', 'The tuning run may be stale and recovery may be in progress. Wait for recovery to finish before tuning again.');
      },
    );
    try {
      if (!preview) {
        // Keep the promotion and its cleanup bound to the same adapter even
        // if the selected row changes while a read is in flight.
        const runDeviceId = device.id;
        const runDeviceKey = deviceKey;
        // Everything before the runner starts is a "pre-run" step: the journal
        // does not exist yet, so a failure here must undo the OC-mode promotion
        // instead of leaving the GPU in advanced mode.
        // Read the LIVE mode and the LIVE curve before ANY write. The curve can
        // become custom after this modal opened (a VF apply elsewhere); the
        // decision owns the promotion so a refusal cannot leave advanced mode
        // behind or reach the runner's restore path.
        const [liveModeResult, freshState] = await Promise.all([
          api.ocModeGet(runDeviceId).catch(() => null),
          api.getCurrentSettings(runDeviceId).catch(() => null),
        ]);
        // The extra state read is later than the consent refresh. Reevaluate
        // every shared predicate against it before mode promotion or setters;
        // unreadable data must not reuse the previous successful snapshot.
        if (!freshState) throw new Error('Current GPU settings could not be read before the run.');
        const selectedNow = ctx.store.get();
        const selectedRow = selectedNow.devices?.find((row) => row.id === selectedNow.deviceId) ?? null;
        const selectedTarget = gpuApplyTargetOptions(selectedRow).expectedTarget ?? null;
        if (!selectedRow || selectedNow.deviceId !== runDeviceId || selectedRow.deviceKey !== runDeviceKey
          || !sameApplyTarget(selectedTarget, admittedTarget)
          || interruptedBlocked() || recoveryOwnsModal()) {
          throw new Error('GPU or recovery state changed before the run.');
        }
        device = selectedRow;
        deviceKey = runDeviceKey;
        expectedTarget = selectedTarget;
        currentState = freshState;
        applyCapabilities(caps, freshState);
        const latestRefusal = admissionRefusal(retest);
        const start = coreRunStart({
          preview,
          preflight: latestRefusal,
          stockCurve: freshState?.vfCurveDefault,
          // A VF retest validates the curve that is live by design; feeding the
          // stock reference as "live" skips the stock-curve start block without
          // weakening it for every other run.
          liveCurve: retest?.vfCurve ? freshState?.vfCurveDefault : freshState?.vfCurve,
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
          const waiver = await api.waiverAccept(runDeviceId, admittedTarget ?? undefined);
          if (waiver?.accepted !== true) throw new Error('The OC waiver was not accepted.');
          if (start.promoteTo) await api.ocModeSet(start.promoteTo, runDeviceId, runDeviceKey);
          // Promotion and waiver can take time. The exact snapshot used for
          // the plan and baseline must pass the complete admission again,
          // before the runner can journal or write a sweep control.
          const finalInputs = await readAutoOcFreshInputs(api, runDeviceId);
          const finalSelection = ctx.store.get();
          const finalDevice = finalSelection.devices?.find((row) => row.id === finalSelection.deviceId) ?? null;
          const finalTarget = gpuApplyTargetOptions(finalDevice).expectedTarget ?? null;
          if (!finalDevice || finalDevice.id !== runDeviceId || finalDevice.deviceKey !== runDeviceKey
            || !sameApplyTarget(finalTarget, admittedTarget) || interruptedBlocked() || recoveryOwnsModal()
            || sweepJournalInterruptedNotice(finalInputs.journal)) {
            throw new Error('GPU or recovery state changed before the sweep.');
          }
          if (finalInputs.health.backend === 'mock' || finalInputs.gate.preview === true) {
            throw new Error('The live host changed before the sweep.');
          }
          const freshCaps = finalInputs.caps;
          const freshState = finalInputs.state;
          device = finalDevice;
          deviceKey = runDeviceKey;
          expectedTarget = finalTarget;
          deviceName = freshCaps.deviceName ?? finalDevice.name ?? '';
          gate = finalInputs.gate;
          const finalArcSleepGate = autoOcArcSleepGate({
            snapshot: finalInputs.arcSleep,
            settings: finalInputs.profiles.settings,
          });
          arcSleepActive = finalArcSleepGate.active;
          arcSleepError = finalArcSleepGate.error;
          stabilityRunning = finalInputs.stability?.state === 'running';
          activeProfileId = resolveActiveProfile(finalInputs.profiles.settings, finalInputs.profiles.profiles, deviceKey || null)?.id ?? null;
          pendingJournalForGpu = finalInputs.journal !== null;
          caps = freshCaps;
          capsUnverified = false;
          currentState = freshState;
          updateOffsetStatus();
          applyCapabilities(freshCaps, freshState);
          const finalRefusal = admissionRefusal(retest);
          if (!autoOcLiveRunAllowed({ preview: false, refusal: finalRefusal,
            gateEnabled: gate.enabled === true, hasTarget: finalTarget !== null })) {
            throw new Error(finalRefusal?.message ?? 'Auto Tuning is no longer admitted on this GPU.');
          }
          runFreshState = freshState;
          // A retest never plans a sweep: one core row plus the existing 60 s
          // validation, with every other stage explicitly out of the run.
          runPlan = retest ? autoOcRetestPlan(plan, retest.coreMhz) : buildPlanFrom(freshCaps, freshState, deviceName);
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
          // Only terminal entries are ever read; a running entry would sit
          // here for the rest of the run.
          unsubscribe = api.onStabilityStatus((entry) => {
            liveness.observe(entry);
            if (entry.state === 'completed' || entry.state === 'aborted') pushed.push(entry);
          });
        } catch (caught) {
          unsubscribe?.();
          unsubscribe = null;
          if (promotes) {
            try { await api.ocModeSet(runStartMode ?? 'stock', runDeviceId, runDeviceKey); } catch { /* best effort */ }
          }
          throw caught;
        }
      }
      const runId = 'auto-oc-' + Date.now().toString(36);
      const startedAt = new Date().toISOString();
      // ONE deep-cloned snapshot at run start. Every later result decision
      // reads it instead of baseline/currentState (both are reassigned by
      // refresh()).
      const preRunState = runFreshState ?? currentState;
      const runSnapshot: RunSnapshot = {
        mode: 'core',
        runId,
        deviceId: device.id,
        deviceKey,
        expectedTarget: cloneSnapshotValue(expectedTarget),
        units: cloneSnapshotValue(units),
        caps: cloneSnapshotValue(caps),
        plan: cloneSnapshotValue(runPlan),
        includeVram,
        baseline: cloneSnapshotValue(baseline),
        startMode: runStartMode ?? previousMode,
        vfCurveDefault: cloneSnapshotValue(preRunState?.vfCurveDefault ?? null),
        preRunVramMhz: typeof preRunState?.vramFreqOffsetGts === 'number'
          ? preRunState.vramFreqOffsetGts
          : null,
      };
      const runner = preview ? previewApi() : liveApi(runId, startedAt, pushed, liveness);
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
        // The runner restores the pre-sweep tuple itself; the host staying out
        // of the revert keeps one owner for recovery.
        onAbort: 'none',
        // The validated tuple stays live and unsaved for the result fly-in.
        deferApply: true,
        // Explicit crash-recovery retest: re-apply the verified tuple and run
        // the SAME 60 s final validation (new run id, same journal/guard).
        retest,
      });
      status = final;
      if (final.resultReady && final.phase === 'completed') offerPendingResult(runSnapshot, final);
      lastMessage = final.message + tdrOverrideSuffix();
      // The modal-visible message stays short; the toast keeps the full
      // restore/activation detail for Copy-diagnostics (CD2/CD6).
      const terminalToast = final.message
        + (final.restoreError ? ' (' + final.restoreError + ')' : '')
        + (final.activationMessage ? ' (' + final.activationMessage + ')' : '');
      if (preview) toast('info', 'Preview finished', 'No GPU writes were made.');
      else if (final.resultReady) toast('info', 'Auto Tuning complete', 'Tested settings are live. Review the result to apply or dismiss.');
      else if (final.applied) {
        // A kept tuple whose journal could not be cleared is not a clean
        // success: the next boot may restore the pre-sweep settings, and the
        // inline alert carries the warning instead.
        if (final.cleanupPending !== true) {
          toast('success', 'Auto Tuning applied', 'Verified settings active and profile saved.');
        }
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
      // A VF retest keeps its validated curve live without a profile; that is
      // a success, not the "nothing kept" restore line below.
      else if (final.validated && final.phase === 'completed' && final.profile === null && final.keptMessage) {
        toast('success', 'VF retest validated', final.keptMessage);
      }
      // The restore verdict wins over the phase: a completed sweep whose
      // restore could not be verified must never claim "restored".
      else if (!final.restored) toast('error', 'Auto Tuning restore failed', terminalToast);
      else if (final.phase === 'completed') toast('info', 'Auto Tuning complete', 'No tuned settings were kept. The pre-sweep settings were restored.');
      else if (final.phase === 'cancelled') toast('info', 'Auto Tuning cancelled', 'The pre-sweep settings were restored.');
      else toast('error', 'Auto Tuning stopped', terminalToast);
    } catch (caught) {
      lastMessage = caught instanceof Error ? caught.message : String(caught);
      toast('error', 'Auto Tuning could not run', lastMessage);
    } finally {
      liveness.close();
      unsubscribe?.();
      running = false;
      releaseOperation(runToken);
      void refresh();
    }
  }

  /** True while a recovery write owns this modal: running, timed out, or
   *  still waiting for its journal to settle. */
  function recoveryOwnsModal(): boolean {
    return recoveryBusy || recoveryUnsettled || recoveryNotice !== null;
  }

  /** Why the Overclock/Undervolt switch is unavailable right now (null = it
   *  may switch). A switch rebuilds the whole tab, so it never runs while a
   *  write, a recovery or a result review owns the modal state. */
  function modeSwitchBlockedReason(): string | null {
    if (pendingResult !== null) return 'Finish the result review first.';
    if (undervoltRun) return 'Wait for the Undervolt run to finish.';
    if (recoveryOwnsModal()) return 'Wait for the recovery to finish.';
    if (running) return 'Wait for the run to finish.';
    if (operation !== null) return 'Wait for the current operation to finish.';
    return null;
  }

  /** The VRAM stage tickbox, shared by both modes. Unchecked skips the VRAM
   *  stage entirely (no writes, no plan rows); the final 60 s validation
   *  still runs on the remaining tuple. */
  function vramControl(): HTMLElement {
    const vramSupported = autoOcStageSupported(caps, 'vram');
    const busy = running || undervoltRun || recoveryOwnsModal() || operation !== null;
    // A disabled control always names WHY, visibly (not hover-only).
    const disabledReason = busy
      ? 'Unavailable while a run or recovery is in progress.'
      : !vramSupported ? 'VRAM control is not exposed on this GPU.' : null;
    const noteId = 'auto-oc-vram-option-note';
    const input = el('input', {
      type: 'checkbox',
      // Themed square checkbox (shared settings base + small-square variant):
      // dark unchecked surface, cyan checked surface with a dark tick.
      class: 'settings-checkbox overlay-stat-checkbox auto-oc-vram-option-input',
      checked: includeVram,
      disabled: disabledReason !== null,
      title: disabledReason ?? 'Include the VRAM clock stage in the plan',
      'aria-describedby': disabledReason ? noteId : undefined,
      'aria-label': 'Include VRAM overclock',
      onChange: (event: Event) => {
        if (disabledReason !== null) return;
        includeVram = (event.target as HTMLInputElement).checked;
        plan = buildPlanFrom(caps, currentState, deviceName);
        progressPlan = plan;
        paint();
      },
    });
    return el('label', { class: 'auto-oc-vram-option' }, [
      input,
      el('span', { text: 'Include VRAM overclock' }),
      ...(disabledReason
        ? [el('span', { class: 'auto-oc-vram-option-note', id: noteId, text: disabledReason })]
        : []),
    ]);
  }

  function modeControl(): HTMLElement {
    const group = el('div', {
      class: 'auto-oc-mode',
      role: 'group',
      'aria-label': 'Auto Tuning scope',
    });
    // The visible names are the two outcomes; the internal modes stay
    // 'core' (offset sweep) and 'vf' (curve undervolt).
    const blocked = modeSwitchBlockedReason();
    for (const [mode, label] of [['core', 'Overclock'], ['vf', 'Undervolt']] as const) {
      group.append(el('button', {
        type: 'button',
        class: 'auto-oc-mode-button',
        text: label,
        'aria-pressed': scanMode === mode ? 'true' : 'false',
        dataset: { mode },
        // A switch mid-flight would rebuild the tab under the owning write.
        disabled: blocked !== null,
        title: blocked ?? undefined,
        onClick: () => {
          if (modeSwitchBlockedReason() !== null || scanMode === mode) return;
          scanMode = mode;
          paint();
        },
      }));
    }
    return group;
  }

  function uvPlanRows(): Array<{ id: string; kind: 'baseline' | 'candidate' | 'vram' | 'validation'; offset: number | null; vramMhz: number | null; voltageDeltaMv: number | null; label: string }> {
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
      // The shared dial only starts a window countdown for the soaking /
      // applying states the Overclock runner uses. The Undervolt runner marks a
      // live window 'running', so map it to 'soaking': the same "Testing
      // <step>" head, "Window in progress · X s left" sub and step counter.
      const mappedState = state === 'running' ? 'soaking' : state === 'skipped' ? 'pending' : state;
      return {
        stage: 'core',
        value: result?.meanClockMhz ?? row.offset ?? row.vramMhz ?? 0,
        state: mappedState as AutoOcRunStep['state'],
        // 'unverified' stays neutral in the progress band: it is neither a
        // passed row nor a failure, and it is never counted as credit.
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
    // The VRAM stage runs the 12 s screen window (its coverage retest row is
    // labelled "…VRAM…" but is a validation-kind row), the final validation
    // keeps its 60 s window, and every curve candidate keeps 24 s.
    const rowLabel = row?.label ?? '';
    const isVramRow = row?.kind === 'vram' || (row?.kind === 'validation' && /VRAM/.test(rowLabel));
    const windowSeconds = isVramRow ? VF_UNDERVOLT_VRAM_WINDOW_SEC
      : row?.kind === 'validation' ? VF_UNDERVOLT_VALIDATION_SEC
        : VF_UNDERVOLT_WINDOW_SEC;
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
      message: [undervoltStatus?.message, undervoltStatus?.wheaWarningText].filter(Boolean).join(' '),
      totalRows: uvPlanRows().length,
      windowSeconds,
    }, { suppressTransitions: true });
  }

  function paintUndervolt(): void {
    const view = ensureProgressView('undervolt');
    body.append(el('div', { class: 'auto-oc-modal-section auto-oc-progress-section' }, [view.root]));
    syncUndervoltProgress();
    body.append(el('p', { class: 'auto-oc-modal-note', text: 'Power limit: stock (not raised in Undervolt).' }));
    if (undervoltStatus?.wheaWarningText) body.append(summarizedParagraph(undervoltStatus.wheaWarningText, { class: 'auto-oc-refusal', role: 'status' }));
    // The cleanup warning is inline whenever the journal stayed set, fatal or
    // not: a completed run whose journal could not be cleared may still be
    // rolled back on the next boot. Only the fatal copy is abort-specific.
    if (undervoltStatus?.cleanupPending) {
      if (undervoltStatus.fatal) {
        const cleanupBody = undervoltStatus.vfDiagnostic?.setterCount === 0
          ? 'No custom curve was written. Recover stock, then retry.'
          : 'Custom curve not applied as requested - see diagnostics for write counts. Recover stock, then retry.';
        const copyBtn = el('button', {
          type: 'button', class: 'btn btn-ghost btn-sm', text: 'Copy diagnostics',
          onClick: () => {
            void (async () => {
              try {
                await api.clipboardCopyText('Undervolt stopped - cleanup pending\n'
                  + (undervoltStatus?.fatal ?? '') + '\n'
                  + JSON.stringify(undervoltStatus?.vfDiagnostic ?? null)
                  + (undervoltStatus ? '\n' + formatVfUndervoltClockDiagnostics(undervoltStatus) : ''));
                copyBtn.textContent = 'Copied';
                copyBtn.disabled = true;
              } catch { /* clipboard unavailable in this host */ }
            })();
          },
        });
        body.append(el('div', { class: 'auto-oc-cleanup-alert', role: 'alert' }, [
          el('p', { class: 'auto-oc-refusal', text: 'Undervolt stopped - cleanup pending. ' + cleanupBody }),
          copyBtn,
        ]));
      } else {
        body.append(el('div', { class: 'auto-oc-cleanup-alert', role: 'alert' }, [
          el('p', { class: 'auto-oc-refusal', text: cleanupPendingLine(undervoltStatus.message) }),
        ]));
      }
    }

    const { table, tbody } = buildStepTable('auto-oc-table auto-oc-uv-table');
    const results = undervoltStatus?.rows ?? uvPlanRows().map((row) => ({
      id: row.id, kind: row.kind, offset: row.offset, vramMhz: row.vramMhz, label: row.label,
      state: 'pending' as const, detail: '', causes: [], measuredVoltageV: null, voltageDeltaMv: row.voltageDeltaMv,
      observedVramMhz: null, vramDeltaMhz: null, tempC: null, vramTempC: null,
    }));
    for (const row of results) {
      const isVram = row.kind === 'vram' || (row.kind === 'validation' && row.label.includes('VRAM '));
      const isUv = row.kind === 'candidate' || (row.kind === 'validation' && !isVram);
      const value = isVram && row.vramMhz !== null ? Math.round(row.vramMhz) + ' MHz'
        : isUv && row.voltageDeltaMv !== null
          ? Math.round(row.voltageDeltaMv) === 0 ? '0 mV (stock)'
            : '−' + Math.abs(Math.round(row.voltageDeltaMv)) + ' mV in curve'
              + (row.measuredVoltageV !== null ? ' (measured)' : ' (derived)')
          : '—';
      const observation = isVram && row.state === 'passed' && row.observedVramMhz !== null
        ? ' · ' + Math.round(row.observedVramMhz) + ' MHz observed'
          + (row.vramDeltaMhz !== null ? ' (' + (row.vramDeltaMhz >= 0 ? '+' : '') + Math.round(row.vramDeltaMhz) + ')' : '')
        : '';
      const stateText: Record<string, string> = {
        passed: 'Passed', failed: 'Failed', unverified: 'Unverified',
        pending: 'Pending', running: 'Running', skipped: 'Skipped',
      };
      const failure = row.state === 'failed' || row.state === 'unverified'
        ? row.kind === 'validation'
          ? formatValidationRowFailure({ ...row, state: row.state === 'failed' ? 'failed' : 'unverified' })
          : formatRowFailure(row.label, row.state, row.causes ?? [], row.detail)
        : null;
      const result = failure?.text ?? (stateText[row.state] ?? row.state) + observation;
      const pass = row.state === 'passed' ? 'pass' : row.state === 'failed' ? 'fail' : 'neutral';
      tbody.append(autoOcTableRow({
        state: row.state, stage: row.label, value, result,
        temp: coreVramTempCell(row.tempC, row.vramTempC),
        pass, glyph: pass === 'pass' ? '✓' : pass === 'fail' ? '✗' : '—',
        detail: row.kind === 'validation' && !isVram && row.vramMhz !== null
          ? (failure?.detail ?? row.detail) + ' · VRAM target ' + Math.round(row.vramMhz) + ' MHz' : failure?.detail ?? row.detail,
        passLabel: row.state,
      }));
    }
    view.detailsBody.replaceChildren(table);

    if (undervoltStatus?.claim) {
      body.append(el('div', { class: 'auto-oc-modal-section auto-oc-result' }, [
        el('p', { class: 'auto-oc-profile', text: undervoltStatus.claim }),
        el('p', { class: 'auto-oc-modal-note', text: UNDERVOLT_FINISHED_CAVEAT }),
        ...(undervoltStatus.winnerNote
          ? [el('p', { class: 'auto-oc-modal-note', text: undervoltStatus.winnerNote })]
          : []),
      ]));
    }
    if (undervoltStatus?.fatal) {
      if (undervoltStatus.cleanupPending) {
        const failedIndex = undervoltStatus.rows.findIndex((row) => row.state === 'failed');
        const failedRow = failedIndex >= 0 ? undervoltStatus.rows[failedIndex] : null;
        const totalSteps = undervoltStatus.rows.length;
        const restoreLine = undervoltStatus.fatal.includes('Stock restore not verified.')
          ? '\nStock restore not verified.' : '';
        const abortText = failedRow
          ? 'Aborted at step ' + (failedIndex + 1) + '/' + totalSteps + ' (' + failedRow.label
            + '): VF cleanup pending - verified stock recovery required.' + restoreLine
          : 'Aborted: ' + undervoltStatus.fatal;
        body.append(summarizedParagraph(abortText, { class: 'auto-oc-refusal', role: 'status' }));
      } else {
        body.append(summarizedParagraph('Aborted: ' + undervoltStatus.fatal, { class: 'auto-oc-refusal', role: 'status' }));
      }
    }

    actions.append(el('button', {
      type: 'button', class: 'btn btn-ghost btn-sm', text: 'Refresh', disabled: undervoltRun, onClick: () => void refresh(),
    }));
    if (undervoltRun) {
      actions.append(el('button', {
        type: 'button', class: 'btn btn-danger btn-sm auto-oc-cancel', text: 'Cancel undervolt',
        onClick: () => { undervoltCancelled = true; paint(); },
      }));
    } else {
      // The CTA and the handler share ONE admission decision: when it fails the
      // button is disabled AND named the reason the handler will refuse with.
      const admission = undervoltAdmission();
      actions.append(el('button', {
        type: 'button', class: 'btn btn-primary btn-sm auto-oc-run auto-oc-uv-run',
        text: preview ? 'Run preview' : 'Run test',
        title: admission.ok
          ? 'Test each lower VF step and validate the best voltage reduction'
          : (admission.reason ?? 'Auto Tuning is not admitted on this GPU.'),
        disabled: !admission.ok,
        dataset: { admitted: admission.ok ? 'true' : 'false' },
        onClick: () => void runUndervolt(),
      }));
      if (!admission.ok && recoveryOwnsModal()) {
        actions.append(el('span', { class: 'auto-oc-modal-note', role: 'status', text: 'Unavailable while recovery is running' }));
      } else if (!admission.ok && vfCleanupPendingNow()) {
        actions.append(el('span', { class: 'auto-oc-modal-note', role: 'status', text: 'Unavailable until VF cleanup is recovered' }));
      }
      actions.append(closeButtonRow());
    }
    focusFirst();
  }

  /** Preview-only counter so each synthesized Undervolt run id is unique. */
  let previewUvRun = 0;

  /**
   * Synthesize a completed Undervolt preview that mirrors the runner's
   * deferred result fields, and return the immutable RunSnapshot it describes.
   * Nothing is written: the fly-in's own preview lock keeps both apply
   * buttons inert. Returns null when the mock has no valid VF capture (the
   * modal then keeps its plain preview message).
   */
  function previewUndervolt(): RunSnapshot | null {
    const vram = typeof currentState?.vramFreqOffsetGts === 'number'
      ? units.vram.toDisplay(currentState.vramFreqOffsetGts) : 2475;
    const capture = buildUndervoltCapture();
    const vramPlan = planVramStage(capture?.vram ?? { supported: false, current: null, range: null });
    const vramSteps = vramPlan.skipReason === null ? vramPlan.steps : [];
    const uvPlan = buildVfUndervoltPlan(undefined, vramSteps);
    // The VRAM clock the plan ends on: the Details validation row and the
    // result summary name the same value the last planned step shows.
    const tunedVram = vramSteps.length > 0 ? vramSteps[vramSteps.length - 1] : vram;
    const rows = uvPlan.map((row) => ({
      id: row.id, kind: row.kind, offset: row.offset,
      vramMhz: row.vramMhz ?? (row.kind === 'validation' ? Math.round(includeVram ? tunedVram : vram) : null), label: row.label,
      state: 'passed' as const,
      detail: row.kind === 'baseline' ? 'Baseline window recorded.'
        : row.kind === 'candidate' ? 'Held the stock clock at ' + AUTO_UV_TARGETS_MV[-(row.offset ?? 0)] + ' mV less (derived).'
          : row.kind === 'vram' ? 'VRAM step held the ' + VF_UNDERVOLT_WINDOW_SEC + ' s window.'
            : 'Validation held the clock.',
      meanClockMhz: 1890, maxClockMhz: 1910, spreadMhz: 20,
      measuredVoltageV: null, observedVramMhz: null, vramDeltaMhz: null,
      voltageDeltaMv: row.kind === 'candidate' ? -AUTO_UV_TARGETS_MV[-(row.offset ?? 0)]
        : row.kind === 'validation' ? -VF_UNDERVOLT_TARGET_MV : null,
      tempC: 61, vramTempC: row.kind === 'vram' || row.kind === 'validation' ? 72 : null,
      samples: 12, artifactChecks: 20, unverified: false, curve: null,
    }));
    // Mirror the runner's deferred-result fields from a synthesized winner:
    // the first (shallowest) rung the walk would try, stepped back to stock.
    const baselineMeanMhz = 1890;
    const anchor = capture ? vfUndervoltAnchor(capture.stock, baselineMeanMhz) : null;
    const candidates = capture && anchor !== null ? vfUndervoltCandidatesFor(capture.stock, anchor) : [];
    const winner = candidates[0] ?? null;
    const winnerCurve = winner ? winner.curve.map((point) => ({ ...point })) : null;
    const stepBackCurve = capture ? capture.stock.map((point) => ({ ...point })) : null;
    const derivedDeltaMv = capture && winnerCurve
      ? vfDerivedVoltageDeltaMv(capture.stock, winnerCurve, baselineMeanMhz) : null;
    const vramTracked = includeVram && (vramSteps.length > 0 || capture?.vram?.current !== null);
    undervoltStatus = {
      phase: 'completed', rows, activeIndex: -1, baselineMeanMhz, noiseMhz: 50, meanNoiseMhz: 50, clockRangeMhz: 0,
      anchorIndex: anchor,
      winner: winnerCurve, winnerMeanMhz: baselineMeanMhz, voltageDeltaMv: derivedDeltaMv, voltageMeasured: false,
      boundReached: true, limitFound: false,
      winnerNote: 'Deepest tested: ' + AUTO_UV_TARGETS_MV.length + ' candidates. The walk bound was reached.',
      profileSaved: false, profileActivated: false, activationStatus: null, activationMessage: null,
      journalCleared: false, restored: false, fatal: null,
      resultReady: winnerCurve !== null,
      // The VRAM row the table shows is the last planned step, so the result
      // summary names that same value instead of the pre-run clock.
      winnerVramMhz: includeVram ? tunedVram : null,
      vramIncluded: includeVram,
      vramTracked,
      vramStepMhz: vramSteps.length >= 2 ? Math.abs(vramSteps[1] - vramSteps[0]) : null,
      vramFloorMhz: vram,
      stepBackCurve,
      winnerTargetMv: winner?.targetMv ?? null,
      claim: tuningFinishedUndervolt(includeVram ? tunedVram : null, derivedDeltaMv),
      message: 'Preview only - simulated, no GPU writes.',
    };
    if (!capture || !winnerCurve || !device) return null;
    previewUvRun += 1;
    return {
      mode: 'vf',
      runId: 'preview-uv-' + previewUvRun,
      deviceId: device.id,
      deviceKey,
      expectedTarget: cloneSnapshotValue(expectedTarget),
      units: cloneSnapshotValue(units),
      caps: cloneSnapshotValue(caps),
      plan: cloneSnapshotValue(plan),
      includeVram,
      baseline: cloneSnapshotValue({ ...capture.baseline, vfCurve: capture.live }),
      startMode: capture.mode === 'advanced' ? 'advanced' : 'stock',
      vfCurveDefault: cloneSnapshotValue(currentState?.vfCurveDefault ?? null),
      preRunVramMhz: typeof capture.baseline.vramFreqOffsetGts === 'number'
        ? capture.baseline.vramFreqOffsetGts
        : (typeof currentState?.vramFreqOffsetGts === 'number' ? currentState.vramFreqOffsetGts : null),
    };
  }

  async function runUndervolt(): Promise<void> {
    // One operation at a time, never while the preflight is still loading, and
    // never while another write or a TDR decision owns the modal.
    if (undervoltRun || recoveryBusy || recoveryUnsettled || !device || tdrGateBusy || loading || operation !== null
      || pendingResult !== null) return;
    tdrOverride = null;
    // THE admission gate, before the capture, the plan, any candidate or any
    // apply - the same predicate the CTA is disabled by. Preview hosts hit the
    // documented dev-only unknown note through the same decision.
    const admitted = undervoltAdmission();
    if (!admitted.ok) {
      lastMessage = admitted.reason ?? 'VF Auto Tuning is not admitted on this GPU.';
      toast('error', 'VF Auto Tuning blocked', lastMessage);
      paint();
      return;
    }
    const admittedTarget = admitted.target;
    // The guard covers the consent, the sweep and its final refresh; nothing
    // can dismiss the dialog (or start another CTA) while it unwinds.
    const uvToken = claimOperation('undervolt');
    if (uvToken === null) return;
    // Same gate, same order: the TDR consent can wait on the user.
    if (!(await requireSafeTdrPolicy())) { releaseOperation(uvToken); return; }
    // RE-RESOLVE the live selected row and RE-RUN the preflight: the cached
    // expectedTarget/refusal captured before the consent is not evidence.
    const refreshed = await refresh(true);
    const rechecked = undervoltAdmission();
    if (!refreshed || !rechecked.ok || !sameApplyTarget(rechecked.target, admittedTarget)) {
      lastMessage = rechecked.reason
        ?? 'GPU changed during TDR confirmation. Nothing was written.';
      toast('error', 'VF Auto Tuning blocked', lastMessage);
      paint();
      releaseOperation(uvToken);
      return;
    }
    if (preview) {
      // Paint first, then offer: paint() ends with focusFirst(), which would
      // otherwise steal focus back from the fly-in the offer just focused.
      const previewSnapshot = previewUndervolt();
      paint();
      if (previewSnapshot && undervoltStatus) offerPendingResult(previewSnapshot, undervoltStatus);
      releaseOperation(uvToken);
      return;
    }
    const capture = buildUndervoltCapture();
    if (!capture) {
      lastMessage = 'The VF capture is not valid for this GPU.';
      paint();
      releaseOperation(uvToken);
      return;
    }
    undervoltRun = true;
    runnerActions.reset();
    undervoltCancelled = false;
    undervoltStatus = null;
    lastMessage = 'Starting the VF Undervolt...';
    paint();
    const runId = 'vf-undervolt-' + Date.now().toString(36);
    const startedAt = new Date().toISOString();
    // ONE deep-cloned snapshot at run start: the fly-in never reads the
    // mutable baseline/currentState after the run.
    const runSnapshot: RunSnapshot = {
      mode: 'vf',
      runId,
      deviceId: device.id,
      deviceKey,
      expectedTarget: cloneSnapshotValue(expectedTarget),
      units: cloneSnapshotValue(units),
      caps: cloneSnapshotValue(caps),
      plan: cloneSnapshotValue(plan),
      includeVram,
      // The pre-run tuple INCLUDING the live curve: the Undervolt runner writes
      // the curve, so dismissal must be able to put it back.
      baseline: cloneSnapshotValue({ ...capture.baseline, vfCurve: capture.live }),
      startMode: capture.mode === 'advanced' ? 'advanced' : 'stock',
      vfCurveDefault: cloneSnapshotValue(currentState?.vfCurveDefault ?? null),
      preRunVramMhz: typeof capture.baseline.vramFreqOffsetGts === 'number'
        ? capture.baseline.vramFreqOffsetGts
        : (typeof currentState?.vramFreqOffsetGts === 'number' ? currentState.vramFreqOffsetGts : null),
    };
    const liveness = createRunnerLiveness(
      (ack) => api.stabilityRunLivenessAck(ack),
      () => {
        undervoltCancelled = true;
        toast('warn', 'Auto Tuning recovery', 'The tuning run may be stale and recovery may be in progress. Wait for recovery to finish before tuning again.');
      },
    );
    const unsubscribeLiveness = api.onStabilityStatus((entry) => liveness.observe(entry));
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
      clearJournal: async () => { await runnerActions.clear(); },
      startSession: async (seconds, options) => {
        liveness.beginStart();
        const run = await api.stabilityRunStart({
          deviceKey, cadenceMs: AUTO_OC_CADENCE_MS, durationSec: seconds,
          onAbort: 'none',
          validation: options?.validation === true,
          ...(options?.loadProfile === undefined ? {} : { loadProfile: options.loadProfile }),
          ...(options?.probeInterval === undefined ? {} : { probeInterval: options.probeInterval }),
        });
        liveness.adopt(run);
        runnerActions.observe(run);
        return run.runId;
      },
      pollSession: async (id) => {
        const [latest, telemetry] = await Promise.all([
          api.stabilityRunStatus(id).catch(() => null),
          device ? api.telemetryLatest(device.id).catch(() => null) : Promise.resolve(null),
        ]);
        if (latest) liveness.observe(latest);
        if (latest) runnerActions.observe(latest);
        // `state: 'unknown'` is the host saying "no such run", not a live sample.
        if (!latest || latest.state === 'unknown') return null;
        const total = Number(latest.whea?.errorCount ?? 0);
        const base = Number(latest.whea?.baselineErrorCount ?? 0);
        const sweep = latest as typeof latest & { loadProfile?: string | null; curveCoverage?: VfCurveCoverage | null; curveSamples?: VfCurveSample[] | null; workloadPlanIntensity?: number | null; workloadProbeBandsPerCheck?: number | null; workloadProbeCycleSubmissions?: number | null; workloadProbeComputeOracle?: string | null; workloadArtifactFailure?: VfArtifactFailure | null; metrics?: typeof latest.metrics & { gpuVoltageV?: number | null; throttle?: Record<string, unknown> | number | null } };
        return {
          ...toWindowStatus(latest),
          ...autoOcHostTaxonomyFields(latest),
          loadProfile: sweep.loadProfile ?? null,
          curveCoverage: sweep.curveCoverage ?? null,
          curveSamples: sweep.curveSamples ?? null,
          workloadPlanIntensity: sweep.workloadPlanIntensity ?? null,
          throttle: sweep.metrics?.throttle ?? null,
          state: latest.state,
          outcome: latest.outcome,
          abortReason: latest.abortReason,
          sampleCount: latest.sampleCount,
          artifactChecks: latest.artifactChecks,
          tdrCount: latest.tdrCount,
          artifactErrorCount: latest.artifactErrorCount,
          vramAllocationComplete: latest.vramAllocationComplete ?? null,
          wheaErrorCount: Math.max(0, total - base),
          wheaRecords: normalizeWheaRecords(latest.wheaRecords),
          wheaAvailable: latest.whea?.available ?? null,
          wheaChecked: latest.whea?.checked ?? null,
          wheaStage: latest.whea?.stage ?? null,
          wheaReasonCode: latest.whea?.reasonCode ?? null,
          wheaError: latest.whea?.error ?? null,
          wheaCoverage: latest.whea?.coverage ?? null,
          wheaWarning: latest.wheaWarning ?? null,
          sysmanAvailable: latest.sysman?.available !== false && !latest.sysman?.error,
          sysmanError: latest.sysman?.error ?? null,
          driverFaultCount: latest.driverFaultCount ?? 0,
          thresholdBreaches: latest.thresholdBreaches,
          // The host's own end timestamp: the authority on how long the
          // session actually ran (the runner's early-end test prefers it).
          endedAt: latest.endedAt ?? null,
          tempC: latest.metrics?.currentTempC ?? null,
          vramTempC: latest.metrics?.vramTempC ?? null,
          vramClockMhz: latest.metrics?.vramClockMhz ?? null,
          gpuClockMhz: latest.metrics?.gpuClockMhz ?? null,
          gpuVoltageV: sweep.metrics?.gpuVoltageV ?? telemetry?.gpuVoltageV ?? null,
          powerW: latest.metrics?.powerW ?? telemetry?.powerW ?? null,
          // The native workload's accounting, for the row's own diagnosis and
          // for the load-coverage gate. Absent on a host that never publishes
          // them, which the runner then reports as "unverified".
          workloadError: latest.workloadError ?? null,
          workloadErrors: latest.workloadErrors ?? null,
          workloadThreadFinished: latest.workloadThreadFinished ?? null,
          workloadSubmits: latest.workloadSubmits ?? null,
          workloadUniqueBytes: latest.workloadUniqueBytes ?? null,
          workloadUniqueBytesPerSec: latest.workloadUniqueBytesPerSec ?? null,
          workloadProbeBandsPerCheck: sweep.workloadProbeBandsPerCheck ?? null,
          workloadProbeCycleSubmissions: sweep.workloadProbeCycleSubmissions ?? null,
          workloadProbeComputeOracle: sweep.workloadProbeComputeOracle ?? null,
          workloadArtifactFailure: sweep.workloadArtifactFailure ?? null,
          renderFaults: latest.renderFaults ?? null,
          abortDetails: latest.abortDetails ?? null,
        };
      },
      cancelSession: async (id) => { await runnerActions.cancel(id); },
      applyCurve: async (curve, previous) => {
        const response = await applyPatch({
          vfCurve: curve, vfCurveBaseline: previous, vfCurveSearchAdmission: true,
        });
        const applied = vfResultResponse(response);
        // Record into the ONE shared per-device latch store (the runner
        // records again from the same envelope; the store keeps the first
        // failure, so the double record is idempotent).
        recordVfCleanupFromEnvelope({
          ok: applied.ok === true,
          errorCode: applied.code ?? undefined,
          vfDiagnostic: applied.vfDiagnostic ?? null,
          deviceKey: applied.deviceKey ?? (deviceKey.length > 0 ? deviceKey : null),
          cleanupPending: applied.cleanupPending ?? undefined,
        }, applied.deviceKey ?? (deviceKey.length > 0 ? deviceKey : null));
        // Carry the native verdict through: the runner must be able to tell a
        // legal downward/normalized re-solve from an upward refusal and a
        // silent no-op ("ignored edit") from a genuine error.
        return {
          ok: applied.ok === true,
          readBackCurve: applied.readBackCurve ?? null,
          code: applied.code ?? null,
          message: applied.message ?? null,
          readBackEqual: applied.readBackEqual ?? null,
          activationVerdict: applied.activationVerdict ?? null,
          topDeltaMhz: applied.topDeltaMhz ?? null,
          maxFrequencyDeltaMhz: applied.maxFrequencyDeltaMhz ?? null,
          driverAdjusted: applied.driverAdjusted === true,
          silentNoop: applied.silentNoop === true,
          vfDiagnostic: applied.vfDiagnostic ?? null,
          cleanupPending: applied.cleanupPending ?? null,
          deviceKey: applied.deviceKey ?? (deviceKey.length > 0 ? deviceKey : null),
        };
      },
      readCurve: async () => {
        // An unreadable LIVE curve is null, never a synthetic STOCK copy: the
        // runner must be able to report "unavailable" and keep its journal
        // instead of "restored" on evidence the driver never gave.
        if (!device) return null;
        const live = await api.getCurrentSettings(device.id).catch(() => null);
        return Array.isArray(live?.vfCurve)
          ? live.vfCurve.map((p) => ({ voltageV: p.voltageV, freqMhz: p.freqMhz }))
          : null;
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
        // The setter is NOT swallowed: a refused reset is a failed restore the
        // runner must report (and keep the journal for), not a quiet success.
        const response = await applyPatch(vfRestoreResetSettings(stock));
        const control = response?.result?.perControl?.vfCurve;
        recordVfCleanupFromEnvelope({
          ok: control?.ok === true,
          errorCode: control?.errorCode ?? undefined,
          vfDiagnostic: control?.vfDiagnostic ?? null,
          deviceKey: control?.deviceKey ?? (deviceKey.length > 0 ? deviceKey : null),
          cleanupPending: control?.cleanupPending ?? undefined,
        }, control?.deviceKey ?? (deviceKey.length > 0 ? deviceKey : null));
        // An explicit cleanupPending:true is NEVER an accepted restore,
        // even when ok:true (native second verification can fail with the
        // latch retained). Rejecting here keeps the runner unverified and
        // the journal intact instead of clearing on a matching read-back.
        if (isVfCleanupLatched(control?.deviceKey ?? (deviceKey.length > 0 ? deviceKey : null))) {
          throw new Error('the driver did not accept the STOCK VF reset: VF cleanup pending - verified stock recovery required'
            + (control.message ? ': ' + control.message : '.'));
        }
        if (response?.result?.ok !== true || control?.ok !== true) {
          throw new Error('the driver did not accept the STOCK VF reset'
            + (control?.message ? ': ' + control.message : '.'));
        }
      },
      tdrRecovery: () => tdrRecoveryProbe(),
      restoreBaseline: applyBaselineRestore,
      verifyBaseline: (captured) => verifyBaselineMatches(captured, currentBinding(), true),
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
          'Auto UV',
          'auto-uv-vfcurve-' + safeProfileKey(),
          (candidate) => candidate.name === 'Auto UV VFCurve'
            || candidate.id.includes('-vf-') || candidate.name.startsWith('Auto Tuning (VF '),
        );
        const envelope = await api.profilesSave({
          id,
          name: 'Auto UV',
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
        // The validated tuple stays live and unsaved for the result fly-in.
        deferApply: true,
      });
      undervoltStatus = final;
      if (final.resultReady && final.phase === 'completed') offerPendingResult(runSnapshot, final);
      lastMessage = (final.claim || final.message) + tdrOverrideSuffix();
      // Cleanup-pending stops render an INLINE alert inside the modal
      // (paintUndervolt) — a toast here would cover the modal footer
      // actions and the abort message. Other fatals keep the toast.
      if (final.fatal && final.cleanupPending) {
        // Inline only — deliberately no toast (and never the success branch).
      } else if (final.fatal) toast('error', 'VF Undervolt aborted', final.fatal, undefined, formatVfUndervoltClockDiagnostics(final));
      else if (final.phase === 'cancelled') toast('info', 'VF Undervolt cancelled', 'The pre-sweep tuple was restored.');
      else if (final.resultReady) toast('info', 'VF Undervolt complete', 'Tested settings are live. Review the result to apply or dismiss.');
      // A kept tuple whose journal could not be cleared is not a clean
      // success; the inline alert carries the warning instead.
      else if (final.cleanupPending !== true) toast('success', 'VF Undervolt complete', final.claim);
    } catch (caught) {
      lastMessage = caught instanceof Error ? caught.message : String(caught);
      toast('error', 'VF Undervolt could not run', lastMessage);
    } finally {
      liveness.close();
      unsubscribeLiveness();
      undervoltRun = false;
      releaseOperation(uvToken);
      void refresh();
    }
  }

  interface PreflightCheck {
    label: string;
    state: AutoOcPreflightState;
    /** Optional stage / preview exemption: a non-ready state never blocks. */
    optional?: boolean;
  }

  /** Admission blockers that are not one of the checklist rows. */
  function nonRowBlockers(): string[] {
    const blockers: string[] = [];
    if (facts?.autoTuningModel === null) blockers.push('Unsupported model: ' + AUTO_TUNING_UNSUPPORTED_NOTE);
    if (!preview && expectedTarget === null) blockers.push('No native apply target is resolved for this GPU.');
    if (recoveryOwnsModal()) blockers.push('Recovery is running or unverified on this GPU.');
    if (vfCleanupPendingNow()) blockers.push('VF cleanup latch: recover verified stock first.');
    // An interrupted restore is the conditional Pre-sweep restore verified row.
    return blockers;
  }

  function paintVf(): void {
    const shared = sharedPreflight;
    if (!shared || !facts) {
      body.append(el('p', { class: 'auto-oc-modal-note', text: 'No GPU is selected.' }));
      return;
    }
    const cleanupPending = vfCleanupPendingNow();
    const checks: PreflightCheck[] = [...shared.rows];
    // The core preflight is the other half of the admission decision: when it
    // refuses (custom curve, unavailable frequency control, ...) the VF list
    // must name it instead of showing an all-green checklist.
    if (refusal) checks.push({ label: 'Core tuning: ' + refusal.message, state: 'not-ready' });
    if (interruptedBlocked()) checks.push({ label: 'Pre-sweep restore verified', state: 'not-ready' });
    if (cleanupPending) checks.push({ label: 'VF cleanup latch - Blocked: recover verified stock first', state: 'not-ready' });
    const blockingCount = checks.filter(autoOcRowBlocks).length;
    body.append(preflightSection(checks, vfRefusal, 'VF preflight checks', 'Not needed for preview', cleanupPending
      ? 'Preflight blocked - ' + blockingCount + ' check' + (blockingCount === 1 ? ' needs attention' : 's need attention')
      : undefined, recheckButton(), nonRowBlockers()));
    if (cleanupPending) {
      body.append(el('p', { class: 'auto-oc-modal-note', role: 'status', text: 'Open Tuning → VF curve → "Stage stock recovery", apply stock, then return.' }));
    }
    body.append(vramControl());
    const recovery = recoverySection('vf');
    if (recovery) body.append(recovery);
    paintUndervolt();
  }

  /** One summary line + a collapsed disclosure for the full check list. */
  function preflightSection(
    checks: PreflightCheck[],
    refusal: AutoOcRefusal | null,
    ariaLabel = 'Preflight checks',
    optionalTitle = 'Optional stage not exposed - skipped',
    blockingSummary?: string,
    action?: HTMLElement | null,
    blockers: string[] = [],
  ): HTMLElement {
    const blocking = checks.filter(autoOcRowBlocks);
    const optional = checks.filter((check) => check.state === 'skipped');
    const passed = checks.filter((check) => check.state === 'ready').length;
    const named = blocking.slice(0, 3).map((check) => check.label).join(', ')
      + (blocking.length > 3 ? ' +' + (blocking.length - 3) + ' more' : '');
    // The summary is derived from the EFFECTIVE admission: a non-row blocker
    // or a refusal never lets it claim that all checks passed.
    const blocked = blocking.length > 0 || blockers.length > 0 || refusal !== null;
    const summary = blocked
      ? (blockingSummary ?? 'Preflight ⚠ ' + (blocking.length > 0
        ? blocking.length + ' blocking check' + (blocking.length === 1 ? '' : 's') + ' · ' + named
        : 'Blocked' + (blockers[0] ? ' · ' + blockers[0] : refusal ? ' · ' + refusal.message : '')))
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
        dataset: { state: blocked ? 'blocking' : 'ok' },
        text: summary,
      }),
      chevron,
    ]);
    const checklist = el('ul', { class: 'auto-oc-checks', id: listId, hidden: true, 'aria-label': ariaLabel });
    for (const check of checks) {
      // Unknown (a value that could not be read) is its own state: never a
      // green check, never silently folded into "Not ready".
      const dataOk = check.state === 'ready' ? 'true'
        : check.state === 'skipped' ? 'optional'
          : check.state === 'unknown' ? 'unknown' : 'false';
      // The mark glyph is decorative; the row's state is carried as text so a
      // screen reader hears "Ready/Not ready/Skipped/Unknown" before the label,
      // and the ambiguous dash becomes the word "Skipped".
      const stateLabel = check.state === 'ready' ? 'Ready'
        : check.state === 'skipped' ? 'Skipped'
          : check.state === 'unknown' ? 'Unknown' : 'Not ready';
      checklist.append(el('li', {
        class: 'auto-oc-check',
        dataset: { ok: dataOk },
        title: check.state === 'unknown' ? 'Unknown - refresh the GPU'
          : check.state === 'ready' ? 'Ready'
            : check.state === 'skipped' ? optionalTitle : 'Not ready',
      }, [
        el('span', {
          class: 'auto-oc-check-mark', 'aria-hidden': 'true',
          text: check.state === 'ready' ? '✓' : check.state === 'skipped' ? 'Skipped' : check.state === 'unknown' ? '?' : '✗',
        }),
        el('span', { class: 'sr-only', text: stateLabel + ': ' }),
        el('span', { text: check.label }),
      ]));
    }
    const section = el('div', { class: 'auto-oc-modal-section auto-oc-preflight' }, [toggle, checklist]);
    if (blockers.length > 0) {
      section.append(el('ul', { class: 'auto-oc-checks auto-oc-blockers', 'aria-label': 'Admission blockers' },
        blockers.map((text) => el('li', { class: 'auto-oc-check', dataset: { ok: 'false' } }, [
          el('span', { class: 'auto-oc-check-mark', 'aria-hidden': 'true', text: '✗' }),
          el('span', { class: 'sr-only', text: 'Blocked: ' }),
          el('span', { text }),
        ]))));
    }
    // The Re-check action exists only while the offset control is
    // unavailable; its announced result is one persistent status line.
    if (action) section.append(action);
    if (capsRecheckAnnouncement) {
      section.append(el('p', {
        class: 'auto-oc-recheck-status', role: 'status', text: capsRecheckAnnouncement,
      }));
    }
    // The refusal sentence is shown only when the summary cannot name the
    // reason (identity/gate refusals are not checklist rows).
    if (blocking.length === 0 && refusal) {
      section.append(summarizedParagraph(refusal.message, { class: 'auto-oc-refusal', role: 'status' }));
    }
    return section;
  }

  /** Capture the ONE physical target a merged recovery action writes to. */
  function captureRecoveryTarget(): RecoveryTarget | null {
    if (!device) return null;
    return { deviceId: device.id, deviceKey, expectedTarget };
  }

  /** The facts ONE card compares with stock. Undervolt adds the VF reference. */
  function recoveryStockFacts(curve: boolean): TuningStockFacts {
    const tables = curve ? curveTableFactsNow() : null;
    return {
      coreOffsetMhz: currentState?.gpuFreqOffsetMhz,
      voltOffsetV: currentState?.gpuVoltOffsetV,
      powerLimitW: currentState?.powerLimitW,
      powerLimitDefault: caps?.ranges?.powerLimitW?.default,
      vramFreqOffsetGts: currentState?.vramFreqOffsetGts,
      vramFreqOffsetDefault: caps?.ranges?.vramFreqOffsetGts?.default,
      // Both sides of the curve must be readable before the reference counts.
      curveReferenceOk: tables && tables.stockOk && tables.liveOk ? tables.referenceOk : null,
    };
  }

  /**
   * The single recovery card for a tab: Deactivate (active+stock), Reset
   * (non-stock+no active), or the merged Deactivate & Revert. Returns null
   * when the card is already stock with nothing active, so neither tab grows
   * an always-on footer button.
   */
  function recoverySection(mode: 'core' | 'vf'): HTMLElement | null {
    const stock = tuningIsStock(recoveryStockFacts(mode === 'vf'), { curve: mode === 'vf' });
    const action = autoTuningRecoveryAction({ active: activeProfileId !== null, stock });
    if (action.kind === 'none') return null;
    const kind = action.kind;
    const busy = (recoveryBusy && recoveryBusyKind === kind) || recoveryNotice !== null;
    const busyLabel = recoveryBusy && recoveryBusyKind === kind ? RECOVERY_BUSY_LABEL[kind] : null;
    // The native transaction needs the bridge method and a physical target;
    // Deactivate keeps its existing profile-only path.
    const transactionReady = kind === 'deactivate'
      || (recoverySupported() && expectedTarget !== null);
    // Preview is visible but inert: a recovery card writes settings.
    const disabled = running || undervoltRun || recoveryBusy || loading || preview || !transactionReady;
    const previewTitle = 'Preview only - no GPU writes';
    const help = kind === 'deactivate'
      ? action.help
      : !recoverySupported()
        ? RECOVERY_UNAVAILABLE_MESSAGE
        : !expectedTarget
          ? RECOVERY_IDENTITY_MESSAGE
          : RECOVERY_TRANSACTION_HELP;

    const card = el('div', {
      class: 'auto-oc-recovery',
      dataset: { kind },
      'aria-busy': busy ? 'true' : 'false',
      title: preview ? previewTitle : help,
    });
    card.append(el('p', { class: 'auto-oc-recovery-help', text: recoveryNotice ?? help }));

    const row = el('div', { class: 'auto-oc-recovery-actions' });
    if (recoveryPending === kind && action.confirm) {
      row.append(
        el('p', { class: 'auto-oc-recovery-confirm', role: 'status', text: action.confirm }),
        el('button', {
          type: 'button', class: 'btn btn-ghost btn-sm', text: 'Cancel', disabled,
          onClick: () => { recoveryPending = null; paint(); },
        }),
        el('button', {
          type: 'button',
          class: 'btn btn-danger btn-sm auto-oc-recovery-confirm-button',
          text: busyLabel ?? RECOVERY_CONFIRM_LABEL[kind],
          disabled,
          onClick: () => void runRecovery(kind),
        }),
      );
    } else {
      row.append(el('button', {
        type: 'button',
        // A reset/merged recovery writes GPU settings: danger, not ghost.
        // Deactivate only restores the stock profile and stays a normal
        // control; navigation and Cancel remain ghost.
        class: `btn btn-sm auto-oc-recovery-button${kind === 'deactivate' ? '' : ' btn-danger'}`,
        text: busyLabel ?? action.label,
        title: preview ? previewTitle : help,
        disabled,
        onClick: () => {
          // Deactivate is safe and immediate; Reset/merged ask inline first.
          if (action.confirm) { recoveryPending = kind; paint(); }
          else void runRecovery(kind);
        },
      }));
    }
    card.append(row);
    return card;
  }

  /** Deactivate keeps its profile-only path; Reset and merged run the native
   *  recovery transaction (stock proof + profile reconciliation + exact
   *  journal clear under one host admission). */
  async function runRecovery(kind: Exclude<RecoveryKind, 'none'>): Promise<void> {
    if (recoveryBusy || running || undervoltRun || loading || preview) return;
    if (kind !== 'deactivate' && !recoverySupported()) return;
    // A pending TDR check owns the next decision: a recovery write must not
    // race the gate the user is about to answer.
    if (tdrDecisionPending()) return;
    const recoveryToken = claimOperation('recovery');
    if (recoveryToken === null) return;
    // ONE immutable target for the whole merged action: the deactivate, the
    // reset and the read-back proof all name the GPU this action started on.
    const target = captureRecoveryTarget();
    if (!target) {
      releaseOperation(recoveryToken);
      toast('error', 'Recovery needs a GPU', RECOVERY_IDENTITY_MESSAGE);
      return;
    }
    recoveryPending = null;
    recoveryBusy = true;
    recoveryBusyKind = kind;
    paint();
    try {
      if (kind === 'deactivate') await startDeactivation(target);
      else await runRecoveryTransaction(kind, target);
    } finally {
      recoveryBusy = false;
      recoveryBusyKind = null;
      // An unsettled timeout keeps its notice and its run block until the
      // journal is confirmed settled or the user re-checks; never auto-retry.
      if (!recoveryUnsettled) recoveryNotice = null;
      // ONE refresh for the whole action (the modal's state source), then the
      // guard is released so the next operation may start.
      await refresh();
      releaseOperation(recoveryToken);
    }
  }

  /** Reset / merged through the native host transaction. The request carries
   *  the renderer's read as a HINT only; the host re-derives every decision. */
  async function runRecoveryTransaction(
    kind: 'reset' | 'both',
    target: RecoveryTarget,
  ): Promise<void> {
    const request = recoveryTransactionRequest({
      kind,
      expectedTarget: target.expectedTarget,
      activeProfileId,
    });
    if (!request) {
      toast('error', 'Recovery needs a GPU', RECOVERY_IDENTITY_MESSAGE);
      return;
    }
    let reply: RecoveryTransactionReply | null = null;
    try {
      reply = await api.recoveryTransaction(target.deviceId, request);
    } catch (caught) {
      toast('error', 'Recovery failed', caught instanceof Error ? caught.message : String(caught));
      return;
    }
    // The host is the only authority; republish its fresh read so every page
    // (and this modal's next refresh) sees the post-recovery state.
    await publishRecoveryRead(target.deviceId);
    const outcome = recoveryReplyOutcome(reply);
    const ui = recoveryReplyUiState(outcome);
    if (ui.busy) {
      // Never retry: the worker still owns the flight, the gates and the write
      // fence. Stay busy while the journal is re-read with bounded backoff.
      recoveryNotice = ui.notice;
      recoveryUnsettled = true;
      toast(outcome.tone, outcome.title, outcome.message);
      paint();
      const settled = await waitForRecoveryToSettle();
      // The bounded window is all the renderer can prove. Release the trap
      // either way: a settled journal is clean, and an unsettled one stays
      // visible through the interrupted notice on the refresh below - never
      // as a permanent busy lock with no user action left.
      recoveryUnsettled = false;
      recoveryNotice = null;
      if (!settled) {
        toast('warn', 'Recovery is still running', 'The recovery worker did not settle in time. Re-check the GPU before further tuning.');
      }
      return;
    }
    toast(outcome.tone, outcome.title, outcome.message);
  }

  /** Republish the host's post-recovery read into the shared store. */
  async function publishRecoveryRead(deviceId: number): Promise<void> {
    try {
      const [freshState, freshCaps, modeResult] = await Promise.all([
        api.getCurrentSettings(deviceId),
        api.getCapabilities(deviceId),
        api.ocModeGet(deviceId),
      ]);
      ctx.store.set({
        state: freshState,
        caps: freshCaps,
        ocMode: modeResult?.ocMode === 'advanced' ? 'advanced' : 'stock',
      });
    } catch { /* the refresh below re-reads the modal's own source */ }
  }

  /** Bounded backoff after a timeout: read the journal until the record is
   *  settled. The host worker may still be finishing; never re-issue.
   *  Returns whether a settled (cleared) journal was observed. */
  async function waitForRecoveryToSettle(): Promise<boolean> {
    for (const delay of RECOVERY_SETTLE_DELAYS_MS) {
      await new Promise((resolve) => setTimeout(resolve, delay));
      if (closed) return true;
      const journal = await api.autoOcJournalGet().catch(() => undefined);
      if (journal === null) return true;
    }
    return false;
  }

  /** A user action's one re-read: only a confirmed settled journal releases
   *  the timeout block. */
  async function settleRecoveryNotice(): Promise<void> {
    if (!recoveryUnsettled) return;
    const journal = await api.autoOcJournalGet().catch(() => undefined);
    if (journal !== null) return;
    recoveryUnsettled = false;
    recoveryNotice = null;
    paint();
  }

  /** The persistent notice for a run a renderer rebuild interrupted. A
   *  failed restore is an assertive alert naming the host error, the
   *  Re-check action and the host-backed Reset (disabled only when the host
   *  cannot run it or is busy); a verified restore is
   *  a quiet stopped status. Either
   *  way the modal opens STOPPED - nothing here starts a runner. */
  function interruptedAlertSection(): HTMLElement | null {
    if (!interrupted) return null;
    const modeLabel = interrupted.mode === 'vf' ? 'Undervolt' : 'Overclock';
    const recheck = recheckButton();
    if (interrupted.outcome === 'restored') {
      // A fresh run is a real path only when the preflight actually admits it.
      const freshPath = !interruptedBlocked() && autoOcLiveRunAllowed({
        preview, refusal: admissionRefusal(), gateEnabled: gate?.enabled === true, hasTarget: expectedTarget !== null,
      });
      const rows: HTMLElement[] = [
        el('p', { text: 'Auto Tuning stopped - settings restored. No run in progress.' }),
      ];
      rows.push(el('p', {
        class: 'auto-oc-modal-note auto-oc-retest-absent',
        text: 'Retesting recovered settings is not supported yet.',
      }));
      // Only promise a way forward that actually exists.
      if (freshPath) {
        rows.push(el('p', { class: 'auto-oc-modal-note auto-oc-rerun-note', text: 'Re-run to continue.' }));
      }
      if (recheck) rows.push(recheck);
      return el('div', {
        class: 'auto-oc-interrupted-alert',
        dataset: { outcome: 'restored' },
        role: 'status',
      }, rows);
    }
    const detail = 'The interrupted ' + modeLabel + ' run (' + interrupted.runId + ')'
      + ' could not be verified as restored'
      + (interrupted.error ? ': ' + interrupted.error : '.')
      + ' Auto Tuning remains blocked. Recovery safety is unverified.'
      + ' No re-test is offered until the restore is verified.'
      + ' Re-check the GPU, or use Reset to restore driver defaults.';
    return el('div', {
      class: 'auto-oc-interrupted-alert',
      dataset: { outcome: 'failed' },
      role: 'alert',
    }, [
      el('p', { class: 'auto-oc-interrupted-alert-title', text: 'Settings were not restored' }),
      summarizedParagraph(detail, {
        visible: 'Interrupted run was not verified as restored. No re-test is offered.',
      }),
      ...(recheck ? [recheck] : []),
      el('button', {
        type: 'button',
        class: 'btn btn-danger btn-sm auto-oc-interrupted-reset',
        text: 'Reset to driver defaults',
        // Disabled only while unavailable or busy - never permanently.
        disabled: !recoverySupported() || recoveryBusy || running || undervoltRun || loading || preview,
        'aria-busy': recoveryBusy ? 'true' : 'false',
        title: recoverySupported() ? RECOVERY_TRANSACTION_HELP : RECOVERY_UNAVAILABLE_MESSAGE,
        onClick: () => void runRecovery('reset'),
      }),
    ]);
  }

  function paint(): void {
    // One title (Auto Tuning), one mode badge: the badge names what the run
    // does (Overclock / Undervolt) and the run CTA says what it starts. The
    // mode stays in `data-mode` for styling; gate/run state lives in the
    // preflight, the gate reason, the disabled Run button and the progress chip.
    const badgeMode = scanMode === 'core' ? 'Overclock' : 'Undervolt';
    const badgeData = scanMode === 'core' ? 'core' : 'vf-undervolt';
    clear(header);
    header.append(
      el('div', { class: 'auto-oc-modal-heading' }, [
        el('h2', { class: 'auto-oc-modal-title', id: titleId, text: 'Auto Tuning' }),
        el('p', { class: 'auto-oc-modal-note', text: 'Leave this screen until done. Do not Tab-out.' }),
      ]),
      el('div', { class: 'auto-oc-modal-header-actions' }, [
        el('span', { class: 'auto-oc-badge', dataset: { mode: badgeData }, text: badgeMode }),
      ]),
    );

    clear(body);
    clear(actions);

    if (loading) {
      body.append(el('p', { class: 'auto-oc-modal-note', text: 'Reading the Auto Tuning preflight...' }));
      actions.append(closeButtonRow());
      focusFirst();
      return;
    }
    if (error) {
      body.append(
        summarizedParagraph(error, { class: 'text-error', visible: 'Could not read Auto Tuning preflight.' }),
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

    if (tdrState.gate) {
      // The blocked panel owns the modal until the user decides: no plan rows,
      // no Run control, nothing that could look like a start.
      paintTdrGate(tdrState.gate);
      focusFirst();
      return;
    }

    body.append(modeControl());
    const interruptedAlert = interruptedAlertSection();
    if (interruptedAlert) body.append(interruptedAlert);
    if (tdrGateNote) body.append(el('p', { class: 'auto-oc-modal-note', text: tdrGateNote }));
    if (scanMode === 'vf') {
      paintVf();
      focusFirst();
      return;
    }

    // 1. Preflight: the fourteen shared Undervolt predicates first, then the
    // Overclock-only rows. PL and voltage are OPTIONAL stages (an unsupported
    // one is skipped), the rest are gates.
    const checks: PreflightCheck[] = [
      ...(sharedPreflight?.rows ?? []),
      ...evaluateAutoOcStageRows({
        capsReadable: caps !== null && !capsUnverified,
        offsetSupported: facts.offsetSupported,
        offsetRange: facts.offsetRange,
        powerLimitSupported: facts.powerLimitSupported === true,
        voltageSupported: facts.voltageSupported === true,
        liveOffsetMhz: facts.liveOffsetMhz,
        interruptedBlocked: interruptedBlocked(),
      }),
    ];
    body.append(preflightSection(
      checks, admissionRefusal(), 'Preflight checks', 'Optional stage not exposed - skipped',
      undefined, recheckButton(), nonRowBlockers(),
    ));
    body.append(vramControl());
    if (!preview && gate) body.append(summarizedParagraph(gate.reason, { class: 'auto-oc-gate' }));
    const recovery = recoverySection('core');
    if (recovery) body.append(recovery);

    // 3. Progress: the dial is cached and updated in place; the audit table
    // lives behind the Details disclosure and keeps updating during the run.
    const progress = ensureProgressView();
    body.append(el('div', { class: 'auto-oc-modal-section auto-oc-progress-section' }, [progress.root]));
    renderStepRows(status?.steps ?? []);
    syncProgress(status, { suppressTransitions: true });
    if (status?.wheaWarningText) body.append(summarizedParagraph(status.wheaWarningText, { class: 'auto-oc-refusal', role: 'status' }));

    // 4. Result: one exact Tuning Finished line + one ceiling line.
    if (status?.applied) {
      const profile = status.profile ?? lastProfile;
      body.append(el('div', { class: 'auto-oc-modal-section auto-oc-result' }, [
        el('p', { class: 'auto-oc-profile', text: tuningFinishedCore(
          profile?.gpuFreqOffsetMhz ?? 0,
          profile?.vramFreqOffsetGts ?? null,
          profile?.gpuVoltOffsetV !== undefined ? Math.round(profile.gpuVoltOffsetV * 1000) : null,
        ) }),
        el('p', { class: 'auto-oc-modal-note', text: TUNING_FINISHED_CAVEAT }),
        ...(status.vramExcluded
          ? [el('p', { class: 'auto-oc-modal-note', text: 'VRAM overclock excluded - VRAM left unchanged.' })]
          : []),
      ]));
    } else if (status) {
      body.append(el('p', { class: 'auto-oc-modal-note', text: resultLine(status, preview) }));
    }
    // A pending journal cleanup is an ALERT in the modal, never only a
    // progress sub-line: the kept tuple may not survive the next boot.
    if (status?.cleanupPending === true) {
      body.append(el('div', { class: 'auto-oc-cleanup-alert', role: 'alert' }, [
        el('p', { class: 'auto-oc-refusal', text: cleanupPendingLine(status.message) }),
      ]));
    }

    // 5. Actions.
    actions.append(el('button', {
      type: 'button',
      class: 'btn btn-ghost btn-sm', text: 'Refresh', disabled: running, onClick: () => void refresh(),
    }));
    if (running) {
      actions.append(el('button', {
        type: 'button', class: 'btn btn-danger btn-sm auto-oc-cancel',
        text: cancelled ? 'Cancelling...' : 'Cancel and restore',
        onClick: () => { cancelled = true; lastMessage = 'Cancelling after the current step...'; paint(); },
      }));
    } else {
      // A blocking preflight disables the button in every mode. The mock's
      // write-free preview used to bypass it, which let the UI say "Blocked"
      // and still offer a run.
      const enabled = autoOcLiveRunAllowed({
        preview, refusal: admissionRefusal(), gateEnabled: gate?.enabled === true, hasTarget: expectedTarget !== null,
      }) && !interruptedBlocked();
      actions.append(el('button', {
        type: 'button',
        class: 'btn btn-primary btn-sm auto-oc-run',
        // With nothing verified to retest, the honest next step is a new run.
        text: interrupted !== null && interrupted.outcome === 'restored'
          ? 'Start a new run'
          : preview ? 'Run preview' : 'Run test',
        title: interruptedBlocked()
          ? BLOCKED_UNTIL_VERIFIED
          : preview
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
    if (simulation) return 'Preview only - simulated, no GPU writes.';
    if (!run) return '';
    // A deferred run kept the tuned tuple live on purpose: it never restored,
    // so the "restore NOT verified" phrasing below would be a false alarm.
    if (run.resultReady) return 'Tuned settings are live · profile not saved · review the result to apply or dismiss';
    // A VF retest validated the live curve without offering a profile: its
    // own kept message is the result, never "restore NOT verified".
    if (run.phase === 'completed' && run.profile === null && run.keptMessage) return run.keptMessage;
    if (run.applied) {
      return 'Profile saved · verified settings active · OC mode advanced'
        + (run.finalValidatedMhz !== null ? ' · core +' + run.finalValidatedMhz + ' MHz' : '')
        + (run.vramExcluded
          ? ' · VRAM untouched (not tuned)'
          : typeof run.vramEffectiveMhz === 'number'
          ? ' · VRAM ' + run.vramEffectiveMhz + ' MHz'
            + (run.vramValidated
              ? ' confirmed'
              : run.stages.find((stage) => stage.stage === 'vram')?.state === 'held'
                ? ' (stock - no step confirmed)'
                : '')
          : '');
    }
    const parts = [
      run.profileSaved ? 'Profile saved' : run.profile ? 'Profile not saved' : 'No profile found',
      run.restored ? 'settings restored' : 'restore NOT verified',
    ];
    // A start that overrode a blocked TDR gate is named on the result, not
    // only in the journal.
    if (tdrOverride) parts.push('TDR policy override recorded');
    if (run.validated) parts.push('final 60 s validated');
    // Contract B1: the host's own revert fields ride the terminal soak status.
    // The shared formatter names only the target the host actually reported;
    // reverted-with-no-target must not invent "last verified tuning".
    const revertLabel = autoOcRevertLabel(run.revert);
    if (revertLabel) parts.push(revertLabel);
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

  /**
   * Patch one audit row to `row` in place. Every field is written to its
   * target value (guarded by an equality check), so the row ends up exactly
   * what autoOcTableRow would have built - same nodes, text, classes and
   * attributes - without replacing it.
   */
  function patchTableRow(tr: HTMLElement, row: AutoOcTableRowView): void {
    const setText = (node: HTMLElement | undefined, text: string): void => {
      if (node && node.textContent !== text) node.textContent = text;
    };
    const setTitle = (node: HTMLElement | undefined, title: string): void => {
      if (node && node.title !== title) node.title = title;
    };
    if (tr.dataset.state !== row.state) tr.dataset.state = row.state;
    setTitle(tr, row.detail);
    const cells = Array.from(tr.children) as HTMLElement[];
    setText(cells[0], row.stage);
    setText(cells[1], row.value);
    setText(cells[2], row.result);
    setTitle(cells[2], row.detail);
    setText(cells[3], row.temp.text);
    setTitle(cells[3], row.temp.title);
    const health = cells[4];
    if (!health) return;
    if (health.dataset.pass !== row.pass) health.dataset.pass = row.pass;
    setTitle(health, row.detail);
    const glyph = health.firstElementChild as HTMLElement | null;
    if (!glyph) return;
    const glyphClass = row.pass === 'fail' ? 'text-error' : '';
    if (glyph.className !== glyphClass) glyph.className = glyphClass;
    setText(glyph, row.glyph);
    if (glyph.getAttribute('aria-label') !== row.passLabel) glyph.setAttribute('aria-label', row.passLabel);
    if (glyph.getAttribute('role') !== 'img') glyph.setAttribute('role', 'img');
  }

  /** The step table is built once; only its rows are replaced. */
  function buildStepTable(className = 'auto-oc-table'): { table: HTMLElement; tbody: HTMLElement } {
    const table = el('table', { class: className });
    const columns = ['Stage', 'Value', 'Result', '°C', 'Pass'];
    table.append(el('thead', {}, [el('tr', {}, columns.map((text) => el('th', { scope: 'col', text })))]));
    const tbody = el('tbody');
    table.append(tbody);
    return { table, tbody };
  }

  function renderStepRows(steps: readonly AutoOcRunStep[]): void {
    if (!stepTbody) return;
    if (stepTable && progressView && stepTable.parentElement !== progressView.detailsBody) {
      progressView.detailsBody.replaceChildren(stepTable);
    }
    reconcileRows(stepTbody, steps.map((step) => autoOcStepRowView(step)), autoOcTableRow, patchTableRow);
  }

  /**
   * Reconcile the audit rows in place by index: reuse the existing row node,
   * let `patch` update only the fields that changed, append rows that did not
   * exist yet, and drop the tail. The tbody's children are never replaced
   * wholesale, so row identity (and any DOM state on it) survives a poll.
   */
  function reconcileRows(
    tbody: HTMLElement,
    views: readonly AutoOcTableRowView[],
    build: (row: AutoOcTableRowView) => HTMLElement,
    patch: (node: HTMLElement, row: AutoOcTableRowView) => void,
  ): void {
    const children = tbody.children;
    for (let index = 0; index < views.length; index += 1) {
      const existing = children[index] as HTMLElement | undefined;
      if (existing) patch(existing, views[index]);
      else tbody.append(build(views[index]));
    }
    while (tbody.children.length > views.length) tbody.lastElementChild?.remove();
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
      offsetStatus,
      message: [lastMessage || run?.message || '', run?.wheaWarningText].filter(Boolean).join(' '),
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
    // The fly-in owns focus while it is open.
    if (pendingResult !== null) return;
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

  /**
   * Clears the CAPTURED target's active mapping (plus its owned legacy scalar).
   *
   * Native activation writes the per-key map AND the legacy scalar, so
   * deactivating this GPU must clear both when they are this GPU's. Every other
   * adapter's mapping - and a scalar that belongs to another adapter - is
   * preserved, and the deactivation is VERIFIED for this target: a save that
   * left this GPU's profile active is a failure, not a success toast.
   */
  async function startDeactivation(target: RecoveryTarget): Promise<boolean> {
    const result = await deactivateProfileOnGpu({
      profilesList: api.profilesList,
      profilesSettingsSave: api.profilesSettingsSave,
      trayRebuild: api.trayRebuild,
    }, target.deviceKey || null);
    if (result.ok) {
      toast('success', 'Profile deactivated', 'The saved profile contents are unchanged.');
      return true;
    }
    toast('error', 'Profile could not be deactivated', result.error);
    return false;
  }

  // The in-flight write guard this instance publishes to showAutoOcModal().
  writeInFlight = () => recoveryBusy || recoveryUnsettled || running || undervoltRun
    || operation !== null || pendingResult !== null;
  activeWriteInFlight = writeInFlight;

  paint();
  void refresh();
}
