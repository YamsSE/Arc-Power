// Arc Power - RGB lighting page (Intel LE parity phase, designer restyle).
//
// The page renders only the pure view model from pure/rgb-support.ts: a
// heading, the routed device label, and one state card. Launch rows carry
// the single vendor-app button built from view.actions. The native Intel
// LE row carries a staged-colour preview, Themes/zone tabs, per-zone and
// effect controls when the view model proves the controller ready; the
// vendor-app launch fallback always stays enabled. Nothing is sent on
// load/status/input movement; writes happen only on Apply zones, Off,
// Play (frame 0 then host-streamed), and Stop (restore once). Leaving
// the page while playing fires a fire-forget Stop. The preview is a
// staged-state visualisation only — its animation never writes.
import { el, svgEl } from '../dom.ts';
import { api } from '../ipc.ts';
import { toast } from '../components/toast.ts';
import type { Page } from '../router.ts';
import {
  RGB_EFFECT_FAILED_COPY,
  RGB_EFFECT_PLAYING_COPY,
  RGB_NOT_SUPPORTED_TITLE,
  RGB_PRESETS,
  RGB_ZONES,
  defaultRgbZonesState,
  rgbBoardFor,
  rgbControlAvailability,
  buildFrozenPlayRequest,
  createRgbPlayCoordinator,
  rgbHexToChannels,
  rgbPollDecision,
  rgbTargetDeviceId,
  rgbZonesEqual,
  rgbView,
  rgbZonesPayload,
  type RgbEffectArmed,
  type RgbEffectId,
  type RgbEffectState,
  type RgbNativeState,
  type RgbPreset,
  type RgbVendorStatus,
  type RgbZoneDef,
  type RgbZoneId,
  type RgbZonesState,
} from '../pure/rgb-support.ts';
import {
  rgbBootFailureLine,
  rgbProfileSaveInput,
  rgbProfileSummary,
  stagedEqualsProfile,
  validateRgbProfileName,
  type RgbProfileListData,
  type RgbStoredProfile,
} from '../pure/rgb-profiles.ts';

let rgbRenderGeneration = 0;
let rgbEffectPollTimer: ReturnType<typeof setTimeout> | null = null;
let rgbLeaveEffectPlaying = false;
const rgbPlayCoordinator = createRgbPlayCoordinator({ invokeStop: () => api.intelRgbEffectStop() });

const NATIVE_SEND_FAILED = 'The colour could not be sent to the RGB controller. It may already be partly applied — check the lighting, then try again.';

type RgbTabId = 'themes' | 'fans' | 'ring' | 'back' | 'logo';

const RGB_TABS: ReadonlyArray<{ id: RgbTabId; label: string }> = [
  { id: 'themes', label: 'Themes' },
  { id: 'fans', label: 'Fans' },
  { id: 'ring', label: 'Ring' },
  { id: 'back', label: 'Back' },
  { id: 'logo', label: 'Logo' },
];

function cloneZones(zones: RgbZonesState): RgbZonesState {
  return {
    fan1: { ...zones.fan1 },
    fan2: { ...zones.fan2 },
    back: { ...zones.back },
    ring: { ...zones.ring },
    logo: { ...zones.logo },
  };
}

function allOffZones(zones: RgbZonesState): RgbZonesState {
  const off = cloneZones(zones);
  off.fan1.on = false;
  off.fan2.on = false;
  off.back.on = false;
  off.ring.on = false;
  off.logo.on = false;
  return off;
}

/** Validated '#rrggbb' reconstruction for preview inline styles. */
function validatedHex(colourHex: string): string {
  const channels = rgbHexToChannels(colourHex) ?? [255, 255, 255];
  return '#' + channels.map((c) => c.toString(16).padStart(2, '0')).join('');
}

interface PreviewSnapshot {
  zones: RgbZonesState;
  effect: RgbEffectId;
  speed: number;
  targets: RgbZoneId[];
}

