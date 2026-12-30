import test from 'node:test';
import assert from 'node:assert/strict';
import {
  activeProfileSwitchState,
  deactivateProfileOnGpu,
  DUPLICATE_ACTIVE_PROFILE_MESSAGE,
  GAME_PROFILE_DEACTIVATION_MESSAGE,
  GPU_NOT_CONNECTED_MESSAGE,
  gameProfileUsesGpu,
  LEGACY_GLOBAL_PROFILE_HINT,
  profileToggleDecision,
  runActiveProfileToggle,
} from './profile-deactivation.ts';

const profile = (id, deviceKey) => ({ id, name: id.toUpperCase(), deviceKey, settings: {}, ocOnBoot: false });

/**
 * Minimal settings store that behaves like the host: a save merges the patch
 * (activeProfileIds is replaced wholesale, activeProfileId accepts null) and
 * the next list reads the persisted result.
 */
function harness({ settings, profiles, ignorePatch = false, failSaveAt = -1 }) {
  const state = structuredClone(settings);
  const saves = [];
  let rebuilds = 0;
  const api = {
    profilesList: async () => ({ settings: structuredClone(state), profiles: structuredClone(profiles) }),
    profilesSettingsSave: async (patch) => {
      saves.push(structuredClone(patch));
      if (saves.length === failSaveAt) throw new Error('save failed');
      if (!ignorePatch) {
        if ('activeProfileIds' in patch) state.activeProfileIds = { ...patch.activeProfileIds };
        if ('activeProfileId' in patch) state.activeProfileId = patch.activeProfileId;
        if ('ocOnBoot' in patch) state.ocOnBoot = patch.ocOnBoot;
      }
      return structuredClone(state);
    },
    trayRebuild: async () => {
      rebuilds += 1;
      return { ok: true };
    },
  };
  return { api, saves, state, rebuilds: () => rebuilds };
}

const twoGpus = [profile('a', 'gpuA'), profile('b', 'gpuB')];

test('deactivation clears only the target GPU and its owned legacy scalar', async () => {
  const fake = harness({
    settings: { activeProfileIds: { gpuA: 'a', gpuB: 'b' }, activeProfileId: 'a', ocOnBoot: true },
    profiles: twoGpus,
  });
  const result = await deactivateProfileOnGpu(fake.api, 'gpuA');
  assert.deepEqual(result, { ok: true, ocOnBootDisabled: false });
  assert.equal(fake.saves.length, 1);
  assert.deepEqual(fake.saves[0], { activeProfileIds: { gpuB: 'b' }, activeProfileId: null });
  assert.deepEqual(fake.state.activeProfileIds, { gpuB: 'b' });
  assert.equal(fake.state.activeProfileId, null);
  assert.equal(fake.rebuilds(), 1);
  // The other GPU stays active, so start-at-boot is untouched.
  assert.equal(fake.state.ocOnBoot, true);
});

test('a legacy scalar owned by another GPU is preserved', async () => {
  const fake = harness({
    settings: { activeProfileIds: { gpuA: 'a' }, activeProfileId: 'b', ocOnBoot: true },
    profiles: twoGpus,
  });
  const result = await deactivateProfileOnGpu(fake.api, 'gpuA');
  assert.equal(result.ok, true);
  assert.equal(fake.saves.length, 1);
  assert.equal(Object.hasOwn(fake.saves[0], 'activeProfileId'), false);
  assert.equal(fake.state.activeProfileId, 'b');
  assert.equal(fake.state.ocOnBoot, true);
});

test('start-at-boot is disabled only when no adapter remains active', async () => {
  const single = harness({
    settings: { activeProfileIds: { gpuA: 'a' }, activeProfileId: 'a', ocOnBoot: true },
    profiles: [profile('a', 'gpuA')],
  });
  const singleResult = await deactivateProfileOnGpu(single.api, 'gpuA');
  assert.deepEqual(singleResult, { ok: true, ocOnBootDisabled: true });
  assert.equal(single.saves.length, 2);
  assert.deepEqual(single.saves[1], { ocOnBoot: false });
  assert.equal(single.state.ocOnBoot, false);

  const shared = harness({
    settings: { activeProfileIds: { gpuA: 'a', gpuB: 'b' }, ocOnBoot: true },
    profiles: twoGpus,
  });
  const sharedResult = await deactivateProfileOnGpu(shared.api, 'gpuA');
  assert.deepEqual(sharedResult, { ok: true, ocOnBootDisabled: false });
  assert.equal(shared.saves.length, 1);
  assert.equal(shared.state.ocOnBoot, true);
});

