// Recording page section-collapse preferences. A local UI preference (like the
// sidebar width in app.ts, the hidden-tabs store in pure/hidden-tabs.ts and
// the Tuning sections in pure/tuning-sections.ts), so it stays in
// localStorage and out of the native settings envelope: the collapsed state
// is presentation only, both surfaces (Electron + Tauri WebView2) keep a
// per-user localStorage, and no native code changes. Default is EXPANDED
// (the pre-collapse behaviour) for every section.

export const RECORDING_SECTION_IDS = ['capture', 'quality', 'replay', 'files', 'audio'] as const;

export type RecordingSectionId = (typeof RECORDING_SECTION_IDS)[number];

const STORAGE_KEYS: Record<RecordingSectionId, string> = {
  capture: 'arcpower.recording.captureCollapsed.v1',
  quality: 'arcpower.recording.qualityCollapsed.v1',
  replay: 'arcpower.recording.replayCollapsed.v1',
  files: 'arcpower.recording.filesCollapsed.v1',
  audio: 'arcpower.recording.audioCollapsed.v1',
};

type Reader = Pick<Storage, 'getItem'>;
type Writer = Pick<Storage, 'setItem'>;

export function readRecordingSectionCollapsed(
  section: RecordingSectionId,
  storage: Reader = localStorage,
): boolean {
  try {
    return storage.getItem(STORAGE_KEYS[section]) === 'true';
  } catch {
    return false;
  }
}

export function writeRecordingSectionCollapsed(
  section: RecordingSectionId,
  collapsed: boolean,
  storage: Writer = localStorage,
): void {
  try {
    storage.setItem(STORAGE_KEYS[section], collapsed ? 'true' : 'false');
  } catch {
    // Storage unavailable (private mode / quota): the toggle still works for
    // this session; the preference just does not survive a relaunch.
  }
}
