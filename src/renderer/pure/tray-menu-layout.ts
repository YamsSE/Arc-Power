// Arc Power - custom tray menu geometry and row model.
//
// The native host owns the monitor/tray measurements (physical pixels) and
// converts them to CSS pixels before sending them. This module owns the
// placement math so the same rules apply on every taskbar edge: the menu sits
// against the tray icon, inside the monitor work area, and the Active Profile
// flyout opens beside it - flipping to the other side when it would overflow.
// It is intentionally DOM-free and fully unit tested.

export interface TrayMenuRect {
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface TrayMenuPanelSize {
  width: number;
  height: number;
}

export type TaskbarSide = 'top' | 'bottom' | 'left' | 'right';
export type FlyoutSide = 'left' | 'right';

export interface TrayMenuPlacement {
  /** Window bounds in CSS pixels, relative to the monitor origin. */
  window: TrayMenuRect;
  /** Menu panel offset inside that window. */
  menu: TrayMenuRect;
  /** Flyout panel offset inside that window (meaningful when open). */
  flyout: TrayMenuRect;
  side: TaskbarSide;
  flyoutSide: FlyoutSide;
}

export interface TrayMenuLayoutInput {
  anchor: TrayMenuRect;
  workArea: TrayMenuRect;
  /** Full monitor bounds; the work-area inset reveals the taskbar edge. */
  monitorArea?: TrayMenuRect;
  menu: TrayMenuPanelSize;
  flyout: TrayMenuPanelSize;
  flyoutOpen: boolean;
  gap?: number;
  margin?: number;
}

export interface TrayMenuProfile {
  id: string;
  label: string;
  checked: boolean;
}

export type TrayMenuRow =
  | {
    kind: 'item';
    id: string;
    label: string;
    /** The Active Profile row opens a second panel instead of dispatching. */
    flyout?: true;
  }
  | { kind: 'separator'; id: string };

/** The shipped native menu labels. Do not localize or reorder here. */
export const TRAY_MENU_LABELS = Object.freeze({
  toggle: 'Show / Hide window',
  profiles: 'Active Profile',
  record: 'Start / Stop Recording',
  replay: 'Start / Stop Instant Replay',
  overlay: 'Toggle Overlay',
  quit: 'Quit',
});

const FALLBACK_WORK_AREA: TrayMenuRect = { x: 0, y: 0, width: 1920, height: 1080 };

function number(value: unknown, fallback: number): number {
  return typeof value === 'number' && Number.isFinite(value) ? value : fallback;
}

function normalizeRect(value: Partial<TrayMenuRect> | null | undefined, fallback: TrayMenuRect): TrayMenuRect {
  const width = Math.max(1, number(value?.width, fallback.width));
  const height = Math.max(1, number(value?.height, fallback.height));
  return { x: number(value?.x, fallback.x), y: number(value?.y, fallback.y), width, height };
}

function clamp(value: number, min: number, max: number): number {
  return Math.max(min, Math.min(max, value));
}

/** Place a span of `size` inside [min, max]; oversized spans pin to min. */
function clampStart(start: number, size: number, min: number, max: number): number {
  if (size >= max - min) return min;
  return clamp(start, min, max - size);
}

/**
 * The tray icon lives in the taskbar. The monitor/work-area inset identifies
 * the taskbar edge exactly (Windows removes the taskbar strip from the work
 * area), including a left taskbar whose icon sits near the bottom corner.
 * When the taskbar is auto-hidden the work area matches the monitor, so fall
 * back to the nearest work-area edge.
 */
export function taskbarSide(
  anchor: TrayMenuRect,
  workArea: TrayMenuRect,
  monitorArea?: TrayMenuRect,
): TaskbarSide {
  if (monitorArea) {
    const monitorRight = monitorArea.x + monitorArea.width;
    const monitorBottom = monitorArea.y + monitorArea.height;
    const workRight = workArea.x + workArea.width;
    const workBottom = workArea.y + workArea.height;
    const insets: Array<[TaskbarSide, number]> = [
      ['top', workArea.y - monitorArea.y],
      ['bottom', monitorBottom - workBottom],
      ['left', workArea.x - monitorArea.x],
      ['right', monitorRight - workRight],
    ];
    let largest = insets[0];
    for (const candidate of insets) if (candidate[1] > largest[1]) largest = candidate;
    if (largest[1] > 0.5) return largest[0];
  }

  const right = workArea.x + workArea.width;
  const bottom = workArea.y + workArea.height;
  const distances: Array<[TaskbarSide, number]> = [
    ['top', Math.abs(anchor.y - workArea.y)],
    ['bottom', Math.abs(anchor.y + anchor.height - bottom)],
    ['left', Math.abs(anchor.x - workArea.x)],
    ['right', Math.abs(anchor.x + anchor.width - right)],
  ];
  let best = distances[0];
  for (const candidate of distances) if (candidate[1] < best[1]) best = candidate;
  return best[0];
}

export function placeTrayMenu(input: TrayMenuLayoutInput): TrayMenuPlacement {
  const gap = Math.max(0, number(input.gap, 6));
  const margin = Math.max(0, number(input.margin, 8));
  const work = normalizeRect(input.workArea, FALLBACK_WORK_AREA);
  const anchor = normalizeRect(input.anchor, { x: work.x, y: work.y + work.height, width: 1, height: 1 });
  const monitor = input.monitorArea ? normalizeRect(input.monitorArea, work) : undefined;
  const side = taskbarSide(anchor, work, monitor);

  const leftBound = work.x + margin;
  const topBound = work.y + margin;
  const rightBound = work.x + work.width - margin;
  const bottomBound = work.y + work.height - margin;
  const availableWidth = Math.max(1, rightBound - leftBound);
  const availableHeight = Math.max(1, bottomBound - topBound);

  const menuWidth = Math.min(Math.max(1, number(input.menu.width, 216)), availableWidth);
  const menuHeight = Math.min(Math.max(1, number(input.menu.height, 1)), availableHeight);

  let menuX: number;
  let menuY: number;
  switch (side) {
    case 'top':
      menuX = clampStart(anchor.x + anchor.width / 2 - menuWidth / 2, menuWidth, leftBound, rightBound);
      menuY = clampStart(anchor.y + anchor.height + gap, menuHeight, topBound, bottomBound);
      break;
    case 'left':
      menuX = clampStart(anchor.x + anchor.width + gap, menuWidth, leftBound, rightBound);
      menuY = clampStart(anchor.y + anchor.height / 2 - menuHeight / 2, menuHeight, topBound, bottomBound);
      break;
    case 'right':
      menuX = clampStart(anchor.x - gap - menuWidth, menuWidth, leftBound, rightBound);
      menuY = clampStart(anchor.y + anchor.height / 2 - menuHeight / 2, menuHeight, topBound, bottomBound);
      break;
    case 'bottom':
    default:
      menuX = clampStart(anchor.x + anchor.width / 2 - menuWidth / 2, menuWidth, leftBound, rightBound);
      menuY = clampStart(anchor.y - gap - menuHeight, menuHeight, topBound, bottomBound);
      break;
  }

  const flyoutWidth = Math.min(Math.max(1, number(input.flyout.width, 200)), availableWidth);
  const flyoutHeight = Math.min(Math.max(1, number(input.flyout.height, 1)), availableHeight);
  // Prefer the right side; flip only when the flyout would leave the work area.
  const rightSpace = rightBound - (menuX + menuWidth + gap);
  const leftSpace = (menuX - gap) - leftBound;
  const flyoutSide: FlyoutSide = rightSpace >= flyoutWidth || rightSpace >= leftSpace ? 'right' : 'left';
  const preferredFlyoutX = flyoutSide === 'right' ? menuX + menuWidth + gap : menuX - gap - flyoutWidth;
  const flyoutX = clampStart(preferredFlyoutX, flyoutWidth, leftBound, rightBound);
  const flyoutY = clampStart(menuY, flyoutHeight, topBound, bottomBound);

  if (!input.flyoutOpen) {
    return {
      window: { x: menuX, y: menuY, width: menuWidth, height: menuHeight },
      menu: { x: 0, y: 0, width: menuWidth, height: menuHeight },
      flyout: { x: flyoutX - menuX, y: flyoutY - menuY, width: flyoutWidth, height: flyoutHeight },
      side,
      flyoutSide,
    };
  }

  const windowLeft = Math.min(menuX, flyoutX);
  const windowTop = Math.min(menuY, flyoutY);
  const windowRight = Math.max(menuX + menuWidth, flyoutX + flyoutWidth);
  const windowBottom = Math.max(menuY + menuHeight, flyoutY + flyoutHeight);
  return {
    window: {
      x: windowLeft,
      y: windowTop,
      width: Math.max(1, windowRight - windowLeft),
      height: Math.max(1, windowBottom - windowTop),
    },
    menu: { x: menuX - windowLeft, y: menuY - windowTop, width: menuWidth, height: menuHeight },
    flyout: { x: flyoutX - windowLeft, y: flyoutY - windowTop, width: flyoutWidth, height: flyoutHeight },
    side,
    flyoutSide,
  };
}

/**
 * Rebuild the host-provided profile list defensively. The host already applies
 * the profile identity/label rules; this only protects the menu renderer from
 * malformed input and preserves one row per unique profile id.
 */
export function trayMenuProfiles(value: unknown): TrayMenuProfile[] {
  if (!Array.isArray(value)) return [];
  const seen = new Set<string>();
  const profiles: TrayMenuProfile[] = [];
  for (const raw of value) {
    if (!raw || typeof raw !== 'object') continue;
    const record = raw as Record<string, unknown>;
    const id = typeof record.id === 'string' ? record.id : '';
    if (!id || id.length > 512 || seen.has(id)) continue;
    seen.add(id);
    const label = typeof record.label === 'string' && record.label.trim()
      ? record.label
      : 'Unnamed profile';
    profiles.push({ id, label, checked: record.checked === true });
    if (profiles.length >= 1000) break;
  }
  return profiles;
}

/**
 * The menu rows in the shipped order. The Active Profile row (and the
 * separator after it) is omitted when no eligible profile exists - matching
 * the native submenu's own omission rule.
 */
export function trayMenuRows(profiles: readonly TrayMenuProfile[]): TrayMenuRow[] {
  const rows: TrayMenuRow[] = [
    { kind: 'item', id: 'toggle', label: TRAY_MENU_LABELS.toggle },
  ];
  if (profiles.length > 0) {
    rows.push({ kind: 'item', id: 'profiles', label: TRAY_MENU_LABELS.profiles, flyout: true });
    rows.push({ kind: 'separator', id: 'after-profiles' });
  }
  rows.push({ kind: 'item', id: 'record', label: TRAY_MENU_LABELS.record });
  rows.push({ kind: 'item', id: 'replay', label: TRAY_MENU_LABELS.replay });
  rows.push({ kind: 'separator', id: 'before-overlay' });
  rows.push({ kind: 'item', id: 'overlay', label: TRAY_MENU_LABELS.overlay });
  rows.push({ kind: 'separator', id: 'before-quit' });
  rows.push({ kind: 'item', id: 'quit', label: TRAY_MENU_LABELS.quit });
  return rows;
}
