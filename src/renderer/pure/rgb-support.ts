// Arc Power - RGB MVP board-support matrix (pure, DOM-free).
//
// Launch rows get exactly ONE action - launch or get the board maker's
// own RGB app through the native rgb-vendor-* seam. The Intel LE row is
// native (Phase 3): direct single-colour control over USB HID via the
// intel-rgb-* seam, with the vendor-app launch fallback always retained.
// This module performs no device access;
// every other board renders the single not-supported state with zero
// controls (see pages/rgb.ts, which constructs buttons only from the view
// model's actions). Board identity is the exact PCI triple
// (pciSubsysVendorId, pciSubsysId, pciDeviceId) the renderer already
// receives; a display name alone never matches a row.
//
// The Intel LE row (assumption A3, user-accepted): subsysId is null because
// the backend payload reports a zero IGCL subsys id as null
// (igcl-backend.js / gpu_devices.rs) and the subsystem vendor 0x8086 is
// Intel itself. The match is still exact: the device must carry
// subsysVendor 0x8086, an explicit null subsysId, and device 0x56a0.

import { normalizePciDeviceId } from './settings.ts';

export type RgbVendorKey = 'intel' | 'asrock' | 'acer';

/** One pinned board row of the support matrix. */
export interface RgbBoard {
  /** Display name of the exact board. */
  name: string;
  /** PCI subsystem vendor id (DeviceInfo.pciSubsysVendorId). */
  subsysVendor: number;
  /** PCI subsystem id; null only for the Intel LE row (see header). */
  subsysId: number | null;
  /** Short-form PCI device id, e.g. '0x56a0' (normalized on match). */
  deviceId: string;
  /** Controller family name recorded for the row (evidence only in MVP). */
  controller: string;
  /** Vendor-app key handed to the native seam; never a URL or path. */
  vendorKey: RgbVendorKey;
  /** The board maker's own RGB app. */
  vendorApp: string;
  /** Launch-only rows launch the vendor app; the Intel LE row is native
   *  (single-colour + Off over USB HID) with the launch fallback kept. */
  controls: 'launch' | 'native';
  /** Why this exact board is listed; a claim without evidence never gets a row. */
  evidence: string;
}

/** The device fields the matrix reads; everything else is ignored. */
export interface RgbDeviceIdentity {
  name?: unknown;
  pciDeviceId?: unknown;
  pciSubsysVendorId?: unknown;
  pciSubsysId?: unknown;
}

/** Native vendor-app presence answer; null/unknown reads as not installed. */
export interface RgbVendorStatus {
  installed?: unknown;
}

/** Native Intel RGB controller presence; 'unknown' until the seam answers. */
export type RgbNativeState = 'unknown' | 'native-ready' | 'controller-not-found' | 'controller-ambiguous';

export interface RgbViewAction {
  id: 'vendor-app' | 'intel-apply-zones' | 'intel-off' | 'intel-effect-play' | 'intel-effect-stop';
  label: string;
}

/** Intel LE zones in ALL_LED_IDS segment order (parity phase). */
export type RgbZoneId = 'fan1' | 'fan2' | 'back' | 'ring' | 'logo';

export interface RgbZoneDef {
  id: RgbZoneId;
  label: string;
  kind: 'rgb' | 'white';
  ledCount: number;
}

export const RGB_ZONES: readonly RgbZoneDef[] = [
  { id: 'fan1', label: 'Fan 1', kind: 'rgb', ledCount: 16 },
  { id: 'fan2', label: 'Fan 2', kind: 'rgb', ledCount: 16 },
  { id: 'back', label: 'Back', kind: 'rgb', ledCount: 8 },
  { id: 'ring', label: 'Ring', kind: 'rgb', ledCount: 50 },
  { id: 'logo', label: 'Logo', kind: 'white', ledCount: 1 },
];

export interface RgbColourZoneState {
  on: boolean;
  colourHex: string;
  brightness: number;
}

export interface RgbLogoZoneState {
  on: boolean;
  brightness: number;
}

export interface RgbZonesState {
  fan1: RgbColourZoneState;
  fan2: RgbColourZoneState;
  back: RgbColourZoneState;
  ring: RgbColourZoneState;
  logo: RgbLogoZoneState;
}

