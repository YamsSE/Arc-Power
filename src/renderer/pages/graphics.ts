// Arc Power - M8 the Graphics tab (the IGS-mirror page). Standard cards are
// rendered in the planned order: XeSS Frame Generation Override, Frame
// Synchronization, FPS Limit, Low Latency. Integrated/mobile adapters may
// prepend their merged Endurance Gaming and shared-memory cards. The page mirrors
// Intel Graphics Software (IGS):
// every setting is a real IGCL 3D feature (ctlGetSupported3DCapabilities /
// ctlGetSet3DFeature - live-verified settable on this driver by the M8
// checkpoint-1 probe).
//
// M10b: the page gains a second view mode - "Graphics | Display" (the M9
// Monitoring-view pattern: the segmented pill + the view container + the
// module view state). The Display view mirrors the IGS "Display" tab: the
// per-display selector, GENERAL (scaling + VRR), COLOR (quantization + the
// driver-backed color controls) and INFORMATION (the read-only rows). Each
// writable surface is capability-gated and verified by native read-back;
// unavailable controls remain visibly read-only instead of pretending to
// apply.
//
// The DEDICATED graphics + display apply paths (plan-review S1): the page
// NEVER rides the OC apply-routing machinery - the 'graphics:apply' +
// 'display:apply' IPC channels + the 'graphics-apply'/'display-apply'
// worker ops. NO OC waiver anywhere in the flow; the elevation toast
// pattern (workerApply && !elevated) is kept - the worker still spawns
// elevated for the packaged app.
//
// The card/chip/Apply pattern mirrors the Tuning page: the dirty vs the
// LOADED DRIVER state -> the chip + the floating Apply button appear.
// M9: the shared chip state machine (pure/chip.ts) drives the per-card
// status + the NEW per-card Apply button: 'none' (pristine - the hidden
// attribute, invisible via the CSS [hidden] fix), green "Applied" while
// equal to the last applied, 'dirty' (the per-card Apply button - the old
// "Unapplied" warn chip is GONE). The supported-features caps gate the
// cards ('Not supported on this GPU.' - no control); the driver's
// SupportedTypes gate the dropdown options
// (Smart/Speed Sync only when the driver exposes them - the honest probe record;
// the M9 On + Boost change makes the Low Latency list FULL off/on/on-boost
// on every driver - the card gate stays).
//
// The no-Intel guard renders FIRST (deviceId null -> 'No GPU available.') -
// graphics:get / display:get are NEVER called with a null deviceId
// (assertValidDeviceId would throw).

import { el, clear } from '../dom.ts';
import type { Page, PageContext } from '../router.ts';
import { api } from '../ipc.ts';
import { toast } from '../components/toast.ts';
import { applyFailureText, CONTROL_LABELS, errorMessage } from '../pure/errors.ts';
import { buildDeviceSelect } from '../components/device-select.ts';
import { createSegmentedControl, type SegmentedControl } from '../components/segmented-control.ts';
import { renderScreenPostprocessCard } from '../components/sharpening.ts';
import { activeDeviceLabel } from '../pure/device.ts';
import { graphicsUnavailable, graphicsUnavailableBanner } from './graphics-unavailable.ts';
import { buildDropdown, type DropdownElement } from '../components/dropdown.ts';
import { chipState } from '../pure/chip.ts';
import { isBattlemageGpuName } from '../pure/hardware-icons.ts';
import {
  FRAME_GEN_OPTIONS,
  FLIP_MODE_OPTIONS,
  LOW_LATENCY_OPTIONS,
  ENDURANCE_GAMING_OPTIONS,
  ENDURANCE_GAMING_MODE_OPTIONS,
  frameLimitRange,
  clampFrameLimitValue,
  normalizeGraphicsSettings,
  validateGraphicsSettings,
  computeGraphicsDirty,
  buildGraphicsSettings,
  isGraphicsControlSupported,
  isGraphicsControlDirtyVsApplied,
  shouldRenderSettingsCardsFromPush,
  graphicsFloatingGate,
} from '../pure/graphics.ts';
import {
  DISPLAY_BPC_OPTIONS,
  DISPLAY_NO_DISPLAYS_MESSAGE,
  DISPLAY_WIRE_FORMAT_OPTIONS,
  displayViewStateOf,
  isDisplayControlSupported,
  displayDriverValue,
  displaySettingValue,
  normalizeDisplaySettings,
  validateDisplaySettings,
  snapDisplayColorValue,
  rawScalingForView,
  effectiveScalingModeOf,
  scalingViewOf as displayScalingViewOf,
  scalingMethodViewOf as displayScalingMethodViewOf,
  scalingMethodOptionsForView,
  scalingModeViewOptionsForDisplay,
  customScalingPreferenceOf,
  resolveDisplayState,
  type DisplayColorRange,
  isDisplayControlDirtyVsApplied as isDisplayControlDirtyVsAppliedPure,
  selectedDisplayOf,
} from '../pure/display.ts';
import type { DisplayCapability, DisplaySettings, DisplayState, FrameGenOverride, FlipMode, GraphicsSettings, GraphicsState, LowLatency } from '../types.ts';

export const APPLY_BTN_TEXT = 'Apply';
export const APPLY_BTN_BUSY_TEXT = 'Applying…';
// M2C-C first-apply elevation explanation (the Tuning pattern): shown right
// before the UAC prompt (a short toast - the prompt itself is the OS's,
// this explains why).
export const ELEVATION_TOAST_TEXT = 'Administrator approval is needed to apply GPU settings.';
export const ELEVATION_CANCELED_TEXT = 'Apply requires administrator approval.';

// The driver notes (one per card).
// M23: EXPORTED - the ADVANCED overlay's Graphics tab imports them (export,
// never duplicate - the option lists/labels/titles/notes are the single
// source both surfaces render from).
export const CARD_NOTES: Record<string, string> = {
  enduranceGaming: 'Battery-aware game tuning for supported Intel integrated or mobile graphics. Auto lets the driver manage the mode while on battery.',
  enduranceGamingMode: 'Choose the battery target used by Endurance Gaming: 60 FPS, 40 FPS, or 30 FPS.',
  sharedMemoryOverride: 'Changes how much system memory the integrated or mobile GPU/NPU may share. Restart Windows after applying.',
  frameGenOverride: "Sets the driver's XeSS frame-generation override for games that use XeSS Frame Generation (the game may need a restart for the change to apply).",
  flipMode: 'Choose how frames are synchronized with your display.',
  frameLimit: 'A driver-level frame-rate cap. The limiter works independently of Arc Power.',
  lowLatency: 'The driver\'s XeLL-based low-latency mode.',
  prebuiltShaderDownload: 'Automatically download and cache precompiled shaders for smoother game startup and fewer shader-compilation hitches.',
};

// Display-view notes for the driver-backed IGS-style controls.
const DISPLAY_SCALING_NOTE = 'Changes may briefly flash the display.';
const DISPLAY_SCALING_METHOD_NOTE = 'Custom mode exposes horizontal and vertical scaling.';
const DISPLAY_GLOBAL_VRR_NOTE = 'Choose when variable refresh rate is used.';
const DISPLAY_VRR_NOTE = 'Choose whether variable refresh rate is enabled.';
const DISPLAY_SLIDERS_NOTE = 'IGS-style display color controls.';
const DISPLAY_MANAGED_COLOR_NOTE = 'Values shown are Arc Power settings, starting from defaults. Applying replaces the corresponding IGS color adjustments; changes made in IGS are not read here.';
const DISPLAY_WIRE_READONLY_NOTE = 'The driver did not report writable color-format data.';

export const CARD_TITLES: Record<string, string> = {
  enduranceGaming: 'Endurance Gaming',
  enduranceGamingMode: 'Endurance Gaming Preset',
  sharedMemoryOverride: 'Shared GPU/NPU Memory Override',
  frameGenOverride: 'XeSS Frame Generation Override',
  flipMode: 'Frame Synchronization',
  frameLimit: 'FPS Limit',
  lowLatency: 'Low Latency Mode',
  prebuiltShaderDownload: 'Precompiled Shaders',
};

export const DROPDOWN_LABELS: Record<string, Record<string, string>> = {
  enduranceGaming: { off: 'Off', on: 'On', auto: 'Auto' },
  enduranceGamingMode: { performance: 'Performance · 60 FPS', balanced: 'Balanced · 40 FPS', battery: 'Battery · 30 FPS' },
  frameGenOverride: { 'app-choice': 'Application Default', '2x': '2x Frame Generation', '3x': '3x Frame Generation', '4x': '4x Frame Generation' },
  flipMode: { 'application-default': 'Application Choice', 'vsync-on': 'Enable VSync', 'vsync-off': 'Disable VSync', 'smooth-sync': 'Smooth Sync', 'speed-frame': 'Speed Sync', 'smart-vsync': 'Smart VSync' },
  lowLatency: { off: 'Off', on: 'On', 'on-boost': 'On + Boost' },
};

// M10b: the Display dropdown label maps (the canonical driver strings ->
// the IGS-style labels).
const QUANTIZATION_LABELS: Record<string, string> = {
  default: 'Default',
  limited: 'Limited',
  full: 'Full',
};
const SCALING_MODE_LABELS: Record<string, string> = {
  identity: 'Identity',
  centered: 'Centered',
  stretched: 'Stretched',
  'aspect-ratio-centered-max': 'Aspect Ratio Centered Max',
  custom: 'Custom',
};
const IGS_SCALING_MODE_OPTIONS = ['gpu-scaling', 'display-scaling', 'retro-scaling'];
const IGS_SCALING_MODE_LABELS: Record<string, string> = {
  'gpu-scaling': 'GPU Scaling',
  'display-scaling': 'Display Scaling',
  'retro-scaling': 'Retro Scaling',
};
const IGS_SCALING_METHOD_LABELS: Record<string, string> = {
  'maintain-display-scaling': 'Maintain Display Scaling',
  custom: 'Custom',
  centered: 'Centered',
  stretched: 'Stretched',
  'aspect-ratio-centered-max': 'Aspect Ratio Centered Max',
  integer: 'Integer Scaling',
  'nearest-neighbour': 'Nearest Neighbour',
};

function scalingStateNoteOf(display: DisplayState['displays'][number] | null): string {
  const preferred = display?.preferredScalingMode;
  const preferredLabel = preferred === 'centered' || preferred === 'stretched' || preferred === 'aspect-ratio-centered-max'
    ? IGS_SCALING_METHOD_LABELS[preferred]
    : undefined;
  if (display?.scalingPreferenceSource === 'arc-selection') {
    const selected = display.scalingPreference === 'gpu-scaling'
      ? `GPU Scaling${preferredLabel ? ` (${preferredLabel})` : ''}`
      : 'Display Scaling';
    const readback = display.scalingMode === 'identity'
      ? ' No GPU resizing is active at the current desktop resolution.'
      : '';
    return `Arc Power saved selection: ${selected}.${readback} Changes made in Intel Graphics Software may not be reflected until the Arc selection is updated. ${DISPLAY_SCALING_NOTE}`;
  }
  return DISPLAY_SCALING_NOTE;
}
const GLOBAL_VRR_LABELS: Record<string, string> = {
  fullscreen: 'Fullscreen',
  'fullscreen-windowed': 'Fullscreen & Windowed',
  disabled: 'Disabled',
};
const VARIABLE_REFRESH_RATE_LABELS: Record<string, string> = {
  enabled: 'Enabled',
  disabled: 'Disabled',
};
const IGS_WIRE_FORMAT_LABELS: Record<string, string> = {
  RGB: 'RGB',
  YCbCr420: 'YCbCr 4:2:0',
  YCbCr422: 'YCbCr 4:2:2',
  YCbCr444: 'YCbCr 4:4:4',
};
const RETRO_SCALING_LABELS: Record<string, string> = {
  integer: 'Integer Scaling',
  'nearest-neighbour': 'Nearest Neighbour',
};
const ARC_SYNC_LABELS: Record<string, string> = {
  recommended: 'Recommended',
  excellent: 'Excellent',
  good: 'Good',
  compatible: 'Compatible',
  off: 'Off',
  vesa: 'VESA',
  custom: 'Custom',
};

// Documented IGS defaults. A driver may omit one of these values from its
// capability list; callers then retain the historical first-supported
// fallback instead of manufacturing an unsupported reset payload.
export const GRAPHICS_RESET_DEFAULTS: Record<string, string> = {
  enduranceGaming: 'off',
  enduranceGamingMode: 'performance',
  frameGenOverride: 'app-choice',
  flipMode: 'application-default',
  lowLatency: 'off',
};
export const DROPDOWN_OPTIONS: Record<string, string[]> = {
  enduranceGaming: ENDURANCE_GAMING_OPTIONS,
  enduranceGamingMode: ENDURANCE_GAMING_MODE_OPTIONS,
  frameGenOverride: FRAME_GEN_OPTIONS,
  flipMode: FLIP_MODE_OPTIONS,
  lowLatency: LOW_LATENCY_OPTIONS,
};

const DISPLAY_RESET_DEFAULTS: Record<string, string> = {
  globalVrrMode: 'fullscreen',
  quantizationRange: 'default',
};

function resetOption(key: string, options: string[], defaults: Record<string, string>): string | null {
  if (options.length === 0) return null;
  const documented = defaults[key];
  return documented && options.includes(documented) ? documented : options[0];
}

function displayWireFormatDefault(display: DisplayState['displays'][number]): NonNullable<DisplaySettings['wireFormat']> | null {
  const models = display.supportedOptions.wireFormats.filter((model) => DISPLAY_WIRE_FORMAT_OPTIONS.includes(model as NonNullable<DisplaySettings['wireFormat']>['model']));
  const depths = display.supportedOptions.bpcDepths.filter((depth) => DISPLAY_BPC_OPTIONS.includes(depth));
  if (models.length === 0 || depths.length === 0) return null;
  return {
    model: (models.includes('RGB') ? 'RGB' : models[0]) as NonNullable<DisplaySettings['wireFormat']>['model'],
    depth: depths.includes(8) ? 8 : depths[0],
  };
}

// Per-render mutable state (hoisted so onUpdate can refresh in place -
// only one page renders at a time, the Tuning pattern).
let graphicsState: GraphicsState | null = null;
let draft: GraphicsSettings = {};
let applied: GraphicsSettings = {};
// M10b: the Display view's per-render state (loaded via display:get at
// render; the apply envelope carries the fresh read-back).
let displayState: DisplayState | null = null;
let displayDeviceId: number | null = null;
let selectedDisplayId: number | null = null;
let selectedDisplayKey: string | null = null;
let displayDraft: DisplaySettings = {};
let displayApplied: DisplaySettings = {};
let displayScalingViewDraft = 'display-scaling';
let displayScalingMethodDraft = 'maintain-display-scaling';
let displayScalingDraftRevision = 0;
let applying = false;
let generalApplyBusy = false;
let screenSharpeningDirty = false;
let screenSharpeningBusy = false;
let screenSharpeningCanApply = false;
let applyScreenSharpening: (() => Promise<void>) | null = null;
let globalSharpeningCard: HTMLElement | null = null;
let displayApplyPending = false;
let queuedDisplayApply: { ctx: PageContext; only: string } | null = null;
let applyBtn: HTMLButtonElement | null = null;
let displayApplyBtn: HTMLButtonElement | null = null;
let displayResetBtn: HTMLButtonElement | null = null;
const chipNodes = new Map<string, HTMLElement>();
// M9: the per-card Apply button (the chip state machine) - visible ONLY
// while that card is dirty; clicking it applies THAT card only.
const chipApplyNodes = new Map<string, HTMLButtonElement>();
const valueNodes = new Map<string, HTMLElement>();
const sliderNodes = new Map<string, HTMLInputElement>();
// M17c: the FPS-limiter slider-ROW (slider + value text) - the whole row
// hides when the limiter is OFF (the "30 FPS" text bug: the value text
// used to stay visible while only the slider hid).
const sliderRowNodes = new Map<string, HTMLElement>();
const toggleNodes = new Map<string, DropdownElement>();
const selectNodes = new Map<string, DropdownElement>();
const GRAPHICS_REFRESH_KEYS = ['enduranceGaming', 'enduranceGamingMode', 'sharedMemoryOverride', 'frameGenOverride', 'flipMode', 'frameLimit', 'lowLatency', 'prebuiltShaderDownload'];
const arcSyncDriverDefaults = new Map<string, { minHz: number; maxHz: number }>();
let arcSyncRangeInvalid = false;
let viewContainer: HTMLElement | null = null;
let displayPickerHost: HTMLElement | null = null;
let currentCtx: PageContext | null = null;
let renderGeneration = 0;
let graphicsViewControl: SegmentedControl<'settings' | 'display'> | null = null;

// M24 (Part B): subscribe ONCE to the graphics-state push (the ADVANCED
// overlay panel's graphics apply + any future external graphics write). On a
// matching deviceId: update the module state + re-sync draft per the B5
// rule (applied controls keep the user's position; never-applied controls
// take the pushed value unconditionally), then re-render the card list from
// the module state (no re-fetch).
api.onGraphicsStateUpdated((payload) => {
  if (!currentCtx) return;
  const s = currentCtx.store.get();
  if (s.deviceId === null || payload.deviceId !== s.deviceId) return;
  graphicsState = payload.graphicsState;
  // B3 (B-D5): an unavailable state carries no driver values, so the draft
  // must not be rebuilt from it - nothing may compute dirty/Apply against a
  // state that has none. renderCards is the single choke point below.
  if (!graphicsUnavailable(payload.graphicsState)) {
    const pushedDraft = normalizeGraphicsSettings(payload.graphicsState);
    for (const key of GRAPHICS_REFRESH_KEYS) {
      if (key in applied) continue;
      if (key in pushedDraft) (draft as Record<string, unknown>)[key] = (pushedDraft as Record<string, unknown>)[key];
    }
  }
  // Only the Graphics (settings) sub-view owns the card list this push
  // refreshes. A push arriving while the Display sub-view is active must not
  // fall through to renderCards: that would clear the Display content while
  // the toggle still reads "Display". The Display view does not consume the
  // graphics-state push; its own apply/read-back paths re-render it.
  if (viewContainer && shouldRenderSettingsCardsFromPush(graphicsView, viewContainer.isConnected)) {
    renderCards(viewContainer, currentCtx);
  }
});

