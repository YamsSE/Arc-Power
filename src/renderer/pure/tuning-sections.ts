// Tuning page section-collapse preferences. A local UI preference (like the
// sidebar width in app.ts and the hidden-tabs store in pure/hidden-tabs.ts),
// so it stays in localStorage and out of the native settings envelope: the
// collapsed state is presentation only, both surfaces (Electron + Tauri
// WebView2) keep a per-user localStorage, and no native code changes.
// Default is EXPANDED (the pre-collapse behaviour) for both sections.

export type TuningSectionId = 'controls' | 'fanEditor';

const STORAGE_KEYS: Record<TuningSectionId, string> = {
  controls: 'arcpower.tuning.controlsCollapsed.v1',
  fanEditor: 'arcpower.tuning.fanEditorCollapsed.v1',
};

type Reader = Pick<Storage, 'getItem'>;
type Writer = Pick<Storage, 'setItem'>;

export function readTuningSectionCollapsed(
  id: TuningSectionId,
  storage: Reader = localStorage,
): boolean {
  try {
    return storage.getItem(STORAGE_KEYS[id]) === 'true';
  } catch {
    return false;
  }
}

export function writeTuningSectionCollapsed(
  id: TuningSectionId,
  collapsed: boolean,
  storage: Writer = localStorage,
): void {
  try {
    storage.setItem(STORAGE_KEYS[id], collapsed ? 'true' : 'false');
  } catch {
    // Storage unavailable (private mode / quota): the toggle still works for
    // this session; the preference just does not survive a relaunch.
  }
}