/** Fresh default zone state: RGB zones white/100/on, logo on/100. */
export function defaultRgbZonesState(): RgbZonesState {
  const rgb = (): RgbColourZoneState => ({ on: true, colourHex: '#ffffff', brightness: 100 });
  return { fan1: rgb(), fan2: rgb(), back: rgb(), ring: rgb(), logo: { on: true, brightness: 100 } };
}

export type RgbEffectId = 'breathe' | 'rainbow';
export type RgbEffectState = 'stopped' | 'playing' | 'failed';

export const RGB_EFFECT_PLAYING_COPY = 'Effect playing — colours are streaming to the controller now. Stop restores the lighting from before Play.';
export const RGB_EFFECT_FAILED_COPY = 'The effect stopped because a colour could not be sent to the RGB controller. It may already be partly applied — check the lighting, then try again.';

/** Local page mode for the effect panel; 'static' never enters any payload. */
export type RgbEffectArmed = 'static' | 'breathe' | 'rainbow';

export interface RgbPreset {
  id: string;
  name: string;
  sub: string;
  /** CSS background for the tile swatch (trusted constant, designer-specified). */
  swatch: string;
  zones: RgbZonesState;
  effectArmed: RgbEffectArmed;
  effect: {
    kind: RgbEffectId;
    colourHex: string;
    speed: number;
    targets: RgbZoneId[];
  };
}

function presetRgbZone(colourHex: string, brightness = 100, on = true): RgbColourZoneState {
  return { on, colourHex, brightness };
}

function presetZones(colourHex: string): RgbZonesState {
  return {
    fan1: presetRgbZone(colourHex),
    fan2: presetRgbZone(colourHex),
    back: presetRgbZone(colourHex),
    ring: presetRgbZone(colourHex),
    logo: { on: true, brightness: 100 },
  };
}

function presetZonesAllOff(): RgbZonesState {
  const off = (): RgbColourZoneState => ({ on: false, colourHex: '#ffffff', brightness: 100 });
  return { fan1: off(), fan2: off(), back: off(), ring: off(), logo: { on: false, brightness: 100 } };
}

const ALL_ZONE_IDS: RgbZoneId[] = ['fan1', 'fan2', 'back', 'ring', 'logo'];

/** Built-in staging presets (designer handoff): clicking a tile only
 *  fills in the controls; nothing is sent until Apply zones or Play. */
export const RGB_PRESETS: readonly RgbPreset[] = [
  {
    id: 'static-white',
    name: 'Static White',
    sub: 'All zones · Static',
    swatch: '#f4f6fa',
    zones: presetZones('#ffffff'),
    effectArmed: 'static',
    effect: { kind: 'breathe', colourHex: '#ffffff', speed: 5, targets: [...ALL_ZONE_IDS] },
  },
  {
    id: 'azure-static',
    name: 'Azure Static',
    sub: 'All zones · Static',
    swatch: '#38b6ff',
    zones: presetZones('#38b6ff'),
    effectArmed: 'static',
    effect: { kind: 'breathe', colourHex: '#38b6ff', speed: 5, targets: [...ALL_ZONE_IDS] },
  },
  {
    id: 'ember-static',
    name: 'Ember Static',
    sub: 'All zones · Static',
    swatch: '#ff8a3d',
    zones: presetZones('#ff8a3d'),
    effectArmed: 'static',
    effect: { kind: 'breathe', colourHex: '#ff8a3d', speed: 5, targets: [...ALL_ZONE_IDS] },
  },
  {
    id: 'breathe',
    name: 'Breathe',
    sub: 'Breathe · all zones',
    swatch: 'radial-gradient(circle at 35% 35%, #7c5cff, #241a4d)',
    zones: presetZones('#ffffff'),
    effectArmed: 'breathe',
    effect: { kind: 'breathe', colourHex: '#7c5cff', speed: 5, targets: [...ALL_ZONE_IDS] },
  },
  {
    id: 'rainbow-wave',
    name: 'Rainbow Wave',
    sub: 'Rainbow · fans, ring, back',
    swatch: 'linear-gradient(135deg, #ff3b30, #ff9500, #ffd60a, #32d74b, #0a84ff, #bf5af2)',
    zones: presetZones('#ffffff'),
    effectArmed: 'rainbow',
    effect: { kind: 'rainbow', colourHex: '#ffffff', speed: 5, targets: ['fan1', 'fan2', 'back', 'ring'] },
  },
  {
    id: 'fan-ring-breathe',
    name: 'Fan & Ring Breathe',
    sub: 'Fans azure · Ring violet · Breathe ring',
    swatch: 'linear-gradient(135deg, #38b6ff 0 55%, #b45cff 55% 100%)',
    zones: {
      fan1: presetRgbZone('#38b6ff'),
      fan2: presetRgbZone('#38b6ff'),
      back: presetRgbZone('#38b6ff'),
      ring: presetRgbZone('#b45cff'),
      logo: { on: true, brightness: 100 },
    },
    effectArmed: 'breathe',
    effect: { kind: 'breathe', colourHex: '#ffffff', speed: 4, targets: ['ring'] },
  },
  {
    id: 'slow-pulse',
    name: 'Slow Pulse',
    sub: 'Breathe · mint · slow',
    swatch: 'radial-gradient(circle at 35% 35%, #2ee6a8, #0d2b21)',
    zones: presetZones('#ffffff'),
    effectArmed: 'breathe',
    effect: { kind: 'breathe', colourHex: '#2ee6a8', speed: 2, targets: [...ALL_ZONE_IDS] },
  },
  {
    id: 'all-lights-off',
    name: 'All Lights Off',
    sub: 'Staged · press Apply zones',
    swatch: '#10131a',
    zones: presetZonesAllOff(),
    effectArmed: 'static',
    effect: { kind: 'breathe', colourHex: '#ffffff', speed: 5, targets: [...ALL_ZONE_IDS] },
  },
];

