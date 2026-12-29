// Arc Power - M3-C-D/M3-C-E Advanced OC Mode enable confirm modal.
//
// Shown once when the user switches the OC mode from Stock to Advanced on
// the Overclocking tab: the honest beyond-Intel-specs disclaimer. Only the
// user's explicit confirm enables the mode; Cancel keeps stock mode.
//
// M3-C-D (double-dialog decision): the PER-APPLY extended-range confirm is
// GONE from every apply path (OC tab, Profiles page, tray) - in Advanced
// mode this mode-enable confirm already warned; in Stock mode the shared
// oc-mode gate refuses extended values with a toast/balloon, never a
// dead-end confirm dialog.

import { showConfirmModal } from './modal-dialog.ts';

export const ADVANCED_MODE_WARNING =
  'Advanced OC Mode exposes power and temperature limits beyond Intel\u2019s standard limit. Whether the card accepts them depends on the card, the driver and the power supply (the Acer BiFrost profile used 300 W). Enable Advanced OC Mode?';

export function showAdvancedModeConfirm(deviceName: string): Promise<boolean> {
  return showConfirmModal({
    title: 'Advanced OC Mode',
    subtitle: deviceName,
    body: ADVANCED_MODE_WARNING,
    confirmLabel: 'Enable Advanced OC Mode',
    confirmClass: 'btn btn-danger',
  });
}
