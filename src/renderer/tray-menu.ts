// Arc Power - custom-drawn tray context menu controller.
//
// The native host owns the tray, the monitor geometry and the persisted
// profile/settings snapshot; this renderer owns presentation, keyboard
// navigation, ARIA and the flyout. Menu activation ids are the SAME ids the
// native menu emits ('toggle', 'apply-profile:<id>', 'record', 'replay',
// 'overlay', 'quit'), so there is one action vocabulary.
//
// The host keeps the window hidden until this controller acknowledges
// 'shown' after laying out the fresh rows, which prevents a stale-content
// flash on reopen without waiting for a throttled animation frame.

import { api } from './ipc.ts';
import type { TrayMenuOpenPayload, TrayMenuRect } from './arcpower.d.ts';
import {
  placeTrayMenu,
  trayMenuProfiles,
  trayMenuRows,
  type TrayMenuPlacement,
  type TrayMenuProfile,
} from './pure/tray-menu-layout.ts';

const SUPPORTED_THEMES = new Set(['classic', 'dark', 'midnight', 'light', 'red', 'yellow']);
const MAX_PANEL_HEIGHT = 360;
const DEFAULT_WORK_AREA: TrayMenuRect = { x: 0, y: 0, width: 1920, height: 1080 };

function required(id: string): HTMLElement {
  const node = document.getElementById(id);
  if (!node) throw new Error(`Tray menu markup is missing #${id}`);
  return node;
}

const menuPanel = required('tray-menu');
const flyoutPanel = required('tray-menu-flyout');

let open = false;
let profiles: TrayMenuProfile[] = [];
let flyoutOpen = false;
let panel: 'menu' | 'flyout' = 'menu';
let menuActive = 0;
let flyoutActive = 0;
let anchor: TrayMenuRect | null = null;
let workArea: TrayMenuRect = DEFAULT_WORK_AREA;
let monitorArea: TrayMenuRect | null = null;
// Resizing/moving the window can transiently change the element under the
// pointer; hover handlers must not toggle the flyout during that transition.
let layoutInFlight = 0;

function finite(value: unknown, fallback: number): number {
  return typeof value === 'number' && Number.isFinite(value) ? value : fallback;
}

function rectFrom(value: unknown, fallback: TrayMenuRect): TrayMenuRect {
  if (!value || typeof value !== 'object') return { ...fallback };
  const record = value as Record<string, unknown>;
  return {
    x: finite(record.x, fallback.x),
    y: finite(record.y, fallback.y),
    width: Math.max(1, finite(record.width, fallback.width)),
    height: Math.max(1, finite(record.height, fallback.height)),
  };
}

function themeValue(value: unknown): string | null {
  return typeof value === 'string' && SUPPORTED_THEMES.has(value) ? value : null;
}

function span(className: string, text?: string): HTMLSpanElement {
  const node = document.createElement('span');
  node.className = className;
  if (text !== undefined) node.textContent = text;
  return node;
}

function nodes(container: HTMLElement): HTMLElement[] {
  return [...container.querySelectorAll<HTMLElement>('.tray-menu-item')];
}

function clearTabStops(container: HTMLElement): void {
  for (const node of nodes(container)) node.tabIndex = -1;
}

function setActive(which: 'menu' | 'flyout', index: number, focus: boolean): void {
  const container = which === 'menu' ? menuPanel : flyoutPanel;
  const list = nodes(container);
  if (list.length === 0) return;
  const bounded = ((index % list.length) + list.length) % list.length;
  if (which === 'menu') {
    menuActive = bounded;
    if (focus) clearTabStops(flyoutPanel);
  } else {
    flyoutActive = bounded;
    if (focus) clearTabStops(menuPanel);
  }
  list.forEach((node, nodeIndex) => {
    const active = nodeIndex === bounded;
    node.tabIndex = active ? 0 : -1;
    node.classList.toggle('is-active', active);
  });
  if (focus) {
    const active = list[bounded];
    active?.focus({ preventScroll: true });
    // A long profile flyout scrolls; keep the keyboard-active row visible.
    active?.scrollIntoView({ block: 'nearest' });
  }
}

function activeNode(): HTMLElement | null {
  const container = panel === 'menu' ? menuPanel : flyoutPanel;
  const list = nodes(container);
  const index = panel === 'menu' ? menuActive : flyoutActive;
  return list[index] ?? list[0] ?? null;
}

