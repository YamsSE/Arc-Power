// PCIe link formatting and identity join (pure, DOM-free).
//
// The link comes from OS devnode properties on the sysinfo videoControllers
// rows. Current and maximum are separate values: the maximum appears only in
// the tooltip and only when the backend could verify it. The shown current
// value is the last system-info snapshot, not an instantaneous read.
import type { VideoControllerInfo } from '../types.ts';

/** One controller's negotiated PCIe link (current and optional maximum). */
export interface PcieLinkInfo {
  currentSpeed?: number | null;
  currentWidth?: number | null;
  maxSpeed?: number | null;
  maxWidth?: number | null;
  /** Where the link was observed: 'endpoint' (the GPU itself) or 'parent'. */
  source?: string | null;
  /** True only when the GPU endpoint itself reported the link. */
  endpoint?: boolean | null;
  /** Neutral backend category when the link could not be selected. */
  reason?: string | null;
}

export interface PcieIdentitySource {
  deviceKey?: string | null;
  deviceKeys?: string[] | null;
  pnpDeviceId?: string | null;
  pciVendorId?: unknown;
  pciDeviceId?: unknown;
  bdf?: { bus?: unknown; device?: unknown; function?: unknown } | null;
  osController?: { pnpDeviceId?: string | null } | null;
}

/** Why a lookup produced (or did not produce) a link. */
export type PcieLookupReason =
  | 'matched' | 'no-controller' | 'ambiguous' | 'no-link'
  | 'max-only' | 'unconfirmed-gen1x1' | 'invalid';

export interface PcieLookup {
  link: PcieLinkInfo | null;
  reason: PcieLookupReason;
}

const LINK_WIDTHS = [1, 2, 4, 8, 12, 16, 32];

function validSpeed(speed: number): boolean {
  return Number.isInteger(speed) && speed >= 1 && speed <= 6;
}

function validWidth(width: number): boolean {
  return Number.isInteger(width) && LINK_WIDTHS.includes(width);
}

/**
 * Re-validate the payload (it crosses the bridge, so it is untrusted here).
 * Current speed/width are required; the maximum is kept only when it is
 * valid and not below the current link. The unpopulated 1/1/1/1 block is
 * not a link.
 */
export function validPcieLink(value: PcieLinkInfo | null | undefined): {
  currentSpeed: number; currentWidth: number; maxSpeed: number | null; maxWidth: number | null;
} | null {
  if (!value || typeof value !== 'object') return null;
  const currentSpeed = Number(value.currentSpeed);
  const currentWidth = Number(value.currentWidth);
  if (!validSpeed(currentSpeed) || !validWidth(currentWidth)) return null;
  const maxSpeed = Number(value.maxSpeed);
  const maxWidth = Number(value.maxWidth);
  const maxValid = validSpeed(maxSpeed) && validWidth(maxWidth)
    && (maxSpeed > currentSpeed || (maxSpeed === currentSpeed && maxWidth >= currentWidth));
  // A raw 1.0 x1 link is also the unpopulated default block. Keep it only
  // when a validated higher maximum corroborates that a real link exists.
  if (currentSpeed === 1 && currentWidth === 1 && !(maxValid && (maxSpeed > 1 || maxWidth > 1))) return null;
  return {
    currentSpeed, currentWidth,
    maxSpeed: maxValid ? maxSpeed : null,
    maxWidth: maxValid ? maxWidth : null,
  };
}

/** "@ PCIe 4.0 x8" for a valid link, otherwise null. */
export function formatPcieLink(value: PcieLinkInfo | null | undefined): string | null {
  const link = validPcieLink(value);
  return link ? '@ PCIe ' + link.currentSpeed.toFixed(1) + ' x' + link.currentWidth : null;
}

/**
 * Tooltip: the current snapshot, the verified maximum when present (from the
 * same source), an explicit source when the link came from an ancestor, and
 * the idle caveat. No live polling is implied.
 */
