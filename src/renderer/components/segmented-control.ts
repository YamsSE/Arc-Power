// Arc Power - reusable segmented control.
//
// The overlay editor uses it for the renderer picker and row alignment. Every
// button exposes aria-pressed so assistive tech sees the selected state, and
// the existing .oc-mode-toggle/.oc-mode-btn styles provide the app's compact
// pill look without a new type scale.

import { el } from '../dom.ts';

export interface SegmentedOption<T extends string> {
  value: T;
  label: string;
  title?: string;
  /** Optional inline icon rendered before the label. */
  icon?: Node | null;
  disabled?: boolean;
}

export interface SegmentedControl<T extends string> {
  element: HTMLElement;
  readonly value: T;
  setValue: (next: T) => void;
  setDisabled: (disabled: boolean) => void;
}

export function createSegmentedControl<T extends string>(options: {
  value: T;
  options: readonly SegmentedOption<T>[];
  ariaLabel: string;
  className?: string;
  onChange?: (value: T) => void;
}): SegmentedControl<T> {
  let value = options.value;
  let disabled = false;
  const buttons = new Map<T, HTMLButtonElement>();
  const root = el('div', {
    class: `oc-mode-toggle overlay-segmented${options.className ? ` ${options.className}` : ''}`,
    role: 'group',
    'aria-label': options.ariaLabel,
  });

  const sync = (): void => {
    for (const [key, button] of buttons) {
      const active = key === value;
      button.classList.toggle('active', active);
      button.setAttribute('aria-pressed', active ? 'true' : 'false');
      button.disabled = disabled || options.options.find((option) => option.value === key)?.disabled === true;
    }
  };

  for (const option of options.options) {
    const button = el('button', {
      type: 'button',
      class: 'oc-mode-btn overlay-segmented-btn',
      dataset: { value: option.value },
      'aria-label': option.title ?? option.label,
      title: option.title ?? option.label,
      disabled: option.disabled === true,
    }, [
      option.icon ?? null,
      el('span', { class: 'overlay-segmented-label', text: option.label }),
    ]);
    button.addEventListener('click', () => {
      if (disabled || option.disabled === true || option.value === value) return;
      value = option.value;
      sync();
      options.onChange?.(value);
    });
    buttons.set(option.value, button);
    root.append(button);
  }
  sync();

  return {
    element: root,
    get value() { return value; },
    setValue: (next) => { value = next; sync(); },
    setDisabled: (next) => { disabled = next; sync(); },
  };
}

/** A three-bars alignment glyph, drawn with CSS-filled SVG geometry. */
export function alignmentIcon(align: 'left' | 'center' | 'right'): SVGSVGElement {
  const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
  svg.setAttribute('viewBox', '0 0 16 16');
  svg.setAttribute('aria-hidden', 'true');
  svg.classList.add('overlay-align-icon');
  const bars = align === 'left'
    ? [[2, 12], [2, 8], [2, 10]]
    : align === 'right'
      ? [[4, 12], [8, 8], [6, 10]]
      : [[4, 8], [2, 12], [3, 10]];
  bars.forEach(([x, width], index) => {
    const rect = document.createElementNS('http://www.w3.org/2000/svg', 'rect');
    rect.setAttribute('x', String(x));
    rect.setAttribute('y', String(2 + index * 4));
    rect.setAttribute('width', String(width));
    rect.setAttribute('height', '2');
    rect.setAttribute('rx', '0.5');
    svg.append(rect);
  });
  return svg;
}
