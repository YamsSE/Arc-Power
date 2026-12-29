// Arc Power - M3-A/M3-B registry hacks CATALOG (file-driven data).
//
// The catalog is file-driven data: what each known, reversible Windows GPU
// tweak is, which registry values prove its current state, and how to read
// that state - all read-only (reg.exe `query`, no elevation). Each entry
// also carries the M3-B APPLY descriptor: the exact elevated reg.exe
// commands that write the tweak's enabled/disabled state and the revert
// (restore prior value). APPLYING runs ELEVATED (every entry requires
// administrator) and is orchestrated by registry-apply.js, never here.
//
// The parsers are pure (no process calls) and unit-tested; the real adapter
// runs `reg query` with an injectable execFile; the default adapter for
// tests/--ui-verify/mock mode is the MOCK (never spawns reg.exe).
//
// Catalog state vocabulary per entry:
//   enabled  - a read value matches the entry's `on` (the tweak is active);
//   disabled - a read value matches the entry's `off`;
//   default  - the key/value is not present (system default behavior);
//   unknown  - present but with an unexpected value (honest: show the raw).
// Entry state = any unknown wins; otherwise enabled > disabled > default.

import { execFile as nodeExecFile } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { promisify } from 'node:util';
import { fileURLToPath } from 'node:url';

const execFile = promisify(nodeExecFile);

// reg.exe exit code when the queried key/value does not exist.
export const REG_NOT_FOUND = 1;

// ---------------------------------------------------------------------------
// The catalog (file-driven data - public knowledge, each entry marked
// "verify on this machine in M3-B" where the key/value could vary by
// driver/Windows build).
// ---------------------------------------------------------------------------

/**
 * @typedef {{
 *   id: string,
 *   name: string,
 *   description: string,
 *   requiresElevation: boolean,
 *   absentLabel: string,
 *   reads: Array<{
 *     path: string,
 *     value: string | null,     // null = enumerate the key (token search)
 *     type: 'DWORD' | 'REG_SZ',
 *     on: string,               // value (or token for enumerate reads) meaning "tweak active"
 *     off?: string,             // value meaning "tweak off" (named reads)
 *   }>,
 *   apply: {                     // M3-B: elevated apply descriptor (see registry-apply.js)
 *     applyable: boolean,        // false = read-only info entry (no commands)
 *     revertNote: string,        // what the revert restores (shown on the card)
 *     actions?: {                // present iff applyable
 *       enable: RegistryApplyStep[],   // write the tweak's active state
 *       disable: RegistryApplyStep[],  // write the tweak's inactive state
 *       revert: RegistryApplyStep[],   // restore the prior value (delete = system default)
 *     },
 *   },
 * }} RegistryEntry
 */

/**
 * @typedef {{
 *   kind: 'add' | 'delete',
 *   path: string,       // hive-qualified key path ("HKLM\..." / "HKCU\...")
 *   value: string,      // value name ('' for delete-by-path-only - unused today)
 *   type?: string,      // REG_DWORD etc. (add steps only)
 *   data?: string,      // the value data (add steps only; decimal - reg.exe stores DWORD)
 * }} RegistryApplyStep
 */

// Shared with the native Rust catalog reader and included by Electron packaging.
export const REGISTRY_CATALOG = JSON.parse(readFileSync(fileURLToPath(new URL('../shared/registry-catalog.json', import.meta.url)), 'utf8'));

// ---------------------------------------------------------------------------
// Pure parsers (unit-testable, no process calls)
// ---------------------------------------------------------------------------

/** Strip a DWORD hex prefix + whitespace for comparison ("0x1" -> "1"). */
export function normRegValue(v) {
  return String(v ?? '').trim().toLowerCase().replace(/^0x/, '');
}

/**
 * Parse `reg query <path> /v <name>` stdout into the value's data.
 * @param {string} stdout
 * @param {number} [exitCode]
 * @returns {{ found: boolean, value: string | null }}
 */
export function parseRegValueOutput(stdout, exitCode = 0) {
  if (exitCode === REG_NOT_FOUND) return { found: false, value: null };
  const m = String(stdout ?? '').match(/^[ \t]*\S+\s+REG_(?:DWORD|SZ|EXPAND_SZ|BINARY)\s+(\S+)\s*$/m);
  if (!m) return { found: false, value: null };
  return { found: true, value: m[1] };
}

