// Arc Power - read-only Auto-OC journal probe (main process, electron-free).
//
// The native host blocks its boot apply while an Auto-OC sweep journal is
// pending (auto-oc-journal.json beside settings.json). The compatibility
// service and the legacy --boot-apply logon task can apply a profile too, so
// they need the same gate. This module only READS the sidecar: it never
// writes or deletes it (the native recovery owns the file).
//
// Rules (aligned with the native AutoOcJournalStore::pending contract):
//   - no durable directory, or no journal file (missing dir / ENOENT) is NOT
//     pending - there is nothing a recovery could own;
//   - a PRESENT but unreadable, unparsable or schema/phase-invalid file is
//     pending (fail closed), because a corrupt record may describe an
//     unrecovered sweep;
//   - schemaVersion 2 carries a VF block whose three curves must be readable
//     and equal-length, so a corrupt VF recovery record also fails closed;
//   - a schemaVersion 2 `stage:"manual"` record (the host's tuning lease) is
//     valid WITHOUT a vf block and may carry only `stockVfCurve`.

import fs from 'node:fs';
import path from 'node:path';

export const AUTO_OC_JOURNAL_FILE = 'auto-oc-journal.json';
/** Schema v1 is the staged scalar sweep. */
export const AUTO_OC_JOURNAL_SCHEMA_VERSION = 1;
/** Schema v2 adds the VF-curve journal block; v1 journals stay valid. */
export const AUTO_OC_JOURNAL_SCHEMA_VERSION_VF = 2;

const VF_JOURNAL_MAX_POINTS = 32;
const VF_JOURNAL_MAX_FREQ_MHZ = 10000;

/** The range-independent curve shape the native journal validates. */
function isVfJournalCurve(points) {
  if (!Array.isArray(points) || points.length < 2 || points.length > VF_JOURNAL_MAX_POINTS) return false;
  return points.every((point, index) => {
    if (!point || typeof point !== 'object' || Array.isArray(point)) return false;
    if (!Number.isFinite(point.voltageV) || !Number.isFinite(point.freqMhz)) return false;
    if (!Number.isInteger(point.freqMhz)
      || point.freqMhz < 0 || point.freqMhz > VF_JOURNAL_MAX_FREQ_MHZ) return false;
    if (index === 0) return true;
    const previous = points[index - 1];
    return point.voltageV > previous.voltageV && point.freqMhz >= previous.freqMhz;
  });
}

/** Return an error string when the v2 VF block is unusable, else null. */
function vfJournalError(journal) {
  const vf = journal.vf;
  if (!vf || typeof vf !== 'object' || Array.isArray(vf)) return 'missing vf block';
  if (!isVfJournalCurve(vf.stockCurve)) return 'invalid vf.stockCurve';
  if (!isVfJournalCurve(vf.restoreCurve)) return 'invalid vf.restoreCurve';
  if (!isVfJournalCurve(vf.verifiedCurve)) return 'invalid vf.verifiedCurve';
  if (vf.stockCurve.length !== vf.restoreCurve.length
    || vf.stockCurve.length !== vf.verifiedCurve.length) {
    return 'vf curves have different lengths';
  }
  if (![0, 10, 20, 30].includes(vf.voltageTrialMv)) return 'invalid vf.voltageTrialMv';
  if (!Number.isInteger(vf.step) || vf.step < 0 || vf.step > 64) return 'invalid vf.step';
  if (!Number.isInteger(vf.pointIndex) || vf.pointIndex < -1 || vf.pointIndex >= vf.stockCurve.length) {
    return 'invalid vf.pointIndex';
  }
  if (!Number.isFinite(vf.targetFreqMhz) || vf.targetFreqMhz < 0 || vf.targetFreqMhz > VF_JOURNAL_MAX_FREQ_MHZ) {
    return 'invalid vf.targetFreqMhz';
  }
  if (!Number.isFinite(vf.pointVoltageV)) return 'invalid vf.pointVoltageV';
  return null;
}

/**
 * @param {string|undefined|null} dir the durable data directory (store.dir)
 * @returns {{ state: 'missing'|'pending'|'completed'|'invalid', journal: object|null, error: string|null }}
 */
export function readAutoOcJournal(dir) {
  if (typeof dir !== 'string' || dir.length === 0) {
    // A store without a durable directory (unit harnesses, an unstaged run)
    // has no journal to own. The native store's missing root is not pending
    // either.
    return { state: 'missing', journal: null, error: null };
  }
  const file = path.join(dir, AUTO_OC_JOURNAL_FILE);
  let text;
  try {
    text = fs.readFileSync(file, 'utf8');
  } catch (error) {
    if (error && error.code === 'ENOENT') return { state: 'missing', journal: null, error: null };
    return { state: 'invalid', journal: null, error: String(error && error.message ? error.message : error) };
  }
  let journal;
  try {
    journal = JSON.parse(text);
  } catch {
    return { state: 'invalid', journal: null, error: 'invalid JSON' };
  }
  if (!journal || typeof journal !== 'object' || Array.isArray(journal)) {
    return { state: 'invalid', journal: null, error: 'journal is not an object' };
  }
  if (journal.schemaVersion !== AUTO_OC_JOURNAL_SCHEMA_VERSION
    && journal.schemaVersion !== AUTO_OC_JOURNAL_SCHEMA_VERSION_VF) {
    return { state: 'invalid', journal: null, error: 'unsupported schemaVersion: ' + String(journal.schemaVersion) };
  }
  if (typeof journal.phase !== 'string' || journal.phase.length === 0) {
    return { state: 'invalid', journal: null, error: 'missing phase' };
  }
  if (journal.schemaVersion === AUTO_OC_JOURNAL_SCHEMA_VERSION_VF) {
    if (journal.stage === 'manual') {
      // A manual tuning lease restores a recorded curve, if any, and never
      // claims a VF sweep. Mirror the native journal's manual-stage rules.
      if (journal.vf !== undefined) {
        return { state: 'invalid', journal: null, error: 'a manual journal cannot carry a vf block' };
      }
      if (journal.stockVfCurve !== undefined && !isVfJournalCurve(journal.stockVfCurve)) {
        return { state: 'invalid', journal: null, error: 'invalid stockVfCurve' };
      }
    } else {
      const error = vfJournalError(journal);
      if (error) return { state: 'invalid', journal: null, error };
    }
  }
  return {
    state: journal.phase === 'completed' ? 'completed' : 'pending',
    journal,
    error: null,
  };
}

/**
 * True when a boot apply must be skipped. Fail closed: only a missing file or
 * a completed record permits the apply.
 * @param {string|undefined|null} dir
 */
export function autoOcJournalPending(dir) {
  const read = readAutoOcJournal(dir);
  return read.state === 'pending' || read.state === 'invalid';
}
