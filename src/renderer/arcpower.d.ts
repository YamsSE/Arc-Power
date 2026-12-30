// Arc Power - ambient declaration of the preload bridge (`window.arcPower`).
// The bridge is exposed by src/preload.cjs via contextBridge; the renderer
// never touches ipcRenderer directly. Channel whitelist + payload validation
// live in src/main/ipc-core.js - this type mirrors that contract.

import type {
  ApplyResponse,
  AdvancedOverlaySettings,
  AdvancedOverlayState,
  ArcSleepSnapshot,
  AutoOcGate,
  Capabilities,
  DeviceInfo,
  DeviceState,
  GameApplication,
  GameAssociation,
  GameProfileCapabilities,
  GameSession,
  GameProfilesEnvelope,
  DisplayApplyResponse,
  DisplaySettings,
  DisplayState,
  ElevationState,
  FpsSample,
  GraphicsApplyResponse,
  GraphicsSettings,
  GraphicsState,
  ArcSuperResolutionValue,
  ArcSuperResolutionState,
  PostprocessSharpeningValue,
  PostprocessSharpeningGlobal,
  PostprocessWindowSelection,
  PostprocessScaleHotkeyState,
  PostprocessGlobalSettingsUpdate,
  HealthReport,
  MockFeaturesetsResponse,
  MockSwapResponse,
  OverlaySettings,
  OverlayState,
  Profile,
  ProfileSettingsUpdateRequest,
  ProfileSettingsUpdateResult,
  ProfilesEnvelope,
  ProfileSettingsState,
  PowerLimitsRead,
  VoltageOffsetRead,
  RegistryCatalogResponse,
  RegistryApplyResponse,
  RtssStartupState,
  RecordingClip,
  RecordingMarker,
  RecordingClipDeleteResult,
  RecordingCaptureTargets,
  RecordingEngineState,
  RecordingActionResult,
  RecordingNotification,
  RecordingSettingsSaveResult,
  RecordingSettings,
  RecordingSettingsPatch,
  RecordingStorageInfo,
  RecoveryTransactionReply,
  RecoveryTransactionRequest,
  RecordingEditorJob,
  ResetResponse,
  Settings,
  OcMode,
  StartupGetState,
  SysInfo,
  TelemetrySample,
  StabilityReport,
  StabilityRunRequest,
  StabilityRunStatus,
  OverlayLayout,
  OverlayLayoutsEnvelope,
  PcieCheckReply,
  PcieCheckRequest,
  StreamScene,
  StreamStatus,
  VendorDeviceInfo,
} from './types.ts';
import type { IntelDriverChangelogEntry } from './pure/intel-driver-updates.ts';
import type { DriverVersionTransition } from './pure/driver-rollback.ts';
import type { RgbEffectPlayPayload, RgbWireZones } from './pure/rgb-support.ts';
import type { RgbProfileListData, RgbProfileSaveInput, RgbStoredProfile } from './pure/rgb-profiles.ts';

export interface DeviceSelectionPayload {
  deviceId: number;
  deviceKey: string | null;
  /** Main-renderer monotonic session generation; omitted by legacy callers. */
  selectionGeneration?: number;
  caps: Capabilities;
  state: DeviceState;
}

/** M3-C-E: keyed capability/state refresh after an OC-mode write. A null
 * pair is an explicit invalidation when the mode changed but readback failed. */
/** One Auto Tuning run a WebView2 process death interrupted, snapshotted by
 *  the host BEFORE reconciliation may clear its journal. mode is the modal
 *  tab the sweep was running on: 'core' (Overclock) or 'vf' (Undervolt). */
export interface InterruptedRunPayload {
  runId: string;
  deviceKey: string;
  mode: 'core' | 'vf';
  stage?: string | null;
  /** Verified summary snapshotted before recovery cleared the journal.
   *  UNTRUSTED: the Auto Tuning modal validates every field before offering
   *  a retest. Absent on an older host, which degrades to no retest. */
  verified?: {
    targetMhz?: number;
    lastVerifiedMhz?: number;
    verifiedCurve?: Array<{ voltageV: number; freqMhz: number }>;
  } | null;
}

export interface RenderProcessRestartedPayload {
  reason?: string;
  kind?: string | null;
  process?: string | null;
  recovery?: string | null;
  takeover?: string | null;
  settled?: boolean;
  interruptedRun?: InterruptedRunPayload | null;
}

/** Host-generated correlation values, never authorization credentials. */
export type RecoveredRetestStatus =
  | { state: 'available'; offerId: string; revision: string }
  // The host names the gate that is unproven; the renderer never maps it to an
  // action it was not offered.
  | { state: 'blocked'; reason: 'recovery_pending' | 'authority_unproven' | 'reconciliation_required' | 'device_unavailable' | (string & {}) }
  | { state: 'unavailable'; reason: 'no_proven_candidate' | 'not_supported' }
  | { state: 'consumed' } | { state: 'stale' }
  // Durable phases reported after a start: a reload maps them to the same
  // honest state and never claims success before the committed marker.
  | { state: 'committed' }
  | { state: 'restored' }
  | { state: 'in_progress'; phase?: 'intent' | 'applying' | 'running' }
  | { state: 'recovery_blocked'; reason?: 'recovery_pending' | 'restore_verified_pending_clear' };
export interface StartRecoveredRetestRequest { offerId: string; revision: string }
export type StartRecoveredRetestResult = { outcome: 'started' } | { outcome: 'rejected'; status: RecoveredRetestStatus };

export interface RenderProcessFailedPayload {
  reason?: string;
  kind?: string | null;
  kindCode?: number | null;
  process?: string | null;
  fatal?: boolean;
}

interface OcModeUpdatedPayload {
  deviceId: number;
  deviceKey: string | null;
  ocMode: OcMode;
  caps: Capabilities | null;
  state: DeviceState | null;
  revision: number;
}

/** DriverMonitor persistence reply: the latest observation per durable
 *  device key plus the recorded version transitions. */
