// Arc Power - Overlay view (Monitoring > Overlay).
//
// The view owns the general HUD behavior, monitor selection, shortcuts and the
// single Overlay Editor. Layouts, metrics, the truthful preview and all visual
// options now live in one card (components/overlay-editor-card.ts); the old
// Layouts / Stats / Appearance cards are gone.
//
// Every save still goes through the existing channels: profiles-settings-save
// for behavior/visuals, overlay-layout-* for layouts, and the existing
// overlay:settings push drives the HUD.

import { el, clear } from '../dom.ts';
import type { PageContext } from '../router.ts';
import { api } from '../ipc.ts';
import { toast } from '../components/toast.ts';
import { buildDropdown, type DropdownElement } from '../components/dropdown.ts';
import { showRecordingHotkeyDialog } from '../components/recording-hotkey-dialog.ts';
import { createOverlayEditorCard } from '../components/overlay-editor-card.ts';
import { getLatestFpsSample } from '../log-state.ts';
import {
  OVERLAY_STATS_DEFAULT,
  OVERLAY_POLL_MS_MIN,
  OVERLAY_POLL_MS_MAX,
  isValidOverlayPosition,
  isValidOverlayColor,
  isValidOverlayTemperatureUnit,
  normalizeOverlayRenderer,
  clampOverlayScale,
  clampOverlayPollMs,
  clampOverlayBgOpacity,
  OVERLAY_BG_COLOR_DEFAULT,
  // M23: the ADVANCED overlay's anchored-edge mirror.
  ADVANCED_OVERLAY_POSITIONS,
  ADVANCED_OVERLAY_POSITION_LABELS,
  isValidAdvancedOverlayPosition,
} from '../pure/overlay.ts';
import { dedupeOverlayDevices, overlayDeviceOrder } from '../pure/overlay-routing.ts';
import { formatAccelerator, HOTKEY_OFF_LABEL, isHotkeyOff } from '../pure/accelerator.ts';
import { OVERLAY_RENDERER_META } from '../pure/overlay-capabilities.ts';
import type { OverlayEditorTelemetry, OverlayEditorVisuals } from '../components/overlay-editor-card.ts';
import type { ArcPowerPanelSample } from '../pure/arcpower-panel.ts';
import type {
  AdvancedOverlayState,
  OverlayPosition,
  OverlayRenderer,
  OverlayState,
  ProfileSettingsState,
  RtssStartupState,
} from '../types.ts';

let overlayHeroStatusHost: HTMLElement | null = null;
let overlayHeroStatusGeneration = 0;
let overlayEditorDestroy: (() => void) | null = null;

/** Clear the Monitoring hero's Overlay status slot (view switch / leave). */
export function clearOverlayHeroStatus(): void {
  overlayHeroStatusGeneration += 1;
  overlayEditorDestroy?.();
  overlayEditorDestroy = null;
  overlayHeroStatusHost?.replaceChildren();
  overlayHeroStatusHost = null;
}

