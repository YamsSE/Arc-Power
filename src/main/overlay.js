// Arc Power - M5 software overlay (the MSI Afterburner / RTSS-style HUD).
//
// The overlay is a TRANSPARENT, frameless, always-on-top BrowserWindow that
// shows bold text over the screen/game. This module owns:
//   - the GEOMETRY: anchored to the PRIMARY display bounds; the position
//     setting (top-left STOCK / top-right / bottom-left / bottom-right)
//     with an 8px margin; the size = the base overlay size (~460x170 CSS px
//     at scale 1.0 - the stock RTSS-ish footprint) x the overlayScale;
//   - the VISIBILITY: shown when overlayEnabled (apply() drives it - the
//     enabled-driven show/hide); toggle() is the SHORTCUT flip - M7b (fix
//     5): gated on the enabled master (pressing it while the master is OFF
//     does NOTHING - no window change, no persist) and when the master is
//     ON it flips the SESSION visibility ONLY - overlayEnabled (persisted)
//     is written by NOTHING here: the Overlay-page toggle is its only
//     writer (profilesSettingsSave -> onOverlaySettings -> apply());
//   - getState() -> { exists, visible, bounds, position, scale, enabled,
//     hotkeyRegistered } - hotkeyRegistered is DERIVED LIVE from the
//     registration state the hotkey seam reports (main.js product path:
//     globalShortcut.register's return; ui-verify: the counting probe). A
//     failed register (CTRL+<letter> taken by another app) reads false and
//     the Overlay page shows the honest note;
//   - the LIFECYCLE rule (S2): the overlay NEVER keeps the app alive by
//     itself - the main window's closed event destroys it + unregisters the
//     hotkey (the pre-M5 exit behavior is preserved: closing the main
//     window with closeToTray OFF still quits the app), and will-quit
//     closes both.
//
// The window is created UNCONDITIONALLY on the product window path (HIDDEN
// when overlayEnabled is false - apply() shows it when the user enables it
// through the Overlay page; a lazy create would break the enable path).
// NEVER in headless/boot-apply/apply-profile modes; ui-verify creates it
// only under RID_MOCK_OVERLAY=1.

import { BrowserWindow, screen } from 'electron';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { applyWindowIconLifecycle, resolveWindowIconPath } from './window-icon.js';
import { TELEMETRY_POLL_MS_DEFAULT } from './telemetry/constants.js';

const __dirname = path.dirname(fileURLToPath(import.meta.url));

/** The base overlay size (CSS px at scale 1.0) - the stock RTSS-ish size.
 *  The renderer's HUD spans this width (the overlay.css rem sizes derive
 *  from the same 14px base font at scale 1.0); the ui-verify corner assert
 *  pins the resulting geometry live, so a drift fails the verify.
 *  M13: the height grew from 150 to 170 - the SIX stat lines (FPS, CPU,
 *  RAM, GPU, VRAM, API) + the frametime strip + the value line measure
 *  ~162 px and the base needs the headroom.
 *  M16 (amended 2026-08-11): the height stays 170 - the standalone Voltage
 *  row is GONE (the GPU voltage is a field INSIDE the GPU row now), so the
 *  M16 200px bump is rolled back. */
