// Numeric stepper policy (pure, DOM-free).
//
// The editor's gap/offset inputs share one stepper. These helpers own the
// clamping, text parsing, and keyboard policy so the component stays a thin
// DOM wrapper and the behaviour is unit-tested.

export interface StepperCommand {
  kind: 'set' | 'delta';
  value: number;
}

export const STEPPER_ARROW = 1;
export const STEPPER_SHIFT_MULTIPLIER = 5;
export const STEPPER_PAGE_MULTIPLIER = 10;

/** Clamp a finite number into an inclusive integer range. */
export function clampStepperValue(value: number, min: number, max: number): number {
  if (!Number.isFinite(value)) return min;
  const low = Math.min(min, max);
  const high = Math.max(min, max);
  return Math.min(high, Math.max(low, Math.round(value)));
}

/**
 * Parse an input's text. Empty or malformed text returns null so the caller
 * can restore the previous value instead of committing a fake 0.
 */
export function parseStepperText(text: string): number | null {
  const trimmed = String(text ?? '').trim();
  if (!/^[+-]?\d+$/.test(trimmed)) return null;
  const value = Number(trimmed);
  return Number.isFinite(value) ? value : null;
}

/** Resolve a keyboard event to a stepper command, or null when unhandled. */
export function stepperCommand(
  key: string,
  modifiers: { shiftKey?: boolean } = {},
  step = 1,
): StepperCommand | null {
  const base = Number.isFinite(step) && step > 0 ? step : 1;
  const scaled = modifiers.shiftKey === true ? base * STEPPER_SHIFT_MULTIPLIER : base;
  switch (key) {
    case 'ArrowUp':
    case 'ArrowRight':
      return { kind: 'delta', value: scaled };
    case 'ArrowDown':
    case 'ArrowLeft':
      return { kind: 'delta', value: -scaled };
    case 'PageUp':
      return { kind: 'delta', value: base * STEPPER_PAGE_MULTIPLIER };
    case 'PageDown':
      return { kind: 'delta', value: -base * STEPPER_PAGE_MULTIPLIER };
    default:
      return null;
  }
}
