// Arc Power - shell indicator for Intel driver downloads (Slice 3).
//
// One compact chip per visible download kind inside the global #gpu-header
// status strip (`.gpu-status`), ordered arc then pro. Idle/cancelled states
// render nothing so #gpu-header keeps its rest state (hidden when no other
// status is present). Progress updates mutate the existing chip DOM in place;
// only a phase (preparing/downloading/ready/error) or kind-set change
// restructures it. Completion/failure toasts are emitted once per transition
// (deduped per kind + version + state) and their action opens the Intel
// Driver Update dialog seeded from the controller, falling back to
// #/driver-library when release metadata is unavailable.
//
// Precedence: entries render arc before pro. A download is visible while it is
// active (preparing/downloading), ready, or errored; idle/cancelled are
// hidden. Each chip is a keyboard-focusable native button with an accessible
// name carrying kind, version, state and percent; the progress track exposes
// progressbar semantics (indeterminate while preparing). No aria-live regions
// are used, so progress ticks never spam announcements.

import { el, svgEl } from '../dom.ts';
import {
  getDriverDownloads,
  isDriverDownloadReady,
  type DriverDownloadState,
  type DriverDownloadsSnapshot,
} from '../driver-downloads.ts';
import type { IntelDriverKind, IntelDriverRelease } from '../pure/intel-driver-updates.ts';
import { toast, type ToastAction, type ToastKind } from './toast.ts';
import { showIntelDriverUpdateDialog } from './intel-driver-update-dialog.ts';

export type DriverDownloadIndicatorPhase = 'preparing' | 'downloading' | 'ready' | 'error';

export interface DriverDownloadIndicatorEntry {
  readonly kind: IntelDriverKind;
  readonly state: DriverDownloadState;
  readonly phase: DriverDownloadIndicatorPhase;
}

/** Display order precedence: arc always comes before pro. */
export const DRIVER_DOWNLOAD_INDICATOR_KINDS: readonly IntelDriverKind[] = ['arc', 'pro'];

export interface DriverDownloadIndicatorOptions {
  /** Snapshot reader used by the dialog's onDownloaded refresh. */
  getDownloads?: () => DriverDownloadsSnapshot;
  showDialog?: (
    kind: IntelDriverKind,
    installed: string,
    release: IntelDriverRelease,
    initiallyDownloaded: boolean,
    onDownloaded: () => void,
  ) => void;
  navigateToLibrary?: (kind: IntelDriverKind, version: string | null) => void;
  notify?: (kind: ToastKind, title: string, message?: string, action?: ToastAction) => void;
}

export interface DriverDownloadIndicator {
  /** The indicator root while at least one download is visible; else null. */
  readonly element: HTMLElement | null;
  update(downloads: DriverDownloadsSnapshot): void;
  refresh(): void;
  onVisibilityChange(listener: (visible: boolean) => void): () => void;
  destroy(): void;
}

function indicatorPhase(state: DriverDownloadState | null | undefined): DriverDownloadIndicatorPhase | null {
  if (!state) return null;
  switch (state.status) {
    case 'preparing':
      return 'preparing';
    case 'downloading':
      return 'downloading';
    case 'ready':
      return 'ready';
    case 'error':
      return 'error';
    default:
      return null;
  }
}

/** Visible entries in arc-then-pro order (kind precedence is fixed). */
export function driverDownloadIndicatorEntries(downloads: DriverDownloadsSnapshot): DriverDownloadIndicatorEntry[] {
  const entries: DriverDownloadIndicatorEntry[] = [];
  if (!downloads) return entries;
  for (const kind of DRIVER_DOWNLOAD_INDICATOR_KINDS) {
    const state = downloads[kind];
    if (!state || !state.version) continue;
    const phase = indicatorPhase(state);
    if (phase !== null) entries.push({ kind, state, phase });
  }
  return entries;
}

function kindLabel(kind: IntelDriverKind): string {
  return kind === 'pro' ? 'Arc Pro' : 'Arc';
}

function roundedPercent(value: number): number {
  return Math.max(0, Math.min(100, Math.round(Number.isFinite(value) ? value : 0)));
}

function releaseForState(state: DriverDownloadState): IntelDriverRelease | null {
  const release = state.release;
  if (!release || !state.version || !release.version || release.version !== state.version) return null;
  return release;
}

