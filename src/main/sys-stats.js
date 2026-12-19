// Arc Power - M4-D2 sys-stats module (electron-free).
//
// Four live system stats for the telemetry sample:
//   cpuUtilPct       - the FORMATTED "% Processor Time" - single sample of
//                      Win32_PerfFormattedData_Counters_ProcessorInformation
//                      (_Total instance). The OS already publishes it as
//                      0..100, so there is NO delta math (the raw-counter
//                      rolling delta was removed in fix round 2: on the
//                      live machine the raw _Total counters behave as a
//                      per-logical-processor accumulation - ~8× inflated,
//                      collapsed under load);
//   cpuFreqMhz       - round(MaxClockSpeed × "% Processor Performance" /
//                      100) - single sample of the SAME formatted class
//                      (fix round 2): freqFromPerfPct(fmtPerf, maxClock).
//                      The formatted counter is the honest frequency
//                      signal: on this BCLK-overclocked Z97 machine it
//                      reads 130 (load-invariant - the ratio is locked at
//                      33 and the bus at ~130 MHz), so the row shows
//                      round(3301 × 130 / 100) = 4291 MHz = the
//                      "4.3 GHz" (live-verified 2026-08-07). On machines
//                      where the counter caps at 100 the row honestly
//                      reads base × %-of-max (documented in the report);
//   cpuTempC         - M4L (B4): the PawnIO MSR provider FIRST (the REAL
//                      package sensor: TjMax - DTS, bit-31 gated; null on
//                      any driver/AV problem), then the WMI fallback:
//                      1. MSAcpi_ThermalZoneTemperature (root\wmi,
//                         CurrentTemperature in Kelvin*10 - the ACPI thermal
//                         zones; present on many laptops, EMPTY on this
//                         Z97 desktop);
//                      2. Win32_PerfFormattedData_Counters_ThermalZoneInfo-
//                         mation Temperature (K*10 -> C; 0 -> null) - the
//                         perf counter fallback.
//                      The max across all zones of the chosen source is
//                      reported (the hottest zone); the shared frozenDrop
//                      (last 5 identical samples -> null) applies ONLY to
//                      the WMI sources (a static board zone must not
//                      masquerade as a CPU sensor) - the MSR reading is a
//                      live sensor and never trips it.
//   gpuMemUsedBytes  - Win32_PerfFormattedData_GPUPerformanceCounters_
//                      GPUAdapterMemory "DedicatedUsage" (bytes) for the
//                      instance whose name encodes the backend device's
//                      LUID ("luid_0x00000000_0x0000ADFB_phys_0" - live on
//                      the A770). The IGCL bindings expose NO adapter LUID
//                      (verified against igcl-bindings.js), so the LUID is
//                      resolved through the DXGI display enumeration link
//                      (fps-dxgi.js GetDesc1: DeviceId 0x56A0 → LUID
//                      0xADFB); null when unmatched.
//   cpuPowerW         - M4L (B4): the PawnIO MSR RAPL provider FIRST (the
//                      (dE x 2^-ESU) / dt package-energy delta; the first
//                      sample calibrates -> null), then the WMI fallback:
//                      Win32_PerfFormattedData_PowerMeter_PowerMeter, the
//                      FORMATTED counter property 'Power' (already watts -
//                      no conversion). The class is often ABSENT on
//                      desktops (no power-metering hardware), so it
//                      honestly degrades to null ('-' in the UI).
//   gpuUtilPct        - M4-I: the native D3DKMT adapter/node running-time
//                      counters for the matched LUID (the Task Manager-style
//                      busiest-node value), with the Windows GPU Engine
//                      performance counter (PDH/Get-Counter) as the explicit
//                      fallback. Null when neither source has a fresh,
//                      physically matched sample.
//
// ONE PowerShell query per sample() reads every source at once (all
// single-sample formatted values - no cross-tick state, no deltas). In the
// production telemetry lane, GPU utilization is deliberately split into its
// own native/PDH lane: the CIM query can take several seconds and must not
// hold a Task Manager-style utilization value hostage. Each query has its
// own in-flight guard, and any failure degrades per-field to null (honest
// '-' in the UI, never a crash).
//
// Mock mode (createMockSysStats): fixed deterministic values so ui-verify
// pins are stable; never spawns PowerShell. M4-I: the mock temperature
// VARIES (61/62 alternating) so the pins stay live, with the RID_MOCK_
// FROZEN_TEMP=1 knob returning a CONSTANT (the shared frozenDrop then
// reports '-' - the verifiable Z97-static-zone shape) and a RID_MOCK_
// NO_POWER_METER=1 knob (cpuPowerW null - the honest no-metering shape).
//
// M17g (the CPU fast lane - the measured 3.7 s query is the root cause of
// the CPU fields ignoring the overlay polling-rate slider): the adapter
// SPLITS into two lanes. The FAST lane (sampleFast) reads the per-tick
// NATIVE fields - cpuUtilPct via kernel32 GetSystemTimes deltas (koffi,
// the memory-util test-harness pattern; the FIRST sample is null - a
// delta needs two reads), cpuTempC + cpuPowerW via the EXISTING MSR/
// PawnIO reads (native - they must not wait behind the query) and
// memoryUsedBytes via the EXISTING GlobalMemoryStatusEx detector - never
// blocks, never spawns PowerShell. The SLOW lane (sampleSlow) is the
// existing PowerShell CIM query (unchanged semantics; the inflight guard
// stays) refreshing the remaining OS-counter fields (gpuMemUsedBytes /
// gpuUtilPct / cpuFreqMhz + the MSR-less WMI temp/power fallbacks) into
// the shared cache, on its own background timer (startSlowLane - the
// honest wording: a 2.5 s timer whose EFFECTIVE refresh is the query
// duration, ~3.7 s on this box; the inflight guard prevents overlap). The
// merged cache is FAST ?? SLOW - the fast native value wins per field over
// the cached slow value; the telemetry push samples the fast lane per
// tick and emits IMMEDIATELY (never awaits the query). The once-per-
// session MSR degrade notes (fireMsrDegrade/fireMsrPowerDegrade) MOVE
// WITH the MSR reads to the fast lane (a degrade must still fire, never
// lost in the move); the frozenDrop window STAYS with the slow-lane WMI
// temp fallbacks (the MSR reading is live - the drop never applies to it).

import { execFile as nodeExecFile, spawn as nodeSpawn } from 'node:child_process';
import { createInterface } from 'node:readline';
import { promisify } from 'node:util';
import koffi from 'koffi';
import { isIntegratedStyleDevice } from './backend/units.js';
import { createD3dkmtGpuUtilReader } from './d3dkmt-gpu-util.js';
import { TELEMETRY_POLL_MS_DEFAULT } from './telemetry/constants.js';

const execFile = promisify(nodeExecFile);

export const POWERSHELL_EXE = 'C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe';
// GPU Engine samples are refreshed by the dedicated PowerShell lane. Do not
// let a stalled counter query masquerade as a current Task Manager value.
export const GPU_UTIL_STALE_MS = 8000;
const ARC_SLEEP_GPU_UTIL_STALE_MS = 5000;
const PERSISTENT_WORKER_RETRY_BASE_MS = 1000;
const PERSISTENT_WORKER_RETRY_MAX_MS = 30000;
const FALLBACK_RETRY_THRESHOLD = 3;
const FALLBACK_RETRY_MAX_MS = 10000;
const SLOW_FALLBACK_STALE_MS = 10000;
// The legacy broad system-stat query and the one-shot fallback use a
// two-sample rate read. The production dedicated lane keeps one continuous
// provider alive, so it can retain the counter baseline without paying cold
// PowerShell startup on every utilization tick.
export const GPU_ENGINE_SAMPLE_INTERVAL_SEC = 1;

// The GPU Engine lane is independent from the broad CIM lane. The cadence is
// intentionally shorter than the old 2.5 s slow lane; the query itself still
// determines the effective refresh and the in-flight guard prevents overlap.
export const GPU_UTIL_LANE_CADENCE_MS = TELEMETRY_POLL_MS_DEFAULT;

// Slice B (F2): the GPU-util lane follows the EFFECTIVE overlayPollMs
// (ipc-core clamps it to 100..2000, default 600, and passes the clamped
// value here). These bounds mirror that clamp defensively for direct
// deps/callers; a non-finite value degrades to the shared 600 ms default.
export const GPU_UTIL_LANE_CADENCE_MIN_MS = 100;
export const GPU_UTIL_LANE_CADENCE_MAX_MS = 2000;
export function clampGpuUtilLaneCadenceMs(v) {
  const n = typeof v === 'number' && Number.isFinite(v) ? v : GPU_UTIL_LANE_CADENCE_MS;
  return Math.min(GPU_UTIL_LANE_CADENCE_MAX_MS, Math.max(GPU_UTIL_LANE_CADENCE_MIN_MS, Math.round(n)));
}

/**
 * The per-tick CIM query: the _Total processor FORMATTED counters (the OS's
 * own 0..100 "% Processor Time" and the "% Processor Performance" frequency
 * signal), the thermal zones, the GPU adapter memory perf counters (the
 * instance names encode the adapter LUID) and the CPU's MaxClockSpeed (the
 * frequency multiplier). Serialized to JSON by PowerShell itself (the parse
 * side stays dumb); missing classes degrade to null/[].
 * @returns {string}
 */
export function buildSysStatsScript(options = {}) {
  const includeGpuEngine = options.includeGpuEngine !== false;
  const gpuEngineLines = includeGpuEngine
    ? [
      // M4-I: query the PDH GPU Engine counter directly. Its InstanceName uses
      // the same LUID/engine identity as the formatted WMI rows, but this is
      // the live performance-counter source used by Windows' GPU views. The
      // counter is a rate: the first collection seeds its previous value, so
      // use the second sample from a one-second interval.
      `$gpuEngSample = Get-Counter '\\GPU Engine(*)\\Utilization Percentage' -SampleInterval ${GPU_ENGINE_SAMPLE_INTERVAL_SEC} -MaxSamples 2 -ErrorAction SilentlyContinue | Select-Object -Last 1`,
      '$gpuEng = @($gpuEngSample.CounterSamples | ForEach-Object { [pscustomobject]@{ Name = $_.InstanceName; UtilizationPercentage = $_.CookedValue } })',
    ]
    : ['$gpuEng = @()'];
  return [
    '$ErrorActionPreference = \'SilentlyContinue\'',
    '$cpu = Get-CimInstance Win32_PerfFormattedData_Counters_ProcessorInformation -Filter "Name=\'_Total\'" | Select-Object -First 1 Name,PercentProcessorTime,PercentProcessorPerformance',
    '$proc = Get-CimInstance Win32_Processor | Select-Object -First 1 MaxClockSpeed',
    '$tz = @(Get-CimInstance Win32_PerfFormattedData_Counters_ThermalZoneInformation | Select-Object Name,Temperature)',
    // M4J (C): the MSAcpi ACPI-zone source (root\wmi namespace) - the
    // FIRST-precedence CPU-temp source; CurrentTemperature is Kelvin*10.
    // The class is EMPTY on this Z97 desktop (honest degrade to the perf
    // counter below).
    '$msa = @(Get-CimInstance -Namespace root\\wmi -ClassName MSAcpi_ThermalZoneTemperature | Select-Object CurrentTemperature)',
    '$gpu = @(Get-CimInstance Win32_PerfFormattedData_GPUPerformanceCounters_GPUAdapterMemory | Select-Object Name,DedicatedUsage,SharedUsage)',
    ...gpuEngineLines,
    // M4-H: the PowerMeter perf counter - the FORMATTED 'Power' property is
    // already in watts (N9). The class is often absent (no metering
    // hardware) -> null, the honest '-' degrade.
    '$pm = @(Get-CimInstance Win32_PerfFormattedData_PowerMeter_PowerMeter | Select-Object -First 1 Power)',
    '[pscustomobject]@{ cpu = $cpu; maxClockMhz = $proc.MaxClockSpeed; thermal = $tz; msaThermal = $msa; gpuMem = $gpu; gpuEng = $gpuEng; powerMeter = $pm } | ConvertTo-Json -Depth 3 -Compress',
  ].join('; ');
}

