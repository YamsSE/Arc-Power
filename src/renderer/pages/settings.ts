// Arc Power - Settings tab (M4-D + M4-D2): Start with Windows (the verified
// packaged task or legacy HKCU Run registration), Start minimized (persisted
// startMinimized - the app starts hidden in the system tray at boot, the tray
// click restores), Close to tray (persisted closeToTray - closing the
// window hides it to the icon list instead of quitting; the tray menu's
// Quit still exits), and the app version row.
//
// The launch and profile-apply intents share one registration, but each
// checkbox represents its own persisted intent. Settings saves reconcile it.
//
// Packaged Windows builds use an explicit elevated ArcPowerStartup task:
// Explorer cannot reliably consent a requireAdministrator executable from a
// bare HKCU Run value at logon. Dev/mock keeps the Run adapter for tests.

import { el, clear } from '../dom.ts';
import type { Page, PageContext } from '../router.ts';
import { api } from '../ipc.ts';
import { toast } from '../components/toast.ts';
import { showConfirmModal } from '../components/modal-dialog.ts';
import { showRecordingHotkeyDialog } from '../components/recording-hotkey-dialog.ts';
import { pageHero } from '../components/page-hero.ts';
import { openChangelogDialog, isChangelogDialogOpen } from '../components/changelog-dialog.ts';
import { PREVIEW_CHANGELOG, normalizeCurrentVersion, resolveManualChangelog } from '../pure/changelog.ts';
// M5 (N3): displayVersion is imported ALIASED - the settings page used to
// define its OWN `displayVersion` local (the version-row formatter); the
// alias keeps the header's pure helper without a name collision.
import { displayVersion as displayVersionLine } from '../components/header.ts';
import { displayBuildCommit } from '../pure/build-commit.ts';
import { applyTheme, markChangelogVersionSeen } from '../app.ts';
import { DEFAULT_THEME, isValidTheme, reconcileThemeSave, THEMES, type Theme } from '../pure/theme.ts';
import { HIDEABLE_TABS, HIDDEN_TABS_EVENT, readHiddenTabs, writeHiddenTabs } from '../pure/hidden-tabs.ts';
import type { StartupGetState } from '../types.ts';
import { launchPreferenceCheckbox, launchPreferenceState, saveLaunchPreference, startupBlocked, startupRemovalPatch, startupRemovalVisible, startupWarningText } from '../pure/startup-preferences.ts';
import { pageVisitIsAlive } from '../pure/page-visit.ts';
import { MAINTENANCE_CONSEQUENCES, maintenanceConsequence, maintenanceConsequenceSummary, type MaintenanceAction } from '../pure/maintenance-consequence.ts';
import { formatAccelerator, HOTKEY_OFF_LABEL, isHotkeyOff } from '../pure/accelerator.ts';

// The confirm reuses the action's own one-line consequence (see
// pure/maintenance-consequence.ts) instead of repeating the title; Escape
// cancels through the shared modal.
function showMaintenanceConfirm(action: MaintenanceAction): Promise<boolean> {
  return showConfirmModal({
    title: maintenanceConsequence(action).label,
    body: maintenanceConsequenceSummary(action),
    confirmLabel: 'Reset and restart',
    confirmClass: 'btn btn-danger',
  });
}

// Row hierarchy reuses the existing tokens: neutral cache clear, warn Stock
// Reset, danger Full Reset (the .btn-danger AA fix - no new colors).
function maintenanceActionClass(action: MaintenanceAction): string {
  if (action === 'reset-with-drivers') return 'maintenance-action btn-danger';
  if (action === 'reset') return 'maintenance-action maintenance-action-warn';
  return 'maintenance-action';
}

function maintenanceRowClass(action: MaintenanceAction): string {
  if (action === 'reset-with-drivers') return 'maintenance-row maintenance-row-danger';
  if (action === 'reset') return 'maintenance-row maintenance-row-warn';
  return 'maintenance-row';
}

/** 1.0.4 Themes: the display label per theme id (the swatch buttons). */
const THEME_LABELS: Record<Theme, string> = {
  classic: 'Arc Classic',
  dark: 'Dark Steel',
  midnight: 'Midnight',
  light: 'Arctic Light',
  red: 'Red',
  yellow: 'Yellow',
};

// Each visit gets a generation. leave() (called by the router before every
// navigation, including a same-page re-render) and a newer render invalidate
// it, so mount()'s async continuations and the toggle handlers never write
// into a detached #settings-root or toast onto the next page (the arc-sleep
// pattern).
let settingsVisit = 0;

export const settingsPage: Page = {
  id: 'settings',

  render(container: HTMLElement, ctx: PageContext) {
    clear(container);
    const visit = ++settingsVisit;
    container.append(el('div', { id: 'settings-root', class: 'settings-root' }, [el('p', { class: 'page-subtitle', text: 'Loading settings...' })]));
    void mount(ctx, container, visit);
  },

  leave() {
    // Invalidate every in-flight continuation from this visit.
    ++settingsVisit;
  },
};

