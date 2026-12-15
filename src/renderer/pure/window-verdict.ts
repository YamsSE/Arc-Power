import { autoOcStressEvidence } from './auto-oc.ts';

/**
 * Shared, window-local evidence gates. Faults visible at close-out or the
 * pre-write check are charged to the row then live. A fault first published
 * after that point cannot be attributed from cumulative counters: it surfaces
 * on the next row or session, not as a retroactive verdict. Full attribution
 * requires host-published per-value fault attribution; it is deliberately left
 * open rather than faked.
 */
export interface WindowCounters {
  samples?: number | null;
  checks?: number | null;
  artifactErrors?: number | null;
  tdr?: number | null;
  whea?: number | null;
  thresholds?: number | null;
}

export type WindowCause = 'thermal-missing' | 'thermal' | 'health' | 'artifact-abort'
  | 'no-proof' | 'threshold' | 'load' | 'unmeasured-throughput' | 'allocation' | null;

/** Presentation metadata; it never participates in the window verdict. */
export type CauseKind = 'artifact' | 'tdr' | 'whea' | 'driver-fault' | 'threshold'
  | 'unmeasured-throughput' | 'load-collapse' | 'clock-loss' | 'early-session-end'
  | 'reach-shortfall' | 'allocation-incomplete' | 'other';
export interface RowCause { kind: CauseKind; text?: string }
const CAUSE_ORDER: Record<CauseKind, number> = {
  artifact: 0, tdr: 1, whea: 2, 'driver-fault': 3, threshold: 4,
  'unmeasured-throughput': 5, 'load-collapse': 6, 'clock-loss': 7,
  'early-session-end': 8, 'reach-shortfall': 9, 'allocation-incomplete': 10, other: 11,
};
const CAUSE_TEXT: Record<CauseKind, string> = {
  artifact: 'artifact error', tdr: 'TDR/device removed', whea: 'WHEA error',
  'driver-fault': 'Display driver fault', threshold: 'threshold breach',
  'unmeasured-throughput': 'throughput unmeasured', 'load-collapse': 'workload not stressing GPU',
  'clock-loss': 'clock lost beyond noise band', 'early-session-end': 'session ended early',
  'reach-shortfall': 'clock reach shortfall', 'allocation-incomplete': 'allocation target not reached',
  other: 'cause unavailable',
};

export function formatRowFailure(
  stage: string, state: 'failed' | 'unverified', causes: readonly RowCause[], rawDetail: string,
): { text: string; detail: string } {
  const unique = new Map<string, RowCause>();
  for (const cause of causes) unique.set(cause.kind + '\\0' + (cause.text ?? ''), cause);
  const sorted = [...unique.values()].sort((a, b) => CAUSE_ORDER[a.kind] - CAUSE_ORDER[b.kind] || (a.text ?? '').localeCompare(b.text ?? ''));
  if (!sorted.length) sorted.push({ kind: 'other' });
  const descriptions = sorted.map((cause) => cause.text
    ?? (cause.kind === 'other' ? rawDetail.split(/\r?\n/, 1)[0].trim() || CAUSE_TEXT.other : CAUSE_TEXT[cause.kind]));
  const suffix = sorted.length > 1 ? ' (+' + (sorted.length - 1) + ')' : '';
  const prefix = stage + (state === 'failed' ? ' Failed: ' : ' Unverified: ');
  const primary = descriptions[0].replace(/[.]+$/, '');
  const available = Math.max(1, 120 - prefix.length - suffix.length - 1);
  const visible = primary.length > available ? primary.slice(0, Math.max(0, available - 1)).trimEnd() + '…' : primary;
  return { text: prefix + visible + suffix + '.', detail: descriptions.join(' · ') + (rawDetail ? '\n' + rawDetail : '') };
}

/** Hard cap for any Auto Tuning text shown in the modal body (CD2). */
export const AUTO_TUNING_SUMMARY_MAX = 120;

