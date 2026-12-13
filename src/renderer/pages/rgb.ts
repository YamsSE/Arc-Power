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
  rgbEffectPlayPayload,
  rgbHexToChannels,
  rgbTargetDeviceId,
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

let rgbRenderGeneration = 0;
let rgbEffectPollTimer: ReturnType<typeof setTimeout> | null = null;
let rgbLeaveEffectPlaying = false;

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
    let lastAppliedZones: RgbZonesState = defaultRgbZonesState();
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

    function clearPreset(): void {
      selectedPresetId = null;
      previewOverride = null;
      highlightedZone = null;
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
        effectUiState = reported === 'playing' ? 'playing' : reported === 'failed' ? 'failed' : 'stopped';
        if (effectUiState !== 'playing') previewSnapshot = null;
        rgbLeaveEffectPlaying = effectUiState === 'playing';
        draw();
        if (effectUiState === 'playing') schedulePoll();
      } catch {
        // One failed sync surfaces via the next user action; no poll storm.
      }
    }

    async function applyZones(zones: RgbZonesState, remember: (applied: RgbZonesState) => void): Promise<void> {
      if (nativeBusy) return;
      nativeBusy = true;
      sendFailed = false;
      draw();
      try {
        await api.intelRgbSet({ zones: rgbZonesPayload(zones) });
        remember(zones);
        previewOverride = null;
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
      const snapshot: PreviewSnapshot = {
        zones: cloneZones(zoneState),
        effect: effectKind,
        speed: effectSpeed,
        targets: [...effectTargets],
      };
      draw();
      try {
        await api.intelRgbEffectPlay(rgbEffectPlayPayload({
          effect: effectKind,
          targets: effectTargets,
          speed: effectSpeed,
          colourHex: effectColourHex,
          zones: zoneState,
          restoreZones: lastAppliedZones,
        }));
        previewSnapshot = snapshot;
        previewOverride = null;
        effectUiState = 'playing';
        rgbLeaveEffectPlaying = true;
        schedulePoll();
      } catch {
        effectUiState = 'stopped';
        rgbLeaveEffectPlaying = false;
        playFailedCopy = true;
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
        previewSnapshot = null;
        previewOverride = cloneZones(lastAppliedZones);
        rgbLeaveEffectPlaying = false;
        playFailedCopy = false;
      } catch {
        effectUiState = 'failed';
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
                clearPreset();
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
                clearPreset();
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
              clearPreset();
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
              clearPreset();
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
      const stagedText = JSON.stringify(rgbZonesPayload(zoneState)) === JSON.stringify(rgbZonesPayload(lastAppliedZones))
        ? 'Applied to controller.'
        : 'Staged changes — not sent yet. Press Apply zones or Play.';
      const statusText = nativeBusy
        ? 'Sending…'
        : playing
          ? 'Playing preview — inputs locked until Stop.'
          : failed
            ? 'Last send failed — check the lighting, then try again.'
            : stagedText;
      const bannerText = playing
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
            clearPreset();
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
                  el('h3', { class: 'rgb-panel-heading', text: 'Built-in presets' }),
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
                          clearPreset();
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
                          clearPreset();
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
                            clearPreset();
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
                      void applyZones(snapshot, (applied) => { lastAppliedZones = cloneZones(applied); });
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
                      void applyZones(off, (applied) => { lastAppliedZones = cloneZones(applied); });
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
        void api.intelRgbEffectStatus()
          .then((status) => {
            const reported = (status as { state?: unknown } | null)?.state;
            effectUiState = reported === 'playing' ? 'playing' : reported === 'failed' ? 'failed' : 'stopped';
            rgbLeaveEffectPlaying = effectUiState === 'playing';
            draw();
            if (effectUiState === 'playing') schedulePoll();
          })
          .catch(() => {});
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
    }
  },
};