// Tuning-page general "Reset to Defaults" (DOM-free orchestration).
//
// The host-coordinated recovery transaction is the ONLY write path: it owns
// admission, this GPU's active-profile reconciliation, the exact journal
// disposition and the stock read-back proof. The renderer only:
// - decides whether the action is offered (bridge method present, a real
//   non-mock host, a physical target, and no other page write),
// - confirms the destructive write,
// - builds the request from its own read (a HINT the host re-derives),
// - maps the reply to one honest message, and
// - never clears the recovery journal or the VF cleanup latch itself: the
//   journal belongs to the host, and the latch is cleared only by the page's
//   existing proven-stock path after resetStockIsProven.

import type {
  Capabilities, DeviceInfo, DeviceState, OcMode, ProfilesEnvelope,
  RecoveryTransactionReply, RecoveryTransactionRequest,
} from './types.ts';
import type { ExpectedGpuApplyTarget } from './pure/gpu-apply-target.ts';
import { gpuApplyTargetOptions } from './pure/gpu-apply-target.ts';
import { resolveActiveProfileId } from './pure/active-profile.ts';
import {
  RECOVERY_IDENTITY_MESSAGE,
  RECOVERY_SETTLE_DELAYS_MS,
  RECOVERY_STILL_RUNNING_MESSAGE,
  RECOVERY_UNAVAILABLE_MESSAGE,
  recoveryReplyOutcome,
  recoveryReplyUiState,
  recoveryTransactionAvailable,
  recoveryTransactionRequest,
  type RecoveryReplyOutcome,
} from './pure/auto-oc-recovery-transaction.ts';

export const TUNING_RESET_LABEL = 'Reset to Defaults';
export const TUNING_RESET_BUSY_LABEL = 'Resetting…';
export const TUNING_RESET_CONFIRM_TITLE = 'Reset to Defaults';
export const TUNING_RESET_CONFIRM_LABEL = 'Reset to Defaults';
export const TUNING_RESET_CONFIRM_BODY =
  'All tuning values on this GPU return to driver defaults. If a profile is active on this GPU, it is deactivated first. The settings stay unverified if the host cannot prove the reset.';
export const TUNING_RESET_MOCK_REASON =
  'Reset is unavailable on the mock backend - no GPU writes are made.';
export const TUNING_RESET_BUSY_REASON =
  'Another tuning write is in progress. Wait for it to finish.';
export const TUNING_RESET_UNAVAILABLE_TITLE = 'Reset to Defaults unavailable';
export const TUNING_RESET_SUCCESS_TITLE = 'Reset to defaults';
export const TUNING_RESET_FAILED_TITLE = 'Reset to defaults failed';
export const TUNING_RESET_SETTLED_MESSAGE =
  'The host finished the reset. Verify the settings before further tuning.';
export const TUNING_RESET_STILL_RUNNING_MESSAGE =
  'The host worker still owns the reset; do not retry until it settles.';
export const TUNING_RESET_PROVEN_SUFFIX = ' The host verified the stock read-back.';
export const TUNING_RESET_JOURNAL_KEPT_SUFFIX = ' The recovery journal was not cleared.';

/** The bridge surface this flow needs. Every member is optional so an old
 *  bridge is a supported (disabled) shape, never a crash. */
export interface TuningResetBridge {
  recoveryTransaction?: (deviceId: number, request: RecoveryTransactionRequest) => Promise<RecoveryTransactionReply>;
  profilesList?: () => Promise<ProfilesEnvelope>;
  getCurrentSettings?: (deviceId: number) => Promise<DeviceState>;
  getCapabilities?: (deviceId: number) => Promise<Capabilities>;
  ocModeGet?: (deviceId: number) => Promise<{ ocMode: OcMode }>;
  autoOcJournalGet?: () => Promise<unknown>;
}

export interface TuningResetAvailability {
  available: boolean;
  reason: string | null;
}

/** Whether the action can run at all. Availability is fail-closed: any
 *  missing input disables the button instead of promising a write that the
 *  host will refuse (or, worse, one the renderer would attempt unguarded). */