test('a save that leaves the GPU active is a verified failure', async () => {
  const fake = harness({
    settings: { activeProfileIds: { gpuA: 'a' }, activeProfileId: 'a', ocOnBoot: true },
    profiles: [profile('a', 'gpuA')],
    ignorePatch: true,
  });
  const result = await deactivateProfileOnGpu(fake.api, 'gpuA');
  assert.equal(result.ok, false);
  assert.match(result.error, /still active on this GPU/);
  assert.equal(fake.saves.length, 1, 'no ocOnBoot write after a failed verification');
  assert.equal(fake.rebuilds(), 0, 'no tray rebuild after a failed verification');
});

test('a failed save is reported and rebuilds nothing', async () => {
  const fake = harness({
    settings: { activeProfileIds: { gpuA: 'a' }, activeProfileId: 'a', ocOnBoot: true },
    profiles: [profile('a', 'gpuA')],
    failSaveAt: 1,
  });
  const result = await deactivateProfileOnGpu(fake.api, 'gpuA');
  assert.equal(result.ok, false);
  assert.equal(result.error, 'save failed');
  assert.equal(fake.rebuilds(), 0);
});

test('a legacy keyless global profile is cleared for every GPU', async () => {
  const fake = harness({
    settings: { activeProfileIds: {}, activeProfileId: 'legacy', ocOnBoot: true },
    profiles: [profile('legacy', null)],
  });
  const result = await deactivateProfileOnGpu(fake.api, 'gpuA');
  assert.deepEqual(result, { ok: true, ocOnBootDisabled: true });
  assert.deepEqual(fake.saves[0], { activeProfileIds: {}, activeProfileId: null });
  assert.equal(fake.state.activeProfileId, null);
});

test('game-profile rule: activation is never blocked, deactivation refuses until restore is proven', () => {
  assert.deepEqual(profileToggleDecision({ wantActive: true, gameProfileActive: true }), { kind: 'activate' });
  assert.deepEqual(profileToggleDecision({ wantActive: false }), { kind: 'deactivate' });
  assert.deepEqual(
    profileToggleDecision({ wantActive: false, gameProfileActive: true, restoreResolvable: false }),
    { kind: 'refuse', message: GAME_PROFILE_DEACTIVATION_MESSAGE },
  );
  assert.equal(GAME_PROFILE_DEACTIVATION_MESSAGE, 'A game profile is using this GPU. Deactivate after the game exits.');
  assert.deepEqual(
    profileToggleDecision({ wantActive: false, gameProfileActive: true, restoreResolvable: true }),
    { kind: 'deactivate' },
  );
});

// --- Active switch model ---------------------------------------------------

const EMPTY_SETTINGS = { activeProfileIds: {}, activeProfileId: null, ocOnBoot: false };

const switchInput = (overrides = {}) => ({
  settings: EMPTY_SETTINGS,
  profiles: twoGpus,
  profile: twoGpus[0],
  targetDeviceKey: 'gpuA',
  targetGpuLabel: 'Arc A770',
  targetAvailable: true,
  duplicateId: false,
  ...overrides,
});

test('the switch is checked only when the target GPU resolves to this row', () => {
  const settings = { activeProfileIds: { gpuA: 'a', gpuB: 'b' }, activeProfileId: 'a', ocOnBoot: false };
  const onA = activeProfileSwitchState(switchInput({ settings }));
  assert.equal(onA.checked, true);
  assert.equal(onA.action, 'deactivate');
  assert.equal(onA.disabled, false);
  assert.equal(onA.ariaLabel, 'Deactivate A on Arc A770');
  assert.equal(onA.title, 'Deactivate on Arc A770 - GPU settings stay as they are.');
  assert.equal(onA.busyLabel, 'Deactivating...');

  // GPU B's row is resolved against GPU B, never the focused GPU.
  const onB = activeProfileSwitchState(switchInput({ settings, profile: twoGpus[1], targetDeviceKey: 'gpuB' }));
  assert.equal(onB.checked, true);
  assert.equal(onB.ariaLabel, 'Deactivate B on Arc A770');

  // The same GPU B profile is OFF when scoped to GPU A.
  const wrongGpu = activeProfileSwitchState(switchInput({ settings, profile: twoGpus[1], targetDeviceKey: 'gpuA' }));
  assert.equal(wrongGpu.checked, false);
  assert.equal(wrongGpu.action, 'activate');
  assert.equal(wrongGpu.title, 'Apply this profile and make it active on Arc A770');
  assert.equal(wrongGpu.ariaLabel, 'Activate B on Arc A770');
  assert.equal(wrongGpu.busyLabel, 'Applying...');
});

