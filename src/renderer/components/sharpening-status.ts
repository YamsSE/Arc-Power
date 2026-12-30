// B5: effect availability (pure, DOM-free).
//
// The capture pause is a BUILD statement, never a per-system finding:
// RuntimeOptions::production hardcodes allow_capture_overlay/allow_asr_capture
// (the second-composition-surface safety stop), and it is not a hardware probe.
// The backend therefore ships the fact as TWO independent stable booleans -
// `capturePaused` for Scale (AIS) and `asrPaused` for Arc Super Resolution - on
// the sharpening state, and the ASR state carries its own `asrPaused`. The
// renderer gates each effect on ITS OWN boolean, never on the reason copy (a
// string match breaks on the first copy edit and cannot tell a build limitation
// from a driver error).
//
// The Scale ENTRY POINT is derived, never stored: one available effect is
// enough to offer it, so a build that opens ASR while the overlay stays paused
// can still start ASR.
//
// A payload without the member (older backends, the Electron dev provider, the
// native mock) means "not paused": gating on a MISSING field would disable an
// effect everywhere instead of only where capture is genuinely absent. The
// renderer's own "has the flag arrived yet" bit is a SEPARATE concern and lives
// in postprocessSelectionAvailabilityUntilKnown: it is readiness, not a second
// reading of the payload's absent member.

export const CAPTURE_PAUSED_SCALE_NOTE = "Screen capture is not included in this build, so Scale is unavailable.";
export const CAPTURE_PAUSED_ASR_NOTE = "Screen capture is not included in this build, so Arc Super Resolution is unavailable.";

export interface PostprocessCaptureStatus {
  capturePaused?: boolean | null;
  asrPaused?: boolean | null;
}

export interface PostprocessScaleAvailability {
  enabled: boolean;
  /** Empty when the effect is available; the one sentence explaining the pause otherwise. */
  note: string;
}

const AVAILABLE: PostprocessScaleAvailability = Object.freeze({ enabled: true, note: '' });

/** Scale (the AIS overlay) availability from its own gate (absent = available). */
export function postprocessScaleAvailability(
  status: PostprocessCaptureStatus | null | undefined,
): PostprocessScaleAvailability {
  if (status?.capturePaused === true) return { enabled: false, note: CAPTURE_PAUSED_SCALE_NOTE };
  return { enabled: true, note: '' };
}

/** Arc Super Resolution availability from its own gate (absent = available). */
export function postprocessAsrAvailability(
  status: PostprocessCaptureStatus | null | undefined,
): PostprocessScaleAvailability {
  if (status?.asrPaused === true) return { enabled: false, note: CAPTURE_PAUSED_ASR_NOTE };
  return { enabled: true, note: '' };
}

/**
 * The Scale entry point: a session can start while EITHER effect is available.
 * It is derived from the two per-effect gates - never stored, and never a third
 * payload boolean - so the per-provider split stays the only source of truth.
 * When both are paused the Scale sentence is the one the paused runtime
 * publishes as its status reason.
 */
export function postprocessSelectionAvailability(
  status: PostprocessCaptureStatus | null | undefined,
): PostprocessScaleAvailability {
  const scale = postprocessScaleAvailability(status);
  if (scale.enabled) return AVAILABLE;
  return postprocessAsrAvailability(status).enabled ? AVAILABLE : scale;
}

export interface PostprocessScaleReadiness {
  /** False until the surface has received a sharpening payload carrying the flags. */
  known: boolean;
  status: PostprocessCaptureStatus | null | undefined;
}

/**
 * Scale entry-point availability for a surface that may not have read the
 * backend yet.
 *
 * `known` is the surface's own "a payload has landed" bit, and it is NOT part
 * of postprocessSelectionAvailability: an absent member on a payload that HAS
 * landed still means available (older backends, the dev provider, the native
 * mock). But before that payload lands, absent means "not yet known", and an
 * unknown state must never imply availability - that would leave Scale
 * pressable for one IPC round trip on a capture-less build, which is the bug
 * this gate exists for.
 */
export function postprocessSelectionAvailabilityUntilKnown(
  readiness: PostprocessScaleReadiness | null | undefined,
): PostprocessScaleAvailability {
  if (readiness?.known !== true) return { enabled: false, note: '' };
  return postprocessSelectionAvailability(readiness.status);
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
