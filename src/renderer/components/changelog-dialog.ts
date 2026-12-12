// Arc Power - first-launch changelog dialog (Slice 2, P1).
//
// Opts-driven: boot/settings wiring (Slice 3) supplies the release payload
// and the openExternal bridge call. This module never reads preset state,
// never navigates with a bare anchor, and renders release notes only
// through textContent-built nodes (see pure/changelog.ts parseReleaseBody).
import { el } from '../dom.ts';
import {
  parseReleaseBody, parseStrictVersion, validateReleaseHtmlUrl,
  type ChangelogBlock, type ChangelogInlineSpan,
} from '../pure/changelog.ts';

export interface ChangelogDialogOptions {
  version: string;
  previousVersion?: string | null;
  name?: string | null;
  body: string;
  htmlUrl?: string | null;
  mode: 'release' | 'preview';
  /** Preview fixture notice line; rendered above the notes when present. */
  notice?: string | null;
  /**
   * Manual-open load failure (Settings non-mock path only): when present,
   * the body shows this instead of parsed notes - no GitHub button unless a
   * validated htmlUrl is also supplied. Boot never passes this.
   */
  errorText?: string | null;
  /** Fires exactly once on Got it / x / Esc in release mode only. */
  onExplicitDismiss?: () => void;
  /** Injected bridge call; defaults to window.arcPower.openExternal. */
  openExternal?: (url: string) => Promise<unknown>;
}

interface ActiveDialog {
  promise: Promise<void>;
  closeProgrammatic: () => void;
}

let active: ActiveDialog | null = null;

export function isChangelogDialogOpen(): boolean {
  return active !== null;
}

/** Programmatic close: resolves the promise without firing onExplicitDismiss. */
export function closeChangelogDialog(): void {
  active?.closeProgrammatic();
}

function defaultOpenExternal(url: string): Promise<unknown> {
  const bridge = (globalThis as { window?: { arcPower?: { openExternal?: (u: string) => Promise<unknown> } } }).window?.arcPower;
  if (typeof bridge?.openExternal !== 'function') {
    return Promise.reject(new Error('openExternal bridge unavailable'));
  }
  return bridge.openExternal(url);
}

function displayVersion(version: string): string {
  const parsed = parseStrictVersion(version);
  return parsed ? 'v' + version : version;
}

function isShowableBadge(version: string): boolean {
  const parsed = parseStrictVersion(version);
  return parsed !== null && !(parsed.major === 0 && parsed.minor === 0 && parsed.patch === 0);
}

