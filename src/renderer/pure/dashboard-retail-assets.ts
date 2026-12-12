export interface DashboardRetailAssetInput {
  name: unknown;
  gpuVendor?: unknown;
  pciDeviceId?: unknown;
  integrated?: unknown;
  mobile?: unknown;
  aibVendor?: unknown;
  aibVendorId?: unknown;
  aibModel?: unknown;
}

const ASSET_ROOT = '../assets/dashboard/gpu/';

function textOf(value: unknown): string {
  return typeof value === 'string' ? value.trim().toLowerCase() : '';
}

function numberOf(value: unknown): number | null {
  if (typeof value === 'number' && Number.isFinite(value)) return Math.floor(value);
  if (typeof value === 'string' && /^0x[0-9a-f]+$/i.test(value.trim())) return Number.parseInt(value.trim(), 16);
  return null;
}

function hasModel(model: string, value: string): boolean {
  return new RegExp(`\\b${model}\\b`).test(value);
}

function nvidiaAsset(model: string): string | null {
  const tiers: Array<[string, string]> = [
    ['2080', '2070'],
    ['3080', '3070'],
    ['4080', '4070'],
    ['5080', '5070'],
  ];
  for (const [high, mid] of tiers) {
    if (hasModel(high, model) && new RegExp(`\\brtx\\s+${high}\\b`).test(model)) {
      return `${ASSET_ROOT}nvidia-rtx-${high}-reference.webp`;
    }
    if (hasModel(mid, model) && new RegExp(`\\brtx\\s+${mid}\\b`).test(model)) {
      return `${ASSET_ROOT}nvidia-rtx-${mid}-reference.webp`;
    }
  }
  return null;
}

function isIntelIntegratedModel(model: string): boolean {
  return /\bigpu\b|\b(?:uhd|iris)\b|\bintegrated\b|\bintel graphics\b|\barc(?:\s*\([^)]*\))?\s+graphics\b|\barc\s+b370\b/.test(model);
}

function isExplicitIntelV70(input: DashboardRetailAssetInput): boolean {
  // Keep parenthesized model suffixes: some driver strings report the variant
  // as "Intel Graphics (V70)". Other decoration such as (R)/(TM) cannot
  // match the exact V70 token below.
  const model = textOf(input.name).replace(/\s+/g, ' ').trim();
  const isIntel = textOf(input.gpuVendor) === 'intel' || model.includes('intel') || model.includes('arc') || model.includes('crescent island');
  return isIntel && /\bv70\b/.test(model);
}

function isIntelD270(input: DashboardRetailAssetInput): boolean {
  const name = textOf(input.name).replace(/\s+/g, ' ').trim();
  const model = name.replace(/\([^)]*\)/g, ' ').replace(/\s+/g, ' ').trim();
  const isIntel = textOf(input.gpuVendor) === 'intel' || model.includes('intel') || model.includes('arc') || model.includes('crescent island');
  return isIntel && !isExplicitIntelV70(input)
    && (numberOf(input.pciDeviceId) === 0x674c || /\b(?:d270|crescent island)\b/.test(name));
}

/** RDNA4 RX 9070 XT detection: the Navi 48 XT device id or the driver model string. */
function isAmdRx9070Xt(input: DashboardRetailAssetInput): boolean {
  if (numberOf(input.pciDeviceId) === 0x7550) return true;
  const model = textOf(input.name).replace(/\([^)]*\)/g, ' ').replace(/\s+/g, ' ').trim();
  return /\brx\s*9070\s*xt\b/.test(model);
}

/** Resolve the D270 label when a driver reports only a generic Intel name. */
export function dashboardGpuDisplayName(input: DashboardRetailAssetInput): string {
  const name = typeof input.name === 'string' ? input.name.trim() : '';
  if (isExplicitIntelV70(input)) return name || 'GPU';
  return isIntelD270(input) ? 'Intel GPU D270' : name || 'GPU';
}

/**
 * ASRock ships one dual-fan 2x100 mm shroud across the Arc B570 Challenger and
 * the Arc B580 Challenger, but each card now has its own vendor portrait, so
 * the B580 never borrows the B570 file. The Steel Legend is a different
 * (triple-fan) board and the normal IGCL adapter name
 * (`Intel(R) Arc(TM) B580 Graphics 12GB`) names no SKU, so the B580 portrait
 * requires POSITIVE Challenger evidence instead of assuming the shroud: the
 * adapter name or the decoded subsystem model must say "Challenger" (the
 * user's B580 is SUBSYS_60211849 -> aib.ts 0x6021 -> 'Challenger'). An ASRock
 * B580 that cannot be identified stays on the neutral illustration; the Steel
 * Legend is therefore never assumed (see assets/dashboard/gpu/SOURCES.md).
 */
function isAsrockChallenger(model: string, aibModel: unknown): boolean {
  return /\bchallenger\b/i.test(`${model} ${textOf(aibModel)}`);
}