export function renderOverlaySettings(container: HTMLElement, ctx: PageContext, heroStatusHost?: HTMLElement): void {
  const generation = ++overlayHeroStatusGeneration;
  overlayEditorDestroy?.();
  overlayEditorDestroy = null;
  overlayHeroStatusHost = heroStatusHost ?? null;
  overlayHeroStatusHost?.replaceChildren();
  clear(container);
  container.append(
    el('div', { id: 'overlay-settings-root', class: 'overlay-settings-root' }, [el('p', { class: 'page-subtitle', text: 'Loading settings...' })]),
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
  integrated?: boolean;
  mobile?: boolean;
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
  backgroundColor: string;
  backgroundOpacity: number;
  stats: string[];
  monitoredDeviceKeys: string[] | null;
  pollMs: number;
  advEnabled: boolean;
  advHotkeyLetter: string;
  advPosition: 'left' | 'right';
}

function paintOverlayHotkeyButton(input: HTMLButtonElement | null, label: string, value: string): void {
  if (!input) return;
  const display = formatAccelerator(value);
  input.textContent = display;
  input.setAttribute('aria-label', `${label} hotkey: ${display}`);
}

async function mount(ctx: PageContext, container: HTMLElement, generation: number): Promise<void> {
  const root = container.querySelector('#overlay-settings-root') as HTMLElement;
  // Stale-mount guard: clearOverlayHeroStatus() bumps the generation when
  // the user leaves mid-load. An abandoned mount must bail before painting
  // or creating the editor (which subscribes to the store) into the
  // detached root - otherwise it orphans an editor + subscription.
  const isStaleMount = (): boolean => generation !== overlayHeroStatusGeneration || !root.isConnected;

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
      renderer: normalizeOverlayRenderer(s.overlayRenderer) ?? 'rtss',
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
      backgroundColor: isValidOverlayColor(s.overlayBgColor) ? s.overlayBgColor : OVERLAY_BG_COLOR_DEFAULT,
      backgroundOpacity: clampOverlayBgOpacity(s.overlayBgOpacity),
      stats: Array.isArray(s.overlayStats) ? s.overlayStats : [...OVERLAY_STATS_DEFAULT],
      monitoredDeviceKeys: Array.isArray(s.overlayDeviceKeys)
        ? s.overlayDeviceKeys.filter((key: unknown): key is string => typeof key === 'string' && key.length > 0)
        : null,
      pollMs: clampOverlayPollMs(s.overlayPollMs),
      advEnabled: s.advancedOverlayEnabled === true,
      advHotkeyLetter: typeof s.advancedOverlayHotkeyLetter === 'string'
        && s.advancedOverlayHotkeyLetter.length <= 40
        ? s.advancedOverlayHotkeyLetter
        : 'P',
      advPosition: isValidAdvancedOverlayPosition(s.advancedOverlayPosition) ? s.advancedOverlayPosition : 'right',
    };
  } catch (err) {
    if (isStaleMount()) return;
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
  let advancedOverlayState: AdvancedOverlayState | null = null;
  try {
    advancedOverlayState = await api.advancedOverlayGetState();
  } catch { /* the card degrades to the persisted state */ }
  try {
    rtssStartupState = await api.rtssStartupGet();
  } catch { /* the card degrades to a disabled/unavailable state */ }

  if (isStaleMount()) return;

  const deviceOptions = [...new Map(overlayDevices
    .filter((device) => typeof device.deviceKey === 'string' && device.deviceKey.trim().length > 0)
    .map((device) => [device.deviceKey!.trim(), device] as const)).values()];
  const availableKeys = deviceOptions.map((device) => device.deviceKey!.trim());
  const savedKeys = persisted.monitoredDeviceKeys
    ?.map((key) => key.trim())
    .filter((key, index, keys) => availableKeys.includes(key) && keys.indexOf(key) === index)
    ?? [];
  const monitoredKeys = savedKeys.length > 0 ? savedKeys : availableKeys;
  const editorDevices = deviceOptions.map((device, index) => ({
    key: device.deviceKey!.trim(),
    name: typeof device.name === 'string' && device.name.length > 0 ? device.name : `GPU ${index + 1}`,
    integrated: device.integrated === true,
    mobile: device.mobile === true,
    displayActive: device.displayActive === true || device.osController?.displayActive === true,
  }));
  const currentEditorDevice = editorDevices.find((device) => monitoredKeys.includes(device.key))
    ?? editorDevices[0]
    ?? null;

  const paintHero = (): void => {
    const liveOverlay = persisted.enabled && (overlayState?.provider === 'rtss'
      ? overlayState.available === true
      : overlayState?.exists === true);
    const liveHotkey = overlayState?.hotkeyRegistered !== false;
    const rendererLabel = OVERLAY_RENDERER_META[persisted.renderer].label;
    const heroStatus = el('div', { class: 'overlay-hero-status', dataset: { status: liveOverlay ? 'active' : 'idle' } }, [
      el('span', { class: 'overlay-status-dot' }),
      el('span', { class: 'overlay-status-copy' }, [
        el('strong', { text: liveOverlay ? 'Overlay active' : 'Overlay disabled' }),
        el('small', { text: `${rendererLabel} · ${liveHotkey ? 'HUD ready' : 'HUD hotkey unavailable'}` }),
      ]),
    ]);
    if (generation === overlayHeroStatusGeneration) overlayHeroStatusHost?.replaceChildren(heroStatus);
  };

  const refreshState = async (): Promise<void> => {
    try { overlayState = await api.overlayGetState(); } catch { /* keep the last known state */ }
    try { advancedOverlayState = await api.advancedOverlayGetState(); } catch { /* keep the last known state */ }
    try { rtssStartupState = await api.rtssStartupGet(); } catch { /* keep the last known state */ }
    paintHero();
  };

  const saveVisuals = async (patch: Partial<OverlayEditorVisuals>): Promise<void> => {
    const previous = { ...persisted };
    const settings: Partial<ProfileSettingsState> = {};
    if (patch.color !== undefined) {
      settings.overlayColor = patch.color;
      persisted.color = patch.color;
      persisted.labelColor = patch.color;
      persisted.valueColor = patch.color;
    }
    if (patch.labelColor !== undefined) {
      settings.overlayLabelColor = patch.labelColor;
      persisted.labelColor = patch.labelColor;
    }
    if (patch.valueColor !== undefined) {
      settings.overlayValueColor = patch.valueColor;
      persisted.valueColor = patch.valueColor;
    }
    if (patch.temperatureUnit !== undefined) {
      settings.overlayTemperatureUnit = patch.temperatureUnit;
      persisted.temperatureUnit = patch.temperatureUnit;
    }
    if (patch.scale !== undefined) {
      settings.overlayScale = clampOverlayScale(patch.scale);
      persisted.scale = clampOverlayScale(patch.scale);
    }
    if (patch.position !== undefined) {
      settings.overlayPosition = patch.position;
      persisted.position = patch.position;
    }
    if (patch.backgroundColor !== undefined) {
      settings.overlayBgColor = patch.backgroundColor;
      persisted.backgroundColor = patch.backgroundColor;
    }
    if (patch.backgroundOpacity !== undefined) {
      const value = clampOverlayBgOpacity(patch.backgroundOpacity);
      settings.overlayBgOpacity = value;
      persisted.backgroundOpacity = value;
    }
    if (Object.keys(settings).length === 0) return;
    try {
      await api.profilesSettingsSave(settings);
      paintHero();
    } catch (error) {
      Object.assign(persisted, previous);
      throw error;
    }
  };

  const mirrorVisuals = (patch: Partial<OverlayEditorVisuals>): void => {
    if (patch.position !== undefined) persisted.position = patch.position;
    if (patch.scale !== undefined) persisted.scale = patch.scale;
    if (patch.backgroundColor !== undefined) persisted.backgroundColor = patch.backgroundColor;
    if (patch.backgroundOpacity !== undefined) persisted.backgroundOpacity = patch.backgroundOpacity;
    if (patch.monitoredDeviceKeys !== undefined) persisted.monitoredDeviceKeys = patch.monitoredDeviceKeys;
  };

  const telemetrySnapshot = (): OverlayEditorTelemetry => {
    const state = ctx.store.get();
    const sample = state.latestSample;
    const devices = state.devices ?? [];
    const gpuEntries = devices.length > 0
      ? devices.slice(0, 4).map((device, index) => ({
        sample: (device.id === state.deviceId
          ? sample
          : (device.deviceKey ? state.latestSamples[device.deviceKey] ?? null : null)) as ArcPowerPanelSample | null,
        name: device.name ?? null,
        ordinal: index + 1,
        key: device.deviceKey ?? null,
      }))
      : [{ sample: sample as ArcPowerPanelSample | null, name: sample?.deviceName ?? null, ordinal: 1, key: null }];
    const fps = getLatestFpsSample();
    return {
      live: sample !== null && sample !== undefined,
      sample: sample as ArcPowerPanelSample | null,
      cpuSample: sample as ArcPowerPanelSample | null,
      fps: {
        fps: fps.fps,
        avgFps: fps.avgFps,
        low1Pct: fps.low1Pct,
        low01Pct: fps.low01Pct,
        p99: fps.p99,
        frameTimeMs: fps.frameTimeMs,
        // The editor preview must see the same foreground API the live
        // panel receives; the sample carries it at runtime (the type is
        // wider than TelemetrySample's numeric fields).
        api: typeof (sample as { api?: unknown } | null)?.api === 'string'
          ? (sample as unknown as { api: string }).api
          : null,
      },
      gpuEntries,
      gpuCount: Math.max(1, gpuEntries.length),
      cpuName: state.sysinfo?.cpu.name ?? null,
      ramTotalBytes: state.sysinfo?.ram.totalBytes ?? null,
    };
  };

  const render = (): void => {
    paintHero();
    const pollMsValue = el('span', { class: 'settings-poll-ms-value', text: `${persisted.pollMs} ms` });
    // A stale Arc Power-owned registration remains actionable so the user
    // can remove it after RTSS is uninstalled or moved.
    const rtssAvailable = rtssStartupState?.capable === true || rtssStartupState?.valueExists === true;
    const rtssEnabled = rtssAvailable && rtssStartupState?.valueExists === true;
    const rtssStartupRow = el('div', { class: 'settings-row overlay-rtss-startup-row' }, [
      el('label', {
        class: 'boot-toggle',
        title: rtssAvailable
          ? 'Start RivaTuner Statistics Server when you sign in to Windows.'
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
    const generalCard = el('section', { class: 'card settings-card overlay-general-card' }, [
      el('div', { class: 'overlay-card-heading' }, [
        el('div', {}, [el('span', { class: 'overlay-card-eyebrow', text: 'HUD BEHAVIOR' }), el('h2', { class: 'card-title', text: 'HUD Behavior' })]),
        el('span', { class: 'overlay-value-badge', text: persisted.enabled ? 'ON' : 'OFF' }),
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
          el('span', {
            text: persisted.renderer === 'arcpower' ? 'Show Arc Power Overlay' : 'Show RTSS Overlay',
          }),
        ]),
      ]),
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
        .then(() => toast('success', 'Overlay monitor', 'The overlay will use the display you select.'))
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
        ? el('p', { class: 'card-note', text: 'You can select monitors in the native build.' })
        : null,
    ]);

    const hotkeyInput = el('button', {
      type: 'button',
      class: 'recording-hotkey settings-hotkey-input',
      'aria-label': `HUD overlay hotkey: ${formatAccelerator(persisted.hotkeyLetter)}`,
      text: formatAccelerator(persisted.hotkeyLetter),
      title: 'Choose the key combination for the overlay shortcut',
      onClick: () => {
        void showRecordingHotkeyDialog('HUD overlay', formatAccelerator(persisted.hotkeyLetter), { requireModifier: true }).then(async (next) => {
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
      'aria-label': `Advanced overlay hotkey: ${formatAccelerator(persisted.advHotkeyLetter)}`,
      text: formatAccelerator(persisted.advHotkeyLetter),
      title: 'Choose the key combination for the advanced overlay shortcut',
      onClick: () => {
        void showRecordingHotkeyDialog('Advanced overlay', formatAccelerator(persisted.advHotkeyLetter), { requireModifier: true }).then(async (next) => {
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
      type: 'button', class: 'overlay-hotkey-none', text: HOTKEY_OFF_LABEL,
      'aria-label': 'Turn off HUD overlay shortcut', title: 'Disable the HUD overlay shortcut',
      disabled: isHotkeyOff(persisted.hotkeyLetter),
      onClick: () => void onHotkeyLetterChange('None'),
    });
    const advancedHotkeyOff = el('button', {
      type: 'button', class: 'overlay-hotkey-none', text: HOTKEY_OFF_LABEL,
      'aria-label': 'Turn off advanced overlay shortcut', title: 'Disable the advanced overlay shortcut',
      disabled: isHotkeyOff(persisted.advHotkeyLetter),
      onClick: () => void onAdvancedHotkeyLetterChange('None'),
    });
    const advancedPositionSelect = buildDropdown(persisted.advPosition, ADVANCED_OVERLAY_POSITIONS.map((position) => ({
      value: position,
      label: ADVANCED_OVERLAY_POSITION_LABELS[position],
    })), {
      className: 'settings-position-select settings-advanced-position-select',
      ariaLabel: 'Advanced overlay position',
      onChange: (value) => void onAdvancedPositionChange(value),
    });
    const hotkeyCard = el('section', { class: 'card settings-card overlay-hotkey-card overlay-advanced-card overlay-editor-shortcuts' }, [
      el('div', { class: 'shortcuts-title-row' }, [
        el('h2', { class: 'card-title', text: 'Shortcuts' }),
        el('span', { class: 'overlay-value-badge', text: persisted.advEnabled ? 'ENABLED' : 'READY' }),
      ]),
      el('div', { class: 'shortcuts-section-row', text: 'HUD shortcut' }),
      el('div', { class: 'shortcuts-row' }, [
        el('span', { class: 'shortcuts-label', text: 'HUD' }),
        el('div', { class: 'shortcuts-key' }, [hotkeyInput]),
        hotkeyOff,
      ]),
      el('div', { class: 'shortcuts-row' }, [
        el('span', { class: 'shortcuts-label', text: 'Position' }),
        el('span', { class: 'shortcuts-note', text: 'Set in the editor.' }),
      ]),
      persisted.hotkeyLetter !== 'None' && overlayState && overlayState.exists && overlayState.hotkeyRegistered === false
        ? el('p', { class: 'shortcuts-fail', text: `The ${formatAccelerator(persisted.hotkeyLetter)} shortcut could not be registered. Another application may be using it.` })
        : null,
      el('div', { class: 'shortcuts-section-row', text: 'Advanced panel' }),
      el('div', { class: 'shortcuts-row' }, [
        el('span', { class: 'shortcuts-label', text: 'Advanced' }),
        el('div', { class: 'shortcuts-key' }, [advancedHotkeyInput]),
        advancedHotkeyOff,
      ]),
      el('div', { class: 'shortcuts-row' }, [
        el('span', { class: 'shortcuts-label', text: 'Edge' }),
        el('div', { class: 'shortcuts-edge' }, [advancedPositionSelect]),
      ]),
      persisted.advHotkeyLetter !== 'None' && advancedOverlayState && advancedOverlayState.exists && advancedOverlayState.hotkeyRegistered === false
        ? el('p', { class: 'shortcuts-fail', text: `The ${formatAccelerator(persisted.advHotkeyLetter)} hotkey could not be registered. Another application may be using it.` })
        : null,
    ]);

    const editor = createOverlayEditorCard({
      renderer: persisted.renderer,
      stats: [...persisted.stats],
      visuals: {
        position: persisted.position,
        scale: persisted.scale,
        color: persisted.color,
        labelColor: persisted.labelColor,
        valueColor: persisted.valueColor,
        temperatureUnit: persisted.temperatureUnit,
        backgroundColor: persisted.backgroundColor,
        backgroundOpacity: persisted.backgroundOpacity,
        monitoredDeviceKeys: persisted.monitoredDeviceKeys,
      },
      devices: editorDevices,
      gpu: currentEditorDevice ? { integrated: currentEditorDevice.integrated, mobile: currentEditorDevice.mobile } : null,
      telemetry: telemetrySnapshot,
      subscribe: (cb) => ctx.store.subscribe(() => cb()),
      saveRenderer: async (next) => {
        await api.profilesSettingsSave({ overlayRenderer: next });
        persisted.renderer = next;
        // Do not repaint the whole page: the editor owns the renderer switch
        // (paintRows/paintVisuals/updatePreview) and must keep the open draft.
        // Only the HUD master-toggle caption changes with the renderer.
        const toggle = root.querySelector<HTMLInputElement>('input[data-setting="overlayEnabled"]');
        const caption = toggle?.closest('label')?.querySelector('span');
        if (caption) caption.textContent = next === 'arcpower' ? 'Show Arc Power Overlay' : 'Show RTSS Overlay';
      },
      saveVisuals,
      saveDeviceKeys: async (keys) => {
        await api.profilesSettingsSave({ overlayDeviceKeys: keys });
        persisted.monitoredDeviceKeys = keys;
      },
      mirrorVisuals,
      onApplied: () => { void refreshState(); },
      shortcuts: hotkeyCard,
    });
    overlayEditorDestroy = editor.destroy;

    clear(root);
    root.append(
      editor.element,
      el('div', { class: 'overlay-settings-workspace' }, [generalCard, displaysCard]),
    );
  };

  const onOverlayEnabledToggle = async (checked: boolean): Promise<void> => {
    const box = root.querySelector<HTMLInputElement>('.settings-checkbox[data-setting="overlayEnabled"]');
    try {
      await api.profilesSettingsSave({ overlayEnabled: checked });
      persisted.enabled = checked;
      if (box) box.checked = checked;
      paintHero();
      toast(checked ? 'success' : 'info', checked ? 'Overlay enabled' : 'Overlay disabled', '');
    } catch (err) {
      toast('error', 'Overlay could not be changed', err instanceof Error ? err.message : String(err));
      if (box) box.checked = persisted.enabled;
    }
  };

  const onAdvancedEnabledToggle = async (checked: boolean): Promise<void> => {
    const box = root.querySelector<HTMLInputElement>('.settings-checkbox[data-setting="advancedOverlayEnabled"]');
    try {
      await api.profilesSettingsSave({ advancedOverlayEnabled: checked });
      persisted.advEnabled = checked;
      if (box) box.checked = checked;
      toast(checked ? 'success' : 'info', checked ? 'Advanced overlay enabled' : 'Advanced overlay disabled', '');
    } catch (err) {
      toast('error', 'Advanced overlay could not be changed', err instanceof Error ? err.message : String(err));
      if (box) box.checked = persisted.advEnabled;
    }
  };

  const onRtssStartupToggle = async (checked: boolean): Promise<void> => {
    if (rtssStartupBusy) return;
    rtssStartupBusy = true;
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
      await refreshState();
    }
  };

  const onPollMsChange = async (ms: number): Promise<void> => {
    const clamped = clampOverlayPollMs(ms);
    if (clamped === persisted.pollMs) return;
    const slider = root.querySelector<HTMLInputElement>('.settings-poll-ms-slider');
    const label = root.querySelector<HTMLElement>('.settings-poll-ms-value');
    try {
      await api.profilesSettingsSave({ overlayPollMs: clamped });
      persisted.pollMs = clamped;
      toast('success', 'Overlay refresh rate changed', `The overlay now reads every ${clamped} ms.`);
    } catch (err) {
      toast('error', 'Overlay refresh rate could not be changed', err instanceof Error ? err.message : String(err));
      if (slider) slider.value = String(persisted.pollMs);
      if (label) label.textContent = `${persisted.pollMs} ms`;
    }
  };

  const onHotkeyLetterChange = async (letter: string): Promise<void> => {
    const input = root.querySelector<HTMLButtonElement>('.settings-hotkey-input:not(.settings-advanced-hotkey-input)');
    const v = letter.trim();
    if (v !== 'None' && !/^(?:Control|Alt|Shift)(?:\+(?:Control|Alt|Shift)){0,2}\+(?:[A-Z0-9]|F(?:[1-9]|1[0-9]|2[0-4]))$/i.test(v)) {
      toast('error', 'Overlay hotkey', 'Use a modifier and a letter, number, or function key.');
      paintOverlayHotkeyButton(input, 'HUD overlay', persisted.hotkeyLetter);
      return;
    }
    try {
      await api.profilesSettingsSave({ overlayHotkeyLetter: v });
      persisted.hotkeyLetter = v;
      paintOverlayHotkeyButton(input, 'HUD overlay', v);
      toast('success', 'Overlay hotkey changed', isHotkeyOff(v) ? 'The HUD overlay shortcut is off.' : `The overlay toggles with ${formatAccelerator(v)}.`);
    } catch (err) {
      toast('error', 'Overlay hotkey could not be changed', err instanceof Error ? err.message : String(err));
      paintOverlayHotkeyButton(input, 'HUD overlay', persisted.hotkeyLetter);
      return;
    }
    await refreshState();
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
    }
  };

  const onAdvancedHotkeyLetterChange = async (letter: string): Promise<void> => {
    const input = root.querySelector<HTMLButtonElement>('.settings-advanced-hotkey-input');
    const v = letter.trim();
    if (v !== 'None' && !/^(?:Control|Alt|Shift)(?:\+(?:Control|Alt|Shift)){0,2}\+(?:[A-Z0-9]|F(?:[1-9]|1[0-9]|2[0-4]))$/i.test(v)) {
      toast('error', 'Advanced overlay hotkey', 'Use a modifier and a letter, number, or function key.');
      paintOverlayHotkeyButton(input, 'Advanced overlay', persisted.advHotkeyLetter);
      return;
    }
    try {
      await api.profilesSettingsSave({ advancedOverlayHotkeyLetter: v });
      persisted.advHotkeyLetter = v;
      paintOverlayHotkeyButton(input, 'Advanced overlay', v);
      toast('success', 'Advanced overlay hotkey changed', isHotkeyOff(v) ? 'The advanced overlay shortcut is off.' : `The panel toggles with ${formatAccelerator(v)}.`);
    } catch (err) {
      toast('error', 'Advanced overlay hotkey could not be changed', err instanceof Error ? err.message : String(err));
      paintOverlayHotkeyButton(input, 'Advanced overlay', persisted.advHotkeyLetter);
      return;
    }
    await refreshState();
  };

  render();
}
