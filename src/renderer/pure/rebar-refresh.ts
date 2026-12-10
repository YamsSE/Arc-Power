import type { DeviceInfo, VideoControllerInfo } from '../types.ts';

function exactPnpIdentity(value: string | null | undefined): string | null {
  const identity = typeof value === 'string' ? value.trim() : '';
  return identity ? identity.toUpperCase() : null;
}

function hex4(value: unknown): string | null {
  if (typeof value === 'number' && Number.isInteger(value) && value >= 0 && value <= 0xffff) {
    return value.toString(16).padStart(4, '0');
  }
  if (typeof value !== 'string') return null;
  // The backend formats PCI ids as 32-bit zero-extended ("0x0000e20b"); the
  // significant 16 bits are the trailing four hex digits (same rule as the
  // main-process identity helpers).
  const trimmed = value.trim().replace(/^0x/i, '');
  if (!/^[0-9a-f]{1,8}$/i.test(trimmed)) return null;
  return trimmed.slice(-4).padStart(4, '0');
}

/** Exact vendor:device pair - from the PNP id when present, otherwise from
 *  the explicit PCI ids the IGCL/native inventory rows carry. */
function pciPairIdentity(
  value: { pnpDeviceId?: string | null; pciVendorId?: unknown; pciDeviceId?: unknown } | null | undefined,
): string | null {
  const pnp = typeof value?.pnpDeviceId === 'string' ? value.pnpDeviceId : '';
  const vendor = pnp.match(/(?:^|[\\|&])VEN_([0-9A-F]{4})/i)?.[1] ?? hex4(value?.pciVendorId);
  const device = pnp.match(/(?:^|[\\|&])DEV_([0-9A-F]{4})/i)?.[1] ?? hex4(value?.pciDeviceId);
  return vendor && device ? `${vendor.toLowerCase()}:${device.toLowerCase()}` : null;
}

/** Exact PCI location. Accepts the inventory's bdf object and the CIM
 *  location string. A zeroed location is the "not supplied" shape, not a
 *  segment-zero device, so it never matches. */
function bdfIdentity(value: unknown): string | null {
  if (typeof value === 'string') {
    const text = value.trim();
    const bdf = text.match(/^(?:([0-9a-f]{1,4}):)?([0-9a-f]{1,2}):([0-9a-f]{1,2})\.([0-7])$/i);
    if (bdf) {
      const bus = Number.parseInt(bdf[2], 16);
      const device = Number.parseInt(bdf[3], 16);
      const fn = Number.parseInt(bdf[4], 10);
      return bus === 0 && device === 0 && fn === 0 ? null : `${bus}:${device}.${fn}`;
    }
    const location = text.match(/\bbus\s*(\d+)\s*,?\s*device\s*(\d+)\s*,?\s*function\s*(\d+)/i);
    if (!location) return null;
    const bus = Number(location[1]);
    const device = Number(location[2]);
    const fn = Number(location[3]);
    if (bus === 0 && device === 0 && fn === 0) return null;
    return `${bus}:${device}.${fn}`;
  }
  if (value && typeof value === 'object') {
    const raw = value as { bus?: unknown; device?: unknown; function?: unknown; func?: unknown };
    const bus = Number(raw.bus);
    const device = Number(raw.device);
    const fn = Number(raw.function ?? raw.func ?? 0);
    if (![bus, device, fn].every(Number.isInteger)) return null;
    if (bus < 0 || bus > 0xff || device < 0 || device > 0x1f || fn < 0 || fn > 7) return null;
    return bus === 0 && device === 0 && fn === 0 ? null : `${bus}:${device}.${fn}`;
  }
  return null;
}

/**
 * Apply a late sysinfo ReBAR verdict to the existing inventory when the
 * backend inventory refresh cannot carry it.
 *
 * Three exact identities are accepted, each requiring a UNIQUE row on each side:
 *  - resolved device key or alias;
 *  - PNP device id, when the inventory row already carries one (Electron's
 *    unified inventory);
 *  - PCI vendor:device pair plus the exact PCI location, for native host rows
 *    that have the IGCL pair/BDF but no Windows PNP id. A pair-only match is
 *    deliberately refused: two same-model adapters would otherwise be
 *    interchangeable.
 *
 * Only an explicit boolean driver/OS verdict is applied, and the row is only
 * rewritten when it differs - so an unknown stays unknown and no verdict is
 * ever inferred from the match itself.
 */