/**
 * The dedicated GPU Engine query used by the production telemetry lane. It
 * returns only the rate-counter rows, so the slow CIM/WMI fields cannot delay
 * or overwrite the utilization cache.
 * @returns {string}
 */
export function buildGpuEngineScript() {
  return [
    '$ErrorActionPreference = \'SilentlyContinue\'',
    `$gpuEngSample = Get-Counter '\\GPU Engine(*)\\Utilization Percentage' -SampleInterval ${GPU_ENGINE_SAMPLE_INTERVAL_SEC} -MaxSamples 2 -ErrorAction SilentlyContinue | Select-Object -Last 1`,
    '$gpuEng = @($gpuEngSample.CounterSamples | ForEach-Object { [pscustomobject]@{ Name = $_.InstanceName; UtilizationPercentage = $_.CookedValue } })',
    '[pscustomobject]@{ gpuEng = $gpuEng } | ConvertTo-Json -Depth 3 -Compress',
  ].join('; ');
}

/**
 * Build the long-lived GPU Engine reader used by the production lane. Keeping
 * PowerShell alive avoids paying its provider/process startup cost on every
 * utilization tick. Each JSON line is one current counter snapshot from the
 * provider's maintained rate baseline; the one-shot buildGpuEngineScript()
 * remains the fallback when the worker cannot be started.
 * @returns {string}
 */
export function buildGpuEngineWorkerScript() {
  return [
    '$ErrorActionPreference = \'SilentlyContinue\'',
    'Get-Counter \'\\GPU Engine(*)\\Utilization Percentage\' -SampleInterval 1 -Continuous -ErrorAction SilentlyContinue | ForEach-Object {',
    '$gpuEng = @($_.CounterSamples | ForEach-Object { [pscustomobject]@{ Name = $_.InstanceName; UtilizationPercentage = $_.CookedValue } })',
    '[pscustomobject]@{ gpuEng = $gpuEng } | ConvertTo-Json -Depth 3 -Compress',
    '[Console]::Out.Flush()',
    '}',
  ].join('; ');
}

/**
 * Build a request-driven worker for the broad system-stats query. Each stdin
 * line is a request id and each stdout line is that id plus one JSON result.
 * The query itself is the same script used by the one-shot path.
 * @param {{ includeGpuEngine?: boolean }} [options]
 * @returns {string}
 */
export function buildSysStatsWorkerScript(options = {}) {
  const query = buildSysStatsScript(options);
  return [
    '$ErrorActionPreference = \'SilentlyContinue\'',
    `$query = { ${query} }`,
    'while ($null -ne ($request = [Console]::In.ReadLine())) {',
    'try { $payload = (& $query | Out-String).Trim(); [Console]::Out.WriteLine($request + [char]9 + $payload); [Console]::Out.Flush() } catch { [Console]::Out.WriteLine($request + [char]9 + \'{}\'); [Console]::Out.Flush() }',
    '}',
  ].join('; ');
}

/**
 * Parse the small JSON envelope emitted by buildGpuEngineScript().
 * @param {string} stdout
 * @returns {Array<{ name: string | null, utilPct: number | null }>}
 */
export function parseGpuEngineOutput(stdout) {
  let raw = null;
  try {
    raw = JSON.parse(String(stdout ?? ''));
  } catch {
    return [];
  }
  const rows = Array.isArray(raw?.gpuEng)
    ? raw.gpuEng
    : raw?.gpuEng
      ? [raw.gpuEng]
      : [];
  return rows.map((g) => ({
    name: typeof g?.Name === 'string' && g.Name ? g.Name : null,
    utilPct: typeof g?.UtilizationPercentage === 'number' && Number.isFinite(g.UtilizationPercentage)
      ? g.UtilizationPercentage
      : null,
  }));
}

/**
 * Parse the JSON output into the per-tick sample. Any missing piece
 * degrades to null / empty - the single-sample mapping below then reports
 * null honestly (fix round 2: the fields are the OS-formatted values, NOT
 * raw counters - no Timestamp_PerfTime is queried or parsed anymore).
 * @param {string} stdout
 * @returns {{
 *   fmtUtil: number | null, fmtPerf: number | null,
 *   maxClockMhz: number | null, tempK10Max: number | null,
 *   msaTempK10Max: number | null,
 *   gpuMemRows: Array<{ name: string | null, dedicatedUsage: number | null, sharedUsage: number | null }>,
 *   gpuEngRows: Array<{ name: string | null, utilPct: number | null }>,
 *   powerW: number | null,
 * }}
 */
export function parseSysStatsOutput(stdout) {
  let raw = null;
  try {
    raw = JSON.parse(String(stdout ?? ''));
  } catch {
    return { fmtUtil: null, fmtPerf: null, maxClockMhz: null, tempK10Max: null, msaTempK10Max: null, gpuMemRows: [], gpuEngRows: [], powerW: null };
  }
  const num = (v) => (typeof v === 'number' && Number.isFinite(v) ? v : null);
  const cpu = raw?.cpu ?? {};
  const thermal = Array.isArray(raw?.thermal) ? raw.thermal : [];
  const temps = thermal
    .map((t) => num(t?.Temperature))
    .filter((t) => t !== null && t > 0);
  // M4J (C): the MSAcpi root\wmi zones - CurrentTemperature in Kelvin*10
  // (same scale as the perf counter, so the same /10 conversion applies).
  const msaThermal = Array.isArray(raw?.msaThermal) ? raw.msaThermal : [];
  const msaTemps = msaThermal
    .map((t) => num(t?.CurrentTemperature))
    .filter((t) => t !== null && t > 0);
  const gpuMemRows = (Array.isArray(raw?.gpuMem) ? raw.gpuMem : []).map((g) => ({
    name: typeof g?.Name === 'string' && g.Name ? g.Name : null,
    dedicatedUsage: num(g?.DedicatedUsage),
    sharedUsage: num(g?.SharedUsage),
  }));
  // M4-I: the GPUEngine rows - UtilizationPercentage may be null/absent
  // (an unpopulated counter -> gpuUtilPct reports null, the honest '-').
  const gpuEngRows = (Array.isArray(raw?.gpuEng) ? raw.gpuEng : []).map((g) => ({
    name: typeof g?.Name === 'string' && g.Name ? g.Name : null,
    utilPct: num(g?.UtilizationPercentage),
  }));
  return {
    fmtUtil: num(cpu.PercentProcessorTime),
    fmtPerf: num(cpu.PercentProcessorPerformance),
    maxClockMhz: num(raw?.maxClockMhz),
    tempK10Max: temps.length > 0 ? Math.max(...temps) : null,
    msaTempK10Max: msaTemps.length > 0 ? Math.max(...msaTemps) : null,
    gpuMemRows,
    gpuEngRows,
    // M4-H: the PowerMeter's formatted 'Power' (watts); an absent class /
    // 0 reading degrades to null (the honest '-' - never a fake 0 W).
    powerW: num(raw?.powerMeter?.Power) > 0 ? num(raw?.powerMeter?.Power) : null,
  };
}

/**
 * The cpuFreqMhz single-sample mapping (fix round 2): the FORMATTED
 * "% Processor Performance" counter is a percentage of the max clock -
 * round(MaxClockSpeed × PercentProcessorPerformance / 100). On this
 * BCLK-overclocked machine: round(3301 × 130 / 100) = 4291 MHz (the
 * user's "4.3 GHz"). No delta math - the OS publishes the value directly.
 * Null when the percentage or the max clock is unknown.
 * @param {number | null} perfPct
 * @param {number | null} maxClockMhz
 * @returns {number | null}
 */
export function freqFromPerfPct(perfPct, maxClockMhz) {
  if (perfPct === null || maxClockMhz === null || maxClockMhz <= 0) return null;
  return Math.round((perfPct * maxClockMhz) / 100);
}

/**
 * The GPU instance-name matcher: the perf-counter instance names encode
 * the adapter LUID as "luid_0x<high:08X>_0x<low:08X>_phys<N>". Returns
 * true when the name starts with the LUID's encoded prefix (any phys
 * index - an adapter can expose several).
 * @param {string | null} instanceName
 * @param {{ high: number, low: number } | null} luid
 * @returns {boolean}
 */
export function instanceMatchesLuid(instanceName, luid) {
  if (!instanceName || !luid) return false;
  // The perf-counter names render the LUID in UPPERCASE hex
  // ("luid_0x00000000_0x0000ADFB_phys_0" - live on the A770).
  const prefix = `luid_0x${(luid.high >>> 0).toString(16).padStart(8, '0')}_0x${(luid.low >>> 0).toString(16).padStart(8, '0')}_phys_`;
  return instanceName.toLowerCase().startsWith(prefix);
}

/**
 * Aggregate GPUAdapterMemory usage for one selected adapter. All matching
 * phys_N rows contribute finite, non-negative values; no first-row or ordinal
 * choice is made. Integrated/mobile targets prefer SharedUsage because
 * built-in Arc adapters can expose only a small dedicated aperture (for
 * example, B390 may report 128 MiB while using system-shared memory).
 * DedicatedUsage remains a fallback when the OS omits SharedUsage.
 * @param {Array<{name: string|null, dedicatedUsage: number|null, sharedUsage: number|null}>} rows
 * @param {{high: number, low: number}|null} luid
 * @param {{integrated?: boolean, mobile?: boolean, dedicatedCapacityBytes?: number|null}} target
 * @returns {{bytes: number, source: 'dedicated'|'shared'}|null}
 */
export function gpuMemoryUsageOf(rows, luid, target = {}) {
  const allRows = Array.isArray(rows) ? rows : [];
  const integratedOrMobile = target?.integrated === true || target?.mobile === true;
  // A missing LUID is normally an identity failure and must not become an
  // ordinal GPU match. The one-row exception is safe for a built-in adapter:
  // there is no competing GPUAdapterMemory row to confuse it with.
  const matchingRows = luid
    ? allRows.filter((row) => instanceMatchesLuid(row?.name, luid))
    : (integratedOrMobile && allRows.length === 1 ? allRows : []);
  if (matchingRows.length === 0) return null;
  const validUsage = (value) => Number.isFinite(value) && value >= 0;
  const hasSharedUsage = integratedOrMobile && matchingRows.some((row) => validUsage(row?.sharedUsage));
  const preferredSource = hasSharedUsage ? 'shared' : 'dedicated';
  const preferredField = preferredSource === 'shared' ? 'sharedUsage' : 'dedicatedUsage';
  let total = 0;
  let count = 0;
  for (const row of matchingRows) {
    const value = row?.[preferredField];
    if (!validUsage(value)) continue;
    total += value;
    count += 1;
  }
  if (count > 0) return { bytes: total, source: preferredSource };
  // Some older counter providers emit only DedicatedUsage for an integrated
  // adapter. Preserve a useful reading without mixing the two counters.
  if (preferredSource === 'shared') {
    total = 0;
    count = 0;
    for (const row of matchingRows) {
      const value = row?.dedicatedUsage;
      if (!validUsage(value)) continue;
      total += value;
      count += 1;
    }
    if (count > 0) return { bytes: total, source: 'dedicated' };
  }
  return null;
}

/**
 * M4-I (C1): the shared FROZEN-zone drop - given the rolling window of the
 * last thermal samples, report null when the last 5 are IDENTICAL (a
 * static board zone, NOT a CPU sensor - the Z97 machine's thermal zones
 * report 301/303 Kx10 and NEVER change, so the "stuck 30" is exactly this
 * value; with no real CPU-temp source the honest answer is '-').
 * Otherwise the LATEST sample. Applies to the temperature only (the
 * wattage stays raw). Pure; shared by the real adapter AND the mock
 * (RID_MOCK_FROZEN_TEMP=1 makes the mock's constant temp trip it).
 * @param {Array<number|null>} lastSamples the rolling window (oldest
 *   first; the caller keeps the last 5)
 * @returns {number | null}
 */
export function frozenDrop(lastSamples) {
  const window = Array.isArray(lastSamples) ? lastSamples : [];
  if (window.length >= 5) {
    const first = window[0];
    if (first !== null && window.every((v) => v === first)) return null;
  }
  const last = window[window.length - 1];
  return typeof last === 'number' && Number.isFinite(last) ? last : null;
}

