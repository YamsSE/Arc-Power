// Copy-matrix manifest for the isolated renderer-preview harness.
//
// The copy matrix verifies that visible renderer copy is present, laid out
// without horizontal overflow, and not clipped or truncated across themes and
// widths. Surfaces are limited to routes that the fixture backend covers
// cleanly; a route that fails fixture coverage must stay out of this list
// rather than relaxing the fail-closed backend or console checks.
//
// Evidence produced by this mode is always labelled EVIDENCE_LABEL:
// "renderer preview (fixture backend, software raster) - not native-host proof".

import { THEME_IDS } from './constants.mjs';

export const COPY_MATRIX_MODE = 'copy-matrix';

// Capture matrix defaults: full-surface PNGs in the two shipped reference
// themes at the standard and narrow desktop widths.
export const COPY_MATRIX_DEFAULT_WIDTHS = [1280, 760];
export const COPY_MATRIX_DEFAULT_THEMES = ['classic', 'dark'];

// Automated copy/layout checks run across every theme at the standard width.
export const COPY_MATRIX_DEFAULT_CHECK_WIDTHS = [1280];
export const COPY_MATRIX_DEFAULT_CHECK_THEMES = [...THEME_IDS];

export const COPY_MATRIX_DEFAULT_BASE_HEIGHT = 900;
export const COPY_MATRIX_MAX_CAPTURE_HEIGHT = 6000;
export const COPY_MATRIX_DEFAULT_PREFIX = 'copy';
export const COPY_MATRIX_EVIDENCE_DIR = 'docs/agent-reference/copy-matrix';

const READY_HELPERS = [
  'const text = (el) => (el && el.textContent ? el.textContent.replace(/\\s+/g, " ").trim() : "");',
  'const title = document.querySelector("#page .page-title");',
].join(' ');

const MONITORING_READY = '(() => {' +
  ' ' + READY_HELPERS +
  ' if (!title || text(title) !== "Monitoring") return false;' +
  ' const stability = document.querySelector(".stability-lab-panel[data-stability-lab]");' +
  ' const metrics = document.querySelector("section.telemetry-metrics-card");' +
  ' if (!stability || !metrics) return false;' +
  ' if (!document.querySelector("[data-stability-start]")) return false;' +
  ' if (!document.querySelector(".stability-lab-controls")) return false;' +
  ' if (document.querySelectorAll(".telemetry-panel").length < 2) return false;' +
  ' if (document.querySelectorAll(".telemetry-metric").length < 4) return false;' +
  ' return true;' +
  ' })()';

const PROFILES_READY = '(() => {' +
  ' ' + READY_HELPERS +
  ' if (!title || text(title) !== "Profiles") return false;' +
  ' const root = document.getElementById("profiles-root");' +
  ' if (!root) return false;' +
  ' if (!root.querySelector(".boot-card")) return false;' +
  ' if (!root.querySelector(".profile-list-card")) return false;' +
  ' if (!root.querySelector(".boot-reason")) return false;' +
  ' if (root.querySelectorAll(".profile-row").length < 2) return false;' +
  ' if (root.querySelectorAll(".profiles-mode-toggle button").length < 2) return false;' +
  ' return true;' +
  ' })()';

const ARC_SLEEP_READY = '(() => {' +
  ' ' + READY_HELPERS +
  ' if (!title || text(title) !== "Arc Sleep") return false;' +
  ' if (!document.querySelector(".arc-sleep-runtime")) return false;' +
  ' if (document.querySelectorAll(".arc-sleep-panel").length < 3) return false;' +
  ' const status = document.querySelector("[data-arc-sleep-status]");' +
  ' if (!status || text(status).length === 0 || text(status).includes("Loading runtime status")) return false;' +
  ' const base = document.querySelector("[data-arc-sleep-base-cap-status]");' +
  ' if (!base || text(base).length === 0 || text(base).includes("Checking FPS limiter support")) return false;' +
  ' if (!document.querySelector(".arc-sleep-base-toggle")) return false;' +
  ' return true;' +
  ' })()';