export interface RgbView {
  state: 'supported' | 'unsupported';
  title: string;
  board: string;
  description: string;
  actions: RgbViewAction[];
  nativeState: RgbNativeState;
  effectState: RgbEffectState;
  /** True only for the native Intel row with a ready controller. */
  showNativeControls: boolean;
  /** True for every native row (launch fallback retained, incl. ready). */
  showLaunchFallback: boolean;
}

/** Unsupported title; the page imports this constant, never inlines the copy. */
export const RGB_NOT_SUPPORTED_TITLE = 'Not supported on this GPU.';

export const RGB_BOARDS: readonly RgbBoard[] = [
  {
    // Source: Intel download 743675 + KB 000092545 (A770 LE only).
    // Null-subsys rationale (A3, user-accepted): 0x8086 is Intel itself and
    // the payload reports a zero IGCL subsys id as null.
    name: 'Intel Arc A770 LE',
    subsysVendor: 0x8086,
    subsysId: null,
    deviceId: '0x56a0',
    controller: 'intel-arc-rgb',
    vendorKey: 'intel',
    vendorApp: 'Intel Arc RGB Controller',
    controls: 'native',
    evidence: 'Intel download 743675 and Intel KB 000092545 list RGB control for the Intel Arc A770 Limited Edition only, not AIB A770 boards. A3 (user-accepted): subsysVendor 0x8086 with subsysId null, matching the payload null for a zero IGCL subsys id. Native single-colour control reimplements the OpenRGB Intel Arc A770 LE controller protocol (SendDirectPacket and zone tables, upstream fetched 2026-12-13); the vendor-app launch fallback is retained.',
  },
  {
    // Source: ASRock product sheet POLYCHROME SYNC claim + user firsthand
    // report 2026-12-13 (Polychrome controlled the card).
    name: 'ASRock A770 Phantom Gaming D 8GB OC',
    subsysVendor: 0x1849,
    subsysId: 0x6001,
    deviceId: '0x56a0',
    controller: 'asrock-polychrome',
    vendorKey: 'asrock',
    vendorApp: 'ASRock Polychrome SYNC',
    controls: 'launch',
    evidence: 'ASRock product sheet POLYCHROME SYNC claim for the A770 Phantom Gaming D 8GB OC, plus user firsthand report 2026-12-13 (Polychrome controlled the card); controller protocol identity unverified, so launch-only, never native.',
  },
  {
    // Source: ASRock product page + FAQ 524 (only B580 SL 12GO).
    name: 'ASRock B580 Steel Legend 12GB OC',
    subsysVendor: 0x1849,
    subsysId: 0x6020,
    deviceId: '0xe20b',
    controller: 'asrock-polychrome',
    vendorKey: 'asrock',
    vendorApp: 'ASRock Polychrome SYNC',
    controls: 'launch',
    evidence: 'ASRock product page for the Arc B580 Steel Legend 12GB OC and ASRock FAQ 524: Polychrome SYNC applies to the B580 Steel Legend 12GO only, not the Challenger (0x6021).',
  },
  {
    // Source: Acer Predator BiFrost A770 OC board evidence (spec row 4):
    // RGB lighting under the Acer Predator BiFrost branding.
    name: 'Acer Predator BiFrost A770 OC',
    subsysVendor: 0x1025,
    subsysId: 0x3888,
    deviceId: '0x56a0',
    controller: 'acer-bifrost',
    vendorKey: 'acer',
    vendorApp: 'Acer Predator BiFrost',
    controls: 'launch',
    evidence: 'Acer Predator BiFrost A770 OC board evidence for RGB lighting under the Acer Predator BiFrost branding; launch-only in the MVP with no native controller claim.',
  },
  {
    // Source: Acer Predator BiFrost A750 OC board evidence (spec row 5);
    // subsys pair 0x1025/0xB102 is also the live-pinned AIB decode in aib.ts.
    name: 'Acer Predator BiFrost A750 OC',
    subsysVendor: 0x1025,
    subsysId: 0xb102,
    deviceId: '0x56a1',
    controller: 'acer-bifrost',
    vendorKey: 'acer',
    vendorApp: 'Acer Predator BiFrost',
    controls: 'launch',
    evidence: 'Acer Predator BiFrost A750 OC board evidence for RGB lighting under the Acer Predator BiFrost branding (the live-pinned 0x1025/0xB102 pair); launch-only in the MVP with no native controller claim.',
  },
];

