// Shared scalar slider control used by Tuning and the saved-profile editor.
//
// The visible control is entirely driven by the pure slider helpers, so both
// surfaces expose the same displayed range, step, snapping and unit
// conversion without sharing live apply state.

import { el } from '../dom.ts';
import { cardSliderRange } from '../pure/settings.ts';
import {
  controlDisplay,
  controlDisplayRange,
  controlValueFromDisplay,
  controlValueToDisplay,
  snapToRange,
} from '../pure/slider.ts';
import type { Capabilities, RangeInfo } from '../types.ts';

export interface ScalarSliderRangeOptions {
  key: string;
  caps: Capabilities;
  value: number;
  ariaLabel?: string;
  onInput: (next: number, rawDisplay: number) => void;
}

export function scalarSliderRange(caps: Capabilities, key: string): RangeInfo | undefined {
  return cardSliderRange(caps, key) ?? caps.ranges[key];
}

/** Create the canonical range input shared by both tuning surfaces. */
export function createScalarSliderRangeInput(options: ScalarSliderRangeOptions): HTMLInputElement {
  const range = scalarSliderRange(options.caps, options.key);
  if (!range) throw new Error(`No range for scalar control ${options.key}`);
  const displayRange = controlDisplayRange(options.key, range, options.caps.deviceName);
  return el('input', {
    type: 'range',
    class: 'oc-slider-input',
    min: displayRange.min,
    max: displayRange.max,
    step: displayRange.step,
    value: snapToRange(controlValueToDisplay(options.value, options.key, range, options.caps.deviceName), displayRange),
    'aria-label': options.ariaLabel ?? options.key,
    oninput: (event: Event) => {
      const rawDisplay = Number((event.target as HTMLInputElement).value);
      const next = snapToRange(controlValueFromDisplay(rawDisplay, options.key, range, options.caps.deviceName), range);
      options.onInput(next, rawDisplay);
    },
  }) as HTMLInputElement;
}

/**
 * Native form validation compares the displayed value against min/step. A
 * fractional capability minimum (e.g. 246.16 with step 1) can therefore block
 * a rounded 247 before the surface's own validated commit runs. Surfaces that
 * display rounded values opt out with step="any"; range/min/max and the
 * snapToRange commit stay intact.
 */
export function scalarNumberInputStep(displayRange: Pick<RangeInfo, 'step'>, anyStep = false): string {
  return anyStep ? 'any' : String(displayRange.step);
}

/** Create the matching numeric field (same display units as the range). */
export function createScalarNumberInput(options: Omit<ScalarSliderRangeOptions, 'onInput'> & {
  onCommit: (next: number) => void;
  anyStep?: boolean;
}): HTMLInputElement {
  const range = scalarSliderRange(options.caps, options.key);
  if (!range) throw new Error(`No range for scalar control ${options.key}`);
  const display = controlDisplay(options.key, range, options.caps.deviceName);
  const displayRange = controlDisplayRange(options.key, range, options.caps.deviceName);
  return el('input', {
    type: 'number',
    class: 'oc-value-input',
    min: String(displayRange.min),
    max: String(displayRange.max),
    step: scalarNumberInputStep(displayRange, options.anyStep),
    value: String(Number(controlValueToDisplay(options.value, options.key, range, options.caps.deviceName).toFixed(display.decimals))),
    'aria-label': options.ariaLabel ?? `${options.key} value`,
    onchange: (event: Event) => {
      const rawDisplay = Number((event.target as HTMLInputElement).value);
      if (!Number.isFinite(rawDisplay)) return;
      options.onCommit(snapToRange(controlValueFromDisplay(rawDisplay, options.key, range, options.caps.deviceName), range));
    },
  }) as HTMLInputElement;
}

export function scalarDisplayUnit(caps: Capabilities, key: string): string {
  const range = scalarSliderRange(caps, key);
  if (!range) return '';
  const display = controlDisplay(key, range, caps.deviceName);
  return display.units === 'C' ? '°C' : display.units;
}
