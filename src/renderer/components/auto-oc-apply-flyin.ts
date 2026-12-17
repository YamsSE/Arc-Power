// Arc Power - Auto Tune result fly-in (DOM view + comparison input).
//
// The fly-in owns the result review surface: it renders a comparison built
// from the immutable RunSnapshot captured at run start and exposes the three
// user decisions (dismiss, apply the exact tested tuple, apply one safer
// step). The Auto Tuning modal owns every GPU write; this module never calls
// the bridge.
//
// All user copy lives here as constants so the modal stays logic-only.

import { el } from '../dom.ts';
import { compareOcResult, compareUvResult, type TuningComparison } from '../pure/auto-tuning-apply.ts';
import type { AutoOcStageName, AutoOcStagedPlan, AutoOcUnitConversion } from '../pure/auto-oc.ts';
import type { AutoOcBaseline, AutoOcStatus } from '../auto-oc-runner.ts';
import type { VfUndervoltStatus } from '../vf-undervolt-runner.ts';
import type { VfCurvePoint } from '../pure/vf-curve.ts';
import type { Capabilities } from '../types.ts';
import type { ExpectedGpuApplyTarget } from '../pure/gpu-apply-target.ts';

/** The product advanced-mode voltage floor (AGENTS.md hardware safety). The
 *  comparison uses it only to refuse a "safer" step outside the product range. */
export const VOLTAGE_FLOOR_V = -0.8;

export const FLYIN_TITLE = 'Auto Tune Result';
export const FLYIN_NOTE = 'Review your result.';
export const FLYIN_PREVIEW_NOTE = 'Preview only - no GPU writes';
export const FLYIN_SAFE_HEADER = 'Not re-tested';
export const FLYIN_SAFE_FOOTNOTE = 'Safer step not re-tested';
export const FLYIN_MODE_LABEL: Record<'core' | 'vf', string> = { core: 'Overclock', vf: 'Undervolt' };
export const FLYIN_DISMISS_LABEL = 'Close preview';
export const FLYIN_SAFE_LABEL = 'Apply safer step';
export const FLYIN_APPLY_LABEL = 'Apply tested';
export const FLYIN_RETRY_APPLY_LABEL = 'Retry Apply';
export const DEVICE_CHANGED_MESSAGE = 'The GPU identity changed or is unavailable. Recovery is unverified; leave for recovery and seek support.';
export const APPLY_FAILED_RESTORED_MESSAGE = 'Could not apply; the settings from before the test were restored.';

/**
 * Everything the fly-in is allowed to read after a run. Captured ONCE at run
 * start and deep-cloned: refresh() never assigns it and nothing mutates it, so
 * a later device/settings read can never rewrite what the result describes.
 */
export interface RunSnapshot {
  mode: 'core' | 'vf';
  runId: string;
  deviceId: number;
  deviceKey: string;
  expectedTarget: ExpectedGpuApplyTarget | null;
  units: Record<AutoOcStageName, AutoOcUnitConversion>;
  caps: Capabilities | null;
  plan: AutoOcStagedPlan | null;
  includeVram: boolean;
  /** The pre-run tuple, including the applied VF curve. */
  baseline: AutoOcBaseline;
  /** The OC mode the GPU was in before the run promoted it. */
  startMode: 'stock' | 'advanced' | null;
  vfCurveDefault: VfCurvePoint[] | null;
  /** Raw (driver) VRAM clock before the run. */
  preRunVramMhz: number | null;
}

export type PendingOutcome = 'pending' | 'applying' | 'restoring' | 'error';

/** The one deferred result awaiting a user decision. */
export interface PendingResult {
  snapshot: RunSnapshot;
  comparison: TuningComparison;
  outcome: PendingOutcome;
  error: string | null;
  flyinShown: boolean;
}

/**
 * Deep clone a snapshot value. Functions (the unit conversions) are pure and
 * shared by reference; every object/array the modal could later mutate is
 * copied so the snapshot cannot change underneath the result.
 */
export function cloneSnapshotValue<T>(value: T): T {
  if (Array.isArray(value)) return value.map((entry) => cloneSnapshotValue(entry)) as unknown as T;
  if (value !== null && typeof value === 'object') {
    const clone: Record<string, unknown> = {};
    for (const [key, entry] of Object.entries(value)) clone[key] = cloneSnapshotValue(entry);
    return clone as T;
  }
  return value;
}