/**
 * Re-assert the roving tab stop after the host shows and focuses the window.
 * Focus requested while the window is hidden does not survive the show, which
 * would leave the tab stop (and the screen-reader position) unset. A row the
 * user already reached between the layout pass and the show is kept.
 */
function refocusActive(): void {
  if (!open) return;
  const current = document.activeElement;
  if (current && (menuPanel.contains(current) || flyoutPanel.contains(current))) {
    panel = menuPanel.contains(current) ? 'menu' : 'flyout';
    return;
  }
  setActive(panel, panel === 'menu' ? menuActive : flyoutActive, true);
}

function buildMenu(): void {
  const fragment = document.createDocumentFragment();
  const rows = trayMenuRows(profiles);
  // Rows interleave separators with items, but setActive() indexes the item
  // list only. Track the item index separately; passing the row index made a
  // hover select an unrelated row (hovering Quit activated Start Recording).
  let itemIndex = -1;
  rows.forEach((row) => {
    if (row.kind === 'separator') {
      const separator = document.createElement('div');
      separator.className = 'tray-menu-separator';
      separator.id = `tray-menu-separator-${row.id}`;
      separator.setAttribute('role', 'separator');
      fragment.append(separator);
      return;
    }
    itemIndex += 1;
    const index = itemIndex;
    const item = document.createElement('div');
    item.className = 'tray-menu-item';
    item.id = `tray-menu-item-${row.id}`;
    item.dataset.id = row.id;
    item.setAttribute('role', 'menuitem');
    item.tabIndex = -1;
    if (row.flyout) {
      item.setAttribute('aria-haspopup', 'menu');
      item.setAttribute('aria-expanded', 'false');
      item.setAttribute('aria-controls', 'tray-menu-flyout');
    }
    const gutter = span('tray-menu-gutter');
    gutter.setAttribute('aria-hidden', 'true');
    gutter.append(span('tray-menu-check', '\u2713'));
    const trailing = span(row.flyout ? 'tray-menu-chevron' : 'tray-menu-trailing');
    trailing.setAttribute('aria-hidden', 'true');
    item.append(gutter, span('tray-menu-label', row.label), trailing);
    item.addEventListener('pointerenter', () => {
      if (!open || layoutInFlight > 0) return;
      panel = 'menu';
      setActive('menu', index, false);
      if (row.flyout) openFlyout(false);
      else if (flyoutOpen) closeFlyout(false);
    });
    item.addEventListener('click', (event) => {
      event.preventDefault();
      if (!open) return;
      if (row.flyout) openFlyout(true);
      else void sendAction(row.id);
    });
    fragment.append(item);
  });
  menuPanel.replaceChildren(fragment);
}

function buildFlyout(): void {
  const fragment = document.createDocumentFragment();
  profiles.forEach((profile, index) => {
    const item = document.createElement('div');
    item.className = 'tray-menu-item';
    item.id = `tray-menu-profile-${index}`;
    item.dataset.profileId = profile.id;
    // Several profiles can be active at once (one per GPU key), so this is a
    // multi-check list: menuitemradio would claim exclusive selection.
    item.setAttribute('role', 'menuitemcheckbox');
    item.setAttribute('aria-checked', profile.checked ? 'true' : 'false');
    item.tabIndex = -1;
    const gutter = span('tray-menu-gutter');
    gutter.setAttribute('aria-hidden', 'true');
    gutter.append(span('tray-menu-check', '\u2713'));
    const trailing = span('tray-menu-trailing');
    trailing.setAttribute('aria-hidden', 'true');
    item.append(gutter, span('tray-menu-label', profile.label), trailing);
    item.addEventListener('pointerenter', () => {
      if (!open || !flyoutOpen || layoutInFlight > 0) return;
      panel = 'flyout';
      setActive('flyout', index, false);
    });
    item.addEventListener('click', (event) => {
      event.preventDefault();
      if (!open) return;
      void sendAction(`apply-profile:${profile.id}`);
    });
    fragment.append(item);
  });
  flyoutPanel.replaceChildren(fragment);
}

function syncFlyout(): void {
  const profileRow = menuPanel.querySelector<HTMLElement>('[data-id="profiles"]');
  profileRow?.setAttribute('aria-expanded', flyoutOpen ? 'true' : 'false');
  flyoutPanel.dataset.open = flyoutOpen ? 'true' : 'false';
  flyoutPanel.setAttribute('aria-hidden', flyoutOpen ? 'false' : 'true');
  if (!flyoutOpen) clearTabStops(flyoutPanel);
}

