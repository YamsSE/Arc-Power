// Arc Power - startup navbar intro: DOM-free decision + timeline.
//
// The intro is decorative and one-shot: it plays once per app version on the
// classic sidebar only. This module owns the version/marker decision and the
// timeline constants; components/nav-intro.ts owns the DOM runner and
// app.ts owns boot wiring (never blocking boot, never starting a tuning run).
import { compareStrictVersions, parseStrictVersion } from './changelog.ts';

export type NavIntroVariant = 'welcome' | 'update';
export type NavIntroHint = 'narrow' | 'widen';

export interface NavIntroInput {
  /** Running app version (the boot appVersion string). */
  currentVersion: unknown;
  /** Durable `navIntroSeenVersion` marker from settings.json. */
  seenVersion?: unknown;
  reducedMotion: boolean;
  /** Any aria-modal surface (or the changelog dialog) is already open. */
  modalOpen: boolean;
  /** document.hidden / visibilityState === 'hidden'. */
  hidden: boolean;
  /** The sidebar has a non-zero measured box. */
  navMeasured: boolean;
  /** Sidebar is already at the compact (<=136 px) width. */
  compactSidebar?: boolean;
}

export interface NavIntroDecision {
  action: 'skip' | 'play';
  variant: NavIntroVariant;
  hint: NavIntroHint | null;
  /** True only when the caller must persist the marker for this version. */
  markSeen: boolean;
}

/** Timeline in milliseconds, matching the approved motion spec. */
export const NAV_INTRO_TIMING = {
  retractMs: 320,
  holdMs: 120,
  openMs: 520,
  itemFadeMs: 260,
  itemStaggerMs: 22,
  itemStaggerCap: 6,
  hintAtMs: 620,
  handlePulseMs: 420,
  cleanupMs: 1400,
} as const;

/** The sidebar starts opening after the retract + hold. */
export function navIntroOpenAtMs(): number {
  return NAV_INTRO_TIMING.retractMs + NAV_INTRO_TIMING.holdMs;
}

/** Quiet beat after a boot waiver decision before the intro may play. */
export const NAV_INTRO_WAIVER_DELAY_MS = 1000;

/**
 * Extra intro delay: only a waiver the user actually saw (accepted or
 * declined) earns the post-decision beat; every other boot path keeps the
 * intro on its normal timeline.
 */
export function navIntroWaiverDelayMs(waiverShown: boolean): number {
  return waiverShown ? NAV_INTRO_WAIVER_DELAY_MS : 0;
}

/**
 * Per-item fade delay: 80 ms base plus 22 ms per item, with the stagger
 * capped after six items so a long hidden-tabs list never delays the tail.
 */
export function navIntroItemDelayMs(index: number): number {
  const capped = Math.min(Math.max(0, Math.trunc(index)), NAV_INTRO_TIMING.itemStaggerCap - 1);
  return 80 + capped * NAV_INTRO_TIMING.itemStaggerMs;
}

/** Hint copy near the resize handle; null when the variant has no hint. */
export function navIntroHintText(hint: NavIntroHint | null): string | null {
  if (hint === 'narrow') return 'Drag to narrow';
  if (hint === 'widen') return 'Drag to widen';
  return null;
}

function isUsableVersion(value: unknown): boolean {
  const parsed = parseStrictVersion(value);
  return parsed !== null && !(parsed.major === 0 && parsed.minor === 0 && parsed.patch === 0);
}

/**
 * Marker semantics:
 * - current version unusable -> skip, never mark;
 * - marker equal/higher than current -> skip (once ever, downgrades included);
 * - marker absent/invalid -> 'welcome' variant with a hint;
 * - marker lower than current -> 'update' variant without a hint;
 * - modal/hidden/unmeasured defer without marking (a later launch retries),
 *   even under reduced motion;
 * - reduced motion otherwise suppresses the animation but marks the version seen.
 */
export function decideNavIntro(input: NavIntroInput): NavIntroDecision {
  const currentValid = isUsableVersion(input.currentVersion);
  const seenValid = isUsableVersion(input.seenVersion);
  if (!currentValid) return { action: 'skip', variant: 'welcome', hint: null, markSeen: false };
  if (seenValid && (compareStrictVersions(input.seenVersion, input.currentVersion) ?? 0) >= 0) {
    return { action: 'skip', variant: 'update', hint: null, markSeen: false };
  }
  const variant: NavIntroVariant = seenValid ? 'update' : 'welcome';
  if (input.modalOpen || input.hidden || !input.navMeasured) {
    return { action: 'skip', variant, hint: null, markSeen: false };
  }
  if (input.reducedMotion) return { action: 'skip', variant, hint: null, markSeen: true };
  const hint: NavIntroHint | null = variant === 'welcome'
    ? (input.compactSidebar ? 'widen' : 'narrow')
    : null;
  return { action: 'play', variant, hint, markSeen: false };
}