// M10b: the Graphics page's sub-view - 'settings' = the M8 3D-feature
// cards, 'display' = the Display view. Module-level (persists across
// re-renders - a navigation re-entry must not drop the active view, the
// Monitoring-view pattern).
let graphicsView: 'settings' | 'display' = 'settings';

function resetPageState() {
  graphicsState = null;
  draft = {};
  applied = {};
  displayState = null;
  displayDeviceId = null;
  selectedDisplayId = null;
  selectedDisplayKey = null;
  displayDraft = {};
  displayApplied = {};
  displayScalingViewDraft = 'display-scaling';
  displayScalingMethodDraft = 'maintain-display-scaling';
  displayScalingDraftRevision = 0;
  applying = false;
  generalApplyBusy = false;
  screenSharpeningDirty = false;
  screenSharpeningBusy = false;
  screenSharpeningCanApply = false;
  applyScreenSharpening = null;
  globalSharpeningCard = null;
  displayApplyPending = false;
  // A queued apply belongs to the previous visit/render generation; firing it
  // against a later render would apply a stale intent.
  queuedDisplayApply = null;
  applyBtn = null;
  displayApplyBtn = null;
  displayResetBtn = null;
  chipNodes.clear();
  chipApplyNodes.clear();
  valueNodes.clear();
  sliderNodes.clear();
  sliderRowNodes.clear();
  toggleNodes.clear();
  selectNodes.clear();
  viewContainer = null;
  displayPickerHost = null;
  currentCtx = null;
  graphicsViewControl = null;
}

function releaseGlobalSharpeningCard(card: HTMLElement): void {
  if (globalSharpeningCard !== card) return;
  globalSharpeningCard = null;
  screenSharpeningDirty = false;
  screenSharpeningBusy = false;
  screenSharpeningCanApply = false;
  applyScreenSharpening = null;
}

function createScreenOnlySharpening(): { apply: HTMLButtonElement; card: HTMLElement } {
  const apply = el('button', { class: 'btn btn-primary floating-apply', text: APPLY_BTN_TEXT, hidden: true,
    onClick: () => { if (screenSharpeningDirty && !screenSharpeningBusy && screenSharpeningCanApply) void applyScreenSharpening?.(); } });
  let card!: HTMLElement;
  card = renderScreenPostprocessCard((state) => {
    screenSharpeningDirty = state.dirty;
    screenSharpeningBusy = state.busy;
    screenSharpeningCanApply = state.canApply;
    applyScreenSharpening = state.apply;
    apply.hidden = !state.dirty && !state.busy;
    apply.disabled = state.busy || (state.dirty && !state.canApply);
    apply.textContent = state.busy ? APPLY_BTN_BUSY_TEXT : APPLY_BTN_TEXT;
  }, () => releaseGlobalSharpeningCard(card));
  globalSharpeningCard = card;
  return { apply, card };
}

/** M10b: the currently selected display of the loaded state (null when
 *  nothing loaded or the display list is empty - the honest degrade). */
function selectedDisplay(): DisplayState['displays'][number] | null {
  if (!displayState) return null;
  return selectedDisplayOf(displayState.displays, selectedDisplayKey, selectedDisplayId);
}

function scalingViewOf(display: DisplayState['displays'][number] | null): string {
  return displayScalingViewOf(display);
}

function scalingMethodViewOf(display: DisplayState['displays'][number] | null): string {
  return displayScalingMethodViewOf(display);
}

function customScalingOf(display: DisplayState['displays'][number]): NonNullable<DisplaySettings['scalingCustom']> {
  const preference = customScalingPreferenceOf(display);
  return {
    x: preference.x,
    y: preference.y,
    // A new Custom transition is an IGS-style physical modeset. Never carry
    // an old/disabled read-back flag into the next user-initiated apply.
    hardwareModeSet: true,
  };
}

function markDisplayScalingDraftChanged(): void {
  displayScalingDraftRevision += 1;
}

/** Keep the visible scaling selectors and their raw draft payload aligned
 * with the fresh native read-back after a modeset. A driver may normalize an
 * attempted transition or retain a preferred method while the active mode is
 * Display Scaling; the next paint must show what the driver actually reports.
 */
function syncDisplayScalingDraftFromReadback(display: DisplayState['displays'][number]): void {
  const view = scalingViewOf(display);
  const method = scalingMethodViewOf(display);
  displayScalingViewDraft = view;
  displayScalingMethodDraft = method;
  if (view === 'gpu-scaling') {
    displayDraft.scalingMode = method as DisplaySettings['scalingMode'];
    displayDraft.displayScalingMethod = method as DisplaySettings['displayScalingMethod'];
    delete displayDraft.scalingCustom;
    delete displayDraft.scalingMethod;
    return;
  }
  if (view === 'retro-scaling') {
    displayDraft.scalingMode = 'identity';
    delete displayDraft.displayScalingMethod;
    delete displayDraft.scalingCustom;
    displayDraft.scalingMethod = {
      enabled: true,
      method: method as NonNullable<DisplaySettings['scalingMethod']>['method'],
    };
    return;
  }
  displayDraft.scalingMode = method === 'custom' ? 'custom' : 'identity';
  displayDraft.displayScalingMethod = method as DisplaySettings['displayScalingMethod'];
  if (method === 'custom') displayDraft.scalingCustom = customScalingOf(display);
  else delete displayDraft.scalingCustom;
  delete displayDraft.scalingMethod;
}

function preserveDeferredGpuScalingSelection(
  display: DisplayState['displays'][number],
  requestedMethod: string | null,
): boolean {
  // A native PreferredScalingType can remain stale after the user chooses
  // Display Scaling. Never let that field re-promote the UI to GPU when the
  // same read-back contains the authoritative IGS Display preference.
  const gpuPreferenceVerified = display.scalingPreference !== 'display-scaling'
    && (display.scalingPreference === 'gpu-scaling'
      || ['centered', 'stretched', 'aspect-ratio-centered-max'].includes(display.preferredScalingMode ?? ''));
  if (display.scalingMode !== 'identity'
    || !gpuPreferenceVerified
    || requestedMethod === null
    || !['centered', 'stretched', 'aspect-ratio-centered-max'].includes(requestedMethod)) {
    return false;
  }
  displayScalingViewDraft = 'gpu-scaling';
  displayScalingMethodDraft = requestedMethod;
  displayDraft.scalingMode = requestedMethod as DisplaySettings['scalingMode'];
  displayDraft.displayScalingMethod = requestedMethod as DisplaySettings['displayScalingMethod'];
  delete displayDraft.scalingCustom;
  delete displayDraft.scalingMethod;
  // The preference was successfully persisted, so the chip baseline follows
  // the IGS-style selection even though the native read-back remains Identity
  // at the current desktop resolution.
  (displayApplied as Record<string, unknown>).scalingMode = 'gpu-scaling';
  (displayApplied as Record<string, unknown>).displayScalingMethod = requestedMethod;
  return true;
}

function sameCustomScaling(a: DisplaySettings['scalingCustom'] | null | undefined, b: DisplaySettings['scalingCustom'] | null | undefined): boolean {
  return !!a && !!b && a.x === b.x && a.y === b.y && a.hardwareModeSet === b.hardwareModeSet;
}

/** Keep the chip baseline in the same user-facing vocabulary as the two
 * scaling selectors. `normalizeDisplaySettings` intentionally retains raw
 * IGCL scalingMode values for payload construction, so the UI baseline must
 * be overlaid separately. */
function setDisplayAppliedScalingBaseline(): void {
  displayApplied = { ...displayDraft };
  (displayApplied as Record<string, unknown>).scalingMode = displayScalingViewDraft;
  (displayApplied as Record<string, unknown>).displayScalingMethod = displayScalingMethodDraft;
}

/** M9: the shared chip state machine (pure/chip.ts) drives the per-card
 *  status + the per-card Apply button: 'none' (pristine or unsupported -
 *  the hidden attribute, invisible via the CSS [hidden] fix), 'applied'
 *  (the green chip), 'dirty' (the Apply button - the old "Unapplied" warn
 *  chip is GONE). The card gate (isGraphicsControlSupported) is the
 *  machine's supported flag - an unsupported control never renders a
 *  control, so its state would be 'none' anyway. */
function refreshChip(key: string) {
  const chip = chipNodes.get(key);
  if (!chip) return;
  const state = chipState(
    key,
    draft as Record<string, unknown>,
    applied as Record<string, unknown>,
    graphicsState?.values[key as keyof GraphicsState['values']],
    isGraphicsControlSupported(graphicsState, key),
  );
  chip.hidden = state !== 'applied';
  if (state === 'applied') {
    chip.textContent = 'Applied';
    chip.className = 'chip oc-chip-status chip-ok';
  } else {
    // M9 review finding 3: leaving 'applied' must reset the className -
    // the hidden ('none') + button ('dirty') states never carry a stale
    // chip-ok (green) class.
    chip.textContent = '';
    chip.className = 'chip oc-chip-status';
  }
  const btn = chipApplyNodes.get(key);
  if (btn) btn.hidden = state !== 'dirty';
}

/** The merged Endurance card owns two driver controls but presents one
 * status/apply surface. A change to either toggle or preset makes the one
 * card's Apply chip appear. */
function refreshEnduranceChip(): void {
  const chip = chipNodes.get('enduranceGaming');
  const btn = chipApplyNodes.get('enduranceGaming');
  if (!chip || !btn || !graphicsState) return;
  const toggleState = chipState(
    'enduranceGaming',
    draft as Record<string, unknown>,
    applied as Record<string, unknown>,
    graphicsState.values.enduranceGaming,
    supportedOf(graphicsState, 'enduranceGaming'),
  );
  const presetSupported = supportedOf(graphicsState, 'enduranceGamingMode');
  const presetState = presetSupported
    ? chipState(
      'enduranceGamingMode',
      draft as Record<string, unknown>,
      applied as Record<string, unknown>,
      graphicsState.values.enduranceGamingMode,
      true,
    )
    : 'none';
  const dirty = toggleState === 'dirty' || presetState === 'dirty';
  const appliedState = !dirty && (toggleState === 'applied' || presetState === 'applied');
  chip.hidden = !appliedState;
  chip.textContent = appliedState ? 'Applied' : '';
  chip.className = appliedState ? 'chip oc-chip-status chip-ok' : 'chip oc-chip-status';
  btn.hidden = !dirty;
}

/** Display-view chip state uses the driver value and its capability gate;
 *  controls without a complete writable contract remain read-only. */
function refreshDisplayChip(key: string) {
  const chip = chipNodes.get(key);
  if (!chip) return;
  const display = selectedDisplay();
  const viewKey = key === 'scalingMode' ? displayScalingViewDraft
    : key === 'displayScalingMethod' ? displayScalingMethodDraft
      : (displayDraft as Record<string, unknown>)[key];
  const appliedKey = key === 'scalingMode' ? (displayApplied as Record<string, unknown>)[key]
    : key === 'displayScalingMethod' ? (displayApplied as Record<string, unknown>)[key]
      : (displayApplied as Record<string, unknown>)[key];
  const driverValue = key === 'scalingMode' ? scalingViewOf(display)
    : key === 'displayScalingMethod' ? scalingMethodViewOf(display)
      : DISPLAY_COLOR_KEYS.includes(key) ? displaySettingValue(display, key) : displayDriverValue(display, key);
  const customDirty = key === 'displayScalingMethod' && displayScalingMethodDraft === 'custom'
    && !sameCustomScaling(displayDraft.scalingCustom, customScalingOf(display!));
  const state = key === 'arcSyncRange' && arcSyncRangeInvalid ? null : customDirty ? 'dirty' : chipState(key, { [key]: viewKey }, { [key]: appliedKey }, driverValue, key === 'scalingMode' || key === 'displayScalingMethod'
    ? isDisplayControlSupported(display, 'scalingMode')
    : isDisplayControlSupported(display, key));
  const managedUnsentDefault = DISPLAY_COLOR_KEYS.includes(key)
    && display?.[key as DisplayColorKey]?.source === 'igcl-managed-color'
    && display[key as DisplayColorKey]?.lastSent !== true;
  chip.hidden = state !== 'applied' || managedUnsentDefault;
  if (state === 'applied') {
    chip.textContent = DISPLAY_COLOR_KEYS.includes(key)
      && display?.[key as DisplayColorKey]?.source === 'igcl-managed-color' ? 'Last sent' : 'Applied';
    chip.className = 'chip oc-chip-status chip-ok';
  } else {
    chip.textContent = '';
    chip.className = 'chip oc-chip-status';
  }
  const btn = chipApplyNodes.get(key);
  if (btn) {
    btn.hidden = state !== 'dirty';
    if (DISPLAY_COLOR_KEYS.includes(key) && !btn.hidden) {
      btn.textContent = managedUnsentDefault ? 'Apply Arc Power settings' : 'Apply';
    }
  }
  updateDisplayFloating();
}

function updateFloating() {
  const busy = applying || generalApplyBusy || screenSharpeningBusy;
  // C1: the gate resolves the view toggles BEFORE (and independently of) the
  // Apply button, so an apply whose read-back becomes unavailable cannot leave
  // them disabled (renderUnavailableCards nulls applyBtn; this still runs).
  const gate = graphicsFloatingGate({
    applying, generalApplyBusy, screenSharpeningBusy,
    driverDirty: computeGraphicsDirty(draft, graphicsState, applied),
    screenSharpeningDirty, screenSharpeningCanApply,
    hasApplyButton: applyBtn !== null,
  });
  graphicsViewControl?.setDisabled(gate.viewTogglesDisabled);
  if (!applyBtn || !gate.apply) return;
  applyBtn.disabled = gate.apply.disabled;
  applyBtn.textContent = busy ? APPLY_BTN_BUSY_TEXT : APPLY_BTN_TEXT;
  applyBtn.hidden = gate.apply.hidden;
}

function refreshAll() {
  refreshEnduranceChip();
  for (const key of GRAPHICS_REFRESH_KEYS.filter((key) => key !== 'enduranceGaming' && key !== 'enduranceGamingMode')) refreshChip(key);
  updateFloating();
}

// Every editable Display row participates in the global Apply and reset flow.
// The capability checks keep incomplete driver read-backs out of the payload.
const DISPLAY_APPLY_KEYS = ['scalingMode', 'displayScalingMethod', 'globalVrrMode', 'variableRefreshRate', 'arcSyncRange', 'quantizationRange', 'wireFormat', 'hue', 'saturation', 'brightness', 'contrast'];
const DISPLAY_COLOR_KEYS = ['hue', 'saturation', 'brightness', 'contrast'];

function displayHasDirtyDraft(display: DisplayState['displays'][number] | null): boolean {
  if (!display) return false;
  return DISPLAY_APPLY_KEYS.some((key) => {
    if (key === 'scalingMode' || key === 'displayScalingMethod' || key === 'arcSyncRange') {
      return displayPayloadForControl(key, display) !== null;
    }
    return isDisplayControlDirtyVsAppliedPure(key, displayDraft, display, displayApplied);
  });
}

function displayHasUnsentManagedColor(display: DisplayState['displays'][number] | null): boolean {
  if (!display) return false;
  return DISPLAY_COLOR_KEYS.some((key) => {
    const capability = display[key as DisplayColorKey];
    return capability?.source === 'igcl-managed-color' && capability.lastSent !== true
      && displayPayloadForControl(key, display)?.[key as keyof DisplaySettings] !== undefined;
  });
}

function updateDisplayFloating(): void {
  if (!displayApplyBtn) return;
  displayApplyBtn.hidden = applying ? false : !displayHasDirtyDraft(selectedDisplay());
  displayApplyBtn.disabled = applying;
  displayApplyBtn.textContent = applying ? APPLY_BTN_BUSY_TEXT
    : displayHasUnsentManagedColor(selectedDisplay()) ? 'Apply Arc Power settings' : APPLY_BTN_TEXT;
}

function resetDisplayDraft(display: DisplayState['displays'][number]): void {
  markDisplayScalingDraftChanged();
  displayDraft = normalizeDisplaySettings(display);
  if (isDisplayControlSupported(display, 'scalingMode') && scalingModeViewOptionsForDisplay(display).includes('display-scaling')) {
    displayScalingViewDraft = 'display-scaling';
    displayDraft.scalingMode = rawScalingForView(display, displayScalingViewDraft);
    delete displayDraft.scalingCustom;
  }
  if (isDisplayControlSupported(display, 'displayScalingMethod')
    && scalingMethodOptionsForView(display, 'display-scaling').includes('maintain-display-scaling')) {
    displayScalingMethodDraft = 'maintain-display-scaling';
    displayDraft.displayScalingMethod = 'maintain-display-scaling';
  }
  if (isDisplayControlSupported(display, 'scalingMethod')) {
    displayDraft.scalingMethod = { enabled: false, method: display.scalingMethod?.value?.method ?? 'integer' };
  }
  for (const key of ['hue', 'saturation', 'brightness', 'contrast'] as DisplayColorKey[]) {
    const range = display.supportedOptions.colorRanges?.[key];
    if (range?.default !== undefined) (displayDraft as Record<string, unknown>)[key] = range.default;
  }
  if (display.supportedOptions.globalVrrModes.length > 0) {
    const defaultValue = resetOption('globalVrrMode', display.supportedOptions.globalVrrModes, DISPLAY_RESET_DEFAULTS);
    if (defaultValue !== null) displayDraft.globalVrrMode = defaultValue as DisplaySettings['globalVrrMode'];
  }
  if (isDisplayControlSupported(display, 'variableRefreshRate')) {
    displayDraft.variableRefreshRate = display.variableRefreshRate?.value ?? true;
  }
  if (display.supportedOptions.quantizationRanges.length > 0) {
    const defaultValue = resetOption('quantizationRange', display.supportedOptions.quantizationRanges, DISPLAY_RESET_DEFAULTS);
    if (defaultValue !== null) displayDraft.quantizationRange = defaultValue as DisplaySettings['quantizationRange'];
  }
  const defaultWireFormat = displayWireFormatDefault(display);
  if (defaultWireFormat) displayDraft.wireFormat = defaultWireFormat;
  displayApplied = {};
}

