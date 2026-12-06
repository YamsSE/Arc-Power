import type { StartupGetState } from '../types.ts';
import { el } from '../dom.ts';

/** The checkbox is the saved launch intent; startup-get reports verified ownership. */
export function launchPreferenceState(intent: boolean, registration: StartupGetState | null, profileIntent = false): {
  checked: boolean;
  status: 'unknown' | 'unverified' | 'profile-unverified' | 'launch' | 'profile' | 'none';
} {
  if (!registration) return { checked: intent, status: 'unknown' };
  if (intent) return { checked: true, status: registration.startWithWindows ? 'launch' : 'unverified' };
  return { checked: false, status: registration.applyOnBoot ? 'profile' : profileIntent ? 'profile-unverified' : 'none' };
}

export function launchPreferenceCheckbox(checked: boolean, known: boolean, pending: boolean,
  onChange: (checked: boolean) => void): HTMLInputElement {
  const input = el('input', {
    type: 'checkbox', class: 'settings-checkbox', dataset: { setting: 'startWithWindows' },
    checked, disabled: !known || pending,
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
