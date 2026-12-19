// Arc Power - dock collapse preference (pure, DOM-free).
//
// The collapsed dock is a local UI preference like the sidebar width, so it
// lives in localStorage instead of the native settings envelope.
export const DOCK_COLLAPSED_KEY = 'arcpower.dock.collapsed.v1';

type Reader = Pick<Storage, 'getItem'>;
type Writer = Pick<Storage, 'setItem'>;

export function readDockCollapsed(storage: Reader = localStorage): boolean {
  try {
    return storage.getItem(DOCK_COLLAPSED_KEY) === 'true';
  } catch {
    return false;
  }
}

export function writeDockCollapsed(collapsed: boolean, storage: Writer = localStorage): void {
  try {
    storage.setItem(DOCK_COLLAPSED_KEY, collapsed ? 'true' : 'false');
  } catch {
    // Storage unavailable: the dock keeps its session state.
  }
}

/** The classic sidebar is pre-dock chrome: it always ignores the class. */
export function dockCollapseActive(collapsed: boolean, theme: string): boolean {
  return collapsed && theme !== 'classic';
}

export function dockCollapseLabel(collapsed: boolean): string {
  return collapsed ? 'Expand dock with labels' : 'Collapse dock to icons';
}
