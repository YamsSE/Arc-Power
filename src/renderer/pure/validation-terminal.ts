// Presentation-only mapping for Auto Undervolt validation terminal evidence.
//
// The runner preserves the host's exact terminal state/outcome as optional,
// additive row data. Nothing here participates in a validation decision, gate
// predicate, threshold, restore, journal, storage, or comparison; only the
// displayed failure copy reads these fields.
import { formatRowFailure, type RowCause } from './window-verdict.ts';

/** Exact host terminal values observed for a validation window, when available. */
export interface HostTerminalEvidence {
  state?: unknown;
  outcome?: unknown;
}

export type ValidationTerminalKind = 'passed' | 'completed-non-passing' | 'unverified';

export const VALIDATION_COMPLETED_NON_PASSING_TEXT = 'Validation completed without a passing result';
export const VALIDATION_COMPLETION_UNVERIFIED_TEXT = 'Validation completion not verified';

/** Internal cause texts emitted by coverageVerdict's terminal gate. */
const HOST_VALIDATION_UNFINISHED_CAUSE = 'host validation not finished';
const HOST_VALIDATION_NONPASSING_CAUSE = 'host validation completed without a passing result';

export function classifyValidationTerminal(terminal: HostTerminalEvidence | null | undefined): ValidationTerminalKind {
  if (!terminal || typeof terminal !== 'object') return 'unverified';
  if (terminal.state !== 'completed') return 'unverified';
  if (terminal.outcome === 'passed') return 'passed';
  if (typeof terminal.outcome === 'string' && terminal.outcome.trim().length > 0) return 'completed-non-passing';
  return 'unverified';
}

/** Failure copy for a non-passing validation row; null keeps existing passed wording. */
export function validationTerminalFailureText(terminal: HostTerminalEvidence | null | undefined): string | null {
  const kind = classifyValidationTerminal(terminal);
  if (kind === 'completed-non-passing') return VALIDATION_COMPLETED_NON_PASSING_TEXT;
  if (kind === 'unverified') return VALIDATION_COMPLETION_UNVERIFIED_TEXT;
  return null;
}

export interface ValidationRowFailureInput {
  kind: string;
  label: string;
  state: 'failed' | 'unverified';
  causes?: readonly RowCause[];
  detail: string;
  hostTerminal?: HostTerminalEvidence | null;
  windowEvidence?: { sweep: string; reach: string };
}

/**
 * Format a failed/unverified row for display. Only a validation row carrying
 * the terminal-gate cause is remapped, using the additive hostTerminal fields;
 * every other row and every existing internal string stays untouched.
 */
export function formatValidationRowFailure(row: ValidationRowFailureInput): { text: string; detail: string } {
  const causes = row.causes ?? [];
  const terminalCause = row.kind === 'validation'
    ? causes.find((cause) => cause.kind === 'other' && (cause.text === HOST_VALIDATION_UNFINISHED_CAUSE
      || cause.text === HOST_VALIDATION_NONPASSING_CAUSE))
    : undefined;
  const terminalText = terminalCause ? validationTerminalFailureText(row.hostTerminal) : null;
  if (!terminalCause || terminalText === null) {
    return formatRowFailure(row.label, row.state, causes, row.detail);
  }
  const displayCauses = causes.map((cause) => cause === terminalCause
    ? { ...cause, text: terminalText } : cause);
  const evidence = [
    row.windowEvidence?.sweep ? 'sweep evidence: ' + row.windowEvidence.sweep : '',
    row.windowEvidence?.reach ?? '',
  ].filter((part) => part.length > 0).join(' · ');
  return formatRowFailure(row.label, row.state, displayCauses, evidence);
}
