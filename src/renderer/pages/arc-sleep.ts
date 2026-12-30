import { el, clear } from '../dom.ts';
import { api } from '../ipc.ts';
import type { Page } from '../router.ts';
import type { ArcSleepSettings, ArcSleepSnapshot } from '../types.ts';
import { clampFrameLimitValue, frameLimitRange } from '../pure/graphics.ts';
import { pageVisitIsAlive } from '../pure/page-visit.ts';
import { pageHero } from '../components/page-hero.ts';
import { collapsibleSectionBody, collapsibleSectionToggleButton, setCollapsibleSectionCollapsed } from '../components/collapsible-section.ts';
import { CARD_COLLAPSE_REGISTRY, readCardCollapsed, writeCardCollapsed } from '../pure/card-collapse.ts';

const defaults: ArcSleepSettings = { idleEnabled: false, idleAfterSeconds: 300, idleFps: 30, adaptiveEnabled: false, adaptiveMinFps: 60, adaptiveMaxFps: 144, adaptiveTargetLoadPct: 85 };
// Serialize saves across visits. A visit may stop waiting, but never cancels an accepted save.
let saveQueue: Promise<void> = Promise.resolve();
let latestAcceptedSettings: ArcSleepSettings | null = null;
let generation = 0;
let timer: number | undefined;
let updateSelectedDeviceControls: ((container: HTMLElement, ctx: Parameters<NonNullable<Page['onUpdate']>>[1]) => void) | null = null;
const IPC_TIMEOUT_MS = 5000;
const withTimeout = <T>(request: Promise<T>, label: string): Promise<T> => {
  let timeout: number | undefined;
  return Promise.race([
    request,
    new Promise<T>((_, reject) => { timeout = window.setTimeout(() => reject(new Error(`${label} timed out`)), IPC_TIMEOUT_MS); }),
  ]).finally(() => { if (timeout !== undefined) window.clearTimeout(timeout); });
};
const bounded = (value: unknown, min: number, max: number, fallback: number): number => typeof value === 'number' && Number.isFinite(value) ? Math.max(min, Math.min(max, Math.round(value))) : fallback;
/** Write live-region text only on a real change so polls do not re-announce it. */
const setLiveText = (node: HTMLElement, text: string): void => { if (node.textContent !== text) node.textContent = text; };

const ELEVATION_REQUIRED_STATUS =
  'Arc Power needs administrator access to manage Arc Sleep and the Base FPS Cap. Restart Arc Power as administrator.';
const BASE_ONLY_STATUS = 'Base FPS Cap is active. Idle Cap and Load Adaptive are off.';
const RETRY_HINT = 'Save policies or Apply the Base FPS Cap to retry.';

type ArcSleepRoute = 'rtss' | 'igcl';

/** Effective limiter route; a protected/paused journal route wins over activeLimiter. */
function arcSleepRouteOf(state: ArcSleepSnapshot | null | undefined): ArcSleepRoute | null {
  if (!state) return null;
  const protectedSource = state.protectedLimiter?.source;
  if (protectedSource === 'rtss' || protectedSource === 'igcl') return protectedSource;
  if (state.limiterRoute === 'rtss' || state.limiterRoute === 'igcl') return state.limiterRoute;
  if (state.activeLimiter === 'rtss' || state.activeLimiter === 'igcl') return state.activeLimiter;
  return null;
}

function arcSleepRouteLabel(route: ArcSleepRoute | null): string {
  return route === 'rtss' ? 'RTSS' : route === 'igcl' ? 'IGCL' : 'FPS limiter';
}

function arcSleepFrameScope(state: ArcSleepSnapshot | null): string {
  const label = arcSleepRouteLabel(arcSleepRouteOf(state));
  return label === 'FPS limiter' ? 'frame limit' : label + ' frame limit';
}

/** The protected device identity; RTSS is global and has no device scope. */
function arcSleepProtectedDevice(state: ArcSleepSnapshot | null): string | null {
  if (!state || arcSleepRouteOf(state) === 'rtss') return null;
  const limiter = state.protectedLimiter;
  return limiter?.deviceName
    || state.limiterDeviceName
    || limiter?.deviceKey
    || state.limiterDeviceKey
    || null;
}

function arcSleepExternalChangeMessage(state: ArcSleepSnapshot): string {
  const device = arcSleepProtectedDevice(state);
  return 'The ' + arcSleepFrameScope(state) + ' changed outside Arc Power'
    + (device ? ' (' + device + ')' : '')
    + '; Arc Sleep paused; the saved recovery journal is protected. Apply the Base FPS Cap or Resume to reclaim control.';
}

function arcSleepRecoveryMessage(state: ArcSleepSnapshot): string {
  const message = typeof state.message === 'string' && state.message.trim().length > 0
    ? state.message.trim()
    : 'Arc Sleep is recovering the previous frame limit; the recovery journal is protected.';
  if (/save policies|apply the base/i.test(message)) return message;
  return (message.endsWith('.') ? message : message + '.') + ' ' + RETRY_HINT;
}

