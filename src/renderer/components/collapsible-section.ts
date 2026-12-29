// Arc Power - shared collapsible-section system for the Tuning and
// Recording pages. ONE builder, paint, setter and body helper serve both
// pages; every element carries the shared `collapsible-section-*` classes
// alongside its page class (`.tuning-section-toggle` /
// `.recording-section-toggle`, `.tuning-control-heading` /
// `.recording-section-heading`, ...), so existing page selectors, external
// verify scripts and tests keep matching unchanged. The common
// heading/toggle/chevron paint lives in styles.css under the shared
// selectors once; only genuinely page-specific declarations stay in
// page-scoped rules.
//
// Two collapse MODES share this module:
// - 'animated' (Tuning and the 10 collapsible-card rollout cards):
//   symmetric 200ms height + opacity transition, display:none
//   (is-hidden on the body) only at rest, inert + aria-hidden while
//   collapsed, focus rescued out of a collapsing body onto the toggle,
//   prefers-reduced-motion settles now. `hiddenAtRest` extends the same
//   contract to bodies that also carry the hidden attribute: hidden is
//   set only at rest, never while the height transition runs.
//   Persistence is the caller's job (the Tuning click handlers write the
//   pure/tuning-sections.ts keys themselves; the rollout cards pass a
//   `persist` callback, invoked first so persistence precedes every DOM
//   change, exactly as in the instant mode).
// - 'instant' (Recording): display:none via .is-hidden + the hidden
//   attribute, no height animation. The caller passes a `persist`
//   callback, invoked first (the pure/recording-sections.ts write), so
//   the observable order - persist, hide, paint, focus rescue - matches
//   the old page-local setter byte for byte.
//
// Badge/summary siblings and other heading actions stay OUTSIDE the
// toggle at the call sites (Auto Tuning entry, Recording panel badges,
// audio summary): the button carries only the heading copy plus the
// chevron, so its accessible name stays "Collapse/Expand <name>".
import { el } from '../dom.ts';

export interface CollapsibleSectionToggleOptions {
  /** Accessible-name suffix: "Collapse <name>" / "Expand <name>". */
  name: string;
  /** aria-controls value (the collapse body's id). */
  controlsId: string;
  collapsed: boolean;
  onToggle: () => void;
  /** Id of a sibling element describing this toggle; never its name. */
  describedBy?: string | null;
  /** Page classes kept alongside the shared collapsible-section-* ones. */
  toggleClass: string;
  headingCopyClass: string;
  chevronClass: string;
  /** Optional kicker line above the title (Recording eyebrow). */
  eyebrow?: { text: string; className: string };
  /**
   * Title line. `wrapText` wraps the text in its own inner span (the
   * Tuning title carries the fan-mode suffix + pending dot as `extra`
   * siblings of that span); Recording titles are plain text.
   */
  title: {
    text: string;
    className: string;
    extra?: Array<HTMLElement | null>;
    wrapText?: boolean;
  };
  /** Optional trailing muted line (Tuning description / Recording note). */
  trailing?: { text: string; className: string };
}

function sectionToggleLabel(name: string, collapsed: boolean): string {
  return `${collapsed ? 'Expand' : 'Collapse'} ${name}`;
}

/** One real button carries the whole heading copy plus the chevron. */
export function collapsibleSectionToggleButton(options: CollapsibleSectionToggleOptions): HTMLButtonElement {
  const { name, controlsId, collapsed, describedBy = null, onToggle } = options;
  const label = sectionToggleLabel(name, collapsed);
  const titleChildren: Array<HTMLElement | null> = options.title.wrapText
    ? [el('span', { text: options.title.text }), ...(options.title.extra ?? [])]
    : [...(options.title.extra ?? [])];
  return el('button', {
    class: `${options.toggleClass} collapsible-section-toggle`,
    type: 'button',
    'aria-expanded': String(!collapsed),
    'aria-controls': controlsId,
    'aria-label': label,
    ...(describedBy ? { 'aria-describedby': describedBy } : {}),
    title: label,
    onClick: onToggle,
  }, [
    el('span', { class: `${options.headingCopyClass} collapsible-section-heading-copy` }, [
      options.eyebrow ? el('span', { class: options.eyebrow.className, text: options.eyebrow.text }) : null,
      options.title.wrapText
        ? el('span', { class: options.title.className }, titleChildren)
        : el('span', { class: options.title.className, text: options.title.text }, titleChildren),
      options.trailing ? el('span', { class: `${options.trailing.className} collapsible-section-trailing`, text: options.trailing.text }) : null,
    ]),
    el('span', { class: `${options.chevronClass} collapsible-section-chevron`, text: collapsed ? '\u25B8' : '\u25BE', 'aria-hidden': 'true' }),
  ]);
}

export function paintCollapsibleSectionToggle(toggle: HTMLButtonElement | null, name: string, collapsed: boolean): void {
  if (!toggle) return;
  toggle.setAttribute('aria-expanded', String(!collapsed));
  const label = sectionToggleLabel(name, collapsed);
  toggle.setAttribute('aria-label', label);
  toggle.title = label;
  const chevron = toggle.querySelector<HTMLElement>('.collapsible-section-chevron');
  if (chevron) chevron.textContent = collapsed ? '\u25B8' : '\u25BE';
}