async function mount(ctx: PageContext, container: HTMLElement, visit: number): Promise<void> {
  const alive = (): boolean => pageVisitIsAlive(visit, settingsVisit, container.isConnected);
  const root = container.querySelector<HTMLElement>('#settings-root');
  if (!root) return;
  const s = ctx.store.get();
  // Mock-only changelog preview gate: the store health signal app.ts sets
  // right after api.health() at boot (same snapshot pattern as appVersion).
  const isMockBackend = s.health?.backend === 'mock';
  const versionDisplay = s.appVersion && s.appVersion !== '0.0.0' ? displayVersionLine(s.appVersion) : '-';
  const commitDisplay = displayBuildCommit(s.buildCommit);

  // M6-amd3: the shrunk Overlay card is BUTTON-ONLY (the enable toggle
  // moved to the Overlay view - M6 the #/overlay page, M9 the Monitoring
  // page's Overlay view; the old #/overlay page is gone).
  let persisted: { startWithWindows: boolean; startMinimized: boolean; closeToTray: boolean; ocOnBoot: boolean; activeProfileId: string | null; theme: Theme };
  // One row per global shortcut. Overlay chords use 'None' for off; recording
  // accelerators use '' - that is what each backing store expects.
  const hotkeys: Record<string, string> = {
    overlay: 'None', advanced: 'None', scale: 'None',
    toggle: '', saveClip: '', screenshot: '', marker: '',
  };
  // Theme chips apply immediately, so rapid clicks can enqueue overlapping
  // read-modify-write IPC calls. Serialize only the theme writes to preserve
  // click order in the ProfileStore and keep the final chip persistent.
  let themeSaveQueue: Promise<unknown> = Promise.resolve();
  let themeSelectionGeneration = 0;
  let committedTheme: Theme;
  let bootState: StartupGetState | null = null;
  let startupCheckPending = false;
  let startupIntentKnown = true;
  let maintenancePending = false;
  let whatsNewPending = false;
  try {
    // The persisted Settings-tab fields ride in the profiles envelope
    // (settings.json via ProfileStore - the same read the Profiles page uses).
    const envelope = await api.profilesList();
    if (!alive()) return;
    persisted = {
      startWithWindows: envelope.settings.startWithWindows === true,
      startMinimized: envelope.settings.startMinimized === true,
      closeToTray: envelope.settings.closeToTray === true,
      ocOnBoot: envelope.settings.ocOnBoot === true,
      activeProfileId: envelope.settings.activeProfileId,
      // 1.0.1: the persisted theme (the store normalizes - an unexpected
      // value degrades to the classic default defensively).
      theme: isValidTheme(envelope.settings.theme) ? envelope.settings.theme : DEFAULT_THEME,
    };
    committedTheme = persisted.theme;
    hotkeys.overlay = envelope.settings.overlayHotkeyLetter ?? 'None';
    hotkeys.advanced = envelope.settings.advancedOverlayHotkeyLetter ?? 'None';
    hotkeys.scale = envelope.settings.postprocessScaleHotkey ?? 'None';
  } catch (err) {
    if (!alive()) return;
    clear(root);
    root.append(el('p', { class: 'text-error', text: `Could not load settings: ${err instanceof Error ? err.message : String(err)}` }));
    return;
  }
  try {
    bootState = await api.startupGet();
  } catch { /* the cards below degrade to the persisted state */ }
  if (!alive()) return;
  try {
    const recording = await api.recordingSettingsGet();
    for (const key of ['toggle', 'saveClip', 'screenshot', 'marker']) {
      hotkeys[key] = recording.hotkeys?.[key as keyof typeof recording.hotkeys] ?? '';
    }
  } catch { /* recording shortcuts stay blank when the service is unavailable */ }
  if (!alive()) return;

  // Re-read both independently: a failed registration operation may still
  // persist the intent. Never pretend a stale intent or registration is fresh.
  const readStartupState = async (): Promise<void> => {
    try {
      const envelope = await api.profilesList();
      if (!alive()) return;
      persisted.startWithWindows = envelope.settings.startWithWindows === true;
      persisted.ocOnBoot = envelope.settings.ocOnBoot === true;
      startupIntentKnown = true;
    } catch { startupIntentKnown = false; }
    try { bootState = await api.startupGet(); }
    catch { bootState = null; }
  };

  const refresh = async (): Promise<void> => {
    if (!alive() || startupCheckPending) return;
    startupCheckPending = true;
    render();
    await readStartupState();
    if (!alive()) return;
    startupCheckPending = false;
    render();
  };

  const render = (): void => {
    if (!alive() || !root.isConnected) return;
    const launch = launchPreferenceState(persisted.startWithWindows, bootState, persisted.ocOnBoot);
    // A disposable running location (temp, build folder, removable or network
    // drive) can never hold a startup registration, so the box is disabled
    // instead of silently doing nothing.
    const launchBlocked = startupBlocked(bootState);
    // Removal is offered only where a shared packaged registration exists.
    const removalVisible = startupRemovalVisible(ctx.store.get().buildKind, bootState);
    const startupCheckbox = launchPreferenceCheckbox(launch.checked, startupIntentKnown, startupCheckPending,
      (checked) => void onStartWithWindowsToggle(checked), launchBlocked);

    const startWithCard = el('section', { class: 'card settings-card settings-startup-card arc-surface-card' }, [
      el('h2', { class: 'card-title', text: 'Start with Windows' }),
      el('div', { class: 'settings-row' }, [
        el('label', { class: 'boot-toggle' }, [
          startupCheckbox,
          el('span', { text: 'Launch Arc Power when Windows starts' }),
        ]),
      ]),
      el('p', { class: 'card-note', text: 'Start with Windows only launches Arc Power. Start at boot (Profiles) is a separate setting that applies the active profile once Arc Power starts; either can keep the shared Windows startup registration active.' }),
      el('p', { class: 'card-note settings-state', role: 'status', text: !startupIntentKnown
        ? 'Could not read the saved launch preference. Retry to check it.'
        : startupCheckPending ? 'Checking the saved preference and startup registration...'
        : launch.status === 'unknown' ? 'The saved preference is shown, but Windows startup registration could not be verified.'
        : launch.status === 'blocked' && bootState?.warning ? startupWarningText(bootState.warning)
        : launch.status === 'stale' && bootState?.warning ? startupWarningText(bootState.warning)
        : launch.status === 'unverified' ? 'Launch is saved as enabled, but the Windows startup registration is not verified. Retry to repair it.'
        : launch.status === 'profile-unverified' ? 'Profile boot apply is enabled, but its startup registration or active profile could not be verified. Check Profiles.'
        : launch.status === 'launch' ? 'Launch is enabled and its Windows startup registration is verified.'
        : launch.status === 'profile' ? 'Launch is disabled, but profile boot apply keeps the shared startup registration active.'
        : 'Launch is off, and no enabled setting is verified as owning the startup registration.' }),
      // Retiring the legacy ArcPowerBootApply task can fail once. That is a hint
      // whose copy names the administrator action, never a reason to disable the
      // toggle.
      bootState && bootState.warning === 'legacy-task'
        ? el('p', { class: 'card-note settings-state settings-startup-legacy', role: 'status', text: startupWarningText(bootState.warning) })
        : null,
      // Launch-time reconcile may take the shared task from another live copy;
      // that takeover is never silent.
      bootState?.repossessed === true
        ? el('p', { class: 'card-note', text: 'Another copy of Arc Power owned the Windows start-up task. This copy took it over when it launched, because there is one Arc Power start-up task per account.' })
        : null,
      removalVisible
        ? el('button', {
          class: 'btn btn-ghost settings-startup-remove',
          type: 'button',
          disabled: startupCheckPending,
          text: 'Remove start-up registration',
          onclick: () => void onStartupRegistrationRemove(),
        })
        : null,
      removalVisible
        ? el('p', { class: 'card-note', text: 'Removes the shared Windows start-up task for this account. Arc Power will no longer start with Windows, and start-at-boot will apply nothing until you turn it back on. Any other copy of Arc Power on this account also loses start-up.' })
        : null,
      (!startupIntentKnown || launch.status === 'unknown' || launch.status === 'unverified')
        ? el('button', {
          class: 'btn btn-ghost settings-startup-retry',
          type: 'button',
          disabled: startupCheckPending,
          text: 'Retry',
          onclick: () => void (startupIntentKnown && launch.status === 'unverified'
            ? onStartWithWindowsToggle(true) : refresh()),
        })
        : null,
    ]);

    const startMinimizedCard = el('section', { class: 'card settings-card settings-minimized-card arc-surface-card' }, [
      el('h2', { class: 'card-title', text: 'Start minimized' }),
      el('div', { class: 'settings-row' }, [
        el('label', { class: 'boot-toggle' }, [
          el('input', {
            type: 'checkbox',
            class: 'settings-checkbox',
            dataset: { setting: 'startMinimized' },
            checked: persisted.startMinimized,
            onchange: (ev: Event) => void onStartMinimizedToggle((ev.target as HTMLInputElement).checked),
          }),
          el('span', { text: 'Start the app in the system tray (no window at boot)' }),
        ]),
      ]),
      el('p', {
        class: 'card-note settings-state',
        text: persisted.startMinimized
          ? 'The app starts hidden in the system tray - restore it from the tray icon.'
          : 'The window opens normally.',
      }),
    ]);

    const closeToTrayCard = el('section', { class: 'card settings-card settings-close-card arc-surface-card' }, [
      el('h2', { class: 'card-title', text: 'Close to tray' }),
      el('div', { class: 'settings-row' }, [
        el('label', { class: 'boot-toggle' }, [
          el('input', {
            type: 'checkbox',
            class: 'settings-checkbox',
            dataset: { setting: 'closeToTray' },
            checked: persisted.closeToTray,
            onchange: (ev: Event) => void onCloseToTrayToggle((ev.target as HTMLInputElement).checked),
          }),
          el('span', { text: 'Closing the window minimizes it to the tray icon list' }),
        ]),
      ]),
      el('p', {
        class: 'card-note settings-state',
        text: persisted.closeToTray
          ? 'The close button hides the app to the tray - use the tray menu\'s Quit to exit fully.'
          : 'The close button quits the app.',
      }),
    ]);

    // Consequences are shared with the existing confirmation dialog.
    const maintenanceCard = el('section', { class: 'card settings-card maintenance-card arc-surface-card' }, [
      el('h2', { class: 'card-title', text: 'Maintenance' }),
      el('ol', { class: 'maintenance-list' }, MAINTENANCE_CONSEQUENCES.map((consequence) => el('li', { class: maintenanceRowClass(consequence.action) }, [
        el('div', { class: 'maintenance-copy' }, [
          el('span', { class: 'maintenance-name', text: consequence.label }),
          el('p', { class: 'maintenance-summary', id: `maintenance-summary-${consequence.action}`, text: consequence.cardSummary }),
        ]),
        el('button', {
          type: 'button',
          class: maintenanceActionClass(consequence.action),
          dataset: { action: consequence.action === 'clear-cache' ? 'clear-cache-restart' : consequence.action },
          'aria-label': consequence.label,
          'aria-describedby': `maintenance-summary-${consequence.action}`,
          disabled: maintenancePending,
          onclick: () => void onMaintenanceAction(consequence.action),
        }, [el('span', { text: consequence.buttonLabel })]),
      ]))),
    ]);

    // 1.0.1 Themes: the Theme card - one swatch per theme
    // (button[data-theme-option="classic|dark|midnight|light"]). The color chips
    // are CSS-class driven (.swatch-*) - CSP style-src 'self' blocks inline
    // style attributes (plan-review N10). The current theme's swatch is
    // marked .active.
    const themeCard = el('section', { class: 'card settings-card theme-card arc-surface-card' }, [
      el('h2', { class: 'card-title', text: 'Theme' }),
      el('p', { class: 'card-note', text: 'Appearance theme - applies immediately.' }),
      el('div', { class: 'theme-options' }, THEMES.map((t) =>
        el('button', {
          type: 'button',
          class: `theme-option${persisted.theme === t ? ' active' : ''}`,
          dataset: { themeOption: t },
          'aria-pressed': persisted.theme === t ? 'true' : 'false',
          onclick: () => void onThemeSelect(t),
        }, [
          el('span', { class: `swatch-chip swatch-${t}` }),
          el('span', { class: 'theme-option-name', text: THEME_LABELS[t] }),
        ]),
      )),
    ]);

    const aboutCard = el('section', { class: 'card settings-card settings-about-card arc-surface-card' }, [
      el('h2', { class: 'card-title', text: 'About' }),
      el('div', { class: 'card-body kv-grid' }, [
        el('div', { class: 'kv', 'data-label': 'Version' }, [el('span', { class: 'settings-version', text: versionDisplay })]),
        el('div', { class: 'kv', 'data-label': 'Commit' }, [el('span', { class: 'settings-version', title: commitDisplay.title, text: commitDisplay.label })]),
      ]),
      // "What's new" is always present. Mock keeps the exact preview
      // behavior (fixture only, no fetch, no dismiss write - see
      // onWhatsNewClick); every other backend fetches the running
      // version's own release by tag and shows it - or an honest error
      // dialog - in release mode. Full-width button below the
      // Version/Commit rows (see .changelog-preview-btn).
      el('button', {
        type: 'button',
        class: 'btn btn-ghost changelog-preview-btn',
        text: "What's New",
        disabled: whatsNewPending,
        onClick: () => void onWhatsNewClick(),
      }),
    ]);

    type HotkeyRow = {
      key: string; label: string; short: string; description: string; off: string | null;
      modifier: boolean; save: (value: string) => Promise<unknown>;
    };
    const hotkeyRows: HotkeyRow[] = [
      { key: 'overlay', label: 'HUD overlay', short: 'HUD', description: 'Toggle the in-game HUD from any window.', off: 'None', modifier: true,
        save: (value) => api.profilesSettingsSave({ overlayHotkeyLetter: value }) },
      { key: 'advanced', label: 'Advanced overlay', short: 'Advanced', description: 'Open the advanced tuning panel from any window.', off: 'None', modifier: true,
        save: (value) => api.profilesSettingsSave({ advancedOverlayHotkeyLetter: value }) },
      { key: 'scale', label: 'Post-process scale', short: 'Scaling', description: 'Start or stop selected-window scaling from any window.', off: 'None', modifier: true,
        save: (value) => api.postprocessSharpeningHotkeySet(value).then(() => undefined) },
      { key: 'toggle', label: 'Start / stop recording', short: 'Record', description: 'Start or stop video capture. Instant Replay continues independently.', off: '', modifier: false,
        save: (value) => api.recordingSettingsSave({ hotkeys: { toggle: value } }) },
      { key: 'saveClip', label: 'Save Instant Replay', short: 'Replay', description: 'Export the configured Instant Replay window.', off: '', modifier: false,
        save: (value) => api.recordingSettingsSave({ hotkeys: { saveClip: value } }) },
      { key: 'screenshot', label: 'Screenshot', short: 'Capture', description: 'Save the selected display or window as a PNG.', off: '', modifier: false,
        save: (value) => api.recordingSettingsSave({ hotkeys: { screenshot: value } }) },
      { key: 'marker', label: 'Add marker', short: 'Marker', description: 'Mark a moment in the current recording.', off: '', modifier: false,
        save: (value) => api.recordingSettingsSave({ hotkeys: { marker: value } }) },
    ];
    // Overlay chords are persisted in shorthand ('o', 'p') and recording off
    // is ''; the shared formatter shows both as the same accelerator/off label
    // the Overlay page uses without changing what is stored.
    const hotkeyRow = (row: HotkeyRow): HTMLElement => {
      const current = hotkeys[row.key] ?? '';
      const picker = el('button', {
        class: 'recording-hotkey', type: 'button', text: formatAccelerator(current),
        'aria-label': `${row.label} hotkey: ${formatAccelerator(current)}`,
        onClick: () => void showRecordingHotkeyDialog(row.label, current, { requireModifier: row.modifier }).then(async (next) => {
          if (next === null) return;
          await commitHotkey(row, next);
        }),
      });
      return el('div', { class: 'recording-hotkey-row', title: row.description }, [
        el('div', { class: 'recording-hotkey-copy' }, [
          el('strong', { text: row.short }), el('span', { text: row.description }),
        ]),
        el('div', { class: 'recording-hotkey-status' }, [
          picker,
          row.off !== null ? el('button', {
            class: 'btn btn-secondary recording-hotkey-none', type: 'button', text: HOTKEY_OFF_LABEL,
            title: `Turn off the ${row.label} shortcut`,
            onClick: () => void commitHotkey(row, row.off as string),
          }) : null,
        ]),
      ]);
    };
    const commitHotkey = async (row: HotkeyRow, value: string): Promise<void> => {
      try {
        await row.save(value);
        hotkeys[row.key] = value;
        if (!alive()) return;
        toast('success', `${row.label} hotkey`, isHotkeyOff(value) ? 'Shortcut turned off.' : `Set to ${formatAccelerator(value)}.`);
        render();
      } catch (err) {
        if (!alive()) return;
        toast('error', `${row.label} hotkey could not be changed`, err instanceof Error ? err.message : String(err));
      }
    };
    const hotkeysCard = el('section', { class: 'recording-panel settings-hotkeys-card settings-shortcut-card arc-surface-card' }, [
      el('div', { class: 'recording-panel-heading recording-panel-heading-compact' }, [
        el('div', {}, [el('span', { class: 'recording-eyebrow', text: 'SHORTCUTS' }), el('h2', { class: 'recording-panel-title', text: 'Hotkeys' })]),
        el('span', { class: 'recording-panel-badge', text: 'Global' }),
      ]),
      el('p', { class: 'recording-panel-note', text: `Works from any window. Click a key to change it, or ${HOTKEY_OFF_LABEL} to turn it off.` }),
      ...hotkeyRows.map(hotkeyRow),
    ]);
    const hiddenTabs = readHiddenTabs();
    const navigationRow = (tab: (typeof HIDEABLE_TABS)[number]): HTMLElement => {
      const status = el('span', { class: 'recording-hotkey-status-note', text: hiddenTabs.has(tab.id) ? 'Hidden' : 'Visible' });
      return el('div', { class: 'recording-hotkey-row' }, [
        el('div', { class: 'recording-hotkey-copy' }, [
          el('strong', { text: tab.label }), el('span', { text: tab.description }),
        ]),
        el('div', { class: 'recording-hotkey-status' }, [
          el('label', { class: 'boot-toggle' }, [
            el('input', {
              type: 'checkbox',
              class: 'settings-checkbox',
              dataset: { hiddenTab: tab.id },
              checked: !hiddenTabs.has(tab.id),
              onchange: (ev: Event) => {
                const checked = (ev.target as HTMLInputElement).checked;
                const next = readHiddenTabs();
                if (checked) next.delete(tab.id); else next.add(tab.id);
                writeHiddenTabs(next);
                hiddenTabs.clear();
                for (const id of next) hiddenTabs.add(id);
                status.textContent = checked ? 'Visible' : 'Hidden';
                window.dispatchEvent(new Event(HIDDEN_TABS_EVENT));
                if (alive()) toast('success', 'Sidebar tabs', checked ? `${tab.label} shown.` : `${tab.label} hidden.`);
              },
            }),
            el('span', { text: 'Show tab' }),
          ]),
          status,
        ]),
      ]);
    };
    const navigationCard = el('section', { class: 'recording-panel settings-hotkeys-card arc-surface-card' }, [
      el('div', { class: 'recording-panel-heading recording-panel-heading-compact' }, [
        el('div', {}, [el('span', { class: 'recording-eyebrow', text: 'NAVIGATION' }), el('h2', { class: 'recording-panel-title', text: 'Sidebar tabs' })]),
        el('span', { class: 'recording-panel-badge', text: 'Optional' }),
      ]),
      el('p', { class: 'recording-panel-note', text: 'Hide tabs you do not use. Dashboard, Tuning and Settings always stay visible.' }),
      ...HIDEABLE_TABS.map(navigationRow),
    ]);
    const settingCards = [startWithCard, startMinimizedCard, closeToTrayCard, maintenanceCard, themeCard, aboutCard, hotkeysCard, navigationCard];
    const preferencesGroup = el('section', { class: 'settings-group settings-preferences-group' }, [
      el('div', { class: 'settings-group-heading' }, [
        el('div', {}, [
          el('h2', { text: 'Startup & behavior' }),
          el('p', { text: 'Choose how Arc Power opens.' }),
        ]),
        el('span', { class: 'settings-group-index', text: '01' }),
      ]),
      el('div', { class: 'settings-preferences-grid' }, [startWithCard, startMinimizedCard, closeToTrayCard]),
    ]);
    const interfaceGroup = el('section', { class: 'settings-group settings-interface-group' }, [
      el('div', { class: 'settings-group-heading' }, [
        el('div', {}, [
          el('h2', { text: 'Appearance' }),
          el('p', { text: 'Set the app theme.' }),
        ]),
        el('span', { class: 'settings-group-index', text: '02' }),
      ]),
      themeCard,
    ]);
    const maintenanceGroup = el('section', { class: 'settings-group settings-maintenance-group' }, [
      el('div', { class: 'settings-group-heading' }, [
        el('div', {}, [
          el('h2', { text: 'Maintenance & version' }),
          el('p', { text: 'Clear or reset local data, and check the installed version.' }),
        ]),
        el('span', { class: 'settings-group-index', text: '03' }),
      ]),
      el('div', { class: 'settings-maintenance-grid' }, [maintenanceCard, aboutCard]),
    ]);
    const hotkeysGroup = el('section', { class: 'settings-group settings-hotkeys-group' }, [
      el('div', { class: 'settings-group-heading' }, [
        el('div', {}, [
          el('h2', { text: 'Hotkeys' }),
          el('p', { text: 'Set, swap, or turn off global shortcuts.' }),
        ]),
        el('span', { class: 'settings-group-index', text: '04' }),
      ]),
      hotkeysCard,
    ]);
    const navigationGroup = el('section', { class: 'settings-group settings-hotkeys-group' }, [
      el('div', { class: 'settings-group-heading' }, [
        el('div', {}, [
          el('h2', { text: 'Navigation' }),
          el('p', { text: 'Hide sidebar tabs you do not use.' }),
        ]),
        el('span', { class: 'settings-group-index', text: '05' }),
      ]),
      navigationCard,
    ]);
    // Groups 04/05 share one row at desktop width; the wrapper lets the pair
    // use its own grid without restructuring .settings-root (their headings
    // and cards then sit on shared subgrid rows).
    const hotkeysRow = el('div', { class: 'settings-hotkeys-row' }, [hotkeysGroup, navigationGroup]);
    const settingGroups = [
      { node: preferencesGroup, cards: [startWithCard, startMinimizedCard, closeToTrayCard] },
      { node: interfaceGroup, cards: [themeCard] },
      { node: maintenanceGroup, cards: [maintenanceCard, aboutCard] },
      { node: hotkeysGroup, cards: [hotkeysCard] },
      { node: navigationGroup, cards: [navigationCard] },
    ];
    const settingsHero = pageHero({
      kicker: 'SYSTEM CONTROL',
      title: 'Settings',
      subtitle: 'Set startup behavior, appearance, and local Arc Power maintenance.',
      heroClass: 'arc-page-hero settings-page-hero',
      sideClass: 'arc-page-hero-side',
      side: [
        el('span', { class: 'arc-hero-label', text: 'APP PREFERENCES' }),
        el('span', { class: 'arc-hero-value', text: 'Arc Power' }),
      ],
    });
    const search = el('input', {
      class: 'settings-search',
      type: 'search',
      placeholder: 'Search settings...',
      'aria-label': 'Search settings',
    }) as HTMLInputElement;
    const resultCount = el('span', {
      class: 'settings-search-count',
      role: 'status',
      'aria-live': 'polite',
      text: `${settingCards.length} cards`,
    });
    const emptyStateNote = el('p', { class: 'card-note' });
    const clearSearch = el('button', {
      type: 'button',
      class: 'btn btn-ghost settings-search-clear',
      text: 'Clear search',
      onClick: () => {
        search.value = '';
        filterSettings();
        search.focus();
      },
    });
    const emptyState = el('section', { class: 'card settings-empty-state', hidden: true }, [
      el('h2', { class: 'card-title', text: 'No settings found' }),
      emptyStateNote,
      clearSearch,
    ]);
    const groupHeadingText = (node: HTMLElement): string =>
      Array.from(node.querySelectorAll('.settings-group-heading h2, .settings-group-heading p'))
        .map((heading) => heading.textContent ?? '')
        .join(' ');
    function filterSettings(): void {
      const query = search.value.trim();
      const needle = query.toLowerCase();
      let visible = 0;
      for (const group of settingGroups) {
        const groupMatches = needle !== '' && groupHeadingText(group.node).toLowerCase().includes(needle);
        let groupVisible = false;
        for (const card of group.cards) {
          const matches = !needle || groupMatches || (card.textContent ?? '').toLowerCase().includes(needle);
          card.hidden = !matches;
          if (matches) {
            visible += 1;
            groupVisible = true;
          }
        }
        group.node.hidden = !groupVisible;
      }
      // The 04/05 wrapper must disappear too, or it leaves a row gap behind.
      hotkeysRow.hidden = hotkeysGroup.hidden && navigationGroup.hidden;
      const noResults = needle !== '' && visible === 0;
      emptyState.hidden = !noResults;
      emptyStateNote.textContent = noResults
        ? `No settings match "${query}". Try a different search or clear it.`
        : '';
      resultCount.textContent = needle === ''
        ? `${settingCards.length} cards`
        : `${visible} of ${settingCards.length} cards`;
    }
    search.addEventListener('input', filterSettings);
    clear(root);
    root.append(
      settingsHero,
      el('div', { class: 'settings-toolbar arc-page-toolbar' }, [search, resultCount]),
      emptyState,
      preferencesGroup,
      interfaceGroup,
      maintenanceGroup,
      hotkeysRow,
    );
    filterSettings();
  };

  const onStartWithWindowsToggle = async (checked: boolean): Promise<void> => {
    if (!alive() || startupCheckPending) return;
    startupCheckPending = true;
    render();
    try {
      await saveLaunchPreference((patch) => api.profilesSettingsSave(patch), checked);
      if (!alive()) return;
      toast(checked ? 'success' : 'info', checked ? 'Start with Windows enabled' : 'Start with Windows disabled', '');
    } catch (err) {
      // A task-registration error can be returned after the intent was saved.
      if (!alive()) return;
      toast('error', 'Start with Windows could not be fully changed', err instanceof Error ? err.message : String(err));
    }
    await readStartupState();
    if (!alive()) return;
    startupCheckPending = false;
    render();
  };

  // The task is released through the settings save, not `startupSet(false)`:
  // the next launch's reconcile would recreate it while the intents stay on.
  const onStartupRegistrationRemove = async (): Promise<void> => {
    if (!alive() || startupCheckPending) return;
    startupCheckPending = true;
    render();
    try {
      await api.profilesSettingsSave(startupRemovalPatch());
      if (!alive()) return;
      toast('success', 'Start-up registration removed', '');
    } catch (err) {
      if (!alive()) return;
      toast('error', 'Start-up registration could not be removed', err instanceof Error ? err.message : String(err));
    }
    await readStartupState();
    if (!alive()) return;
    startupCheckPending = false;
    render();
  };

  const onStartMinimizedToggle = async (checked: boolean): Promise<void> => {
    if (!alive()) return;
    const box = root.querySelector<HTMLInputElement>('.settings-checkbox[data-setting="startMinimized"]');
    try {
      await api.profilesSettingsSave({ startMinimized: checked });
      if (!alive()) return;
      persisted.startMinimized = checked;
      toast(checked ? 'success' : 'info', checked ? 'Start minimized enabled' : 'Start minimized disabled', '');
    } catch (err) {
      if (!alive()) return;
      toast('error', 'Start minimized could not be changed', err instanceof Error ? err.message : String(err));
      if (box) box.checked = !checked;
      return;
    }
    await refresh();
  };

  const onCloseToTrayToggle = async (checked: boolean): Promise<void> => {
    if (!alive()) return;
    const box = root.querySelector<HTMLInputElement>('.settings-checkbox[data-setting="closeToTray"]');
    try {
      await api.profilesSettingsSave({ closeToTray: checked });
      if (!alive()) return;
      persisted.closeToTray = checked;
      toast(checked ? 'success' : 'info', checked ? 'Close to tray enabled' : 'Close to tray disabled', '');
    } catch (err) {
      if (!alive()) return;
      toast('error', 'Close to tray could not be changed', err instanceof Error ? err.message : String(err));
      if (box) box.checked = !checked;
      return;
    }
    await refresh();
  };

  const onMaintenanceAction = async (action: MaintenanceAction): Promise<void> => {
    if (!alive() || maintenancePending) return;
    if (action !== 'clear-cache') {
      if (!await showMaintenanceConfirm(action)) return;
      if (!alive()) return;
    }
    maintenancePending = true;
    const buttons = root.querySelectorAll<HTMLButtonElement>('.maintenance-action');
    buttons.forEach((button) => { button.disabled = true; });
    let keepPendingForRestart = false;
    try {
      const result = await api.appMaintenanceAndRestart(action);
      if (!result || result.ok !== true) {
        throw new Error('Arc Power maintenance could not be completed');
      }
      keepPendingForRestart = result.restarting;
      if (alive()) toast('success', action === 'clear-cache' ? 'Cache cleared' : 'Arc Power reset', result.restarting ? 'Arc Power is restarting.' : 'Restart request completed.');
    } catch (err) {
      if (alive()) toast('error', 'Arc Power maintenance failed', err instanceof Error ? err.message : String(err));
    } finally {
      if (!keepPendingForRestart) {
        maintenancePending = false;
        if (alive()) buttons.forEach((button) => { if (button.isConnected) button.disabled = false; });
      }
    }
  };
  // Settings "What's new" (manual open). Mock: the canonical preview
  // fixture exactly as before - no api.changelogLatest() call and no
  // onExplicitDismiss, so no network and no settings write. Non-mock:
  // fetch the RUNNING version's own release by tag (changelogLatest with
  // the normalized current version); resolveManualChangelog refuses any
  // other version's notes. Fetch failure opens the dialog's error
  // presentation instead of staying silent. Explicit dismiss in release
  // mode marks the current version seen (exactly once; same guarded
  // write as boot, harmless when already current).
  const onWhatsNewClick = async (): Promise<void> => {
    if (whatsNewPending || isChangelogDialogOpen()) return;
    if (document.querySelector('#modal-root [aria-modal="true"]')) return;
    if (isMockBackend) {
      void openChangelogDialog({
        version: PREVIEW_CHANGELOG.version,
        name: PREVIEW_CHANGELOG.name,
        body: PREVIEW_CHANGELOG.body,
        htmlUrl: PREVIEW_CHANGELOG.htmlUrl,
        mode: 'preview',
        notice: PREVIEW_CHANGELOG.notice,
      }).catch(() => { /* preview surface only */ });
      return;
    }
    whatsNewPending = true;
    const button = root.querySelector<HTMLButtonElement>('.changelog-preview-btn');
    if (button) button.disabled = true;
    try {
      let current = normalizeCurrentVersion(ctx.store.get().appVersion ?? s.appVersion);
      if (!current) {
        try {
          const versionInfo = await api.appVersion();
          current = normalizeCurrentVersion(versionInfo?.version);
        } catch { /* fall through to the error presentation */ }
      }
      if (!alive()) return;
      let payload: Awaited<ReturnType<typeof api.changelogLatest>> = null;
      if (current) {
        try {
          payload = await api.changelogLatest(current);
        } catch { payload = null; }
      }
      if (!alive() || isChangelogDialogOpen()) return;
      const resolved = resolveManualChangelog(current, payload);
      let dismissMarked = false;
      const onExplicitDismiss = resolved.version !== '0.0.0'
        ? () => {
            if (dismissMarked) return;
            dismissMarked = true;
            void markChangelogVersionSeen(resolved.version);
          }
        : undefined;
      await openChangelogDialog(resolved.kind === 'release' ? {
        version: resolved.version,
        name: resolved.name,
        body: resolved.body,
        htmlUrl: resolved.htmlUrl,
        mode: 'release',
        onExplicitDismiss,
      } : {
        version: resolved.version,
        name: null,
        body: '',
        htmlUrl: null,
        mode: 'release',
        errorText: resolved.errorText,
        onExplicitDismiss,
      }).catch(() => { /* dialog surface only */ });
    } finally {
      whatsNewPending = false;
      const enabled = root.querySelector<HTMLButtonElement>('.changelog-preview-btn');
      if (enabled) enabled.disabled = false;
    }
  };

  // 1.0.1 Themes: one swatch selected - apply IMMEDIATELY (the <html>
  // attribute + the canvas recolor via app.ts) and persist through
  // profiles-settings-save. A failed save rolls back only when its request
  // is still the newest live selection; a newer queued selection always wins.

  const onThemeSelect = async (theme: string): Promise<void> => {
    if (!alive() || !isValidTheme(theme) || theme === persisted.theme) return;
    const requestGeneration = ++themeSelectionGeneration;
    const syncSwatches = (active: Theme): void => {
      root.querySelectorAll<HTMLElement>('.theme-option').forEach((b) => {
        b.classList.toggle('active', b.dataset.themeOption === active);
        b.setAttribute('aria-pressed', String(b.dataset.themeOption === active));
      });
    };
    // The live selection may advance while this request waits in the queue.
    // Keep the last successful store value separate from that selection.
    applyTheme(theme);
    persisted.theme = theme;
    syncSwatches(theme);
    const save = themeSaveQueue.then(() => api.profilesSettingsSave({ theme }));
    // Keep the queue alive after a rejected write so a later user click can
    // still commit its theme.
    themeSaveQueue = save.catch(() => undefined);
    try {
      await save;
      if (!alive()) return;
      committedTheme = reconcileThemeSave(
        persisted.theme,
        committedTheme,
        theme,
        true,
        requestGeneration,
        themeSelectionGeneration,
      ).committed;
      toast('success', 'Theme changed', `${THEME_LABELS[theme]} is now active.`);
    } catch (err) {
      // An older failure must not roll back a newer live selection. Only the
      // request that is still newest may restore the last committed theme.
      const result = reconcileThemeSave(
        persisted.theme,
        committedTheme,
        theme,
        false,
        requestGeneration,
        themeSelectionGeneration,
      );
      if (result.theme !== persisted.theme) {
        // The rollback is a global theme decision, not a page write; keep it
        // even after unmount. Only the detached swatch updates + toast stop.
        applyTheme(result.theme);
        persisted.theme = result.theme;
        if (alive()) syncSwatches(result.theme);
      }
      if (alive()) toast('error', 'Theme could not be changed', err instanceof Error ? err.message : String(err));
    }
  };

  // M6-amd3: the overlay enable toggle MOVED with the rest of the overlay
  // controls to the Overlay Settings page (overlay-settings.ts) - the
  // shrunk Settings card is button-only (the "Overlay settings" button).

  render();
}