function applyPlacement(placement: TrayMenuPlacement): void {
  // The chevron must point at the flyout, which flips left at the screen edge.
  menuPanel.dataset.flyoutSide = placement.flyoutSide;
  menuPanel.style.left = `${placement.menu.x}px`;
  menuPanel.style.top = `${placement.menu.y}px`;
  menuPanel.style.width = `${placement.menu.width}px`;
  flyoutPanel.style.left = `${placement.flyout.x}px`;
  flyoutPanel.style.top = `${placement.flyout.y}px`;
  flyoutPanel.style.width = `${placement.flyout.width}px`;
}

async function relayout(): Promise<void> {
  if (!anchor) return;
  const maxHeight = Math.max(80, Math.min(MAX_PANEL_HEIGHT, workArea.height - 16));
  menuPanel.style.maxHeight = `${maxHeight}px`;
  flyoutPanel.style.maxHeight = `${maxHeight}px`;
  const menu = {
    width: Math.max(216, menuPanel.offsetWidth),
    height: Math.max(1, menuPanel.offsetHeight),
  };
  const flyout = profiles.length > 0
    ? { width: Math.max(200, flyoutPanel.offsetWidth), height: Math.max(1, flyoutPanel.offsetHeight) }
    : { width: 1, height: 1 };
  const placement = placeTrayMenu({
    anchor,
    workArea,
    ...(monitorArea ? { monitorArea } : {}),
    menu,
    flyout,
    flyoutOpen: flyoutOpen && profiles.length > 0,
  });
  // Panels move first, then the host window resizes around them; CSS offsets
  // are relative to the window origin, so the menu stays visually anchored.
  applyPlacement(placement);
  layoutInFlight += 1;
  try {
    await api.trayMenuCommand({
      op: 'bounds',
      bounds: placement.window,
      // The host window is one transparent rectangle. Naming the visible
      // panels lets the host clip the window's hit region to them, so the
      // blank area beside the shorter flyout stays click-through.
      panels: flyoutOpen && profiles.length > 0
        ? [placement.menu, placement.flyout]
        : [placement.menu],
    });
  } catch (error) {
    console.error('[tray-menu] layout bounds failed', error);
  } finally {
    layoutInFlight = Math.max(0, layoutInFlight - 1);
  }
}

function openFlyout(focus: boolean): void {
  if (!open || profiles.length === 0) return;
  const profileRowIndex = nodes(menuPanel).findIndex((node) => node.dataset.id === 'profiles');
  if (profileRowIndex >= 0) menuActive = profileRowIndex;
  if (!flyoutOpen) {
    flyoutOpen = true;
    const checked = profiles.findIndex((profile) => profile.checked);
    flyoutActive = checked >= 0 ? checked : 0;
    syncFlyout();
    if (focus) panel = 'flyout';
    void relayout().then(() => {
      if (!flyoutOpen) return;
      if (focus) setActive('flyout', flyoutActive, true);
      else clearTabStops(flyoutPanel);
    });
    return;
  }
  if (focus) {
    panel = 'flyout';
    setActive('flyout', flyoutActive, true);
  }
}

function closeFlyout(restoreFocus: boolean): void {
  if (!flyoutOpen) return;
  flyoutOpen = false;
  syncFlyout();
  void relayout();
  // A hidden panel must never keep logical focus: pointer-out closes still
  // return DOM focus to the Active Profile row when it was inside the flyout.
  const focusWasFlyout = panel === 'flyout';
  panel = 'menu';
  if (restoreFocus || focusWasFlyout) setActive('menu', menuActive, true);
}

function moveActive(delta: number): void {
  const list = nodes(panel === 'menu' ? menuPanel : flyoutPanel);
  if (list.length === 0) return;
  const index = panel === 'menu' ? menuActive : flyoutActive;
  setActive(panel, index + delta, true);
}

function goToEdge(last: boolean): void {
  const list = nodes(panel === 'menu' ? menuPanel : flyoutPanel);
  if (list.length === 0) return;
  setActive(panel, last ? list.length - 1 : 0, true);
}

function activateActive(): void {
  const node = activeNode();
  if (!node) return;
  if (panel === 'flyout') {
    const profileId = node.dataset.profileId;
    if (profileId) void sendAction(`apply-profile:${profileId}`);
    return;
  }
  const id = node.dataset.id;
  if (!id) return;
  if (id === 'profiles') openFlyout(true);
  else void sendAction(id);
}

