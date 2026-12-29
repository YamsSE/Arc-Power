// Arc Power - the shared page hero used by every page (audit R9/Astra#13):
// a header with a copy column (kicker, title, subtitle) and an optional
// side column. Per-page class strings, the subtitle tooltip and any
// leading/trailing actions stay explicit at the call site so the rendered
// DOM (classes, text, attribute order) is identical to the former inline
// constructions - several of those additive classes are pinned by
// ui-verify and by the stylesheets.
//
// gpuFocusSide is the Active GPU block shared by Dashboard, Graphics and
// Tuning. The pages intentionally differ and both differences are preserved
// here rather than unified:
// - Graphics/Tuning always show the label ('arc-hero-label
//   arc-gpu-focus-label') plus the selector, or the fallback adapter name
//   ('arc-hero-value') when there is no selector (single-adapter session).
// - Dashboard shows a bare 'arc-gpu-focus-label' (no arc-hero-label) and,
//   with no selector, an empty side column (hidden by the
//   .arc-gpu-focus:empty rule) - it has no fallback value. Adding either
//   the extra label class or a fallback value there would change the
//   Dashboard hero, so callers opt in via labelClass / fallbackLabel.

import { el, type Attrs } from '../dom.ts';

export type PageHeroChildren = Node | Array<Node | null | undefined> | null | undefined;

export interface PageHeroOptions {
  kicker: string;
  title: string;
  subtitle: string;
  subtitleId?: string;
  /** Subtitle tooltip; defaults to the subtitle text. Pass null for no title attribute. */
  subtitleTitle?: string | null;
  heroClass: string;
  copyClass?: string;
  heroTag?: 'header' | 'section' | 'div';
  kickerClass?: string;
  titleClass?: string;
  subtitleClass?: string;
  side?: PageHeroChildren;
  sideClass?: string;
  sideAttrs?: Attrs;
  leading?: PageHeroChildren;
  trailing?: PageHeroChildren;
}

function toChildren(nodes: PageHeroChildren): Array<Node | null | undefined> {
  if (nodes === null || nodes === undefined) return [];
  return Array.isArray(nodes) ? nodes : [nodes];
}

export function pageHero(opts: PageHeroOptions): HTMLElement {
  const subtitleTitle = opts.subtitleTitle === undefined ? opts.subtitle : opts.subtitleTitle;
  const subtitleAttrs: Attrs = {
    ...(opts.subtitleId ? { id: opts.subtitleId } : {}),
    class: opts.subtitleClass ?? 'page-subtitle',
    ...(subtitleTitle !== null ? { title: subtitleTitle } : {}),
    text: opts.subtitle,
  };
  const copy = el('div', { class: opts.copyClass ?? 'arc-page-hero-copy' }, [
    el('span', { class: opts.kickerClass ?? 'arc-section-kicker', text: opts.kicker }),
    el('h1', { class: opts.titleClass ?? 'page-title', text: opts.title }),
    el('p', subtitleAttrs),
  ]);
  const sideChildren = toChildren(opts.side);
  let sideNode: Node | null = null;
  if (opts.sideClass !== undefined) {
    sideNode = el('div', { class: opts.sideClass, ...opts.sideAttrs }, sideChildren);
  } else if (sideChildren.length === 1 && sideChildren[0] !== null && sideChildren[0] !== undefined) {
    sideNode = sideChildren[0];
  } else if (sideChildren.length > 1) {
    sideNode = el('div', {}, sideChildren);
  }
  return el(opts.heroTag ?? 'header', { class: opts.heroClass }, [
    ...toChildren(opts.leading),
    copy,
    sideNode,
    ...toChildren(opts.trailing),
  ]) as HTMLElement;
}

export interface GpuFocusSideOptions {
  sideClass: string;
  deviceSelect: HTMLElement | null;
  /** Label class string; defaults to Graphics/Tuning styling. Dashboard passes 'arc-gpu-focus-label'. */
  labelClass?: string;
  /** Fallback adapter name shown when there is no selector. Omit for Dashboard (empty side, no label). */
  fallbackLabel?: string;
}

export function gpuFocusSide(opts: GpuFocusSideOptions): HTMLDivElement {
  const fallback = opts.deviceSelect ? null : opts.fallbackLabel;
  const children: Array<Node | null | undefined> = opts.deviceSelect || fallback !== undefined
    ? [
        el('span', { class: opts.labelClass ?? 'arc-hero-label arc-gpu-focus-label', text: 'ACTIVE GPU' }),
        opts.deviceSelect ?? el('span', { class: 'arc-hero-value', text: fallback ?? '' }),
      ]
    : [];
  return el('div', { class: opts.sideClass }, children);
}
