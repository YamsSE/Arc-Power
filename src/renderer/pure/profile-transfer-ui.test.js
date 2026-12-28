import test from 'node:test';
import assert from 'node:assert/strict';
import {
  PROFILE_TRANSFER_EXPORT_ARIA,
  PROFILE_TRANSFER_EXPORT_LABEL,
  PROFILE_TRANSFER_EXPORT_TITLE,
  PROFILE_TRANSFER_EXPORTING_LABEL,
  PROFILE_TRANSFER_IMPORT_ARIA,
  PROFILE_TRANSFER_IMPORT_LABEL,
  PROFILE_TRANSFER_IMPORT_TITLE,
  PROFILE_TRANSFER_IMPORTING_LABEL,
  profileTransferButtonState,
  profileTransferExportOutcome,
  profileTransferImportOutcome,
  profileTransferMockToast,
  profileTransferMode,
  profileTransferRejection,
} from './profile-transfer-ui.ts';

const UNEXPECTED = 'Unexpected profile transfer reply.';
const EXPORT_SUCCESS = 'The export contains no credentials or machine paths.';
const EMPTY_TITLE = 'Nothing to import';
const EMPTY_MESSAGE = 'The file contains no profiles.';
const ORPHAN_CLAUSE = 'kept but not linked';

function importReply(overrides = {}) {
  return {
    canceled: false,
    imported: 0,
    skipped: [],
    orphaned: [],
    identityWarnings: [],
    profiles: [{ id: 'p' }],
    settings: { ocOnBoot: false },
    ...overrides,
  };
}

function assertReject(outcome, action) {
  assert.equal(outcome.kind, 'reject');
  assert.equal(outcome.refresh, false);
  assert.equal(outcome.statusText, null);
  assert.equal(outcome.envelope, null);
  assert.equal(outcome.focus, action);
  assert.equal(outcome.toast.kind, 'error');
  assert.equal(outcome.toast.title, action === 'export' ? 'Profile export failed' : 'Profile import failed');
  assert.equal(outcome.toast.message, UNEXPECTED);
  assert.notEqual(outcome.toast.title, EMPTY_TITLE);
  assert.notEqual(outcome.toast.message, EMPTY_MESSAGE);
}

test('profile transfer constants are the decided product sentences', () => {
  assert.equal(PROFILE_TRANSFER_EXPORT_ARIA, 'Export profiles');
  assert.equal(PROFILE_TRANSFER_IMPORT_ARIA, 'Import profiles');
  assert.equal(PROFILE_TRANSFER_EXPORT_TITLE, 'Export tuning profiles to a JSON file using the Windows save dialog');
  assert.equal(PROFILE_TRANSFER_IMPORT_TITLE, 'Import tuning profiles from a JSON file using the Windows open dialog');
  assert.equal(PROFILE_TRANSFER_EXPORT_LABEL, 'Export');
  assert.equal(PROFILE_TRANSFER_IMPORT_LABEL, 'Import');
  assert.equal(PROFILE_TRANSFER_EXPORTING_LABEL, 'Exporting\u2026');
  assert.equal(PROFILE_TRANSFER_IMPORTING_LABEL, 'Importing\u2026');
  assert.equal(PROFILE_TRANSFER_EXPORTING_LABEL.includes('...'), false);
  assert.equal(PROFILE_TRANSFER_IMPORTING_LABEL.includes('...'), false);
  assert.equal(PROFILE_TRANSFER_EXPORTING_LABEL.codePointAt('Exporting'.length), 0x2026);
});

test('profile transfer mode is native only when the backend is not mock and both file methods exist', () => {
  assert.equal(profileTransferMode({ backend: 'mock', hasExportFile: true, hasImportFile: true }), 'mock');
  assert.equal(profileTransferMode({ backend: 'native', hasExportFile: true, hasImportFile: true }), 'native');
  assert.equal(profileTransferMode({ backend: null, hasExportFile: true, hasImportFile: true }), 'native');
  assert.equal(profileTransferMode({ backend: undefined, hasExportFile: true, hasImportFile: true }), 'native');
  assert.equal(profileTransferMode({ backend: 'native', hasExportFile: false, hasImportFile: true }), 'mock');
  assert.equal(profileTransferMode({ backend: 'native', hasExportFile: true, hasImportFile: false }), 'mock');
  assert.equal(profileTransferMode({ backend: null, hasExportFile: false, hasImportFile: false }), 'mock');
});