export type CollapsibleSectionMode = 'animated' | 'instant';

export interface SetCollapsibleSectionOptions {
  mode: CollapsibleSectionMode;
  /** Animated mode only: animate the height change (false settles now). */
  animate?: boolean;
  /** Invoked before any DOM change (persistence). */
  persist?: () => void;
  /**
   * Animated mode only: the body also carries the hidden attribute at
   * rest (the collapsible-card rollout). Hidden is lifted for the height
   * transition and restored when it settles.
   */
  hiddenAtRest?: boolean;
}

// Animated-mode settle/wiring (the former tuning.ts settleTuningCollapse /
// wireTuningCollapse): at rest the body is inert + aria-hidden and
// display:none via .is-hidden; during the 200ms height transition those
// rest states lift. Bodies built with hiddenAtRest also restore the
// hidden attribute at rest, so a collapsed card keeps the same
// hidden + .is-hidden contract as the instant mode.
function settleAnimatedSection(body: HTMLElement, collapsed: boolean, hiddenAtRest: boolean): void {
  body.classList.toggle('is-hidden', collapsed);
  body.setAttribute('aria-hidden', String(collapsed));
  body.toggleAttribute('inert', collapsed);
  if (hiddenAtRest) body.hidden = collapsed;
  body.style.height = '';
}

const animatedWiredBodies = new WeakMap<HTMLElement, boolean>();

function wireAnimatedSection(body: HTMLElement, hiddenAtRest: boolean): void {
  if (animatedWiredBodies.has(body)) return;
  animatedWiredBodies.set(body, hiddenAtRest);
  body.addEventListener('transitionend', (event) => {
    if (event.target === body && event.propertyName === 'height') {
      settleAnimatedSection(body, body.classList.contains('is-collapsed'), animatedWiredBodies.get(body) === true);
    }
  });
  body.addEventListener('transitioncancel', (event) => {
    if (event.target === body && event.propertyName === 'height' && matchMedia('(prefers-reduced-motion: reduce)').matches) {
      settleAnimatedSection(body, body.classList.contains('is-collapsed'), animatedWiredBodies.get(body) === true);
    }
  });
}

function setAnimatedSectionCollapsed(
  body: HTMLElement,
  toggle: HTMLButtonElement | null,
  name: string,
  collapsed: boolean,
  animate: boolean,
  persist: (() => void) | undefined,
  hiddenAtRest: boolean,
): void {
  wireAnimatedSection(body, hiddenAtRest);
  persist?.();
  if (!animate) {
    body.classList.toggle('is-collapsed', collapsed);
    settleAnimatedSection(body, collapsed, hiddenAtRest);
    paintCollapsibleSectionToggle(toggle, name, collapsed);
    return;
  }
  if (collapsed && body.contains(document.activeElement)) toggle?.focus();
  const height = body.getBoundingClientRect().height;
  body.style.height = `${height}px`;
  body.classList.remove('is-hidden');
  body.toggleAttribute('inert', false);
  if (hiddenAtRest) body.hidden = false;
  void body.offsetHeight;
  body.classList.toggle('is-collapsed', collapsed);
  paintCollapsibleSectionToggle(toggle, name, collapsed);
  if (!collapsed) body.setAttribute('aria-hidden', 'false');
  const target = collapsed ? 0 : body.scrollHeight;
  body.style.height = `${target}px`;
  if (matchMedia('(prefers-reduced-motion: reduce)').matches || Math.abs(height - target) < 1) {
    settleAnimatedSection(body, collapsed, hiddenAtRest);
  }
}

function setInstantSectionCollapsed(
  body: HTMLElement,
  toggle: HTMLButtonElement | null,
  name: string,
  collapsed: boolean,
  persist?: () => void,
): void {
  persist?.();
  body.classList.toggle('is-hidden', collapsed);
  body.hidden = collapsed;
  paintCollapsibleSectionToggle(toggle, name, collapsed);
  if (collapsed && body.contains(document.activeElement)) toggle?.focus();
}

export function setCollapsibleSectionCollapsed(
  body: HTMLElement | null,
  toggle: HTMLButtonElement | null,
  name: string,
  collapsed: boolean,
  options: SetCollapsibleSectionOptions,
): void {
  if (!body) {
    paintCollapsibleSectionToggle(toggle, name, collapsed);
    return;
  }
  if (options.mode === 'animated') {
    setAnimatedSectionCollapsed(body, toggle, name, collapsed, options.animate ?? false, options.persist, options.hiddenAtRest ?? false);
  } else {
    setInstantSectionCollapsed(body, toggle, name, collapsed, options.persist);
  }
}

export interface CollapsibleSectionBodyOptions {
  id: string;
  className: string;
  /** The hidden attribute for a collapsed body (kept at rest by both modes). */
  hidden?: boolean;
  children: Array<HTMLElement | null>;
}

export function collapsibleSectionBody(options: CollapsibleSectionBodyOptions): HTMLElement {
  return el('div', {
    class: options.className,
    id: options.id,
    ...(options.hidden !== undefined ? { hidden: options.hidden } : {}),
  }, options.children);
}