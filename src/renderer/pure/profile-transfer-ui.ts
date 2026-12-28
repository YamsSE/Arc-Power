// Arc Power - profile file transfer decisions (pure, DOM-free).

export const PROFILE_TRANSFER_EXPORT_ARIA = 'Export profiles';
export const PROFILE_TRANSFER_IMPORT_ARIA = 'Import profiles';
export const PROFILE_TRANSFER_EXPORT_TITLE = 'Export tuning profiles to a JSON file using the Windows save dialog';
export const PROFILE_TRANSFER_IMPORT_TITLE = 'Import tuning profiles from a JSON file using the Windows open dialog';
export const PROFILE_TRANSFER_EXPORT_LABEL = 'Export';
export const PROFILE_TRANSFER_IMPORT_LABEL = 'Import';
export const PROFILE_TRANSFER_EXPORTING_LABEL = 'Exporting\u2026';
export const PROFILE_TRANSFER_IMPORTING_LABEL = 'Importing\u2026';

const UNEXPECTED_REPLY = 'Unexpected profile transfer reply.';

export type ProfileTransferAction = 'export' | 'import';
export type ProfileTransferBusy = ProfileTransferAction | null;

export interface ProfileTransferToast {
  kind: 'success' | 'error' | 'warn' | 'info';
  title: string;
  message: string;
}

export interface ProfileTransferEnvelope {
  profiles: unknown[];
  settings: Record<string, unknown>;
}

export interface ProfileTransferOutcome {
  kind: 'cancel' | 'settled' | 'reject';
  toast: ProfileTransferToast | null;
  refresh: boolean;
  statusText: string | null;
  focus: ProfileTransferAction;
  envelope: ProfileTransferEnvelope | null;
}

export interface ProfileTransferButtonView {
  label: string;
  ariaDisabled: boolean;
  busy: boolean;
}

export interface ProfileTransferButtonState {
  exportButton: ProfileTransferButtonView;
  importButton: ProfileTransferButtonView;
}

export function profileTransferMode(input: {
  backend: string | null | undefined;
  hasExportFile: boolean;
  hasImportFile: boolean;
}): 'native' | 'mock' {
  if (input.backend === 'mock' || input.hasExportFile !== true || input.hasImportFile !== true) return 'mock';
  return 'native';
}

export function profileTransferButtonState(busy: ProfileTransferBusy): ProfileTransferButtonState {
  const active = busy === 'export' || busy === 'import';
  return {
    exportButton: {
      label: busy === 'export' ? PROFILE_TRANSFER_EXPORTING_LABEL : PROFILE_TRANSFER_EXPORT_LABEL,
      ariaDisabled: active,
      busy: active,
    },
    importButton: {
      label: busy === 'import' ? PROFILE_TRANSFER_IMPORTING_LABEL : PROFILE_TRANSFER_IMPORT_LABEL,
      ariaDisabled: active,
      busy: active,
    },
  };
}

export function profileTransferMockToast(action: ProfileTransferAction): ProfileTransferToast {
  if (action === 'export') {
    return {
      kind: 'info',
      title: 'Profile export needs the installed app',
      message: 'Mock mode has no Windows file dialog. Export is available in the installed Arc Power app.',
    };
  }
  return {
    kind: 'info',
    title: 'Profile import needs the installed app',
    message: 'Mock mode has no Windows file dialog. Import is available in the installed Arc Power app.',
  };
}

export function profileTransferRejection(action: ProfileTransferAction, message: string): ProfileTransferOutcome {
  return {
    kind: 'reject',
    toast: {
      kind: 'error',
      title: action === 'export' ? 'Profile export failed' : 'Profile import failed',
      message,
    },
    refresh: false,
    statusText: null,
    focus: action,
    envelope: null,
  };
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === 'object' && !Array.isArray(value);
}

function isSafeCount(value: unknown): value is number {
  return typeof value === 'number' && Number.isSafeInteger(value) && value >= 0;
}

function cancelOutcome(action: ProfileTransferAction): ProfileTransferOutcome {
  return {
    kind: 'cancel',
    toast: null,
    refresh: false,
    statusText: action === 'export' ? 'Export canceled.' : 'Import canceled.',
    focus: action,
    envelope: null,
  };
}

function unexpectedOutcome(action: ProfileTransferAction): ProfileTransferOutcome {
  return profileTransferRejection(action, UNEXPECTED_REPLY);
}

export function profileTransferExportOutcome(reply: unknown): ProfileTransferOutcome {
  if (!isRecord(reply)) return unexpectedOutcome('export');
  if (reply.canceled === true) return cancelOutcome('export');
  if (reply.canceled !== false) return unexpectedOutcome('export');
  return {
    kind: 'settled',
    toast: {
      kind: 'success',
      title: 'Profiles exported',
      message: 'The export contains no credentials or machine paths.',
    },
    refresh: false,
    statusText: null,
    focus: 'export',
    envelope: null,
  };
}

function successImportMessage(imported: number, skipped: unknown[], orphaned: unknown[], warnings: unknown[]): string {
  const clauses = [imported === 1 ? '1 profile imported.' : `${imported} profiles imported.`];
  if (skipped.length > 0) clauses.push(`${skipped.length} skipped (a newer profile with the same ID already exists).`);
  if (orphaned.length > 0) clauses.push(`${orphaned.length} kept but not linked to a GPU on this PC.`);
  if (warnings.length > 0) clauses.push(`${warnings.length} profile link warning(s); review the imported profiles.`);
  return clauses.join(' ');
}

export function profileTransferImportOutcome(reply: unknown): ProfileTransferOutcome {
  if (!isRecord(reply)) return unexpectedOutcome('import');
  if (reply.canceled === true) return cancelOutcome('import');
  if (reply.canceled !== false) return unexpectedOutcome('import');
  if (!isSafeCount(reply.imported)) return unexpectedOutcome('import');
  if (!Array.isArray(reply.skipped) || !Array.isArray(reply.orphaned) || !Array.isArray(reply.identityWarnings)) {
    return unexpectedOutcome('import');
  }
  if (!Array.isArray(reply.profiles) || !isRecord(reply.settings)) return unexpectedOutcome('import');

  const imported = reply.imported;
  const skipped = reply.skipped;
  const orphaned = reply.orphaned;
  const warnings = reply.identityWarnings;
  const envelope = { profiles: reply.profiles, settings: reply.settings };
  const settled = (toast: ProfileTransferToast): ProfileTransferOutcome => ({
    kind: 'settled',
    toast,
    refresh: true,
    statusText: null,
    focus: 'import',
    envelope,
  });

  if (imported > 0) {
    return settled({
      kind: 'success',
      title: 'Profiles imported',
      message: successImportMessage(imported, skipped, orphaned, warnings),
    });
  }
  if (skipped.length > 0) {
    return settled({
      kind: 'warn',
      title: 'No profiles imported',
      message: `${skipped.length} profile(s) skipped because a newer profile with the same ID already exists.`,
    });
  }
  if (orphaned.length > 0) {
    const message = warnings.length > 0
      ? `${orphaned.length} kept but not linked to a GPU on this PC. ${warnings.length} profile link warning(s); review the imported profiles.`
      : `${orphaned.length} kept but not linked to a GPU on this PC.`;
    return settled({
      kind: 'warn',
      title: 'No profiles applied',
      message,
    });
  }
  return settled({
    kind: 'info',
    title: 'Nothing to import',
    message: 'The file contains no profiles.',
  });
}