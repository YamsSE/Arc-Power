// Arc Power - renderer-side type mirror of the main-process JSDoc contract
// (src/main/backend/backend.interface.js). Canonical units: W, V, MHz, C,
// GTS, %. Kept in sync with the main-process typedefs by convention; the IPC
// layer is the enforcement point, not these types.

import type { Theme } from './pure/theme.ts';
import type { VfDiagnostic } from './pure/vf-apply-outcome.ts';
import type { StabilityLivenessChallenge } from './arcpower.d.ts';

export type OcErrorCode =
  | 'waiver-not-set'
  | 'out-of-range'
  | 'locked-mode'
  | 'reset-required'
  | 'unsupported'
  | 'unavailable-symbol'
  | 'invalid-argument'
  | 'permission-denied'
  | 'driver-adjustment-out-of-range'
  | 'driver-noop'
  | 'io-failed'
  | 'driver-adjusted'
  | 'readback-unverified'
  | 'readback-unstable'
  | 'readback-upward'
  | 'driver-invalid-readback'
  | 'cleanup-pending'
  | 'dependency-failed';

export type FanMode = 'auto' | 'curve' | 'fixed';

/** M3-C-E: the OC mode - which limit set the device exposes + the apply gate. */
export type OcMode = 'stock' | 'advanced';

/** Apply intent; an absent field means "leave the driver value untouched". */
export interface Settings {
  powerLimitW?: number;
  gpuVoltOffsetV?: number;
  gpuFreqOffsetMhz?: number;
  tempLimitC?: number;
  vramFreqOffsetGts?: number;
  vramVoltOffsetV?: number;
  gpuLock?: { voltageV: number; freqMhz: number };
  vfCurve?: Array<{ voltageV: number; freqMhz: number }>;
  /** Explicit intent for Reset to default; valid only alongside vfCurve. */
  vfCurveResetToDefault?: boolean;
  /** Profile-only intent to restore the driver's current Battlemage STOCK
   *  curve. This stores no custom curve points and is consumed before any
   *  runtime control routing. */
  vfCurveProfileStock?: boolean;
  vfCurveBaseline?: Array<{ voltageV: number; freqMhz: number }>;
  /** Session-only manual opt-in: true only on a direct manual VF apply
   *  (never persisted, never on profiles/search/Auto Tuning/reset).
   *  Absent means the bounded default acceptance. */
  vfCurveAdaptiveNormalization?: boolean;
  /** Session-only manual opt-in (MD2): true only on a direct manual VF
   *  apply (never persisted, never on profiles/search/Auto Tuning/reset/
   *  restore). Absent means the bounded default acceptance. */
  vfCurveStrictNormalization?: boolean;
  /** Validated baseline-restore marker (UD1): true only on the exact
   *  restore write shape ({vfCurve} plus optional vfCurveBaseline, no
   *  scalars/mode/profile/reset flags) produced by vfCurveRestoreWrite()
   *  or the host journal leg. A manual or profile payload can never
   *  carry it; validators fail closed outside that exact shape. */
  vfCurveRestoreWrite?: boolean;
  /** Direct-apply only: the SEARCH admission (accept a shape-valid upward
   *  re-solve within the adoption allowance). Never valid on a saved profile. */
  vfCurveSearchAdmission?: boolean;
  /** Marks a curve produced by Auto Tuning so apply/activation use the
   *  same ±50 MHz adoption allowance as the tuner writes. */
  vfCurveAutoTuned?: boolean;
  vfCurveStockReference?: Array<{ voltageV: number; freqMhz: number }>;
  fanMode?: FanMode;
  fanCurve?: Array<{ t: number; speedPct: number }>;
  fixedFanPct?: number;
  /** M17b: the persisted chip-name row-labels flag (APPENDED - the OC
   *  apply surface never reads it; it mirrors the settings.json field so
   *  the spread-save shapes stay type-complete). Absent -> false (the
   *  stock 'CPU '/'GPU ' prefixes). */
  overlayChipNames?: boolean;
  /** M17e: the persisted overlay telemetry push cadence (ms - the
   *  Overlay Settings polling-rate slider; the telemetry-service default
   *  600 - M17g: the stock polling rate is 600 ms, the slider range
   *  100-2000). APPENDED - the OC apply surface
   *  never reads it; it mirrors the settings.json field. */
  overlayPollMs?: number;
  /** M143: the persisted Overlay recording/replay status pill preference. */
  overlayRecordingPill?: boolean;
  /** The separate Recording/Instant Replay desktop-toast preference. */
  recordingToastsEnabled?: boolean;
}

/** Read-back of the device's current state (all supported controls resolved). */
export interface DeviceState {
  powerLimitW: number | null;
  gpuVoltOffsetV: number | null;
  gpuFreqOffsetMhz: number | null;
  tempLimitC: number | null;
  /** Advanced Alchemist writes can be accepted while the driver exposes only
   * a stock sentinel through its native temperature getter. */
  tempLimitCReadBackUnavailable?: boolean;
  /** Identifies an identity-scoped accepted setpoint when native read-back is
   * unavailable. */
  tempLimitCReadBackSource?: 'native' | 'accepted-write';
  vramFreqOffsetGts: number | null;
  vramVoltOffsetV: number | null;
  gpuLock: { voltageV: number; freqMhz: number } | null;
  vfCurve: Array<{ voltageV: number; freqMhz: number }> | null;
  /** Driver-owned STOCK simplified curve used by Battlemage Reset to default. */
  vfCurveDefault?: Array<{ voltageV: number; freqMhz: number }> | null;
  /** The VF-curve voltage unit used by the backend contract. IGCL exposes the
   *  native point field in millivolts; the app normalizes it to volts before
   *  handing it to the renderer and converts it back on write. */
  vfCurveUnits?: 'V' | null;
  fanMode: FanMode | null;
  fanCurve: Array<{ t: number; speedPct: number }> | null;
  fixedFanPct: number | null;
}

export interface RangeInfo {
  min: number;
  max: number;
  step: number;
  default: number;
  units: string;
}

/** M17e: the per-device gpuLock bounds (the caps.lockRange payload) in
 *  CANONICAL units - the min/max the lock editor + the clamp consume.
 *  Absent when the driver reports no lock range (the documented fallback
 *  bounds apply then). Derived from ctl_oc_properties_t
 *  gpuVFCurveVoltageLimit / gpuVFCurveFrequencyLimit THROUGH the units
 *  decode (igclToCanonical - never a raw pass: the fields carry a units
 *  int32 with the same mV hazard the lock API proved). */
export interface VfCurveRange {
  voltageMinV: number;
  voltageMaxV: number;
  freqMinMhz: number;
  freqMaxMhz: number;
  /** Native spacing exposed by ctl_oc_control_info_t, when available. */
  voltageStepV?: number;
  frequencyStepMhz?: number;
  maxPoints: number;
}

export interface LockRange {
  voltMin: number;
  voltMax: number;
  freqMin: number;
  freqMax: number;
}

export interface Capabilities {
  oemName: string;
  deviceName: string;
  /** Stable PCI/BDF identity shared by device enumeration and apply routing. */
  deviceKey?: string | null;
  /** All physical identities proven for this session row (PCI/BDF + PNP when available). */
  deviceKeys?: string[] | null;
  /** M4-I (S1): the memory type carried on the caps payload (the igcl
   *  backend derives it once from the token table; the mock fixture
   *  supplies it). Null when unknown. */
  memType?: string | null;
  waiverAccepted: boolean;
  /** M17: FALSE on OC-locked devices (Arc B50-class) - the driver exposes
   *  no OC control and refuses the warranty waiver (ERROR_UNSUPPORTED_FEATURE).
   *  The waiver prompt/row/gate are skipped on such devices. Absent/undefined
   *  is treated as supported (older payloads). */
  overclockingSupported?: boolean;
  controls: Record<string, boolean>;
  ranges: Record<string, RangeInfo>;
  fan: { canControl: boolean; modes: string[]; maxRpm: number; maxCurvePoints: number; speedUnits?: 'percent' | 'rpm' };
  /** M2C-C: the bundled 2023 IGCL runtime loaded - PL/TL ranges are extended
   *  (max 375 W / 115 C - M21: the PL max is the sysman-primary ceiling; the
   *  >315 W range applies through the sysman pair) and applies above the
   *  DriverStore clamp route to it. */
  extendedRanges?: boolean;
  /** M48: independent Advanced writers (Sysman W, bundled V1 C). */
  extendedControls?: { powerLimitW?: boolean; tempLimitC?: boolean };
  /** Native capability versus runtime refusal status for controls whose
   * symbols may exist without a writable driver implementation. */
  controlStatus?: Record<string, { state: 'unknown' | 'available' | 'unsupported' | 'runtime-refused'; reason: string | null }>;
  /** M46: selected OC mode controls displayed W/C ceilings independently
   * from the bundled-runtime capability flag. */
  ocMode?: 'stock' | 'advanced';
  /** M17c: the APPENDED AIB-identity fields (absent -> null). The backend
   *  decodes them from the IGCL subsystem fields (pci_subsys_vendor_id /
   *  pci_subsys_id) at enumeration + the laptop-manufacturer branch from the
   *  sysinfo laptop fields; the renderer's device-scoped pins + the
   *  Dashboard AIB row key on them. */
  pciDeviceId?: string | null;
  aibVendor?: string | null;
  aibModel?: string | null;
  /** M17e: the per-device gpuLock bounds (the props-derived canonical
   *  values; absent -> the documented fallback bounds + the pure
   *  lock-ranges table). The card inputs + the renderer clamp consume it;
   *  main's applyLock is the authoritative clamp. */
  lockRange?: LockRange;
  vfCurveRange?: VfCurveRange;
}