export const graphicsPage: Page = {
  id: 'graphics',

  async render(container: HTMLElement, ctx: PageContext) {
    const s = ctx.store.get();
    clear(container);
    resetPageState();
    const generation = ++renderGeneration;
    currentCtx = ctx;
    // The deviceId-null guard runs FIRST (plan-review S3): on the no-Intel
    // path deviceId is null and graphics:get/display:get must NEVER be
    // called with it (assertValidDeviceId throws) - the honest answer is
    // the Tuning-style 'No GPU available.' guard.
    if (s.deviceId === null) {
      const sharpening = createScreenOnlySharpening();
      container.append(el('p', { class: 'page-subtitle', text: 'No GPU available for driver graphics settings.' }), sharpening.apply, sharpening.card);
      return;
    }

    // M10b: the "Graphics | Display" view pill (the M9 Monitoring-view
    // pattern) + the view container; the ACTIVE view renders below.
    viewContainer = el('div', { class: 'graphics-view' });
    displayPickerHost = el('div', { class: 'display-picker-host' });
    const deviceSelect = buildDeviceSelect(ctx.store, (id) => void ctx.selectDevice?.(id));
    const graphicsSubtitle = graphicsView === 'display'
      ? 'Display settings and capabilities reported by the graphics driver.'
      : 'Driver-level graphics settings (the same state the Intel Graphics Software app manages). Changes apply on demand - nothing is applied until you press Apply.';
    const title = el('header', { class: 'page-title-row arc-page-hero graphics-page-hero' }, [
      el('div', { class: 'arc-page-hero-copy' }, [
        el('span', { class: 'arc-section-kicker', text: graphicsView === 'display' ? 'DISPLAY CONTROL' : 'GRAPHICS CONTROL' }),
        el('h1', { class: 'page-title', text: graphicsView === 'display' ? 'Display' : 'Graphics' }),
        el('p', { class: 'page-subtitle', title: graphicsSubtitle, text: graphicsSubtitle }),
      ]),
      el('div', { class: 'arc-page-hero-side arc-gpu-focus' }, [
        el('span', { class: 'arc-hero-label arc-gpu-focus-label', text: 'ACTIVE GPU' }),
        ...(deviceSelect ? [deviceSelect] : [el('span', { class: 'arc-hero-value', text: activeDeviceLabel(s.devices) })]),
      ]),
    ]);
    const viewControl = createSegmentedControl<'settings' | 'display'>({
      value: graphicsView,
      ariaLabel: 'Graphics view',
      rootClass: 'oc-mode-toggle graphics-view-toggle',
      buttonClass: 'oc-mode-btn graphics-view-btn',
      datasetName: 'view',
      noLabelSpan: true,
      noButtonAriaLabel: true,
      noButtonTitle: true,
      options: [
        { value: 'settings', label: 'Graphics' },
        { value: 'display', label: 'Display' },
      ],
      // setGraphicsView refuses while an apply is busy (the same guard the
      // hand-rolled buttons carried); the helper has already flipped its
      // active state, so revert it to the module view on refusal.
      onChange: (view) => {
        setGraphicsView(view);
        if (graphicsView !== view) graphicsViewControl?.setValue(graphicsView);
      },
    });
    graphicsViewControl = viewControl;
    const viewToggle = el('div', { class: 'graphics-view-toggle-row' }, [
      el('div', { class: 'oc-mode-col' }, [
        el('span', { class: 'oc-mode-label', text: 'VIEW' }),
        viewControl.element,
      ]),
    ]);
    container.append(
      title,
      el('div', { class: 'graphics-view-toolbar arc-page-toolbar' }, [viewToggle, displayPickerHost]),
      viewContainer,
    );
    viewContainer.append(el('p', { class: 'page-subtitle', text: 'Loading graphics capabilities…' }));

    // M10b: the view switch re-renders ONLY the sub-view container - every
    // (re)build re-registers the node maps (chip/select/slider/...) so the
    // apply handlers + the chip refreshes always write into the LIVE view
    // and never into the detached nodes a clear(viewContainer) orphans (the
    // M9 S2 re-registration contract).
    const renderGraphicsView = (): void => {
      if (!viewContainer) return;
      // Each sub-view load gets a new generation. A slow Display read must
      // not commit after the user has switched back to Graphics.
      const subViewGeneration = ++renderGeneration;
      if (displayPickerHost) clear(displayPickerHost);
      if (graphicsView === 'display') {
        void renderDisplayView(viewContainer, ctx, subViewGeneration);
        return;
      }
      void renderSettingsView(viewContainer, ctx, subViewGeneration);
    };
    const setGraphicsView = (v: 'settings' | 'display'): void => {
      if (graphicsView === v || displayApplyPending || applying || generalApplyBusy || screenSharpeningBusy) return;
      graphicsView = v;
      // Both sub-views reuse the page shell. Reset the page viewport on a
      // switch so a previously scrolled control list cannot clip the shared
      // Graphics / Display heading at the top.
      container.scrollTop = 0;
      renderGraphicsView();
      const heading = title.querySelector<HTMLElement>('.page-title');
      if (heading) heading.textContent = graphicsView === 'display' ? 'Display' : 'Graphics';
      const kicker = title.querySelector<HTMLElement>('.arc-section-kicker');
      if (kicker) kicker.textContent = graphicsView === 'display' ? 'DISPLAY CONTROL' : 'GRAPHICS CONTROL';
      const subtitle = container.querySelector<HTMLElement>('.page-subtitle');
      const subtitleText = graphicsView === 'display'
        ? 'Display settings and capabilities reported by the graphics driver.'
        : 'Driver-level graphics settings (the same state the Intel Graphics Software app manages). Changes apply on demand - nothing is applied until you press Apply.';
      if (subtitle) {
        subtitle.textContent = subtitleText;
        subtitle.title = subtitleText;
      }
      graphicsViewControl?.setValue(graphicsView);
    };
    renderGraphicsView();
  },

  onUpdate(container: HTMLElement, ctx: PageContext) {
    // The graphics + display states are page-owned (loaded via the
    // graphicsGet/displayGet IPC at render; the apply envelopes carry the
    // fresh read-backs). A device switch / featureset swap re-renders the
    // whole page via the router. Nothing to refresh from the store's OC
    // slots - the guard below keeps a stale render from crashing on a
    // mid-switch null deviceId.
    const s = ctx.store.get();
    if (s.deviceId === null && (graphicsState !== null || displayState !== null)) {
      graphicsPage.render(container, ctx);
    }
  },
};

// ---------------------------------------------------------------------------
// The Graphics (settings) view - the M8 cards
// ---------------------------------------------------------------------------

/** M8: the settings view load + cards (the old render() body, extracted so
 *  the view switch can rebuild it). The state is page-owned: every rebuild
 *  re-fetches via graphicsGet (fresh) and re-registers the node maps. */
async function renderSettingsView(view: HTMLElement, ctx: PageContext, generation: number): Promise<void> {
  const s = ctx.store.get();
  const deviceId = s.deviceId;
  if (deviceId === null) return; // the render guard already handled this
  const selected = s.devices.find((device) => device.id === deviceId);
  const deviceKey = selected?.deviceKey ?? s.caps?.deviceKey ?? null;
  const isCurrentRender = (): boolean => {
    const live = ctx.store.get();
    const liveSelected = live.devices.find((device) => device.id === live.deviceId);
    return renderGeneration === generation
      && currentCtx === ctx
      && view.isConnected
      && live.deviceId === deviceId
      && (liveSelected?.deviceKey ?? live.caps?.deviceKey ?? null) === deviceKey;
  };
  clear(view);
  view.append(el('p', { class: 'page-subtitle', text: 'Loading graphics capabilities…' }));
  let state: GraphicsState;
  try {
    state = await api.graphicsGet(deviceId, deviceKey ?? undefined);
  } catch (err) {
    if (!isCurrentRender()) return;
    clear(view);
    const sharpening = createScreenOnlySharpening();
    view.append(
      el('p', { class: 'text-error', text: `Graphics settings unavailable: ${err instanceof Error ? err.message : String(err)}` }),
      sharpening.apply,
      sharpening.card,
    );
    return;
  }
  if (!isCurrentRender()) return;
  graphicsState = state;
  // B3 (B-D5): skip the draft for an unavailable state - it has no values, so
  // a normalized draft would only manufacture dirty/Apply against nothing.
  // renderCards renders the single banner instead of the four cards.
  if (!graphicsUnavailable(state)) {
    draft = normalizeGraphicsSettings(state);
    // Legacy driver sharpening remains readable in persisted settings, but it
    // is not part of the renderer's editable graphics draft or apply payload.
    delete draft.sharpening;
  }
  renderCards(view, ctx);
}

function supportedOf(state: GraphicsState, key: string): boolean {
  switch (key) {
    case 'enduranceGaming': return state.supported.enduranceGaming === true;
    case 'enduranceGamingMode': return state.supported.enduranceGaming === true
      && (state.supportedOptions.enduranceGamingModes?.length ?? 0) > 0;
    case 'sharedMemoryOverride': {
      const range = state.sharedMemoryRange;
      return state.supported.sharedMemoryOverride === true
        && !!range
        && Number.isInteger(range.min) && Number.isInteger(range.max)
        && range.min >= 13 && range.max >= range.min && range.max <= 100;
    }
    case 'frameGenOverride': return state.supported.frameGen;
    case 'flipMode': return state.supported.flipModes;
    case 'frameLimit': return state.supported.frameLimit;
    case 'lowLatency': return state.supported.lowLatency;
    case 'prebuiltShaderDownload': return state.supported.prebuiltShaderDownload === true;
    case 'sharpening': return state.supported.sharpening === true && state.sharpeningRange?.min === 0 && state.sharpeningRange?.max === 100 && state.sharpeningRange?.step === 1;
    default: return false;
  }
}

// M9 (the On + Boost fix): the Low Latency dropdown returns the FULL option
// list (off/on/on-boost) on every driver - what gated the option before was
// the DRIVER caps hiding the boost bit on this driver (the M8 caps 0x3
// report off/on only). The CARD gate stays (supportedOf + the empty-options
// guard + isGraphicsControlSupported): an unsupported driver still shows
// the honest no-control card, never a dead control. The backend's set path
// still refuses on-boost on a driver that does not expose the bit (the
// honest refusal through the apply-result machinery - never raw hex).
function optionsOf(state: GraphicsState, key: string): string[] {
  switch (key) {
    case 'enduranceGaming': return state.supportedOptions.enduranceGaming ?? [];
    case 'enduranceGamingMode': return state.supportedOptions.enduranceGamingModes ?? [];
    case 'frameGenOverride': return state.supportedOptions.frameGen;
    case 'flipMode': return state.supportedOptions.flipModes;
    case 'lowLatency': return LOW_LATENCY_OPTIONS;
    default: return [];
  }
}

function sharedMemoryRange(state: GraphicsState): { min: number; max: number; step: number; default: number } {
  const range = state.sharedMemoryRange;
  if (range && Number.isFinite(range.min) && Number.isFinite(range.max)
    && range.max >= range.min && Number.isFinite(range.step) && range.step > 0) {
    return range;
  }
  return { min: 13, max: 100, step: 1, default: 57 };
}

/** B3: the one presentation for an adapter the Intel driver cannot own.
 *  Replaces the four driver cards (four "not supported" notes for one reason
 *  the user cannot act on) with a single neutral banner naming the adapter and
 *  the reason. NO Apply/Reset/dropdown is constructed here: the state carries
 *  no values, so nothing may compute dirty against it. The screen-sharpening
 *  card is independent of IGCL and stays, so the page is not empty. */
function renderUnavailableCards(view: HTMLElement, ctx: PageContext): void {
  const reusableSharpeningCard = globalSharpeningCard?.isConnected ? globalSharpeningCard : null;
  clear(view);
  // Nothing from the driver cards survives this render: no floating Apply, no
  // chip/select nodes whose refresh could touch a detached element.
  applyBtn = null;
  chipNodes.clear();
  chipApplyNodes.clear();
  valueNodes.clear();
  sliderNodes.clear();
  sliderRowNodes.clear();
  toggleNodes.clear();
  selectNodes.clear();
  const store = ctx.store.get();
  const selectedDevice = store.devices.find((device) => device.id === store.deviceId);
  const copy = graphicsUnavailableBanner(graphicsState, selectedDevice?.name ?? '');
  let sharpeningCard!: HTMLElement;
  sharpeningCard = reusableSharpeningCard ?? renderScreenPostprocessCard((state) => {
    screenSharpeningDirty = state.dirty;
    screenSharpeningBusy = state.busy;
    screenSharpeningCanApply = state.canApply;
    applyScreenSharpening = state.apply;
    updateFloating();
  }, () => releaseGlobalSharpeningCard(sharpeningCard));
  globalSharpeningCard = sharpeningCard;
  view.append(
    el('div', { class: 'card-stack graphics-stack' }, [
      el('section', { class: 'card graphics-unavailable' }, [
        el('h2', { class: 'card-title', text: copy?.title ?? "Graphics settings aren't available for this adapter" }),
        // Unreachable on this path (renderUnavailableCards only runs when the
        // unavailable member is present), but the fallback must never blame the
        // user's machine: availability is a property of this adapter/build.
        el('p', { class: 'card-note', text: copy?.reason ?? "Graphics settings aren't available for this adapter." }),
        el('p', { class: 'card-note graphics-unavailable-adapter', text: copy?.adapter ?? 'Adapter: Unknown adapter' }),
      ]),
      sharpeningCard,
    ]),
  );
  updateFloating();
}

