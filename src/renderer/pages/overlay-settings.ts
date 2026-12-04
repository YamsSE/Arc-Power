// Arc Power - M6 the Overlay Settings content (M9: the #/overlay PAGE is
// gone - the content lives inside the Monitoring page's Overlay view; the
// old hash redirects there via the router). M6-amd3 (
// amendment): the content ALSO owns the enable TOGGLE now - the General
// card at the top (the Settings card is button-only); everything else:
//   - Stats - the 19 stat TICKBOXES (the Monitoring-tab-tickbox idea,
//     landed here): FPS + the M7a 1% Low / 99% FPS + the M12 AVG / 0.1%
//     Low row stats + the M10a Graphics-API badge, CPU
//     Util/Clock/Temp + the M13 Wattage, the M12 RAM, GPU Util/Core
//     clock/Mem clock/VRAM/Temp/Wattage/Fan + the Frametime graph. Persisted
//     as overlayStats (string[], default = ALL - the stock set);
//   - Appearance - the COLORS (a swatch palette - the theme-option pattern:
//     white (stock), yellow, green, cyan, orange, red, magenta + a custom
//     hex input (type=color - a plain value applied via CSSOM, CSP-safe))
//     + the SIZE slider (the existing overlayScale) + M9 the POSITION
//     select (the standalone Position card is REMOVED - the corner lives
//     in the Appearance card);
//   - Hotkey - the accelerator picker + the register-failure note + the get-state re-query
//     on every render (the Settings-card pattern - the honest note never
//     goes stale);
//   - the honest notes at the bottom (topmost/MPO + the FPS/frametime data
//     sources).
//
// The content KEEPS the Settings card's class names (.settings-hotkey-input,
// .settings-position-select, .settings-scale-slider, ...) - the ui-verify
// selectors survived the Settings->Overlay page move AND the M9 move into
// the Monitoring view. The General card's toggle KEEPS the
// .settings-checkbox[data-setting="overlayEnabled"] class + dataset so the
// toggle pins moved with the control too.

import { el, clear } from '../dom.ts';
import type { PageContext } from '../router.ts';
import { api } from '../ipc.ts';
import { toast } from '../components/toast.ts';
import { buildDropdown, type DropdownElement } from '../components/dropdown.ts';
import { showRecordingHotkeyDialog } from '../components/recording-hotkey-dialog.ts';
import { createOverlayLayoutsCard } from '../components/overlay-layouts-card.ts';
import {
  OVERLAY_POSITIONS,
  OVERLAY_POSITION_LABELS,
  OVERLAY_STAT_IDS,
  OVERLAY_STATS_DEFAULT,
  OVERLAY_STAT_LABELS,
  OVERLAY_COLOR_PRESETS,
  OVERLAY_COLOR_LABELS,
  OVERLAY_POLL_MS_MIN,
  OVERLAY_POLL_MS_MAX,
  isValidOverlayPosition,
  isValidOverlayColor,
  isValidOverlayRenderer,
  clampOverlayScale,
  clampOverlayPollMs,
  clampOverlayBgOpacity,
  OVERLAY_BG_COLOR_DEFAULT,
  isValidOverlayTemperatureUnit,
  createOverlayTemperatureUnitChangeHandler,
  // M23: the ADVANCED overlay's anchored-edge mirror (pure/overlay.ts - the
  // HUD's lockstep family; the persisted-truth owner is profile-store.js).
  ADVANCED_OVERLAY_POSITIONS,
  ADVANCED_OVERLAY_POSITION_LABELS,
  isValidAdvancedOverlayPosition,
} from '../pure/overlay.ts';
import { dedupeOverlayDevices, overlayDeviceOrder } from '../pure/overlay-routing.ts';
import type { OverlayPosition, OverlayRenderer, OverlayState, AdvancedOverlayState, RtssStartupState } from '../types.ts';

// M9: the Overlay Settings content renderer - the old page module's export
// (the fan-editor.ts precedent: the old page shell moved into the
// Monitoring page, this module renders the sub-view content). The
// sub-view carries its own heading ("Overlay Settings" stays - the
// ui-verify pins the title text).
// M25: the "Overlay Settings" heading + subtitle are REMOVED - the
// Monitoring page's own title + subtitle now serve as the description.
let overlayHeroStatusHost: HTMLElement | null = null;
// The pill host is one shared slot for the whole session. mount() resolves its
// state asynchronously, so a stale in-flight mount must not write into a newer
// host (or into a slot cleared by a view switch): every mount and every clear
// bumps this generation, and only the current generation writes the pill.
let overlayHeroStatusGeneration = 0;

/** Clear the Monitoring hero's Overlay status slot (view switch / leave). */
export function clearOverlayHeroStatus(): void {
  overlayHeroStatusGeneration += 1;
  overlayHeroStatusHost?.replaceChildren();
  overlayHeroStatusHost = null;
}

export function renderOverlaySettings(container: HTMLElement, ctx: PageContext, heroStatusHost?: HTMLElement): void {
  // The Monitoring page owns the single Overlay page hero; this sub-view
  // only contributes the live HUD status pill to its side slot.
  const generation = ++overlayHeroStatusGeneration;
  overlayHeroStatusHost = heroStatusHost ?? null;
  overlayHeroStatusHost?.replaceChildren();
  clear(container);
  container.append(
    el('div', { id: 'overlay-settings-root', class: 'overlay-settings-root' }, [el('p', { class: 'page-subtitle', text: 'Loading settings…' })]),
  );
  void mount(ctx, container, generation);
}

interface OverlayDevice {
  id: number;
  name?: string | null;
  deviceKey?: string | null;
  deviceKeys?: string[] | null;
  overlayOrdinal?: number;
  displayActive?: boolean | null;
  osController?: { displayActive?: boolean | null } | null;
}

async function resolveOverlayDisplayOrder(devices: OverlayDevice[]): Promise<OverlayDevice[]> {
  const enriched = await Promise.all(devices.map(async (device) => {
    const known = device.displayActive === true || device.displayActive === false
      || device.osController?.displayActive === true || device.osController?.displayActive === false;
    if (known || !Number.isInteger(device.id) || typeof api.displayGet !== 'function') return device;
    try {
      const state = await api.displayGet(device.id, device.deviceKey ?? undefined);
      return {
        ...device,
        displayActive: Array.isArray(state?.displays)
          ? state.displays.some((display) => display?.flags?.active === true)
          : null,
      };
    } catch {
      return device;
    }
  }));
  return overlayDeviceOrder(dedupeOverlayDevices(enriched))
    .map((device, index) => ({ ...device, overlayOrdinal: index + 1 }));
}

interface PersistedOverlay {
  enabled: boolean;
  renderer: OverlayRenderer;
  hotkeyLetter: string;
  position: OverlayPosition;
  scale: number;
  color: string;
  labelColor: string;
  valueColor: string;
  temperatureUnit: 'C' | 'F';
  backgroundEnabled: boolean;
  backgroundColor: string;
  backgroundOpacity: number;
  stats: string[];
  // M35: null means every enumerated GPU (the backwards-compatible default);
  // an explicit list contains durable device keys selected by the user.
  monitoredDeviceKeys: string[] | null;
  // Legacy theme fields remain in the profile store for compatibility. The
  // RTSS settings surface is intentionally fixed to the Classic appearance.
  theme: 'classic' | 'arc';
  // M17b: the chip-name row labels (the General card checkbox) - off =
  // the stock 'CPU '/'GPU ' prefixes.
  chipNames: boolean;
  // M17e (the user addition): the overlay polling-rate (the General card
  // slider) - the telemetry push cadence in ms (100-2000, 600 the default
  // - M17g: the stock polling rate is 600 ms).
  pollMs: number;
  // M23: the ADVANCED overlay (the AMD-Adrenaline-style interactive side
  // panel - CONTROL + <letter>, stock P). Absent on old files -> the
  // defaults (off / 'P' / 'right').
  advEnabled: boolean;
  advHotkeyLetter: string;
  advPosition: 'left' | 'right';
}

interface OverlayStatGroup {
  id: string;
  label: string;
  note: string;
  stats: readonly string[];
}