/**
 * M4-I (D1): the engine key of a GPUEngine instance name - per physical
 * engine (phys#, eng#, engtype) grouping key. The live name format (probed
 * 2026-08-08):
 * "pid_12336_luid_0x00000000_0x0000ADFB_phys_0_eng_0_engtype_3D" (the
 * engtype half may be EMPTY: "eng_10_engtype_"). Unparseable names fall
 * back to the whole name (a distinct key - never a cross-engine merge).
 * @param {string | null} instanceName
 * @returns {string}
 */
export function engineKeyOf(instanceName) {
  const m = String(instanceName ?? '').match(/_phys_(\d+)_eng_(\d+)_engtype_([A-Za-z0-9]*)/i);
  return m ? `phys_${m[1]}|${m[3]}_${m[2]}` : String(instanceName ?? '');
}

/**
 * M4-I (D1): the engine-row LUID matcher - the GPUEngine names carry a
 * pid_<n>_ PREFIX ("pid_12336_luid_0x00000000_0x0000ADFB_phys_0_eng_0_
 * engtype_3D" - live-verified 2026-08-08), so the LUID half must match as
 * a SUBSTRING, never a startswith (the GPUAdapterMemory names start with
 * the LUID directly - instanceMatchesLuid stays for those).
 * @param {string | null} instanceName
 * @param {{ high: number, low: number } | null} luid
 * @returns {boolean}
 */
export function engineRowMatchesLuid(instanceName, luid) {
  if (!instanceName || !luid) return false;
  const encoded = `luid_0x${(luid.high >>> 0).toString(16).padStart(8, '0')}_0x${(luid.low >>> 0).toString(16).padStart(8, '0')}_phys_`;
  return instanceName.toLowerCase().includes(encoded);
}

/**
 * M4-I (D1): aggregate the GPUEngine rows for the matched LUID into the
 * Task Manager-style adapter utilization. The counter exposes one row per
 * process/engine, so sum valid process contributions for each physical
 * engine, cap that engine at 100, then report the busiest engine (MAX across
 * engines). Null when the counter is unpopulated (no matched rows, or every
 * matched row's utilPct is null/absent - the honest '-'; a populated-but-zero
 * counter reports 0).
 * @param {Array<{ name: string | null, utilPct: number | null }>} rows
 * @param {{ high: number, low: number } | null} luid
 * @returns {number | null}
 */
export function gpuUtilPctOf(rows, luid) {
  const list = Array.isArray(rows) ? rows : [];
  if (!luid) return null;
  const matched = list.filter((r) => engineRowMatchesLuid(r.name, luid));
  if (matched.length === 0) return null;
  const byEngine = new Map();
  for (const r of matched) {
    if (typeof r?.utilPct !== 'number' || !Number.isFinite(r.utilPct) || r.utilPct < 0) continue;
    const key = engineKeyOf(r.name);
    const contribution = Math.min(100, r.utilPct);
    byEngine.set(key, Math.min(100, (byEngine.get(key) ?? 0) + contribution));
  }
  if (byEngine.size === 0) return null;
  return Math.max(...byEngine.values());
}

/** Confirm that a process is rendering on the selected adapter from a fresh
 * GPU Engine sample. Unknown or ambiguous counter data never authorizes an
 * FPS-based cap seed. */
export function processUsesGpuFor3d(rows, pid, luid) {
  if (!Array.isArray(rows) || !Number.isSafeInteger(pid) || pid <= 0 || !luid) return false;
  const usageByLuid = new Map();
  for (const row of rows) {
    const match = String(row?.name ?? '').match(/^pid_(\d+)_luid_(0x[0-9a-f]{8})_(0x[0-9a-f]{8})_phys_\d+_eng_\d+_engtype_3d$/i);
    if (!match || Number(match[1]) !== pid) continue;
    if (!Number.isFinite(row?.utilPct) || row.utilPct <= 0) continue;
    const key = `${match[2].toLowerCase()}_${match[3].toLowerCase()}`;
    usageByLuid.set(key, (usageByLuid.get(key) ?? 0) + Math.min(100, row.utilPct));
  }
  const selectedKey = `0x${(luid.high >>> 0).toString(16).padStart(8, '0')}_0x${(luid.low >>> 0).toString(16).padStart(8, '0')}`;
  const selectedUsage = usageByLuid.get(selectedKey) ?? 0;
  if (selectedUsage < 10) return false;
  return [...usageByLuid].every(([key, usage]) => key === selectedKey
    || (selectedUsage - usage >= 5 && selectedUsage >= usage * 2));
}

/** Normalize the LUID shapes used by DXGI, koffi, JSON, and persisted GPU
 * inventory rows into the numeric pair consumed by the perf-counter matcher.
 * A missing/invalid identity must never fall through to an ordinal adapter. */
export function normalizeLuid(value) {
  if (value === null || value === undefined) return null;
  const part = (raw) => {
    if (typeof raw === 'bigint') {
      if (raw < 0n || raw > 0xffffffffn) return null;
      return Number(raw);
    }
    if (typeof raw === 'number') return Number.isSafeInteger(raw) && raw >= 0 && raw <= 0xffffffff ? raw : null;
    if (typeof raw !== 'string' || !raw.trim()) return null;
    const text = raw.trim();
    const parsed = /^0x[0-9a-f]+$/i.test(text)
      ? Number.parseInt(text.slice(2), 16)
      : /^[0-9]+$/.test(text)
        ? Number(text)
        : /^[0-9a-f]+$/i.test(text)
          ? Number.parseInt(text, 16)
          : NaN;
    return Number.isSafeInteger(parsed) && parsed >= 0 && parsed <= 0xffffffff ? parsed : null;
  };
  if (typeof value === 'string') {
    const match = value.trim().match(/^(.*?):(.*?)$/);
    if (!match) return null;
    const high = part(match[1]);
    const low = part(match[2]);
    return high === null || low === null ? null : { high: high >>> 0, low: low >>> 0 };
  }
  if (typeof value !== 'object') return null;
  const high = part(value.high ?? value.High ?? value.highPart ?? value.HighPart);
  const low = part(value.low ?? value.Low ?? value.lowPart ?? value.LowPart);
  return high === null || low === null ? null : { high: high >>> 0, low: low >>> 0 };
}

// ---------------------------------------------------------------------------
// M17g - the GetSystemTimes CPU-utilization reader (kernel32 via koffi)
// ---------------------------------------------------------------------------

// The FILETIME layout (Windows SDK winbase.h): two DWORDs - dwLowDateTime@0
// + dwHighDateTime@4 - one 64-bit count of 100-ns intervals since
// 1601-01-01, 8 bytes total. GetSystemTimes(idle, kernel, user) writes
// three of them; the kernel time INCLUDES the idle time.
export const FILETIME_SIZE = 8;
export const CPU_UTIL_IDLE_OFF = 0;
export const CPU_UTIL_KERNEL_OFF = 8;
export const CPU_UTIL_USER_OFF = 16;

// M17g: the SLOW-lane background cadence - a 2.5 s timer whose EFFECTIVE
// refresh is the query duration (~3.7 s on this box: PowerShell startup +
// the CIM classes). The inflight guard prevents overlap, so a query longer
// than the cadence skips the intermediate ticks - the honest wording: the
// slow-lane fields refresh at the query duration, never the timer.
export const SLOW_LANE_CADENCE_MS = 2500;

/**
 * M17g: the GetSystemTimes CPU-utilization reader (kernel32 via koffi -
 * the memory-util test-harness pattern: the koffi load sits behind the
 * injectable deps.load seam, so the success path + the failure degrades
 * are unit-testable without the real kernel32, and the scripted FILETIME
 * deltas come back EXACTLY).
 *
 * The delta math: over the window between two reads,
 *   busy  = (kernel - idle) + user   (the non-idle time)
 *   total = kernel + user
 *   util% = busy / total x 100
 * The FIRST read is null - a delta needs two reads (the honest '-' for
 * one tick). The deltas are computed in BigInt and converted to Number
 * AFTER the subtraction: the absolute FILETIME values are ~1.3e17 (far
 * above Number.MAX_SAFE_INTEGER 9.0e15), but a sub-second delta is small
 * and exact. Any failure path (load failure, a bad func, the call
 * returning FALSE, any koffi error, a zero-length window, an impossible
 * busy ratio) degrades to null - NEVER a throw (the fps-dxgi pattern).
 * @param {{
 *   load?: (name: string) => object,   // injectable koffi load (tests)
 * }} [deps]
 */
export function createCpuUtilReader(deps = {}) {
  const load = deps.load ?? ((name) => koffi.load(name));
  // The koffi func resolves LAZILY on the first read() (the
  // foreground-api probe pattern - a failed load degrades, never throws).
  let getSystemTimes = null;
  // The last successful read's FILETIMEs (BigInt - the delta baseline);
  // null until the first successful read (the baseline tick).
  let prev = null;
  const funcOf = () => {
    if (getSystemTimes !== null) return getSystemTimes;
    getSystemTimes = load('kernel32.dll').func('GetSystemTimes', 'int32', ['void*', 'void*', 'void*']);
    return getSystemTimes;
  };

  /**
   * The CPU utilization percent over the window since the previous
   * successful read - or null on the FIRST read (a delta needs two
   * reads) and on ANY failure (the honest degrade, NEVER a throw).
   * @returns {Promise<number | null>} 0..100 or null
   */
  const read = async () => {
    try {
      const fn = funcOf();
      // ONE 24-byte buffer holding the three FILETIMEs (idle@0,
      // kernel@8, user@16 - the CPU_UTIL_*_OFF layout); the kernel and
      // user pointers are the buffer's base + their offsets (koffi
      // address arithmetic - the same single-buffer style as the
      // memory-util MEMORYSTATUSEX; each FILETIME must be its own
      // pointer, kernel32 writes at the start of each).
      const buf = Buffer.alloc(FILETIME_SIZE * 3);
      const base = koffi.address(buf);
      const ok = fn(buf, base + BigInt(CPU_UTIL_KERNEL_OFF), base + BigInt(CPU_UTIL_USER_OFF));
      if (!ok) return null; // GetSystemTimes returned FALSE
      const idle = koffi.decode(buf, CPU_UTIL_IDLE_OFF, 'uint64');
      const kernel = koffi.decode(buf, CPU_UTIL_KERNEL_OFF, 'uint64');
      const user = koffi.decode(buf, CPU_UTIL_USER_OFF, 'uint64');
      if (prev === null) {
        prev = { idle, kernel, user };
        return null; // the baseline - a delta needs two reads
      }
      const idleDelta = idle - prev.idle;
      const kernelDelta = kernel - prev.kernel;
      const userDelta = user - prev.user;
      prev = { idle, kernel, user };
      const total = Number(kernelDelta + userDelta);
      if (!(total > 0)) return null; // a zero-length window degrades
      const busy = Number(kernelDelta - idleDelta + userDelta);
      // An impossible busy ratio (outside [0, total] - a broken counter)
      // degrades honestly, never a fake util (the memory-util pattern).
      if (busy < 0 || busy > total) return null;
      return (busy / total) * 100;
    } catch {
      return null; // ANY koffi error resolves to the honest null
    }
  };

  return { read };
}

