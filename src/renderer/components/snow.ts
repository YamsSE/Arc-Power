// Arc Power - Christmas snow layer + the sidebar snow toggle.
//
// One fixed, click-through canvas paints small flakes behind the app chrome
// (z-index 35: below the dock at 40, the titlebar/classic sidebar at 36, and
// far below modals/toasts). Drawing is class-free canvas work, so the
// renderer CSP never sees an injected <style>.
import { svgEl } from '../dom.ts';
import {
  isChristmasSeason,
  readSnowPreference,
  resolveSnowPreference,
  writeSnowPreference,
} from '../pure/christmas.ts';

export const SNOW_CANVAS_CLASS = 'snow-canvas';
export const SNOW_Z_INDEX = 35;
export const SNOW_FRAME_MS = 33;
export const SNOW_MAX_DPR = 2;
export const SNOW_PARTICLE_AREA = 24000;
export const SNOW_PARTICLE_MIN = 28;
export const SNOW_PARTICLE_MAX = 90;
export const SNOW_REDUCED_MOTION_CAP = 40;

export interface SnowFlake {
  x: number;
  y: number;
  radius: number;
  opacity: number;
  fallSpeed: number;
  swayPhase: number;
  swayAmplitude: number;
}

/** Flake colour by theme: cool white on dark chrome, slate on light. */
export function snowFlakeRgb(theme: string): string {
  return theme === 'light' ? '82,96,140' : '239,241,255';
}

/** Density by viewport area, clamped to the approved 28..90 (40 when reduced). */
export function snowParticleCount(width: number, height: number, reducedMotion = false): number {
  if (!(width > 0) || !(height > 0)) return 0;
  const count = Math.round((width * height) / SNOW_PARTICLE_AREA);
  const clamped = Math.max(SNOW_PARTICLE_MIN, Math.min(SNOW_PARTICLE_MAX, count));
  return reducedMotion ? Math.min(SNOW_REDUCED_MOTION_CAP, clamped) : clamped;
}

/** One flake: radius .7-2.2 px, opacity .15-.45, fall 14-50 px/s, sine sway. */
export function snowFlakeSpec(random: () => number, width: number, height: number): SnowFlake {
  return {
    x: random() * width,
    y: random() * height,
    radius: 0.7 + random() * 1.5,
    opacity: 0.15 + random() * 0.3,
    fallSpeed: 14 + random() * 36,
    swayPhase: random() * Math.PI * 2,
    swayAmplitude: 6 + random() * 10,
  };
}

export interface SnowLayerOptions {
  document?: Document;
  window?: Window;
}

export interface SnowLayer {
  canvas: HTMLCanvasElement;
  setEnabled: (enabled: boolean) => void;
  isEnabled: () => boolean;
  refreshTheme: () => void;
  destroy: () => void;
}