function createPhaseIcon(phase: DriverDownloadIndicatorPhase): SVGElement {
  const svg = svgEl('svg', {
    class: 'driver-download-chip-glyph',
    width: 14,
    height: 14,
    viewBox: '0 0 24 24',
    fill: 'none',
    stroke: 'currentColor',
    'stroke-width': 2,
    'stroke-linecap': 'round',
    'stroke-linejoin': 'round',
    'aria-hidden': 'true',
  });
  if (phase === 'ready') {
    svg.append(svgEl('polyline', { points: '20 6 9 17 4 12' }));
  } else if (phase === 'error') {
    svg.append(
      svgEl('path', { d: 'M12 9v4' }),
      svgEl('path', { d: 'M12 17h.01' }),
      svgEl('path', { d: 'M10.29 3.86 1.82 18a2 2 0 0 0 1.71 3h16.94a2 2 0 0 0 1.71-3L13.71 3.86a2 2 0 0 0-3.42 0z' }),
    );
  } else {
    // Reuses the titlebar updater's download glyph.
    svg.append(
      svgEl('path', { d: 'M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4' }),
      svgEl('polyline', { points: '7 10 12 15 17 10' }),
      svgEl('line', { x1: 12, y1: 15, x2: 12, y2: 3 }),
    );
  }
  return svg;
}

interface ChipRefs {
  readonly kind: IntelDriverKind;
  readonly root: HTMLButtonElement;
  readonly label: HTMLElement;
  readonly track: HTMLElement | null;
  readonly fill: HTMLElement | null;
}

function defaultNavigateToLibrary(): void {
  if (typeof window !== 'undefined' && window.location) window.location.hash = '#/driver-library';
}