export function pcieLinkTooltip(value: PcieLinkInfo | null | undefined): string | null {
  const link = validPcieLink(value);
  if (!link) return null;
  const endpoint = value?.endpoint !== false;
  const source = typeof value?.source === 'string' && value.source ? value.source : 'parent';
  const attribution = endpoint ? '' : ' reported by ' + source + ' (ancestor link may differ from the GPU endpoint)';
  const current = 'Current: PCIe ' + link.currentSpeed.toFixed(1) + ' x' + link.currentWidth + attribution;
  const max = link.maxSpeed !== null && link.maxWidth !== null
    ? '; max: PCIe ' + link.maxSpeed.toFixed(1) + ' x' + link.maxWidth + (endpoint ? '' : ' (same source)')
    : '';
  return current + max + '. Last system-info snapshot; the link may downtrain at idle and is not polled live.';
}

/** Neutral, user-facing explanation for a missing link. It never asserts a cause. */
export function pcieUnknownText(reason: PcieLookupReason): string {
  switch (reason) {
    case 'no-controller':
      return 'PCIe link information is unavailable: no matching display controller was found for this GPU.';
    case 'ambiguous':
      return 'PCIe link information is ambiguous: more than one display controller matches this GPU.';
    case 'max-only':
      return 'Only the maximum PCIe link was reported; the current link is unknown.';
    case 'unconfirmed-gen1x1':
      return 'The reported PCIe link is an unconfirmed Gen1 x1 and was not shown.';
    case 'invalid':
      return 'The reported PCIe link values were invalid and were not shown.';
    default:
      return 'The system did not report a usable PCIe link for this GPU.';
  }
}

function nonEmpty(value: unknown): string | null {
  return typeof value === 'string' && value.trim() ? value.trim() : null;
}

function hex4(value: unknown): string | null {
  if (typeof value === 'number' && Number.isInteger(value) && value >= 0 && value <= 0xffff) {
    return value.toString(16).padStart(4, '0');
  }
  const text = typeof value === 'string' ? value.trim().replace(/^0x/i, '') : '';
  return /^[0-9a-f]{1,8}$/i.test(text) ? text.slice(-4).padStart(4, '0').toLowerCase() : null;
}

/** PNP identity normalized the same way on both sides (case and pnp: prefix). */
function pnpKey(value: unknown): string | null {
  const text = nonEmpty(value);
  if (!text) return null;
  const stripped = text.replace(/^pnp:/i, '').trim().toUpperCase();
  return stripped || null;
}

function pciPair(value: { pnpDeviceId?: string | null; pciVendorId?: unknown; pciDeviceId?: unknown }): string | null {
  const pnp = nonEmpty(value.pnpDeviceId) ?? '';
  const vendor = pnp.match(/(?:^|[\\|&])VEN_([0-9A-F]{4})/i)?.[1] ?? hex4(value.pciVendorId);
  const device = pnp.match(/(?:^|[\\|&])DEV_([0-9A-F]{4})/i)?.[1] ?? hex4(value.pciDeviceId);
  return vendor && device ? vendor.toLowerCase() + ':' + device.toLowerCase() : null;
}

function bdfIdentity(value: unknown): string | null {
  if (typeof value === 'string') {
    const location = value.trim().match(/\bbus\s*(\d+)\s*,?\s*device\s*(\d+)\s*,?\s*function\s*(\d+)/i);
    if (!location) return null;
    const [bus, device, fn] = [Number(location[1]), Number(location[2]), Number(location[3])];
    return bus === 0 && device === 0 && fn === 0 ? null : bus + ':' + device + '.' + fn;
  }
  if (value && typeof value === 'object') {
    const raw = value as { bus?: unknown; device?: unknown; function?: unknown };
    const [bus, device, fn] = [Number(raw.bus), Number(raw.device), Number(raw.function ?? 0)];
    if (![bus, device, fn].every(Number.isInteger)) return null;
    if (bus < 0 || bus > 0xff || device < 0 || device > 0x1f || fn < 0 || fn > 7) return null;
    return bus === 0 && device === 0 && fn === 0 ? null : bus + ':' + device + '.' + fn;
  }
  return null;
}

