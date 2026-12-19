// Shared collapsible-card persistence for the instant-mode cards that reuse
// components/collapsible-section.ts. A local UI preference (like the Tuning
// and Recording sections in pure/tuning-sections.ts and
// pure/recording-sections.ts): presentation only, stored in localStorage and
// kept out of the native settings envelope. Default is EXPANDED for every
// card; only the exact stored string 'true' means collapsed.

export const CARD_COLLAPSE_IDS = [
  'monitoringStability',
  'monitoringMetrics',
  'profilesStartAtBoot',
  'profilesList',
  'profilesInstalledGames',
  'arcSleepRuntime',
  'arcSleepIdleCap',
  'arcSleepLoadAdaptive',
  'arcSleepBaseCap',
  'graphicsDisplayEffects',
] as const;

export type CardCollapseId = (typeof CARD_COLLAPSE_IDS)[number];

export interface CardCollapseEntry {
  readonly storageKey: string;
  readonly bodyId: string;
}

export const CARD_COLLAPSE_REGISTRY: Readonly<Record<CardCollapseId, CardCollapseEntry>> = {
  monitoringStability: {
    storageKey: 'arcpower.monitoring.stabilityCollapsed.v1',
    bodyId: 'monitoring-stability-collapse-body',
  },
  monitoringMetrics: {
    storageKey: 'arcpower.monitoring.metricsCollapsed.v1',
    bodyId: 'monitoring-metrics-collapse-body',
  },
  profilesStartAtBoot: {
    storageKey: 'arcpower.profiles.startAtBootCollapsed.v1',
    bodyId: 'profiles-boot-collapse-body',
  },
  profilesList: {
    storageKey: 'arcpower.profiles.profilesCollapsed.v1',
    bodyId: 'profiles-list-collapse-body',
  },
  profilesInstalledGames: {
    storageKey: 'arcpower.profiles.installedGamesCollapsed.v1',
    bodyId: 'profiles-games-collapse-body',
  },
  arcSleepRuntime: {
    storageKey: 'arcpower.arcsleep.runtimeCollapsed.v1',
    bodyId: 'arcsleep-runtime-collapse-body',
  },
  arcSleepIdleCap: {
    storageKey: 'arcpower.arcsleep.idleCapCollapsed.v1',
    bodyId: 'arcsleep-idle-collapse-body',
  },
  arcSleepLoadAdaptive: {
    storageKey: 'arcpower.arcsleep.loadAdaptiveCollapsed.v1',
    bodyId: 'arcsleep-adaptive-collapse-body',
  },
  arcSleepBaseCap: {
    storageKey: 'arcpower.arcsleep.baseCapCollapsed.v1',
    bodyId: 'arcsleep-base-cap-collapse-body',
  },
  graphicsDisplayEffects: {
    storageKey: 'arcpower.graphics.displayEffectsCollapsed.v1',
    bodyId: 'graphics-display-effects-collapse-body',
  },
};

type Reader = Pick<Storage, 'getItem'>;
type Writer = Pick<Storage, 'setItem'>;

function defaultStorage(): (Reader & Writer) | null {
  try {
    return typeof localStorage === 'undefined' ? null : localStorage;
  } catch {
    return null;
  }
}

export function readCardCollapsed(id: CardCollapseId, storage?: Reader): boolean {
  try {
    const target = storage ?? defaultStorage();
    if (!target) return false;
    return target.getItem(CARD_COLLAPSE_REGISTRY[id].storageKey) === 'true';
  } catch {
    return false;
  }
}

export function writeCardCollapsed(id: CardCollapseId, collapsed: boolean, storage?: Writer): void {
  try {
    const target = storage ?? defaultStorage();
    if (!target) return;
    target.setItem(CARD_COLLAPSE_REGISTRY[id].storageKey, collapsed ? 'true' : 'false');
  } catch {
    // Storage unavailable (private mode / quota): the toggle still works for
    // this session; the preference just does not survive a relaunch.
  }
}
