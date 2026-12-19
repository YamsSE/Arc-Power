// Hardware-family artwork selection for the Dashboard cards.
//
// The returned keys are stable asset names, not display strings.  Matching is
// intentionally conservative for unknown vendors so a third-party or
// malformed hardware name never receives a misleading brand mark.

export type CpuIconKey =
  | 'intel-core'
  | 'intel-xeon'
  | 'amd-athlon'
  | 'amd-fx'
  | 'amd-ryzen-3'
  | 'amd-ryzen-5'
  | 'amd-ryzen-7'
  | 'amd-ryzen-9'
  | 'amd-threadripper';

export type GpuIconKey =
  | 'nvidia-quadro'
  | 'nvidia-gtx'
  | 'nvidia-rtx'
  | 'amd-radeon-pro'
  | 'amd-rx-vega'
  | 'amd-rx'
  | 'intel-arc'
  | 'intel-arc-alchemist'
  | 'intel-graphics';

export interface GpuIconMetadata {
  pciVendorId?: unknown;
  pciDeviceId?: unknown;
  deviceId?: unknown;
  osController?: GpuIconMetadata | null;
}

function textOf(value: unknown): string {
  return typeof value === 'string' ? value.trim().toLowerCase() : '';
}

function pciIdOf(value: unknown): string {
  const text = typeof value === 'number' && Number.isFinite(value)
    ? Math.trunc(value).toString(16)
    : textOf(value).replace(/^0x/, '').replace(/^.*&/, '');
  return /^[0-9a-f]{1,8}$/.test(text) ? text.padStart(4, '0').slice(-4) : '';
}

function gpuPciMetadataOf(metadata: unknown): { vendor: string; device: string } {
  if (typeof metadata === 'string' || typeof metadata === 'number') return { vendor: '', device: pciIdOf(metadata) };
  if (!metadata || typeof metadata !== 'object') return { vendor: '', device: '' };
  const value = metadata as GpuIconMetadata;
  const nested = value.osController;
  return {
    vendor: pciIdOf(value.pciVendorId) || gpuPciMetadataOf(nested).vendor,
    device: pciIdOf(value.pciDeviceId ?? value.deviceId) || gpuPciMetadataOf(nested).device,
  };
}

/** Return the supplied CPU family's normalized icon key, or null if unknown. */
export function cpuIconKeyOf(name: unknown): CpuIconKey | null {
  const value = textOf(name);
  if (!value) return null;
  if (value.includes('threadripper')) return 'amd-threadripper';
  if (value.includes('xeon')) return 'intel-xeon';
  if (value.includes('athlon')) return 'amd-athlon';
  if (value.includes('fx-') || value.includes(' fx') || value.startsWith('fx')) return 'amd-fx';
  if (value.includes('ryzen')) {
    if (/(^|\s|-)9(?:\s|[-]|$)/.test(value) || value.includes('ryzen 9')) return 'amd-ryzen-9';
    if (/(^|\s|-)7(?:\s|[-]|$)/.test(value) || value.includes('ryzen 7')) return 'amd-ryzen-7';
    if (/(^|\s|-)5(?:\s|[-]|$)/.test(value) || value.includes('ryzen 5')) return 'amd-ryzen-5';
    if (/(^|\s|-)3(?:\s|[-]|$)/.test(value) || value.includes('ryzen 3')) return 'amd-ryzen-3';
  }
  if (value.includes('intel') || value.includes('core(tm)') || value.includes('core')) return 'intel-core';
  return null;
}

/**
 * Return the GPU family's normalized icon key.  Vendor metadata is used when
 * available, while the model name remains the fallback for CIM/OS-only rows.
 */
