// Arc Power - shared fan-curve dot interaction (DOM layer).
//
// One interaction implementation for every fan plot surface (the Tuning /
// advanced-overlay fan editor and the Profiles fan editor): dot rendering,
// hover + click-edit readout popup (label + Fan %/Temp inputs), drag vs
// click discrimination, readout positioning, and the editing lifecycle
// (document outside-click guard, vanish/focus guards). This is DOM
// interaction, not pure logic - the point math stays in pure/curve.ts and
// each host keeps its own editor behaviour (draft/profile bookkeeping,
// apply/save, redraw strategy) behind the options callbacks below.
//
// Behaviour divergences between the two historical copies are preserved
// as options, not silently unified: the outside-click dismiss selector
// (layer-wide '.fan-dots' vs '.fan-dot, .fan-dot-readout'), whether the
// disconnected check runs before the inside check, pointer capture,
// re-render on pointerdown, zero-rect drag guard, editing cleared on drag
// move, and whether starting an edit redraws the plot (Profiles) or
// elevates the live popup in place (fan editor, focus-preserving).

import { el, clear } from '../dom.ts';
import { movePoint, tempToX, xToTemp } from '../pure/curve.ts';
import type { CurveDomain, CurvePoint } from '../pure/curve.ts';

export interface FanPlotInteractionOptions {
  /** Current points (the host owns the array; the helper replaces it via setPoints on drag). */
  getPoints: () => CurvePoint[];
  setPoints: (points: CurvePoint[]) => void;
  getSelectedIndex: () => number;
  setSelectedIndex: (idx: number) => void;
  /** Current curve domain (fan editor: refreshed per redraw; Profiles: static). */
  domain: () => CurveDomain;
  /** Liveness check for the document guard (fan editor: container; Profiles: fanBody). */
  isConnected: () => boolean;
  /** Selector for "click landed inside, do not dismiss" (closest() match). */
  dismissSelector: string;
  /** Profiles checks isConnected BEFORE the inside check; fan editor after. */
  connectedCheckFirst?: boolean;
  /** Fan editor captures the pointer on the dot (best-effort); Profiles does not. */
  capturePointer?: boolean;
  /** Fan editor re-renders dots + readout on pointerdown; Profiles does not. */
  rerenderOnPointerDown?: boolean;
  /** Profiles ignores drag moves when the captured rect has no size. */
  guardZeroRect?: boolean;
  /** Profiles clears the editing index on the first drag move; fan editor keeps it until release. */
  dragClearsEditing?: boolean;
  /** Profiles rebuilds its plot when an edit starts; fan editor elevates in place. */
  startEditingRedraw?: () => void;
  /** Typed-field edit (Fan % / Temp input). Each host keeps its clamp + sync semantics and its empty-input policy. */
  onEditPoint: (idx: number, raw: number, input: HTMLInputElement, field: 't' | 'speed') => void;
  /** Host bookkeeping after a drag move set new points, before dragRedraw (e.g. Profiles fanTouched). */
  onDragMove?: (idx: number) => void;
  /** Rebuild strategy after a drag move (fan editor: full redraw; Profiles: stage rebuild). */
  dragRedraw: () => void;
  /** Receives the active editing guard cleanup (or null when stopped) for the host's cleanup slot. */
  registerEditingCleanup?: (cleanup: (() => void) | null) => void;
  /** Optional aria-labels for the readout inputs (Profiles sets them; fan editor does not). */
  inputAriaLabels?: { speed?: string; t?: string };
  /** Fan editor seeds the readout's data-idx at creation; Profiles leaves it unset until shown. */
  readoutInitIdx?: boolean;
}