/**
 * Resolve the link of the ONE controller that provably belongs to this adapter.
 *
 * Three exact identities are tried in order - all device key aliases
 * (including pnp: forms), PNP id, PCI vendor:device pair plus location - and a
 * strategy only applies when its identity is unique on both sides. A unique
 * match owns the answer even when it has no link; only a strategy with no
 * match may fall through to a weaker one. Array order is never identity.
 */
export function pcieLinkLookupForIdentity(
  device: PcieIdentitySource | null | undefined,
  controllers: VideoControllerInfo[] | null | undefined,
): PcieLookup {
  if (!device || !Array.isArray(controllers) || controllers.length === 0) {
    return { link: null, reason: 'no-controller' };
  }
  const strategies: Array<[string[], (controller: VideoControllerInfo) => string[]]> = [
    [
      [device.deviceKey, ...(device.deviceKeys ?? [])]
        .filter((key): key is string => nonEmpty(key) !== null && !/^pnp:/i.test(key!.trim()))
        .map((key) => key.trim().toLowerCase()),
      (controller) => [controller.deviceKey].filter((key): key is string => nonEmpty(key) !== null)
        .map((key) => key!.trim().toLowerCase()),
    ],
    [
      // pnp: aliases are PNP identities, normalized like the controller's id.
      [pnpKey(device.pnpDeviceId), pnpKey(device.osController?.pnpDeviceId),
        ...(device.deviceKeys ?? []).filter((key) => /^pnp:/i.test(key?.trim() ?? '')).map(pnpKey)]
        .filter((key): key is string => key !== null),
      (controller) => [pnpKey(controller.pnpDeviceId)].filter((key): key is string => key !== null),
    ],
    [
      (() => { const pair = pciPair({ pciVendorId: device.pciVendorId, pciDeviceId: device.pciDeviceId });
        const bdf = bdfIdentity(device.bdf); return pair && bdf ? [pair + '@' + bdf] : []; })(),
      (controller) => { const pair = pciPair(controller);
        const bdf = bdfIdentity(controller.locationInfo); return pair && bdf ? [pair + '@' + bdf] : []; },
    ],
  ];
  for (const [deviceKeys, controllerKeys] of strategies) {
    const wanted = new Set(deviceKeys);
    if (wanted.size === 0) continue;
    const identities = controllers.map((controller) => [...new Set(controllerKeys(controller))]);
    const matches = identities.map((keys, index) => ({ index, keys }))
      .filter((entry) => entry.keys.some((key) => wanted.has(key)));
    if (matches.length === 0) continue;
    // Ambiguous on either side: never fall through to a weaker strategy.
    if (matches.length > 1 || matches[0].keys.length !== 1) return { link: null, reason: 'ambiguous' };
    const controller = controllers[matches[0].index];
    // Canonical nested payload wins. A legacy top-level pcieReason is read-only
    // tolerance for version skew; the backend never emits it.
    const reported = controller.pcie
      ?? (typeof controller.pcieReason === 'string' && controller.pcieReason
        ? { reason: controller.pcieReason } : null);
    if (reported?.reason === 'invalid-type-or-size') return { link: null, reason: 'invalid' };
    if (reported?.reason === 'uncorroborated-gen1x1') return { link: null, reason: 'unconfirmed-gen1x1' };
    if (reported?.reason === 'max-only') return { link: null, reason: 'max-only' };
    if (validPcieLink(reported)) return { link: reported!, reason: 'matched' };
    const maxOnly = Number(reported?.maxSpeed) >= 1 && Number(reported?.maxWidth) >= 1;
    return { link: null, reason: maxOnly ? 'max-only' : 'no-link' };
  }
  return { link: null, reason: 'no-controller' };
}

/** Compatibility wrapper: the matched link, or null. */
export function pcieLinkForIdentity(
  device: PcieIdentitySource | null | undefined,
  controllers: VideoControllerInfo[] | null | undefined,
): PcieLinkInfo | null {
  return pcieLinkLookupForIdentity(device, controllers).link;
}