function renderCards(view: HTMLElement, ctx: PageContext): void {
  // B3 (B-D5): the single choke point. renderSettingsView AND the apply
  // read-back both land here, so an unavailable state can never fall through
  // to the four driver cards (nor to a draft-driven dirty/Apply computation).
  if (graphicsUnavailable(graphicsState)) {
    renderUnavailableCards(view, ctx);
    return;
  }
  const reusableSharpeningCard = globalSharpeningCard?.isConnected ? globalSharpeningCard : null;
  clear(view);
  const state = graphicsState;
  if (!state) return;

  // The floating Apply exists ONLY when at least one feature is supported -
  // an all-false session (the honest degrade) has nothing to apply (the
  // null driver values would otherwise count as dirty and show the button).
  const anySupported = state.supported.frameGen || state.supported.flipModes
    || state.supported.frameLimit || state.supported.lowLatency
    || supportedOf(state, 'enduranceGaming') || supportedOf(state, 'sharedMemoryOverride')
    || supportedOf(state, 'prebuiltShaderDownload');
  applyBtn = el('button', { class: 'btn btn-primary floating-apply', text: APPLY_BTN_TEXT, hidden: !anySupported && !screenSharpeningDirty });
  applyBtn?.addEventListener('click', () => {
    if (applying || generalApplyBusy || screenSharpeningBusy) return;
    const driverDirty = computeGraphicsDirty(draft, graphicsState, applied);
    const screenDirty = screenSharpeningDirty && screenSharpeningCanApply;
    if (!driverDirty && !screenDirty) return;
    const pageGeneration = renderGeneration;
    const owner = view;
    generalApplyBusy = true;
    updateFloating();
    const tasks: Promise<void>[] = [];
    if (driverDirty) tasks.push(apply(ctx));
    if (screenDirty && applyScreenSharpening) tasks.push(applyScreenSharpening());
    void Promise.all(tasks).finally(() => {
      if (pageGeneration !== renderGeneration || !owner.isConnected) return;
      generalApplyBusy = false;
      updateFloating();
    });
  });

  const resetAllBtn = el('button', {
    class: 'btn btn-ghost btn-sm',
    text: 'Reset to default',
    onClick: () => {
      for (const key of ['enduranceGaming', 'enduranceGamingMode', 'frameGenOverride', 'flipMode', 'lowLatency']) {
        const options = optionsOf(state, key);
        const defaultValue = resetOption(key, options, GRAPHICS_RESET_DEFAULTS);
        if (defaultValue !== null) {
          (draft as Record<string, unknown>)[key] = defaultValue;
          const select = key === 'enduranceGaming' ? toggleNodes.get(key) : selectNodes.get(key);
          if (select) select.value = defaultValue;
        }
      }
      if (supportedOf(state, 'prebuiltShaderDownload')) {
        draft.prebuiltShaderDownload = false;
        const prebuilt = toggleNodes.get('prebuiltShaderDownload');
        if (prebuilt) prebuilt.value = 'off';
      }
      const range = frameLimitRange(state);
      draft.frameLimit = { enabled: false, value: range.default };
      const toggle = toggleNodes.get('frameLimit');
      if (toggle) toggle.value = 'off';
      const slider = sliderNodes.get('frameLimit');
      if (slider) slider.value = String(range.default);
      const value = valueNodes.get('frameLimit');
      if (value) value.textContent = String(range.default) + ' FPS';
      const row = sliderRowNodes.get('frameLimit');
      if (row) row.hidden = true;
      const memoryRange = sharedMemoryRange(state);
      draft.sharedMemoryOverride = { enabled: false, percentage: memoryRange.default };
      const memoryToggle = toggleNodes.get('sharedMemoryOverride');
      if (memoryToggle) memoryToggle.value = 'off';
      const memorySlider = sliderNodes.get('sharedMemoryOverride');
      if (memorySlider) memorySlider.value = String(memoryRange.default);
      const memoryValue = valueNodes.get('sharedMemoryOverride');
      if (memoryValue) memoryValue.textContent = `${memoryRange.default}% of system memory`;
      const memoryRow = sliderRowNodes.get('sharedMemoryOverride');
      if (memoryRow) memoryRow.hidden = true;
      const endurancePresetRow = view.querySelector<HTMLElement>('.graphics-endurance-preset-row');
      if (endurancePresetRow) endurancePresetRow.hidden = true;
      refreshAll();
    },
  });

  const buildEnduranceCard = (): HTMLElement => {
    const options = optionsOf(state, 'enduranceGaming');
    const current = (draft as Record<string, unknown>).enduranceGaming as string;
    const modes = optionsOf(state, 'enduranceGamingMode');
    const hasPreset = supportedOf(state, 'enduranceGamingMode') && modes.length > 0;
    const toggle = buildDropdown(current, options.map((o) => ({
      value: o,
      label: DROPDOWN_LABELS.enduranceGaming?.[o] ?? o,
    })), {
      className: 'graphics-select graphics-toggle',
      dataset: { graphicsToggle: 'enduranceGaming' },
      ariaLabel: 'Endurance Gaming',
      onChange: (value) => {
        const next = value as GraphicsSettings['enduranceGaming'];
        if (!next) return;
        draft.enduranceGaming = next;
        const presetRow = card.querySelector<HTMLElement>('.graphics-endurance-preset-row');
        if (presetRow) presetRow.hidden = next !== 'on';
        refreshEnduranceChip();
        updateFloating();
      },
    });
    toggleNodes.set('enduranceGaming', toggle);

    const preset = hasPreset ? buildDropdown(String(draft.enduranceGamingMode ?? modes[0] ?? ''), modes.map((o) => ({
      value: o,
      label: DROPDOWN_LABELS.enduranceGamingMode?.[o] ?? o,
    })), {
      className: 'graphics-select graphics-endurance-preset',
      dataset: { graphicsSelect: 'enduranceGamingMode' },
      ariaLabel: 'Endurance Gaming preset',
      onChange: (value) => {
        draft.enduranceGamingMode = value as GraphicsSettings['enduranceGamingMode'];
        refreshEnduranceChip();
        updateFloating();
      },
    }) : null;
    if (preset) selectNodes.set('enduranceGamingMode', preset);
    const presetRow = el('div', {
      class: 'graphics-endurance-preset-row',
      hidden: !hasPreset || current !== 'on',
    }, [
      el('span', { class: 'graphics-endurance-preset-label', text: 'Preset' }),
      ...(preset ? [preset] : []),
    ]);
    const card = el('section', { class: 'card graphics-card', dataset: { control: 'enduranceGaming' } }, [
      el('div', { class: 'graphics-card-heading' }, [
        el('h2', { class: 'card-title', text: CARD_TITLES.enduranceGaming }),
        el('div', { class: 'graphics-control graphics-inline-control' }, [toggle]),
      ]),
      el('p', { class: 'card-note', text: CARD_NOTES.enduranceGaming }),
      presetRow,
      el('div', { class: 'graphics-card-actions' }, [
        el('span', { class: 'chip oc-chip-status', hidden: true }),
        el('button', {
          class: 'chip chip-btn oc-chip-apply',
          hidden: true,
          text: 'Apply',
          onClick: () => {
            if (applying) return;
            void apply(ctx, ['enduranceGaming', ...(hasPreset ? ['enduranceGamingMode'] : [])]);
          },
        }),
        el('button', {
          class: 'btn btn-ghost btn-sm',
          text: 'Reset to default',
          onClick: () => {
            const defaultToggle = resetOption('enduranceGaming', options, GRAPHICS_RESET_DEFAULTS);
            if (defaultToggle !== null) {
              draft.enduranceGaming = defaultToggle as GraphicsSettings['enduranceGaming'];
              toggle.value = defaultToggle;
            }
            const defaultMode = resetOption('enduranceGamingMode', modes, GRAPHICS_RESET_DEFAULTS);
            if (defaultMode !== null) {
              draft.enduranceGamingMode = defaultMode as GraphicsSettings['enduranceGamingMode'];
              if (preset) preset.value = defaultMode;
            }
            presetRow.hidden = true;
            refreshEnduranceChip();
            updateFloating();
          },
        }),
      ]),
    ]);
    chipNodes.set('enduranceGaming', card.querySelector<HTMLElement>('.oc-chip-status') as HTMLElement);
    chipApplyNodes.set('enduranceGaming', card.querySelector<HTMLButtonElement>('.oc-chip-apply') as HTMLButtonElement);
    refreshEnduranceChip();
    return card;
  };

  const buildDropdownCard = (key: string): HTMLElement => {
    const supported = supportedOf(state, key);
    const optionalMobileControl = key === 'enduranceGaming' || key === 'enduranceGamingMode';
    if (!supported && optionalMobileControl) return el('span', { hidden: true });
    if (!supported) {
      return el('section', { class: 'card graphics-card graphics-unsupported', dataset: { control: key } }, [
        el('h2', { class: 'card-title', text: CARD_TITLES[key] }),
        el('p', { class: 'card-note', text: 'Not supported on this GPU.' }),
      ]);
    }
    const options = optionsOf(state, key);
    if (options.length === 0) {
      if (optionalMobileControl) return el('span', { hidden: true });
      // Supported but the driver exposes no option bits - honest no-control
      // state (offering un-appliable values would lie).
      return el('section', { class: 'card graphics-card graphics-unsupported', dataset: { control: key } }, [
        el('h2', { class: 'card-title', text: CARD_TITLES[key] }),
        el('p', { class: 'card-note', text: 'Not supported on this GPU.' }),
      ]);
    }
    const current = (draft as Record<string, unknown>)[key] as string;
    const select = buildDropdown(current, options.map((o) => ({
      value: o,
      label: DROPDOWN_LABELS[key]?.[o] ?? o,
    })), {
      className: 'graphics-select',
      dataset: { graphicsSelect: key },
      ariaLabel: CARD_TITLES[key] ?? key,
      onChange: (value) => {
        (draft as Record<string, unknown>)[key] = value;
        refreshChip(key);
        updateFloating();
      },
    });
    selectNodes.set(key, select);
    const card = el('section', { class: 'card graphics-card', dataset: { control: key } }, [
      el('div', { class: 'graphics-card-heading' }, [
        el('h2', { class: 'card-title', text: CARD_TITLES[key] }),
        el('div', { class: 'graphics-control graphics-inline-control' }, [select]),
      ]),
      el('p', { class: 'card-note', text: CARD_NOTES[key] }),
      el('div', { class: 'graphics-card-actions' }, [
        el('span', { class: 'chip oc-chip-status', hidden: true }),
        // M9: the per-card Apply button (the chip state machine) - a
        // small-chip button visible ONLY while this card is dirty; it
        // applies THAT card only (the same graphics:apply channel with the
        // single key).
        el('button', {
          class: 'chip chip-btn oc-chip-apply',
          hidden: true,
          text: 'Apply',
          onClick: () => {
            if (applying) return;
            void apply(ctx, key);
          },
        }),
        el('button', {
          class: 'btn btn-ghost btn-sm',
          text: 'Reset to default',
          onClick: () => {
            const defaultValue = resetOption(key, options, GRAPHICS_RESET_DEFAULTS);
            if (defaultValue === null) return;
            (draft as Record<string, unknown>)[key] = defaultValue;
            const sel = selectNodes.get(key);
            if (sel) sel.value = defaultValue;
            refreshChip(key);
            updateFloating();
          },
        }),
      ]),
    ]);
    chipNodes.set(key, card.querySelector<HTMLElement>('.oc-chip-status') as HTMLElement);
    chipApplyNodes.set(key, card.querySelector<HTMLButtonElement>('.oc-chip-apply') as HTMLButtonElement);
    refreshChip(key);
    return card;
  };

  const buildFrameLimitCard = (): HTMLElement => {
    const supported = state.supported.frameLimit;
    if (!supported) {
      return el('section', { class: 'card graphics-card graphics-unsupported', dataset: { control: 'frameLimit' } }, [
        el('h2', { class: 'card-title', text: CARD_TITLES.frameLimit }),
        el('p', { class: 'card-note', text: 'Not supported on this GPU.' }),
      ]);
    }
    const range = frameLimitRange(state);
    const fl = draft.frameLimit ?? { enabled: false, value: range.default };
    // M17c (user request): the ON/OFF checkbox becomes a DROPDOWN with
    // Off / On options - Off = { enabled: false, value }, On =
    // { enabled: true, value } + the slider-row appears. The
    // draft.frameLimit { enabled, value } shape is UNCHANGED (the
    // apply/verify/state paths untouched).
    const toggle = buildDropdown(fl.enabled ? 'on' : 'off', [
      { value: 'off', label: 'FPS Limit Off' },
      { value: 'on', label: 'FPS Limit On' },
    ], {
      className: 'graphics-select graphics-toggle graphics-fps-select',
      dataset: { graphicsToggle: 'frameLimit' },
      ariaLabel: 'FPS Limit',
      onChange: (value) => {
        const on = value === 'on';
        draft.frameLimit = { enabled: on, value: on ? clampFrameLimitValue(fl.value, range) : fl.value };
        const row = sliderRowNodes.get('frameLimit');
        if (row) row.hidden = !on;
        refreshChip('frameLimit');
        updateFloating();
      },
    });
    toggleNodes.set('frameLimit', toggle);
    const slider = el('input', {
      type: 'range',
      class: 'graphics-slider',
      min: range.min,
      max: range.max,
      step: range.step,
      value: clampFrameLimitValue(fl.value, range),
      oninput: (e: Event) => {
        const raw = Number((e.target as HTMLInputElement).value);
        const v = clampFrameLimitValue(raw, range);
        draft.frameLimit = { enabled: true, value: v };
        const valueNode = valueNodes.get('frameLimit');
        if (valueNode) valueNode.textContent = `${v} FPS`;
        refreshChip('frameLimit');
        updateFloating();
      },
    });
    sliderNodes.set('frameLimit', slider);
    const valueNode = el('span', { class: 'graphics-fps-value', text: `${clampFrameLimitValue(fl.value, range)} FPS` });
    valueNodes.set('frameLimit', valueNode);
    // The whole slider-row (slider + the '30 FPS' value text) hides when
    // the limiter is OFF - the reported bug was the value text staying
    // visible while only the slider hid.
    const sliderRow = el('div', { class: 'graphics-fps-slider-row', hidden: !fl.enabled }, [slider, valueNode]);
    sliderRowNodes.set('frameLimit', sliderRow);
    const card = el('section', { class: 'card graphics-card', dataset: { control: 'frameLimit' } }, [
      el('div', { class: 'graphics-card-heading' }, [
        el('h2', { class: 'card-title', text: CARD_TITLES.frameLimit }),
        el('div', { class: 'graphics-control graphics-inline-control' }, [toggle]),
      ]),
      el('p', {
        class: 'card-note',
        text: state.frameLimitSource === 'rtss'
          ? 'Uses the RTSS frame limiter when RTSS is available; falls back to the Intel driver limiter otherwise.'
          : CARD_NOTES.frameLimit,
      }),
      el('div', { class: 'graphics-fps-row' }, [
        sliderRow,
      ]),
      el('div', { class: 'graphics-card-actions' }, [
        el('span', { class: 'chip oc-chip-status', hidden: true }),
        // M9: the per-card Apply button (the chip state machine) - same
        // single-key apply as the dropdown cards.
        el('button', {
          class: 'chip chip-btn oc-chip-apply',
          hidden: true,
          text: 'Apply',
          onClick: () => {
            if (applying) return;
            void apply(ctx, 'frameLimit');
          },
        }),
        el('button', {
          class: 'btn btn-ghost btn-sm',
          text: 'Reset to default',
          onClick: () => {
            // M17c: the reset mirrors the Off state - the select flips to
            // Off and the WHOLE slider-row hides (the value text included).
            draft.frameLimit = { enabled: false, value: range.default };
            const t = toggleNodes.get('frameLimit');
            if (t) t.value = 'off';
            const row = sliderRowNodes.get('frameLimit');
            if (row) row.hidden = true;
            const sl = sliderNodes.get('frameLimit');
            if (sl) {
              sl.value = String(range.default);
            }
            const vn = valueNodes.get('frameLimit');
            if (vn) vn.textContent = `${range.default} FPS`;
            refreshChip('frameLimit');
            updateFloating();
          },
        }),
      ]),
    ]);
    chipNodes.set('frameLimit', card.querySelector<HTMLElement>('.oc-chip-status') as HTMLElement);
    chipApplyNodes.set('frameLimit', card.querySelector<HTMLButtonElement>('.oc-chip-apply') as HTMLButtonElement);
    refreshChip('frameLimit');
    return card;
  };

  const buildSharedMemoryCard = (): HTMLElement => {
    const range = sharedMemoryRange(state);
    const current = draft.sharedMemoryOverride ?? { enabled: false, percentage: range.default };
    const clamp = (value: number): number => {
      const snapped = range.step > 0 ? Math.round(value / range.step) * range.step : value;
      return Math.min(range.max, Math.max(range.min, snapped));
    };
    const toggle = buildDropdown(current.enabled ? 'on' : 'off', [
      { value: 'off', label: 'Off' },
      { value: 'on', label: 'On' },
    ], {
      className: 'graphics-select graphics-toggle',
      dataset: { graphicsToggle: 'sharedMemoryOverride' },
      ariaLabel: 'Shared memory override',
      onChange: (value) => {
        const enabled = value === 'on';
        draft.sharedMemoryOverride = { enabled, percentage: clamp(draft.sharedMemoryOverride?.percentage ?? range.default) };
        const row = sliderRowNodes.get('sharedMemoryOverride');
        if (row) row.hidden = !enabled;
        refreshChip('sharedMemoryOverride');
        updateFloating();
      },
    });
    toggleNodes.set('sharedMemoryOverride', toggle);
    const slider = el('input', {
      type: 'range',
      class: 'graphics-slider',
      min: range.min,
      max: range.max,
      step: range.step,
      value: clamp(current.percentage),
      oninput: (e: Event) => {
        const percentage = clamp(Number((e.target as HTMLInputElement).value));
        draft.sharedMemoryOverride = { enabled: true, percentage };
        const value = valueNodes.get('sharedMemoryOverride');
        if (value) value.textContent = `${percentage}% of system memory`;
        const t = toggleNodes.get('sharedMemoryOverride');
        if (t) t.value = 'on';
        refreshChip('sharedMemoryOverride');
        updateFloating();
      },
    });
    sliderNodes.set('sharedMemoryOverride', slider);
    const value = el('span', { class: 'graphics-fps-value graphics-memory-value', text: `${clamp(current.percentage)}% of system memory` });
    valueNodes.set('sharedMemoryOverride', value);
    const sliderRow = el('div', { class: 'graphics-fps-slider-row', hidden: !current.enabled }, [slider, value]);
    sliderRowNodes.set('sharedMemoryOverride', sliderRow);
    const card = el('section', { class: 'card graphics-card', dataset: { control: 'sharedMemoryOverride' } }, [
      el('div', { class: 'graphics-card-heading' }, [
        el('h2', { class: 'card-title', text: CARD_TITLES.sharedMemoryOverride }),
        el('div', { class: 'graphics-control graphics-inline-control' }, [toggle]),
      ]),
      el('p', { class: 'card-note', text: CARD_NOTES.sharedMemoryOverride }),
      el('div', { class: 'graphics-fps-row' }, [sliderRow]),
      el('div', { class: 'graphics-card-actions' }, [
        el('span', { class: 'chip oc-chip-status', hidden: true }),
        el('button', {
          class: 'chip chip-btn oc-chip-apply',
          hidden: true,
          text: 'Apply',
          onClick: () => {
            if (applying) return;
            void apply(ctx, 'sharedMemoryOverride');
          },
        }),
        el('button', {
          class: 'btn btn-ghost btn-sm',
          text: 'Reset to default',
          onClick: () => {
            draft.sharedMemoryOverride = { enabled: false, percentage: range.default };
            toggle.value = 'off';
            slider.value = String(range.default);
            value.textContent = `${range.default}% of system memory`;
            sliderRow.hidden = true;
            refreshChip('sharedMemoryOverride');
            updateFloating();
          },
        }),
      ]),
    ]);
    chipNodes.set('sharedMemoryOverride', card.querySelector<HTMLElement>('.oc-chip-status') as HTMLElement);
    chipApplyNodes.set('sharedMemoryOverride', card.querySelector<HTMLButtonElement>('.oc-chip-apply') as HTMLButtonElement);
    refreshChip('sharedMemoryOverride');
    return card;
  };

  const buildPrebuiltShaderCard = (): HTMLElement => {
    if (!supportedOf(state, 'prebuiltShaderDownload')) return el('span', { hidden: true });
    const current = draft.prebuiltShaderDownload === true;
    const toggle = buildDropdown(current ? 'on' : 'off', [
      { value: 'off', label: 'Off' },
      { value: 'on', label: 'On' },
    ], {
      className: 'graphics-select graphics-toggle',
      dataset: { graphicsToggle: 'prebuiltShaderDownload' },
      ariaLabel: 'Prebuilt shader download',
      onChange: (value) => {
        draft.prebuiltShaderDownload = value === 'on';
        refreshChip('prebuiltShaderDownload');
        updateFloating();
      },
    });
    toggleNodes.set('prebuiltShaderDownload', toggle);
    const card = el('section', { class: 'card graphics-card', dataset: { control: 'prebuiltShaderDownload' } }, [
      el('div', { class: 'graphics-card-heading' }, [
        el('h2', { class: 'card-title', text: CARD_TITLES.prebuiltShaderDownload }),
        el('div', { class: 'graphics-control graphics-inline-control' }, [toggle]),
      ]),
      el('p', { class: 'card-note', text: CARD_NOTES.prebuiltShaderDownload }),
      el('div', { class: 'graphics-card-actions' }, [
        el('span', { class: 'chip oc-chip-status', hidden: true }),
        el('button', {
          class: 'chip chip-btn oc-chip-apply', hidden: true, text: 'Apply',
          onClick: () => { if (!applying) void apply(ctx, 'prebuiltShaderDownload'); },
        }),
        el('button', {
          class: 'btn btn-ghost btn-sm', text: 'Reset to default',
          onClick: () => {
            draft.prebuiltShaderDownload = false;
            toggle.value = 'off';
            refreshChip('prebuiltShaderDownload');
            updateFloating();
          },
        }),
      ]),
    ]);
    chipNodes.set('prebuiltShaderDownload', card.querySelector<HTMLElement>('.oc-chip-status') as HTMLElement);
    chipApplyNodes.set('prebuiltShaderDownload', card.querySelector<HTMLButtonElement>('.oc-chip-apply') as HTMLButtonElement);
    refreshChip('prebuiltShaderDownload');
    return card;
  };

  const mobileCards: HTMLElement[] = [];
  // These cards are appended only when the backend proves the selected
  // adapter is integrated or mobile Intel Arc graphics. Real desktop dGPUs
  // never receive these nodes.
  if (supportedOf(state, 'enduranceGaming')) mobileCards.push(buildEnduranceCard());
  if (supportedOf(state, 'sharedMemoryOverride')) mobileCards.push(buildSharedMemoryCard());

  const selectedDevice = ctx.store.get().devices.find((device) => device.id === ctx.store.get().deviceId);
  const prebuiltShaderCard = buildPrebuiltShaderCard();
  const battlemage = isBattlemageGpuName(selectedDevice?.name, selectedDevice);
  let sharpeningCard!: HTMLElement;
  sharpeningCard = reusableSharpeningCard ?? renderScreenPostprocessCard((state) => {
    screenSharpeningDirty = state.dirty;
    screenSharpeningBusy = state.busy;
    screenSharpeningCanApply = state.canApply;
    applyScreenSharpening = state.apply;
    updateFloating();
  }, () => releaseGlobalSharpeningCard(sharpeningCard));
  globalSharpeningCard = sharpeningCard;

  // The standard cards remain in the established order; the mobile/iGPU-only
  // controls sit together at the top of the list. Battlemage puts the
  // precompiled-shader control at the bottom so its tuning-related controls
  // stay together first.
  view.append(
    el('div', { class: 'graphics-general-actions' }, [
      ...(applyBtn ? [applyBtn as Node] : []),
      resetAllBtn,
    ]),
    el('div', { class: 'card-stack graphics-stack' }, [
      ...mobileCards,
      sharpeningCard,
      ...(!battlemage ? [prebuiltShaderCard] : []),
      buildDropdownCard('frameGenOverride'),
      buildDropdownCard('flipMode'),
      buildFrameLimitCard(),
      buildDropdownCard('lowLatency'),
      ...(battlemage ? [prebuiltShaderCard] : []),
    ]),
  );
  updateFloating();
}