export interface VfDiagnosticPoint {
  idx: number;
  reqNormFMhz: number;
  reqNormVMv: number;
  effNormFMhz: number;
  effNormVMv: number;
  deltaFMhz: number;
  deltaVMv: number;
  toleranceFMhz: number;
  toleranceVMv: number;
}

export interface VfRollbackDiagnostic {
  attempted: boolean;
  setterCount: number;
  reason: string;
}

export interface VfDiagnostic {
  code: string;
  phase: string;
  points: VfDiagnosticPoint[];
  flags: string[];
  setterCount: number;
  rollback: VfRollbackDiagnostic;
  verifyReason: string;
  proofSource: string;
}
/** The schema-v2 VF block of a durable live-sweep record. */
export interface AutoOcJournalVf {
  pointIndex: number;
  pointVoltageV: number;
  targetFreqMhz: number;
  voltageTrialMv: number;
  step: number;
  stockCurve: Array<{ voltageV: number; freqMhz: number }>;
  restoreCurve: Array<{ voltageV: number; freqMhz: number }>;
  verifiedCurve: Array<{ voltageV: number; freqMhz: number }>;
}

/** One durable live-sweep record (src-tauri/src/backend/auto_oc.rs). */
export interface AutoOcJournal {
  schemaVersion: number;
  runId: string;
  deviceKey: string;
  phase: 'applying' | 'soaking' | 'step-back' | 'restoring' | 'completed';
  attempt: number;
  targetMhz: number;
  lastVerifiedMhz: number;
  stockPowerLimit: number | null;
  stockTempLimit: number | null;
  stockFanMode: string | null;
  /** Raw live offsets captured before the first write (restore baseline).
   *  Voltage stays in the RAW control unit (mV on a percent-shaped B580).
   *  Absent in journals written before the staged sweep. */
  stockVoltOffsetRaw?: number | null;
  stockFreqOffsetMhz?: number | null;
  /** Raw VRAM clock captured before the first write. */
  stockVramFreqOffset?: number | null;
  startedAt: string;
  updatedAt: string;
  /** Optional staged-sweep context: the control this write belongs to.
   *  Schema v2 uses 'pl' | 'vf' | 'validate'; v1 keeps 'pl' | 'voltage' | 'core' | 'vram'.
   *  Absent in journals written before the staged sweep. */
  stage?: 'pl' | 'voltage' | 'core' | 'vram' | 'vf' | 'validate' | null;
  /** Optional display-unit control value being written (W, V or MHz). */
  target?: number | null;
  /** Schema-v2 VF block. Absent on v1 records and on scalar-only writes. */
  vf?: AutoOcJournalVf | null;
  /** Renderer-recorded evidence that the user accepted a blocked TDR policy
   *  gate for this sweep. Optional; absent in older journals. */
  tdrPolicyOverride?: boolean;
  /** The host TDR verdict the override accepted, persisted as evidence. */
  tdrPolicy?: unknown;
}
export interface DriverMonitorStatus {
  schemaVersion: number;
  observations: Record<string, unknown>;
  /** Transition log; the wire payload is keyed by dedupeKey today, so readers
   *  must use the tolerant `parseDriverTransitions` helper. */
  /** Keyed by dedupeKey in both backends; use parseDriverTransitions() to read it. */
  transitions: Record<string, DriverVersionTransition>;
}

export interface IntelDriverDownloadProgress {
  kind: 'arc' | 'pro';
  version: string;
  bytesDownloaded: number;
  totalBytes: number;
  percent: number;
}

export interface IntelDriverActiveDownload {
  kind: 'arc' | 'pro';
  version: string;
  bytesDownloaded: number;
  totalBytes: number;
  percent: number;
  startedAtMs: number;
}

export interface IntelDriverLibraryRelease {
  version: string;
  releaseDate: string | null;
  changelog: string[];
  changelogSections?: IntelDriverChangelogEntry[];
  sizeBytes: number | null;
  officialPageUrl: string;
}

