// Arc Power - the Arc Hibernation Fix card's copy (pure, DOM-free).
//
// A3: the loading note lives here so the card and its test assert ONE exact
// string instead of two copies drifting apart.
//
// A4: fan-resume:set can fail with a sentence written for a log, not a user.
// The one that reached the card in practice is
// "fan probe verdict is not cached" - the capability cache is keyed by
// driverVersion|deviceKey (src-tauri/src/backend/gpu_capabilities.rs), so a
// driver update drops the verdict and the next fan read has to probe again.
// The mapping below matches on a substring and passes everything else through
// unchanged, so an unrecognised failure reads exactly as it does today.

/** The note shown while a fan-resume status read is in flight. */
export function fanResumeLoadingNote(): string {
  return 'Checking saved fan settings…';
}

/** The honest note for a status read that failed for an unknown reason. */
export function fanResumeUnavailableNote(): string {
  return 'Fan resume status is unavailable.';
}

/** The user-facing sentence for an uncached/again-needed fan capability probe. */
const FAN_SUPPORT_RECHECK =
  "Arc Power needs to re-check this GPU's fan support. Restart Arc Power, then try again.";

/**
 * Translate a fan-resume failure into user-facing copy.
 *
 * - an uncached fan-probe verdict ("not cached" / "fan probe") -> the restart
 *   guidance, because the only cure is a fresh capability probe;
 * - anything else with a message (including "identity changed") -> unchanged;
 * - nothing usable -> the generic unavailable note.
 */
export function fanResumeErrorMessage(error: unknown): string {
  const raw = error instanceof Error
    ? error.message
    : typeof error === 'string'
      ? error
      : '';
  const message = raw.trim();
  if (message.length === 0) return fanResumeUnavailableNote();
  const lower = message.toLowerCase();
  if (lower.includes('not cached') || lower.includes('fan probe')) return FAN_SUPPORT_RECHECK;
  return message;
}