function arcSleepBaseCapPausedCopy(state: ArcSleepSnapshot): string | null {
  const scope = arcSleepProtectedDevice(state);
  const device = scope ? ' on ' + scope : '';
  if (state.status === 'external-change') {
    return 'The ' + arcSleepFrameScope(state) + ' is paused' + device
      + '; the recovery journal is protected. Resume Arc Sleep to reclaim control.';
  }
  if (state.status === 'recovery-pending') {
    return 'Recovery is pending for the ' + arcSleepFrameScope(state) + device
      + '; the recovery journal is protected. Apply the Base FPS Cap or Save policies to retry.';
  }
  if (state.status === 'elevation-required' && state.limiterPaused !== false) {
    return 'Administrator access is required. Restart Arc Power as administrator, or Apply the Base FPS Cap to retry.';
  }
  return null;
}

function arcSleepStatusLabel(state: ArcSleepSnapshot, settings: ArcSleepSettings): string {
  const idleEnabled = state.idleEnabled === true || state.policy === 'idle'
    || (state.idleEnabled === undefined && state.policy === null && settings.idleEnabled === true);
  const adaptiveEnabled = state.adaptiveEnabled === true || state.policy === 'adaptive'
    || (state.adaptiveEnabled === undefined && state.policy === null && settings.adaptiveEnabled === true);
  const baseEnabled = state.baseCapEnabled === true
    || (state.baseCapEnabled === undefined && state.baseFrameLimit?.enabled === true);
  switch (state.status) {
    case 'disabled':
      return baseEnabled && !idleEnabled && !adaptiveEnabled ? BASE_ONLY_STATUS : 'Arc Sleep is disabled.';
    case 'ready':
      return baseEnabled && !idleEnabled && !adaptiveEnabled
        ? BASE_ONLY_STATUS
        : 'Ready for input inactivity or GPU load changes.';
    case 'idle':
      return 'Idle Cap is active.';
    case 'adaptive':
      return 'Load Adaptive is active.';
    case 'rtss-unavailable':
      return state.message || 'The RTSS frame limiter is unavailable. Install or start RTSS, or use the selected GPU limiter.';
    case 'limiter-unavailable':
      return state.message || 'RTSS and the selected GPU driver frame limiter are unavailable. Check RTSS and the GPU driver, then save policies or apply the Base FPS Cap to retry.';
    case 'igcl-static-only':
      return state.message || 'IGCL can store a Base FPS Cap, but this driver does not report live changes for running games.';
    case 'elevation-required':
      return typeof state.message === 'string' && /administrator|elevat/i.test(state.message)
        ? state.message
        : ELEVATION_REQUIRED_STATUS;
    case 'external-change':
      return arcSleepExternalChangeMessage(state);
    case 'recovery-pending':
      return arcSleepRecoveryMessage(state);
    case 'error':
      return state.message || 'Arc Sleep encountered an error. Check the FPS limiter, then save policies or apply the Base FPS Cap to retry.';
    default:
      return 'Arc Sleep status is unavailable.';
  }
}

