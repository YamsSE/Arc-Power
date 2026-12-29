// Arc Power - Profiles page (M2b-B): list/create/save/rename/delete/load
// profiles persisted by the main-process ProfileStore (via the profiles-*
// IPC channels), plus the "start at boot" toggle (ocOnBoot) backed by the
// shared startup registration with honest state reporting. M4-D2 (plan F4): the
// toggle ONLY persists the intent - profilesSettingsSave owns the
// startup-registration write (main re-derives it from the merged intent; the
// renderer never calls startupSet directly).
// Loading a profile applies its settings through the same waiver gate and
// toast rules as the Overclocking page (no-op applies stay silent; errors
// always toast; M2C-B F3 instant apply - one attempt, no retry UI). Every
// mutation rebuilds the tray menu (tray-rebuild IPC) and marks the active
// profile.
//
// M4-D: the load keeps its waiver gate and gains the SAME auto
// re-prompt + single retry as OC/fan - a load whose apply answers
// waiver-not-set re-prompts ONCE (the fresh caps show the driver truth) and
// retries on accept; the counter resets on success. This renderer-side
// retry is the defense for NEVER-accepted sessions - with a persisted
// acceptance MAIN silently re-sets the driver waiver and retries (the
// renderer never sees the failure).

import { el, clear } from '../dom.ts';
import type { Page, PageContext } from '../router.ts';
import { currentPage } from '../router.ts';
import { api } from '../ipc.ts';
import { toast } from '../components/toast.ts';
import { buildDropdown, type DropdownElement } from '../components/dropdown.ts';
import { collapsibleSectionBody, collapsibleSectionToggleButton, setCollapsibleSectionCollapsed } from '../components/collapsible-section.ts';
import { pageHero } from '../components/page-hero.ts';
import { ensureWaiver } from '../components/waiver-dialog.ts';
import { modalRootEl, showConfirmModal, trapTabKey } from '../components/modal-dialog.ts';
import { applyFailureText, CONTROL_LABELS, resetFailureText, shouldRetryWaiverApply } from '../pure/errors.ts';
import { POLICY_NOTE_TITLE } from '../../shared/apply-copy.js';
import { resetStockVerdict } from '../../shared/reset-verdict.js';
import { isNoopApply, validateSettingsPayload, profileApplyOutcome, tuningStateIsStock, vfDivergenceMessage } from '../pure/settings.ts';
import { showAutoOcModal } from '../components/auto-oc-modal.ts';
import { createSegmentedControl } from '../components/segmented-control.ts';
import { autoTuningModelOf } from '../pure/auto-oc-gate.ts';
import { hasScalarCoreOffsets, isExactStockVfCurve, repairLegacyScalarProfile } from '../pure/profile-core-surface.ts';
import { chipLabelGpu } from '../pure/chip-label.ts';
import { isAlchemistGpuName, isBattlemageGpuName } from '../pure/hardware-icons.ts';
import { controlDisplay, controlDisplayRange, controlValueToDisplay, formatValue, snapToRange } from '../pure/slider.ts';
import { applyProfileOnce, verifiedStockResetForProfile } from '../pure/profile-load.ts';
export { profileSettingsForCapabilities } from '../pure/profile-load.ts';
import { isValidNativeVfCurve } from '../pure/vf-curve.ts';
import { formatSessionSummary, latestSessionForPath, sessionCatalogLine } from '../pure/game-session.ts';
import { pageVisitIsAlive } from '../pure/page-visit.ts';
import { bootApplyState, startupBlocked } from '../pure/startup-preferences.ts';
import { readCardCollapsed, writeCardCollapsed } from '../pure/card-collapse.ts';
import { activeProfileMap, canonicalProfileById, deletedProfileWasActive as wasDeletedProfileActive, profileMatchesGpu, resolveActiveProfile, validActiveProfiles as resolveValidActiveProfiles } from '../pure/active-profile.ts';
import { activeProfileSwitchState, deactivateProfileOnGpu, gameProfileUsesGpu, GPU_NOT_CONNECTED_MESSAGE, runActiveProfileToggle } from '../profile-deactivation.ts';
import { loadProfilesDeviceState, profilesDeviceStateAvailable } from '../pure/profiles-device-state.ts';
import { artworkInitials, artworkTone, fallbackArtworkKey, GAME_ARTWORK_FALLBACK_SRC, gameArtworkModel, isDataImage, isSafeArtworkKey, MAX_GAME_ARTWORK_DATA_LENGTH } from '../pure/game-artwork.ts';
import { profileDraftFanMode, profileEditControlSupported, profileEditFanModeOptions, profileEditGpuLockVisible, profileEditUnavailableReason, profileEditVisibleScalarKeys, profileEditorShouldCloseOnEscape, profileEditorTabbables, profileFanSettingsFromDraft, PROFILE_EDIT_SETTING_KEYS, validateProfileEditSettings } from '../pure/profile-editor.ts';
import { effectiveFanModes } from '../pure/fan-modes.ts';
import {
  PROFILE_TRANSFER_EXPORT_ARIA,
  PROFILE_TRANSFER_EXPORT_TITLE,
  PROFILE_TRANSFER_IMPORT_ARIA,
  PROFILE_TRANSFER_IMPORT_TITLE,
  profileTransferButtonState,
  profileTransferExportOutcome,
  profileTransferImportOutcome,
  profileTransferMockToast,
  profileTransferMode,
  profileTransferRejection,
  type ProfileTransferButtonView,
  type ProfileTransferOutcome,
} from '../pure/profile-transfer-ui.ts';
import { addPointAtMidGap, curveDomain, fanCurvePresets, MIN_CURVE_POINTS, movePoint, removePoint } from '../pure/curve.ts';
import { fanAxis, fanCurvePlot } from '../components/fan-curve-view.ts';
import { createFanPlotInteraction } from '../components/fan-plot-interaction.ts';
import { createScalarNumberInput, createScalarSliderRangeInput, scalarDisplayUnit, scalarSliderRange } from '../components/scalar-slider.ts';
import type { AppState } from '../router.ts';
import type { Capabilities, DeviceInfo, DeviceState, FanMode, FlipMode, FrameGenOverride, GameCatalogAttention, GameCatalogEntry, GameGpuProfile, GameProfileCapabilities, GameProfileGraphics, GameSession, GameSettingsRecord, LowLatency, Profile, ProfilesEnvelope, RangeInfo, Settings, StartupGetState } from '../types.ts';

const SCALAR_KEYS = ['powerLimitW', 'gpuVoltOffsetV', 'gpuFreqOffsetMhz', 'tempLimitC', 'vramFreqOffsetGts', 'vramVoltOffsetV', 'fixedFanPct'];

// M4-D: the automatic waiver re-prompt + single retry counter - a
// profile load can hit waiver-not-set (the driver lost the waiver while the
// store had no persisted acceptance); the load then re-prompts ONCE and
// retries on accept. Reset on every successful load - a later driver-side
// loss still gets its own retry. Module-level (per-page state, same pattern
// as the OC page).
let waiverRetryCount = 0;

// Conservative pinned rule: the renderer has no proof that a game profile's
// restore path re-resolves the active profile when the game exits, so the
// Active switch refuses deactivation while a game profile owns the GPU. Flip
// only with restore-time re-resolution evidence.
const GAME_PROFILE_RESTORE_RESOLVABLE = false;

type GameCatalogSessionCache = {
  catalog: GameCatalogEntry[];
  settings: GameSettingsRecord[];
  attention: GameCatalogAttention[];
  loaded: boolean;
  loading: Promise<void> | null;
  scanStarted: boolean;
  scanLoading: Promise<void> | null;
};

// The sidecar catalog is persisted by the main process, but this cache keeps
// the already-read catalog available when the Profiles page is remounted.
// A remount must not turn the page navigation into another synchronous scan.
const gameCatalogSession: GameCatalogSessionCache = {
  catalog: [],
  settings: [],
  attention: [],
  loaded: false,
  loading: null,
  scanStarted: false,
  scanLoading: null,
};

function loadGameCatalogSession(force = false): Promise<void> {
  if (gameCatalogSession.loading) return gameCatalogSession.loading;
  if (gameCatalogSession.loaded && !force) return Promise.resolve();
  gameCatalogSession.loading = api.gameCatalogList().then((result) => {
    gameCatalogSession.catalog = Array.isArray(result.catalog) ? result.catalog : [];
    gameCatalogSession.settings = Array.isArray(result.settings) ? result.settings : [];
    gameCatalogSession.attention = Array.isArray(result.attention) ? result.attention : [];
    gameCatalogSession.loaded = true;
  }).finally(() => {
    gameCatalogSession.loading = null;
  });
  return gameCatalogSession.loading;
}

// Latest completed session per catalog path, cached for remounts like the
// catalog itself. A missing/corrupt sidecar is an honest empty map.
let gameSessionLatest: Record<string, GameSession> = {};
let gameSessionLatestLoaded = false;
let gameSessionLatestLoading: Promise<void> | null = null;

function loadGameSessionLatest(force = false): Promise<void> {
  if (gameSessionLatestLoading) return gameSessionLatestLoading;
  if (gameSessionLatestLoaded && !force) return Promise.resolve();
  gameSessionLatestLoading = api.gameSessionLatest().then((result) => {
    gameSessionLatest = result && typeof result === 'object' && !Array.isArray(result)
      ? result
      : {};
    gameSessionLatestLoaded = true;
  }).catch(() => {
    gameSessionLatest = {};
    gameSessionLatestLoaded = true;
  }).finally(() => {
    gameSessionLatestLoading = null;
  });
  return gameSessionLatestLoading;
}

function refreshGameCatalogSession(scan: boolean): Promise<void> {
  if (!scan) return loadGameCatalogSession();
  if (gameCatalogSession.scanLoading) return gameCatalogSession.scanLoading;
  gameCatalogSession.scanStarted = true;
  gameCatalogSession.scanLoading = (async () => {
    const result = await api.gamesScan();
    if (result.error) toast('warn', 'Game scan unavailable', result.error);
    if (result.sidecarError) toast('warn', 'Game catalog unavailable', result.sidecarError);
    await loadGameCatalogSession(true);
  })().finally(() => {
    gameCatalogSession.scanLoading = null;
  });
  return gameCatalogSession.scanLoading;
}

function newProfileId(): string {
  return `profile-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 8)}`;
}

// M4-H (B): exported for the Tuning page's "Save as Profile" card (the
// profiles page's own create/save flows stay untouched).
export { newProfileId };

/** M152: the renderer's current physical GPU identity for profile binding. */
export function profileGpuIdentity(state: Pick<AppState, 'devices' | 'deviceId' | 'caps'>): { key: string | null; label: string } {
  const gpu = state.devices.find((device) => device.id === state.deviceId) ?? null;
  return {
    key: gpu?.deviceKey ?? state.caps?.deviceKey ?? null,
    label: gpu?.name ?? state.caps?.deviceName ?? 'Current GPU',
  };
}

/** Resolve a saved profile to its physical adapter without using the focused
 * adapter as an ordinal fallback. Legacy profiles intentionally target the
 * focused adapter without persisting a binding during renderer load.
 * A keyed binding matches the canonical device key OR one of that adapter's
 * retained physical aliases: profiles saved under an older PNP identity must
 * keep loading. The resolution has to be unique, because the load applies the
 * settings before activation; activation then runs against the resolved
 * canonical key, which is what the host verifies
 * (src-tauri/src/backend/device_selection.rs exact_canonical_target). */
export function profileTargetDevice(
  state: Pick<AppState, 'devices' | 'deviceId'>,
  profile: Pick<Profile, 'deviceKey'>,
): DeviceInfo | null {
  const devices = Array.isArray(state.devices) ? state.devices : [];
  const profileKey = profile.deviceKey;
  if (typeof profileKey === 'string' && profileKey.trim()) {
    const matches = devices.filter((device) => device.deviceKey === profileKey
      || device.deviceKeys?.includes(profileKey) === true);
    if (matches.length !== 1 || matches[0].identityAmbiguous === true) return null;
    return matches[0];
  }
  if (!Number.isInteger(state.deviceId)) return null;
  return devices.find((device) => device.id === state.deviceId) ?? null;
}

/** Whether the saved key is found only among the inventory's retained aliases
 * (no adapter carries it as its canonical key). Such a binding is still usable:
 * profileTargetDevice resolves it to the one adapter that owns it. This
 * predicate is only consulted when resolution failed, which means more than one
 * adapter claims the identity and the load must stop before applying. */
export function profileBindsViaAlias(
  state: Pick<AppState, 'devices'>,
  profile: Pick<Profile, 'deviceKey'>,
): boolean {
  const profileKey = profile.deviceKey;
  if (typeof profileKey !== 'string' || !profileKey.trim()) return false;
  const devices = Array.isArray(state.devices) ? state.devices : [];
  if (devices.some((device) => device.deviceKey === profileKey)) return false;
  return devices.some((device) => device.deviceKeys?.includes(profileKey) === true);
}

/** Why a load cannot reach an activatable adapter, in user terms. An
 * unresolvable alias means the inventory could not prove one owner; nothing was
 * applied, so the profile can be re-saved from this GPU's current settings. */
export function profileLoadTargetDetail(
  state: Pick<AppState, 'devices'>,
  profile: Pick<Profile, 'deviceKey' | 'deviceName'>,
): string {
  if (profileBindsViaAlias(state, profile)) {
    return `This profile is bound to ${profileOwnerLabel(profile, state.devices)} through an old GPU alias that could not be pinned to exactly one adapter, so nothing was applied. Re-save it from this GPU's current settings.`;
  }
  return `This profile belongs to ${profileOwnerLabel(profile, state.devices)}, which is not currently available.`;
}

/** M156: every tuning profile card identifies its owning physical adapter.
 *  A profile saved before its adapter's name was persisted still resolves it
 *  from the live inventory by device key, so the card never claims "Unknown"
 *  while the owning GPU is right there. */
export function profileOwnerLabel(
  profile: Pick<Profile, 'deviceKey' | 'deviceName'>,
  devices: DeviceInfo[] = [],
): string {
  const key = typeof profile.deviceKey === 'string' && profile.deviceKey.trim() ? profile.deviceKey : null;
  const owner = key
    ? devices.find((device) => device.deviceKey === key
      || device.deviceKeys?.includes(key) === true) ?? null
    : null;
  const model = chipLabelGpu(profile.deviceName || owner?.name || '');
  if (model) {
    // Inventory names may carry a test-fixture marker or the VRAM suffix
    // (for example, "A770 fixture 16GB GDDR6"). A profile badge identifies
    // the GPU model only, so stop before those descriptive tokens.
    const tokens = model.split(/\s+/).filter((token) => token.toLowerCase() !== 'mock');
    const cutoff = tokens.findIndex((token) => /^(?:fixture|\d+(?:\.\d+)?(?:gb|mb)|gddr\d*x?|hbm\d*)$/i.test(token));
    const compact = tokens.slice(0, cutoff >= 0 ? cutoff : tokens.length).join(' ').trim();
    if (compact) return `GPU: ${compact}`;
  }
  return profile.deviceKey ? 'GPU: Unknown' : 'GPU: Legacy';
}

/** Active-profile resolution lives in pure/active-profile.ts (the sole
 * implementation, including profileMatchesGpu and the validated per-device
 * map); the exports below are thin wrappers for existing importers.
 * Page-specific row identity (canonicalRowMatchesProfile) and the stale-load
 * check (profileLoadIsCurrent) stay local to this page. */

/** Refuse stale or ambiguous rows before applying data associated with an ID. */
export function profileLoadIsCurrent(profile: Profile, profiles: Profile[]): boolean {
  const matches = profiles.filter((candidate) => candidate.id === profile.id);
  return matches.length === 1 && JSON.stringify(matches[0]) === JSON.stringify(profile);
}

/** The copy reserved for an activation reply that carries no reason at all. */
const ACTIVATION_NOT_UPDATED = 'The active profile and start-at-boot selection were not changed; they may not match the applied GPU settings.';

/** Strip only the Electron invoke wrapper, which adds no information. Every
 * other word is kept: the reason is what makes the failure actionable. */
function activationTransportReason(error: unknown): string {
  const raw = error instanceof Error ? error.message : typeof error === 'string' ? error : '';
  return raw
    .replace(/^Error invoking remote method '[^']*':\s*/u, '')
    .replace(/^Error:\s*/u, '')
    .replace(/\s+/gu, ' ')
    .trim();
}

/** The activation branch's user-visible detail. A host answer or a caught
 * transport reason always wins; the fixed copy covers replies with no reason. */
export function activationFailureDetail(
  activation: { status?: string; message?: string } | null | undefined,
): string {
  const message = typeof activation?.message === 'string' ? activation.message.trim() : '';
  if (message) return message;
  if (activation?.status === 'conflict') {
    return 'The saved profile changed, was deleted, or has duplicate IDs. Refresh before loading again.';
  }
  return ACTIVATION_NOT_UPDATED;
}