export interface FanPlotInteraction {
  /** (Re)build the dots layer + readout inside layerHost; drags measure against dragSurface. Restores a visible readout. */
  attach: (layerHost: HTMLElement, dragSurface: HTMLElement) => void;
  /** Hide the readout and end any drag/editing (the hosts' resetReadout/resetFanReadout). */
  reset: () => void;
  showReadout: (idx: number, editable: boolean) => void;
  hideReadout: () => void;
  startEditing: (idx: number) => void;
  stopEditing: () => void;
  /** Update one dot's dataset/position + selected classes in place (fan editor typed-edit sync). */
  syncDotInPlace: (idx: number) => void;
  /** Update every dot's dataset/position + selected classes from getPoints() (Profiles typed-edit sync). */
  syncAllDots: () => void;
  focusSpeedInput: () => void;
  isReadoutVisible: () => boolean;
  isEditing: () => boolean;
  getReadout: () => HTMLElement | null;
  getDotsLayer: () => HTMLElement | null;
}

export function createFanPlotInteraction(options: FanPlotInteractionOptions): FanPlotInteraction {
  let hoverReadout: HTMLElement | null = null;
  let dotsLayer: HTMLElement | null = null;
  let dragSurface: HTMLElement | null = null;
  let readoutVisible = false;
  let dragActive = false;
  let dragMoved = false;
  let editingIdx: number | null = null;
  let pointerInsideReadout = false;
  let editingCleanup: (() => void) | null = null;
  let dragCleanup: (() => void) | null = null;

  const readoutContains = (node: EventTarget | null): boolean => {
    if (!hoverReadout || !node || !(node instanceof Node)) return false;
    return node === hoverReadout || hoverReadout.contains(node);
  };

  const showReadout = (idx: number, editable: boolean): void => {
    const p = options.getPoints()[idx];
    if (!hoverReadout || !p) return;
    const domain = options.domain();
    // showReadout updates a LABEL node + the two input values (never
    // textContent - the popup carries the editable inputs). The editable
    // flag switches the popup between the PLAIN label readout (hover -
    // pointer-events none, no fields) and the EDITABLE popup (click -
    // pointer-events auto, the fields visible).
    hoverReadout.classList.toggle('fan-dot-readout-editing', editable);
    const label = hoverReadout.querySelector<HTMLElement>('.fan-dot-readout-label');
    const tempInput = hoverReadout.querySelector<HTMLInputElement>('input[data-readout-field="t"]');
    const speedInput = hoverReadout.querySelector<HTMLInputElement>('input[data-readout-field="speed"]');
    if (label) label.textContent = p.speedPct + '% @ ' + p.t + ' \u00b0C \u00b7 #' + idx;
    if (tempInput) tempInput.value = String(p.t);
    if (speedInput) speedInput.value = String(p.speedPct);
    hoverReadout.dataset['idx'] = String(idx);
    const xPct = tempToX(p.t, domain);
    const yPct = 100 - p.speedPct;
    // The readout must stay FULLY inside the stage: flip BELOW the dot
    // when there is no room above (the .fan-dot-readout-below class), and
    // clamp horizontally so the box never leaves the plot. The
    // %-positioned default stays as the fallback when the layer cannot
    // be measured.
    hoverReadout.hidden = false;
    const layer = hoverReadout.parentElement;
    const lr = layer ? layer.getBoundingClientRect() : null;
    if (lr && lr.width > 0 && lr.height > 0) {
      const box = hoverReadout.getBoundingClientRect();
      const dotX = (lr.width * xPct) / 100;
      const dotY = (lr.height * yPct) / 100;
      const flipBelow = dotY - 8 - box.height < 0 && dotY + 10 + box.height <= lr.height;
      hoverReadout.classList.toggle('fan-dot-readout-below', flipBelow);
      hoverReadout.style.left = Math.min(Math.max(box.width / 2, dotX), lr.width - box.width / 2) + 'px';
      hoverReadout.style.top = dotY + 'px';
      readoutVisible = true;
      return;
    }
    hoverReadout.classList.remove('fan-dot-readout-below');
    hoverReadout.style.left = xPct + '%';
    hoverReadout.style.top = yPct + '%';
    readoutVisible = true;
  };

  const hideReadout = (): void => {
    if (hoverReadout) hoverReadout.hidden = true;
    readoutVisible = false;
    pointerInsideReadout = false;
  };

  // The EDITING lifecycle: the editable popup STAYS until another dot is
  // clicked (the popup moves) or a click lands OUTSIDE (a document-level
  // pointerdown listener added while editing, removed on stop/reset).
  const stopEditing = (): void => {
    editingIdx = null;
    editingCleanup?.();
    editingCleanup = null;
    options.registerEditingCleanup?.(null);
  };

  const startEditing = (idx: number): void => {
    // Another dot clicked while editing -> the popup MOVES to it (the old
    // guard is replaced).
    editingCleanup?.();
    editingCleanup = null;
    options.registerEditingCleanup?.(null);
    editingIdx = idx;
    options.setSelectedIndex(idx);
    readoutVisible = true;
    const guard = (ev: PointerEvent) => {
      const inside = ev.target instanceof Element && ev.target.closest(options.dismissSelector) !== null;
      if (options.connectedCheckFirst) {
        if (!options.isConnected()) {
          stopEditing();
          return;
        }
        if (inside) return;
      } else {
        if (inside) return;
        // The view was switched away (the container is gone) - clean up
        // without touching stale DOM.
        if (!options.isConnected()) {
          stopEditing();
          return;
        }
      }
      stopEditing();
      hideReadout();
    };
    document.addEventListener('pointerdown', guard);
    editingCleanup = () => document.removeEventListener('pointerdown', guard);
    options.registerEditingCleanup?.(editingCleanup);
    if (options.startEditingRedraw) {
      // Profiles: rebuild the plot; the rebuild restores the readout in
      // its editable mode via the attach restore below.
      options.startEditingRedraw();
    } else {
      // Fan editor: elevate the CURRENT popup to the EDITABLE mode in
      // place (a full re-render here would drop the popup's focus).
      showReadout(idx, true);
    }
  };

  const reset = (): void => {
    dragCleanup?.();
    dragCleanup = null;
    if (hoverReadout) hoverReadout.hidden = true;
    readoutVisible = false;
    dragActive = false;
    dragMoved = false;
    pointerInsideReadout = false;
    stopEditing();
  };

  const focusSpeedInput = (): void => {
    hoverReadout?.querySelector<HTMLInputElement>('input[data-readout-field="speed"]')?.focus();
  };

  const syncDotInPlace = (idx: number): void => {
    const moved = options.getPoints()[idx];
    if (!moved || !dotsLayer) return;
    const domain = options.domain();
    const dot = dotsLayer.querySelector<HTMLElement>('.fan-dot[data-idx="' + idx + '"]');
    if (dot) {
      dot.dataset['t'] = String(moved.t);
      dot.dataset['speed'] = String(moved.speedPct);
      dot.style.left = tempToX(moved.t, domain) + '%';
      dot.style.top = (100 - moved.speedPct) + '%';
    }
    dotsLayer.querySelectorAll('.fan-dot').forEach((d) => {
      d.classList.toggle('fan-dot-selected', Number((d as HTMLElement).dataset['idx']) === idx);
    });
  };

  const syncAllDots = (): void => {
    if (!dotsLayer) return;
    const points = options.getPoints();
    const selected = options.getSelectedIndex();
    const domain = options.domain();
    dotsLayer.querySelectorAll<HTMLElement>('.fan-dot').forEach((dot, dotIndex) => {
      const next = points[dotIndex];
      if (!next) return;
      dot.dataset['t'] = String(next.t);
      dot.dataset['speed'] = String(next.speedPct);
      dot.style.left = tempToX(next.t, domain) + '%';
      dot.style.top = (100 - next.speedPct) + '%';
      dot.classList.toggle('fan-dot-selected', dotIndex === selected);
    });
  };

  const buildDots = (): void => {
    if (!dotsLayer) return;
    const layer = dotsLayer;
    clear(layer);
    const domain = options.domain();
    const points = options.getPoints();
    const selectedIdx = options.getSelectedIndex();
    points.forEach((p, idx) => {
      const dot = el('div', {
        class: 'fan-dot' + (idx === selectedIdx ? ' fan-dot-selected' : ''),
        role: 'button',
        tabindex: '0',
        'aria-label': 'Fan point ' + (idx + 1) + ': ' + p.speedPct + '% at ' + p.t + ' C',
        dataset: { t: String(p.t), speed: String(p.speedPct), idx: String(idx) },
      });
      dot.style.left = tempToX(p.t, domain) + '%';
      dot.style.top = (100 - p.speedPct) + '%';
      // Hovering a dot shows the PLAIN label readout (never the editable
      // popup) and NEVER edits; while a dot is being EDITED the
      // hover-dismiss is disabled (the popup only closes via another
      // dot's click or an outside click).
      dot.addEventListener('pointerover', () => {
        if (editingIdx !== null) return;
        showReadout(idx, false);
      });
      // The vanish guard: the popup is a SIBLING of the dots, so moving
      // from a dot into the popup fires this pointerout with
      // relatedTarget INSIDE the popup - hiding then would kill the popup
      // before a click can land. Hide only when the pointer left for
      // somewhere OUTSIDE the popup (and never mid-drag or while editing).
      dot.addEventListener('pointerout', (ev: PointerEvent) => {
        if (dragActive) return;
        if (editingIdx !== null) return;
        if (readoutContains(ev.relatedTarget) || pointerInsideReadout) return;
        hideReadout();
      });
      // Keyboard: Enter/Space starts editing and focuses the speed input.
      dot.addEventListener('keydown', (ev: KeyboardEvent) => {
        if (ev.key !== 'Enter' && ev.key !== ' ') return;
        ev.preventDefault();
        startEditing(idx);
        focusSpeedInput();
      });
      dot.addEventListener('pointerdown', (ev: PointerEvent) => {
        ev.preventDefault();
        if (options.capturePointer) {
          // Synthetic events (ui-verify) have no active pointer - the
          // capture is best-effort there.
          try { dot.setPointerCapture(ev.pointerId); } catch { /* no active pointer */ }
        }
        options.setSelectedIndex(idx);
        dragActive = true;
        // The drag-vs-click discriminator: pointerdown+up with NO
        // movement (~4 px threshold) is a CLICK (elevates the dot to the
        // EDITABLE popup); a moved pointer is a drag.
        dragMoved = false;
        const startX = ev.clientX;
        const startY = ev.clientY;
        readoutVisible = true;
        if (options.rerenderOnPointerDown) buildDots();
        const rect = dragSurface ? dragSurface.getBoundingClientRect() : null;
        const dragDomain = options.domain();
        const cleanupDrag = (): void => {
          window.removeEventListener('pointermove', onMove);
          window.removeEventListener('pointerup', onUp);
          window.removeEventListener('pointercancel', onCancel);
          if (dragCleanup === cleanupDrag) dragCleanup = null;
        };
        const onMove = (me: PointerEvent): void => {
          if (!dragMoved && (Math.abs(me.clientX - startX) > 4 || Math.abs(me.clientY - startY) > 4)) {
            dragMoved = true;
          }
          if (!dragMoved) return; // a stationary pointer is not a drag yet
          if (!rect) return;
          if (options.guardZeroRect && (!rect.width || !rect.height)) return;
          const x = ((me.clientX - rect.left) / rect.width) * 100;
          const y = ((me.clientY - rect.top) / rect.height) * 100;
          const t = xToTemp(x, dragDomain);
          const speed = 100 - Math.min(100, Math.max(0, y));
          options.setPoints(movePoint(options.getPoints(), idx, t, speed));
          if (options.dragClearsEditing) editingIdx = null;
          options.onDragMove?.(idx);
          options.dragRedraw();
        };
        const onUp = (): void => {
          cleanupDrag();
          dragActive = false;
          if (dragMoved) {
            // A real drag: the readout hides on release.
            hideReadout();
            stopEditing();
          } else {
            // Click: elevate to the EDITABLE popup, which STAYS until
            // another dot is clicked or a click lands outside.
            startEditing(idx);
          }
        };
        const onCancel = (): void => {
          cleanupDrag();
          dragActive = false;
          stopEditing();
          hideReadout();
        };
        dragCleanup?.();
        dragCleanup = cleanupDrag;
        window.addEventListener('pointermove', onMove);
        window.addEventListener('pointerup', onUp);
        window.addEventListener('pointercancel', onCancel);
      });
      layer.append(dot);
    });
    // The readout sits on top of the dots and is restored on every layer
    // rebuild - during a drag each redraw re-positions it at the moved
    // point. A label node + two inputs (Fan % + Temp); the hosts' typed
    // handlers own the clamp semantics (empty keeps the value; temp
    // clamped to the domain AND between neighbors; speed clamped 0..100).
    const readoutAttrs: Record<string, unknown> = { class: 'fan-dot-readout', hidden: true };
    if (options.readoutInitIdx) readoutAttrs['dataset'] = { idx: String(options.getSelectedIndex()) };
    const speedAttrs: Record<string, unknown> = {
      type: 'number', class: 'fan-readout-input', dataset: { readoutField: 'speed' },
      min: 0, max: 100, step: 1,
      oninput: (e: Event) => {
        const input = e.target as HTMLInputElement;
        options.onEditPoint(Number(hoverReadout?.dataset['idx'] ?? options.getSelectedIndex()), Number(input.value), input, 'speed');
      },
    };
    if (options.inputAriaLabels?.speed) speedAttrs['aria-label'] = options.inputAriaLabels.speed;
    const tempAttrs: Record<string, unknown> = {
      type: 'number', class: 'fan-readout-input', dataset: { readoutField: 't' },
      min: domain.minT, max: domain.maxT, step: 1,
      oninput: (e: Event) => {
        const input = e.target as HTMLInputElement;
        options.onEditPoint(Number(hoverReadout?.dataset['idx'] ?? options.getSelectedIndex()), Number(input.value), input, 't');
      },
    };
    if (options.inputAriaLabels?.t) tempAttrs['aria-label'] = options.inputAriaLabels.t;
    hoverReadout = el('div', readoutAttrs, [
      el('span', { class: 'fan-dot-readout-label' }),
      el('div', { class: 'fan-dot-readout-fields' }, [
        el('label', { class: 'fan-dot-readout-field' }, [
          el('span', { class: 'fan-dot-readout-field-label', text: 'Fan %' }),
          el('input', speedAttrs),
        ]),
        el('label', { class: 'fan-dot-readout-field' }, [
          el('span', { class: 'fan-dot-readout-field-label', text: 'Temp' }),
          el('input', tempAttrs),
        ]),
      ]),
    ]);
    // The popup's own pointer state feeds the vanish guard; while
    // EDITING neither the pointer-leave nor the focus-out may hide the
    // popup (it stays until another dot click / an outside click).
    hoverReadout.addEventListener('pointerenter', () => { pointerInsideReadout = true; });
    hoverReadout.addEventListener('pointerleave', () => {
      pointerInsideReadout = false;
      if (dragActive) return;
      if (editingIdx !== null) return;
      if (!hoverReadout || !hoverReadout.contains(document.activeElement)) hideReadout();
    });
    hoverReadout.addEventListener('focusout', (ev: FocusEvent) => {
      if (readoutContains(ev.relatedTarget)) return; // focus moved between the inputs
      if (pointerInsideReadout) return; // the pointer is over the popup - keep it
      if (dragActive) return;
      if (editingIdx !== null) return;
      hideReadout();
    });
    layer.append(hoverReadout);
    if (readoutVisible) {
      // The restore is EDITING-aware - an active edit keeps the EDITABLE
      // popup on the edited dot; a plain hover (or a surface drag)
      // shows the label-only readout.
      const restoreIdx = editingIdx !== null ? editingIdx : options.getSelectedIndex();
      showReadout(restoreIdx, editingIdx !== null);
    }
  };

  const attach = (layerHost: HTMLElement, surface: HTMLElement): void => {
    dragSurface = surface;
    dotsLayer?.remove();
    dotsLayer = el('div', { class: 'fan-dots' });
    layerHost.append(dotsLayer);
    buildDots();
  };

  return {
    attach,
    reset,
    showReadout,
    hideReadout,
    startEditing,
    stopEditing,
    syncDotInPlace,
    syncAllDots,
    focusSpeedInput,
    isReadoutVisible: () => readoutVisible,
    isEditing: () => editingIdx !== null,
    getReadout: () => hoverReadout,
    getDotsLayer: () => dotsLayer,
  };
}
