// Arc Power - M17c the ADL vendor-telemetry adapter (non-Intel GPU
// readouts - the AMD lane; user scope: ONLY non-Intel GPUs).
//
// ADL (the AMD Display Library) ships with the AMD driver as
// System32\atiadlxx.dll. The adapter loads it at runtime via koffi (the
// igcl-bindings pattern) and samples clock/util/temp/fan for the ACTIVE
// adapter. EVERYTHING null-safe: an absent DLL, an unbound symbol, a
// failed ADL call or a garbage value degrades that FIELD (honest '-' in
// the UI), never a crash.
//
// The sample shape is the existing TelemetrySample contract
// (backend.interface.js:138-150): gpuClockMhz, memClockMhz, tempC,
// utilPct (+ fanRpm where exposed). UNIT MAPPING PINNED against the OD5
// ABI (adl_structures.h):
//   - ADLPMActivity is 10 x int32 = 40 bytes with iSize FIRST. Engine and
//     memory clocks are 10 kHz units -> MHz = raw / 100.
//   - iActivityPercent is the GPU utilization % (passthrough, gated).
//   - ADLTemperature is { int iSize; int iTemperature; } = 8 bytes;
//     iTemperature is MILLIDEGREES C -> C = raw / 1000.
//   - ADLFanSpeedValue is 4 x int32 = 16 bytes; FanSpeed_Get is
//     (int adapterIndex, int thermalControllerIndex, ADLFanSpeedValue*).
//     A returned iSpeedType other than RPM means the value is a percent,
//     so it is omitted rather than reported as RPM.
//   - OD5 exposes NO power field; AMD power stays LHM-sourced.
//
// Every iSize is written before its call (40 / 8 / 16). A result that is
// not ADL_OK is never read.
//
// Native memory is explicitly owned: one activity / temperature / fan
// buffer per adapter instance, reused across samples and freed on
// close/destroy; one-shot count/active/id buffers are freed in finally
// on every path. The documented ADL_Main_Control_Create allocation
// callback is registered (never null) and its blocks are retained for
// the control block lifetime, then freed on close.
//
// Symbols bound (adl_sdk.h):
//   ADL_Main_Control_Create(void* mallocCallback, int enumAdapters) -> ADL_OK 0
//   ADL_Main_Control_Destroy()                                      -> ADL_OK 0
//   ADL_Adapter_NumberOfAdapters_Get(int* count)
//   ADL_Adapter_Active_Get(int adapterIndex, int* active)
//   ADL_Adapter_AdapterInfo_Get(ADLAdapterInfo* info, int size)
//   ADL_Adapter_ID_Get(int adapterIndex, int* adapterId)
//   ADL_Overdrive5_CurrentActivity_Get(int adapterIndex, ADLPMActivity*)
//   ADL_Overdrive5_Temperature_Get(int adapterIndex, int controller, ADLTemperature*)
//   ADL_Overdrive5_FanSpeed_Get(int adapterIndex, int controller, ADLFanSpeedValue*)

import koffi from 'koffi';

const ADL_OK = 0;
// adl_defines.h: ADL_ERR_NOT_SUPPORTED is -8 (NOT -2, which is NOT_INIT).
const ADL_ERR_NOT_SUPPORTED = -8;
// adl_defines.h: values for ADLFanSpeedValue.iSpeedType.
const ADL_DL_FANCTRL_SPEED_TYPE_RPM = 2;
// The discrete GPU's primary thermal controller.
const ADL_THERMAL_CONTROLLER_INDEX = 0;

const ADL_PM_ACTIVITY_SIZE = 40;
const ADL_TEMPERATURE_SIZE = 8;
const ADL_FAN_SPEED_VALUE_SIZE = 16;

// GPUOpen documents a user-provided allocation callback for
// ADL_Main_Control_Create. It is called outside any JS frame, so it must
// be a registered (not transient) callback. Default calling convention is
// correct on Windows x64.
const ADL_MAIN_MALLOC_CALLBACK = koffi.proto('AdlMainMalloc', 'void *', ['int']);

// ADLAdapterInfo (ADL SDK, sequential x86 layout): Size, AdapterIndex,
// UDID[256], BusNumber, DeviceNumber, FunctionNumber, ... . The BDF is the
// stable bridge to Windows PnP LocationInfo; adapter ordinal is never used
// when more than one AMD adapter exists.
const ADL_ADAPTER_INFO_SIZE = 1572;
const ADL_INFO_BUS_OFFSET = 264;
const ADL_INFO_DEVICE_OFFSET = 268;
const ADL_INFO_FUNCTION_OFFSET = 272;