const GRAPHICS_READY = '(() => {' +
  ' ' + READY_HELPERS +
  ' if (!title || text(title) !== "Graphics") return false;' +
  ' const suite = document.querySelector(".postprocess-suite-card");' +
  ' if (!suite) return false;' +
  ' if (suite.querySelectorAll(".postprocess-feature-panel").length < 2) return false;' +
  ' const scale = suite.querySelector(".postprocess-scale");' +
  ' const hotkey = [...suite.querySelectorAll(".postprocess-window-panel button")].find((button) => text(button).includes("Hotkey:"));' +
  ' if (!scale || scale.disabled || !hotkey || !text(hotkey).includes("Alt+F10")) return false;' +
  ' const cards = [...document.querySelectorAll(".graphics-stack .graphics-card")];' +
  ' if (cards.length < 4) return false;' +
  ' for (const control of ["frameGenOverride", "flipMode", "lowLatency"]) {' +
  '   if (!document.querySelector(".graphics-stack .graphics-card[data-control=\"" + control + "\"]")) return false;' +
  ' }' +
  ' return true;' +
  ' })()';

const DASHBOARD_READY = '(() => {' +
  ' ' + READY_HELPERS +
  ' if (!title || text(title) !== "Dashboard") return false;' +
  ' if (!document.querySelector(".dashboard-pulse-card")) return false;' +
  ' if (!document.querySelector(".sysinfo-card")) return false;' +
  ' if (!document.querySelector(".device-card .kv[data-label]")) return false;' +
  ' const last = document.querySelector(".dashboard-last-session-card .dashboard-last-session-body");' +
  ' if (!last) return false;' +
  ' if (text(last).includes("Loading last session")) return false;' +
  ' return true;' +
  ' })()';

const TUNING_READY = '(() => {' +
  ' ' + READY_HELPERS +
  ' if (!title || text(title) !== "Tuning") return false;' +
  ' if (!document.querySelector(".tuning-control-surface")) return false;' +
  ' if (!document.querySelector(".tuning-fan-section")) return false;' +
  ' if (document.querySelectorAll(".oc-stack .oc-card").length < 3) return false;' +
  ' if (!document.querySelector(".profile-tag-row")) return false;' +
  ' return true;' +
  ' })()';

const SETTINGS_READY = '(() => {' +
  ' ' + READY_HELPERS +
  ' if (!title || text(title) !== "Settings") return false;' +
  ' if (!document.querySelector("#settings-root .settings-startup-card")) return false;' +
  ' if (!document.querySelector("#settings-root .theme-card")) return false;' +
  ' if (!document.querySelector("#settings-root .settings-hotkeys-row")) return false;' +
  ' if (!document.querySelector("#settings-root .settings-search-count")) return false;' +
  ' return true;' +
  ' })()';

const RECORDING_READY = '(() => {' +
  ' ' + READY_HELPERS +
  ' if (!title || text(title) !== "Recording") return false;' +
  ' if (!document.querySelector(".recording-page-shell")) return false;' +
  ' if (!document.querySelector(".recording-tabs .recording-tab")) return false;' +
  ' if (!document.querySelector(".recording-capture-panel")) return false;' +
  ' if (!document.querySelector(".recording-profile-strip")) return false;' +
  ' return true;' +
  ' })()';

const OVERLAY_READY = '(() => {' +
  ' ' + READY_HELPERS +
  ' if (!title || text(title) !== "Overlay") return false;' +
  ' const root = document.querySelector("#overlay-settings-root");' +
  ' if (!root) return false;' +
  ' if (text(root).includes("Loading settings")) return false;' +
  ' if (!root.querySelector(".overlay-settings-workspace")) return false;' +
  ' return true;' +
  ' })()';

const RGB_READY = '(() => {' +
  ' const heading = document.querySelector(".rgb-page .card-title");' +
  ' if (!heading || (heading.textContent || "").trim() !== "RGB") return false;' +
  ' if (!document.querySelector(".rgb-state-title")) return false;' +
  ' return true;' +
  ' })()';

const TWEAKS_READY = '(() => {' +
  ' ' + READY_HELPERS +
  ' if (!title || text(title) !== "Tweaks") return false;' +
  ' if (!document.querySelector(".tweaks-card-stack")) return false;' +
  ' if (document.querySelectorAll(".tweaks-card-stack .tweak-card").length < 5) return false;' +
  ' if (!document.querySelector(".tweak-refresh")) return false;' +
  ' return true;' +
  ' })()';

const DRIVER_LIBRARY_READY = '(() => {' +
  ' ' + READY_HELPERS +
  ' if (!title || text(title) !== "Driver Library") return false;' +
  ' if (!document.querySelector(".driver-library-list")) return false;' +
  ' if (document.querySelectorAll(".driver-library-release").length < 1) return false;' +
  ' const heading = document.querySelector(".driver-library-release-heading h2");' +
  ' if (!heading || !text(heading).startsWith("Intel Graphics Driver")) return false;' +
  ' const actions = document.querySelector(".driver-library-release-actions");' +
  ' if (actions && text(actions).includes("Checking download")) return false;' +
  ' return true;' +
  ' })()';