test('a missing target GPU and duplicate IDs disable the switch with their own copy', () => {
  const absent = activeProfileSwitchState(switchInput({ targetAvailable: false }));
  assert.equal(absent.disabled, true);
  assert.equal(absent.title, GPU_NOT_CONNECTED_MESSAGE);
  assert.equal(GPU_NOT_CONNECTED_MESSAGE, 'GPU not connected.');

  const duplicate = activeProfileSwitchState(switchInput({ duplicateId: true }));
  assert.equal(duplicate.disabled, true);
  assert.equal(duplicate.title, DUPLICATE_ACTIVE_PROFILE_MESSAGE);
});

test('a legacy keyless row reports its global scalar and stays off until the scalar names it', () => {
  const legacy = [profile('legacy', null)];
  const inactive = activeProfileSwitchState(switchInput({
    settings: EMPTY_SETTINGS, profiles: legacy, profile: legacy[0], targetDeviceKey: 'gpuA',
  }));
  assert.equal(inactive.checked, false);
  assert.equal(inactive.disabled, false, 'ON still runs the focused-GPU load path');
  assert.equal(inactive.globalLegacy, false);
  assert.equal(inactive.hint, null);

  const global = activeProfileSwitchState(switchInput({
    settings: { activeProfileIds: {}, activeProfileId: 'legacy', ocOnBoot: false },
    profiles: legacy,
    profile: legacy[0],
    targetDeviceKey: 'gpuA',
  }));
  assert.equal(global.checked, true);
  assert.equal(global.globalLegacy, true);
  assert.equal(global.hint, LEGACY_GLOBAL_PROFILE_HINT);
  assert.match(global.title, /^Deactivate globally;/);
  assert.match(global.hint, /every GPU/);
});

test('the game-profile rule disables OFF until restore-time re-resolution is proven', () => {
  const settings = { activeProfileIds: { gpuA: 'a' }, activeProfileId: 'a', ocOnBoot: false };
  const refused = activeProfileSwitchState(switchInput({ settings, gameProfileActive: true }));
  assert.equal(refused.disabled, true);
  assert.equal(refused.refusal, GAME_PROFILE_DEACTIVATION_MESSAGE);
  assert.equal(refused.title, GAME_PROFILE_DEACTIVATION_MESSAGE);

  const proven = activeProfileSwitchState(switchInput({ settings, gameProfileActive: true, restoreResolvable: true }));
  assert.equal(proven.disabled, false);
  assert.equal(proven.refusal, null);
});

test('busy and page-level writes disable the switch without changing its checked truth', () => {
  const settings = { activeProfileIds: { gpuA: 'a' }, activeProfileId: 'a', ocOnBoot: false };
  const busy = activeProfileSwitchState(switchInput({ settings, busy: true }));
  assert.equal(busy.disabled, true);
  assert.equal(busy.busy, true);
  assert.equal(busy.checked, true);
  const pageBusy = activeProfileSwitchState(switchInput({ pageBusy: true }));
  assert.equal(pageBusy.disabled, true);
});
test('gameProfileUsesGpu is scoped to the adapter and needs an enabled or tuned assignment', () => {
  const gpu = (deviceKey, extra = {}) => ({ deviceKey, deviceName: 'gpu', enabled: false, tuningProfileId: null, graphics: {}, ...extra });
  const settings = [
    { gpuProfiles: [gpu('gpuA', { enabled: true })] },
    { gpuProfiles: [gpu('gpuB', { tuningProfileId: 'p1' })] },
    { gpuProfiles: [gpu('gpuB')] },
    { gpuProfiles: [gpu(null, { enabled: true })] },
  ];
  assert.equal(gameProfileUsesGpu(settings, 'gpuA'), true);
  assert.equal(gameProfileUsesGpu(settings, 'gpuB'), true, 'a tuning profile alone still owns the GPU');
  assert.equal(gameProfileUsesGpu([settings[2]], 'gpuB'), false);
  assert.equal(gameProfileUsesGpu(settings, 'gpuC'), false);
  assert.equal(gameProfileUsesGpu(settings, null), false);
  assert.equal(gameProfileUsesGpu([], 'gpuA'), false);
  assert.equal(gameProfileUsesGpu([{ gpuProfiles: undefined }], 'gpuA'), false);
});
// --- Active toggle runner --------------------------------------------------

