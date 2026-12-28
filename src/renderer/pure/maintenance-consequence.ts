// Arc Power - Maintenance action consequences (pure, DOM-free).
//
// One source for the Settings Maintenance card and its confirm dialog. Every
// fact below comes from the lifecycle code that performs the action:
//   - src-tauri/src/main.rs:594 maintenance_and_relaunch(): every action
//     quiesces the services, relaunches Arc Power and exits, so ALL THREE
//     restart.
//   - src/main/cache-lifecycle.js resetArcPowerCachesSync(): Clear Cache
//     removes only the disposable cache roots (and the fan/IGCL DLL cache
//     files); the durable %APPDATA%\ArcPower directory is never a target.
//   - src/main/cache-lifecycle.js resetArcPowerDataSync(): Stock/Full Reset
//     remove the %APPDATA%\ArcPower children except TuningQuarantine,
//     runtime-version.json, DriverDownloads (Stock keeps it) and
//     recording.json (clips/markers + the recording folder are retained).
//   - src-tauri/src/main.rs:594 maintenance_and_relaunch() with the lifecycle
//     helpers: the resets also turn off the Start with Windows registration +
//     RTSS startup and remove the boot task;
//     that OS-level effect is deliberately outside this table's data columns.
//
// A fact the code does not determine is written '-' instead of guessed.

export type MaintenanceAction = 'clear-cache' | 'reset' | 'reset-with-drivers';

export interface MaintenanceConsequence {
  action: MaintenanceAction;
  /** Confirm-dialog title and accessible name. Visible button text is buttonLabel. */
  label: string;
  /** Short visible button text. Confirm title stays label. */
  buttonLabel: string;
  /** One visible card sentence. Confirm body stays maintenanceConsequenceSummary(). */
  cardSummary: string;
  /** What the action removes. */
  deletes: string;
  /** What survives the action. */
  keeps: string;
  /** Whether Arc Power relaunches (maintenanceAndRestart always does). */
  restarts: boolean;
}

export const MAINTENANCE_ACTIONS: readonly MaintenanceAction[] = Object.freeze([
  'clear-cache',
  'reset',
  'reset-with-drivers',
]);

const CONSEQUENCES: Readonly<Record<MaintenanceAction, MaintenanceConsequence>> = Object.freeze({
  'clear-cache': Object.freeze({
    action: 'clear-cache',
    label: 'Clear Cache',
    buttonLabel: 'Clear',
    cardSummary: 'Removes cache. Keeps profiles, settings, downloads, clips. Relaunches.',
    deletes: 'Cache',
    keeps: 'Profiles, settings, driver downloads, clips',
    restarts: true,
  }),
  reset: Object.freeze({
    action: 'reset',
    label: 'Stock Reset',
    buttonLabel: 'Reset',
    cardSummary: 'Removes cache, settings, profiles. Keeps downloads, clips, quarantine. Relaunches.',
    deletes: 'Cache, settings, profiles',
    keeps: 'Driver downloads, clips, quarantined tunings',
    restarts: true,
  }),
  'reset-with-drivers': Object.freeze({
    action: 'reset-with-drivers',
    label: 'Full Reset',
    buttonLabel: 'Full Reset',
    cardSummary: 'Removes cache, settings, profiles, downloads. Keeps clips, quarantine. Relaunches.',
    deletes: 'Cache, settings, profiles, driver downloads',
    keeps: 'Clips, quarantined tunings',
    restarts: true,
  }),
});

/** The card rows, in display order. */
export const MAINTENANCE_CONSEQUENCES: readonly MaintenanceConsequence[] = Object.freeze(
  MAINTENANCE_ACTIONS.map((action) => CONSEQUENCES[action]),
);

export function maintenanceConsequence(action: MaintenanceAction): MaintenanceConsequence {
  return CONSEQUENCES[action];
}

/** Lower-case only the leading character so cells read as a sentence tail. */
function lowerFirst(value: string): string {
  return value.length > 0 ? value[0].toLowerCase() + value.slice(1) : value;
}

/**
 * The one-line consequence shown in the confirm dialog, e.g.
 * "Deletes cache - keeps profiles, settings, driver downloads, clips -
 * restarts Arc Power."
 */
export function maintenanceConsequenceSummary(action: MaintenanceAction): string {
  const { deletes, keeps, restarts } = maintenanceConsequence(action);
  return `Deletes ${lowerFirst(deletes)} - keeps ${lowerFirst(keeps)} - ${restarts
    ? 'restarts Arc Power.'
    : 'does not restart Arc Power.'}`;
}
