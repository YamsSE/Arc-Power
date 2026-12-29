// Auto Tuning progress-table PASS mapping (pure, DOM-free).
//
// A row only shows a verdict once it has one: passed+clean = check, any
// failure/step-back/hardware event = X, pending/testing/skipped = neutral.
import { AUTO_OC_ABORT_TEMP_C } from './auto-oc.ts';

export type AutoOcPassState = 'pass' | 'fail' | 'neutral';

export interface AutoOcPassMark {
  state: AutoOcPassState;
  glyph: '✓' | '✗' | '—';
  title: string;
}

export interface AutoOcPassHealth {
  wheaCount?: number | null;
  tdrCount?: number | null;
  artifactErrorCount?: number | null;
  /** Core step rows use the shorter count name. */
  artifactCount?: number | null;
  thresholdBreaches?: number | null;
  tempC?: number | null;
}

const NEUTRAL = new Set(['pending', 'applying', 'soaking', 'testing', 'running', 'waiting', '']);

/** Map a row state plus its health counters to the PASS cell. */
export function autoOcPassMark(state: string, health: AutoOcPassHealth = {}): AutoOcPassMark {
  const normalized = String(state || '').toLowerCase();
  if (NEUTRAL.has(normalized)) {
    return { state: 'neutral', glyph: '—', title: 'Waiting for a verdict' };
  }
  if (normalized === 'skipped') {
    return { state: 'neutral', glyph: '—', title: 'Skipped - no step was needed' };
  }
  if (normalized === 'applied') {
    return { state: 'neutral', glyph: '—', title: 'Applied - waiting for the validation window' };
  }
  const temperature = Number(health.tempC);
  const unhealthy = Number(health.wheaCount ?? 0) > 0
    || Number(health.tdrCount ?? 0) > 0
    || Number(health.artifactErrorCount ?? health.artifactCount ?? 0) > 0
    || Number(health.thresholdBreaches ?? 0) > 0
    || (Number.isFinite(temperature) && temperature > AUTO_OC_ABORT_TEMP_C);
  if (normalized === 'passed' && !unhealthy) {
    return { state: 'pass', glyph: '✓', title: 'Passed - clean health' };
  }
  if (normalized === 'passed' && unhealthy) {
    return { state: 'fail', glyph: '✗', title: 'Failed - hardware health event' };
  }
  if (normalized === 'failed' || normalized === 'held') {
    return { state: 'fail', glyph: '✗', title: 'Failed - step backed out' };
  }
  return { state: 'neutral', glyph: '—', title: 'Waiting for a verdict' };
}
