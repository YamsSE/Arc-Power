// Arc Power - compact numeric stepper.
//
// One reusable control for the overlay editor's gap and offset fields. It is
// a text input with a visible unit suffix (never a raw input[type=number]):
//   - typed values are clamped to the real bound;
//   - blur on an empty/invalid field restores the previous value, not 0;
//   - Arrow keys step, Shift multiplies, PageUp/PageDown jump, Home/End clamp;
//   - the grip scrubs by dragging.
// The host receives onInput for live preview and onChange for commits, so a
// value edit never has to repaint the editor.

import { el } from '../dom.ts';
import { clampStepperValue, parseStepperText, stepperCommand } from '../pure/stepper.ts';

export interface NumberStepperOptions {
  value: number;
  min: number;
  max: number;
  step?: number;
  label: string;
  unit?: string;
  className?: string;
  dataset?: Record<string, string>;
  /** Live value (typing/drag) - update the preview only. */
  onInput?: (value: number) => void;
  /** Committed value (blur/Enter/key step/button/drag end). */
  onChange?: (value: number) => void;
}

export interface NumberStepper {
  element: HTMLElement;
  readonly value: number;
  setValue: (value: number, emit?: boolean) => void;
  setDisabled: (disabled: boolean) => void;
  focus: () => void;
}

export function createNumberStepper(options: NumberStepperOptions): NumberStepper {
  const step = Number.isFinite(options.step) && (options.step ?? 0) > 0 ? options.step! : 1;
  let lastValid = clampStepperValue(options.value, options.min, options.max);

  const root = el('div', {
    class: `overlay-stepper${options.className ? ` ${options.className}` : ''}`,
    role: 'group',
    'aria-label': options.label,
    dataset: options.dataset,
  });
  const grip = el('span', {
    class: 'overlay-stepper-grip',
    'aria-hidden': 'true',
    title: 'Drag to adjust',
    text: '⋮⋮',
  });
  const input = el('input', {
    type: 'text',
    inputmode: 'numeric',
    class: 'overlay-stepper-input',
    role: 'spinbutton',
    'aria-label': options.label,
    'aria-valuemin': String(options.min),
    'aria-valuemax': String(options.max),
    value: String(lastValid),
  }) as HTMLInputElement;
  const unit = el('span', { class: 'overlay-stepper-unit', text: options.unit ?? '', 'aria-hidden': 'true' });

  const syncAria = (): void => {
    input.setAttribute('aria-valuenow', String(lastValid));
    input.setAttribute('aria-valuetext', `${lastValid}${options.unit ?? ''}`);
  };

  const paint = (value: number): void => {
    lastValid = value;
    input.value = String(value);
    syncAria();
  };

  const apply = (value: number, commit: boolean): void => {
    const clamped = clampStepperValue(value, options.min, options.max);
    const changed = clamped !== lastValid;
    paint(clamped);
    if (changed) options.onInput?.(clamped);
    if (commit) options.onChange?.(clamped);
  };

  const commitText = (): void => {
    const parsed = parseStepperText(input.value);
    if (parsed === null) {
      paint(lastValid);
      return;
    }
    apply(parsed, true);
  };

  input.addEventListener('input', () => {
    const parsed = parseStepperText(input.value);
    if (parsed === null) return;
    const clamped = clampStepperValue(parsed, options.min, options.max);
    const changed = clamped !== lastValid;
    lastValid = clamped;
    syncAria();
    // Keep the user's text while they type; the live preview uses the clamp.
    if (changed) options.onInput?.(clamped);
  });
  input.addEventListener('change', commitText);
  input.addEventListener('blur', () => {
    const parsed = parseStepperText(input.value);
    if (parsed === null) {
      paint(lastValid);
      return;
    }
    if (parsed !== lastValid) apply(parsed, true);
    else paint(lastValid);
  });
  input.addEventListener('keydown', (event: KeyboardEvent) => {
    if (event.key === 'Enter') {
      event.preventDefault();
      commitText();
      return;
    }
    if (event.key === 'Escape') {
      event.preventDefault();
      paint(lastValid);
      return;
    }
    if (event.key === 'Home' || event.key === 'End') {
      event.preventDefault();
      apply(event.key === 'Home' ? options.min : options.max, true);
      return;
    }
    const command = stepperCommand(event.key, { shiftKey: event.shiftKey }, step);
    if (!command) return;
    event.preventDefault();
    apply(lastValid + command.value, true);
  });

  // Drag-to-scrub: one step per 4 px of vertical travel. Pointer capture
  // keeps the gesture alive outside the grip.
  grip.addEventListener('pointerdown', (event: PointerEvent) => {
    if (event.button !== 0) return;
    event.preventDefault();
    const originY = event.clientY;
    const originValue = lastValid;
    let committed = false;
    grip.setPointerCapture(event.pointerId);
    root.classList.add('scrubbing');
    const move = (moveEvent: PointerEvent): void => {
      const deltaSteps = Math.round((originY - moveEvent.clientY) / 4);
      const next = clampStepperValue(originValue + deltaSteps * step, options.min, options.max);
      if (next === lastValid) return;
      paint(next);
      options.onInput?.(next);
      committed = true;
    };
    const finish = (): void => {
      grip.removeEventListener('pointermove', move);
      grip.removeEventListener('pointerup', finish);
      grip.removeEventListener('pointercancel', finish);
      root.classList.remove('scrubbing');
      if (committed) options.onChange?.(lastValid);
    };
    grip.addEventListener('pointermove', move);
    grip.addEventListener('pointerup', finish);
    grip.addEventListener('pointercancel', finish);
  });

  root.append(grip, input, unit);
  paint(lastValid);

  return {
    element: root,
    get value() { return lastValid; },
    setValue: (value, emit = false) => {
      const clamped = clampStepperValue(value, options.min, options.max);
      if (clamped === lastValid) return;
      paint(clamped);
      if (emit) options.onChange?.(clamped);
    },
    setDisabled: (disabled) => {
      root.classList.toggle('is-disabled', disabled);
      input.disabled = disabled;
      grip.setAttribute('aria-disabled', disabled ? 'true' : 'false');
    },
    focus: () => input.focus(),
  };
}
