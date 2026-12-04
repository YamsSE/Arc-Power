// Arc Power - plain-language VRAM step-back copy shared by both runners.
//
// The row keeps the technical evidence (samples, checks, temperature, observed
// clock) in parentheses; the headline says what failed and what happens next.

export type VramStepBackCause =
  | 'artifact' | 'tdr' | 'whea' | 'thermal' | 'no-samples' | 'health'
  | 'workload-hung' | 'allocation' | 'failed';

export function vramStepBackHeadline(cause: VramStepBackCause, value: number, lastGood: number, samples = 0, checks = 0): string {
  const next = 'going back to ' + lastGood + ' MHz and retesting for 60 s.';
  if (cause === 'artifact') return 'Artifact spotted at ' + value + ' MHz — ' + next;
  if (cause === 'tdr') return 'A TDR was detected at ' + value + ' MHz — ' + next;
  if (cause === 'whea') return 'A WHEA error was detected at ' + value + ' MHz — ' + next;
  if (cause === 'thermal') return 'Over-temperature at ' + value + ' MHz — ' + next;
  if (cause === 'workload-hung') return 'Device hang suspected at ' + value + ' MHz — ' + next;
  if (cause === 'no-samples') return value + ' MHz failed the health check (0 samples) — ' + next;
  if (cause === 'health') {
    return value + ' MHz failed the health check (' + samples + ' sample' + (samples === 1 ? '' : 's')
      + ', ' + checks + ' check' + (checks === 1 ? '' : 's') + ') — ' + next;
  }
  if (cause === 'allocation') return value + ' MHz did not reach the workload allocation target — ' + next;
  return value + ' MHz failed its 8 s check — ' + next;
}

export function vramNoStepHeadline(stock: number): string {
  return 'No VRAM step held up — keeping stock ' + stock + ' MHz and validating the rest of the tuning for 60 s.';
}

export interface VramRowFacts {
  samples?: number | null;
  checks?: number | null;
  tempC?: number | null;
  observedMhz?: number | null;
  /** Render-integrity checks per second over the window's real duration. */
  checksPerSecond?: number | null;
}

/** Keep the technical facts attached to the plain-language row headline. */
export function vramRowDetail(headline: string, facts: VramRowFacts): string {
  const parts: string[] = [];
  if (typeof facts.samples === 'number' && Number.isFinite(facts.samples)) {
    parts.push(facts.samples + ' sample' + (facts.samples === 1 ? '' : 's'));
  }
  if (typeof facts.checks === 'number' && Number.isFinite(facts.checks)) {
    const rate = typeof facts.checksPerSecond === 'number' && Number.isFinite(facts.checksPerSecond)
      ? ', ' + facts.checksPerSecond.toFixed(1) + '/s' : '';
    parts.push(facts.checks + ' check' + (facts.checks === 1 ? '' : 's') + rate);
  }
  if (typeof facts.tempC === 'number' && Number.isFinite(facts.tempC)) parts.push(facts.tempC + ' °C');
  if (typeof facts.observedMhz === 'number' && Number.isFinite(facts.observedMhz)) {
    parts.push(Math.round(facts.observedMhz) + ' MHz observed');
  }
  return parts.length > 0 ? headline + ' (' + parts.join(', ') + ')' : headline;
}

export function vramSessionStartMessage(detail: string): string {
  return 'The stability session could not start: ' + detail;
}

export function vramSessionEndedMessage(label: string, elapsedMs: number, budgetMs: number, detail = ''): string {
  return 'The stability session ended during the ' + label + ' window after ' + Math.round(elapsedMs)
    + ' ms of ' + Math.round(budgetMs) + ' ms' + (detail ? ': ' + detail : '.');
}
