import type { VfCurvePoint } from './vf-curve.ts';

export interface VfDiagnosticPoint {
  idx: number;
  reqNormFMhz: number;
  reqNormVMv: number;
  effNormFMhz: number;
  effNormVMv: number;
  deltaFMhz: number;
  deltaVMv: number;
  toleranceFMhz: number;
  toleranceVMv: number;
}

export interface VfRollbackDiagnostic {
  attempted: boolean;
  setterCount: number;
  reason: string;
}

export interface VfDiagnostic {
  code: string;
  phase: string;
  points: VfDiagnosticPoint[];
  flags: string[];
  setterCount: number;
  rollback: VfRollbackDiagnostic;
  verifyReason: string;
  proofSource: string;
}

export interface VfApplyOutcome {
  adopt: boolean;
  notice?: string;
  rejectText?: string;
  latched: boolean;
  diagnostic: VfDiagnostic | null;
}

interface VfPerControlLike {
  ok?: boolean;
  errorCode?: string;
  vfDiagnostic?: VfDiagnostic | null;
}

let lastDiagnostic: VfDiagnostic | null = null;

export function recordVfDiagnostic(diagnostic: VfDiagnostic | null): void {
  if (diagnostic) lastDiagnostic = diagnostic;
}

export function lastVfDiagnostic(): VfDiagnostic | null {
  return lastDiagnostic;
}

const signed = (value: number): string => (value >= 0 ? '+' : '') + value;

function largestResidual(points: VfDiagnosticPoint[]): VfDiagnosticPoint | null {
  let best: VfDiagnosticPoint | null = null;
  for (const point of points) {
    if (!best
      || Math.abs(point.deltaFMhz) > Math.abs(best.deltaFMhz)
      || (Math.abs(point.deltaFMhz) === Math.abs(best.deltaFMhz)
        && Math.abs(point.deltaVMv) > Math.abs(best.deltaVMv))) {
      best = point;
    }
  }
  return best;
}

function pointNotice(code: string, point: VfDiagnosticPoint): string {
  return point.deltaFMhz !== 0
    ? code + ': Point ' + (point.idx + 1) + ' ' + signed(point.deltaFMhz) + ' MHz'
    : code + ': Point ' + (point.idx + 1) + ' ' + signed(point.deltaVMv) + ' mV';
}

export function classifyVfApplyOutcome(
  per: VfPerControlLike | null | undefined,
  requested?: VfCurvePoint[] | null,
  effective?: VfCurvePoint[] | null,
): VfApplyOutcome {
  const diagnostic = per?.vfDiagnostic ?? null;
  if (diagnostic) recordVfDiagnostic(diagnostic);
  const latched = diagnostic?.code === 'VF_CLEANUP_PENDING' || per?.errorCode === 'cleanup-pending';
  if (latched) {
    return {
      adopt: false,
      rejectText: 'Cleanup latch is active. Recover to stock before applying VF changes.',
      latched: true,
      diagnostic,
    };
  }
  if (!diagnostic) {
    return { adopt: per?.ok === true, latched: false, diagnostic: null };
  }
  if (per?.ok) {
    let notice: string | undefined;
    if (diagnostic.proofSource === 'session_replay') {
      notice = 'Session replay: verified curve already live (' + diagnostic.code + ').';
    } else {
      const spillFlag = diagnostic.flags?.find((flag) => flag.startsWith('VF_NEIGHBOR_SPILL'));
      const spillPoint = diagnostic.points?.find(
        (p) => p.reqNormFMhz === 0 && p.reqNormVMv === 0 && (p.deltaFMhz !== 0 || p.deltaVMv !== 0),
      );
      if (spillFlag && spillPoint) {
        notice = pointNotice(spillFlag.split(' ')[0], spillPoint);
      } else if (diagnostic.code === 'VF_ACCEPTED_NORMALIZED') {
        const largest = largestResidual(diagnostic.points ?? []);
        notice = largest && largest.deltaFMhz !== 0
          ? pointNotice(diagnostic.code, largest)
          : largest && largest.deltaVMv !== 0
            ? diagnostic.code + ': Point ' + (largest.idx + 1) + ' ' + signed(largest.deltaVMv) + ' mV'
            : diagnostic.code + ': adopted at a shifted voltage origin.';
      }
    }
    return { adopt: true, notice, latched: false, diagnostic };
  }
  let rejectText: string;
  if (diagnostic.code === 'VF_PLATEAU_CLAMPED') {
    const point = (diagnostic.points ?? []).find(
      (p) => [0, 8, 9].includes(p.idx)
        && (p.reqNormFMhz !== 0 || p.reqNormVMv !== 0)
        && p.effNormFMhz === 0 && p.effNormVMv === 0,
    ) ?? diagnostic.points?.[0];
    if (point) {
      const stockFreq = effective?.[point.idx]?.freqMhz
        ?? (requested?.[point.idx] ? requested[point.idx].freqMhz - point.reqNormFMhz : 0);
      rejectText = point.idx === 0
        ? 'Point 1 is at the ' + stockFreq + ' MHz stock frequency — Intel kept stock frequency; your edit was not applied.'
        : 'Point ' + (point.idx + 1) + ' is at the ' + stockFreq + ' MHz maximum — Intel kept stock frequency; your edit was not applied.';
    } else {
      rejectText = 'Intel kept stock frequency; your edit was not applied.';
    }
  } else {
    const largest = largestResidual(diagnostic.points ?? []);
    if (largest && requested?.[largest.idx] && effective?.[largest.idx]) {
      rejectText = 'Point ' + (largest.idx + 1) + ': requested ' + requested[largest.idx].freqMhz
        + ' MHz, effective ' + effective[largest.idx].freqMhz
        + ' MHz (Δ' + signed(largest.deltaFMhz) + ' MHz). Your edit was not applied.';
    } else if (largest) {
      rejectText = 'Point ' + (largest.idx + 1) + ' residual Δ' + signed(largest.deltaFMhz) + ' MHz. Your edit was not applied.';
    } else {
      rejectText = 'Your edit was not applied.';
    }
  }
  return { adopt: false, rejectText: rejectText.slice(0, 256), latched: false, diagnostic };
}
