// Arc Power - Fan curve editor (M4-D2 §8): the Tuning page's fan sub-view.
// Extracted from the removed Fan page (pages/fan.ts) so the editor lives in
// a shared module used by the Tuning page's "Fan Curve" view toggle.
//
// Read-only (probe-failed / read-only overlay): mode, current curve rendered
// in the SVG view, RPM marker. Full editor when canControl=true (real A770
// via the M3-D probe, and the mock): mode toggle, draggable points,
// add/remove with point-count clamp, ascending-temp enforcement, presets,
// Apply. All editor math lives in pure/curve.ts; this module is the DOM view.
//
// The page shell (title/subtitle) belongs to the Tuning page; this module
// renders ONLY the fan card content. The read-only note + the no-fan note
// live here (the honest states the Tuning page must show in the sub-view).

import { el, clear } from '../dom.ts';
import { fanAxis, fanCurvePlot } from '../components/fan-curve-view.ts';
import type { PageContext } from '../router.ts';
import { api } from '../ipc.ts';
import type { CurvePoint } from '../pure/curve.ts';
import {
  curveDomain,
  tempToX,
  xToTemp,
  rpmMarkerY,
  movePoint,
  removePoint,
  addPointAtMidGap,
  clampPointCount,
  clampFanTemps,
  seedCurvePoints,
  fanCurvePresets,
  STOCK_FAN_CURVE,
  MIN_CURVE_POINTS,
} from '../pure/curve.ts';
import { buildFanSettings, validateSettingsPayload, fanStateSignature } from '../pure/settings.ts';
import { effectiveFanModes } from '../pure/fan-modes.ts';
import { applyFailureText, CONTROL_LABELS } from '../pure/errors.ts';
import { gpuApplyTargetOptions } from '../pure/gpu-apply-target.ts';
import { ensureWaiver } from '../components/waiver-dialog.ts';
import { toast } from '../components/toast.ts';
import { fanResumeErrorMessage, fanResumeLoadingNote, fanResumeUnavailableNote } from './fan-resume-copy.ts';
import type { DeviceState, FanMode } from '../types.ts';

const MODE_NAMES: Record<string, string> = { auto: 'Auto', curve: 'Manual', fixed: 'Fixed' };

// M24 (Part B): the fan-state SIGNATURE - the mechanism that lets the
// Tuning page's fan view re-render its editor when the STORE's fan fields
// changed EXTERNALLY (the advanced-overlay panel's fan apply pushes a fresh
// read-back -> app.ts sets the store -> the tuning onUpdate sees a CHANGED
// signature -> renderFanEditor re-renders). The signature lives here
// because BOTH writers see it:
//   (a) EVERY fan-editor render refreshes it (this module's renderFanEditor
//       entry - the store state and the editor agree after a render);
//   (b) applyFan notes it from `fresh` BEFORE the store.set - Store.set
//       dispatches subscribers SYNCHRONOUSLY (router.ts), so the tuning
//       page's onUpdate runs INSIDE the set; the note must precede it or
//       the user's OWN apply would find a stale signature and re-render
//       the editor once per apply (killing an open point-edit popup /
//       mid-flight drag). The user's own apply then finds the signature
//       EQUAL -> NO re-render; an external push changes the store's fan
//       fields without touching the signature -> the onUpdate branch
//       re-renders. Only one fan editor renders at a time, so one
//       module-level slot suffices (the ADV panel is a separate window/JS
//       context - no cross-contamination).
let lastFanSignature: string | null = null;

/** M24: record the CURRENT fan signature from a state (the applyFan note -
 *  must run BEFORE the store.set that dispatches the subscribers). */
export function noteFanApplied(state: DeviceState | null | undefined): void {
  lastFanSignature = fanStateSignature(state);
}

/** M24: the last-recorded fan signature (tuning.ts's fan branch compares
 *  the store state against it to decide the editor re-render). */
export function currentFanSignature(): string | null {
  return lastFanSignature;
}

// M4N (D): the FIXED preset chips. The chip NAMES are static; the POINTS
// are the three exact fixed tables in pure/curve.ts (STOCK_FAN_CURVE - the
// canonical Intel table, capped at 50 % @ 85 C - plus the fixed Quiet and
// Max tables; the M4M adaptive scaling is GONE). The old base was the
// DRIVER's curve read LIVE at click time, but a canControl device that
// fails to report a curve degrades the base to the 2-point ramp - the
// fixed tables are the source the user remembers. The three presets:
// 'Intel Stock' (the chip REPLACES the old
// "Reset to driver curve" button), 'Quiet' (gentler than Intel, capped at
// 40 %), 'Max' (steeper, capped at 70 %). The math lives in pure/curve.ts
// fanCurvePresets (unit-tested); this module only renders the chips.
const PRESET_DEFS: Array<{ id: string; name: string }> = [
  { id: 'driver', name: 'Intel Stock' },
  { id: 'quiet', name: 'Quiet' },
  { id: 'max', name: 'Max' },
];

// M4-B: the automatic waiver re-prompt + single retry counter - the
// driver can lose the waiver while settings.json still says accepted; the
// first fan apply then fails with waiver-not-set and re-prompts + retries
// once. Reset on every successful apply. (Module-level: only one fan
// sub-view renders at a time - same pattern as the pages it came from.)
let waiverRetryCount = 0;

// M4-I (F1): the module-level EDITING guard - the document-level pointerdown
// listener added while a dot is being edited (the popup STAYS until another
// dot is clicked or a click lands outside). Only one fan editor renders at a
// time, so one module-level slot suffices; renderFanEditor's entry clears any
// leftover from a previous render (redraw/view-switch - never a leak onto
// other pages; the guard also self-cleans when its container is gone).
let activeEditingCleanup: (() => void) | null = null;
let activeFanResumeCleanup: (() => void) | null = null;

interface EditorState {
  mode: FanMode;
  points: CurvePoint[];
  selectedIdx: number;
  fixedPct: number;
}

interface FanResumeCard {
  element: HTMLElement;
  afterAttach: () => void;
}

function modeFromCaps(capsMode: FanMode | null, modes: string[]): FanMode {
  if (capsMode && modes.includes(capsMode)) return capsMode;
  if (modes.includes('curve')) return 'curve';
  if (modes.includes('auto')) return 'auto';
  return 'fixed';
}

// Tuning-page fan heading state: the editor's CURRENT selected mode and
// whether its draft differs from the last applied/rendered editor state.
// The Tuning page collapses the whole fan section as one unit (heading
// toggle owned there), so the collapsed heading surfaces both facts
// ("Fan Curve \u2014 Manual" + a pending-changes dot) from these exports
// instead of the user having to remember what was selected. Draft edits
// dispatch 'arcpower:fan-draft-changed' (only when mode/dirty actually
// flip) so the heading repaints without a store round trip; the other
// host (the advanced overlay) ignores it.
let activeFanEditorMode: FanMode | null = null;
let fanEditorBaseSignature: string | null = null;
let fanEditorDraftSignature: string | null = null;
let lastNotifiedFanDraftKey = '';