const OVERLAY_BASE_WIDTH = 460;
const OVERLAY_BASE_HEIGHT = 170;
// The hook-free renderer follows the compact 336px reference surface: a
// grouped telemetry stack, three-line FPS summary, and two chart cards.
// Keep this as the CSS-pixel contract at scale 1.0; the renderer's rem sizes
// and the native window geometry both scale from the same value.
const ARCPOWER_BASE_WIDTH = 336;
const ARCPOWER_BASE_HEIGHT = 426;
// The base height includes one GPU section with the default four visible GPU
// rows. Keep the per-section estimate in CSS pixels and scale it together
// with the rest of the window so enabling more telemetry cannot clip the HUD.
const ARCPOWER_GPU_SECTION_OVERHEAD = 24;
const ARCPOWER_GPU_ROW_HEIGHT = 21;
const ARCPOWER_DEFAULT_GPU_ROWS = 4;
const ARCPOWER_DEFAULT_CPU_ROWS = 3;
const ARCPOWER_DEFAULT_SUMMARY_ROWS = 5;
const ARCPOWER_GPU_ROW_STATS = [
  'gpu-util', 'gpu-temp', 'gpu-voltage', 'gpu-power', 'gpu-fan', 'gpu-vram', 'gpu-vram-temp',
];
const ARCPOWER_SUMMARY_STATS = ['fps-avg', 'fps-1pct-low', 'fps-01pct-low', 'fps-99pct', 'fps'];
/** The margin from the display edge (every corner). */
const OVERLAY_MARGIN = 8;

const OVERLAY_POSITIONS = ['top-left', 'top-right', 'bottom-left', 'bottom-right'];
const OVERLAY_SCALE_MIN = 0.5;
const OVERLAY_SCALE_MAX = 2.0;

// M6: the canonical overlay stat ids (the persisted-truth owner is
// profile-store.js; the renderer mirror is pure/overlay.ts - keep the
// three in lockstep like the positions).
// M7a: 'fps-1pct-low' + 'fps-99pct' (the 1% Low / 99% FPS row stats) ride
// the list right after the M12 AVG / 0.1% Low pair.
// M10a: 'api' (the foreground-window Graphics-API badge) rides AFTER
// 'fps-99pct' (the lockstep owner is profile-store.js; the renderer mirror
// is pure/overlay.ts). M13: the badge renders its OWN standalone row (the
// apiLine - the field left the FPS row).
// M12: 'fps-avg' + 'fps-01pct-low' ride right after 'fps' and
// 'memory-util' (the Memory row) joins after the CPU stats; 'gpu-vram'
// stays where it was - it now feeds the standalone VRAM row.
// M13: 'cpu-power' (the CPU wattage field) joins right after 'cpu-temp'.
// M16: 'gpu-voltage' (the GPU-row voltage field - the amended shape has NO
// standalone Voltage row) joins after 'gpu-clock'; 'gpu-mem-clock' LEFT the
// GPU row (it leads the VRAM row now) and 'gpu-vram-temp' (the VRAM row's
// trailing field) closes the GPU stats.
const OVERLAY_STAT_IDS = [
  'fps', 'fps-avg', 'fps-01pct-low', 'fps-1pct-low', 'fps-99pct', 'api', 'cpu-util', 'cpu-clock', 'cpu-temp', 'cpu-power',
  'memory-util', 'gpu-util', 'gpu-clock', 'gpu-voltage',
  'gpu-temp', 'gpu-power', 'gpu-fan', 'gpu-mem-clock', 'gpu-vram', 'gpu-vram-temp', 'frametime',
];
// M17g (the user's stock overlay settings): the DEFAULT overlayStats set -
// the user's 11 ON / the others OFF (the same default the store +
// renderer/pure/overlay.ts carry - keep the three in lockstep). The
// normalize's absent/garbage fallback (the store always normalizes, so
// this fires only for direct callers without a stats field).
const OVERLAY_STATS_DEFAULT = [
  'fps', 'api', 'cpu-util', 'cpu-temp', 'cpu-power',
  'memory-util', 'gpu-util', 'gpu-temp', 'gpu-power', 'gpu-vram', 'frametime',
];
// M6: the stock overlay text color (white - the M5 pre-color default).
const OVERLAY_COLOR_DEFAULT = '#ffffff';
// M7b: the overlay background box - black at 0.5 opacity (the defaults
// when absent/garbage; the renderer mirror lives in pure/overlay.ts).
const OVERLAY_BG_COLOR_DEFAULT = '#000000';
const OVERLAY_BG_OPACITY_DEFAULT = 0.5;
// M24: the overlay THEME ids (the persisted-truth owner is profile-store.js;
// the renderer mirror is pure/overlay.ts - keep the three in lockstep).
// 'arc' is the PRODUCT default (the Intel-Arc harness redesign; 'classic'
// stays one click away via the Overlay Settings Theme row).
const OVERLAY_THEMES = ['classic', 'arc'];
const OVERLAY_THEME_DEFAULT = 'arc';
const OVERLAY_RENDERERS = ['rtss', 'arcpower'];

