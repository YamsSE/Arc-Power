import type { StartupGetState } from '../types.ts';
import { el } from '../dom.ts';

export type StartupWarning = NonNullable<StartupGetState['warning']>;

/**
 * Why Windows startup is unavailable or unreliable, in the user's terms. Kept
 * next to the derivation so the Settings copy cannot drift from the backend
 * tokens.
 */
export function startupWarningText(warning: StartupWarning): string {
  switch (warning) {
    case 'temp':
    case 'build-folder':
      return 'Arc Power is running from a temporary or build folder, so it cannot register to start with Windows. Move it to a permanent folder, or install Arc Power.';
    case 'removable-drive':
    case 'network-drive':
      return 'Arc Power is running from a removable or network drive, so it cannot register to start with Windows. Copy it to a local drive, or install Arc Power.';
    case 'missing-target':
      return 'The saved startup entry points at a file that no longer exists. Toggle Start with Windows to repair it.';
    case 'legacy-task':
      return 'An old Arc Power start-up task (ArcPowerBootApply) could not be removed. Run Arc Power as administrator once, or delete that task in Task Scheduler.';
  }
}

/**
 * A disposable running location blocks the toggle outright: no registration
 * can survive there. A stale entry only needs a hint, because toggling repairs
 * it and launch-time reconcile does the same on its own, and a legacy task that
 * outlived its retirement only needs the one administrator action its copy
 * names.
 */
export function startupBlocked(registration: StartupGetState | null): boolean {
  const warning = registration?.warning;
  return !!warning && warning !== 'missing-target' && warning !== 'legacy-task';
}

/**
 * The checkbox is the saved launch intent; startup-get reports verified
 * ownership. A blocked location wins over the intent: the box is shown off and
 * disabled rather than claiming a startup that cannot exist.
 */
export function launchPreferenceState(
  intent: boolean, registration: StartupGetState | null, profileIntent = false,
): {
  checked: boolean;
  status: 'unknown' | 'unverified' | 'profile-unverified' | 'launch' | 'profile' | 'none' | 'blocked' | 'stale';
} {
  if (!registration) return { checked: intent, status: 'unknown' };
  if (startupBlocked(registration)) return { checked: false, status: 'blocked' };
  if (registration.warning === 'missing-target') return { checked: intent, status: 'stale' };
  if (intent) return { checked: true, status: registration.startWithWindows ? 'launch' : 'unverified' };
  return { checked: false, status: registration.applyOnBoot ? 'profile' : profileIntent ? 'profile-unverified' : 'none' };
}

export function launchPreferenceCheckbox(checked: boolean, known: boolean, pending: boolean,
  onChange: (checked: boolean) => void, disabled = false): HTMLInputElement {
  const input = el('input', {
    type: 'checkbox', class: 'settings-checkbox', dataset: { setting: 'startWithWindows' },
    checked, disabled: !known || pending || disabled,
    onchange: (event: Event) => onChange((event.target as HTMLInputElement).checked),
  });
  input.indeterminate = !known;
  return input;
}

/** The settings-save handler is the sole registration writer for this toggle. */
export async function saveLaunchPreference(
  save: (patch: { startWithWindows: boolean }) => Promise<unknown>, enabled: boolean,
): Promise<void> {
  await save({ startWithWindows: enabled });
}

/**
 * The explicit removal action releases the shared registration through the
 * settings save. Turning the task off directly would not last: the next
 * launch's reconcile recreates it while either intent stays persisted, and the
 * save writes the registration before the intent, so both agree afterwards.
 */
export function startupRemovalPatch(): { startWithWindows: false; ocOnBoot: false } {
  return { startWithWindows: false, ocOnBoot: false };
}

/**
 * The action is meaningful only where the shared Windows task exists: a
 * packaged copy that owns one. Dev uses the Run value, and nothing is offered
 * when no registration is present.
 */
export function startupRemovalVisible(
  buildKind: string, registration: StartupGetState | null,
): boolean {
  return (buildKind === 'installed' || buildKind === 'portable') && registration?.registered === true;
}

export interface BootApplyInput {
  ocOnBoot: boolean;
  activeProfileNames: string[];
  waiverAccepted: boolean;
  /** The running copy cannot register itself to start with Windows. */
  blocked: boolean;
  /** Windows really has a start-up task, so logon would run this apply. */
  applyOnBoot: boolean;
  /** Who may write it; `null` when startup-get could not say. */
  elevated: boolean | null;
}

export type BootApplyReason =
  | 'waiver' | 'disabled' | 'no-active-profile' | 'blocked' | 'unregistered' | 'elevation' | 'ready';

/**
 * Why start-at-boot will or will not apply a profile. The two toggles are
 * independent: Start with Windows only launches Arc Power, while start-at-boot
 * only applies the active profile when Arc Power starts. Neither replaces the
 * other, so the copy has to name the actual reason instead of a bare "off".
 * The order below is the precedence: an earlier reason always wins, and an
 * unknown elevation never warns.
 */
export function bootApplyState(input: BootApplyInput): { reason: BootApplyReason; note: string } {
  if (!input.waiverAccepted) {
    return { reason: 'waiver', note: 'Accept the warranty waiver to enable start-at-boot.' };
  }
  if (!input.ocOnBoot) {
    return {
      reason: 'disabled',
      note: 'Start at boot is off, so no profile is applied when Arc Power launches. Start with Windows is a separate setting that only launches Arc Power.',
    };
  }
  if (input.activeProfileNames.length === 0) {
    return {
      reason: 'no-active-profile',
      note: 'No active profile is selected, so there is nothing to apply when Arc Power launches.',
    };
  }
  const names = input.activeProfileNames.map((name) => `"${name}"`).join(' and ');
  if (input.blocked) {
    return {
      reason: 'blocked',
      note: `Applies ${names} whenever Arc Power starts. This copy cannot start with Windows from its current folder, so it applies on your next manual launch.`,
    };
  }
  if (!input.applyOnBoot) {
    return {
      reason: 'unregistered',
      note: 'Applies nothing yet: Windows has no working Arc Power start-up task. Turn on Start with Windows in Settings to create the shared start-up task.',
    };
  }
  if (input.elevated === false) {
    return {
      reason: 'elevation',
      note: `Applies ${names} when Windows starts Arc Power. Arc Power is not running with administrator rights, so this launch cannot apply the profile; open Arc Power from the Start menu and approve the prompt to apply it now.`,
    };
  }
  return { reason: 'ready', note: `Applies ${names} when Arc Power starts.` };
}