function copyItem(text, name) {
  return { text, name: name ?? text };
}

export const COPY_MATRIX_SURFACES = Object.freeze([
  {
    id: 'monitoring',
    slug: 'monitoring',
    route: 'monitoring',
    page: 'Monitoring',
    label: 'Monitoring page',
    selector: '#page',
    ready: MONITORING_READY,
    prepare: [{ emitTelemetryHistory: true }],
    expectedTexts: [
      copyItem('Monitoring', 'page title'),
      copyItem('Live values and 35-second rolling graphs from the GPU.', 'page subtitle'),
      copyItem('LIVE TELEMETRY', 'hero label'),
      copyItem('System and GPU metrics', 'hero value'),
      copyItem('VIEW', 'view switch label'),
      copyItem('Overlay', 'view switch Overlay option'),
      copyItem('Live telemetry', 'summary live label'),
      copyItem('Live values with compact rolling history', 'summary note'),
      copyItem('Stability test', 'stability card title'),
      copyItem('Ready', 'stability status badge'),
      copyItem('Runs a bounded workload on the selected GPU while sampling telemetry.', 'stability card note'),
      copyItem('Start stability test', 'stability start control'),
      copyItem('No run yet', 'stability empty state'),
      copyItem('Metrics', 'metrics card title'),
      copyItem('Pick a section to expand its full live readout.', 'metrics card note'),
      copyItem('Log to file', 'log card title'),
      copyItem('Pick the metrics written to the telemetry log.', 'log card note'),
    ],
    overflowIgnoreSelectors: [],
    // Dynamic single-line readouts whose CSS intentionally ellipsizes: the
    // log path row mirrors the full path in its title, dropdown values keep
    // the full option label in the dropdown control, and compact graph range
    // labels are dynamic axis readouts.
    truncationIgnoreSelectors: [
      '.telemetry-monitor-log-path-value',
      '.shared-dropdown-value',
      '.telemetry-graph-range-line',
    ],
  },
  {
    id: 'profiles',
    slug: 'profiles',
    route: 'profiles',
    page: 'Profiles',
    label: 'Profiles page',
    selector: '#page',
    ready: PROFILES_READY,
    prepare: [],
    expectedTexts: [
      copyItem('Profiles', 'page title'),
      copyItem('Save and load named tuning presets. Loading applies it right away; the active profile can start at boot.', 'page subtitle'),
      copyItem('PROFILE LIBRARY', 'hero label'),
      copyItem('Tuning and game presets', 'hero value'),
      copyItem('Start at boot', 'start-at-boot card title'),
      copyItem('Apply the active profile automatically when Arc Power starts. This is independent of Start with Windows, which only launches Arc Power.', 'start-at-boot card note'),
      copyItem('Apply the active profile when Arc Power starts', 'start-at-boot toggle label'),
      copyItem('Each profile shows the physical GPU it belongs to.', 'profiles card note'),
      copyItem('Add Profile +', 'add profile button'),
      copyItem('Show', 'show filter label'),
      copyItem('Sort', 'sort filter label'),
      copyItem('Grid', 'grid view button'),
      copyItem('List', 'list view button'),
      copyItem('Balanced Daily', 'fixture profile row'),
      copyItem('Max Performance', 'fixture profile row'),
    ],
    overflowIgnoreSelectors: [],
    truncationIgnoreSelectors: [],
  },
  {
    id: 'arc-sleep',
    slug: 'arc-sleep',
    route: 'arc-sleep',
    page: 'Arc Sleep',
    label: 'Arc Sleep page',
    selector: '#page',
    ready: ARC_SLEEP_READY,
    prepare: [],
    expectedTexts: [
      copyItem('Arc Sleep', 'page title'),
      copyItem('Ease the frame cap when you step away. Balance GPU load while you play.', 'page subtitle'),
      copyItem('Runtime summary', 'runtime card title'),
      copyItem('FPS limiter', 'runtime summary FPS limiter label'),
      copyItem('Base cap', 'runtime summary base cap label'),
      copyItem('Effective cap', 'runtime summary effective cap label'),
      copyItem('Base FPS Cap is active. Idle Cap and Load Adaptive are off.', 'runtime status (base-only)'),
      copyItem('Idle Cap', 'idle cap card title'),
      copyItem('Save power during input inactivity.', 'idle cap card note'),
      copyItem('Load Adaptive', 'load adaptive card title'),
      copyItem('Adjust the frame cap to your GPU workload.', 'load adaptive card note'),
      copyItem('Base FPS Cap', 'base FPS cap card title'),
      copyItem('Set the normal frame cap shared with Graphics. Arc Sleep temporarily adjusts the active cap while its policies are active.', 'base FPS cap card note'),
      copyItem('Uses Windows keyboard and mouse input inactivity across your session. Controller input does not reset idle, and character or camera movement is not detected. Keyboard or mouse input resumes your normal cap on the next policy tick. Idle Cap takes priority over Load Adaptive.', 'idle cap policy note'),
      copyItem('Uses fresh utilization from the selected GPU. The cap holds near your target, adjusts gradually nearby and faster farther away, and releases if telemetry is unavailable for five seconds.', 'load adaptive policy note'),
      copyItem("Arc Sleep prefers RTSS. The RTSS global frame limiter is application-wide. If RTSS is unavailable, IGCL applies the cap to the selected GPU's adapter-wide 3D profile, which can affect other games on that adapter. The Base FPS Cap is shared with Graphics.", 'footer note'),
    ],
    overflowIgnoreSelectors: [],
    truncationIgnoreSelectors: [],
  },
  {
    id: 'graphics',
    slug: 'graphics',
    route: 'graphics',
    page: 'Graphics',
    label: 'Graphics page',
    selector: '#page',
    ready: GRAPHICS_READY,
    prepare: [],
    expectedTexts: [
      copyItem('Graphics', 'page title'),
      copyItem('Driver-level graphics settings - the same state the Intel Graphics Software app manages. Nothing is applied until you press Apply.', 'page subtitle'),
      copyItem('VIEW', 'view switch label'),
      copyItem('Display', 'view switch Display option'),
      copyItem('DISPLAY EFFECTS', 'display effects eyebrow'),
      copyItem('Arc Image Scaling & Sharpening', 'display effects card title'),
      copyItem('Choose your effects. Then press Scale to apply them to a game.', 'display effects card note'),
      copyItem('Arc Image Sharpening', 'sharpening feature title'),
      copyItem('Set strength for selected game windows.', 'sharpening feature note'),
      copyItem('Arc Super Resolution (ASR)', 'ASR feature title'),
      copyItem('Upscale a smaller game window to your display.', 'ASR feature note'),
      copyItem('XeSS Frame Generation Override', 'frame generation card title'),
      copyItem('Frame Synchronization', 'frame synchronization card title'),
      copyItem('FPS Limit', 'FPS limit card title'),
      copyItem('Low Latency Mode', 'low latency card title'),
      copyItem('Precompiled Shaders', 'precompiled shaders card title'),
    ],
    overflowIgnoreSelectors: [],
    // The hero device selector is a combobox whose .shared-dropdown-value CSS
    // intentionally ellipsizes long adapter names; the full label stays in
    // the dropdown options and control aria-label.
    truncationIgnoreSelectors: ['.arc-page-hero .shared-dropdown-value'],
  },
  {
    id: 'dashboard',
    slug: 'dashboard',
    route: 'dashboard',
    page: 'Dashboard',
    label: 'Dashboard page',
    selector: '#page',
    ready: DASHBOARD_READY,
    prepare: [{ emitTelemetryHistory: true }],
    expectedTexts: [
      copyItem('Dashboard', 'page title'),
      copyItem('Your hardware inventory and live telemetry for every installed graphics adapter.', 'page subtitle'),
      copyItem('ACTIVE GPU', 'hero label'),
      copyItem('Mock Arc B580 Graphics (fixture) 12GB GDDR6', 'fixture device name'),
      copyItem('Live Monitoring', 'live monitoring card title'),
      copyItem('CPU & Memory', 'CPU and memory card title'),
      copyItem('Last session', 'last session card title'),
      copyItem('Refresh', 'last session refresh button'),
    ],
    overflowIgnoreSelectors: [],
    // Hero device selector and other dropdown values intentionally ellipsize
    // long labels; the full label remains in the dropdown options/aria-label.
    // The pulse caption ellipsizes the composed device caption the same way.
    truncationIgnoreSelectors: [
      '.arc-page-hero .shared-dropdown-value',
      '.dashboard-pulse-gpu-name',
      // Dashboard kv values intentionally ellipsize at narrow widths: the
      // value cells, clock readouts, and their cores/memory wrappers all set
      // overflow hidden + text-overflow ellipsis in styles.css.
      '.kv-clocks',
      '.kv-live-freq',
      '.kv-static-freq',
    ],
  },
  {
    id: 'tuning',
    slug: 'tuning',
    route: 'tuning',
    page: 'Tuning',
    label: 'Tuning page',
    selector: '#page',
    ready: TUNING_READY,
    prepare: [],
    expectedTexts: [
      copyItem('Tuning', 'page title'),
      copyItem('Adjust GPU limits and fan behavior. Changes apply when you choose Apply.', 'page subtitle'),
      copyItem('ACTIVE GPU', 'hero label'),
      copyItem('Mock Arc B580 Graphics (fixture) 12GB GDDR6', 'fixture device name'),
      copyItem('Fan speed', 'telemetry strip fan label'),
      copyItem('GPU temperature', 'telemetry strip temperature label'),
      copyItem('GPU power', 'telemetry strip power label'),
      copyItem('Tuning Controls', 'tuning controls section title'),
      copyItem('You only see the controls and ranges this GPU supports.', 'tuning controls section note'),
      copyItem('Fan Curve', 'fan curve section title'),
      copyItem('Fan mode and curve settings for this GPU.', 'fan curve section note'),
      copyItem('Arc Hibernation Fix', 'fan resume card title'),
      copyItem('Reapply fan settings after sleep', 'fan resume card subtitle'),
      copyItem('Core clock', 'core clock card title'),
      copyItem('VRAM clock', 'VRAM clock card title'),
      copyItem('Power limit', 'power limit card title'),
      copyItem('Voltage offset', 'voltage offset card title'),
      copyItem('Temperature limit', 'temperature limit card title'),
    ],
    overflowIgnoreSelectors: [],
    truncationIgnoreSelectors: ['.arc-page-hero .shared-dropdown-value'],
  },
  {
    id: 'settings',
    slug: 'settings',
    route: 'settings',
    page: 'Settings',
    label: 'Settings page',
    selector: '#page',
    ready: SETTINGS_READY,
    prepare: [],
    expectedTexts: [
      copyItem('Settings', 'page title'),
      copyItem('Set startup behavior, appearance, and local Arc Power maintenance.', 'page subtitle'),
      copyItem('Startup & behavior', 'startup group title'),
      copyItem('Choose how Arc Power opens.', 'startup group note'),
      copyItem('Appearance', 'appearance group title'),
      copyItem('Set the app theme.', 'appearance group note'),
      copyItem('Maintenance & version', 'maintenance group title'),
      copyItem('Clear or reset local data, and check the installed version.', 'maintenance group note'),
      copyItem('Hotkeys', 'hotkeys group title'),
      copyItem('Set, swap, or turn off global shortcuts.', 'hotkeys group note'),
      copyItem('Navigation', 'navigation group title'),
      copyItem('Hide sidebar tabs you do not use.', 'navigation group note'),
      copyItem('Start with Windows', 'start with Windows card title'),
      copyItem('Launch Arc Power when Windows starts', 'start with Windows checkbox label'),
      copyItem('Start with Windows only launches Arc Power. Start at boot (Profiles) is a separate setting that applies the active profile once Arc Power starts; either can keep the shared Windows startup registration active.', 'start with Windows card note'),
      copyItem('Start minimized', 'start minimized card title'),
      copyItem('Start the app in the system tray (no window at boot)', 'start minimized checkbox label'),
      copyItem('Close to tray', 'close to tray card title'),
      copyItem('Closing the window minimizes it to the tray icon list', 'close to tray checkbox label'),
      copyItem('Maintenance', 'maintenance card title'),
      copyItem('Theme', 'theme card title'),
      copyItem('Appearance theme - applies immediately.', 'theme card note'),
      copyItem('About', 'about card title'),
      copyItem("What's New", 'whats new button'),
      copyItem('Works from any window. Click a key to change it, or None to turn it off.', 'hotkeys card note'),
      copyItem('HUD', 'HUD shortcut short label'),
      copyItem('Advanced', 'advanced shortcut short label'),
      copyItem('Scaling', 'scaling shortcut short label'),
      copyItem('Record', 'recording shortcut short label'),
      copyItem('Replay', 'instant replay shortcut short label'),
      copyItem('Capture', 'screenshot shortcut short label'),
      copyItem('Marker', 'marker shortcut short label'),
      copyItem('SHORTCUTS', 'shortcuts section heading'),
      copyItem('Sidebar tabs', 'navigation card title'),
      copyItem('Optional', 'navigation card badge'),
      copyItem('Hide tabs you do not use. Dashboard, Tuning and Settings always stay visible.', 'navigation card note'),
    ],
    overflowIgnoreSelectors: [],
    truncationIgnoreSelectors: [],
  },
  {
    id: 'recording',
    slug: 'recording',
    route: 'recording',
    page: 'Recording',
    label: 'Recording page',
    selector: '#page',
    ready: RECORDING_READY,
    prepare: [],
    expectedTexts: [
      copyItem('Recording', 'page title'),
      copyItem('Capture gameplay, manage saved clips, and set up audio.', 'page subtitle'),
      copyItem('Recording is unavailable in mock mode', 'mock state title'),
      copyItem('Recordings need the native recording runtime on a real host.', 'mock state detail'),
      copyItem('Manual Recording', 'manual tab label'),
      copyItem('Instant Replay', 'instant replay tab label'),
      copyItem('Audio', 'audio tab label'),
      copyItem('Capture profile', 'capture profile label'),
      copyItem('Capture controls', 'capture panel eyebrow'),
      copyItem('Record or save a moment', 'capture panel title'),
      copyItem('Start Recording', 'start recording button'),
      copyItem('Start Instant Replay', 'start instant replay button'),
      copyItem('Save Instant Replay', 'save instant replay button'),
      copyItem('Save location', 'save location panel label'),
      copyItem('Hotkeys', 'hotkeys panel label'),
      copyItem('Save location & hotkeys', 'files and hotkeys panel title'),
      copyItem('Where recordings and clips are saved, and the keys that work from any window.', 'files and hotkeys panel note'),
      copyItem('FILES & SHORTCUTS', 'files and shortcuts eyebrow'),
      copyItem('Quality', 'quality panel title'),
      copyItem('Replay length', 'replay length label'),
    ],
    overflowIgnoreSelectors: [],
    // Quick-setup values are intentionally single-line ellipsis cells.
    truncationIgnoreSelectors: ['.recording-quickstart-item strong'],
  },
  {
    id: 'overlay',
    slug: 'overlay',
    route: 'overlay',
    page: 'Overlay',
    label: 'Overlay page',
    selector: '#page',
    ready: OVERLAY_READY,
    prepare: [],
    expectedTexts: [
      copyItem('Overlay', 'page title'),
      copyItem('Enable the in-game HUD, then pick the stats, colors, size, position, and hotkey.', 'page subtitle'),
      copyItem('IN-GAME HUD', 'hero label'),
      copyItem('Display and appearance', 'hero value'),
      copyItem('HUD Behavior', 'HUD behavior card title'),
      copyItem('Start RTSS with Windows', 'RTSS startup toggle label'),
      copyItem('Show Advanced Overlay', 'advanced overlay toggle label'),
      copyItem('Refresh rate', 'refresh rate label'),
      copyItem('Overlay Monitors', 'overlay monitors card title'),
      copyItem('WINDOWS', 'windows badge'),
      copyItem('Choose the monitor for each Arc Power overlay. The RTSS renderer follows the game window instead.', 'overlay monitors card note'),
      copyItem('Advanced Overlay', 'advanced overlay label'),
      copyItem('Shortcuts', 'shortcuts card title'),
      copyItem('HUD shortcut', 'HUD shortcut section row'),
      copyItem('HUD', 'HUD shortcut label'),
      copyItem('Advanced panel', 'advanced panel section row'),
      copyItem('Advanced', 'advanced shortcut label'),
      copyItem('Edge', 'advanced edge label'),
    ],
    overflowIgnoreSelectors: [],
    truncationIgnoreSelectors: [],
  },
  {
    id: 'rgb',
    slug: 'rgb',
    route: 'rgb',
    page: 'RGB',
    label: 'RGB page (unsupported board state)',
    selector: '#page',
    ready: RGB_READY,
    prepare: [],
    expectedTexts: [
      copyItem('RGB', 'page title'),
      copyItem('Device: Mock Arc B580 Graphics (fixture) 12GB GDDR6', 'device label'),
      copyItem('Not supported on this GPU.', 'unsupported state title'),
      copyItem('No RGB controller is available for Mock Arc B580 Graphics (fixture) 12GB GDDR6 in Arc Power.', 'unsupported state description'),
    ],
    overflowIgnoreSelectors: [],
    truncationIgnoreSelectors: [],
  },
  {
    id: 'tweaks',
    slug: 'tweaks',
    route: 'tweaks',
    page: 'Tweaks',
    label: 'Tweaks page',
    selector: '#page',
    ready: TWEAKS_READY,
    prepare: [],
    expectedTexts: [
      copyItem('Tweaks', 'page title'),
      copyItem('Reversible GPU registry tweaks. Applying a change asks for administrator approval.', 'page subtitle'),
      copyItem('Refresh state', 'refresh button'),
      copyItem('Multiplane Overlay (MPO)', 'MPO tweak title'),
      copyItem('Hardware-accelerated GPU scheduling', 'HAGS tweak title'),
      copyItem('Game DVR / Background Recording', 'Game DVR tweak title'),
      copyItem('Prevent Windows Update driver overwrite', 'Windows Update tweak title'),
      copyItem('Highest power plan', 'power plan tweak title'),
      copyItem('Long computation stability (TDR delay)', 'TDR delay tweak title'),
      copyItem('Display', 'MPO category badge'),
      copyItem('Test Carefully', 'MPO risk badge'),
      copyItem('Scheduling', 'HAGS category badge'),
      copyItem('Recording', 'Game DVR category badge'),
      copyItem('System-wide', 'Game DVR risk badge'),
      copyItem('Drivers', 'Windows Update category badge'),
      copyItem('Policy', 'Windows Update risk badge'),
      copyItem('System', 'power plan category badge'),
      copyItem('Reversible', 'power plan risk badge'),
      copyItem('Stability', 'TDR category badge'),
    ],
    overflowIgnoreSelectors: [],
    truncationIgnoreSelectors: [],
  },
  {
    id: 'driver-library',
    slug: 'driver-library',
    route: 'driver-library',
    page: 'Driver Library',
    label: 'Driver Library page',
    selector: '#page',
    ready: DRIVER_LIBRARY_READY,
    prepare: [],
    expectedTexts: [
      copyItem('Driver Library', 'page title'),
      copyItem('Browse Intel releases for this GPU, read release details, and download an installer.', 'page subtitle'),
      copyItem('The catalog lists the versions Intel currently exposes on its current and historical driver pages.', 'catalog note'),
      copyItem('Rollback guidance: if Arc Power detected a previous driver version on this GPU, it can download and launch that older official Intel installer from its catalog. This is a normal installer downgrade, not a Windows Device Manager rollback. Compatibility is not guaranteed, and the version must still be listed by Intel. Arc Power does not roll back drivers automatically.', 'rollback guidance'),
      copyItem('Intel Arc drivers', 'driver list title'),
      copyItem('32.0.101.8861', 'first fixture driver version'),
      copyItem('32.0.101.8735', 'second fixture driver version'),
      copyItem('No previous version was detected on this GPU.', 'rollback catalog hint'),
      copyItem('Choose a previous version', 'rollback choose button'),
      copyItem('Intel Graphics Driver 32.0.101.8861', 'release heading'),
      copyItem('Download and Install', 'download action'),
      copyItem('Intel highlights and changelog', 'changelog title'),
      copyItem('Improved Arc graphics stability.', 'fixture changelog item'),
    ],
    overflowIgnoreSelectors: [],
    // The hero status column intentionally ellipsizes a long adapter name.
    truncationIgnoreSelectors: ['.arc-status-copy strong'],
  },
  {
    id: 'tuning-auto-tuning',
    slug: 'tuning-auto-tuning',
    route: 'tuning',
    page: 'Tuning',
    label: 'Auto Tuning modal',
    selector: '#auto-oc-modal-root',
    ready: TUNING_READY,
    prepare: [
      { waitFor: '!!document.querySelector(".auto-oc-open:not([hidden])")', click: '.auto-oc-open' },
      { waitFor: '!!document.querySelector("#auto-oc-modal-root .auto-oc-run") && !document.querySelector("#auto-oc-modal-root").textContent.includes("Reading the Auto Tuning preflight")' },
    ],
    expectedTexts: [
      copyItem('Auto Tuning', 'modal title'),
      copyItem('Leave this screen until done. Do not Tab-out.', 'modal note'),
      copyItem('Overclock', 'mode badge'),
      copyItem('Include VRAM overclock', 'VRAM control label'),
      copyItem('Run preview', 'preview run button'),
      copyItem('Refresh', 'refresh button'),
      copyItem('Close', 'close button'),
    ],
    overflowIgnoreSelectors: [],
    truncationIgnoreSelectors: [],
  },
]);

