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
export const FLYIN_NOTE = 'Tested settings. Apply them, apply one step safer, or dismiss to restore your previous settings.';
export const FLYIN_PREVIEW_NOTE = 'Preview only - no GPU writes';
export const FLYIN_SAFE_HEADER = 'Not re-tested';
export const FLYIN_SAFE_FOOTNOTE = 'Safe steps clocks and Undervolt back one step. Power limit and voltage stay as tested.';
export const FLYIN_MODE_LABEL: Record<'core' | 'vf', string> = { core: 'Overclock', vf: 'Undervolt' };
export const FLYIN_DISMISS_LABEL = 'Dismiss';
export const FLYIN_SAFE_LABEL = 'Apply Safe Auto Tune';
export const FLYIN_APPLY_LABEL = 'Apply Auto Tune';
export const FLYIN_RETRY_RESTORE_LABEL = 'Retry Restore';
export const FLYIN_RESET_LABEL = 'Reset to Defaults';
export const FLYIN_RETRY_APPLY_LABEL = 'Retry Apply';
export const DEVICE_CHANGED_MESSAGE = 'The selected GPU changed. Dismiss to restore the original GPU.';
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
  errorKind: ApplyFlyinErrorKind;
}

export interface ApplyFlyinHandlers {
  dismiss(): void;
  apply(kind: 'exact' | 'safe'): void;
  retryRestore(): void;
  resetDefaults(): void;
  retryApply(): void;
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

/**
 * Build the fly-in ONCE. The modal appends the layer as a sibling of its panel
 * (inside the overlay, so the fixed overlay is the positioned containing
 * block) and only ever calls update()/show()/hide() afterwards.
 */
export function createApplyFlyin(handlers: ApplyFlyinHandlers): ApplyFlyinView {
  const layer = el('div', { class: 'auto-oc-flyin-layer', hidden: true });
  const panel = el('div', {
    class: 'auto-oc-flyin',
    role: 'dialog',
    'aria-modal': 'true',
    'aria-labelledby': TITLE_ID,
    'aria-describedby': NOTE_ID,
    tabindex: '-1',
  });
  const modeBadge = el('span', { class: 'auto-oc-flyin-badge' });
  const header = el('div', { class: 'auto-oc-flyin-header' }, [
    el('h2', { class: 'auto-oc-flyin-title', id: TITLE_ID, text: FLYIN_TITLE }),
    modeBadge,
  ]);
  const note = el('p', { class: 'auto-oc-flyin-note', id: NOTE_ID, text: FLYIN_NOTE });
  const table = el('div', { class: 'auto-oc-flyin-table' });
  const headerRow = el('div', { class: 'auto-oc-flyin-row auto-oc-flyin-row-head' }, [
    el('div', { class: 'auto-oc-flyin-cell', text: 'Setting' }),
    el('div', { class: 'auto-oc-flyin-cell', text: 'Stock' }),
    el('div', { class: 'auto-oc-flyin-cell', text: 'Apply' }),
    el('div', { class: 'auto-oc-flyin-cell' }, [
      el('span', { text: 'Safe ' }),
      el('span', { class: 'auto-oc-flyin-safe-badge', text: FLYIN_SAFE_HEADER }),
    ]),
  ]);
  table.append(headerRow);
  const footnote = el('p', { class: 'auto-oc-flyin-footnote', text: FLYIN_SAFE_FOOTNOTE, hidden: true });
  const statusLine = el('p', { class: 'auto-oc-flyin-status', role: 'status', 'aria-live': 'polite' });
  const errorLine = el('p', { class: 'auto-oc-flyin-error', role: 'alert', hidden: true });

  const dismiss = el('button', {
    type: 'button', class: 'btn btn-ghost auto-oc-flyin-dismiss', text: FLYIN_DISMISS_LABEL,
    onClick: () => handlers.dismiss(),
  }) as HTMLButtonElement;
  const applySafe = el('button', {
    type: 'button', class: 'btn btn-primary auto-oc-flyin-apply-safe', text: FLYIN_SAFE_LABEL,
    onClick: () => handlers.apply('safe'),
  }) as HTMLButtonElement;
  const applyExact = el('button', {
    type: 'button', class: 'btn auto-oc-flyin-apply-exact', text: FLYIN_APPLY_LABEL,
    onClick: () => handlers.apply('exact'),
  }) as HTMLButtonElement;
  const retryRestore = el('button', {
    type: 'button', class: 'btn btn-primary auto-oc-flyin-retry-restore', text: FLYIN_RETRY_RESTORE_LABEL,
    onClick: () => handlers.retryRestore(),
  }) as HTMLButtonElement;
  const reset = el('button', {
    type: 'button', class: 'btn btn-danger auto-oc-flyin-reset', text: FLYIN_RESET_LABEL,
    onClick: () => handlers.resetDefaults(),
  }) as HTMLButtonElement;
  const retryApply = el('button', {
    type: 'button', class: 'btn btn-primary auto-oc-flyin-retry-apply', text: FLYIN_RETRY_APPLY_LABEL,
    onClick: () => handlers.retryApply(),
  }) as HTMLButtonElement;
  const actions = el('div', { class: 'auto-oc-flyin-actions' }, [
    dismiss, applySafe, applyExact, retryRestore, reset, retryApply,
  ]);

  panel.append(header, note, table, footnote, statusLine, errorLine, actions);
  layer.append(panel);

  function dataRow(row: TuningComparison['rows'][number]): HTMLElement {
    const cell = (label: string, text: string): HTMLElement =>
      el('div', { class: 'auto-oc-flyin-cell', dataset: { label }, text });
    const safeCell = cell('Safe', row.safe);
    // No "changed" state class exists: mark a re-tested value with the one
    // accent badge, and leave an unchanged ("Same") cell bare.
    if (!row.safeUnchanged) safeCell.append(' ', el('span', { class: 'auto-oc-flyin-safe-badge', text: FLYIN_SAFE_HEADER }));
    return el('div', { class: 'auto-oc-flyin-row' }, [
      cell('Setting', row.label),
      cell('Stock', row.stock),
      cell('Apply', row.exact),
      safeCell,
    ]);
  }

  function update(state: ApplyFlyinUpdate): void {
    modeBadge.textContent = FLYIN_MODE_LABEL[state.mode];
    note.textContent = state.preview ? FLYIN_PREVIEW_NOTE : FLYIN_NOTE;
    table.replaceChildren(headerRow, ...state.comparison.rows.map(dataRow));
    // The safe notes and the refusal reason must be VISIBLE: they explain
    // the Safe column and why it cannot be applied.
    const safeNotes = [...state.comparison.safeNotes];
    if (!state.comparison.safeAvailable && state.comparison.safeDisabledReason) {
      safeNotes.push(state.comparison.safeDisabledReason);
    }
    footnote.textContent = safeNotes.length > 0 ? safeNotes.join(' ') : FLYIN_SAFE_FOOTNOTE;
    footnote.hidden = false;

    statusLine.textContent = state.status;
    statusLine.title = state.status;
    errorLine.hidden = !state.error;
    errorLine.textContent = state.error ?? '';
    errorLine.title = state.error ?? '';

    const busy = state.outcome === 'applying' || state.outcome === 'restoring';
    const result = state.errorKind === 'none';

    dismiss.hidden = state.errorKind === 'restore-failed';
    applySafe.hidden = !result;
    applyExact.hidden = !result;
    retryRestore.hidden = state.errorKind !== 'restore-failed';
    reset.hidden = state.errorKind !== 'restore-failed';
    retryApply.hidden = state.errorKind !== 'apply-failed' && state.errorKind !== 'save-failed';

    const dismissBlocked = busy || (state.errorKind === 'save-failed' && state.profileActive);
    dismiss.disabled = dismissBlocked;
    dismiss.title = dismissBlocked && state.profileActive ? 'The profile is still active on this GPU.' : '';
    applySafe.disabled = busy || state.preview || !state.comparison.safeAvailable;
    applyExact.disabled = busy || state.preview;
    applySafe.title = state.preview
      ? FLYIN_PREVIEW_NOTE
      : !state.comparison.safeAvailable ? (state.comparison.safeDisabledReason ?? '') : '';
    applyExact.title = state.preview ? FLYIN_PREVIEW_NOTE : '';
    retryRestore.disabled = busy;
    reset.disabled = busy;
    retryApply.disabled = busy;
  }

  return {
    layer,
    panel,
    update,
    show: () => { layer.hidden = false; },
    hide: () => { layer.hidden = true; layer.remove(); },
  };
}
