// Shared game-artwork presentation rules.
//
// The game catalog carries artwork as either a small inline data URL (the
// executable icon / cached cover) or a deterministic "fallback-..." key. The
// banner, when the scan cached a local Steam/library image, is a data URL too.
// Both the Profiles page and the Dashboard's last-session card render those
// values, so the validation and the neutral placeholder live here instead of
// in each page.

const DATA_IMAGE_RE = /^data:image\/(?:png|jpeg|webp);base64,[A-Za-z0-9+/]+={0,2}$/;
const ARTWORK_KEY_RE = /^(?:local:arc-power|fallback-[a-z0-9_-]{1,48})$/;

/** 750 kB of UTF-16 payload - the catalog contract's artwork ceiling. */
export const MAX_GAME_ARTWORK_DATA_LENGTH = 750_000;
/** 12 MB of UTF-16 payload - the catalog contract's banner ceiling. */
export const MAX_GAME_BANNER_DATA_LENGTH = 12_000_000;

/** The neutral cover shipped with the renderer - never a broken image. */
export const GAME_ARTWORK_FALLBACK_SRC = './assets/game-cover-fallback.png';

export function isDataImage(value: unknown, maxLength: number): value is string {
  return typeof value === 'string' && value.length <= maxLength && DATA_IMAGE_RE.test(value);
}

/** A catalog artwork value that is safe to render as-is (data URL or key). */
export function isSafeArtworkKey(value: unknown): value is string {
  return typeof value === 'string' && ARTWORK_KEY_RE.test(value);
}

export function fallbackArtworkKey(label: string): string {
  return `fallback-${label.toLowerCase().replace(/[^a-z0-9]+/g, '-').slice(0, 32) || 'app'}`;
}

export function artworkTone(key: string): number {
  let hash = 0;
  for (const char of key) hash = ((hash << 5) - hash + char.charCodeAt(0)) | 0;
  return Math.abs(hash) % 5;
}

export function artworkInitials(label: string): string {
  return label.split(/[^A-Za-z0-9]+/).filter(Boolean).slice(0, 2)
    .map((part) => part[0].toUpperCase()).join('') || '?';
}

export interface GameArtworkModel {
  /** What the <img> should load: banner, artwork, or the neutral cover. */
  src: string;
  /** True only when a real catalog image is shown (drives the overlay). */
  hasArtwork: boolean;
  hasBanner: boolean;
  /** Stable dataset value used by tests and the tone class. */
  key: string;
  tone: number;
  initials: string;
}

/** Banner first (wide art), then the catalog artwork, then the neutral cover. */
export function gameArtworkModel(
  banner: string | null | undefined,
  artwork: string | null | undefined,
  label: string,
): GameArtworkModel {
  const hasBanner = isDataImage(banner, MAX_GAME_BANNER_DATA_LENGTH);
  const hasArtwork = isDataImage(artwork, MAX_GAME_ARTWORK_DATA_LENGTH);
  const src = hasBanner ? banner : hasArtwork ? artwork : GAME_ARTWORK_FALLBACK_SRC;
  return {
    src,
    hasArtwork: hasBanner || hasArtwork,
    hasBanner,
    key: isSafeArtworkKey(artwork) ? artwork : (hasArtwork ? artwork : fallbackArtworkKey(label)),
    tone: artworkTone(label),
    initials: artworkInitials(label),
  };
}