export function currentFanEditorMode(): FanMode | null {
  return activeFanEditorMode;
}

export function fanEditorDraftDirty(): boolean {
  return fanEditorBaseSignature !== null
    && fanEditorDraftSignature !== null
    && fanEditorDraftSignature !== fanEditorBaseSignature;
}

function fanDraftSignature(editor: EditorState): string {
  return fanStateSignature({
    fanMode: editor.mode,
    fanCurve: editor.points,
    fixedFanPct: editor.fixedPct,
  } as DeviceState);
}

function syncFanEditorDraftState(editor: EditorState): void {
  activeFanEditorMode = editor.mode;
  fanEditorDraftSignature = fanDraftSignature(editor);
  const key = `${editor.mode}|${fanEditorDraftDirty()}`;
  if (key !== lastNotifiedFanDraftKey) {
    lastNotifiedFanDraftKey = key;
    document.dispatchEvent(new CustomEvent('arcpower:fan-draft-changed'));
  }
}

/**
 * M4-D2: render the fan sub-view into `container` (a fresh element owned by
 * the Tuning page - cleared + re-created on every view switch). Handles the
 * honest states: no-fan device note, canControl=false read-only note, and
 * the full editor.
 */
export function renderFanEditor(container: HTMLElement, ctx: PageContext): void {
  const s = ctx.store.get();
  const caps = s.caps;
  const state = s.state;
  // M4-I (F1): a previous render's editing guard must never leak into this
  // one (redraw/view-switch - the guard is on `document`, the popup's DOM
  // is gone; stop any leftover editing before rendering anew).
  activeEditingCleanup?.();
  activeEditingCleanup = null;
  activeFanResumeCleanup?.();
  activeFanResumeCleanup = null;
  // No editable editor until one renders below: the Tuning heading falls
  // back to the store fanMode for the read-only / no-fan states.
  activeFanEditorMode = null;
  fanEditorBaseSignature = null;
  fanEditorDraftSignature = null;
  lastNotifiedFanDraftKey = '';
  clear(container);

  if (!caps || !state) {
    container.append(el('p', { class: 'page-subtitle', text: 'Loading fan state…' }));
    return;
  }
  if (s.deviceId === null) {
    container.append(el('p', { class: 'page-subtitle', text: 'No GPU available.' }));
    return;
  }

  const canControl = caps.fan.canControl === true;
  const maxPoints = caps.fan.maxCurvePoints > 0 ? caps.fan.maxCurvePoints : 10;
  // M4M (A): the curve SOURCE - the driver's reported curve when it has
  // >= 2 points, else the STOCK 10-point table (a canControl device that
  // fails to report a curve used to degrade to the 2-point 20->100 ramp /
  // an empty plot - the user sees the stock Intel curve instead).
  const reportedCurve = state.fanCurve;
  const curveSource: CurvePoint[] = reportedCurve && reportedCurve.length >= MIN_CURVE_POINTS
    ? reportedCurve
    : STOCK_FAN_CURVE;
  const initial: CurvePoint[] = clampPointCount(clampFanTemps(curveSource), maxPoints);

  // M4-A (correction): the waiver STATUS lives ONLY in the dashboard
  // GPU Health card - this view keeps no waiver UI beyond the apply-time
  // dialog gate (ensureWaiver in applyFan).

  // M2D: a fan-less device (mock iGPU featureset) has no modes, no curve,
  // no RPM. A device that explicitly reports canControl=true but an empty
  // mode bitmask is NOT fan-less: the editable path below already falls back
  // to the standard auto/curve/fixed modes (A750-class drivers can report an
  // empty supportedModes while still accepting the table setters).
  if (caps.fan.modes.length === 0 && canControl !== true) {
    container.append(
      el('section', { class: 'card fan-card' }, [
        el('p', { class: 'card-note', text: 'This GPU does not expose a fan (telemetry-only device).' }),
      ]),
    );
    return;
  }

  if (!canControl) {
    renderReadOnly(container, ctx, initial, state.fanMode);
    return;
  }

  // Editable path: a device that reports < 2 curve points gets the STOCK
  // 10-point table (clamped to the device max - M4M A) so Add/Remove never
  // get stuck and the user sees the stock curve (the seedCurvePoints
  // 2-point ramp fallback only fires for a sub-2-point STOCK source, which
  // cannot happen - the constant has 10 points).
  const editorPoints = seedCurvePoints(curveSource, maxPoints);
  const editor: EditorState = {
    mode: modeFromCaps(state.fanMode, effectiveFanModes(caps.fan)),
    points: editorPoints,
    selectedIdx: Math.max(0, editorPoints.length - 1),
    fixedPct: state.fixedFanPct ?? 50,
  };

  const resumeRow = !window.location.pathname.endsWith('advanced-overlay.html')
    ? renderFanResumeCard(ctx)
    : null;
  renderEditor(container, ctx, editor, maxPoints, resumeRow);
}

