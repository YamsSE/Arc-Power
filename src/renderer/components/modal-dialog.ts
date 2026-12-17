// Arc Power - shared modal scaffold + focus trap for renderer dialogs.
//
// One #modal-root acquisition, one Promise-confirm shell, and one Tab
// trap replace the near-identical copies that lived in confirm-dialog,
// waiver-dialog, the recording/intel delete dialogs, the intel install
// confirm, profiles and settings.
//
// Explicit per-dialog divergences (deliberately NOT normalised here):
//   - Escape: showConfirmModal handles Escape itself as Cancel (the safe
//     direction for every confirm) and calls preventDefault() - it consumes
//     the browser default, it does NOT stop propagation. Other dialogs
//     keep their own handling: changelog tears down, auto-oc routes
//     Escape through its guarded requestClose, the profile editor checks
//     profileEditorShouldCloseOnEscape, the hotkey dialog treats Escape
//     as cancel.
//   - Confirm styling: confirmClass is per-dialog (btn-danger for the
//     destructive/waiver confirms, btn-primary for the intel install);
//     cancelClass/cancelLabel likewise (intel install cancel is a plain
//     btn, the rest are btn btn-ghost).
//   - Waiver result semantics stay at the call site: waiver-dialog maps
//     the settled boolean back to 'accepted' | 'cancelled'.
//
// Standardised here (intentional behaviour changes):
//   - Initial focus rests on Cancel for every confirm (focusTarget
//     'cancel', the default). Previously only the recording/intel
//     deletes and the intel install confirm focused Cancel; the
//     advanced-mode, waiver, profile-delete and settings confirms left
//     focus on the page behind the overlay.
//   - Tab is trapped inside confirm dialogs (previously focus could Tab
//     to the page behind the overlay). changelog/auto-oc/profiles use
//     trapTabKey directly with their existing focusable rules.
//   - Opening a confirm while one is open settles the previous promise
//     false. Previously the replaced dialog's DOM vanished and its
//     promise hung forever. Removal cleanup (on by default) extends the
//     same settlement to external replacement of the root children by
//     any other dialog (e.g. the intel update dialog) - settling false
//     and removing the keydown listener, so the stale trap never lives on.
//   - Escape cancels a confirm (preventDefault, single settlement) and
//     focus returns to the element that opened it - or to document.body
//     when that element is gone or unfocusable. Backdrop clicks stay
//     inert: ShowConfirmModalOptions carries no destructive flag, so a
//     backdrop cancel could not be limited to the non-destructive
//     confirms.

import { el } from '../dom.ts';

const ROOT_ID = 'modal-root';

/** The one shared modal root element (created on first use). */
export function modalRootEl(): HTMLElement {
  return document.getElementById(ROOT_ID) ?? (() => {
    const root = el('div', { id: ROOT_ID });
    document.body.append(root);
    return root;
  })();
}

export interface ShowConfirmModalOptions {
  /** Small caps line above the title (span.recording-eyebrow). */
  eyebrow?: string;
  title: string;
  /** h2 id; also wired as the panel's aria-labelledby when present. */
  titleId?: string;
  /** Muted line under the title (div.modal-device, e.g. the device/file name). */
  subtitle?: string;
  subtitleClass?: string;
  subtitleTitle?: string;
  /** Body copy (p.modal-text) or a caller-built node. */
  body?: string | Node;
  bodyId?: string;
  bodyClass?: string;
  /** Extra class(es) appended to modal on the panel. */
  modalClass?: string;
  /** Extra class(es) appended to modal-actions. */
  actionsClass?: string;
  cancelLabel?: string;
  cancelClass?: string;
  confirmLabel: string;
  confirmClass: string;
  /** Panel aria-describedby target (usually the body copy's id). */
  describedById?: string;
  /** Where initial focus rests. Default 'cancel' (see header note). */
  focusTarget?: 'cancel' | 'confirm';
  /**
   * Settle false when this overlay is removed from the root by anyone
   * else (MutationObserver on root childList, exact overlay node).
   * Default true for every shared confirmation; set false only to opt
   * out explicitly.
   */
  settleOnRemoval?: boolean;
}