/**
 * The real adapter. `luidOf` resolves the backend device's LUID through
 * the DXGI display enumeration link (fps-dxgi.js GetDesc1 - matched by
 * PCI device id); null when the device cannot be matched (gpuMem then
 * reports null honestly).
 * M4L (B4): the MSR provider (createMsrReader) is tried FIRST for the CPU
 * temperature + wattage - the REAL package sensor via PawnIO (TjMax - DTS
 * and the RAPL delta). Each field falls back PER-FIELD to the WMI source
 * when the MSR reading is null (temp -> the frozen-drop-guarded zone
 * sources; power -> the PowerMeter counter). The driver open + module load
 * happen ONCE (lazy, inside the reader - never per tick); the single
 * PowerShell query stays the only WMI source. `onMsrDegrade` fires ONCE
 * with the reader's honest degrade text (the pawnio.eu download link)
 * when the MSR path is unavailable - the log surface for the honest note.
 * M17b (N4): the PER-FIELD POWER degrade - when the POWER reading alone
 * is null (temp may keep working - the AMD frozen-counter / MSR-refusal
 * shape), the reader's named power status (powerStatus()) reaches the
 * log through the SAME onMsrDegrade channel with a 'CPU wattage:'
 * prefix. The both-fields-null path keeps the session-level fireMsrDegrade
 * (never double-fired).
 * @param {{
 *   execFile?: typeof execFile,
 *   spawn?: typeof nodeSpawn,       // persistent GPU Engine worker seam
 *   usePersistentGpuSampler?: boolean, // production defaults to true
 *   luidOf?: (deviceIdHex: string, bdf?: string|null) => Promise<{ high: number, low: number } | null>,
 *   deviceKey?: string|null,       // stable physical adapter identity
 *   pnpDeviceId?: string|null,     // Windows identity fallback
 *   pciVendorId?: string|null,     // PCI identity fallback
 *   deviceIdHex?: string | null,   // e.g. '0x56a0' - the backend device's PCI id
 *   bdf?: string | null,           // durable PCI/BDF bridge for same-model adapters
 *   msrReader?: {                   // M4L: the PawnIO MSR provider (optional)
 *     packageTempC: () => Promise<number | null>,
 *     packagePowerW: () => Promise<number | null>,
 *     status: () => string,
 *     describe: () => string,
 *     powerStatus?: () => string,   // M17b: the per-field power status
 *   } | null,
 *   onMsrDegrade?: (text: string) => void,  // M4L: once-per-session degrade note
 *   memoryUtil?: { detect: () => Promise<number | null> },  // M17g: the RAM
 *                                  // detector (GlobalMemoryStatusEx - the
 *                                  // EXISTING native path; the fast lane's
 *                                  // memoryUsedBytes source). The DEFAULT is
 *                                  // the null-returning detector (the
 *                                  // determinism seam); main.js wires the
 *                                  // real detector in the product path.
 *   cpuUtilReader?: { read: () => Promise<number | null> },  // M17g: the
 *                                  // GetSystemTimes reader; the DEFAULT is
 *                                  // createCpuUtilReader({ load: deps.load })
 *   enableDedicatedGpuSampler?: boolean, // M4-I: production-only GPU
 *                                  // Engine lane; test seams keep it off
 *                                  // unless explicitly enabled
 *   gpuUtilLaneCadenceMs?: number, // Slice B (F2): initial GPU-util lane
 *                                  // cadence (clamped 100..2000, default
 *                                  // 600); setGpuUtilLaneCadenceMs changes it live
 *   load?: (name: string) => object,  // M17g: the injectable koffi load
 *                                  // (the cpu-util reader's test-harness seam)
 *   setInterval?: typeof setInterval,   // M17g: the slow-lane timer seam
 *   clearInterval?: typeof clearInterval,  // (injectable - the tests)
 * }} [deps]
 */