// Exported so test/fan-resume-status-refresh.test.js can drive the real
// status-read lifecycle (overlapping reads, error copy) with controlled
// promises instead of a timing-based UI run.
export function renderFanResumeCard(ctx: PageContext): FanResumeCard | null {
  const selectedDeviceId = ctx.store.get().deviceId;
  const key = ctx.store.get().devices.find((device) => device.id === selectedDeviceId)?.deviceKey;
  if (!key) return null;
  const input = el('input', { type: 'checkbox', class: 'arc-sleep-toggle', role: 'switch', 'aria-label': 'Reapply fan settings after sleep', disabled: true });
  const message = el('p', { class: 'card-note', text: 'Reapplies the last fan mode saved with Apply after Windows sleep or hibernate. Auto restores driver stock; Manual restores your curve. Arc Power must stay in the tray.' });
  const card = el('div', { class: 'fan-resume-inline' }, [
    el('div', { class: 'arc-sleep-panel-heading' }, [
      el('div', {}, [el('h2', { class: 'card-title', text: 'Arc Hibernation Fix' }), el('p', { class: 'card-note', text: 'Reapply fan settings after sleep' })]), input,
    ]), message,
  ]);
  let pending = false;
  const isCurrentSelection = (): boolean => {
    const current = ctx.store.get();
    return current.deviceId === selectedDeviceId
      && current.devices.find((device) => device.id === current.deviceId)?.deviceKey === key;
  };
  const description = message.textContent ?? '';
  let switchLoading = false;
  // A5: status reads OVERLAP - one at attach plus one per fan-resume:status
  // event - and the bridge does not promise in-order answers. Every read
  // takes a monotonically increasing token; a result whose token is no longer
  // the newest is dropped before it can touch the switch, and its finally
  // block is dropped too, so a stale answer can neither overwrite a newer
  // note/checked value nor clear (or re-enable) the loading state of a read
  // that is still in flight.
  let refreshSeq = 0;
  // A3/A-D2: ONE writer for the switch's state. A disabled switch is either
  // WORKING (disabled + is-loading + aria-busy + the exact loading note) or
  // UNAVAILABLE (disabled + a non-empty note that says why). The 1.3.6 dead
  // end - disabled, unexplained and advertising a busy cursor - cannot be
  // expressed through this helper: the invariant below is asserted (the
  // renderer has no build flag, so console.assert is the dev-build signal) and
  // the state is repaired in any build that ever violates it.
  const setSwitchState = (next: { disabled: boolean; loading?: boolean; note?: string }): void => {
    const isWorking = next.loading === true;
    const wasWorking = switchLoading;
    switchLoading = isWorking;
    let note: string | null = next.note
      ?? (isWorking ? fanResumeLoadingNote() : wasWorking ? description : null);
    const rendered = (note ?? message.textContent ?? '').trim();
    if (next.disabled && !isWorking && rendered.length === 0) {
      console.assert(false, 'fan-resume switch: a disabled switch needs a loading flag or a note');
      note = fanResumeUnavailableNote();
    }
    input.disabled = next.disabled;
    input.classList.toggle('is-loading', isWorking);
    if (isWorking) input.setAttribute('aria-busy', 'true');
    else input.removeAttribute('aria-busy');
    if (note !== null) message.textContent = note;
  };
  const refresh = async () => {
    if (!card.isConnected) { activeFanResumeCleanup?.(); activeFanResumeCleanup = null; return; }
    if (pending || !isCurrentSelection()) return;
    const seq = ++refreshSeq;
    const isLatest = () => seq === refreshSeq;
    // The first read is WORK, not an unavailable state: the switch stays
    // disabled but says so (is-loading + aria-busy + the loading note).
    setSwitchState({ disabled: true, loading: true });
    try {
      const saved = await api.fanResumeGet({ deviceId: selectedDeviceId!, deviceKey: key });
      if (!card.isConnected || !isLatest()) return;
      if (!isCurrentSelection()) {
        setSwitchState({ disabled: false, note: 'The selected GPU changed. Reopen the Fan tab to view its fan resume status.' });
        return;
      }
      if (pending) return;
      input.checked = saved.enabled;
      // A6: the status payload carries the backend's own sentence too (a
      // resume failure publishes getState().error verbatim), so it takes the
      // same translation as a rejection - an uncached fan-probe verdict must
      // never reach the card raw.
      setSwitchState({
        disabled: false,
        note: saved.error
          ? fanResumeErrorMessage(saved.error)
          : (saved.state === 'restored' ? 'Fan settings restored after resume.'
            : saved.state === 'waiting' ? 'Waiting for the GPU to wake before restoring fan settings.' : description),
      });
    } catch (error) {
      if (card.isConnected && isLatest() && isCurrentSelection()) setSwitchState({ disabled: false, note: fanResumeErrorMessage(error) });
    } finally {
      if (isLatest() && !pending && isCurrentSelection()) setSwitchState({ disabled: false });
    }
  };
  input.addEventListener('change', () => {
    if (pending) return;
    pending = true;
    const desired = input.checked;
    setSwitchState({ disabled: true, loading: true });
    if (!isCurrentSelection()) {
      input.checked = !desired;
      pending = false;
      setSwitchState({ disabled: false, note: 'The selected GPU changed. Reopen the Fan tab and try again.' });
      return;
    }
    void api.fanResumeSet({ enabled: desired, deviceId: ctx.store.get().deviceId!, deviceKey: key }).then((result) => {
      // B2: the SAME rewrite can land after the selection moved on. The set
      // is in flight, the user switches GPU/device, a re-render supersedes
      // this card, then the promise settles - and the old node used to be
      // handed the result (checked, note, disabled). Nothing may be written
      // for a selection that is no longer current. This is the same
      // identity check the read path uses; it is sufficient as the sequence
      // guard too, because `pending` already allows only one set in flight.
      if (!isCurrentSelection()) return;
      input.checked = result.enabled;
      setSwitchState({
        disabled: false,
        note: result.error
          ? fanResumeErrorMessage(result.error)
          : (result.enabled
            ? 'Arc Power will restore the last successfully applied fan settings after sleep or hibernate.'
            : 'Fan resume is off.'),
      });
    }).catch((error) => {
      // B2: a stale failure is SUPPRESSED here, not surfaced elsewhere. The
      // error belongs to a selection the user has left; the newly rendered
      // card runs its own status read and owns its own error copy, so
      // writing this one would at best be invisible and at worst contradict
      // the visible card. The pre-flight note already told the user the
      // selection changed.
      if (!isCurrentSelection()) return;
      input.checked = !desired;
      // A4: "fan probe verdict is not cached" (and friends) are translated
      // here; every other message passes through unchanged.
      setSwitchState({ disabled: false, note: fanResumeErrorMessage(error) });
    }).finally(() => {
      // `pending` is the user's own toggle latch, not the selection's: it is
      // always released, or a later toggle on this card would be swallowed.
      pending = false;
      // But the settle write is card state, so it obeys the same guard.
      if (!isCurrentSelection()) return;
      setSwitchState({ disabled: false });
    });
  });
  return {
    element: card,
    afterAttach: () => {
      // The fan editor can be rendered inside a subtree that its caller has
      // not appended to the document yet. Wait for the actual DOM attachment
      // before subscribing or fetching, rather than treating that render-time
      // detached state as a reason to clean up permanently.
      let cancelled = false;
      let removeStatusListener: (() => void) | null = null;
      let attachObserver: MutationObserver | null = null;
      activeFanResumeCleanup = () => {
        cancelled = true;
        attachObserver?.disconnect();
        removeStatusListener?.();
      };
      const startWhenAttached = () => {
        if (cancelled) return;
        if (!card.isConnected) return;
        attachObserver?.disconnect();
        attachObserver = null;
        removeStatusListener = api.onFanResumeStatus(() => { void refresh(); });
        void refresh();
      };
      if (card.isConnected) startWhenAttached();
      else {
        attachObserver = new MutationObserver(startWhenAttached);
        attachObserver.observe(document.documentElement, { childList: true, subtree: true });
      }
    },
  };
}

/**
 * M4-D2: the Tuning page's onUpdate delegates here while the fan sub-view is
 * active - the RPM marker + readout track the telemetry ticks (the same
 * update the old Fan page ran in its onUpdate).
 */