/**
 * Parse `reg query <path>` (no /v - key enumeration) stdout into the
 * key's values.
 * @param {string} stdout
 * @param {number} [exitCode]
 * @returns {{ found: boolean, values: Array<{ name: string, type: string, data: string }> }}
 */
export function parseRegKeyEnum(stdout, exitCode = 0) {
  if (exitCode === REG_NOT_FOUND) return { found: false, values: [] };
  const values = [];
  for (const m of String(stdout ?? '').matchAll(/^[ \t]*(\S+)\s+REG_\w+\s+(.+?)\s*$/gm)) {
    values.push({ name: m[1], type: 'REG_SZ', data: m[2] });
  }
  return { found: values.length > 0, values };
}

/**
 * Interpret ONE read result against its read spec.
 * @param {import('../renderer/types.ts').RegistryRead} read
 * @param {{ found: boolean, value?: string | null, values?: Array<{ name: string, type: string, data: string }> }} res
 * @returns {{ state: 'enabled'|'disabled'|'unknown'|'default', detail: string }}
 */
export function interpretRead(read, res) {
  if (!res.found) return { state: 'default', detail: 'not present' };
  // Enumerate-style read: the `on` field is a token searched in any value.
  if (read.value === null) {
    const flagged = (res.values ?? []).filter((v) => normRegValue(v.data).includes(normRegValue(read.on)));
    if (flagged.length > 0) {
      return { state: 'enabled', detail: `${flagged.length} app(s) carry the ${read.on} flag` };
    }
    return { state: 'disabled', detail: 'flags present, none carry the token' };
  }
  const value = res.value;
  const norm = normRegValue(value);
  if (norm === normRegValue(read.on)) return { state: 'enabled', detail: `${read.value}=${value}` };
  if (read.off !== undefined && norm === normRegValue(read.off)) return { state: 'disabled', detail: `${read.value}=${value}` };
  return { state: 'unknown', detail: `${read.value}=${value} (unexpected)` };
}

/**
 * Combine per-read states into the entry state. Unknown (unexpected value)
 * wins - the UI must not guess; then enabled > disabled > default.
 * @param {import('../renderer/types.ts').RegistryEntry} entry
 * @param {Array<{ read: object, res: { found: boolean, value?: string|null, values?: Array<object> } }>} reads
 * @returns {{ state: 'enabled'|'disabled'|'unknown'|'default', detail: string }}
 */
export function interpretEntry(entry, reads) {
  const interpreted = reads.map(({ read, res }) => ({ read, res, out: interpretRead(read, res) }));
  if (interpreted.some(({ out }) => out.state === 'unknown')) return { state: 'unknown', detail: 'Unexpected registry values - inspect the reads below' };
  if (interpreted.some(({ out }) => out.state === 'enabled')) {
    return { state: 'enabled', detail: interpreted.map(({ out }) => out.detail).join(' · ') };
  }
  if (interpreted.some(({ out }) => out.state === 'disabled')) {
    return { state: 'disabled', detail: interpreted.map(({ out }) => out.detail).join(' · ') };
  }
  return { state: 'default', detail: entry.absentLabel };
}

// ---------------------------------------------------------------------------
// Real adapter (read-only reg.exe queries via injectable execFile)
// ---------------------------------------------------------------------------

/**
 * Query one registry value read-only. Never throws - an absent key/value,
 * a spawn failure or a timeout all degrade to { found: false }.
 */
async function queryRead(read, exec) {
  const args = read.value === null
    ? ['query', read.path]
    : ['query', read.path, '/v', read.value];
  try {
    const { stdout } = await exec('reg', args, { windowsHide: true, maxBuffer: 64 * 1024, timeout: 10000 });
    return read.value === null
      ? parseRegKeyEnum(stdout)
      : parseRegValueOutput(stdout);
  } catch (err) {
    // reg.exe exits 1 for absent keys/values; anything else (spawn failure,
    // timeout) also degrades to not-found - the catalog reads as 'default'.
    return read.value === null
      ? parseRegKeyEnum(typeof err?.stdout === 'string' ? err.stdout : '', err?.code)
      : parseRegValueOutput(typeof err?.stdout === 'string' ? err.stdout : '', err?.code);
  }
}

/**
 * Read every catalog entry's current state.
 * @param {RegistryEntry[]} [catalog]
 * @param {{ exec?: typeof execFile }} [deps]
 * @returns {Promise<{ entries: RegistryEntry[], states: Array<{ id: string, state: string, detail: string, reads: Array<{ read: object, found: boolean, value: string|null, state: string, detail: string }> }> }>}
 */
