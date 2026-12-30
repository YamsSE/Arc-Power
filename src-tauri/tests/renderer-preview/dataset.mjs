// Node-side fixture dataset builder for the isolated renderer preview harness.
// Reads the repository's existing mock-golden b580 responses and preview-only
// additions; never reads or writes %APPDATA% or any user profile.

import { createHash } from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { THEME_IDS, DEFAULT_THEME } from './constants.mjs';

export const HARNESS_DIR = path.dirname(fileURLToPath(import.meta.url));
export const REPO_ROOT = path.resolve(HARNESS_DIR, '../../..');

const GOLDEN_DIR = 'src-tauri/src/backend/fixtures/mock-golden/b580';
const PREVIEW_DATA_REL = 'src-tauri/tests/renderer-preview/preview-data.json';

const GOLDEN_FILES = [
  ['health', 'health.json'],
  ['list-devices', 'list-devices.json'],
  ['device-get', 'device-get.json'],
  ['get-capabilities', 'get-capabilities.json'],
  ['get-current-settings', 'get-current-settings.json'],
  ['mock:list-featuresets', 'mock-list-featuresets.json'],
  ['profiles-list', 'profiles-list.json'],
  ['graphics:get', 'graphics-get.json'],
  ['display:get', 'display-get.json'],
  ['telemetry-latest', 'telemetry-latest.json'],
  ['oc-mode-get', 'oc-mode-get.json'],
  ['registry-catalog', 'registry-catalog.json'],
  ['sysinfo:get', 'sysinfo-get.json'],
];

export { THEME_IDS, DEFAULT_THEME };

function sha256(text) {
  return createHash('sha256').update(text).digest('hex');
}

function readJson(repoRoot, relativePath) {
  const fullPath = path.join(repoRoot, relativePath);
  const raw = fs.readFileSync(fullPath, 'utf8');
  return { raw, value: JSON.parse(raw), fullPath, relativePath };
}

/**
 * Load the preview fixture dataset from the repository's existing b580 golden
 * fixtures plus preview-data.json. Pure with respect to repo state: reads only.
 */