export function tuningResetAvailability(input: {
  bridge: { recoveryTransaction?: unknown } | null | undefined;
  mockOrPreview: boolean;
  expectedTarget: ExpectedGpuApplyTarget | null;
  writeBusy: boolean;
}): TuningResetAvailability {
  if (input.mockOrPreview) return { available: false, reason: TUNING_RESET_MOCK_REASON };
  if (!recoveryTransactionAvailable(input.bridge, false)) {
    return { available: false, reason: RECOVERY_UNAVAILABLE_MESSAGE };
  }
  if (!input.expectedTarget) return { available: false, reason: RECOVERY_IDENTITY_MESSAGE };
  if (input.writeBusy) return { available: false, reason: TUNING_RESET_BUSY_REASON };
  return { available: true, reason: null };
}

/**
 * Whether a post-reset read still belongs to the exact adapter the reset was
 * claimed on (session id AND physical key).
 *
 * The numeric id alone is not identity: a device switch can reuse it, and a
 * keyless read can never prove a target. A false answer means "do not publish
 * this read" - and, because onProvenStock only runs on a published read, "do
 * not clear the VF cleanup latch".
 */
export function resetReadStillTargets(input: {
  focusedDeviceId: number | null;
  focusedDeviceKey: string;
  expectedDeviceId: number;
  expectedDeviceKey: string;
}): boolean {
  return input.expectedDeviceKey.length > 0
    && input.focusedDeviceId === input.expectedDeviceId
    && input.focusedDeviceKey === input.expectedDeviceKey;
}

export type TuningResetTone = 'success' | 'error' | 'info' | 'warn';
export type TuningResetResultKind =
  | 'unavailable' | 'cancelled' | 'busy' | 'refused' | 'failed' | 'timeout' | 'success';

export interface TuningResetResult {
  kind: TuningResetResultKind;
  message: string;
  outcome: RecoveryReplyOutcome | null;
  /** Timeout only: the bounded journal re-read observed a settled record. */
  settled?: boolean;
}

export interface TuningResetDeps {
  api: TuningResetBridge;
  deviceId: number;
  /** The renderer's read of the adapter key; the host verifies it. */
  deviceKey: string;
  /** Re-resolved at each decision point - never a stale render capture. */
  resolveDevice: () => DeviceInfo | null;
  mockOrPreview: boolean;
  confirm: () => Promise<boolean>;
  isWriteBusy: () => boolean;
  /** Claim the page's ONE write slot; returns its release, or null when busy. */
  claimWrite: () => (() => void) | null;
  onBusy: (busy: boolean) => void;
  announce: (tone: TuningResetTone, title: string, message: string) => void;
  /** Re-read state/caps/OC mode after a proven reset. Null when the focused
   *  device moved and the read must not be published. */
  refresh: (deviceId: number) => Promise<{ state: DeviceState; caps: Capabilities } | null>;
  /** Called only after the host proved the reset AND the page re-read the
   *  fresh state. The page clears the VF latch here only behind its own
   *  resetStockIsProven gate. */
  onProvenStock?: (state: DeviceState, caps: Capabilities) => void;
  settleDelays?: readonly number[];
  sleep?: (ms: number) => Promise<void>;
}

function defaultSleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

/** Bounded journal re-read after a timeout. This NEVER re-issues the
 *  transaction: the host worker may still be finishing, and it keeps the
 *  write fence and the journal until it decides. Returns whether the journal
 *  settled (a null journal = nothing pending). */
async function waitForJournalToSettle(deps: TuningResetDeps): Promise<boolean> {
  const getJournal = deps.api.autoOcJournalGet;
  if (!getJournal) return false;
  const sleep = deps.sleep ?? defaultSleep;
  for (const delay of deps.settleDelays ?? RECOVERY_SETTLE_DELAYS_MS) {
    await sleep(delay);
    const journal = await getJournal.call(deps.api).catch(() => undefined);
    if (journal === null) return true;
  }
  return false;
}

/**
 * One user-invoked general reset.
 *
 * Order matters: availability -> confirmation -> write slot -> fresh
 * active-profile hint -> re-resolved physical target -> host transaction.
 * Every refusal returns before the transaction; a timeout keeps its notice
 * and never retries.
 */