export function createDriverDownloadIndicator(options: DriverDownloadIndicatorOptions = {}): DriverDownloadIndicator {
  const getDownloads = options.getDownloads ?? getDriverDownloads;
  const showDialog = options.showDialog ?? showIntelDriverUpdateDialog;
  const navigateToLibrary = options.navigateToLibrary ?? defaultNavigateToLibrary;
  const notify = options.notify ?? toast;

  const chips = new Map<IntelDriverKind, ChipRefs>();
  const visibilityListeners = new Set<(visible: boolean) => void>();
  const toastKeys: Record<IntelDriverKind, string | null> = { arc: null, pro: null };
  let root: HTMLDivElement | null = null;
  let structureKey = '';
  let visible = false;
  let disposed = false;

  function ensureRoot(): HTMLDivElement {
    if (!root) {
      root = el('div', {
        class: 'driver-download-indicator',
        role: 'group',
        'aria-label': 'Intel driver downloads',
      });
    }
    return root;
  }

  function openKind(kind: IntelDriverKind): void {
    const state = getDownloads()?.[kind];
    if (!state || !state.version) {
      navigateToLibrary(kind, null);
      return;
    }
    const release = releaseForState(state);
    if (!release) {
      navigateToLibrary(kind, state.version);
      return;
    }
    const installed = typeof state.installed === 'string' && state.installed.trim() ? state.installed : '-';
    const ready = isDriverDownloadReady(state);
    showDialog(kind, installed, release, ready, () => { refresh(); });
  }

  function buildChip(entry: DriverDownloadIndicatorEntry): ChipRefs {
    const button = el('button', {
      type: 'button',
      class: `driver-download-chip is-${entry.phase}`,
      dataset: { kind: entry.kind, phase: entry.phase },
    });
    button.addEventListener('click', () => { openKind(entry.kind); });
    const icon = el('span', { class: 'driver-download-chip-icon', 'aria-hidden': 'true' }, [createPhaseIcon(entry.phase)]);
    const label = el('span', { class: 'driver-download-chip-label' });
    const body = el('span', { class: 'driver-download-chip-body' }, [label]);
    let track: HTMLElement | null = null;
    let fill: HTMLElement | null = null;
    if (entry.phase === 'preparing' || entry.phase === 'downloading') {
      track = el('span', {
        class: 'driver-download-chip-track',
        role: 'progressbar',
        'aria-valuemin': 0,
        'aria-valuemax': 100,
      });
      fill = el('span', { class: 'driver-download-chip-fill', 'aria-hidden': 'true' });
      track.append(fill);
      body.append(track);
    }
    button.append(icon, body);
    return { kind: entry.kind, root: button, label, track, fill };
  }

  function syncChip(refs: ChipRefs, entry: DriverDownloadIndicatorEntry): void {
    const state = entry.state;
    const version = state.version ?? 'unknown';
    const kindName = kindLabel(entry.kind);
    const percent = roundedPercent(state.percent);
    const hasRelease = releaseForState(state) !== null;
    const actionHint = hasRelease ? 'Open Intel driver dialog.' : 'Open Driver Library.';
    let text: string;
    let ariaLabel: string;
    let title: string;
    switch (entry.phase) {
      case 'preparing':
        text = `${kindName} ${version} · Preparing...`;
        ariaLabel = `Intel ${kindName} driver ${version}, preparing download. ${actionHint}`;
        title = `Intel ${kindName} driver ${version} — Preparing download`;
        break;
      case 'downloading':
        text = `${kindName} ${version} · ${percent}%`;
        ariaLabel = `Intel ${kindName} driver ${version}, downloading ${percent}%. ${actionHint}`;
        title = `Intel ${kindName} driver ${version} — Downloading ${percent}%`;
        break;
      case 'ready':
        text = 'Intel driver ready to install';
        ariaLabel = `Intel ${kindName} driver ${version}, ready to install. ${actionHint}`;
        title = `Intel ${kindName} driver ${version} — ready to install`;
        break;
      case 'error':
      default:
        text = 'Intel driver download failed';
        ariaLabel = `Intel ${kindName} driver ${version}, download failed. ${actionHint}`;
        title = `Intel ${kindName} driver ${version} — download failed${state.error ? `: ${state.error}` : ''}`;
        break;
    }
    refs.root.className = `driver-download-chip is-${entry.phase}`;
    refs.root.dataset.kind = entry.kind;
    refs.root.dataset.phase = entry.phase;
    refs.root.dataset.status = state.status;
    refs.root.dataset.version = version;
    refs.root.setAttribute('aria-label', ariaLabel);
    refs.root.setAttribute('title', title);
    if (refs.label.textContent !== text) refs.label.textContent = text;
    if (refs.track && refs.fill) {
      refs.track.setAttribute('aria-label', `Intel ${kindName} driver ${version} download progress`);
      if (entry.phase === 'downloading') {
        refs.track.setAttribute('aria-valuenow', String(percent));
        refs.track.setAttribute('aria-valuetext', `${percent}%`);
        refs.fill.style.width = `${percent}%`;
      } else {
        refs.track.removeAttribute('aria-valuenow');
        refs.track.setAttribute('aria-valuetext', 'Preparing download');
        refs.fill.style.width = '35%';
      }
    }
  }

  function notifyTransitions(downloads: DriverDownloadsSnapshot): void {
    for (const kind of DRIVER_DOWNLOAD_INDICATOR_KINDS) {
      const state = downloads?.[kind];
      const phase = indicatorPhase(state);
      if (state && state.version && (phase === 'ready' || phase === 'error')) {
        const key = `${kind}:${state.version}:${phase}`;
        if (toastKeys[kind] === key) continue;
        toastKeys[kind] = key;
        const label = kindLabel(kind);
        if (phase === 'ready') {
          notify(
            'success',
            'Intel driver ready to install',
            `${label} driver ${state.version} is downloaded and verified.`,
            { label: 'Install', run: () => { openKind(kind); } },
          );
        } else {
          const detail = state.error ? `: ${state.error}` : ' did not complete.';
          notify(
            'error',
            'Intel driver download failed',
            `${label} driver ${state.version}${detail}`,
            { label: 'Retry', run: () => { openKind(kind); } },
          );
        }
      } else {
        toastKeys[kind] = null;
      }
    }
  }

  function rebuild(entries: DriverDownloadIndicatorEntry[]): void {
    if (entries.length === 0) {
      chips.clear();
      root?.replaceChildren();
      return;
    }
    const container = ensureRoot();
    const nextChips = new Map<IntelDriverKind, ChipRefs>();
    const nodes: HTMLButtonElement[] = [];
    for (const entry of entries) {
      const refs = buildChip(entry);
      syncChip(refs, entry);
      nextChips.set(entry.kind, refs);
      nodes.push(refs.root);
    }
    chips.clear();
    for (const [kind, refs] of nextChips) chips.set(kind, refs);
    container.replaceChildren(...nodes);
  }

  function update(downloads: DriverDownloadsSnapshot): void {
    if (disposed) return;
    const entries = driverDownloadIndicatorEntries(downloads);
    const nextKey = entries.map((entry) => `${entry.kind}:${entry.phase}`).join('|');
    if (nextKey !== structureKey) {
      structureKey = nextKey;
      rebuild(entries);
    } else if (entries.length > 0) {
      for (const entry of entries) {
        const refs = chips.get(entry.kind);
        if (refs) syncChip(refs, entry);
      }
    }
    notifyTransitions(downloads);
    const nextVisible = entries.length > 0;
    if (nextVisible !== visible) {
      visible = nextVisible;
      for (const listener of [...visibilityListeners]) {
        try { listener(visible); } catch { /* header re-render failure must not break updates */ }
      }
    }
  }

  function refresh(): void {
    update(getDownloads());
  }

  return {
    get element(): HTMLElement | null {
      return visible ? ensureRoot() : null;
    },
    update,
    refresh,
    onVisibilityChange(listener: (visible: boolean) => void): () => void {
      visibilityListeners.add(listener);
      return () => { visibilityListeners.delete(listener); };
    },
    destroy(): void {
      if (disposed) return;
      disposed = true;
      visibilityListeners.clear();
      chips.clear();
      root?.replaceChildren();
      structureKey = '';
      visible = false;
    },
  };
}

/** Shell singleton wired to the real controller, dialog, toast stack and hash route. */
export const driverDownloadIndicator: DriverDownloadIndicator = createDriverDownloadIndicator();