export const rgbPage: Page = {
  id: 'rgb',

  render(container, ctx) {
    const generation = ++rgbRenderGeneration;
    const state = ctx.store.get();
    const targetId = rgbTargetDeviceId(state.devices, state.deviceId, window.location.hash);
    const device = state.devices.find((item) => item.id === targetId) ?? null;
    const board = rgbBoardFor(device);
    const vendorKey = board?.vendorKey ?? null;
    let vendorStatus: RgbVendorStatus | null = null;
    let nativeStatus: RgbNativeState = 'unknown';
    let openFailed = false;
    let sendFailed = false;
    let nativeBusy = false;
    let zoneState: RgbZonesState = defaultRgbZonesState();
    // Acknowledged zones: null (unknown) until a write is acked or a
    // successful boot apply seeded it. Status copy never claims
    // "applied" from staged defaults alone.
    let ackedZones: RgbZonesState | null = (() => {
      const boot = ctx.store.get().rgbStartupResult;
      return boot?.status === 'applied' ? cloneZones(boot.zones) : null;
    })();
    let playRestoreUsed: RgbZonesState | null = null;
    let playingEffectId: RgbEffectId | null = null;
    let lastDrawnStatusText = '';
    let effectKind: RgbEffectId = 'breathe';
    let effectArmed: RgbEffectArmed = 'static';
    let effectColourHex = '#ffffff';
    let effectSpeed = 5;
    let effectTargets: RgbZoneId[] = RGB_ZONES.map((zone) => zone.id);
    let effectUiState: RgbEffectState = 'stopped';
    let playFailedCopy = false;
    let activeTab: RgbTabId = 'themes';
    let selectedPresetId: string | null = 'static-white';
    let previewSnapshot: PreviewSnapshot | null = null;
    let previewOverride: RgbZonesState | null = null;
    let highlightedZone: RgbZoneId | null = null;

    let profilesList: RgbStoredProfile[] = [];
    let startupRgbProfileId: string | null = null;
    let profilesAvailable = false;
    let profilesLoadState: 'loading' | 'ready' | 'unavailable' | 'failed' = 'loading';
    let profilesBusy = false;
    let selectedProfileId: string | null = null;
    let formMode: { mode: 'save' } | { mode: 'rename'; id: string } | null = null;
    let formName = '';
    let formError: string | null = null;
    let overwriteCandidate: RgbStoredProfile | null = null;
    let deleteCandidateId: string | null = null;

    function clearPreset(): void {
      selectedPresetId = null;
      previewOverride = null;
      highlightedZone = null;
    }

    /** Manual-edit funnel: any staged edit also deselects the profile. */
    function clearSelection(): void {
      clearPreset();
      selectedProfileId = null;
    }

    function clearPoll(): void {
      if (rgbEffectPollTimer !== null) {
        clearTimeout(rgbEffectPollTimer);
        rgbEffectPollTimer = null;
      }
    }

    function schedulePoll(): void {
      clearPoll();
      rgbEffectPollTimer = setTimeout(() => { void pollOnce(); }, 500);
    }

    async function pollOnce(): Promise<void> {
      if (generation !== rgbRenderGeneration) return;
      try {
        const status = await api.intelRgbEffectStatus();
        if (generation !== rgbRenderGeneration) return;
        const reported = (status as { state?: unknown } | null)?.state;
        const nextState: RgbEffectState = reported === 'playing' ? 'playing' : reported === 'failed' ? 'failed' : 'stopped';
        const effectRaw = (status as { effect?: unknown } | null)?.effect;
        const nextEffect: RgbEffectId | null = effectRaw === 'breathe' || effectRaw === 'rainbow' ? effectRaw : null;
        const prevState = effectUiState;
        const prevEffect = playingEffectId;
        const prevText = lastDrawnStatusText;
        effectUiState = nextState;
        playingEffectId = nextEffect;
        const decision = rgbPollDecision({
          prevState,
          nextState,
          prevEffect,
          nextEffect,
          statusTextChanged: computeStatusText() !== prevText,
        });
        if (decision === 'noop') {
          // Unchanged: no redraw — CSS animations and focus survive.
          if (effectUiState === 'playing') schedulePoll();
          return;
        }
        if (decision === 'status-only') {
          const line = container.querySelector('.rgb-status-line');
          const text = computeStatusText();
          if (line) line.textContent = text;
          lastDrawnStatusText = text;
          if (effectUiState === 'playing') schedulePoll();
          return;
        }
        if (effectUiState !== 'playing') previewSnapshot = null;
        rgbLeaveEffectPlaying = effectUiState === 'playing';
        draw();
        if (effectUiState === 'playing') schedulePoll();
      } catch {
        // One failed sync surfaces via the next user action; no poll storm.
      }
    }
    // Single-shot write: completing after leave only updates dead
    // closure state (draw is generation-guarded) — no orphan stream,
    // unlike Play. No change needed for the pending-ack race here.
    async function applyZones(zones: RgbZonesState, remember: (applied: RgbZonesState) => void): Promise<void> {
      if (nativeBusy) return;
      nativeBusy = true;
      sendFailed = false;
      draw();
      try {
        await api.intelRgbSet({ zones: rgbZonesPayload(zones) });
        remember(zones);
        previewOverride = null;
        ctx.store.set({ rgbStartupResult: null });
      } catch {
        sendFailed = true;
      } finally {
        nativeBusy = false;
        draw();
      }
    }

    async function playEffect(): Promise<void> {
      if (nativeBusy) return;
      nativeBusy = true;
      playFailedCopy = false;
      const ackGen = generation;
      // Restore snapshot for Stop: last ACKED zones, or (unknown yet)
      // the staged zones at Play click — the best honest snapshot.
      // Captured by value (clone); ackedZones is also replaced (never
      // mutated) on later successful applies, so no aliasing risk.
      const restoreUsed = ackedZones ? cloneZones(ackedZones) : cloneZones(zoneState);
      playRestoreUsed = restoreUsed;
      // Freeze the ENTIRE Play payload synchronously at click time:
      // the deferred invokePlay must never re-read mutable controls
      // that the user may edit while this attempt queues (B7).
      const frozen = buildFrozenPlayRequest({
        effectKind,
        effectColourHex,
        effectSpeed,
        effectTargets,
        zones: zoneState,
        restoreZones: restoreUsed,
      });
      const snapshot: PreviewSnapshot = {
        zones: cloneZones(zoneState),
        effect: frozen.effectId,
        speed: frozen.payload.speed,
        targets: [...frozen.payload.targets],
      };
      draw();
      try {
        await rgbPlayCoordinator.run(ackGen, () => ackGen === rgbRenderGeneration, {
          invokePlay: () => api.intelRgbEffectPlay(frozen.payload),
          onAdopt: () => {
            previewSnapshot = snapshot;
            previewOverride = null;
            ctx.store.set({ rgbStartupResult: null });
            effectUiState = 'playing';
            playingEffectId = frozen.effectId;
            rgbLeaveEffectPlaying = true;
            schedulePoll();
          },
          onCurrentReject: () => {
            effectUiState = 'stopped';
            playingEffectId = null;
            rgbLeaveEffectPlaying = false;
            playFailedCopy = true;
          },
        });
      } finally {
        nativeBusy = false;
        draw();
      }
    }
    async function stopEffect(): Promise<void> {
      if (nativeBusy) return;
      nativeBusy = true;
      clearPoll();
      draw();
      try {
        await api.intelRgbEffectStop();
        effectUiState = 'stopped';
        playingEffectId = null;
        previewSnapshot = null;
        previewOverride = cloneZones(playRestoreUsed ?? ackedZones ?? zoneState);
        rgbLeaveEffectPlaying = false;
        playFailedCopy = false;
      } catch {
        effectUiState = 'failed';
        playingEffectId = null;
        previewSnapshot = null;
        rgbLeaveEffectPlaying = false;
        schedulePoll();
      } finally {
        nativeBusy = false;
        draw();
      }
    }
    function applyPreset(preset: RgbPreset): void {
      zoneState = cloneZones(preset.zones);
      effectKind = preset.effect.kind;
      effectColourHex = preset.effect.colourHex;
      effectSpeed = preset.effect.speed;
      effectTargets = [...preset.effect.targets];
      effectArmed = preset.effectArmed;
      selectedPresetId = preset.id;
      selectedProfileId = null;
      previewOverride = null;
      draw();
    }

    function previewZones(): RgbZonesState {
      if (effectUiState === 'playing' && previewSnapshot) return previewSnapshot.zones;
      return previewOverride ?? zoneState;
    }

    // Preview glow law (unchanged from v1): on-zone colour at scaled
    // opacity, off-zone border stroke, logo always white by brightness.
    function glowOf(zones: RgbZonesState, zone: RgbZoneId): { colour: string; opacity: number } {
      if (zone === 'logo') {
        return { colour: '#ffffff', opacity: zones.logo.on ? zones.logo.brightness / 100 : 0 };
      }
      const state = zone === 'fan1' ? zones.fan1 : zone === 'fan2' ? zones.fan2 : zone === 'back' ? zones.back : zones.ring;
      if (!state.on) return { colour: 'var(--border)', opacity: 1 };
      return { colour: validatedHex(state.colourHex), opacity: 0.18 + (state.brightness / 100) * 0.82 };
    }

    // Live-drag sync: recolour every rendered glow element in place from
    // the staged zones — no DOM rebuild (that would kill the dragged
    // picker/control interaction), no draw(), zero device writes. Preview motion and
    // hotspots never write the device; writes happen only in the
    // Apply zones / Off / Play / Stop handlers.
    function refreshPreviewGlow(): void {
      const zonesNow = previewZones();
      container.querySelectorAll<SVGElement>('.rgb-glow-el').forEach((node) => {
        const zone = node.getAttribute('data-zone') as RgbZoneId | null;
        if (!zone) return;
        const glow = glowOf(zonesNow, zone);
        if (node.getAttribute('data-glow-prop') === 'fill') {
          node.style.fill = glow.colour;
        } else {
          node.style.stroke = glow.colour;
        }
        node.style.opacity = String(glow.opacity);
      });
    }

    function setHotZone(zone: RgbZoneId | null): void {
      const tabId = zone === 'fan1' || zone === 'fan2' ? 'fans' : zone;
      container.querySelectorAll<HTMLElement>('.rgb-tab').forEach((tab) => {
        tab.classList.toggle('is-hot', zone !== null && tab.getAttribute('data-tab') === tabId);
      });
      container.querySelectorAll<HTMLElement>('.rgb-zone-card').forEach((card) => {
        card.classList.toggle('is-hot', zone !== null && card.getAttribute('data-zone-card') === zone);
      });
    }

    function activateZone(zone: RgbZoneId): void {
      highlightedZone = zone;
      activeTab = zone === 'fan1' || zone === 'fan2' ? 'fans' : zone;
      draw();
      container.querySelector('.rgb-zone-card-flash')?.scrollIntoView({ block: 'nearest' });
    }

    function hotspot(
      zone: RgbZoneId,
      view: string,
      tag: 'rect' | 'circle',
      attrs: Record<string, string>,
      opts: { primary: boolean; band?: boolean },
    ): SVGElement {
      const node = svgEl(tag, {
        ...attrs,
        class: 'rgb-hotspot' + (opts.band ? ' rgb-hotspot-band' : ''),
        fill: opts.band ? 'none' : 'transparent',
        'data-zone': zone,
        'data-view': view,
        role: 'button',
        'aria-label': zone === 'fan1' ? 'Fan 1 zone' : zone === 'fan2' ? 'Fan 2 zone' : zone === 'back' ? 'Back zone' : zone === 'ring' ? 'Ring zone' : 'Logo zone',
        tabindex: opts.primary ? '0' : '-1',
        focusable: 'true',
      });
      const def = RGB_ZONES.find((z) => z.id === zone);
      const tabLabel = zone === 'fan1' || zone === 'fan2' ? 'Fans' : def?.label ?? zone;
      node.append(svgEl('title', { textContent: `${def?.label ?? zone} — show ${tabLabel} tab` }));
      node.addEventListener('click', () => activateZone(zone));
      node.addEventListener('mouseenter', () => setHotZone(zone));
      node.addEventListener('mouseleave', () => setHotZone(null));
      node.addEventListener('focus', () => setHotZone(zone));
      node.addEventListener('blur', () => setHotZone(null));
      node.addEventListener('keydown', (event: Event) => {
        const key = (event as KeyboardEvent).key;
        if (key === 'Enter' || key === ' ') {
          event.preventDefault();
          activateZone(zone);
        }
      });
      return node;
    }

    function zoneGroup(zone: RgbZoneId, view: string, glows: SVGElement[], hit: SVGElement | null): SVGGElement {
      const group = svgEl('g', { class: 'rgb-zone-glow', 'data-zone': zone, 'data-view': view });
      for (const glowEl of glows) group.append(glowEl);
      if (hit) group.append(hit);
      return group;
    }

    function glowStrokeEl(
      tag: 'rect' | 'circle',
      attrs: Record<string, string>,
      zone: RgbZoneId,
      widthClass: string,
      targeted: boolean,
    ): SVGElement {
      const glow = glowOf(previewZones(), zone);
      return svgEl(tag, {
        ...attrs,
        class: `rgb-glow-el ${widthClass}` + (targeted ? ' rgb-glow-target' : ''),
        'data-zone': zone,
        'data-glow-prop': 'stroke',
        style: `stroke:${glow.colour};opacity:${glow.opacity}`,
      });
    }

    function fanGroup(zone: 'fan1' | 'fan2', cx: number, cy: number, targeted: boolean): SVGGElement {
      const group = svgEl('g', { class: 'rgb-zone-glow', 'data-zone': zone, 'data-view': 'front' });
      group.append(glowStrokeEl('circle', { cx: String(cx), cy: String(cy), r: '52', fill: '#141a24' }, zone, 'rgb-glow-fan', targeted));
      group.append(svgEl('circle', { cx: String(cx), cy: String(cy), r: '44', fill: 'none', stroke: '#3a465c', 'stroke-width': '1' }));
      const phase = zone === 'fan2' ? 0.31 : 0;
      for (let i = 0; i < 9; i += 1) {
        const a0 = phase + ((i * 360) / 9 * Math.PI) / 180;
        const a1 = phase + (((i + 0.55) * 360) / 9 * Math.PI) / 180;
        const x1 = cx + 40 * Math.cos(a0); const y1 = cy + 40 * Math.sin(a0);
        const x2 = cx + 40 * Math.cos(a1); const y2 = cy + 40 * Math.sin(a1);
        group.append(svgEl('path', {
          d: `M ${cx} ${cy} L ${x1.toFixed(1)} ${y1.toFixed(1)} A 40 40 0 0 1 ${x2.toFixed(1)} ${y2.toFixed(1)} Z`,
          fill: '#8b93a8', opacity: '0.35',
        }));
      }
      group.append(svgEl('circle', { cx: String(cx), cy: String(cy), r: '15', fill: '#0d1017', stroke: '#33405c', 'stroke-width': '2' }));
      group.append(svgEl('circle', { cx: String(cx), cy: String(cy), r: '3', fill: '#8b93a8', opacity: '0.6' }));
      group.append(hotspot(zone, 'front', 'circle', { cx: String(cx), cy: String(cy), r: '58' }, { primary: true }));
      return group;
    }

    function logoGlowEl(x: string, y: string, w: string, h: string, rx: string, targeted: boolean): SVGRectElement {
      const glow = glowOf(previewZones(), 'logo');
      return svgEl('rect', {
        x, y, width: w, height: h, rx,
        fill: '#ffffff',
        opacity: String(glow.opacity),
        class: 'rgb-glow-el' + (targeted ? ' rgb-glow-logo' : ''),
        'data-zone': 'logo',
        'data-glow-prop': 'fill',
      });
    }

    function frontView(targeted: (zone: RgbZoneId) => boolean): SVGSVGElement {
      const svg = svgEl('svg', { viewBox: '0 0 520 210', class: 'rgb-preview-svg rgb-preview-svg--front', 'data-view': 'front', role: 'img', 'aria-label': 'Front preview' });
      svg.append(svgEl('rect', { x: '40', y: '10', width: '464', height: '168', rx: '10', fill: '#1b212c', stroke: '#33405c', 'pointer-events': 'none' }));
      // Decorative back peek strip (echo only, no hotspot).
      svg.append(zoneGroup('back', 'front', [
        glowStrokeEl('rect', { x: '492', y: '20', width: '8', height: '148', rx: '4', fill: 'none' }, 'back', 'rgb-glow-back-peek', targeted('back')),
      ], null));
      svg.append(svgEl('rect', { x: '14', y: '26', width: '464', height: '168', rx: '12', fill: '#262e3d', stroke: '#3a465c', 'stroke-width': '1.5' }));
      svg.append(svgEl('rect', { x: '26', y: '38', width: '440', height: '144', rx: '9', fill: '#1f2634', stroke: '#33405c' }));
      svg.append(svgEl('polygon', { points: '398,38 438,38 410,182 370,182', fill: '#ffffff', opacity: '0.05' }));
      // Ring group: glow perimeter + wide hit band BEFORE the fans.
      svg.append(zoneGroup('ring', 'front', [
        glowStrokeEl('rect', { x: '21', y: '33', width: '450', height: '154', rx: '10', fill: 'none' }, 'ring', 'rgb-glow-ring-front', targeted('ring')),
      ], hotspot('ring', 'front', 'rect', { x: '21', y: '33', width: '450', height: '154', rx: '10', 'stroke-width': '28' }, { primary: true, band: true })));
      svg.append(fanGroup('fan1', 150, 110, targeted('fan1')));
      svg.append(fanGroup('fan2', 320, 110, targeted('fan2')));
      for (const [sx, sy] of [[40, 52], [452, 52], [40, 168], [452, 168]] as const) {
        svg.append(svgEl('circle', { cx: String(sx), cy: String(sy), r: '3', fill: '#33405c' }));
      }
      // Logo group: capsule glow, then its hit rect after it.
      svg.append(zoneGroup('logo', 'front', [
        logoGlowEl('228', '22', '36', '8', '4', targeted('logo')),
      ], hotspot('logo', 'front', 'rect', { x: '214', y: '8', width: '64', height: '30' }, { primary: false })));
      svg.append(svgEl('text', { x: '430', y: '180', class: 'rgb-model-text', textContent: 'A770' }));
      return svg;
    }

    function backView(targeted: (zone: RgbZoneId) => boolean): SVGSVGElement {
      const svg = svgEl('svg', { viewBox: '0 0 520 210', class: 'rgb-preview-svg rgb-preview-svg--back', 'data-view': 'back', role: 'img', 'aria-label': 'Back preview' });
      svg.append(svgEl('rect', { x: '14', y: '26', width: '464', height: '168', rx: '12', fill: '#202634', stroke: '#3a465c', 'stroke-width': '1.5' }));
      // Ring rear outline + hit band, under the Back hit.
      svg.append(zoneGroup('ring', 'back', [
        glowStrokeEl('rect', { x: '21', y: '33', width: '450', height: '154', rx: '10', fill: 'none' }, 'ring', 'rgb-glow-ring-back', targeted('ring')),
      ], hotspot('ring', 'back', 'rect', { x: '21', y: '33', width: '450', height: '154', rx: '10', 'stroke-width': '24' }, { primary: false, band: true })));
      // Back strip PRIMARY.
      svg.append(zoneGroup('back', 'back', [
        glowStrokeEl('rect', { x: '438', y: '42', width: '14', height: '136', rx: '6', fill: 'none' }, 'back', 'rgb-glow-back', targeted('back')),
      ], hotspot('back', 'back', 'rect', { x: '424', y: '34', width: '44', height: '152' }, { primary: true })));
      svg.append(svgEl('polygon', { points: '260,38 340,38 250,182 170,182', fill: '#ffffff', opacity: '0.06' }));
      svg.append(svgEl('line', { x1: '352', y1: '38', x2: '262', y2: '182', stroke: '#33405c', 'stroke-width': '1' }));
      for (let i = 0; i < 6; i += 1) {
        svg.append(svgEl('rect', { x: '36', y: String(60 + i * 16), width: '90', height: '5', rx: '2.5', fill: '#141a24', stroke: '#33405c' }));
      }
      for (const [sx, sy] of [[34, 46], [486, 46], [34, 174], [486, 174], [250, 40], [250, 180]] as const) {
        svg.append(svgEl('circle', { cx: String(sx), cy: String(sy), r: '4', fill: '#0d1017', stroke: '#55627c' }));
      }
      svg.append(svgEl('rect', { x: '90', y: '188', width: '120', height: '12', rx: '2', fill: '#8b93a8', opacity: '0.25' }));
      svg.append(svgEl('text', { x: '56', y: '166', class: 'rgb-model-text', textContent: 'A770' }));
      return svg;
    }

    function sideView(targeted: (zone: RgbZoneId) => boolean): SVGSVGElement {
      const svg = svgEl('svg', { viewBox: '0 0 520 140', class: 'rgb-preview-svg rgb-preview-svg--side', 'data-view': 'side', role: 'img', 'aria-label': 'Side preview' });
      svg.append(svgEl('rect', { x: '8', y: '14', width: '10', height: '108', rx: '2', fill: '#39435a', stroke: '#55627c' }));
      svg.append(svgEl('rect', { x: '2', y: '8', width: '22', height: '12', rx: '2', fill: '#39435a', stroke: '#55627c' }));
      svg.append(svgEl('rect', { x: '18', y: '38', width: '488', height: '60', rx: '6', fill: '#262e3d', stroke: '#3a465c', 'stroke-width': '1.5' }));
      svg.append(svgEl('rect', { x: '22', y: '42', width: '480', height: '7', rx: '3.5', fill: '#ffffff', opacity: '0.06' }));
      // Ring lower strip PRIMARY (fill glow) + hit rect.
      const ringGlow = glowOf(previewZones(), 'ring');
      svg.append(zoneGroup('ring', 'side', [
        svgEl('rect', {
          x: '26', y: '86', width: '472', height: '8', rx: '4',
          style: `fill:${ringGlow.colour};opacity:${ringGlow.opacity}`,
          class: 'rgb-glow-el rgb-glow-ring-side' + (targeted('ring') ? ' rgb-glow-target' : ''),
          'data-zone': 'ring',
          'data-glow-prop': 'fill',
        }),
      ], hotspot('ring', 'side', 'rect', { x: '18', y: '68', width: '488', height: '44' }, { primary: false })));
      // Logo capsule on the side rail + PRIMARY hit rect.
      svg.append(zoneGroup('logo', 'side', [
        logoGlowEl('120', '34', '34', '8', '4', targeted('logo')),
      ], hotspot('logo', 'side', 'rect', { x: '104', y: '20', width: '64', height: '36' }, { primary: true })));
      svg.append(svgEl('text', { x: '168', y: '70', class: 'rgb-model-text', style: 'fill:#aab3c6', textContent: 'ARC' }));
      for (let x = 60; x <= 400; x += 60) {
        svg.append(svgEl('rect', { x: String(x), y: '104', width: '18', height: '10', fill: '#8b93a8', opacity: '0.3' }));
      }
      svg.append(svgEl('rect', { x: '430', y: '104', width: '36', height: '11', rx: '2', fill: '#141a24', stroke: '#33405c' }));
      svg.append(svgEl('rect', { x: '498', y: '38', width: '8', height: '60', fill: '#1f2634' }));
      return svg;
    }

    // Three-view interactive model. Preview motion and hotspots never
    // write the device; writes happen only in the Apply zones / Off /
    // Play / Stop handlers. Rebuilt on draw() like the v1 preview.
    function previewViews(playing: boolean): HTMLElement {
      const snapshot = playing ? previewSnapshot : null;
      const targeted = (zone: RgbZoneId): boolean => snapshot?.targets.includes(zone) ?? false;
      const stage = el('div', { class: 'rgb-preview-stage' + (snapshot ? ` is-playing ${snapshot.effect}` : '') });
      if (snapshot) {
        const durationMs = 4600 - 370 * snapshot.speed;
        const rainbowMs = Math.round(durationMs * 0.7);
        stage.style.setProperty('--rgb-effect-duration', `${durationMs}ms`);
        stage.style.setProperty('--rgb-effect-duration-rainbow', `${rainbowMs}ms`);
        stage.style.setProperty('--rgb-fan1-delay', '0ms');
        stage.style.setProperty('--rgb-fan2-delay', `${-Math.round(rainbowMs / 8)}ms`);
        stage.style.setProperty('--rgb-ring-delay', `${-Math.round(rainbowMs / 4)}ms`);
        stage.style.setProperty('--rgb-back-delay', `${-Math.round((3 * rainbowMs) / 8)}ms`);
      }
      const view = (cls: string, caption: string, svg: SVGSVGElement): HTMLElement => {
        const wrap = el('div', { class: `rgb-preview-view ${cls}` });
        wrap.append(svg);
        wrap.append(el('span', { class: 'rgb-preview-view-label', text: caption }));
        return wrap;
      };
      stage.append(view('rgb-preview-view--front', 'Front', frontView(targeted)));
      stage.append(view('rgb-preview-view--back', 'Back', backView(targeted)));
      stage.append(view('rgb-preview-view--side', 'Side profile', sideView(targeted)));
      return stage;
    }
    function zoneCard(def: RgbZoneDef, availInputsOff: true | undefined): HTMLElement {
      const rgbZone = def.kind === 'rgb' ? zoneState[def.id as Exclude<RgbZoneId, 'logo'>] : null;
      const brightness = def.kind === 'white' ? zoneState.logo.brightness : rgbZone!.brightness;
      const on = def.kind === 'white' ? zoneState.logo.on : rgbZone!.on;
      const included = effectTargets.includes(def.id);
      return el('div', { class: 'card rgb-zone-card' + (highlightedZone === def.id ? ' rgb-zone-card-flash' : ''), 'data-zone-card': def.id }, [
        el('div', { class: 'rgb-zone-card-head' }, [
          el('span', { class: 'rgb-zone-title', text: def.label }),
          el('span', { class: 'badge', text: def.kind === 'white' ? 'White only' : 'RGB' }),
          el('label', { class: 'rgb-zone-on' }, [
            el('input', {
              type: 'checkbox',
              checked: on || undefined,
              'aria-label': def.label + ' on',
              disabled: availInputsOff,
              onChange: (event: Event) => {
                clearSelection();
                const checked = (event.target as HTMLInputElement).checked;
                if (def.kind === 'white') zoneState.logo.on = checked;
                else rgbZone!.on = checked;
                draw();
              },
            }),
            el('span', { text: 'On' }),
          ]),
        ]),
        ...(def.id === 'ring' ? [el('p', { class: 'rgb-native-note', text: 'Ring — 50 LEDs around the card edge.' })] : []),
        ...(def.id === 'back' ? [el('p', { class: 'rgb-native-note', text: 'Back — 8 LEDs on the rear strip.' })] : []),
        ...(def.kind === 'rgb' ? [
          el('div', { class: 'rgb-zone-row' }, [
            el('span', { class: 'rgb-zone-label', text: 'Colour' }),
            el('input', {
              class: 'rgb-colour-input',
              type: 'color',
              value: rgbZone!.colourHex,
              'aria-label': def.label + ' colour',
              disabled: availInputsOff,
              onInput: (event: Event) => {
                clearSelection();
                const input = event.target as HTMLInputElement;
                rgbZone!.colourHex = input.value;
                const hexSpan = input.parentElement?.querySelector('.rgb-zone-hex');
                if (hexSpan) hexSpan.textContent = input.value.toUpperCase();
                refreshPreviewGlow();
              },
            }),
            el('span', { class: 'rgb-zone-hex', text: rgbZone!.colourHex.toUpperCase() }),
          ]),
        ] : [
          el('p', { class: 'rgb-native-note', text: 'The logo LED is white-only — it has no colour control, and stays white in effects.' }),
        ]),
        el('div', { class: 'rgb-zone-row' }, [
          el('span', { class: 'rgb-zone-label', text: def.kind === 'white' ? 'Intensity' : 'Brightness' }),
          ...(def.kind === 'white' ? [el('span', { class: 'rgb-logo-swatch', text: 'White' })] : []),
          el('input', {
            class: 'rgb-brightness-input',
            type: 'range',
            min: '0',
            max: '100',
            value: String(brightness),
            'aria-label': def.kind === 'white' ? 'Logo brightness (white only)' : def.label + ' brightness',
            disabled: availInputsOff,
            onInput: (event: Event) => {
              clearSelection();
              const input = event.target as HTMLInputElement;
              const value = Number.parseInt(input.value, 10);
              if (def.kind === 'white') zoneState.logo.brightness = value;
              else rgbZone!.brightness = value;
              const valueSpan = input.parentElement?.querySelector('.rgb-zone-value');
              if (valueSpan) valueSpan.textContent = String(value) + '%';
              refreshPreviewGlow();
            },
          }),
          el('span', { class: 'rgb-zone-value', text: String(brightness) + '%' }),
        ]),
        el('label', { class: 'rgb-zone-footer' }, [
          el('input', {
            type: 'checkbox',
            checked: included || undefined,
            'aria-label': def.label + ' in effect',
            disabled: availInputsOff,
            onChange: (event: Event) => {
              clearSelection();
              const checked = (event.target as HTMLInputElement).checked;
              effectTargets = checked
                ? [...effectTargets, def.id]
                : effectTargets.filter((id) => id !== def.id);
              draw();
            },
          }),
          el('span', { text: def.kind === 'white' ? 'Include in effect — brightness only, stays white' : 'Include in effect' }),
        ]),
      ]);
    }

    function profilesSection(): HTMLElement {
      const gateOff = effectUiState === 'playing' || nativeBusy || profilesBusy;
      const bootResult = ctx.store.get().rgbStartupResult;
      const bootFailureLine = rgbBootFailureLine(bootResult);
      const startupProfile = startupRgbProfileId
        ? profilesList.find((p) => p.id === startupRgbProfileId)
        : undefined;
      const startupIsEffect = startupProfile !== undefined
        && startupProfile.effectArmed !== 'static'
        && startupProfile.effect.targets.length > 0;
      const focusAfter = (selector: string): void => {
        setTimeout(() => { container.querySelector<HTMLElement>(selector)?.focus(); }, 0);
      };
      const applyEnvelope = (env: { profiles?: RgbStoredProfile[]; startupRgbProfileId?: string | null; available?: boolean }): void => {
        profilesList = Array.isArray(env.profiles) ? env.profiles : [];
        startupRgbProfileId = typeof env.startupRgbProfileId === 'string' ? env.startupRgbProfileId : null;
        profilesAvailable = env.available !== false;
        profilesLoadState = profilesAvailable ? 'ready' : 'unavailable';
      };
      const stageProfile = (profile: RgbStoredProfile): void => {
        zoneState = cloneZones(profile.zones);
        effectKind = profile.effect.kind;
        effectArmed = profile.effectArmed;
        effectColourHex = profile.effect.colourHex;
        effectSpeed = profile.effect.speed;
        effectTargets = [...profile.effect.targets];
        selectedProfileId = profile.id;
        selectedPresetId = null;
        previewOverride = null;
      };
      async function submitProfileForm(): Promise<void> {
        const mode = formMode;
        if (!mode || profilesBusy) return;
        const excludeId = mode.mode === 'rename' ? mode.id : overwriteCandidate?.id;
        const validation = validateRgbProfileName(formName, profilesList, excludeId);
        if (!validation.ok) {
          if (validation.reason === 'duplicate' && mode.mode === 'save') {
            overwriteCandidate = profilesList.find((p) => p.id === validation.duplicateId) ?? null;
            formError = null;
            draw();
            if (overwriteCandidate) focusAfter('.rgb-overwrite-cancel');
          } else {
            formError = validation.reason === 'empty'
              ? 'Enter a name for this profile.'
              : validation.reason === 'too-long'
                ? 'Use 40 characters or fewer.'
                : 'That name is already used.';
            draw();
          }
          return;
        }
        formError = null;
        profilesBusy = true;
        draw();
        try {
          if (mode.mode === 'save') {
            const input = rgbProfileSaveInput({
              name: validation.name,
              zones: zoneState,
              effectArmed,
              effect: { kind: effectKind, colourHex: effectColourHex, speed: effectSpeed, targets: [...effectTargets] },
              board: board ? { subsysVendor: board.subsysVendor, subsysId: board.subsysId, deviceId: board.deviceId } : undefined,
              id: overwriteCandidate?.id,
            });
            const env = await api.rgbProfileSave({
              name: input.name,
              zones: rgbZonesPayload(input.zones),
              effectArmed: input.effectArmed,
              effect: input.effect,
              ...(input.board ? { board: input.board } : {}),
              ...(input.id ? { id: input.id } : {}),
            });
            applyEnvelope(env);
            selectedProfileId = env.profile.id;
            formMode = null;
            overwriteCandidate = null;
            toast('success', 'Profile saved', `“${validation.name}” is stored in Arc Power on this PC.`);
            draw();
            focusAfter(`[data-profile-row="${env.profile.id}"]`);
          } else {
            const env = await api.rgbProfileRename({ id: mode.id, name: validation.name });
            applyEnvelope(env);
            formMode = null;
            toast('success', 'Profile renamed', `“${validation.name}”`);
            draw();
          }
        } catch (err) {
          const message = err instanceof Error ? err.message : String(err);
          if (message.includes('duplicate-name') && mode.mode === 'save') {
            overwriteCandidate = profilesList.find((p) => p.name.trim().toLowerCase() === validation.name.toLowerCase()) ?? null;
            draw();
            if (overwriteCandidate) focusAfter('.rgb-overwrite-cancel');
          } else {
            formError = message;
            toast('error', mode.mode === 'save' ? 'Profile could not be saved' : 'Profile could not be renamed', message);
            draw();
          }
        } finally {
          profilesBusy = false;
          draw();
        }
      }
      async function confirmDeleteProfile(profile: RgbStoredProfile): Promise<void> {
        if (profilesBusy) return;
        profilesBusy = true;
        draw();
        try {
          const env = await api.rgbProfileDelete({ id: profile.id });
          applyEnvelope(env);
          if (selectedProfileId === profile.id) selectedProfileId = null;
          deleteCandidateId = null;
          toast('success', 'Profile deleted', `“${profile.name}” was removed from Arc Power on this PC.`);
          draw();
          focusAfter('.rgb-profiles-heading');
        } catch (err) {
          toast('error', 'Profile could not be deleted', err instanceof Error ? err.message : String(err));
          draw();
        } finally {
          profilesBusy = false;
          draw();
        }
      }
      async function setStartup(id: string | null, profile: RgbStoredProfile | null): Promise<void> {
        if (profilesBusy) return;
        profilesBusy = true;
        draw();
        try {
          const env = await api.rgbProfileSetStartup({ id });
          applyEnvelope(env);
          if (id && profile) {
            const streams = profile.effectArmed !== 'static' && profile.effect.targets.length > 0;
            toast('success', 'Startup profile set', streams
              ? `“${profile.name}” will be applied and its effect will start playing when Arc Power starts.`
              : `“${profile.name}” static colours will be sent when Arc Power starts.`);
          } else {
            toast('success', 'Startup profile off', 'No RGB profile will be applied when Arc Power starts.');
          }
          draw();
        } catch (err) {
          toast('error', 'Startup profile could not be updated', err instanceof Error ? err.message : String(err));
          draw();
        } finally {
          profilesBusy = false;
          draw();
        }
      }
      const stagedMatchesApplied = ackedZones !== null && rgbZonesEqual(zoneState, ackedZones);
      const saveHint = stagedMatchesApplied
        ? 'These are the colours currently shown in the controls — and on the card.'
        : 'Save stores the colours and effect currently shown in the controls — not what is on the card right now. Press Apply zones first if you want this profile to match the card.';
      const formEl = formMode ? el('div', { class: 'rgb-profile-form' }, [
        el('input', {
          class: 'rgb-profile-input',
          type: 'text',
          value: formName,
          'aria-label': 'Profile name',
          'aria-invalid': formError ? 'true' : undefined,
          autofocus: true,
          disabled: profilesBusy || undefined,
          onInput: (event: Event) => {
            formName = (event.target as HTMLInputElement).value;
            if (formError) formError = null;
          },
          onKeydown: (event: KeyboardEvent) => {
            if (event.key === 'Enter') { event.preventDefault(); void submitProfileForm(); }
            if (event.key === 'Escape') {
              formMode = null; formError = null; overwriteCandidate = null; draw();
              focusAfter('.rgb-profile-save-btn');
            }
          },
        }),
        el('p', { class: 'rgb-native-note', text: formMode.mode === 'rename' ? 'Renaming only changes the name — colours, effect and startup setting stay the same.' : saveHint }),
        ...(formError ? [el('p', { class: 'rgb-profile-form-error', role: 'alert', text: formError })] : []),
        ...(formMode.mode === 'save' && overwriteCandidate ? [
          el('div', { class: 'rgb-confirm-box' }, [
            el('p', { class: 'rgb-confirm-title', text: `Overwrite “${overwriteCandidate.name}”?` }),
            el('p', {
              class: 'rgb-native-note',
              text: `A profile called “${overwriteCandidate.name}” already exists. Saving will replace its colours and effect with the colours currently shown in the controls. This cannot be undone.` + (startupRgbProfileId === overwriteCandidate.id ? ' This is your startup profile.' : ''),
            }),
            el('div', { class: 'rgb-zone-row' }, [
              el('button', {
                class: 'btn btn-danger', type: 'button', text: 'Overwrite profile',
                disabled: profilesBusy || undefined,
                onClick: () => { void submitProfileForm(); },
              }),
              el('button', {
                class: 'btn rgb-overwrite-cancel', type: 'button', text: 'Cancel',
                onClick: () => { overwriteCandidate = null; draw(); focusAfter('.rgb-profile-input'); },
              }),
            ]),
          ]),
        ] : []),
        el('div', { class: 'rgb-zone-row' }, [
          el('button', {
            class: 'btn btn-primary', type: 'button', text: formMode.mode === 'rename' ? 'Save name' : 'Save profile',
            disabled: profilesBusy || undefined,
            onClick: () => { void submitProfileForm(); },
          }),
          el('button', {
            class: 'btn', type: 'button', text: 'Cancel',
            onClick: () => { formMode = null; formError = null; overwriteCandidate = null; draw(); focusAfter('.rgb-profile-save-btn'); },
          }),
        ]),
      ]) : null;
      const rowFor = (profile: RgbStoredProfile): HTMLElement => {
        const isStartup = startupRgbProfileId === profile.id;
        const isSelected = selectedProfileId === profile.id;
        const isPlaying = isSelected && effectUiState === 'playing';
        const swatchFor = (zoneId: RgbZoneId): string => {
          if (zoneId === 'logo') return profile.zones.logo.on ? '#ffffff' : 'var(--border)';
          const zone = profile.zones[zoneId];
          return zone.on ? validatedHex(zone.colourHex) : 'var(--border)';
        };
        const actionBtn = (label: string, disabled: boolean, onClick: () => void): HTMLElement => el('button', {
          class: 'btn rgb-profile-action', type: 'button', text: label,
          disabled: disabled ? true : undefined,
          onClick,
        });
        return el('li', {
          class: 'rgb-profile-row' + (isSelected ? ' is-selected' : ''),
          'data-profile-row': profile.id,
          tabindex: '-1',
        }, [
          el('span', { class: 'rgb-profile-swatches' }, RGB_ZONES.map((def) => el('span', {
            class: 'rgb-profile-swatch',
            style: 'background:' + swatchFor(def.id),
            'aria-hidden': 'true',
          }))),
          el('div', { class: 'rgb-profile-info' }, [
            el('span', { class: 'rgb-profile-name-row' }, [
              el('span', { class: 'rgb-profile-name', text: profile.name }),
              ...(isStartup ? [el('span', { class: 'badge', text: 'Startup' })] : []),
              ...(isPlaying ? [el('span', { class: 'badge', text: 'Playing' })] : []),
            ]),
            el('p', { class: 'rgb-profile-summary', text: rgbProfileSummary(profile) }),
            ...(isStartup && profile.effectArmed !== 'static' && profile.effect.targets.length > 0
              ? [el('p', { class: 'rgb-effect-hint', text: 'Startup sends its static colours and starts its effect. Press Stop on this page to stop it.' })]
              : []),
          ]),
          ...(deleteCandidateId === profile.id ? [
            el('div', { class: 'rgb-confirm-box' }, [
              el('p', { class: 'rgb-confirm-title', text: `Delete “${profile.name}”?` }),
              el('p', {
                class: 'rgb-native-note',
                text: 'It will be removed from Arc Power on this PC. This cannot be undone.' + (isStartup ? ' It is also your startup profile — startup apply will be turned off.' : ''),
              }),
              el('div', { class: 'rgb-zone-row' }, [
                el('button', {
                  class: 'btn btn-danger', type: 'button', text: 'Delete',
                  disabled: profilesBusy || undefined,
                  onClick: () => { void confirmDeleteProfile(profile); },
                }),
                el('button', {
                  class: 'btn', type: 'button', text: 'Cancel', 'data-delete-cancel': profile.id,
                  onClick: () => { deleteCandidateId = null; draw(); },
                }),
              ]),
            ]),
          ] : [
            el('div', { class: 'rgb-profile-actions' }, [
              actionBtn('Load', gateOff, () => { stageProfile(profile); draw(); }),
              actionBtn('Apply', gateOff, () => {
                stageProfile(profile);
                const snapshot = cloneZones(profile.zones);
                void applyZones(snapshot, (applied) => { ackedZones = cloneZones(applied); });
              }),
              ...(profile.effectArmed !== 'static' ? [
                actionBtn('Play', gateOff || profile.effect.targets.length === 0, () => {
                  stageProfile(profile);
                  void playEffect();
                }),
              ] : []),
              actionBtn('Rename', gateOff, () => {
                formMode = { mode: 'rename', id: profile.id };
                formName = profile.name;
                formError = null;
                overwriteCandidate = null;
                draw();
                focusAfter('.rgb-profile-input');
              }),
              actionBtn('Delete', gateOff, () => {
                deleteCandidateId = profile.id;
                draw();
                focusAfter(`[data-delete-cancel="${profile.id}"]`);
              }),
              el('label', { class: 'rgb-zone-on' }, [
                el('input', {
                  type: 'checkbox',
                  checked: isStartup || undefined,
                  'aria-label': `Apply ${profile.name} on startup`,
                  disabled: profilesBusy || undefined,
                  onChange: (event: Event) => {
                    const checked = (event.target as HTMLInputElement).checked;
                    void setStartup(checked ? profile.id : null, checked ? profile : null);
                  },
                }),
                el('span', { text: 'Apply on startup' }),
              ]),
            ]),
          ]),
        ]);
      };
      return el('div', { class: 'rgb-profiles-section' }, [
        el('div', { class: 'rgb-panel-heading-row' }, [
          el('h3', { class: 'rgb-panel-heading rgb-profiles-heading', tabindex: '-1', text: 'Your profiles' }),
          el('span', { class: 'badge', text: 'Yours' }),
        ]),
        el('p', { class: 'rgb-native-note', text: 'Saved looks are stored in Arc Power on this PC — not on your graphics card. Colours are sent directly to the card when you press Apply or Play, so the Intel app is not needed.' }),
        el('p', { class: 'rgb-native-note', text: 'When Arc Power starts, the startup profile is applied once — its static colours are sent, and its effect starts playing if it has one. Press Stop on this page to stop the effect. This does not start Arc Power with Windows; that is the separate Start with Windows setting.' }),
        ...(startupProfile ? [
          el('p', {
            class: 'rgb-native-note',
            text: startupIsEffect
              ? `Startup profile: ${startupProfile.name} — it will be applied and its effect will start playing when Arc Power starts.`
              : `Startup profile: ${startupProfile.name} — its static colours will be sent when Arc Power starts.`,
          }),
        ] : []),
        ...(bootFailureLine ? [
          el('p', {
            class: 'rgb-profile-boot-failed',
            text: bootFailureLine,
          }),
        ] : []),
        ...(profilesLoadState === 'failed'
          ? [el('p', { class: 'rgb-native-note', text: 'Saved profiles are unavailable right now — your colours and effects still work from the controls.' })]
          : profilesLoadState === 'unavailable'
            ? [el('p', { class: 'rgb-native-note', text: 'Saved profiles are not available in mock mode.' })]
            : profilesLoadState === 'loading'
              ? [el('p', { class: 'rgb-native-note', text: 'Loading profiles…' })]
              : profilesList.length === 0
                ? [el('p', { class: 'rgb-profile-empty', text: 'No saved profiles yet. Set colours or an effect in the controls, then press “Save staged colours as profile”.' })]
                : [el('ul', { class: 'rgb-profile-list' }, profilesList.map(rowFor))]),
        ...(formEl ? [formEl] : []),
        ...(formMode === null ? [
          el('button', {
            class: 'btn rgb-profile-save-btn', type: 'button', text: 'Save staged colours as profile',
            disabled: gateOff ? true : undefined,
            onClick: () => {
              formMode = { mode: 'save' };
              formName = '';
              formError = null;
              overwriteCandidate = null;
              draw();
              focusAfter('.rgb-profile-input');
            },
          }),
        ] : []),
        el('p', { class: 'rgb-native-note', text: 'Your profiles are stored in Arc Power on this PC, not on your graphics card. Import/export of RGB profiles is not available yet.' }),
      ]);
    }
    function computeStatusText(): string {
      const stagedText = ackedZones !== null && rgbZonesEqual(zoneState, ackedZones)
        ? 'Applied to controller.'
        : 'Staged changes — not sent yet. Press Apply zones or Play.';
      const selected = selectedProfileId ? profilesList.find((p) => p.id === selectedProfileId) : undefined;
      const profileText = !selected
        ? stagedText
        : ackedZones !== null && stagedEqualsProfile(ackedZones, selected) && stagedEqualsProfile(zoneState, selected)
          ? `Profile applied — “${selected.name}” colours are on the card.`
          : selected.effectArmed !== 'static'
            ? `Profile staged — “${selected.name}” is ready. Press Play to stream its effect.`
            : `Profile staged — “${selected.name}” is shown in the controls, not sent yet. Press Apply zones or Play.`;
      return nativeBusy
        ? 'Sending…'
        : effectUiState === 'playing'
          ? (selected ? `Playing “${selected.name}” — inputs locked until Stop.` : 'Playing preview — inputs locked until Stop.')
          : effectUiState === 'failed' || playFailedCopy
            ? 'Last send failed — check the lighting, then try again.'
            : profileText;
    }
    function draw(): void {
      if (generation !== rgbRenderGeneration) return;
      const view = rgbView(device, vendorStatus, nativeStatus, effectUiState);
      const heading = view.title || RGB_NOT_SUPPORTED_TITLE;
      const avail = rgbControlAvailability({
        nativeReady: view.showNativeControls,
        effectState: effectUiState,
        busy: nativeBusy,
        targetsEmpty: effectTargets.length === 0,
      });
      const inputsOff = avail.inputs ? undefined : true;
      const effectInputsOff = !avail.inputs || effectArmed === 'static' ? true : undefined;
      const playEnabled = avail.play && effectArmed !== 'static';
      const playing = effectUiState === 'playing';
      const failed = effectUiState === 'failed' || playFailedCopy;
      const statusText = computeStatusText();
      lastDrawnStatusText = statusText;      const bannerText = playing
        ? RGB_EFFECT_PLAYING_COPY
        : failed
          ? RGB_EFFECT_FAILED_COPY
          : sendFailed
            ? NATIVE_SEND_FAILED
            : openFailed
              ? 'The vendor app could not be opened.'
              : null;
      const defFor = (id: RgbZoneId): RgbZoneDef => RGB_ZONES.find((zone) => zone.id === id) ?? RGB_ZONES[0];
      const modePill = (value: RgbEffectArmed, label: string): HTMLElement => el('label', { class: 'rgb-mode-pill' }, [
        el('input', {
          type: 'radio',
          name: 'rgb-effect-armed',
          value,
          checked: effectArmed === value || undefined,
          'aria-label': label,
          disabled: inputsOff,
          onChange: () => {
            clearSelection();
            effectArmed = value;
            if (value !== 'static') effectKind = value;
            draw();
          },
        }),
        el('span', { text: label }),
      ]);
      container.replaceChildren(
        el('section', { class: 'card rgb-page arc-page-shell' + (playing ? ' rgb-is-playing' : '') }, [
          el('div', { class: 'rgb-head' }, [
            el('h2', { class: 'card-title', text: 'RGB' }),
            el('p', { class: 'rgb-device-label', text: device ? 'Device: ' + device.name : 'Device: -' }),
            ...(view.showNativeControls ? [el('span', { class: 'badge badge-mock', text: 'Native controller ready' })] : []),
          ]),
          el('div', { class: 'card rgb-state-card' }, [
            el('h3', { class: 'rgb-state-title', text: heading }),
            el('p', { class: 'rgb-state-description', text: view.description }),
            ...(view.showNativeControls ? [
              el('div', { class: 'card rgb-preview-card' }, [
                el('div', { class: 'rgb-preview-head' }, [
                  el('span', { class: 'rgb-preview-label', text: 'Preview' }),
                  el('span', { class: 'rgb-preview-head-note', text: 'Preview only — shows your staged colours, not the card\u2019s current lighting.' }),
                ]),
                previewViews(playing),
                el('p', { class: 'rgb-status-line', 'aria-live': 'polite', text: statusText }),
              ]),
              ...(bannerText !== null ? [
                el('div', {
                  class: 'rgb-banner ' + (playing ? 'rgb-banner-playing' : 'rgb-banner-error'),
                  ...(playing ? {} : { role: 'alert' }),
                }, [
                  ...(playing ? [el('span', { class: 'rgb-banner-dot' })] : []),
                  el('span', { text: bannerText }),
                ]),
              ] : []),
              el('div', { class: 'arc-page-toolbar rgb-tabs-toolbar' }, [
                el('div', { class: 'oc-mode-toggle rgb-tabs', role: 'tablist', 'aria-label': 'RGB sections' },
                  RGB_TABS.map((tab) => el('button', {
                    class: 'oc-mode-btn rgb-tab' + (activeTab === tab.id ? ' active' : ''),
                    type: 'button', role: 'tab', 'aria-selected': String(activeTab === tab.id), 'data-tab': tab.id, text: tab.label,
                    onClick: () => { activeTab = tab.id; draw(); },
                  }))),
              ]),
              ...(activeTab === 'themes' ? [
                el('div', { class: 'rgb-themes-panel' }, [
                  el('div', { class: 'rgb-panel-heading-row' }, [
                    el('h3', { class: 'rgb-panel-heading', text: 'Built-in presets' }),
                    el('span', { class: 'badge', text: 'Built-in' }),
                  ]),
                  el('p', { class: 'rgb-native-note', text: 'Choosing a preset only fills in the controls. Nothing is sent until you press Apply zones or Play.' }),
                  el('div', { class: 'rgb-preset-grid' }, RGB_PRESETS.map((preset) => el('button', {
                    class: 'rgb-preset-tile' + (selectedPresetId === preset.id ? ' is-selected' : ''),
                    type: 'button',
                    'aria-pressed': String(selectedPresetId === preset.id),
                    'aria-label': preset.name + ' preset — ' + preset.sub,
                    disabled: inputsOff,
                    onClick: () => applyPreset(preset),
                  }, [
                    el('span', { class: 'rgb-preset-swatch', style: 'background:' + preset.swatch }),
                    el('span', { class: 'rgb-preset-name', text: preset.name }),
                    el('span', { class: 'rgb-preset-sub', text: preset.sub }),
                    ...(selectedPresetId === preset.id ? [el('span', { class: 'badge', text: 'Staged' })] : []),
                  ]))),
                  el('div', { class: 'rgb-effect-panel' }, [
                    el('div', { class: 'rgb-zone-row' }, [
                      el('span', { class: 'rgb-zone-label', text: 'Effect' }),
                      el('span', {
                        class: 'rgb-effect-hint',
                        text: effectArmed === 'static'
                          ? 'Static colours are set per zone. Use Apply zones to send them.'
                          : effectArmed === 'breathe'
                            ? 'Breathe pulses one colour in and out.'
                            : 'Rainbow cycles the full spectrum across the zones.',
                      }),
                    ]),
                    el('div', { class: 'oc-mode-toggle rgb-effect-modes' }, [
                      modePill('static', 'Static'),
                      modePill('breathe', 'Breathe'),
                      modePill('rainbow', 'Rainbow'),
                    ]),
                    el('div', { class: 'rgb-zone-row' }, [
                      el('span', { class: 'rgb-zone-label', text: 'Effect colour' }),
                      el('input', {
                        class: 'rgb-colour-input',
                        type: 'color',
                        value: effectColourHex,
                        'aria-label': 'Effect colour',
                        disabled: effectKind === 'rainbow' || effectArmed === 'static' || !avail.inputs ? true : undefined,
                        onInput: (event: Event) => {
                          clearSelection();
                          effectColourHex = (event.target as HTMLInputElement).value;
                        },
                      }),
                      el('span', { class: 'rgb-zone-hex', text: effectColourHex.toUpperCase() }),
                      ...(effectKind === 'rainbow' && effectArmed === 'rainbow' ? [el('span', { class: 'rgb-effect-hint', text: 'Rainbow uses the full spectrum — no colour to pick.' })] : []),
                    ]),
                    el('div', { class: 'rgb-zone-row' }, [
                      el('span', { class: 'rgb-zone-label', text: 'Speed' }),
                      el('input', {
                        class: 'rgb-brightness-input',
                        type: 'range',
                        min: '1',
                        max: '10',
                        value: String(effectSpeed),
                        'aria-label': 'Effect speed',
                        disabled: effectInputsOff,
                        onInput: (event: Event) => {
                          clearSelection();
                          effectSpeed = Number.parseInt((event.target as HTMLInputElement).value, 10);
                        },
                      }),
                      el('span', { class: 'rgb-zone-value', text: String(effectSpeed) }),
                      el('span', { class: 'rgb-effect-hint', text: 'Slow' }),
                      el('span', { class: 'rgb-effect-hint', text: 'Fast' }),
                    ]),
                    el('div', { class: 'rgb-zone-row' }, [
                      el('span', { class: 'rgb-zone-label', text: 'Applies to' }),
                      ...RGB_ZONES.map((def) => el('label', { class: 'rgb-zone-on' }, [
                        el('input', {
                          type: 'checkbox',
                          checked: effectTargets.includes(def.id) || undefined,
                          'aria-label': def.label + ' applies',
                          disabled: effectInputsOff,
                          onChange: (event: Event) => {
                            clearSelection();
                            const checked = (event.target as HTMLInputElement).checked;
                            effectTargets = checked
                              ? [...effectTargets, def.id]
                              : effectTargets.filter((id) => id !== def.id);
                            draw();
                          },
                        }),
                        el('span', { text: def.label }),
                      ])),
                      ...(effectTargets.length === 0 ? [el('span', { class: 'rgb-effect-hint', text: 'Choose at least one zone to play an effect.' })] : []),
                    ]),
                  ]),
                  el('p', { class: 'rgb-native-note', text: 'Custom themes and import/export are not available in Arc Power yet.' }),
                ]),
              ] : activeTab === 'fans' ? [
                zoneCard(defFor('fan1'), inputsOff),
                zoneCard(defFor('fan2'), inputsOff),
              ] : [
                zoneCard(defFor(activeTab), inputsOff),
              ]),
              el('p', { class: 'rgb-native-note', text: 'Off sends black to every LED.' }),
            ] : []),
            ...(view.showNativeControls ? [profilesSection()] : []),
            el('div', { class: 'rgb-actions' }, [
              ...view.actions.map((action) => {
                if (action.id === 'intel-apply-zones') {
                  return el('button', {
                    class: 'btn btn-primary rgb-native-action',
                    type: 'button',
                    text: action.label,
                    'aria-label': action.label,
                    disabled: avail.apply ? undefined : true,
                    onClick: () => {
                      const snapshot = cloneZones(zoneState);
                      void applyZones(snapshot, (applied) => { ackedZones = cloneZones(applied); });
                    },
                  });
                }
                if (action.id === 'intel-off') {
                  return el('button', {
                    class: 'btn rgb-native-action',
                    type: 'button',
                    text: action.label,
                    'aria-label': action.label,
                    disabled: avail.off ? undefined : true,
                    onClick: () => {
                      const off = allOffZones(zoneState);
                      void applyZones(off, (applied) => { ackedZones = cloneZones(applied); });
                    },
                  });
                }
                if (action.id === 'intel-effect-play') {
                  return el('button', {
                    class: 'btn btn-primary rgb-native-action',
                    type: 'button',
                    text: action.label,
                    'aria-label': action.label,
                    hidden: playing || undefined,
                    disabled: playEnabled ? undefined : true,
                    onClick: () => { void playEffect(); },
                  });
                }
                if (action.id === 'intel-effect-stop') {
                  return el('button', {
                    class: 'btn btn-danger rgb-native-action',
                    type: 'button',
                    text: action.label,
                    'aria-label': action.label,
                    hidden: playing ? undefined : true,
                    disabled: avail.stop ? undefined : true,
                    onClick: () => { void stopEffect(); },
                  });
                }
                return el('button', {
                  class: 'btn rgb-vendor-app',
                  type: 'button',
                  text: action.label,
                  'aria-label': action.label,
                  disabled: avail.vendor ? undefined : true,
                  onClick: async () => {
                    if (!vendorKey) return;
                    openFailed = false;
                    try {
                      await api.rgbVendorOpen(vendorKey);
                    } catch {
                      openFailed = true;
                      draw();
                    }
                  },
                });
              }),
            ]),
          ]),
        ]),
      );
    }

    draw();
    if (board && vendorKey) {
      void api.rgbVendorStatus(vendorKey)
        .then((status) => {
          vendorStatus = status;
          draw();
        })
        .catch(() => {
          vendorStatus = null;
          draw();
        });
      if (board.controls === 'native') {
        void api.intelRgbStatus()
          .then((status) => {
            const reported = (status as { state?: unknown } | null)?.state;
            nativeStatus = reported === 'native-ready' || reported === 'controller-not-found' || reported === 'controller-ambiguous'
              ? reported
              : 'unknown';
            draw();
          })
          .catch(() => {
            nativeStatus = 'unknown';
            draw();
          });
        const syncEffectStatus = (): void => {
          void api.intelRgbEffectStatus()
            .then((status) => {
              if (generation !== rgbRenderGeneration) return;
              const reported = (status as { state?: unknown } | null)?.state;
              effectUiState = reported === 'playing' ? 'playing' : reported === 'failed' ? 'failed' : 'stopped';
              rgbLeaveEffectPlaying = effectUiState === 'playing';
              const syncedEffect = (status as { effect?: unknown } | null)?.effect;
              playingEffectId = syncedEffect === 'breathe' || syncedEffect === 'rainbow' ? syncedEffect : null;
              if (effectUiState === 'playing' && !previewSnapshot) {
                const effectId = (status as { effect?: unknown } | null)?.effect;
                const startupProfile = startupRgbProfileId
                  ? profilesList.find((p) => p.id === startupRgbProfileId)
                  : undefined;
                if (startupProfile && (effectId === undefined || startupProfile.effect.kind === effectId)) {
                  previewSnapshot = {
                    zones: cloneZones(startupProfile.zones),
                    effect: startupProfile.effect.kind,
                    speed: startupProfile.effect.speed,
                    targets: [...startupProfile.effect.targets],
                  };
                } else {
                  // Not identifiable as the startup profile: best-effort
                  // snapshot from staged controls (preview-only, never writes).
                  previewSnapshot = {
                    zones: cloneZones(zoneState),
                    effect: effectKind,
                    speed: effectSpeed,
                    targets: [...effectTargets],
                  };
                }
              }
              if (effectUiState !== 'playing') previewSnapshot = null;
              draw();
              if (effectUiState === 'playing') schedulePoll();
            })
            .catch(() => {});
        };
        void api.rgbProfileList()
          .then((env) => {
            if (generation !== rgbRenderGeneration) return;
            const data = env as RgbProfileListData | null;
            profilesList = Array.isArray(data?.profiles) ? data.profiles : [];
            startupRgbProfileId = typeof data?.startupRgbProfileId === 'string' ? data.startupRgbProfileId : null;
            profilesAvailable = data?.available === true;
            profilesLoadState = profilesAvailable ? 'ready' : 'unavailable';
            draw();
          })
          .catch(() => {
            if (generation !== rgbRenderGeneration) return;
            profilesAvailable = false;
            profilesLoadState = 'failed';
            draw();
          })
          .finally(() => { syncEffectStatus(); });
      }
    }
  },

  leave() {
    rgbRenderGeneration += 1;
    if (rgbEffectPollTimer !== null) {
      clearTimeout(rgbEffectPollTimer);
      rgbEffectPollTimer = null;
    }
    if (rgbLeaveEffectPlaying) {
      rgbLeaveEffectPlaying = false;
      void api.intelRgbEffectStop().catch(() => {});
    } else {
      // Any Play still in flight belongs to the departed visit: mark
      // every pending owner so its ack cleans up instead of adopting.
      rgbPlayCoordinator.markAllDeparted();
    }
  },
};