export interface PerControlResult {
  ok: boolean;
  errorCode?: OcErrorCode;
  /** A setter may have changed driver state; do not automatically repeat the apply. */
  stateMayHaveChanged?: boolean;
  /** Native Sysman failure site + numeric request context. Declared here so
   *  the honest not-restored copy can name the requested offset; the native
   *  apply already emits it (schema v3), this file adds no producer. */
  sysmanContext?: {
    requestedOffsetV?: number | null;
    /** The native units-per-volt scale the writer used. Absent or null means
     *  the units could not be established, so a baseline is uninterpretable. */
    scale?: number | null;
    /** The pre-write Sysman offset in NATIVE units; a finite value within one
     *  product step of 0 proves the offset was already clear. */
    baselineOffsetNative?: number | null;
  } | null;
  /** The IGCL voltage offset was cleared and verified at 0 V before the
   *  Sysman writer ran (native voltage failures only). */
  igclOffsetCleared?: boolean;
  /** The post-failure rollback attempt; `ok` means a fresh read proved the
   *  voltage offset clear. `attempted` separates "no rollback ran" from "a
   *  rollback ran and failed". */
  rollback?: { attempted?: boolean; ok?: boolean; readBack?: { offsetV?: number | null } | null };
  /** Composed failure text (F3 instant apply: refusals get the actionable
   *  message here; hard errors are mapped via pure/errors.ts errorMessage). */
  message?: string;
  readBackEqual?: boolean;
  /** The write was accepted, but the driver does not expose a live getter. */
  verification?: 'readback-unavailable' | 'native-active' | 'native-preference' | 'unverified';
  /** The driver changed a valid custom VF curve; readBackCurve holds the live curve. */
  driverAdjusted?: boolean;
  /** Exact=false but successful when the driver reports its verified grid-normalized values. */
  normalized?: boolean;
  /** A previously verified identical request already has this effective LIVE result; no new write was needed. */
  alreadyActive?: boolean;
  /** The authoritative live VF points reported after a verified apply. */
  readBackCurve?: Array<{ voltageV: number; freqMhz: number }>;
  /** Native VF profile activation verdict for this apply. */
  activationVerdict?: 'exact' | 'normalized-small' | 'adopted-upward' | 'normalized-divergent' | 'refused-upward';
  /** Per-point read-back minus requested frequency (MHz). */
  frequencyDeltas?: number[];
  /** The driver-resolved top minus the requested top (MHz). A downward
   *  re-solve is negative and is adopted, not refused. */
  topDeltaMhz?: number;
  /** Largest absolute frequency divergence from the requested curve (MHz). */
  maxFrequencyDeltaMhz?: number;
  searchAdmission?: boolean;
  originDriftMv?: number;
  /** F3: the driver returned SUCCESS but the read-back did not change (silent no-op - must NOT be reported as applied). */
  silentNoop?: boolean;
  /** The driver saved the requested GPU scaler preference while the active
   * output scaler remains Identity at the current desktop timing. */
  preferredOnly?: boolean;
  /** The requested GPU preference was already present before the setter ran. */
  preferenceAlreadyApplied?: boolean;
  /** The requested GPU preference was saved, but the current output timing
   *  does not require a scaler transition, so the active scaler remains
   *  Identity until a non-native source mode is used. */
  deferred?: boolean;
  /** The IGS-compatible preferred scaler was verified even though the
   *  current native desktop timing keeps Identity active. */
  igsPreferredSelectionApplied?: boolean;
  /** VF only: the physical device this VF envelope belongs to (the shared
   *  per-device cleanup-latch key). Additive-optional; absent on older hosts. */
  deviceKey?: string | null;
  /** VF only: authoritative POST-OP native cleanup-latch state. True means
   *  custom VF writes stay blocked until a verified stock recovery; the
   *  renderer never clears its latch on an absent field. */
  cleanupPending?: boolean;
  /** VF only: the native first-class VF diagnostic for this write. */
  vfDiagnostic?: VfDiagnostic | null;
  /** M10b: the honest display-flash note the scaling apply carries. */
  warning?: string;
  /** Backend-only companion write; keep it out of the user-facing toast. */
  internal?: boolean;
}

export interface ApplyResult {
  ok: boolean;
  perControl: Record<string, PerControlResult>;
  stateMayHaveChanged?: boolean;
  /** M17g: the PL2 note - the apply's burst-domain verdict riding the
   *  envelope next to perControl. Emitted (non-null) on EVERY W-unit
   *  powerLimitW apply in BOTH modes:
   *   - STOCK: { landed: true, valueW } - the primary V2 write's verdict
   *     (both limits landed per the stock-path behavior; perControl
   *     already verified the write);
   *   - ADVANCED: the V2 companion verdict - landed, or refused above the
   *     DriverStore ceiling ({ landed: false, ceilingW, valueW } - the
   *     burst stays at its CURRENT value, the sustained (PL1) limit is
   *     set).
   *  Null when the payload carried no W-unit powerLimitW (or the write
   *  failed - nothing to note). The Tuning PL card's '(set)' session state
   *  feeds from it. Absent/omitted on the worker envelope when null (the
   *  old envelope-shape pins stay green).
   *  M17o: the CLAMP verdict also carries requestedW (the requested burst -
   *  the read-out's promise sentence keys on valueW < requestedW). */
  pl2Note?: { landed: boolean; ceilingW?: number; valueW?: number; requestedW?: number } | null;
}

export interface ApplyResponse {
  result: ApplyResult;
  state: DeviceState;
}

export interface ResetResponse {
  state: DeviceState;
}

/** The renderer's hint for one host-coordinated Auto Tuning recovery. The
 *  host resolves the adapter itself; a hint that disagrees is refused. */
export interface RecoveryTransactionRequest {
  kind: 'reset' | 'deactivate-reset';
  expectedTarget: {
    deviceKey: string;
    physicalTarget: {
      deviceKey: string;
      pciVendorId: string;
      pciDeviceId: string;
      bdf: { bus: number; device: number; function: number };
      luid?: string | null;
    };
  };
  expectedActiveProfileId: string | null;
}

/** The host's recovery decision. A success status is only returned with
 *  `readBackProven` and a settled journal step. */
export interface RecoveryTransactionReply {
  status: 'stock-proven' | 'stock-proven-profile-cleared' | 'already-stock'
    | 'refused' | 'failed' | 'timeout' | 'journal-changed' | 'profile-changed';
  code?: 'busy' | 'mock' | 'identity' | 'manual-lease' | 'journal-unreadable'
    | 'profile-changed' | 'journal-changed' | 'restore-failed' | 'profile-clear-failed' | 'timeout';
  message: string;
  state: Settings | null;
  readBackProven: boolean;
  journal: 'cleared' | 'kept' | 'none';
  activeProfile: 'cleared' | 'none' | 'kept';
  steps: Record<string, unknown>;
}

export interface DeviceInfo {
  id: number;
  name: string;
  type: string;
  pciVendorId: string;
  pciDeviceId: string;
  revId: number;
  bdf: { bus: number; device: number; function: number };
  driverVersion: string;
  graphicsClockMHz: number;
  numXeCores: number;
  /** IGCL graphics_adapter_properties bit 0. */
  integrated?: boolean;
  /** Name-derived mobile SKU fallback used for telemetry policy. */
  mobile?: boolean;
  /** Read-only Windows/backend signal that this adapter currently drives a display. */
  displayActive?: boolean | null;
  /** True when the inventory could not prove which physical row is which. */
  identityAmbiguous?: boolean;
  /** Stable PCI/BDF identity; session `id` is intentionally not durable. */
  deviceKey?: string;
  /** Optional adapter LUID used as an additional physical identity check. */
  luid?: string | null;
  /** OS-only rows: DXGI-resolved LUID for utilization, without changing
   *  `luid` (device selection/overlay/display semantics stay untouched). */
  utilizationLuid?: string | null;
  /** Physical identity aliases retained across the initial/enriched inventory transition. */
  deviceKeys?: string[] | null;
  /** M4-B: VRAM in bytes for the display-name suffix. */
  vramBytes?: number | null;
  /** Shared system-memory capacity; never included in VRAM/name formatting. */
  sharedMemoryBytes?: number | null;
  sharedMemorySource?: string | null;
  /** M4-I: memory type carried by the backend. */
  memType?: string | null;
  /** M17c: IGCL subsystem fields carried on the device payload. */
  pciSubsysVendorId?: number | null;
  pciSubsysId?: number | null;
  /** M30 unified Windows/IGCL inventory metadata. */
  synthetic?: boolean;
  backendKind?: string;
  gpuVendor?: string | null;
  osController?: {
    name: string;
    vramBytes: number | null;
    sharedMemoryBytes?: number | null;
    sharedMemorySource?: string | null;
    pnpDeviceId: string | null;
    driverVersion: string | null;
    displayActive?: boolean | null;
    rebarActive: boolean | null;
    rebarSource?: string | null;
    rebarBarBytes?: number | null;
    rebarDriver?: string | null;
    luid?: unknown;
  } | null;
  osLuid?: unknown;
}

export interface HealthReport {
  backend: string;
  igclLoaded: boolean;
  driverVersion: string | null;
  levelZeroOk: boolean;
  error?: string;
}

/**
 * M17f: the sysman power-limit read-out (the 'power-limits:read' channel) -
 * the sustained (PL1) + burst (PL2) + peak limits in W when the Level Zero
 * Sysman layer answers; null when it is absent (the honest '-' on the
 * power-limit card).
 */
export interface PowerLimitsRead {
  sustainedW: number;
  burstW: number;
  peakW: number;
}

/** Read-back of the legacy Sysman frequency voltage target/offset path. */
export interface VoltageOffsetRead {
  ok: boolean;
  targetV?: number;
  offsetV?: number;
  frequencyTargetMhz?: number;
  errorCode?: string;
  message?: string;
}

/**
 * The last OC apply outcome (M3-A "OC working" health row). Recorded by the
 * overclocking/fan/profiles pages after every apply attempt - honest: the
 * row reads 'never applied' until the first attempt, then ok/failed.
 */
export interface LastApply {
  ok: boolean;
  /** Epoch ms of the attempt. */
  at: number;
  /** Short human detail (what changed / what failed). */
  detail?: string;
}

/** M2C-C elevation state (app-elevated IPC). */
export interface ElevationState {
  /** This process runs as administrator. */
  elevated: boolean;
  /** Applies go through the elevated self-worker (product path, not elevated) -
   *  the renderer shows the "Administrator approval is needed" toast then. */
  workerApply: boolean;
}

// ---------------------------------------------------------------------------
// M3-A - registry hacks catalog (read-side only; applying is M3-B)
// ---------------------------------------------------------------------------

/** One registry value the catalog reads (mirrors src/main/registry-catalog.js). */
export interface RegistryRead {
  path: string;
  /** Value name; null = enumerate the key (fullscreen-optimizations style). */
  value: string | null;
  type: 'DWORD' | 'REG_SZ';
  /** The value (or token) meaning "the tweak is active" for this read. */
  on: string;
  /** The value meaning "the tweak is off" (null when only `on` is meaningful). */
  off?: string;
}

export type RegistryState = 'enabled' | 'disabled' | 'unknown' | 'default';

/** One catalog entry: what it is, what it reads, how to interpret it. */
export interface RegistryEntry {
  id: string;
  name: string;
  description: string;
  /** Requires administrator to change (all of the M3-A catalog does - M3-B). */
  requiresElevation: boolean;
  /** Shown when no read is configured (never in the current catalog). */
  reads: RegistryRead[];
  /** The per-entry label for the absent-everywhere state. */
  absentLabel: string;
  /** M3-B: the elevated apply descriptor (what Enable/Disable/Revert write). */
  apply: RegistryApplyDescriptor;
}

/**
 * One elevated reg.exe command step (M3-B). The renderer never executes
 * these - the IPC resolves them from the catalog in main; they are exposed
 * for honest display (tooltips, revert notes).
 */
export interface RegistryApplyStep {
  kind: 'add' | 'delete' | 'powercfg' | 'snapshot' | 'restore';
  /** Registry path (add/delete/snapshot/restore steps). */
  path?: string;
  /** Registry value name (add/delete/snapshot/restore steps). */
  value?: string;
  /** REG_DWORD etc. (add steps only). */
  type?: string;
  /** The value data (add steps only; decimal - reg.exe stores DWORD). */
  data?: string;
  /** The power scheme GUID (powercfg steps only). */
  scheme?: string;
  /** App-owned snapshot key (snapshot/restore steps; native helper only). */
  store?: string;
}

