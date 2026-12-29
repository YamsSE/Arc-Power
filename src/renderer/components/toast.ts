// Arc Power - toast notifications (bottom-right stack, auto-dismiss).

import { el } from '../dom.ts';

export type ToastKind = 'success' | 'error' | 'warn' | 'info';
export interface ToastAction {
  label: string;
  run: () => void | Promise<void>;
}
export interface ToastDiagnosticsContext {
  kind: ToastKind;
  title: string;
  message: string;
  /** Optional per-toast diagnostic snapshot, never shown in the toast body. */
  detail?: string;
}

const STACK_ID = 'toast-stack';
const DIAGNOSTICS_LABEL = 'Copy diagnostics';

type DiagnosticsHandler = (context: ToastDiagnosticsContext) => void | Promise<void>;

let diagnosticsHandler: DiagnosticsHandler | null = null;

/** Registered once by the app shell; every error toast then offers the copy. */
export function setErrorDiagnosticsHandler(handler: DiagnosticsHandler | null): void {
  diagnosticsHandler = handler;
}

function stack(): HTMLElement {
  let node = document.getElementById(STACK_ID);
  if (!node) {
    node = el('div', {
      id: STACK_ID,
      class: 'toast-stack',
      // Polite by default; an error toast is an assertive role="alert" item.
      role: 'status',
      'aria-live': 'polite',
      'aria-atomic': 'false',
    });
    document.body.append(node);
  }
  return node;
}

// An error never self-destructs: a refusal or failure stays until the user
// dismisses it (click, or Enter/Escape on the focused toast).
const DISMISS_MS: Record<ToastKind, number> = { success: 3500, error: 0, warn: 6000, info: 4000 };

export function toast(kind: ToastKind, title: string, message = '', action?: ToastAction, diagnosticsDetail?: string): void {
  const nodes: Node[] = [el('div', { class: 'toast-title' }, [title])];
  if (message) nodes.push(el('div', { class: 'toast-message', text: message }));
  const actions: HTMLElement[] = [];
  const addAction = (label: string, run: () => void | Promise<void>, doneLabel?: string): void => {
    const button = el('button', { class: 'toast-action', type: 'button', text: label }) as HTMLButtonElement;
    button.addEventListener('click', (event) => {
      event.stopPropagation();
      void (async () => {
        try { await run(); } catch { /* the action owns its own error surface */ }
        if (doneLabel) { button.textContent = doneLabel; button.disabled = true; }
      })();
    });
    actions.push(button);
  };
  if (action) addAction(action.label, action.run);
  if (kind === 'error' && diagnosticsHandler) {
    addAction(DIAGNOSTICS_LABEL, () => diagnosticsHandler?.({ kind, title, message, detail: diagnosticsDetail }), 'Copied');
  }
  if (actions.length > 0) nodes.push(el('div', { class: 'toast-actions' }, actions));
  const item = el('div', {
    class: `toast toast-${kind}`,
    dataset: { kind },
    // Errors are assertive and stay until dismissed; the stack's polite
    // status region announces the other kinds. Only the error is focusable
    // (it has no timer, so keyboard users need a way to dismiss it).
    role: kind === 'error' ? 'alert' : undefined,
    tabindex: kind === 'error' ? '0' : undefined,
  }, nodes);
  // The dismiss timer pauses while the toast is hovered or focused so the
  // user can finish reading it.
  let remaining = DISMISS_MS[kind];
  let timer: number | null = null;
  let startedAt = 0;
  const stopTimer = (): void => {
    if (timer !== null) { window.clearTimeout(timer); timer = null; }
  };
  const dismiss = (): void => { stopTimer(); item.remove(); };
  const arm = (): void => {
    if (remaining <= 0 || timer !== null || !item.isConnected) return;
    startedAt = Date.now();
    timer = window.setTimeout(dismiss, remaining);
  };
  const pause = (): void => {
    if (timer === null) return;
    window.clearTimeout(timer);
    timer = null;
    remaining -= Date.now() - startedAt;
  };
  item.addEventListener('click', dismiss);
  item.addEventListener('mouseenter', pause);
  item.addEventListener('mouseleave', arm);
  item.addEventListener('focusin', pause);
  item.addEventListener('focusout', (event) => {
    if (event.relatedTarget instanceof Node && item.contains(event.relatedTarget)) return;
    arm();
  });
  item.addEventListener('keydown', (event) => {
    if (event.target !== item) return;
    if (event.key !== 'Escape' && event.key !== 'Enter' && event.key !== ' ') return;
    event.preventDefault();
    dismiss();
  });
  stack().append(item);
  arm();
}