/** Activate the profile snapshot that was just applied. A non-committed reply
 * always carries its own reason: "not attempted" when this build can prove
 * nothing was sent, the caught transport reason when the call rejects, and the
 * host's text when it answers. Only a reasonless reply falls back to the
 * generic mismatch copy. */
export async function activateLoadedProfile(
  profile: Profile, device: DeviceInfo,
  invoke: typeof api.profilesActivateSnapshot,
): Promise<Awaited<ReturnType<typeof api.profilesActivateSnapshot>>> {
  // A legacy profile has no binding: its load targets the focused adapter and
  // deliberately leaves the active profile and boot selection alone.
  if (!profile.deviceKey) {
    return {
      status: 'unsupported', committed: false,
      message: 'Activation was not attempted: this profile has no GPU binding, so its settings were applied to the focused GPU only and the active profile and start-at-boot selection were left unchanged.',
    };
  }
  // The resolved adapter is the canonical one: it either carries the stored
  // key exactly or lists it as a retained physical alias. Activation always
  // requests the canonical key; the snapshot keeps the stored value so the host
  // can canonicalise it under its own lock.
  const canonicalKey = device.deviceKey;
  if (!canonicalKey) {
    return {
      status: 'unsupported', committed: false,
      message: 'Activation was not attempted: the applied adapter has no stable identity, so the active profile and start-at-boot selection were left unchanged.',
    };
  }
  const boundToDevice = profile.deviceKey === canonicalKey
    || device.deviceKeys?.includes(profile.deviceKey) === true;
  if (!Number.isInteger(device.id) || !boundToDevice) {
    return {
      status: 'unsupported', committed: false,
      message: 'Activation was not attempted: the applied adapter is not the GPU this profile is bound to.',
    };
  }
  try { return await invoke(profile, device.id, canonicalKey); }
  catch (error) {
    // A missing channel, a window-role refusal and a broker failure are real,
    // distinct reasons; none of them means the applied settings are suspect.
    const reason = activationTransportReason(error);
    return reason
      ? { status: 'error', committed: false, message: `The GPU settings were applied, but activation failed: ${reason}` }
      : { status: 'error', committed: false };
  }
}

export function deletedProfileWasActive(id: string, settings: ProfilesEnvelope['settings']): boolean {
  return wasDeletedProfileActive(id, settings);
}

/** Whether a canonical row is the caller's profile. A unique ID keeps the
 * previous ID-based behavior; duplicate IDs require the canonical row itself
 * so only one card can be active. */
function canonicalRowMatchesProfile(profile: Profile, canonical: Profile | null, profiles: Profile[]): boolean {
  if (!canonical) return false;
  if (canonical === profile) return true;
  return canonical.id === profile.id
    && profiles.filter((candidate) => candidate.id === profile.id).length === 1;
}

/** Resolve the canonical active row for the focused GPU, retaining scalar
 * legacy compatibility without showing GPU A's profile as active on GPU B.
 * Delegates to pure/active-profile.ts (resolveActiveProfile). */
export function activeProfileForGpu(settings: ProfilesEnvelope['settings'], profiles: Profile[], deviceKey: string | null): Profile | null {
  return resolveActiveProfile(settings, profiles, deviceKey);
}

/** Canonical active rows, deduplicated per profile ID and physical target like
 * the native active-profile entries. Stale or cross-GPU IDs are ignored, and
 * a duplicate ID never marks more than one row active. Delegates to
 * pure/active-profile.ts. */
export function validActiveProfiles(settings: ProfilesEnvelope['settings'], profiles: Profile[]): Profile[] {
  return resolveValidActiveProfiles(settings, profiles);
}

export function profileIsActiveForGpu(profile: Profile, settings: ProfilesEnvelope['settings'], profiles: Profile[], deviceKey: string | null): boolean {
  return canonicalRowMatchesProfile(profile, activeProfileForGpu(settings, profiles, deviceKey), profiles);
}

export function profileIsActiveOnOtherGpu(profile: Profile, settings: ProfilesEnvelope['settings'], profiles: Profile[], deviceKey: string | null): boolean {
  const mappedElsewhere = Object.entries(activeProfileMap(settings)).some(([mappedKey, profileId]) => {
    if (mappedKey === deviceKey) return false;
    const mapped = canonicalProfileById(profiles, profileId);
    return canonicalRowMatchesProfile(profile, mapped, profiles)
      && mapped !== null
      && profileMatchesGpu(mapped, mappedKey);
  });
  if (mappedElsewhere) return true;
  return canonicalRowMatchesProfile(profile, canonicalProfileById(profiles, settings.activeProfileId), profiles)
    && !profileMatchesGpu(profile, deviceKey);
}

/**
 * Build a Settings payload from the driver's current read-back (only
 * controls the UI understands; gpuLock remains excluded because it is not
 * editable in the profile UI. Custom VF curves are retained when they differ
 * from the driver's stock curve so Battlemage profiles can be restored.
 * M20-B (plan F4): the read-back derives 'fixed' from a FLAT TABLE (TABLE
 * mode + numPoints >= 2 + every speed within 1 + PERCENT) while keeping the
 * table points in fanCurve - saving that derived 'fixed' as-is would
 * collapse the user's table points (incl. custom temps) into the 20/100
 * fixed convention. A flat-table fixed therefore saves as fanMode='curve' +
 * the flat fanCurve (no fixedFanPct); a genuine driver fixed (mode-1 via
 * fixedFanPct, no flat table) keeps 'fixed' + fixedFanPct. M20-B step-5 R2:
 * the derivation ALSO requires the flat curve's speed to match
 * fixedFanPct - a stale flat fanCurve paired with a mismatched fixedFanPct
 * (a mode-1-capable card edge) must not classify as derived (it would drop
 * the fixedFanPct). Derived-fixed satisfies this by construction (both
 * backends set fixedFanPct from the common speed). M20-B step-5 R3 (R4):
 * fanCurve is meaningful ONLY in curve (or derived-fixed) mode - an
 * auto-mode read-back can still carry the last table points (the config
 * struct keeps the table across mode switches; the mock mirrors it), and
 * shipping them in an auto payload would make the profile-load RE-write the
 * table (flipping the mode back to curve) - auto never carries a table.
 */
export function settingsFromState(state: DeviceState, includeVfReference = false): Settings {
  const out: Settings = {};
  const curve = state.fanCurve;
  const flatTableFixed = state.fanMode === 'fixed'
    && Array.isArray(curve) && curve.length >= 2
    && curve.every((p) => Math.abs(p.speedPct - curve[0].speedPct) <= 1)
    && typeof state.fixedFanPct === 'number'
    && Math.abs(curve[0].speedPct - state.fixedFanPct) <= 1;
  for (const key of SCALAR_KEYS) {
    // M20-B step-5 R2 (F3): fixedFanPct is meaningful ONLY in fixed mode -
    // a curve/auto-mode read-back can still carry the last fixed speed (the
    // config struct keeps the speedFixed field across mode switches; the
    // mock mirrors it). Shipping it in a curve payload would make the
    // profile-load RE-write a fixed speed the user never asked for (the
    // table is the curve-mode authority) - the derived flat-table fixed
    // (fanMode 'fixed' + flat curve) already omits it above.
    if (key === 'fixedFanPct' && (flatTableFixed || state.fanMode !== 'fixed')) continue;
    const v = state[key as keyof DeviceState];
    if (typeof v === 'number') (out as Record<string, number>)[key] = v;
  }
  if (state.fanMode) out.fanMode = flatTableFixed ? 'curve' : state.fanMode;
  // M20-B step-5 R3 (R4): fanCurve is meaningful only in curve mode. Auto
  // read-back can retain an old table; fixed mode can too when its speed
  // differs from that table. The apply path writes a table before applying
  // the final mode/speed, so those inactive points must not travel with an
  // auto or genuine fixed payload. Derived flat-table fixed was normalized
  // to curve mode above and keeps its table.
  if (state.fanCurve && state.fanMode !== 'auto'
    && (state.fanMode !== 'fixed' || flatTableFixed)) out.fanCurve = state.fanCurve;
  // Battlemage scalar offsets and VF curves share one tuning surface, so do
  // not save its offset-generated LIVE table beside those offsets. The
  // Alchemist path keeps its historical cached-table behavior.
  const scalarVfConflict = includeVfReference && hasScalarCoreOffsets(state);
  if (!scalarVfConflict && state.vfCurve && state.vfCurve.length >= 2
    && !(includeVfReference && isExactStockVfCurve(state.vfCurve, state.vfCurveDefault))) {
    out.vfCurve = state.vfCurve.map((point) => ({ voltageV: point.voltageV, freqMhz: point.freqMhz }));
    const readableCurve = (points: DeviceState['vfCurveDefault']): boolean => Array.isArray(points) && points.length >= 2
      && points.every((point, index) => Number.isFinite(point.voltageV) && point.voltageV > 0
        && Number.isFinite(point.freqMhz) && point.freqMhz >= 0
        && (index === 0 || (point.voltageV > points[index - 1].voltageV && point.freqMhz >= points[index - 1].freqMhz)));
    if (includeVfReference && readableCurve(state.vfCurve) && readableCurve(state.vfCurveDefault)
      && state.vfCurveDefault?.length === state.vfCurve.length) {
      out.vfCurveStockReference = state.vfCurveDefault.map((point) => ({ voltageV: point.voltageV, freqMhz: point.freqMhz }));
    }
  }
  if (includeVfReference && !hasScalarCoreOffsets(state)
    && isExactStockVfCurve(state.vfCurve, state.vfCurveDefault)) {
    out.vfCurveProfileStock = true;
  }
  return out;
}

/** New Battlemage saves require a coherent fresh LIVE/STOCK coordinate pair. */
export async function captureProfileSettings(ctx: PageContext): Promise<{ settings: Settings; gpu: ReturnType<typeof profileGpuIdentity> } | null> {
  const initial = ctx.store.get();
  const gpu = profileGpuIdentity(initial);
  if (!isBattlemageGpuName(initial.caps?.deviceName ?? '')) {
    return { settings: settingsFromState(initial.state as DeviceState), gpu };
  }
  if (!initial.caps?.controls?.vfCurve && !initial.caps?.vfCurveRange
    && !initial.state?.vfCurve && !initial.state?.vfCurveDefault
    && initial.caps?.controlStatus?.vfCurve?.state !== 'runtime-refused') {
    return { settings: settingsFromState(initial.state as DeviceState), gpu };
  }
  const page = currentPage();
  const pageNode = document.getElementById('page')?.firstElementChild;
  const contextIsCurrent = (): boolean => {
    const current = ctx.store.get();
    return current.deviceId === initial.deviceId && profileGpuIdentity(current).key === gpu.key
      && currentPage() === page && document.getElementById('page')?.firstElementChild === pageNode;
  };
  const range = initial.caps?.vfCurveRange;
  try {
    if (initial.deviceId === null) throw new Error('The GPU is unavailable.');
    let previousCustomPair: string | null = null;
    // One stale/ambiguous pair may precede the two consecutive custom reads
    // needed to prove a frequency-only or nonuniform-voltage edit is stable.
    for (let attempt = 0; attempt < 4; attempt += 1) {
      const state = await api.getCurrentSettings(initial.deviceId);
      if (!contextIsCurrent()) return null;
      if (hasScalarCoreOffsets(state)) return { settings: settingsFromState(state, true), gpu };
      if (!range) throw new Error('The GPU curve range is unavailable.');
      if (isValidNativeVfCurve(state.vfCurve, range) && isValidNativeVfCurve(state.vfCurveDefault, range)
        && state.vfCurve.length === state.vfCurveDefault.length) {
        if (isExactStockVfCurve(state.vfCurve, state.vfCurveDefault)) {
          return { settings: settingsFromState(state, true), gpu };
        }
        const voltageDeltas = state.vfCurve.map((point, index) => point.voltageV - state.vfCurveDefault![index].voltageV);
        const frequenciesMatchStock = state.vfCurve.every((point, index) => point.freqMhz === state.vfCurveDefault![index].freqMhz);
        // A uniform voltage translation that is not also a matching STOCK
        // shape remains ambiguous. A frequency edit or nonuniform voltage
        // edit is an actual curve change and still needs two identical fresh
        // pairs before we save it.
        const uniformVoltageShift = voltageDeltas.every((delta) => Math.abs(delta - voltageDeltas[0]) < 1e-6);
        if (!frequenciesMatchStock || !uniformVoltageShift) {
          const pair = JSON.stringify([state.vfCurve, state.vfCurveDefault]);
          if (pair === previousCustomPair) return { settings: settingsFromState(state, true), gpu };
          previousCustomPair = pair;
          continue;
        }
      }
      previousCustomPair = null;
    }
    throw new Error('The LIVE and STOCK voltage grids could not be read together. A uniform voltage shift is ambiguous; per-point edits require two stable readings. Refresh the curve and try saving again.');
  } catch (error) {
    if (contextIsCurrent()) toast('error', 'Profile save failed', error instanceof Error ? error.message : String(error));
    return null;
  }
}

/**
 * Profile settings are canonical driver values, but a profile can be shown
 * while a different GPU is focused. Prefer the saved GPU family when the
 * current caps would otherwise give a different unit vocabulary. This keeps
 * a B580 profile's percent-shaped driver values from being summarized with
 * the focused A770's W/V/C ranges (and the reverse).
 */
function profileSummaryRange(key: string, caps: Capabilities | null, profileDeviceName: string): RangeInfo | null {
  const range = caps?.ranges[key] ?? null;
  const battlemage = isBattlemageGpuName(profileDeviceName);
  const alchemist = isAlchemistGpuName(profileDeviceName);
  const canonicalUnit = key === 'gpuVoltOffsetV' || key === 'vramVoltOffsetV'
    ? 'V'
    : key === 'powerLimitW' ? 'W'
      : key === 'tempLimitC' ? 'C' : null;

  if (battlemage && key === 'vramFreqOffsetGts') {
    return range ? { ...range, units: 'MHz' } : { min: 0, max: 0, step: 1, default: 0, units: 'MHz' };
  }
  if (battlemage && (canonicalUnit || key === 'powerLimitW')) {
    return range ? { ...range, units: '%' } : { min: 0, max: 0, step: 1, default: 0, units: '%' };
  }
  if (alchemist && canonicalUnit) {
    return range ? { ...range, units: canonicalUnit } : { min: 0, max: 0, step: 1, default: 0, units: canonicalUnit };
  }
  return range;
}

export function settingsSummary(settings: Settings, caps: Capabilities | null, profileDeviceName = caps?.deviceName ?? ''): string[] {
  const out: string[] = [];
  const summarizedSettings = isBattlemageGpuName(profileDeviceName)
    ? repairLegacyScalarProfile(settings)
    : settings;
  for (const [key, value] of Object.entries(summarizedSettings)) {
    if (typeof value !== 'number') continue;
    const compactSigned = (number: number, suffix: string): string => `${number >= 0 ? '+' : ''}${number}${suffix}`;
    const range = profileSummaryRange(key, caps, profileDeviceName);
    const display = range ? controlDisplay(key, range, profileDeviceName) : null;
    const displayValue = display ? display.toDisplay(value) : value;
    if (key === 'powerLimitW') {
      out.push(`${Math.round(displayValue)}W`);
    }
    else if (key === 'gpuVoltOffsetV' || key === 'vramVoltOffsetV') {
      const voltage = display?.units === 'V' ? displayValue * 1000 : displayValue;
      out.push(compactSigned(Math.round(voltage), 'mV'));
    }
    else if (key === 'gpuFreqOffsetMhz') out.push(compactSigned(Math.round(displayValue), display?.units ?? 'MHz'));
    else if (key === 'vramFreqOffsetGts') {
      if (display?.units === 'MHz') out.push(`${Math.round(displayValue)}MHz`);
      else out.push(compactSigned(Math.round(displayValue * 10) / 10, display?.units ?? 'GTS'));
    }
    else if (key === 'tempLimitC') out.push(`TL: ${Math.round(displayValue)}°C`);
    else if (key === 'fixedFanPct') out.push(`Fan ${Math.round(value)}%`);
    else {
      const units = caps?.ranges[key]?.units ?? '';
      out.push(`${CONTROL_LABELS[key] ?? key} ${formatValue(value, units)}`);
    }
  }
  if (summarizedSettings.fanCurve) out.push('Fan Curve');
  else if (summarizedSettings.fanMode && summarizedSettings.fanMode !== 'auto') out.push(`Fan ${summarizedSettings.fanMode}`);
  if (Array.isArray(summarizedSettings.vfCurve) && summarizedSettings.vfCurve.length >= 2) out.push('VF Curve');
  return out;
}

/** Keep a saved profile's fan payload compatible with the focused physical
 * adapter. Scalar tuning values remain loadable when only the fan surface is
 * unsupported or exposes a different set of modes. */

