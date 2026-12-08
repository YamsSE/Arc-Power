// Arc Power - Profiles device-state guard (pure, DOM-free).
//
// The Profiles page can render before the boot owner has published the
// focused GPU's caps/state (a direct #/profiles start, a reload, or the first
// frame after a device switch). The page must never strand the user on a
// passive "not loaded yet" sentence: this helper performs one real re-read of
// the pair for the focused device and reports enough for the page to either
// render the profile surface or an actionable retry.
//
// A visit token (page-visit.ts) keeps a slow read from writing into a tree the
// router already replaced. A read that is still current - the same visit, the
// container still attached, and the same focused device - is accepted, so a
// post-await render is never dropped merely because it was asynchronous.

import { pageVisitIsAlive } from './page-visit.ts';

export interface ProfilesDeviceStateSnapshot<Caps = unknown, State = unknown> {
  deviceId: number | null;
  caps: Caps | null;
  state: State | null;
}

export interface ProfilesDeviceStateStore<Caps = unknown, State = unknown> {
  get(): ProfilesDeviceStateSnapshot<Caps, State>;
  set(patch: { caps: Caps; state: State }): void;
}

export type ProfilesDeviceStateLoad =
  | { status: 'ready' }
  | { status: 'loaded' }
  | { status: 'stale' }
  | { status: 'no-gpu'; message: string }
  | { status: 'error'; message: string };

/** The profile surface needs BOTH halves of the session pair. */
export function profilesDeviceStateAvailable<Caps, State>(snapshot: ProfilesDeviceStateSnapshot<Caps, State>): boolean {
  return snapshot.caps !== null && snapshot.caps !== undefined
    && snapshot.state !== null && snapshot.state !== undefined;
}

export function profilesDeviceStateError(err: unknown): string {
  return err instanceof Error ? err.message : String(err);
}

/**
 * Re-read the focused device's capabilities + settings when the guard is
 * showing. Never clears valid state; a failure is reported instead of thrown
 * so the page can keep its Retry usable and show the real reason.
 */
export async function loadProfilesDeviceState<Caps, State>(deps: {
  store: ProfilesDeviceStateStore<Caps, State>;
  getCapabilities: (deviceId: number) => Promise<Caps>;
  getCurrentSettings: (deviceId: number) => Promise<State>;
  visit: number;
  currentVisit: () => number;
  containerConnected: () => boolean;
}): Promise<ProfilesDeviceStateLoad> {
  const before = deps.store.get();
  if (profilesDeviceStateAvailable(before)) return { status: 'ready' };
  if (before.deviceId === null) {
    return {
      status: 'no-gpu',
      message: 'No GPU is selected yet. Wait for the GPU inventory, then retry.',
    };
  }
  const deviceId = before.deviceId;
  let caps: Caps;
  let state: State;
  try {
    [caps, state] = await Promise.all([
      deps.getCapabilities(deviceId),
      deps.getCurrentSettings(deviceId),
    ]);
  } catch (err) {
    return { status: 'error', message: profilesDeviceStateError(err) };
  }
  // The visit and the focused device must both still be the ones this read
  // was for. A still-active visit is accepted; a newer render, a detached
  // container, or a device switch drops the pair instead of mutating it.
  if (!pageVisitIsAlive(deps.visit, deps.currentVisit(), deps.containerConnected())) {
    return { status: 'stale' };
  }
  if (deps.store.get().deviceId !== deviceId) return { status: 'stale' };
  deps.store.set({ caps, state });
  return { status: 'loaded' };
}