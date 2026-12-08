// Overlay capability presentation notes.
//
// The state table is the authority; this module only supplies the short,
// user-facing reason shown next to a control that the selected renderer
// cannot honour. It deliberately does not branch on a renderer name anywhere
// else in the editor.

import { overlayCapability, type OverlayCapability } from './overlay-capabilities.ts';
import type { OverlayRenderer } from './overlay.ts';

export const OVERLAY_CAPABILITY_REASONS: Record<OverlayRenderer, Partial<Record<OverlayCapability, string>>> = {
  rtss: {
    'metric-order': 'RTSS publishes each line in a fixed order.',
    'row-label': 'RTSS fixes its row labels.',
    grouping: 'RTSS draws one flat block: order and visibility apply, alignment and spacing do not.',
    'row-align': 'RTSS line alignment is fixed.',
    'row-gap': 'RTSS has no spacing control between lines.',
    'row-offset': 'RTSS anchors the whole OSD; single lines cannot move.',
  },
  arcpower: {
    'metric-order': "Stats inside a section keep the renderer's fixed field order.",
  },
};

/** The short reason for a non-applied control, or null for an applied one. */
export function overlayCapabilityReason(renderer: unknown, capability: OverlayCapability): string | null {
  if (renderer !== 'rtss' && renderer !== 'arcpower') return null;
  return OVERLAY_CAPABILITY_REASONS[renderer][capability] ?? null;
}

/** True only when the renderer can honour the capability. */
export function overlayCapabilityApplies(renderer: unknown, capability: OverlayCapability): boolean {
  return overlayCapability(renderer, capability) === 'applied';
}