export function updateFanReadout(container: HTMLElement, ctx: PageContext): void {
  const marker = container.querySelector<HTMLElement>('#fan-rpm-marker');
  const tooltip = marker?.querySelector<HTMLElement>('.fan-marker-tooltip');
  const readout = container.querySelector<HTMLElement>('#fan-rpm-readout');
  if (!marker) return;
  const sample = ctx.store.get().latestSample;
  const rpm = sample?.fanRpm?.[0];
  const temp = sample?.tempC;
  const maxRpm = ctx.store.get().caps?.fan.maxRpm ?? -1;
  if (readout) readout.textContent = rpm !== undefined ? `${Math.round(rpm)} RPM` : '-';
  // The driver reports RPM rather than a fan percentage. Show the marker's
  // RPM/max-RPM position as an explicitly approximate percentage, matching
  // the vertical position used by rpmMarkerY (never the configured curve).
  let label: string;
  let hoverText: string;
  if (rpm !== undefined && Number.isFinite(rpm) && Number.isFinite(maxRpm) && maxRpm > 0) {
    const percent = Math.round(100 - rpmMarkerY(rpm, maxRpm));
    label = `Current fan speed: ~${percent}% (${Math.round(rpm)} RPM)`;
    hoverText = `Fan ~${percent}% · ${Math.round(rpm)} RPM`;
  } else if (rpm !== undefined && Number.isFinite(rpm)) {
    label = `Current fan speed: ${Math.round(rpm)} RPM (percentage unavailable)`;
    hoverText = `Fan ${Math.round(rpm)} RPM`;
  } else {
    label = 'Current fan speed: unavailable';
    hoverText = 'Fan speed unavailable';
  }
  marker.removeAttribute('title');
  marker.setAttribute('aria-label', label);
  if (tooltip) tooltip.textContent = hoverText;
  if (rpm !== undefined && temp !== undefined && maxRpm > 0) {
    const card = container.querySelector<HTMLElement>('.fan-card');
    const domain = card
      ? { minT: Number(card.dataset['fanDomainMin']), maxT: Number(card.dataset['fanDomainMax']) }
      : curveDomain([]);
    const x = tempToX(temp, domain);
    const y = rpmMarkerY(rpm, maxRpm);
    marker.style.left = `${x}%`;
    marker.style.top = `${y}%`;
    marker.classList.toggle('fan-marker-tooltip-below', y < 20);
    marker.classList.toggle('fan-marker-tooltip-left', x < 25);
    marker.classList.toggle('fan-marker-tooltip-right', x > 75);
    marker.hidden = false;
  } else if (marker) {
    marker.hidden = true;
  }
}

// ---------------------------------------------------------------------------
// Read-only view (probe-failed fan / read-only overlay)
// ---------------------------------------------------------------------------

function renderReadOnly(container: HTMLElement, ctx: PageContext, points: CurvePoint[], mode: FanMode | null) {
  const s = ctx.store.get();
  const maxRpm = s.caps?.fan.maxRpm ?? -1;
  const domain = curveDomain(points);
  const displayedMode = mode && MODE_NAMES[mode] ? mode : 'auto';
  const readOnlyModes: FanMode[] = ['auto', 'curve', 'fixed'];
  container.append(
    el('section', { class: 'card fan-card', dataset: { fanDomainMin: String(domain.minT), fanDomainMax: String(domain.maxT) } }, [
      el('div', { class: 'fan-head' }, [
        el('div', { class: 'chips fan-mode-toggle' }, [
          ...readOnlyModes.map((fanMode) => el('button', {
            class: `chip chip-btn fan-mode-readonly${fanMode === displayedMode ? ' chip-active' : ''}`,
            text: MODE_NAMES[fanMode],
            disabled: true,
            title: 'Fan control is read-only for this GPU',
          })),
          el('span', { class: 'chip', text: `${points.length} points` }),
        ]),
        el('span', { class: 'fan-rpm', id: 'fan-rpm-readout', text: '-' }),
      ]),
      el('div', { class: 'fan-stage' }, [
        el('div', { class: 'fan-plot' }, [
          fanCurvePlot(points, maxRpm, false),
          el('div', { class: 'fan-marker', id: 'fan-rpm-marker', hidden: true, tabindex: '0', role: 'img' }, [
            el('span', { class: 'fan-marker-tooltip', 'aria-hidden': 'true' }),
          ]),
        ]),
        fanAxis(),
      ]),
      el('p', { class: 'card-note', text: 'Fan editing is unavailable because control could not be confirmed. The fan remains under driver or GPU utility management.' }),
    ]),
  );
}

// ---------------------------------------------------------------------------
// Editable editor (canControl=true - real A770 via the M3-D probe, or mock)
// ---------------------------------------------------------------------------

