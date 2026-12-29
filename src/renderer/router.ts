// Arc Power - hash router + app-wide state store.

import type {
  Capabilities,
  DeviceInfo,
  DeviceState,
  FeaturesetInfo,
  HealthReport,
  LastApply,
  RegistryCatalogResponse,
  RecordingEngineState,
  StabilityReport,
  StabilityRunStatus,
  SysInfo,
  TelemetrySample,
  VendorDeviceInfo,
} from './types.ts';
import type { RgbZonesState } from './pure/rgb-support.ts';

// M6: the old #/overlay page (the Overlay Settings page) MOVED into the
// Monitoring page as a sub-view in M9 - the PageId is gone; the old hash
// redirects (pageFromHash) with the overlay view requested.
// Page registration order is stable; Driver Library remains a routed page but
// is launched from the Intel GPU card instead of occupying a sidebar slot.
// Settings stays in the footer and is not part of the main navigation list.
export type PageId = 'dashboard' | 'tuning' | 'graphics' | 'arc-sleep' | 'recording' | 'monitoring' | 'profiles' | 'tweaks' | 'driver-library' | 'rgb' | 'settings';

// M6-amd1/M9: the former Overlay tab was removed from the sidebar; its
// settings now live inside Monitoring's Overlay view.
// Settings remains in the footer. The sidebar renderer omits Driver Library.
export const PAGE_IDS: PageId[] = ['dashboard', 'tuning', 'graphics', 'arc-sleep', 'recording', 'monitoring', 'profiles', 'tweaks', 'driver-library', 'rgb', 'settings'];

export const NAV_LABELS: Record<PageId, string> = {
  dashboard: 'Dashboard',
  // M4-D2 (§7): the Overclocking page was RENAMED to Tuning (the fan editor
  // moved into it as a sub-view - §8).
  tuning: 'Tuning',
  // M8: the Graphics tab (the IGS-mirror 3D-feature settings page).
  graphics: 'Graphics',
  'arc-sleep': 'Arc Sleep',
  monitoring: 'Monitoring',
  recording: 'Recording',
  profiles: 'Profiles',
  tweaks: 'Tweaks',
  'driver-library': 'Driver Library',
  rgb: 'RGB',
  // M4-D: the Settings tab (Start with Windows / Start minimized / About).
  settings: 'Settings',
};

// M4-D2 (§8): the old #/overclocking and #/fan hashes redirect to #/tuning
// (old bookmarks + old pins). The fan-view signal is a module flag: when
// the navigation arrived via #/fan, the Tuning page starts with the fan
// sub-view active (the hash itself is left in place - replaceState would
// destroy the signal before the page renders).
let fanViewRequested = false;
// M9: the old #/overlay hash (and the Settings "Overlay settings" button)
// signal the Monitoring page to start with the OVERLAY sub-view active -
// the consumeFanViewRequest twin (the hash is left in place like #/fan).
let overlayViewRequested = false;