/**
 * Normalize a raw settings object into the overlay's applied shape (the
 * defaults fill absent/garbage fields - the same absent-field mechanism as
 * the store).
 * @param {object} raw
 */
function normalizeSettings(raw = {}) {
  const position = typeof raw.position === 'string' && OVERLAY_POSITIONS.includes(raw.position)
    ? raw.position
    : 'top-left';
  const scale = typeof raw.scale === 'number' && Number.isFinite(raw.scale)
    ? Math.min(OVERLAY_SCALE_MAX, Math.max(OVERLAY_SCALE_MIN, raw.scale))
    : 1.0;
  const hotkeyLetter = typeof raw.hotkeyLetter === 'string'
    && (raw.hotkeyLetter === 'None' || /^[A-Za-z]$/.test(raw.hotkeyLetter) || /^(?:Control|Alt|Shift)(?:\+(?:Control|Alt|Shift)){0,2}\+(?:[A-Za-z0-9]|F(?:[1-9]|1[0-9]|2[0-4]))$/i.test(raw.hotkeyLetter))
    ? (/^[A-Za-z]$/.test(raw.hotkeyLetter) ? `Control+${raw.hotkeyLetter.toUpperCase()}` : raw.hotkeyLetter)
    : 'Control+O';
  // 'capframex' is the legacy persisted Arc Power Overlay id; normalize it so
  // a settings.json written before the rename never falls back to RTSS.
  const renderer = raw.renderer === 'capframex'
    ? 'arcpower'
    : OVERLAY_RENDERERS.includes(raw.renderer) ? raw.renderer : 'rtss';
  // M6: the text color (a /^#[0-9a-fA-F]{6}$/ hex - the stock white
  // default) + the enabled stats (known ids, deduped; absent/garbage ->
  // the DEFAULT set - M17g: the user's 11 ON / the others OFF, the same
  // default the store + the renderer pure mirror carry). M16 (B1): this
  // normalize is the FILTER-only mirror - the persisted one-time upgrade of
  // old lists (the M15 -> M16 stat ids) runs in the store's v2 -> v3
  // migration, so a stat the user just unchecked is never resurrected here.
  const color = typeof raw.color === 'string' && /^#[0-9a-fA-F]{6}$/.test(raw.color)
    ? raw.color
    : OVERLAY_COLOR_DEFAULT;
  const labelColor = typeof raw.labelColor === 'string' && /^#[0-9a-fA-F]{6}$/.test(raw.labelColor) ? raw.labelColor : color;
  const valueColor = typeof raw.valueColor === 'string' && /^#[0-9a-fA-F]{6}$/.test(raw.valueColor) ? raw.valueColor : color;
  // M7b: the background box - enabled off / black / 0.5 opacity when
  // absent or garbage (the same absent-field mechanism).
  const bgColor = typeof raw.overlayBgColor === 'string' && /^#[0-9a-fA-F]{6}$/.test(raw.overlayBgColor)
    ? raw.overlayBgColor
    : OVERLAY_BG_COLOR_DEFAULT;
  const bgOpacity = typeof raw.overlayBgOpacity === 'number' && Number.isFinite(raw.overlayBgOpacity)
    ? Math.min(1, Math.max(0, raw.overlayBgOpacity))
    : OVERLAY_BG_OPACITY_DEFAULT;
  let stats = OVERLAY_STATS_DEFAULT;
  if (Array.isArray(raw.stats)) {
    const seen = new Set();
    stats = [];
    for (const id of raw.stats) {
      if (typeof id === 'string' && OVERLAY_STAT_IDS.includes(id) && !seen.has(id)) {
        seen.add(id);
        stats.push(id);
      }
    }
  }
  const deviceKeys = Array.isArray(raw.deviceKeys)
    ? [...new Set(raw.deviceKeys.filter((key) => typeof key === 'string' && key.length > 0 && key.length <= 256))]
    : null;
  // Layout v2: the selected layout's rows ride the same push. This is the
  // final gate - the renderer's row plan tolerates garbage, but the payload
  // should carry only normalized rows (ids/stats/align/gap/offset).
  const rows = Array.isArray(raw.rows) ? normalizeRows(raw.rows) : null;
  return {
    enabled: raw.enabled === true,
    renderer,
    // ui-verify intentionally exercises the software window even though the
    // persisted provider default remains RTSS. This transient flag never
    // leaves the overlay payload and is not a user setting.
    softwareRenderer: raw.softwareRenderer === true,
    position,
    scale,
    hotkeyLetter,
    color,
    labelColor,
    valueColor,
    temperatureUnit: (raw.temperatureUnit ?? raw.overlayTemperatureUnit) === 'F' ? 'F' : 'C',
    deviceKeys,
    stats,
    overlayBgEnabled: raw.overlayBgEnabled === true,
    overlayBgColor: bgColor,
    overlayBgOpacity: bgOpacity,
    // M17b: the chip-name row labels - off when absent/garbage (the stock
    // 'CPU '/'GPU ' prefixes; the payload carries the flag so the overlay
    // renderer can fetch + apply the chip names).
    overlayChipNames: raw.overlayChipNames === true,
    // M17e: the overlay polling-rate - clamped to the 100-2000 ms range,
    // the shared 600 ms default when absent/garbage (same value as
    // ipc-core's startTelemetry and the store; the payload carries it so the
    // renderer/verify know the cadence - the cadence itself is owned by
    // ipc-core's startTelemetry + the live restart).
    overlayPollMs: typeof raw.overlayPollMs === 'number'
      && Number.isFinite(raw.overlayPollMs)
      ? Math.min(2000, Math.max(100, Math.round(raw.overlayPollMs)))
      : TELEMETRY_POLL_MS_DEFAULT,
    // M24: the overlay theme - 'arc' when absent/garbage (the redesign IS
    // the product default; 'classic' stays one click away). The payload
    // carries the theme so the renderer applies it from the push (the
    // single-source-of-truth rule).
    theme: OVERLAY_THEMES.includes(raw.theme) ? raw.theme : OVERLAY_THEME_DEFAULT,
    rows,
  };
}