export const arcSleepPage: Page = {
  id: 'arc-sleep',
  render(container, ctx): void {
    clear(container);
    const visit = ++generation;
    const alive = (): boolean => pageVisitIsAlive(visit, generation, container.isConnected);
    let settings = { ...defaults };
    let revision = 0;
    let snapshotRevision = 0;
    const saveState = el('span', { class: 'chip', text: 'Loading...', dataset: { arcSleepSaveState: '' }, role: 'status' });
    const status = el('p', { class: 'arc-sleep-status', text: 'Loading runtime status...', dataset: { arcSleepStatus: '' }, role: 'status' });
    const rtss = el('strong', { text: 'Checking...' });
    const base = el('strong', { text: '-' });
    const effective = el('strong', { text: '-' });
    // Static live readings update every poll; keep them out of the live-region stream.
    const diagnostics = el('p', { class: 'arc-sleep-diagnostics', text: 'Waiting for live GPU readings...', dataset: { arcSleepDiagnostics: '' }, 'aria-live': 'off' });
    const baseCapStatus = el('p', { class: 'arc-sleep-panel-note', text: 'Checking FPS limiter support...', dataset: { arcSleepBaseCapStatus: '' }, role: 'status' });
    const toggle = (label: string): HTMLInputElement => el('input', { type: 'checkbox', class: 'arc-sleep-toggle', role: 'switch', 'aria-label': label });
    const number = (label: string, min: number, max: number, value: number): HTMLInputElement => el('input', { type: 'number', class: 'arc-sleep-number', min, max, step: 1, value, 'aria-label': label });
    const idle = toggle('Enable Idle Cap');
    const adaptive = toggle('Enable Load Adaptive');
    const delay = number('Idle after seconds', 60, 3600, 300);
    const idleFps = number('Idle frame cap', 15, 120, 30);
    const min = number('Adaptive minimum FPS', 30, 240, 60);
    const max = number('Adaptive maximum FPS', 31, 500, 144);
    const target = number('Target GPU load percent', 50, 99, 85);
    const selectedDevice = (state: ReturnType<typeof ctx.store.get>) => state.devices.find(device => device.id === state.deviceId);
    const deviceSignature = (state: ReturnType<typeof ctx.store.get>): string => {
      const device = selectedDevice(state);
      return JSON.stringify([state.deviceId, device?.deviceKey ?? null, device?.synthetic === true, device?.backendKind ?? null]);
    };
    const controls = [idle, adaptive, delay, idleFps, min, max, target];
    const field = (label: string, input: HTMLInputElement, unit: string): HTMLElement => el('label', { class: 'arc-sleep-field' }, [el('span', { text: label }), el('span', { class: 'arc-sleep-input-wrap' }, [input, el('span', { text: unit, 'aria-hidden': 'true' })])]);
    const panel = (id: 'arcSleepIdleCap' | 'arcSleepLoadAdaptive', title: string, subtitle: string, input: HTMLInputElement, fields: HTMLElement[], note: string): HTMLElement => {
      let collapsed = readCardCollapsed(id);
      const bodyId = CARD_COLLAPSE_REGISTRY[id].bodyId;
      const switchRow = el('label', { class: 'arc-sleep-field arc-sleep-panel-enable' }, [el('span', { text: 'Enabled' }), input]);
      const body = collapsibleSectionBody({
        id: bodyId,
        className: `arc-sleep-panel-body collapsible-card-body${collapsed ? ' is-hidden' : ''}`,
        hidden: collapsed,
        children: [
          switchRow,
          el('div', { class: 'arc-sleep-fields' }, fields),
          el('p', { class: 'arc-sleep-panel-note', text: note }),
        ],
      });
      let toggle: HTMLButtonElement;
      toggle = collapsibleSectionToggleButton({
        name: title,
        controlsId: bodyId,
        collapsed,
        toggleClass: 'arc-sleep-panel-toggle',
        headingCopyClass: 'arc-sleep-panel-heading-copy',
        chevronClass: 'arc-sleep-panel-chevron',
        title: { text: title, className: 'card-title' },
        trailing: { text: subtitle, className: 'card-note' },
        onToggle: () => {
          const next = !collapsed;
          collapsed = next;
          setCollapsibleSectionCollapsed(body, toggle, title, next, {
            mode: 'animated',
            animate: true,
            hiddenAtRest: true,
            persist: () => writeCardCollapsed(id, next),
          });
        },
      });
      return el('section', { class: 'card arc-sleep-panel collapsible-card' }, [
        el('div', { class: 'arc-sleep-panel-heading collapsible-section-heading collapsible-card-heading' }, [toggle]),
        body,
      ]);
    };
    const footer = el('div', { class: 'arc-sleep-footer' });
    const updateFooter = (state: ReturnType<typeof ctx.store.get>): void => {
      const selected = selectedDevice(state);
      clear(footer);
      if (!selected || selected.synthetic || selected.backendKind === 'os') {
        footer.append(el('p', { class: 'card-note', text: !selected
          ? 'RTSS is preferred when available. The fallback uses the selected Intel GPU driver and needs a supported physical adapter.'
          : 'RTSS is preferred when available. The selected synthetic or OS GPU cannot use the Intel driver fallback.' }));
      } else {
        footer.append(el('p', { class: 'card-note', text: 'Arc Sleep prefers RTSS. The RTSS global frame limiter is application-wide. If RTSS is unavailable, IGCL applies the cap to the selected GPU\'s adapter-wide 3D profile, which can affect other games on that adapter. The Base FPS Cap is shared with Graphics.' }));
      }
    };
    let latestSnapshot: ArcSleepSnapshot | null = null;
    let syncBaseCapState: (() => void) | null = null;
    let baseCapGeneration = 0;
    let baseCapPanel: HTMLElement;
    const selectedState = ctx.store.get();
    let currentDeviceSignature = deviceSignature(selectedState);
    baseCapPanel = buildBaseCapPanel(selectedDevice(selectedState), currentDeviceSignature);
    const panels = el('div', { class: 'arc-sleep-panels' }, [
      panel('arcSleepIdleCap', 'Idle Cap', 'Save power during input inactivity.', idle, [field('Inactive for', delay, 'sec'), field('Cap at', idleFps, 'FPS')], 'Uses Windows keyboard and mouse input inactivity across your session. Controller input does not reset idle, and character or camera movement is not detected. Keyboard or mouse input resumes your normal cap on the next policy tick. Idle Cap takes priority over Load Adaptive.'),
      panel('arcSleepLoadAdaptive', 'Load Adaptive', 'Adjust the frame cap to your GPU workload.', adaptive, [field('Minimum', min, 'FPS'), field('Maximum', max, 'FPS'), field('Target GPU load', target, '%')], 'Uses fresh utilization from the selected GPU. The cap holds near your target, adjusts gradually nearby and faster farther away, and releases if telemetry is unavailable for five seconds.'),
      baseCapPanel,
    ]);
    const runtimeRetry = el('button', {
      type: 'button',
      class: 'btn btn-secondary btn-sm arc-sleep-retry',
      text: 'Save policies to retry',
      title: 'Save the current Arc Sleep policies again so the controller can retry recovery.',
      hidden: true,
      dataset: { arcSleepRetry: '' },
    });
    runtimeRetry.addEventListener('click', () => { if (alive()) save(); });
    const runtimeActions = el('div', {
      class: 'arc-sleep-runtime-actions',
      hidden: true,
      dataset: { arcSleepRuntimeActions: '' },
    }, [runtimeRetry]);
    let runtimeCollapsed = readCardCollapsed('arcSleepRuntime');
    const runtimeBodyId = CARD_COLLAPSE_REGISTRY.arcSleepRuntime.bodyId;
    const runtimeBody = collapsibleSectionBody({
      id: runtimeBodyId,
      className: `arc-sleep-runtime-body collapsible-card-body${runtimeCollapsed ? ' is-hidden' : ''}`,
      hidden: runtimeCollapsed,
      children: [
        el('div', { class: 'arc-sleep-summary', dataset: { arcSleepCaps: '' } }, [el('div', {}, [el('span', { text: 'FPS limiter' }), rtss]), el('div', {}, [el('span', { text: 'Base cap' }), base]), el('div', {}, [el('span', { text: 'Effective cap' }), effective])]),
        status,
        diagnostics,
        runtimeActions,
      ],
    });
    let runtimeToggle: HTMLButtonElement;
    runtimeToggle = collapsibleSectionToggleButton({
      name: 'Runtime summary',
      controlsId: runtimeBodyId,
      collapsed: runtimeCollapsed,
      toggleClass: 'arc-sleep-runtime-toggle',
      headingCopyClass: 'arc-sleep-runtime-heading-copy',
      chevronClass: 'arc-sleep-runtime-chevron',
      title: { text: 'Runtime summary', className: 'card-title' },
      onToggle: () => {
        const next = !runtimeCollapsed;
        runtimeCollapsed = next;
        setCollapsibleSectionCollapsed(runtimeBody, runtimeToggle, 'Runtime summary', next, {
          mode: 'animated',
          animate: true,
          hiddenAtRest: true,
          persist: () => writeCardCollapsed('arcSleepRuntime', next),
        });
      },
    });
    const runtimeCard = el('section', { class: 'card arc-sleep-runtime collapsible-card' }, [
      el('div', { class: 'arc-sleep-runtime-heading collapsible-section-heading collapsible-card-heading' }, [runtimeToggle]),
      runtimeBody,
    ]);
    updateFooter(selectedState);
    container.append(el('div', { class: 'arc-sleep-page', dataset: { control: 'arcSleep' } }, [
      pageHero({
        heroTag: 'section',
        heroClass: 'arc-sleep-hero',
        kickerClass: 'arc-sleep-eyebrow',
        kicker: 'SMART FRAME CONTROL',
        title: 'Arc Sleep',
        subtitle: 'Ease the frame cap when you step away. Balance GPU load while you play.',
        sideClass: 'arc-page-hero-side',
        side: saveState,
      }),
      runtimeCard,
      panels,
      footer,
    ]));
    updateSelectedDeviceControls = (updateContainer, updateCtx): void => {
      if (!alive() || updateContainer !== container) return;
      const state = updateCtx.store.get();
      const signature = deviceSignature(state);
      if (signature === currentDeviceSignature) return;
      currentDeviceSignature = signature;
      const nextPanel = buildBaseCapPanel(selectedDevice(state), signature);
      baseCapPanel.replaceWith(nextPanel);
      baseCapPanel = nextPanel;
      updateFooter(state);
    };
    function buildBaseCapPanel(selected: ReturnType<typeof selectedDevice>, selectedSignature: string): HTMLElement {
      const requestGeneration = ++baseCapGeneration;
      const isCurrent = (): boolean => alive()
        && requestGeneration === baseCapGeneration
        && deviceSignature(ctx.store.get()) === selectedSignature;
      const eligible = !!selected && !selected.synthetic && selected.backendKind !== 'os' && Number.isInteger(selected.id);
      const enabled = toggle('Enable Base FPS Cap');
      enabled.classList.remove('arc-sleep-toggle');
      enabled.classList.add('arc-sleep-base-toggle');
      const value = el('input', { type: 'range', class: 'graphics-slider', min: 30, max: 300, step: 1, value: 60, disabled: true, 'aria-label': 'Base FPS Cap value' });
      const valueText = el('span', { class: 'graphics-fps-value', text: '- FPS', 'aria-live': 'polite' });
      const apply = el('button', { class: 'btn btn-primary btn-sm arc-sleep-base-apply', text: 'Apply Base Cap', disabled: true });
      const retry = el('button', { class: 'btn btn-secondary btn-sm', text: 'Retry check', hidden: true });
      let range = { min: 30, max: 300, step: 1, default: 60 };
      let original = { enabled: false, value: 60 };
      let supported = false;
      let applyingBaseCap = false;
      let sourceDescription = '';
      let pausedBaseCopyShowing = false;
      const dirty = (): boolean => enabled.checked !== original.enabled || Number(value.value) !== original.value;
      const needsReapply = (): boolean => {
        const snapshot = latestSnapshot;
        return snapshot?.status === 'external-change'
          || snapshot?.status === 'recovery-pending'
          || (snapshot?.status === 'elevation-required' && snapshot.limiterPaused !== false);
      };
      const updateBaseCapUi = (): void => {
        enabled.disabled = !supported || applyingBaseCap;
        // A2/A-D2: only the in-flight apply is a busy control. A merely
        // unsupported toggle stays `default` - the old CSS put a wait cursor
        // on every disabled switch, which read as a probe in flight.
        enabled.classList.toggle('is-loading', applyingBaseCap);
        value.disabled = !supported || applyingBaseCap || !enabled.checked;
        valueText.textContent = `${Number(value.value)} FPS`;
        const resume = latestSnapshot?.status === 'external-change';
        const offerReapply = dirty() || needsReapply();
        apply.textContent = resume ? 'Resume Arc Sleep' : 'Apply Base Cap';
        apply.disabled = !supported || applyingBaseCap || !offerReapply;
        apply.hidden = !supported || !offerReapply;
      };
      const paintBaseCapDescription = (forceSource = false): void => {
        if (applyingBaseCap || !supported) return;
        const pausedCopy = latestSnapshot ? arcSleepBaseCapPausedCopy(latestSnapshot) : null;
        if (pausedCopy) {
          setLiveText(baseCapStatus, pausedCopy);
          pausedBaseCopyShowing = true;
          return;
        }
        if (pausedBaseCopyShowing || forceSource) {
          setLiveText(baseCapStatus, sourceDescription);
          pausedBaseCopyShowing = false;
        }
      };
      syncBaseCapState = () => { paintBaseCapDescription(); updateBaseCapUi(); };
      enabled.addEventListener('change', updateBaseCapUi);
      value.addEventListener('input', updateBaseCapUi);
      apply.addEventListener('click', () => {
        if (!eligible || !supported || applyingBaseCap || !isCurrent()) return;
        const deviceId = selected.id;
        const next = { enabled: enabled.checked, value: clampFrameLimitValue(Number(value.value), range) };
        const resume = latestSnapshot?.status === 'external-change';
        applyingBaseCap = true;
        updateBaseCapUi();
        baseCapStatus.textContent = resume ? 'Resuming Arc Sleep...' : 'Applying Base FPS Cap...';
        const pendingMessageTimer = window.setTimeout(() => {
          if (isCurrent() && applyingBaseCap) baseCapStatus.textContent = resume ? 'Still resuming Arc Sleep...' : 'Still applying Base FPS Cap...';
        }, IPC_TIMEOUT_MS);
        void api.graphicsApply(deviceId, { frameLimit: next }, selected.deviceKey ?? undefined).then(async result => {
          window.clearTimeout(pendingMessageTimer);
          if (!isCurrent()) return;
          const outcome = result.perControl.frameLimit;
          if (!outcome?.ok) {
            baseCapStatus.textContent = `${resume ? 'Resume' : 'Apply'} failed: ${outcome?.message || 'The FPS cap was not applied.'}`;
            return;
          }
          const applied = result.graphicsState?.values.frameLimit ?? next;
          original = { enabled: applied.enabled, value: clampFrameLimitValue(applied.value, range) };
          enabled.checked = original.enabled;
          value.value = String(original.value);
          pausedBaseCopyShowing = false;
          baseCapStatus.textContent = resume ? 'Arc Sleep resumed control.' : 'Base FPS Cap applied. Graphics uses this same cap.';
          updateBaseCapUi();
          await refresh();
        }).catch(error => {
          window.clearTimeout(pendingMessageTimer);
          if (!isCurrent()) return;
          baseCapStatus.textContent = `${resume ? 'Resume' : 'Apply'} failed: ${error instanceof Error ? error.message : String(error)}`;
        }).finally(() => {
          if (!isCurrent()) return;
          applyingBaseCap = false;
          updateBaseCapUi();
        });
      });
      retry.addEventListener('click', () => { if (isCurrent()) void loadGraphicsState(); });
      const gpuContext = el('span', {
        class: 'arc-sleep-cap-device',
        text: selected ? selected.name : 'No GPU selected',
        title: selected?.name || 'No GPU selected',
      });
      const capToggle = el('label', { class: 'arc-sleep-cap-enable' }, [
        enabled,
        el('span', { text: 'Enabled' }),
      ]);
      const sliderHead = el('div', { class: 'arc-sleep-cap-slider-head' }, [
        el('span', { class: 'arc-sleep-cap-slider-label', text: 'Frame rate limit' }),
        valueText,
      ]);
      const sliderTrack = el('div', { class: 'arc-sleep-cap-slider' }, [value]);
      const rangeMin = el('span', { text: `${range.min} FPS` });
      const rangeMax = el('span', { text: `${range.max} FPS` });
      const fields = el('div', { class: 'arc-sleep-cap-control' }, [sliderHead, sliderTrack, el('div', { class: 'arc-sleep-cap-range' }, [rangeMin, rangeMax])]);
      let collapsed = readCardCollapsed('arcSleepBaseCap');
      const bodyId = CARD_COLLAPSE_REGISTRY.arcSleepBaseCap.bodyId;
      const baseCapBody = collapsibleSectionBody({
        id: bodyId,
        className: `arc-sleep-base-cap-body collapsible-card-body${collapsed ? ' is-hidden' : ''}`,
        hidden: collapsed,
        children: [
          capToggle,
          fields,
          el('div', { class: 'arc-sleep-cap-bottom' }, [
            baseCapStatus,
            el('div', { class: 'arc-sleep-base-cap-actions' }, [retry, apply]),
          ]),
        ],
      });
      let collapseToggle: HTMLButtonElement;
      collapseToggle = collapsibleSectionToggleButton({
        name: 'Base FPS Cap',
        controlsId: bodyId,
        collapsed,
        toggleClass: 'arc-sleep-cap-toggle',
        headingCopyClass: 'arc-sleep-cap-title arc-sleep-cap-heading-copy',
        chevronClass: 'arc-sleep-cap-chevron',
        title: { text: 'Base FPS Cap', className: 'card-title' },
        trailing: { text: 'Set the normal frame cap shared with Graphics. Arc Sleep temporarily adjusts the active cap while its policies are active.', className: 'card-note' },
        onToggle: () => {
          const next = !collapsed;
          collapsed = next;
          setCollapsibleSectionCollapsed(baseCapBody, collapseToggle, 'Base FPS Cap', next, {
            mode: 'animated',
            animate: true,
            hiddenAtRest: true,
            persist: () => writeCardCollapsed('arcSleepBaseCap', next),
          });
        },
      });
      const panel = el('section', { class: 'card arc-sleep-panel arc-sleep-base-cap collapsible-card', dataset: { arcSleepBaseCap: '' } }, [
        el('div', { class: 'arc-sleep-cap-heading collapsible-section-heading collapsible-card-heading' }, [collapseToggle, gpuContext]),
        baseCapBody,
      ]);
      if (!eligible) {
        enabled.disabled = true;
        value.disabled = true;
        apply.disabled = true;
        apply.hidden = true;
        baseCapStatus.textContent = !selected ? 'Select a supported GPU to configure the base FPS cap. Arc Sleep remains available without one.' : 'The selected synthetic or OS GPU does not support the Graphics base FPS cap.';
        return panel;
      }
      baseCapStatus.textContent = 'Checking FPS limiter support...';
      enabled.disabled = true;
      apply.hidden = true;
      const loadGraphicsState = async (): Promise<void> => {
        retry.hidden = true;
        retry.disabled = true;
        enabled.disabled = true;
        baseCapStatus.textContent = 'Checking FPS limiter support...';
        try {
          const graphicsState = await withTimeout(api.arcSleepBaseCapGet(selected.id, selected.deviceKey ?? undefined), 'FPS limiter check');
          if (!isCurrent()) return;
          if (!graphicsState.supported.frameLimit) {
            baseCapStatus.textContent = 'The selected GPU does not support the Graphics FPS limiter.';
            return;
          }
          supported = true;
          range = frameLimitRange(graphicsState);
          const current = graphicsState.values.frameLimit ?? { enabled: false, value: range.default };
          original = { enabled: current.enabled, value: clampFrameLimitValue(current.value, range) };
          enabled.checked = original.enabled;
          rangeMin.textContent = `${range.min} FPS`;
          rangeMax.textContent = `${range.max} FPS`;
          value.min = String(range.min);
          value.max = String(range.max);
          value.step = String(range.step);
          value.value = String(original.value);
          sourceDescription = graphicsState.frameLimitSource === 'rtss'
            ? 'Uses RTSS when available, with the selected GPU\'s IGCL limiter as fallback.'
            : graphicsState.frameLimitLiveChange === true
              ? 'Uses the selected GPU\'s adapter-wide IGCL frame limit. This driver reports live changes, so Arc Sleep can adjust it while a game runs.'
              : 'Uses the selected GPU\'s adapter-wide IGCL frame limit. This driver does not report LIVE_CHANGE. The saved cap may apply to newly started games, while Arc Sleep dynamic changes stay inactive.';
          pausedBaseCopyShowing = false;
          paintBaseCapDescription(true);
          updateBaseCapUi();
        } catch (error) {
          if (!isCurrent()) return;
          supported = false;
          enabled.disabled = true;
          value.disabled = true;
          apply.disabled = true;
          baseCapStatus.textContent = `FPS limiter status unavailable: ${error instanceof Error ? error.message : String(error)}`;
          retry.hidden = false;
        } finally {
          if (isCurrent()) retry.disabled = false;
        }
      };
      void loadGraphicsState();
      return panel;
    }
    const paintSettings = (): void => { idle.checked = settings.idleEnabled; adaptive.checked = settings.adaptiveEnabled; delay.value = String(settings.idleAfterSeconds); idleFps.value = String(settings.idleFps); min.value = String(settings.adaptiveMinFps); max.value = String(settings.adaptiveMaxFps); target.value = String(settings.adaptiveTargetLoadPct); };
    const refresh = async (): Promise<void> => {
      const request = ++snapshotRevision;
      let state: ArcSleepSnapshot | null = null;
      let failure: string | null = null;
      try { state = await withTimeout(api.arcSleepStateGet(), 'Runtime status check'); }
      catch (error) { failure = error instanceof Error ? error.message : String(error); }
      if (!alive() || request !== snapshotRevision) return;
      latestSnapshot = state;
      const route = arcSleepRouteOf(state);
      const routeLabel = arcSleepRouteLabel(route);
      const protectedDevice = arcSleepProtectedDevice(state);
      const controlPaused = state?.status === 'external-change' || state?.status === 'recovery-pending'
        || state?.journalProtected === true
        || (state?.limiterPaused === true && state?.status !== 'elevation-required');
      rtss.textContent = !state ? 'Unavailable'
        : controlPaused ? (route ? routeLabel + ' · Paused' : 'Paused')
        : route === 'rtss' ? (state.rtssAvailable || state.limiterRoute === 'rtss' ? 'RTSS' : 'Unavailable')
        : route === 'igcl' ? 'IGCL'
        : 'Unavailable';
      rtss.title = !state ? 'No frame limiter available'
        : controlPaused
          ? routeLabel + ' frame limiter paused; the recovery journal is protected'
            + (protectedDevice ? ' (' + protectedDevice + ')' : '')
            + '. Apply the Base FPS Cap or Resume to reclaim control.'
          : route === 'igcl'
            ? (state.limiterDeviceName || 'Selected Intel GPU driver')
              + (state.limiterDeviceKey ? ' (' + state.limiterDeviceKey + ')' : '')
            : route === 'rtss' ? 'RTSS global frame limiter' : 'No frame limiter available';
      const cap = (value: number | null): string => value == null ? 'Off' : `${value} FPS`;
      base.textContent = !state
        || (state.baseCapEnabled !== true && state.activeLimiter == null && state.baseFrameLimit == null)
        ? 'Unavailable' : cap(state.baseCapFps);
      effective.textContent = controlPaused ? 'Paused'
        : !state || (state.activeLimiter == null && state.limiterRoute == null)
          ? 'Unavailable'
          : state.effectiveCapFps == null && state.policy == null && state.baseCapFps == null && state.currentFrameLimitFps == null
            ? 'Off'
            : !state.frameLimitEffectiveNow ? 'Not live' : cap(state.effectiveCapFps);
      const statusCopy = !state
        ? (failure ? `${failure}. Check the FPS limiter and reopen Arc Sleep to retry.` : 'Runtime status is temporarily unavailable.')
        : state.status === 'adaptive' && state.effectiveCapFps == null
          ? 'Load Adaptive is waiting for fresh telemetry from the selected GPU.'
          : arcSleepStatusLabel(state, settings);
      setLiveText(status, statusCopy);
      const retryable = state?.status === 'recovery-pending'
        || (state?.status === 'elevation-required' && state?.limiterPaused !== false);
      runtimeRetry.hidden = !retryable;
      runtimeRetry.disabled = !retryable;
      runtimeActions.hidden = !retryable;
      const live = state?.diagnostics;
      if (!state) {
        setLiveText(diagnostics, 'Live GPU and RTSS readings are temporarily unavailable.');
      } else if (state.status === 'external-change') {
        setLiveText(diagnostics, 'Control paused' + (protectedDevice ? ' for ' + protectedDevice : '')
          + ': the ' + arcSleepFrameScope(state) + ' changed outside Arc Power. The recovery journal is protected. Apply the Base FPS Cap or Resume to reclaim control.');
      } else if (state.status === 'recovery-pending') {
        const invalid = /invalid|unreadable/i.test(state.message || '');
        setLiveText(diagnostics, invalid
          ? 'The saved recovery record is invalid, so automatic changes stay paused. Save policies or Apply the Base FPS Cap to discard it and retry.'
          : 'Arc Sleep is recovering the previous frame limit and the recovery journal is protected. Save policies or Apply the Base FPS Cap to retry.');
      } else if (state.status === 'elevation-required') {
        setLiveText(diagnostics, state.limiterPaused === false
          ? 'Restart Arc Power as administrator to manage Arc Sleep and the Base FPS Cap.'
          : 'Automatic FPS adjustment is paused until Arc Power has administrator access. Restart Arc Power as administrator; if already elevated, Save policies or Apply the Base FPS Cap to retry.');
      } else if (state.status === 'error') {
        setLiveText(diagnostics, 'Arc Sleep is paused after an error. Check the FPS limiter, then Save policies or Apply the Base FPS Cap to retry.');
      } else if (!live) {
        setLiveText(diagnostics, 'Live FPS adjustment diagnostics are not available in this runtime.');
      } else {
        const readings = [live.gpuUtilPct == null ? 'GPU utilization unavailable' : `GPU ${live.gpuUtilPct.toFixed(1)}%`];
        if (live.reportedFps != null) readings.push(`RTSS ${Math.round(live.reportedFps)} FPS`);
        const belowFastRecoveryThreshold = live.gpuUtilPct !== null
          && live.gpuUtilPct <= settings.adaptiveTargetLoadPct - 15;
        const belowFineRecoveryThreshold = live.gpuUtilPct !== null
          && live.gpuUtilPct <= settings.adaptiveTargetLoadPct - 8;
        const inFineRecoveryBand = live.gpuUtilPct !== null
          && live.gpuUtilPct < settings.adaptiveTargetLoadPct - 2;
        const guidance: Record<NonNullable<ArcSleepSnapshot['diagnostics']>['fpsStatus'], string> = {
          disabled: settings.adaptiveEnabled ? 'Load Adaptive is waiting for a fresh GPU reading.' : 'Enable Load Adaptive to read live FPS.',
          'gpu-unavailable': 'Load Adaptive cannot currently read selected-GPU utilization.',
          'idle-priority': 'Idle Cap has priority; live-FPS adjustment is paused.',
          'below-trigger': belowFastRecoveryThreshold
            ? `GPU load is at least 15 points below target; the cap recovers by 3 FPS per sample.`
            : live.gpuUtilPct !== null && live.gpuUtilPct > Math.min(settings.adaptiveTargetLoadPct + 2, 99)
              ? `Moderate load; the cap steps down 2 FPS after four consecutive samples. Fast FPS response starts at ${Math.min(settings.adaptiveTargetLoadPct + 8, 100)}%.`
              : belowFineRecoveryThreshold
                ? `Low-load recovery raises the cap by 3 FPS after five consecutive samples.`
                : inFineRecoveryBand
                  ? `Near-target recovery raises the cap by 2 FPS after four consecutive samples.`
                  : `Load is within the two-point buffer; the cap holds steady. Moderate steps start above ${Math.min(settings.adaptiveTargetLoadPct + 2, 99)}%.`,
          'rtss-unavailable': 'No fresh foreground game FPS from RTSS; using sustained-load fallback steps.',
          'gpu-unconfirmed': 'RTSS reports FPS, but the game could not be confirmed on the selected GPU; using sustained-load fallback steps.',
          ready: live.fastAdjustmentApplied ? 'Fast adjustment applied using confirmed live game FPS during severe load.' : 'Foreground game FPS is confirmed on the selected GPU; fast adjustment is available during severe load.',
        };
        setLiveText(diagnostics, `${readings.join(' · ')} - ${guidance[live.fpsStatus]}`);
      }
      syncBaseCapState?.();
    };
    const save = (): void => {
      if (!alive()) return;
      const next: ArcSleepSettings = { idleEnabled: idle.checked, adaptiveEnabled: adaptive.checked, idleAfterSeconds: bounded(delay.valueAsNumber, 60, 3600, settings.idleAfterSeconds), idleFps: bounded(idleFps.valueAsNumber, 15, 120, settings.idleFps), adaptiveMinFps: bounded(min.valueAsNumber, 30, 240, settings.adaptiveMinFps), adaptiveMaxFps: bounded(max.valueAsNumber, 31, 500, settings.adaptiveMaxFps), adaptiveTargetLoadPct: bounded(target.valueAsNumber, 50, 99, settings.adaptiveTargetLoadPct) };
      if (next.adaptiveMinFps >= next.adaptiveMaxFps) { saveState.textContent = 'Minimum must be below maximum'; return; }
      settings = next;
      latestAcceptedSettings = { ...next };
      paintSettings();
      const edit = ++revision;
      saveState.textContent = 'Saving...';
      // Keep the actual request in the serialized queue even if this visit's UI wait expires.
      const request = saveQueue.then(() => api.profilesSettingsSave({ arcSleep: next }));
      const settled = request.then(
        () => ({ ok: true as const }),
        (error: unknown) => ({ ok: false as const, message: error instanceof Error ? error.message : String(error) }),
      );
      saveQueue = settled.then(() => undefined);
      let didSettle = false;
      void settled.then(outcome => {
        didSettle = true;
        if (!alive() || edit !== revision) return;
        if (!outcome.ok) {
          saveState.textContent = `Save failed: ${outcome.message}`;
          return;
        }
        saveState.textContent = 'Saved';
        void refresh();
      });
      void withTimeout(settled, 'Settings save').catch((error: unknown) => {
        if (didSettle || !alive() || edit !== revision) return;
        const detail = error instanceof Error ? error.message : String(error);
        saveState.textContent = `${detail}; it may still apply.`;
      });
    };
    controls.forEach(input => { input.disabled = true; input.addEventListener('change', save); });
    const poll = async (): Promise<void> => { if (!alive()) return; await refresh(); if (alive()) timer = window.setTimeout(() => void poll(), 2500); };
    void poll();
    void (async () => {
      const savesAtVisit = saveQueue;
      let previousSavePending = false;
      try { await withTimeout(savesAtVisit, 'Previous settings save'); }
      catch { previousSavePending = true; }
      if (!alive()) return;

      const loadSettings = async (): Promise<boolean> => {
        try {
          const result = await withTimeout(api.profilesList(), 'Settings check');
          if (!alive() || revision !== 0) return false;
          settings = { ...defaults, ...result.settings.arcSleep };
          latestAcceptedSettings = { ...settings };
          paintSettings();
          void refresh();
          return true;
        } catch (error) {
          if (!alive() || revision !== 0) return false;
          const detail = error instanceof Error ? error.message : String(error);
          saveState.textContent = `${detail}. Reopen Arc Sleep to retry.`;
          status.textContent = `${detail}. Settings could not be loaded; check the app and reopen Arc Sleep to retry.`;
          return false;
        }
      };

      if (previousSavePending && latestAcceptedSettings) {
        settings = { ...latestAcceptedSettings };
        paintSettings();
        void refresh();
        saveState.textContent = 'Previous save pending; it may still apply.';
        controls.forEach(input => { input.disabled = false; });
        // Once the serialized queue settles, reload persisted state unless this visit has edits.
        void savesAtVisit.then(async () => {
          if (!alive() || revision !== 0) return;
          if (await loadSettings() && alive() && revision === 0) saveState.textContent = 'Settings refreshed after pending save.';
        });
      } else {
        if (previousSavePending) saveState.textContent = 'Previous save pending; loading saved settings...';
        if (!await loadSettings()) return;
        saveState.textContent = previousSavePending ? 'Previous save pending; it may still apply.' : 'Saved';
        controls.forEach(input => { input.disabled = false; });
        if (previousSavePending) void savesAtVisit.then(async () => {
          if (!alive() || revision !== 0) return;
          if (await loadSettings() && alive() && revision === 0) saveState.textContent = 'Settings refreshed after pending save.';
        });
      }
    })();
  },
  onUpdate(container, ctx): void { updateSelectedDeviceControls?.(container, ctx); },
  leave(): void { ++generation; updateSelectedDeviceControls = null; if (timer !== undefined) window.clearTimeout(timer); timer = undefined; },
};
