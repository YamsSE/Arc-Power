// Shared constants for the isolated renderer preview harness.

export const THEME_IDS = ['classic', 'dark', 'midnight', 'light', 'red', 'yellow'];
export const DEFAULT_THEME = 'classic';

export const EVIDENCE_LABEL = 'renderer preview (fixture backend, software raster) — not native-host proof';

// Mirrors src/renderer/pure/card-collapse.ts CARD_COLLAPSE_REGISTRY. Kept
// local so the harness can seed/clear preview-scoped localStorage collapse
// preferences without importing production TypeScript into Node.
export const CARD_COLLAPSE_STORAGE = Object.freeze({
  monitoringStability: 'arcpower.monitoring.stabilityCollapsed.v1',
  monitoringMetrics: 'arcpower.monitoring.metricsCollapsed.v1',
  profilesStartAtBoot: 'arcpower.profiles.startAtBootCollapsed.v1',
  profilesList: 'arcpower.profiles.profilesCollapsed.v1',
  profilesInstalledGames: 'arcpower.profiles.installedGamesCollapsed.v1',
  arcSleepRuntime: 'arcpower.arcsleep.runtimeCollapsed.v1',
  arcSleepIdleCap: 'arcpower.arcsleep.idleCapCollapsed.v1',
  arcSleepLoadAdaptive: 'arcpower.arcsleep.loadAdaptiveCollapsed.v1',
  arcSleepBaseCap: 'arcpower.arcsleep.baseCapCollapsed.v1',
  graphicsDisplayEffects: 'arcpower.graphics.displayEffectsCollapsed.v1',
});

export const CARD_COLLAPSE_BODY_IDS = Object.freeze({
  monitoringStability: 'monitoring-stability-collapse-body',
  monitoringMetrics: 'monitoring-metrics-collapse-body',
  profilesStartAtBoot: 'profiles-boot-collapse-body',
  profilesList: 'profiles-list-collapse-body',
  profilesInstalledGames: 'profiles-games-collapse-body',
  arcSleepRuntime: 'arcsleep-runtime-collapse-body',
  arcSleepIdleCap: 'arcsleep-idle-collapse-body',
  arcSleepLoadAdaptive: 'arcsleep-adaptive-collapse-body',
  arcSleepBaseCap: 'arcsleep-base-cap-collapse-body',
  graphicsDisplayEffects: 'graphics-display-effects-collapse-body',
});