/** Normalize the v2 rows pushed with the settings (the HUD keeps the flat
 *  stack when this returns null). */
function normalizeRows(value) {
  const rows = [];
  for (const item of value.slice(0, 12)) {
    if (!item || typeof item !== 'object' || Array.isArray(item)) continue;
    const stats = Array.isArray(item.stats)
      ? [...new Set(item.stats.filter((id) => typeof id === 'string' && OVERLAY_STAT_IDS.includes(id)))].slice(0, 32)
      : [];
    const offset = item.offset && typeof item.offset === 'object' && !Array.isArray(item.offset) ? item.offset : null;
    const clamp = (n, min, max) => (typeof n === 'number' && Number.isFinite(n) ? Math.min(max, Math.max(min, n)) : 0);
    rows.push({
      id: typeof item.id === 'string' && item.id ? item.id : 'row' + (rows.length + 1),
      stats,
      align: item.align === 'center' || item.align === 'right' ? item.align : 'left',
      gap: clamp(item.gap, 0, 64),
      offset: { x: clamp(offset?.x, -2048, 2048), y: clamp(offset?.y, -2048, 2048) },
    });
  }
  return rows;
}

/**
 * Create the overlay window.
 * @param {{
 *   getOverlaySettings: () => object,   // the CURRENT persisted settings
 *                                       // (main.js: store.loadSettingsSync)
 *   deferBuild?: boolean,               // do not create Chromium content for
 *                                       // an inactive provider on product boot
 * }} deps
 * @returns {{
 *   getWindow: () => import('electron').BrowserWindow | null,
 *   getState: () => { exists: boolean, visible: boolean, bounds: object | null, position: string, scale: number, enabled: boolean, hotkeyRegistered: boolean },
 *   apply: (settings: object, options?: { preserveVisibility?: boolean }) => void,
 *                                        // idempotent geometry + visibility
 *                                        // application (boot + every change)
 *   toggle: () => Promise<void>,         // the SHORTCUT flip - gated on the
 *                                        // enabled master; never persists
 *   setHotkeyRegistered: (flag: boolean) => void,  // the hotkey seam's live flag
 *   destroy: () => void,
 * }}
 */
