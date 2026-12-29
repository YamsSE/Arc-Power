// Arc Power - unified overlay metric picker.
//
// One grouped, searchable picker serves both renderers. It reuses the app's
// buildDropdown (group headings + typeahead). Metrics the current GPU cannot
// produce are annotated in the option label and disabled, so they cannot be
// selected silently. Per-stat ordering is never offered here because neither
// renderer exposes it.

import { buildDropdown, type DropdownElement } from './dropdown.ts';
import { OVERLAY_STAT_LABELS } from '../pure/overlay.ts';
import {
  OVERLAY_METRIC_GROUPS,
  overlayMetricAvailability,
  type OverlayGpuAvailability,
} from '../pure/overlay-metric-groups.ts';

export interface MetricPickerOptions {
  /** Stats already present in the target row (omitted from the menu). */
  exclude?: readonly string[];
  ariaLabel: string;
  gpu: OverlayGpuAvailability | null;
  disabled?: boolean;
  className?: string;
  dataset?: Record<string, string>;
  onPick: (stat: string) => void;
}

export interface MetricPicker {
  element: DropdownElement;
  setDisabled: (disabled: boolean) => void;
}

export function createMetricPicker(options: MetricPickerOptions): MetricPicker {
  const excluded = new Set(options.exclude ?? []);
  const menuOptions = [
    { value: '', label: 'Add stat...' },
    ...OVERLAY_METRIC_GROUPS.flatMap((group) => group.stats.map((stat) => {
      const availability = overlayMetricAvailability(stat, options.gpu);
      const base = OVERLAY_STAT_LABELS[stat] ?? stat;
      return {
        value: stat,
        label: availability.available ? base : `${base} - ${availability.reason}`,
        disabled: !availability.available,
        group: group.label,
      };
    })),
  ].filter((option) => option.value === '' || !excluded.has(option.value));

  const dropdown = buildDropdown('', menuOptions, {
    className: `overlay-metric-picker${options.className ? ` ${options.className}` : ''}`,
    ariaLabel: options.ariaLabel,
    title: 'Add a stat',
    disabled: options.disabled === true,
    dataset: options.dataset,
    onChange: (value) => {
      if (!value) return;
      options.onPick(value);
      dropdown.value = '';
    },
  });

  return {
    element: dropdown,
    setDisabled: (disabled) => { dropdown.disabled = disabled; },
  };
}