/** '0x000056a0' / '0x56A0' / 0x56a0 -> '0x56a0'; anything else -> null. */
function shortDeviceId(value: unknown): string | null {
  if (typeof value !== 'string' && typeof value !== 'number') return null;
  const canonical = normalizePciDeviceId(value);
  if (canonical === null) return null;
  return '0x' + Number.parseInt(canonical, 16).toString(16);
}

/**
 * The exact board row for a device, or null. Exact-match on
 * (pciSubsysVendorId, pciSubsysId, normalized pciDeviceId): missing or
 * malformed fields, non-Intel vendors, and name-only matches all resolve
 * null. Never throws. The LE row's null subsysId matches only an explicit
 * null payload value (the backend's zero-subsys encoding), not an absent
 * field.
 */
/**
 * Dashboard RGB entry-point gate: shown ONLY on the Intel Arc A770
 * Limited Edition card (the `intel-arc-rgb` matrix row, exact triple
 * incl. explicit-null subsys). Intel implementation only for now —
 * revisitable when another board ever gains native control. Page and
 * deep-link behaviour are unchanged; this gates the icon only.
 */
export function rgbIconVisibleFor(device: RgbDeviceIdentity | null | undefined): boolean {
  return rgbBoardFor(device)?.controller === 'intel-arc-rgb';
}

export function rgbBoardFor(device: RgbDeviceIdentity | null | undefined): RgbBoard | null {
  try {
    if (!device || typeof device !== 'object') return null;
    const fields = device as Record<string, unknown>;
    const subsysVendor = fields.pciSubsysVendorId;
    if (typeof subsysVendor !== 'number' || !Number.isFinite(subsysVendor)) return null;
    const deviceId = shortDeviceId(fields.pciDeviceId);
    if (deviceId === null) return null;
    const subsysId = fields.pciSubsysId;
    const row = RGB_BOARDS.find((board) => board.subsysVendor === subsysVendor
      && board.deviceId === deviceId
      && (board.subsysId === null ? subsysId === null : subsysId === board.subsysId));
    return row ?? null;
  } catch {
    return null;
  }
}

/** The board name a device carries, or '-' when it has none. */
function deviceBoardName(device: RgbDeviceIdentity | null | undefined): string {
  if (!device || typeof device !== 'object') return '-';
  const name = (device as Record<string, unknown>).name;
  return typeof name === 'string' && name.trim().length > 0 ? name.trim() : '-';
}

/** Normalize an untrusted native status; anything malformed is unknown. */
function normalizeEffectState(value: unknown): RgbEffectState {
  return value === 'playing' || value === 'failed' ? value : 'stopped';
}

function normalizeNativeState(value: unknown): RgbNativeState {
  return value === 'native-ready' || value === 'controller-not-found' || value === 'controller-ambiguous'
    ? value
    : 'unknown';
}