export function createSnowLayer(options: SnowLayerOptions = {}): SnowLayer {
  const doc = options.document ?? document;
  const win = options.window ?? window;
  const canvas = doc.createElement('canvas');
  canvas.className = SNOW_CANVAS_CLASS;
  canvas.setAttribute('aria-hidden', 'true');
  doc.body.append(canvas);
  const ctx = canvas.getContext('2d');
  const reducedMotion = typeof win.matchMedia === 'function'
    && win.matchMedia('(prefers-reduced-motion: reduce)').matches === true;

  let enabled = false;
  let raf: number | null = null;
  let lastFrame: number | null = null;
  let width = 0;
  let height = 0;
  let flakes: SnowFlake[] = [];

  const currentTheme = (): string => doc.documentElement?.dataset?.theme ?? 'classic';

  const draw = (): void => {
    if (!ctx || width <= 0 || height <= 0) return;
    ctx.clearRect(0, 0, width, height);
    const rgb = snowFlakeRgb(currentTheme());
    for (const flake of flakes) {
      ctx.fillStyle = `rgba(${rgb},${flake.opacity})`;
      ctx.beginPath();
      ctx.arc(flake.x, flake.y, flake.radius, 0, Math.PI * 2);
      ctx.fill();
    }
  };

  const clearFrame = (): void => {
    if (!ctx) return;
    ctx.clearRect(0, 0, width, height);
  };

  const layout = (): void => {
    width = Math.max(0, Math.round(win.innerWidth || doc.documentElement?.clientWidth || 0));
    height = Math.max(0, Math.round(win.innerHeight || doc.documentElement?.clientHeight || 0));
    const dpr = Math.min(SNOW_MAX_DPR, Math.max(1, win.devicePixelRatio || 1));
    canvas.width = Math.round(width * dpr);
    canvas.height = Math.round(height * dpr);
    canvas.style.width = width + 'px';
    canvas.style.height = height + 'px';
    ctx?.setTransform(dpr, 0, 0, dpr, 0, 0);
    flakes = Array.from(
      { length: snowParticleCount(width, height, reducedMotion) },
      () => snowFlakeSpec(Math.random, width, height),
    );
  };

  const step = (dt: number): void => {
    for (const flake of flakes) {
      flake.swayPhase += dt * 0.8;
      flake.x += Math.sin(flake.swayPhase) * flake.swayAmplitude * dt;
      flake.y += flake.fallSpeed * dt;
      if (flake.y > height + 4) {
        flake.y = -4;
        flake.x = Math.random() * width;
      }
      if (flake.x < -8) flake.x = width + 8;
      else if (flake.x > width + 8) flake.x = -8;
    }
  };

  const frame = (now: number): void => {
    raf = null;
    if (!enabled || doc.hidden) return;
    if (lastFrame === null) lastFrame = now - SNOW_FRAME_MS;
    if (now - lastFrame < SNOW_FRAME_MS) {
      raf = win.requestAnimationFrame(frame);
      return;
    }
    const dt = Math.min(0.05, (now - lastFrame) / 1000);
    lastFrame = now;
    step(dt);
    draw();
    raf = win.requestAnimationFrame(frame);
  };

  const start = (): void => {
    if (!enabled || reducedMotion || doc.hidden || raf !== null) return;
    lastFrame = null;
    raf = win.requestAnimationFrame(frame);
  };

  const stop = (): void => {
    if (raf !== null) win.cancelAnimationFrame(raf);
    raf = null;
  };

  const setEnabled = (next: boolean): void => {
    // Re-evaluating the season every minute must not reset a running layer.
    if (next === enabled) return;
    enabled = next;
    if (!next) {
      stop();
      clearFrame();
      return;
    }
    layout();
    if (reducedMotion) draw();
    else start();
  };

  const onVisibility = (): void => {
    if (doc.hidden) stop();
    else if (enabled) start();
  };
  const onFocus = (): void => {
    if (enabled && !doc.hidden) start();
  };
  const onResize = (): void => {
    if (!enabled) return;
    layout();
    if (reducedMotion) draw();
    else if (raf === null) start();
  };
  doc.addEventListener('visibilitychange', onVisibility);
  win.addEventListener('focus', onFocus);
  win.addEventListener('resize', onResize);

  // No layout at creation: a disabled layer must not allocate a full-viewport
  // backing store. setEnabled(true) lays out before the first frame.
  return {
    canvas,
    setEnabled,
    isEnabled: () => enabled,
    refreshTheme: () => {
      if (enabled) draw();
    },
    destroy: () => {
      stop();
      doc.removeEventListener('visibilitychange', onVisibility);
      win.removeEventListener('focus', onFocus);
      win.removeEventListener('resize', onResize);
      canvas.remove();
    },
  };
}

export interface SnowToggleOptions {
  document?: Document;
  storage?: Pick<Storage, 'getItem' | 'setItem'>;
  now?: () => Date;
  onChange?: (enabled: boolean) => void;
}

export interface SnowToggle {
  button: HTMLButtonElement;
  /** Re-evaluate the season/preference; returns whether the effect is on. */
  refresh: (at?: Date) => boolean;
}

/** The 24x24 ghost snowflake between Settings and the version group. */
export function createSnowToggle(options: SnowToggleOptions = {}): SnowToggle {
  const doc = options.document ?? document;
  const storage = options.storage ?? localStorage;
  const now = options.now ?? (() => new Date());
  const button = doc.createElement('button');
  button.className = 'sidebar-snow-btn';
  button.type = 'button';
  button.setAttribute('aria-label', 'Snow effect');
  button.title = 'Snow effect';
  const icon = svgEl('svg', {
    viewBox: '0 0 24 24', width: 14, height: 14, fill: 'none', stroke: 'currentColor',
    'stroke-width': 1.8, 'stroke-linecap': 'round', 'stroke-linejoin': 'round', 'aria-hidden': 'true',
  });
  icon.append(
    svgEl('path', { d: 'M12 2v20' }),
    svgEl('path', { d: 'M4 6l16 12' }),
    svgEl('path', { d: 'M20 6L4 18' }),
    svgEl('path', { d: 'M12 2l-2 2.5M12 2l2 2.5M12 22l-2-2.5M12 22l2-2.5' }),
  );
  button.append(icon);

  let season = false;
  const refresh = (at: Date = now()): boolean => {
    season = isChristmasSeason(at);
    button.hidden = !season;
    const enabled = resolveSnowPreference(readSnowPreference(storage), at);
    button.setAttribute('aria-pressed', String(enabled));
    return enabled;
  };
  button.addEventListener('click', () => {
    if (!season) return;
    const at = now();
    const next = !resolveSnowPreference(readSnowPreference(storage), at);
    writeSnowPreference(next, storage);
    refresh(at);
    options.onChange?.(next);
  });
  refresh();
  return { button, refresh };
}
