// Arc Power - startup navbar intro runner (classic sidebar only).
//
// Decorative and detached: app.ts starts it without awaiting and the boot
// sequence never depends on it. It never starts a tuning run. The marker is
// written only after the animation completes, or immediately when reduced
// motion suppresses it; deferrals and cancellations never write.
import {
  NAV_INTRO_TIMING,
  decideNavIntro,
  navIntroHintText,
  navIntroOpenAtMs,
  type NavIntroDecision,
} from '../pure/nav-intro.ts';

export const NAV_INTRO_CLASS_RETRACTING = 'nav-intro-retracting';
export const NAV_INTRO_CLASS_OPENING = 'nav-intro-opening';
export const NAV_INTRO_CLASS_HINT = 'nav-intro-hint-visible';
export const NAV_INTRO_HINT_CLASS = 'nav-intro-hint';

export interface NavIntroOptions {
  document: Document;
  window: Window;
  sidebar: HTMLElement;
  currentVersion: unknown;
  seenVersion?: unknown;
  compactSidebar?: boolean;
  /** The changelog dialog is already open (counts as a modal surface). */
  changelogOpen?: boolean;
  saveSeen: (version: string) => Promise<unknown>;
  onWarning?: (message: string) => void;
}

export interface NavIntroRun {
  promise: Promise<void>;
  decision: NavIntroDecision;
  cancel: () => void;
}

function hasModalOpen(doc: Document): boolean {
  try {
    return doc.querySelector('#modal-root [aria-modal="true"], #auto-oc-modal-root [aria-modal="true"]') !== null;
  } catch {
    return false;
  }
}

export function runNavIntro(options: NavIntroOptions): NavIntroRun {
  const doc = options.document;
  const win = options.window;
  const sidebar = options.sidebar;
  const theme = doc.documentElement?.dataset?.theme ?? 'classic';
  const rect = sidebar.getBoundingClientRect();
  const reducedMotion = typeof win.matchMedia === 'function'
    && win.matchMedia('(prefers-reduced-motion: reduce)').matches === true;
  const decision = decideNavIntro({
    currentVersion: options.currentVersion,
    seenVersion: options.seenVersion,
    reducedMotion,
    modalOpen: hasModalOpen(doc) || options.changelogOpen === true,
    hidden: doc.hidden === true || doc.visibilityState === 'hidden',
    navMeasured: rect.width > 0 && rect.height > 0,
    compactSidebar: options.compactSidebar === true,
  });

  let settled = false;
  let resolvePromise: () => void = () => {};
  const promise = new Promise<void>((resolve) => { resolvePromise = resolve; });
  const timers = new Set<number>();
  let hint: HTMLElement | null = null;

  function onKeyDown(event: KeyboardEvent): void {
    if (event.key === 'Escape') finish(false);
  }
  function onPointerDown(): void {
    finish(false);
  }

  const later = (callback: () => void, delay: number): void => {
    const id = win.setTimeout(() => {
      timers.delete(id);
      callback();
    }, delay);
    timers.add(id);
  };

  const cleanup = (): void => {
    for (const id of timers) win.clearTimeout(id);
    timers.clear();
    sidebar.classList.remove(NAV_INTRO_CLASS_RETRACTING, NAV_INTRO_CLASS_OPENING, NAV_INTRO_CLASS_HINT);
    hint?.remove();
    hint = null;
    doc.removeEventListener('keydown', onKeyDown, true);
    sidebar.removeEventListener('pointerdown', onPointerDown, true);
  };

  const markSeen = (): void => {
    const version = options.currentVersion;
    if (typeof version !== 'string') return;
    try {
      void Promise.resolve(options.saveSeen(version)).catch((error) => {
        options.onWarning?.('[nav-intro] could not save navIntroSeenVersion ' + String(error));
      });
    } catch (error) {
      options.onWarning?.('[nav-intro] could not save navIntroSeenVersion ' + String(error));
    }
  };

  const finish = (write: boolean): void => {
    if (settled) return;
    settled = true;
    cleanup();
    if (write) markSeen();
    resolvePromise();
  };

  const run: NavIntroRun = { promise, decision, cancel: () => finish(false) };

  // The intro is classic-navbar chrome only; the dock gets none.
  if (theme !== 'classic') {
    finish(false);
    return run;
  }
  if (decision.action === 'skip') {
    finish(decision.markSeen);
    return run;
  }

  doc.addEventListener('keydown', onKeyDown, true);
  sidebar.addEventListener('pointerdown', onPointerDown, true);

  const items = sidebar.querySelectorAll<HTMLElement>('.sidebar-nav .sidebar-link, .sidebar-footer-links > *');
  items.forEach((item, index) => {
    item.style.setProperty('--nav-intro-i', String(Math.min(index, NAV_INTRO_TIMING.itemStaggerCap - 1)));
  });

  sidebar.classList.add(NAV_INTRO_CLASS_RETRACTING);
  // Force the starting style so the retract transition always runs.
  void sidebar.offsetWidth;

  later(() => {
    sidebar.classList.remove(NAV_INTRO_CLASS_RETRACTING);
    sidebar.classList.add(NAV_INTRO_CLASS_OPENING);
  }, navIntroOpenAtMs());

  later(() => {
    const text = navIntroHintText(decision.hint);
    if (!text) return;
    hint = doc.createElement('div');
    hint.className = NAV_INTRO_HINT_CLASS;
    hint.setAttribute('aria-hidden', 'true');
    hint.textContent = text;
    sidebar.append(hint);
    sidebar.classList.add(NAV_INTRO_CLASS_HINT);
  }, NAV_INTRO_TIMING.hintAtMs);

  later(() => finish(true), NAV_INTRO_TIMING.cleanupMs);

  return run;
}