export function gpuIconKeyOf(name: unknown, vendor?: unknown, metadata?: unknown): GpuIconKey | null {
  const value = textOf(name);
  const maker = textOf(vendor);
  const pci = gpuPciMetadataOf(metadata);
  const intelPci = pci.vendor === '8086';
  if (!value && !maker && !intelPci) return null;

  if (value.includes('quadro')) return 'nvidia-quadro';
  if (value.includes('gtx')) return 'nvidia-gtx';
  if (value.includes('rtx')) return 'nvidia-rtx';
  if (value.includes('nvidia') || maker.includes('nvidia')) return null;

  if (value.includes('radeon pro') || value.includes('firepro') || value.includes('radeonpro')
    || maker.includes('radeon pro')) return 'amd-radeon-pro';
  if (value.includes('vega')) return 'amd-rx-vega';
  if (value.includes('amd') || value.includes('radeon') || maker.includes('amd') || maker.includes('ati')) {
    return 'amd-rx';
  }

  if (value.includes('arc') || maker.includes('intel') || intelPci) {
    if ((intelPci && pci.device.startsWith('56')) || (value.includes('arc') && (/(^|\s|-)a\d{3,4}(?:\s|$)/.test(value)
      || value.includes('alchemist') || value.includes('dg2')))) return 'intel-arc-alchemist';
    return value.includes('arc') ? 'intel-arc' : 'intel-graphics';
  }
  if (value.includes('intel')) return value.includes('arc') ? 'intel-arc' : 'intel-graphics';
  return null;
}

/** Panther Lake iGPU PCI device ids (8086:B080/B081/B082/B084/B090 - the
 *  family Task 1 fixtures use). PCI family is authoritative for D-PTL: the
 *  "B390" marketing name alone is NEVER sufficient, so a B390-named device on
 *  a Battlemage-shaped PCI id (e2xx) is not Panther Lake. */
const PANTHER_LAKE_PCI_DEVICE_IDS: ReadonlySet<string> = new Set(['b080', 'b081', 'b082', 'b084', 'b090']);

/** Return true for a Panther Lake (laptop iGPU) adapter, keyed on its PCI
 *  device id only - the name is ignored. A present vendor id must be Intel
 *  (8086); caps rows carry the device id without a vendor field, so an
 *  absent vendor is accepted (see device-limits.ts). */
export function isPantherLakeGpu(_name: unknown, metadata?: unknown): boolean {
  const pci = gpuPciMetadataOf(metadata);
  if (!PANTHER_LAKE_PCI_DEVICE_IDS.has(pci.device)) return false;
  return pci.vendor === '' || pci.vendor === '8086';
}

/** Return true for Intel Arc B-series/Battlemage adapter names. Panther Lake
 *  PCI identity wins over the name check (D-PTL): a B080-family device named
 *  "B390" is a laptop iGPU, not Battlemage, and gets no Battlemage semantics. */
export function isBattlemageGpuName(name: unknown, metadata?: unknown): boolean {
  if (isPantherLakeGpu(name, metadata)) return false;
  const value = textOf(name);
  const pci = gpuPciMetadataOf(metadata);
  return value.includes('battlemage') || /\bb\d{2,4}\b/.test(value) || (pci.vendor === '8086' && pci.device.startsWith('e2'));
}

/** Return true for Intel Arc A-series/Alchemist adapter names. */
export function isAlchemistGpuName(name: unknown, metadata?: unknown): boolean {
  const value = textOf(name);
  const pci = gpuPciMetadataOf(metadata);
  return value.includes('alchemist') || value.includes('dg2') || /\ba\d{3,4}\b/.test(value)
    || (pci.vendor === '8086' && pci.device.startsWith('56'));
}

export function cpuIconPath(key: CpuIconKey | null): string | null {
  // index.html lives in src/renderer while the shared packaged assets live in
  // src/assets. Keep this renderer-relative for dev and the portable app.
  return key ? `../assets/device-icons/cpu/${key}.webp` : null;
}

export function gpuIconPath(key: GpuIconKey | null): string | null {
  return key ? `../assets/device-icons/gpu/${key}.webp` : null;
}