export function loadPreviewDataset({ repoRoot = REPO_ROOT, theme = DEFAULT_THEME, now = Date.now() } = {}) {
  if (!THEME_IDS.includes(theme)) throw new Error(`Unknown preview theme: ${theme}`);

  const sources = [];
  const golden = {};
  for (const [channel, filename] of GOLDEN_FILES) {
    const relativePath = `${GOLDEN_DIR}/${filename}`;
    const loaded = readJson(repoRoot, relativePath);
    const response = loaded.value?.response;
    if (response === undefined) throw new Error(`Golden fixture missing response: ${relativePath}`);
    golden[channel] = response;
    sources.push({ path: relativePath, sha256: sha256(loaded.raw) });
  }

  const previewLoaded = readJson(repoRoot, PREVIEW_DATA_REL);
  const preview = previewLoaded.value;
  sources.push({ path: PREVIEW_DATA_REL, sha256: sha256(previewLoaded.raw) });

  const listDevices = golden['list-devices'];
  if (!Array.isArray(listDevices) || listDevices.length === 0) throw new Error('Golden list-devices fixture has no devices');
  const primaryDevice = listDevices[0];
  const deviceKey = primaryDevice.deviceKey;
  if (typeof deviceKey !== 'string' || !deviceKey) throw new Error('Golden primary device has no deviceKey');

  const activeProfileId = preview.activeProfileId ?? null;
  const profileSettings = {
    ...golden['profiles-list'].settings,
    ...preview.profilesSettingsPatch,
    theme,
    ...(activeProfileId ? { activeProfileIds: { [deviceKey]: activeProfileId }, activeProfileId } : {}),
  };
  const profilesEnvelope = {
    profiles: structuredClone(preview.profiles ?? []),
    settings: profileSettings,
  };

  const telemetryLatest = {
    ...golden['telemetry-latest'],
    t: now,
    sessionGeneration: 1,
  };
  if (typeof telemetryLatest.deviceId !== 'number') telemetryLatest.deviceId = primaryDevice.id;
  if (!telemetryLatest.deviceKey) telemetryLatest.deviceKey = deviceKey;

  const devicePreferredGet = {
    deviceId: primaryDevice.id,
    deviceKey,
  };

  // Production `arc-sleep-base-cap-get` answers with a graphics state on the
  // controller's IGCL route whose `values.frameLimit` is the snapshot's
  // `baseFrameLimit` (supported/range fields come from the driver read). The
  // preview must agree with the Arc Sleep snapshot so the Base FPS Cap panel
  // and captured preview do not contradict each other.
  const baseFrameLimit = preview.arcSleepSnapshot?.baseFrameLimit;
  const arcSleepBaseCapGet = baseFrameLimit && typeof baseFrameLimit === 'object' && !Array.isArray(baseFrameLimit)
    ? {
        ...golden['graphics:get'],
        supported: { ...(golden['graphics:get'].supported ?? {}), frameLimit: true },
        frameLimitRange: golden['graphics:get'].frameLimitRange ?? { min: 30, max: 300, step: 1, default: 60 },
        frameLimitSource: 'igcl',
        values: {
          ...(golden['graphics:get'].values ?? {}),
          frameLimit: { enabled: baseFrameLimit.enabled === true, value: baseFrameLimit.value },
        },
      }
    : golden['graphics:get'];

  const channels = {
    health: golden.health,
    'list-devices': listDevices,
    'device-get': preview.deviceGet,
    'device-preferred-get': devicePreferredGet,
    'device-selection-generation-get': preview.deviceSelectionGenerationGet,
    'get-capabilities': { ...golden['get-capabilities'], ...(preview.capabilitiesPatch ?? {}) },
    'get-current-settings': golden['get-current-settings'],
    'mock:list-featuresets': golden['mock:list-featuresets'],
    'startup-get': preview.startupGet,
    'sysinfo:get': golden['sysinfo:get'],
    'registry-catalog': golden['registry-catalog'],
    'app-version': preview.appVersion,
    'app:build-info': preview.appBuildInfo,
    'app-elevated': preview.appElevated,
    'recovered-retest-status': preview.recoveredRetestStatus,
    'auto-oc-gate': preview.autoOcGate,
    'fan-resume:get': preview.fanResumeGet,
    'stability-run-status': preview.stabilityRunStatus ?? null,
    'auto-oc-journal-get': preview.autoOcJournal ?? null,
    'boot-apply-outcome': preview.bootApplyOutcome,
    'driver-info': preview.driverInfo,
    'update:check': preview.updateCheck,
    'intel-driver-update-check': preview.intelDriverUpdateCheck,
    'recording-status': preview.recordingStatus,
    'recording-settings-get': preview.recordingSettings,
    'recording-storage-info': preview.recordingStorageInfo,
    'overlay:get-state': preview.overlayState,
    'advanced-overlay:get-state': preview.advancedOverlayState,
    'rtssStartupGet': preview.rtssStartupGet,
    'monitors:list': preview.overlayMonitors ?? [],
    'overlay-monitors:get': preview.overlayMonitorChoice ?? { hud: null, advanced: null },
    'overlay-layouts-list': preview.overlayLayouts ?? { activeId: '', layouts: [] },
    'driver-monitor-status': preview.driverMonitorStatus,
    'intel-driver-library': preview.intelDriverLibrary,
    'intel-driver-release': preview.intelDriverRelease,
    'intel-driver-download-status': preview.intelDriverDownloadStatus,
    'intel-driver-download-active': preview.intelDriverDownloadActive ?? { downloads: [] },
    'oc-mode-get': golden['oc-mode-get'],
    'telemetry-latest': telemetryLatest,
    'graphics:get': golden['graphics:get'],
    'display:get': golden['display:get'],
    'arc-sleep-base-cap-get': arcSleepBaseCapGet,
    'arc-sleep-state-get': preview.arcSleepSnapshot,
    'postprocess-sharpening:get': preview.postprocessSharpening,
    'postprocess-sharpening:hotkey-get': preview.postprocessSharpeningHotkey,
    'arc-super-resolution:get': preview.arcSuperResolution,
    'driver-monitor-check': preview.driverMonitorCheck,
    'games-scan': preview.gamesScan,
    'game-catalog-list': {
      catalog: preview.gameCatalog ?? [],
      settings: preview.gameSettings ?? [],
      attention: [],
    },
    'game-session-latest': preview.gameSessionLatest ?? {},
    'game-session-list': [],
    'rgb-profile-list': preview.rgbProfileList,
    'fps-poll': preview.fpsPoll ?? null,
    'stability-reports-list': [],
    'stability-report-latest': null,
    'vendor-info:get': preview.vendorInfo,
    'diagnostics-text': 'Arc Power preview fixture backend: no native host diagnostics.',
  };

  return {
    schemaVersion: 1,
    fixtureMode: preview.fixtureMode,
    featuresetId: preview.featureset ?? 'b580',
    theme,
    goldenSource: GOLDEN_DIR,
    sources,
    channels,
    profilesEnvelope,
    profileIds: (preview.profiles ?? []).map((profile) => profile.id),
    gameCount: (preview.gameCatalog ?? []).length,
  };
}

/** Serialize a dataset into an ES module source for the staged browser bundle. */
export function serializePreviewDatasetModule(dataset) {
  return `// Generated by src-tauri/tests/renderer-preview/stage.mjs - do not edit.\nexport default ${JSON.stringify(dataset, null, 2)};\n`;
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const dataset = loadPreviewDataset();
  console.log(JSON.stringify({ fixtureMode: dataset.fixtureMode, channels: Object.keys(dataset.channels).length, sources: dataset.sources }, null, 2));
}