/**
 * Visible summary for dynamic/host/driver text in the Auto Tuning modal:
 * at most AUTO_TUNING_SUMMARY_MAX chars, marked with an ellipsis when cut.
 * The full verbatim text stays available through the caller's Details
 * disclosure (or the toast Copy-diagnostics path); never truncated at the
 * source, only at render. When the text carries diagnostic detail on
 * following lines (e.g. a driver payload after the short first line), the
 * summary is that first line alone — payload lines never leak into the
 * visible summary, and callers keep the full text as their detail.
 */
export function formatAutoTuningSummary(text: unknown, max: number = AUTO_TUNING_SUMMARY_MAX): string {
  const value = typeof text === 'string' ? text : text == null ? '' : String(text);
  const firstLine = value.split(/\r?\n/, 1)[0];
  if (firstLine.length <= max) return firstLine;
  return firstLine.slice(0, Math.max(0, max - 1)).trimEnd() + '…';
}

export interface WindowInput {
  before: WindowCounters;
  after: WindowCounters;
  tempC: number | null;
  temperatureLimitC: number;
  stress: { uniqueBytes: number | null; elapsedMs: number | null; publishedBytesPerSec: number | null };
  allocationComplete: boolean | null;
  terminalAbortReason: string | null;
}

export type WindowInputContext = Omit<WindowInput, 'before' | 'after' | 'stress'> & {
  baseBytes: number | null | undefined; latestBytes: number | null | undefined;
  elapsedMs: number | null; publishedBytesPerSec: number | null;
};

/** Normalize counter snapshots once, identically for both callers. */
export function buildWindowInput(before: WindowCounters, after: WindowCounters, context: WindowInputContext): WindowInput {
  const number = (value: number | null | undefined): number => Number.isFinite(value) ? Number(value) : 0;
  const counters = (value: WindowCounters): WindowCounters => ({
    samples: number(value.samples), checks: number(value.checks), artifactErrors: number(value.artifactErrors),
    tdr: number(value.tdr), whea: number(value.whea), thresholds: number(value.thresholds),
  });
  const finite = (value: number | null | undefined): number | null => Number.isFinite(value) ? Number(value) : null;
  const base = finite(context.baseBytes), latest = finite(context.latestBytes);
  return {
    before: counters(before), after: counters(after), tempC: context.tempC, temperatureLimitC: context.temperatureLimitC,
    stress: { uniqueBytes: base !== null && latest !== null && base >= 0 && latest >= base ? latest - base : null,
      elapsedMs: finite(context.elapsedMs), publishedBytesPerSec: finite(context.publishedBytesPerSec) },
    allocationComplete: context.allocationComplete, terminalAbortReason: context.terminalAbortReason,
  };
}

export function classifyWindow(input: WindowInput): { verdict: 'passed' | 'failed'; cause: WindowCause; allocationFailed: boolean } {
  const delta = (key: keyof WindowCounters): number =>
    Math.max(0, Number(input.after[key] ?? 0) - Number(input.before[key] ?? 0));
  const allocationFailed = input.allocationComplete === false;
  const fail = (cause: WindowCause) => ({ verdict: 'failed' as const, cause, allocationFailed });
  if (input.tempC === null && !input.terminalAbortReason) return fail('thermal-missing');
  if (input.tempC !== null && input.tempC > input.temperatureLimitC) return fail('thermal');
  if (delta('tdr') || delta('artifactErrors') || delta('whea')) return fail('health');
  if (input.terminalAbortReason === 'artifact-error') return fail('artifact-abort');
  if (input.tempC === null) return fail('thermal-missing');
  const stress = autoOcStressEvidence(input.stress);
  if (!stress.measured || stress.bytesPerSec === null) return fail('unmeasured-throughput');
  if (!delta('samples') || !delta('checks')) return fail('no-proof');
  if (delta('thresholds')) return fail('threshold');
  if (stress.collapsed) return fail('load');
  if (allocationFailed) return fail('allocation');
  return { verdict: 'passed', cause: null, allocationFailed };
}
