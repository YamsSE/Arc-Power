// Arc Power - the "graphics settings aren't available" presentation (pure,
// DOM-free).
//
// The graphics:get / graphics:apply payload MAY carry
//   "unavailable": { "code": "...", "message": "..." }
// for an adapter the Intel driver cannot own (P2's denial payloads, the
// OS-only row, and the IGCL open/read failures). The member is ABSENT when the
// driver genuinely reports zero 3D features: absence is what keeps the four
// "Not supported on this GPU." cards untouched, so every consumer must start
// here rather than reading the degraded all-false shape directly.
//
// The channel itself succeeded, so none of this copy is an error path: the
// renderer shows one neutral banner instead of the four driver cards (a card
// per control would say "not supported" four times for one reason the user
// cannot act on) and constructs no Apply/Reset controls, because an unavailable
// state carries no values to compute a draft from.
//
// RTSS honesty: P2's denial payload reports frameLimit:false with
// frameLimitSource "igcl" - a non-Intel row does not report an RTSS read - so
// no sentence here may claim or imply RTSS frame limiting is available.
import type { GraphicsState } from '../types.ts';

/** The member as read from the payload; a plain string code plus the driver's own message. */
export interface GraphicsUnavailable {
  code: string;
  message: string;
}

export interface GraphicsUnavailableBanner {
  title: string;
  /** One sentence naming the adapter and, where the driver said so, its message. */
  reason: string;
  /** "Adapter: <name>" - the user must be able to tell which row this is. */
  adapter: string;
}

export const GRAPHICS_UNAVAILABLE_TITLE = "Graphics settings aren't available for this adapter";

/** The member, or null when the state is not in the unavailable shape. */
export function graphicsUnavailable(
  state: GraphicsState | null | undefined,
): GraphicsUnavailable | null {
  const member = state?.unavailable;
  if (!member || typeof member !== 'object') return null;
  const code = typeof member.code === 'string' ? member.code : '';
  const message = typeof member.message === 'string' ? member.message : '';
  return { code, message };
}

/** Collapse whitespace so a multi-line driver message stays one sentence. */
function oneLine(text: string): string {
  return text.split(/\s+/).filter((part) => part.length > 0).join(' ');
}

/**
 * The sentence for one code. The five closed codes get five distinct
 * sentences: they describe different machines and different remedies, and a
 * single "unavailable" sentence would hide which one the user is on.
 */
function reasonFor(unavailable: GraphicsUnavailable, adapterName: string): string {
  const adapter = adapterName.length > 0 ? adapterName : 'this adapter';
  // A sentence that starts with the adapter name needs a capital when the
  // name is the fallback phrase.
  const subject = adapterName.length > 0 ? adapter : 'This adapter';
  const message = oneLine(unavailable.message);
  switch (unavailable.code) {
    case 'os-only-row':
      return `${subject} is listed by Windows, but it exposes no Intel graphics driver controls.`;
    case 'unsupported-vendor':
      return `${subject} is not managed by the Intel graphics driver.`;
    case 'igcl-open-failed':
      return message.length > 0
        ? `Arc Power could not open the Intel graphics driver for ${adapter}: ${message}`
        : `Arc Power could not open the Intel graphics driver for ${adapter}.`;
    case 'igcl-feature-read-failed':
      return `The Intel graphics driver is present for ${adapter}, but its 3D capabilities could not be read.`;
    case 'igcl-runtime-missing':
      return `The Intel graphics runtime was not found, so the driver controls for ${adapter} are unavailable.`;
    default:
      return `Graphics settings are unavailable for ${adapter} on this system.`;
  }
}

/** The one banner the page renders for an unavailable state, or null when the member is absent. */
export function graphicsUnavailableBanner(
  state: GraphicsState | null | undefined,
  adapterName: string,
): GraphicsUnavailableBanner | null {
  const unavailable = graphicsUnavailable(state);
  if (!unavailable) return null;
  const name = adapterName.trim();
  return {
    title: GRAPHICS_UNAVAILABLE_TITLE,
    reason: reasonFor(unavailable, name),
    adapter: `Adapter: ${name.length > 0 ? name : 'Unknown adapter'}`,
  };
}