export async function readCatalogStates(catalog = REGISTRY_CATALOG, { exec = execFile } = {}) {
  const states = [];
  for (const entry of catalog) {
    const reads = [];
    for (const read of entry.reads) {
      const res = await queryRead(read, exec);
      const { state, detail } = interpretRead(read, res);
      reads.push({
        read,
        res,
        found: res.found,
        value: res.found && read.value !== null ? (res.value ?? null) : null,
        state,
        detail,
      });
    }
    const { state, detail } = interpretEntry(entry, reads.map((r) => ({ read: r.read, res: r.res })));
    states.push({
      id: entry.id,
      state,
      detail,
      reads: reads.map(({ read, found, value, state: s, detail: d }) => ({ read, found, value, state: s, detail: d })),
    });
  }
  return { entries: catalog, states };
}

/**
 * Real adapter - injected into the IPC handlers in the product path.
 */
export function createRegistryCatalog(deps = {}) {
  return { get: () => readCatalogStates(REGISTRY_CATALOG, { exec: deps.execFile ?? execFile }) };
}

// ---------------------------------------------------------------------------
// Mock registry STATE - a mutable, in-memory stand-in for the real registry
// shared by the mock READ adapter (createMockRegistryCatalog) and the mock
// APPLY adapter (createMockRegistryApply in registry-apply.js). Applying a
// command step mutates the state exactly like the real reg.exe command
// would (add -> value present; delete -> value absent), so the read side
// honestly reflects what the apply side "wrote". Never touches the real
// registry.
// ---------------------------------------------------------------------------

const MOCK_READ_STATES = {
  // MPO: HKLM unset, HKCU explicitly 0x0 (an app reset it) -> entry 'disabled'.
  mpo: [
    { found: false, value: null, state: 'default', detail: 'not present' },
    { found: true, value: '0x0', state: 'disabled', detail: 'MPOHack=0x0' },
    { found: false, value: null, state: 'default', detail: 'not present' },
  ],
  // HAGS on (HwSchMode=2 - the common Win11 default).
  hags: [{ found: true, value: '0x2', state: 'enabled', detail: 'HwSchMode=0x2' }],
  // Game DVR policy not configured.
  'game-dvr': [{ found: false, value: null, state: 'default', detail: 'not present' }],
  // TDR delay: both values absent - Windows uses its 2 s / 5 s defaults.
  'tdr-delay': [
    { found: false, value: null, state: 'default', detail: 'not present' },
    { found: false, value: null, state: 'default', detail: 'not present' },
  ],
  // One app flagged for fullscreen-optimizations-off (enumerate read).
  'fullscreen-optimizations': [{
    found: true,
    value: null,
    values: [{ name: 'game.exe', type: 'REG_SZ', data: '~ FULLSCREENOPTIMIZATIONS' }],
    state: 'enabled',
    detail: '1 app(s) carry the FULLSCREENOPTIMIZATIONS flag',
  }],
};

/**
 * Create a mutable mock registry state, seeded from the deterministic
 * fixture states (one per vocabulary entry). The returned `applyStep`
 * applies ONE command step (the exact shape the M3-B descriptors use):
 * add -> the matching read becomes present with the step's data; delete ->
 * the matching read becomes absent; snapshot -> the value's CURRENT data is
 * recorded once per store key; restore -> the recorded data is written back,
 * or the value is deleted when it did not exist when the snapshot was taken.
 * A step that matches no read is a no-op (the catalog only writes what it
 * reads - but it must not throw).
 *
 * The snapshot map is the mock twin of the elevated helper's
 * `HKLM\SOFTWARE\ArcPower\Tweaks\<entry>` snapshot key: first snapshot
 * wins, so re-applying never overwrites the pre-tweak values, and a completed
 * restore clears the recording so it cannot apply twice.
 * @param {RegistryEntry[]} [catalog]
 */
