// M188c Stability Lab lifecycle. Hardware and clock dependencies are injected
// so the run can be tested without Electron, timers, or native telemetry.
import crypto from 'node:crypto';
import { classifyStabilityRun, normalizeStabilityReport, normalizeStabilityRequest, normalizeStabilitySample, workloadEvidenceOf } from './stability-pure.js';

function stableKeyOf(target) {
  return typeof target?.deviceKey === 'string' ? target.deviceKey.trim() : null;
}

function finitePositive(value) {
  const number = Number(value);
  return Number.isFinite(number) && number > 0 ? number : null;
}

function stressLimitsOf(run) {
  const settings = run?.settingsSnapshot ?? {};
  const target = run?.target ?? {};
  const graphicsClock = finitePositive(target.graphicsClockMHz);
  const vramBytes = finitePositive(target.vramBytes);
  const powerLimit = finitePositive(settings.stabilityPowerLimitW ?? settings.powerLimitW);
  const temperatureLimit = finitePositive(settings.stabilityTemperatureLimitC ?? settings.tempLimitC);
  return {
    // Clock ceilings are intentionally conservative driver-safe reference
    // points. They make the meter useful even when a driver does not expose
    // a formal boost limit for the selected adapter.
    gpuClockMhz: Math.max(3000, graphicsClock ? graphicsClock * 1.25 : 0),
    vramClockMhz: 3000,
    powerW: powerLimit ?? 252,
    fanRpm: 3000,
    vramTempC: 100,
    currentTempC: temperatureLimit ?? 90,
    gpuUtilPct: 100,
    vramUsedBytes: vramBytes ?? 8 * 1024 * 1024 * 1024,
  };
}