/** The M3-B apply surface of one catalog entry. */
export interface RegistryApplyDescriptor {
  /** False = read-only info entry (fullscreen-optimizations) - no buttons. */
  applyable: boolean;
  /** What the revert restores - shown on the card. */
  revertNote: string;
  /** The exact command lists per action (present iff applyable). An action
   *  the tweak cannot express honestly (e.g. Disable for a delay value) is
   *  omitted, and the card renders no button for it. */
  actions?: Partial<Record<'enable' | 'disable' | 'revert', RegistryApplyStep[]>>;
}

/** One step's outcome in an apply result (per-step honesty, no silent partial state). */
export interface RegistryApplyStepResult {
  step: number;
  ok: boolean;
  status: 'done' | 'failed' | 'not-run' | 'unknown';
  /** Human description of the command ("MPOHack=1 written to HKLM\..."). */
  label: string;
  /** Present only on a failed step: the raw command failure (stderr / Win32
   *  text, e.g. "access denied (0x5): ...") plus the exact target. */
  error?: string;
}

/** What this host can honestly promise about applying a catalog action. */
export interface RegistryApplyCapability {
  /** False = this build cannot apply at all (no native registry helper). */
  available: boolean;
  /** The process runs as administrator (otherwise the helper asks once). */
  elevated: boolean;
  /** Why - shown on the card and disabled with the apply buttons. */
  reason: string;
}

/** The registry-apply IPC envelope. */
export interface RegistryApplyResponse {
  ok: boolean;
  /** True when the UAC prompt was declined; no registry steps ran. */
  canceled?: boolean;
  /** True when a deadline expired before the apply request was delivered. */
  timedOut?: boolean;
  /** True when the helper response was lost and step outcomes cannot be known. */
  indeterminate?: boolean;
  /** Honest outcome text (success / partial / cancel / timeout / uncertainty). */
  message: string;
  /** Every expected step with its true or explicitly unknown status. */
  perStep: RegistryApplyStepResult[];
}

/** One read's live result + interpretation. */
export interface RegistryReadState {
  read: RegistryRead;
  found: boolean;
  value: string | null;
  state: RegistryState;
  /** Raw read detail for the UI ("0x1" / "not present" / token match). */
  detail: string;
}

/** One entry's live state. */
export interface RegistryEntryState {
  id: string;
  state: RegistryState;
  detail: string;
  reads: RegistryReadState[];
}

/** The registry-catalog IPC envelope. */
export interface RegistryCatalogResponse {
  entries: RegistryEntry[];
  states: RegistryEntryState[];
  /** Native hosts report whether an apply can succeed here; absent = unknown
   *  (the compatibility host), where the buttons keep working as before. */
  apply?: RegistryApplyCapability;
  /** Fresh per-request TDR verdict (native host). Absent on the Electron/mock
   *  dev broker, which is the one accepted non-blocking gate bypass. */
  tdrPolicy?: StabilityTdrPolicy | null;
}

/**
 * M4-D2: the startup-get shape - one verified startup registration serves
 * both toggles; the derivation is composed in main from the raw value + the persisted
 * settings: startWithWindows = registration exists AND the Settings toggle is on;
 * applyOnBoot = registration exists AND the profile's start-at-boot is on AND an
 * active profile exists.
 */
export interface StartupGetState {
  startWithWindows: boolean;
  applyOnBoot: boolean;
  /** Packaged Windows builds report the verified elevated task path. */
  registration?: 'task' | 'run';
  /** Whether an entry really exists in this build's startup location. */
  registered?: boolean;
  /** Set when launch-time reconcile took the shared task from another live copy. */
  repossessed?: boolean;
  /**
   * Who owns the boot apply, when this build has a boot path at all; dev omits
   * it. Only `native` may claim an apply, because an unelevated launch writes
   * nothing.
   */
  bootApply?: { owner: 'native' | 'none'; reason?: 'unelevated' };
  /**
   * Present when the saved startup entry will not survive. A disposable running
   * location (temp, build folder, removable or network drive) blocks the toggle;
   * `missing-target` only hints, because launch-time reconcile repairs it, and
   * `legacy-task` only hints, because its copy names the administrator action.
   */
  warning?: 'temp' | 'build-folder' | 'removable-drive' | 'network-drive' | 'missing-target' | 'legacy-task';
}

/** Independent RTSS per-user startup registration state. */
export interface RtssStartupState {
  capable: boolean;
  executablePath: string | null;
  valueExists: boolean;
  registeredPath: string | null;
  registered: boolean;
  rtssOnBoot: boolean;
}

/** M4-D: one Win32_VideoController row (AdapterRAM already degraded). */
export interface VideoControllerInfo {
  name: string | null;
  vramBytes: number | null;
  /** Shared system-memory capacity, when Windows exposes it. */
  sharedMemoryBytes?: number | null;
  sharedMemorySource?: string | null;
  pnpDeviceId: string | null;
  /** M4-I: the controller's display-driver version (works on ANY GPU -
   *  the no-Intel device card's Driver version row source; null when the
   *  CIM query degraded). */
  driverVersion?: string | null;
  /** True when Win32_VideoController reports a current display mode. */
  displayActive?: boolean | null;
  /** PCI location string ("PCI bus 3, device 0, function 0") - the identity
   *  the native inventory rows lack a PNP id for, so a late ReBAR verdict can
   *  still be joined to the right physical adapter. */
  locationInfo?: string | null;
  /** M4-D: ReBAR verdict - true when the device's memory resources
   *  include a multi-GiB BAR (a functioning Resizable BAR), false when only
   *  the small aperture BAR exists, null when unknown. M4-D2: sourced from
   *  BOTH the per-device pnputil resources AND the Win32_AllocatedResource
   *  cross-check (any >= 1 GiB range from either). The PCIe row was
   *  REMOVED (the unpopulated 1/1 pattern made it a permanent '-'). */
  rebarActive: boolean | null;
  deviceKey?: string | null;
  rebarSource?: string | null;
  rebarBarBytes?: number | null;
  rebarDriver?: string | null;
  /** Negotiated PCIe link from OS devnode properties: current speed/width
   *  are the live link; max is a separate verified capability (absent when
   *  unknown). Never a ReBAR or threshold verdict. */
  pcie?: {
    currentSpeed?: number | null;
    currentWidth?: number | null;
    maxSpeed?: number | null;
    maxWidth?: number | null;
    /** 'endpoint' (the GPU itself) or 'parent' (a labelled ancestor fallback). */
    source?: string | null;
    /** True only when the GPU endpoint reported the link. */
    endpoint?: boolean | null;
    /** Neutral backend category when no usable link was selected. */
    reason?: string | null;
  } | null;
  /** @deprecated Legacy top-level reason shape tolerated for version skew.
   *  The canonical payload is `pcie.reason`; the backend never emits this. */
  pcieReason?: string | null;
}

/** Dormant one-shot Intel-driver PCIe link check (bridge-only; no Dashboard trigger). Read-only. */
export interface PcieCheckSpeed {
  gen: number;
  width: number;
}

export interface PcieCheckBdf {
  domain: number | null;
  bus: number;
  device: number;
  function: number;
}

export interface PcieCheckRequest {
  v: 1;
  deviceKey: string;
  pnpDeviceId: string;
  bdf: PcieCheckBdf;
  vendorId: number;
  deviceId: number;
  driverVersion: string | null;
  generation: number;
}

export interface PcieCheckTarget {
  deviceKey: string;
  bdf: PcieCheckBdf | null;
  driverVersion: string | null;
  generation: number;
}

export type PcieCheckKind = 'ok' | 'max-only' | 'status' | 'unknown' | 'unsupported' | 'error';
export type PcieCheckStatus = 'good' | 'unknown' | 'quality-issues' | 'stability-issues' | 'link-error';

export interface PcieCheckReply {
  v: 1;
  kind: PcieCheckKind;
  target: PcieCheckTarget;
  current?: PcieCheckSpeed | null;
  max?: PcieCheckSpeed | null;
  status?: PcieCheckStatus | null;
  reason?: string | null;
  source: 'sysman' | 'mock';
  snapshot: true;
  /** UTC epoch milliseconds when this one-shot reply was captured. */
  capturedAt: number;
  /** Only true for timeout/busy while a worker may still be running. */
  stillRunning?: boolean;
  code?: number | null;
}

/**
 * M4J (B): the CacheMemoryInfo type is REMOVED with the Cache row (the
 * Win32_CacheMemory query + the l1-l4 payload fields are gone - no dead
 * pins).
 */

/**
 * M4-D: the system-info payload (sysinfo:get IPC) - the dashboard CPU card
 * + the real-GPU VRAM suffix source. `cores`/`speedMhz`/`videoControllers`
 * degrade honestly to null/empty in the os.cpus() fallback.
 */
export interface SysInfo {
  cpu: {
    name: string | null;
    cores: number | null;
    threads: number | null;
    maxClockMhz: number | null;
  };
  ram: { totalBytes: number; speedMhz: number | null; manufacturer: string | null;
    /** M4-H: Win32_PhysicalMemory.SMBIOSMemoryType (SMBIOS Type-17 code;
     *  null when the payload carries none). */
    memoryType: number | null };
  /** M4J (B): Win32_BaseBoard Manufacturer + Product - the Mainboard row
   *  source (the renderer's short-map derives the display label). */
  baseboard: { manufacturer: string | null; product: string | null };
  videoControllers: VideoControllerInfo[];
}

/**
 * M17d (round-1 S2): the vendor-lane STATIC-INFO payload (vendor-info:get) -
 * the no-Intel dashboard VRAM/Compute rows' source. vramBytes = the vendor
 * adapter's total-VRAM (NVML memory total primary; the OS controller bytes
 * stay the renderer-side fallback; ADL exposes none -> null - honest);
 * computeCores is NVIDIA's vendor-reported CUDA core count, while
 * computeUnits is AMD's published model specification. Keep the fields
 * separate because the counts describe different hardware units.
 */
export interface VendorDeviceInfo {
  vramBytes: number | null;
  computeCores: number | null;
  computeUnits: number | null;
}

export interface ThrottleFlags {
  power?: boolean;
  temp?: boolean;
  current?: boolean;
  voltage?: boolean;
  util?: boolean;
}

