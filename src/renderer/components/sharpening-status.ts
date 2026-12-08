// B5: Scale availability (pure, DOM-free).
//
// The capture pause is a BUILD statement, never a per-system finding:
// RuntimeOptions::production hardcodes allow_capture_overlay/allow_asr_capture
// to false on every machine (the second-composition-surface safety stop), and
// it is not a hardware probe. The backend therefore ships the fact as the
// stable boolean `capturePaused` on the sharpening state; the renderer must gate
// the Scale button on THAT, never on the reason copy (a string match breaks on
// the first copy edit and cannot tell a build limitation from a driver error).
//
// A payload without the member (older backends, the Electron dev provider, the
// native mock) means "not paused": gating on a MISSING field would disable
// Scale everywhere instead of only where capture is genuinely absent. The
// renderer's own "has the flag arrived yet" bit is a SEPARATE concern and lives
// in postprocessScaleAvailabilityUntilKnown: it is readiness, not a second
// reading of the payload's absent member.

export const CAPTURE_PAUSED_SCALE_NOTE = "Screen capture isn't included in this build, so Scale is unavailable.";

export interface PostprocessCaptureStatus {
  capturePaused?: boolean | null;
}

export interface PostprocessScaleAvailability {
  enabled: boolean;
  /** Empty when Scale is available; the one sentence explaining the pause otherwise. */
  note: string;
}

/** Scale availability from the backend's capture flag (absent = available). */
export function postprocessScaleAvailability(
  status: PostprocessCaptureStatus | null | undefined,
): PostprocessScaleAvailability {
  if (status?.capturePaused === true) return { enabled: false, note: CAPTURE_PAUSED_SCALE_NOTE };
  return { enabled: true, note: '' };
}

export interface PostprocessScaleReadiness {
  /** False until the surface has received a sharpening payload carrying the flag. */
  known: boolean;
  status: PostprocessCaptureStatus | null | undefined;
}

/**
 * Scale availability for a surface that may not have read the backend yet.
 *
 * `known` is the surface's own "a payload has landed" bit, and it is NOT part
 * of postprocessScaleAvailability: an absent member on a payload that HAS
 * landed still means available (older backends, the dev provider, the native
 * mock). But before that payload lands, absent means "not yet known", and an
 * unknown state must never imply availability - that would leave Scale
 * pressable for one IPC round trip on a capture-less build, which is the bug
 * this gate exists for.
 */
export function postprocessScaleAvailabilityUntilKnown(
  readiness: PostprocessScaleReadiness | null | undefined,
): PostprocessScaleAvailability {
  if (readiness?.known !== true) return { enabled: false, note: '' };
  return postprocessScaleAvailability(readiness.status);
}

/**
 * Whether the standalone pause note still adds information.
 *
 * The paused runtime publishes the pause sentence as the status reason and the
 * status line renders it, so showing the note too prints the same sentence
 * twice. The comparison is against the known paused copy this availability
 * carries, never against arbitrary status text.
 */
export function postprocessScaleNoteVisible(
  availability: PostprocessScaleAvailability,
  statusText: string,
): boolean {
  return availability.note.length > 0 && statusText.trim() !== availability.note;
}