function toggleDeps(overrides = {}) {
  const calls = { activate: 0, deactivate: 0, refresh: 0, tray: 0, toasts: [] };
  const deps = {
    activate: async () => { calls.activate += 1; },
    deactivate: async () => { calls.deactivate += 1; return { ok: true, ocOnBootDisabled: false }; },
    refresh: async () => { calls.refresh += 1; },
    trayRebuild: async () => { calls.tray += 1; return { ok: true }; },
    toast: (tone, title, message) => calls.toasts.push({ tone, title, message }),
    ...overrides,
  };
  return { deps, calls };
}

test('ON activates through the load path and never deactivates', async () => {
  const { deps, calls } = toggleDeps();
  assert.equal(await runActiveProfileToggle(true, deps), 'activated');
  assert.equal(calls.activate, 1);
  assert.equal(calls.deactivate, 0);
  assert.equal(calls.tray, 1);
  assert.equal(calls.refresh, 1);
});

test('OFF deactivates only - no activation (and therefore no apply/reset) path', async () => {
  const { deps, calls } = toggleDeps();
  assert.equal(await runActiveProfileToggle(false, deps), 'deactivated');
  assert.equal(calls.deactivate, 1);
  assert.equal(calls.activate, 0);
  assert.deepEqual(calls.toasts, [{ tone: 'success', title: 'Profile deactivated', message: 'GPU settings unchanged.' }]);
  assert.equal(calls.refresh, 1);
});

test('OFF refuses while a game profile owns the GPU and still re-reads', async () => {
  const { deps, calls } = toggleDeps({ gameProfileActive: true, restoreResolvable: false });
  assert.equal(await runActiveProfileToggle(false, deps), 'refused');
  assert.equal(calls.deactivate, 0);
  assert.equal(calls.activate, 0);
  assert.deepEqual(calls.toasts, [{ tone: 'warn', title: 'Game profile active', message: GAME_PROFILE_DEACTIVATION_MESSAGE }]);
  assert.equal(calls.refresh, 1);
});

test('OFF allows once restore-time re-resolution is proven', async () => {
  const { deps, calls } = toggleDeps({ gameProfileActive: true, restoreResolvable: true });
  assert.equal(await runActiveProfileToggle(false, deps), 'deactivated');
  assert.equal(calls.deactivate, 1);
});

test('a failed deactivation reports the error, never success, and keeps the persisted state', async () => {
  const { deps, calls } = toggleDeps({ deactivate: async () => ({ ok: false, error: 'the profile is still active on this GPU' }) });
  assert.equal(await runActiveProfileToggle(false, deps), 'failed');
  assert.deepEqual(calls.toasts, [{ tone: 'error', title: 'Profile could not be deactivated', message: 'the profile is still active on this GPU' }]);
  assert.equal(calls.refresh, 1);
});

test('a global legacy deactivation reports only what was actually cleared', async () => {
  const { deps, calls } = toggleDeps({ globalLegacy: true });
  assert.equal(await runActiveProfileToggle(false, deps), 'deactivated');
  assert.match(calls.toasts[0].message, /global legacy profile selection was cleared/);
  assert.match(calls.toasts[0].message, /this GPU's mapping was removed/);
  assert.match(calls.toasts[0].message, /GPU settings unchanged/);
  assert.doesNotMatch(calls.toasts[0].message, /everywhere|every GPU/);
});