export function createOverlayWindow({ getOverlaySettings, deferBuild = false, createWindow = (options) => new BrowserWindow(options) }) {
  let win = null;
  let visible = false;
  let hotkeyRegistered = false;
  // M24 (user): the overlay must NOT show on boot  -  only when the shortcut
  // is pressed. The first apply() is the boot apply: it applies geometry +
  // pushes settings but does NOT show the window. Subsequent applies
  // (Settings toggle) show/hide normally.
  let bootApply = true;
  // The applied settings (the single source the geometry + the pushed
  // 'overlay:settings' payload both derive from - M7: the push and the
  // resize are applied together, never a race).
  let applied = normalizeSettings(getOverlaySettings());
  let measuredDeviceCount = 1;
  let hasMeasuredDeviceCount = false;

  const build = () => {
    if (win && !win.isDestroyed()) return win;
    const { bounds } = screen.getPrimaryDisplay();
    const size = sizeFor(applied.scale);
    win = createWindow({
      width: size.width,
      height: size.height,
      x: xFor(applied.position, bounds, size.width),
      y: yFor(applied.position, bounds, size.height),
      icon: resolveWindowIconPath(),
      // Transparent + frameless + no shadow: the text floats directly on
      // the screen - no window chrome, no boxes.
      transparent: true,
      frame: false,
      skipTaskbar: true,
      focusable: false,
      resizable: false,
      hasShadow: false,
      // Created hidden - the visibility is applied by apply() (the
      // hotkey-enable path must work before the user ever enables it).
      show: false,
      webPreferences: {
        contextIsolation: true,
        sandbox: true,
        nodeIntegration: false,
        preload: path.join(__dirname, '..', 'preload.cjs'),
        // The overlay is an always-on-top HUD: Chromium must never throttle
        // its timers (the 1 s fps poll + the frametime series) when the
        // window is treated as background/occluded - a throttled page would
        // freeze the FPS line and the graph.
        backgroundThrottling: false,
      },
    });
    applyWindowIconLifecycle(win);
    // The always-on-top level 'screen-saver' (above normal windows + the
    // taskbar edge cases); the overlay never takes focus or mouse input.
    win.setAlwaysOnTop(true, 'screen-saver');
    win.setIgnoreMouseEvents(true);
    // M16 (the always-on-top investigation): Windows DWM does not guarantee
    // a topmost window stays above every windowed/borderless program - a
    // game can re-raise itself above the overlay (SetWindowPos z-order
    // fights are common with borderless fullscreen; exclusive fullscreen
    // still bypasses the desktop entirely - the documented limit). The
    // mitigation: REASSERT the topmost flag periodically + on show, so the
    // overlay climbs back over any window that jumped it. The reassert is
    // cheap (a no-op SetWindowPos when nothing changed) and only runs while
    // the overlay is visible.
    const reassertTopmost = () => {
      if (win && !win.isDestroyed() && win.isVisible()) {
        try {
          win.setAlwaysOnTop(true, 'screen-saver');
        } catch {
          // a destroyed mid-tick window must never throw through the timer
        }
      }
    };
    const topmostTimer = setInterval(reassertTopmost, 3000);
    win.on('closed', () => clearInterval(topmostTimer));
    win.webContents.on('console-message', (event) => {
      // Electron >= 30: the event object carries { level, message, ... }.
      const level = typeof event.level === 'number' ? event.level : 0;
      const message = typeof event.message === 'string' ? event.message : '';
      if (level >= 2) console.error(`[overlay] ${message}`);
    });
    // F3: the INITIAL 'overlay:settings' push fires right after
    // did-finish-load so the scale applies at boot (the push otherwise
    // fires only on CHANGE - the renderer would never learn the initial
    // scale). The renderer registers its listener SYNCHRONOUSLY at script
    // top, so this push is never missed.
    win.webContents.on('did-finish-load', () => {
      if (win && !win.isDestroyed()) win.webContents.send('overlay:settings', payload());
    });
    win.loadFile(path.join(__dirname, '..', 'renderer', 'overlay.html'));
    return win;
  };
  const sizeFor = (scale) => {
    // M36: each monitored secondary GPU adds a GPU + VRAM pair. Persisted
    // keys are only a bootstrap hint: stale keys can survive a driver reset
    // and must never keep the window taller after the renderer reports the
    // live inventory count.
    const configuredCount = Array.isArray(applied.deviceKeys)
      ? applied.deviceKeys.length
      : 1;
    const deviceCount = hasMeasuredDeviceCount
      ? measuredDeviceCount
      : Math.max(1, configuredCount);
    const secondaryCount = Math.max(0, deviceCount - 1);
    const arcpower = applied.renderer === 'arcpower';
    const arcpowerGpuRows = ARCPOWER_GPU_ROW_STATS.reduce(
      (count, statId) => count + (applied.stats.includes(statId) ? 1 : 0),
      0,
    );
    const arcpowerGpuTitleRows = (applied.stats.includes('gpu-clock') || applied.stats.includes('gpu-mem-clock')) ? 1 : 0;
    const arcpowerGpuSectionHeight = ARCPOWER_GPU_SECTION_OVERHEAD
      + (arcpowerGpuRows + arcpowerGpuTitleRows) * ARCPOWER_GPU_ROW_HEIGHT;
    const arcpowerDefaultGpuSectionHeight = ARCPOWER_GPU_SECTION_OVERHEAD
      + ARCPOWER_DEFAULT_GPU_ROWS * ARCPOWER_GPU_ROW_HEIGHT;
    const arcpowerCpuRows = (applied.stats.includes('cpu-clock') ? 1 : 0)
      + (applied.stats.includes('cpu-util') ? 1 : 0)
      + (applied.stats.includes('cpu-power') || applied.stats.includes('cpu-temp') ? 1 : 0);
    const arcpowerCpuHeight = ARCPOWER_GPU_SECTION_OVERHEAD
      + arcpowerCpuRows * ARCPOWER_GPU_ROW_HEIGHT;
    const arcpowerDefaultCpuHeight = ARCPOWER_GPU_SECTION_OVERHEAD
      + ARCPOWER_DEFAULT_CPU_ROWS * ARCPOWER_GPU_ROW_HEIGHT;
    const arcpowerSummaryRows = ARCPOWER_SUMMARY_STATS.reduce(
      (count, statId) => count + (applied.stats.includes(statId) ? 1 : 0),
      0,
    );
    const arcpowerApiRows = applied.stats.includes('api') ? 1 : 0;
    return {
      width: Math.round((arcpower ? ARCPOWER_BASE_WIDTH : OVERLAY_BASE_WIDTH) * scale),
      height: Math.round((arcpower
        ? ARCPOWER_BASE_HEIGHT
          + Math.max(0, arcpowerGpuSectionHeight - arcpowerDefaultGpuSectionHeight)
          + Math.max(0, arcpowerCpuHeight - arcpowerDefaultCpuHeight)
          + Math.max(0, arcpowerSummaryRows - ARCPOWER_DEFAULT_SUMMARY_ROWS) * ARCPOWER_GPU_ROW_HEIGHT
          + arcpowerApiRows * ARCPOWER_GPU_ROW_HEIGHT
          + secondaryCount * arcpowerGpuSectionHeight
        : OVERLAY_BASE_HEIGHT + secondaryCount * 28) * scale),
    };
  };

  const xFor = (position, bounds, width) => (
    position === 'top-right' || position === 'bottom-right'
      ? bounds.x + bounds.width - width - OVERLAY_MARGIN
      : bounds.x + OVERLAY_MARGIN
  );

  const yFor = (position, bounds, height) => (
    position === 'bottom-left' || position === 'bottom-right'
      ? bounds.y + bounds.height - height - OVERLAY_MARGIN
      : bounds.y + OVERLAY_MARGIN
  );

  /** The payload pushed to the overlay renderer (the scale source of truth). */
  const payload = () => ({
    enabled: applied.enabled,
    renderer: applied.renderer,
    softwareRenderer: applied.softwareRenderer,
    position: applied.position,
    scale: applied.scale,
    hotkeyLetter: applied.hotkeyLetter,
    // M6: the color + the stats ride the same push - the renderer applies
    // them via CSSOM on every settings push (a color/stats change must
    // re-render the HUD immediately, not on the next telemetry tick).
    color: applied.color,
    labelColor: applied.labelColor,
    valueColor: applied.valueColor,
    temperatureUnit: applied.temperatureUnit,
    stats: applied.stats,
    deviceKeys: applied.deviceKeys,
    // M7b: the background box rides the same push - without the three
    // fields the renderer would always apply the defaults and the box
    // would never appear (the main.js applyOverlaySettings MUST forward
    // them - plan-review F2).
    overlayBgEnabled: applied.overlayBgEnabled,
    overlayBgColor: applied.overlayBgColor,
    overlayBgOpacity: applied.overlayBgOpacity,
    // M17b: the chip-name row labels ride the same push - without the flag
    // the renderer would never know when to apply the chip names (the
    // main.js applyOverlaySettings MUST forward it - the overlay.js
    // normalize is the final gate).
    overlayChipNames: applied.overlayChipNames,
    // M17e: the polling-rate rides the same push (the main.js forwarding +
    // the normalize clamp are the final gates for garbage).
    overlayPollMs: applied.overlayPollMs,
    // M24: the theme rides the same push - without it the renderer would
    // never know when to flip the arc harness / the classic HUD (the
    // main.js applyOverlaySettings MUST forward it; the normalize is the
    // final gate).
    theme: applied.theme,
    // Layout v2: the selected layout's row plan (null keeps the flat stack).
    rows: applied.rows,
  });

  return {
    getWindow: () => (win && !win.isDestroyed() ? win : null),

    getState() {
      const alive = win && !win.isDestroyed();
      return {
        exists: !!alive,
        visible: alive ? win.isVisible() : false,
        bounds: alive ? win.getBounds() : null,
        position: applied.position,
        scale: applied.scale,
        enabled: applied.enabled,
        // M1: derived LIVE from the hotkey seam's current flag - a
        // mid-session re-register failure must surface immediately (the
        // Overlay page re-queries get-state on every render).
        hotkeyRegistered,
      };
    },
    resize(deviceCount) {
      if (!Number.isInteger(deviceCount) || deviceCount < 1) return;
      measuredDeviceCount = Math.min(32, deviceCount);
      hasMeasuredDeviceCount = true;
      if (!win || win.isDestroyed()) return;
      const { bounds } = screen.getPrimaryDisplay();
      const size = sizeFor(applied.scale);
      win.setBounds({
        x: xFor(applied.position, bounds, size.width),
        y: yFor(applied.position, bounds, size.height),
        width: size.width,
        height: size.height,
      });
    },

    /**
     * Idempotently apply the geometry + visibility from the given settings
     * (boot + every settings change). The resize and the push to the
     * renderer happen TOGETHER (M7) - the renderer re-renders against the
     * SAME pushed scale the window was resized with (no race, no clipping).
     */
    apply(rawSettings, { preserveVisibility = false } = {}) {
      applied = normalizeSettings(rawSettings);
      // Keep the product's Chromium HUD absent until the user invokes the
      // shortcut. The settings envelope is still retained in this handle so
      // the first shortcut can build the window with the latest geometry and
      // provider state. ui-verify and direct callers retain the historical
      // eager-build behavior by leaving deferBuild at its default false.
      const shouldBuild = !deferBuild;
      if (!win && shouldBuild) build();
      if (!win && bootApply) {
        // The initial settings envelope has been consumed even when no
        // window was needed.  A later user enable must be treated as a live
        // settings change and show the newly created software HUD.
        bootApply = false;
      }
      if (win && !win.isDestroyed()) {
        const { bounds } = screen.getPrimaryDisplay();
        const size = sizeFor(applied.scale);
        win.setBounds({
          x: xFor(applied.position, bounds, size.width),
          y: yFor(applied.position, bounds, size.height),
          width: size.width,
          height: size.height,
        });
        // M24 (user): the first apply() is the boot apply  -  apply geometry
        // + push settings but do NOT show the window. The hotkey still works
        // (toggle() checks applied.enabled, not visible). Subsequent applies
        // (Settings toggle) show/hide normally.
        if (preserveVisibility) {
          // Geometry/content changes must not turn a shortcut-hidden HUD
          // back on. The master overlayEnabled change is the only settings
          // reaction that owns session visibility.
        } else if (bootApply) {
          bootApply = false;
        } else if (applied.enabled) {
          if (!win.isVisible()) win.show();
          // M16: reassert the topmost state right after a show - a
          // show() can land the window under a program that raised itself
          // while the overlay was hidden.
          try {
            win.setAlwaysOnTop(true, 'screen-saver');
          } catch {
            // never throw through the apply path
          }
          visible = true;
        } else {
          if (win.isVisible()) win.hide();
          visible = false;
        }
        win.webContents.send('overlay:settings', payload());
      }
    },

    /**
     * M7b (fix 5): the SHORTCUT toggle - the hotkey + the 'overlay:toggle'
     * channel both end here. overlayEnabled (persisted) is the MASTER
     * switch, set ONLY by the Overlay-page toggle (profilesSettingsSave ->
     * onOverlaySettings -> apply()). When the master is OFF the shortcut
     * does NOTHING (no window change, no persist - the pre-fix behavior
     * showed the overlay + flipped the persisted state); when ON it flips
     * the SESSION visibility only - it NEVER writes overlayEnabled (the
     * persisted master stays; a reboot shows the overlay again when it is
     * enabled). apply() is the only path that shows/hides on the master.
     */
    async toggle() {
      if (!applied.enabled) return;
      // Product startup deliberately keeps the software HUD out of the
      // process tree. The shortcut is the explicit demand signal that is
      // allowed to create it.
      if (!win || win.isDestroyed()) {
        build();
        visible = true;
        win.show();
        try {
          win.setAlwaysOnTop(true, 'screen-saver');
        } catch {
          // never throw through the shortcut path
        }
        return;
      }
      const next = !visible;
      const alive = win && !win.isDestroyed();
      if (alive) {
        if (next) win.show();
        else win.hide();
      }
      visible = next;
      if (!next && deferBuild) {
        // A hidden HUD no longer has an active user-facing purpose. Release
        // Chromium now; the next shortcut rebuilds it from `applied`.
        if (win && !win.isDestroyed()) win.destroy();
        win = null;
      }
    },

    /** The hotkey seam's live flag (main.js product: register's return;
     *  ui-verify: the counting probe's failure fake). */
    setHotkeyRegistered(flag) {
      hotkeyRegistered = flag === true;
    },

    destroy() {
      if (win && !win.isDestroyed()) {
        win.destroy();
      }
      win = null;
    },
  };
}