function displayOverlayHotkey(value: string): string {
  return value === 'None' ? 'None' : /^[A-Za-z]$/.test(value) ? `Control+${value.toUpperCase()}` : value;
}

// Keep the persisted stat ids and their order untouched. The groups are a
// presentation layer only, so older settings files and the renderer's
// overlay formatter continue to use the same canonical ids.
const OVERLAY_STAT_GROUPS: readonly OverlayStatGroup[] = [
  {
    id: 'cpu',
    label: 'CPU',
    note: 'Processor load, clocks, temperature, and power.',
    stats: ['cpu-util', 'cpu-clock', 'cpu-temp', 'cpu-power'],
  },
  {
    id: 'ram',
    label: 'RAM',
    note: 'System memory utilization.',
    stats: ['memory-util'],
  },
  {
    id: 'gpu',
    label: 'GPU',
    note: 'Graphics engine, clocks, temperature, power, and fan.',
    stats: ['gpu-util', 'gpu-clock', 'gpu-voltage', 'gpu-temp', 'gpu-power', 'gpu-fan'],
  },
  {
    id: 'vram',
    label: 'VRAM',
    note: 'Video-memory clock, usage, and temperature.',
    stats: ['gpu-mem-clock', 'gpu-vram', 'gpu-vram-temp'],
  },
  {
    id: 'fps',
    label: 'FPS + API',
    note: 'Frame rate, percentile, frametime, and graphics API.',
    stats: ['fps', 'fps-avg', 'fps-01pct-low', 'fps-1pct-low', 'fps-99pct', 'api', 'frametime'],
  },
];

