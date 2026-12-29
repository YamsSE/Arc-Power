import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import {
  activeProfileSwitchState,
  deactivateProfileOnGpu,
  DUPLICATE_ACTIVE_PROFILE_MESSAGE,
  GAME_PROFILE_DEACTIVATION_MESSAGE,
  runActiveProfileToggle,
} from '../profile-deactivation.ts';
import { validActiveProfiles } from '../pure/active-profile.ts';

const profilesSource = readFileSync(new URL('./profiles.ts', import.meta.url), 'utf8');

function sourceRegion(startMarker, endMarker) {
  const start = profilesSource.indexOf(startMarker);
  assert.ok(start >= 0, 'missing start marker: ' + startMarker);
  const end = profilesSource.indexOf(endMarker, start + startMarker.length);
  assert.ok(end > start, 'missing end marker: ' + endMarker);
  return profilesSource.slice(start, end);
}

const rowRegion = sourceRegion(
  'const profileRow = (p: Profile, active: boolean, deviceKey: string | null): HTMLElement => {',
  'const settingRow =',
);
const toggleRegion = sourceRegion('const onToggleActive = async (', 'renderList();');
const onLoadRegion = sourceRegion('const onLoad = async (p: Profile, done: () => void): Promise<void> => {', 'const resolveGameProfileActiveForGpu');

const profile = (id, deviceKey) => ({ id, name: id.toUpperCase(), deviceKey, settings: {}, ocOnBoot: false });

const EMPTY_SETTINGS = { activeProfileIds: {}, activeProfileId: null, ocOnBoot: false };
const switchInput = (overrides = {}) => ({
  settings: EMPTY_SETTINGS,
  profiles: [profile('a', 'gpuA'), profile('b', 'gpuB')],
  profile: profile('a', 'gpuA'),
  targetDeviceKey: 'gpuA',
  targetGpuLabel: 'Arc A770',
  targetAvailable: true,
  duplicateId: false,
  ...overrides,
});