test('profile transfer button state idles both buttons and marks both busy for the active transfer', () => {
  const idle = profileTransferButtonState(null);
  assert.equal(idle.exportButton.label, 'Export');
  assert.equal(idle.importButton.label, 'Import');
  assert.equal(idle.exportButton.ariaDisabled, false);
  assert.equal(idle.importButton.ariaDisabled, false);
  assert.equal(idle.exportButton.busy, false);
  assert.equal(idle.importButton.busy, false);

  const exporting = profileTransferButtonState('export');
  assert.equal(exporting.exportButton.label, 'Exporting\u2026');
  assert.equal(exporting.importButton.label, 'Import');
  assert.equal(exporting.exportButton.label.includes('...'), false);
  assert.equal(exporting.exportButton.label.codePointAt('Exporting'.length), 0x2026);
  assert.equal(exporting.exportButton.ariaDisabled, true);
  assert.equal(exporting.importButton.ariaDisabled, true);
  assert.equal(exporting.exportButton.busy, true);
  assert.equal(exporting.importButton.busy, true);

  const importing = profileTransferButtonState('import');
  assert.equal(importing.exportButton.label, 'Export');
  assert.equal(importing.importButton.label, 'Importing\u2026');
  assert.equal(importing.importButton.label.includes('...'), false);
  assert.equal(importing.importButton.label.codePointAt('Importing'.length), 0x2026);
  assert.equal(importing.exportButton.ariaDisabled, true);
  assert.equal(importing.importButton.ariaDisabled, true);
  assert.equal(importing.exportButton.busy, true);
  assert.equal(importing.importButton.busy, true);
});

test('mock transfer toasts use the installed-app info copy', () => {
  assert.deepEqual(profileTransferMockToast('export'), {
    kind: 'info',
    title: 'Profile export needs the installed app',
    message: 'Mock mode has no Windows file dialog. Export is available in the installed Arc Power app.',
  });
  assert.deepEqual(profileTransferMockToast('import'), {
    kind: 'info',
    title: 'Profile import needs the installed app',
    message: 'Mock mode has no Windows file dialog. Import is available in the installed Arc Power app.',
  });
});

test('export cancel ignores extra fields and does not refresh', () => {
  const outcome = profileTransferExportOutcome({ canceled: true, path: 'C:\\secret' });
  assert.equal(outcome.kind, 'cancel');
  assert.equal(outcome.toast, null);
  assert.equal(outcome.refresh, false);
  assert.equal(outcome.focus, 'export');
  assert.equal(outcome.statusText, 'Export canceled.');
  assert.equal(outcome.envelope, null);
  assert.equal(JSON.stringify(outcome).includes('secret'), false);
});

test('export success ignores path and does not refresh', () => {
  const outcome = profileTransferExportOutcome({ canceled: false, path: 'C:\\secret' });
  assert.equal(outcome.kind, 'settled');
  assert.equal(outcome.refresh, false);
  assert.equal(outcome.envelope, null);
  assert.equal(outcome.focus, 'export');
  assert.equal(outcome.statusText, null);
  assert.equal(outcome.toast.kind, 'success');
  assert.equal(outcome.toast.title, 'Profiles exported');
  assert.equal(outcome.toast.message, EXPORT_SUCCESS);
  assert.equal(JSON.stringify(outcome).includes('secret'), false);
});

test('unrecognized export replies reject without refreshing', () => {
  for (const reply of [null, {}, { canceled: 'false' }]) {
    assertReject(profileTransferExportOutcome(reply), 'export');
  }
});