export function listCopyMatrixSurfaceIds(surfaces = COPY_MATRIX_SURFACES) {
  return surfaces.map((surface) => surface.id);
}

export function getCopyMatrixSurface(id, surfaces = COPY_MATRIX_SURFACES) {
  const surface = surfaces.find((candidate) => candidate.id === id);
  if (!surface) throw new Error('Unknown copy-matrix surface: ' + id);
  return surface;
}

export function validateCopyMatrixManifest(surfaces = COPY_MATRIX_SURFACES) {
  if (!Array.isArray(surfaces) || surfaces.length === 0) throw new Error('Copy-matrix manifest requires at least one surface');
  const ids = new Set();
  const slugs = new Set();
  const allowedPrepareKeys = new Set(['waitFor', 'click', 'emitTelemetryHistory']);
  for (const surface of surfaces) {
    if (!surface || typeof surface !== 'object') throw new Error('Copy-matrix surface must be an object');
    for (const field of ['id', 'slug', 'route', 'page', 'label', 'selector', 'ready']) {
      if (typeof surface[field] !== 'string' || surface[field].trim() === '') throw new Error('Copy-matrix surface missing ' + field);
    }
    if (!/^[a-z0-9][a-z0-9-]*$/.test(surface.id)) throw new Error('Invalid copy-matrix surface id: ' + surface.id);
    if (!/^[a-z0-9][a-z0-9-]*$/.test(surface.slug)) throw new Error('Invalid copy-matrix surface slug: ' + surface.slug);
    if (!/^[a-z0-9][a-z0-9-]*$/.test(surface.route)) throw new Error('Invalid copy-matrix surface route: ' + surface.route);
    if (ids.has(surface.id)) throw new Error('Duplicate copy-matrix surface id: ' + surface.id);
    if (slugs.has(surface.slug)) throw new Error('Duplicate copy-matrix surface slug: ' + surface.slug);
    ids.add(surface.id);
    slugs.add(surface.slug);
    if (!Array.isArray(surface.expectedTexts) || surface.expectedTexts.length === 0) {
      throw new Error('Copy-matrix surface ' + surface.id + ' requires expectedTexts');
    }
    const texts = new Set();
    for (const item of surface.expectedTexts) {
      if (!item || typeof item !== 'object' || typeof item.text !== 'string' || item.text.trim() === '') {
        throw new Error('Copy-matrix surface ' + surface.id + ' has an invalid expectedTexts entry');
      }
      if (item.name !== undefined && (typeof item.name !== 'string' || item.name.trim() === '')) {
        throw new Error('Copy-matrix surface ' + surface.id + ' has an invalid expectedTexts name');
      }
      if (texts.has(item.text)) throw new Error('Copy-matrix surface ' + surface.id + ' has duplicate expected text: ' + item.text);
      texts.add(item.text);
    }
    if (surface.prepare !== undefined) {
      if (!Array.isArray(surface.prepare)) throw new Error('Copy-matrix surface ' + surface.id + ' prepare must be an array');
      for (const action of surface.prepare) {
        if (!action || typeof action !== 'object') throw new Error('Copy-matrix surface ' + surface.id + ' has an invalid prepare action');
        const keys = Object.keys(action);
        if (keys.length === 0 || keys.some((key) => !allowedPrepareKeys.has(key))) {
          throw new Error('Copy-matrix surface ' + surface.id + ' prepare action has unsupported keys: ' + keys.join(','));
        }
        if (action.waitFor !== undefined && (typeof action.waitFor !== 'string' || action.waitFor.trim() === '')) {
          throw new Error('Copy-matrix surface ' + surface.id + ' prepare waitFor must be a non-empty expression');
        }
        if (action.click !== undefined && (typeof action.click !== 'string' || action.click.trim() === '')) {
          throw new Error('Copy-matrix surface ' + surface.id + ' prepare click must be a non-empty selector');
        }
        if (action.emitTelemetryHistory !== undefined && action.emitTelemetryHistory !== true) {
          throw new Error('Copy-matrix surface ' + surface.id + ' prepare emitTelemetryHistory must be true when set');
        }
      }
    }
    for (const field of ['overflowIgnoreSelectors', 'truncationIgnoreSelectors']) {
      if (surface[field] === undefined) continue;
      if (!Array.isArray(surface[field]) || surface[field].some((selector) => typeof selector !== 'string' || selector.trim() === '')) {
        throw new Error('Copy-matrix surface ' + surface.id + ' ' + field + ' must be an array of selectors');
      }
    }
  }
  return surfaces;
}

export function assertCopyMatrixSurfaceList(surfaceIds, surfaces = COPY_MATRIX_SURFACES) {
  if (!Array.isArray(surfaceIds) || surfaceIds.length === 0) throw new Error('At least one copy-matrix surface is required');
  const known = new Set(surfaces.map((surface) => surface.id));
  for (const id of surfaceIds) {
    if (!known.has(id)) throw new Error('Unknown copy-matrix surface: ' + id + ' (expected ' + [...known].join('|') + ')');
  }
  if (new Set(surfaceIds).size !== surfaceIds.length) throw new Error('Duplicate copy-matrix surface');
  return surfaceIds;
}
