// Browser runtime for the isolated renderer preview: wraps the shared
// fixture backend for the Electron preview shim and exposes read-only
// diagnostics on window.__arcPowerPreview.

import dataset from 'arc-power-preview-dataset';
import { createFixtureBackend } from './fixture-backend.mjs';
import { THEME_IDS, DEFAULT_THEME } from './constants.mjs';

function currentTheme() {
  try {
    const value = new URLSearchParams(window.location.search).get('previewTheme');
    return THEME_IDS.includes(value) ? value : DEFAULT_THEME;
  } catch {
    return DEFAULT_THEME;
  }
}

const backend = createFixtureBackend(dataset, { getTheme: currentTheme });
const listeners = new Map();

export const previewBridge = {
  invoke(channel, ...args) {
    return backend.invoke(channel, ...args);
  },
  on(channel, listener) {
    const set = listeners.get(channel) ?? new Set();
    set.add(listener);
    listeners.set(channel, set);
  },
  removeListener(channel, listener) {
    listeners.get(channel)?.delete(listener);
  },
};

function emit(channel, ...args) {
  for (const listener of [...(listeners.get(channel) ?? [])]) {
    try {
      listener({ senderId: 0 }, ...args);
    } catch (error) {
      console.error('[preview] event listener failed', channel, error);
    }
  }
}

// Deterministic telemetry history for Monitoring chart renders. Only the
// isolated preview page receives these synthetic samples; the base sample is
// the golden b580 telemetry-latest response bundled into the preview dataset.
function buildTelemetryHistory() {
  const base = dataset.channels['telemetry-latest'];
  if (!base) return [];
  const count = 12;
  return Array.from({ length: count }, (_, index) => {
    const gpuUtil = 35 + ((index * 3) % 20);
    const cpuUtil = 30 + ((index * 2) % 16);
    return {
      ...base,
      t: base.t - (count - 1 - index) * 600,
      sessionGeneration: 1,
      gpuUtilPct: gpuUtil,
      utilPct: gpuUtil,
      cpuUtilPct: cpuUtil,
      tempC: 38 + (index % 4),
      vramTempC: 46 + (index % 3),
      gpuClockMhz: 750 + index * 25,
      cpuFreqMhz: 4200 + index * 30,
      cpuTempC: 58 + (index % 5),
      cpuPowerW: 115 + index,
      fanRpm: [1450 + index * 10],
      gpuMemUsedBytes: 2971324416 + index * 5_000_000,
      memoryUsedBytes: 12400000000 + index * 20_000_000,
      gpuVoltageV: 0.65 + index * 0.002,
      gpuEnergyJ: base.gpuEnergyJ,
    };
  });
}

function emitTelemetryHistory() {
  const samples = buildTelemetryHistory();
  for (const sample of samples) {
    emit('telemetry:sample', typeof structuredClone === 'function' ? structuredClone(sample) : JSON.parse(JSON.stringify(sample)));
  }
  return samples.length;
}

if (typeof window !== 'undefined') {
  const diagnostics = () => ({
    ...backend.diagnostics,
    fixtureMode: dataset.fixtureMode,
    featuresetId: dataset.featuresetId,
    theme: currentTheme(),
    sourcePaths: Array.isArray(dataset.sources) ? dataset.sources.map((source) => source.path) : [],
  });
  Object.defineProperty(window, '__arcPowerPreview', {
    configurable: true,
    enumerable: false,
    writable: false,
    value: Object.freeze({
      diagnostics,
      emit,
      emitTelemetryHistory,
      theme: currentTheme,
      fixtureMode: dataset.fixtureMode,
    }),
  });
}