/** '#rrggbb' (case-insensitive) -> [r, g, b], or null. Never throws. */
export function rgbHexToChannels(hex: unknown): [number, number, number] | null {
  if (typeof hex !== 'string') return null;
  const match = /^#([0-9a-fA-F]{2})([0-9a-fA-F]{2})([0-9a-fA-F]{2})$/.exec(hex);
  if (!match) return null;
  return [Number.parseInt(match[1], 16), Number.parseInt(match[2], 16), Number.parseInt(match[3], 16)];
}

function clampInt(value: unknown, min: number, max: number, fallback: number): number {
  const n = typeof value === 'number' && Number.isFinite(value) ? Math.round(value) : fallback;
  return Math.min(max, Math.max(min, n));
}

export interface RgbWireColourZone {
  on: boolean;
  colour: { r: number; g: number; b: number };
  brightness: number;
}

export interface RgbWireLogoZone {
  on: boolean;
  brightness: number;
}

export interface RgbWireZones {
  fan1: RgbWireColourZone;
  fan2: RgbWireColourZone;
  back: RgbWireColourZone;
  ring: RgbWireColourZone;
  logo: RgbWireLogoZone;
}

function wireColourZone(state: RgbColourZoneState): RgbWireColourZone {
  const channels = rgbHexToChannels(state?.colourHex) ?? [255, 255, 255];
  return {
    on: state?.on === true,
    colour: { r: channels[0], g: channels[1], b: channels[2] },
    brightness: clampInt(state?.brightness, 0, 100, 100),
  };
}

/** Zone UI state -> the strict `{zones}` wire shape (host re-validates). */
export function rgbZonesPayload(zones: RgbZonesState): RgbWireZones {
  const source = zones as RgbZonesState | null | undefined;
  const fallback = defaultRgbZonesState();
  const pick = (zone: RgbColourZoneState | undefined, fallbackZone: RgbColourZoneState): RgbWireColourZone =>
    wireColourZone(zone ?? fallbackZone);
  return {
    fan1: pick(source?.fan1, fallback.fan1),
    fan2: pick(source?.fan2, fallback.fan2),
    back: pick(source?.back, fallback.back),
    ring: pick(source?.ring, fallback.ring),
    logo: {
      on: source?.logo?.on === true,
      brightness: clampInt(source?.logo?.brightness, 0, 100, 100),
    },
  };
}

/** Payload-JSON equality of two zone states (the acked-applied test). */
export function rgbZonesEqual(a: RgbZonesState, b: RgbZonesState): boolean {
  return JSON.stringify(rgbZonesPayload(a)) === JSON.stringify(rgbZonesPayload(b));
}

/**
 * Per-request Play ownership coordinator (B2). A module-level
 * lifecycle chain encompasses each whole attempt: wait for turn ->
 * recheck departed/stale -> invoke Play -> ack handling (adopt, or
 * Stop cleanup when departed) -> cleanup completion. The chain
 * advances only when an attempt fully settles, so a later Play can
 * never invoke (or be orphaned by) an earlier attempt's cleanup.
 * Backend identity settlement remains a backstop; this renderer
 * serialization is primary — the backend cannot stop a stream the
 * renderer never sends Stop for.
 */
export interface RgbPlayAttempt {
  invokePlay: () => Promise<unknown>;
  onAdopt: () => void;
  onCurrentReject?: () => void;
}

export interface RgbPlayCoordinator {
  run(gen: number, isCurrent: () => boolean, attempt: RgbPlayAttempt): Promise<void>;
  markAllDeparted(): void;
  pendingCount(): number;
}

export function createRgbPlayCoordinator(deps: { invokeStop: () => Promise<unknown> }): RgbPlayCoordinator {
  let chain: Promise<void> = Promise.resolve();
  const pending = new Set<{ gen: number; departed: boolean }>();
  return {
    pendingCount: () => pending.size,
    markAllDeparted: () => {
      for (const owner of pending) owner.departed = true;
    },
    run: (gen, isCurrent, attempt) => {
      const owner = { gen, departed: false };
      pending.add(owner);
      const settled = (async (): Promise<void> => {
        await chain;
        if (owner.departed || !isCurrent()) return;
        let outcome: 'adopt' | 'cleanup' | 'reject-current';
        try {
          await attempt.invokePlay();
          outcome = owner.departed || !isCurrent() ? 'cleanup' : 'adopt';
        } catch {
          outcome = owner.departed || !isCurrent() ? 'cleanup' : 'reject-current';
        }
        if (outcome === 'adopt') {
          attempt.onAdopt();
        } else if (outcome === 'cleanup') {
          try { await deps.invokeStop(); } catch { /* departed cleanup is best-effort */ }
        } else {
          attempt.onCurrentReject?.();
        }
      })();
      chain = settled.then(() => undefined, () => undefined);
      return settled.finally(() => { pending.delete(owner); });
    },
  };
}

