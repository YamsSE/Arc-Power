// DOM applier for the resolved Arc Power presentation. Kept beside the
// editor components because it touches an element; the resolver itself is
// DOM-free and unit-tested in pure/arcpower-presentation.ts.

import type { ArcPowerPresentation } from '../pure/arcpower-presentation.ts';

export function applyArcPowerPresentation(element: HTMLElement, presentation: ArcPowerPresentation): void {
  for (const [name, value] of Object.entries(presentation.cssVars)) {
    element.style.setProperty(name, value);
  }
  element.dataset.arcpowerTheme = presentation.theme;
  element.dataset.arcpowerBg = presentation.backgroundEnabled ? 'enabled' : 'disabled';
}