test('import cancel does not refresh or toast', () => {
  const outcome = profileTransferImportOutcome(importReply({ canceled: true, imported: 3 }));
  assert.equal(outcome.kind, 'cancel');
  assert.equal(outcome.toast, null);
  assert.equal(outcome.refresh, false);
  assert.equal(outcome.focus, 'import');
  assert.equal(outcome.statusText, 'Import canceled.');
  assert.equal(outcome.envelope, null);
});

test('import success uses the count and only the non-empty clauses', () => {
  const one = profileTransferImportOutcome(importReply({ imported: 1 }));
  assert.equal(one.kind, 'settled');
  assert.equal(one.refresh, true);
  assert.equal(one.focus, 'import');
  assert.equal(one.statusText, null);
  assert.equal(one.toast.kind, 'success');
  assert.equal(one.toast.title, 'Profiles imported');
  assert.equal(one.toast.message, '1 profile imported.');
  assert.deepEqual(one.envelope, { profiles: [{ id: 'p' }], settings: { ocOnBoot: false } });

  assert.equal(profileTransferImportOutcome(importReply({ imported: 2 })).toast.message, '2 profiles imported.');

  const all = profileTransferImportOutcome(importReply({
    imported: 1,
    skipped: ['a'],
    orphaned: ['b'],
    identityWarnings: [{}],
  }));
  assert.equal(all.toast.message, '1 profile imported. 1 skipped (a newer profile with the same ID already exists). 1 kept but not linked to a GPU on this PC. 1 profile link warning(s); review the imported profiles.');

  const skippedOnlyOnSuccess = profileTransferImportOutcome(importReply({
    imported: 2,
    skipped: ['a', 'b'],
  }));
  assert.equal(skippedOnlyOnSuccess.toast.message, '2 profiles imported. 2 skipped (a newer profile with the same ID already exists).');
  assert.equal(skippedOnlyOnSuccess.toast.message.includes('a newer profile with the same ID already exists'), true);

  const warningsOnly = profileTransferImportOutcome(importReply({
    imported: 1,
    identityWarnings: [{}, {}, {}, {}],
  }));
  assert.equal(warningsOnly.toast.message, '1 profile imported. 4 profile link warning(s); review the imported profiles.');

  const appliedEmpty = profileTransferImportOutcome(importReply({ imported: 2, applied: [] }));
  assert.equal(appliedEmpty.toast.message, '2 profiles imported.');
  assert.equal(appliedEmpty.refresh, true);
});

test('a path on a successful import does not appear in the message or envelope', () => {
  const outcome = profileTransferImportOutcome(importReply({ imported: 1, path: 'C:\\secret\\file.json' }));
  assert.equal(outcome.toast.message, '1 profile imported.');
  assert.equal(outcome.toast.message.includes('secret'), false);
  assert.equal(JSON.stringify(outcome.envelope).includes('secret'), false);
});

test('skipped-only import stays skipped-only even when orphans or warnings are present', () => {
  const mixed = profileTransferImportOutcome(importReply({
    imported: 0,
    skipped: ['a'],
    orphaned: ['b', 'c'],
    identityWarnings: [{}, {}, {}],
  }));
  assert.equal(mixed.kind, 'settled');
  assert.equal(mixed.toast.kind, 'warn');
  assert.equal(mixed.toast.title, 'No profiles imported');
  assert.equal(mixed.toast.message, '1 profile(s) skipped because a newer profile with the same ID already exists.');
  assert.equal(mixed.refresh, true);
  assert.equal(mixed.focus, 'import');
  assert.equal(mixed.toast.message.includes(ORPHAN_CLAUSE), false);
  assert.equal(mixed.toast.message.includes('warning'), false);
  assert.deepEqual(mixed.envelope.profiles, [{ id: 'p' }]);

  const two = profileTransferImportOutcome(importReply({ imported: 0, skipped: ['a', 'b'] }));
  assert.equal(two.toast.kind, 'warn');
  assert.equal(two.toast.title, 'No profiles imported');
  assert.equal(two.toast.message, '2 profile(s) skipped because a newer profile with the same ID already exists.');
  assert.equal(two.refresh, true);
});