export type RgbPollDecision = 'noop' | 'status-only' | 'draw';

/**
 * Poll redraw discipline (B5): an unchanged effect status must not
 * redraw (that would restart CSS animations and drop focus). Only a
 * changed status line mutates its text node; state/effect changes draw.
 */
export function rgbPollDecision(input: {
  prevState: RgbEffectState;
  nextState: RgbEffectState;
  prevEffect: RgbEffectId | null;
  nextEffect: RgbEffectId | null;
  statusTextChanged: boolean;
}): RgbPollDecision {
  if (input.prevState !== input.nextState || input.prevEffect !== input.nextEffect) return 'draw';
  return input.statusTextChanged ? 'status-only' : 'noop';
}

export interface RgbEffectPlayRequest {
  effect: RgbEffectId;
  targets: readonly RgbZoneId[];
  speed: number;
  colourHex?: string;
  zones: RgbZonesState;
  restoreZones: RgbZonesState;
}

export interface RgbEffectPlayPayload {
  effect: RgbEffectId;
  targets: RgbZoneId[];
  speed: number;
  colour?: { r: number; g: number; b: number };
  zones: RgbWireZones;
  restoreZones: RgbWireZones;
}

/** Play request -> wire payload. Colour is included iff breathe
 *  (the host forbids it for rainbow). Speed is an ArcPower step 1..=10. */
export function rgbEffectPlayPayload(request: RgbEffectPlayRequest): RgbEffectPlayPayload {
  const payload: RgbEffectPlayPayload = {
    effect: request.effect,
    targets: [...request.targets],
    speed: clampInt(request.speed, 1, 10, 5),
    zones: rgbZonesPayload(request.zones),
    restoreZones: rgbZonesPayload(request.restoreZones),
  };
  if (request.effect === 'breathe') {
    const channels = rgbHexToChannels(request.colourHex) ?? [255, 255, 255];
    payload.colour = { r: channels[0], g: channels[1], b: channels[2] };
  }
  return payload;
}

export interface RgbFrozenPlayRequest {
  payload: RgbEffectPlayPayload;
  effectId: RgbEffectId;
}

/**
 * Freeze a Play request at click time (B7): materializes the full
 * wire payload synchronously from the click-time control values, so
 * a coordinator-queued invocation can never observe post-click edits
 * to the mutable page state. The builders allocate fresh objects
 * throughout (targets copied, zone objects rebuilt from primitives),
 * so the frozen payload shares no references with the sources.
 */
export function buildFrozenPlayRequest(input: {
  effectKind: RgbEffectId;
  effectColourHex: string;
  effectSpeed: number;
  effectTargets: readonly RgbZoneId[];
  zones: RgbZonesState;
  restoreZones: RgbZonesState;
}): RgbFrozenPlayRequest {
  const effectId = input.effectKind;
  const payload = rgbEffectPlayPayload({
    effect: effectId,
    targets: [...input.effectTargets],
    speed: input.effectSpeed,
    colourHex: input.effectColourHex,
    zones: input.zones,
    restoreZones: input.restoreZones,
  });
  return { payload, effectId };
}

export interface RgbControlAvailability {
  inputs: boolean;
  apply: boolean;
  off: boolean;
  play: boolean;
  stop: boolean;
  vendor: boolean;
}

/**
 * Control availability matrix (pure). Inputs track zone/effect edits
 * without writing (enabled unless playing); busy only gates the
 * send buttons; the vendor launch fallback is ALWAYS enabled.
 */
export function rgbControlAvailability(input: {
  nativeReady: boolean;
  effectState: RgbEffectState;
  busy: boolean;
  targetsEmpty: boolean;
}): RgbControlAvailability {
  const playing = input.effectState === 'playing';
  const ready = input.nativeReady === true;
  return {
    inputs: ready && !playing,
    apply: ready && !playing && !input.busy,
    off: ready && !playing && !input.busy,
    play: ready && !input.targetsEmpty && !playing && !input.busy,
    stop: ready && playing && !input.busy,
    vendor: true,
  };
}