function artworkTile(artwork: string | undefined, label: string, className = ''): HTMLElement {
  const isDataArtwork = isDataImage(artwork, MAX_GAME_ARTWORK_DATA_LENGTH);
  const safeKey = isDataArtwork || isSafeArtworkKey(artwork) ? artwork : fallbackArtworkKey(label);
  return el('span', {
    class: `profile-artwork profile-artwork-tone-${artworkTone(safeKey)}${isDataArtwork ? ' has-artwork' : ''}${className ? ` ${className}` : ''}`,
    dataset: { artwork: safeKey },
  }, [
    el('img', { src: isDataArtwork ? artwork : GAME_ARTWORK_FALLBACK_SRC, alt: '', 'aria-hidden': 'true' }),
    el('span', { class: 'profile-artwork-initials', text: artworkInitials(label) }),
  ]);
}

function gameBannerTile(banner: string | undefined, artwork: string | undefined, label: string, className = ''): HTMLElement {
  const model = gameArtworkModel(banner, artwork, label);
  return el('span', {
    class: `profile-artwork profile-artwork-tone-${model.tone}${model.hasArtwork ? ' has-artwork' : ''}${className ? ` ${className}` : ''}`,
    dataset: { hasBanner: model.hasBanner ? 'true' : 'false' },
  }, [
    el('img', { src: model.src, alt: '', 'aria-hidden': 'true', decoding: 'async' }),
    el('span', { class: 'profile-artwork-initials', text: model.initials }),
  ]);
}

// ---------------------------------------------------------------------------
// Minimal prompt/confirm modals (same modal-root as the waiver dialog)
// ---------------------------------------------------------------------------


function promptModal(title: string, initial: string): Promise<string | null> {
  return new Promise((resolve) => {
    const root = modalRootEl();
    clear(root);
    const close = (value: string | null) => {
      clear(root);
      resolve(value);
    };
    const input = el('input', { type: 'text', class: 'modal-input', value: initial, placeholder: 'Profile name' }) as HTMLInputElement;
    const save = el('button', {
      class: 'btn btn-primary',
      text: 'Save',
      onClick: () => close(input.value.trim() || null),
    });
    input.addEventListener('keydown', (ev: KeyboardEvent) => {
      if (ev.key === 'Enter') save.click();
      if (ev.key === 'Escape') close(null);
    });
    root.append(el('div', { class: 'modal-overlay' }, [
      el('div', { class: 'modal', role: 'dialog', 'aria-modal': 'true' }, [
        el('h2', { class: 'modal-title', text: title }),
        el('div', { class: 'modal-body' }, [input]),
        el('div', { class: 'modal-actions' }, [
          el('button', { class: 'btn btn-ghost', text: 'Cancel', onClick: () => close(null) }),
          save,
        ]),
      ]),
    ]));
    input.focus();
    input.select();
  });
}

// M4-H (B): the prompt modal is exported for the Tuning page's "Save as
// Profile" card (prefilled with the applied profile's name on override).
export { promptModal };

function confirmModal(title: string, text: string): Promise<boolean> {
  return showConfirmModal({
    title,
    body: text,
    confirmLabel: 'Delete',
    confirmClass: 'btn btn-danger',
  });
}

// ---------------------------------------------------------------------------
// Page
// ---------------------------------------------------------------------------

// Each visit gets a generation. leave() (called by the router before every
// navigation, including a same-page re-render) and a newer render invalidate
// it, so a boot-time mount that resolves after the router replaced the tree
// cannot write into the detached DOM. The guard's retry keeps the SAME visit:
// a still-active post-await render is accepted, not dropped.
let profilesVisit = 0;
// The guard's store subscription, released on the next render/leave so a
// stuck page never keeps a listener alive.
let releaseProfilesGuard: (() => void) | null = null;

export const profilesPage: Page = {
  id: 'profiles',

  render(container: HTMLElement, ctx: PageContext) {
    releaseProfilesGuard?.();
    releaseProfilesGuard = null;
    clear(container);
    const visit = ++profilesVisit;
    container.append(
      pageHero({
        kicker: 'PROFILE CONTROL',
        title: 'Profiles',
        subtitle: 'Save and load named tuning presets. Loading applies the profile immediately; the active profile can start at boot.',
        subtitleId: 'profiles-subtitle',
        heroClass: 'arc-page-hero profiles-page-hero',
        sideClass: 'arc-page-hero-side',
        side: [
          el('span', { class: 'arc-hero-label', text: 'PROFILE LIBRARY' }),
          el('span', { class: 'arc-hero-value', text: 'Tuning and game presets' }),
        ],
      }),
      el('div', { id: 'profiles-root', class: 'profiles-root' }, [el('p', { class: 'page-subtitle', text: 'Loading profiles…' })]),
    );
    void mount(ctx, container, visit);
  },

  leave() {
    // Invalidate every in-flight continuation and the guard subscription.
    ++profilesVisit;
    releaseProfilesGuard?.();
    releaseProfilesGuard = null;
  },
};

/** Merge one Game Profile GPU assignment without treating null as missing.
 * Selecting Normal intentionally clears tuningProfileId, while an omitted
 * field means that only another part of the assignment is being edited. */
export function mergeGameGpuSettings(current: GameGpuProfile, patch: Partial<GameGpuProfile>): Pick<GameGpuProfile, 'enabled' | 'tuningProfileId' | 'graphics'> {
  return {
    enabled: patch.enabled !== undefined ? patch.enabled : current.enabled,
    tuningProfileId: patch.tuningProfileId !== undefined ? patch.tuningProfileId : current.tuningProfileId,
    graphics: patch.graphics ? { ...(current.graphics ?? {}), ...patch.graphics } : (current.graphics ?? {}),
  };
}

/** Game Profile targets must be uniquely addressable writable physical GPUs. */
export function gameProfileTargetDevices(devices: DeviceInfo[]): DeviceInfo[] {
  return (Array.isArray(devices) ? devices : []).filter((device) => device.synthetic !== true
    && device.backendKind !== 'os' && device.identityAmbiguous !== true
    && typeof device.deviceKey === 'string' && device.deviceKey.length > 0);
}

export function gameProfileTargetDevice(devices: DeviceInfo[], deviceKey: string | null): DeviceInfo | null {
  if (typeof deviceKey !== 'string' || deviceKey.length === 0) return null;
  const matches = gameProfileTargetDevices(devices).filter((device) => device.deviceKey === deviceKey);
  return matches.length === 1 ? matches[0] : null;
}

/**
 * The actionable replacement for the old passive "Device state not loaded
 * yet" sentence. It (a) subscribes to the store so a boot/refresh that lands
 * caps+state clears the guard immediately, and (b) offers a Retry that
 * performs a REAL caps/settings re-read for the focused device, reports the
 * failure reason when the read fails, and never clears valid state.
 */
function mountDeviceStateGuard(ctx: PageContext, container: HTMLElement, root: HTMLElement, visit: number): void {
  const alive = (): boolean => pageVisitIsAlive(visit, profilesVisit, container.isConnected);
  let busy = false;
  let failure: string | null = null;
  let released = false;

  const release = (): void => {
    if (released) return;
    released = true;
    unsubscribe();
    if (releaseProfilesGuard === release) releaseProfilesGuard = null;
  };

  const retry = async (): Promise<void> => {
    if (busy || !alive()) return;
    const live = ctx.store.get();
    if (profilesDeviceStateAvailable(live) && live.deviceId !== null) { paint(); return; }
    busy = true;
    failure = null;
    paint();
    const result = await loadProfilesDeviceState({
      store: ctx.store,
      getCapabilities: (deviceId) => api.getCapabilities(deviceId),
      getCurrentSettings: (deviceId) => api.getCurrentSettings(deviceId),
      visit,
      currentVisit: () => profilesVisit,
      containerConnected: () => container.isConnected,
    });
    if (!alive()) return;
    busy = false;
    // A loaded pair (or a pair the boot owner published while the read was in
    // flight) is painted by the store subscription / this repaint; a stale
    // read proves the page or the focused device moved on.
    if (result.status === 'loaded' || result.status === 'ready' || result.status === 'stale') { paint(); return; }
    failure = result.message;
    paint();
  };

  const paint = (): void => {
    if (!alive()) { release(); return; }
    const live = ctx.store.get();
    if (profilesDeviceStateAvailable(live) && live.deviceId !== null) {
      release();
      void mount(ctx, container, visit);
      return;
    }
    clear(root);
    const noGpu = live.noIntel === true;
    const title = noGpu ? 'No GPU available' : busy ? 'Loading device state…' : 'Device state not loaded yet';
    // A failed retry wins; otherwise surface a boot failure verbatim (the
    // boot owner returns early and leaves caps/state null), so the guard
    // explains WHY it cannot render instead of repeating "try again".
    const problem = failure ?? live.bootError ?? null;
    const body = problem
      ? problem
      : noGpu
        ? 'Arc Power could not find a selectable GPU on this machine.'
        : live.devices.length === 0
          ? 'Waiting for the GPU inventory before the profile cards can render.'
          : live.deviceId === null
            ? 'No GPU is focused yet. Retry once the GPU inventory has settled.'
            : 'The selected GPU\'s capabilities and settings are still loading.';
    root.append(el('section', { class: 'card profiles-device-guard', dataset: { profilesDeviceGuard: 'true' } }, [
      el('h2', { class: 'card-title', text: title }),
      el('p', { class: problem ? 'text-error profiles-device-guard-error' : 'card-note', role: 'status', text: body }),
      el('div', { class: 'profile-browser-actions' }, [
        el('button', {
          class: 'btn btn-primary btn-sm profiles-device-retry',
          text: busy ? 'Retrying…' : 'Retry',
          disabled: busy,
          onClick: () => void retry(),
        }),
      ]),
    ]));
  };

  // Only repaint for guard-relevant slots - telemetry ticks must not churn
  // (or steal focus from) the Retry button.
  const guardSlots: Array<keyof AppState> = ['caps', 'state', 'deviceId', 'devices', 'noIntel', 'bootError'];
  const unsubscribe = ctx.store.subscribe((changed) => {
    if (released) return;
    if (!alive()) { release(); return; }
    if (busy) return;
    if (!guardSlots.some((key) => changed.has(key))) return;
    paint();
  });
  releaseProfilesGuard = release;
  paint();
}

