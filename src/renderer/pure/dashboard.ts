// M30: dashboard static data must follow the selected inventory record.

import type { DeviceInfo, TelemetrySample } from '../types.ts';
import { deviceHardwareKey, isIntegratedStyleDevice } from './device.ts';

export interface DashboardController {
  name?: string | null;
  vramBytes?: number | null;
  pnpDeviceId?: string | null;
  driverVersion?: string | null;
  rebarActive?: boolean | null;
}

/** The inventory fields the GPU order/selection reads. */
type DashboardGpuDevice = Pick<DeviceInfo, 'id' | 'name' | 'pciVendorId' | 'pciDeviceId' | 'bdf'> & {
  displayActive?: boolean | null;
  deviceKey?: string;
  integrated?: boolean | null;
  mobile?: boolean | null;
  synthetic?: boolean;
  backendKind?: string;
};

/** TRUE when the inventory says this adapter is integrated.
 *
 *  `DeviceInfo.integrated` is the backend's own discriminator and is trusted
 *  where it proves itself: any row reporting true, and a non-synthetic
 *  (IGCL) row reporting false. OS-only rows (`synthetic`/`backendKind: 'os'`)
 *  are classified by a name rule that only knows Intel styles, so an AMD
 *  Radeon APU row (Raphael, VEN_1002&DEV_164E) arrives as `integrated: false`;
 *  those rows fall back to the shared `isIntegratedStyleDevice` name rule -
 *  the renderer mirror of the native focus check
 *  (device_selection.rs::is_integrated_focus_device). */
function dashboardDeviceIntegrated(device: DashboardGpuDevice): boolean {
  if (device.integrated === true) return true;
  if (device.synthetic !== true && device.integrated === false) return false;
  return isIntegratedStyleDevice(device);
}

export interface DashboardGpuOrder<T> {
  /** Display order: explicit focus (or explicit display `displayActiveId`)
   *  first, then a display-active adapter, then discrete before integrated,
   *  then the backend's enumeration order. */
  devices: T[];
  /** How many adapters the inventory holds - the badge/count text. */
  count: number;
  /** The adapter the hero lane and the card numbering follow. */
  selected: T | null;
}

/** The ONE enumeration behind the GPU count, the card/panel numbers and the
 *  hero GPU. Precedence: an explicit `displayActiveId` first, then an explicit
 *  focused `deviceId` (so choosing a GPU in the Dashboard selector changes the
 *  dashboard), then the display-active fallback. Stable PCI/device identity
 *  breaks ties between multiple active display adapters, and the remaining
 *  inventory keeps discrete before integrated in its existing order.
 *  Selection follows the same precedence; with no explicit ID it is the
 *  display-active adapter when one is known, else the first DISCRETE adapter -
 *  never the first enumeration row, so an iGPU cannot become the hero just
 *  because SetupAPI listed it first. */
export function dashboardGpuOrder<T extends DashboardGpuDevice>(
  devices: T[],
  deviceId?: number | null,
  displayActiveId?: number | null,
): DashboardGpuOrder<T> {
  const sorted = (devices ?? [])
    .map((device, index) => ({ device, index }))
    .sort((left, right) => {
      const activeDiff = Number(right.device.displayActive === true) - Number(left.device.displayActive === true);
      if (activeDiff !== 0) return activeDiff;
      if (left.device.displayActive === true && right.device.displayActive === true) {
        const leftKey = left.device.deviceKey ?? deviceHardwareKey(left.device);
        const rightKey = right.device.deviceKey ?? deviceHardwareKey(right.device);
        const keyDiff = leftKey.localeCompare(rightKey);
        if (keyDiff !== 0) return keyDiff;
      }
      const classDiff = Number(dashboardDeviceIntegrated(left.device)) - Number(dashboardDeviceIntegrated(right.device));
      if (classDiff !== 0) return classDiff;
      return left.index - right.index;
    })
    .map(({ device }) => device);
  const byDisplayId = displayActiveId === null || displayActiveId === undefined
    ? undefined
    : sorted.find((device) => device.id === displayActiveId);
  const byDeviceId = deviceId === null || deviceId === undefined
    ? undefined
    : sorted.find((device) => device.id === deviceId);
  // Explicit focus leads the card/pulse order even when another adapter is
  // display-active; display-active remains the default when no focus is set.
  const leader = byDisplayId ?? byDeviceId;
  const ordered = leader
    ? [leader, ...sorted.filter((device) => device !== leader)]
    : sorted;
  return {
    devices: ordered,
    count: ordered.length,
    selected: byDisplayId
      ?? byDeviceId
      ?? ordered.find((device) => device.displayActive === true)
      ?? ordered.find((device) => !dashboardDeviceIntegrated(device))
      ?? ordered[0]
      ?? null,
  };
}

/** The Live Monitoring badge count. The inventory count normally drives it,
 *  but the no-device fallback still DRAWS a GPU (the "Non supported GPU" card
 *  built from `osGpu`), so an empty inventory with an OS GPU must read
 *  "1 GPU" - never "0 GPUs" beside a GPU card. No OS GPU and no devices is
 *  the only genuine zero. */
export function dashboardGpuBadgeCount(order: Pick<DashboardGpuOrder<unknown>, 'count'>, hasOsGpu: boolean): number {
  return order.count > 0 ? order.count : hasOsGpu ? 1 : 0;
}

export function dashboardDeviceStatusLabel(index: number, gpuCount: number): string {
  return `GPU ${index + 1} Detected`;
}

/** Section heading for one GPU card/tile. A lone GPU is just "GPU"; two or
 *  more keep the 1-based number so the cards stay distinguishable. An unknown
 *  or empty device count never produces "GPU 0" or "GPU NaN". */
export function gpuSectionLabel(index: number, total: number): string {
  if (!Number.isFinite(total) || total <= 1) return 'GPU';
  return `GPU ${index + 1}`;
}

export function selectedDashboardController(
  selectedController: DashboardController | null | undefined,
  noDeviceController: DashboardController | null | undefined,
  hasSelectedDevice: boolean,
): DashboardController | null {
  return (hasSelectedDevice ? selectedController : noDeviceController) ?? null;
}

/** One clock half. A GPU/Memory clock of 0 MHz or less is not a measurement
 *  ("0 MHz Core" was the reported bug) and a non-number is not one either, so
 *  every such half is the honest '--' - never a fabricated value. */
function clockHalfText(value: unknown): number | '--' {
  return typeof value === 'number' && Number.isFinite(value) && value > 0 ? value : '--';
}

/** T6: ONE Clocks-row format for every vendor and every card/row path. The
 *  live telemetry sample is the only source - never the static inventory
 *  graphicsClockMHz, whose synthetic OS rows hard-code 0. An absent,
 *  non-finite or <= 0 half renders '--'; no value is fabricated. */
export function dashboardGpuClocksText(
  sample: Pick<TelemetrySample, 'gpuClockMhz' | 'memClockMhz'> | null | undefined,
): string {
  const coreText = clockHalfText(sample?.gpuClockMhz);
  const memoryText = clockHalfText(sample?.memClockMhz);
  return `${coreText} MHz Core / ${memoryText} MHz Memory`;
}