/**
 * The RGB page view model. Unsupported (including no device) yields the
 * exact not-supported title, a description naming the board, and zero
 * actions. Launch rows yield exactly one vendor-app action ('Launch ...'
 * only when the status proves the app installed, otherwise 'Get ...').
 * The native Intel row always keeps the vendor-app launch fallback; only
 * a ready controller adds the zone/effect actions. The optional
 * third parameter defaults to 'unknown' (launch fallback only); the
 * optional fourth carries the effect state (default 'stopped').
 */
export function rgbView(
  device: RgbDeviceIdentity | null | undefined,
  vendorStatus: RgbVendorStatus | boolean | null | undefined,
  nativeStatus?: RgbNativeState,
  effectState?: RgbEffectState,
): RgbView {
  const nativeState = normalizeNativeState(nativeStatus);
  const normalizedEffectState = normalizeEffectState(effectState);
  const board = rgbBoardFor(device);
  if (!board) {
    const name = deviceBoardName(device);
    return {
      state: 'unsupported',
      title: RGB_NOT_SUPPORTED_TITLE,
      board: name,
      description: 'No RGB controller is available for ' + name + ' in Arc Power.',
      actions: [],
      nativeState,
      effectState: normalizedEffectState,
      showNativeControls: false,
      showLaunchFallback: false,
    };
  }
  const installed = vendorStatus === true
    || (typeof vendorStatus === 'object' && vendorStatus !== null && vendorStatus.installed === true);
  const verb = installed ? 'Launch' : 'Get';
  const vendorAction: RgbViewAction = { id: 'vendor-app', label: verb + ' ' + board.vendorApp };
  if (board.controls !== 'native') {
    return {
      state: 'supported',
      title: board.vendorApp,
      board: board.name,
      description: 'RGB lighting for this GPU is controlled by the ' + board.vendorApp + ' app.',
      actions: [vendorAction],
      nativeState,
      effectState: normalizedEffectState,
      showNativeControls: false,
      showLaunchFallback: false,
    };
  }
  const launchDescription = 'RGB lighting for this GPU is controlled by the ' + board.vendorApp + ' app.';
  if (nativeState === 'native-ready') {
    return {
      state: 'supported',
      title: board.vendorApp,
      board: board.name,
      description: 'Colours are sent directly to the graphics-card controller — the Intel app is not needed. They are not stored on the card and may not survive a restart. Effects are not stored on the card either. Saved profiles are stored in Arc Power on this PC. The logo LED is white-only. In effects it stays white and changes only in brightness.',
      actions: [
        { id: 'intel-apply-zones', label: 'Apply zones' },
        { id: 'intel-off', label: 'Off' },
        { id: 'intel-effect-play', label: 'Play' },
        { id: 'intel-effect-stop', label: 'Stop' },
        vendorAction,
      ],
      nativeState,
      effectState: normalizedEffectState,
      showNativeControls: true,
      showLaunchFallback: true,
    };
  }
  const description = nativeState === 'controller-not-found'
    ? launchDescription + ' The RGB controller was not found; its USB cable may be missing or disconnected.'
    : nativeState === 'controller-ambiguous'
      ? launchDescription + ' More than one RGB controller was found, so Arc Power will not guess which one to use.'
      : launchDescription;
  return {
    state: 'supported',
    title: board.vendorApp,
    board: board.name,
    description,
    actions: [vendorAction],
    nativeState,
    effectState: normalizedEffectState,
    showNativeControls: false,
    showLaunchFallback: true,
  };
}

/**
 * Resolve the routed device: a valid numeric deviceId in the hash that
 * names a known device wins, otherwise the active device, otherwise null.
 * Mirrors the driver-library resolution; never throws on a malformed hash.
 */
export function rgbTargetDeviceId(
  devices: ReadonlyArray<{ id: number }>,
  activeId: number | null,
  hash: string,
): number | null {
  try {
    const text = typeof hash === 'string' ? hash : '';
    const requested = new URLSearchParams(text.split('?')[1] ?? '').get('deviceId');
    if (requested !== null && /^\d+$/.test(requested)) {
      const id = Number(requested);
      if (Number.isSafeInteger(id) && Array.isArray(devices) && devices.some((device) => device?.id === id)) {
        return id;
      }
    }
  } catch {
    // A malformed hash falls through to the active device below.
  }
  return activeId ?? null;
}