export function createSysStats(deps = {}) {
  const exec = deps.execFile ?? execFile;
  const enableDedicatedGpuSampler = deps.enableDedicatedGpuSampler === true;
  const spawn = deps.spawn ?? nodeSpawn;
  // The production path keeps one PowerShell counter provider alive. Tests
  // that inject execFile retain the deterministic one-shot seam unless they
  // explicitly inject spawn for the worker path.
  const usePersistentGpuSampler = enableDedicatedGpuSampler
    && deps.usePersistentGpuSampler !== false
    && (deps.spawn !== undefined || deps.execFile === undefined);
  const usePersistentSysStatsWorker = deps.usePersistentSysStatsWorker !== false
    && (deps.spawn !== undefined || deps.execFile === undefined);
  const luidOf = deps.luidOf ?? (async () => null);
  let deviceIdHex = deps.deviceIdHex ?? deps.pciDeviceId ?? null;
  let deviceBdf = deps.bdf ?? null;
  // Accept the production target spelling as well as the legacy test/helper
  // alias. The initial record must carry the LUID so the very first dedicated
  // GPU sample cannot land on an identity-less cache.
  let luidOverride = deps.osLuid ?? deps.luid ?? null;
  let targetIntegrated = deps.integrated === true;
  let targetMobile = deps.mobile === true;
  let dedicatedCapacityBytes = deps.dedicatedCapacityBytes ?? deps.vramBytes ?? null;
  const msrReader = deps.msrReader ?? null;
  const onMsrDegrade = deps.onMsrDegrade ?? null;
  // M17g: the RAM detector (GlobalMemoryStatusEx - native). The DEFAULT is
  // the null-returning detector (the determinism seam); main.js wires the
  // real detector in the product path. The fast lane composes its result
  // into the pushed sample - the ipc-core emit-site composition is gone.
  const memoryUtil = deps.memoryUtil ?? { detect: async () => null };
  // M17g: the GetSystemTimes reader (kernel32 via koffi - the memory-util
  // pattern). The koffi load sits behind the injectable deps.load seam
  // (tests); an injected reader substitutes entirely (deps.cpuUtilReader -
  // the fast-lane merge tests).
  const cpuUtilReader = deps.cpuUtilReader ?? createCpuUtilReader({ load: deps.load });
  // M17g: the slow-lane background timer seam (injectable for the tests -
  // the default is the Node globals).
  const setIntervalFn = deps.setInterval ?? setInterval;
  const clearIntervalFn = deps.clearInterval ?? clearInterval;
  const now = deps.now ?? (() => Date.now());
  const monotonicNow = deps.monotonicNow ?? (() => performance.now());
  const retryDelay = (failures) => failures <= 1 ? 0
    : Math.min(PERSISTENT_WORKER_RETRY_BASE_MS * (2 ** Math.max(0, failures - 2)), PERSISTENT_WORKER_RETRY_MAX_MS);
  const fallbackDelay = (failures) => failures >= FALLBACK_RETRY_THRESHOLD
    ? Math.min(PERSISTENT_WORKER_RETRY_BASE_MS * (2 ** Math.max(0, failures - FALLBACK_RETRY_THRESHOLD)), FALLBACK_RETRY_MAX_MS)
    : 0;
  // D3DKMTQueryStatistics reads the adapter/node running-time counters that
  // Windows uses for its headline GPU value. Keep it out of injected test
  // seams (and out of the old PowerShell-only test path), while making it the
  // production-first reader. The existing PDH GPU Engine lane remains the
  // explicit fallback when the native bridge is unavailable or warming.
  const d3dkmtGpuUtil = deps.d3dkmtGpuUtil !== undefined
    ? deps.d3dkmtGpuUtil
    : enableDedicatedGpuSampler && deps.execFile === undefined && deps.spawn === undefined
      ? createD3dkmtGpuUtilReader({ now: monotonicNow })
      : null;
  let maxClockMhz = null; // cached Win32_Processor MaxClockSpeed
  // M17g: the SHARED inflight guard - ONE PowerShell query at a time across
  // BOTH entry points: the legacy sample() delegate's inline seed AND
  // sampleSlow() (a sample() seed in flight makes a slow-lane tick serve
  // the stale cache, and a slow-lane query in flight makes sample() skip
  // its seed - both serve the cache instead of doubling the query).
  let inflight = null;
  // M4-I (C1): the rolling thermal window (last 5 samples) for the shared
  // frozenDrop - the Z97 static board zone trips it ('-' - no real CPU-temp
  // source on this machine; the plan's ground truth).
  let tempWindow = [];
  let msrDegradeFired = false;
  // M17b (N4): the per-field POWER degrade - its OWN once-flag (the power
  // path may degrade while temp keeps working; the AMD named status must
  // reach the log on the power path alone).
  let msrPowerDegradeFired = false;
  // M17g: the shared FAST??SLOW cache - the slow lane's fields, seeded by
  // sampleSlow (the PowerShell query). sampleFast merges its fresh native
  // reads over it (the fast value wins per field; the slow value shows
  // through while a fast field is null - the first GetSystemTimes sample
  // or an MSR-less machine).
  let laneCache = { cpuUtilPct: null, cpuTempC: null, cpuFreqMhz: null, gpuMemUsedBytes: null, gpuMemorySource: null, cpuPowerW: null, gpuUtilPct: null };
  // M17g: the shared timer has an optional startup owner so a canceled,
  // deferred start cannot stop a newer session's lane.
  let slowHandle = null;
  let slowOwner = undefined;
  let slowInflight = false;
  // M4-I: GPU Engine sampling has its own query and timer. The broad CIM
  // query can take several seconds; sharing its in-flight guard would keep
  // the visible GPU percentage stale while Task Manager is already current.
  let gpuHandle = null;
  // Slice B (F2): the live GPU-lane cadence. Starts at the shared default
  // (or an injected deps.gpuUtilLaneCadenceMs) and follows the effective
  // overlayPollMs via setGpuUtilLaneCadenceMs below.
  let gpuUtilLaneCadenceMs = clampGpuUtilLaneCadenceMs(deps.gpuUtilLaneCadenceMs);
  const gpuLaneLeases = new Set();
  let telemetryGpuLease = null;
  let gpuInflight = false;
  let gpuGeneration = 0;
  // The native D3DKMT sampler must not share the slow fallback's guard. A
  // Get-Counter/PowerShell read can take several seconds on this machine;
  // holding this guard across that read starves the native 500 ms sampler
  // after its first baseline and leaves the UI at zero while Task Manager is
  // already showing activity.
  let nativeGpuInflight = false;
  let gpuProcess = null;
  let gpuReadline = null;
  let gpuWorkerActive = false;
  let gpuWorkerFailed = false;
  let gpuWorkerFirstSampleTimer = null;
  let latestGpuRows = null;
  let latestGpuRowsAt = null;
  // The broad CIM worker is request/response driven, so it never competes
  // with the independent continuous GPU Engine provider above.
  let sysStatsProcess = null;
  let sysStatsReadline = null;
  let sysStatsPending = null;
  let sysStatsRequestId = 0;
  let sysStatsGeneration = 0;
  let sysStatsWorkerFailed = false;
  let sysStatsWorkerFailures = 0;
  let sysStatsWorkerRetryAt = 0;
  let sysStatsFallbackAt = 0;
  let sysStatsLastSampleAt = null;
  let gpuWorkerFailures = 0;
  let gpuWorkerRetryAt = 0;
  let gpuFallbackAt = 0;
  let gpuWorkerSampleCount = 0;

  // M150: system counters are queried once, but the GPU fields are cached
  // per physical adapter.  The old adapter had one mutable target, so a
  // second overlay lane could only ever inherit the selected GPU's LUID,
  // memory and utilization.  Identity is deliberately based on the same
  // stable evidence as the inventory; numeric session ids are never used.
  const emptyLaneCache = () => ({
    cpuUtilPct: null,
    cpuTempC: null,
    cpuFreqMhz: null,
    gpuMemUsedBytes: null,
    gpuMemorySource: null,
    cpuPowerW: null,
    gpuUtilPct: null,
  });
  // IGCL can expose an all-zero BDF for built-in/mobile adapters. Treat that
  // sentinel as missing so luidOf() can use the unique PCI device id and let
  // the OS GPUAdapterMemory row provide shared-memory usage. A fake
  // 0000:00:00.0 constraint otherwise prevents the LUID match and leaves the
  // B390 shared-memory row blank.
  const isZeroBdf = (value) => {
    if (typeof value === 'string') return /^(?:0{1,4}:)?0{1,2}:0{1,2}\.0$/i.test(value.trim());
    if (!value || typeof value !== 'object') return false;
    const domain = Number(value.domain ?? value.segment ?? 0);
    const bus = Number(value.bus);
    const device = Number(value.device);
    const fn = Number(value.function ?? value.func ?? 0);
    return [domain, bus, device, fn].every((part) => Number.isInteger(part) && part === 0);
  };
  const targetSpecOf = (target = null) => {
    const controller = target?.osController ?? {};
    const targetName = String(target?.name ?? controller.name ?? '');
    const integratedByName = isIntegratedStyleDevice({ name: targetName });
    const mobileByName = /\b(?:A|B)\d{3,4}M\b|\bB(?:370|390)\b|\bMobile\b/i.test(targetName);
    const pciVendorId = target?.pciVendorId ?? controller.pciVendorId ?? null;
    const pciDeviceId = typeof (target?.pciDeviceId ?? target?.deviceIdHex ?? controller.pciDeviceId) === 'string'
      ? (target.pciDeviceId ?? target.deviceIdHex ?? controller.pciDeviceId)
      : null;
    const rawBdf = target?.bdf ?? controller.bdf ?? null;
    return {
      deviceKey: typeof target?.deviceKey === 'string' && target.deviceKey.trim() ? target.deviceKey.trim() : null,
      deviceKeys: Array.isArray(target?.deviceKeys)
        ? target.deviceKeys.filter((value) => typeof value === 'string' && value.trim()).map((value) => value.trim())
        : null,
      pnpDeviceId: target?.pnpDeviceId ?? controller.pnpDeviceId ?? null,
      pciVendorId,
      pciDeviceId,
      bdf: isZeroBdf(rawBdf) ? null : rawBdf,
      deviceIdHex: pciDeviceId,
      osLuid: normalizeLuid(target?.osLuid ?? controller.luid ?? null),
      integrated: target?.integrated === true || integratedByName,
      mobile: target?.mobile === true || mobileByName,
      dedicatedCapacityBytes: target?.vramBytes ?? controller.vramBytes ?? null,
    };
  };
  const identityText = (value) => typeof value === 'string' && value.trim()
    ? value.trim().replace(/[\u0000\s]+/g, '').toUpperCase()
    : null;
  const bdfText = (value) => {
    if (typeof value === 'string' && value.trim()) return value.trim().toLowerCase();
    if (!value || typeof value !== 'object') return null;
    const bus = Number(value.bus);
    const device = Number(value.device);
    const fn = Number(value.function ?? value.func ?? 0);
    if ([bus, device, fn].every(Number.isInteger)) return `${bus}:${device}.${fn}`;
    return null;
  };
  const luidText = (value) => {
    const luid = normalizeLuid(value);
    return luid ? `${luid.high}:${luid.low}` : null;
  };
  const targetKeyOf = (target) => {
    const spec = targetSpecOf(target);
    const pnp = identityText(spec.pnpDeviceId);
    const bdf = bdfText(spec.bdf);
    const vendor = identityText(spec.pciVendorId);
    const pci = identityText(spec.pciDeviceId ?? spec.deviceIdHex);
    const luid = luidText(spec.osLuid);
    // The inventory starts with an IGCL PCI/BDF row and later enriches it
    // with a PNP-backed deviceKey.  A cache keyed by deviceKey would create
    // a second record for the same physical adapter during that transition;
    // the next slow counter read would then be the only thing reconnecting
    // the value. Prefer the strongest physical proof that is stable across
    // both inventory shapes, and use deviceKey only as the final fallback.
    if (bdf) return `physical:bdf:${bdf}`;
    if (luid) return `physical:luid:${luid}`;
    if (pnp) return `physical:pnp:${pnp}`;
    if (spec.deviceKey) return `key:${identityText(spec.deviceKey)}`;
    if (pci || bdf) return `physical:${vendor ?? '-'}:${pci ?? '-'}|bdf:${bdf ?? '-'}`;
    return 'default';
  };
  const targetRecords = new Map();
  const recordMatchesTarget = (record, spec) => {
    const recordPnp = identityText(record.pnpDeviceId);
    const targetPnp = identityText(spec.pnpDeviceId);
    if (recordPnp && targetPnp && recordPnp === targetPnp) return true;
    const recordBdf = bdfText(record.bdf);
    const targetBdf = bdfText(spec.bdf);
    if (recordBdf && targetBdf && recordBdf === targetBdf) return true;
    const recordLuid = luidText(record.osLuid);
    const targetLuid = luidText(spec.osLuid);
    if (recordLuid && targetLuid && recordLuid === targetLuid) return true;
    const recordKey = identityText(record.deviceKey);
    const targetKey = identityText(spec.deviceKey);
    if (recordKey && targetKey && recordKey === targetKey) return true;
    const recordAliases = new Set([recordKey, ...(record.deviceKeys ?? []).map(identityText)].filter(Boolean));
    const targetAliases = new Set([targetKey, ...(spec.deviceKeys ?? []).map(identityText)].filter(Boolean));
    for (const alias of targetAliases) if (recordAliases.has(alias)) return true;
    return false;
  };
  const ensureTargetRecord = (target = null) => {
    const spec = targetSpecOf(target);
    const key = targetKeyOf(spec);
    let record = targetRecords.get(key);
    if (!record) {
      const strongMatches = [...targetRecords.values()].filter((candidate) => recordMatchesTarget(candidate, spec));
      if (strongMatches.length === 1) record = strongMatches[0];
    }
    if (!record) {
      record = {
        key,
        ...spec,
        cache: emptyLaneCache(),
        gpuUtilSampledAt: null,
        gpuUtilSource: null,
      };
      targetRecords.set(key, record);
    } else {
      // Inventory enrichment is partial: a later PNP row can omit a LUID,
      // BDF, or capacity that an earlier DXGI/IGCL row already proved. Do not
      // erase that stronger physical evidence with a null placeholder.
      for (const [field, value] of Object.entries(spec)) {
        if (value === null || value === undefined || value === '') continue;
        if (field === 'deviceKeys') {
          record.deviceKeys = [...new Set([...(record.deviceKeys ?? []), ...(value ?? [])])];
        } else {
          record[field] = value;
        }
      }
    }
    return record;
  };
  let activeRecord = ensureTargetRecord({
    deviceKey: deps.deviceKey ?? null,
    pnpDeviceId: deps.pnpDeviceId ?? null,
    pciVendorId: deps.pciVendorId ?? null,
    pciDeviceId: deviceIdHex,
    bdf: deviceBdf,
    osLuid: luidOverride,
    deviceKeys: deps.deviceKeys ?? null,
    integrated: targetIntegrated,
    mobile: targetMobile,
    vramBytes: dedicatedCapacityBytes,
  });
  laneCache = activeRecord.cache;

  // M4-I: resolve the stable adapter identity once per record/query. GPU
  // Engine rows carry the DXGI LUID, so utilization must never be selected
  // by adapter ordinal or by whichever GPU happens to be active in the UI.
  const luidForRecord = async (record) => {
    // Resolve from the current PCI/BDF proof first. A serialized OS LUID can
    // be stale after a display/driver topology change; trusting it before
    // the DXGI physical lookup silently selects the wrong GPU Engine rows.
    let resolved = null;
    if (record.deviceIdHex || record.bdf) {
      try {
        resolved = normalizeLuid(await luidOf(record.deviceIdHex, record.bdf));
      } catch {
        resolved = null;
      }
    }
    return resolved ?? normalizeLuid(record.osLuid);
  };
  const gpuUtilForRecord = async (record, rows) => {
    if (!(record.deviceIdHex || record.osLuid || record.bdf)) return null;
    try {
      return gpuUtilPctOf(rows, await luidForRecord(record));
    } catch {
      return null;
    }
  };

  // M4L (B4): the once-per-session MSR degrade note - fired when the MSR
  // provider reports an unavailable state (device absent, install failed,
  // AV quarantine) so the honest text (with the pawnio.eu link) reaches
  // the log exactly once, never per tick.
  const fireMsrDegrade = () => {
    if (msrDegradeFired || !msrReader || !onMsrDegrade) return;
    const st = msrReader.status();
    if (st === 'ready' || st === 'closed') return;
    msrDegradeFired = true;
    onMsrDegrade(msrReader.describe());
  };

  // M17b (N4): the once-per-session PER-FIELD power degrade - the named
  // AMD power status (energy-counter-frozen / amd-msr-unavailable)
  // reaches the log on the POWER path ALONE (temp may keep working). The
  // session-level fireMsrDegrade above is the both-fields-null surface;
  // this emit is gated on it NOT having fired (never double-logged).
  const fireMsrPowerDegrade = () => {
    if (msrPowerDegradeFired || msrDegradeFired || !msrReader || !onMsrDegrade) return;
    const detail = typeof msrReader.powerStatus === 'function' ? msrReader.powerStatus() : 'ready';
    if (detail === 'ready' || detail === 'closed') return;
    msrPowerDegradeFired = true;
    onMsrDegrade(`CPU wattage unavailable: ${detail} (the RAPL power path - temp may keep working)`);
  };

  async function sampleFastForRecord(record) {
    let util = null;
    try {
      util = await cpuUtilReader.read();
    } catch {
      util = null;
    }
    let msrTemp = null;
    let msrPower = null;
    try {
      msrTemp = msrReader ? await msrReader.packageTempC() : null;
    } catch {
      msrTemp = null;
    }
    try {
      msrPower = msrReader ? await msrReader.packagePowerW() : null;
    } catch {
      msrPower = null;
    }
    // M17g: the once-per-session MSR degrade notes move with the MSR reads.
    if (msrReader && msrTemp === null && msrPower === null) fireMsrDegrade();
    if (msrReader && msrPower === null) fireMsrPowerDegrade();
    let memBytes = null;
    try {
      memBytes = await memoryUtil.detect();
    } catch {
      memBytes = null;
    }
    return {
      ...record.cache,
      cpuUtilPct: util ?? record.cache.cpuUtilPct,
      cpuTempC: msrTemp ?? record.cache.cpuTempC,
      cpuPowerW: msrPower ?? record.cache.cpuPowerW,
      memoryUsedBytes: memBytes,
    };
  }

  let adapter = null; // M17g: the self-reference - slowTick drives the lane methods

  // The legacy sample() return: the merged sample in the PRE-M17g
  // six-field shape (the fast lane's memoryUsedBytes stays on sampleFast -
  // the legacy entry point keeps its old contract; the pre-M17g test pins
  // deepEqual this exact shape). The query-derived fields (util/freq/GPU)
  // ride from the seeded laneCache - the fast lane's GetSystemTimes never
  // existed in the legacy contract, so a legacy caller gets the OLD slow
  // single-query semantics; the MSR-first temp/power override matches the
  // old sample()'s inline MSR reads (sampleFast owns them + the degrade
  // notes - nothing duplicated here).
  const legacyMerged = async () => {
    const m = await adapter.sampleFast();
    return {
      cpuUtilPct: laneCache.cpuUtilPct,
      cpuTempC: m.cpuTempC,
      cpuFreqMhz: laneCache.cpuFreqMhz,
      gpuMemUsedBytes: laneCache.gpuMemUsedBytes,
      cpuPowerW: m.cpuPowerW,
      gpuUtilPct: laneCache.gpuUtilPct,
    };
  };

  const applyGpuEngineRows = async (rows, sampledAt, preserveRecords = new Set(), generation = gpuGeneration) => {
    for (const record of targetRecords.values()) {
      if (generation !== gpuGeneration) return;
      // A native sample may complete while the slower PDH query is in flight.
      // Re-check the source at commit time so that late fallback data cannot
      // overwrite the newer D3DKMT value.
      if (generation !== gpuGeneration
        || preserveRecords.has(record)
        || record.gpuUtilSource === 'windows-d3dkmt') continue;
      const gpuUtilPct = await gpuUtilForRecord(record, rows);
      // gpuUtilForRecord resolves the physical LUID asynchronously. The
      // native sampler can finish during that await, so the ownership check
      // must also happen immediately before the cache write.
      if (generation !== gpuGeneration
        || preserveRecords.has(record)
        || record.gpuUtilSource === 'windows-d3dkmt') continue;
      record.cache = {
        ...record.cache,
        gpuUtilPct,
      };
      record.gpuUtilSource = gpuUtilPct === null ? null : 'windows-gpu-engine';
      // A successful counter read with no matching physical rows is not a
      // fresh zero. Leave the freshness gate closed so composeHybridTelemetry
      // cannot present an unrelated stale value as the selected adapter.
      record.gpuUtilSampledAt = gpuUtilPct === null ? null : sampledAt;
    }
    laneCache = activeRecord.cache;
  };

  // Native adapter/node running-time reader. Task Manager presents the
  // busiest engine, not the sum of PDH rows. A successful native sample owns
  // that target for this tick; PDH fills only the targets that native could
  // not sample, which keeps a transient D3DKMT failure from blanking every
  // adapter at once.
  async function sampleD3dkmtGpuUtil(generation = gpuGeneration) {
    const nativeRecords = new Set();
    if (!d3dkmtGpuUtil || typeof d3dkmtGpuUtil.sample !== 'function') return nativeRecords;
    for (const record of targetRecords.values()) {
      if (generation !== gpuGeneration) return nativeRecords;
      let luid = null;
      try { luid = await luidForRecord(record); } catch { luid = null; }
      if (!luid) continue;
      let gpuUtilPct = null;
      try { gpuUtilPct = await d3dkmtGpuUtil.sample(luid); } catch { gpuUtilPct = null; }
      if (generation !== gpuGeneration) return nativeRecords;
      if (Number.isFinite(gpuUtilPct) && gpuUtilPct >= 0 && gpuUtilPct <= 100) {
        record.cache = { ...record.cache, gpuUtilPct };
        record.gpuUtilSampledAt = now();
        record.gpuUtilSource = 'windows-d3dkmt';
        nativeRecords.add(record);
      } else if (record.gpuUtilSource === 'windows-d3dkmt') {
        record.cache = { ...record.cache, gpuUtilPct: null };
        record.gpuUtilSampledAt = null;
        record.gpuUtilSource = null;
      }
    }
    laneCache = activeRecord.cache;
    return nativeRecords;
  }

  const stopGpuEngineWorker = () => {
    if (gpuWorkerFirstSampleTimer !== null) {
      clearTimeout(gpuWorkerFirstSampleTimer);
      gpuWorkerFirstSampleTimer = null;
    }
    const reader = gpuReadline;
    const child = gpuProcess;
    // Clear the references before kill(): the close event from an intentional
    // teardown must not mark the worker as failed and trigger a fallback read.
    gpuReadline = null;
    gpuProcess = null;
    gpuWorkerActive = false;
    try { reader?.close?.(); } catch { /* best effort */ }
    try { child?.kill?.(); } catch { /* best effort */ }
  };

  const stopSysStatsWorker = () => {
    const child = sysStatsProcess;
    const reader = sysStatsReadline;
    sysStatsProcess = null;
    sysStatsReadline = null;
    try { reader?.close?.(); } catch { /* best effort */ }
    try { child?.kill?.(); } catch { /* best effort */ }
    if (sysStatsPending) {
      clearTimeout(sysStatsPending.timer);
      const pending = sysStatsPending;
      sysStatsPending = null;
      pending.reject(new Error('system-stats worker stopped'));
    }
  };

  const failSysStatsWorker = () => {
    sysStatsWorkerFailed = true;
    sysStatsWorkerFailures += 1;
    sysStatsWorkerRetryAt = now() + retryDelay(sysStatsWorkerFailures);
  };

  const startSysStatsWorker = () => {
    if (!usePersistentSysStatsWorker || sysStatsProcess !== null) return;
    if (sysStatsWorkerFailures > 0 && now() < sysStatsWorkerRetryAt) return;
    sysStatsWorkerFailed = false;
    let child;
    try {
      child = spawn(
        deps.powershellExe ?? POWERSHELL_EXE,
        ['-NoProfile', '-NonInteractive', '-Command', buildSysStatsWorkerScript({
          includeGpuEngine: !enableDedicatedGpuSampler,
        })],
        { windowsHide: true, stdio: ['pipe', 'pipe', 'ignore'] },
      );
      if (!child?.stdin || !child?.stdout) throw new Error('system-stats worker has incomplete stdio');
      const worker = child;
      const reader = createInterface({ input: child.stdout });
      sysStatsProcess = child;
      sysStatsReadline = reader;
      reader.on('line', (line) => {
        if (sysStatsProcess !== worker || !sysStatsPending) return;
        const text = String(line ?? '');
        const separator = text.indexOf('\t');
        if (separator < 0 || text.slice(0, separator) !== sysStatsPending.id) return;
        const pending = sysStatsPending;
        sysStatsPending = null;
        clearTimeout(pending.timer);
        sysStatsWorkerFailures = 0;
        sysStatsWorkerRetryAt = 0;
        sysStatsWorkerFailed = false;
        pending.resolve(text.slice(separator + 1));
      });
      const failed = () => {
        if (sysStatsProcess !== worker) return;
        failSysStatsWorker();
        stopSysStatsWorker();
      };
      child.once?.('error', failed);
      child.once?.('close', failed);
    } catch {
      failSysStatsWorker();
      stopSysStatsWorker();
    }
  };

  const requestSysStatsWorker = (generation) => new Promise((resolve, reject) => {
    const child = sysStatsProcess;
    if (!child || sysStatsPending || generation !== sysStatsGeneration) {
      reject(new Error('system-stats worker unavailable'));
      return;
    }
    const id = String(++sysStatsRequestId);
    const timer = setTimeout(() => {
      if (sysStatsPending?.id !== id) return;
      failSysStatsWorker();
      stopSysStatsWorker();
    }, 10000);
    sysStatsPending = { id, timer, resolve, reject };
    try {
      child.stdin.write(`${id}\n`, (error) => {
        if (!error || sysStatsPending?.id !== id) return;
        failSysStatsWorker();
        stopSysStatsWorker();
      });
    } catch {
      failSysStatsWorker();
      stopSysStatsWorker();
    }
  });

  const restartGpuEngineWorker = () => {
    failGpuEngineWorker();
    stopGpuEngineWorker();
    startGpuEngineWorker();
  };

  const failGpuEngineWorker = () => {
    gpuWorkerFailed = true;
    gpuWorkerFailures += 1;
    gpuWorkerRetryAt = now() + retryDelay(gpuWorkerFailures);
  };

  const startGpuEngineWorker = () => {
    if (!usePersistentGpuSampler || gpuProcess !== null) return;
    if (gpuWorkerFailures > 0 && now() < gpuWorkerRetryAt) return;
    gpuWorkerFailed = false;
    let child;
    try {
      child = spawn(
        deps.powershellExe ?? POWERSHELL_EXE,
        ['-NoProfile', '-NonInteractive', '-Command', buildGpuEngineWorkerScript()],
        { windowsHide: true, stdio: ['ignore', 'pipe', 'ignore'] },
      );
      if (!child?.stdout) throw new Error('GPU Engine worker has no stdout');
    } catch {
      failGpuEngineWorker();
      return;
    }
    latestGpuRows = null;
    latestGpuRowsAt = null;
    gpuWorkerSampleCount = 0;
    gpuProcess = child;
    gpuWorkerActive = true;
    try {
      gpuReadline = createInterface({ input: child.stdout });
      gpuReadline.on('line', (line) => {
        const text = String(line ?? '').trim();
        if (!text.startsWith('{')) return;
        // Empty gpuEng arrays are valid samples and deliberately clear a
        // previous value; malformed/non-JSON PowerShell chatter is ignored.
        let parsed;
        try { parsed = JSON.parse(text); } catch { return; }
        if (!Object.prototype.hasOwnProperty.call(parsed ?? {}, 'gpuEng')) return;
        latestGpuRows = parseGpuEngineOutput(text);
        latestGpuRowsAt = now();
        gpuWorkerSampleCount += 1;
        if (gpuWorkerSampleCount >= 2) {
          gpuWorkerFailures = 0;
          gpuWorkerRetryAt = 0;
          gpuWorkerFailed = false;
        }
        if (gpuWorkerFirstSampleTimer !== null) {
          clearTimeout(gpuWorkerFirstSampleTimer);
          gpuWorkerFirstSampleTimer = null;
        }
      });
    } catch {
      failGpuEngineWorker();
      stopGpuEngineWorker();
      return;
    }
    const worker = child;
    const failed = () => {
      if (gpuProcess !== worker) return;
      failGpuEngineWorker();
      stopGpuEngineWorker();
    };
    try {
      child.once?.('error', failed);
      child.once?.('close', failed);
    } catch {
      failed();
      return;
    }
    // If a provider/driver refuses the persistent stream before its first
    // line, fall back to the one-shot reader instead of leaving utilization
    // permanently unavailable.
    gpuWorkerFirstSampleTimer = setTimeout(() => {
      if (gpuWorkerActive && latestGpuRowsAt === null) {
        failGpuEngineWorker();
        stopGpuEngineWorker();
      }
    }, 15000);
  };

  // M4-I: the production-only GPU Engine lane. It uses the same PDH/Get-
  // Counter source as Task Manager, but does not wait behind the broad CIM
  // query. The native D3DKMT and PDH fallback guards are independent: the
  // fallback may be slow, but it must never pause the native 500 ms cadence.
  async function sampleDedicatedGpuUtil() {
    if (!enableDedicatedGpuSampler) return;
    const generation = gpuGeneration;
    let nativeRecords = new Set();
    if (d3dkmtGpuUtil && typeof d3dkmtGpuUtil.sample === 'function' && !nativeGpuInflight) {
      nativeGpuInflight = true;
      try {
        nativeRecords = await sampleD3dkmtGpuUtil(generation);
      } catch {
        nativeRecords = new Set();
      } finally {
        nativeGpuInflight = false;
      }
    }
    if (generation !== gpuGeneration) return;
    if (gpuInflight) return;
    gpuInflight = true;
    try {
      if (!gpuWorkerActive && gpuWorkerFailed && now() >= gpuWorkerRetryAt) startGpuEngineWorker();
      if (gpuWorkerActive) {
        const sampledAt = latestGpuRowsAt;
        const fresh = Array.isArray(latestGpuRows)
          && Number.isFinite(sampledAt)
          && now() - sampledAt <= GPU_UTIL_STALE_MS;
        if (fresh) {
          await applyGpuEngineRows(latestGpuRows, sampledAt, nativeRecords, generation);
          return;
        }
        if (Number.isFinite(sampledAt) && now() - sampledAt > GPU_UTIL_STALE_MS) {
          // A worker can remain alive after its provider has stopped emitting.
          // Restart it once the last known rate sample is stale; if spawning
          // fails, fall through to the one-shot reader below.
          restartGpuEngineWorker();
          if (gpuWorkerActive) return;
        } else return;
      }
      if (!gpuWorkerActive && gpuWorkerFailures >= FALLBACK_RETRY_THRESHOLD && now() < gpuFallbackAt) {
        await applyGpuEngineRows([], now(), nativeRecords, generation);
        return;
      }
      gpuFallbackAt = now() + fallbackDelay(gpuWorkerFailures);
      const { stdout } = await exec(
        deps.powershellExe ?? POWERSHELL_EXE,
        ['-NoProfile', '-NonInteractive', '-Command', buildGpuEngineScript()],
        { windowsHide: true, timeout: 10000 },
      );
      const rows = parseGpuEngineOutput(stdout);
      const sampledAt = now();
      // The one-shot reader also supplies Arc Sleep's per-process proof when
      // the persistent worker is unavailable. Only a valid counter envelope
      // can replace that snapshot; a failed or malformed query cannot renew it.
      let envelope;
      try { envelope = JSON.parse(String(stdout ?? '')); } catch { envelope = null; }
      const validRows = rows.filter((row) => typeof row.name === 'string'
        && Number.isFinite(row.utilPct) && row.utilPct >= 0);
      const validEnvelope = (Array.isArray(envelope?.gpuEng) && envelope.gpuEng.length === 0)
        || validRows.length > 0;
      if (generation !== gpuGeneration) return;
      if (validEnvelope) {
        latestGpuRows = validRows;
        latestGpuRowsAt = sampledAt;
        gpuFallbackAt = sampledAt + fallbackDelay(gpuWorkerFailures);
      }
      await applyGpuEngineRows(rows, sampledAt, nativeRecords, generation);
    } catch {
      // The existing freshness gate turns a failed query into null once the
      // last known value ages out; never publish an invented zero here.
    } finally {
      gpuInflight = false;
    }
  }

  return (adapter = {
    /**
     * LEGACY - the pre-M17g single-query entry point, retained as a
     * DELEGATE over the lanes (the drift hazard is gone: the MSR reads +
     * the once-per-session degrade notes live in sampleFast ALONE - the
     * fast lane owns them, nothing is duplicated here). The semantics
     * keep the pre-M17g contract: ONE PowerShell query per call - the
     * delegate seeds the slow lane inline (the SHARED inflight guard
     * serves the merged cache while any query is in flight) - and the OLD
     * slow single-query fields: the query-derived util/freq/GPU fields
     * with the MSR-first temp/power override, and NO memoryUsedBytes (the
     * fast lane's RAM field stays on sampleFast). The M17g telemetry push
     * NEVER calls this - it samples sampleFast per tick; the slow-lane
     * seeding in the product path stays on the background timer + the
     * immediate seed tick. A caller here gets the OLD slow single-query
     * cost (the honest legacy contract).
     * @returns {Promise<{ cpuUtilPct: number | null, cpuTempC: number | null, cpuFreqMhz: number | null, gpuMemUsedBytes: number | null, cpuPowerW: number | null, gpuUtilPct: number | null }>}
     */
    async sample() {
      // The SHARED inflight guard (see the declaration): a query in
      // flight - the delegate's own seed OR a slow-lane tick - serves the
      // merged cache, never a second PowerShell.
      if (inflight) return legacyMerged();
      await adapter.sampleSlow();
      return legacyMerged();
    },

    /**
     * M17g: the SLOW lane - the existing PowerShell CIM query (unchanged
     * semantics from the pre-M17g sample(): one query per call; the
     * inflight guard serves the cached result while a query is in flight
     * - the guard is SHARED with the legacy sample() delegate, so at
     * most ONE PowerShell runs at a time across both entry points). The
     * MSR reads are NOT here anymore - they moved to the fast lane; the
     * WMI temp fallbacks (with
     * the shared frozenDrop window) + the PowerMeter power stay here,
     * seeding the shared cache (the FAST??SLOW merge source).
     * @returns {Promise<{ cpuUtilPct: number | null, cpuTempC: number | null, cpuFreqMhz: number | null, gpuMemUsedBytes: number | null, cpuPowerW: number | null, gpuUtilPct: number | null }>}
     */
    async sampleSlow() {
      if (inflight) return laneCache;
      inflight = true;
      // Recover a failed worker on a later lane tick; the request that
      // observed the failure already falls back through the one-shot path.
      if (slowHandle !== null && sysStatsProcess === null && sysStatsWorkerFailed) startSysStatsWorker();
      const workerGeneration = sysStatsGeneration;
      const laneWasActive = slowHandle !== null;
      const workerWasActive = slowHandle !== null && sysStatsProcess !== null;
      try {
        if (!workerWasActive && sysStatsWorkerFailures >= FALLBACK_RETRY_THRESHOLD
          && now() < sysStatsFallbackAt) {
          if (Number.isFinite(sysStatsLastSampleAt) && now() - sysStatsLastSampleAt > SLOW_FALLBACK_STALE_MS) {
            const stale = { cpuUtilPct: null, cpuFreqMhz: null, cpuTempC: null, cpuPowerW: null,
              gpuMemUsedBytes: null, gpuMemorySource: null };
            for (const record of targetRecords.values()) {
              record.cache = { ...record.cache, ...stale,
                gpuUtilPct: enableDedicatedGpuSampler ? record.cache.gpuUtilPct : null };
              if (!enableDedicatedGpuSampler) record.gpuUtilSampledAt = null;
            }
            laneCache = activeRecord.cache;
          }
          return laneCache;
        }
        let stdout;
        if (workerWasActive) {
          try {
            stdout = await requestSysStatsWorker(workerGeneration);
          } catch {
            // Teardown/restart owns this response; do not launch an orphaned
            // one-shot query or allow it to commit into a later generation.
            if (workerGeneration !== sysStatsGeneration || slowHandle === null) return laneCache;
            sysStatsFallbackAt = now() + fallbackDelay(sysStatsWorkerFailures);
            ({ stdout } = await exec(
              deps.powershellExe ?? POWERSHELL_EXE,
              ['-NoProfile', '-NonInteractive', '-Command', buildSysStatsScript({
                includeGpuEngine: !enableDedicatedGpuSampler,
              })],
              { windowsHide: true, timeout: 10000 },
            ));
          }
        } else {
          sysStatsFallbackAt = now() + fallbackDelay(sysStatsWorkerFailures);
          ({ stdout } = await exec(
            deps.powershellExe ?? POWERSHELL_EXE,
            ['-NoProfile', '-NonInteractive', '-Command', buildSysStatsScript({
              includeGpuEngine: !enableDedicatedGpuSampler,
            })],
            { windowsHide: true, timeout: 10000 },
          ));
        }
        if (laneWasActive && (workerGeneration !== sysStatsGeneration || slowHandle === null)) return laneCache;
        sysStatsLastSampleAt = now();
        const raw = parseSysStatsOutput(stdout);
        if (raw.maxClockMhz !== null) maxClockMhz = raw.maxClockMhz;
        // Fix round 2: single samples of the OS-formatted counters.
        const utilPct = raw.fmtUtil;
        const freqMhz = freqFromPerfPct(raw.fmtPerf, maxClockMhz);
        // M4-I (C1)/M4J (C): the WMI CPU temperature (the MSAcpi zones
        // first, then the perf counter) - the shared frozenDrop window
        // STAYS with the slow-lane WMI fallbacks (the MSR reading in the
        // fast lane is live - the drop never applies to it).
        const tempK10 = raw.msaTempK10Max !== null ? raw.msaTempK10Max : raw.tempK10Max;
        const wmiTempC = tempK10 !== null ? tempK10 / 10 : null;
        tempWindow = [...tempWindow, wmiTempC].slice(-5);
        const common = {
          cpuUtilPct: utilPct,
          cpuFreqMhz: freqMhz,
          cpuTempC: frozenDrop(tempWindow),
          // M4-H: the PowerMeter's formatted 'Power' (watts, single
          // sample); null when the class is absent (honest '-').
          cpuPowerW: raw.powerW,
        };
        const gpuUtilSampledAt = now();
        // M150: resolve every registered physical target against the SAME
        // query.  Each adapter keeps its own LUID/memory/utilization cache;
        // a selected-device switch cannot overwrite another overlay lane.
        for (const record of targetRecords.values()) {
          if (laneWasActive && (workerGeneration !== sysStatsGeneration || slowHandle === null)) return laneCache;
          let gpuBytes = null;
          let gpuMemorySource = null;
          // When the dedicated lane is active, its cache owns utilization.
          // The broad query intentionally omits GPU Engine rows and must not
          // replace a fresh value with null on every CIM refresh.
          let gpuUtil = enableDedicatedGpuSampler ? record.cache.gpuUtilPct : null;
          const canUseUniqueBuiltInMemoryRow = (record.integrated || record.mobile) && raw.gpuMemRows.length === 1;
          if (record.deviceIdHex || record.osLuid || canUseUniqueBuiltInMemoryRow) {
            try {
              const luid = await luidForRecord(record);
              const memory = gpuMemoryUsageOf(raw.gpuMemRows, luid, {
                integrated: record.integrated,
                mobile: record.mobile,
                dedicatedCapacityBytes: record.dedicatedCapacityBytes,
              });
              if (memory) {
                gpuBytes = memory.bytes;
                gpuMemorySource = memory.source;
              }
              if (!enableDedicatedGpuSampler) gpuUtil = gpuUtilPctOf(raw.gpuEngRows, luid);
            } catch {
              gpuBytes = null;
              gpuMemorySource = null;
              if (!enableDedicatedGpuSampler) gpuUtil = null;
            }
          }
          if (laneWasActive && (workerGeneration !== sysStatsGeneration || slowHandle === null)) return laneCache;
          record.cache = {
            ...common,
            gpuMemUsedBytes: gpuBytes,
            gpuMemorySource,
            // The slow CIM query can finish after the independent native GPU
            // tick started. Re-read the dedicated cache at the commit point
            // so a late slow-lane result cannot erase a newer D3DKMT/PDH
            // utilization sample with the value captured before its await.
            gpuUtilPct: enableDedicatedGpuSampler
              ? record.cache.gpuUtilPct
              : gpuUtil,
          };
          // Keep freshness metadata private to the internal target record so
          // the public sample shapes remain backward compatible.
          if (!enableDedicatedGpuSampler) record.gpuUtilSampledAt = gpuUtilSampledAt;
        }
        laneCache = activeRecord.cache;
        return laneCache;
      } catch {
        // a stats failure degrades honestly - never breaks the tick
        return laneCache;
      } finally {
        inflight = null;
      }
    },

    /**
     * M17g: the FAST native lane - the per-tick native fields:
     * cpuUtilPct (kernel32 GetSystemTimes deltas - the FIRST sample is
     * null, a delta needs two reads), cpuTempC + cpuPowerW (the EXISTING
     * MSR/PawnIO reads - moved out of the slow query flow; they are
     * native and must not wait behind it) and memoryUsedBytes (the
     * EXISTING GlobalMemoryStatusEx detector). NEVER blocks, NEVER
     * spawns PowerShell. The returned sample is the MERGED cache:
     * FAST ?? SLOW - the fast native value wins per field over the cached
     * slow value (the cache seeded by sampleSlow); a null fast field (the
     * first GetSystemTimes sample / an MSR-less machine) honestly shows
     * the slow value.
     * @returns {Promise<{ cpuUtilPct: number | null, cpuTempC: number | null, cpuFreqMhz: number | null, gpuMemUsedBytes: number | null, cpuPowerW: number | null, gpuUtilPct: number | null, memoryUsedBytes: number | null }>}
     */
    async sampleFast() {
      return sampleFastForRecord(activeRecord);
    },

    /**
     * Arc Sleep must never steer its adaptive cap from stale cached values.
     * GPU utilization is accepted only while the active adapter's dedicated
     * sample is recent. CPU utilization is not an Arc Sleep input.
     */
    async sampleArcSleepSignals() {
      const sampledAt = activeRecord.gpuUtilSampledAt;
      const gpuFresh = Number.isFinite(sampledAt) && now() - sampledAt <= ARC_SLEEP_GPU_UTIL_STALE_MS;
      const cachedGpu = activeRecord.cache?.gpuUtilPct;
      return {
        gpuUtilPct: gpuFresh && Number.isFinite(cachedGpu) && cachedGpu >= 0 && cachedGpu <= 100
          ? cachedGpu
          : null,
      };
    },

    /** Only a recent per-process 3D counter on the selected adapter may seed
     * Arc Sleep from measured foreground FPS. Native aggregate utilization
     * has no process identity, so it cannot satisfy this check. */
    async isArcSleepProcessOnActiveGpu(pid) {
      const sampledAt = latestGpuRowsAt;
      if (!Number.isFinite(sampledAt) || now() - sampledAt < 0 || now() - sampledAt > 3000) return false;
      try {
        return processUsesGpuFor3d(latestGpuRows, pid, await luidForRecord(activeRecord));
      } catch {
        return false;
      }
    },

    // M150: fast native fields are shared in meaning but merged with the
    // selected physical adapter's slow cache.  This is the per-lane entry
    // point used by overlay and multi-device consumers.
    async sampleForTarget(target = null) {
      // A target without stable physical identity cannot be joined to a
      // per-adapter cache. Never let it observe the focused/default record;
      // secondary overlay callers must receive an honest empty lane.
      if (targetKeyOf(target) === 'default') return emptyLaneCache();
      const record = ensureTargetRecord(target);
      return sampleFastForRecord(record);
    },

    /**
     * Hybrid telemetry seam: the Windows GPU Engine counter is the only
     * legacy system-stat field that remains authoritative after the
     * LibreHardwareMonitor migration. Keep the rest of the old sys-stats
     * sample private so it cannot silently become a hardware-readout
     * fallback when LHM is active.
     */
    async sampleGpuUtilForTarget(target = null) {
      if (targetKeyOf(target) === 'default') {
        return {
          gpuUtilPct: null,
          gpuUtilSource: null,
          gpuUtilAuthoritative: false,
        };
      }
      const record = ensureTargetRecord(target);
      const routedLuid = enableDedicatedGpuSampler ? await luidForRecord(record) : null;
      const gpuUtilAuthoritative = enableDedicatedGpuSampler && routedLuid !== null;
      const sampledAt = record.gpuUtilSampledAt;
      const fresh = Number.isFinite(sampledAt) && now() - sampledAt <= GPU_UTIL_STALE_MS;
      return {
        gpuUtilPct: fresh ? record.cache?.gpuUtilPct ?? null : null,
        gpuUtilSource: fresh ? record.gpuUtilSource : null,
        // The dedicated lane is the authoritative Task Manager-aligned
        // source. Callers should not silently substitute a low LHM value
        // while this source is warming or has gone stale.
        gpuUtilAuthoritative,
      };
    },

    registerTarget(target = null) {
      return ensureTargetRecord(target).key;
    },

    setTarget(target = null) {
      const next = target === null
        ? ensureTargetRecord(null)
        : ensureTargetRecord(target);
      const same = next === activeRecord;
      activeRecord = next;
      laneCache = activeRecord.cache;
      if (same) return;
    },

    /**
     * M17g: start the SLOW-lane background timer (the existing PowerShell
     * query on its own cadence - the telemetry push NEVER awaits it
     * inline). The honest wording: a 2.5 s timer whose EFFECTIVE refresh
     * is the query duration (~3.7 s on this box - PowerShell startup +
     * the CIM classes); the inflight guard prevents overlap, so a query
     * longer than the cadence skips the intermediate ticks. Idempotent -
     * one timer per adapter (multiple telemetry sessions share it). An
     * immediate first tick seeds the shared cache (never blocks the
     * caller - the tick runs async).
     * @param {number} [cadenceMs] the injectable cadence (tests; the
     *   default is SLOW_LANE_CADENCE_MS)
     * @param {number} [owner] optional telemetry startup generation
     */
    startSlowLane(cadenceMs = SLOW_LANE_CADENCE_MS, owner = undefined) {
      if (slowHandle !== null) return; // idempotent - one timer per adapter
      slowOwner = owner;
      sysStatsGeneration += 1;
      sysStatsWorkerFailed = false;
      sysStatsWorkerFailures = 0;
      sysStatsWorkerRetryAt = 0;
      sysStatsFallbackAt = 0;
      sysStatsLastSampleAt = null;
      startSysStatsWorker();
      slowHandle = setIntervalFn(() => {
        void slowTick();
      }, cadenceMs);
      if (enableDedicatedGpuSampler) {
        telemetryGpuLease = { owner };
        acquireGpuLane(telemetryGpuLease);
      }
      // An immediate first tick seeds the shared cache (never blocks the
      // caller - the tick runs async; the handle is assigned FIRST so the
      // seed tick passes the stop-guard in slowTick).
      void slowTick();
    },

    /**
     * M17g: stop the slow lane (the telemetry teardown). The in-flight
     * query (if any) finishes on its own; no new tick starts. Idempotent.
     * @param {number} [owner] optional telemetry startup generation
     */
    stopSlowLane(owner = undefined) {
      if (owner !== undefined && (slowOwner !== owner || (telemetryGpuLease && telemetryGpuLease.owner !== owner))) return;
      if (slowHandle !== null) {
        clearIntervalFn(slowHandle);
        slowHandle = null;
      }
      if (telemetryGpuLease && (owner === undefined || telemetryGpuLease.owner === owner)) {
        releaseGpuLane(telemetryGpuLease);
        telemetryGpuLease = null;
      }
      // Stop invalidates any in-flight broad query and the request-driven
      // worker. GPU lane lifetime is managed separately by its leases.
      sysStatsGeneration += 1;
      stopSysStatsWorker();
      slowOwner = undefined;
    },

    /**
     * Slice B (F2): follow the effective overlayPollMs on the dedicated
     * GPU-util lane. ipc-core passes its already-clamped pollMs (lane
     * start + the overlayPollMs settings-save restart). When the lane is
     * running the single timer is re-created cleanly (old handle cleared
     * first, then exactly one new timer); an identical cadence is a no-op
     * so repeated lane starts never churn timers. When the lane is stopped
     * only the stored cadence changes and the next acquireGpuLane uses it.
     * The in-flight guards (nativeGpuInflight / gpuInflight in
     * sampleDedicatedGpuUtil) are untouched: a tick already running when
     * the timer is recreated finishes under its own guard, and the new
     * timer's first tick cannot overlap it.
     * @returns {number} the effective (clamped) cadence now stored
     */
    setGpuUtilLaneCadenceMs(cadenceMs) {
      const next = clampGpuUtilLaneCadenceMs(cadenceMs);
      if (next === gpuUtilLaneCadenceMs) return gpuUtilLaneCadenceMs;
      gpuUtilLaneCadenceMs = next;
      if (gpuHandle === null) return gpuUtilLaneCadenceMs;
      clearIntervalFn(gpuHandle);
      gpuHandle = setIntervalFn(() => { void gpuTick(); }, gpuUtilLaneCadenceMs);
      return gpuUtilLaneCadenceMs;
    },

    /** Slice B (F2): the effective GPU-util lane cadence now stored. */
    getGpuUtilLaneCadenceMs() {
      return gpuUtilLaneCadenceMs;
    },

    /** Arc Sleep owns an independent lease on the shared selected-GPU lane. */
    acquireArcSleepGpuSampler() {
      const lease = {};
      acquireGpuLane(lease);
      let released = false;
      return () => {
        if (released) return;
        released = true;
        releaseGpuLane(lease);
      };
    },
  });

  // M17g: one slow-lane tick - the inflight-guard non-overlap: a tick
  // fired while a query is in flight is SKIPPED (a query longer than the
  // cadence skips the intermediate ticks - the effective refresh is the
  // query duration, documented). A tick after stopSlowLane is a no-op
  // too (the belt-and-braces re-arm guard - the interval itself is
  // cleared, but a queued tick must never start a query after the stop).
  async function slowTick() {
    if (slowHandle === null) return;
    if (slowInflight) return;
    slowInflight = true;
    try {
      await adapter.sampleSlow();
    } catch {
      // sampleSlow never throws - the guard stays for belt-and-braces
    } finally {
      slowInflight = false;
    }
  }

  function acquireGpuLane(lease) {
    if (!enableDedicatedGpuSampler || gpuLaneLeases.has(lease)) return;
    gpuLaneLeases.add(lease);
    if (gpuHandle !== null) return;
    gpuHandle = setIntervalFn(() => { void gpuTick(); }, gpuUtilLaneCadenceMs);
    startGpuEngineWorker();
    void gpuTick();
  }

  function releaseGpuLane(lease) {
    gpuLaneLeases.delete(lease);
    if (gpuLaneLeases.size > 0 || gpuHandle === null) return;
    clearIntervalFn(gpuHandle);
    gpuHandle = null;
    gpuGeneration += 1;
    latestGpuRows = null;
    latestGpuRowsAt = null;
    for (const record of targetRecords.values()) {
      record.cache = { ...record.cache, gpuUtilPct: null };
      record.gpuUtilSampledAt = null;
      record.gpuUtilSource = null;
    }
    laneCache = activeRecord.cache;
    stopGpuEngineWorker();
    try { d3dkmtGpuUtil?.reset?.(); } catch { /* best effort */ }
  }

  // Dedicated GPU Engine timer counterpart to slowTick. It has an independent
  // handle/guard because the WMI lane is allowed to remain busy while this
  // lane refreshes the value shown in Monitoring, Dashboard, and Overlay.
  async function gpuTick() {
    if (gpuHandle === null) return;
    await sampleDedicatedGpuUtil();
  }
}

