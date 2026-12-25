// Shared apply copy - the sentences the renderer, the tray and the boot
// path must say identically. Keep this module dependency-free so the native
// main process and the renderer can both import it.

// M22: there is NO in-session unlock on driver 8974 (a {0,0} GpuLockSet
// write min-pins instead of unlocking and resetToDefaults does not clear a
// held lock), so the honest guidance is the reboot.
export const LOCKED_MODE_GUIDANCE =
  'Overclocking is locked on this GPU (voltage locked mode). The GPU lock is held - reboot to clear it, then apply changes.';

// A policy note is NOT a failure: the app's device-limits row disagrees with
// the driver's own default (e.g. a policy PL cap below the driver default).
// The same title is the info toast in the renderer and the line prefix in the
// boot/reset diagnostics.
export const POLICY_NOTE_TITLE = 'Policy note';
