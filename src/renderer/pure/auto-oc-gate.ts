// Auto Tuning gate decisions (pure, DOM-free).
//
// Visibility deliberately ignores the build kind: the Tuning Controls entry
// renders in release, debug and mock hosts. The native `auto-oc-gate` payload
// only decides whether a LIVE staged sweep may run (elevation on a real host);
// a mock host is a labelled, write-free preview.
//
// The MODEL gate is separate and renderer-owned: Auto Tuning is offered only
// on Intel Arc B570 and B580. Every other family (Alchemist, Arc Pro B50, a
// future Battlemage SKU) is explained, never silently hidden.
import type { AutoOcGate } from '../types.ts';

/** The only adapter models Auto Tuning is offered for. */
export type AutoTuningModel = 'B570' | 'B580';

/** Shown instead of the entry on any other GPU family (never a silent hide). */
export const AUTO_TUNING_UNSUPPORTED_NOTE =
  'Auto Tuning is available on Intel Arc B570 and B580 graphics only.';

/** The PCI device ids verified in this repo for the supported models. The
 *  B580 fixture (mock/featuresets/b580.json) and the backend's zero-extended
 *  `0x0000e20b` format are the source; a B570 id is not recorded anywhere in
 *  the tree, so that model is recognized by its adapter name only. */
const AUTO_TUNING_PCI_IDS: Record<string, AutoTuningModel> = { e20b: 'B580' };

/** The trailing four hex digits of a PCI device id (same rule as the
 *  main-process / rebar identity helpers). */
function pciDeviceId4(value: unknown): string {
  if (typeof value === 'string' || typeof value === 'number') {
    const text = typeof value === 'number' && Number.isFinite(value)
      ? Math.trunc(value).toString(16)
      : String(value).trim().replace(/^0x/i, '').replace(/^.*&/, '');
    if (!/^[0-9a-f]{1,8}$/i.test(text)) return '';
    return text.toLowerCase().padStart(4, '0').slice(-4);
  }
  if (!value || typeof value !== 'object') return '';
  const metadata = value as { pciDeviceId?: unknown; deviceId?: unknown; osController?: unknown };
  return pciDeviceId4(metadata.pciDeviceId ?? metadata.deviceId) || pciDeviceId4(metadata.osController);
}

/**
 * Resolve the Arc model Auto Tuning supports, or null for every other family.
 *
 * The IGCL adapter name carries the SKU (`Intel(R) Arc(TM) B580 Graphics`), so
 * the legal/vendor tokens are stripped and the model token is matched. When
 * the name is generic, the B580 PCI device id (0xE20B) is the fallback. Any
 * other Battlemage SKU (Arc Pro B50 0xE275, a future B7xx), Alchemist, or a
 * non-Intel adapter resolves null - Auto Tuning is not offered there.
 */
export function autoTuningModelOf(name: unknown, metadata?: unknown): AutoTuningModel | null {
  const text = typeof name === 'string'
    ? name.replace(/\([^)]*\)/g, ' ').replace(/\s+/g, ' ').trim().toLowerCase()
    : '';
  if (/\bb570\b/.test(text)) return 'B570';
  if (/\bb580\b/.test(text)) return 'B580';
  const pciId = pciDeviceId4(metadata);
  return Object.prototype.hasOwnProperty.call(AUTO_TUNING_PCI_IDS, pciId) ? AUTO_TUNING_PCI_IDS[pciId] : null;
}

/** True when this adapter is one of the two Arc models Auto Tuning supports. */
export function autoTuningDeviceSupported(name: unknown, metadata?: unknown): boolean {
  return autoTuningModelOf(name, metadata) !== null;
}

export interface AutoOcRunGateInput {
  /** Mock/preview host: the run is simulated and writes nothing. */
  preview: boolean;
  /** A blocking preflight refusal (unsupported hardware, busy sweep, non-stock ...). */
  refusal: { code: string } | null;
  /** The native gate's `enabled` decision (elevation on a real host). */
  gateEnabled: boolean;
  /** A native apply target was resolved for this adapter. */
  hasTarget: boolean;
}

/** The header entry point is present in every build kind. */
export function autoOcEntryVisible(gate: AutoOcGate | null): boolean {
  return gate !== null;
}

/** Whether the staged sweep's start control is enabled. */
export function autoOcLiveRunAllowed(input: AutoOcRunGateInput): boolean {
  if (input.refusal) return false;
  if (input.preview) return true;
  return input.gateEnabled && input.hasTarget;
}