export function pageFromHash(hash: string): PageId {
  const raw = hash.replace(/^#\/?/, '').split('?')[0];
  if (raw === 'fan') fanViewRequested = true;
  if (raw === 'overlay') overlayViewRequested = true;
  let id: string = raw;
  if (raw === 'overclocking' || raw === 'fan') id = 'tuning';
  if (raw === 'overlay') id = 'monitoring';
  return PAGE_IDS.includes(id as PageId) ? (id as PageId) : 'dashboard';
}

/** M4-D2: whether the current navigation arrived via the old #/fan alias -
 *  the Tuning page consumes this once at render to start with the fan
 *  sub-view active. */
export function consumeFanViewRequest(): boolean {
  const v = fanViewRequested;
  fanViewRequested = false;
  return v;
}

/** M9: the Settings "Overlay settings" button calls this BEFORE navigating
 *  to #/monitoring - the Monitoring page then starts with the Overlay
 *  sub-view active (the #/overlay alias sets the same flag via
 *  pageFromHash). */
export function requestOverlayView(): void {
  overlayViewRequested = true;
}

/** M9: whether the current navigation arrived with the overlay sub-view
 *  requested (the #/overlay alias or requestOverlayView) - the Monitoring
 *  page consumes this once at render. */
export function consumeOverlayViewRequest(): boolean {
  const v = overlayViewRequested;
  overlayViewRequested = false;
  return v;
}

export function currentPage(): PageId {
  return pageFromHash(window.location.hash);
}

// ---------------------------------------------------------------------------
// Page contract
// ---------------------------------------------------------------------------

export interface PageContext {
  store: Store;
  selectDevice?: (id: number) => void;
}

export interface Page {
  id: PageId;
  /** Full render into the page container (called on navigation). */
  render(container: HTMLElement, ctx: PageContext): void;
  /** Lightweight refresh on store changes (telemetry ticks etc.). */
  onUpdate?(container: HTMLElement, ctx: PageContext): void;
  /**
   * Called by the router right before navigating away (M2b review F4):
   * pages that own timers/subscriptions stop them here so they never leak
   * onto other pages (e.g. Monitoring's 1 s FPS poll).
   */
  leave?(): void;
}

// ---------------------------------------------------------------------------
// Store
// ---------------------------------------------------------------------------

export interface AppState {
  health: HealthReport | null;
  devices: DeviceInfo[];
  deviceId: number | null;
  caps: Capabilities | null;
  state: DeviceState | null;
  latestSample: TelemetrySample | null;
  /** Live samples keyed by stable physical GPU identity. The focused sample
   *  remains mirrored in latestSample for existing single-GPU surfaces. */
  latestSamples: Record<string, TelemetrySample>;
  /** M3-A: the last OC apply outcome (dashboard "OC working" health row). */
  lastApply: LastApply | null;
  /** Intel LE RGB startup outcome for this launch (per-launch memory
   *  only): `failed` renders the page failure line until the next
   *  successful manual Apply/Play; `applied` carries the zones the
   *  boot send/stream acknowledged so the page seeds its acked state
   *  honestly (never claims applied from staged defaults). */
  rgbStartupResult:
    | { status: 'failed'; profileName: string; effect: boolean; at: number }
    | { status: 'applied'; profileName: string; effect: boolean; zones: RgbZonesState; at: number }
    | null;
  /** Display-driver registry date ("7-5-2026") from the driver-info IPC. */
  driverDate: string | null;
  /** M2C-B B3: app version for the header line (app:version IPC). */
  appVersion: string;
  /** About-row build commit (same app-version payload): full git hash,
   *  '<hash>-dirty', or 'unknown'. Optional so older snapshots/fixtures
   *  without the field stay valid; the About card normalizes absence. */
  buildCommit?: string;
  /** M4-E: distribution kind (app:build-info IPC) - 'installed' | 'portable'
   *  | 'dev'; drives the Settings start-with-Windows hint text. */
  buildKind: 'installed' | 'portable' | 'dev';
  /** M3-C: this process runs as administrator (app-elevated IPC). */
  elevated: boolean;
  /** M3-C: applies go through the elevated self-worker (UAC prompt) -
   *  the elevation toast fires before the apply when true. */
  workerApply: boolean;
  /** M3-C-E: the OC mode (stock|advanced) - which ranges getCapabilities
   *  exposes and the apply gate's mode. Fetched at boot via oc-mode-get. */
  ocMode: 'stock' | 'advanced';
  bootError: string | null;
  /** M2D (mock mode only): the mock featureset list + active selection for
   *  the header dropdown. Empty in real mode (no dropdown, no channel). */
  featuresets: FeaturesetInfo[];
  featuresetId: string | null;
  /** M3-A: the registry-hacks catalog + live read states (Tweaks page).
   *  Null until the first fetch (page shows 'Loading…'); a failed fetch
   *  degrades to an empty response so the page renders the error note. */
  catalog: RegistryCatalogResponse | null;
  /** M4-D: the system-info payload (dashboard CPU & memory card). Null until
   *  the boot fetch lands (the card then re-renders via the sig). */
  sysinfo: SysInfo | null;
  /** 1.0.1 no-Intel round: TRUE when the boot enumerated NO Intel GPU (the
   *  devices list was empty) - the app runs in the no-device mode (no
   *  caps/state, null-mode telemetry, honest no-Intel UI). */
  noIntel: boolean;
  /** 1.0.1 no-Intel round: the OS GPU (the sysinfo primary non-basic video
   *  controller - { name, vramBytes, pnpDeviceId } | null). The header, the
   *  dashboard GPU card and the health rows read it; null while sysinfo has
   *  nothing. M17d: the payload carries the controller's pnpDeviceId too
   *  (the no-Intel Board-partner row's SUBSYS decode source). */
  osGpu: {
    name: string;
    vramBytes: number | null;
    sharedMemoryBytes?: number | null;
    sharedMemorySource?: string | null;
    pnpDeviceId: string | null;
  } | null;
  /** M17d: the vendor-lane STATIC-INFO (vendor-info:get - the no-Intel
   *  dashboard VRAM/Compute rows' source: the NVML total + core count;
   *  null while the boot fetch hasn't landed / on Intel machines). */
  vendorInfo: VendorDeviceInfo | null;
  /** App-global Arc Capture state, shared with the sidebar and Dashboard. */
  recordingStatus: RecordingEngineState | null;
  stabilityRun: StabilityRunStatus | null;
  stabilityReports: StabilityReport[];
}

const INITIAL: AppState = {
  health: null,
  devices: [],
  deviceId: null,
  caps: null,
  state: null,
  latestSample: null,
  latestSamples: {},
  lastApply: null,
  rgbStartupResult: null,
  driverDate: null,
  appVersion: '0.0.0',
  buildCommit: 'unknown',
  buildKind: 'dev',
  elevated: false,
  workerApply: false,
  ocMode: 'stock',
  bootError: null,
  featuresets: [],
  featuresetId: null,
  catalog: null,
  sysinfo: null,
  noIntel: false,
  osGpu: null,
  vendorInfo: null,
  recordingStatus: null,
  stabilityRun: null,
  stabilityReports: [],
};

/** Slots written by the high-frequency telemetry pushes. A store update
 *  touching ONLY these slots is applied in place by page onUpdate handlers
 *  (text/canvas bindings), never by structural DOM replacement, so the
 *  shell can skip scroll capture/restore for it. Fail closed: any other
 *  slot in the changed set makes the update structural. */
export const TELEMETRY_STATE_SLOTS = [
  'latestSample',
  'latestSamples',
] as const satisfies readonly (keyof AppState)[];

const TELEMETRY_SLOT_SET = new Set<keyof AppState>(TELEMETRY_STATE_SLOTS);

export function isTelemetryOnlyUpdate(changed: ReadonlySet<keyof AppState>): boolean {
  if (changed.size === 0) return false;
  for (const key of changed) {
    if (!TELEMETRY_SLOT_SET.has(key)) return false;
  }
  return true;
}

export class Store {
  private data: AppState = { ...INITIAL };
  private cbs = new Set<(changed: ReadonlySet<keyof AppState>) => void>();

  get(): AppState {
    return this.data;
  }

  set(patch: Partial<AppState>): void {
    // Report which slots actually changed so shell chrome (the GPU header)
    // can skip a rebuild on high-frequency telemetry-only updates.
    const changed = new Set<keyof AppState>();
    for (const key of Object.keys(patch) as (keyof AppState)[]) {
      if (!Object.is(this.data[key], patch[key])) changed.add(key);
    }
    // A patch whose slots are all identical changes nothing: skip the
    // new-state churn and the notification entirely. Subscribers key off
    // the changed slots (header, profiles guard) or re-read state that an
    // empty change cannot have altered - none depend on an empty notify
    // as a heartbeat.
    if (changed.size === 0) return;
    this.data = { ...this.data, ...patch };
    for (const cb of this.cbs) {
      try { cb(changed); } catch { /* subscriber errors must not break the loop */ }
    }
  }

  subscribe(cb: (changed: ReadonlySet<keyof AppState>) => void): () => void {
    this.cbs.add(cb);
    return () => { this.cbs.delete(cb); };
  }
}