/**
 * The in-memory fixture - the default sysStats adapter for tests and
 * --ui-verify (fixed deterministic values, never spawns PowerShell).
 * M4-H: the fixture carries a fixed cpuPowerW (the PowerMeter pin - the
 * real adapter's sample shape includes it; the absent class degrades).
 * M4-I (C1): the mock temperature VARIES (61/62 alternating) so the pins
 * stay live - the shared frozenDrop NEVER trips on a varying window.
 * Knobs: RID_MOCK_FROZEN_TEMP=1 makes the temperature CONSTANT (after 5
 * identical samples frozenDrop reports null - the verifiable '-' pin);
 * RID_MOCK_NO_POWER_METER=1 makes cpuPowerW null (the honest no-metering
 * shape). The mock also emits a deterministic gpuUtilPct (D1 - the
 * no-Intel util tile reads it; the value matches utilPct 42).
 * M14: the fixture carries a fixed memoryUsedBytes 12400000000 (12.4 GB -
 * DECIMAL - the 'RAM 12.4 GB' ui-verify pin; the FAST lane carries the
 * field - the M17g move: the emit-site composition is replaced by the
 * fast-lane field, and the mock's sampleFast answers the fixture value
 * directly while the null-returning mock detector stays unrun).
 * M17g: the mock mirrors the fast + slow lanes - both return the SAME
 * fixed deterministic values (instant, never a background query), and the
 * mock NEVER returns a null first sample (unlike the real GetSystemTimes
 * lane, the fixture needs no baseline tick - the determinism pins stay).
 * @param {{ cpuUtilPct?: number, cpuTempC?: number, cpuFreqMhz?: number, gpuMemUsedBytes?: number, cpuPowerW?: number, gpuUtilPct?: number, memoryUsedBytes?: number }} [overrides]
 */
