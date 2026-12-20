import type { ArcPowerApi, AutoOcJournal } from './arcpower.d.ts';
import type { ApplyResponse, Capabilities, DeviceState, Settings, VfCurveRange } from './types.ts';
import type { ExpectedGpuApplyTarget } from './pure/gpu-apply-target.ts';
import type { AutoOcBaseline } from './auto-oc-runner.ts';
import type { RunSnapshot } from './components/auto-oc-apply-flyin.ts';
import { DEVICE_CHANGED_MESSAGE } from './components/auto-oc-apply-flyin.ts';
import { resolveActiveProfile } from './pure/active-profile.ts';
import { isValidNativeVfCurve, type VfCurvePoint } from './pure/vf-curve.ts';
import { vfCurveRestoreWrite, vfRestoreMatches } from './pure/vf-scan.ts';
import { targetWritePlan, withinControlStep, clearJournalWithRetry, type TuningTarget } from './pure/auto-tuning-apply.ts';
import type { VfUndervoltStatus } from './vf-undervolt-runner.ts';
import { tuningFinishedUndervolt } from './pure/auto-tuning-copy.ts';
import { vfDerivedVoltageDeltaMv } from './pure/vf-voltage.ts';
import { applyVerifiedVfResult, baselineCaptureComplete, baselineRequirements, runDeferredResult, vfResultResponse, activateResultProfile, vfResultProfileSettings, applyVfResultStatus } from './pure/auto-oc-result.ts';
import { recoveryReplyOutcome, stockRecoveryRequest } from './pure/auto-oc-recovery-transaction.ts';