test('orphan-only import warns that profiles were kept but not linked', () => {
  const one = profileTransferImportOutcome(importReply({ imported: 0, orphaned: ['a'] }));
  assert.equal(one.kind, 'settled');
  assert.equal(one.toast.kind, 'warn');
  assert.equal(one.toast.title, 'No profiles applied');
  assert.equal(one.toast.message, '1 kept but not linked to a GPU on this PC.');
  assert.equal(one.refresh, true);
  assert.equal(one.focus, 'import');
  assert.notEqual(one.toast.title, EMPTY_TITLE);
  assert.notEqual(one.toast.message, EMPTY_MESSAGE);

  const withWarnings = profileTransferImportOutcome(importReply({
    imported: 0,
    orphaned: ['a', 'b', 'c'],
    identityWarnings: [{}, {}],
  }));
  assert.equal(withWarnings.toast.kind, 'warn');
  assert.equal(withWarnings.toast.title, 'No profiles applied');
  assert.equal(withWarnings.toast.message, '3 kept but not linked to a GPU on this PC. 2 profile link warning(s); review the imported profiles.');

  const singularWarning = profileTransferImportOutcome(importReply({
    imported: 0,
    orphaned: ['a'],
    identityWarnings: [{}],
  }));
  assert.equal(singularWarning.toast.message, '1 kept but not linked to a GPU on this PC. 1 profile link warning(s); review the imported profiles.');
  assert.equal(singularWarning.toast.message.includes('warning(s)'), true);
});

test('an empty import file stays the empty-file info toast even when warnings are present', () => {
  const empty = profileTransferImportOutcome(importReply());
  assert.equal(empty.kind, 'settled');
  assert.equal(empty.toast.kind, 'info');
  assert.equal(empty.toast.title, EMPTY_TITLE);
  assert.equal(empty.toast.message, EMPTY_MESSAGE);
  assert.equal(empty.refresh, true);
  assert.equal(empty.focus, 'import');
  assert.equal(empty.statusText, null);
  assert.deepEqual(empty.envelope, { profiles: [{ id: 'p' }], settings: { ocOnBoot: false } });

  const warningsOnly = profileTransferImportOutcome(importReply({ identityWarnings: [{}, {}] }));
  assert.equal(warningsOnly.toast.kind, 'info');
  assert.equal(warningsOnly.toast.title, EMPTY_TITLE);
  assert.equal(warningsOnly.toast.message, EMPTY_MESSAGE);
  assert.equal(warningsOnly.refresh, true);
  assert.equal(warningsOnly.toast.message.includes('warning'), false);
});

test('malformed import replies reject instead of taking the empty-file branch', () => {
  const missing = importReply();
  delete missing.skipped;
  const cases = [
    missing,
    importReply({ skipped: 'nope' }),
    importReply({ orphaned: null }),
    importReply({ identityWarnings: {} }),
    importReply({ profiles: null }),
    importReply({ settings: null }),
    importReply({ settings: [] }),
    importReply({ imported: '0' }),
    importReply({ imported: 1.5 }),
    importReply({ imported: -1 }),
    importReply({ imported: Number.NaN }),
    [],
  ];
  for (const reply of cases) {
    assertReject(profileTransferImportOutcome(reply), 'import');
  }
});

test('profile transfer rejection copies the channel message verbatim', () => {
  const message = 'Access is denied. (os error 5) C:\\Users\\Yams\\file.json';
  const denied = profileTransferRejection('import', message);
  assert.equal(denied.kind, 'reject');
  assert.equal(denied.toast.kind, 'error');
  assert.equal(denied.toast.title, 'Profile import failed');
  assert.equal(denied.toast.message, message);
  assert.equal(denied.refresh, false);
  assert.equal(denied.statusText, null);
  assert.equal(denied.focus, 'import');

  const empty = profileTransferRejection('export', '');
  assert.equal(empty.toast.title, 'Profile export failed');
  assert.equal(empty.toast.message, '');
  assert.equal(empty.refresh, false);
  assert.equal(empty.focus, 'export');
});