// ADLPMActivity: 10 x int32 = 40 bytes (adl_structures.h, MSVC x64).
koffi.struct('adl_pm_activity_t', {
  iSize: 'int32',                    // @0  must be 40 before the call
  iEngineClock: 'int32',             // @4  10 kHz units
  iMemoryClock: 'int32',             // @8  10 kHz units
  iVddc: 'int32',                    // @12 mV
  iActivityPercent: 'int32',         // @16 GPU utilization %
  iCurrentPerformanceLevel: 'int32', // @20
  iCurrentBusSpeed: 'int32',         // @24
  iCurrentBusLanes: 'int32',         // @28
  iMaximumBusLanes: 'int32',         // @32
  iReserved: 'int32',                // @36
});

// ADLTemperature: { int iSize; int iTemperature; } = 8 bytes.
koffi.struct('adl_temperature_t', {
  iSize: 'int32',                    // @0  must be 8 before the call
  iTemperature: 'int32',             // @4  millidegrees C
});

// ADLFanSpeedValue: 4 x int32 = 16 bytes.
koffi.struct('adl_fan_speed_value_t', {
  iSize: 'int32',                    // @0  must be 16 before the call
  iSpeedType: 'int32',               // @4  ADL_DL_FANCTRL_SPEED_TYPE_RPM
  iFanSpeed: 'int32',                // @8  RPM (or % when PERCENT is requested)
  iFlags: 'int32',                   // @12
});

// Layout assertion (adl_structures.h - MSVC x64).
const ADL_EXPECTED_SIZES = {
  adl_pm_activity_t: ADL_PM_ACTIVITY_SIZE,
  adl_temperature_t: ADL_TEMPERATURE_SIZE,
  adl_fan_speed_value_t: ADL_FAN_SPEED_VALUE_SIZE,
};
for (const [name, expected] of Object.entries(ADL_EXPECTED_SIZES)) {
  const actual = koffi.sizeof(name);
  if (actual !== expected) {
    throw new Error(`Layout mismatch: koffi sizeof(${name}) = ${actual}, expected ${expected} (adl_structures.h, MSVC x64). Refusing to continue.`);
  }
}

/** ADL clocks are 10 kHz units; only a plausible MHz value is accepted. */
function clockMhz(raw) {
  if (!Number.isFinite(raw)) return null;
  const mhz = raw / 100;
  return mhz > 0 && mhz <= 100000 ? mhz : null;
}

/** ADL temperatures are millidegrees C; only 0 < C <= 150 is accepted. */
function tempC(raw) {
  if (!Number.isFinite(raw)) return null;
  const celsius = raw / 1000;
  return celsius > 0 && celsius <= 150 ? celsius : null;
}

function plausibleUtil(percent) {
  return Number.isFinite(percent) && percent >= 0 && percent <= 100;
}

function plausibleFanRpm(rpm) {
  return Number.isFinite(rpm) && rpm > 0 && rpm <= 10000;
}

/**
 * The ADL adapter factory. Null-safe: `init()` never throws (a load /
 * bind / ADL failure records initError and the adapter reports
 * unavailable); `sample()` never throws (a failing sub-call omits that
 * field). `close()` is idempotent, destroys any partially created ADL
 * context exactly once and frees every native buffer/callback.
 * @param {{
 *   lib?: object|null,             // injected bound lib (tests); loaded at init() otherwise
 *   dllPath?: string,              // default 'atiadlxx.dll' (the AMD driver ships it in System32)
 * }} deps
 * @returns {{
 *   vendor: 'amd',
 *   available: () => boolean,
 *   initError: () => string | null,
 *   init: () => void,
 *   sample: () => Promise<object | null>,
 *   diagnostics: () => { activityStatus: number|null, temperatureStatus: number|null, fanStatus: number|null },
 *   deviceInfo: () => { vramBytes: number | null, computeCores: number | null },
 *   close: () => void,
 * }}
 */