export function createStabilityLabService({
  resolveTarget = async () => null,
  sampleTarget = async () => null,
  workloadProbe = async () => null,
  workloadController = null,
  wheaMonitor = null,
  settingsSnapshot = async () => ({}),
  reportStore = null,
  clock = () => Date.now(),
  setTimer = (fn, ms) => setTimeout(fn, ms),
  clearTimer = (id) => clearTimeout(id),
  onStatus = () => {},
} = {}) {
  let active = null;
  // The last finished run's terminal status, kept so a poller asking by id
  // still gets completed/aborted + summary after the run leaves `active`.
  // Dropping it answered null, which is indistinguishable from a wrong id.
  let last = null;

  const publish = (run) => {
    const status = statusOf(run);
    try { onStatus(status); } catch { /* status listeners are best effort */ }
    return status;
  };
  const statusOf = (run) => run ? {
    runId: run.runId,
    state: run.state,
    target: run.target ? { ...run.target } : null,
    effectiveCadenceMs: run.cadenceMs,
    effectiveDurationSec: run.durationSec,
    sampleCount: run.sampleCount,
    freshSampleCount: run.freshSampleCount,
    missingMetrics: [...run.missingMetrics],
    workloadEvidence: workloadEvidenceOf(run),
    foregroundCount: run.foregroundCount,
    presentEvidenceCount: run.presentEvidenceCount,
    utilEvidenceCount: run.utilEvidenceCount,
    workloadActive: run.workloadActive,
    workloadStatus: run.workloadStatus,
    workloadReason: run.workloadReason ?? null,
    // The Electron workload does not run the native stress checks, so these
    // fields are omitted rather than written as zeros that would read as
    // "measured clean". Only the native runtime emits them.
    metrics: { ...run.metrics },
    limits: { ...run.limits },
    whea: { ...run.whea },
    outcome: run.outcome ?? null,
    reason: run.reason ?? null,
    startedAt: run.startedAt,
    endedAt: run.endedAt ?? null,
  } : null;

  const finish = async (run, outcome, reason = null) => {
    if (!run || run.finished) return run?.report ?? null;
    run.finished = true;
    if (run.timer !== null) { clearTimer(run.timer); run.timer = null; }
    run.state = 'completed';
    run.outcome = outcome;
    run.reason = reason;
    run.endedAt = new Date(clock()).toISOString();
    try {
      if (wheaMonitor?.stop) run.whea = { ...run.whea, ...(await wheaMonitor.stop()) };
    } catch (error) {
      run.whea = { ...run.whea, available: false, checked: true, error: error instanceof Error ? error.message : String(error) };
    }
    const wheaErrorCount = Math.max(0, Number(run.whea?.errorCount) || 0);
    const finalReason = wheaErrorCount > 0
      ? `${reason ? `${reason}; ` : ''}${wheaErrorCount} WHEA error${wheaErrorCount === 1 ? '' : 's'} detected during the test`
      : reason;
    run.reason = finalReason;
    const verdict = classifyStabilityRun({
      ...run,
      outcomeHint: outcome,
      cancelled: outcome === 'cancelled',
      unavailable: outcome === 'unavailable',
      wheaErrorCount,
    });
    const report = normalizeStabilityReport({
      runId: run.runId,
      target: run.target,
      settingsSnapshot: run.settingsSnapshot,
      sampleCount: run.sampleCount,
      freshSampleCount: run.freshSampleCount,
      missingMetrics: [...run.missingMetrics],
      workloadEvidence: verdict.workloadEvidence,
      outcome: verdict.outcome,
      effectiveCadenceMs: run.cadenceMs,
      effectiveDurationSec: run.durationSec,
      startedAt: run.startedAt,
      endedAt: run.endedAt,
      reason: finalReason,
      thresholdBreaches: run.thresholdBreaches,
      driverErrorCount: run.driverErrorCount,
      wheaErrorCount,
    });
    run.report = report;
    try { await workloadController?.stop?.(run.runId); } catch (error) {
      run.workloadReason = `${run.workloadReason ? `${run.workloadReason}; ` : ''}GPU workload cleanup failed: ${error.message}`;
    }
    try { await reportStore?.append?.(report); } catch (error) { run.reason = `${finalReason ? `${finalReason}; ` : ''}report persistence failed: ${error.message}`; }
    publish(run);
    last = { runId: run.runId, status: statusOf(run) };
    if (active === run) active = null;
    return report;
  };

  const tick = async (run) => {
    if (!run || run.finished || active !== run) return;
    if (clock() - run.startedMs >= run.durationSec * 1000) { await finish(run, 'completed'); return; }
    let liveTarget = null;
    try { liveTarget = await resolveTarget(run.target?.deviceKey); } catch { liveTarget = null; }
    if (!liveTarget || stableKeyOf(liveTarget) !== run.target?.deviceKey) {
      await finish(run, 'unavailable', 'selected device changed or is no longer available');
      return;
    }
    // The durable key is the run's authority. The numeric session id can be
    // rebuilt when the inventory refreshes, so sample the freshly resolved
    // target instead of the id captured at start. Keeping this handoff
    // identity keyed also prevents a reordered inventory from redirecting a
    // run to another physical adapter.
    const sampledTarget = {
      ...run.target,
      id: Number.isInteger(liveTarget.id) ? liveTarget.id : null,
      name: liveTarget.name ?? run.target.name ?? null,
      deviceKey: run.target.deviceKey,
    };
    run.target = sampledTarget;
    let data;
    try {
      data = await sampleTarget(sampledTarget);
      if (!data) data = {};
    } catch (error) { data = { readError: error.message }; }
    if (active !== run || run.finished) return;
    const probe = data.foregroundProcess === undefined ? await workloadProbe(sampledTarget).catch(() => null) : data.foregroundProcess;
    // Freshness is measured at the main-process receipt boundary. Driver
    // counters may be seconds since boot or another relative clock; retain
    // that source timestamp without comparing it to Date.now().
    const normalized = normalizeStabilitySample({ ...data, receivedAtMs: data.receivedAtMs ?? data.sampledAtMs, foregroundProcess: probe ?? data.foregroundProcess }, clock());
    const source = normalized.sample ?? {};
    run.metrics = {
      gpuClockMhz: Number.isFinite(source.gpuClockMhz) ? source.gpuClockMhz : null,
      vramClockMhz: Number.isFinite(source.memClockMhz) ? source.memClockMhz : null,
      powerW: Number.isFinite(normalized.powerW) ? normalized.powerW : null,
      fanRpm: Array.isArray(source.fanRpm) && Number.isFinite(source.fanRpm[0]) ? source.fanRpm[0] : null,
      currentTempC: Number.isFinite(normalized.temperatureC) ? normalized.temperatureC : null,
      vramTempC: Number.isFinite(source.vramTempC) ? source.vramTempC
        : Number.isFinite(source.memTempC) ? source.memTempC : null,
      gpuUtilPct: Number.isFinite(source.gpuUtilPct) ? source.gpuUtilPct
        : Number.isFinite(normalized.utilPct) ? normalized.utilPct : null,
      vramUsedBytes: Number.isFinite(source.gpuMemUsedBytes) ? source.gpuMemUsedBytes : null,
    };
    if (wheaMonitor?.snapshot) run.whea = { ...run.whea, ...wheaMonitor.snapshot() };
    run.sampleCount += 1;
    const age = Math.max(0, clock() - normalized.sampledAtMs);
    const fresh = !normalized.readError && age <= Math.max(1000, run.cadenceMs * 2.5);
    if (fresh) run.freshSampleCount += 1;
    if (normalized.foreground) run.foregroundCount += 1;
    if (normalized.present) run.presentEvidenceCount += 1;
    if (normalized.utilPct !== null && normalized.utilPct >= 10) run.utilEvidenceCount += 1;
    if (normalized.readError) run.missingMetrics.add('telemetry');
    if (normalized.temperatureC === null) run.missingMetrics.add('temperature');
    if (normalized.powerW === null) run.missingMetrics.add('power');
    if (normalized.driverError) run.driverErrorCount += 1;
    const thermalLimit = Number(run.settingsSnapshot?.stabilityTemperatureLimitC ?? run.settingsSnapshot?.tempLimitC);
    const powerLimit = Number(run.settingsSnapshot?.stabilityPowerLimitW ?? run.settingsSnapshot?.powerLimitW);
    if (Number.isFinite(thermalLimit) && normalized.temperatureC !== null && normalized.temperatureC > thermalLimit) run.thresholdBreaches += 1;
    if (Number.isFinite(powerLimit) && normalized.powerW !== null && normalized.powerW > powerLimit) run.thresholdBreaches += 1;
    publish(run);
    if (clock() - run.startedMs >= run.durationSec * 1000) await finish(run, 'completed');
    else run.timer = setTimer(() => { void tick(run); }, run.cadenceMs);
  };

  return {
    async start(payload) {
      if (active && !active.finished) throw new Error('A Stability test run is already active');
      const request = normalizeStabilityRequest(payload);
      const target = await resolveTarget(request.deviceKey);
      const resolvedKey = stableKeyOf(target);
      // Keep the resolved physical identity on the run. The renderer only
      // sends the durable key, but the native workload needs the matching
      // DXGI LUID/PCI pair to open the same adapter. Reducing this object to
      // { id, deviceKey, name } silently turned every real run into a
      // monitor-only session.
      const targetSnapshot = target ? {
        ...target,
        id: Number.isInteger(target.id) ? target.id : null,
        deviceKey: resolvedKey ?? request.deviceKey,
        name: target.name ?? null,
      } : { id: null, deviceKey: request.deviceKey, name: null };
      const run = {
        runId: crypto.randomUUID(), state: 'running', target: targetSnapshot,
        cadenceMs: request.cadenceMs, durationSec: request.durationSec, startedMs: clock(), startedAt: new Date(clock()).toISOString(), endedAt: null,
        settingsSnapshot: {}, sampleCount: 0, freshSampleCount: 0, foregroundCount: 0, presentEvidenceCount: 0, utilEvidenceCount: 0,
        missingMetrics: new Set(), thresholdBreaches: 0, driverErrorCount: 0,
        metrics: { gpuClockMhz: null, vramClockMhz: null, powerW: null, fanRpm: null, currentTempC: null, vramTempC: null, gpuUtilPct: null, vramUsedBytes: null },
        limits: stressLimitsOf({ target: targetSnapshot, settingsSnapshot: {} }),
        whea: { available: wheaMonitor ? true : false, checked: false, errorCount: 0, error: wheaMonitor ? null : 'WHEA check unavailable', lastCheckedAt: null },
        workloadActive: false, workloadStatus: workloadController ? 'starting' : 'monitor-only', workloadReason: null, timer: null, finished: false, outcome: null, reason: null, report: null,
      };
      active = run;
      // The mock/Electron broker cannot run the segmented autonomous profile:
      // refuse it unavailable instead of silently downgrading it to a soak.
      if (payload?.loadProfile === 'autonomous') return finish(run, 'unavailable', 'autonomous load profile is unavailable in mock mode');
      if (!target || (resolvedKey && resolvedKey !== request.deviceKey)) return finish(run, 'unavailable', 'selected device is unavailable or changed');
      try { run.settingsSnapshot = { ...(await settingsSnapshot(target) ?? {}) }; } catch { run.settingsSnapshot = {}; }
      run.limits = stressLimitsOf(run);
      try {
        if (wheaMonitor?.start) run.whea = { ...run.whea, ...(await wheaMonitor.start(run.startedMs)) };
      } catch (error) {
        run.whea = { ...run.whea, available: false, checked: true, error: error instanceof Error ? error.message : String(error) };
      }
      if (workloadController?.start) {
        try {
          const workload = await workloadController.start({ ...target, deviceKey: request.deviceKey });
          if (workload?.started === true) {
            run.workloadActive = true;
            run.workloadStatus = 'running';
          } else {
            run.workloadStatus = 'unavailable';
            run.workloadReason = workload?.reason ?? 'the selected GPU workload could not be started';
          }
        } catch (error) {
          run.workloadStatus = 'unavailable';
          run.workloadReason = error instanceof Error ? error.message : String(error);
        }
      }
      publish(run);
      run.timer = setTimer(() => { void tick(run); }, 0);
      return statusOf(run);
    },
    async cancel(runId) {
      if (!active || (runId && active.runId !== runId)) return active ? statusOf(active) : null;
      const run = active;
      const report = await finish(run, 'cancelled', 'cancelled by user');
      return report;
    },
    // Total for a run id: the active run, else the run that just finished,
    // else an explicit `unknown` record (never null), matching the native host.
    status(runId) {
      const id = typeof runId === 'string' && runId.length > 0 ? runId : null;
      if (active && (!id || id === active.runId)) return statusOf(active);
      if (!id) return null;
      if (last && last.runId === id) return last.status;
      return {
        runId: id, state: 'unknown', known: false, target: null,
        effectiveCadenceMs: 0, effectiveDurationSec: 0, sampleCount: 0, freshSampleCount: 0,
        missingMetrics: [], workloadEvidence: false, workloadActive: false,
        workloadStatus: 'unavailable', metrics: {}, limits: {}, whea: {},
        outcome: null, reason: 'unknown-run', startedAt: null, endedAt: null,
      };
    },
    active() { return statusOf(active); },
    async stop() { if (active) await finish(active, 'cancelled', 'application shutdown'); },
  };
}