// ---------------------------------------------------------------------------
// M10b: the Display view (the IGS "Display" tab mirror)
// ---------------------------------------------------------------------------

/** The Display view load + cards. The state is page-owned: every rebuild
 *  re-fetches via display:get (fresh - the per-display state loads at
 *  render) and re-registers the node maps (the S2 contract). The empty
 *  display list (RID_MOCK_DISPLAY_UNSUPPORTED / the multi-device iGPU /
 *  no-Intel) renders the honest no-controls note - never a crash. */
async function renderDisplayView(view: HTMLElement, ctx: PageContext, generation: number): Promise<void> {
  const s = ctx.store.get();
  if (s.deviceId === null) return; // the render guard already handled this
  const isCurrentRender = (): boolean => {
    return renderGeneration === generation
      && currentCtx === ctx
      && view.isConnected;
  };
  clear(view);
  view.append(el('p', { class: 'page-subtitle', text: 'Loading display information…' }));
  let state: DisplayState | null = null;
  try {
    const resolved = await resolveDisplayState(s.devices, s.deviceId, (deviceId, deviceKey) => api.displayGet(deviceId, deviceKey));
    state = resolved.state;
    displayDeviceId = resolved.deviceId;
  } catch (err) {
    if (!isCurrentRender()) return;
    clear(view);
    view.append(el('p', { class: 'text-error', text: `Display settings unavailable: ${err instanceof Error ? err.message : String(err)}` }));
    return;
  }
  if (!isCurrentRender()) return;
  if (!state) return;
  displayState = state;
  // The first display is the default (the IGS left-pane analogue); the
  // draft + the applied reference reset for the newly selected display.
  selectedDisplayId = state.displays[0]?.id ?? null;
  selectedDisplayKey = state.displays[0]?.displayKey ?? null;
  displayDraft = normalizeDisplaySettings(selectedDisplay());
  displayScalingViewDraft = scalingViewOf(selectedDisplay());
  displayScalingMethodDraft = scalingMethodViewOf(selectedDisplay());
  // Establish a clean baseline from the fresh driver read-back. Without this
  // the first render treated every exposed value as an unapplied edit when a
  // driver temporarily omitted a value (notably global VRR).
  setDisplayAppliedScalingBaseline();
  renderDisplayCards(view, ctx);
}

/** Re-run the Display sub-view load in place - the same fresh display:get
 *  path the Graphics/Display view switch uses - so an unverified adapter
 *  identity can be retried without leaving the page. */
function retryDisplayView(view: HTMLElement, ctx: PageContext): void {
  if (displayApplyPending || applying || !view.isConnected) return;
  void renderDisplayView(view, ctx, ++renderGeneration);
}

/** One dropdown control row of the Display view (the M9 chip machine + the
 *  per-card Apply button; the S2 contract registers the nodes). An
 *  optionless control (the driver exposes no values) renders the honest
 *  no-control state - offering un-appliable values would lie. */
function buildDisplayDropdownRow(
  ctx: PageContext,
  key: string,
  title: string,
  note: string,
  options: string[],
  labels: Record<string, string>,
): HTMLElement {
  if (key === 'scalingMode') return buildDisplayScalingModeRow(ctx);
  if (key === 'variableRefreshRate') return buildVariableRefreshRateRow(ctx);
  const display = selectedDisplay();
  const supported = display !== null && isDisplayControlSupported(display, key);
  if (!supported || options.length === 0) {
    const capability = key === 'globalVrrMode' ? display?.globalVrrMode : key === 'vrrMode' ? display?.vrrMode : undefined;
    const allowed = key === 'globalVrrMode' && options.length > 0
      ? `IGS options: ${options.map((option) => labels[option] ?? option).join(', ')}. `
      : '';
    return el('div', { class: 'display-control display-control-readonly', dataset: { control: key } }, [
      el('h3', { class: 'display-control-title', text: title }),
      el('p', { class: 'card-note', text: `${allowed}${capability?.reason ?? 'Not supported on this GPU.'}` }),
    ]);
  }
  const current = ((displayDraft as Record<string, unknown>)[key] as string | undefined) ?? options[0];
  const select = buildDropdown(current, options.map((o) => ({ value: o, label: labels[o] ?? o })), {
    className: 'graphics-select display-select',
    dataset: { displaySelect: key },
    ariaLabel: title,
    onChange: (value) => {
      (displayDraft as Record<string, unknown>)[key] = value;
      refreshDisplayChip(key);
    },
  });
  selectNodes.set(key, select);
  const row = el('div', { class: 'display-control', dataset: { control: key } }, [
    el('div', { class: 'display-control-heading' }, [
      el('h3', { class: 'display-control-title', text: title }),
      el('div', { class: 'graphics-control display-inline-control' }, [select]),
    ]),
    el('p', { class: 'card-note', text: note }),
    el('div', { class: 'graphics-card-actions' }, [
      el('span', { class: 'chip oc-chip-status', hidden: true }),
      // M9: the per-card Apply button (the chip state machine) - a
      // small-chip button visible ONLY while this row is dirty; it applies
      // THAT control only (the same display:apply channel with the single
      // key).
      el('button', {
        class: 'chip chip-btn oc-chip-apply',
        hidden: true,
        text: 'Apply',
        onClick: () => {
          if (applying) return;
          void applyDisplay(ctx, key);
        },
      }),
      el('button', {
        class: 'btn btn-ghost btn-sm',
        text: 'Reset to default',
        onClick: () => {
          const defaultValue = resetOption(key, options, DISPLAY_RESET_DEFAULTS);
          if (defaultValue === null) return;
          (displayDraft as Record<string, unknown>)[key] = defaultValue;
          const sel = selectNodes.get(key);
          if (sel) sel.value = defaultValue;
          refreshDisplayChip(key);
        },
      }),
    ]),
  ]);
  chipNodes.set(key, row.querySelector<HTMLElement>('.oc-chip-status') as HTMLElement);
  chipApplyNodes.set(key, row.querySelector<HTMLButtonElement>('.oc-chip-apply') as HTMLButtonElement);
  refreshDisplayChip(key);
  return row;
}

/** IGS presents ordinary, display, and retro scaling as one three-way view.
 * Keep the raw IGCL scaling flags internal and translate the selection into
 * one serialized driver transaction as soon as the selector changes. */
function buildDisplayScalingModeRow(ctx: PageContext): HTMLElement {
  const display = selectedDisplay();
  const options = scalingModeViewOptionsForDisplay(display);
  const supported = display !== null && isDisplayControlSupported(display, 'scalingMode') && options.includes(displayScalingViewDraft as 'gpu-scaling' | 'display-scaling' | 'retro-scaling');
  if (!supported) {
    return el('div', { class: 'display-control display-control-readonly', dataset: { control: 'scalingMode' } }, [
      el('h3', { class: 'display-control-title', text: 'Scaling Mode' }),
      el('p', { class: 'card-note', text: 'Not supported on this GPU.' }),
    ]);
  }
  const select = buildDropdown(displayScalingViewDraft, IGS_SCALING_MODE_OPTIONS.filter((option) => options.includes(option as 'gpu-scaling' | 'display-scaling' | 'retro-scaling')).map((option) => ({
    value: option,
    label: IGS_SCALING_MODE_LABELS[option],
  })), {
    className: 'graphics-select display-select',
    dataset: { displaySelect: 'scalingMode' },
    ariaLabel: 'Scaling Mode',
    onChange: (value) => {
      markDisplayScalingDraftChanged();
      displayScalingViewDraft = value;
      const methodOptions = scalingMethodOptionsForView(display!, displayScalingViewDraft);
      const savedGpuMethod = displayScalingViewDraft === 'gpu-scaling'
        && methodOptions.includes(display!.preferredScalingMode ?? '')
        ? display!.preferredScalingMode
        : null;
      const activeGpuMethod = displayScalingViewDraft === 'gpu-scaling'
        && methodOptions.includes(effectiveScalingModeOf(display) ?? '')
        ? effectiveScalingModeOf(display)
        : null;
      const retainedMethod = methodOptions.includes(displayScalingMethodDraft)
        ? displayScalingMethodDraft
        : savedGpuMethod ?? activeGpuMethod ?? scalingMethodViewOf(display);
      displayScalingMethodDraft = methodOptions.includes(retainedMethod)
        ? retainedMethod
        : methodOptions[0] ?? 'maintain-display-scaling';
      const raw = rawScalingForView(display!, displayScalingViewDraft);
      if (displayScalingViewDraft === 'gpu-scaling') {
        displayDraft.scalingMode = displayScalingMethodDraft as DisplaySettings['scalingMode'];
        displayDraft.displayScalingMethod = displayScalingMethodDraft as DisplaySettings['displayScalingMethod'];
        delete displayDraft.scalingCustom;
        delete displayDraft.scalingMethod;
      } else if (displayScalingViewDraft === 'display-scaling') {
        displayDraft.scalingMode = raw;
        delete displayDraft.scalingCustom;
        delete displayDraft.scalingMethod;
      } else {
        displayDraft.scalingMode = raw;
        delete displayDraft.scalingCustom;
        displayDraft.scalingMethod = {
          enabled: true,
          method: displayScalingMethodDraft as NonNullable<DisplaySettings['scalingMethod']>['method'],
        };
      }
      // The second row is mode-dependent. Rebuild the local card stack so
      // the new IGS method list appears immediately instead of leaving the
      // Display/Retro choices from the previous mode in the DOM.
      if (viewContainer && viewContainer.isConnected) renderDisplayCards(viewContainer, ctx);
      // Intel Graphics Software commits a mode selection immediately. Keep
      // the per-card Apply button as a safe retry/fallback, but do not leave a
      // normal GPU/Display/Retro selection as draft-only state.
      setTimeout(() => requestDisplayApply(ctx, 'scalingMode'), 0);
    },
  });
  selectNodes.set('scalingMode', select);
  const row = el('div', { class: 'display-control', dataset: { control: 'scalingMode' } }, [
    el('div', { class: 'display-control-heading' }, [
      el('h3', { class: 'display-control-title', text: 'Scaling Mode' }),
      el('div', { class: 'graphics-control display-inline-control' }, [select]),
    ]),
    el('p', { class: 'card-note', text: scalingStateNoteOf(display) }),
    el('div', { class: 'graphics-card-actions' }, [
      el('span', { class: 'chip oc-chip-status', hidden: true }),
      el('button', { class: 'chip chip-btn oc-chip-apply', hidden: true, text: 'Apply', onClick: () => { if (!applying) void applyDisplay(ctx, 'scalingMode'); } }),
      el('button', { class: 'btn btn-ghost btn-sm', text: 'Reset to default', onClick: () => {
        markDisplayScalingDraftChanged();
        displayScalingViewDraft = options.includes('display-scaling') ? 'display-scaling' : options[0];
        displayDraft.scalingMode = rawScalingForView(display!, displayScalingViewDraft);
        delete displayDraft.scalingCustom;
        if (display.scalingMethod?.value?.enabled === true && display.scalingMethod.value.method !== null) {
          displayDraft.scalingMethod = { enabled: false, method: display.scalingMethod.value.method };
        } else {
          delete displayDraft.scalingMethod;
        }
        select.value = displayScalingViewDraft;
        refreshDisplayChip('scalingMode');
      } }),
    ]),
  ]);
  chipNodes.set('scalingMode', row.querySelector<HTMLElement>('.oc-chip-status') as HTMLElement);
  chipApplyNodes.set('scalingMode', row.querySelector<HTMLButtonElement>('.oc-chip-apply') as HTMLButtonElement);
  refreshDisplayChip('scalingMode');
  return row;
}

/** IGS's second scaling row is the ordinary Display Scaling method. Retro's
 * raw enable/type pair stays an internal compatibility payload. */
function buildDisplayScalingMethodRow(ctx: PageContext): HTMLElement {
  const display = selectedDisplay();
  const view = displayScalingViewDraft;
  const methodOptions = scalingMethodOptionsForView(display, view);
  const supported = display !== null && methodOptions.includes(displayScalingMethodDraft)
    && (view === 'retro-scaling'
      ? isDisplayControlSupported(display, 'scalingMethod')
      : isDisplayControlSupported(display, 'scalingMode'));
  if (!supported) {
    return el('div', { class: 'display-control display-control-readonly', dataset: { control: 'displayScalingMethod' }, title: DISPLAY_SCALING_METHOD_NOTE }, [
      el('h3', { class: 'display-control-title', text: 'Scaling Method' }),
      el('p', { class: 'card-note', text: 'Not supported on this GPU.' }),
    ]);
  }
  const methodSelect = buildDropdown(displayScalingMethodDraft, methodOptions.map((option) => ({
    value: option,
    label: IGS_SCALING_METHOD_LABELS[option] ?? option,
  })), {
    className: 'graphics-select display-select',
    dataset: { displaySelect: 'displayScalingMethod' },
    ariaLabel: 'Scaling Method',
    onChange: (value) => {
      markDisplayScalingDraftChanged();
      displayScalingMethodDraft = value;
      if (view === 'gpu-scaling') {
        displayDraft.scalingMode = displayScalingMethodDraft as DisplaySettings['scalingMode'];
        delete displayDraft.scalingCustom;
        delete displayDraft.scalingMethod;
      } else if (view === 'retro-scaling') {
        displayDraft.scalingMethod = {
          enabled: true,
          method: displayScalingMethodDraft as NonNullable<DisplaySettings['scalingMethod']>['method'],
        };
      } else {
        displayDraft.displayScalingMethod = displayScalingMethodDraft as DisplaySettings['displayScalingMethod'];
        displayDraft.scalingMode = displayScalingMethodDraft === 'custom' ? 'custom' : 'identity';
        if (displayScalingMethodDraft === 'custom') displayDraft.scalingCustom = customScalingOf(display!);
        else delete displayDraft.scalingCustom;
      }
      customX.hidden = view !== 'display-scaling' || displayScalingMethodDraft !== 'custom';
      customY.hidden = view !== 'display-scaling' || displayScalingMethodDraft !== 'custom';
      refreshDisplayChip('displayScalingMethod');
      // Custom waits for its X/Y values and the explicit Apply button. The
      // remaining IGS methods are immediate driver transitions and should
      // produce the same single modeset/flash as IGS.
      if (!(view === 'display-scaling' && displayScalingMethodDraft === 'custom')) {
        setTimeout(() => requestDisplayApply(ctx, 'displayScalingMethod'), 0);
      }
    },
  });
  selectNodes.set('displayScalingMethod', methodSelect);
  const custom = displayDraft.scalingCustom ?? customScalingOf(display!);
  const customX = el('input', { class: 'display-number-input', type: 'number', min: 0, max: 100, step: 1, value: custom.x, hidden: view !== 'display-scaling' || displayScalingMethodDraft !== 'custom', 'aria-label': 'Custom horizontal scaling' }) as HTMLInputElement;
  const customY = el('input', { class: 'display-number-input', type: 'number', min: 0, max: 100, step: 1, value: custom.y, hidden: view !== 'display-scaling' || displayScalingMethodDraft !== 'custom', 'aria-label': 'Custom vertical scaling' }) as HTMLInputElement;
  const setCustom = (): void => {
    markDisplayScalingDraftChanged();
    displayDraft.scalingCustom = { x: Math.max(0, Math.min(100, Number(customX.value))), y: Math.max(0, Math.min(100, Number(customY.value))), hardwareModeSet: true };
    refreshDisplayChip('displayScalingMethod');
  };
  customX.addEventListener('change', setCustom);
  customY.addEventListener('change', setCustom);
  const row = el('div', { class: 'display-control', dataset: { control: 'displayScalingMethod' } }, [
    el('div', { class: 'display-control-heading' }, [
      el('h3', { class: 'display-control-title', text: 'Scaling Method' }),
      el('div', { class: 'graphics-control display-inline-control' }, [methodSelect]),
    ]),
    el('p', { class: 'card-note', text: DISPLAY_SCALING_METHOD_NOTE }),
    el('div', { class: 'graphics-control display-custom-scaling-row' }, [customX, customY]),
    el('div', { class: 'graphics-card-actions' }, [
      el('span', { class: 'chip oc-chip-status', hidden: true }),
      el('button', { class: 'chip chip-btn oc-chip-apply', hidden: true, text: 'Apply', onClick: () => { if (!applying) void applyDisplay(ctx, 'displayScalingMethod'); } }),
      el('button', { class: 'btn btn-ghost btn-sm', text: 'Reset to default', onClick: () => {
        markDisplayScalingDraftChanged();
        displayScalingMethodDraft = methodOptions[0] ?? 'maintain-display-scaling';
        if (view === 'gpu-scaling') {
          displayDraft.scalingMode = displayScalingMethodDraft as DisplaySettings['scalingMode'];
          delete displayDraft.scalingCustom;
          delete displayDraft.scalingMethod;
        } else if (view === 'retro-scaling') {
          displayDraft.scalingMethod = { enabled: true, method: displayScalingMethodDraft as NonNullable<DisplaySettings['scalingMethod']>['method'] };
        } else {
          displayDraft.displayScalingMethod = displayScalingMethodDraft as DisplaySettings['displayScalingMethod'];
          displayDraft.scalingMode = displayScalingMethodDraft === 'custom' ? 'custom' : 'identity';
          delete displayDraft.scalingCustom;
        }
        methodSelect.value = displayScalingMethodDraft;
        customX.hidden = view !== 'display-scaling' || displayScalingMethodDraft !== 'custom';
        customY.hidden = view !== 'display-scaling' || displayScalingMethodDraft !== 'custom';
        refreshDisplayChip('displayScalingMethod');
      } }),
    ]),
  ]);
  chipNodes.set('displayScalingMethod', row.querySelector<HTMLElement>('.oc-chip-status') as HTMLElement);
  chipApplyNodes.set('displayScalingMethod', row.querySelector<HTMLButtonElement>('.oc-chip-apply') as HTMLButtonElement);
  refreshDisplayChip('displayScalingMethod');
  return row;
}

