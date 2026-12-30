// Renderer-wide display formatting for global keyboard shortcuts.
//
// Stored accelerators stay exactly as each backing store expects them:
// overlay settings persist legacy single-letter shorthand ('o') and the
// 'None' off sentinel, while recording settings persist '' for off. Only the
// human-readable presentation is centralized here, so every surface reads the
// same chord identically (Control+O, None).

/** Canonical label for a shortcut that is turned off. */
export const HOTKEY_OFF_LABEL = 'None';

const MODIFIER_ORDER = ['Control', 'Alt', 'Shift'] as const;
type CanonicalModifier = (typeof MODIFIER_ORDER)[number];

function canonicalModifier(token: string): CanonicalModifier | null {
  const lower = token.toLowerCase();
  if (lower === 'control' || lower === 'ctrl') return 'Control';
  if (lower === 'alt') return 'Alt';
  if (lower === 'shift') return 'Shift';
  return null;
}

function canonicalKey(token: string): string {
  if (/^[a-z0-9]$/i.test(token)) return token.toUpperCase();
  if (/^f(?:[1-9]|1[0-9]|2[0-4])$/i.test(token)) return token.toUpperCase();
  return token;
}

/** True when a stored shortcut value means "off" ('' or the 'None' sentinel). */
export function isHotkeyOff(value: string | null | undefined): boolean {
  const text = (value ?? '').trim();
  return text === '' || text.toLowerCase() === 'none';
}

/**
 * One display form for every global shortcut: legacy overlay shorthand 'o'
 * reads 'Control+O'; off values ('' / 'None') read HOTKEY_OFF_LABEL; stored
 * chords keep canonical modifier names/order and key casing. This only
 * formats presentation - it never returns a persistence value.
 */
export function formatAccelerator(value: string | null | undefined): string {
  const raw = (value ?? '').trim();
  if (isHotkeyOff(raw)) return HOTKEY_OFF_LABEL;
  if (/^[A-Za-z]$/.test(raw)) return `Control+${raw.toUpperCase()}`;
  const parts = raw.split('+').map((part) => part.trim()).filter(Boolean);
  if (parts.length >= 2) {
    const modifiers: CanonicalModifier[] = [];
    let key: string | null = null;
    for (const part of parts) {
      const modifier = canonicalModifier(part);
      if (modifier) {
        if (!modifiers.includes(modifier)) modifiers.push(modifier);
      } else {
        key = part;
      }
    }
    if (modifiers.length > 0 && key) {
      modifiers.sort((a, b) => MODIFIER_ORDER.indexOf(a) - MODIFIER_ORDER.indexOf(b));
      return `${modifiers.join('+')}+${canonicalKey(key)}`;
    }
  }
  return raw;
}
