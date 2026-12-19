// Pure preview fixture backend shared by the staged browser bundle and Node
// unit tests. Every preload invoke channel must be explicitly handled; an
// unknown channel fails closed, records diagnostics, and rejects the invoke.

import { THEME_IDS, DEFAULT_THEME } from './constants.mjs';

export const VOID_CHANNELS = new Set([
  'telemetry-start',
  'telemetry-stop',
  'overlay-telemetry-start',
  'device-selection-push',
  'window-minimize',
  'window-maximize-toggle',
  'window-close',
]);

const SPECIAL_CHANNELS = new Set(['profiles-list', 'profiles-settings-save', 'device-set', 'startup-set', 'tray-rebuild']);

function clone(value) {
  if (value === undefined || value === null) return value;
  if (typeof structuredClone === 'function') return structuredClone(value);
  return JSON.parse(JSON.stringify(value));
}

function normalizeTheme(value) {
  return typeof value === 'string' && THEME_IDS.includes(value) ? value : DEFAULT_THEME;
}

/**
 * Create a stateful fixture backend over a dataset produced by
 * loadPreviewDataset(). getTheme is optional so future theme captures can
 * override the persisted profile-store theme at runtime.
 */
export function createFixtureBackend(dataset, { getTheme = () => dataset.theme } = {}) {
  if (!dataset || typeof dataset !== 'object' || !dataset.channels) throw new Error('createFixtureBackend requires a preview dataset');
  const channels = dataset.channels;
  const state = {
    profilesEnvelope: clone(dataset.profilesEnvelope),
    deviceGet: clone(channels['device-get']),
    startupGet: clone(channels['startup-get']),
  };
  const diagnostics = {
    fixtureMode: dataset.fixtureMode,
    featuresetId: dataset.featuresetId,
    channelCounts: {},
    unknownChannels: [],
    errors: [],
    totalCalls: 0,
  };

  const theme = () => normalizeTheme(getTheme());
  const profilesWithTheme = () => {
    const envelope = clone(state.profilesEnvelope);
    if (envelope?.settings) envelope.settings.theme = theme();
    return envelope;
  };

  async function invoke(channel, ...args) {
    diagnostics.totalCalls += 1;
    diagnostics.channelCounts[channel] = (diagnostics.channelCounts[channel] ?? 0) + 1;
    try {
      if (typeof channel !== 'string' || channel.length === 0) throw new Error('Preview fixture backend requires a non-empty channel name');
      if (VOID_CHANNELS.has(channel)) return undefined;
      if (channel === 'profiles-list') return profilesWithTheme();
      if (channel === 'profiles-settings-save') {
        const patch = args[0] && typeof args[0] === 'object' ? args[0] : {};
        const settings = { ...state.profilesEnvelope.settings, ...patch };
        if (patch.arcSleep && typeof patch.arcSleep === 'object') {
          settings.arcSleep = { ...state.profilesEnvelope.settings.arcSleep, ...patch.arcSleep };
        }
        state.profilesEnvelope = { profiles: state.profilesEnvelope.profiles, settings };
        return profilesWithTheme();
      }
      if (channel === 'device-set') {
        const selection = args[0] && typeof args[0] === 'object' ? args[0] : {};
        if (Number.isInteger(selection.deviceId)) state.deviceGet = { deviceId: selection.deviceId, deviceKey: selection.deviceKey ?? null };
        return undefined;
      }
      if (channel === 'startup-set') {
        state.startupGet = { ...state.startupGet, startWithWindows: args[0] === true };
        return clone(state.startupGet);
      }
      if (channel === 'tray-rebuild') return { ok: true };

      if (!Object.prototype.hasOwnProperty.call(channels, channel)) {
        diagnostics.unknownChannels.push({ channel, args: args.length ? clone(args) : [] });
        throw new Error(`Preview fixture backend: unhandled channel "${channel}"`);
      }
      const response = channels[channel];
      if (typeof response === 'function') return response(...args);
      return clone(response);
    } catch (error) {
      diagnostics.errors.push(`${channel}: ${error instanceof Error ? error.message : String(error)}`);
      throw error;
    }
  }

  return {
    invoke,
    diagnostics,
    handledChannels: () => new Set([...Object.keys(channels), ...VOID_CHANNELS, ...SPECIAL_CHANNELS]),
  };
}