/** The wire-format row holds the two IGS-style selects (Color Format + Color
 *  Depth) that compose the single wireFormat patch key { model, depth }.
 *  Capability data decides whether the row is writable or read-only. */
function buildWireFormatRow(ctx: PageContext): HTMLElement {
  const display = selectedDisplay();
  const supported = display !== null && isDisplayControlSupported(display, 'wireFormat');
  if (!supported) {
    return el('div', { class: 'display-control display-control-readonly', dataset: { control: 'wireFormat' } }, [
      el('h3', { class: 'display-control-title', text: 'Color Format' }),
      el('p', { class: 'card-note', text: DISPLAY_WIRE_READONLY_NOTE }),
      el('div', { class: 'display-wire-format-readonly' }, [
        el('div', { class: 'display-info-row' }, [
          el('span', { class: 'display-info-label', text: 'Color Format' }),
          el('span', { class: 'display-info-value', text: display?.colorFormat ?? '-' }),
        ]),
        el('div', { class: 'display-info-row' }, [
          el('span', { class: 'display-info-label', text: 'Color Depth' }),
          el('span', { class: 'display-info-value', text: display?.colorDepth !== null && display?.colorDepth !== undefined ? `${display.colorDepth} bpc` : '-' }),
        ]),
      ]),
    ]);
  }
  const wf: NonNullable<DisplaySettings['wireFormat']> = displayDraft.wireFormat ?? displayWireFormatDefault(display!)!;
  const modelOptions = display!.supportedOptions.wireFormats.filter((o) => DISPLAY_WIRE_FORMAT_OPTIONS.includes(o as NonNullable<DisplaySettings['wireFormat']>['model']));
  const modelSelect = buildDropdown(wf.model, modelOptions.map((o) => ({
    value: o,
    label: IGS_WIRE_FORMAT_LABELS[o] ?? o,
  })), {
    className: 'graphics-select display-select',
    dataset: { displaySelect: 'colorFormat' },
    ariaLabel: 'Color Format',
    onChange: (value) => {
      displayDraft.wireFormat = {
        model: value as NonNullable<DisplaySettings['wireFormat']>['model'],
        depth: displayDraft.wireFormat?.depth ?? wf.depth,
      };
      refreshDisplayChip('wireFormat');
    },
  });
  const depthOptions = display!.supportedOptions.bpcDepths.filter((depth) => DISPLAY_BPC_OPTIONS.includes(depth)).map((d) => String(d));
  const depthSelect = buildDropdown(String(wf.depth), depthOptions.map((d) => ({
    value: d,
    label: `${d} bpc`,
  })), {
    className: 'graphics-select display-select',
    dataset: { displaySelect: 'colorDepth' },
    ariaLabel: 'Color Depth',
    onChange: (value) => {
      displayDraft.wireFormat = { model: displayDraft.wireFormat?.model ?? wf.model, depth: Number(value) };
      refreshDisplayChip('wireFormat');
    },
  });
  selectNodes.set('wireFormat', modelSelect);
  selectNodes.set('wireFormatDepth', depthSelect);
  const row = el('div', { class: 'display-control', dataset: { control: 'wireFormat' } }, [
    el('h3', { class: 'display-control-title', text: 'Color Format' }),
    el('p', { class: 'card-note', text: 'Choose the display output color format.' }),
    el('div', { class: 'graphics-control display-wire-format-row' }, [
      el('label', { class: 'display-wire-format-field' }, [
        el('span', { class: 'display-wire-format-field-label', text: 'Color Format' }),
        modelSelect,
      ]),
      el('label', { class: 'display-wire-format-field' }, [
        el('span', { class: 'display-wire-format-field-label', text: 'Color Depth' }),
        depthSelect,
      ]),
    ]),
    el('div', { class: 'graphics-card-actions' }, [
      el('span', { class: 'chip oc-chip-status', hidden: true }),
      el('button', {
        class: 'chip chip-btn oc-chip-apply',
        hidden: true,
        text: 'Apply',
        onClick: () => {
          if (applying) return;
          void applyDisplay(ctx, 'wireFormat');
        },
      }),
      el('button', {
        class: 'btn btn-ghost btn-sm',
        text: 'Reset to default',
        onClick: () => {
          const defaultWireFormat = displayWireFormatDefault(display!);
          if (!defaultWireFormat) return;
          displayDraft.wireFormat = defaultWireFormat;
          const m = selectNodes.get('wireFormat');
          if (m) m.value = defaultWireFormat.model;
          const d = selectNodes.get('wireFormatDepth');
          if (d) d.value = String(defaultWireFormat.depth);
          refreshDisplayChip('wireFormat');
        },
      }),
    ]),
  ]);
  chipNodes.set('wireFormat', row.querySelector<HTMLElement>('.oc-chip-status') as HTMLElement);
  chipApplyNodes.set('wireFormat', row.querySelector<HTMLButtonElement>('.oc-chip-apply') as HTMLButtonElement);
  refreshDisplayChip('wireFormat');
  return row;
}

function displayCapabilityText<T>(capability: DisplayCapability<T> | undefined, fallback = 'Not available'): string {
  if (!capability) return fallback;
  if (capability.value === null || capability.value === undefined) {
    return capability.supported === false ? 'Not supported' : fallback;
  }
  if (typeof capability.value === 'boolean') return capability.value ? 'Enabled' : 'Disabled';
  return String(capability.value);
}

type DisplayColorKey = 'hue' | 'saturation' | 'brightness' | 'contrast';

// IGCL exposes native correction factors while IGS presents the same controls
// as a 0-100 editor with 50 as the neutral/default midpoint. Keep drafts in
// native units for the driver payload, but make the visible controls match
// IGS and avoid showing values such as saturation=1 or brightness=0.
function colorUiValue(key: DisplayColorKey, native: number, range: DisplayColorRange): number {
  if (key === 'hue') return native;
  const neutral = Number.isFinite(range.default) ? Number(range.default) : (range.min + range.max) / 2;
  const ui = native <= neutral
    ? 50 * (native - range.min) / Math.max(0.0001, neutral - range.min)
    : 50 + 50 * (native - neutral) / Math.max(0.0001, range.max - neutral);
  return Math.max(0, Math.min(100, Math.round(ui)));
}

function colorNativeValue(key: DisplayColorKey, ui: number, range: DisplayColorRange): number {
  if (key === 'hue') return snapDisplayColorValue(ui, range);
  const neutral = Number.isFinite(range.default) ? Number(range.default) : (range.min + range.max) / 2;
  const native = ui <= 50
    ? range.min + (neutral - range.min) * (ui / 50)
    : neutral + (range.max - neutral) * ((ui - 50) / 50);
  return snapDisplayColorValue(native, range);
}

function displaySupportText(capability: DisplayCapability<boolean> | undefined): string {
  if (!capability || capability.value === null || capability.value === undefined) return capability?.supported === false ? 'Not supported' : 'Not available';
  return capability.value ? 'Supported' : 'Not supported';
}

function buildDisplayReadonlyRow<T>(title: string, capability: DisplayCapability<T> | undefined, fallbackReason: string): HTMLElement {
  const reason = capability?.reason ?? fallbackReason;
  return el('div', { class: 'display-control display-control-readonly', dataset: { control: title.replace(/\s+/g, '-').toLowerCase() }, title: reason }, [
    el('div', { class: 'display-control-heading' }, [
      el('h3', { class: 'display-control-title', text: title }),
      el('span', { class: 'display-readonly-badge', text: capability?.controllable === true ? 'Read-only' : 'Read-only' }),
    ]),
    el('div', { class: 'display-readonly-value', text: displayCapabilityText(capability) }),
    el('p', { class: 'card-note', text: reason }),
  ]);
}

function buildVariableRefreshRateRow(ctx: PageContext): HTMLElement {
  const display = selectedDisplay();
  const supported = display !== null && isDisplayControlSupported(display, 'variableRefreshRate');
  if (!supported) return buildDisplayReadonlyRow('Variable Refresh Rate', display?.variableRefreshRate, DISPLAY_VRR_NOTE);
  const current = displayDraft.variableRefreshRate ?? display?.variableRefreshRate?.value ?? true;
  const select = buildDropdown(current ? 'enabled' : 'disabled', ['enabled', 'disabled'].map((value) => ({
    value,
    label: VARIABLE_REFRESH_RATE_LABELS[value],
  })), {
    className: 'graphics-select display-select',
    dataset: { displaySelect: 'variableRefreshRate' },
    ariaLabel: 'Variable Refresh Rate',
    onChange: (value) => {
      displayDraft.variableRefreshRate = value === 'enabled';
      // The Arc Sync range row is gated on the VRR switch, so its enabled
      // state and stated reason must follow the draft immediately. Never
      // rebuild the card list while an apply owns these nodes.
      if (!applying && viewContainer?.isConnected) renderDisplayCards(viewContainer, ctx);
      else refreshDisplayChip('variableRefreshRate');
    },
  });
  selectNodes.set('variableRefreshRate', select);
  const row = el('div', { class: 'display-control', dataset: { control: 'variableRefreshRate' } }, [
    el('div', { class: 'display-control-heading' }, [
      el('h3', { class: 'display-control-title', text: 'Variable Refresh Rate' }),
      el('div', { class: 'graphics-control display-inline-control' }, [select]),
    ]),
    el('p', { class: 'card-note', text: DISPLAY_VRR_NOTE }),
    el('div', { class: 'graphics-card-actions' }, [
      el('span', { class: 'chip oc-chip-status', hidden: true }),
      el('button', { class: 'chip chip-btn oc-chip-apply', hidden: true, text: 'Apply', onClick: () => { if (!applying) void applyDisplay(ctx, 'variableRefreshRate'); } }),
      el('button', { class: 'btn btn-ghost btn-sm', text: 'Reset to default', onClick: () => {
        const value = display?.variableRefreshRate?.value ?? true;
        displayDraft.variableRefreshRate = value;
        select.value = value ? 'enabled' : 'disabled';
        refreshDisplayChip('variableRefreshRate');
      } }),
    ]),
  ]);
  chipNodes.set('variableRefreshRate', row.querySelector<HTMLElement>('.oc-chip-status') as HTMLElement);
  chipApplyNodes.set('variableRefreshRate', row.querySelector<HTMLButtonElement>('.oc-chip-apply') as HTMLButtonElement);
  refreshDisplayChip('variableRefreshRate');
  return row;
}

/** Human-readable Hz: keep integers plain and stop binary float tails. */
function formatRefreshHz(value: number): string {
  return Number.isInteger(value) ? String(value) : String(Number(value.toFixed(2)));
}

/** A window the refresh inputs can show: finite and ordered, else `null`. */
function usableRefreshWindow(
  range: { minHz: number; maxHz: number } | null | undefined,
): { minHz: number; maxHz: number } | null {
  if (!range || !Number.isFinite(range.minHz) || !Number.isFinite(range.maxHz)) return null;
  return range.minHz > 0 && range.maxHz > range.minHz ? range : null;
}

/**
 * Why the Arc Sync range editors cannot be used, or `null` when they are live.
 * Every gate names its real cause; the row stays visible so the reason is
 * readable instead of the control silently disappearing.
 */
function arcSyncRangeDisabledReason(display: DisplayState['displays'][number] | null): string | null {
  if (!display) return 'No display is available.';
  const arcSync = display.arcSync;
  if (arcSync?.supported !== true) return 'Intel Arc Sync is not supported by this display.';
  // Absent (not `false`) means this host's display read does not project the
  // write contract at all - the mock and delegated hosts. Say so instead of
  // blaming the driver runtime.
  if (arcSync.writable === undefined) {
    return 'This host does not report an Arc Sync write contract; the custom range needs the native elevated display path.';
  }
  if (arcSync.writable !== true) return 'The Arc Sync profile setter is not available in this driver runtime.';
  const bounds = arcSync.rangeBounds;
  if (!bounds || !Number.isFinite(bounds.minHz) || !Number.isFinite(bounds.maxHz) || !(bounds.maxHz > bounds.minHz)) {
    return 'The display did not report a complete refresh window, so no custom range can be admitted.';
  }
  // The draft wins: enabling VRR and setting the range in one Apply keeps the
  // range editable in between.
  const vrr = displayDraft.variableRefreshRate ?? display.variableRefreshRate?.value;
  if (vrr !== true) return 'Enable Variable Refresh Rate to set a custom Arc Sync range.';
  return null;
}

function buildArcSyncRangeRow(ctx: PageContext): HTMLElement {
  arcSyncRangeInvalid = false;
  const display = selectedDisplay();
  const arcSync = display?.arcSync;
  const bounds = arcSync?.rangeBounds ?? null;
  const reason = arcSyncRangeDisabledReason(display);
  const driverDefault = usableRefreshWindow(arcSync?.currentRange ?? null);
  if (display?.displayKey && arcSync?.profile === 'recommended' && driverDefault) {
    arcSyncDriverDefaults.set(display.displayKey, driverDefault);
  }
  // The editor mirrors the driver's CURRENT window, not the supported ceiling.
  // An in-progress draft stays visible while it is being edited; a successful
  // Apply or Reset clears the draft so the next render shows the fresh current
  // values from the driver.
  const currentRange = arcSync?.currentRange ?? null;
  const driverCurrent = display?.vrrCurrentRange?.value ?? null;
  const draftRange = displayDraft.arcSyncRange ?? null;
  const shown = usableRefreshWindow(draftRange)
    ?? usableRefreshWindow(currentRange)
    ?? usableRefreshWindow(bounds)
    ?? { minHz: 0, maxHz: 0 };
  const currentText = currentRange
    ? `Current: ${formatRefreshHz(currentRange.minHz)} Hz - ${formatRefreshHz(currentRange.maxHz)} Hz`
    : driverCurrent
      ? `Current: ${driverCurrent}`
      : 'Driver-managed range';
  // The window the apply path admits. `rangeBounds` is that exact window; when
  // a host does not project it, the driver's own min/max is the best evidence.
  // Nothing is assumed: with no usable window the line says so instead of
  // showing a fabricated 0 Hz - 0 Hz.
  const supportedWindow = usableRefreshWindow(bounds) ?? usableRefreshWindow(
    arcSync?.minRefreshHz != null && arcSync.maxRefreshHz != null
      ? { minHz: arcSync.minRefreshHz, maxHz: arcSync.maxRefreshHz }
      : null,
  );
  const supportedText = supportedWindow
    ? `Supported range: ${formatRefreshHz(supportedWindow.minHz)} Hz - ${formatRefreshHz(supportedWindow.maxHz)} Hz`
    : 'Supported range unavailable';
  const note = reason ?? 'Values outside the supported range are refused, never clamped.';
  const minInput = el('input', {
    class: 'display-number-input', type: 'number', step: 1, value: shown.minHz,
    min: bounds?.minHz ?? 0, max: bounds?.maxHz ?? 0,
    disabled: reason !== null, 'aria-label': 'Arc Sync minimum refresh rate',
  }) as HTMLInputElement;
  const maxInput = el('input', {
    class: 'display-number-input', type: 'number', step: 1, value: shown.maxHz,
    min: bounds?.minHz ?? 0, max: bounds?.maxHz ?? 0,
    disabled: reason !== null, 'aria-label': 'Arc Sync maximum refresh rate',
  }) as HTMLInputElement;
  const validation = el('p', { class: 'card-note', hidden: true }) as HTMLParagraphElement;
  const onEdit = (): void => {
    if (reason !== null) return;
    const minHz = Number(minInput.value);
    const maxHz = Number(maxInput.value);
    const problem = !Number.isFinite(minHz) || !Number.isFinite(maxHz) || !(minHz > 0) || !(maxHz > minHz)
      ? 'Enter a minimum above 0 Hz and a maximum above the minimum.'
      : bounds && (minHz < bounds.minHz || maxHz > bounds.maxHz)
        ? `This display admits ${formatRefreshHz(bounds.minHz)} Hz - ${formatRefreshHz(bounds.maxHz)} Hz only.`
        : null;
    validation.hidden = problem === null;
    validation.textContent = problem ?? '';
    arcSyncRangeInvalid = problem !== null;
    // Never clamp: an inadmissible edit stays visible and unsent.
    if (problem === null) {
      displayDraft.arcSyncRange = { minHz, maxHz };
      // Any edit counts, even one back to the current value: clear the
      // applied baseline so the chip offers Apply immediately.
      (displayApplied as Record<string, unknown>).arcSyncRange = null;
    }
    refreshDisplayChip('arcSyncRange');
  };
  minInput.addEventListener('input', onEdit);
  maxInput.addEventListener('input', onEdit);
  const row = el('div', { class: 'display-control', dataset: { control: 'arcSyncRange' } }, [
    el('div', { class: 'display-control-heading' }, [
      el('h3', { class: 'display-control-title', text: 'Arc Sync Range' }),
      el('span', { class: 'display-readonly-value', text: currentText }),
    ]),
    el('p', { class: 'card-note', text: note }),
    el('div', { class: 'graphics-control display-custom-scaling-row' }, [
      minInput,
      el('span', { class: 'display-readonly-value', text: '-' }),
      maxInput,
      el('span', { class: 'display-readonly-value', text: 'Hz' }),
    ]),
    el('p', { class: 'card-note', text: supportedText }),
    validation,
    el('div', { class: 'graphics-card-actions' }, [
      el('span', { class: 'chip oc-chip-status', hidden: true }),
      el('button', { class: 'chip chip-btn oc-chip-apply', hidden: true, text: 'Apply', onClick: () => { if (!applying) void applyDisplay(ctx, 'arcSyncRange'); } }),
      el('button', { class: 'btn btn-ghost btn-sm', text: 'Restore default', disabled: reason !== null, onClick: () => {
        // `null` is the restore request: the driver's RECOMMENDED profile with
        // its own monitor window.
        displayDraft.arcSyncRange = null;
        arcSyncRangeInvalid = false;
        // Show the window the driver will restore to, not the supported
        // ceiling: bounds.minHz is the floor of what is admissible, not the
        // default range. Fall back only to the last driver-owned range.
        const restoreTo = display?.displayKey ? arcSyncDriverDefaults.get(display.displayKey) : undefined;
        if (restoreTo) {
          minInput.value = String(restoreTo.minHz);
          maxInput.value = String(restoreTo.maxHz);
        }
        validation.hidden = true;
        validation.textContent = '';
        refreshDisplayChip('arcSyncRange');
      } }),
    ]),
  ]);
  // A gated row has no status/Apply surface: its chip would read "Applied"
  // next to an explanation of why the control cannot be used.
  if (reason === null) {
    chipNodes.set('arcSyncRange', row.querySelector<HTMLElement>('.oc-chip-status') as HTMLElement);
    chipApplyNodes.set('arcSyncRange', row.querySelector<HTMLButtonElement>('.oc-chip-apply') as HTMLButtonElement);
    refreshDisplayChip('arcSyncRange');
  }
  return row;
}