export function mergeRebarByStableIdentity(
  devices: DeviceInfo[],
  controllers: VideoControllerInfo[] | null | undefined,
): DeviceInfo[] {
  if (!controllers?.length || !devices.length) return devices;

  // A strategy only applies when both rows and their shared key are unique.
  // Mark matched rows so weaker fallback identities cannot override a match.
  let merged: DeviceInfo[] | null = null;
  const matchedDevices = new Set<number>();
  const matchedControllers = new Set<number>();
  const join = (deviceKeys: (device: DeviceInfo) => string[], controllerKeys: (controller: VideoControllerInfo) => string[]): void => {
    const index = (rows: string[][]): Map<string, number[]> => {
      const result = new Map<string, number[]>();
      rows.forEach((keys, row) => {
        for (const key of new Set(keys)) result.set(key, [...(result.get(key) ?? []), row]);
      });
      return result;
    };
    const left = index(devices.map(deviceKeys));
    const right = index(controllers.map(controllerKeys));
    const candidates: Array<[number, number]> = [];
    for (const [key, ds] of left) {
      const cs = right.get(key);
      if (ds.length === 1 && cs?.length === 1 && !matchedDevices.has(ds[0]) && !matchedControllers.has(cs[0])) {
        if (!candidates.some(([d, c]) => d === ds[0] && c === cs[0])) candidates.push([ds[0], cs[0]]);
      }
    }
    for (const [di, ci] of candidates) {
      if (candidates.filter(([d]) => d === di).length !== 1 || candidates.filter(([, c]) => c === ci).length !== 1) continue;
      const device = devices[di];
      const controller = controllers[ci];
      matchedDevices.add(di);
      matchedControllers.add(ci);
      const hasDiagnostics = controller.rebarSource != null || controller.rebarBarBytes != null || controller.rebarDriver != null;
      const verdict = controller.rebarActive;
      if (typeof verdict !== 'boolean' && (!hasDiagnostics || typeof device.osController?.rebarActive === 'boolean')) continue;
      const existing = device.osController;
      const updated = {
        ...(existing ?? {
          name: controller.name ?? device.name,
          vramBytes: controller.vramBytes ?? device.vramBytes ?? null,
          pnpDeviceId: controller.pnpDeviceId ?? null,
          sharedMemoryBytes: controller.sharedMemoryBytes ?? null,
          sharedMemorySource: controller.sharedMemorySource ?? null,
          driverVersion: controller.driverVersion ?? null,
          displayActive: controller.displayActive ?? null,
          rebarActive: null,
        }),
        rebarActive: typeof verdict === 'boolean' ? verdict : null,
        ...(controller.rebarSource !== undefined ? { rebarSource: controller.rebarSource } : {}),
        ...(controller.rebarBarBytes !== undefined ? { rebarBarBytes: controller.rebarBarBytes } : {}),
        ...(controller.rebarDriver !== undefined ? { rebarDriver: controller.rebarDriver } : {}),
      };
      if (existing && existing.rebarActive === updated.rebarActive &&
          existing.rebarSource === updated.rebarSource && existing.rebarBarBytes === updated.rebarBarBytes &&
          existing.rebarDriver === updated.rebarDriver) continue;
      merged ??= devices.slice();
      merged[di] = { ...device, osController: updated };
    }
  };
  const keys = (values: Array<string | null | undefined>): string[] =>
    values.map(exactPnpIdentity).filter((value): value is string => value !== null);
  join(
    device => keys([device.deviceKey, ...(device.deviceKeys ?? [])]),
    controller => keys([controller.deviceKey]),
  );
  join(device => keys([device.osController?.pnpDeviceId]), controller => keys([controller.pnpDeviceId]));
  join(device => {
    const pair = pciPairIdentity(device);
    const bdf = bdfIdentity(device.bdf);
    return pair && bdf ? [`${pair}@${bdf}`] : [];
  }, controller => {
    const pair = pciPairIdentity(controller);
    const bdf = bdfIdentity(controller.locationInfo);
    return pair && bdf ? [`${pair}@${bdf}`] : [];
  });
  return merged ?? devices;
}