export function createAdlAdapter({ lib = null, dllPath = 'atiadlxx.dll', index = null, physicalToken = null } = {}) {
  const freshState = () => ({
    available: false,
    error: null,
    fn: null,
    initialized: false,
    adapterIndex: -1,
    count: 0,
    identity: null,
    status: { activity: null, temperature: null, fan: null },
    logged: { activity: false, temperature: false, fan: false },
    buffers: { activity: null, temperature: null, fan: null },
    mallocCallback: null,
    mallocBlocks: [],
  });
  let state = freshState();

  function bind(libObj, name, ret, params) {
    try {
      return libObj.func(name, ret, params);
    } catch {
      return null; // an absent export degrades that read to an honest null
    }
  }

  function freeStableBuffers() {
    for (const key of ['activity', 'temperature', 'fan']) {
      const buffer = state.buffers[key];
      if (buffer) {
        state.buffers[key] = null;
        try { koffi.free(buffer); } catch { /* already gone */ }
      }
    }
  }

  function releaseMalloc() {
    const callback = state.mallocCallback;
    state.mallocCallback = null;
    if (callback) {
      try { koffi.unregister(callback); } catch { /* best effort */ }
    }
    for (const block of state.mallocBlocks) {
      try { koffi.free(block); } catch { /* already gone */ }
    }
    state.mallocBlocks = [];
  }

  /**
   * Releases every native resource exactly once: the ADL control block
   * (only when create succeeded), the stable per-adapter buffers, and the
   * allocation callback plus its retained blocks.
   */
  function releaseNative() {
    if (state.initialized) {
      state.initialized = false;
      try { state.fn?.destroy?.(); } catch { /* best effort */ }
    }
    freeStableBuffers();
    releaseMalloc();
  }

  function record(channel, status) {
    state.status[channel] = status;
    if (status !== ADL_OK && !state.logged[channel]) {
      state.logged[channel] = true;
      try {
        console.warn(`ADL ${channel} read failed on adapter ${state.adapterIndex} (status ${status})`);
      } catch { /* logging never breaks sampling */ }
    }
  }

  function init() {
    if (state.available || state.error !== null) return;
    try {
      const loaded = lib ?? koffi.load(dllPath);
      const fn = {
        create: bind(loaded, 'ADL_Main_Control_Create', 'int', [koffi.pointer(ADL_MAIN_MALLOC_CALLBACK), 'int']),
        destroy: bind(loaded, 'ADL_Main_Control_Destroy', 'int', []),
        count: bind(loaded, 'ADL_Adapter_NumberOfAdapters_Get', 'int', ['void*']),
        adapterId: bind(loaded, 'ADL_Adapter_ID_Get', 'int', ['int', 'void*']),
        adapterInfo: bind(loaded, 'ADL_Adapter_AdapterInfo_Get', 'int', ['void*', 'int']),
        active: bind(loaded, 'ADL_Adapter_Active_Get', 'int', ['int', 'void*']),
        activity: bind(loaded, 'ADL_Overdrive5_CurrentActivity_Get', 'int', ['int', 'void*']),
        temperature: bind(loaded, 'ADL_Overdrive5_Temperature_Get', 'int', ['int', 'int', 'void*']),
        fan: bind(loaded, 'ADL_Overdrive5_FanSpeed_Get', 'int', ['int', 'int', 'void*']),
      };
      // Destroy is REQUIRED: a context without it could never be released.
      if (!fn.create || !fn.count || !fn.destroy) {
        state.error = 'atiadlxx.dll missing core symbols (ADL_Main_Control_Create / ADL_Main_Control_Destroy / ADL_Adapter_NumberOfAdapters_Get)';
        return;
      }
      // ADL_Main_Control_Create takes a user-provided allocator. Keep every
      // block referenced for the life of the control block and free them in
      // releaseNative(); never return a GC-movable pointer.
      state.mallocCallback = koffi.register((size) => {
        const bytes = Number.isInteger(size) && size > 0 ? size : 1;
        const block = koffi.alloc('uint8', bytes);
        state.mallocBlocks.push(block);
        return block;
      }, koffi.pointer(ADL_MAIN_MALLOC_CALLBACK));
      state.fn = fn;
      if (fn.create(state.mallocCallback, 1) !== ADL_OK) {
        releaseNative();
        state.error = 'ADL_Main_Control_Create failed (no AMD driver / adapter)';
        return;
      }
      state.initialized = true;

      let countStatus = ADL_ERR_NOT_SUPPORTED;
      let count = 0;
      const countBuf = koffi.alloc('int32', 1);
      try {
        countStatus = fn.count(countBuf);
        if (countStatus === ADL_OK) count = koffi.decode(countBuf, 0, 'int32') | 0;
      } finally {
        koffi.free(countBuf);
      }
      if (countStatus !== ADL_OK) {
        releaseNative();
        state.error = 'ADL_Adapter_NumberOfAdapters_Get failed';
        return;
      }
      if (count <= 0) {
        releaseNative();
        state.error = 'ADL reported no adapters';
        return;
      }

      let pick = -1;
      const activeBuf = koffi.alloc('int32', 1);
      try {
        if (Number.isInteger(index) && index >= 0 && index < count) {
          try {
            if (!fn.active || fn.active(index, activeBuf) === ADL_OK) pick = index;
          } catch { pick = -1; }
        }
        for (let i = 0; i < count && pick < 0; i++) {
          try {
            if (fn.active(i, activeBuf) === ADL_OK && (koffi.decode(activeBuf, 0, 'int32') | 0) !== 0) {
              pick = i;
              break;
            }
          } catch { /* try the next index */ }
        }
      } finally {
        koffi.free(activeBuf);
      }
      if (pick < 0) pick = 0; // no active flag -> the first adapter

      // Stable output buffers: reused for every sample, freed on close.
      state.buffers.activity = koffi.alloc('adl_pm_activity_t', 1);
      state.buffers.temperature = koffi.alloc('adl_temperature_t', 1);
      state.buffers.fan = koffi.alloc('adl_fan_speed_value_t', 1);

      state.count = count;
      state.adapterIndex = pick;
      state.available = true;
      state.identity = readIdentity(pick);
    } catch (err) {
      releaseNative();
      state.error = err instanceof Error ? err.message : String(err);
    }
  }

  function readIdentity(adapterIndex) {
    const identity = {};
    if (state.fn?.adapterInfo && adapterIndex >= 0 && Number.isInteger(state.count) && state.count > 0) {
      try {
        const buf = Buffer.alloc(ADL_ADAPTER_INFO_SIZE * state.count);
        if (state.fn.adapterInfo(buf, ADL_ADAPTER_INFO_SIZE * state.count) === ADL_OK) {
          const offset = adapterIndex * ADL_ADAPTER_INFO_SIZE;
          const size = buf.readInt32LE(offset);
          const bus = buf.readInt32LE(offset + ADL_INFO_BUS_OFFSET);
          const device = buf.readInt32LE(offset + ADL_INFO_DEVICE_OFFSET);
          const fn = buf.readInt32LE(offset + ADL_INFO_FUNCTION_OFFSET);
          if (size > 0 && bus >= 0 && bus <= 0xff && device >= 0 && device <= 0xff && fn >= 0 && fn <= 7 && (bus !== 0 || device !== 0)) {
            identity.physicalBdf = `0000:${bus.toString(16).padStart(2, '0')}:${device.toString(16).padStart(2, '0')}.${fn}`;
          }
        }
      } catch { /* fall back to the ADL adapter token */ }
    }
    if (typeof physicalToken === 'string' && physicalToken.length > 0) identity.physicalToken = `adl:${physicalToken}`;
    if (!identity.physicalToken && state.fn?.adapterId && adapterIndex >= 0) {
      const idBuf = koffi.alloc('int32', 1);
      try {
        if (state.fn.adapterId(adapterIndex, idBuf) === ADL_OK) {
          const id = koffi.decode(idBuf, 0, 'int32');
          if (Number.isInteger(id)) identity.physicalToken = `adl:${id}`;
        }
      } catch { /* identity remains BDF-only or absent */ } finally {
        koffi.free(idBuf);
      }
    }
    return Object.keys(identity).length > 0 ? identity : null;
  }

  function selectDevice(adapterIndex) {
    if (!state.available || !Number.isInteger(adapterIndex) || adapterIndex < 0 || adapterIndex >= state.count) return false;
    state.adapterIndex = adapterIndex;
    state.identity = readIdentity(adapterIndex);
    return true;
  }

  async function enumerateDevices() {
    if (!state.available) return [];
    return Array.from({ length: state.count }, (_, i) => ({
      index: i,
      ...(readIdentity(i) ?? {}),
    }));
  }

  async function sample() {
    if (!state.available || state.adapterIndex < 0) return null;
    const out = {};

    // ADLPMActivity: clock / memory clock / utilization in ONE call. The
    // buffer is stable for the adapter's lifetime; iSize is set first and a
    // non-OK result is never read.
    if (typeof state.fn?.activity === 'function' && state.buffers.activity) {
      try {
        const buf = state.buffers.activity;
        koffi.encode(buf, 0, 'int32', ADL_PM_ACTIVITY_SIZE);
        const status = state.fn.activity(state.adapterIndex, buf);
        if (status === ADL_OK) {
          record('activity', ADL_OK);
          const a = koffi.decode(buf, 'adl_pm_activity_t');
          const engine = clockMhz(a.iEngineClock);
          if (engine !== null) out.gpuClockMhz = engine;
          const memory = clockMhz(a.iMemoryClock);
          if (memory !== null) out.memClockMhz = memory;
          if (plausibleUtil(a.iActivityPercent)) out.utilPct = a.iActivityPercent;
        } else {
          record('activity', status);
        }
      } catch { record('activity', ADL_ERR_NOT_SUPPORTED); }
    } else {
      record('activity', ADL_ERR_NOT_SUPPORTED);
    }

    // ADLTemperature: thermal controller 0, millidegrees C.
    if (typeof state.fn?.temperature === 'function' && state.buffers.temperature) {
      try {
        const buf = state.buffers.temperature;
        koffi.encode(buf, 0, 'int32', ADL_TEMPERATURE_SIZE);
        const status = state.fn.temperature(state.adapterIndex, ADL_THERMAL_CONTROLLER_INDEX, buf);
        if (status === ADL_OK) {
          record('temperature', ADL_OK);
          const t = koffi.decode(buf, 'adl_temperature_t');
          const celsius = tempC(t.iTemperature);
          if (celsius !== null) out.tempC = celsius;
        } else {
          record('temperature', status);
        }
      } catch { record('temperature', ADL_ERR_NOT_SUPPORTED); }
    } else {
      record('temperature', ADL_ERR_NOT_SUPPORTED);
    }

    // ADLFanSpeedValue: request RPM; thermal controller 0. A driver that
    // answers in percent is omitted rather than reported as 0-RPM-ish.
    if (typeof state.fn?.fan === 'function' && state.buffers.fan) {
      try {
        const buf = state.buffers.fan;
        koffi.encode(buf, 0, 'int32', ADL_FAN_SPEED_VALUE_SIZE);
        koffi.encode(buf, koffi.offsetof('adl_fan_speed_value_t', 'iSpeedType'), 'int32', ADL_DL_FANCTRL_SPEED_TYPE_RPM);
        const status = state.fn.fan(state.adapterIndex, ADL_THERMAL_CONTROLLER_INDEX, buf);
        if (status !== ADL_OK) {
          record('fan', status);
        } else {
          const fan = koffi.decode(buf, 'adl_fan_speed_value_t');
          if (fan.iSpeedType !== ADL_DL_FANCTRL_SPEED_TYPE_RPM) {
            record('fan', ADL_ERR_NOT_SUPPORTED);
          } else {
            record('fan', ADL_OK);
            if (plausibleFanRpm(fan.iFanSpeed)) out.fanRpm = [fan.iFanSpeed];
          }
        }
      } catch { record('fan', ADL_ERR_NOT_SUPPORTED); }
    } else {
      record('fan', ADL_ERR_NOT_SUPPORTED);
    }

    return out;
  }

  /** Last OD5 result per read; null before the first sample. */
  function diagnostics() {
    return {
      activityStatus: state.status.activity,
      temperatureStatus: state.status.temperature,
      fanStatus: state.status.fan,
    };
  }

  function close() {
    releaseNative();
    state = freshState();
  }

  /**
   * M17d: the STATIC-INFO seam mirror - ADL exposes NO total-VRAM field and
   * no compute-core count, so both stay honest nulls (the no-Intel card's
   * VRAM row falls back to the OS controller bytes; the Compute row shows
   * the honest '-' on AMD). Never throws.
   * @returns {{ vramBytes: null, computeCores: null }}
   */
  function deviceInfo() {
    return { vramBytes: null, computeCores: null };
  }

  return {
    vendor: 'amd',
    get deviceIndex() { return state.adapterIndex >= 0 ? state.adapterIndex : (Number.isInteger(index) ? index : undefined); },
    get physicalToken() { return state.identity?.physicalToken ?? null; },
    get physicalBdf() { return state.identity?.physicalBdf ?? null; },
    get physicalUniqueToken() { return state.identity?.physicalToken ?? null; },
    available: () => state.available,
    initError: () => state.error,
    init,
    enumerateDevices,
    selectDevice,
    sample,
    diagnostics,
    deviceInfo,
    close,
  };
}