function buildDisplaySlider(ctx: PageContext, key: DisplayColorKey, title: string, capability: DisplayCapability<number> | undefined, fallbackMin: number, fallbackMax: number, fallbackReason: string): HTMLElement {
  const display = selectedDisplay();
  const supported = display !== null && isDisplayControlSupported(display, key);
  const range = display?.supportedOptions.colorRanges?.[key];
  const min = range?.min ?? fallbackMin;
  const max = range?.max ?? fallbackMax;
  const step = range?.step ?? 1;
  const settingValue = displaySettingValue(display, key);
  const nativeValue = typeof settingValue === 'number' ? settingValue : range?.default ?? 50;
  const managedColor = capability?.source === 'igcl-managed-color';
  const note = managedColor ? DISPLAY_MANAGED_COLOR_NOTE : capability?.reason ?? fallbackReason;
  const uiRange = key === 'hue' ? { min: fallbackMin, max: fallbackMax, step: 1, default: 0 } : { min: 0, max: 100, step: 1, default: 50 };
  const value = colorUiValue(key, nativeValue, { min, max, step, default: range?.default });
  if (!supported) {
    return el('div', { class: 'display-control display-slider-row display-control-readonly', dataset: { control: key } }, [
      el('div', { class: 'display-control-heading' }, [
        el('h3', { class: 'display-control-title', text: title }),
        el('span', { class: 'display-readonly-value', text: typeof settingValue === 'number' ? String(settingValue) : 'Not available' }),
      ]),
      el('p', { class: 'card-note', text: note }),
    ]);
  }
  const slider = el('input', {
    class: 'graphics-slider', type: 'range', min: uiRange.min, max: uiRange.max, step: uiRange.step, value, 'aria-label': title,
    oninput: (e: Event) => {
      const nextUi = Number((e.target as HTMLInputElement).value);
      const next = colorNativeValue(key, nextUi, { min, max, step, default: range?.default });
      (displayDraft as Record<string, unknown>)[key] = next;
      numberInput.value = String(nextUi);
      refreshDisplayChip(key);
    },
  });
  const numberInput = el('input', {
    class: 'display-number-input', type: 'number', min: uiRange.min, max: uiRange.max, step: uiRange.step, value, 'aria-label': title + ' value',
    onchange: (e: Event) => {
      const nextUi = Math.min(uiRange.max, Math.max(uiRange.min, Number((e.target as HTMLInputElement).value)));
      if (!Number.isFinite(nextUi)) return;
      (displayDraft as Record<string, unknown>)[key] = colorNativeValue(key, nextUi, { min, max, step, default: range?.default });
      slider.value = String(nextUi);
      numberInput.value = String(nextUi);
      refreshDisplayChip(key);
    },
  });
  const row = el('div', { class: 'display-control display-slider-row', dataset: { control: key } }, [
    el('div', { class: 'display-control-heading' }, [el('h3', { class: 'display-control-title', text: title })]),
    el('div', { class: 'display-slider-line' }, [numberInput, slider]),
    el('p', { class: 'card-note', text: note }),
    el('div', { class: 'graphics-card-actions' }, [
      el('span', { class: 'chip oc-chip-status', hidden: true }),
      el('button', { class: 'chip chip-btn oc-chip-apply', hidden: true, text: 'Apply', onClick: () => { if (!applying) void applyDisplay(ctx, key); } }),
      el('button', { class: 'btn btn-ghost btn-sm', text: 'Reset to default', onClick: () => {
        const resetNative = range
          ? snapDisplayColorValue(range.default ?? nativeValue, range)
          : nativeValue;
        const resetUi = colorUiValue(key, resetNative, { min, max, step, default: range?.default });
        (displayDraft as Record<string, unknown>)[key] = resetNative;
        slider.value = String(resetUi);
        numberInput.value = String(resetUi);
        refreshDisplayChip(key);
      } }),
    ]),
  ]);
  chipNodes.set(key, row.querySelector<HTMLElement>('.oc-chip-status') as HTMLElement);
  chipApplyNodes.set(key, row.querySelector<HTMLButtonElement>('.oc-chip-apply') as HTMLButtonElement);
  refreshDisplayChip(key);
  return row;
}

function buildDisplayModeRow(title: string, value: string, reason: string): HTMLElement {
  let mode = value.toLowerCase();
  const basic = el('button', { class: 'display-mode-btn', type: 'button', text: 'Basic' });
  const advanced = el('button', { class: 'display-mode-btn', type: 'button', text: 'Advanced' });
  const advancedNote = el('p', { class: 'card-note display-mode-advanced-note', hidden: mode !== 'advanced', text: 'Advanced per-channel controls are not available through the current display control surface.' });
  const sync = (): void => {
    basic.classList.toggle('active', mode === 'basic');
    advanced.classList.toggle('active', mode === 'advanced');
    basic.setAttribute('aria-pressed', String(mode === 'basic'));
    advanced.setAttribute('aria-pressed', String(mode === 'advanced'));
    advancedNote.hidden = mode !== 'advanced';
  };
  basic.onclick = () => { mode = 'basic'; sync(); };
  advanced.onclick = () => { mode = 'advanced'; sync(); };
  sync();
  return el('div', { class: 'display-control display-mode-row' }, [
    el('h3', { class: 'display-control-title', text: title }),
    el('div', { class: 'display-mode-toggle', role: 'group', 'aria-label': title }, [basic, advanced]),
    advancedNote,
    el('p', { class: 'card-note display-mode-description', text: reason }),
  ]);
}

function buildDisplayGroup(key: string, title: string, children: HTMLElement[], open = true): HTMLElement {
  const body = el('div', { class: `display-group-body${open ? '' : ' is-collapsed'}` }, [
    el('div', { class: 'display-group-body-inner' }, children),
  ]);
  const toggle = el('button', {
    class: 'display-group-toggle',
    type: 'button',
    'aria-expanded': String(open),
    onclick: () => {
      const nextOpen = body.classList.toggle('is-collapsed') === false;
      toggle.setAttribute('aria-expanded', String(nextOpen));
      const chevron = toggle.querySelector<HTMLElement>('.display-group-chevron');
      if (chevron) chevron.textContent = nextOpen ? '▾' : '▸';
    },
  }, [
    el('span', { class: 'display-group-chevron', text: open ? '▾' : '▸' }),
    el('span', { class: 'card-title', text: title }),
  ]);
  return el('section', { class: 'card display-group', dataset: { displayGroup: key } }, [toggle, body]);
}

function renderDisplayCards(view: HTMLElement, ctx: PageContext): void {
  clear(view);
  const display = selectedDisplay();
  const displayView = displayViewStateOf(displayState);
  // The honest no-controls state - never a dead control, never a crash. Two
  // distinct causes, two distinct messages: a GPU that genuinely exposes no
  // display outputs (RID_MOCK_DISPLAY_UNSUPPORTED, the multi-device iGPU, the
  // empty list) versus a read that could not verify the selected adapter's
  // identity (a transient, retryable condition that offers the refresh path).
  if (displayView.kind === 'identity-unavailable' || !displayState || !display) {
    if (displayPickerHost) clear(displayPickerHost);
    const unverified = displayView.kind === 'identity-unavailable';
    view.append(el('p', {
      class: `card-note ${unverified ? 'display-identity-unavailable' : 'display-no-displays'}`,
      text: unverified ? displayView.message : DISPLAY_NO_DISPLAYS_MESSAGE,
    }));
    if (unverified) {
      view.append(el('button', {
        class: 'btn btn-ghost btn-sm display-identity-retry',
        type: 'button',
        text: 'Retry',
        onClick: () => retryDisplayView(view, ctx),
      }));
    }
    return;
  }

  // The per-display selector (the IGS left-pane analogue) - the first
  // display is the default; a pick re-normalizes the draft + resets the
  // applied reference (the fresh display's state), then rebuilds the cards.
  const picker = buildDropdown(String(display.id), displayState.displays.map((d) => ({
    value: String(d.id),
    label: d.name ?? `Display ${d.id}`,
  })), {
    className: 'graphics-select display-picker',
    dataset: { displayPicker: '' },
    ariaLabel: 'Select display',
    disabled: applying,
    onChange: (value) => {
      if (applying) {
        picker.setValue(String(display.id));
        return;
      }
      selectedDisplayId = Number(value);
      selectedDisplayKey = displayState?.displays.find((d) => d.id === selectedDisplayId)?.displayKey ?? null;
      displayDraft = normalizeDisplaySettings(selectedDisplay());
      displayScalingViewDraft = scalingViewOf(selectedDisplay());
      displayScalingMethodDraft = scalingMethodViewOf(selectedDisplay());
      markDisplayScalingDraftChanged();
      setDisplayAppliedScalingBaseline();
      renderDisplayCards(view, ctx);
    },
  });

  const general = buildDisplayGroup('general', 'General', [
    buildDisplayScalingModeRow(ctx),
    buildDisplayScalingMethodRow(ctx),
    buildDisplayDropdownRow(ctx, 'globalVrrMode', 'Variable Refresh Rate Mode', DISPLAY_GLOBAL_VRR_NOTE, display.supportedOptions.globalVrrModes ?? [], GLOBAL_VRR_LABELS),
    buildDisplayDropdownRow(ctx, 'variableRefreshRate', 'Variable Refresh Rate', DISPLAY_VRR_NOTE, ['enabled', 'disabled'], VARIABLE_REFRESH_RATE_LABELS),
    buildArcSyncRangeRow(ctx),
  ]);

  const color = buildDisplayGroup('color', 'Color', [
    buildWireFormatRow(ctx),
    buildDisplayDropdownRow(ctx, 'quantizationRange', 'Quantization Range', 'The color-quantization range of the display output.', display.supportedOptions.quantizationRanges, QUANTIZATION_LABELS),
    buildDisplaySlider(ctx, 'hue', 'Hue', display.hue, -180, 180, DISPLAY_SLIDERS_NOTE),
    buildDisplaySlider(ctx, 'saturation', 'Saturation', display.saturation, 0, 100, DISPLAY_SLIDERS_NOTE),
    buildDisplaySlider(ctx, 'brightness', 'Brightness', display.brightness, 0, 100, DISPLAY_SLIDERS_NOTE),
    buildDisplaySlider(ctx, 'contrast', 'Contrast', display.contrast, 0, 100, DISPLAY_SLIDERS_NOTE),
  ], false);

  const infoRow = (label: string, value: string): HTMLElement => el('div', { class: 'display-info-row' }, [
    el('span', { class: 'display-info-label', text: label }),
    el('span', { class: 'display-info-value', text: value }),
  ]);
  const info = buildDisplayGroup('info', 'Information', [
    infoRow('Display', display.name ?? '-'),
    infoRow('Graphics Adapter', display.adapterName ?? displayState.adapterName ?? 'Not available'),
    infoRow('Display Connection', display.connection),
    infoRow('Variable Refresh Rate Support', display.variableRefreshRate?.supported === true || display.arcSync.supported ? 'Supported' : 'Not supported'),
    infoRow('Current Variable Refresh Rate Range', display.vrrCurrentRange?.value ?? 'Not available'),
    infoRow('Maximum Variable Refresh Rate Range', display.vrrMaximumRange?.value ?? (display.arcSync.supported ? `${display.arcSync.minRefreshHz ?? '-'} Hz - ${display.arcSync.maxRefreshHz ?? '-'} Hz` : 'Not available')),
    infoRow('HDCP Support', displaySupportText(display.hdcpSupport)),
    infoRow('4K Support', displaySupportText(display.fourKSupport)),
    infoRow('HDR Support', displaySupportText(display.hdrSupport)),
  ], false);

  const pickerRow = el('div', { class: 'display-picker-row' }, [
    el('span', { class: 'display-picker-label', text: 'Display' }),
    picker,
  ]);
  if (displayPickerHost) {
    clear(displayPickerHost);
    displayPickerHost.append(pickerRow);
  }
  displayApplyBtn = el('button', {
    class: 'btn btn-primary btn-sm',
    text: APPLY_BTN_TEXT,
    hidden: true,
    onClick: () => { if (!applying) void applyDisplay(ctx, 'all'); },
  });
  displayResetBtn = el('button', {
    class: 'btn btn-ghost btn-sm',
    text: 'Reset to default',
    onClick: () => {
      resetDisplayDraft(display!);
      renderDisplayCards(view, ctx);
    },
  });
  view.append(
    el('div', { class: 'graphics-general-actions display-general-actions' }, [displayApplyBtn, displayResetBtn]),
    el('div', { class: 'display-stack' }, [general, color, info]),
  );
  updateDisplayFloating();
}

// ---------------------------------------------------------------------------
// Apply (the DEDICATED graphics + display paths)
// ---------------------------------------------------------------------------

// M9: `only` - the per-card apply path: the SAME graphics:apply channel
// with the selected key(s) (the payload holds that card's controls alone;
// the rest of the flow - per-control toasts + applied references + busy
// state - is shared).
async function apply(ctx: PageContext, only?: string | string[]) {
  const live = ctx.store.get();
  const deviceId = live.deviceId;
  if (deviceId === null || !graphicsState) return;
  const onlyKeys = only === undefined ? null : (Array.isArray(only) ? only : [only]);
  const payload = onlyKeys !== null
    ? Object.fromEntries(onlyKeys
      .filter((key) => isGraphicsControlDirtyVsApplied(key, draft, graphicsState, applied))
      .map((key) => [key, (draft as Record<string, unknown>)[key]])) as GraphicsSettings
    : buildGraphicsSettings(draft, graphicsState, applied);
  if (!validateGraphicsSettings(payload)) {
    toast('error', 'Apply aborted', 'The graphics payload failed validation - this is a bug.');
    return;
  }
  if (Object.keys(payload).length === 0) {
    updateFloating();
    return;
  }
  // M2C-C: a non-elevated product app delegates the apply to the elevated
  // self-worker (one UAC prompt) - explain BEFORE the prompt. The elevation
  // toast pattern is kept; there is NO OC waiver anywhere in this flow.
  if (live.workerApply && !live.elevated) {
    toast('info', 'Administrator approval needed', ELEVATION_TOAST_TEXT);
  }
  applying = true;
  // M9 review finding 4: the per-card Apply buttons share the busy state
  // (visually disabled while any apply is in flight - the Tuning setBusy
  // parity; clicks were already swallowed by the reentry guard).
  for (const b of chipApplyNodes.values()) b.disabled = true;
  if (applyBtn) {
    applyBtn.disabled = true;
    applyBtn.textContent = APPLY_BTN_BUSY_TEXT;
  }
  try {
    const deviceKey = live.devices.find(device => device.id === deviceId)?.deviceKey ?? live.caps?.deviceKey ?? undefined;
    const out = await api.graphicsApply(deviceId, payload, deviceKey);
    if (out.graphicsState) {
      graphicsState = out.graphicsState;
    }
    for (const [key, per] of Object.entries(out.perControl)) {
      if (per.ok) {
        (applied as Record<string, unknown>)[key] = (payload as Record<string, unknown>)[key];
        if (!per.internal) toast('success', `${CONTROL_LABELS[key] ?? key} applied`, '');
      } else {
        // M17d (item 0b): the shared applyFailureText preference - the
        // per-control message wins, the errorCode mapping is the fallback.
        toast('error', `${CONTROL_LABELS[key] ?? key} failed`, applyFailureText(per, key));
      }
    }
    // B3 (B-D5): an unavailable read-back carries no driver values - skipping
    // refreshAll keeps the dirty/Apply computation away from it entirely; the
    // single choke point below renders the banner instead.
    if (!graphicsUnavailable(graphicsState)) refreshAll();
    // Chips alone are not enough: the visible selectors and read-outs are
    // built from `graphicsState`, so re-render them from the apply's fresh
    // read-back instead of waiting for a later store push or tab refresh.
    if (graphicsView === 'settings' && viewContainer?.isConnected) {
      renderCards(viewContainer, ctx);
    }
  } catch (err) {
    // M2C-C: a declined/denied UAC prompt surfaces here with the honest
    // message (Apply requires administrator approval).
    const msg = err instanceof Error ? err.message : String(err);
    if (msg.includes('administrator approval') || msg.includes('Administrator approval')) {
      toast('error', 'Apply requires administrator approval', msg);
    } else {
      toast('error', 'Apply failed', msg);
    }
  } finally {
    applying = false;
    for (const b of chipApplyNodes.values()) b.disabled = false;
    if (applyBtn) {
      applyBtn.disabled = false;
      applyBtn.textContent = APPLY_BTN_TEXT;
    }
    updateFloating();
  }
}

