// Arc Power - Auto Tune result fly-in (DOM view + comparison input).
//
// The fly-in owns the result review surface: it renders a comparison built
// from the immutable RunSnapshot captured at run start and exposes the user
// decisions (dismiss, apply the exact tested tuple, apply one safer step,
// reset to defaults). The Auto Tuning modal owns every GPU write; this module
// never calls the bridge.
//
// All user copy lives here as constants so the modal stays logic-only.

import { el } from '../dom.ts';
import {
  compareOcResult, compareUvResult, formatSignedMhz, formatSignedMv, formatVfPoint,
  formatVramMhz, formatWatts, sameCurve, type TuningComparison, type TuningComparisonRow,
} from '../pure/auto-tuning-apply.ts';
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
export const FLYIN_SAFE_STOCK_LABEL = 'Apply safer step (stock)';
export const FLYIN_SAFE_BASELINE_LABEL = 'Apply safer step (before-test curve)';
export const FLYIN_APPLY_LABEL = 'Apply tested';
export const FLYIN_RETRY_APPLY_LABEL = 'Retry Apply';
export const FLYIN_RETRY_JOURNAL_LABEL = 'Retry clearing the journal';
export const DEVICE_CHANGED_MESSAGE = 'The GPU identity changed or is unavailable. Recovery is unverified. Seek support.';
export const APPLY_FAILED_RESTORED_MESSAGE = 'Could not apply. The settings from before the test were restored.';
export const FLYIN_RESET_LABEL = 'Reset to Defaults';
export const FLYIN_RESET_CONFIRM = 'This resets tuning to defaults on this GPU and clears the recovery journal.';
export const FLYIN_RESET_CANCEL_LABEL = 'Cancel';
export const FLYIN_RESET_DONE_MESSAGE = 'Reset to defaults.';
export const FLYIN_RESET_PREVIEW_REASON = 'Reset is unavailable in preview - no GPU writes.';
export const FLYIN_CLOSE_LABEL = 'Close';
export const FLYIN_CLOSE_RESULT_LABEL = 'Close result';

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
  const comparison = compareUvResult({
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
  const curve = comparison.safeTarget?.vfCurve;
  if (curve?.length) {
    if (snapshot.vfCurveDefault?.length && sameCurve(curve, snapshot.vfCurveDefault)) {
      comparison.safeCurveOrigin = 'stock';
    } else if (snapshot.baseline.vfCurve?.length && sameCurve(curve, snapshot.baseline.vfCurve)) {
      comparison.safeCurveOrigin = 'before-test';
    }
  }
  return comparison;
}

export type ApplyFlyinErrorKind = 'none' | 'apply-failed' | 'restore-failed' | 'save-failed';

/** The host's post-reset authoritative read (canonical units). */
export interface ResetStockRead {
  gpuFreqOffsetMhz?: number | null;
  gpuVoltOffsetV?: number | null;
  powerLimitW?: number | null;
  vramFreqOffsetGts?: number | null;
  vfCurve?: VfCurvePoint[] | null;
  vfCurveDefault?: VfCurvePoint[] | null;
}

/** One Reset to Defaults decision as the fly-in renders it. */
export interface ResetFlyinState {
  /** The host can run the native recovery transaction for this result. */
  available: boolean;
  /** Concise visible reason when it cannot (never a pretend reset). */
  reason: string | null;
  /** The transaction is in flight, or a timed-out worker still owns it. */
  busy: boolean;
  /** A proven reset: the table shows stock and closing is allowed. */
  done: boolean;
  /** One honest host line (the proven success copy is the fly-in's own). */
  message: string | null;
  /** Post-reset comparison rows; null keeps the run's own rows. */
  rows: TuningComparisonRow[] | null;
}

const HONEST_DASH = '--';

function finiteOrNull(value: number | null | undefined): number | null {
  return typeof value === 'number' && Number.isFinite(value) ? value : null;
}

/**
 * Rebuild the comparison for a proven reset: every value column (Before test,
 * Tested, Safer step) shows the SAME authoritative stock read, because a reset
 * result has no tested or safer target left. A value the reply cannot prove
 * renders as an honest dash - never the pre-reset number and never a
 * fabricated zero.
 */
export function resetComparisonRows(
  rows: readonly TuningComparisonRow[],
  state: ResetStockRead | null,
  units: { vram: AutoOcUnitConversion },
): TuningComparisonRow[] {
  return rows.map((row) => {
    const text = resetCellText(row.id, state, units);
    return { ...row, stock: text, exact: text, safe: text, safeUnchanged: false };
  });
}

function resetCellText(
  id: TuningComparisonRow['id'],
  state: ResetStockRead | null,
  units: { vram: AutoOcUnitConversion },
): string {
  if (!state) return HONEST_DASH;
  switch (id) {
    case 'core': {
      const value = finiteOrNull(state.gpuFreqOffsetMhz);
      return value === null ? HONEST_DASH : formatSignedMhz(value);
    }
    case 'voltage': {
      const volts = finiteOrNull(state.gpuVoltOffsetV);
      return volts === null ? HONEST_DASH : formatSignedMv(volts * 1000);
    }
    case 'power': {
      const value = finiteOrNull(state.powerLimitW);
      return value === null ? HONEST_DASH : formatWatts(value);
    }
    case 'vram': {
      const value = finiteOrNull(state.vramFreqOffsetGts);
      if (value === null) return HONEST_DASH;
      const shown = units.vram.toDisplay(value);
      return Number.isFinite(shown) ? formatVramMhz(shown) : HONEST_DASH;
    }
    case 'vf': {
      const top = curveTopMhz(state.vfCurve ?? state.vfCurveDefault ?? null);
      return top === null ? HONEST_DASH : formatVfPoint(top, 0);
    }
    default:
      return HONEST_DASH;
  }
}

export interface ApplyFlyinUpdate {
  mode: 'core' | 'vf';
  comparison: TuningComparison;
  outcome: PendingOutcome;
  status: string;
  error: string | null;
  preview: boolean;
  /** The saved profile is still the active mapping: Dismiss stays disabled. */
  profileActive: boolean;
  /** The final action's honest Reset to Defaults state. */
  reset: ResetFlyinState;
  errorKind: ApplyFlyinErrorKind;
  /** A safe Apply retry exists for the last error (it never races an active
   *  profile). Set explicitly by the owner, never inferred from error copy. */
  retryAvailable: boolean;
  /** The committed tuple was kept but the recovery journal is still set:
   *  the next boot may roll it back until the journal is cleared. */
  cleanupPending: boolean;
}

export type FlyinColumn = 'tested' | 'safer';

/**
 * The result column an action previews. Exit actions (dismiss or reset)
 * apply no column value, so they deliberately link to no column.
 */
export function columnForAction(action: 'exact' | 'safe' | 'retry' | 'exit'): FlyinColumn | null {
  switch (action) {
    case 'exact':
    case 'retry':
      return 'tested';
    case 'safe':
      return 'safer';
    default:
      return null;
  }
}

export interface ApplyFlyinHandlers {
  dismiss(): void;
  apply(kind: 'exact' | 'safe'): void;
  retryApply(): void;
  retryJournal(): void;
  /** Last-resort exit from an error state with no other enabled action. */
  closeResult(): void;
  reset(): void;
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
const RESET_REASON_ID = 'auto-oc-flyin-reset-reason';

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
  // Column linking: hovering or keyboard-focusing an apply action tints the
  // result column it would use. Only one column is ever linked, nothing is
  // tinted at rest, and exits link to none because they apply no value.
  const columnNodes: Record<FlyinColumn, HTMLElement[]> = { tested: [], safer: [] };
  let linkedColumn: FlyinColumn | null = null;

  function trackColumn<T extends HTMLElement>(node: T, column: FlyinColumn): T {
    node.dataset.column = column;
    columnNodes[column].push(node);
    return node;
  }

  function applyColumnHighlight(): void {
    for (const column of ['tested', 'safer'] as const) {
      const linked = linkedColumn === column;
      for (const node of columnNodes[column]) node.classList.toggle('is-linked', linked);
    }
  }

  function setLinkedColumn(column: FlyinColumn | null): void {
    if (linkedColumn === column) return;
    linkedColumn = column;
    applyColumnHighlight();
  }

  function isFocusVisible(node: HTMLElement): boolean {
    try { return node.matches(':focus-visible'); } catch { return true; }
  }

  function linkAction(button: HTMLButtonElement, action: 'exact' | 'safe' | 'retry' | 'exit'): void {
    const column = columnForAction(action);
    if (column === null) {
      // Exit actions apply no column value: entering or focusing one clears any tint.
      button.addEventListener('pointerenter', () => setLinkedColumn(null));
      button.addEventListener('focus', () => setLinkedColumn(null));
      return;
    }
    button.dataset.columnLink = column;
    const enter = () => setLinkedColumn(column);
    const leave = () => { if (linkedColumn === column) setLinkedColumn(null); };
    button.addEventListener('pointerenter', enter);
    button.addEventListener('pointerleave', leave);
    // Keyboard focus shares the hover tint; pointer focus stays quiet.
    button.addEventListener('focus', () => { if (isFocusVisible(button)) enter(); });
    button.addEventListener('blur', leave);
  }

  const testedHeader = trackColumn(el('th', { scope: 'col', text: 'Tested' }), 'tested');
  const safeHeader = trackColumn(el('th', { scope: 'col', text: 'Safer step' }), 'safer');
  const headerRow = el('tr', { class: 'auto-oc-flyin-row-head' }, [
    el('th', { scope: 'col', text: 'Setting' }),
    el('th', { scope: 'col', text: 'Before test' }),
    testedHeader,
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
  // Only exists while a committed tuple kept its journal: retrying the clear
  // is bookkeeping, never a second GPU apply.
  const retryJournal = el('button', { type: 'button', class: 'btn auto-oc-flyin-retry-journal',
    text: FLYIN_RETRY_JOURNAL_LABEL, onClick: () => handlers.retryJournal() }) as HTMLButtonElement;
  // The final action is ALWAYS present and appended last: it is the one
  // decision left when the run's tuple is no longer trustworthy. It never
  // performs a renderer-side write; the modal runs the host transaction.
  // Reset is destructive (stock tuple + journal), so it asks inline first.
  let confirmingReset = false;
  const reset = el('button', { type: 'button', class: 'btn btn-ghost auto-oc-flyin-reset',
    text: FLYIN_RESET_LABEL, onClick: () => {
      confirmingReset = true;
      reset.hidden = true;
      resetConfirm.hidden = false;
      resetConfirmButton.focus();
    } }) as HTMLButtonElement;
  const resetReason = el('p', { class: 'auto-oc-flyin-reason auto-oc-flyin-reset-reason',
    id: RESET_REASON_ID, role: 'status', hidden: true });
  const resetConfirmCancel = el('button', { type: 'button', class: 'btn btn-ghost auto-oc-flyin-reset-cancel',
    text: FLYIN_RESET_CANCEL_LABEL, onClick: () => {
      confirmingReset = false;
      resetConfirm.hidden = true;
      reset.hidden = false;
      reset.focus();
    } }) as HTMLButtonElement;
  const resetConfirmButton = el('button', { type: 'button', class: 'btn btn-danger auto-oc-flyin-reset-confirm',
    text: FLYIN_RESET_LABEL, onClick: () => {
      // Restore the single action first: a refused claim must not leave the
      // row with no visible reset at all.
      confirmingReset = false;
      resetConfirm.hidden = true;
      reset.hidden = false;
      handlers.reset();
    } }) as HTMLButtonElement;
  const resetConfirm = el('div', { class: 'auto-oc-flyin-reset-confirm-row', hidden: true }, [
    el('p', { class: 'auto-oc-flyin-reason', role: 'status', text: FLYIN_RESET_CONFIRM }),
    el('div', { class: 'auto-oc-flyin-reset-confirm-actions' }, [resetConfirmCancel, resetConfirmButton]),
  ]);
  // The last-resort exit only exists when nothing else can act: an error
  // state must never be a dead end.
  const closeResult = el('button', { type: 'button', class: 'btn btn-ghost auto-oc-flyin-close-result',
    text: FLYIN_CLOSE_RESULT_LABEL, onClick: () => handlers.closeResult() }) as HTMLButtonElement;
  const actions = el('div', { class: 'auto-oc-flyin-actions' }, [
    applyExact, applySafe, dismiss, retryApply, retryJournal, closeResult, reset,
  ]);
  const columnLinks: Record<FlyinColumn, HTMLButtonElement[]> = { tested: [applyExact, retryApply], safer: [applySafe] };
  linkAction(applyExact, 'exact');
  linkAction(applySafe, 'safe');
  linkAction(retryApply, 'retry');
  linkAction(retryJournal, 'exit');
  linkAction(dismiss, 'exit');
  linkAction(closeResult, 'exit');
  linkAction(reset, 'exit');
  panel.append(header, note, errorLine, statusLine, tableScroll, warning, reason, resetReason,
    resetConfirm, actions);
  layer.append(panel);

  function dataRow(row: TuningComparison['rows'][number]): HTMLTableRowElement {
    return el('tr', { class: 'auto-oc-flyin-row' }, [
      el('th', { scope: 'row', text: row.label }),
      el('td', { text: row.stock }),
      trackColumn(el('td', { text: row.exact }), 'tested'),
      trackColumn(el('td', { text: row.safe }), 'safer'),
    ]);
  }

  function update(state: ApplyFlyinUpdate): void {
    const active = document.activeElement;
    const resetState = state.reset;
    const busy = state.outcome === 'applying' || state.outcome === 'restoring' || resetState.busy;
    const result = state.errorKind === 'none';
    const done = resetState.done;
    panel.setAttribute('aria-busy', busy ? 'true' : 'false');
    modeBadge.textContent = FLYIN_MODE_LABEL[state.mode];
    note.textContent = state.preview ? FLYIN_PREVIEW_NOTE : FLYIN_NOTE;
    columnNodes.tested = [testedHeader];
    columnNodes.safer = [safeHeader];
    tbody.replaceChildren(...(resetState.rows ?? state.comparison.rows).map(dataRow));
    applyColumnHighlight();

    errorLine.hidden = !state.error;
    errorLine.textContent = state.error ?? '';
    const status = done ? FLYIN_RESET_DONE_MESSAGE : (resetState.message ?? state.status);
    statusLine.hidden = !status || !!state.error;
    statusLine.textContent = status;
    const origin = state.comparison.safeCurveOrigin;
    applySafe.textContent = origin === 'stock' ? FLYIN_SAFE_STOCK_LABEL
      : origin === 'before-test' ? FLYIN_SAFE_BASELINE_LABEL : FLYIN_SAFE_LABEL;
    const details = state.comparison.safeNotes.filter((item) => !/^not re-tested\.?$/i.test(item.trim()));
    if (origin === 'stock') details.push('Safer step uses the stock curve. No intermediate rung was accepted.');
    else if (origin === 'before-test') details.push('Safer step uses the before-test curve. No intermediate rung was accepted.');
    warning.hidden = done || (!state.comparison.safeAvailable && details.length === 0);
    warning.textContent = [state.comparison.safeAvailable ? FLYIN_SAFE_FOOTNOTE : '', ...details].filter(Boolean).join(' · ');
    safeHeader.setAttribute('aria-describedby', state.comparison.safeAvailable ? SAFE_WARNING_ID : '');
    const disabledReason = result && state.preview ? FLYIN_PREVIEW_NOTE
      : result && !state.comparison.safeAvailable ? (state.comparison.safeDisabledReason ?? 'No safer step is available.') : '';
    reason.hidden = !disabledReason;
    reason.textContent = disabledReason;
    applySafe.setAttribute('aria-describedby', [!warning.hidden ? SAFE_WARNING_ID : '', !reason.hidden ? SAFE_REASON_ID : ''].filter(Boolean).join(' '));

    dismiss.hidden = (!state.preview || !result) && !done;
    dismiss.textContent = done ? FLYIN_CLOSE_LABEL : FLYIN_DISMISS_LABEL;
    applySafe.hidden = !result || done;
    applyExact.hidden = !result || done;
    retryApply.hidden = done || !state.retryAvailable;
    retryJournal.hidden = done || !state.cleanupPending;
    // A reset confirmation never survives a new transaction state.
    if (busy || done) confirmingReset = false;

    // The final action never hides; it only explains why it cannot run.
    // While its inline confirmation is open the confirm row owns the action.
    reset.hidden = confirmingReset;
    resetConfirm.hidden = !confirmingReset;
    reset.disabled = busy || done || !resetState.available;
    reset.setAttribute('aria-busy', resetState.busy ? 'true' : 'false');
    resetReason.hidden = done || !resetState.reason;
    resetReason.textContent = resetState.reason ?? '';
    reset.setAttribute('aria-describedby', resetReason.hidden ? '' : RESET_REASON_ID);

    dismiss.disabled = busy;
    applySafe.disabled = busy || done || state.preview || !state.comparison.safeAvailable;
    applyExact.disabled = busy || done || state.preview;
    retryApply.disabled = busy || done || state.profileActive;
    retryJournal.disabled = busy || done;
    // The last-resort exit appears only when no other action can run, so an
    // error state always keeps at least one enabled exit.
    const anyEnabled = [dismiss, applyExact, applySafe, retryApply, retryJournal, reset]
      .some((button) => !button.hidden && !button.disabled);
    closeResult.hidden = state.outcome !== 'error' || busy || anyEnabled;
    closeResult.disabled = busy || done;

    // Do not strand focus on a button that became hidden or disabled.
    if ((active === panel && state.outcome === 'error')
      || (active && panel.contains(active) && active instanceof HTMLButtonElement && (active.hidden || active.disabled))) {
      const next = [reset, applyExact, applySafe, dismiss, retryApply, retryJournal, closeResult]
        .find((button) => !button.hidden && !button.disabled);
      (next ?? panel).focus();
    }

    // A link whose action is no longer available must not keep a stale tint.
    if (linkedColumn !== null && columnLinks[linkedColumn].every((button) => button.hidden || button.disabled)) {
      setLinkedColumn(null);
    }
  }

  return { layer, panel, update, show: () => { layer.hidden = false; }, hide: () => { setLinkedColumn(null); layer.hidden = true; layer.remove(); } };
}