let activeConfirm: { settleFalse: () => void } | null = null;

/** True when the node can still take focus: attached, not disabled. */
function isRestorable(node: HTMLElement): boolean {
  if (typeof node.focus !== 'function') return false;
  if ((node as { disabled?: boolean }).disabled === true) return false;
  const connected = (node as { isConnected?: boolean }).isConnected;
  if (typeof connected === 'boolean') return connected;
  // Minimal fake-DOM hosts have no isConnected; fall back to a tree walk.
  return typeof document.body?.contains === 'function' ? document.body.contains(node) : true;
}

/**
 * Put focus back on the element that opened the confirm. Falls back to
 * document.body when the opener was removed or can no longer take focus,
 * so focus never stays on a detached control.
 */
function restoreOpenerFocus(opener: HTMLElement | null): void {
  if (opener && isRestorable(opener)) {
    opener.focus();
    return;
  }
  document.body?.focus?.();
}

/**
 * Show a Cancel/Confirm modal in the shared root; resolves true only from
 * an explicit Confirm click, false from Cancel, replacement, or external
 * removal of the overlay (on by default; settleOnRemoval: false opts out).
 * Single settlement: later clicks/removals are no-ops.
 */
export function showConfirmModal(options: ShowConfirmModalOptions): Promise<boolean> {
  // Captured before replacement settles the previous confirm, so it is the
  // element the user was on when this confirm opened.
  const previouslyFocused = document.activeElement as HTMLElement | null;
  // Replacement: a still-open confirm settles as cancelled, never hangs.
  activeConfirm?.settleFalse();
  const root = modalRootEl();
  return new Promise<boolean>((resolve) => {
    let settled = false;
    let overlay: HTMLElement | null = null;
    let panel: HTMLElement | null = null;
    let observer: MutationObserver | null = null;
    let entry: { settleFalse: () => void } | null = null;
    const finish = (confirmed: boolean): void => {
      if (settled) return;
      settled = true;
      if (entry && activeConfirm === entry) activeConfirm = null;
      document.removeEventListener?.('keydown', onKeyDown, true);
      observer?.disconnect();
      observer = null;
      // replaceChildren (not clear()): modal-root content has no scroll
      // positions to preserve, and this keeps minimal fake-DOM hosts
      // (no querySelectorAll) working.
      if (overlay && root.contains(overlay)) root.replaceChildren();
      // After the overlay is gone, so focus never lands on a removed node.
      restoreOpenerFocus(previouslyFocused);
      resolve(confirmed);
    };
    entry = { settleFalse: () => finish(false) };
    activeConfirm = entry;
    const cancel = el('button', {
      class: options.cancelClass ?? 'btn btn-ghost',
      type: 'button',
      text: options.cancelLabel ?? 'Cancel',
      onClick: () => finish(false),
    });
    const confirm = el('button', {
      class: options.confirmClass,
      type: 'button',
      text: options.confirmLabel,
      onClick: () => finish(true),
    });
    const panelChildren: Array<Node | string> = [];
    if (options.eyebrow) {
      panelChildren.push(el('span', { class: 'recording-eyebrow', text: options.eyebrow }));
    }
    panelChildren.push(el('h2', {
      class: 'modal-title',
      ...(options.titleId ? { id: options.titleId } : {}),
      text: options.title,
    }));
    if (options.subtitle !== undefined) {
      panelChildren.push(el('div', {
        class: options.subtitleClass ? 'modal-device ' + options.subtitleClass : 'modal-device',
        ...(options.subtitleTitle ? { title: options.subtitleTitle } : {}),
        text: options.subtitle,
      }));
    }
    if (typeof options.body === 'string') {
      panelChildren.push(el('p', {
        class: options.bodyClass ? 'modal-text ' + options.bodyClass : 'modal-text',
        ...(options.bodyId ? { id: options.bodyId } : {}),
        text: options.body,
      }));
    } else if (options.body) {
      panelChildren.push(options.body);
    }
    panelChildren.push(el('div', {
      class: options.actionsClass ? 'modal-actions ' + options.actionsClass : 'modal-actions',
    }, [cancel, confirm]));
    panel = el('div', {
      class: options.modalClass ? 'modal ' + options.modalClass : 'modal',
      role: 'dialog',
      'aria-modal': 'true',
      ...(options.titleId ? { 'aria-labelledby': options.titleId } : {}),
      ...(options.describedById ? { 'aria-describedby': options.describedById } : {}),
    }, panelChildren);
    overlay = el('div', { class: 'modal-overlay' }, [panel]);
    function onKeyDown(event: KeyboardEvent): void {
      // Escape is Cancel, matching the Cancel button, for every confirm.
      // finish() is single-shot and this listener is removed on settlement,
      // so one keypress resolves once and Enter (handled natively by the
      // focused button) is never also treated as Escape.
      if (event.key === 'Escape') {
        event.preventDefault();
        finish(false);
        return;
      }
      if (panel) trapTabKey(panel, event);
    }
    root.replaceChildren();
    root.append(overlay);
    document.addEventListener('keydown', onKeyDown, true);
    if (options.settleOnRemoval !== false && typeof MutationObserver !== 'undefined') {
      const overlayNode = overlay;
      observer = new MutationObserver((records) => {
        if (records.some((record) => Array.from(record.removedNodes).includes(overlayNode))) {
          finish(false);
        }
      });
      observer.observe(root, { childList: true });
    }
    (options.focusTarget === 'confirm' ? confirm : cancel).focus();
  });
}