async function sendAction(id: string): Promise<void> {
  if (!open) return;
  open = false;
  flyoutOpen = false;
  try {
    await api.trayMenuCommand({ op: 'action', id });
  } catch (error) {
    console.error('[tray-menu] action failed', error);
  }
}

async function dismiss(): Promise<void> {
  if (!open) return;
  open = false;
  flyoutOpen = false;
  try {
    await api.trayMenuCommand({ op: 'dismiss' });
  } catch (error) {
    console.error('[tray-menu] dismiss failed', error);
  }
}

function handleOpen(payload: TrayMenuOpenPayload): void {
  const theme = themeValue(payload?.theme);
  if (theme) document.documentElement.dataset.theme = theme;
  profiles = trayMenuProfiles(payload?.profiles);
  anchor = rectFrom(payload?.anchor, { x: 0, y: DEFAULT_WORK_AREA.height, width: 1, height: 1 });
  workArea = rectFrom(payload?.workArea, DEFAULT_WORK_AREA);
  monitorArea = payload?.monitorArea ? rectFrom(payload.monitorArea, workArea) : null;
  open = true;
  flyoutOpen = false;
  panel = 'menu';
  menuActive = 0;
  flyoutActive = 0;
  buildMenu();
  buildFlyout();
  syncFlyout();
  setActive('menu', 0, false);
  // The window is still hidden, so requestAnimationFrame is throttled by
  // the compositor (measured at ~1s). Layout is already forced synchronously
  // by the offsetWidth reads in relayout(); acknowledge immediately so the
  // host shows the window on the next task instead of a second later.
  void relayout().then(() => {
    if (!open) return;
    setActive('menu', 0, true);
    // Focus is requested while the host window is still hidden, so the roving
    // tab stop has to be re-applied once the window is actually shown and
    // focusable; otherwise the show clears DOM focus and screen readers start
    // from an unknown position.
    void api.trayMenuCommand({ op: 'shown' })
      .then(() => refocusActive())
      .catch((error) => {
        console.error('[tray-menu] show acknowledgement failed', error);
      });
  });
}

document.addEventListener('keydown', (event: KeyboardEvent) => {
  if (!open) return;
  switch (event.key) {
    case 'Escape':
      event.preventDefault();
      if (flyoutOpen) closeFlyout(true);
      else void dismiss();
      break;
    case 'ArrowDown':
      event.preventDefault();
      moveActive(1);
      break;
    case 'ArrowUp':
      event.preventDefault();
      moveActive(-1);
      break;
    case 'Home':
      event.preventDefault();
      goToEdge(false);
      break;
    case 'End':
      event.preventDefault();
      goToEdge(true);
      break;
    case 'ArrowRight': {
      if (panel !== 'menu') break;
      const node = activeNode();
      if (node?.dataset.id === 'profiles') {
        event.preventDefault();
        openFlyout(true);
      }
      break;
    }
    case 'ArrowLeft':
      if (panel === 'flyout' || flyoutOpen) {
        event.preventDefault();
        closeFlyout(true);
      }
      break;
    case 'Enter':
    case ' ':
      event.preventDefault();
      activateActive();
      break;
    case 'Tab':
      // Native menus close on Tab instead of trapping focus in a popup.
      event.preventDefault();
      void dismiss();
      break;
    default:
      break;
  }
});

document.addEventListener('pointerdown', (event) => {
  if (!open) return;
  const target = event.target as Node | null;
  if (target && (menuPanel.contains(target) || flyoutPanel.contains(target))) return;
  event.preventDefault();
  void dismiss();
});

// Crossing the transparent 6px gap between the menu and flyout must not
// close the flyout (it would make the submenu unreachable by mouse). Only
// leaving the whole popup or entering another menu row closes it.
document.documentElement.addEventListener('mouseleave', () => {
  if (open && flyoutOpen) closeFlyout(false);
});

// The host focuses the popup after showing it; if the platform delivers the
// focus without a DOM focus, restore the active row instead of leaving none.
window.addEventListener('focus', () => refocusActive());

document.addEventListener('contextmenu', (event) => event.preventDefault());

// The host pushes content before it shows the window. If the window survives a
// GPU process rebuild, this subscription is installed before the first push.
api.onTrayMenuOpen(handleOpen);