function renderEditor(container: HTMLElement, ctx: PageContext, editor: EditorState, maxPoints: number, resumeRow: FanResumeCard | null = null) {
  const s = ctx.store.get();
  const caps = s.caps as NonNullable<typeof s.caps>;
  const modes = effectiveFanModes(caps.fan);
  // M4-C: the Fixed tab ALWAYS renders - even when the probe never learned
  // 'fixed' (the real A770's learned modes are ['auto','curve']). A mode
  // outside caps.fan.modes renders DISABLED with the honest note; the mode
  // gate refuses its applies anyway.
  const fixedSupported = modes.includes('fixed');
  const toggleModes = fixedSupported ? modes : [...modes, 'fixed'];

  const card = el('section', { class: 'card fan-card' });
  const body = el('div', { class: 'fan-body' });
  // Persistent split (survives every redraw, which only clears the two
  // hosts below): the mode row (chips + fan Apply) and the curve/fixed/auto
  // editor block. Neither is a collapse region any more - the Tuning page
  // collapses the WHOLE fan section (this card included) as one unit from
  // its heading toggle, by hiding the host element around this card. The
  // editor draft (`editor.points` / `fixedPct` / `mode`) is closure state
  // that collapse never touches, so pending changes survive it.
  const modeRow = el('div', { class: 'fan-mode-row' });
  const editorInner = el('div', { class: 'fan-editor-inner' });
  body.append(modeRow, editorInner);
  // The draft baseline is the editor's seeded initial state: editing away
  // from it (mode switch, drag, preset, fixed slider) is exactly the
  // pending-change signal the Tuning heading dot reads.
  fanEditorBaseSignature = fanDraftSignature(editor);
  fanEditorDraftSignature = fanEditorBaseSignature;
  if (resumeRow) card.append(resumeRow.element);
  card.append(body);
  container.append(card);
  resumeRow?.afterAttach();

  // M4-C: point hover/drag readout state - lives at renderEditor scope so it
  // SURVIVES redraw() (each redraw re-runs the curve branch; any state
  // declared there would reset on every drag move). `domainRef` is the
  // current curve branch's static domain (set at branch start).
  let hoverReadout: HTMLElement | null = null;
  let readoutVisible = false;
  let dragActive = false;
  // M4-I (F1): the drag-vs-click discriminator - pointerdown+up with NO
  // movement is a CLICK (elevates the dot to the EDITABLE popup); a moved
  // pointer is a drag (the readout hides on release). Threshold ~4 px
  // (synthetic verify events dispatch no move at all - a click stays clean).
  let dragMoved = false;
  // M4-I (F1): the dot currently in EDIT mode (its editable popup is open
  // and STAYS until another dot is clicked or a click lands outside);
  // null when not editing. While editing the hover-dismiss is disabled.
  let editingIdx: number | null = null;
  // M4-H (S2 - the vanish guard): whether the pointer is currently INSIDE
  // the readout popup (pointerenter/pointerleave on the popup). The dot's
  // pointerout must NOT hide while this is true (the popup is a SIBLING of
  // the dots, so moving from a dot into the popup fires the dot's
  // pointerout with relatedTarget inside the popup - the guard below).
  let pointerInsideReadout = false;
  let domainRef = curveDomain([]);
  const readoutContains = (node: EventTarget | null): boolean => {
    if (!hoverReadout || !node || !(node instanceof Node)) return false;
    return node === hoverReadout || hoverReadout.contains(node);
  };
  const showReadout = (idx: number, editable: boolean) => {
    const p = editor.points[idx];
    if (!hoverReadout || !p) return;
    // M4-H: showReadout updates a LABEL node + the two input values (never
    // textContent - the popup carries the editable inputs now).
    // M4-I (F1): the editable flag switches the popup between the PLAIN
    // label readout (hover - pointer-events none, no fields) and the
    // EDITABLE popup (click - pointer-events auto, the fields visible).
    hoverReadout.classList.toggle('fan-dot-readout-editing', editable);
    const label = hoverReadout.querySelector<HTMLElement>('.fan-dot-readout-label');
    const tempInput = hoverReadout.querySelector<HTMLInputElement>('input[data-readout-field="t"]');
    const speedInput = hoverReadout.querySelector<HTMLInputElement>('input[data-readout-field="speed"]');
    if (label) label.textContent = `${p.speedPct}% @ ${p.t} °C · #${idx}`;
    if (tempInput) tempInput.value = String(p.t);
    if (speedInput) speedInput.value = String(p.speedPct);
    hoverReadout.dataset['idx'] = String(idx);
    const xPct = tempToX(p.t, domainRef);
    const yPct = 100 - p.speedPct;
    // M4-C (round-1 fix): the readout must stay FULLY inside the stage -
    // the old above-dot parking (translate(-50%,-100%) + margin-top:-8px)
    // clipped under .fan-stage overflow:hidden for top-edge dots (speed
    // >= ~91%: the default curve's 100% points, the 'Max' preset)
    // and the side edges cut half of it at temp 0/100. Position the box in
    // px against the measured dots layer: flip BELOW the dot when there is
    // no room above (the .fan-dot-readout-below class), and clamp
    // horizontally so the box never leaves the plot. The %-positioned
    // default stays as the fallback when the layer cannot be measured.
    hoverReadout.hidden = false;
    const layer = hoverReadout.parentElement;
    const lr = layer ? layer.getBoundingClientRect() : null;
    if (lr && lr.width > 0 && lr.height > 0) {
      const box = hoverReadout.getBoundingClientRect();
      const dotX = (lr.width * xPct) / 100;
      const dotY = (lr.height * yPct) / 100;
      const flipBelow = dotY - 8 - box.height < 0 && dotY + 10 + box.height <= lr.height;
      hoverReadout.classList.toggle('fan-dot-readout-below', flipBelow);
      hoverReadout.style.left = `${Math.min(Math.max(box.width / 2, dotX), lr.width - box.width / 2)}px`;
      hoverReadout.style.top = `${dotY}px`;
      readoutVisible = true;
      return;
    }
    hoverReadout.classList.remove('fan-dot-readout-below');
    hoverReadout.style.left = `${xPct}%`;
    hoverReadout.style.top = `${yPct}%`;
    readoutVisible = true;
  };
  const hideReadout = () => {
    if (hoverReadout) hoverReadout.hidden = true;
    readoutVisible = false;
    pointerInsideReadout = false;
  };
  // M4-I (F1): the EDITING lifecycle. The editable popup STAYS until the
  // user clicks another dot (the popup moves) or a click lands OUTSIDE (a
  // document-level pointerdown listener added while editing). The listener
  // is removed on redraw/view-switch - never a leak onto other pages (the
  // module-level activeEditingCleanup slot: only one fan editor renders at
  // a time; renderFanEditor's entry + resetReadout both stop any leftover
  // editing).
  const stopEditing = () => {
    editingIdx = null;
    activeEditingCleanup?.();
    activeEditingCleanup = null;
  };
  const startEditing = (idx: number) => {
    // Another dot clicked while editing -> the popup MOVES to it (the old
    // guard is replaced; the dot's own pointerdown already passed through
    // the guard's inside-the-layer check).
    activeEditingCleanup?.();
    editingIdx = idx;
    editor.selectedIdx = idx;
    readoutVisible = true;
    const cleanup = (() => {
      const guard = (ev: PointerEvent) => {
        // A click on the dots layer (a dot or the popup itself - class
        // based, the layer is scoped inside redraw) is handled by the dot
        // handlers - never dismiss here. A click ANYWHERE else ends the
        // editing (the popup closes).
        if (ev.target instanceof Element && ev.target.closest('.fan-dots')) return;
        // The view was switched away (the container is gone) - clean up
        // without touching stale DOM.
        if (!container.isConnected) {
          stopEditing();
          return;
        }
        stopEditing();
        hideReadout();
      };
      document.addEventListener('pointerdown', guard);
      return () => document.removeEventListener('pointerdown', guard);
    })();
    activeEditingCleanup = cleanup;
    // Elevate the CURRENT popup to the EDITABLE mode in place (the dots
    // were already re-rendered with the selected styling by the click's
    // pointerdown; a full re-render here would also drop the popup's
    // focus).
    showReadout(idx, true);
  };
  // M4-C (round-1 fix): drop ALL hover/drag state + hide the box - used by
  // the non-drag redraw triggers (mode toggle, presets, reset, add/remove)
  // where a carried-over readout used to pop up with no pointer near a dot.
  // M4-I (F1): a redraw trigger also ENDS any active editing (the plan:
  // the editing guard is removed on redraw).
  const resetReadout = () => {
    if (hoverReadout) hoverReadout.hidden = true;
    readoutVisible = false;
    dragActive = false;
    dragMoved = false;
    pointerInsideReadout = false;
    stopEditing();
  };

  const redraw = () => {
    clear(modeRow);
    clear(editorInner);
    modeRow.append(
      el('div', { class: 'chips fan-mode-toggle' }, toggleModes.map((m) => {
        const supported = modes.includes(m);
        return el('button', {
          class: `chip chip-btn${editor.mode === m ? ' chip-active' : ''}${supported ? '' : ' chip-disabled'}`,
          text: MODE_NAMES[m] ?? m,
          disabled: !supported,
          title: supported ? undefined : 'Fixed speed is not supported on this GPU',
          onClick: () => {
            // M4-C (round-1 fix): a stale hover/drag readout must never
            // survive a mode switch - only the curve branch may re-show it
            // (the old state popped the readout up on returning to Curve
            // with no pointer anywhere near a dot).
            resetReadout();
            editor.mode = m as FanMode;
            redraw();
          },
        });
      })),
    );
    // M4-C: the honest note whenever the Fixed tab is disabled - the chip
    // is visible, but this GPU refuses fixed writes. The note travels with
    // the editor block; the disabled Fixed chip itself stays in the mode
    // row above, visible in every collapse state.
    if (!fixedSupported) {
      editorInner.append(el('p', { class: 'card-note fan-fixed-note', text: 'Fixed speed is not supported on this GPU.' }));
    }

    if (editor.mode === 'auto') {
      // M4-C (round-1 fix, defensive): only the curve branch may re-show
      // the readout - the non-curve branches always start with it cleared.
      resetReadout();
      editorInner.append(
        el('div', { class: 'fan-auto-note', text: 'Auto mode: the driver controls the fan automatically. Apply to switch modes.' }),
      );
    } else if (editor.mode === 'fixed') {
      resetReadout();
      if (!fixedSupported) {
        // M4-C (defensive): the disabled chip cannot be selected, but a
        // modeFromCaps fallback could land here - never offer the slider on
        // a card that cannot write it.
        editorInner.append(
          el('div', { class: 'fan-auto-note', text: 'Fixed speed is not supported on this GPU. The mode toggle cannot enable it.' }),
        );
      } else {
        const range = el('input', {
          type: 'range',
          min: 0,
          max: 100,
          step: 1,
          value: editor.fixedPct,
          oninput: (e: Event) => {
            editor.fixedPct = Number((e.target as HTMLInputElement).value);
            valueNode.textContent = `${editor.fixedPct} %`;
            syncFanEditorDraftState(editor);
          },
        });
        const valueNode = el('span', { class: 'oc-value', text: `${editor.fixedPct} %` });
        editorInner.append(
          el('div', { class: 'fan-fixed-row' }, [range, valueNode]),
          el('p', { class: 'card-note', text: 'Fixed mode: the fan spins at a constant speed. Apply to activate.' }),
        );
      }
    } else {
      // --- curve mode: SVG + overlay dots ---
      const domain = curveDomain(editor.points);
      domainRef = domain;
      const maxRpm = caps.fan.maxRpm;
      card.dataset['fanDomainMin'] = String(domain.minT);
      card.dataset['fanDomainMax'] = String(domain.maxT);

      const stage = el('div', { class: 'fan-stage' }, [
        el('div', { class: 'fan-plot' }, [
          fanCurvePlot(editor.points, maxRpm, true, domain),
          el('div', { class: 'fan-marker', id: 'fan-rpm-marker', hidden: true, tabindex: '0', role: 'img' }, [
            el('span', { class: 'fan-marker-tooltip', 'aria-hidden': 'true' }),
          ]),
          el('div', { class: 'fan-dots' }),
        ]),
        fanAxis(),
      ]);
      const dotsLayer = stage.querySelector<HTMLElement>('.fan-dots') as HTMLElement;

      const renderDots = () => {
        clear(dotsLayer);
        editor.points.forEach((p, idx) => {
          const dot = el('div', {
            class: `fan-dot${idx === editor.selectedIdx ? ' fan-dot-selected' : ''}`,
            dataset: { t: String(p.t), speed: String(p.speedPct), idx: String(idx) },
          });
          dot.style.left = `${tempToX(p.t, domain)}%`;
          dot.style.top = `${100 - p.speedPct}%`;
          // M4-C: hovering a dot shows the readout; the drag keeps it live.
          // M4-I (F1): hovering shows the PLAIN label readout (never the
          // editable popup) and NEVER edits; while a dot is being EDITED
          // the hover-dismiss is disabled (the popup only closes via
          // another dot's click or an outside click).
          dot.addEventListener('pointerover', () => {
            if (editingIdx !== null) return;
            showReadout(idx, false);
          });
          // M4-H (S2 - the vanish guard): the popup is a SIBLING of the
          // dots, so moving from a dot into the popup fires this pointerout
          // with relatedTarget INSIDE the popup - hiding then would kill
          // the popup before a click can land. Hide only when the pointer
          // left for somewhere OUTSIDE the popup (and never mid-drag).
          // M4-I (F1): while EDITING, the pointerout never dismisses (the
          // editable popup stays until another dot click / outside click).
          dot.addEventListener('pointerout', (ev: PointerEvent) => {
            if (dragActive) return;
            if (editingIdx !== null) return;
            if (readoutContains(ev.relatedTarget) || pointerInsideReadout) return;
            hideReadout();
          });
          dot.addEventListener('pointerdown', (ev) => {
            ev.preventDefault();
            // Synthetic events (ui-verify) have no active pointer - the
            // capture is best-effort there.
            try { dot.setPointerCapture(ev.pointerId); } catch { /* no active pointer */ }
            editor.selectedIdx = idx;
            dragActive = true;
            // M4-I (F1): the drag-vs-click discriminator - the movement
            // threshold (~4 px) separates a click from a drag; the start
            // position is captured here.
            dragMoved = false;
            const startX = ev.clientX;
            const startY = ev.clientY;
            // M4-C: a drag shows the readout even without a prior hover
            // (renderDots restores it via readoutVisible).
            readoutVisible = true;
            renderDots();
            const rect = stage.getBoundingClientRect();
            const onMove = (me: PointerEvent) => {
              if (!dragMoved && (Math.abs(me.clientX - startX) > 4 || Math.abs(me.clientY - startY) > 4)) {
                dragMoved = true;
              }
              if (!dragMoved) return; // a stationary pointer is not a drag yet
              const x = ((me.clientX - rect.left) / rect.width) * 100;
              const y = ((me.clientY - rect.top) / rect.height) * 100;
              const t = xToTemp(x, domain);
              const speed = 100 - Math.min(100, Math.max(0, y));
              editor.points = movePoint(editor.points, idx, t, speed);
              redraw(); // renderDots restores the readout via readoutVisible
            };
            const onUp = () => {
              window.removeEventListener('pointermove', onMove);
              window.removeEventListener('pointerup', onUp);
              dragActive = false;
              if (dragMoved) {
                // A real drag: the readout hides on release (the old
                // unconditional hide - now click-aware).
                hideReadout();
                stopEditing();
              } else {
                // M4-I (F1): pointerdown+up with NO movement is a CLICK -
                // it elevates the dot to the EDITABLE popup, which STAYS
                // until another dot is clicked (the popup moves) or a click
                // lands outside (the document-level guard).
                startEditing(idx);
              }
            };
            window.addEventListener('pointermove', onMove);
            window.addEventListener('pointerup', onUp);
          });
          dotsLayer.append(dot);
        });
        // M4-C: the readout sits on top of the dots and is restored on
        // every layer rebuild - during a drag each redraw re-positions it
        // at the moved point.
        // M4-H: the popup is now EDITABLE - a label node + two inputs
        // (Fan % + Temp) with the old box clamps (empty keeps the value;
        // temp clamped to the domain AND between neighbors; speed clamped
        // 0..100; the clamped value reflected back; the dot + readout sync
        // IN PLACE so typing keeps focus). The inputs need
        // pointer-events: auto (CSS) and the vanish guard above keeps the
        // popup alive while the pointer is inside it.
        hoverReadout = el('div', { class: 'fan-dot-readout', hidden: true, dataset: { idx: String(editor.selectedIdx) } }, [
          el('span', { class: 'fan-dot-readout-label' }),
          el('div', { class: 'fan-dot-readout-fields' }, [
            el('label', { class: 'fan-dot-readout-field' }, [
              el('span', { class: 'fan-dot-readout-field-label', text: 'Fan %' }),
              el('input', {
                type: 'number',
                class: 'fan-readout-input',
                dataset: { readoutField: 'speed' },
                min: 0,
                max: 100,
                step: 1,
                oninput: (e: Event) => onEditPoint(Number(hoverReadout?.dataset['idx'] ?? 0), Number((e.target as HTMLInputElement).value), e.target as HTMLInputElement, 'speed'),
              }),
            ]),
            el('label', { class: 'fan-dot-readout-field' }, [
              el('span', { class: 'fan-dot-readout-field-label', text: 'Temp' }),
              el('input', {
                type: 'number',
                class: 'fan-readout-input',
                dataset: { readoutField: 't' },
                min: domain.minT,
                max: domain.maxT,
                step: 1,
                oninput: (e: Event) => onEditPoint(Number(hoverReadout?.dataset['idx'] ?? 0), Number((e.target as HTMLInputElement).value), e.target as HTMLInputElement, 't'),
              }),
            ]),
          ]),
        ]);
        // M4-H (S2): the popup's own pointer state feeds the vanish guard -
        // the dot's pointerout keeps the popup alive while the pointer is
        // over it; the blur rule below only hides when focus leaves BOTH
        // inputs while the pointer is NOT over the popup. M4-I (F1): while
        // EDITING neither the pointer-leave nor the focus-out may hide the
        // popup (it stays until another dot click / an outside click).
        hoverReadout.addEventListener('pointerenter', () => { pointerInsideReadout = true; });
        hoverReadout.addEventListener('pointerleave', () => {
          pointerInsideReadout = false;
          // M4-H review nit 1: the pointer left the popup to empty stage
          // space with nothing focused - hide (an edit keeps the box via
          // the focus rule below; a move onto a dot re-shows it).
          if (dragActive) return;
          if (editingIdx !== null) return;
          if (!hoverReadout || !hoverReadout.contains(document.activeElement)) hideReadout();
        });
        hoverReadout.addEventListener('focusout', (ev: FocusEvent) => {
          if (readoutContains(ev.relatedTarget)) return; // focus moved between the inputs
          if (pointerInsideReadout) return; // the pointer is over the popup - keep it
          if (dragActive) return; // M4-H review nit 2: a dot drag hides the box via blur - keep it live for the drag
          if (editingIdx !== null) return; // M4-I (F1): editing keeps the popup
          hideReadout();
        });
        dotsLayer.append(hoverReadout);
        if (readoutVisible) {
          // M4-I (F1): the restore is EDITING-aware - an active edit keeps
          // the EDITABLE popup on the edited dot; a plain hover (or a drag)
          // shows the label-only readout.
          const restoreIdx = editingIdx !== null ? editingIdx : editor.selectedIdx;
          showReadout(restoreIdx, editingIdx !== null);
        }
      };

      // M4-H (A2): the popup-edit path - the SAME clamp semantics the old
      // per-point boxes had, applied to the popup's two inputs. All math
      // stays in pure/curve.ts (movePoint for the temp clamp-between +
      // speed 0..100 clamp, clampPointCount for the count clamp). The dot +
      // readout sync IN PLACE so typing keeps focus (a full redraw would
      // drop the caret).

      const onEditPoint = (idx: number, raw: number, input: HTMLInputElement, field: 't' | 'speed') => {
        // M4-C (round-2 fix): an EMPTIED box is not a typed value -
        // Number('') === 0 is finite, so the old code instantly moved the
        // point to 0 °C / 0 % (or the between-neighbor clamp), rewrote the
        // box to '0', and a blur without retyping left the point at 0 - a
        // curve mutation the user never intended. Same empty-input policy
        // as the gpuLock editor ('' is rejected for exactly this reason): keep the previous value and leave the box as the
        // user left it.
        if (input.value.trim() === '') return;
        if (!Number.isFinite(raw)) return;
        const cur = editor.points[idx];
        // M4-C (round-1 fix): the EDIT path must clamp to the static
        // 0..100 domain exactly like the drag path does (xToTemp clamps).
        // clampTempBetween only clamps BETWEEN neighbors, so typing 150 / -5
        // into the OUTER points (no neighbor on that side) used to reach the
        // driver table unclamped - the min/max attributes are advisory.
        const t = field === 't' ? Math.min(domain.maxT, Math.max(domain.minT, raw)) : cur.t;
        editor.points = clampPointCount(
          field === 't' ? movePoint(editor.points, idx, t, cur.speedPct) : movePoint(editor.points, idx, cur.t, raw),
          maxPoints,
        );
        editor.selectedIdx = idx;
        syncFanEditorDraftState(editor);
        const moved = editor.points[idx];
        // The clamped value is the honest one - reflect it back into the box.
        if (field === 't' && String(input.value) !== String(moved.t)) input.value = String(moved.t);
        if (field === 'speed' && String(input.value) !== String(moved.speedPct)) input.value = String(moved.speedPct);
        const dot = dotsLayer.querySelector<HTMLElement>(`.fan-dot[data-idx="${idx}"]`);
        if (dot) {
          dot.dataset.t = String(moved.t);
          dot.dataset.speed = String(moved.speedPct);
          dot.style.left = `${tempToX(moved.t, domain)}%`;
          dot.style.top = `${100 - moved.speedPct}%`;
        }
        dotsLayer.querySelectorAll('.fan-dot').forEach((d) => {
          d.classList.toggle('fan-dot-selected', Number((d as HTMLElement).dataset.idx) === idx);
        });
        // M4-I (F1): the in-place sync keeps the popup's CURRENT mode
        // (editable while editing, label-only while hovering).
        if (readoutVisible) showReadout(idx, editingIdx !== null);
      };

      const maxReached = editor.points.length >= maxPoints;

      editorInner.append(
        el('p', { class: 'card-note fan-curve-help', text: 'Hover a point to inspect it; click a point to edit fan speed or temperature.' }),
        stage,
        el('div', { class: 'fan-axis' }, [
          el('span', { text: `${domain.minT} °C` }),
          el('span', { class: 'fan-axis-mid', text: `${Math.round((domain.minT + domain.maxT) / 2)} °C` }),
          el('span', { text: `${domain.maxT} °C` }),
        ]),
        // M4-H (A2): the per-point boxes row (.fan-points-editor) is
        // DELETED - the popup's two inputs replace it. The Add/Remove
        // point action row stays.
        el('div', { class: 'fan-actions' }, [
          el('button', {
            class: 'btn btn-ghost btn-sm',
            text: 'Add point',
            disabled: maxReached,
            title: maxReached ? `Point limit reached (${maxPoints})` : 'Insert a point at the widest gap',
            onClick: () => {
              resetReadout();
              const next = addPointAtMidGap(editor.points, maxPoints);
              if (!next) {
                toast('warn', 'No room for another point', `The curve is at the ${maxPoints}-point limit for this GPU.`);
                return;
              }
              editor.points = next;
              editor.selectedIdx = editor.points.length - 1;
              redraw();
            },
          }),
          el('button', {
            class: 'btn btn-ghost btn-sm',
            text: 'Remove point',
            disabled: editor.points.length <= MIN_CURVE_POINTS,
            onClick: () => {
              resetReadout();
              editor.points = removePoint(editor.points, editor.selectedIdx);
              editor.selectedIdx = Math.max(0, editor.selectedIdx - 1);
              redraw();
            },
          }),
        ]),
        // M4N (D): the FIXED preset chips - the three exact tables from
        // pure/curve.ts, clamped to the device max (fanCurvePresets -
        // no store read, no base derivation).
        el('div', { class: 'chips fan-presets' }, PRESET_DEFS.map((def) =>
          el('button', {
            class: 'chip chip-btn',
            text: def.name,
            onClick: () => {
              resetReadout();
              const presets = fanCurvePresets(maxPoints);
              const preset = presets.find((p) => p.id === def.id);
              if (!preset) return;
              editor.points = clampPointCount(preset.points, maxPoints);
              editor.selectedIdx = editor.points.length - 1;
              redraw();
            },
          }),
        )),
      );
      renderDots();
    }

    // Fan Apply lives in the mode row at the top of the card. The whole
    // fan section collapses from the Tuning heading (owner decision), so
    // this button hides with it while collapsed - the pending draft it
    // would apply is closure state that survives, and the heading dot +
    // mode suffix say so.
    modeRow.append(
      el('div', { class: 'page-actions fan-apply-row' }, [
        el('button', {
          class: 'btn btn-primary',
          text: 'Apply fan settings',
          onClick: () => void applyFan(),
        }),
      ]),
    );
    syncFanEditorDraftState(editor);
  };

  const applyFan = async () => {
    const live = ctx.store.get();
    const deviceId = live.deviceId;
    const caps = live.caps;
    if (deviceId === null || !caps) return;
    const selectedDevice = live.devices.find((device) => device.id === deviceId) ?? null;
    const settings = buildFanSettings(editor.mode, editor.points, editor.fixedPct);
    if (!validateSettingsPayload(settings)) {
      toast('error', 'Apply aborted', 'The settings payload failed validation - this is a bug.');
      return;
    }
    // M17 (B50-class): on OC-locked devices there is no waiver to accept -
    // skip the gate (the driver's own per-control answer on the fan writes
    // decides; the waiver dialog would only dead-end with UNSUPPORTED_FEATURE).
    const waiverRequired = caps.overclockingSupported !== false;
    const decision = await ensureWaiver(deviceId, caps.waiverAccepted, caps.deviceName || 'this GPU', waiverRequired, selectedDevice);
    if (decision === 'cancelled') {
      toast('info', 'Apply cancelled', 'The warranty waiver must be accepted before changing fan settings.');
      return;
    }
    // M4-A: an in-page acceptance patches the store caps IMMEDIATELY (not
    // only post-apply) - the dashboard's waiver health row flips green on
    // the next caps-change re-render, and stays green even if the apply
    // below then fails/throws.
    {
      const cur = ctx.store.get();
      if (cur.caps && cur.caps.waiverAccepted !== true) {
        ctx.store.set({ caps: { ...cur.caps, waiverAccepted: true } });
      }
    }
    try {
      const { result, state: fresh } = await api.applySettings(deviceId, settings, gpuApplyTargetOptions(selectedDevice));
      // M3-C review F2: only store a NON-NULL fresh state - a refusal
      // envelope's null state must never null out the store's device state.
      // M24: note the fan signature BEFORE the store.set - Store.set
      // dispatches subscribers SYNCHRONOUSLY (router.ts), so the tuning
      // page's onUpdate runs INSIDE the set; the note must precede it or
      // the user's OWN apply would find a stale signature and re-render
      // the editor once per apply.
      if (fresh) {
        noteFanApplied(fresh);
        ctx.store.set({ state: fresh });
      }
      // M3-A: record the outcome for the dashboard "OC working" health row.
      const failedFan = Object.entries(result.perControl)
        .filter(([, per]) => !per.ok)
        .map(([k, per]) => `${k}: ${per.message ?? per.errorCode ?? 'failed'}`)
        .join('; ');
      ctx.store.set({ lastApply: { ok: result.ok, at: Date.now(), detail: result.ok ? 'Fan settings applied' : failedFan } });
      const shownFailures = new Set<string>();
      for (const [key, per] of Object.entries(result.perControl)) {
        if (per.ok) toast('success', `${key === 'fanMode' ? 'Fan mode' : 'Fan curve'} applied`, '');
        // F3 instant: refusals carry the composed actionable message; hard
        // errors keep the errorCode mapping (M17d item 0b: the shared
        // applyFailureText preference - same as the OC page).
        else {
          const text = applyFailureText(per, key);
          if (!shownFailures.has(text)) {
            shownFailures.add(text);
            toast('error', 'Fan apply failed', text);
          }
        }
      }
      // M4-A G2 mirror (the OC page's !result.ok branch): a failed apply can
      // mean the DRIVER lost the waiver (waiver-not-set) - re-fetch the caps
      // so the store flag flips back to unaccepted and the NEXT apply
      // re-shows the waiver dialog (previously the stale accepted flag made
      // every subsequent apply fail WITHOUT a prompt). Never force-accept
      // the store flag on a failed apply.
      if (result.ok) {
        waiverRetryCount = 0;
        // The applied draft becomes the new baseline: the heading pending
        // dot clears until the next edit (a failed apply keeps it lit).
        fanEditorBaseSignature = fanEditorDraftSignature;
        syncFanEditorDraftState(editor);
        ctx.store.set({ caps: { ...caps, waiverAccepted: true } });
      } else {
        const freshCaps = await api.getCapabilities(deviceId);
        ctx.store.set({ caps: freshCaps });
        // M4-B: a waiver-not-set failure must not dead-end the first
        // apply with a confusing error - re-prompt the waiver dialog
        // AUTOMATICALLY (the store flag was just refreshed, so the dialog
        // shows) and retry ONCE. Never a loop; the counter resets on the
        // next success.
        if (waiverRetryCount === 0
          && Object.values(result.perControl).some((p) => p?.errorCode === 'waiver-not-set')) {
          waiverRetryCount += 1;
          const live2 = ctx.store.get();
          const decision = await ensureWaiver(deviceId, live2.caps?.waiverAccepted === true, live2.caps?.deviceName || 'this GPU', live2.caps?.overclockingSupported !== false, selectedDevice);
          if (decision === 'accepted') {
            // Patch the store caps BEFORE the retry - the retry re-enters
            // the pre-apply waiver gate, which reads the store flag; without
            // the patch it would re-show the dialog (just accepted - no
            // second prompt).
            const cur3 = ctx.store.get();
            if (cur3.caps && cur3.caps.waiverAccepted !== true) {
              ctx.store.set({ caps: { ...cur3.caps, waiverAccepted: true } });
            }
            return applyFan();
          }
        }
      }
    } catch (err) {
      ctx.store.set({ lastApply: { ok: false, at: Date.now(), detail: err instanceof Error ? err.message : String(err) } });
      toast('error', 'Apply failed', err instanceof Error ? err.message : String(err));
    }
  };

  redraw();
}