/** Pure dashboard-only retail portrait selection. It has no Apply or device-routing side effects. */
export function dashboardRetailAssetPath(input: DashboardRetailAssetInput): string | null {
  const model = textOf(input.name);
  const normalizedModel = model.replace(/\([^)]*\)/g, ' ').replace(/\s+/g, ' ').trim();
  const gpuVendor = textOf(input.gpuVendor);
  const aibVendor = textOf(input.aibVendor);
  const aibVendorId = numberOf(input.aibVendorId);
  const isAmd = gpuVendor === 'amd' || gpuVendor === 'ati' || model.includes('amd') || model.includes('radeon');
  const isIntel = gpuVendor === 'intel' || model.includes('intel') || model.includes('arc');
  const isNvidia = gpuVendor === 'nvidia' || model.includes('nvidia') || model.includes('rtx') || model.includes('gtx');

  if (isAmd && input.mobile === true) return `${ASSET_ROOT}amd-radeon-mobile-module.webp`;
  if (isAmd && input.integrated === true) return `${ASSET_ROOT}amd-radeon-igpu-chip.webp`;

  if (isIntel) {
    // V70 is a Crescent Island family variant, but no verified variant art
    // is available. Preserve the driver's explicit model name and use the
    // neutral dashboard illustration instead of mislabeling it as D270.
    if (isExplicitIntelV70(input)) return null;
    // Intel's compute runtime lists 0x674C in the Crescent Island (CRI)
    // family; use the D270 image when the driver exposes only this PCI ID.
    if (isIntelD270(input)) {
      return `${ASSET_ROOT}intel-gpu-d270.webp`;
    }
    // Check the integrated flag before the broad Arc-family fallback. Intel
    // iGPU names can contain "Arc", but they must use the chip portrait.
    if (input.integrated === true || isIntelIntegratedModel(normalizedModel)) {
      return `${ASSET_ROOT}intel-igpu-chip.webp`;
    }
    if (/\barc\s+pro\b|\bpro\s+arc\b/.test(normalizedModel)) {
      if (hasModel('b50', normalizedModel)) return `${ASSET_ROOT}intel-arc-pro-b50.webp`;
      if (hasModel('a60', normalizedModel)) return `${ASSET_ROOT}intel-arc-pro-reference.webp`;
      // An unknown Pro SKU must not be presented as the A60; the caller keeps
      // its generic GPU fallback until a verified model portrait is available.
      return null;
    }
    if (hasModel('a310', model) || hasModel('a380', model)) return `${ASSET_ROOT}intel-arc-a310-a380-reference.webp`;
    if (hasModel('a750', model)) return `${ASSET_ROOT}intel-arc-a750.webp`;
    if (hasModel('a770', model)) return `${ASSET_ROOT}intel-arc-a770.webp`;
    if (hasModel('b570', model)) {
      if (aibVendor === 'acer') return `${ASSET_ROOT}intel-arc-b570-acer.webp`;
      if (aibVendor === 'asrock') return `${ASSET_ROOT}intel-arc-b570-asrock.webp`;
      if (aibVendor === 'sparkle' || aibVendorId === 0x172f) return `${ASSET_ROOT}intel-arc-b570-sparkle.webp`;
      // Do not invent a partner-board portrait when the subsystem vendor is
      // unknown. The existing SVG fallback is intentionally more honest than
      // presenting an unverified reference design as the detected hardware.
      return null;
    }
    if (hasModel('b580', model)) {
      // The B580 Challenger has its own vendor portrait; it is used only on
      // positive evidence that the card IS a Challenger (the name or the
      // decoded subsystem model). An unidentified ASRock B580 keeps the
      // neutral illustration rather than assuming the shroud (see SOURCES.md).
      if (aibVendor === 'asrock') {
        return isAsrockChallenger(model, input.aibModel)
          ? `${ASSET_ROOT}intel-arc-b580-asrock.webp`
          : null;
      }
      return `${ASSET_ROOT}intel-arc-b580.webp`;
    }
    if (/\barc\b/.test(model)) return `${ASSET_ROOT}intel-arc-a770.webp`;
  }

  if (isNvidia) {
    const tierAsset = nvidiaAsset(model);
    if (tierAsset) return tierAsset;
    if (/\brtx\b/.test(model)) return `${ASSET_ROOT}nvidia-rtx-reference.webp`;
    if (/\bgtx\b/.test(model)) return `${ASSET_ROOT}nvidia-gtx-reference.webp`;
  }

  if (/\bvega\b/.test(model)) return `${ASSET_ROOT}amd-radeon-vega-reference.webp`;
  // RDNA4: only the XFX subsystem-vendor decode (SUBSYS_88111EAE -> 0x1EAE ->
  // aibVendor 'xfx') has verified board art, the XFX MERCURY RX 9070 XT
  // portrait (see assets/dashboard/gpu/SOURCES.md). Every other partner board
  // keeps the neutral illustration instead of borrowing another vendor's image.
  if (isAmdRx9070Xt(input)) {
    if (aibVendor === 'xfx') return `${ASSET_ROOT}amd-radeon-rx-9070-xt-xfx.webp`;
    return null;
  }
  // The former RX 7000/9000 image depicts a Sapphire partner board. Use the
  // neutral GPU illustration until a verified reference image is available.
  if (/\brx\s*?(?:7|9)\d{3}\b/.test(model)) return null;
  if (/\brx\s*?[56]\d{3}\b/.test(model)) return `${ASSET_ROOT}amd-radeon-rx-5000-6000-reference.webp`;
  if (/\brx\s*?[45]\d{2}\b/.test(model)) return `${ASSET_ROOT}amd-radeon-rx-480-580-reference.webp`;
  if (/\br9\s*[23]\d{2}\b/.test(model)) return `${ASSET_ROOT}amd-radeon-r9-200-300-reference.webp`;
  return null;
}