export interface TelemetrySample {
  t: number;
  /** Main-process session identity; stale handover samples are ignored. */
  deviceId?: number | null;
  deviceKey?: string | null;
  /** Human-readable physical adapter name for native RTSS rows. */
  deviceName?: string | null;
  /** Physical identity aliases retained across inventory enrichment. */
  deviceKeys?: string[] | null;
  sessionGeneration?: number;
  gpuClockMhz?: number;
  memClockMhz?: number;
  tempC?: number;
  memTempC?: number;
  vramTempC?: number;
  gpuVoltageV?: number;
  gpuEnergyJ?: number;
  vramEnergyJ?: number;
  totalEnergyJ?: number;
  /** Raw energy counter selected by the backend for integrated/mobile power. */
  powerEnergyJ?: number;
  fanRpm?: number[];
  utilPct?: number;
  powerW?: number;
  /** 1.0.1 (m4): OPTIONAL - the no-device telemetry push (telemetry-start
   *  null mode) emits sys-stats-only samples that carry no throttle flags;
   *  nothing reads this field and the log writer does not use it. */
  throttle?: ThrottleFlags;
  /** M4-D2: system stats pushed on every tick (rolling deltas; null = honest '-'). */
  cpuUtilPct?: number | null;
  cpuTempC?: number | null;
  cpuFreqMhz?: number | null;
  cpuFreqSource?: 'lhm-msr' | 'pdh-estimate' | 'power-information' | 'registry-base' | null;
  gpuMemUsedBytes?: number | null;
  /** Live GPUAdapterMemory usage source for the selected adapter. */
  gpuMemorySource?: 'dedicated' | 'shared' | null;
  /** M4-H: CPU package wattage from the PowerMeter perf counter
   *  (Win32_PerfFormattedData_PowerMeter_PowerMeter - property 'Power' in
   *  watts). The class is often ABSENT on desktops, so it honestly
   *  degrades to null ('-'). */
  cpuPowerW?: number | null;
  /** GPU utilization percentage. The native D3DKMT adapter/node reader is
   *  preferred for the Task Manager-style busiest-engine value; the Windows
   *  GPU Engine counter is its fallback, then LHM's Intel GCL load is used
   *  only when neither Windows source is available. */
  gpuUtilPct?: number | null;
  /** Source used for gpuUtilPct; null when no trustworthy sample exists. */
  gpuUtilSource?: 'libre-hardware-monitor' | 'windows-gpu-engine' | 'windows-d3dkmt' | null;
  /** M14: the system-wide USED RAM in bytes (GlobalMemoryStatusEx ->
   *  ullTotalPhys - ullAvailPhys - the Memory row's source). Composed
   *  into BOTH telemetry emit sites (the device + the no-device null
   *  mode) with the fixture-wins shape: the sysStats fixture's
   *  memoryUsedBytes (12400000000 - 12.4 GB) wins, otherwise the
   *  injected detector answers (null -> the honest '-' - never a fake
   *  0). The M12 memoryUtilPct percent field is REPLACED by this. */
  memoryUsedBytes?: number | null;
  /** Autonomous stability profile: the segment mode this sample fell in
   *  (additive; absent outside an autonomous run). */
  currentMode?: string;
  /** Autonomous stability profile: ms elapsed within the current segment. */
  segmentElapsedMs?: number;
}

export type StabilityOutcome = 'completed' | 'passed' | 'warning' | 'no-workload' | 'unavailable' | 'cancelled' | 'aborted' | 'failed';

/** The workload shape a stability run was ASKED to execute. 'soak' is the
 *  legacy fixed load, 'curve-sweep' the VF-curve sweep load, and 'autonomous'
 *  the segmented profile whose per-segment evidence rides the report. */
export type StabilityLoadProfile = 'soak' | 'curve-sweep' | 'autonomous';

/** One autonomous segment's own verdict. 'inconclusive' is fail-closed: a
 *  segment that produced no trustworthy verdict can never read as a pass. */
export type StabilitySegmentVerdict = 'pass' | 'fail' | 'inconclusive';

/**
 * The evidence one autonomous segment recorded (report additive). 'mode' is
 * the segment's load mode and names the same vocabulary as the live status
 * 'mode' field. Absent measurements are null, never a fabricated zero.
 */
export interface SegmentEvidence {
  mode: string;
  segmentIndex: number;
  dwellMs: number;
  meanPowerW?: number | null;
  maxPowerW?: number | null;
  meanUtilPct?: number | null;
  maxUtilPct?: number | null;
  freqMinMhz?: number | null;
  freqMaxMhz?: number | null;
  voltageMinV?: number | null;
  voltageMaxV?: number | null;
  throttleReasonsRaw?: number | null;
  throttleSeen?: boolean;
  artifactChecks?: number;
  uniqueBytesPerSec?: number;
  /** Copy-engine peak utilization; null = not observed, 0 = observed zero. */
  copyEnginePeakUtilPct?: number | null;
  /** Copy-engine utilization samples observed; null = not observed, 0 = observed zero. */
  copyEngineSamples?: number | null;
  /** Workload-reported copies in the segment; null = not observed, 0 = observed zero. */
  segmentCopies?: number | null;
  verdict: StabilitySegmentVerdict;
  failingGate?: string | null;
  freqFellDuringIdle?: boolean;
}

/**
 * The run-start request (types.ts mirror of the preload payload). Every
 * field the host may omit stays optional; 'loadProfile' and 'scheduleSeed'
 * (the autonomous schedule seed) are additive - an older host that ignores
 * them simply runs the legacy soak.
 */
export interface StabilityRunRequest {
  deviceKey: string;
  cadenceMs?: number;
  durationSec?: number;
  probeInterval?: number;
  /** Contract B1: what the host does when the run aborts. Omitted = 'none'. */
  onAbort?: 'none' | 'restore-lkg' | 'reset-default';
  /** True only when this run is a genuine post-change validation soak. */
  validation?: boolean;
  loadProfile?: StabilityLoadProfile;
  /** Autonomous profile only: seeds the segment schedule so a run is reproducible. */
  scheduleSeed?: number;
}
/** `unknown` is the host's explicit answer for a run id it does not track:
 *  a stale id, never "no data" (which is the null reply without an id). */
export type StabilityRunState = 'running' | 'completed' | 'aborted' | 'unknown';
export interface StabilityThreshold {
  metric: string;
  value: number;
  limit: number;
}
export interface StabilityLiveMetrics {
  gpuClockMhz: number | null;
  vramClockMhz: number | null;
  powerW: number | null;
  fanRpm: number | null;
  currentTempC: number | null;
  vramTempC: number | null;
  gpuUtilPct: number | null;
  vramUsedBytes: number | null;
}
export interface StabilityMetricLimits {
  gpuClockMhz: number;
  vramClockMhz: number;
  powerW: number;
  fanRpm: number;
  vramTempC: number;
  currentTempC: number;
  gpuUtilPct: number;
  vramUsedBytes: number;
}
export interface WheaCoverage {
  samples: number; failures: number; firstFailureAtUnix: number | null;
  lastFailureAtUnix: number | null; continuous: boolean;
}
export interface WheaWarning {
  code: 'whea-unreadable'; stage: string; reasonCode: string | null; message: string;
}
export interface StabilityWheaStatus {
  available: boolean;
  checked?: boolean;
  stage?: string;
  reasonCode?: string | null;
  records?: number;
  coverage?: WheaCoverage;
  errorCount: number;
  /** The monitor's lifetime total when the run started; a delta of zero means
   *  every recorded WHEA event predates this run. */
  baselineErrorCount?: number | null;
  error: string | null;
  lastCheckedAt: number | null;
}
export interface StabilityRenderFault {
  kind: string;
  at: number | null;
  runId: string | null;
}

/** One TDR policy observation: `null` is an absent registry value, which
 *  Windows answers with its documented default. */
export interface StabilityTdrValues {
  level: number | null;
  delaySec: number | null;
  ddiDelaySec: number | null;
}

/**
 * The read-only TDR policy verdict published by the native host on the run
 * start/status/report surfaces and on the registry catalog. `effective` is
 * the policy Windows loaded at this boot; `observed` is the live registry.
 * The renderer copies this verdict verbatim - thresholds and reason text stay
 * host-owned.
 */
export interface StabilityTdrPolicy {
  state: 'safe' | 'unsafe' | 'unknown' | string;
  code: string | null;
  rebootPending: boolean;
  effective: StabilityTdrValues | null;
  observed: StabilityTdrValues | null;
  reasons: string[];
  detail: string;
}

export interface StabilityRunStatus {
  /** Native count or a legacy report's record list. */
  wheaRecords?: number | readonly unknown[];
  runId: string;
  state: StabilityRunState;
  /** False on the explicit `unknown` reply; absent on a real run status. */
  known?: boolean;
  target: { id: number | null; deviceKey: string; name: string | null } | null;
  effectiveCadenceMs: number;
  effectiveDurationSec: number;
  sampleCount: number;
  freshSampleCount: number;
  missingMetrics: string[];
  workloadEvidence: boolean;
  foregroundCount?: number;
  presentEvidenceCount?: number;
  utilEvidenceCount?: number;
  workloadActive?: boolean;
  workloadStatus?: 'starting' | 'running' | 'partial' | 'unavailable' | 'monitor-only';
  workloadReason?: string | null;
  workloadSubmits?: number;
  workloadErrors?: number;
  workloadError?: string | null;
  workloadThreadFinished?: boolean;
  workloadAdapterLuid?: string | null;
  /** Cumulative unique-DRAM bytes retired (the honest throughput counter). */
  workloadUniqueBytes?: number | null;
  /** The host's published since-start unique traffic rate. */
  workloadUniqueBytesPerSec?: number | null;
  /** Workload ring depth: frames submitted but not yet retired. */
  workloadFramesInFlight?: number | null;
  tdrCount?: number;
  artifactErrorCount?: number;
  artifactChecks?: number;
  /** Read-only fault lanes; an unavailable lane is "not verified", never a pass. */
  sysman?: {
    available?: boolean | null;
    checked?: boolean | null;
    bdf?: string | null;
    reset?: number | null;
    repaired?: boolean | null;
    requiresReset?: boolean | null;
    error?: string | null;
  } | null;
  driverFaultCount?: number | null;
  displayFaults?: Array<{ id: number; recordId: number; time: string; message: string }> | null;
  telemetryStatus?: 'starting' | 'running' | 'unavailable';
  telemetryReason?: string | null;
  vramTargetBytes?: number | null;
  vramAllocatedBytes?: number | null;
  vramAllocationComplete?: boolean | null;
  abortReason?: 'gpu-temperature' | 'whea' | string | null;
  abortDetails?: {
    temperatureC?: number | null;
    wheaErrorCount?: number;
    wheaDelta?: number;
    /** WebView2 process-failure evidence attached by the host. */
    source?: string | null;
    kind?: string | null;
    at?: number | null;
    runId?: string | null;
    renderFaults?: StabilityRenderFault[] | null;
  } | null;
  /** The host-issued lease of this run. A runner action presents it back;
   *  a revoked generation is refused by the host. */
  runnerLease?: { runId: string; generation: number } | null;
  livenessChallenge?: StabilityLivenessChallenge | null;
  /** WebView2 process failures recorded while this run was active. */
  renderFaults?: StabilityRenderFault[] | null;
  thresholdBreaches?: number;
  thresholds?: StabilityThreshold[];
  thresholdLimits?: { powerW?: number; currentTempC?: number };
  thresholdSources?: { powerW?: string; currentTempC?: string };
  thresholdFallback?: boolean;
  thresholdFallbacks?: string[];
  metrics?: StabilityLiveMetrics;
  limits?: StabilityMetricLimits;
  whea?: StabilityWheaStatus;
  wheaWarning?: WheaWarning | null;
  outcome: StabilityOutcome | null;
  reason: string | null;
  /** The TDR policy in force when this run started. Absent on hosts that do
   *  not publish a verdict (Electron/mock dev broker). */
  tdrPolicy?: StabilityTdrPolicy | null;
  /** Autonomous profile progress (additive; absent on soak/curve-sweep and
   *  older hosts). 'mode' names the current segment's load mode - the same
   *  vocabulary as SegmentEvidence.mode. */
  loadProfile?: StabilityLoadProfile;
  mode?: string;
  segmentIndex?: number;
  segmentElapsedMs?: number;
  scheduleSeed?: number;
  /* Revert-on-abort state (contract B1). Optional: a host that ignores the
   * additive request fields simply omits them, and the renderer then claims
   * nothing. `revertTarget` names what a real revert restored; `revertError`
   * rides a failed one. */
  revertState?: 'none' | 'pending' | 'reverted' | 'failed' | 'unavailable' | null;
  reverted?: boolean | null;
  revertTarget?: 'stock' | 'lkg' | null;
  revertError?: string | null;
  /** Null only on the explicit `unknown` reply (there is no run behind it). */
  startedAt: string | null;
  endedAt: string | null;
}
export interface StabilityReport {
  /** Native count or a legacy report's record list. */
  wheaRecords?: number | readonly unknown[];
  wheaWarning?: WheaWarning | null;
  runId: string;
  target: { id: number | null; deviceKey: string; name: string | null };
  settingsSnapshot: Record<string, unknown>;
  sampleCount: number;
  freshSampleCount: number;
  missingMetrics: string[];
  workloadEvidence: boolean;
  outcome: StabilityOutcome;
  effectiveCadenceMs: number;
  effectiveDurationSec: number;
  startedAt: string;
  endedAt: string;
  reason: string | null;
  thresholdBreaches?: number;
  thresholds?: StabilityThreshold[];
  thresholdLimits?: { powerW?: number; currentTempC?: number };
  thresholdSources?: { powerW?: string; currentTempC?: string };
  thresholdFallback?: boolean;
  thresholdFallbacks?: string[];
  driverErrorCount?: number;
  wheaErrorCount?: number;
  /** NEW WHEA records during the run (wheaErrorCount minus any baseline). */
  wheaDelta?: number;
  /** The run's abort reason ('gpu-temperature' | 'whea' | 'tdr' |
   *  'artifact-error' | 'workload-error'), when it aborted. */
  abortReason?: string | null;
  tdrCount?: number;
  artifactErrorCount?: number;
  artifactChecks?: number;
  /** WebView2 process failures recorded while this run was active. */
  renderFaults?: StabilityRenderFault[] | null;
  /** Effective probe coverage for the session (completed readbacks only). */
  probeCoverage?: { checks?: number; checksPerSec?: number; windowSec?: number } | null;
  workloadThreadFinished?: boolean;
  /** The TDR policy the run started under, persisted with the report. */
  tdrPolicy?: StabilityTdrPolicy | null;
  /** Autonomous profile only: per-segment evidence (additive; absent on
   *  soak/curve-sweep reports and older hosts - absence means legacy
   *  behavior, never a pass). */
  segmentEvidence?: SegmentEvidence[];
  /* Contract B1 revert fields; optional for older hosts (see the status). */
  revertState?: 'none' | 'pending' | 'reverted' | 'failed' | 'unavailable' | null;
  reverted?: boolean | null;
  revertTarget?: 'stock' | 'lkg' | null;
  revertError?: string | null;
}