function curveTopMhz(curve: readonly VfCurvePoint[] | null): number | null {
  if (!curve || curve.length === 0) return null;
  const top = curve[curve.length - 1]?.freqMhz;
  return typeof top === 'number' && Number.isFinite(top) ? top : null;
}

function rawVoltsToMv(units: AutoOcUnitConversion, raw: number | null): number | null {
  if (raw === null || !Number.isFinite(raw)) return null;
  const display = units.toDisplay(raw);
  return Number.isFinite(display) ? display * 1000 : null;
}

/** Build the review comparison from the snapshot and the runner's final status. */
export function buildComparison(
  snapshot: RunSnapshot,
  result: AutoOcStatus | VfUndervoltStatus,
): TuningComparison {
  return snapshot.mode === 'core'
    ? buildOcComparison(snapshot, result as AutoOcStatus)
    : buildUvComparison(snapshot, result as VfUndervoltStatus);
}

function buildOcComparison(snapshot: RunSnapshot, status: AutoOcStatus): TuningComparison {
  const profile = status.profile;
  return compareOcResult({
    units: { pl: snapshot.units.pl, voltage: snapshot.units.voltage, vram: snapshot.units.vram },
    stock: {
      coreOffsetMhz: snapshot.baseline.gpuFreqOffsetMhz,
      voltOffsetMv: rawVoltsToMv(snapshot.units.voltage, snapshot.baseline.gpuVoltOffsetV),
      powerLimitW: snapshot.baseline.powerLimitW,
      vramMhz: snapshot.preRunVramMhz,
    },
    exact: {
      coreOffsetMhz: profile?.gpuFreqOffsetMhz ?? 0,
      voltOffsetMv: profile?.gpuVoltOffsetV === undefined ? null : profile.gpuVoltOffsetV * 1000,
      powerLimitW: profile?.powerLimitW ?? null,
      vramMhz: profile?.vramFreqOffsetGts ?? null,
      vramIncluded: status.vramIncluded,
    },
    steps: { coreMhz: status.coreStepMhz, vramMhz: status.vramStepMhz },
    vramFloorMhz: snapshot.preRunVramMhz === null
      ? null
      : snapshot.units.vram.toDisplay(snapshot.preRunVramMhz),
    voltageFloorV: VOLTAGE_FLOOR_V,
  });
}

function buildUvComparison(snapshot: RunSnapshot, status: VfUndervoltStatus): TuningComparison {
  const winner = status.winner ?? [];
  const powerDisplay = snapshot.baseline.powerLimitW === null
    ? null
    : snapshot.units.pl.toDisplay(snapshot.baseline.powerLimitW);
  return compareUvResult({
    units: { vram: snapshot.units.vram },
    stock: {
      vramMhz: snapshot.preRunVramMhz,
      vfCurve: snapshot.baseline.vfCurve ?? snapshot.vfCurveDefault,
    },
    exact: {
      vfCurve: winner,
      // A validated winner always has points; 0 only keeps the input total.
      vfTopMhz: curveTopMhz(winner) ?? 0,
      // compareUvResult renders the runner's reduction magnitude signed
      // (negative = less voltage); pass the status value through unchanged.
      voltageDeltaMv: status.voltageDeltaMv,
      vramMhz: status.winnerVramMhz,
      vramIncluded: status.vramIncluded,
      vramTracked: status.vramTracked,
      powerLimitW: powerDisplay,
      powerLimitStockW: powerDisplay,
    },
    stepBackCurve: status.stepBackCurve,
    steps: { vramMhz: status.vramStepMhz },
    vramFloorMhz: status.vramFloorMhz,
    referenceMhz: status.winnerMeanMhz,
    voltageFloorV: VOLTAGE_FLOOR_V,
  });
}

export type ApplyFlyinErrorKind = 'none' | 'apply-failed' | 'restore-failed' | 'save-failed';

export interface ApplyFlyinUpdate {
  mode: 'core' | 'vf';
  comparison: TuningComparison;
  outcome: PendingOutcome;
  status: string;
  error: string | null;
  preview: boolean;
  /** The saved profile is still the active mapping: Dismiss stays disabled. */
  profileActive: boolean;
  leaveConfirmation: boolean;
  errorKind: ApplyFlyinErrorKind;
}