const FOCUSABLE_SELECTOR = 'button:not([disabled]), [href], input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])';

export interface TrapTabOptions {
  /** Drop focusables that are not rendered (offsetParent null), except the active element. */
  visibleOnly?: boolean;
  /** Caller-computed focusables (profile editor's profileEditorTabbables). */
  focusables?: readonly HTMLElement[];
}

/**
 * Tab-trap one step: when Tab (with or without Shift) would leave panel
 * - or focus is already outside it, on the panel itself, or absent from
 * the computed focusables - wrap to the opposite end and prevent the
 * default. The panel/absent case mirrors the pre-unification profile
 * editor semantics (profileEditorTabWrapTargetIndex with a null active
 * index): plain Tab wraps to the first focusable, Shift+Tab to the last.
 * Returns true when the trap handled the event. Non-Tab keys are ignored
 * (Escape stays with each dialog's own handler).
 */
export function trapTabKey(panel: HTMLElement, event: KeyboardEvent, options: TrapTabOptions = {}): boolean {
  if (event.key !== 'Tab') return false;
  let focusable: HTMLElement[];
  if (options.focusables) {
    focusable = [...options.focusables];
  } else {
    try {
      focusable = Array.from(panel.querySelectorAll<HTMLElement>(FOCUSABLE_SELECTOR));
    } catch {
      focusable = [];
    }
    if (options.visibleOnly) {
      focusable = focusable.filter((node) => node.offsetParent !== null || node === document.activeElement);
    }
  }
  if (focusable.length === 0) {
    event.preventDefault();
    panel.focus();
    return true;
  }
  const first = focusable[0];
  const last = focusable[focusable.length - 1];
  const current = document.activeElement;
  // Index-based, like the old profile trap: the panel itself (tabindex
  // -1, initially focused by the profile editor) and any other element
  // absent from the focusable list (index -1) wrap too - panel.contains()
  // alone misses the panel-focused initial state, letting Shift+Tab out.
  const currentIndex = focusable.indexOf(current as HTMLElement);
  if (event.shiftKey && (currentIndex === 0 || currentIndex < 0)) {
    event.preventDefault();
    last.focus();
    return true;
  }
  if (!event.shiftKey && (currentIndex === focusable.length - 1 || currentIndex < 0)) {
    event.preventDefault();
    first.focus();
    return true;
  }
  return false;
}