export interface AutoOcGate {
  enabled: boolean;
  build: 'dev' | 'release' | 'mock';
  elevated: boolean;
  reason: string;
  /** The staged sweep scope: power limit + scalar voltage + core offset + VF curve. */
  scope: 'staged-pl-voltage-core+vf-curve';
  /** Mock host: the dialog runs a labelled, write-free preview. */
  preview: boolean;
}
export interface OverlayLayoutRow {
  id: string;
  stats: string[];
  align: 'left' | 'center' | 'right';
  gap: number;
  offset: { x: number; y: number };
}
export interface OverlayLayout {
  id: string;
  name: string;
  /** 2 = row-based layout; older files are migrated on load. */
  layoutVersion: number;
  position: OverlayPosition;
  scale: number;
  theme: 'classic' | 'arc';
  /** The flat mirror of rows[].stats (kept for RTSS/advanced/size). */
  stats: string[];
  rows: OverlayLayoutRow[];
  deviceKeys: string[] | null;
  background: { enabled: boolean; color: string; opacity: number };
  advancedPosition: 'left' | 'right';
}
export interface OverlayLayoutsEnvelope { activeId: string; layouts: OverlayLayout[]; }
export type StreamState = 'disconnected' | 'connecting' | 'connected' | 'streaming' | 'error';
export interface StreamStatus { state: StreamState; connected: boolean; sceneName?: string | null; sceneId?: string | null; microphoneMuted?: boolean | null; error?: string | null; }
export interface StreamScene { id: string; name: string; }

/** A saved profile (mirrors the main-process Profile typedef). */
export interface Profile {
  id: string;
  name: string;
  createdAt: string;
  schemaVersion: number;
  settings: Settings;
  ocOnBoot: boolean;
  /** Stable physical adapter identity; absent on legacy profiles. */
  deviceKey?: string | null;
  /** Human-readable adapter label captured when the profile was saved. */
  deviceName?: string | null;
  /** Forward-compatible profile metadata remains opaque to the editor. */
  [extension: string]: unknown;
}

export interface ProfileSettingsUpdateRequest {
  id: string;
  deviceKey: string;
  /** Exact profile row returned when the editor opened; all fields participate in conflict detection. */
  expectedProfile: Profile;
  /** Complete set of supported tuning controls; omitted controls are explicitly unset. */
  settings: Settings;
}

export type ProfileSettingsUpdateResult =
  | { status: 'updated'; profiles: Profile[]; settings: ProfileSettingsState }
  | { status: 'conflict'; reason: 'not-found' | 'stale' | 'owner-mismatch' | 'ambiguous' };

/** M5: the 4 overlay corners (mirrors profile-store.js + pure/overlay.ts). */
export type OverlayPosition = 'top-left' | 'top-right' | 'bottom-left' | 'bottom-right';

/** Optional overlay presentation provider. Missing persisted values resolve to
 * the native RTSS path for backwards compatibility. */
export type OverlayRenderer = 'rtss' | 'arcpower';

/** M5: the persisted overlay settings (absent on old files -> the defaults). */
export interface OverlaySettings {
  enabled: boolean;
  renderer?: OverlayRenderer;
  /** Test-only transient flag; the persisted provider remains RTSS by default. */
  softwareRenderer?: boolean;
  hotkeyLetter: string;
  position: OverlayPosition;
  scale: number;
  /** M6: the overlay text color (a /^#[0-9a-fA-F]{6}$/ hex - '#ffffff' the
   *  stock white). Applied via CSSOM to the lines + the frametime canvas
   *  stroke by the overlay renderer. */
  color: string;
  labelColor?: string;
  valueColor?: string;
  /** M24: the overlay THEME ('arc' the product default - the Intel-Arc
   *  harness redesign; 'classic' the original HUD, one click away via the
   *  Overlay Settings Theme row). NOTE: the PUSHED-PAYLOAD name shortens to
   *  'theme' - the settings.json key + the profilesList envelope keep the
   *  full 'overlayTheme' (the two surfaces deliberately differ). The
   *  renderer applies the theme from the push (dataset.overlayTheme +
   *  dataset.themeStroke). */
  theme: 'classic' | 'arc';
  /** M6: the ENABLED overlay stat ids (the canonical OVERLAY_STAT_IDS; the
   *  full set the stock default - a stat off -> its field/line vanishes). */
  stats: string[];
  /** Display unit used for all CPU/GPU/VRAM temperatures. */
  temperatureUnit: 'C' | 'F';
  /** M35: selected overlay GPU durable keys; null means monitor all. */
  deviceKeys: string[] | null;
  /** M7b (fix 4): the background box behind the HUD - the box is shown
   *  from overlayBgEnabled, the color/opacity become the
   *  --overlay-bg-color / --overlay-bg-opacity CSS vars (black at 0.5 the
   *  defaults). */
  overlayBgEnabled: boolean;
  overlayBgColor: string;
  overlayBgOpacity: number;
  /** M17b: the chip-name row labels - the overlay:settings payload flag
   *  (absent on old pushes -> false = the stock 'CPU '/'GPU ' prefixes;
   *  the renderer fetches + applies the chip names only when this is on). */
  overlayChipNames: boolean;
  /** M17e: the overlay telemetry push cadence (ms - the overlay:settings
   *  payload field; absent on old pushes -> 600 = the telemetry-service
   *  default - M17g: the stock polling rate is 600 ms. The cadence
   *  itself is owned main-side (ipc-core's
   *  startTelemetry + the live restart); the payload carries it so the
   *  renderer + the verify pins know the setting end-to-end). */
  overlayPollMs: number;
}

/** M5: the overlay:get-state envelope (the Settings card + the verify read it). */
export interface OverlayState {
  exists: boolean;
  visible: boolean;
  bounds: { x: number; y: number; width: number; height: number } | null;
  position: OverlayPosition;
  scale: number;
  enabled: boolean;
  /** LIVE-derived from the current globalShortcut registration (a failed
   *  register - the accelerator taken by another app - reads false). */
  hotkeyRegistered: boolean;
  /** Native RTSS mapping capability/state for the product telemetry HUD. */
  available?: boolean;
  provider?: 'rtss' | 'electron';
  renderer?: OverlayRenderer;
}

/** M23/M51: the ADVANCED-overlay settings push payload. Software theme
 * follows the main window; the Basic Overlay's classic/arc theme is separate. */
export interface AdvancedOverlaySettings {
  position: 'left' | 'right';
  enabled: boolean;
  hotkeyLetter: string;
  theme: Theme;
  /** Monitored values mirrored from the Overlay Settings page. */
  stats: string[];
}

/** M23: the advanced-overlay:get-state envelope (the Overlay view's
 *  Advanced card + the verify read it; hotkeyRegistered is derived LIVE
 *  from the SECOND hotkey seam). */
export interface AdvancedOverlayState {
  exists: boolean;
  visible: boolean;
  bounds: { x: number; y: number; width: number; height: number } | null;
  position: 'left' | 'right';
  enabled: boolean;
  hotkeyRegistered: boolean;
}

/** Persisted Arc Sleep policy controls. */
export interface ArcSleepSettings {
  idleEnabled: boolean;
  adaptiveEnabled: boolean;
  idleAfterSeconds: number;
  idleFps: number;
  adaptiveMinFps: number;
  adaptiveMaxFps: number;
  adaptiveTargetLoadPct: number;
}

/** The limiter route/device protected by a paused Arc Sleep recovery journal. */
export interface ArcSleepProtectedLimiter {
  source: 'rtss' | 'igcl';
  deviceKey: string | null;
  deviceName: string | null;
}