/** Physical-pixel rect converted to CSS pixels by the native host. */
export interface TrayMenuRect {
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface TrayMenuProfile {
  id: string;
  label: string;
  checked: boolean;
}

export interface TrayMenuOpenPayload {
  theme: string;
  profiles: TrayMenuProfile[];
  anchor: TrayMenuRect;
  workArea: TrayMenuRect;
  monitorArea?: TrayMenuRect;
}

export type TrayMenuCommand =
  /**
   * `panels` are the visible panel rectangles inside `bounds` (window-relative
   * CSS px). The host clips the hit region to them so the transparent area
   * between and beside the panels stays click-through.
   */
  | { op: 'bounds'; bounds: TrayMenuRect; panels?: TrayMenuRect[] }
  | { op: 'shown' }
  | { op: 'action'; id: string }
  | { op: 'dismiss' };

/** Latest-release changelog payload for the first-launch window. */
export interface ChangelogLatest {
  version: string;
  name: string | null;
  body: string | null;
  htmlUrl: string | null;
  publishedAt: string | null;
}

export interface StabilityLivenessChallenge {
  challengeId: string;
  runId: string;
  generation: number;
  issuedAtMs: number;
  deadlineMs: number;
}

export type StabilityLivenessAck = Pick<StabilityLivenessChallenge, 'challengeId' | 'runId' | 'generation'>;
export interface StabilityLivenessAckResult { accepted: boolean; reason?: string }
export interface RunnerLease { runId: string; generation: number }
export interface RunnerActionOptions { runnerLease?: RunnerLease }

export interface ArcPowerApi {
  health(): Promise<HealthReport>;
  listDevices(): Promise<DeviceInfo[]>;
  /** M29: persisted GPU selection (numeric id + durable PCI/BDF key). */
  deviceGet(): Promise<{ deviceId: number | null; deviceKey: string | null }>;
  /** M151: automatic startup focus; read-only and not a persisted setting. */
  devicePreferredGet(): Promise<{ deviceId: number | null; deviceKey: string | null }>;
  /** Main-renderer monotonic selection generation, for reload-safe handshakes. */
  deviceSelectionGenerationGet(): Promise<{ generation: number }>;
  /** Persist the selected GPU and its stable identity. */
  deviceSet(selection: number | { deviceId: number; deviceKey?: string }): Promise<{ deviceId: number | null; deviceKey?: string | null }>;
  /** M31: the Advanced Overlay asks the main renderer to switch by durable key. */
  deviceSelectionRequest(deviceKey: string): Promise<{ accepted: boolean }>;
  /** M31: the main renderer publishes its atomic caps/state selection pair. */
  deviceSelectionPush(payload: DeviceSelectionPayload): Promise<{ accepted: boolean }>;
  getCapabilities(deviceId: number): Promise<Capabilities>;
  getCurrentSettings(deviceId: number): Promise<DeviceState>;
  /** M17f: the sysman PL2 read-out ({ sustainedW, burstW, peakW } when the
   *  sysman layer answers, null when absent - the power-limit card's PL2
   *  line; never throws). M17f (step-4 N2): DEVICE-SCOPED like every read
   *  channel - the domain is per-device. */
  powerLimitsRead(deviceId: number): Promise<PowerLimitsRead | null>;
  /** Read the legacy Sysman voltage target/offset used by Alchemist tuning. */
  voltageOffsetRead(deviceId: number): Promise<VoltageOffsetRead | null>;
  /** M8 (the Graphics tab): the 3D-feature read (never throws - the
   *  all-false/null state is the honest "not supported on this GPU" degrade).
   *  NEVER called with a null deviceId - the no-Intel page guard renders
   *  'No GPU available.' first. */
  graphicsGet(deviceId: number, expectedDeviceKey?: string): Promise<GraphicsState>;
  /** Fast Arc Sleep Base FPS Cap read; bypasses serialized writes and bounds RTSS waiting. */
  arcSleepBaseCapGet(deviceId: number, expectedDeviceKey?: string): Promise<GraphicsState>;
  /** M8: apply graphics settings - the DEDICATED apply path (NO OC waiver,
   *  NO OC-mode gate). Returns the { ok, perControl, graphicsState } envelope
   *  with the FRESH read-back for the per-control refresh. */
  graphicsApply(deviceId: number, settings: GraphicsSettings, expectedDeviceKey?: string): Promise<GraphicsApplyResponse>;
  postprocessSharpeningGet(): Promise<PostprocessSharpeningGlobal>;
  postprocessSharpeningSet(value: PostprocessSharpeningValue): Promise<PostprocessSharpeningGlobal>;
  postprocessSharpeningWindowSelect(): Promise<{ canceled: boolean; selection: PostprocessWindowSelection }>;
  postprocessSharpeningWindowStop(): Promise<{ selection: PostprocessWindowSelection }>;
  postprocessSharpeningHotkeyGet(): Promise<PostprocessScaleHotkeyState>;
  postprocessSharpeningHotkeySet(accelerator: string): Promise<PostprocessScaleHotkeyState>;
  arcSuperResolutionGet(): Promise<ArcSuperResolutionState>;
  arcSuperResolutionSet(value: ArcSuperResolutionValue): Promise<ArcSuperResolutionState>;
  onPostprocessGlobalSettingsUpdated(callback: (update: PostprocessGlobalSettingsUpdate) => void): () => void;
  onPostprocessSharpeningStatus(callback: (status: { active: boolean; reason: string | null; mode?: 'asr' | 'sharpening' | 'scale'; sharpeningActive?: boolean; asrActive?: boolean; sharpeningReason?: string | null; asrReason?: string | null; selection?: PostprocessWindowSelection }) => void): () => void;
  /** M10b (the Graphics "Display" view): the display-output read (never
   *  throws - { displays: [] } is the honest no-controls degrade). NEVER
   *  called with a null deviceId - the no-Intel page guard renders
   *  'No GPU available.' first (assertValidDeviceId would throw). Pass the
   *  selected inventory row's key when available to pin a native read. */
  displayGet(deviceId: number, expectedDeviceKey?: string): Promise<DisplayState>;
  /** Apply display settings for ONE display by the stable physical key from
   *  the display:get payload - the DEDICATED apply path (NO OC waiver, NO
   *  OC-mode gate). Returns the { ok, perControl, displayState } envelope
   *  with the FRESH read-back for the per-control refresh. */
  displayApply(deviceId: number, request: { deviceKey: string; displayKey: string; patch: DisplaySettings }): Promise<DisplayApplyResponse>;
  /** M4O: `opts.profileApply: true` marks a PROFILE apply (the Profiles-page
   *  Apply button) - main skips the OC-mode gate for it (the mode is the
   *  interactive slider gate ONLY; the ceiling + capability refusals stay).
   *  Direct GPU applies may also attach `expectedTarget`; native Tauri apply
   *  requires this selected device key and PCI/BDF proof and defers ordinal-
   *  only requests to the compatibility broker. */
  applySettings(deviceId: number, settings: Settings, opts?: {
    profileApply?: boolean;
    /** The runner lease this write acts under. The host validates it against
     *  its live lease book: a revoked or takeover-owned generation never
     *  reaches the setter. Absent on ordinary Tuning-page applies. */
    runnerLease?: { runId: string; generation: number };
    /** The Tuning Apply row's opt-in Stability test. `true` asks the native
     *  owner to write the durable manual-apply lease for this write; `false`
     *  (or absent) is apply-only - no lease, no boot restore, no Auto Tuning
     *  block. Every other apply caller omits it, so their payload is
     *  unchanged. */
    stressTest?: boolean;
    expectedTarget?: {
      deviceKey: string;
      physicalTarget: {
        deviceKey: string;
        pciVendorId: string;
        pciDeviceId: string;
        bdf: { bus: number; device: number; function: number };
        luid?: string | null;
      };
    };
  }): Promise<ApplyResponse>;
  /** Experimental: persist the last confirmed fan settings for this physical GPU. */
  fanResumeGet(payload: { deviceId: number; deviceKey: string }): Promise<{ enabled: boolean; state: string; error: string | null; settings?: Pick<Settings, 'fanMode' | 'fanCurve' | 'fixedFanPct'> | null }>;
  fanResumeSet(payload: { enabled: boolean; deviceId: number; deviceKey: string }): Promise<{ enabled: boolean; state: string; error: string | null }>;
  onFanResumeStatus(callback: () => void): () => void;
  resetToDefaults(deviceId: number): Promise<ResetResponse>;
  /** Host-coordinated Auto Tuning recovery: one admitted transaction performs
   *  the stock reset, this GPU's profile reconciliation and the exact journal
   *  clear. Every renderer value is a hint the host re-derives. */
  recoveryTransaction(deviceId: number, request: RecoveryTransactionRequest): Promise<RecoveryTransactionReply>;
  waiverGet(deviceId: number): Promise<{ accepted: boolean }>;
  waiverAccept(deviceId: number, expectedTarget?: import('./pure/gpu-apply-target.ts').ExpectedGpuApplyTarget): Promise<{ accepted: boolean }>;
  /** 1.0.1 no-Intel round: telemetryStart(null) starts the no-device mode
   *  (a sentinel-keyed timer pushing sys-stats-ONLY samples). A non-negative
   *  integer starts the per-device telemetry. */
  telemetryStart(deviceId: number | null, options?: { completesHandoff?: boolean }): Promise<void>;
  telemetryLatest(deviceId: number): Promise<TelemetrySample | null>;
  /** Identity-bound secondary-adapter lanes. The owner keeps dashboard and
   * Basic Overlay requests independent while the main process shares work. */
  overlayTelemetryStart(request: { owner?: 'dashboard' | 'overlay' | string; deviceKeys: string[] } | number[] | string[]): Promise<void>;
  /** Resize the Basic Overlay after its all-device inventory is rendered. */
  overlayResize(deviceCount: number): Promise<void>;
  /** 1.0.1 no-Intel round: telemetryStop(null) is the symmetric stop for
   *  the no-device mode. */
  telemetryStop(deviceId: number | null, options?: { expectReplacement?: boolean }): Promise<void>;
  stabilityRunStart(payload: StabilityRunRequest): Promise<StabilityRunStatus>;
  stabilityRunStatus(runId?: string): Promise<StabilityRunStatus | null>;
  stabilityRunCancel(runId?: string, options?: RunnerActionOptions): Promise<StabilityReport | StabilityRunStatus | null>;
  stabilityRunLivenessAck(ack: StabilityLivenessAck): Promise<StabilityLivenessAckResult>;
  stabilityReportsList(): Promise<StabilityReport[]>;
  stabilityReportLatest(): Promise<StabilityReport | null>;
  overlayLayoutsList(): Promise<OverlayLayoutsEnvelope>;
  overlayLayoutSave(layout: Partial<OverlayLayout> & { id: string; name: string }): Promise<OverlayLayoutsEnvelope>;
  overlayLayoutRename(payload: { id: string; name: string }): Promise<OverlayLayoutsEnvelope>;
  overlayLayoutSelect(id: string): Promise<OverlayLayoutsEnvelope>;
  overlayLayoutDelete(id: string): Promise<OverlayLayoutsEnvelope>;
  streamStatus(): Promise<StreamStatus>;
  streamConnect(payload?: { host?: string; port?: number; password?: string; sceneId?: string | null; sceneName?: string | null; microphoneInputId?: string | null; ducking?: Record<string, unknown> }): Promise<StreamStatus>;
  streamDisconnect(): Promise<StreamStatus>;
  streamScenes(): Promise<StreamScene[]>;
  streamSceneSet(payload: { sceneId?: string | null; sceneName?: string | null }): Promise<StreamStatus>;
  streamStart(): Promise<StreamStatus>;
  streamStop(): Promise<StreamStatus>;
  streamMicrophoneMute(payload: { inputId?: string | null; muted: boolean }): Promise<{ muted: boolean }>;
  streamDuck(): Promise<{ applied: boolean }>;
  streamDuckRestore(): Promise<{ restored: boolean }>;
  /** M3-A (read-side only): the registry-hacks catalog + live states. */
  registryCatalog(): Promise<RegistryCatalogResponse>;
  /** M3-B: apply one catalog action ELEVATED (Enable/Disable/Revert per the
   *  entry's apply descriptor; main resolves the commands - the renderer
   *  never sends raw reg commands). */
  registryApply(entryId: string, action: 'enable' | 'disable' | 'revert'): Promise<RegistryApplyResponse>;
  startupGet(): Promise<StartupGetState>;
  /** M4-D2: enable/disable the startup registration shared by Start with
   *  Windows and start-at-boot. Packaged Windows uses one explicit elevated
   *  task; dev/mock retains the HKCU Run adapter. */
  startupSet(enabled: boolean): Promise<StartupGetState>;
  rtssStartupGet(): Promise<RtssStartupState>;
  rtssStartupSet(enabled: boolean): Promise<RtssStartupState>;
  /** M4-D: the CIM system info (CPU/RAM/video controllers) - the dashboard
   *  CPU card + the real-GPU VRAM suffix source. */
  sysinfo(): Promise<SysInfo>;
  /** Explicit one-shot read-only Intel-driver PCIe state check. Never polled;
   *  a timeout reply keeps stillRunning: true because the driver call may
   *  still be running and was not cancelled. */
  pcieCheckLink(request: PcieCheckRequest): Promise<PcieCheckReply>;
  /** M17d (round-1 S2): the vendor-lane static info - the no-Intel
   *  dashboard VRAM/Compute rows' source ({ vramBytes, computeCores,
   *  computeUnits } - vendor VRAM and vendor-specific compute metrics). */
  vendorInfo(deviceId?: number): Promise<VendorDeviceInfo>;
  /** M4-D: integrated-title-bar window controls (no payload). */
  windowMinimize(): Promise<void>;
  windowMaximizeToggle(): Promise<void>;
  windowClose(): Promise<void>;
  /** M4-H: the sidebar GitHub link - opens the URL in the default browser
   *  (shell.openExternal in main). STRICTLY validated: https: + github.com
   *  + the '/YamsSE/Arc-Power' path - anything else rejects. */
  openExternal(url: string): Promise<void>;
  /** RGB MVP: whether the board maker's RGB app is installed. The native
   *  seam scans only the vendor's Program Files root; no path is exposed. */
  rgbVendorStatus(vendor: 'intel' | 'asrock' | 'acer'): Promise<{ installed: boolean }>;
  /** RGB MVP: launch the vendor RGB app when installed, else open its
   *  fixed vendor page. Renderer-supplied paths/URLs are never accepted. */
  rgbVendorOpen(vendor: 'intel' | 'asrock' | 'acer'): Promise<{ opened: 'app' | 'page' }>;
  /** Intel A770 LE native RGB: controller presence only; no path or
   *  serial is exposed. Zero reports are sent by this status call. */
  intelRgbStatus(): Promise<{ state: 'native-ready' | 'controller-not-found' | 'controller-ambiguous' }>;
  /** Intel A770 LE native RGB: send one colour (or black for Off)
   *  directly to the controller. Rejects on any send failure. */
  intelRgbSet(payload: { zones: RgbWireZones }): Promise<{ applied: true }>;
  /** Intel A770 LE effects: play blocks until frame 0 lands, then
   *  streams host-side until Stop/page-leave/first failure. */
  intelRgbEffectPlay(payload: RgbEffectPlayPayload): Promise<{ playing: true; effect: 'breathe' | 'rainbow' }>;
  /** Stop streaming and restore the pre-Play static lighting once. */
  intelRgbEffectStop(): Promise<{ playing: false; restored: boolean }>;
  /** Effect stream state; never writes. */
  intelRgbEffectStatus(): Promise<{ state: 'stopped' | 'playing' | 'failed'; effect: 'breathe' | 'rainbow' | null }>;
  /** Intel LE RGB profiles (stored in Arc Power on this PC, never on
   *  the card). Mock sessions report available:false, never persist. */
  rgbProfileList(): Promise<RgbProfileListData>;
  rgbProfileSave(payload: { name: string; zones: RgbWireZones; effectArmed: 'static' | 'breathe' | 'rainbow'; effect: { kind: 'breathe' | 'rainbow'; colourHex: string; speed: number; targets: string[] }; board?: { subsysVendor: number; subsysId: number | null; deviceId: string }; id?: string }): Promise<{ profile: RgbStoredProfile } & RgbProfileListData>;
  rgbProfileRename(payload: { id: string; name: string }): Promise<RgbProfileListData>;
  rgbProfileDelete(payload: { id: string }): Promise<RgbProfileListData>;
  rgbProfileSetStartup(payload: { id: string | null }): Promise<RgbProfileListData>;
  /** Read latest Intel Arc consumer/iGPU and Arc Pro driver metadata. */
  intelDriverUpdateCheck(): Promise<{
    arc: { version: string; releaseDate: string | null; officialPageUrl: string; changelog: string[]; changelogSections?: IntelDriverChangelogEntry[] } | null;
    pro: { version: string; releaseDate: string | null; officialPageUrl: string; changelog: string[]; changelogSections?: IntelDriverChangelogEntry[] } | null;
  }>;
  /** List currently published Intel Arc or Arc Pro version numbers. */
  intelDriverLibrary(kind: 'arc' | 'pro'): Promise<{ versions: string[]; partial: boolean }>;
  /** Load the details for one version that is currently listed by Intel. */
  intelDriverRelease(kind: 'arc' | 'pro', version: string): Promise<IntelDriverLibraryRelease>;
  /** Open one fixed official Intel driver page; renderer-supplied URLs are never accepted. */
  openIntelDriverDownloadPage(kind: 'arc' | 'pro', version?: string): Promise<void>;
  /** Inspect whether the exact Intel release is retained locally; no path is exposed. */
  intelDriverDownloadStatus(kind: 'arc' | 'pro', version: string): Promise<{ downloaded: boolean; sizeBytes: number | null }>;
  /** Snapshot of active Intel driver downloads, arc then pro; no paths or URLs. */
  intelDriverDownloadActive(): Promise<{ downloads: IntelDriverActiveDownload[] }>;
  /** Start a user-consented, streamed Intel driver download with integrity verification. */
  intelDriverDownloadStart(kind: 'arc' | 'pro', version: string, acceptedIntelLicense: boolean): Promise<{ downloaded: true; sizeBytes: number }>;
  /** Cancel an active Intel driver download for this package kind. */
  intelDriverDownloadCancel(kind: 'arc' | 'pro'): Promise<{ cancelled: boolean }>;
  /** Delete only the retained installer for this exact release; absent files are treated as deleted. */
  intelDriverDownloadDelete(kind: 'arc' | 'pro', version: string): Promise<{ deleted: true }>;
  /** Launch the verified Intel driver installer interactively, then quit Arc Power. */
  intelDriverInstall(kind: 'arc' | 'pro', version: string): Promise<{ launched: true }>;
  /** Subscribe to bounded package-download progress from the main process. */
  onIntelDriverDownloadProgress(callback: (progress: IntelDriverDownloadProgress) => void): () => void;
  driverInfo(): Promise<{ driverDate: string | null }>;
  /** M2C-B B3: the app version for the header line ("Arc Power Ver. X.XX")
   *  plus the build commit (full git hash, '-dirty', or 'unknown'). */
  appVersion(): Promise<{ version: string; commit: string }>;
  /** Version/platform/GPU/log snapshot for the error-toast diagnostics copy. */
  diagnosticsText(): Promise<string>;
  /** Native clipboard writer for text (no WebView clipboard permissions). */
  clipboardCopyText(text: string): Promise<{ ok: boolean }>;
  /** M4-E: the distribution kind - 'installed' (elevated logon task story),
   *  'portable' (unelevated in-app applies), 'dev' (dev tree). */
  appBuildInfo(): Promise<{ kind: 'installed' | 'portable' | 'dev' }>;
  /** M52: clear disposable cache and request a graceful application restart. */
  appClearCacheAndRestart(): Promise<{ ok: boolean; restarting: boolean }>;
  /** Clear Arc Power caches or reset saved state, optionally deleting downloaded drivers, and restart. */
  appMaintenanceAndRestart(action: 'clear-cache' | 'reset' | 'reset-with-drivers'): Promise<{ ok: boolean; restarting: boolean }>;
  /** M4N (A.1): the boot apply outcome record ({ ok, detail, at }) or null
   *  when no outcome is available. Native-only runs add diagnostic fields;
   *  Electron keeps the legacy shape. M16: the dashboard
   *  OC status row no longer displays the record - the row's stock-state
   *  verdict derives from the driver read-back; the channel stays for the
   *  boot-apply ui-verify pins (window.arcPower.bootApplyOutcome). */
  bootApplyOutcome(): Promise<{
    ok: boolean;
    detail: string;
    at: number;
    /** Native-only diagnostic fields; absent on the Electron compatibility path. */
    status?: 'starting' | 'disabled' | 'no-active-entries' | 'store-failure'
      | 'inventory-failure' | 'preflight-blocked' | 'applying' | 'partial' | 'completed' | 'failed';
    blocker?: { profileId: string; category: string; reason: string };
    /** Contract B1 boot recovery: whether an unclean shutdown left tuning
     *  behind and what the host did with it. Absent on older hosts. */
    recovery?: {
      kind: 'tuning-restored' | 'none' | 'failed' | string;
      /** True when the previous session ended without a clean shutdown. */
      unclean?: boolean;
      target?: 'stock' | 'lkg' | null;
      detail?: string | null;
    } | null;
    entries?: Array<{
      profileId: string;
      status: 'planned' | 'blocked' | 'not-attempted' | 'applying' | 'partial' | 'completed' | 'failed';
      category?: string;
      reason?: string;
      targetKey?: string;
      refusedControls?: string[];
    }>;
  } | null>;
  /** M2C-C: elevation state (cached koffi probe, no spawn). */
  appElevated(): Promise<ElevationState>;
  /** M3-C-E/M157: get the Stock/Advanced mode for one physical GPU. */
  ocModeGet(deviceId?: number | null): Promise<{ ocMode: 'stock' | 'advanced'; deviceKey?: string | null }>;
  /** M3-C-E/M157: persist + activate the mode for one physical GPU; the
   * renderer re-fetches that GPU's caps after the toggle. */
  ocModeSet(ocMode: 'stock' | 'advanced', deviceId?: number | null, deviceKey?: string | null, expectedCurrentMode?: 'stock' | 'advanced' | null): Promise<{ ocMode: 'stock' | 'advanced'; deviceKey?: string | null }>;
  /** M4-B: whether the Advanced OC Mode warning was already accepted
   *  (persisted - a re-boot must not re-ask). */
  advancedModeAcceptedGet(): Promise<{ accepted: boolean }>;
  /** M4-B: persist the once-only Advanced OC Mode warning acceptance. */
  advancedModeAcceptedSet(): Promise<{ accepted: boolean }>;
  fpsPoll(deviceId: number): Promise<FpsSample | null>;
  /** M4-D2/M4J: append one full telemetry sample as an ALIGNED
   *  fixed-width line (Log to file - monitor-YYYYMMDD.txt). The writer
   *  reports { ok, file } - the file is the resolved log path the
   *  Monitoring page shows. Never throws (IO errors -> ok:false). The
   *  optional fps rides along (the renderer's latest FPS, best-effort -
   *  the sample itself carries the rest of the 12 fields). */
  monitorLogAppend(sample: TelemetrySample & { fps?: number | null }): Promise<{ ok: boolean; error?: string; file?: string }>;
  monitorLogChooseFolder(): Promise<{ canceled: boolean; dir: string }>;
  profilesList(): Promise<ProfilesEnvelope>;
  profilesSave(profile: Partial<Profile> & { id: string; name: string; settings: Settings; ocOnBoot: boolean }): Promise<ProfilesEnvelope>;
  /** Update settings only if the opened profile snapshot and GPU owner are still current; never upserts. */
  profilesUpdateSettings(request: ProfileSettingsUpdateRequest): Promise<ProfileSettingsUpdateResult>;
  profilesActivateSnapshot(profile: Profile, deviceId: number, deviceKey: string): Promise<{
    status: 'success' | 'conflict' | 'unsupported' | 'error' | 'adopted-upward' | 'normalized-divergent' | 'refused-upward';
    committed: boolean;
    message?: string;
    requestedCurve?: Array<{ voltageV: number; freqMhz: number }>;
    effectiveCurve?: Array<{ voltageV: number; freqMhz: number }>;
    frequencyDeltas?: number[];
    maxFrequencyDeltaMhz?: number;
  }>;
  profilesDelete(id: string): Promise<ProfilesEnvelope>;
  profilesRename(id: string, name: string): Promise<ProfilesEnvelope>;
  profilesSettingsSave(patch: Partial<ProfileSettingsState>): Promise<ProfileSettingsState>;
  /** Read the current Arc Sleep limiter and policy status. */
  arcSleepStateGet(): Promise<ArcSleepSnapshot | null>;
  profilesExport(): Promise<Record<string, unknown>>;
  profilesImport(payload: Record<string, unknown>): Promise<ProfilesEnvelope & { imported: number }>;
  /** No-argument native dialogs. Cancel is a result; host failures reject. Neither result includes a path. */
  profilesExportFile(): Promise<{ canceled: true } | { canceled: false }>;
  profilesImportFile(): Promise<
    | { canceled: true }
    | {
        canceled: false;
        profiles: Profile[];
        settings: ProfileSettingsState;
        applied: string[];
        skipped: string[];
        orphaned: string[];
        identityWarnings: Array<Record<string, unknown>>;
        imported: number;
      }
  >;
  /** Native Auto-OC gate (live sweep needs elevation on a real host; no build-kind or env switch). */
  autoOcGate(): Promise<AutoOcGate>;
  recoveredRetestStatus(): Promise<RecoveredRetestStatus>;
  startRecoveredRetest(request: StartRecoveredRetestRequest): Promise<StartRecoveredRetestResult>;
  /** Durable Auto-OC sweep journal (developer live test; null when absent). */
  autoOcJournalGet(): Promise<AutoOcJournal | null>;
  autoOcJournalWrite(journal: AutoOcJournal): Promise<AutoOcJournal>;
  autoOcJournalClear(options?: RunnerActionOptions): Promise<null>;
  driverMonitorStatus(): Promise<DriverMonitorStatus>;
  driverMonitorCheck(): Promise<DriverMonitorStatus & { changes: unknown[] }>;
  gamesScan(): Promise<{ apps: GameApplication[]; error?: string; sidecarError?: string }>;
  gameCatalogList(): Promise<GameCatalogEnvelope>;
  gameSessionList(): Promise<GameSession[]>;
  gameSessionLatest(): Promise<Record<string, GameSession>>;
  gameCatalogAdd(): Promise<GameCatalogEnvelope & { canceled: boolean }>;
  gameProfileCapabilities(deviceId: number, exePath?: string): Promise<GameProfileCapabilities>;
  gameCatalogSync(apps: GameApplication[]): Promise<{ catalog: GameCatalogEntry[] }>;
  gameSettingsSave(settings: Partial<GameSettingsRecord> & { exePath: string; deviceKey?: string | null; deviceName?: string | null }): Promise<{ settings: GameSettingsRecord; apply?: { ok: boolean; skipped?: boolean; errorCode?: string; message?: string; perControl?: Record<string, unknown> } }>;
  gameSettingsDelete(settings: { exePath: string }): Promise<GameCatalogEnvelope>;
  gameProfilesList(): Promise<GameProfilesEnvelope>;
  gameProfileSave(association: Partial<GameAssociation> & { profileId: string; exePath: string }): Promise<GameProfilesEnvelope>;
  gameProfileDelete(association: { profileId: string; exePath: string }): Promise<GameProfilesEnvelope>;
  trayRebuild(): Promise<{ ok: boolean }>;
  recordingSettingsGet(): Promise<RecordingSettings>;
  recordingSettingsSave(patch: RecordingSettingsPatch): Promise<RecordingSettingsSaveResult>;
  recordingRuntimeAcquire(): Promise<RecordingEngineState>;
  recordingRuntimeRelease(): Promise<RecordingEngineState>;
  recordingRuntimeProbe(): Promise<RecordingEngineState>;
  recordingStatus(): Promise<RecordingEngineState>;
  recordingStart(): Promise<{ state: RecordingEngineState; outputPath: string }>;
  recordingStop(mode?: 'video' | 'replay' | null): Promise<RecordingEngineState>;
  recordingReplayStart(): Promise<{ state: RecordingEngineState; outputPath: null }>;
  recordingAutoStart(): Promise<{ started: boolean; reason: string | null; state: RecordingEngineState | null }>;
  recordingClipSave(payload?: { headDurationMs?: number }): Promise<{ response: unknown; outputPath: string; instantReplaySave?: RecordingActionResult['instantReplaySave'] }>;
  recordingMarkerAdd(payload?: { label?: string; atMs?: number }): Promise<RecordingMarker>;
  recordingMarkersList(payload?: { sessionId?: string }): Promise<RecordingMarker[]>;
  recordingClipsList(): Promise<RecordingClip[]>;
  recordingStorageInfo(): Promise<RecordingStorageInfo>;
  recordingCaptureTargets(refresh?: boolean): Promise<RecordingCaptureTargets>;
  recordingProcessesList(): Promise<string[]>;
  recordingChooseFolder(): Promise<{ canceled: boolean; location?: string; settings: RecordingSettings }>;
  recordingOpenFolder(): Promise<{ ok: boolean }>;
  recordingClipUrl(id: string): Promise<string>;
  recordingClipCopy(id: string): Promise<{ ok: boolean }>;
  recordingClipDelete(id: string): Promise<RecordingClipDeleteResult>;
  recordingEditorStart(payload: { sourceId: string; operation: 'trim' | 'gif'; startMs: number; endMs: number; maxDurationMs?: number; fps?: number; width?: number; outputName?: string; audio?: 'original' | 'mute' | 'system' | 'microphone' }): Promise<RecordingEditorJob>;
  recordingEditorAudio(sourceId: string): Promise<{ system: boolean; microphone: boolean; mixed: boolean; durationMs?: number | null }>;
  recordingEditorStatus(jobId: string): Promise<RecordingEditorJob>;
  recordingEditorCancel(jobId: string): Promise<RecordingEditorJob>;
  recordingEditorOpen(jobId: string): Promise<{ ok: boolean }>;
  recordingEditorShare(jobId: string): Promise<{ ok: boolean }>;
  recordingEditorCopy(jobId: string): Promise<{ ok: boolean }>;
  recordingEditorFolder(jobId: string): Promise<{ ok: boolean }>;
  onRecordingStateUpdated(cb: (state: RecordingEngineState) => void): () => void;
  /** Normalized recording settings pushed after a save from either renderer. */
  onRecordingSettingsUpdated(cb: (settings: RecordingSettings) => void): () => void;
  /** Recording Pill and desktop-toast preferences pushed after a profile settings save. */
  onRecordingPillSettingsUpdated(cb: (settings: { enabled?: boolean; toastsEnabled?: boolean }) => void): () => void;
  onRecordingActionResult(cb: (result: RecordingActionResult) => void): () => void;
  onRecordingNotification(cb: (notification: RecordingNotification) => void): () => void;
  /** M2D (mock mode only): the featureset list + current selection for the
   *  header dropdown. The channel is absent in real mode (invoke rejects). */
  mockListFeaturesets(): Promise<MockFeaturesetsResponse>;
  /** M2D (mock mode only): swap the mock device featureset live; the whole
   *  UI surface (caps/ranges/units/telemetry) re-renders from the response. */
  mockSetFeatureset(id: string): Promise<MockSwapResponse>;
  /** M31: panel-to-main selection requests, delivered only to the main renderer. */
  onDeviceSelectionRequested(cb: (payload: { deviceKey: string }) => void): () => void;
  /** M31: main-owned durable selection/caps/state push delivered to both renderers. */
  onDeviceSelectionUpdated(cb: (payload: DeviceSelectionPayload) => void): () => void;
  /** M3-C-E: mode refresh delivered without changing the selected GPU. */
  onOcModeUpdated(cb: (payload: OcModeUpdatedPayload) => void): () => void;
  /** A WebView2 process restarted and the view was rebuilt. */
  onRenderProcessRestarted(cb: (payload: RenderProcessRestartedPayload) => void): () => void;
  /** A WebView2 process failed while the view survived; the host has already
   *  recorded it against any active Stability run. */
  onRenderProcessFailed?(cb: (payload: RenderProcessFailedPayload) => void): () => void;
  /** M4-D2 (mock mode only): run the REAL window-path boot-apply code path
   *  (applyRunner-less, defaults-fallback skipped) and record the attempt
   *  in the session mock apply log. */
  mockRunBootApply(): Promise<{ applied: boolean; reason?: string | null; log: unknown[] }>;
  /** M4-D2 (mock mode only): the session's mock boot-apply log (what the
   *  REAL boot-apply flow recorded). */
  mockBootApplyLog(): Promise<Array<{ profileId: string; applied: boolean; reason: string | null; at: number }>>;
  onTelemetrySample(cb: (sample: TelemetrySample) => void): () => void;
  onStabilityStatus(cb: (status: StabilityRunStatus) => void): () => void;
  /** M4-D: pushed window-maximize state ({ maximized: boolean } on
   *  maximize/unmaximize - the title-bar max button follows it). */
  onWindowMaximizedChanged(cb: (state: { maximized: boolean }) => void): () => void;
  /** M16-F1: pushed POST-APPLY device read-backs ({ deviceId, state } on
   *  'device:state-updated') - the tray "Apply active profile" runs
   *  entirely in main, so main pushes the fresh read-back; the renderer
   *  refreshes its store `state` slot (the dashboard OC status row derives
   *  from the live read-back and must flip after a tray apply). */
  onStateUpdated(cb: (payload: { deviceId: number; state: DeviceState }) => void): () => void;
  /** M24 (Part B): pushed POST-APPLY GRAPHICS read-backs ({ deviceId,
   *  graphicsState } on 'graphics:state-updated') - the onStateUpdated twin
   *  for the graphics surface: the ipc.js wrap pushes the fresh read-back
   *  after every graphics:apply, and the main window's Graphics page + the
   *  advanced-overlay panel's Graphics tab re-render from it in place (the
   *  cross-window settings sync). */
  onGraphicsStateUpdated(cb: (payload: { deviceId: number; graphicsState: GraphicsState }) => void): () => void;
  /** M5: pushed overlay settings (the Overlay window surface) - the scale
   *  source of truth, sent by main on every apply (incl. the initial
   *  did-finish-load push; the renderer registers this SYNCHRONOUSLY at
   *  script top so the initial push is never missed). */
  onOverlaySettings(cb: (settings: OverlaySettings) => void): () => void;
  /** M5: the overlay window's live state (the Settings Overlay card
   *  re-queries it on every render - hotkeyRegistered is live-derived). */
  overlayGetState(): Promise<OverlayState>;
  /** M5: flip the overlay's visibility (the Settings toggle + the hotkey
   *  flip the same persisted field). Returns the fresh state. */
  overlayToggle(): Promise<OverlayState>;
  monitorsList(): Promise<Array<{ name: string; label: string; width: number; height: number; scaleFactor: number; primary: boolean }>>;
  overlayMonitorsGet(): Promise<{ hud: string | null; advanced: string | null }>;
  overlayMonitorsSet(selection: { hud: string | null; advanced: string | null }): Promise<{ ok: boolean }>;
  /** M23: pushed ADVANCED-overlay settings ({ position, enabled,
   *  hotkeyLetter } - the panel window's surface; sent by main on every
   *  apply incl. the initial did-finish-load push - the panel registers
   *  SYNCHRONOUSLY at script top so the initial push is never missed). */
  onAdvancedOverlaySettings(cb: (settings: AdvancedOverlaySettings) => void): () => void;
  /** M23: the ADVANCED-overlay window's live state (the Overlay view's
   *  Advanced card re-queries it on every render - hotkeyRegistered is
   *  live-derived from the second hotkey seam). */
  advancedOverlayGetState(): Promise<AdvancedOverlayState>;
  /** M23: the ADVANCED-overlay shortcut flip (M7b fix-5 semantics: gated on
   *  the persisted advancedOverlayEnabled master - a no-op while the master
   *  is off; NEVER writes the master). Returns the fresh state. */
  advancedOverlayToggle(): Promise<AdvancedOverlayState>;
  /** M23: the ADVANCED-overlay's custom close button - a SESSION hide (the
   *  dedicated channel; the main window is never closed by the panel). */
  advancedOverlayClose(): Promise<void>;
  /** Custom tray menu: host-pushed content + physical anchor converted to CSS px. */
  onTrayMenuOpen(cb: (payload: TrayMenuOpenPayload) => void): () => void;
  /** Custom tray menu: role-authorized layout/show/action/dismiss operations. */
  trayMenuCommand(command: TrayMenuCommand): Promise<void>;
  /** M25: check GitHub Releases for a newer version. */
  updateCheck(intent?: 'startup' | 'manual'): Promise<{ available: boolean; version?: string; assetUrl?: string; assetName?: string; assetSize?: number | null }>;
  /**
   * Changelog for the latest GitHub release (boot), or - when a version is
   * given - for that exact release tag (Settings "What's new"). Null when
   * unavailable (network/404/invalid/mismatch are host-side nulls).
   */
  changelogLatest(version?: string): Promise<ChangelogLatest | null>;
  /** M25: download a release asset to temp. */
  updateDownload(assetUrl: string): Promise<{ ok: boolean; token: string }>;
  /** M25: receive live byte-based progress while a release asset downloads. */
  onUpdateDownloadProgress(callback: (progress: { downloadedBytes: number; totalBytes: number | null; percent: number | null }) => void): () => void;
  /** M25: install a downloaded update and quit the app. */
  updateInstall(token: string): Promise<void>;
}

declare global {
  interface Window {
    arcPower: ArcPowerApi;
  }
}