/** M10b: the per-card display apply - the SAME display:apply channel with
 *  the single key (the payload holds that control alone). The chip machine
 *  gates the send (an unsupported control is never dirty - the M8 S1
 *  lesson); the FRESH read-back envelope refreshes the display state; the
 *  scaling success carries the honest modeset-flash warning, surfaced via
 *  the apply-result toast. NO OC waiver anywhere in the flow. */
function displayPayloadForControl(only: string, display: DisplayState['displays'][number]): DisplaySettings | null {
  let payload: DisplaySettings = {};
  if (only === 'scalingMode') {
    const appliedScalingView = (displayApplied as Record<string, unknown>).scalingMode;
    const gpuPreferenceAlreadyApplied = displayScalingViewDraft === 'gpu-scaling'
      && appliedScalingView === 'gpu-scaling'
      && (displayApplied as Record<string, unknown>).displayScalingMethod === displayScalingMethodDraft;
    const scalingViewBaselineDirty = appliedScalingView !== undefined && displayScalingViewDraft !== appliedScalingView;
    if ((displayScalingViewDraft !== scalingViewOf(display) || scalingViewBaselineDirty) && !gpuPreferenceAlreadyApplied) {
      const raw = rawScalingForView(display, displayScalingViewDraft);
      payload = { scalingMode: raw };
      if (displayScalingViewDraft === 'gpu-scaling') {
        payload.scalingMode = displayScalingMethodDraft as DisplaySettings['scalingMode'];
        // Keep the IGS method identity alongside the raw IGCL flag. The
        // backend uses this explicit alias to keep the raw and user-facing
        // GPU method selections coupled in one output-scaling transaction.
        payload.displayScalingMethod = displayScalingMethodDraft as DisplaySettings['displayScalingMethod'];
      } else if (displayScalingViewDraft === 'display-scaling') {
        payload.scalingMode = raw;
      } else {
        payload.scalingMethod = {
          enabled: true,
          method: displayScalingMethodDraft as NonNullable<DisplaySettings['scalingMethod']>['method'],
        };
      }
      // Retro is a separate adapter-level scaler. Leaving it requires the
      // explicit disable pair to be sent together with the new ordinary mode;
      // otherwise the backend quite correctly keeps Retro enabled.
      if (displayScalingViewDraft !== 'retro-scaling' && display.scalingMethod?.value?.enabled === true) {
        payload.scalingMethod = {
          enabled: false,
          method: display.scalingMethod.value.method ?? 'integer',
        };
      }
      if (payload.scalingMode === 'custom') payload.scalingCustom = customScalingOf(display);
    }
  } else if (only === 'displayScalingMethod') {
    const view = displayScalingViewDraft;
    const customDirty = view === 'display-scaling' && displayScalingMethodDraft === 'custom'
      && !sameCustomScaling(displayDraft.scalingCustom, customScalingOf(display));
    const appliedScalingView = (displayApplied as Record<string, unknown>).scalingMode;
    const appliedScalingMethod = (displayApplied as Record<string, unknown>).displayScalingMethod;
    const gpuPreferenceAlreadyApplied = view === 'gpu-scaling'
      && appliedScalingView === 'gpu-scaling'
      && appliedScalingMethod === displayScalingMethodDraft;
    const scalingMethodBaselineDirty = appliedScalingView !== undefined
      && (view !== appliedScalingView || (view === 'gpu-scaling' && displayScalingMethodDraft !== appliedScalingMethod));
    if ((displayScalingMethodDraft !== scalingMethodViewOf(display) || customDirty || scalingMethodBaselineDirty) && !gpuPreferenceAlreadyApplied) {
      payload = {};
      if (view === 'gpu-scaling') {
        payload.scalingMode = displayScalingMethodDraft as DisplaySettings['scalingMode'];
        payload.displayScalingMethod = displayScalingMethodDraft as DisplaySettings['displayScalingMethod'];
      } else if (view === 'retro-scaling') {
        payload.scalingMode = rawScalingForView(display, view);
        payload.scalingMethod = {
          enabled: true,
          method: displayScalingMethodDraft as NonNullable<DisplaySettings['scalingMethod']>['method'],
        };
      } else if (displayScalingMethodDraft === 'custom') {
        payload.scalingMode = 'custom';
        payload.scalingCustom = displayDraft.scalingCustom ?? { ...customScalingOf(display), hardwareModeSet: true };
      } else {
        payload.scalingMode = 'identity';
      }
      if (view !== 'retro-scaling' && display.scalingMethod?.value?.enabled === true) {
        payload.scalingMethod = {
          enabled: false,
          method: display.scalingMethod.value.method ?? 'integer',
        };
      }
    }
  } else if (only === 'arcSyncRange') {
    // The row gate is the same one that disables the editors: a gated control
    // never carries a payload, even if a stale draft says otherwise.
    if (!arcSyncRangeInvalid && arcSyncRangeDisabledReason(display) === null
      && isDisplayControlDirtyVsAppliedPure('arcSyncRange', displayDraft, display, displayApplied)) {
      payload = { arcSyncRange: displayDraft.arcSyncRange ?? null };
    }
  } else if (isDisplayControlDirtyVsAppliedPure(only, displayDraft, display, displayApplied)) {
    let value = (displayDraft as Record<string, unknown>)[only];
    if (DISPLAY_COLOR_KEYS.includes(only as DisplayColorKey)) {
      const range = display.supportedOptions.colorRanges?.[only];
      if (range && typeof value === 'number') value = snapDisplayColorValue(value, range);
    }
    payload = { [only]: value } as unknown as DisplaySettings;
  }
  return Object.keys(payload).length > 0 ? payload : null;
}

async function applyDisplay(ctx: PageContext, only: string) {
  if (applying) {
    // A mode change rebuilds the method selector immediately. If the user
    // chooses a method before the first IPC round-trip finishes, keep the
    // latest complete intent instead of dropping it on the busy guard.
    queuedDisplayApply = { ctx, only };
    return;
  }
  const live = ctx.store.get();
  const deviceId = displayDeviceId;
  const display = selectedDisplay();
  if (deviceId === null || !display || !displayState) return;
  const payload: DisplaySettings = {};
  if (only === 'all') {
    for (const key of DISPLAY_APPLY_KEYS) {
      const part = displayPayloadForControl(key, display);
      if (part) Object.assign(payload, part);
    }
  } else {
    Object.assign(payload, displayPayloadForControl(only, display) ?? {});
  }
  if (DISPLAY_COLOR_KEYS.some((key) => Object.prototype.hasOwnProperty.call(payload, key)
    && display[key as DisplayColorKey]?.source === 'igcl-managed-color'
    && display[key as DisplayColorKey]?.lastSent !== true)) {
    payload.replaceExistingColorSettings = true;
  }
  if (!validateDisplaySettings(payload, display)) {
    toast('error', 'Apply aborted', 'The display payload failed validation - this is a bug.');
    return;
  }
  if (Object.keys(payload).length === 0) return;
  // Keep the submitted managed-color intent separate from any slider edits
  // made while the IPC request is in flight.
  const submittedColorValues = Object.fromEntries(DISPLAY_COLOR_KEYS
    .filter((key) => Object.prototype.hasOwnProperty.call(payload, key))
    .map((key) => [key, (payload as Record<string, unknown>)[key]])) as Partial<Record<DisplayColorKey, number>>;
  // M2C-C: a non-elevated product app delegates the apply to the elevated
  // self-worker (one UAC prompt) - explain BEFORE the prompt. The elevation
  // toast pattern is kept; there is NO OC waiver anywhere in this flow.
  if (live.workerApply && !live.elevated) {
    toast('info', 'Administrator approval needed', ELEVATION_TOAST_TEXT);
  }
  applying = true;
  displayApplyPending = true;
  for (const b of chipApplyNodes.values()) b.disabled = true;
  const displayPicker = displayPickerHost?.querySelector<HTMLElement>('[data-display-picker]') as DropdownElement | null;
  if (displayPicker) displayPicker.disabled = true;
  const displayViewControl = graphicsViewControl;
  displayViewControl?.setDisabled(true);
  if (only === 'scalingMode' || only === 'displayScalingMethod' || only === 'all') {
    selectNodes.get('scalingMode')?.setAttribute('disabled', 'true');
    selectNodes.get('displayScalingMethod')?.setAttribute('disabled', 'true');
  }
  updateDisplayFloating();
  const scalingDraftRevisionAtStart = displayScalingDraftRevision;
  const applyRenderGeneration = renderGeneration;
  const applyDisplayKey = display.displayKey;
  try {
    const deviceKey = displayState.deviceKey ?? live.devices.find((d) => d.id === deviceId)?.deviceKey ?? null;
    if (!deviceKey || !display.displayKey || display.identityVerified !== true) {
      toast('error', 'Display apply unavailable', 'This display does not have a verified physical identity. Refresh the Display view before applying settings.');
      return;
    }
    const out = await api.displayApply(deviceId, { deviceKey, displayKey: display.displayKey, patch: payload });
    if (renderGeneration !== applyRenderGeneration
      || displayDeviceId !== deviceId
      || selectedDisplayKey !== applyDisplayKey) return;
    if (out.displayState) {
      displayState = out.displayState;
    }
    const freshDisplay = selectedDisplay();
    for (const [key, per] of Object.entries(out.perControl)) {
      if (per.ok) {
        if (freshDisplay && (key === 'scalingMode' || key === 'displayScalingMethod' || DISPLAY_APPLY_KEYS.includes(key))) {
          const readBackKey = key === 'scalingMode' ? 'scalingMode' : key === 'displayScalingMethod' ? 'displayScalingMethod' : key;
          const readBack = readBackKey === 'scalingMode' ? scalingViewOf(freshDisplay)
            : readBackKey === 'displayScalingMethod' ? scalingMethodViewOf(freshDisplay)
              : DISPLAY_COLOR_KEYS.includes(readBackKey) ? displaySettingValue(freshDisplay, readBackKey)
                : displayDriverValue(freshDisplay, readBackKey);
          (displayApplied as Record<string, unknown>)[key] = readBack;
          if (DISPLAY_COLOR_KEYS.includes(key) && typeof readBack === 'number'
            && Object.prototype.hasOwnProperty.call(submittedColorValues, key)
            && Object.is((displayDraft as Record<string, unknown>)[key], submittedColorValues[key as DisplayColorKey])) {
            // Only normalize the visible editor when it still represents the
            // submitted request. A newer edit stays in the draft and remains
            // dirty against this newly accepted baseline.
            (displayDraft as Record<string, unknown>)[key] = readBack;
          } else if (key === 'wireFormat' && readBack && typeof readBack === 'object') {
            displayDraft.wireFormat = readBack as DisplaySettings['wireFormat'];
          } else if (key === 'arcSyncRange') {
            // Keep the draft equal to the value that actually landed. Clearing
            // it made the NEXT Apply send `null` (restore defaults), which is
            // why a second click jumped to Intel's 90-180 window.
            const per = out.perControl.arcSyncRange as unknown as Record<string, unknown> | undefined;
            const minHz = Number(per?.readBackMinHz ?? per?.requestedMinHz);
            const maxHz = Number(per?.readBackMaxHz ?? per?.requestedMaxHz);
            const landed = Number.isFinite(minHz) && Number.isFinite(maxHz)
              ? { minHz, maxHz }
              : null;
            // The generic read-back is null unless the profile is `custom`;
            // use the apply evidence so the chip matches what actually landed.
            if (landed) (displayApplied as Record<string, unknown>).arcSyncRange = landed;
            displayDraft.arcSyncRange = landed;
          }
        } else {
          (displayApplied as Record<string, unknown>)[key] = (payload as Record<string, unknown>)[key];
        }
        if (!per.internal && per.verification === 'readback-unavailable') {
          toast('info', 'Color settings sent', per.message ?? 'The driver accepted the settings, but does not provide a live read-back.');
        } else if (!per.internal && per.igsPreferredSelectionApplied) {
          toast('success', `${CONTROL_LABELS[key] ?? key} applied`, per.message ?? 'The driver will use GPU Scaling when the output requires scaling.');
        } else if (!per.internal && (per.deferred || per.preferredOnly || per.preferenceAlreadyApplied)) {
          toast('info', `${CONTROL_LABELS[key] ?? key} preference ${per.preferenceAlreadyApplied ? 'already saved' : 'saved'}`, per.message
            ?? 'The driver will use GPU Scaling when the output requires scaling.');
        } else if (!per.internal) {
          toast('success', `${CONTROL_LABELS[key] ?? key} applied`, '');
        }
        // The scaling card's honest display-flash note rides the apply result.
        if (per.warning && !per.internal) toast('warn', 'Screen flash expected', per.warning);
      } else {
        if (!per.internal) toast('error', `${CONTROL_LABELS[key] ?? key} failed`, per.message ?? errorMessage(per.errorCode, key));
      }
    }
    // A control that was sent but never reported must not look like a silent
    // success. This is the visible decline for a host whose apply path does
    // not implement the Arc Sync range step yet.
    if (Object.prototype.hasOwnProperty.call(payload, 'arcSyncRange')
      && out.perControl.arcSyncRange === undefined) {
      toast('error', 'Arc Sync range not applied',
        'The display apply response did not report an Arc Sync range result, so the custom refresh window was not written.');
    }
    // Scaling Mode and Scaling Method are one IGS three-way control in the
    // UI, but the native payload uses the raw coupled fields. Keep both chip
    // baselines synchronized after either half succeeds; otherwise the
    // method row can remain blue even though the fresh driver state matches.
    if (freshDisplay && (out.perControl.scalingMode?.ok || out.perControl.scalingMethod?.ok || out.perControl.displayScalingMethod?.ok)) {
      (displayApplied as Record<string, unknown>).scalingMode = scalingViewOf(freshDisplay);
      (displayApplied as Record<string, unknown>).displayScalingMethod = scalingMethodViewOf(freshDisplay);
      if (freshDisplay.scalingMethod?.value?.method) {
        displayApplied.scalingMethod = { enabled: freshDisplay.scalingMethod.value.enabled, method: freshDisplay.scalingMethod.value.method };
      } else {
        delete displayApplied.scalingMethod;
      }
    }
    const hasScalingReadback = out.perControl.scalingMode !== undefined
      || out.perControl.scalingMethod !== undefined
      || out.perControl.displayScalingMethod !== undefined;
    if (freshDisplay && hasScalingReadback) {
      // A second selector change may have arrived while the first modeset
      // was in flight. Keep that newer intent for the queued transaction;
      // only replace an unchanged draft with native read-back.
      const scalingDraftChangedWhileApplying = displayScalingDraftRevision !== scalingDraftRevisionAtStart;
      if (!scalingDraftChangedWhileApplying) {
        const scalingResult = out.perControl.scalingMode;
        const requestedGpuMethod = typeof payload.displayScalingMethod === 'string'
          ? payload.displayScalingMethod
          : (typeof payload.scalingMode === 'string' ? payload.scalingMode : null);
        const preserved = scalingResult?.ok === true
          && scalingResult.deferred === true
          && preserveDeferredGpuScalingSelection(freshDisplay, requestedGpuMethod);
        if (!preserved) syncDisplayScalingDraftFromReadback(freshDisplay);
      }
      if (graphicsView === 'display' && viewContainer?.isConnected) renderDisplayCards(viewContainer, ctx);
    }
    // The Arc Sync window is owned by the driver and read back by the native
    // apply. Re-render on success so the row's "Custom: ..." header follows the
    // fresh driver value instead of waiting for a manual tab refresh.
    if (freshDisplay && out.perControl.arcSyncRange?.ok === true
      && graphicsView === 'display' && viewContainer?.isConnected) {
      renderDisplayCards(viewContainer, ctx);
    }
    for (const key of DISPLAY_APPLY_KEYS) refreshDisplayChip(key);
    updateDisplayFloating();
  } catch (err) {
    const msg = err instanceof Error ? err.message : String(err);
    if (msg.includes('administrator approval') || msg.includes('Administrator approval')) {
      toast('error', 'Apply requires administrator approval', msg);
    } else {
      toast('error', 'Apply failed', msg);
    }
  } finally {
    // A route/view/device switch resets page state. An old IPC completion
    // must not clear the new page's busy state or manipulate its controls.
    if (renderGeneration === applyRenderGeneration) {
      applying = false;
      displayApplyPending = false;
      for (const b of chipApplyNodes.values()) b.disabled = false;
      const picker = displayPickerHost?.querySelector<HTMLElement>('[data-display-picker]') as DropdownElement | null;
      if (picker) picker.disabled = false;
      displayViewControl?.setDisabled(false);
      selectNodes.get('scalingMode')?.removeAttribute('disabled');
      selectNodes.get('displayScalingMethod')?.removeAttribute('disabled');
      updateDisplayFloating();
      const queued = queuedDisplayApply;
      queuedDisplayApply = null;
      if (queued) setTimeout(() => requestDisplayApply(queued.ctx, queued.only), 0);
    }
  }
}

function requestDisplayApply(ctx: PageContext, only: string): void {
  if (applying) {
    queuedDisplayApply = { ctx, only };
    return;
  }
  void applyDisplay(ctx, only);
}