/** Two explicit actions are required to leave an unresolved result. */
export function createRecoveryExit(onLeave: () => void, onChange: () => void) {
  let confirmation = false;
  return {
    get confirmation() { return confirmation; },
    request() {
      if (!confirmation) { confirmation = true; onChange(); return; }
      confirmation = false;
      onLeave();
    },
    cancel() { confirmation = false; onChange(); },
  };
}

export interface ApplyFlyinHandlers {
  dismiss(): void;
  apply(kind: 'exact' | 'safe'): void;
  retryApply(): void;
  leaveRecovery(): void;
  cancelLeave(): void;
}

export interface ApplyFlyinView {
  layer: HTMLElement;
  panel: HTMLElement;
  update(state: ApplyFlyinUpdate): void;
  show(): void;
  hide(): void;
}

const TITLE_ID = 'auto-oc-flyin-title';
const NOTE_ID = 'auto-oc-flyin-note';
const SAFE_WARNING_ID = 'auto-oc-flyin-safe-warning';
const SAFE_REASON_ID = 'auto-oc-flyin-safe-reason';

/** Build once; the owner retains the write and focus guards. */
export function createApplyFlyin(handlers: ApplyFlyinHandlers): ApplyFlyinView {
  const layer = el('div', { class: 'auto-oc-flyin-layer', hidden: true });
  const panel = el('div', {
    class: 'auto-oc-flyin', role: 'dialog', 'aria-modal': 'true',
    'aria-labelledby': TITLE_ID, 'aria-describedby': NOTE_ID, 'aria-busy': 'false', tabindex: '-1',
  });
  const modeBadge = el('span', { class: 'auto-oc-flyin-badge' });
  const header = el('div', { class: 'auto-oc-flyin-header' }, [
    el('h2', { class: 'auto-oc-flyin-title', id: TITLE_ID, text: FLYIN_TITLE }), modeBadge,
  ]);
  const note = el('p', { class: 'auto-oc-flyin-note', id: NOTE_ID, text: FLYIN_NOTE });
  const errorLine = el('p', { class: 'auto-oc-flyin-error', role: 'alert', hidden: true });
  const statusLine = el('p', { class: 'auto-oc-flyin-status', role: 'status', 'aria-live': 'polite', hidden: true });
  const table = el('table', { class: 'auto-oc-flyin-table' });
  const safeHeader = el('th', { scope: 'col', text: 'Safer step' });
  const headerRow = el('tr', { class: 'auto-oc-flyin-row-head' }, [
    el('th', { scope: 'col', text: 'Setting' }),
    el('th', { scope: 'col', text: 'Before test' }),
    el('th', { scope: 'col', text: 'Tested', class: 'auto-oc-flyin-tested' }),
    safeHeader,
  ]);
  const tbody = el('tbody');
  table.append(el('thead', {}, [headerRow]), tbody);
  const tableScroll = el('div', { class: 'auto-oc-flyin-table-scroll' }, [table]);
  const warning = el('p', { class: 'auto-oc-flyin-footnote', id: SAFE_WARNING_ID, text: FLYIN_SAFE_FOOTNOTE });
  const reason = el('p', { class: 'auto-oc-flyin-reason', id: SAFE_REASON_ID, hidden: true });
  const dismiss = el('button', { type: 'button', class: 'btn btn-ghost auto-oc-flyin-dismiss',
    text: FLYIN_DISMISS_LABEL, onClick: () => handlers.dismiss() }) as HTMLButtonElement;
  const applySafe = el('button', { type: 'button', class: 'btn auto-oc-flyin-apply-safe',
    text: FLYIN_SAFE_LABEL, onClick: () => handlers.apply('safe') }) as HTMLButtonElement;
  const applyExact = el('button', { type: 'button', class: 'btn btn-primary auto-oc-flyin-apply-exact',
    text: FLYIN_APPLY_LABEL, onClick: () => handlers.apply('exact') }) as HTMLButtonElement;
  const retryApply = el('button', { type: 'button', class: 'btn btn-primary auto-oc-flyin-retry-apply',
    text: FLYIN_RETRY_APPLY_LABEL, onClick: () => handlers.retryApply() }) as HTMLButtonElement;
  const leave = el('button', { type: 'button', class: 'btn btn-ghost auto-oc-flyin-leave-recovery',
    text: 'Leave for recovery', onClick: () => handlers.leaveRecovery() }) as HTMLButtonElement;
  const cancelLeave = el('button', { type: 'button', class: 'btn btn-ghost auto-oc-flyin-cancel-leave',
    text: 'Cancel', onClick: () => handlers.cancelLeave() }) as HTMLButtonElement;
  const leaveWarning = el('p', { class: 'auto-oc-flyin-leave-warning', role: 'status', hidden: true,
    text: 'Leave without restoring? The journal stays set. The next boot may attempt recovery, whose safety is unverified. Seek support before further tuning.' });
  const actions = el('div', { class: 'auto-oc-flyin-actions' }, [
    applyExact, applySafe, dismiss, retryApply, leave, cancelLeave,
  ]);
  panel.append(header, note, errorLine, statusLine, tableScroll, warning, reason, leaveWarning, actions);
  layer.append(panel);

  function dataRow(row: TuningComparison['rows'][number]): HTMLTableRowElement {
    return el('tr', { class: 'auto-oc-flyin-row' }, [
      el('th', { scope: 'row', text: row.label }),
      el('td', { text: row.stock }),
      el('td', { text: row.exact, class: 'auto-oc-flyin-tested' }),
      el('td', { text: row.safe }),
    ]);
  }

  function update(state: ApplyFlyinUpdate): void {
    const active = document.activeElement;
    const busy = state.outcome === 'applying' || state.outcome === 'restoring';
    const result = state.errorKind === 'none';
    panel.setAttribute('aria-busy', busy ? 'true' : 'false');
    modeBadge.textContent = FLYIN_MODE_LABEL[state.mode];
    note.textContent = state.preview ? FLYIN_PREVIEW_NOTE : FLYIN_NOTE;
    tbody.replaceChildren(...state.comparison.rows.map(dataRow));

    errorLine.hidden = !state.error;
    errorLine.textContent = state.error ?? '';
    statusLine.hidden = !state.status || !!state.error;
    statusLine.textContent = state.status;
    const details = state.comparison.safeNotes.filter((item) => !/^not re-tested\.?$/i.test(item.trim()));
    warning.hidden = !state.comparison.safeAvailable && details.length === 0;
    warning.textContent = [state.comparison.safeAvailable ? FLYIN_SAFE_FOOTNOTE : '', ...details].filter(Boolean).join(' · ');
    safeHeader.setAttribute('aria-describedby', state.comparison.safeAvailable ? SAFE_WARNING_ID : '');
    const disabledReason = result && state.preview ? FLYIN_PREVIEW_NOTE
      : result && !state.comparison.safeAvailable ? (state.comparison.safeDisabledReason ?? 'No safer step is available.') : '';
    reason.hidden = !disabledReason;
    reason.textContent = disabledReason;
    applySafe.setAttribute('aria-describedby', [!warning.hidden ? SAFE_WARNING_ID : '', !reason.hidden ? SAFE_REASON_ID : ''].filter(Boolean).join(' '));

    dismiss.hidden = !state.preview || !result;
    applySafe.hidden = !result;
    applyExact.hidden = !result;
    retryApply.hidden = (state.errorKind !== 'apply-failed' && state.errorKind !== 'save-failed') || state.profileActive;
    leave.hidden = state.preview && result;
    cancelLeave.hidden = !state.leaveConfirmation;
    leaveWarning.hidden = !state.leaveConfirmation;
    leave.textContent = state.leaveConfirmation ? 'Leave without restoring' : 'Leave for recovery';

    dismiss.disabled = busy || state.leaveConfirmation;
    applySafe.disabled = busy || state.preview || !state.comparison.safeAvailable || state.leaveConfirmation;
    applyExact.disabled = busy || state.preview || state.leaveConfirmation;
    retryApply.disabled = busy || state.profileActive || state.leaveConfirmation;
    leave.disabled = busy;
    cancelLeave.disabled = busy;

    // Do not strand focus on a button that became hidden or disabled.
    if ((active === panel && state.outcome === 'error')
      || (active && panel.contains(active) && active instanceof HTMLButtonElement && (active.hidden || active.disabled))) {
      const next = [cancelLeave, leave, applyExact, applySafe, dismiss, retryApply].find((button) => !button.hidden && !button.disabled);
      (next ?? panel).focus();
    }
  }

  return { layer, panel, update, show: () => { layer.hidden = false; }, hide: () => { layer.hidden = true; layer.remove(); } };
}