async function mount(ctx: PageContext, container: HTMLElement, generation: number): Promise<void> {
  const root = container.querySelector('#overlay-settings-root') as HTMLElement;

  // M5/M6: the overlay window's live state - the page re-queries it on
  // EVERY render (the refresh() pattern) so the hotkey-register-failure
  // note never goes stale (M1: a letter-save re-register failure
  // mid-session must surface immediately).
  let overlayState: OverlayState | null = null;
  let rtssStartupState: RtssStartupState | null = null;
  let rtssStartupBusy = false;
  let overlayDevices: OverlayDevice[] = [];
  let persisted: PersistedOverlay;
  try {
    const envelope = await api.profilesList();
    const s = envelope.settings;
    persisted = {
      enabled: s.overlayEnabled === true,
      renderer: isValidOverlayRenderer(s.overlayRenderer) ? s.overlayRenderer : 'rtss',
      hotkeyLetter: typeof s.overlayHotkeyLetter === 'string'
        && s.overlayHotkeyLetter.length <= 40
        ? s.overlayHotkeyLetter
        : 'O',
      position: isValidOverlayPosition(s.overlayPosition) ? s.overlayPosition : 'top-left',
      scale: clampOverlayScale(s.overlayScale),
      color: isValidOverlayColor(s.overlayColor) ? s.overlayColor : '#ffffff',
      labelColor: isValidOverlayColor(s.overlayLabelColor) ? s.overlayLabelColor : (isValidOverlayColor(s.overlayColor) ? s.overlayColor : '#ffffff'),
      valueColor: isValidOverlayColor(s.overlayValueColor) ? s.overlayValueColor : (isValidOverlayColor(s.overlayColor) ? s.overlayColor : '#ffffff'),
      temperatureUnit: isValidOverlayTemperatureUnit(s.overlayTemperatureUnit) ? s.overlayTemperatureUnit : 'C',
      backgroundEnabled: s.overlayBgEnabled === true,
      backgroundColor: isValidOverlayColor(s.overlayBgColor) ? s.overlayBgColor : OVERLAY_BG_COLOR_DEFAULT,
      backgroundOpacity: clampOverlayBgOpacity(s.overlayBgOpacity),
      stats: Array.isArray(s.overlayStats) ? s.overlayStats : [...OVERLAY_STATS_DEFAULT],
      // M35: an absent list preserves the all-GPU default; an explicit list
      // contains durable device keys, never transient enumeration indexes.
      monitoredDeviceKeys: Array.isArray(s.overlayDeviceKeys)
        ? s.overlayDeviceKeys.filter((key: unknown): key is string => typeof key === 'string' && key.length > 0)
        : null,
      // Legacy theme/background settings stay persisted by the main process;
      // this RTSS surface always presents Classic.
      theme: 'classic',
      // M17b: the chip-name row labels (absent on old files -> false).
      chipNames: s.overlayChipNames === true,
      // M17e: the polling-rate (absent on old files -> the 600 ms shared
      // default).
      pollMs: clampOverlayPollMs(s.overlayPollMs),
      // M23: the ADVANCED overlay (absent on old files -> off / 'P' /
      // 'right' - the same absent-field mechanism; NO scale key - the
      // panel is a fixed compact size).
      advEnabled: s.advancedOverlayEnabled === true,
      advHotkeyLetter: typeof s.advancedOverlayHotkeyLetter === 'string'
        && s.advancedOverlayHotkeyLetter.length <= 40
        ? s.advancedOverlayHotkeyLetter
        : 'P',
      advPosition: isValidAdvancedOverlayPosition(s.advancedOverlayPosition) ? s.advancedOverlayPosition : 'right',
    };
  } catch (err) {
    clear(root);
    root.append(el('p', { class: 'text-error', text: `Could not load settings: ${err instanceof Error ? err.message : String(err)}` }));
    return;
  }
  try {
    const listed = await api.listDevices();
    overlayDevices = Array.isArray(listed) ? await resolveOverlayDisplayOrder(listed) : [];
  } catch {
    overlayDevices = [];
  }
  let overlayMonitors: Array<{ name: string; label: string; primary: boolean }> = [];
  let overlayMonitorChoice: { hud: string | null; advanced: string | null } = { hud: null, advanced: null };
  try {
    // Both are optional native channels. A host that does not answer them
    // (the mock broker does not implement monitors:list) must not hold the
    // whole Overlay view on "Loading settings…" forever.
    const monitorData = await Promise.race([
      Promise.all([api.monitorsList(), api.overlayMonitorsGet()]).catch(() => null),
      new Promise<null>((resolve) => setTimeout(() => resolve(null), 1500)),
    ]);
    if (!monitorData) throw new Error('optional monitor channels did not answer');
    const [monitors, choice] = monitorData;
    overlayMonitors = Array.isArray(monitors)
      ? monitors.map((monitor) => ({ name: monitor.name, label: monitor.label, primary: monitor.primary }))
      : [];
    overlayMonitorChoice = { hud: choice?.hud ?? null, advanced: choice?.advanced ?? null };
  } catch { /* Electron/mock hosts without the native monitor channels */ }
  try {
    overlayState = await api.overlayGetState();
  } catch { /* the cards degrade to the persisted state */ }
  // M23: the advanced panel's live state - the Advanced card re-queries it
  // on EVERY render (the register-failure note must never go stale - the
  // second hotkey seam's live flag).
  let advancedOverlayState: AdvancedOverlayState | null = null;
  try {
    advancedOverlayState = await api.advancedOverlayGetState();
  } catch { /* the card degrades to the persisted state */ }
  try {
    rtssStartupState = await api.rtssStartupGet();
  } catch { /* the card degrades to a disabled/unavailable state */ }
  // Layout v2: one card instance survives the page's own re-renders, so an
  // in-progress edit is not lost when a neighbouring setting changes. A
  // layout apply changes the flat settings, so the page re-mounts instead.
  const layoutsCard = createOverlayLayoutsCard(() => ({
    stats: [...persisted.stats],
    position: persisted.position,
    scale: persisted.scale,
    backgroundEnabled: persisted.backgroundEnabled,
    backgroundColor: persisted.backgroundColor,
    backgroundOpacity: persisted.backgroundOpacity,
    advancedPosition: persisted.advPosition,
  }), () => renderOverlaySettings(container, ctx, overlayHeroStatusHost ?? undefined));
  const refresh = async (): Promise<void> => {
    try {
      overlayState = await api.overlayGetState();
    } catch { /* keep the last known overlay state */ }
    try {
      advancedOverlayState = await api.advancedOverlayGetState();
    } catch { /* keep the last known panel state */ }
    try {
      rtssStartupState = await api.rtssStartupGet();
    } catch { /* keep the last known RTSS state */ }
    render();
  };

  const render = (): void => {
    const liveOverlay = persisted.enabled && (overlayState?.provider === 'rtss'
      ? overlayState.available === true
      : overlayState?.exists === true);
    const liveHotkey = overlayState?.hotkeyRegistered !== false;
    const rendererLabel = persisted.renderer === 'capframex' ? 'Arc Power Overlay · hook-free' : 'RTSS · native';
    // The Monitoring page's Overlay hero is the only page title; this
    // sub-view contributes only the live HUD status pill to the hero side.
    const heroStatus = el('div', { class: 'overlay-hero-status', dataset: { status: liveOverlay ? 'active' : 'idle' } }, [
      el('span', { class: 'overlay-status-dot' }),
      el('span', { class: 'overlay-status-copy' }, [
        el('strong', { text: liveOverlay ? 'Overlay active' : 'Overlay disabled' }),
        el('small', { text: `${rendererLabel} · ${liveHotkey ? 'HUD ready' : 'HUD hotkey unavailable'}` }),
      ]),
    ]);
    if (generation === overlayHeroStatusGeneration) overlayHeroStatusHost?.replaceChildren(heroStatus);
    // M17e: the polling-rate slider's live value label (declared before the
    // General card - the scale-slider pattern).
    const pollMsValue = el('span', { class: 'settings-poll-ms-value', text: `${persisted.pollMs} ms` });
    const deviceOptions = [...new Map(overlayDevices
      .filter((device) => typeof device.deviceKey === 'string' && device.deviceKey.trim().length > 0)
      .map((device) => [device.deviceKey!.trim(), device] as const)).values()];
    const availableKeys = deviceOptions.map((device) => device.deviceKey!.trim());
    const availableKeySet = new Set(availableKeys);
    const savedKeys = persisted.monitoredDeviceKeys
      ?.map((key) => key.trim())
      .filter((key, index, keys) => availableKeySet.has(key) && keys.indexOf(key) === index)
      ?? [];
    // Persisted selections can outlive a driver reset or a hardware swap.
    // Never expose or count those stale keys as physical GPUs; when none of
    // the saved identities resolve, the live inventory is the safe default.
    const monitoredKeys = savedKeys.length > 0 ? savedKeys : availableKeys;
    const monitoringRow = el('div', { class: 'settings-row overlay-device-monitoring' }, [
      el('span', { class: 'settings-row-label overlay-monitor-label', text: 'Monitor GPUs' }),
      el('div', { class: 'overlay-device-options' }, [
        ...(deviceOptions.length > 0
          ? deviceOptions.map((device, index) => {
            const key = device.deviceKey!.trim();
            const model = typeof device.name === 'string' && device.name.length > 0 ? ` - ${device.name}` : '';
            const displayNote = device.displayActive === true || device.osController?.displayActive === true
              ? ' · display-driving adapter'
              : '';
            return el('label', { class: 'boot-toggle overlay-device-toggle', title: `GPU ${index + 1}${displayNote}${model}` }, [
              el('input', {
                type: 'checkbox',
                class: 'settings-checkbox',
                dataset: { setting: 'overlayDeviceKeys', deviceKey: key },
                checked: monitoredKeys.includes(key),
                onchange: (ev: Event) => void onMonitoredDeviceToggle(key, (ev.target as HTMLInputElement).checked),
              }),
              el('span', { text: `GPU ${index + 1}` }),
            ]);
          })
          : [el('span', { class: 'settings-hint', text: 'No GPU devices detected' })]),
      ]),
    ]);
    // A stale Arc Power-owned registration remains actionable so the user
    // can remove it after RTSS is uninstalled or moved. Enabling still
    // requires a verified executable path in the main process.
    const rtssAvailable = rtssStartupState?.capable === true || rtssStartupState?.valueExists === true;
    // The checkbox mirrors the verified Run entry, not only persisted intent.
    // That keeps a stale/partially-saved registration actionable so disabling
    // it can remove the entry even when RTSS is no longer installed.
    const rtssEnabled = rtssAvailable && rtssStartupState?.valueExists === true;
    const rtssStartupRow = el('div', { class: 'settings-row overlay-rtss-startup-row' }, [
      el('label', {
        class: 'boot-toggle',
        title: rtssAvailable
          ? 'Launch RivaTuner Statistics Server when you sign in to Windows.'
          : 'Install RTSS before enabling its Windows startup registration.',
      }, [
        el('input', {
          type: 'checkbox',
          class: 'settings-checkbox',
          dataset: { setting: 'rtssOnBoot' },
          checked: rtssEnabled,
          disabled: !rtssAvailable || rtssStartupBusy,
          onchange: (ev: Event) => void onRtssStartupToggle((ev.target as HTMLInputElement).checked),
        }),
        el('span', { text: 'Start RTSS with Windows' }),
      ]),
    ]);
    const rendererOptions = el('div', { class: 'overlay-renderer-options' }, [
      el('button', {
        type: 'button',
        class: `theme-option overlay-renderer-option${persisted.renderer === 'rtss' ? ' active' : ''}`,
        dataset: { overlayRenderer: 'rtss' },
        onclick: () => void onRendererSelect('rtss'),
      }, [el('strong', { text: 'RTSS' }), el('small', { text: 'Native OSD' })]),
      el('button', {
        type: 'button',
        class: `theme-option overlay-renderer-option${persisted.renderer === 'capframex' ? ' active' : ''}`,
        dataset: { overlayRenderer: 'capframex' },
        onclick: () => void onRendererSelect('capframex'),
      }, [el('strong', { text: 'Arc Power Overlay' }), el('small', { text: 'Hook-free telemetry' })]),
    ]);
    // --- General card (M6-amd3): the enable TOGGLE - moved here from the
    // Settings page (the Settings card is button-only now). The
    // .settings-checkbox[data-setting="overlayEnabled"] class + dataset
    // are KEPT so the ui-verify toggle pins moved with the control.
    // --- Displays: the Arc Power HUD and Advanced Overlay are separate
    // windows, so each can be pinned to a monitor. RTSS follows the game.
    const monitorOptions = [
      { value: '', label: 'Follow the main window' },
      ...overlayMonitors.map((monitor) => ({
        value: monitor.name,
        label: monitor.primary ? `${monitor.label} (Primary)` : monitor.label,
      })),
    ];
    const saveMonitors = (next: { hud: string | null; advanced: string | null }): void => {
      overlayMonitorChoice = next;
      void api.overlayMonitorsSet(next)
        .then(() => toast('success', 'Overlay monitor', 'The overlay will use the selected display.'))
        .catch((err) => toast('error', 'Overlay monitor', err instanceof Error ? err.message : String(err)));
    };
    const hudMonitorSelect = buildDropdown(overlayMonitorChoice.hud ?? '', monitorOptions, {
      className: 'settings-position-select',
      ariaLabel: 'Arc Power overlay monitor',
      onChange: (value) => saveMonitors({ ...overlayMonitorChoice, hud: value || null }),
    });
    const advancedMonitorSelect = buildDropdown(overlayMonitorChoice.advanced ?? '', monitorOptions, {
      className: 'settings-position-select settings-advanced-position-select',
      ariaLabel: 'Advanced overlay monitor',
      onChange: (value) => saveMonitors({ ...overlayMonitorChoice, advanced: value || null }),
    });
    const displaysCard = el('section', { class: 'card settings-card overlay-general-card' }, [
      el('div', { class: 'overlay-card-heading' }, [
        el('div', {}, [el('span', { class: 'overlay-card-eyebrow', text: 'DISPLAYS' }), el('h2', { class: 'card-title', text: 'Overlay Monitors' })]),
        el('span', { class: 'overlay-value-badge', text: 'WINDOWS' }),
      ]),
      el('p', { class: 'card-note', text: 'Choose the monitor for each Arc Power overlay. The RTSS renderer follows the game window instead.' }),
      el('div', { class: 'settings-row' }, [
        el('span', { class: 'settings-row-label', text: 'Arc Power Overlay' }),
        hudMonitorSelect,
      ]),
      el('div', { class: 'settings-row' }, [
        el('span', { class: 'settings-row-label', text: 'Advanced Overlay' }),
        advancedMonitorSelect,
      ]),
      overlayMonitors.length === 0
        ? el('p', { class: 'card-note', text: 'Monitor selection is available in the native build.' })
        : null,
    ]);
    const generalCard = el('section', { class: 'card settings-card overlay-general-card' }, [
      el('div', { class: 'overlay-card-heading' }, [
        el('div', {}, [el('span', { class: 'overlay-card-eyebrow', text: 'HUD BEHAVIOR' }), el('h2', { class: 'card-title', text: 'HUD Behavior' })]),
        el('span', { class: 'overlay-value-badge', text: persisted.enabled ? 'ON' : 'OFF' }),
      ]),
      el('div', { class: 'overlay-renderer-row' }, [
        el('span', { class: 'settings-row-label', text: 'Provider' }),
        rendererOptions,
      ]),
      el('div', { class: 'settings-row' }, [
        el('label', { class: 'boot-toggle' }, [
          el('input', {
            type: 'checkbox',
            class: 'settings-checkbox',
            dataset: { setting: 'overlayEnabled' },
            checked: persisted.enabled,
            onchange: (ev: Event) => void onOverlayEnabledToggle((ev.target as HTMLInputElement).checked),
          }),
          el('span', { text: persisted.renderer === 'capframex' ? 'Show Arc Power Overlay' : 'Show RTSS Overlay' }),
        ]),
      ]),
      // M25: the "Show Advanced Overlay" toggle moved here from the
      // Hotkey card (the AMD-Adrenaline-style side panel).
      el('div', { class: 'settings-row' }, [
        el('label', { class: 'boot-toggle' }, [
          el('input', {
            type: 'checkbox',
            class: 'settings-checkbox',
            dataset: { setting: 'advancedOverlayEnabled' },
            checked: persisted.advEnabled,
            onchange: (ev: Event) => void onAdvancedEnabledToggle((ev.target as HTMLInputElement).checked),
          }),
          el('span', { text: 'Show Advanced Overlay' }),
        ]),
      ]),
      rtssStartupRow,
      // M35: the overlay owns an independent GPU selection. Multiple checks
      // keep multiple telemetry lanes; with one checked the renderer returns
      // to the unnumbered GPU / VRAM labels.
      monitoringRow,
      // M17b: the chip-name row labels - the overlayEnabled/overlayBgEnabled
      // checkbox pattern (NOT the per-stat .overlay-stat-toggle hook; the
      // ui-verify pin queries [data-setting="overlayChipNames"]).
      el('div', { class: 'settings-row' }, [
        el('label', { class: 'boot-toggle' }, [
          el('input', {
            type: 'checkbox',
            class: 'settings-checkbox',
            dataset: { setting: 'overlayChipNames' },
            checked: persisted.chipNames,
            onchange: (ev: Event) => void onChipNamesToggle((ev.target as HTMLInputElement).checked),
          }),
          el('span', { text: 'Use chip names instead of the CPU / GPU labels' }),
        ]),
      ]),
      // M17e (the user addition - "current 500 ms is a bit slow" - M17g:
      // the stock polling rate is now 600 ms): the
      // POLLING-RATE slider - the overlay's telemetry push cadence. The
      // scale-slider pattern (a live ms value label; the change saves
      // through profiles-settings-save and main's reaction RESTARTS the
      // telemetry push with the new interval - a live change, never a
      // next-boot-only one).
      el('div', { class: 'settings-row overlay-poll-ms-row' }, [
        el('span', { class: 'settings-row-label', text: 'Refresh rate' }),
        el('input', {
          type: 'range',
          class: 'settings-poll-ms-slider',
          dataset: { setting: 'overlayPollMs' },
          min: String(OVERLAY_POLL_MS_MIN),
          max: String(OVERLAY_POLL_MS_MAX),
          step: '50',
          value: String(persisted.pollMs),
          oninput: (ev: Event) => {
            const v = Number((ev.target as HTMLInputElement).value);
            pollMsValue.textContent = `${v} ms`;
          },
          onchange: (ev: Event) => void onPollMsChange(Number((ev.target as HTMLInputElement).value)),
        }),
        pollMsValue,
      ]),
    ]);

    // --- Stats card: one tickbox per stat id (data-stat-id; the persisted
    // overlayStats round-trips through profiles-settings-save). The
    // frametime id is NOT a line - it drives the canvas strip visibility.
    // M25: Select All / Hide All buttons + compact stat grid sorted by
    // category (CPU / RAM / GPU / VRAM / FPS / API).
    const onSelectAll = async (): Promise<void> => {
      const all = [...OVERLAY_STAT_IDS];
      if (all.join(',') === persisted.stats.join(',')) return;
      try {
        await api.profilesSettingsSave({ overlayStats: all });
        persisted.stats = all;
        render();
        toast('success', 'All stats shown', '');
      } catch (err) {
        toast('error', 'Overlay stats could not be changed', err instanceof Error ? err.message : String(err));
      }
    };
    const onHideAll = async (): Promise<void> => {
      if (persisted.stats.length === 0) return;
      try {
        await api.profilesSettingsSave({ overlayStats: [] });
        persisted.stats = [];
        render();
        toast('info', 'All stats hidden', '');
      } catch (err) {
        toast('error', 'Overlay stats could not be changed', err instanceof Error ? err.message : String(err));
      }
    };
    const statsCard = el('section', { class: 'card settings-card overlay-stats-card overlay-telemetry-lanes' }, [
      el('div', { class: 'overlay-card-heading' }, [
        el('div', {}, [el('span', { class: 'overlay-card-eyebrow', text: 'TELEMETRY LANES' }), el('h2', { class: 'card-title', text: 'Stats' })]),
        el('span', { class: 'overlay-value-badge', text: `${persisted.stats.length}/${OVERLAY_STAT_IDS.length} visible` }),
      ]),
      el('div', { class: 'overlay-stat-actions' }, [
        el('button', { class: 'btn btn-sm btn-ghost', text: 'Select all', onClick: () => void onSelectAll() }),
        el('button', { class: 'btn btn-sm btn-ghost', text: 'Hide all', onClick: () => void onHideAll() }),
      ]),
      el('div', { class: 'overlay-stat-groups' }, OVERLAY_STAT_GROUPS.map((group) => {
        const visible = group.stats.filter((id) => persisted.stats.includes(id)).length;
        return el('section', { class: 'overlay-stat-group', dataset: { overlayStatGroup: group.id } }, [
          el('div', { class: 'overlay-stat-group-heading' }, [
            el('div', { class: 'overlay-stat-group-copy' }, [
              el('h3', { class: 'overlay-stat-group-title', text: group.label }),
              el('p', { class: 'overlay-stat-group-note', text: group.note }),
            ]),
            el('span', { class: 'overlay-stat-group-count', text: `${visible}/${group.stats.length}` }),
          ]),
          el('div', { class: 'overlay-stat-grid' }, group.stats.map((id) =>
            el('label', { class: 'boot-toggle overlay-stat-toggle' }, [
              el('input', {
                type: 'checkbox',
                class: 'settings-checkbox overlay-stat-checkbox',
                dataset: { statId: id },
                checked: persisted.stats.includes(id),
                onchange: (ev: Event) => void onStatToggle(id, (ev.target as HTMLInputElement).checked),
              }),
              el('span', { text: OVERLAY_STAT_LABELS[id] }),
            ]),
          )),
        ]);
      })),
    ]);

    // --- Appearance card: the color swatch palette (the theme-option
    // pattern - button[data-color-option="#..."]; the chips are
    // CLASS-driven swatch chips, CSP-safe) + the custom hex input
    // (type=color - a plain value applied via CSSOM, never an inline
    // style) + the SIZE slider. RTSS exposes the persisted 0.5x..2x scale
    // values in quarter-size steps.
    // Arc Power additionally owns its optional background controls; the RTSS
    // provider does not expose those controls.
    const colorOptions = OVERLAY_COLOR_PRESETS.map((hex) =>
      el('button', {
        type: 'button',
        class: `theme-option overlay-color-option${persisted.color.toLowerCase() === hex ? ' active' : ''}`,
        dataset: { colorOption: hex },
        title: OVERLAY_COLOR_LABELS[hex],
        onclick: () => void onColorSelect(hex),
      }, [
        el('span', { class: `swatch-chip overlay-swatch-${hex.replace('#', '')}` }),
        el('span', { class: 'theme-option-name', text: OVERLAY_COLOR_LABELS[hex] }),
      ]),
    );
    const customColor = el('input', {
      type: 'color',
      class: 'settings-color-input',
      value: persisted.color,
      title: 'Custom overlay color',
      onchange: (ev: Event) => void onColorSelect((ev.target as HTMLInputElement).value),
    });
    const labelColorInput = el('input', {
      type: 'color', class: 'settings-color-input overlay-label-color-input', value: persisted.labelColor,
      title: 'Color for overlay headers and labels',
      onchange: (ev: Event) => void onOverlaySideColorChange('label', (ev.target as HTMLInputElement).value),
    });
    const valueColorInput = el('input', {
      type: 'color', class: 'settings-color-input overlay-value-color-input', value: persisted.valueColor,
      title: 'Color for overlay values',
      onchange: (ev: Event) => void onOverlaySideColorChange('value', (ev.target as HTMLInputElement).value),
    });
    const formatScale = (value: number) => `${Number(value.toFixed(2))}x`;
    const scaleValue = el('span', { class: 'settings-scale-value', text: formatScale(persisted.scale) });
    const bgOpacityValue = el('span', { class: 'settings-scale-value', text: `${Math.round(persisted.backgroundOpacity * 100)}%` });
    // M7b (fix 4): the Background section - the box toggle, the color
    // swatches + custom hex (the overlay-color-option pattern, but
    // data-bg-color-option) + the 0-100 opacity slider (the scale-slider
    // pattern with a live value label). Every control saves through
    // profiles-settings-save; main's onOverlaySettings then applies +
    // pushes 'overlay:settings' so the box re-renders immediately.
    // M9: the position select moves into the Appearance card (the
    // standalone Position card is REMOVED - the same row pattern as the
    // Size row; the .settings-position-select class survives).
    const positionSelect = buildDropdown(persisted.position, OVERLAY_POSITIONS.map((p) => ({
      value: p,
      label: OVERLAY_POSITION_LABELS[p],
    })), {
      className: 'settings-position-select',
      ariaLabel: 'Overlay position',
      onChange: (value) => void onPositionChange(value),
    });
    const backgroundControls = persisted.renderer === 'capframex' ? [
      el('div', { class: 'settings-row overlay-background-row' }, [
        el('span', { class: 'settings-row-label', text: 'Background' }),
        el('label', { class: 'boot-toggle overlay-background-toggle-label', title: 'Show a colored background behind the Arc Power Overlay.' }, [
          el('input', { type: 'checkbox', class: 'settings-checkbox overlay-background-toggle', dataset: { setting: 'overlayBgEnabled' }, checked: persisted.backgroundEnabled, onchange: (ev: Event) => void onBackgroundEnabledToggle((ev.target as HTMLInputElement).checked) }),
          el('span', { text: 'Show background' }),
        ]),
      ]),
      el('div', { class: 'settings-row overlay-background-color-row' }, [
        el('span', { class: 'settings-row-label', text: 'Background color' }),
        el('input', { type: 'color', class: 'settings-color-input settings-background-color-input', value: persisted.backgroundColor, onchange: (ev: Event) => void onBackgroundColorChange((ev.target as HTMLInputElement).value) }),
      ]),
      el('div', { class: 'settings-row overlay-background-opacity-row' }, [
        el('span', { class: 'settings-row-label', text: 'Opacity' }),
        el('input', { type: 'range', class: 'settings-background-opacity-slider', min: 0, max: 100, step: 1, value: String(Math.round(persisted.backgroundOpacity * 100)), oninput: (ev: Event) => { bgOpacityValue.textContent = `${(ev.target as HTMLInputElement).value}%`; }, onchange: (ev: Event) => void onBackgroundOpacityChange(Number((ev.target as HTMLInputElement).value)) }),
        bgOpacityValue,
      ]),
    ] : [];
    const appearanceCard = el('section', { class: 'card settings-card overlay-appearance-card' }, [
      el('div', { class: 'overlay-card-heading' }, [
        el('div', {}, [el('span', { class: 'overlay-card-eyebrow', text: 'VISUAL SYSTEM' }), el('h2', { class: 'card-title', text: 'Visual System' })]),
        el('span', { class: 'overlay-value-badge', text: persisted.renderer === 'capframex' ? 'ARC POWER' : 'CLASSIC' }),
      ]),
      el('div', { class: 'overlay-color-options' }, [
        ...colorOptions,
        el('label', { class: 'overlay-custom-color' }, [
          el('span', { class: 'settings-row-label', text: 'Custom' }),
          customColor,
        ]),
      ]),
      el('div', { class: 'settings-row overlay-label-color-row' }, [
        el('span', { class: 'settings-row-label', text: 'Left row color' }), labelColorInput,
      ]),
      el('div', { class: 'settings-row overlay-value-color-row' }, [
        el('span', { class: 'settings-row-label', text: 'Right row color' }), valueColorInput,
      ]),
      el('div', { class: 'settings-row overlay-temperature-unit-row' }, [
        el('span', { class: 'settings-row-label', text: 'Temperature unit' }),
        el('label', { class: 'boot-toggle overlay-temperature-unit-toggle-label', title: 'Use Celsius when off, Fahrenheit when on, in both RTSS and Arc Power overlays.' }, [
          el('input', {
            type: 'checkbox',
            class: 'settings-checkbox overlay-temperature-unit-toggle',
            dataset: { setting: 'overlayTemperatureUnit' },
            checked: persisted.temperatureUnit === 'F',
            disabled: temperatureUnitSaving,
            onchange: (ev: Event) => void onTemperatureUnitChange((ev.target as HTMLInputElement).checked ? 'F' : 'C'),
          }),
          el('span', { text: 'Use Fahrenheit (°F)' }),
        ]),
      ]),
      el('div', { class: 'settings-row overlay-scale-row' }, [
        el('span', { class: 'settings-row-label', text: 'Size' }),
        el('input', {
          type: 'range',
          class: 'settings-scale-slider',
          min: 0.5,
          max: 2,
          step: 0.25,
          value: String(persisted.scale),
          oninput: (ev: Event) => {
            const v = Number((ev.target as HTMLInputElement).value);
            const stepped = Math.round(v * 4) / 4;
            scaleValue.textContent = formatScale(stepped);
          },
          onchange: (ev: Event) => void onScaleChange(Number((ev.target as HTMLInputElement).value)),
        }),
        scaleValue,
      ]),
      ...backgroundControls,
    ]);

    // M25: use the Recording modal while requiring a modifier for global
    // overlay shortcuts, then display the complete accelerator.
    const hotkeyInput = el('button', {
      type: 'button',
      class: 'recording-hotkey settings-hotkey-input',
      'aria-label': `HUD overlay hotkey: ${displayOverlayHotkey(persisted.hotkeyLetter)}`,
      text: displayOverlayHotkey(persisted.hotkeyLetter),
      title: 'Choose the key combination for the overlay shortcut',
      onClick: () => {
        void showRecordingHotkeyDialog('HUD overlay', displayOverlayHotkey(persisted.hotkeyLetter), { requireModifier: true }).then(async (next) => {
          if (next === null) {
            hotkeyInput.focus();
            return;
          }
          await onHotkeyLetterChange(next);
          root.querySelector<HTMLButtonElement>('.settings-hotkey-input:not(.settings-advanced-hotkey-input)')?.focus();
        });
      },
    });
    const advancedHotkeyInput = el('button', {
      type: 'button',
      class: 'recording-hotkey settings-hotkey-input settings-advanced-hotkey-input',
      'aria-label': `Advanced overlay hotkey: ${displayOverlayHotkey(persisted.advHotkeyLetter)}`,
      text: displayOverlayHotkey(persisted.advHotkeyLetter),
      title: 'Choose the key combination for the advanced overlay shortcut',
      onClick: () => {
        void showRecordingHotkeyDialog('Advanced overlay', displayOverlayHotkey(persisted.advHotkeyLetter), { requireModifier: true }).then(async (next) => {
          if (next === null) {
            advancedHotkeyInput.focus();
            return;
          }
          await onAdvancedHotkeyLetterChange(next);
          root.querySelector<HTMLButtonElement>('.settings-advanced-hotkey-input')?.focus();
        });
      },
    });
    const hotkeyOff = el('button', {
      type: 'button', class: 'overlay-hotkey-none', text: 'None',
      'aria-label': 'Turn off HUD overlay shortcut', title: 'Disable the HUD overlay shortcut',
      disabled: persisted.hotkeyLetter === 'None',
      onClick: () => void onHotkeyLetterChange('None'),
    });
    const advancedHotkeyOff = el('button', {
      type: 'button', class: 'overlay-hotkey-none', text: 'None',
      'aria-label': 'Turn off advanced overlay shortcut', title: 'Disable the advanced overlay shortcut',
      disabled: persisted.advHotkeyLetter === 'None',
      onClick: () => void onAdvancedHotkeyLetterChange('None'),
    });
    const advancedPositionSelect = buildDropdown(persisted.advPosition, ADVANCED_OVERLAY_POSITIONS.map((p) => ({
      value: p,
      label: ADVANCED_OVERLAY_POSITION_LABELS[p],
    })), {
      className: 'settings-position-select settings-advanced-position-select',
      ariaLabel: 'Advanced overlay position',
      onChange: (value) => void onAdvancedPositionChange(value),
    });
    const hotkeyCard = el('section', { class: 'card settings-card overlay-hotkey-card overlay-advanced-card' }, [
      el('div', { class: 'overlay-card-heading' }, [
        el('div', {}, [el('h2', { class: 'card-title', text: 'Shortcuts and Position' })]),
        el('span', { class: 'overlay-value-badge', text: persisted.advEnabled ? 'ENABLED' : 'READY' }),
      ]),
      el('p', { class: 'overlay-card-description', text: 'Configure the RTSS HUD shortcut and the anchored interactive panel.' }),
      el('div', { class: 'overlay-subsection-label', text: 'HUD shortcut' }),
      el('div', { class: 'settings-row overlay-hotkey-row' }, [
        el('span', { class: 'settings-row-label', text: 'Monitor' }),
        el('div', { class: 'overlay-hotkey-controls' }, [hotkeyInput, hotkeyOff]),
      ]),
      // M9: keep the stock Monitor position directly below its hotkey,
      // matching the Advanced overlay's hotkey/edge grouping.
      el('div', { class: 'settings-row overlay-position-row' }, [
        el('span', { class: 'settings-row-label', text: 'Position' }),
        positionSelect,
      ]),
      persisted.hotkeyLetter !== 'None' && overlayState && overlayState.exists && overlayState.hotkeyRegistered === false
        ? el('p', { class: 'card-note boot-hint overlay-hotkey-fail', text: `The ${persisted.hotkeyLetter} shortcut could not be registered - another application may be using it.` })
        : null,
      el('hr', { class: 'overlay-hotkey-divider' }),
      el('div', { class: 'overlay-subsection-label', text: 'Advanced panel' }),
      el('div', { class: 'settings-row overlay-advanced-hotkey-row' }, [
        el('span', { class: 'settings-row-label', text: 'Advanced' }),
        el('div', { class: 'overlay-hotkey-controls' }, [advancedHotkeyInput, advancedHotkeyOff]),
      ]),
      el('div', { class: 'settings-row overlay-advanced-position-row' }, [
        el('span', { class: 'settings-row-label', text: 'Edge' }),
        advancedPositionSelect,
      ]),
      persisted.advHotkeyLetter !== 'None' && advancedOverlayState && advancedOverlayState.exists && advancedOverlayState.hotkeyRegistered === false
        ? el('p', { class: 'card-note boot-hint overlay-hotkey-fail', text: `The CTRL + ${persisted.advHotkeyLetter.toUpperCase()} hotkey could not be registered - another application may be using it.` })
        : null,
    ]);

    const workspace = el('div', { class: 'overlay-settings-workspace' }, [generalCard, appearanceCard, displaysCard]);
    clear(root);
    root.append(workspace, layoutsCard, statsCard, hotkeyCard);
  };

  // --- M6 handlers (every save goes through profiles-settings-save;
  // main's onOverlaySettings then applies + pushes 'overlay:settings' to
  // the overlay window so the HUD re-renders immediately).

  const onRendererSelect = async (nextRenderer: OverlayRenderer): Promise<void> => {
    if (!isValidOverlayRenderer(nextRenderer) || nextRenderer === persisted.renderer) return;
    const previous = persisted.renderer;
    persisted.renderer = nextRenderer;
    render();
    try {
      await api.profilesSettingsSave({ overlayRenderer: nextRenderer });
      toast('success', nextRenderer === 'capframex' ? 'Hook-free overlay selected' : 'RTSS overlay selected', nextRenderer === 'capframex'
        ? 'Arc Power will render the grouped performance HUD directly.'
        : 'RTSS will render the native telemetry HUD.');
      await refresh();
    } catch (err) {
      persisted.renderer = previous;
      toast('error', 'Overlay provider could not be changed', err instanceof Error ? err.message : String(err));
      render();
    }
  };

  // M6-amd3: the enable toggle (moved from the Settings page; the same
  // read-modify-write save + the honest error revert).
  const onOverlayEnabledToggle = async (checked: boolean): Promise<void> => {
    const box = root.querySelector<HTMLInputElement>('.settings-checkbox[data-setting="overlayEnabled"]');
    try {
      await api.profilesSettingsSave({ overlayEnabled: checked });
      persisted.enabled = checked;
      toast(checked ? 'success' : 'info', checked ? 'Overlay enabled' : 'Overlay disabled', '');
      await refresh();
    } catch (err) {
      toast('error', 'Overlay could not be changed', err instanceof Error ? err.message : String(err));
      if (box) box.checked = persisted.enabled;
      return;
    }
  };

  // M17b: the chip-name row labels toggle (the same profiles-settings-save
  // pattern as the enable toggle - the honest error revert on failure).
  const onChipNamesToggle = async (checked: boolean): Promise<void> => {
    const box = root.querySelector<HTMLInputElement>('.settings-checkbox[data-setting="overlayChipNames"]');
    try {
      await api.profilesSettingsSave({ overlayChipNames: checked });
      persisted.chipNames = checked;
      toast(checked ? 'success' : 'info', checked ? 'Chip names shown' : 'Stock labels restored', '');
      render();
    } catch (err) {
      toast('error', 'Chip names could not be changed', err instanceof Error ? err.message : String(err));
      if (box) box.checked = persisted.chipNames;
      return;
    }
  };

  const onRtssStartupToggle = async (checked: boolean): Promise<void> => {
    if (rtssStartupBusy) return;
    rtssStartupBusy = true;
    render();
    try {
      const next = await api.rtssStartupSet(checked);
      if (checked && (!next.capable || !next.registered || !next.rtssOnBoot)) {
        throw new Error('RTSS startup registration could not be verified.');
      }
      rtssStartupState = next;
      toast(checked ? 'success' : 'info', checked ? 'RTSS will start with Windows' : 'RTSS Windows startup disabled', '');
    } catch (err) {
      toast('error', 'RTSS startup could not be changed', err instanceof Error ? err.message : String(err));
    } finally {
      rtssStartupBusy = false;
      await refresh();
    }
  };
  let monitoredDeviceSaveQueue: Promise<void> = Promise.resolve();
  let monitoredDeviceRevision = 0;
  let pendingMonitoredKeys: string[] | null = null;
  // M35: per-GPU monitoring selection. The first toggle converts the legacy
  // all-GPU default into an explicit durable-key list; the last checked GPU
  // is protected so the overlay never becomes an accidental blank panel.
  const onMonitoredDeviceToggle = async (deviceKey: string, checked: boolean): Promise<void> => {
    const available = [...new Set(overlayDevices
      .map((device) => typeof device.deviceKey === 'string' ? device.deviceKey.trim() : '')
      .filter((key) => key.length > 0))];
    const availableSet = new Set(available);
    const saved = (pendingMonitoredKeys ?? persisted.monitoredDeviceKeys)
      ?.map((key) => key.trim())
      .filter((key, index, keys) => availableSet.has(key) && keys.indexOf(key) === index)
      ?? [];
    const current = saved.length > 0 ? saved : available;
    const next = checked
      ? (current.includes(deviceKey) ? current : [...current, deviceKey])
      : current.filter((key) => key !== deviceKey);
    const box = root.querySelector<HTMLInputElement>(`input[data-setting="overlayDeviceKeys"][data-device-key="${CSS.escape(deviceKey)}"]`);
    if (next.length === 0) {
      if (box) box.checked = true;
      toast('info', 'Keep one GPU selected', 'The overlay needs at least one monitored GPU.');
      return;
    }
    const previous = [...current];
    const nextKeys = [...new Set(next)];
    const revision = ++monitoredDeviceRevision;
    pendingMonitoredKeys = nextKeys;
    // Optimistically keep the latest selection as the source for a second
    // click while the first IPC save is still in flight. The queue preserves
    // save order, and the revision guard prevents an older response from
    // rolling back a newer selection.
    persisted.monitoredDeviceKeys = nextKeys;
    const save = monitoredDeviceSaveQueue
      .catch(() => { /* a failed older save must not block the latest one */ })
      .then(async () => {
        try {
          await api.profilesSettingsSave({ overlayDeviceKeys: nextKeys });
          if (revision === monitoredDeviceRevision) {
            pendingMonitoredKeys = null;
            toast('success', 'Overlay GPU monitoring updated', `${nextKeys.length} GPU${nextKeys.length === 1 ? '' : 's'} selected.`);
            render();
          }
        } catch (err) {
          if (revision === monitoredDeviceRevision) {
            pendingMonitoredKeys = null;
            persisted.monitoredDeviceKeys = previous;
            if (box) box.checked = previous.includes(deviceKey);
            toast('error', 'Overlay GPU monitoring could not be changed', err instanceof Error ? err.message : String(err));
          }
        }
      });
    monitoredDeviceSaveQueue = save;
    await save;
  };


  // M17e (the user addition): the polling-rate slider - the same
  // profiles-settings-save pattern as the scale/opacity handlers (the
  // clamped value + the honest error revert; main's reaction restarts the
  // telemetry push with the new interval - the live restart).
  const onPollMsChange = async (ms: number): Promise<void> => {
    const clamped = clampOverlayPollMs(ms);
    if (clamped === persisted.pollMs) return;
    const slider = root.querySelector<HTMLInputElement>('.settings-poll-ms-slider');
    const label = root.querySelector<HTMLElement>('.settings-poll-ms-value');
    try {
      await api.profilesSettingsSave({ overlayPollMs: clamped });
      persisted.pollMs = clamped;
      toast('success', 'Overlay refresh rate changed', `The overlay reads every ${clamped} ms now.`);
    } catch (err) {
      toast('error', 'Overlay refresh rate could not be changed', err instanceof Error ? err.message : String(err));
      if (slider) slider.value = String(persisted.pollMs);
      if (label) label.textContent = `${persisted.pollMs} ms`;
      return;
    }
  };

  const onStatToggle = async (statId: string, checked: boolean): Promise<void> => {
    const box = root.querySelector<HTMLInputElement>(`.overlay-stat-checkbox[data-stat-id="${statId}"]`);
    const next = checked
      ? (persisted.stats.includes(statId) ? persisted.stats : [...persisted.stats, statId])
      : persisted.stats.filter((id) => id !== statId);
    if (next.join(',') === persisted.stats.join(',')) return;
    const syncStatCounts = (): void => {
      const totalBadge = root.querySelector<HTMLElement>('.overlay-stats-card .overlay-value-badge');
      if (totalBadge) totalBadge.textContent = `${persisted.stats.length}/${OVERLAY_STAT_IDS.length} visible`;
      for (const group of OVERLAY_STAT_GROUPS) {
        const count = root.querySelector<HTMLElement>(`[data-overlay-stat-group="${group.id}"] .overlay-stat-group-count`);
        if (count) count.textContent = `${group.stats.filter((id) => persisted.stats.includes(id)).length}/${group.stats.length}`;
      }
    };
    try {
      await api.profilesSettingsSave({ overlayStats: next });
      persisted.stats = next;
      toast(checked ? 'success' : 'info', `Overlay ${OVERLAY_STAT_LABELS[statId]} ${checked ? 'shown' : 'hidden'}`, '');
      // Keep the checkbox node alive so Space/Tab navigation continues
      // through the grouped lanes after a save. Only the derived counts need
      // to change for an individual stat toggle.
      syncStatCounts();
    } catch (err) {
      toast('error', 'Overlay stats could not be changed', err instanceof Error ? err.message : String(err));
      if (box) box.checked = persisted.stats.includes(statId);
      return;
    }
  };

  const syncColorSwatches = (hex: string): void => {
    root.querySelectorAll<HTMLElement>('.overlay-color-option').forEach((b) => {
      b.classList.toggle('active', (b.dataset.colorOption ?? '').toLowerCase() === hex.toLowerCase());
    });
    const custom = root.querySelector<HTMLInputElement>('.settings-color-input');
    if (custom && custom.value.toLowerCase() !== hex.toLowerCase()) custom.value = hex;
  };

  // M24: the theme row handler - the same profiles-settings-save pattern as
  // the color handler (toast + the .active class flip; the overlay itself
  // re-renders on the push - the save + the push are one main-side flow).
  const onColorSelect = async (hex: string): Promise<void> => {
    if (!isValidOverlayColor(hex)) {
      toast('error', 'Overlay color', 'The color must be a 6-digit hex value (like #ffffff).');
      return;
    }
    const normalized = hex.toLowerCase();
    if (normalized === persisted.color.toLowerCase()) return;
    const previous = persisted.color;
    // Apply the swatch highlight immediately - the overlay itself
    // re-renders on the push (the save + the push are one main-side flow).
    syncColorSwatches(normalized);
    persisted.color = normalized;
    persisted.labelColor = normalized;
    persisted.valueColor = normalized;
    try {
      await api.profilesSettingsSave({ overlayColor: normalized });
      toast('success', 'Overlay color changed', `${OVERLAY_COLOR_LABELS[normalized] ?? 'Custom'} - the overlay text updates immediately.`);
    } catch (err) {
      toast('error', 'Overlay color could not be changed', err instanceof Error ? err.message : String(err));
      persisted.color = previous;
      persisted.labelColor = previous;
      persisted.valueColor = previous;
      syncColorSwatches(previous);
    }
  };

  const onOverlaySideColorChange = async (side: 'label' | 'value', hex: string): Promise<void> => {
    if (!isValidOverlayColor(hex)) return;
    const normalized = hex.toLowerCase();
    const key = side === 'label' ? 'labelColor' : 'valueColor';
    const previous = persisted[key];
    persisted[key] = normalized;
    try {
      await api.profilesSettingsSave(side === 'label'
        ? { overlayLabelColor: normalized }
        : { overlayValueColor: normalized });
      toast('success', `${side === 'label' ? 'Left row' : 'Right row'} color changed`, 'The overlay updates immediately.');
    } catch (err) {
      persisted[key] = previous;
      const input = root.querySelector<HTMLInputElement>(side === 'label' ? '.overlay-label-color-input' : '.overlay-value-color-input');
      if (input) input.value = previous;
      toast('error', 'Overlay color could not be changed', err instanceof Error ? err.message : String(err));
    }
  };

  let temperatureUnitSaving = false;
  const onTemperatureUnitChange = createOverlayTemperatureUnitChangeHandler({
    getCurrentUnit: () => persisted.temperatureUnit,
    setCurrentUnit: (unit) => { persisted.temperatureUnit = unit; },
    save: (unit) => api.profilesSettingsSave({ overlayTemperatureUnit: unit }),
    getToggle: () => root.querySelector<HTMLInputElement>('.overlay-temperature-unit-toggle'),
    setSaving: (saving) => { temperatureUnitSaving = saving; },
    onSaved: (unit) => toast('success', 'Temperature unit changed', `Both overlays now use °${unit}.`),
    onError: (err) => toast('error', 'Temperature unit could not be changed', err instanceof Error ? err.message : String(err)),
  });

  const onScaleChange = async (scale: number): Promise<void> => {
    const clamped = clampOverlayScale(scale);
    if (clamped === persisted.scale) return;
    const slider = root.querySelector<HTMLInputElement>('.settings-scale-slider');
    try {
      await api.profilesSettingsSave({ overlayScale: clamped });
      persisted.scale = clamped;
      toast('success', 'Overlay size changed', 'The overlay resizes immediately.');
    } catch (err) {
      toast('error', 'Overlay size could not be changed', err instanceof Error ? err.message : String(err));
      if (slider) slider.value = String(persisted.scale);
      return;
    }
  };

  const onBackgroundEnabledToggle = async (checked: boolean): Promise<void> => {
    const box = root.querySelector<HTMLInputElement>('.overlay-background-toggle');
    try {
      await api.profilesSettingsSave({ overlayBgEnabled: checked });
      persisted.backgroundEnabled = checked;
    } catch (err) {
      if (box) box.checked = persisted.backgroundEnabled;
      toast('error', 'Overlay background could not be changed', err instanceof Error ? err.message : String(err));
    }
  };

  const onBackgroundColorChange = async (color: string): Promise<void> => {
    if (!isValidOverlayColor(color)) return;
    const input = root.querySelector<HTMLInputElement>('.settings-background-color-input');
    const previous = persisted.backgroundColor;
    persisted.backgroundColor = color.toLowerCase();
    try {
      await api.profilesSettingsSave({ overlayBgColor: persisted.backgroundColor });
    } catch (err) {
      persisted.backgroundColor = previous;
      if (input) input.value = previous;
      toast('error', 'Overlay background color could not be changed', err instanceof Error ? err.message : String(err));
    }
  };

  const onBackgroundOpacityChange = async (percent: number): Promise<void> => {
    const value = clampOverlayBgOpacity(percent / 100);
    const slider = root.querySelector<HTMLInputElement>('.settings-background-opacity-slider');
    try {
      await api.profilesSettingsSave({ overlayBgOpacity: value });
      persisted.backgroundOpacity = value;
    } catch (err) {
      if (slider) slider.value = String(Math.round(persisted.backgroundOpacity * 100));
      toast('error', 'Overlay background opacity could not be changed', err instanceof Error ? err.message : String(err));
    }
  };

  const onPositionChange = async (position: string): Promise<void> => {
    if (!isValidOverlayPosition(position) || position === persisted.position) return;
    const select = root.querySelector<DropdownElement>('.settings-position-select');
    try {
      await api.profilesSettingsSave({ overlayPosition: position });
      persisted.position = position;
      toast('success', 'Overlay position changed', `${OVERLAY_POSITION_LABELS[position]} - the overlay moves immediately.`);
    } catch (err) {
      toast('error', 'Overlay position could not be changed', err instanceof Error ? err.message : String(err));
      if (select) select.value = persisted.position;
      return;
    }
  };

  const onHotkeyLetterChange = async (letter: string): Promise<void> => {
    const input = root.querySelector<HTMLButtonElement>('.settings-hotkey-input:not(.settings-advanced-hotkey-input)');
    const v = letter.trim();
    if (v !== 'None' && !/^(?:Control|Alt|Shift)(?:\+(?:Control|Alt|Shift)){0,2}\+(?:[A-Z0-9]|F(?:[1-9]|1[0-9]|2[0-4]))$/i.test(v)) {
      toast('error', 'Overlay hotkey', 'Use a modifier and a letter, number, or function key.');
      if (input) input.textContent = displayOverlayHotkey(persisted.hotkeyLetter);
      return;
    }
    try {
      await api.profilesSettingsSave({ overlayHotkeyLetter: v });
      persisted.hotkeyLetter = v;
      if (input) {
        input.textContent = v;
        input.setAttribute('aria-label', `HUD overlay hotkey: ${v}`);
      }
      toast('success', 'Overlay hotkey changed', v === 'None' ? 'The HUD overlay shortcut is off.' : `The overlay toggles with ${v}.`);
    } catch (err) {
      toast('error', 'Overlay hotkey could not be changed', err instanceof Error ? err.message : String(err));
      if (input) input.textContent = displayOverlayHotkey(persisted.hotkeyLetter);
      return;
    }
    // The register-failure note must follow the live registration state
    // (the letter save re-registers through main's hotkey seam).
    await refresh();
  };

  // --- M23: the ADVANCED card handlers (the same profiles-settings-save
  // pattern as the HUD card - the honest revert on error). The COLLISION
  // RULE is enforced BOTH in the renderer (the toast below) AND at the
  // ENVELOPE (ipc-core rejects a patch whose advanced letter equals the HUD
  // letter - and symmetrically a HUD letter equal to the advanced one). The
  // envelope's rejection surfaces here as the honest toast + input revert.

  const onAdvancedEnabledToggle = async (checked: boolean): Promise<void> => {
    const box = root.querySelector<HTMLInputElement>('.settings-checkbox[data-setting="advancedOverlayEnabled"]');
    try {
      await api.profilesSettingsSave({ advancedOverlayEnabled: checked });
      persisted.advEnabled = checked;
      toast(checked ? 'success' : 'info', checked ? 'Advanced overlay enabled' : 'Advanced overlay disabled', '');
      await refresh();
    } catch (err) {
      toast('error', 'Advanced overlay could not be changed', err instanceof Error ? err.message : String(err));
      if (box) box.checked = persisted.advEnabled;
      return;
    }
  };

  const onAdvancedPositionChange = async (position: string): Promise<void> => {
    if (!isValidAdvancedOverlayPosition(position) || position === persisted.advPosition) return;
    const select = root.querySelector<DropdownElement>('.settings-advanced-position-select');
    try {
      await api.profilesSettingsSave({ advancedOverlayPosition: position });
      persisted.advPosition = position;
      toast('success', 'Advanced overlay edge changed', `${ADVANCED_OVERLAY_POSITION_LABELS[position]} - the panel moves immediately.`);
    } catch (err) {
      toast('error', 'Advanced overlay edge could not be changed', err instanceof Error ? err.message : String(err));
      if (select) select.value = persisted.advPosition;
      return;
    }
  };

  const onAdvancedHotkeyLetterChange = async (letter: string): Promise<void> => {
    const input = root.querySelector<HTMLButtonElement>('.settings-advanced-hotkey-input');
    const v = letter.trim();
    if (v !== 'None' && !/^(?:Control|Alt|Shift)(?:\+(?:Control|Alt|Shift)){0,2}\+(?:[A-Z0-9]|F(?:[1-9]|1[0-9]|2[0-4]))$/i.test(v)) {
      toast('error', 'Advanced overlay hotkey', 'Use a modifier and a letter, number, or function key.');
      if (input) input.textContent = displayOverlayHotkey(persisted.advHotkeyLetter);
      return;
    }
    try {
      await api.profilesSettingsSave({ advancedOverlayHotkeyLetter: v });
      persisted.advHotkeyLetter = v;
      if (input) {
        input.textContent = v;
        input.setAttribute('aria-label', `Advanced overlay hotkey: ${v}`);
      }
      toast('success', 'Advanced overlay hotkey changed', v === 'None' ? 'The advanced overlay shortcut is off.' : `The panel toggles with ${v}.`);
    } catch (err) {
      toast('error', 'Advanced overlay hotkey could not be changed', err instanceof Error ? err.message : String(err));
      if (input) input.textContent = displayOverlayHotkey(persisted.advHotkeyLetter);
      return;
    }
    // The register-failure note must follow the live registration state
    // (the letter save re-registers through main's second hotkey seam).
    await refresh();
  };

  render();
}
