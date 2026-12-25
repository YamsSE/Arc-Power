// Type surface for the shared reset/stock verdict (src/shared/reset-verdict.js).

/** One capability range as the verdict reads it (a subset of RangeInfo). */
export interface ResetVerdictRange {
  min?: number | null;
  max?: number | null;
  step?: number | null;
  default?: number | null;
  units?: string | null;
}

/** The capability fields the verdict reads (a subset of Capabilities). */
export interface ResetVerdictCaps {
  controls?: Record<string, boolean | undefined> | null;
  ranges?: Record<string, ResetVerdictRange | null | undefined> | null;
  /** The RAW DriverStore ranges before the app's device-limits policy. */
  driverRanges?: Record<string, ResetVerdictRange | null | undefined> | null;
  vfCurveRange?: {
    voltageMinV: number;
    voltageMaxV: number;
    freqMinMhz: number;
    freqMaxMhz: number;
    maxPoints: number;
  } | null;
  fan?: { canControl?: boolean; modes?: string[] } | null;
  deviceName?: string | null;
  pciDeviceId?: string | null;
}

export interface ResetVerdict {
  /** True exactly when `failures` is empty; policy notes never make it false. */
  stock: boolean;
  /** Human-readable failure lines (one per control/problem). */
  failures: string[];
  /** Policy-default vs raw-driver-default notes - never failures. */
  policyNotes: string[];
  /** True when a supported gpuLock holds a non-zero pair. */
  lockHeld: boolean;
}

/** True when a device state carries a HELD GPU lock (a non-zero pair). */
export function heldLock(state: unknown, caps?: Pick<ResetVerdictCaps, 'controls'> | null): boolean;

export function resetStockVerdict(state: unknown, caps?: ResetVerdictCaps | null): ResetVerdict;
