// Standalone Electron equivalent of src-tauri/src/backend/session_provenance.rs.
//
// It answers one narrow question: what was the last effective voltage offset
// target Arc Power itself verified through a direct, manual, single-control
// scalar setter in this process? It is NOT a hardware read, NOT an
// authorization mechanism, and NOT tamper-resistant proof of human origin: the
// origin is an informational classification hint a compromised renderer could
// forge. Every admission rule fails closed, and "unknown" is a real answer.

export const VOLTAGE_CONTROL = 'gpuVoltOffsetV';

export const ORIGIN_MANUAL = 'manual';
export const ORIGIN_AUTOMATION = 'automation';
export const ORIGIN_UNKNOWN = 'unknown';

/** Validate the origin hint at the boundary; everything unrecognised is unknown. */
export function classifyOrigin(hint) {
  if (hint === ORIGIN_MANUAL) return ORIGIN_MANUAL;
  if (hint === ORIGIN_AUTOMATION) return ORIGIN_AUTOMATION;
  return ORIGIN_UNKNOWN;
}

/** A proven identity is the native canonical PCI key; nothing else is guessed. */
export function isProvenIdentity(identity) {
  if (typeof identity !== 'string') return false;
  const match = /^pci:(0x[0-9a-fA-F]{8}):(0x[0-9a-fA-F]{8})@(\d{1,3}):(\d{1,2})\.(\d)$/.exec(identity);
  if (!match) return false;
  const bus = Number(match[3]);
  const slot = Number(match[4]);
  const fn = Number(match[5]);
  if (bus > 255 || slot > 31 || fn > 7) return false;
  // Compared numerically, never textually: `00` and `0` are the same address,
  // so padding cannot smuggle the unusable 0:0.0 key past this check. The field
  // widths above match `is_proven_identity` in the Rust authority.
  return !(bus === 0 && slot === 0 && fn === 0);
}

export function createSessionProvenance() {
  const records = new Map();
  const floor = new Map();
  let closed = false;

  const clear = (identity) => { records.delete(identity); };

  return {
    /** Drop the record before dispatching anything that could change voltage. */
    invalidate(identity) {
      if (typeof identity === 'string') clear(identity);
    },
    /**
     * Publish one evidence packet bound to `sequence` (the active apply
     * transaction's sequence). Returns {recorded, reason}.
     *
     * Admission is all-or-nothing for a newer sequence: it either records or
     * clears the identity, so a newer rejected publish still invalidates
     * everything older. A sequence at or below the ordering barrier is a replay
     * or an overtaken publish and is refused without touching the barrier or
     * the newer record.
     */
    publish(draft, sequence) {
      if (closed) return { recorded: false, reason: 'closed' };
      const identity = draft?.identity;
      if (!isProvenIdentity(identity)) return { recorded: false, reason: 'bad-identity' };
      if (!Number.isSafeInteger(sequence) || sequence <= 0) return { recorded: false, reason: 'missing-sequence' };
      const previous = floor.get(identity);
      if (previous !== undefined && sequence <= previous) {
        // Replay or overtaken: refuse without advancing the barrier and without
        // clearing the newer record this packet lost to.
        return { recorded: false, reason: 'stale-sequence' };
      }
      floor.set(identity, sequence);

      const rejection = draft.origin !== ORIGIN_MANUAL ? 'not-manual'
        : draft.admission !== 'verified' ? 'not-verified'
        : draft.exactRoute !== true ? 'mixed-route'
        : typeof draft.effectiveV !== 'number' || !Number.isFinite(draft.effectiveV) ? 'bad-value'
        : null;
      if (rejection) {
        clear(identity);
        return { recorded: false, reason: rejection };
      }
      records.set(identity, draft.effectiveV);
      return { recorded: true, reason: null };
    },
    /** 'unknown' covers closed, never-recorded and invalidated states alike. */
    read(identity) {
      if (closed) return { state: 'unknown' };
      const value = records.get(identity);
      return typeof value === 'number' && Number.isFinite(value)
        ? { state: 'known', value }
        : { state: 'unknown' };
    },
    close() {
      records.clear();
      floor.clear();
      closed = true;
    },
    isClosed() { return closed; },
  };
}