test('Load is replaced by an Active button wired to the persisted envelope', () => {
  assert.doesNotMatch(profilesSource, /text: 'Load'/);
  assert.match(rowRegion, /activeProfileSwitchState\(\{/);
  // The control joins the same compact ghost-button family as the row
  // actions instead of rendering a separate switch widget.
  assert.match(rowRegion, /class: 'btn btn-ghost btn-sm profile-active-switch'/);
  assert.match(rowRegion, /class: 'btn btn-ghost btn-sm', text: 'Save'/);
  assert.match(rowRegion, /class: 'btn btn-ghost btn-sm profile-edit-button'/);
  assert.match(rowRegion, /class: 'btn btn-ghost btn-sm', text: 'Rename'/);
  assert.match(rowRegion, /class: 'btn btn-ghost btn-sm btn-danger-text', text: 'Delete'/);
  assert.doesNotMatch(rowRegion, /settings-checkbox/);
  assert.match(rowRegion, /type: 'button'/);
  assert.match(rowRegion, /disabled: switchState\.disabled/);
  assert.match(rowRegion, /'aria-label': switchState\.ariaLabel/);
  assert.match(rowRegion, /'aria-busy': switchState\.busy \? 'true' : undefined/);
  assert.match(rowRegion, /title: switchState\.title/);
  assert.match(rowRegion, /el\('div', \{ class: 'profile-active-control' \}, \[\s*switchButton,/);
  // The visible label carries the persisted state, so ON/OFF never relies
  // on colour alone (the glyph is a second non-colour cue).
  assert.match(rowRegion, /text: switchState\.busy \? switchState\.busyLabel : \(switchState\.checked \? 'Active' : 'Inactive'\)/);
  assert.match(rowRegion, /text: switchState\.checked \? '●' : '○'/);
  // The row's existing Active badge is untouched by this control.
  assert.match(rowRegion, /active \? el\('span', \{ class: 'badge profile-badge', text: 'Active'/);
});

test('the Active button keeps switch semantics, naming, and reason descriptions', () => {
  assert.match(rowRegion, /role: 'switch'/);
  assert.match(rowRegion, /'aria-checked': switchState\.checked \? 'true' : 'false'/);
  assert.match(rowRegion, /'aria-label': switchState\.ariaLabel/);
  // Disabled reasons are the accessible description and visible hint text,
  // never title-only.
  assert.match(rowRegion, /'aria-describedby': switchNote \? switchNoteId : undefined/);
  assert.match(rowRegion, /const switchReason = switchState\.disabled && !switchState\.busy && !profileWriteGuard\.inFlight/);
  assert.match(rowRegion, /const switchNoteText = \[switchReason, switchState\.hint\]\.filter\(Boolean\)\.join\(' '\) \|\| null/);
  assert.match(rowRegion, /id: switchNoteId/);
  // A native <button> owns Space/Enter activation; nothing may swallow it.
  assert.doesNotMatch(rowRegion, /onkeydown|onkeyup|onkeypress/);

  const duplicate = activeProfileSwitchState(switchInput({ duplicateId: true }));
  assert.equal(duplicate.disabled, true);
  assert.equal(duplicate.ariaLabel, 'Activate A on Arc A770');
  assert.equal(duplicate.title, DUPLICATE_ACTIVE_PROFILE_MESSAGE);

  const game = activeProfileSwitchState(switchInput({
    settings: { activeProfileIds: { gpuA: 'a' }, activeProfileId: 'a', ocOnBoot: false },
    gameProfileActive: true,
  }));
  assert.equal(game.disabled, true);
  assert.equal(game.ariaLabel, 'Deactivate A on Arc A770');
  assert.equal(game.title, GAME_PROFILE_DEACTIVATION_MESSAGE);
});

test('the Active control reuses the row actions\' exact button size classes', () => {
  const classesOf = (pattern) => {
    const match = rowRegion.match(pattern);
    assert.ok(match, 'missing button class pin: ' + pattern);
    return match[1].split(/\s+/).filter(Boolean);
  };
  const switchClasses = classesOf(/class: '([^']*) profile-active-switch'/);
  assert.deepEqual(switchClasses, ['btn', 'btn-ghost', 'btn-sm'], 'the switch adds only its glyph hook to the shared size classes');
  assert.deepEqual(classesOf(/class: '([^']*)', text: 'Save'/), switchClasses);
  assert.deepEqual(classesOf(/class: '([^']*) profile-edit-button'/), switchClasses);
  assert.deepEqual(classesOf(/class: '([^']*)', text: 'Rename'/), switchClasses);
  assert.deepEqual(classesOf(/class: '([^']*) btn-danger-text', text: 'Delete'/), switchClasses);
});

test('Active styling adds no sizing on top of the shared button chrome', () => {
  const styles = readFileSync(new URL('../styles.css', import.meta.url), 'utf8');
  const rules = [...styles.matchAll(/\.profile-active-switch[^{]*\{[^}]*\}/g)].map((match) => match[0]);
  assert.equal(rules.length, 1, 'one glyph-gap rule, no bespoke widget chrome');
  assert.match(rules[0], /\.profile-active-switch \.profile-active-glyph/);
  assert.match(rules[0], /margin-inline-end: 6px/);
  // The shared .btn/.btn-ghost/.btn-sm chrome owns the button box: no
  // bespoke height, padding, font metrics, border or radius may override it.
  assert.doesNotMatch(rules[0], /\b(?:display|padding|min-height|height|font|font-size|font-weight|line-height|border|border-width|border-radius|box-sizing|background|color)\s*:/);
  assert.doesNotMatch(styles, /\.profile-active-switch:disabled/);
});

test('the switch is scoped to the profile target GPU, never the focused GPU', () => {
  assert.match(rowRegion, /const targetDevice = profileTargetDevice\(live, p\);/);
  assert.match(rowRegion, /const targetGpuKey = targetDevice\?\.deviceKey \?\? \(p\.deviceKey \?\? null\);/);
  assert.match(rowRegion, /targetDeviceKey: targetGpuKey,/);
  assert.match(rowRegion, /targetAvailable: targetDevice !== null && Number\.isInteger\(targetDevice\.id\),/);
  assert.doesNotMatch(rowRegion, /targetDeviceKey: selectedKey/);
  assert.match(toggleRegion, /toast\('warn', GPU_NOT_CONNECTED_MESSAGE/);
});

test('no optimistic toggle: the button keeps the persisted state until the write repaints', () => {
  const wantIndex = rowRegion.indexOf('const wantActive = !switchState.checked;');
  const writeIndex = rowRegion.indexOf('void onToggleActive(');
  assert.ok(wantIndex >= 0 && writeIndex > wantIndex, 'the next state is derived from the persisted read before the write');
  assert.doesNotMatch(rowRegion, /\.checked = /);
  assert.doesNotMatch(rowRegion, /setAttribute\('aria-checked'/);
});

test('ON runs the existing load path and OFF runs only the shared deactivation', () => {
  assert.match(toggleRegion, /await runActiveProfileToggle\(wantActive, \{/);
  assert.match(toggleRegion, /activate: \(\) => onLoad\(p, \(\) => \{\}\)/);
  assert.match(toggleRegion, /deactivate: \(\) => deactivateProfileOnGpu\(\{/);
  assert.match(toggleRegion, /profilesList: api\.profilesList,/);
  assert.match(toggleRegion, /profilesSettingsSave: api\.profilesSettingsSave,/);
  assert.match(toggleRegion, /trayRebuild: api\.trayRebuild,/);
  assert.doesNotMatch(toggleRegion, /applySettings|resetToDefaults|profilesActivateSnapshot/);
  // The only apply/reset calls in the page stay inside the load path.
  for (const match of profilesSource.matchAll(/applySettings|resetToDefaults/g)) {
    assert.ok(match.index >= profilesSource.indexOf(onLoadRegion)
      && match.index < profilesSource.indexOf(onLoadRegion) + onLoadRegion.length,
    'apply/reset outside the load path at offset ' + match.index);
  }
});

test('busy state is per row plus one page-level write guard', () => {
  assert.match(profilesSource, /const profileWriteGuard: \{ inFlight: boolean \} = \{ inFlight: false \};/);
  assert.match(toggleRegion, /if \(profileWriteGuard\.inFlight\) return;/);
  assert.match(toggleRegion, /guard: profileWriteGuard,/);
  assert.match(toggleRegion, /render: renderList,/);
  // Only the runner releases the guard it acquired: the page must never clear
  // a guard owned by another in-flight toggle.
  assert.doesNotMatch(toggleRegion, /profileWriteGuard\.inFlight = false/);
  const catalogIndex = toggleRegion.indexOf('await resolveGameProfileActiveForGpu(targetGpuKey)');
  const guardIndex = toggleRegion.indexOf('if (profileWriteGuard.inFlight) return;');
  const runnerIndex = toggleRegion.indexOf('await runActiveProfileToggle(');
  assert.ok(catalogIndex >= 0 && guardIndex > catalogIndex && runnerIndex > guardIndex,
    'the catalog await happens before the guard check, which is before the runner');
  assert.match(rowRegion, /let rowBusy = false;/);
  assert.match(rowRegion, /if \(rowBusy\) return;/);
  assert.match(rowRegion, /rowBusy = true;/);
  assert.match(toggleRegion, /copy\.textContent = wantActive \? 'Applying\.\.\.' : 'Deactivating\.\.\.';/);
  assert.match(toggleRegion, /control\.setAttribute\('aria-busy', 'true'\);/);
});

test('a completed toggle repaints after releasing the guard, so the switches are enabled', async () => {
  const scenarios = [
    { name: 'activated', wantActive: true },
    { name: 'deactivated', wantActive: false },
    { name: 'failed', wantActive: false, deactivate: async () => ({ ok: false, error: 'still active' }) },
    { name: 'refused', wantActive: false, gameProfileActive: true },
  ];
  for (const scenario of scenarios) {
    const guard = { inFlight: false };
    const repaints = [];
    const paint = () => repaints.push(activeProfileSwitchState(switchInput({ pageBusy: guard.inFlight })).disabled);
    await runActiveProfileToggle(scenario.wantActive, {
      activate: async () => {},
      deactivate: scenario.deactivate ?? (async () => ({ ok: true, ocOnBootDisabled: false })),
      // The real refresh() re-renders synchronously, while the guard is held.
      refresh: async () => { paint(); },
      trayRebuild: async () => ({ ok: true }),
      toast: () => {},
      gameProfileActive: scenario.gameProfileActive === true,
      restoreResolvable: false,
      guard,
      render: paint,
    });
    assert.equal(guard.inFlight, false, scenario.name + ': guard released');
    assert.equal(repaints.at(-1), false, scenario.name + ': the final repaint has enabled switches');
    assert.ok(repaints.slice(0, -1).every((disabled) => disabled === true),
      scenario.name + ': the refresh repaint still saw the held guard');
  }
});

test('a second toggle cannot start while the guard is held', async () => {
  const guard = { inFlight: true };
  let deactivations = 0;
  const outcome = await runActiveProfileToggle(false, {
    activate: async () => {},
    deactivate: async () => { deactivations += 1; return { ok: true, ocOnBootDisabled: false }; },
    refresh: async () => {},
    trayRebuild: async () => ({ ok: true }),
    toast: () => {},
    guard,
  });
  assert.equal(outcome, 'busy');
  assert.equal(deactivations, 0);
  assert.equal(guard.inFlight, true, 'the owner keeps the guard');
});

test('an overlapping toggle that loses the race leaves the owner guard held', async () => {
  const guard = { inFlight: false };
  let releaseOwner;
  const ownerGate = new Promise((resolve) => { releaseOwner = resolve; });
  let deactivations = 0;
  const ownerDeps = {
    activate: async () => {},
    deactivate: async () => { deactivations += 1; await ownerGate; return { ok: true, ocOnBootDisabled: false }; },
    refresh: async () => {},
    trayRebuild: async () => ({ ok: true }),
    toast: () => {},
    guard,
  };
  const owner = runActiveProfileToggle(false, ownerDeps);
  // Let the owner acquire synchronously and park inside deactivate.
  await Promise.resolve();
  assert.equal(guard.inFlight, true);

  const loser = await runActiveProfileToggle(false, {
    ...ownerDeps,
    deactivate: async () => { deactivations += 1; return { ok: true, ocOnBootDisabled: false }; },
  });
  assert.equal(loser, 'busy');
  assert.equal(deactivations, 1, 'the loser never writes');
  assert.equal(guard.inFlight, true, 'the loser never clears the owner guard');

  releaseOwner();
  assert.equal(await owner, 'deactivated');
  assert.equal(guard.inFlight, false, 'the owner releases it after its final repaint');
  assert.equal(deactivations, 1);
});

test('duplicate IDs and the game rule flow through the switch model', () => {
  assert.match(rowRegion, /const ambiguousId = envelope\.profiles\.filter\(\(candidate\) => candidate\.id === p\.id\)\.length !== 1;/);
  assert.match(rowRegion, /duplicateId: ambiguousId,/);
  assert.match(rowRegion, /gameProfileActive: gameProfileUsesGpu\(gameCatalogSession\.settings, targetGpuKey\),/);
  assert.match(rowRegion, /restoreResolvable: GAME_PROFILE_RESTORE_RESOLVABLE,/);
  assert.match(toggleRegion, /restoreResolvable: GAME_PROFILE_RESTORE_RESOLVABLE,/);
  assert.match(profilesSource, /const GAME_PROFILE_RESTORE_RESOLVABLE = false;/);
  assert.match(toggleRegion, /const gameProfileActive = wantActive \? false : await resolveGameProfileActiveForGpu\(targetGpuKey\);/);
  assert.match(toggleRegion, /gameProfileActive,\n      restoreResolvable:/);
});

test('legacy keyless rows carry the global hint into the deactivation copy', () => {
  assert.match(rowRegion, /const switchNoteText = \[switchReason, switchState\.hint\]\.filter\(Boolean\)\.join\(' '\) \|\| null/);
  assert.match(rowRegion, /onToggleActive\(p, wantActive, switchButton, switchCopy, targetDevice, switchState\.globalLegacy\)/);
  const global = activeProfileSwitchState(switchInput({
    settings: { activeProfileIds: {}, activeProfileId: 'legacy', ocOnBoot: false },
    profiles: [profile('legacy', null)],
    profile: profile('legacy', null),
  }));
  assert.equal(global.checked, true);
  assert.match(global.hint, /every GPU/);
  assert.match(global.title, /^Deactivate globally;/);
});

test('the Active filter drops a row once its mapping is gone', () => {
  const profiles = [profile('a', 'gpuA')];
  const before = { activeProfileIds: { gpuA: 'a' }, activeProfileId: 'a', ocOnBoot: false };
  const after = { activeProfileIds: {}, activeProfileId: null, ocOnBoot: false };
  assert.equal(validActiveProfiles(before, profiles).length, 1);
  assert.equal(validActiveProfiles(after, profiles).length, 0);
  assert.match(profilesSource, /\.filter\(\(p\) => showFilter === 'all' \|\| activeRows\.has\(p\)\)/);
  assert.match(profilesSource, /'No profiles match the current filter.'/);
});

test('ON activates while OFF deactivates, and a failed OFF keeps the persisted switch ON', async () => {
  const calls = { activate: 0, deactivate: 0 };
  const base = {
    activate: async () => { calls.activate += 1; },
    deactivate: async () => { calls.deactivate += 1; return { ok: true, ocOnBootDisabled: false }; },
    refresh: async () => {},
    trayRebuild: async () => ({ ok: true }),
    toast: () => {},
  };
  assert.equal(await runActiveProfileToggle(true, base), 'activated');
  assert.deepEqual(calls, { activate: 1, deactivate: 0 });
  assert.equal(await runActiveProfileToggle(false, base), 'deactivated');
  assert.deepEqual(calls, { activate: 1, deactivate: 1 });

  const settings = { activeProfileIds: { gpuA: 'a' }, activeProfileId: 'a', ocOnBoot: false };
  const profiles = [profile('a', 'gpuA')];
  const failed = await deactivateProfileOnGpu({
    profilesList: async () => ({ settings, profiles }),
    profilesSettingsSave: async () => settings,
    trayRebuild: async () => ({ ok: true }),
  }, 'gpuA');
  assert.equal(failed.ok, false);
  const row = activeProfileSwitchState(switchInput({ settings, profiles: [profile('a', 'gpuA')] }));
  assert.equal(row.checked, true, 'the untouched mapping still renders the switch ON');
});

test('the game rule refuses OFF with the pinned message and allows it when restore is proven', async () => {
  let deactivations = 0;
  const deps = {
    activate: async () => {},
    deactivate: async () => { deactivations += 1; return { ok: true, ocOnBootDisabled: false }; },
    refresh: async () => {},
    trayRebuild: async () => ({ ok: true }),
    toast: () => {},
    gameProfileActive: true,
    restoreResolvable: false,
  };
  assert.equal(await runActiveProfileToggle(false, deps), 'refused');
  assert.equal(deactivations, 0);
  assert.equal((await runActiveProfileToggle(false, { ...deps, restoreResolvable: true })), 'deactivated');
  assert.equal(deactivations, 1);
  assert.match(GAME_PROFILE_DEACTIVATION_MESSAGE, /Deactivate after the game exits\./);
});