export function createMockRegistryState(catalog = REGISTRY_CATALOG) {
  const state = new Map();
  /** store key -> Map(value name -> { captured: true, data: string | null }) */
  const snapshots = new Map();
  for (const entry of catalog) {
    const readStates = MOCK_READ_STATES[entry.id] ?? entry.reads.map(() => ({ found: false, value: null, state: 'default', detail: 'not present' }));
    state.set(entry.id, entry.reads.map((read, i) => ({
      read,
      found: readStates[i]?.found ?? false,
      value: readStates[i]?.value ?? null,
      values: readStates[i]?.values ?? null,
    })));
  }
  /** The one read record that owns (path, value) - the write target of a step. */
  const targetOf = (path, value) => {
    for (const reads of state.values()) {
      for (const rec of reads) {
        if (rec.read.value !== null && rec.read.path === path && rec.read.value === value) return rec;
      }
    }
    return null;
  };
  /** DWORD step data is decimal in the catalog; the read side shows reg.exe hex. */
  const dwordHex = (data) => `0x${(Number.parseInt(String(data), 10) >>> 0).toString(16)}`;
  return {
    /**
     * Apply one step. Returns true when it changed the state and false when it
     * was a legitimate no-op (a restore with nothing recorded) - the mock
     * twin of the native StepOutcome, so the revert message can say
     * "nothing was restored" instead of claiming a write.
     */
    applyStep(step) {
      if (step.kind === 'snapshot') {
        const store = snapshots.get(step.store) ?? new Map();
        snapshots.set(step.store, store);
        // First snapshot wins - a second Enable must not record the 60 s values.
        if (store.has(step.value)) return false;
        const rec = targetOf(step.path, step.value);
        store.set(step.value, { captured: true, data: rec?.found ? rec.value : null });
        return true;
      }
      if (step.kind === 'restore') {
        const store = snapshots.get(step.store);
        const prior = store?.get(step.value);
        if (!prior) return false; // No snapshot recorded - nothing to restore.
        const rec = targetOf(step.path, step.value);
        if (!rec) return false;
        rec.found = prior.data !== null;
        rec.value = prior.data;
        rec.values = null;
        // One-shot restore: a later Revert must not overwrite a value the
        // user changed after this revert.
        store.delete(step.value);
        return true;
      }
      for (const reads of state.values()) {
        for (const rec of reads) {
          if (rec.read.value === null || rec.read.path !== step.path || rec.read.value !== step.value) continue;
          if (step.kind === 'add') {
            rec.found = true;
            rec.value = dwordHex(step.data);
            rec.values = null;
          } else if (step.kind === 'delete') {
            rec.found = false;
            rec.value = null;
            rec.values = null;
          }
        }
      }
      return true;
    },
    readsOf(entryId) {
      return state.get(entryId) ?? [];
    },
    /**
     * Test-only seed: replace one read's current state (e.g. a user's custom
     * TDR delay) before applying, so the snapshot/restore path is provable.
     */
    seedRead(entryId, valueName, next) {
      const rec = state.get(entryId)?.find((r) => r.read.value === valueName);
      if (!rec) throw new Error(`unknown mock read ${entryId}/${valueName}`);
      rec.found = next?.found ?? false;
      rec.value = next?.value ?? null;
      rec.values = next?.values ?? null;
    },
    snapshotOf(store) {
      return snapshots.get(store) ?? new Map();
    },
  };
}

/**
 * Mock adapter - used whenever the app runs in mock mode (tests, --ui-verify,
 * RID_BACKEND=mock). Deterministic fixture states, one per vocabulary entry;
 * never spawns reg.exe. When a `state` (createMockRegistryState) is shared
 * with the mock apply adapter, applies are reflected in subsequent reads.
 * @param {RegistryEntry[]} [catalog]
 * @param {{ state?: ReturnType<typeof createMockRegistryState> }} [deps]
 */
export function createMockRegistryCatalog(catalog = REGISTRY_CATALOG, { state = createMockRegistryState(catalog) } = {}) {
  return {
    get: async () => {
      const states = catalog.map((entry) => {
        const readStates = state.readsOf(entry.id);
        const reads = entry.reads.map((read, i) => {
          const rec = readStates[i] ?? { found: false, value: null };
          const { state: s, detail } = interpretRead(read, { found: rec.found, value: rec.value, values: rec.values ?? undefined });
          return {
            read,
            res: { found: rec.found, value: rec.value, values: rec.values ?? undefined },
            found: rec.found,
            value: rec.value,
            state: s,
            detail,
          };
        });
        const { state: s, detail } = interpretEntry(entry, reads.map((r) => ({ read: r.read, res: r.res })));
        return { id: entry.id, state: s, detail, reads: reads.map(({ read, found, value, state: st, detail: d }) => ({ read, found, value, state: st, detail: d })) };
      });
      return { entries: catalog, states };
    },
  };
}