/** Read-only Arc Sleep runtime state returned by arcSleepStateGet(). */
export interface ArcSleepSnapshot {
  rtssAvailable: boolean;
  activeLimiter?: 'rtss' | 'igcl' | null;
  /** Effective controller route, including a paused/protected journal route. */
  limiterRoute?: 'rtss' | 'igcl' | null;
  limiterDeviceName?: string | null;
  limiterDeviceKey?: string | null;
  liveAdjustmentSupported?: boolean;
  frameLimitEffectiveNow?: boolean;
  baseCapFps: number | null;
  /** Persisted base setting, even when temporarily overlaid by Arc Sleep. */
  baseFrameLimit: { enabled: boolean; value: number } | null;
  /** Current driver/RTSS cap value, even if IGCL cannot apply it live to running games. */
  currentFrameLimitFps?: number | null;
  effectiveCapFps: number | null;
  policy: 'idle' | 'adaptive' | null;
  status: 'disabled' | 'ready' | 'idle' | 'adaptive' | 'rtss-unavailable' | 'limiter-unavailable' | 'igcl-static-only' | 'elevation-required' | 'external-change' | 'recovery-pending' | 'error';
  message: string | null;
  /** Additive controller flags: persisted policies, base ownership and pause state. */
  idleEnabled?: boolean;
  adaptiveEnabled?: boolean;
  baseCapEnabled?: boolean;
  limiterPaused?: boolean;
  journalProtected?: boolean;
  protectedLimiter?: ArcSleepProtectedLimiter | null;
  diagnostics?: {
    gpuUtilPct: number | null;
    /** Foreground RTSS FPS observed during high selected-GPU load, even if GPU ownership could not be confirmed. */
    reportedFps: number | null;
    fpsStatus: 'disabled' | 'gpu-unavailable' | 'idle-priority' | 'below-trigger' | 'rtss-unavailable' | 'gpu-unconfirmed' | 'ready';
    /** True for five seconds after the live-FPS shortcut changes the adaptive cap. */
    fastAdjustmentApplied: boolean;
  };
}

/** Persisted profile-settings envelope (ocOnBoot / activeProfileId / ocMode). */
export interface ProfileSettingsState {
  waiverAccepted: boolean;
  ocOnBoot: boolean;
  activeProfileId: string | null;
  /** M152: one active tuning profile per physical GPU. */
  activeProfileIds?: Record<string, string>;
  /** M3-C-E: the OC mode ('stock'|'advanced'), persisted in settings.json. */
  ocMode: OcMode;
  /** M4-B: the once-only Advanced OC Mode warning acceptance. */
  advancedModeAccepted: boolean;
  /** M4-D: the Settings-tab fields (absent on old files -> false). */
  startWithWindows: boolean;
  /** Independent RTSS startup preference (absent on old files -> false). */
  rtssOnBoot?: boolean;
  /** First-launch changelog version last shown to the user (absent on old files). */
  lastSeenChangelogVersion?: string;
  /** App version whose startup navbar intro already played (absent on old files;
   *  dedicated to the intro - never the changelog marker). */
  navIntroSeenVersion?: string;
  startMinimized: boolean;
  /** M4-D: closing the window hides it to the tray instead of quitting. */
  closeToTray: boolean;
  /** M4-D2: the Monitoring "Log to file" toggle (absent on old files -> false). */
  monitorLogToFile: boolean;
  /** Monitoring metrics selected for the Log to file card (absent on old files -> all). */
  monitorLogMetrics?: string[];
  /** Monitoring log folder (absolute Win32 path; absent/garbage -> Documents default). */
  monitorLogDir?: string;
  /** Persisted GPU selection; numeric ids without deviceKey are unverified. */
  deviceId: number | null;
  deviceKey: string | null;
  /** 1.0.1: the persisted UI theme ('classic'|'dark'|'midnight'|'light'|…; absent
   *  on old files -> 'classic' - the absent-field default, no schema bump). */
  theme: Theme;
  /** M5: software overlay settings. */
  overlayEnabled: boolean;
  /** Optional overlay renderer; absent legacy values mean RTSS. */
  overlayRenderer?: OverlayRenderer;
  overlayHotkeyLetter: string;
  /** Global hotkey that starts/stops selected-window scaling. */
  postprocessScaleHotkey: string;
  overlayPosition: OverlayPosition;
  overlayScale: number;
  /** M6: the overlay text color (absent on old files -> '#ffffff' - the
   *  stock white; same absent-field mechanism, NO schema bump). */
  overlayColor: string;
  overlayLabelColor: string;
  overlayValueColor: string;
  /** Display unit shared by RTSS and Arc Power overlay temperature values. */
  overlayTemperatureUnit: 'C' | 'F';
  /** M6: the enabled overlay stat ids (M17g: absent on old files -> the
   *  DEFAULT set - the user's 11 ON / the others OFF, the M6 full-set
   *  default FLIPS; same absent-field mechanism, NO schema bump). */
  overlayStats: string[];
  /** M35: the overlay GPU selection keyed by durable hardware identity.
   *  Null preserves the all-GPU default; an explicit list selects lanes. */
  overlayDeviceKeys: string[] | null;
  /** M7b (fix 4): the overlay background box (absent on old files -> off /
   *  black / 0.5 opacity - the same absent-field mechanism, NO schema
   *  bump). The Appearance card's Background section persists these; the
   *  overlay renderer applies them via CSSOM on every settings push. */
  overlayBgEnabled: boolean;
  overlayBgColor: string;
  overlayBgOpacity: number;
  /** M17b: the chip-name row labels - absent on old files -> false (the
   *  stock 'CPU '/'GPU ' prefixes; same absent-field mechanism, NO schema
   *  bump). The Overlay Settings page's chip-name checkbox persists this. */
  overlayChipNames: boolean;
  /** M17e: the overlay telemetry push cadence - absent on old files -> 600
   *  (the shared telemetry-service default; same absent-field mechanism, NO
   *  schema bump). The Overlay Settings page's polling-rate slider
   *  persists this. */
  overlayPollMs: number;
  /** M24: the overlay THEME (the settings.json key + the profilesList
   *  envelope keep the FULL name 'overlayTheme' - the pushed overlay
   *  payload shortens to 'theme'; the two surfaces deliberately differ).
   *  Absent on old files -> 'arc' (the redesign IS the product default; the
   *  same absent-field mechanism, NO schema bump). The Overlay Settings
   *  Appearance card's Theme row persists this. */
  overlayTheme: 'classic' | 'arc';
  /** M143: the Overlay recording/replay status pill preference. */
  overlayRecordingPill: boolean;
  /** Recording/Instant Replay desktop toasts are opt-in; stock is off. */
  recordingToastsEnabled: boolean;
  /** M23: the ADVANCED overlay (the AMD-Adrenaline-style interactive side
   *  panel - CONTROL + <letter>, stock P; absent on old files -> the
   *  defaults: off / 'P' / 'right' - the same absent-field mechanism, NO
   *  schema bump; NO scale key - the panel is a fixed compact size). */
  advancedOverlayEnabled: boolean;
  advancedOverlayHotkeyLetter: string;
  advancedOverlayPosition: 'left' | 'right';
  arcSleep: ArcSleepSettings;
  /** Static Graphics-tab FPS cap retained underneath Arc Sleep's dynamic target. */
  arcSleepFrameLimitBase: { enabled: boolean; value: number } | null;
}

/** Profiles IPC envelope: the list + the persisted settings in one response. */
export interface ProfilesEnvelope {
  profiles: Profile[];
  settings: ProfileSettingsState;
}

/** Result of one DXGI fps-poll (null when FPS is unavailable). */
export interface FpsSample {
  fps: number | null;
  frameTimeMs: number | null;
  gpuBusy: number | null;
  /** M12: the window AVERAGE fps - the harmonic mean (the
   *  frame-weighted mean of the frame times over the 30 s ring, converted);
   *  the same 60-frame floor as the percentiles. The overlay FPS-row AVG
   *  field. */
  avgFps: number | null;
  /** M7a: the 1% Low / 99% FPS percentile stats (null until the sampler's
   *  60-frame floor is reached - the honest '-' on the overlay FPS row). */
  low1Pct: number | null;
  /** M12/M13: the 0.1% Low - the worst-0.1% tail (the ceil(0.999N) boundary +
   *  the weighted tail average); null below the >= 300-frame floor (the
   *  honest '-' on the overlay FPS row - at 300 the tail is the single
   *  worst frame, a noisy-but-honest minimum vs the research's ~1000-frame
   *  recommendation). */
  low01Pct: number | null;
  p99: number | null;
  /** M10a: the foreground window's graphics API - 'dx12' | 'vulkan' |
   *  'dx11' | 'dx10' | 'dx9' | 'opengl' (M10b: dx9 - the DirectX-9
   *  detection; M12: dx10 - the DirectX-10 detection completeness);
   *  null when nothing is detected (the overlay FPS-row badge field
   *  vanishes - the honest "if it's none, it won't display anything"). */
  api: string | null;
}

// ---------------------------------------------------------------------------
// M2D - mock featuresets (mock mode only)
// ---------------------------------------------------------------------------

/** One mock distribution file (mock/featuresets/<id>.json). */
export interface FeaturesetInfo {
  id: string;
  name: string;
  tag: string;
}

/** mock:list-featuresets response (channel absent in real mode). */
export interface MockFeaturesetsResponse {
  featuresets: FeaturesetInfo[];
  current: string;
}

/** mock:set-featureset response - everything the UI renders from one swap. */
export interface MockSwapResponse {
  featureset: FeaturesetInfo;
  /** Stable key for the requested physical slot, independent of new ids. */
  activeDeviceKey: string;
  devices: DeviceInfo[];
  caps: Capabilities;
  state: DeviceState;
  health: HealthReport;
  /** The featureset's display-driver registry date (null when unverified). */
  driverDate: string | null;
}

// ---------------------------------------------------------------------------
// M8 - the Graphics tab (the IGCL 3D-feature surface)
// ---------------------------------------------------------------------------

/** M8: the XeSS frame-generation override options (the IGCL enum values). */
export type FrameGenOverride = 'app-choice' | '2x' | '3x' | '4x';

/** M8: the frame-synchronization (flip-mode) options (the IGCL flag values). */
export type FlipMode = 'application-default' | 'vsync-on' | 'vsync-off' | 'smooth-sync' | 'speed-frame' | 'smart-vsync';

/** M8: the low-latency mode options (the IGCL enum values). */
export type LowLatency = 'off' | 'on' | 'on-boost';

/** Intel integrated/mobile Endurance Gaming control modes. */
export type EnduranceGaming = 'off' | 'on' | 'auto';

/** Intel Graphics Software's battery-mode preset targets. */
export type EnduranceGamingMode = 'performance' | 'balanced' | 'battery';

/** M8 apply intent; an absent field = leave the driver value untouched. */
export interface GraphicsSettings {
  sharpening?: { enabled: boolean; percentage: number };
  enduranceGaming?: EnduranceGaming;
  enduranceGamingMode?: EnduranceGamingMode;
  sharedMemoryOverride?: { enabled: boolean; percentage: number };
  frameGenOverride?: FrameGenOverride;
  flipMode?: FlipMode;
  frameLimit?: { enabled: boolean; value: number };
  lowLatency?: LowLatency;
  prebuiltShaderDownload?: boolean;
}

