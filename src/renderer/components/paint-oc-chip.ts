// Arc Power - the shared per-card OC chip painter (the DOM half of the M9
// chip state machine in pure/chip.ts, which stays DOM-free and owns the
// STATE; this module owns only the painting of an already-computed state).
//
// Every caller computes its own ChipState - driver normalization,
// capability gates, and the Last-sent / managed-unsent / endurance /
// VF-curve special decisions stay at the callers - and then paints through
// paintOcChip:
//   - applied: the status chip is shown (green, its label) and the per-card
//     Apply button is hidden;
//   - dirty:   the status chip is hidden with its text and chip-ok class
//     cleared (no stale green survives leaving 'applied'), and the Apply
//     button is shown;
//   - none:    both the status chip and the Apply button are hidden.
//
// Location: components/, per repo convention - pure/ is DOM-free (its
// modules are unit-tested headlessly), while components/ owns DOM
// construction and painting (device-select, dropdown, ...).

import type { ChipState } from '../pure/chip.ts';

export interface PaintOcChipOptions {
  /** Status-chip text for the applied state (default 'Applied'; the
   *  Graphics display color cards pass 'Last sent'). */
  appliedLabel?: string;
  /** Force the status chip hidden even when applied (an igcl-managed
   *  color default Arc Power has not sent yet). The text and classes still
   *  reflect the state, exactly as the previous inline painters did. */
  hideChip?: boolean;
  /** Per-card Apply button label, set only while the button is shown
   *  (dirty) - e.g. 'Apply Arc Power settings' for a managed display
   *  color default. Omit to leave the button label untouched. */
  applyLabel?: string;
}

/**
 * Paint one card's status chip plus its per-card Apply button from the
 * computed chip state. A null apply button (a card without one) paints
 * only the chip.
 */
export function paintOcChip(
  chip: HTMLElement,
  applyButton: HTMLElement | null,
  state: ChipState,
  options: PaintOcChipOptions = {},
): void {
  chip.hidden = options.hideChip === true || state !== 'applied';
  if (state === 'applied') {
    chip.textContent = options.appliedLabel ?? 'Applied';
    chip.className = 'chip oc-chip-status chip-ok';
  } else {
    // Leaving 'applied' resets text + className: the hidden ('none') and
    // button ('dirty') states never carry a stale chip-ok (green) class.
    chip.textContent = '';
    chip.className = 'chip oc-chip-status';
  }
  if (applyButton) {
    applyButton.hidden = state !== 'dirty';
    if (state === 'dirty' && options.applyLabel !== undefined) {
      applyButton.textContent = options.applyLabel;
    }
  }
}
