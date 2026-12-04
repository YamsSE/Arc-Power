import type { DeviceInfo, Settings } from '../types.ts';

type Status = 'unknown' | 'pending' | 'historical-success' | 'failure' | 'uncertain';
type Snapshot = { draft: number | null; history: number | null; status: Status };
type Entry = Snapshot & { pending: object | null };
type Result = { perControl?: Record<string, { ok?: boolean; stateMayHaveChanged?: boolean; silentNoop?: boolean }>;
  stateMayHaveChanged?: boolean };
type Request = Pick<Settings, 'gpuVoltOffsetV' | 'gpuLock' | 'gpuFreqOffsetMhz'>;

// Deliberately stricter than general device selection: only the native canonical
// PCI identity is accepted, and aliases shared by inventory rows fail closed.
function identity(devices: readonly DeviceInfo[], id: number): string | null {
  const rows = devices.filter((d) => d.id === id);
  if (rows.length !== 1) return null;
  const d = rows[0]; const b = d.bdf;
  if (d.identityAmbiguous || d.synthetic || d.backendKind === 'os' || !b
    || !/^0x0000[0-9a-f]{4}$/i.test(d.pciVendorId) || !/^0x0000[0-9a-f]{4}$/i.test(d.pciDeviceId)
    || !Number.isInteger(b.bus) || b.bus < 0 || b.bus > 255
    || !Number.isInteger(b.device) || b.device < 0 || b.device > 31
    || !Number.isInteger(b.function) || b.function < 0 || b.function > 7
    || (b.bus === 0 && b.device === 0 && b.function === 0)) return null;
  const key = `pci:${d.pciVendorId.toLowerCase()}:${d.pciDeviceId.toLowerCase()}@${b.bus}:${b.device}.${b.function}`;
  if (d.deviceKey?.toLowerCase() !== key) return null;
  const tokens = new Set([d.deviceKey, ...(d.deviceKeys ?? [])].map((s) => s.toLowerCase()));
  if (devices.some((other) => other !== d && [other.deviceKey, ...(other.deviceKeys ?? [])]
    .some((s) => typeof s === 'string' && tokens.has(s.toLowerCase())))) return null;
  return `${key}|${d.luid ?? ''}`;
}

/**
 * Per-renderer, memory-only evidence. It is not a hardware readback and does
 * not observe other windows, background writers, resets, or device changes.
 * Integration must invalidate when those cannot be excluded. All voltage
 * writers in this context must acquire a token *before* dispatch; a null token
 * is not permission to write. Once dispatched, finish its token after the
 * underlying operation settles even if its evidence was invalidated; until
 * then the in-flight guard remains held.
 * `requestUnchanged` must be proven for the actual route (including backend
 * clamps/snapping), not inferred from ok/readback; otherwise pass false.
 */
export function createAlchemistVoltageEvidence() {
  const entries = new Map<string, Entry>();
  const pending = new WeakMap<object, { key: string; id: number; value: number; substituted: boolean; invalidated: boolean }>();
  // The PCI address remains reserved even if optional LUID evidence changes.
  const inFlight = new Map<string, object>();
  const entry = (key: string): Entry => {
    let e = entries.get(key);
    if (!e) { e = { draft: null, history: null, status: 'unknown', pending: null }; entries.set(key, e); }
    return e;
  };
  const unknown = (): Snapshot => ({ draft: null, history: null, status: 'unknown' });
  const invalidateAll = (): void => {
    for (const e of entries.values()) {
      const operation = e.pending && pending.get(e.pending);
      if (operation) operation.invalidated = true;
      e.history = null; e.status = 'uncertain';
    }
  };
  return {
    read(devices: readonly DeviceInfo[], id: number): Snapshot {
      const key = identity(devices, id);
      if (!key) { invalidateAll(); return unknown(); }
      const { draft, history, status } = entry(key);
      return { draft, history, status };
    },
    setDraft(devices: readonly DeviceInfo[], id: number, value: number): void {
      const key = identity(devices, id);
      if (!key) { invalidateAll(); return; }
      if (Number.isFinite(value)) entry(key).draft = value;
    },
    begin(devices: readonly DeviceInfo[], id: number, request: Request): object | null {
      const key = identity(devices, id); const value = request.gpuVoltOffsetV;
      if (!key) { invalidateAll(); return null; }
      if (!Object.hasOwn(request, 'gpuVoltOffsetV') || typeof value !== 'number' || !Number.isFinite(value)) return null;
      const e = entry(key);
      const physicalKey = key.split('|')[0];
      if (inFlight.has(physicalKey)) return null;
      const token = {};
      const lock = request.gpuLock;
      const substituted = !!lock && (lock.voltageV !== 0 || lock.freqMhz !== 0);
      pending.set(token, { key, id, value, substituted, invalidated: false });
      inFlight.set(physicalKey, token);
      e.pending = token; e.status = 'pending';
      return token;
    },
    finish(token: object | null, devices: readonly DeviceInfo[], result: Result | null, requestUnchanged: boolean): void {
      if (!token) return;
      const p = pending.get(token);
      if (!p) return;
      pending.delete(token);
      const e = entry(p.key);
      if (e.pending !== token) return;
      e.pending = null;
      if (inFlight.get(p.key.split('|')[0]) === token) inFlight.delete(p.key.split('|')[0]);
      if (p.invalidated) return;
      if (identity(devices, p.id) !== p.key) { e.history = null; e.status = 'uncertain'; return; }
      const per = result?.perControl?.gpuVoltOffsetV;
      if (result?.stateMayHaveChanged || per?.stateMayHaveChanged || !per || p.substituted || !requestUnchanged || per.silentNoop) {
        e.history = null; e.status = 'uncertain';
      } else if (per.ok === true) {
        e.history = p.value; e.status = 'historical-success';
      } else if (per.ok === false) {
        e.status = 'failure';
      } else { e.history = null; e.status = 'uncertain'; }
    },
    invalidate(devices: readonly DeviceInfo[], id: number): void {
      const key = identity(devices, id);
      if (!key) { invalidateAll(); return; }
      const physicalKey = key.split('|')[0];
      for (const [storedKey, e] of entries) {
        if (storedKey.split('|')[0] !== physicalKey) continue;
        const operation = e.pending && pending.get(e.pending);
        if (operation) operation.invalidated = true;
        e.history = null; e.status = 'uncertain';
      }
    },
    invalidateAll,
  };
}