/** M8: the driver read-back (getGraphicsSettings) - never throws; the
 *  all-false/null shape is the honest "not supported on this GPU" degrade. */
export interface GraphicsState {
  supported: {
    frameGen: boolean;
    flipModes: boolean;
    frameLimit: boolean;
    lowLatency: boolean;
    enduranceGaming?: boolean;
    sharedMemoryOverride?: boolean;
    prebuiltShaderDownload?: boolean;
    sharpening?: boolean;
  };
  /** M8: the driver's SupportedTypes-gated option lists (Speed Sync etc.) -
   *  the page's dropdown gating source. */
  supportedOptions: {
    frameGen: FrameGenOverride[];
    flipModes: FlipMode[];
    lowLatency: LowLatency[];
    enduranceGaming?: EnduranceGaming[];
    enduranceGamingModes?: EnduranceGamingMode[];
  };
  frameLimitRange: { min: number; max: number; step: number; default: number } | null;
  /** The active FPS limiter provider; IGCL is used when RTSS is unavailable. */
  frameLimitSource?: 'rtss' | 'igcl';
  /** IGCL FRAME_LIMIT FeatureMiscSupport explicitly contains LIVE_CHANGE. */
  frameLimitLiveChange?: boolean;
  sharedMemoryRange?: { min: number; max: number; step: number; default: number } | null;
  values: {
    frameGenOverride: FrameGenOverride | null;
    flipMode: FlipMode | null;
    frameLimit: { enabled: boolean; value: number } | null;
    lowLatency: LowLatency | null;
    enduranceGaming?: EnduranceGaming | null;
    enduranceGamingMode?: EnduranceGamingMode | null;
    sharedMemoryOverride?: { enabled: boolean; percentage: number } | null;
    prebuiltShaderDownload?: boolean | null;
    sharpening?: { enabled: boolean; percentage: number } | null;
  };
  sharpeningRange?: RangeInfo | null;
  sharpeningReason?: string | null;
  sharpeningPerAppSupport?: boolean;
  sharpeningLiveChange?: boolean;
  /** B3: why this adapter's driver controls are unavailable. The member is
   *  ABSENT when the driver genuinely reports zero 3D features - absence keeps
   *  the four "Not supported on this GPU." cards. */
  unavailable?: { code: string; message: string } | null;
}

/** M8: the graphics:apply envelope - the FRESH read-back (graphicsState)
 *  for the page's per-control refresh after every apply. */
export interface GraphicsApplyResponse {
  ok: boolean;
  perControl: Record<string, PerControlResult>;
  graphicsState: GraphicsState | null;
}

// ---------------------------------------------------------------------------
// M10b - the Graphics "Display" view (the IGCL display-output surface)
// ---------------------------------------------------------------------------

/** M10b: the display-view apply intent for ONE display (an absent field =
 *  leave the driver value untouched). The canonical strings mirror the
 *  main-side contract (backend.interface.js option lists); the scalingMode
 *  values are the driver's scaling-type FLAG names. */
export interface DisplaySettings {
  quantizationRange?: 'default' | 'limited' | 'full';
  wireFormat?: { model: 'RGB' | 'YCbCr420' | 'YCbCr422' | 'YCbCr444'; depth: number };
  /** Raw IGCL ordinary scaling type used behind the IGS-style view. */
  scalingMode?: 'identity' | 'centered' | 'stretched' | 'aspect-ratio-centered-max' | 'custom';
  /**
   * IGS Display > Scaling Method. The available values depend on the
   * selected Scaling Mode: GPU uses the raw GPU scaler flags, Display uses
   * Maintain Display Scaling/Custom, and Retro uses its two retro methods.
   */
  displayScalingMethod?: 'maintain-display-scaling' | 'custom' | 'centered' | 'stretched' | 'aspect-ratio-centered-max' | 'integer' | 'nearest-neighbour';
  /** Custom GPU-scaling percentages from ctl_scaling_settings_t. */
  scalingCustom?: { x: number; y: number; hardwareModeSet?: boolean };
  /** Legacy retro-scaling shape retained for older callers. */
  scalingMethod?: { enabled: boolean; method: 'integer' | 'nearest-neighbour' };
  /** IGS global Variable Refresh Rate mode. */
  globalVrrMode?: 'fullscreen' | 'fullscreen-windowed' | 'disabled';
  /** IGS Variable Refresh Rate enabled/disabled switch. */
  variableRefreshRate?: boolean;
  /**
   * Intel Arc Sync custom refresh window. An object selects the driver's
   * Custom profile with that exact window; `null` restores the driver's own
   * window. Absent means "leave the driver value untouched".
   */
  arcSyncRange?: { minHz: number; maxHz: number } | null;
  vrrMode?: 'recommended' | 'excellent' | 'good' | 'compatible' | 'off' | 'vesa' | 'custom';
  hue?: number;
  saturation?: number;
  brightness?: number;
  contrast?: number;
  /** Explicitly confirms that the first Arc Power color apply may replace
   * the matching IGS color adjustment, which Arc Power cannot read back. */
  replaceExistingColorSettings?: boolean;
}

export interface GameProfileGraphics {
  sharpening?: { enabled: boolean; percentage: number };
  enduranceGaming?: 'off' | 'on';
  frameGenOverride?: FrameGenOverride;
  flipMode?: FlipMode;
  frameLimit?: { enabled: boolean; value: number };
  lowLatency?: LowLatency;
}

export interface GameApplication {
  exePath: string;
  processName: string;
  displayName: string;
  source: 'scan' | 'manual';
  artwork?: string;
  /** Optional local game banner cached by the main-process catalog. */
  banner?: string;
}

export interface GameCatalogEntry extends GameApplication {
  createdAt: string;
  updatedAt: string;
}

/** Driver-verified features that can be saved against one executable. */
export interface GameProfileCapabilities {
  enduranceGaming: boolean;
  /** XeFG is the per-game frame-generation multiplier exposed by IGCL. */
  xeFg: boolean;
  xeFgOptions: FrameGenOverride[];
  sharpening: boolean;
  sharpeningRange?: RangeInfo | null;
  sharpeningReason?: string | null;
  sharpeningLiveChange?: boolean;
  reason?: string | null;
  xeFgReason?: string | null;
}

export interface GameGpuProfile {
  /** Stable physical GPU identity; null is retained only for legacy entries. */
  deviceKey: string | null;
  deviceName?: string | null;
  enabled: boolean;
  tuningProfileId: string | null;
  graphics: GameProfileGraphics;
  createdAt?: string;
  updatedAt?: string;
}

export interface GameSettingsRecord {
  exePath: string;
  /** Legacy aliases retained for older sidecars/callers; new UI uses gpuProfiles. */
  enabled: boolean;
  tuningProfileId: string | null;
  graphics: GameProfileGraphics;
  /** One independent Game Profile assignment per physical GPU. */
  gpuProfiles: GameGpuProfile[];
  createdAt: string;
  updatedAt: string;
}

export interface GameAssociation {
  id: string;
  profileId: string;
  exePath: string;
  processName: string;
  displayName: string;
  source: 'scan' | 'manual';
  artwork?: string;
  banner?: string;
  enabled: boolean;
  graphics: GameProfileGraphics;
  createdAt: string;
  updatedAt: string;
}

/** A stored association that points at a non-game binary and needs the user's attention. */
export interface GameCatalogAttention {
  exePath: string;
  displayName: string;
  profileId: string;
  reason: 'installer-executable';
}

export interface GameProfilesEnvelope { associations: GameAssociation[]; }
export interface GameCatalogEnvelope { catalog: GameCatalogEntry[]; settings: GameSettingsRecord[]; attention?: GameCatalogAttention[]; }

/** Phase 3B: per-game completed-session summaries (native sidecar rows). */
export type { GameSession, GameSessionMetric } from './pure/game-session.ts';

/** A capability/value pair used for Display rows that may be exposed by one
 * driver family but not another. `controllable` is never inferred from a
 * value: it is only true when the backend has a verified write + read-back
 * contract. */
export interface DisplayCapability<T> {
  value: T | null;
  /** Persisted Arc Power intent when the driver has no live getter. This is
   * never represented as native `value` or claimed to be a live read-back. */
  desiredValue?: T;
  /** True after the backend accepted a write for this managed value. */
  lastSent?: boolean;
  supported: boolean | null;
  controllable: boolean;
  reason: string | null;
  source: string;
}

/** M10b: the driver read-back (getDisplaySettings) - never throws; the
 *  { displays: [] } shape is the honest "no display outputs" degrade (the
 *  no-controls surface the page renders honestly). */
export interface DisplayState {
  deviceKey?: string | null;
  adapterName?: string | null;
  /** The keyed read declined because the selected adapter's identity could
   *  not be verified (a transient, retryable condition). No display output
   *  was enumerated, so `displays` is empty and no key is claimed - the page
   *  must not render this as "this GPU has no displays". */
  identityUnavailable?: boolean;
  displays: Array<{
    id: number;
    /** Stable physical output identity. Ordinal `id` is display-only and is
     * never accepted by the write path. */
    displayKey?: string | null;
    identityVerified?: boolean;
    name: string | null;
    adapterName?: string | null;
    connection: 'DisplayPort' | 'HDMI' | 'DVI' | 'MIPI' | 'CRT' | 'Unknown';
    resolution: { width: number; height: number } | null;
    refreshRate: number | null;
    colorDepth: number | null;
    colorFormat: string | null;
    quantizationRange: 'default' | 'limited' | 'full' | null;
    scalingMode: string | null;
    /** Active/native scaler state returned directly by IGCL. The renderer
     * keeps this diagnostic value separate while mirroring IGS's preferred
     * selection for the user-facing scaling selector at native timing. */
    preferredScalingMode?: string | null;
    /** Selected mode, separate from the native active scaler. An Arc-owned
     * Display choice is valid only while its native fingerprint matches. */
    scalingPreference?: 'gpu-scaling' | 'display-scaling' | null;
    scalingPreferenceSource?: 'arc-selection' | 'igcl-preferred' | null;
    customScalingPreference?: { x: number; y: number } | null;
    scalingDetails?: { customX: number; customY: number; hardwareModeSet: boolean; preferredScalingType: string | null } | null;
    scalingMethod?: DisplayCapability<{ enabled: boolean; method: 'integer' | 'nearest-neighbour' | null }>;
    vrrMode?: DisplayCapability<'recommended' | 'excellent' | 'good' | 'compatible' | 'off' | 'vesa' | 'custom'>;
    globalVrrMode?: DisplayCapability<'fullscreen' | 'fullscreen-windowed' | 'disabled'>;
    variableRefreshRate?: DisplayCapability<boolean>;
    vrrCurrentRange?: DisplayCapability<string>;
    vrrMaximumRange?: DisplayCapability<string>;
    hdcpSupport?: DisplayCapability<boolean>;
    fourKSupport?: DisplayCapability<boolean>;
    hdrSupport?: DisplayCapability<boolean>;
    hue?: DisplayCapability<number>;
    saturation?: DisplayCapability<number>;
    brightness?: DisplayCapability<number>;
    contrast?: DisplayCapability<number>;
    supportedOptions: {
      scalingModes: string[];
      scalingMethods: string[];
      vrrModes: string[];
      globalVrrModes: string[];
      wireFormats: string[];
      bpcDepths: number[];
      quantizationRanges: string[];
      colorRanges?: Record<string, { min: number; max: number; step: number; default?: number }>;
    };
    flags: { active: boolean; attached: boolean; dongleConnected: boolean; ditheringEnabled: boolean };
    arcSync: {
      supported: boolean;
      minRefreshHz: number | null;
      maxRefreshHz: number | null;
      profile: string | null;
      /** Native-only: the profile setter exists AND IGSC is fully available.
       *  Absent on payloads from hosts that do not project the write contract. */
      writable?: boolean;
      /** The window this control may admit: the display's own Windows mode list
       *  at the resolution in use intersected with the monitor window. `null`
       *  when either half is missing or the intersection is degenerate. */
      rangeBounds?: { minHz: number; maxHz: number } | null;
      /** The current profile's window, used to seed the range editor. */
      currentRange?: { minHz: number; maxHz: number } | null;
    };
  }>;
}