async function mount(ctx: PageContext, container: HTMLElement, visit: number): Promise<void> {
  const root = container.querySelector('#profiles-root') as HTMLElement;
  const alive = (): boolean => pageVisitIsAlive(visit, profilesVisit, container.isConnected);
  if (!root) return;
  const s = ctx.store.get();
  const caps = s.caps;
  const state = s.state;
  // A render can land before the boot owner publishes the focused pair (a
  // direct #/profiles start or reload). Show an ACTIONABLE guard, keep it
  // subscribed to the store, and mount as soon as the pair arrives - never a
  // passive sentence that can never be retried.
  if (!caps || !state || s.deviceId === null) {
    mountDeviceStateGuard(ctx, container, root, visit);
    return;
  }

  let envelope: ProfilesEnvelope;
  let bootState: StartupGetState | null = null;
  let gameCatalog: GameCatalogEntry[] = gameCatalogSession.catalog;
  let gameSettings: GameSettingsRecord[] = gameCatalogSession.settings;
  let gameCatalogLoaded = gameCatalogSession.loaded;
  let gameCatalogLoading = Boolean(gameCatalogSession.loading || gameCatalogSession.scanLoading);
  let gameCatalogError: string | null = null;
  let gameProfileCapabilities: GameProfileCapabilities = { enduranceGaming: false, xeFg: false, xeFgOptions: [], sharpening: false };
  let gameCapabilityRequestGeneration = 0;
  let viewMode: 'oc' | 'game' = 'oc';
  let selectedGameExePath: string | null = null;
  let selectedGameDeviceKey: string | null = profileGpuIdentity(s).key;
  let startupWarning: string | null = null;
  let bootToggleInFlight = false;
  // One profile write at a time across the whole page; each row also owns a
  // local busy flag so a toggle can never run twice concurrently. The runner
  // releases this guard before its final repaint (a held guard would render
  // every switch disabled after the refresh).
  const profileWriteGuard: { inFlight: boolean } = { inFlight: false };
  let driverWarning: string | null = null;
  let showFilter = 'all';
  let sortMode = 'alphabetical';
  let cardMode: 'grid' | 'list' = 'grid';
  const profileSubtitle = container.querySelector<HTMLElement>('#profiles-subtitle');
  const updateProfileCopy = (): void => {
    if (!profileSubtitle) return;
    profileSubtitle.textContent = viewMode === 'game'
      ? 'Save and load named game presets. Enable a game profile only when that executable should override the selected GPU\'s graphics settings.'
      : 'Save and load named tuning presets. Each profile is tied to the GPU shown on its card and applies only to that GPU.';
  };
  try {
    // The optional per-game sidecar must never gate the legacy profile page.
    // Keep the independent profile/startup calls usable even when the
    // sidecar is corrupt, partially written, or from a newer schema.
    envelope = await api.profilesList();
    if (!alive()) return;
  } catch (err) {
    if (!alive()) return;
    clear(root);
    root.append(el('p', { class: 'text-error', text: `Could not load profiles: ${err instanceof Error ? err.message : String(err)}` }));
    return;
  }
  const deviceId = s.deviceId;
  const gpuIdentity = profileGpuIdentity(s);
  try { bootState = await api.startupGet(); }
  catch (err) { startupWarning = `Start-at-boot state unavailable: ${err instanceof Error ? err.message : String(err)}`; }
  try {
    const monitor = await api.driverMonitorCheck();
    if (monitor.changes.length > 0) driverWarning = `${monitor.changes.length} physical GPU driver change${monitor.changes.length === 1 ? '' : 's'} detected.`;
  } catch { /* driver monitoring is best effort and must not gate profiles */ }

  let transferBusy: 'export' | 'import' | null = null;
  let transferStatusText: string | null = null;

  const transferModeNow = (): 'native' | 'mock' => profileTransferMode({
    backend: ctx.store.get().health?.backend ?? null,
    hasExportFile: typeof api.profilesExportFile === 'function',
    hasImportFile: typeof api.profilesImportFile === 'function',
  });

  const paintTransferButtons = (busy: 'export' | 'import' | null): void => {
    const state = profileTransferButtonState(busy);
    const apply = (selector: string, button: ProfileTransferButtonView): void => {
      const node = root.querySelector(selector);
      if (!(node instanceof HTMLButtonElement)) return;
      node.textContent = button.label;
      node.classList.toggle('is-busy', button.busy);
      if (button.ariaDisabled) node.setAttribute('aria-disabled', 'true');
      else node.removeAttribute('aria-disabled');
    };
    apply('.profile-export', state.exportButton);
    apply('.profile-import', state.importButton);
  };

  const focusTransferTrigger = (action: 'export' | 'import'): void => {
    const node = root.querySelector(action === 'export' ? '.profile-export' : '.profile-import');
    if (!(node instanceof HTMLElement)) return;
    node.focus();
  };

  const announceTransfer = (outcome: ProfileTransferOutcome): void => {
    const status = root.querySelector('.profile-transfer-status');
    if (status instanceof HTMLElement) status.textContent = outcome.statusText ?? '';
    if (outcome.kind === 'reject' && outcome.toast) {
      toast('error', outcome.toast.title, outcome.toast.message);
    } else if (outcome.toast) {
      toast(outcome.toast.kind, outcome.toast.title, outcome.toast.message);
    }
    focusTransferTrigger(outcome.focus);
  };

  const beginTransfer = (action: 'export' | 'import'): void => {
    transferBusy = action;
    transferStatusText = null;
    const status = root.querySelector('.profile-transfer-status');
    if (status instanceof HTMLElement) status.textContent = '';
    paintTransferButtons(action);
  };

  const transferErrorMessage = (err: unknown): string => err instanceof Error ? err.message : String(err);

  const exportProfiles = async (): Promise<void> => {
    if (transferBusy) return;
    if (transferModeNow() === 'mock') {
      const notice = profileTransferMockToast('export');
      toast(notice.kind, notice.title, notice.message);
      return;
    }
    beginTransfer('export');
    try {
      const reply = await api.profilesExportFile();
      if (!alive()) {
        transferBusy = null;
        return;
      }
      const outcome = profileTransferExportOutcome(reply);
      transferBusy = null;
      transferStatusText = outcome.statusText;
      paintTransferButtons(null);
      announceTransfer(outcome);
    } catch (err) {
      if (!alive()) {
        transferBusy = null;
        return;
      }
      transferBusy = null;
      const outcome = profileTransferRejection('export', transferErrorMessage(err));
      transferStatusText = outcome.statusText;
      paintTransferButtons(null);
      announceTransfer(outcome);
    }
  };

  const importProfiles = async (): Promise<void> => {
    if (transferBusy) return;
    if (transferModeNow() === 'mock') {
      const notice = profileTransferMockToast('import');
      toast(notice.kind, notice.title, notice.message);
      return;
    }
    beginTransfer('import');
    try {
      const reply = await api.profilesImportFile();
      if (!alive()) {
        transferBusy = null;
        return;
      }
      const outcome = profileTransferImportOutcome(reply);
      transferBusy = null;
      transferStatusText = outcome.statusText;
      if (outcome.refresh && reply.canceled === false) {
        envelope = { profiles: reply.profiles, settings: reply.settings };
        renderList();
      } else {
        paintTransferButtons(null);
      }
      announceTransfer(outcome);
    } catch (err) {
      if (!alive()) {
        transferBusy = null;
        return;
      }
      transferBusy = null;
      const outcome = profileTransferRejection('import', transferErrorMessage(err));
      transferStatusText = outcome.statusText;
      paintTransferButtons(null);
      announceTransfer(outcome);
    }
  };

  // R11: shared segmented helper, bespoke classes preserved. Same-value
  // clicks keep firing (fireOnSameValue) because both hand-rolled handlers
  // re-rendered on an already-active click (Tuning Profile clears the game
  // selection + re-lists; Game Profile re-opens the catalog/detail).
  const modeToggle = (): HTMLElement => createSegmentedControl<'oc' | 'game'>({
    value: viewMode,
    ariaLabel: 'Profiles view',
    rootClass: 'profiles-mode-toggle',
    buttonClass: 'profile-mode-btn',
    datasetName: 'viewMode',
    noLabelSpan: true,
    noButtonAriaLabel: true,
    noButtonTitle: true,
    fireOnSameValue: true,
    options: [
      { value: 'oc', label: 'Tuning Profile' },
      { value: 'game', label: 'Game Profile' },
    ],
    onChange: (mode) => {
      if (mode === 'oc') {
        viewMode = 'oc';
        selectedGameExePath = null;
        updateProfileCopy();
        renderList();
      } else {
        openGameView();
      }
    },
  }).element;

  const syncGameCatalogSession = (): void => {
    gameCatalog = gameCatalogSession.catalog;
    gameSettings = gameCatalogSession.settings;
    gameCatalogLoaded = gameCatalogSession.loaded;
  };

  const loadGameCatalog = async (): Promise<void> => {
    gameCatalogLoading = true;
    try {
      await loadGameCatalogSession();
      syncGameCatalogSession();
    } finally {
      gameCatalogLoading = false;
    }
  };

  const refreshGameCatalog = (scan: boolean, quiet = false): Promise<void> => {
    gameCatalogError = null;
    gameCatalogLoading = true;
    return refreshGameCatalogSession(scan).then(() => {
      syncGameCatalogSession();
    }).catch((err) => {
      gameCatalogError = err instanceof Error ? err.message : String(err);
      if (!quiet) toast('error', 'Game catalog unavailable', gameCatalogError);
      throw err;
    }).finally(() => {
      gameCatalogLoading = false;
    });
  };

  const gameDevices = (): DeviceInfo[] => {
    return gameProfileTargetDevices(s.devices);
  };

  const gameDeviceFor = (deviceKey: string | null): DeviceInfo | null => {
    return gameProfileTargetDevice(gameDevices(), deviceKey);
  };

  const gameGpuLabel = (device: DeviceInfo): string => {
    const chip = chipLabelGpu(device.name) ?? device.name;
    return chip.match(/\b(?:A|B)\d{3,4}\b/i)?.[0] ?? chip;
  };

  const gameSettingFor = (exePath: string): GameSettingsRecord | null => gameSettings.find((item) => item.exePath === exePath) ?? null;

  const gameGpuSettingFor = (record: GameSettingsRecord | null, device: DeviceInfo): GameGpuProfile => {
    const key = device.deviceKey ?? null;
    const exact = record?.gpuProfiles?.find((profile) => (profile.deviceKey ?? null) === key);
    if (exact) return exact;
    const legacy = record?.gpuProfiles?.find((profile) => profile.deviceKey === null)
      ?? (record && !record.gpuProfiles ? {
        deviceKey: null,
        deviceName: null,
        enabled: record.enabled,
        tuningProfileId: record.tuningProfileId,
        graphics: record.graphics,
      } : null);
    if (legacy && device.id === deviceId) return { ...legacy, deviceKey: key, deviceName: device.name };
    return { deviceKey: key, deviceName: device.name, enabled: false, tuningProfileId: null, graphics: {} };
  };

  const gameProfileEnabled = (record: GameSettingsRecord | null): boolean => record?.gpuProfiles?.some((profile) => profile.enabled === true) || record?.enabled === true;

  // Installed Games flags stored profiles whose executable is an installer,
  // uninstaller, updater or redistributable. The association is retained; only
  // the non-game catalog projection was pruned, so naming it here keeps the
  // repair honest instead of silently forgetting the profile.
  const gameAttentionNotice = (): HTMLElement | null => {
    const attention = gameCatalogSession.attention;
    if (!attention.length) return null;
    const names = attention.slice(0, 3).map((item) => item.displayName || item.exePath).join(', ');
    const more = attention.length > 3 ? ` and ${attention.length - 3} more` : '';
    return el('p', {
      class: 'card-note profile-sidecar-warning game-catalog-attention',
      role: 'status',
      text: `${attention.length} saved game profile${attention.length === 1 ? '' : 's'} point${attention.length === 1 ? 's' : ''} at an installer, uninstaller, updater or redistributable instead of the game: ${names}${more}. Add the real game executable with "Manually Add Game".`,
    });
  };

  const renderGameCatalog = (): void => {
    const cards = gameCatalog.map((game) => {
      const settings = gameSettingFor(game.exePath);
      const status = gameProfileEnabled(settings) ? 'Game Profile enabled' : 'Game Profile off';
      const sessionLine = sessionCatalogLine(latestSessionForPath(gameSessionLatest, game.exePath));
      return el('button', { class: 'game-catalog-card', dataset: { exePath: game.exePath }, onclick: () => void openGameDetail(game) }, [
        gameBannerTile(game.banner, game.artwork, game.displayName, 'game-catalog-artwork'),
        el('span', { class: 'game-catalog-copy' }, [el('strong', { text: game.displayName }), el('small', { text: sessionLine ? `${status} · ${sessionLine}` : status })]),
      ]);
    });
    let gamesCollapsed = readCardCollapsed('profilesInstalledGames');
    const gamesBody = collapsibleSectionBody({
      id: 'profiles-games-collapse-body',
      className: `profile-browser-body collapsible-card-body${gamesCollapsed ? ' is-hidden' : ''}`,
      hidden: gamesCollapsed,
      children: [
        el('div', { class: 'profile-browser-actions' }, [
          el('button', { class: 'btn btn-primary btn-sm game-catalog-add', text: 'Manually Add Game', onclick: () => void addGameManually() }),
          el('button', { class: 'btn btn-ghost btn-sm game-catalog-scan', text: 'Scan for Games', onclick: () => void scanGameCatalog() }),
          el('button', { class: 'btn btn-ghost btn-sm game-catalog-refresh', text: 'Refresh', onclick: () => void scanGameCatalog() }),
        ]),
        gameCatalogError && !gameCatalog.length
          ? el('p', { class: 'text-error game-catalog-empty', text: gameCatalogError })
          : gameCatalog.length
            ? el('div', { class: 'game-catalog-grid' }, cards)
            : el('p', { class: 'card-note game-catalog-empty', text: gameCatalogLoading || gameCatalogSession.loading || gameCatalogSession.scanLoading ? 'Loading installed games…' : 'No installed games were found.' }),
      ],
    });
    const gamesToggle = collapsibleSectionToggleButton({
      name: 'Installed Games',
      controlsId: 'profiles-games-collapse-body',
      collapsed: gamesCollapsed,
      toggleClass: 'profile-browser-toggle',
      headingCopyClass: 'profile-browser-title',
      chevronClass: 'profile-browser-chevron',
      title: { text: 'Installed Games', className: 'card-title' },
      trailing: { text: 'Installed games remain here even when they are not running.', className: 'card-note' },
      onToggle: () => {
        gamesCollapsed = !gamesCollapsed;
        setCollapsibleSectionCollapsed(gamesBody, gamesToggle, 'Installed Games', gamesCollapsed, {
          mode: 'animated',
          animate: true,
          hiddenAtRest: true,
          persist: () => writeCardCollapsed('profilesInstalledGames', gamesCollapsed),
        });
      },
    });
    const gamesCountLoaded = gameCatalogLoaded && !gameCatalogLoading && !gameCatalogSession.loading && !gameCatalogSession.scanLoading;
    clear(root);
    root.append(modeToggle());
    const attentionNotice = gameAttentionNotice();
    if (attentionNotice) root.append(attentionNotice);
    root.append(el('section', { class: 'card profile-browser game-catalog-browser collapsible-card' }, [
      el('div', { class: 'profile-browser-head collapsible-section-heading collapsible-card-heading' }, [
        gamesToggle,
        gamesCountLoaded
          ? el('span', { class: 'arc-card-status profile-browser-count', text: `${gameCatalog.length} game${gameCatalog.length === 1 ? '' : 's'}` })
          : null,
      ]),
      gamesBody,
    ]));
  };

  const openGameDetail = async (game: GameCatalogEntry, requestedDeviceKey: string | null = selectedGameDeviceKey): Promise<void> => {
    selectedGameExePath = game.exePath;
    const targetDevice = gameDeviceFor(requestedDeviceKey);
    selectedGameDeviceKey = targetDevice?.deviceKey ?? requestedDeviceKey;
    if (!targetDevice) {
      renderGameDetail(game, null);
      return;
    }
    const requestGeneration = ++gameCapabilityRequestGeneration;
    gameProfileCapabilities = { enduranceGaming: false, xeFg: false, xeFgOptions: [], sharpening: false };
    try {
      const capabilityResult = await api.gameProfileCapabilities(targetDevice.id, game.exePath);
      if (requestGeneration !== gameCapabilityRequestGeneration || selectedGameExePath !== game.exePath) return;
      gameProfileCapabilities = capabilityResult;
    } catch { /* unsupported surface stays hidden */ }
    if (requestGeneration === gameCapabilityRequestGeneration && viewMode === 'game' && selectedGameExePath === game.exePath) renderGameDetail(game, targetDevice ?? gameDeviceFor(selectedGameDeviceKey));
  };

  const renderGameDetail = (game: GameCatalogEntry, targetDevice: DeviceInfo | null = gameDeviceFor(selectedGameDeviceKey)): void => {
    if (!targetDevice) {
      clear(root);
      root.append(modeToggle(), el('p', { class: 'page-subtitle', text: 'No writable GPU is available for GPU-specific Game Profile settings.' }));
      return;
    }
    const current = gameSettingFor(game.exePath);
    const gpuSettings = gameGpuSettingFor(current, targetDevice);
    const lastSession = latestSessionForPath(gameSessionLatest, game.exePath);
    const lastSessionSummary = lastSession ? formatSessionSummary(lastSession) : null;
    const targetKey = targetDevice.deviceKey ?? null;
    const availableProfiles = envelope.profiles.filter((profile) => !profile.deviceKey || profile.deviceKey === targetKey);
    const selectedTuningProfileId = gpuSettings.tuningProfileId && availableProfiles.some((profile) => profile.id === gpuSettings.tuningProfileId)
      ? gpuSettings.tuningProfileId
      : '';
    const tuning = buildDropdown(selectedTuningProfileId, [
      { value: '', label: `Normal (${gameGpuLabel(targetDevice)} active profile)` },
      ...availableProfiles.map((profile) => ({ value: profile.id, label: `${profile.name} · ${profileOwnerLabel(profile, targetDevice ? [targetDevice] : []).replace(/^GPU:\s*/, '')}` })),
    ], { className: 'profile-setting-control game-setting-control', ariaLabel: 'Overclock preset' });
    const graphics: GameProfileGraphics = gpuSettings.graphics ?? {};
    const endurance = buildDropdown(graphics.enduranceGaming ?? 'off', [
      { value: 'off', label: 'Off' },
      { value: 'on', label: 'On' },
    ], { className: 'profile-setting-control game-setting-control', ariaLabel: 'Endurance Gaming', disabled: !gameProfileCapabilities.enduranceGaming });
    const xeFgOptions = gameProfileCapabilities.xeFgOptions.length > 0 ? gameProfileCapabilities.xeFgOptions : ['app-choice'];
    const xeFgLabels: Record<string, string> = {
      'app-choice': 'Application Default',
      '2x': '2x Frame Generation',
      '3x': '3x Frame Generation',
      '4x': '4x Frame Generation',
    };
    const xeFg = buildDropdown(graphics.frameGenOverride ?? 'app-choice', xeFgOptions.map((option) => ({
      value: option,
      label: xeFgLabels[option] ?? option,
    })), { className: 'profile-setting-control game-setting-control', ariaLabel: 'XeFG multiplier' });
    const frame = buildDropdown(graphics.flipMode ?? 'application-default', [
      { value: 'application-default', label: 'Application Choice' },
      { value: 'vsync-on', label: 'VSync On' },
      { value: 'vsync-off', label: 'VSync Off' },
      { value: 'smooth-sync', label: 'Smooth Sync' },
      { value: 'speed-frame', label: 'Speed / Frame' },
      { value: 'smart-vsync', label: 'Smart VSync' },
    ], { className: 'profile-setting-control game-setting-control', ariaLabel: 'Frame Synchronization' });
    const fps = el('input', { class: 'profile-setting-check game-setting-control', type: 'checkbox', checked: graphics.frameLimit?.enabled === true }) as HTMLInputElement;
    const fpsValue = el('input', { class: 'profile-setting-number game-setting-control', type: 'number', min: 1, max: 1000, value: graphics.frameLimit?.value ?? 60 }) as HTMLInputElement;
    const latency = buildDropdown(graphics.lowLatency ?? 'off', [
      { value: 'off', label: 'Off' },
      { value: 'on', label: 'On' },
      { value: 'on-boost', label: 'On + Boost' },
    ], { className: 'profile-setting-control game-setting-control', ariaLabel: 'Low Latency Mode' });
    const save = (patch: Partial<GameGpuProfile>): void => { void onGameSettingsSave(game, targetDevice, patch); };
    const gpuSwitch = el('div', { class: 'game-profile-gpu-switch', role: 'tablist', 'aria-label': 'Game Profile GPU' }, gameDevices().map((device) => el('button', {
      class: `btn btn-ghost btn-sm${(device.deviceKey ?? null) === targetKey ? ' active' : ''}`,
      text: gameGpuLabel(device),
      title: device.name,
      role: 'tab',
      'aria-selected': (device.deviceKey ?? null) === targetKey ? 'true' : 'false',
      onclick: () => void openGameDetail(game, device.deviceKey ?? null),
    })));
    const detail = el('div', { class: 'profile-detail game-profile-detail' }, [
        el('div', { class: 'profile-detail-head game-profile-detail-head' }, [
          el('button', { class: 'btn btn-ghost btn-sm game-profile-back', text: 'Back to catalog', onclick: () => { selectedGameExePath = null; renderGameCatalog(); } }),
          el('div', { class: 'game-profile-title' }, [el('span', { class: 'profile-breadcrumb-sep', text: '›' }), el('h2', { class: 'card-title', text: game.displayName })]),
        ]),
      el('div', { class: 'profile-app-badge' }, [artworkTile(game.artwork, game.displayName, 'profile-artwork-small'), el('span', { text: `${game.displayName}  ·  ${game.exePath}` })]),
      el('section', { class: 'card game-profile-target-card' }, [el('div', { class: 'game-profile-target-copy' }, [el('strong', { text: 'GPU target' }), el('small', { text: targetDevice.name })]), gpuSwitch]),
      lastSessionSummary
        ? el('section', { class: 'profile-settings-section game-igs-settings' }, [
          el('h3', { class: 'profile-section-title', text: 'Last session' }),
          settingRow(lastSessionSummary.durationIsFocusOnly ? 'Duration (focused)' : 'Duration', lastSessionSummary.durationIsFocusOnly ? 'Focused time from a session recorded before process-lifetime tracking.' : 'Process lifetime of the most recent completed session for this executable.', el('span', { class: 'profile-inline-control', text: lastSessionSummary.duration })),
          ...(lastSessionSummary.focus !== null ? [settingRow('In focus', 'Time the game owned the foreground during that session.', el('span', { class: 'profile-inline-control', text: lastSessionSummary.focus }))] : []),
          settingRow('Frame rate', 'Average and sampled minimum/maximum FPS while the game was in focus.', el('span', { class: 'profile-inline-control', text: lastSessionSummary.fps })),
          ...(lastSessionSummary.low ? [settingRow('1% low', 'Sampled 1% low frame rate.', el('span', { class: 'profile-inline-control', text: lastSessionSummary.low }))] : []),
          settingRow('GPU temperature', 'Average sampled temperature.', el('span', { class: 'profile-inline-control', text: lastSessionSummary.temperature })),
          settingRow('Power', 'Average sampled board power.', el('span', { class: 'profile-inline-control', text: lastSessionSummary.power })),
          settingRow('VRAM', 'Peak VRAM use against the device total.', el('span', { class: 'profile-inline-control', text: lastSessionSummary.vram })),
        ])
        : el('section', { class: 'profile-settings-section game-igs-settings' }, [
          el('h3', { class: 'profile-section-title', text: 'Last session' }),
          el('p', { class: 'card-note', text: 'No completed sessions recorded for this game yet.' }),
        ]),
      el('section', { class: 'card profile-use-card' }, [el('label', { class: 'profile-use-toggle' }, [el('input', { class: 'game-use-profile', type: 'checkbox', checked: gpuSettings.enabled === true, onchange: (ev: Event) => save({ enabled: (ev.target as HTMLInputElement).checked }) }), el('span', { text: `Use Profile for ${gameGpuLabel(targetDevice)}` })]), el('span', { class: 'card-note', text: 'This assignment affects only the selected GPU. Other GPU assignments remain independent.' })]),
      el('section', { class: 'profile-settings-section game-igs-settings' }, [
        el('h3', { class: 'profile-section-title', text: 'Tuning Profile' }),
        settingRow('Overclock preset', `Applied to ${gameGpuLabel(targetDevice)} while this game is running, then restored to that GPU's active normal profile.`, tuning),
      ]),
      ...(gameProfileCapabilities.enduranceGaming ? [el('section', { class: 'profile-settings-section game-igs-settings' }, [
        el('h3', { class: 'profile-section-title', text: 'General' }),
        settingRow('Endurance Gaming', 'Extend gameplay on battery with platform and frame rate tuning for supported games.', endurance),
      ])] : []),
      el('section', { class: 'profile-settings-section game-igs-settings' }, [
        el('h3', { class: 'profile-section-title', text: 'Frame Delivery' }),
        ...(gameProfileCapabilities.xeFg ? [settingRow('XeFG multiplier', 'Per-game frame-generation multiplier.', xeFg)] : []),
        settingRow('Frame Synchronization', 'Sets the method used for vertically syncing the rendered image to the display.', frame),
        settingRow('FPS Limiter', 'Uses RTSS when available and the Intel driver limiter otherwise.', el('span', { class: 'profile-inline-control' }, [fps, fpsValue])),
        settingRow('Low Latency Mode', 'Improves the responsiveness between user input and graphics rendering for a better gaming experience.', latency),
      ]),
      el('p', { class: 'profile-capability-note', text: `When Use Profile is enabled for ${gameGpuLabel(targetDevice)}, its tuning preset and driver Graphics values apply to that GPU. Arc Image Sharpening and Arc Super Resolution are configured globally in Graphics and started with Scale.` }),
    ]);
    tuning.addEventListener('change', () => save({ tuningProfileId: tuning.value || null }));
    endurance.addEventListener('change', () => save({ graphics: { enduranceGaming: endurance.value as 'off' | 'on' } }));
    xeFg.addEventListener('change', () => { if (gameProfileCapabilities.xeFg) save({ graphics: { frameGenOverride: xeFg.value as FrameGenOverride } }); });
    frame.addEventListener('change', () => save({ graphics: { flipMode: frame.value as FlipMode } }));
    latency.addEventListener('change', () => save({ graphics: { lowLatency: latency.value as LowLatency } }));
    fps.addEventListener('change', () => save({ graphics: { frameLimit: { enabled: fps.checked, value: Number(fpsValue.value) || 60 } } }));
    fpsValue.addEventListener('change', () => save({ graphics: { frameLimit: { enabled: fps.checked, value: Number(fpsValue.value) || 60 } } }));
    clear(root); root.append(modeToggle(), detail);
  };

  const scanGameCatalog = async (): Promise<void> => {
    try {
      await refreshGameCatalog(true);
      if (viewMode === 'game') renderGameCatalog();
    } catch {
      if (viewMode === 'game') renderGameCatalog();
    }
  };

  const addGameManually = async (): Promise<void> => {
    try {
      const result = await api.gameCatalogAdd();
      if (result.canceled) return;
      gameCatalogSession.catalog = Array.isArray(result.catalog) ? result.catalog : gameCatalogSession.catalog;
      gameCatalogSession.settings = Array.isArray(result.settings) ? result.settings : gameCatalogSession.settings;
      gameCatalogSession.loaded = true;
      syncGameCatalogSession();
      toast('success', 'Game added', 'The executable was added to Game Profiles and will survive future scans.');
      if (viewMode === 'game') renderGameCatalog();
    } catch (err) {
      toast('error', 'Game could not be added', err instanceof Error ? err.message : String(err));
    }
  };

  const openGameView = (): void => {
    viewMode = 'game';
    updateProfileCopy();
    renderGameCatalog();
    if (selectedGameExePath) {
      const selected = gameCatalog.find((item) => item.exePath === selectedGameExePath);
      if (selected) { void openGameDetail(selected); return; }
      selectedGameExePath = null;
    }
    if (!gameCatalogLoaded) {
      void loadGameCatalog().then(() => {
        if (viewMode !== 'game') return;
        if (selectedGameExePath) {
          const selected = gameCatalog.find((item) => item.exePath === selectedGameExePath);
          if (selected) { void openGameDetail(selected); return; }
        }
        renderGameCatalog();
      }).catch(() => { if (viewMode === 'game') renderGameCatalog(); });
    }
  };

  const refresh = async (): Promise<void> => {
    try {
      envelope = await api.profilesList();
    } catch { /* keep the last known list */ }
    try {
      bootState = await api.startupGet();
    } catch { /* keep the last known startup state */ }
    renderList();
  };

  const renderList = (): void => {
    if (!alive()) return;
    const activeProfiles = validActiveProfiles(envelope.settings, envelope.profiles);
    const activeRows = new Set<Profile>(activeProfiles);
    const waiverAccepted = caps.waiverAccepted === true;
    // Honest ocOnBoot state: the startup-get derivation is the truth
    // (applyOnBoot = the verified startup registration exists AND ocOnBoot is
    // on AND an active profile exists), settings.json the persisted intent -
    // a mismatch surfaces as a hint, never a lie.
    const applyOnBoot = bootState?.applyOnBoot === true;
    const bootMismatch = applyOnBoot !== (envelope.settings.ocOnBoot === true && activeProfiles.length > 0);
    // These are two independent toggles: Settings owns the Windows launch, this
    // card owns the profile apply that runs once Arc Power is up. The note names
    // the actual reason boot apply will not run instead of a bare "off".
    const bootCopy = bootApplyState({
      ocOnBoot: envelope.settings.ocOnBoot === true,
      activeProfileNames: activeProfiles.map((profile) => profile.name),
      waiverAccepted,
      blocked: startupBlocked(bootState),
      applyOnBoot,
      // Only the process that owns the boot apply can perform it: an
      // unelevated packaged launch reports `none`, and a missing reply leaves
      // the elevation unknown so the copy never guesses.
      elevated: bootState?.bootApply ? bootState.bootApply.owner === 'native' : null,
    });
    const packagedStartup = ctx.store.get().buildKind === 'installed' || ctx.store.get().buildKind === 'portable';
    const startupTaskMissing = packagedStartup && bootState?.registration !== 'task';

    let bootCollapsed = readCardCollapsed('profilesStartAtBoot');
    const bootBody = collapsibleSectionBody({
      id: 'profiles-boot-collapse-body',
      className: `boot-card-body collapsible-card-body${bootCollapsed ? ' is-hidden' : ''}`,
      hidden: bootCollapsed,
      children: [
        el('div', { class: 'boot-row arc-setting-row' }, [
          el('label', { class: 'boot-toggle' }, [
            el('input', {
              type: 'checkbox',
              class: 'boot-checkbox',
              checked: applyOnBoot,
              disabled: !waiverAccepted || bootToggleInFlight,
              onchange: (ev: Event) => void onBootToggle((ev.target as HTMLInputElement).checked),
            }),
            el('span', { text: 'Apply the active profile when Arc Power starts' }),
          ]),
        ]),
        el('p', { class: `card-note boot-reason is-${bootCopy.reason}`, role: 'status', text: bootCopy.note }),
        startupTaskMissing && !startupBlocked(bootState)
          ? el('p', { class: 'card-note boot-hint', text: 'Packaged startup needs one-time administrator approval to launch Arc Power reliably at logon.' })
          : null,
        bootMismatch
          ? el('p', { class: 'card-note boot-hint', text: 'The startup registration and the saved settings disagree - the toggle reflects the registration.' })
          : null,
      ],
    });
    const bootToggle = collapsibleSectionToggleButton({
      name: 'Start at boot',
      controlsId: 'profiles-boot-collapse-body',
      collapsed: bootCollapsed,
      toggleClass: 'arc-boot-toggle',
      headingCopyClass: 'arc-card-copy',
      chevronClass: 'arc-boot-chevron',
      eyebrow: { text: 'PROFILE AUTOMATION', className: 'arc-section-kicker' },
      title: { text: 'Start at boot', className: 'card-title' },
      trailing: { text: 'Apply the active profile automatically when Arc Power starts. This is independent of Start with Windows, which only launches Arc Power.', className: 'arc-card-subtitle' },
      onToggle: () => {
        bootCollapsed = !bootCollapsed;
        setCollapsibleSectionCollapsed(bootBody, bootToggle, 'Start at boot', bootCollapsed, {
          mode: 'animated',
          animate: true,
          hiddenAtRest: true,
          persist: () => writeCardCollapsed('profilesStartAtBoot', bootCollapsed),
        });
      },
    });
    const bootCard = el('section', { class: 'card boot-card arc-surface-card collapsible-card' }, [
      el('div', { class: 'arc-card-heading arc-boot-heading collapsible-section-heading collapsible-card-heading' }, [
        bootToggle,
        el('span', { class: `arc-card-status${applyOnBoot ? ' is-active' : ''}`, text: applyOnBoot ? 'ENABLED' : 'DISABLED' }),
      ]),
      bootBody,
    ]);

    // Active state is per physical GPU, not per focused GPU. The focused GPU
    // still controls which card can be overwritten, but it must not decide
    // which already-loaded profile receives the blue active treatment.
    const filtered = envelope.profiles
      .filter((p) => showFilter === 'all' || activeRows.has(p));
    filtered.sort((a, b) => sortMode === 'recent' ? b.createdAt.localeCompare(a.createdAt) : a.name.localeCompare(b.name, undefined, { sensitivity: 'base' }));
    let listCollapsed = readCardCollapsed('profilesList');
    const listBody = collapsibleSectionBody({
      id: 'profiles-list-collapse-body',
      className: `profile-list-body collapsible-card-body${listCollapsed ? ' is-hidden' : ''}`,
      hidden: listCollapsed,
      children: [
        el('div', { class: 'profile-browser-toolbar', dataset: { transferMode: transferModeNow() } }, ((transferButtons) => [
          el('button', { class: 'btn btn-primary btn-sm profile-create', text: 'Add Profile +', onClick: () => void onCreate() }),
          el('button', {
            class: `btn btn-ghost btn-sm profile-export${transferButtons.exportButton.busy ? ' is-busy' : ''}`,
            type: 'button',
            text: transferButtons.exportButton.label,
            'aria-label': PROFILE_TRANSFER_EXPORT_ARIA,
            title: PROFILE_TRANSFER_EXPORT_TITLE,
            'aria-disabled': transferButtons.exportButton.ariaDisabled ? 'true' : undefined,
            onClick: () => void exportProfiles(),
          }),
          el('button', {
            class: `btn btn-ghost btn-sm profile-import${transferButtons.importButton.busy ? ' is-busy' : ''}`,
            type: 'button',
            text: transferButtons.importButton.label,
            'aria-label': PROFILE_TRANSFER_IMPORT_ARIA,
            title: PROFILE_TRANSFER_IMPORT_TITLE,
            'aria-disabled': transferButtons.importButton.ariaDisabled ? 'true' : undefined,
            onClick: () => void importProfiles(),
          }),
          el('label', { class: 'profile-filter-label', text: 'Show' }),
          buildDropdown(showFilter, [
            { value: 'all', label: 'All Profiles' },
            { value: 'active', label: 'Active' },
          ], { className: 'profile-filter', ariaLabel: 'Show profiles', onChange: (value) => { showFilter = value as typeof showFilter; renderList(); } }),
          el('label', { class: 'profile-filter-label', text: 'Sort' }),
          buildDropdown(sortMode, [
            { value: 'alphabetical', label: 'Alphabetically' },
            { value: 'recent', label: 'Recently created' },
          ], { className: 'profile-filter', ariaLabel: 'Sort profiles', onChange: (value) => { sortMode = value as typeof sortMode; renderList(); } }),
          el('div', { class: 'profile-view-toggle' }, [
            el('button', { class: `btn btn-ghost btn-sm${cardMode === 'grid' ? ' active' : ''}`, text: 'Grid', onclick: () => { cardMode = 'grid'; renderList(); } }),
            el('button', { class: `btn btn-ghost btn-sm${cardMode === 'list' ? ' active' : ''}`, text: 'List', onclick: () => { cardMode = 'list'; renderList(); } }),
          ]),
          el('span', {
            class: 'profile-transfer-status sr-only',
            role: 'status',
            'aria-live': 'polite',
            text: transferStatusText ?? '',
          }),
        ])(profileTransferButtonState(transferBusy))),
        filtered.length === 0
          ? el('p', { class: 'card-note profile-empty', text: envelope.profiles.length === 0 ? 'No profiles yet - add one to get started.' : 'No profiles match the current filter.' })
          : el('div', { class: `profile-list profile-cards ${cardMode === 'grid' ? 'profile-grid' : 'profile-list-mode'}` }, filtered.map((p) => profileRow(
            p,
            activeRows.has(p),
            gpuIdentity.key,
          ))),
      ],
    });
    const listToggle = collapsibleSectionToggleButton({
      name: 'Profiles',
      controlsId: 'profiles-list-collapse-body',
      collapsed: listCollapsed,
      toggleClass: 'profile-browser-toggle',
      headingCopyClass: 'profile-browser-title',
      chevronClass: 'profile-browser-chevron',
      title: { text: 'Profiles', className: 'card-title' },
      trailing: { text: 'Each profile shows the physical GPU it belongs to.', className: 'card-note' },
      onToggle: () => {
        listCollapsed = !listCollapsed;
        setCollapsibleSectionCollapsed(listBody, listToggle, 'Profiles', listCollapsed, {
          mode: 'animated',
          animate: true,
          hiddenAtRest: true,
          persist: () => writeCardCollapsed('profilesList', listCollapsed),
        });
      },
    });
    const listCard = el('section', { class: 'card profile-browser profile-list-card arc-surface-card collapsible-card' }, [
      el('div', { class: 'profile-browser-head collapsible-section-heading collapsible-card-heading' }, [
        listToggle,
      ]),
      listBody,
    ]);

    clear(root);
    if (startupWarning) root.append(el('p', { class: 'card-note profile-sidecar-warning', role: 'status', text: startupWarning }));
    if (driverWarning) root.append(el('p', { class: 'card-note profile-sidecar-warning', role: 'status', text: driverWarning }));
    root.append(modeToggle(), bootCard, listCard);
  };

  const openProfileEditor = async (profile: Profile, opener: HTMLButtonElement): Promise<void> => {
    const openedState = ctx.store.get();
    const ownerKey = profileGpuIdentity(openedState).key;
    const ownerDevice = gameProfileTargetDevice(gameProfileTargetDevices(openedState.devices), ownerKey);
    let unavailable = profileEditUnavailableReason(profile, ownerKey, openedState.deviceId, ownerDevice);
    const loadedCaps = openedState.caps;
    if (!unavailable && (!loadedCaps || (loadedCaps.deviceKey && loadedCaps.deviceKey !== profile.deviceKey))) {
      unavailable = 'Loaded capabilities do not match this profile owner; refresh the selected GPU before editing.';
    }
    if (unavailable || !loadedCaps || openedState.deviceId === null || !ownerDevice) {
      toast('warn', 'Profile cannot be edited', unavailable ?? 'The selected GPU capabilities are not loaded.');
      return;
    }

    // Only the saved profile row seeds the form. Live DeviceState is
    // intentionally never read here; editing is persistence-only.
    const expectedProfile = structuredClone(profile);
    const originalSettings = profile.settings && typeof profile.settings === 'object'
      ? structuredClone(profile.settings)
      : {};
    const settingsRecord = originalSettings as Record<string, unknown>;
    const originalKnown = Object.fromEntries(PROFILE_EDIT_SETTING_KEYS
      .filter((key) => Object.hasOwn(originalSettings, key))
      .map((key) => [key, (originalSettings as Record<string, unknown>)[key]])) as Settings;
    const root = modalRootEl();
    clear(root);
    const titleId = 'profile-editor-title-' + profile.id.replace(/[^a-zA-Z0-9_-]/g, '-');
    let cleanupEditorUi: (() => void) | null = null;
    const close = (restoreFocus = true): void => {
      cleanupEditorUi?.();
      cleanupEditorUi = null;
      clear(root);
      if (!restoreFocus) return;
      const refreshed = root.parentElement?.querySelector<HTMLElement>(
        '.profile-row[data-id="' + CSS.escape(profile.id) + '"] .profile-edit-button',
      );
      (refreshed ?? opener).focus();
    };

    // Stored values can predate today's min/max. Let the explicit draft
    // validator preserve unchanged values and reject invalid edits on submit.
    const form = el('form', { class: 'profile-editor-form', novalidate: true });
    const body = el('div', { class: 'profile-editor-body' });
    const errorText = el('p', { class: 'text-error profile-editor-error', role: 'alert', hidden: true });
    const setError = (message: string): void => {
      errorText.textContent = message;
      errorText.hidden = !message;
    };
    const field = (label: string, note: string, control: Node): HTMLElement => el('div', {
      class: 'profile-editor-field',
    }, [
      el('div', { class: 'profile-editor-field-copy' }, [
        el('strong', { text: label }),
        el('small', { text: note }),
      ]),
      control,
    ]);

    const scalarMeta: Array<{ key: string; label: string; units: string }> = [
      { key: 'powerLimitW', label: 'Power limit', units: 'W' },
      { key: 'gpuVoltOffsetV', label: 'GPU voltage offset', units: 'V' },
      { key: 'gpuFreqOffsetMhz', label: 'GPU frequency offset', units: 'MHz' },
      { key: 'tempLimitC', label: 'Temperature limit', units: 'C' },
      { key: 'vramFreqOffsetGts', label: 'VRAM frequency offset', units: 'GTS' },
      { key: 'vramVoltOffsetV', label: 'VRAM voltage offset', units: 'V' },
    ];
    const visibleScalars = new Set(profileEditVisibleScalarKeys(loadedCaps));
    type ScalarDraft = { value: number | null; touched: boolean };
    const scalarDrafts = new Map<string, ScalarDraft>();
    const formatScalarDisplay = (key: string, value: number): string => {
      const range = scalarSliderRange(loadedCaps, key);
      if (!range) return String(value);
      const display = controlDisplay(key, range, loadedCaps.deviceName);
      return formatValue(controlValueToDisplay(value, key, range, loadedCaps.deviceName), display.units, display.decimals);
    };
    const buildScalarRow = (key: string, label: string): { control: HTMLElement; field: HTMLElement } => {
      const range = scalarSliderRange(loadedCaps, key);
      if (!range) throw new Error('Missing range for ' + key);
      const stored = settingsRecord[key];
      const draft: ScalarDraft = {
        value: typeof stored === 'number' && Number.isFinite(stored) ? stored : null,
        touched: false,
      };
      scalarDrafts.set(key, draft);
      const displayRange = controlDisplayRange(key, range, loadedCaps.deviceName);
      const initialDisplay = draft.value === null
        ? ''
        : String(Number(controlValueToDisplay(draft.value, key, range, loadedCaps.deviceName).toFixed(controlDisplay(key, range, loadedCaps.deviceName).decimals)));
      const numberInput = createScalarNumberInput({
        key,
        caps: loadedCaps,
        value: draft.value ?? range.default,
        ariaLabel: label,
        anyStep: true,
        onCommit: (next) => {
          draft.value = next;
          draft.touched = true;
          numberInput.value = String(Number(controlValueToDisplay(next, key, range, loadedCaps.deviceName).toFixed(controlDisplay(key, range, loadedCaps.deviceName).decimals)));
          rangeInput.value = String(snapToRange(controlValueToDisplay(next, key, range, loadedCaps.deviceName), displayRange));
          unsetButton.disabled = false;
        },
      });
      numberInput.value = initialDisplay;
      const rangeInput = createScalarSliderRangeInput({
        key,
        caps: loadedCaps,
        value: draft.value ?? range.default,
        ariaLabel: label,
        onInput: (next) => {
          draft.value = next;
          draft.touched = true;
          numberInput.value = String(Number(controlValueToDisplay(next, key, range, loadedCaps.deviceName).toFixed(controlDisplay(key, range, loadedCaps.deviceName).decimals)));
          unsetButton.disabled = false;
        },
      });
      const unit = el('span', { class: 'oc-value-unit', text: scalarDisplayUnit(loadedCaps, key) });
      const unsetButton = el('button', {
        class: 'btn btn-ghost btn-sm',
        type: 'button',
        text: 'Unset',
        title: 'Remove this saved value',
        disabled: draft.value === null,
        onClick: () => {
          draft.value = null;
          draft.touched = true;
          numberInput.value = '';
          rangeInput.value = String(displayRange.default);
          unsetButton.disabled = true;
        },
      }) as HTMLButtonElement;
      const control = el('div', { class: 'profile-editor-control profile-editor-slider' }, [
        el('div', { class: 'oc-slider' }, [rangeInput]),
        el('div', { class: 'oc-value-field' }, [numberInput, unit]),
        unsetButton,
      ]);
      const storedNote = typeof stored === 'number'
        ? 'Saved value: ' + formatScalarDisplay(key, stored) + '.'
        : Object.hasOwn(settingsRecord, key)
          ? 'The saved value is malformed; move the slider to replace it.'
          : 'Not saved in this profile.';
      return {
        control,
        field: field(label, storedNote + ' Edit the slider to change it; Unset removes it.', control),
      };
    };

    const lockVisible = profileEditGpuLockVisible(loadedCaps);
    const savedLock = settingsRecord.gpuLock as { voltageV?: unknown; freqMhz?: unknown } | undefined;
    let lockDraft: { voltageV: number; freqMhz: number } | null = savedLock
      && typeof savedLock.voltageV === 'number' && typeof savedLock.freqMhz === 'number'
      ? { voltageV: savedLock.voltageV, freqMhz: savedLock.freqMhz }
      : null;
    let lockEnabled = lockDraft !== null;
    let lockVoltage!: HTMLInputElement;
    let lockFrequency!: HTMLInputElement;
    const lockGroup = el('div', { class: 'profile-editor-control profile-editor-lock' });
    if (lockVisible) {
      lockVoltage = el('input', {
        type: 'number',
        class: 'profile-editor-number',
        step: 0.001,
        min: loadedCaps.lockRange!.voltMin,
        max: loadedCaps.lockRange!.voltMax,
        value: lockDraft ? lockDraft.voltageV : '',
        disabled: !lockEnabled,
        'aria-label': 'GPU lock voltage in volts',
      }) as HTMLInputElement;
      lockFrequency = el('input', {
        type: 'number',
        class: 'profile-editor-number',
        step: 1,
        min: loadedCaps.lockRange!.freqMin,
        max: loadedCaps.lockRange!.freqMax,
        value: lockDraft ? lockDraft.freqMhz : '',
        disabled: !lockEnabled,
        'aria-label': 'GPU lock frequency in MHz',
      }) as HTMLInputElement;
      const lockCheck = el('input', {
        type: 'checkbox',
        checked: lockEnabled,
        'aria-label': 'Set GPU lock',
      }) as HTMLInputElement;
      lockCheck.addEventListener('change', () => {
        lockEnabled = lockCheck.checked;
        lockVoltage.disabled = !lockEnabled;
        lockFrequency.disabled = !lockEnabled;
      });
      lockGroup.append(el('label', { class: 'profile-editor-check-label' }, [lockCheck, el('span', { text: 'Set GPU lock' })]));
      lockGroup.append(lockVoltage, lockFrequency);
    }

    const fanSupported = loadedCaps.fan?.canControl === true;
    const fanModes = fanSupported ? effectiveFanModes(loadedCaps.fan) : [];
    const fanModeOptions = profileEditFanModeOptions(loadedCaps);
    const savedFanMode = settingsRecord.fanMode;
    const fanInvalidSaved = Object.hasOwn(settingsRecord, 'fanMode')
      && (typeof savedFanMode !== 'string' || !fanModes.includes(savedFanMode));
    let fanMode: FanMode | null = profileDraftFanMode(settingsRecord, fanModes) as FanMode | null;
    let fanPoints: Array<{ t: number; speedPct: number }> = Array.isArray(settingsRecord.fanCurve)
      ? structuredClone(settingsRecord.fanCurve as Array<{ t: number; speedPct: number }>)
      : [];
    let fanFixedPct = typeof settingsRecord.fixedFanPct === 'number' ? settingsRecord.fixedFanPct : 50;
    let fanTouched = false;
    let fanInvalidCleared = false;
    const fanBody = el('div', { class: 'profile-editor-fan' });
    if (fanSupported) {
      const maxPoints = loadedCaps.fan.maxCurvePoints > 0 ? loadedCaps.fan.maxCurvePoints : 10;
      const domain = curveDomain(fanPoints);
      const stage = el('div', { class: 'fan-stage profile-editor-fan-stage' });
      let selected = Math.max(0, fanPoints.length - 1);
      let fanEditingCleanup: (() => void) | null = null;
      let activeFanPlot: HTMLElement | null = null;
      const fanCaps = loadedCaps;
      // The shared dot interaction (components/fan-plot-interaction.ts):
      // dots layer, hover/click readout, drag vs click, editing lifecycle.
      // This adapter keeps only the profile-draft semantics: typed edits
      // replace the SVG + sync dots in place (updateFanPoint below), drag
      // moves mark the draft touched and rebuild the stage, and starting
      // an edit rebuilds the plot (startEditingRedraw).
      const interaction = createFanPlotInteraction({
        getPoints: () => fanPoints,
        setPoints: (points) => { fanPoints = points; },
        getSelectedIndex: () => selected,
        setSelectedIndex: (idx) => { selected = idx; },
        domain: () => domain,
        isConnected: () => fanBody.isConnected,
        // Profiles dismisses only when the click lands OUTSIDE a dot or
        // the readout popup itself (narrower than the fan editor's
        // layer-wide '.fan-dots' rule - preserved as-is).
        dismissSelector: '.fan-dot, .fan-dot-readout',
        connectedCheckFirst: true,
        guardZeroRect: true,
        dragClearsEditing: true,
        startEditingRedraw: () => redrawFan(),
        onEditPoint: (idx, _raw, input, field) => updateFanPoint(idx, field, input),
        onDragMove: () => { fanTouched = true; },
        dragRedraw: () => redrawFan(),
        registerEditingCleanup: (cleanup) => { fanEditingCleanup = cleanup; },
        inputAriaLabels: { speed: 'Fan speed percent', t: 'Fan temperature' },
      });
      const resetFanReadout = (): void => interaction.reset();
      cleanupEditorUi = resetFanReadout;
      function updateFanPoint(index: number, fieldName: 't' | 'speed', input: HTMLInputElement): void {
        if (input.value.trim() === '') return;
        const raw = Number(input.value);
        const point = fanPoints[index];
        if (!Number.isFinite(raw) || !point) return;
        const nextTemp = fieldName === 't'
          ? Math.min(domain.maxT, Math.max(domain.minT, raw))
          : point.t;
        const nextSpeed = fieldName === 'speed' ? raw : point.speedPct;
        fanTouched = true;
        fanPoints = movePoint(fanPoints, index, nextTemp, nextSpeed);
        selected = index;
        const updated = fanPoints[index];
        if (fieldName === 't') input.value = String(updated.t);
        else input.value = String(updated.speedPct);
        const svg = activeFanPlot?.querySelector('svg');
        svg?.replaceWith(fanCurvePlot(fanPoints, fanCaps.fan.maxRpm, true, domain));
        interaction.syncAllDots();
        if (interaction.isReadoutVisible()) interaction.showReadout(index, interaction.isEditing());
      }
      function redrawFan(): void {
        clear(stage);
        activeFanPlot = null;
        if (fanMode !== 'curve') return;
        const plot = el('div', { class: 'fan-plot' });
        activeFanPlot = plot;
        plot.append(fanCurvePlot(fanPoints, fanCaps.fan.maxRpm, true, domain));
        stage.append(plot, fanAxis());
        interaction.attach(plot, plot);
      }
      const modeRow = el('div', { class: 'chips fan-mode-toggle' });
      const renderModeRow = (): void => {
        clear(modeRow);
        for (const { mode, supported } of fanModeOptions) {
          modeRow.append(el('button', {
            class: 'chip chip-btn' + (fanMode === mode ? ' chip-active' : '') + (supported ? '' : ' chip-disabled'),
            type: 'button',
            text: mode === 'curve' ? 'Manual' : mode[0].toUpperCase() + mode.slice(1),
            disabled: !supported,
            title: supported ? undefined : 'Fixed speed is not supported on this GPU',
          onClick: () => {
            fanInvalidCleared = true;
            if (!supported) return;
            fanTouched = true;
            fanMode = mode as FanMode;
              resetFanReadout();
              renderModeRow();
              renderFanModeContent();
            },
          }));
        }
        modeRow.append(el('button', {
          class: 'chip chip-btn' + (fanMode === null ? ' chip-active' : ''),
          type: 'button',
          text: 'Unset',
          onClick: () => {
            fanInvalidCleared = true;
            fanTouched = true;
            fanMode = null;
            fanPoints = [];
            resetFanReadout();
            renderModeRow();
            renderFanModeContent();
          },
        }));
      };
      const modeContent = el('div', { class: 'profile-editor-fan-mode-content' });
      const renderFanModeContent = (): void => {
        clear(modeContent);
        resetFanReadout();
        if (fanInvalidSaved && !fanInvalidCleared) {
          modeContent.append(
            el('p', { class: 'card-note text-error', text: 'The saved fan mode is not supported by this GPU. Clear the saved fan controls to edit or leave them untouched.' }),
            el('button', {
              class: 'btn btn-ghost btn-sm',
              type: 'button',
              text: 'Clear saved fan controls',
              onClick: () => {
                fanTouched = true;
                fanMode = null;
                fanPoints = [];
                fanInvalidCleared = true;
                resetFanReadout();
                renderModeRow();
                renderFanModeContent();
              },
            }),
          );
        }
        if (fanMode === 'curve') {
          const syncPointActions = (addButton: HTMLButtonElement, removeButton: HTMLButtonElement): void => {
            addButton.disabled = fanPoints.length >= maxPoints;
            removeButton.disabled = fanPoints.length <= MIN_CURVE_POINTS;
          };
          const addButton = el('button', {
            class: 'btn btn-ghost btn-sm',
            type: 'button',
            text: 'Add point',
            disabled: fanPoints.length >= maxPoints,
            onClick: () => {
              resetFanReadout();
              if (fanPoints.length === 0) fanPoints = [{ t: 30, speedPct: 30 }, { t: 70, speedPct: 70 }];
              else {
                const next = addPointAtMidGap(fanPoints, maxPoints);
                if (!next) return;
                fanPoints = next;
              }
              fanTouched = true;
              selected = fanPoints.length - 1;
              syncPointActions(addButton, removeButton);
              redrawFan();
            },
          }) as HTMLButtonElement;
          const removeButton = el('button', {
            class: 'btn btn-ghost btn-sm',
            type: 'button',
            text: 'Remove point',
            disabled: fanPoints.length <= MIN_CURVE_POINTS,
            onClick: () => {
              resetFanReadout();
              fanPoints = removePoint(fanPoints, selected);
              fanTouched = true;
              selected = Math.max(0, Math.min(selected, fanPoints.length - 1));
              syncPointActions(addButton, removeButton);
              redrawFan();
            },
          }) as HTMLButtonElement;
          const presets = fanCurvePresets(maxPoints).map((preset) => el('button', {
            class: 'chip chip-btn',
            type: 'button',
            text: preset.id === 'driver' ? 'Intel Stock' : preset.name,
            onClick: () => {
              resetFanReadout();
              fanPoints = preset.points.map((point) => ({ ...point }));
              fanTouched = true;
              selected = fanPoints.length - 1;
              syncPointActions(addButton, removeButton);
              redrawFan();
            },
          }));
          modeContent.append(
            el('p', { class: 'card-note fan-curve-help', text: 'Hover a point to inspect it; click to edit fan speed or temperature. Drag points or use Add/Remove and presets.' }),
            stage,
            el('div', { class: 'fan-axis' }, [
              el('span', { text: `${domain.minT} °C` }),
              el('span', { class: 'fan-axis-mid', text: `${Math.round((domain.minT + domain.maxT) / 2)} °C` }),
              el('span', { text: `${domain.maxT} °C` }),
            ]),
            el('div', { class: 'fan-actions' }, [addButton, removeButton]),
            el('div', { class: 'chips fan-presets' }, presets),
          );
          redrawFan();
        } else if (fanMode === 'fixed' && fanModes.includes('fixed')) {
          const fixedValue = el('span', { class: 'oc-value', text: fanFixedPct + ' %' });
          const fixedRange = el('input', {
            type: 'range', min: 0, max: 100, step: 1, value: fanFixedPct,
            'aria-label': 'Fixed fan speed percent',
            oninput: (event: Event) => {
              fanFixedPct = Number((event.target as HTMLInputElement).value);
              fanTouched = true;
              fixedValue.textContent = fanFixedPct + ' %';
            },
          });
          modeContent.append(el('div', { class: 'fan-fixed-row' }, [fixedRange, fixedValue]));
        } else if (fanMode === 'fixed') {
          modeContent.append(el('p', { class: 'card-note fan-fixed-note', text: 'Fixed speed is not supported on this GPU.' }));
        } else if (fanMode === 'auto') {
          modeContent.append(el('p', { class: 'card-note', text: 'Auto mode leaves fan control to the driver.' }));
        } else {
          modeContent.append(el('p', { class: 'card-note', text: 'Fan settings are unset in this profile.' }));
        }
      };
      fanBody.append(modeRow);
      if (!fanModes.includes('fixed')) {
        fanBody.append(el('p', { class: 'card-note fan-fixed-note', text: 'Fixed speed is not supported on this GPU.' }));
      }
      fanBody.append(modeContent);
      renderModeRow();
      renderFanModeContent();
    }

    // Scalar fields are rendered in the same order Tuning uses, but only
    // when the loaded capabilities actually expose the control.
    for (const item of scalarMeta) {
      if (visibleScalars.has(item.key)) body.append(buildScalarRow(item.key, item.label).field);
    }
    if (lockVisible) {
      body.append(field('GPU lock', 'A non-zero lock requires zero core voltage and frequency offsets.', lockGroup));
    }
    if (fanSupported) {
      body.append(field('Fan control', 'Edits are saved to the profile only. Nothing is applied.', fanBody));
    }

    const note = el('p', {
      class: 'card-note profile-editor-safety-note',
      text: 'Save edits the stored profile only. Nothing is applied now; the Active switch or the next enabled boot apply will use the edited values.',
    });
    const actions = el('div', { class: 'modal-actions profile-editor-actions' });
    const cancelButton = el('button', { class: 'btn btn-ghost', type: 'button', text: 'Cancel' }) as HTMLButtonElement;
    const saveButton = el('button', { class: 'btn btn-primary', type: 'submit', text: 'Save changes' }) as HTMLButtonElement;
    cancelButton.addEventListener('click', () => close());
    actions.append(cancelButton, saveButton);
    form.append(errorText, body, note, actions);
    const dialog = el('div', {
      class: 'modal profile-editor-modal',
      role: 'dialog',
      'aria-modal': 'true',
      'aria-labelledby': titleId,
      tabindex: '-1',
    }, [
      el('h2', { class: 'modal-title', id: titleId, text: 'Edit ' + profile.name }),
      el('p', { class: 'modal-device', text: profileOwnerLabel(profile, openedState.devices) }),
      form,
    ]);
    root.append(el('div', { class: 'modal-overlay profile-editor-overlay' }, [dialog]));
    dialog.focus();

    dialog.addEventListener('keydown', (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        event.preventDefault();
        if (profileEditorShouldCloseOnEscape(saving)) close();
        return;
      }
      trapTabKey(dialog, event, { focusables: profileEditorTabbables(dialog) });
    });

    form.addEventListener('submit', (event: Event) => {
      event.preventDefault();
      setError('');
      const currentState = ctx.store.get();
      const currentKey = profileGpuIdentity(currentState).key;
      const currentDevice = gameProfileTargetDevice(gameProfileTargetDevices(currentState.devices), currentKey);
      if (currentState.deviceId !== openedState.deviceId || currentKey !== ownerKey
        || profileEditUnavailableReason(profile, currentKey, currentState.deviceId, currentDevice)
        || (currentState.caps?.deviceKey && currentState.caps.deviceKey !== ownerKey)) {
        setError('The selected GPU changed while this editor was open. Cancel and reopen the profile on its owning GPU.');
        return;
      }
      const candidate = { ...originalKnown } as Settings;
      const candidateRecord = candidate as Record<string, unknown>;
      for (const [key, draft] of scalarDrafts) {
        if (!draft.touched) continue;
        if (draft.value === null) delete candidateRecord[key];
        else candidateRecord[key] = draft.value;
      }
      if (lockVisible) {
        if (!lockEnabled) delete candidateRecord.gpuLock;
        else {
          if (!lockVoltage.value.trim() || !lockFrequency.value.trim()) {
            setError('Enter both GPU lock voltage and frequency, or turn the lock off.');
            return;
          }
          candidate.gpuLock = { voltageV: Number(lockVoltage.value), freqMhz: Number(lockFrequency.value) };
        }
      }
      const fanSettings = profileFanSettingsFromDraft({
        touched: fanSupported && (!fanInvalidSaved || fanInvalidCleared) && fanTouched,
        mode: fanMode,
        curve: fanPoints,
        fixedFanPct: fanFixedPct,
      });
      if (fanSettings) {
        for (const key of ['fanMode', 'fanCurve', 'fixedFanPct']) delete candidateRecord[key];
        Object.assign(candidateRecord, fanSettings);
      }

      const validation = validateProfileEditSettings(candidate, loadedCaps, originalKnown);
      if (!validation.ok) { setError(validation.error); return; }
      if (saving) return;
      saving = true;
      saveButton.disabled = true;
      cancelButton.disabled = true;
      void api.profilesUpdateSettings({
        id: expectedProfile.id,
        deviceKey: ownerKey!,
        expectedProfile,
        settings: candidate,
      }).then((result) => {
        if (result.status === 'conflict') {
          const messages = {
            'not-found': 'This profile was deleted while the editor was open. Your draft was not saved.',
            stale: 'This profile changed while the editor was open. Your draft was not saved; close and reopen to review the latest values.',
            'owner-mismatch': 'This profile is no longer bound to the selected GPU. Your draft was not saved.',
            ambiguous: 'More than one saved profile has this ID. Resolve the duplicate before editing.',
          };
          setError(messages[result.reason]);
          saveButton.disabled = false;
          cancelButton.disabled = false;
          saving = false;
          return;
        }
        envelope = { profiles: result.profiles, settings: result.settings };
        close(false);
        renderList();
        const refreshedButton = container.querySelector<HTMLElement>(
          '.profile-row[data-id="' + CSS.escape(profile.id) + '"] .profile-edit-button',
        );
        refreshedButton?.focus();
        toast('success', 'Profile updated', profile.name + ' was saved. The GPU was not changed.');
      }).catch((error) => {
        setError('Could not save profile: ' + (error instanceof Error ? error.message : String(error)));
        saveButton.disabled = false;
        cancelButton.disabled = false;
        saving = false;
      });
    });
    let saving = false;
  };

  const profileRow = (p: Profile, active: boolean, deviceKey: string | null): HTMLElement => {
    const usableOnCurrentGpu = profileMatchesGpu(p, deviceKey);
    const live = ctx.store.get();
    const gpuLabel = profileOwnerLabel(p, live.devices);
    const selectedKey = profileGpuIdentity(live).key;
    const selectedDevice = gameProfileTargetDevice(gameProfileTargetDevices(live.devices), selectedKey);
    let editReason = profileEditUnavailableReason(p, selectedKey, live.deviceId, selectedDevice);
    if (!editReason && live.caps?.deviceKey && live.caps.deviceKey !== p.deviceKey) {
      editReason = 'Loaded capabilities do not match this profile owner; refresh the selected GPU before editing.';
    }
    // The Load button is replaced by an Active switch scoped to the
    // PROFILE's adapter: activation replaces that GPU's mapping, deactivation
    // clears only it. Checked state always comes from the persisted envelope.
    const ambiguousId = envelope.profiles.filter((candidate) => candidate.id === p.id).length !== 1;
    const targetDevice = profileTargetDevice(live, p);
    const targetGpuKey = targetDevice?.deviceKey ?? (p.deviceKey ?? null);
    const targetGpuLabel = targetDevice?.name || p.deviceName || 'this GPU';
    let rowBusy = false;
    const switchState = activeProfileSwitchState({
      settings: envelope.settings,
      profiles: envelope.profiles,
      profile: p,
      targetDeviceKey: targetGpuKey,
      targetGpuLabel,
      targetAvailable: targetDevice !== null && Number.isInteger(targetDevice.id),
      duplicateId: ambiguousId,
      busy: rowBusy,
      pageBusy: profileWriteGuard.inFlight,
      gameProfileActive: gameProfileUsesGpu(gameCatalogSession.settings, targetGpuKey),
      restoreResolvable: GAME_PROFILE_RESTORE_RESOLVABLE,
    });
    const switchId = 'profile-active-' + p.id.replace(/[^a-zA-Z0-9_-]/g, '-');
    const switchCopy = el('span', {
      class: 'profile-active-copy',
      text: switchState.busy ? switchState.busyLabel : (switchState.checked ? 'Active' : 'Inactive'),
    });
    // The row actions are compact ghost buttons; the Active control joins that
    // family instead of rendering a separate switch widget. The state lives in
    // the text and the filled/hollow glyph, never in colour alone.
    const switchGlyph = el('span', {
      class: 'profile-active-glyph',
      'aria-hidden': 'true',
      text: switchState.checked ? '●' : '○',
    });
    // A disabled switch's reason stays in the visible hint slot and is also
    // the button's accessible description, so it is never title-only.
    const switchReason = switchState.disabled && !switchState.busy && !profileWriteGuard.inFlight
      ? switchState.title
      : null;
    const switchNoteText = [switchReason, switchState.hint].filter(Boolean).join(' ') || null;
    const switchNoteId = switchId + '-note';
    const switchNote = switchNoteText
      ? el('small', {
        class: switchReason ? 'profile-active-hint profile-active-reason' : 'profile-active-hint',
        id: switchNoteId,
        text: switchNoteText,
      })
      : null;
    const switchButton = el('button', {
      type: 'button',
      class: 'btn btn-ghost btn-sm profile-active-switch',
      id: switchId,
      role: 'switch',
      'aria-checked': switchState.checked ? 'true' : 'false',
      'aria-label': switchState.ariaLabel,
      'aria-busy': switchState.busy ? 'true' : undefined,
      'aria-describedby': switchNote ? switchNoteId : undefined,
      disabled: switchState.disabled,
      title: switchState.title,
      onclick: () => {
        if (rowBusy) return;
        rowBusy = true;
        // No optimistic toggle: the button keeps the persisted aria-checked
        // until the refresh after the operation repaints the row.
        const wantActive = !switchState.checked;
        void onToggleActive(p, wantActive, switchButton, switchCopy, targetDevice, switchState.globalLegacy)
          .finally(() => { rowBusy = false; });
      },
    }, [switchGlyph, switchCopy]);
    const row = el('div', {
      class: `profile-row${active ? ' profile-active' : ''}`,
      dataset: { id: p.id },
    }, [
      el('div', { class: 'profile-info' }, [
        el('span', { class: 'profile-name', text: p.name }),
        el('span', { class: 'badge profile-gpu-badge', text: gpuLabel, title: 'GPU this tuning profile belongs to' }),
        active ? el('span', { class: 'badge profile-badge', text: 'Active', title: 'Active for this profile\'s GPU' }) : null,
        editReason ? el('small', { class: 'profile-edit-note', text: editReason }) : null,
      ]),
      el('div', { class: 'chips profile-chips' }, settingsSummary(p.settings, caps, p.deviceName ?? caps?.deviceName ?? '').map((t) => el('span', { class: 'chip', text: t }))),
      el('div', { class: 'profile-actions' }, [
        el('div', { class: 'profile-active-control' }, [
          switchButton,
          switchNote,
        ]),
        el('button', { class: 'btn btn-ghost btn-sm', text: 'Save', disabled: !usableOnCurrentGpu, title: usableOnCurrentGpu ? 'Overwrite this profile with the current driver settings' : 'This profile belongs to another GPU', onClick: () => void onSave(p) }),
        el('button', {
          class: 'btn btn-ghost btn-sm profile-edit-button',
          text: 'Edit',
          disabled: !!editReason,
          title: editReason ?? 'Edit the saved tuning values without applying them to the GPU',
          'aria-label': editReason ? `Edit ${p.name} unavailable: ${editReason}` : `Edit saved tuning values for ${p.name}`,
          onClick: (event: Event) => { if (!editReason) void openProfileEditor(p, event.currentTarget as HTMLButtonElement); },
        }),
        el('button', { class: 'btn btn-ghost btn-sm', text: 'Rename', onClick: () => void onRename(p) }),
        el('button', { class: 'btn btn-ghost btn-sm btn-danger-text', text: 'Delete', onClick: () => void onDelete(p) }),
      ]),
    ]);
    return row;
  };

  const settingRow = (label: string, note: string, control: Node): HTMLElement => el('div', { class: 'profile-setting-row' }, [el('div', { class: 'profile-setting-label' }, [el('strong', { text: label }), el('small', { text: note })]), control]);

  let gameSettingsSaveQueue: Promise<void> = Promise.resolve();
  const onGameSettingsSave = async (game: GameCatalogEntry, targetDevice: DeviceInfo, patch: Partial<GameGpuProfile>): Promise<void> => {
    const operation = gameSettingsSaveQueue.then(async () => {
      try {
        const current = gameSettingFor(game.exePath);
        const currentGpu = gameGpuSettingFor(current, targetDevice);
        const next = mergeGameGpuSettings(currentGpu, patch);
        const result = await api.gameSettingsSave({
          exePath: game.exePath,
          deviceKey: targetDevice.deviceKey ?? null,
          deviceName: targetDevice.name,
          enabled: next.enabled,
          tuningProfileId: next.tuningProfileId,
          graphics: next.graphics,
        });
        gameSettings = [...gameSettings.filter((item) => item.exePath !== game.exePath), result.settings];
        gameCatalogSession.settings = gameSettings;
        if (result.apply && result.apply.ok === false) {
          toast('warn', 'Game settings saved, driver apply failed', result.apply.message ?? 'The per-game sidecar was saved, but the driver rejected one or more per-application settings.');
        } else if (result.apply?.skipped === true) {
          toast('info', 'Game settings saved', result.apply.message ?? 'Enable Use Profile to apply these settings to the executable.');
        } else {
          toast('success', 'Game settings applied', 'These settings were saved and applied to this executable.');
        }
        if (selectedGameExePath === game.exePath) renderGameDetail(game);
      } catch (err) {
        toast('error', 'Game settings save failed', err instanceof Error ? err.message : String(err));
        try { await loadGameCatalog(); if (selectedGameExePath === game.exePath) renderGameDetail(game); } catch { /* retain last known state */ }
      }
    });
    gameSettingsSaveQueue = operation.catch(() => {});
    await operation;
  };

  const onBootToggle = async (checked: boolean): Promise<void> => {
    if (bootToggleInFlight) return;
    bootToggleInFlight = true;
    const box = root.querySelector('.boot-checkbox') as HTMLInputElement | null;
    if (box) box.disabled = true;
    try {
      if (checked) {
        const activeMap = Object.fromEntries(Object.entries(activeProfileMap(envelope.settings)).filter(([deviceKey, profileId]) => {
          const profile = canonicalProfileById(envelope.profiles, profileId);
          return profile ? profileMatchesGpu(profile, deviceKey) : false;
        }));
        const activeProfiles = validActiveProfiles(envelope.settings, envelope.profiles);
        const activeProfile = activeProfileForGpu(envelope.settings, envelope.profiles, profileGpuIdentity(ctx.store.get()).key)
          ?? activeProfiles[0]
          ?? canonicalProfileById(envelope.profiles, envelope.settings.activeProfileId);
        if (!activeProfile && activeProfiles.length === 0) {
          toast('warn', 'No active profile', 'Loading a profile applies its settings but does not select it for start-at-boot.');
          if (box) box.checked = false;
          return;
        }
        try {
          // M4-D2 (plan F4): the toggle only persists the intent -
          // profilesSettingsSave({ ocOnBoot }) is the ONLY writer of the
          // startup registration (main re-derives it from the merged intent;
          // NO direct startupSet call).
          await api.profilesSettingsSave({
            ocOnBoot: true,
            activeProfileIds: activeMap,
            activeProfileId: activeProfile?.id ?? null,
          });
        } catch (err) {
          toast('error', 'Start at boot could not be set', err instanceof Error ? err.message : String(err));
          if (box) box.checked = false; // transient honest state - the re-render below follows startup-get
          return;
        }
        toast('success', 'Start at boot enabled', activeProfiles.length > 1
          ? `${activeProfiles.length} GPU profiles will apply when Arc Power starts.`
          : `"${activeProfile?.name ?? 'the active profile'}" will apply when Arc Power starts.`);
      } else {
        try {
          // M4-D2 (plan F4): disabling just persists the intent - main removes
          // the startup registration only when nothing else owns it (the merged
          // intent derivation). NO direct startupSet call, no renderer-side
          // ownership guard (the single writer cannot double-remove).
          await api.profilesSettingsSave({ ocOnBoot: false });
        } catch (err) {
          toast('error', 'Start at boot could not be removed', err instanceof Error ? err.message : String(err));
          if (box) box.checked = true; // transient honest state - the re-render below follows startup-get
          return;
        }
        toast('info', 'Start at boot disabled', '');
      }
      void api.trayRebuild().catch(() => {});
    } finally {
      bootToggleInFlight = false;
      await refresh();
    }
  };

  const onCreate = async (): Promise<void> => {
    const name = await promptModal('Save current settings as new profile', '');
    if (!name) return;
    const capture = await captureProfileSettings(ctx);
    if (!capture) return;
    const { settings, gpu: currentGpu } = capture;
    if (!validateSettingsPayload(settings)) {
      toast('error', 'Could not save profile', 'The settings payload failed validation - this is a bug.');
      return;
    }
    try {
      await api.profilesSave({ id: newProfileId(), name, settings, ocOnBoot: false, deviceKey: currentGpu.key, deviceName: currentGpu.label });
      toast('success', 'Profile saved', name);
      void api.trayRebuild().catch(() => {});
      await refresh();
    } catch (err) {
      toast('error', 'Profile save failed', err instanceof Error ? err.message : String(err));
    }
  };

  const onSave = async (p: Profile): Promise<void> => {
    const currentGpu = profileGpuIdentity(ctx.store.get());
    if (!profileMatchesGpu(p, currentGpu.key)) {
      toast('warn', 'Profile belongs to another GPU', 'Switch to that GPU before overwriting its tuning profile.');
      return;
    }
    const capture = await captureProfileSettings(ctx);
    if (!capture) return;
    const settings = capture.settings;
    if (!validateSettingsPayload(settings)) {
      toast('error', 'Could not save profile', 'The settings payload failed validation - this is a bug.');
      return;
    }
    try {
      await api.profilesSave({ id: p.id, name: p.name, settings, ocOnBoot: p.ocOnBoot, deviceKey: currentGpu.key, deviceName: currentGpu.label });
      toast('success', 'Profile updated', p.name);
      void api.trayRebuild().catch(() => {});
      await refresh();
    } catch (err) {
      toast('error', 'Profile save failed', err instanceof Error ? err.message : String(err));
    }
  };

  const onRename = async (p: Profile): Promise<void> => {
    const name = await promptModal('Rename profile', p.name);
    if (!name || name === p.name) return;
    try {
      await api.profilesRename(p.id, name);
      toast('success', 'Profile renamed', name);
      void api.trayRebuild().catch(() => {});
      await refresh();
    } catch (err) {
      toast('error', 'Rename failed', err instanceof Error ? err.message : String(err));
    }
  };

  const onDelete = async (p: Profile): Promise<void> => {
    const duplicates = envelope.profiles.filter((candidate) => candidate.id === p.id).length > 1;
    const yes = await confirmModal('Delete profile', duplicates
      ? `Delete "${p.name}" and all profiles sharing its ID? This cannot be undone.`
      : `Delete "${p.name}"? This cannot be undone.`);
    if (!yes) return;
    try {
      const before = await api.profilesList();
      const wasActive = deletedProfileWasActive(p.id, before.settings);
      const after = await api.profilesDelete(p.id);
      if (wasActive) {
        const remainingActive = validActiveProfiles(after.settings, after.profiles).length > 0;
        if (!remainingActive) await api.profilesSettingsSave({ ocOnBoot: false });
        toast('info', 'Active profile deleted', remainingActive ? 'The other GPU profiles remain active.' : 'Start-at-boot was disabled.');
      }
      toast('success', 'Profile deleted', p.name);
      void api.trayRebuild().catch(() => {});
      await refresh();
    } catch (err) {
      toast('error', 'Delete failed', err instanceof Error ? err.message : String(err));
    }
  };

  const onLoad = async (p: Profile, done: () => void): Promise<void> => {
    const live = ctx.store.get();
    const targetDevice = profileTargetDevice(live, p);
    if (!targetDevice || !Number.isInteger(targetDevice.id)) {
      done();
      // Nothing is applied here: the binding could not be resolved to exactly
      // one physical adapter, so activation could not be proven either.
      toast('warn', 'Profile GPU unavailable', profileLoadTargetDetail(live, p));
      return;
    }
    const targetDeviceId = targetDevice.id;
    const targetGpuLabel = targetDevice.name || p.deviceName || 'this GPU';
    const updateFocusedStore = (patch: Partial<AppState>): void => {
      // Loading a profile for GPU 2 must not replace GPU 1's focused state or
      // refresh the overlay back to an empty sample. The target's driver calls
      // still run directly against targetDeviceId.
      if (ctx.store.get().deviceId === targetDeviceId) ctx.store.set(patch);
    };
    try {
      // A profile's physical key is authoritative. Legacy profiles use the
      // focused adapter; this path does not persist a new binding.
      let targetCaps = targetDeviceId === live.deviceId ? live.caps : await api.getCapabilities(targetDeviceId);
      let targetState = targetDeviceId === live.deviceId ? live.state : await api.getCurrentSettings(targetDeviceId);
      if (!targetCaps || !targetState) throw new Error(`Could not read ${profileOwnerLabel(p, live.devices)} before loading the profile.`);

      // M3-C review F4: the waiver gate reads the target adapter's LIVE caps,
      // not the focused GPU's caps.
      const decision = await ensureWaiver(targetDeviceId, targetCaps.waiverAccepted === true, targetGpuLabel, targetCaps.overclockingSupported !== false, targetDevice);
      if (decision === 'cancelled') {
        toast('info', 'Load cancelled', 'The warranty waiver must be accepted before applying a profile.');
        return;
      }
      // M2C-C: a non-elevated product app delegates to the elevated worker -
      // explain before the UAC prompt. M4-D2: distributed EXEs request
      // administrator access; retain the workerApply path for development and
      // legacy non-elevated sessions.
      if (ctx.store.get().workerApply && !ctx.store.get().elevated) {
        toast('info', 'Administrator approval needed', 'Administrator approval is needed to apply GPU settings.');
      }

      let appliedResponse: Awaited<ReturnType<typeof api.applySettings>> | null = null;
      let before = targetState;
      // Policy notes from a VERIFIED reset (the app's device row disagrees
      // with the driver's own default - not a failure). Appended to the
      // post-apply lastApply detail below.
      let resetPolicyNotes: string[] = [];
      // A profile starts from stock: an old offset cannot conflict with a
      // saved VF curve, and the apply is a clean two-step transaction.
      if (!tuningStateIsStock(targetState, targetCaps)) {
        toast('info', 'Resetting to stock before applying…', p.name);
        const resetState = await verifiedStockResetForProfile({
          deviceId: targetDeviceId, caps: targetCaps, state: targetState,
          isStock: tuningStateIsStock, resetToDefaults: api.resetToDefaults,
          onFailure: ({ error, afterState }) => {
            // The reason (rejection, held lock or non-stock read-back) is the
            // diagnostic - the fixed sentence only survives as a last resort.
            // A reset failure stays an error toast with the verbatim detail.
            const detail = resetFailureText({ error, beforeState: targetState, afterState, caps: targetCaps });
            updateFocusedStore({ lastApply: { ok: false, at: Date.now(), detail } });
            toast('error', 'Profile not applied', detail);
          },
        });
        if (!resetState) return;
        // A reset that SUCCEEDED with policy notes says so before applying.
        resetPolicyNotes = resetStockVerdict(resetState, targetCaps).policyNotes;
        if (resetPolicyNotes.length > 0) {
          toast('info', POLICY_NOTE_TITLE, resetPolicyNotes.join(' '));
        }
        targetState = resetState;
        before = resetState;
      }
      for (;;) {
        // M4O: { profileApply: true } keeps saved profiles independent of the
        // interactive OC-mode gate; runtime capability refusals still surface
        // as per-control error toasts.
        const attempt = await applyProfileOnce(
          { profile: p, deviceId: targetDeviceId, caps: targetCaps, state: targetState, targetDevice },
          { listProfiles: api.profilesList, applySettings: api.applySettings, isCurrent: profileLoadIsCurrent },
        );
        if (attempt.kind === 'stale') {
          toast('warn', 'Profile changed or has duplicate IDs', 'Refresh the profile list and resolve duplicate IDs before loading.');
          return;
        }
        appliedResponse = attempt.response;
        const { result, state: fresh } = appliedResponse;
        if (fresh) {
          targetState = fresh;
          updateFocusedStore({ state: fresh });
        }
        // M4-D: a waiver-not-set failure re-prompts once using fresh caps and
        // retries the same physical target. This local retry deliberately
        // avoids re-reading the focused GPU's caps for GPU 2 profiles.
        if (shouldRetryWaiverApply(result, waiverRetryCount)) {
          const freshCaps = await api.getCapabilities(targetDeviceId);
          targetCaps = freshCaps;
          updateFocusedStore({ caps: freshCaps });
          waiverRetryCount += 1;
          const retryDecision = await ensureWaiver(targetDeviceId, freshCaps.waiverAccepted === true, targetGpuLabel, freshCaps.overclockingSupported !== false, targetDevice);
          if (retryDecision === 'accepted') {
            const acceptedCaps = { ...freshCaps, waiverAccepted: true };
            targetCaps = acceptedCaps;
            updateFocusedStore({ caps: acceptedCaps });
            before = targetState;
            continue;
          }
        }
        break;
      }
      if (!appliedResponse) throw new Error('Profile apply did not return a result.');
      const { result } = appliedResponse;
      // M3-A: record the outcome for the dashboard "OC working" health row,
      // but only when this was the focused adapter.
      const failed = Object.entries(result.perControl)
        .filter(([, per]) => !per.ok)
        .map(([key, per]) => `${CONTROL_LABELS[key] ?? key}: ${per.message ?? per.errorCode ?? 'failed'}`)
        .join('; ');
      updateFocusedStore({
        lastApply: {
          ok: result.ok,
          at: Date.now(),
          detail: [
            result.ok ? `Profile "${p.name}" applied` : (failed || `Profile "${p.name}" failed`),
            ...resetPolicyNotes.map((note) => `${POLICY_NOTE_TITLE}: ${note}`),
          ].join(' '),
        },
        caps: { ...targetCaps, waiverAccepted: true },
      });

      let changed = 0;
      for (const [key, per] of Object.entries(result.perControl)) {
        const verdict = typeof per.activationVerdict === 'string' ? per.activationVerdict : null;
        const divergentVf = key === 'vfCurve'
          && (verdict === 'normalized-divergent' || verdict === 'refused-upward');
        if (divergentVf) {
          changed += 1;
          continue; // the outcome warning/refusal carries the Δ and re-run action
        }
        if (!per.ok) {
          toast('error', `${CONTROL_LABELS[key] ?? key} failed`, applyFailureText(per, key));
        } else if (!isNoopApply(key, p.settings, before)) {
          changed += 1;
          const normalized = per.normalized === true || per.driverAdjusted === true;
          toast('success', `${CONTROL_LABELS[key] ?? key} applied`,
            normalized
              ? (typeof per.message === 'string' && per.message
                ? per.message
                : 'The driver returned a normalized curve; the LIVE values differ from the saved value.')
              : '');
        }
      }
      // M4-D: a successful load resets the auto-retry counter - a later
      // driver-side waiver loss gets its own single retry.
      if (result.ok) waiverRetryCount = 0;
      const vfControl = result.perControl?.vfCurve;
      const vfVerdict = typeof vfControl?.activationVerdict === 'string' ? vfControl.activationVerdict : null;
      const vfDeltas = Array.isArray(vfControl?.frequencyDeltas) ? vfControl.frequencyDeltas : null;
      const vfEffective = Array.isArray(vfControl?.readBackCurve)
        ? vfControl.readBackCurve.map((point) => point.freqMhz)
        : null;
      const driverNormalized = vfControl?.normalized === true || vfControl?.readBackEqual === false;
      const outcome = profileApplyOutcome(result, p.name, changed, driverNormalized, {
        verdict: vfVerdict, deltas: vfDeltas, effectiveFreqs: vfEffective,
      });
      const rerun = (): void => { showAutoOcModal(ctx); };
      // Auto Tuning is offered on Intel Arc B570/B580 only. On any other
      // family the divergence warning keeps its message but never offers a
      // re-run that the modal could only refuse.
      const rerunAction = (autoTuningModelOf(targetCaps.deviceName, targetCaps)
        ?? autoTuningModelOf(targetDevice.name, targetDevice))
        ? { label: 'Re-run Auto Tuning', run: rerun }
        : undefined;
      if (outcome.markActive) {
        // Activation requests the resolved adapter's canonical key, even when
        // the stored row holds an old alias. The host independently checks its
        // current inventory, canonicalises the stored key, and re-proves the
        // complete row under its lock.
        const activation = await activateLoadedProfile(p, targetDevice, api.profilesActivateSnapshot);
        if (activation?.status === 'success' && activation.committed === true) {
          toast('success', 'Profile activated', p.name);
        } else if (activation?.status === 'adopted-upward' && activation.committed === true) {
          toast('success', 'Profile activated',
            activation.message || 'Activated with the driver\'s re-solved curve within the ±50 MHz allowance.');
        } else if (activation?.status === 'normalized-divergent') {
          toast('warn', 'Profile applied — revalidation needed',
            vfDivergenceMessage(
              activation.effectiveCurve?.map((point) => point.freqMhz) ?? null,
              activation.frequencyDeltas ?? null,
            ),
            rerunAction);
        } else if (activation?.status === 'refused-upward') {
          toast('error', 'Profile not activated',
            activation.message || 'The driver returned a point above the saved curve.',
            rerunAction);
        } else if (activation?.committed === true) {
          toast('warn', 'Profile activated with a warning', activation.message || 'The active profile was saved, but startup registration failed.');
        } else {
          toast('warn', 'Profile activation not updated', activationFailureDetail(activation));
        }
      } else if (outcome.toast) {
        const title = outcome.tone === 'error' ? 'Profile not activated' : 'Profile applied — revalidation needed';
        toast(outcome.tone, title, outcome.toast, rerunAction);
      }
      await refresh();
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      updateFocusedStore({ lastApply: { ok: false, at: Date.now(), detail: msg } });
      if (/administrator approval/i.test(msg)) {
        toast('error', 'Load requires administrator approval', msg);
      } else {
        toast('error', 'Profile load failed', msg);
      }
    } finally {
      done();
    }
  };

  /** The sidecar is optional: an unreadable game catalog never gates the
   * legacy profile page, so it counts as "no game profile". */
  const resolveGameProfileActiveForGpu = async (deviceKey: string | null): Promise<boolean> => {
    try {
      if (gameCatalogSession.loading) await gameCatalogSession.loading;
      else if (!gameCatalogSession.loaded) await loadGameCatalogSession();
    } catch { /* unreadable sidecar: do not block deactivation */ }
    return gameProfileUsesGpu(gameCatalogSession.settings, deviceKey);
  };

  /**
   * The Active switch's single write path.
   *
   * ON is exactly the existing load path (apply + activate), then a tray
   * rebuild. OFF is deactivation only - it never applies or resets GPU
   * settings - and its switch state comes solely from the re-read that
   * follows the verified deactivation. The page-level guard and the row's
   * own busy flag keep two toggles from overlapping.
   */
  const onToggleActive = async (
    p: Profile,
    wantActive: boolean,
    control: HTMLButtonElement,
    copy: HTMLElement,
    targetDevice: DeviceInfo | null,
    globalLegacy: boolean,
  ): Promise<void> => {
    if (!targetDevice || !Number.isInteger(targetDevice.id)) {
      toast('warn', GPU_NOT_CONNECTED_MESSAGE, '');
      return;
    }
    const targetGpuKey = targetDevice.deviceKey ?? null;
    // Resolve the game-profile signal BEFORE touching the guard: it can await
    // the catalog, and a losing attempt must never disable or clear a guard
    // owned by another in-flight toggle.
    const gameProfileActive = wantActive ? false : await resolveGameProfileActiveForGpu(targetGpuKey);
    if (profileWriteGuard.inFlight) return;
    control.disabled = true;
    control.setAttribute('aria-busy', 'true');
    copy.textContent = wantActive ? 'Applying…' : 'Deactivating…';
    // The runner acquires the guard, releases it before its final repaint and
    // repaints; the page never resets a guard it may not own.
    await runActiveProfileToggle(wantActive, {
      activate: () => onLoad(p, () => {}),
      deactivate: () => deactivateProfileOnGpu({
        profilesList: api.profilesList,
        profilesSettingsSave: api.profilesSettingsSave,
        trayRebuild: api.trayRebuild,
      }, targetGpuKey),
      refresh,
      trayRebuild: () => api.trayRebuild(),
      toast: (tone, title, message) => toast(tone, title, message),
      gameProfileActive,
      restoreResolvable: GAME_PROFILE_RESTORE_RESOLVABLE,
      globalLegacy,
      guard: profileWriteGuard,
      // Every refresh() above re-rendered with the guard still held; this
      // repaint runs after the runner releases it, so the switches are
      // enabled again in the final DOM.
      render: renderList,
    });
  };

  renderList();
  // Load the persisted catalog first so a remount can render it immediately;
  // only the first session mount starts the optional scan, in the background.
  void Promise.all([loadGameCatalog(), loadGameSessionLatest()]).then(() => {
    if (!gameCatalogSession.scanStarted) return refreshGameCatalog(true, true);
    return undefined;
  }).then(() => {
    // A background scan must not make the user switch away from an open game
    // detail page, but the catalog view should reflect newly discovered games
    // as soon as the background refresh completes.
    if (viewMode !== 'game') return;
    if (!selectedGameExePath) {
      renderGameCatalog();
      return;
    }
    const selected = gameCatalog.find((item) => item.exePath === selectedGameExePath);
    if (selected) renderGameDetail(selected);
  }).catch(() => {});
}