export function openChangelogDialog(opts: ChangelogDialogOptions): Promise<void> {
  // Second open while open is a no-op returning the existing promise.
  if (active) return active.promise;

  const doc = document;
  const candidate = doc.activeElement as HTMLElement | null;
  const previouslyFocused = candidate && typeof candidate.focus === 'function'
    ? candidate
    : null;
  const openExternal = opts.openExternal ?? defaultOpenExternal;
  const validHtmlUrl = validateReleaseHtmlUrl(opts.htmlUrl ?? null);

  let resolvePromise: () => void = () => {};
  const promise = new Promise<void>((resolve) => { resolvePromise = resolve; });

  const titleId = 'changelog-dialog-title';
  const subtitleId = 'changelog-dialog-subtitle';

  const errorBox = el('p', {
    class: 'changelog-error', role: 'alert', hidden: true,
    text: 'Could not open the link. Check your connection and try again.',
  });

  const showError = (): void => { errorBox.hidden = false; };
  const openLink = (url: string): void => {
    errorBox.hidden = true;
    void Promise.resolve()
      .then(() => openExternal(url))
      .catch(() => { showError(); });
  };

  const renderSpans = (spans: ChangelogInlineSpan[]): Array<Node | string> => {
    const nodes: Array<Node | string> = [];
    for (const span of spans) {
      if (span.kind === 'bold') {
        nodes.push(el('strong', { class: 'changelog-bold', text: span.text }));
      } else if (span.kind === 'code') {
        nodes.push(el('code', { class: 'changelog-code', text: span.text }));
      } else if (span.kind === 'link') {
        const href = span.href;
        nodes.push(el('button', {
          class: 'changelog-link', type: 'button', text: span.text,
          onClick: () => { openLink(href); },
        }));
      } else {
        nodes.push(span.text);
      }
    }
    return nodes;
  };

  const renderBlock = (block: ChangelogBlock): Node => {
    if (block.kind === 'heading') {
      return block.level === 3
        ? el('h3', { class: 'changelog-heading', text: block.text })
        : el('h4', { class: 'changelog-heading-4', text: block.text });
    }
    if (block.kind === 'paragraph') {
      return el('p', { class: 'changelog-paragraph' }, renderSpans(block.spans));
    }
    const list = el('ul', { class: 'changelog-list' });
    let lastItem: HTMLLIElement | null = null;
    let nestedList: HTMLUListElement | null = null;
    for (const item of block.items) {
      if (item.depth === 1 && lastItem) {
        if (!nestedList) {
          nestedList = el('ul', { class: 'changelog-list changelog-list-nested' });
          lastItem.append(nestedList);
        }
        nestedList.append(el('li', {}, renderSpans(item.spans)));
      } else {
        nestedList = null;
        lastItem = el('li', {}, renderSpans(item.spans));
        list.append(lastItem);
      }
    }
    return list;
  };

  const bodyRegion = el('div', {
    class: 'changelog-body', role: 'status', tabindex: '0',
  });
  const noticeText = typeof opts.notice === 'string' ? opts.notice.trim() : '';
  if (noticeText) {
    bodyRegion.append(el('p', { class: 'changelog-notice', text: noticeText }));
  }
  const errorText = typeof opts.errorText === 'string' ? opts.errorText.trim() : '';
  const parsedBody = errorText ? { blocks: [], truncated: false } : parseReleaseBody(opts.body ?? '');
  if (errorText) {
    bodyRegion.append(el('p', {
      class: 'changelog-load-error', role: 'alert', text: errorText,
    }));
  } else if (parsedBody.blocks.length === 0) {
    bodyRegion.append(el('p', {
      class: 'changelog-empty', text: 'No notes were published for this release.',
    }));
  } else {
    for (const block of parsedBody.blocks) bodyRegion.append(renderBlock(block));
  }
  if (parsedBody.truncated) {
    bodyRegion.append(el('p', {
      class: 'changelog-truncated',
      text: 'Release notes were truncated because they were too long.',
    }));
  }

  let explicitDismissFired = false;
  let closed = false;
  const fireExplicitDismiss = (): void => {
    if (explicitDismissFired) return;
    explicitDismissFired = true;
    if (opts.mode === 'release') opts.onExplicitDismiss?.();
  };

  const root = el('div', { id: 'changelog-dialog-root', class: 'changelog-root' });
  const panel = el('div', {
    class: 'changelog-modal', role: 'dialog', 'aria-modal': 'true',
    'aria-labelledby': titleId, 'aria-describedby': subtitleId, tabindex: '-1',
  });

  const closeButton = el('button', {
    class: 'changelog-close', type: 'button', 'aria-label': 'Close changelog',
    text: '×',
  });
  const gotItButton = el('button', {
    class: 'btn btn-primary changelog-got-it', type: 'button', text: 'Got it',
  });

  const badges: Array<Node | string> = [];
  if (isShowableBadge(opts.version ?? '')) {
    badges.push(el('span', {
      class: 'changelog-badge', text: displayVersion(opts.version),
    }));
  }
  if (opts.mode === 'preview') {
    badges.push(el('span', { class: 'changelog-badge-preview', text: 'Preview' }));
  }
  const badgeRow = badges.length
    ? el('div', { class: 'changelog-badges' }, badges)
    : null;

  let subtitle: string;
  if (opts.mode === 'preview') {
    subtitle = 'Example preview — sample release notes below';
  } else if (typeof opts.errorText === 'string' && opts.errorText.trim() !== '') {
    subtitle = 'Release notes could not be loaded.';
  } else if (typeof opts.previousVersion === 'string' && opts.previousVersion.trim() !== '') {
    subtitle = 'Updated to Arc Power ' + displayVersion((opts.version ?? '').trim());
  } else if (typeof opts.name === 'string' && opts.name.trim() !== '') {
    subtitle = opts.name.trim();
  } else {
    subtitle = "Here's what changed in the latest release.";
  }

  const headerLeft = el('div', { class: 'changelog-header-main' });
  if (badgeRow) headerLeft.append(badgeRow);
  headerLeft.append(
    el('h2', { class: 'changelog-title', id: titleId, text: "What's new" }),
    el('p', { class: 'changelog-subtitle', id: subtitleId, text: subtitle }),
  );
  const header = el('div', { class: 'changelog-header' }, [headerLeft, closeButton]);

  const footer = el('div', { class: 'changelog-footer' });
  if (validHtmlUrl) {
    const href = validHtmlUrl;
    footer.append(el('button', {
      class: 'btn btn-ghost changelog-github', type: 'button',
      text: 'View full release on GitHub ↗',
      onClick: () => { openLink(href); },
    }));
  }
  footer.append(el('span', { class: 'changelog-footer-spacer' }));
  footer.append(gotItButton);

  panel.append(header, bodyRegion, errorBox, footer);
  // Inert backdrop: clicking the overlay never closes (recording-share model).
  const overlay = el('div', { class: 'changelog-overlay' }, [panel]);
  root.append(overlay);

  function teardown(explicit: boolean): void {
    if (closed) return;
    closed = true;
    if (explicit) fireExplicitDismiss();
    document.removeEventListener('keydown', onKeyDown, true);
    active = null;
    root.remove();
    resolvePromise();
    try {
      if (previouslyFocused && typeof previouslyFocused.focus === 'function') {
        previouslyFocused.focus();
      } else if (document.body && typeof document.body.focus === 'function') {
        document.body.focus();
      }
    } catch {
      // Focus restore is best-effort; the dialog is already gone.
    }
  }

  function onKeyDown(event: KeyboardEvent): void {
    if (event.key === 'Escape') {
      event.preventDefault();
      event.stopPropagation();
      teardown(true);
      return;
    }
    if (event.key !== 'Tab') return;
    let focusable: HTMLElement[] = [];
    try {
      focusable = Array.from(panel.querySelectorAll<HTMLElement>(
        'button:not([disabled]), [href], input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])',
      ));
    } catch {
      focusable = [];
    }
    if (focusable.length === 0) { event.preventDefault(); panel.focus(); return; }
    const first = focusable[0];
    const last = focusable[focusable.length - 1];
    const current = document.activeElement;
    if (event.shiftKey && (current === first || !panel.contains(current))) {
      event.preventDefault();
      last.focus();
    } else if (!event.shiftKey && (current === last || !panel.contains(current))) {
      event.preventDefault();
      first.focus();
    }
  }

  closeButton.addEventListener('click', () => { teardown(true); });
  gotItButton.addEventListener('click', () => { teardown(true); });

  active = { promise, closeProgrammatic: () => { teardown(false); } };
  document.body.append(root);
  document.addEventListener('keydown', onKeyDown, true);
  gotItButton.focus();
  return promise;
}