/** M10b: the display:apply envelope - the FRESH read-back (displayState)
 *  for the page's per-control refresh after every apply. */
export interface DisplayApplyResponse {
  ok: boolean;
  perControl: Record<string, PerControlResult>;
  displayState: DisplayState | null;
}

// Recording settings and renderer tabs. Encoder support is deliberately
// represented as three facts: enumeration is not hardware validation, and
// AV1 may only become supported after a real start succeeds.
export type RecordingMode = 'manual' | 'clips';
export type RecordingTab = 'manual' | 'clips' | 'audio';
export type RecordingResolution = 'default' | '480p' | '720p' | '900p' | '1080p' | '1440p' | '4k';
export interface RecordingHotkeys { toggle: string; saveClip: string; screenshot: string; marker: string; }
export type RecordingAudioSourceMode = 'system' | 'custom';
export type RecordingCaptureTargetType = 'display' | 'window';
export type RecordingCaptureColorMode = 'auto' | 'sdr' | 'hdr';
export interface RecordingCaptureTarget {
  type: RecordingCaptureTargetType;
  displayId: string;
  windowHandle: number;
  processName: string;
  executablePath?: string;
  windowTitle: string;
  windowClass?: string;
}
export interface RecordingCaptureDisplay {
  id: string;
  label: string;
  handle: number;
  x: number;
  y: number;
  width: number;
  height: number;
  primary: boolean;
  hdr?: boolean;
}
export interface RecordingCaptureWindow {
  handle: number;
  title: string;
  processName: string;
  executablePath?: string;
  windowClass?: string;
  x: number;
  y: number;
  width: number;
  height: number;
}
export interface RecordingCaptureTargets {
  displays: RecordingCaptureDisplay[];
  windows: RecordingCaptureWindow[];
}
export interface RecordingMicrophoneSettings { enabled: boolean; deviceId: string; volume: number; mono: boolean; }
export interface RecordingSystemAudioSettings { enabled: boolean; deviceId: string; volume: number; }
export interface RecordingAudioSettings {
  microphone: RecordingMicrophoneSettings;
  system: RecordingSystemAudioSettings;
  sourceMode: RecordingAudioSourceMode;
  customProcesses: string[];
}
export type RecordingSettingsPatch = Partial<Omit<RecordingSettings, 'hotkeys' | 'audio'>> & {
  hotkeys?: Partial<RecordingHotkeys>;
  audio?: Partial<Omit<RecordingAudioSettings, 'microphone' | 'system'>> & {
    microphone?: Partial<RecordingMicrophoneSettings>;
    system?: Partial<RecordingSystemAudioSettings>;
  };
};
export type RecordingTargetUsage = 'quality' | 'balanced' | 'speed';
export interface RecordingSettings {
  location: string;
  runtimePath: string;
  mode: RecordingMode;
  fps: number;
  resolution: RecordingResolution;
  encoderId: string;
  rateControl: 'CBR' | 'VBR' | 'CQP' | 'ICQ';
  bitrateKbps: number;
  maxBitrateKbps: number;
  rateControlQuality: number;
  /** Intel QSV only. Seconds between keyframes (1, 2, 4 or 6), or null for the per-codec Auto default (H.264: 1s, otherwise 2s). */
  keyframeIntervalSec: number | null;
  /** Intel QSV only. Target usage preset, or null for Auto (plugin: TU4 Balanced; built-in QSV: quality/TU1). */
  targetUsage: RecordingTargetUsage | null;
  /** Intel QSV only. B-frames (0-3), or null for Auto (H.264: 0, otherwise 3). */
  bFrames: number | null;
  captureTarget: RecordingCaptureTarget;
  captureColorMode: RecordingCaptureColorMode;
  showCursor: boolean;
  replayLengthSec: number;
  instantReplayAutoStart: boolean;
  replayMarkersEnabled: boolean;
  audio: RecordingAudioSettings;
  hotkeys: RecordingHotkeys;
}
export interface RecordingMarker { id: string; sessionId?: string; clipId?: string; atMs: number; label: string; createdAt: string; }
export interface RecordingAudioDevice { id: string; deviceId: string; name: string; }
export interface RecordingEncoderState {
  type: string;
  description: string;
  /** Optional adapter identity supplied by runtimes that enumerate encoders per GPU. */
  deviceKey?: string | null;
  deviceName?: string | null;
  adapterName?: string | null;
  gpuName?: string | null;
  enumerated: boolean;
  probeValid: boolean;
  startTested: boolean;
  startSupported: boolean;
  code: number | null;
  status: string;
}
export interface RecordingEngineState {
  available: boolean;
  running: boolean;
  mode: 'video' | 'replay' | null;
  /** Both capture modes may be active at the same time. */
  activeModes?: { video: boolean; replay: boolean };
  /** A native start handshake is pending; it is not active until STARTED. */
  startingModes?: { video: boolean; replay: boolean };
  startedAt: number | null;
  sessionId?: string | null;
  error: string | null;
  encoders: RecordingEncoderState[];
  audioInputs: RecordingAudioDevice[];
  audioOutputs: RecordingAudioDevice[];
  /** True after the bundled recording runtime has answered its inventory probe. */
  probeComplete?: boolean;
  hotkeys: { registered: Record<string, string>; conflicts: Record<string, string>; error: string | null };
  lastEvent?: Record<string, unknown> | null;
  instantReplaySave?: InstantReplaySaveState;
}
export type InstantReplaySaveStatus = 'idle' | 'saving' | 'ready' | 'error';
export interface InstantReplaySaveState {
  status: InstantReplaySaveStatus;
  error: string | null;
  outputPath: string | null;
  updatedAt: number | null;
}
export type RecordingAction = 'start' | 'stop' | 'saveClip' | 'screenshot';
/** Raw main-process engine state; the renderer-only hotkeys envelope is added by IPC state pushes. */
export type RecordingActionState = Omit<RecordingEngineState, 'hotkeys'>;
export interface RecordingActionResult {
  action: RecordingAction;
  ok: boolean;
  error: string | null;
  outputPath?: string;
  preActionMode?: RecordingEngineState['mode'];
  requestedMode?: RecordingEngineState['mode'];
  didStop?: boolean;
  state?: RecordingActionState | null;
  instantReplaySave?: InstantReplaySaveState;
}
export interface RecordingNotification {
  variant: 'success' | 'error' | 'info';
  title: string;
  message: string;
  durationMs?: number;
}
export interface RecordingApmSample {
  atMs: number;
  apm: number;
}
export interface RecordingClip {
  id: string;
  fileName: string;
  relativePath: string;
  createdAt: string;
  modifiedAt?: string;
  byteLength?: number;
  thumbnailUrl?: string;
  markerSummaries?: RecordingMarker[];
  apmSamples?: RecordingApmSample[];
  apmAverage?: number;
  apmPeak?: number;
  apmAvailable?: boolean;
  editorVersion?: number;
}
export interface RecordingStorageInfo {
  location: string;
  freeBytes: number | null;
  totalBytes: number | null;
}
export interface RecordingClipDeleteResult {
  ok: boolean;
  id: string;
  removed: boolean;
  reason: 'unavailable' | 'not-found' | 'unsafe-path' | 'delete-failed' | 'unsupported-platform' | null;
}
export type RecordingEditorState = 'queued' | 'running' | 'ready' | 'cancelled' | 'error';
export interface RecordingEditorArtifact {
  kind: 'gif';
  fileName: string;
  relativePath: string;
  extension: '.gif';
  durationMs: number;
  fps: number;
  width: number;
}
export interface RecordingEditorJob {
  jobId: string;
  state: RecordingEditorState;
  progress: number;
  clip?: RecordingClip;
  artifact?: RecordingEditorArtifact;
  error?: string;
}
export interface RecordingSettingsSaveResult {
  settings: RecordingSettings;
  hotkeys: RecordingEngineState['hotkeys'];
}

/** Screen sharpening is shared across GPUs and controlled by the active window. */
export interface PostprocessSharpeningValue {
  enabled: boolean;
  percentage: number;
}
export interface ArcSuperResolutionValue {
  enabled: boolean;
}
export interface ArcSuperResolutionState {
  value: ArcSuperResolutionValue;
  runtimeReady: boolean;
  /** B5: the ASR effect's own capture gate. Absent (older payloads, the
   *  Electron dev provider, the native mock) means "not paused". */
  asrPaused?: boolean;
  requiresRestart: false;
  active: boolean;
  reason?: string | null;
  selection?: PostprocessWindowSelection;
}
export interface PostprocessWindowSelection {
  phase: 'idle' | 'countdown' | 'selected';
  secondsRemaining: number;
  targetName: string | null;
}

export interface PostprocessScaleHotkeyState {
  accelerator: string;
  registered: boolean;
  reason?: string | null;
}
export interface PostprocessSharpeningGlobal {
  value: PostprocessSharpeningValue;
  overrideCount: number;
  runtimeReady: boolean;
  /** B5: true when this build carries no screen capture, so Scale cannot run.
   *  Absent (older payloads, the Electron dev provider) means "not paused". */
  capturePaused?: boolean;
  /** B5: the ASR effect's own gate; independent of `capturePaused`. Absent
   *  (older payloads, the Electron dev provider) means "not paused". */
  asrPaused?: boolean;
  provider: 'screen' | 'managed';
  requiresRestart: boolean;
  launchSupported?: boolean;
  active?: boolean;
  reason?: string | null;
  selection?: PostprocessWindowSelection;
  legacyIntegrations?: Array<{ exePath: string; mode: 'direct' | 'optiscaler' }>;
  legacyManifestPath?: string;
  legacyManifestStatus?: 'clear' | 'found' | 'unreadable';
  legacyManifestReason?: string;
}
export type PostprocessGlobalSettingsUpdate =
  | { kind: 'sharpening'; revision: number; state: PostprocessSharpeningGlobal }
  | { kind: 'asr'; revision: number; state: ArcSuperResolutionState };