export interface WriteBinding { deviceId: number; expectedTarget: ExpectedGpuApplyTarget | null; caps: Capabilities | null }
type BoundaryApi = Pick<ArcPowerApi, 'getCurrentSettings' | 'getCapabilities' | 'ocModeSet' | 'profilesList' | 'profilesSave' | 'profilesActivateSnapshot' | 'autoOcJournalClear' | 'recoveryTransaction'>;
export function createDeferredResultOperations(deps: {
  api: BoundaryApi;
  clearJournal?: () => Promise<unknown>;
  currentBinding: () => WriteBinding | null;
  selection: () => { deviceId: number | null; expectedTarget: ExpectedGpuApplyTarget | null };
  applyPatch: (patch: Settings, binding: WriteBinding | null) => Promise<ApplyResponse>;
  applyWithDeadline: (patch: Settings, binding: WriteBinding | null) => Promise<ApplyResponse>;
  cleanupPending: (key: string | null) => boolean;
  recordCleanup: (result: ReturnType<typeof vfResultResponse>, key: string) => void;
  baselineMeanMhz: () => number | null | undefined;
}) {
  const { currentBinding, applyPatch, applyWithDeadline } = deps;
  const api: BoundaryApi = deps.clearJournal
    ? { ...deps.api, autoOcJournalClear: async () => { await deps.clearJournal!(); return null; } }
    : deps.api;
  const bindingForSnapshot = (snapshot: RunSnapshot): WriteBinding => ({ deviceId: snapshot.deviceId, expectedTarget: snapshot.expectedTarget, caps: snapshot.caps });
  function driverFailureError(summary: string, payload: unknown): Error {
    let diagnostic = '';
    try { diagnostic = JSON.stringify(payload) ?? ''; } catch { diagnostic = ''; }
    return new Error(diagnostic ? summary + '\n' + diagnostic : summary);
  }
  /** Same physical apply target (deviceKey + PCI/BDF), never a re-resolved one. */
  function sameApplyTarget(a: ExpectedGpuApplyTarget | null, b: ExpectedGpuApplyTarget | null): boolean {
    if (a === null || b === null) return a === b;
    return a.deviceKey === b.deviceKey
      && a.physicalTarget.pciVendorId === b.physicalTarget.pciVendorId
      && a.physicalTarget.pciDeviceId === b.physicalTarget.pciDeviceId
      && a.physicalTarget.bdf.bus === b.physicalTarget.bdf.bus
      && a.physicalTarget.bdf.device === b.physicalTarget.bdf.device
      && a.physicalTarget.bdf.function === b.physicalTarget.bdf.function;
  }

  function matchesSnapshot(snapshot: RunSnapshot): boolean {
    const selection = deps.selection();
    return selection.deviceId === snapshot.deviceId && selection.expectedTarget !== null
      && snapshot.expectedTarget !== null && sameApplyTarget(selection.expectedTarget, snapshot.expectedTarget);
  }

  function vfRangeOk(range: VfCurveRange | null | undefined): range is VfCurveRange {
    return !!range
      && Number.isFinite(range.voltageMinV) && Number.isFinite(range.voltageMaxV)
      && Number.isFinite(range.freqMinMhz) && Number.isFinite(range.freqMaxMhz)
      && range.voltageMinV <= range.voltageMaxV && range.freqMinMhz <= range.freqMaxMhz
      && Number.isFinite(range.maxPoints) && range.maxPoints >= 2;
  }

  /** Make the target tuple live, writing only the controls that differ. */
  async function ensureTargetLive(
    snapshot: RunSnapshot,
    mode: 'core' | 'vf',
    target: TuningTarget,
  ): Promise<void> {
    const binding = bindingForSnapshot(snapshot);
    await assertNoActiveProfile(snapshot.deviceKey);
    const modeResult = await api.ocModeSet('advanced', binding.deviceId, snapshot.deviceKey);
    if (modeResult?.ocMode !== 'advanced') throw new Error('The GPU could not be switched to Advanced OC mode.');
    const live = await api.getCurrentSettings(binding.deviceId);
    if (!live) throw new Error('The live settings could not be read before the apply.');
    if (mode === 'core') {
      // One decision for exact and safe: core/VRAM are the stepped controls,
      // while PL/voltage are the tested values and are written whenever the
      // live row differs (a safe retry after a baseline restore must land the
      // same tuple the saved profile claims).
      const { patch } = targetWritePlan({
        live: live as unknown as Record<string, unknown>,
        target,
        units: snapshot.units,
        capabilities: snapshot.caps,
      });
      if (Object.keys(patch).length === 0) return;
      const response = await applyWithDeadline(patch as Settings, binding);
      for (const key of Object.keys(patch)) {
        const control = response?.result?.perControl?.[key];
        if (response?.result?.ok !== true || control?.ok !== true || control?.readBackEqual !== true) {
          throw driverFailureError('The driver did not verify the tuned ' + key + '.', control ?? response?.result ?? response);
        }
      }
      return;
    }
    const curve = target.vfCurve;
    if (!curve) throw new Error('The tuned VF curve is unavailable.');
    const range = snapshot.caps?.vfCurveRange;
    if (!vfRangeOk(range)) throw new Error('The VF range is unavailable.');
    target.vfCurve = await applyVerifiedVfResult({
      target: curve, baseline: snapshot.baseline.vfCurve, range,
      readLive: async () => {
        const current = await readLiveCurve(binding);
        if (deps.selection().deviceId !== snapshot.deviceId || !sameApplyTarget(deps.selection().expectedTarget, snapshot.expectedTarget)) throw new Error(DEVICE_CHANGED_MESSAGE);
        return current;
      },
      cleanupPending: () => deps.cleanupPending(snapshot.deviceKey || null),
      write: async (requested, previous) => {
        const response = await applyWithDeadline({ vfCurve: requested, vfCurveBaseline: previous, vfCurveSearchAdmission: true }, binding);
        const result = vfResultResponse(response);
        console.info('[Auto Tuning VF result] ' + JSON.stringify({ code: result.code ?? null,
          searchAdmission: result.searchAdmission === true, topDeltaMhz: result.topDeltaMhz ?? null,
          maxFrequencyDeltaMhz: result.maxFrequencyDeltaMhz ?? null, originDriftMv: result.originDriftMv ?? null,
          readBackTopMhz: result.readBackCurve?.length ? Math.max(...result.readBackCurve.map(p => p.freqMhz)) : null }));
        deps.recordCleanup(result, snapshot.deviceKey);
        return result;
      },
    });
    const reference = snapshot.vfCurveDefault;
    const refMhz = deps.baselineMeanMhz();
    target.voltOffsetMv = isValidNativeVfCurve(reference, range) && typeof refMhz === 'number' && Number.isFinite(refMhz)
      ? vfDerivedVoltageDeltaMv(reference, target.vfCurve, refMhz) : null;
    if (target.vramMhz !== null) {
      const wanted = snapshot.units.vram.toRaw(target.vramMhz);
      const currentVram = typeof live.vramFreqOffsetGts === 'number' ? live.vramFreqOffsetGts : null;
      if (currentVram === null || !withinControlStep(currentVram, wanted, 'vramFreqOffsetGts', snapshot.caps)) {
        const response = await applyWithDeadline({ vramFreqOffsetGts: wanted }, binding);
        const control = response?.result?.perControl?.vramFreqOffsetGts;
        if (response?.result?.ok !== true || control?.ok !== true || control?.readBackEqual !== true) {
          throw driverFailureError('The driver did not verify the tuned VRAM clock.', control ?? response?.result ?? response);
        }
      }
    }
  }

  async function readLiveCurve(binding: WriteBinding): Promise<VfCurvePoint[] | null> {
    const live = await api.getCurrentSettings(binding.deviceId).catch(() => null);
    return Array.isArray(live?.vfCurve)
      ? live.vfCurve.map((point) => ({ voltageV: point.voltageV, freqMhz: point.freqMhz }))
      : null;
  }

  async function activeProfileIdFor(key: string): Promise<string | null> {
    if (!key.trim()) throw new Error('The GPU profile identity is unavailable.');
    const envelope = await api.profilesList();
    const settings = envelope?.settings;
    const profiles = envelope?.profiles;
    if (!settings || !Array.isArray(profiles)) throw new Error('The active profile state is unavailable.');
    const map = settings.activeProfileIds;
    if (map !== undefined && (!map || typeof map !== 'object' || Array.isArray(map))) {
      throw new Error('The active profile mapping is unreadable.');
    }
    const mapped = map?.[key];
    if (mapped !== undefined) {
      if (typeof mapped !== 'string' || !mapped || !profiles.some(p => p.id === mapped && (!p.deviceKey || p.deviceKey === key))) {
        throw new Error('The active profile mapping cannot be resolved.');
      }
    }
    if (!Object.prototype.hasOwnProperty.call(settings, 'activeProfileId')) throw new Error('The active profile state is unavailable.');
    const legacy = settings.activeProfileId;
    if (legacy !== null && legacy !== undefined
      && (typeof legacy !== 'string' || !legacy || !profiles.some(p => p.id === legacy))) {
      throw new Error('The active profile mapping cannot be resolved.');
    }
    const resolved = resolveActiveProfile(settings, profiles, key)?.id ?? null;
    if (mapped !== undefined && resolved !== mapped) throw new Error('The active profile mapping cannot be resolved.');
    return resolved;
  }

  async function assertNoActiveProfile(key: string): Promise<void> {
    if (await activeProfileIdFor(key) !== null) throw new Error('A profile is active on this GPU; deactivate it before applying.');
  }

  /** Save the live target and prove its activation (one retry). */
  async function saveTargetProfile(
    snapshot: RunSnapshot,
    mode: 'core' | 'vf',
    target: TuningTarget,
  ): Promise<{ envelope: Awaited<ReturnType<typeof api.profilesList>>; id: string }> {
    const key = snapshot.deviceKey;
    if (mode === 'core') {
      const settings: Settings = { gpuFreqOffsetMhz: target.coreOffsetMhz ?? 0, fanMode: 'auto' };
      if (target.powerLimitW !== null) settings.powerLimitW = snapshot.units.pl.toRaw(target.powerLimitW);
      if (target.voltOffsetMv !== null) settings.gpuVoltOffsetV = snapshot.units.voltage.toRaw(target.voltOffsetMv / 1000);
      if (target.vramMhz !== null) settings.vramFreqOffsetGts = snapshot.units.vram.toRaw(target.vramMhz);
      const id = await profileIdFor(
        'Auto OC',
        'auto-oc-' + safeProfileKey(key),
        (candidate) => candidate.name === 'Auto Tuning' && !candidate.id.endsWith('-vf'),
        key,
      );
      const envelope = await api.profilesSave({
        id, name: 'Auto OC', settings, ocOnBoot: false,
        ...(key ? { deviceKey: key } : {}),
        // The profiles page labels the owner from this; without it the card
        // falls back to "GPU: Unknown" for every saved Auto OC profile.
        ...(snapshot.caps?.deviceName ? { deviceName: snapshot.caps.deviceName } : {}),
      });
      return { envelope, id };
    }
    const payload = vfResultProfileSettings(snapshot, target);
    const id = await profileIdFor(
      'Auto UV',
      'auto-uv-vfcurve-' + safeProfileKey(key),
      (candidate) => candidate.name === 'Auto UV VFCurve'
        || candidate.id.includes('-vf-') || candidate.name.startsWith('Auto Tuning (VF '),
      key,
    );
    const envelope = await api.profilesSave({
      id, name: 'Auto UV', settings: payload, ocOnBoot: false,
      ...(key ? { deviceKey: key } : {}),
      ...(snapshot.caps?.deviceName ? { deviceName: snapshot.caps.deviceName } : {}),
    });
    return { envelope, id };
  }

  async function activateSavedProfile(
    envelope: Awaited<ReturnType<typeof api.profilesList>>,
    id: string,
    snapshot: RunSnapshot,
  ): Promise<string> {
    const saved = (envelope.profiles ?? []).find((candidate) => candidate.id === id) ?? null;
    if (!saved) throw new Error('The profile was saved but could not be re-read.');
    await activateResultProfile(id,
      () => api.profilesActivateSnapshot(saved, snapshot.deviceId, snapshot.deviceKey),
      () => activeProfileIdFor(snapshot.deviceKey));
    return id;
  }

  /**
   * Put the captured pre-run VF curve back EXACTLY.
   *
   * A core sweep never writes a curve, so this never asks the driver to reset
   * to its STOCK default: the captured points are written absolutely, with the
   * current LIVE curve as the reference. The driver only accepts a curve write
   * while both core offsets are zero, so the offsets are cleared first and put
   * back afterwards (the offsets wrote fine on top of an applied curve during
   * the VF scan).
   */
  async function restoreCapturedCurve(
    captured: VfCurvePoint[],
    binding: WriteBinding | null = currentBinding(),
  ): Promise<void> {
    if (!binding) throw new Error('No GPU is selected.');
    const before = await api.getCurrentSettings(binding.deviceId).catch(() => null);
    if (!before) throw new Error('The live settings could not be read, so the pre-run VF curve was not restored.');
    const first = vfCurveRestoreWrite(captured, before);
    if (first.satisfied) return;
    const frequency = typeof before.gpuFreqOffsetMhz === 'number' ? before.gpuFreqOffsetMhz : null;
    const voltage = typeof before.gpuVoltOffsetV === 'number' ? before.gpuVoltOffsetV : null;
    let live = before;
    const clear: Settings = {};
    if (first.clearOffsets.gpuFreqOffsetMhz !== undefined) clear.gpuFreqOffsetMhz = 0;
    if (first.clearOffsets.gpuVoltOffsetV !== undefined) clear.gpuVoltOffsetV = 0;
    if (Object.keys(clear).length > 0) {
      await applyPatch(clear, binding);
      const cleared = await api.getCurrentSettings(binding.deviceId).catch(() => null);
      if (!cleared) throw new Error('The core offsets could not be verified at zero before the VF curve restore.');
      live = cleared;
    }
    // Recompute against the curve the driver reports AFTER the offsets were
    // cleared: clearing them can itself re-solve the live curve.
    const plan = vfCurveRestoreWrite(captured, live);
    if (!plan.satisfied) {
      if (!plan.write) throw new Error('The captured pre-run VF curve is not a valid restore target.');
      const response = await applyPatch(plan.write, binding);
      const control = response?.result?.perControl?.vfCurve;
      const key = binding.expectedTarget?.deviceKey ?? binding.caps?.deviceKey ?? '';
      deps.recordCleanup(vfResultResponse(response), key);
      if (response?.result?.ok !== true || control?.ok !== true || deps.cleanupPending(key || null)) {
        throw driverFailureError('The driver did not accept the pre-run VF curve.',
          control ?? response?.result ?? response);
      }
      const after = await api.getCurrentSettings(binding.deviceId).catch(() => null);
      if (!vfRestoreMatches(after?.vfCurve ?? null, captured)) {
        throw new Error('The pre-run VF curve did not read back after the restore write.');
      }
    }
    // Put the offsets back only after the curve is in place.
    const restore: Settings = {};
    if (clear.gpuFreqOffsetMhz !== undefined && frequency !== null) restore.gpuFreqOffsetMhz = frequency;
    if (clear.gpuVoltOffsetV !== undefined && voltage !== null) restore.gpuVoltOffsetV = voltage;
    if (Object.keys(restore).length > 0) await applyPatch(restore, binding);
  }

  async function applyBaselineRestore(
    captured: AutoOcBaseline,
    binding: WriteBinding | null = currentBinding(),
  ): Promise<void> {
    // The curve goes first: a scalar offset write can re-solve the curve, and
    // a curve write requires the offsets at zero.
    if (captured.vfCurve && captured.vfCurve.length >= 2) {
      await restoreCapturedCurve(captured.vfCurve, binding);
    }
    const patch: Settings = {};
    if (captured.gpuFreqOffsetMhz !== null) patch.gpuFreqOffsetMhz = captured.gpuFreqOffsetMhz;
    if (captured.gpuVoltOffsetV !== null) patch.gpuVoltOffsetV = captured.gpuVoltOffsetV;
    if (captured.powerLimitW !== null) patch.powerLimitW = captured.powerLimitW;
    if (captured.vramFreqOffsetGts !== null && captured.vramFreqOffsetGts !== undefined) {
      patch.vramFreqOffsetGts = captured.vramFreqOffsetGts;
    }
    if (Object.keys(patch).length === 0) return;
    const response = await applyPatch(patch, binding);
    for (const key of Object.keys(patch)) {
      const control = response?.result?.perControl?.[key];
      if (response?.result?.ok !== true || control?.ok !== true || control?.readBackEqual !== true) {
        throw new Error('The driver did not verify the restored ' + key + '.');
      }
    }
  }

  async function verifyBaselineMatches(
    captured: AutoOcBaseline,
    binding: WriteBinding | null = currentBinding(),
    scalarOnly = false,
  ): Promise<boolean> {
    if (!binding?.caps) return false;
    const key = binding.expectedTarget?.deviceKey ?? binding.caps.deviceKey ?? '';
    if (deps.cleanupPending(key || null)) return false;
    if (!baselineCaptureComplete(captured, baselineRequirements(binding.caps, captured.vfCurve, scalarOnly))) return false;
    const live = await api.getCurrentSettings(binding.deviceId);
    if (deps.cleanupPending(key || null) || !baselineMatches(live, captured, binding.caps)) return false;
    if (captured.vfCurve && captured.vfCurve.length >= 2) {
      return vfRestoreMatches(live?.vfCurve ?? null, captured.vfCurve);
    }
    return true;
  }

  function safeProfileKey(key: string = ''): string {
    const raw = key.trim().length > 0 ? key.trim() : 'gpu';
    return raw.replace(/[^A-Za-z0-9._-]+/g, '-').replace(/^-+|-+$/g, '').slice(0, 96) || 'gpu';
  }

  /** Reuse an existing profile with the same name (or a legacy id) so a
   *  re-run updates it instead of creating a duplicate. */
  async function profileIdFor(
    name: string,
    fallback: string,
    legacy: (profile: { id: string; name: string; deviceKey?: string | null }) => boolean,
    key: string = '',
  ): Promise<string> {
    const envelope = await api.profilesList().catch(() => null);
    const list = envelope?.profiles ?? [];
    const owned = list.filter((profile) => !key || !profile.deviceKey || profile.deviceKey === key);
    const sameName = owned.find((profile) => profile.name === name);
    if (sameName) return sameName.id;
    const old = owned.find(legacy);
    return old?.id ?? fallback;
  }

  function baselineMatches(
    live: DeviceState | null,
    captured: AutoOcBaseline,
    capabilities: Capabilities | null = null,
  ): boolean {
    if (!live) return false;
    const tolerance = (key: 'powerLimitW' | 'gpuVoltOffsetV' | 'gpuFreqOffsetMhz' | 'vramFreqOffsetGts'): number => {
      const step = Number(capabilities?.ranges?.[key]?.step ?? 0);
      const fallback = key === 'gpuFreqOffsetMhz' || key === 'vramFreqOffsetGts' ? 0 : key === 'powerLimitW' ? 1 : 0.001;
      return Math.max(Math.abs(step > 0 && Number.isFinite(step) ? step : fallback) / 2, 1e-6);
    };
    const same = (value: number | null, target: number | null | undefined,
      key: 'powerLimitW' | 'gpuVoltOffsetV' | 'gpuFreqOffsetMhz' | 'vramFreqOffsetGts'): boolean => {
      if (target === null || target === undefined) return true;
      if (value === null || !Number.isFinite(value)) return false;
      return Math.abs(value - target) <= tolerance(key);
    };
    return same(live.powerLimitW, captured.powerLimitW, 'powerLimitW')
      && same(live.gpuVoltOffsetV, captured.gpuVoltOffsetV, 'gpuVoltOffsetV')
      && same(live.gpuFreqOffsetMhz, captured.gpuFreqOffsetMhz, 'gpuFreqOffsetMhz')
      && same(live.vramFreqOffsetGts, captured.vramFreqOffsetGts, 'vramFreqOffsetGts');
  }

  /**
   * Stock recovery through the host transaction, ONLY for an exact pending
   * journal record.
   *
   * The transaction restores the driver's stock defaults and clears the exact
   * record it inspected; it does NOT restore the pre-sweep tuple, so the
   * deferred result path (`recoverPendingResult`) stays blocked.
   */
  async function recoverStock(target: {
    deviceId: number;
    deviceKey: string;
    expectedTarget: ExpectedGpuApplyTarget | null;
    journal?: AutoOcJournal | null;
  }): Promise<{ ok: boolean; message: string }> {
    if (typeof api.recoveryTransaction !== 'function') {
      return { ok: false, message: 'Stock recovery is unavailable because exclusive access cannot be verified. No recovery writes were made; the journal remains set.' };
    }
    const request = stockRecoveryRequest({
      expectedTarget: target.expectedTarget,
      journal: target.journal ?? null,
    });
    if (!request) {
      return { ok: false, message: 'Stock recovery needs a verified GPU target and an exact pending journal record; no recovery write was made.' };
    }
    let reply;
    try {
      reply = await api.recoveryTransaction(target.deviceId, request);
    } catch (caught) {
      return { ok: false, message: caught instanceof Error ? caught.message : String(caught) };
    }
    const outcome = recoveryReplyOutcome(reply);
    return { ok: outcome.success, message: outcome.message };
  }

  async function recoverPendingResult(_snapshot: RunSnapshot): Promise<{ kind: 'blocked'; message: string }> {
    return { kind: 'blocked', message: 'Automatic restore is unavailable because exclusive access cannot be verified. Settings remain unverified and the recovery journal was retained.' };
  }

  async function applyResult(snapshot: RunSnapshot, mode: 'core' | 'vf', target: TuningTarget,
    selected: TuningTarget, kind: 'exact' | 'safe', status: VfUndervoltStatus | null,
    _onRestoring: () => void) {
    if (!matchesSnapshot(snapshot)) throw new Error(DEVICE_CHANGED_MESSAGE);
    let saved: Awaited<ReturnType<typeof saveTargetProfile>> | null = null;
    const transaction = await runDeferredResult({
      apply: () => ensureTargetLive(snapshot, mode, target),
      save: async () => { saved = await saveTargetProfile(snapshot, mode, target); },
      activate: async () => {
        if (!saved) throw new Error('The saved profile is unavailable.');
        await activateSavedProfile(saved.envelope, saved.id, snapshot);
      },
      active: () => activeProfileIdFor(snapshot.deviceKey),
      onSaved: () => {
        if (mode === 'vf' && status) applyVfResultStatus(status, target, selected, kind,
          tuningFinishedUndervolt(target.vramMhz, target.voltOffsetMv));
      },
    });
    if (transaction.kind !== 'success') return { transaction, journalCleared: false, curveWarning: null };
    // Activation proved the saved profile is this GPU's mapping, so it is the
    // intended final state: the journal's pre-run tuple must not be restored
    // at the next boot. A captured curve is deliberately NOT written over the
    // new profile: activation owns the curve. That note never keeps the journal.
    const curveWarning: string | null = mode === 'core' && snapshot.baseline.vfCurve && snapshot.baseline.vfCurve.length >= 2
      ? 'The pre-run VF curve was left unchanged: the activated profile owns the VF curve.'
      : null;
    const journalCleared = await clearJournalWithRetry(() => api.autoOcJournalClear());
    return { transaction, journalCleared, curveWarning };
  }

  /** User-triggered retry when a committed result kept the journal. Same
   *  retry policy as the automatic clear; the tuple is never re-applied. */
  async function retryJournalClear(): Promise<boolean> {
    return clearJournalWithRetry(() => api.autoOcJournalClear());
  }

  return { applyResult, retryJournalClear, recoverPendingResult, recoverStock, assertNoActiveProfile, matchesSnapshot, ensureTargetLive, saveTargetProfile, activateSavedProfile, activeProfileIdFor, restoreCapturedCurve, applyBaselineRestore, verifyBaselineMatches, safeProfileKey, profileIdFor };
}