export function createMockSysStats(overrides = {}) {
  const frozen = process.env.RID_MOCK_FROZEN_TEMP === '1';
  const noPowerMeter = process.env.RID_MOCK_NO_POWER_METER === '1';
  let tick = 0;
  let tempWindow = [];
  const base = {
    cpuUtilPct: 42,
    cpuFreqMhz: 4300,
    gpuMemUsedBytes: 2971324416, // ~2.77 GiB (the A770's live-ish dedicated usage)
    cpuPowerW: 125.5, // M4-H: the fixed PowerMeter fixture (watts)
    gpuUtilPct: 42, // M4-I (D1): the fixed OS GPU-utilization fixture
    memoryUsedBytes: 12400000000, // M14: the fixed used-RAM fixture (12.4 GB - decimal)
    ...overrides,
  };
  const sampleOf = () => {
    // M4-I (C1): 61 on even ticks, 62 on odd - the pins stay LIVE (the
    // exact-value pins move to 61|62); RID_MOCK_FROZEN_TEMP=1 (or a
    // numeric cpuTempC override) returns a constant so the shared
    // frozenDrop trips to null ('-').
    const rawTemp = typeof overrides.cpuTempC === 'number'
      ? overrides.cpuTempC
      : frozen ? 61 : (tick % 2 === 0 ? 61 : 62);
    tick += 1;
    tempWindow = [...tempWindow, rawTemp].slice(-5);
    return {
      cpuUtilPct: base.cpuUtilPct,
      cpuTempC: frozenDrop(tempWindow),
      cpuFreqMhz: base.cpuFreqMhz,
      gpuMemUsedBytes: base.gpuMemUsedBytes,
      gpuMemorySource: base.gpuMemorySource ?? 'dedicated',
      cpuPowerW: noPowerMeter ? null : base.cpuPowerW,
      gpuUtilPct: base.gpuUtilPct,
      memoryUsedBytes: base.memoryUsedBytes,
    };
  };
  return {
    // M17g: the fast + slow lanes return the SAME fixed deterministic
    // values (both instant - the fixture never needs a background
    // query). The mock NEVER returns a null first sample (the
    // determinism pins stay - no GetSystemTimes baseline tick here).
    async sampleFast() { return sampleOf(); },
    async sampleArcSleepSignals() {
      return { gpuUtilPct: base.gpuUtilPct };
    },
    async isArcSleepProcessOnActiveGpu() { return false; },
    async sampleForTarget() { return sampleOf(); },
    async sampleGpuUtilForTarget() { return { gpuUtilPct: base.gpuUtilPct }; },
    registerTarget() {},
    async sampleSlow() { return sampleOf(); },
    async sample() { return sampleOf(); },
    // M17g: the mock needs no background slow lane (every call returns
    // the fixed values instantly) - the lifecycle seam exists for the
    // telemetry-session parity (the push starts/stops it like the real
    // adapter; the pins never depend on a timer).
    startSlowLane() {},
    stopSlowLane() {},
    // Slice B (F2): the mock lane has no timer to recreate - the cadence
    // seam only needs to exist (and clamp) for caller parity.
    setGpuUtilLaneCadenceMs(ms) { return clampGpuUtilLaneCadenceMs(ms); },
    getGpuUtilLaneCadenceMs() { return GPU_UTIL_LANE_CADENCE_MS; },
  };
}