export async function runTuningReset(deps: TuningResetDeps): Promise<TuningResetResult> {
  if (deps.isWriteBusy()) {
    return { kind: 'busy', message: TUNING_RESET_BUSY_REASON, outcome: null };
  }
  const initial = tuningResetAvailability({
    bridge: deps.api,
    mockOrPreview: deps.mockOrPreview,
    expectedTarget: gpuApplyTargetOptions(deps.resolveDevice()).expectedTarget ?? null,
    writeBusy: false,
  });
  if (!initial.available) {
    const message = initial.reason ?? RECOVERY_UNAVAILABLE_MESSAGE;
    deps.announce('info', TUNING_RESET_UNAVAILABLE_TITLE, message);
    return { kind: 'unavailable', message, outcome: null };
  }

  if (!(await deps.confirm())) return { kind: 'cancelled', message: '', outcome: null };

  // The dialog can wait on the user: re-check the write slot and claim it only
  // now, so a confirmation never holds the page's write path open.
  if (deps.isWriteBusy()) {
    return { kind: 'busy', message: TUNING_RESET_BUSY_REASON, outcome: null };
  }
  const release = deps.claimWrite();
  if (!release) {
    return { kind: 'busy', message: TUNING_RESET_BUSY_REASON, outcome: null };
  }
  deps.onBusy(true);
  try {
    // Fresh hint read: the merged kind is chosen from THIS GPU's mapping. An
    // unreadable profile list fails closed - the reset kind would be a guess.
    let activeProfileId: string | null = null;
    if (deps.api.profilesList) {
      try {
        const env = await deps.api.profilesList();
        activeProfileId = resolveActiveProfileId(env.settings, env.profiles, deps.deviceKey || null);
      } catch {
        const message = 'Profiles could not be read, so nothing was reset.';
        deps.announce('error', TUNING_RESET_FAILED_TITLE, message);
        return { kind: 'failed', message, outcome: null };
      }
    }
    // Re-resolve immediately before dispatch: the store can move while the
    // profile read was in flight.
    const expectedTarget = gpuApplyTargetOptions(deps.resolveDevice()).expectedTarget ?? null;
    const request = recoveryTransactionRequest({
      kind: activeProfileId ? 'both' : 'reset',
      expectedTarget,
      activeProfileId,
    });
    if (!request || !deps.api.recoveryTransaction) {
      const message = expectedTarget ? RECOVERY_UNAVAILABLE_MESSAGE : RECOVERY_IDENTITY_MESSAGE;
      deps.announce('error', TUNING_RESET_FAILED_TITLE, message);
      return { kind: 'unavailable', message, outcome: null };
    }

    let reply: RecoveryTransactionReply | null = null;
    try {
      reply = await deps.api.recoveryTransaction(deps.deviceId, request);
    } catch (caught) {
      const message = caught instanceof Error ? caught.message : String(caught);
      deps.announce('error', TUNING_RESET_FAILED_TITLE, message);
      return { kind: 'failed', message, outcome: null };
    }

    const outcome = recoveryReplyOutcome(reply);
    const ui = recoveryReplyUiState(outcome);
    if (outcome.success) {
      const message = outcome.message + TUNING_RESET_PROVEN_SUFFIX;
      const fresh = await deps.refresh(deps.deviceId).catch(() => null);
      if (fresh) {
        try {
          deps.onProvenStock?.(fresh.state, fresh.caps);
        } catch {
          // A paint failure never invalidates the host's stock proof.
        }
      }
      deps.announce('success', TUNING_RESET_SUCCESS_TITLE, message);
      return { kind: 'success', message, outcome };
    }
    if (ui.busy) {
      deps.announce(outcome.tone, outcome.title, outcome.message);
      const settled = await waitForJournalToSettle(deps);
      if (settled) {
        deps.announce('info', 'Recovery settled', TUNING_RESET_SETTLED_MESSAGE);
        await deps.refresh(deps.deviceId).catch(() => null);
      } else {
        deps.announce('warn', RECOVERY_STILL_RUNNING_MESSAGE, TUNING_RESET_STILL_RUNNING_MESSAGE);
      }
      return { kind: 'timeout', message: RECOVERY_STILL_RUNNING_MESSAGE, outcome, settled };
    }
    const journalNote = reply?.journal === 'kept' ? TUNING_RESET_JOURNAL_KEPT_SUFFIX : '';
    const message = outcome.message + journalNote;
    deps.announce(outcome.tone, outcome.title, message);
    return { kind: reply?.status === 'refused' ? 'refused' : 'failed', message, outcome };
  } finally {
    // The write slot is released even when a painter throws.
    try {
      deps.onBusy(false);
    } finally {
      release();
    }
  }
}
