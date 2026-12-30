// Arc Power - renderer-side Intel driver download controller.
//
// One module-level controller owns exactly ONE onIntelDriverDownloadProgress
// subscription and tracks per-kind ('arc' | 'pro') download state for the
// update dialog, Driver Library page, Dashboard Intel notice and the shell
// indicator (Slice 3). Subscriber notifications are coalesced (rAF, or a
// 100 ms fallback => at most 10 Hz) and progress ticks never touch the Store.
//
// Public surface (stable for Slice 3 shell indicator):
//   initDriverDownloads()                 idempotent init: progress listener,
//                                         visibility/focus resync triggers,
//                                         initial resync.
//   getDriverDownload(kind)               per-kind immutable snapshot.
//   getDriverDownloads()                  both kinds keyed arc/pro.
//   subscribeDriverDownloads(listener)    coalesced state notifications;
//                                         returns the unsubscribe function.
//   startDriverDownload(kind, version, options)
//                                         dedupes active/ready, requires
//                                         acceptedIntelLicense, resolves with
//                                         the settled snapshot (download
//                                         failure is carried by status/error,
//                                         not a rejected promise).
//   cancelDriverDownload(kind)            cancels the active backend transfer.
//   resyncDriverDownloads()               intelDriverDownloadActive() snapshot
//                                         plus intelDriverDownloadStatus() for
//                                         a tracked version that vanished.
//   markDriverDownloadReady(kind, version, sizeBytes?)
//   markDriverDownloadInstalled(kind, version?)
//   clearDriverDownload(kind, version?)
//   isDriverDownloadActive(state)         preparing/downloading predicate.
//   isDriverDownloadReady(state)          verified-ready predicate.
//   driverDownloadActiveLabel(percent)    shared "Downloading... N% - View".
//   createDriverDownloadController(api, options)  factory for tests.

import { api } from './ipc.ts';
import type { IntelDriverActiveDownload, IntelDriverDownloadProgress } from './arcpower.d.ts';
import type { IntelDriverKind, IntelDriverRelease } from './pure/intel-driver-updates.ts';

export type DriverDownloadStatus = 'idle' | 'preparing' | 'downloading' | 'ready' | 'error' | 'cancelled';

export interface DriverDownloadState {
  readonly kind: IntelDriverKind;
  readonly status: DriverDownloadStatus;
  readonly version: string | null;
  readonly installed: string | null;
  readonly release: IntelDriverRelease | null;
  readonly bytesDownloaded: number;
  readonly totalBytes: number;
  readonly percent: number;
  readonly sizeBytes: number | null;
  readonly error: string | null;
  readonly startedAtMs: number | null;
}

export interface DriverDownloadsSnapshot {
  readonly arc: DriverDownloadState;
  readonly pro: DriverDownloadState;
}

export interface StartDriverDownloadOptions {
  installed?: string | null;
  release?: IntelDriverRelease | null;
  acceptedIntelLicense?: boolean;
}

export interface DriverDownloadApi {
  intelDriverDownloadActive(): Promise<{ downloads: IntelDriverActiveDownload[] }>;
  intelDriverDownloadStatus(kind: IntelDriverKind, version: string): Promise<{ downloaded: boolean; sizeBytes: number | null }>;
  intelDriverDownloadStart(kind: IntelDriverKind, version: string, acceptedIntelLicense: boolean): Promise<{ downloaded: true; sizeBytes: number }>;
  intelDriverDownloadCancel(kind: IntelDriverKind): Promise<{ cancelled: boolean }>;
  onIntelDriverDownloadProgress(listener: (progress: IntelDriverDownloadProgress) => void): () => void;
}

export interface DriverDownloadControllerOptions {
  /** Coalescing scheduler; defaults to rAF or a 100 ms timeout (<= 10 Hz). */
  scheduleNotify?: (flush: () => void) => () => void;
  /** Registers resync triggers (visibilitychange->visible and window focus). */
  subscribeLifecycle?: (trigger: () => void) => () => void;
}

export interface DriverDownloadController {
  init(): void;
  get(kind: IntelDriverKind): DriverDownloadState;
  getDownloads(): DriverDownloadsSnapshot;
  subscribe(listener: (downloads: DriverDownloadsSnapshot) => void): () => void;
  start(kind: IntelDriverKind, version: string, options?: StartDriverDownloadOptions): Promise<DriverDownloadState>;
  cancel(kind: IntelDriverKind): Promise<boolean>;
  resync(): Promise<void>;
  markReady(kind: IntelDriverKind, version: string, sizeBytes?: number | null): void;
  markInstalled(kind: IntelDriverKind, version?: string): void;
  clear(kind: IntelDriverKind, version?: string): void;
  dispose(): void;
}

interface MutableDriverDownloadState {
  kind: IntelDriverKind;
  status: DriverDownloadStatus;
  version: string | null;
  installed: string | null;
  release: IntelDriverRelease | null;
  bytesDownloaded: number;
  totalBytes: number;
  percent: number;
  sizeBytes: number | null;
  error: string | null;
  startedAtMs: number | null;
}

const KINDS: readonly IntelDriverKind[] = ['arc', 'pro'];
const DOWNLOAD_FAILED_MESSAGE = 'The Intel driver download failed. Try again.';
const DOWNLOAD_INCOMPLETE_MESSAGE = 'The Intel driver download did not complete. Try again.';

export const DOWNLOAD_PROGRESS_INTERVAL_MS = 100;

function idleState(kind: IntelDriverKind): MutableDriverDownloadState {
  return {
    kind,
    status: 'idle',
    version: null,
    installed: null,
    release: null,
    bytesDownloaded: 0,
    totalBytes: 0,
    percent: 0,
    sizeBytes: null,
    error: null,
    startedAtMs: null,
  };
}

function snapshotState(state: MutableDriverDownloadState): DriverDownloadState {
  return { ...state };
}

function isActiveStatus(status: DriverDownloadStatus): boolean {
  return status === 'preparing' || status === 'downloading';
}

export function isDriverDownloadActive(state: DriverDownloadState): boolean {
  return isActiveStatus(state.status);
}

export function isDriverDownloadReady(state: DriverDownloadState): boolean {
  return state.status === 'ready';
}

function clampPercent(value: unknown): number {
  const numeric = typeof value === 'number' && Number.isFinite(value) ? value : 0;
  return Math.max(0, Math.min(100, numeric));
}

function finiteNonNegative(value: unknown): number {
  return typeof value === 'number' && Number.isFinite(value) && value >= 0 ? value : 0;
}

function errorText(error: unknown): string {
  if (error instanceof Error && error.message.trim()) return error.message.trim();
  if (typeof error === 'string' && error.trim()) return error.trim();
  return DOWNLOAD_FAILED_MESSAGE;
}

export function driverDownloadActiveLabel(percent: number): string {
  const value = Math.max(0, Math.min(100, Math.round(Number.isFinite(percent) ? percent : 0)));
  return `Downloading... ${value}% - View`;
}

function defaultScheduleNotify(flush: () => void): () => void {
  if (typeof requestAnimationFrame === 'function') {
    const id = requestAnimationFrame(() => flush());
    return () => {
      if (typeof cancelAnimationFrame === 'function') cancelAnimationFrame(id);
    };
  }
  const id = setTimeout(flush, DOWNLOAD_PROGRESS_INTERVAL_MS);
  return () => clearTimeout(id);
}

function defaultSubscribeLifecycle(trigger: () => void): () => void {
  if (typeof document === 'undefined' || typeof window === 'undefined') return () => undefined;
  const removers: Array<() => void> = [];
  const onVisibility = () => {
    if (document.visibilityState === 'visible' || document.hidden === false) trigger();
  };
  const onFocus = () => trigger();
  if (typeof document.addEventListener === 'function' && typeof document.removeEventListener === 'function') {
    document.addEventListener('visibilitychange', onVisibility);
    removers.push(() => document.removeEventListener('visibilitychange', onVisibility));
  }
  if (typeof window.addEventListener === 'function' && typeof window.removeEventListener === 'function') {
    window.addEventListener('focus', onFocus);
    removers.push(() => window.removeEventListener('focus', onFocus));
  }
  return () => { for (const remove of removers) remove(); };
}

function stateEquals(a: MutableDriverDownloadState, b: MutableDriverDownloadState): boolean {
  return a.kind === b.kind
    && a.status === b.status
    && a.version === b.version
    && a.installed === b.installed
    && a.release === b.release
    && a.bytesDownloaded === b.bytesDownloaded
    && a.totalBytes === b.totalBytes
    && a.percent === b.percent
    && a.sizeBytes === b.sizeBytes
    && a.error === b.error
    && a.startedAtMs === b.startedAtMs;
}

export function createDriverDownloadController(
  downloadApi: DriverDownloadApi,
  options: DriverDownloadControllerOptions = {},
): DriverDownloadController {
  const states: Record<IntelDriverKind, MutableDriverDownloadState> = {
    arc: idleState('arc'),
    pro: idleState('pro'),
  };
  const listeners = new Set<(downloads: DriverDownloadsSnapshot) => void>();
  const pendingStarts: Partial<Record<IntelDriverKind, Promise<DriverDownloadState>>> = {};
  const tokens: Record<IntelDriverKind, number> = { arc: 0, pro: 0 };
  const waiters: Record<IntelDriverKind, Array<(state: DriverDownloadState) => void>> = { arc: [], pro: [] };
  const scheduleNotify = options.scheduleNotify ?? defaultScheduleNotify;
  const subscribeLifecycle = options.subscribeLifecycle ?? defaultSubscribeLifecycle;
  let initialized = false;
  let disposed = false;
  let unsubscribeProgress: (() => void) | null = null;
  let unsubscribeLifecycle: (() => void) | null = null;
  let cancelScheduledNotify: (() => void) | null = null;
  let notifyScheduled = false;
  let resyncPromise: Promise<void> | null = null;

  const get = (kind: IntelDriverKind): DriverDownloadState => snapshotState(states[kind]);
  const getDownloads = (): DriverDownloadsSnapshot => ({
    arc: snapshotState(states.arc),
    pro: snapshotState(states.pro),
  });

  const invalidate = (): void => {
    if (disposed || notifyScheduled) return;
    notifyScheduled = true;
    const cancel = scheduleNotify(() => {
      notifyScheduled = false;
      cancelScheduledNotify = null;
      if (disposed) return;
      const downloads = getDownloads();
      for (const listener of [...listeners]) {
        try { listener(downloads); } catch { /* subscriber errors must not break the loop */ }
      }
    });
    if (notifyScheduled) cancelScheduledNotify = cancel;
  };

  const settleWaiters = (kind: IntelDriverKind, state: MutableDriverDownloadState): void => {
    const waiting = waiters[kind].splice(0);
    for (const resolve of waiting) resolve(snapshotState(state));
  };

  const handleProgress = (progress: IntelDriverDownloadProgress): void => {
    if (disposed || !progress || (progress.kind !== 'arc' && progress.kind !== 'pro')) return;
    const current = states[progress.kind];
    if (progress.version !== current.version || !isActiveStatus(current.status)) return;
    const bytes = finiteNonNegative(progress.bytesDownloaded);
    const total = finiteNonNegative(progress.totalBytes);
    const percent = typeof progress.percent === 'number' && Number.isFinite(progress.percent)
      ? clampPercent(progress.percent)
      : total > 0 ? Math.min(99, Math.floor((bytes * 100) / total)) : 0;
    const status: DriverDownloadStatus = total > 0 || current.status === 'downloading' ? 'downloading' : 'preparing';
    if (current.status === status && current.bytesDownloaded === bytes && current.totalBytes === total && current.percent === percent) return;
    current.status = status;
    current.bytesDownloaded = bytes;
    current.totalBytes = total;
    current.percent = percent;
    invalidate();
  };

  async function runStart(kind: IntelDriverKind, version: string, token: number): Promise<DriverDownloadState> {
    try {
      const result = await downloadApi.intelDriverDownloadStart(kind, version, true);
      if (disposed || tokens[kind] !== token) return snapshotState(states[kind]);
      if (!result || result.downloaded !== true || typeof result.sizeBytes !== 'number'
        || !Number.isFinite(result.sizeBytes) || result.sizeBytes < 0) {
        throw new Error('Intel did not confirm the downloaded driver.');
      }
      const current = states[kind];
      current.status = 'ready';
      current.sizeBytes = result.sizeBytes;
      current.bytesDownloaded = result.sizeBytes;
      current.totalBytes = result.sizeBytes;
      current.percent = 100;
      current.error = null;
      settleWaiters(kind, current);
      invalidate();
      return snapshotState(current);
    } catch (error) {
      if (disposed || tokens[kind] !== token) return snapshotState(states[kind]);
      const current = states[kind];
      const message = errorText(error);
      if (current.status === 'cancelled' || /cancel/i.test(message)) {
        current.status = 'cancelled';
        current.error = null;
      } else {
        current.status = 'error';
        current.error = message;
      }
      settleWaiters(kind, current);
      invalidate();
      return snapshotState(current);
    }
  }

  const start = (kind: IntelDriverKind, version: string, startOptions: StartDriverDownloadOptions = {}): Promise<DriverDownloadState> => {
    init();
    const current = states[kind];
    const pending = pendingStarts[kind];
    if (isActiveStatus(current.status)) {
      if (current.version === version) {
        if (pending) return pending;
        return new Promise<DriverDownloadState>((resolve) => { waiters[kind].push(resolve); });
      }
      return Promise.reject(new Error(`An Intel driver download for ${current.version ?? 'this driver'} is already in progress.`));
    }
    if (current.status === 'ready' && current.version === version) {
      return Promise.resolve(snapshotState(current));
    }
    if (startOptions.acceptedIntelLicense !== true) {
      return Promise.reject(new Error('Intel license acceptance is required before downloading.'));
    }
    const token = ++tokens[kind];
    const sameVersion = current.version === version;
    current.status = 'preparing';
    current.version = version;
    current.installed = startOptions.installed ?? (sameVersion ? current.installed : null);
    current.release = startOptions.release ?? (sameVersion ? current.release : null);
    current.bytesDownloaded = 0;
    current.totalBytes = 0;
    current.percent = 0;
    current.sizeBytes = null;
    current.error = null;
    current.startedAtMs = null;
    invalidate();
    const promise = runStart(kind, version, token);
    pendingStarts[kind] = promise;
    void promise.then(() => {
      if (pendingStarts[kind] === promise) delete pendingStarts[kind];
    });
    return promise;
  };

  const cancel = async (kind: IntelDriverKind): Promise<boolean> => {
    init();
    const current = states[kind];
    if (!isActiveStatus(current.status)) return false;
    const token = tokens[kind];
    try {
      const result = await downloadApi.intelDriverDownloadCancel(kind);
      if (result?.cancelled === true) {
        if (tokens[kind] === token && isActiveStatus(states[kind].status)) {
          states[kind].status = 'cancelled';
          states[kind].error = null;
          settleWaiters(kind, states[kind]);
          invalidate();
        }
        return true;
      }
      // The backend had no active transfer: it may have completed just before
      // the cancel request, so re-sync to confirm ready vs failure.
      void resync();
      return false;
    } catch {
      void resync();
      return false;
    }
  };

  function mergeActiveSnapshot(current: MutableDriverDownloadState, entry: IntelDriverActiveDownload): boolean {
    const entryStarted = finiteNonNegative(entry.startedAtMs);
    const startedAt = entryStarted > 0 ? entryStarted : null;
    if (current.startedAtMs !== null && startedAt !== null && startedAt < current.startedAtMs) return false;
    const newTransfer = current.startedAtMs !== null && startedAt !== null && startedAt !== current.startedAtMs;
    const entryBytes = finiteNonNegative(entry.bytesDownloaded);
    const entryTotal = finiteNonNegative(entry.totalBytes);
    const entryPercent = clampPercent(entry.percent);
    const bytes = newTransfer ? entryBytes : Math.max(current.bytesDownloaded, entryBytes);
    const total = entryTotal > 0 ? entryTotal : (newTransfer ? 0 : current.totalBytes);
    const percent = total > 0
      ? (newTransfer ? entryPercent : Math.max(current.percent, entryPercent))
      : (newTransfer ? 0 : current.percent);
    const status: DriverDownloadStatus = total > 0
      ? 'downloading'
      : (newTransfer ? 'preparing' : (current.status === 'downloading' ? 'downloading' : 'preparing'));
    const started = startedAt ?? current.startedAtMs;
    if (current.status === status && current.bytesDownloaded === bytes && current.totalBytes === total
      && current.percent === percent && current.startedAtMs === started) return false;
    current.status = status;
    current.bytesDownloaded = bytes;
    current.totalBytes = total;
    current.percent = percent;
    current.startedAtMs = started;
    current.error = null;
    return true;
  }

  function adoptActiveSnapshot(current: MutableDriverDownloadState, entry: IntelDriverActiveDownload): void {
    const entryBytes = finiteNonNegative(entry.bytesDownloaded);
    const entryTotal = finiteNonNegative(entry.totalBytes);
    const sameVersion = current.version === entry.version;
    current.status = entryTotal > 0 ? 'downloading' : 'preparing';
    current.version = entry.version;
    current.installed = sameVersion ? current.installed : null;
    current.release = sameVersion ? current.release : null;
    current.bytesDownloaded = entryBytes;
    current.totalBytes = entryTotal;
    current.percent = entryTotal > 0 ? clampPercent(entry.percent) : 0;
    current.sizeBytes = null;
    current.error = null;
    const started = finiteNonNegative(entry.startedAtMs);
    current.startedAtMs = started > 0 ? started : null;
  }

  async function doResync(): Promise<void> {
    let result: { downloads: IntelDriverActiveDownload[] };
    try {
      result = await downloadApi.intelDriverDownloadActive();
    } catch {
      return;
    }
    if (disposed) return;
    const list = Array.isArray(result?.downloads) ? result.downloads : [];
    const active = new Map<IntelDriverKind, IntelDriverActiveDownload>();
    for (const entry of list) {
      if (!entry || (entry.kind !== 'arc' && entry.kind !== 'pro')) continue;
      if (typeof entry.version !== 'string' || !entry.version) continue;
      active.set(entry.kind, entry);
    }
    let changed = false;
    for (const kind of KINDS) {
      if (disposed) return;
      const entry = active.get(kind);
      const current = states[kind];
      if (entry) {
        if (pendingStarts[kind]) {
          // A local start is in flight. Only merge snapshot progress for the
          // same version; never replace it (the start promise owns the busy
          // rejection if another version is active in the backend).
          if (entry.version === current.version && isActiveStatus(current.status) && mergeActiveSnapshot(current, entry)) changed = true;
          continue;
        }
        if (current.version === entry.version && isActiveStatus(current.status)) {
          if (mergeActiveSnapshot(current, entry)) changed = true;
        } else if (current.version === entry.version && (current.status === 'ready' || current.status === 'cancelled')) {
          // A delayed active snapshot from a completed/cancelled transfer must
          // not roll a terminal state backwards.
          continue;
        } else {
          settleWaiters(kind, current);
          adoptActiveSnapshot(current, entry);
          changed = true;
        }
        continue;
      }
      if (pendingStarts[kind]) continue;
      if (!isActiveStatus(current.status) || !current.version) continue;
      // Tracked/rediscovered version vanished from the active list: confirm
      // whether it completed while the renderer missed the event or failed.
      const trackedVersion = current.version;
      const token = tokens[kind];
      let status: { downloaded: boolean; sizeBytes: number | null } | null = null;
      try {
        status = await downloadApi.intelDriverDownloadStatus(kind, trackedVersion);
      } catch {
        status = null;
      }
      if (disposed) return;
      const latest = states[kind];
      if (pendingStarts[kind] || tokens[kind] !== token || latest.version !== trackedVersion || !isActiveStatus(latest.status)) continue;
      if (status?.downloaded === true) {
        latest.status = 'ready';
        latest.sizeBytes = typeof status.sizeBytes === 'number' && Number.isFinite(status.sizeBytes) && status.sizeBytes >= 0
          ? status.sizeBytes : null;
        latest.bytesDownloaded = latest.sizeBytes ?? latest.bytesDownloaded;
        latest.totalBytes = latest.sizeBytes ?? latest.totalBytes;
        latest.percent = 100;
        latest.error = null;
      } else {
        latest.status = 'error';
        latest.error = DOWNLOAD_INCOMPLETE_MESSAGE;
      }
      settleWaiters(kind, latest);
      changed = true;
    }
    if (changed) invalidate();
  }

  function resyncInternal(): Promise<void> {
    if (disposed) return Promise.resolve();
    if (resyncPromise) return resyncPromise;
    const running = doResync().catch(() => undefined).finally(() => {
      if (resyncPromise === running) resyncPromise = null;
    });
    resyncPromise = running;
    return running;
  }

  function resync(): Promise<void> {
    init();
    return resyncInternal();
  }

  function init(): void {
    if (initialized || disposed) return;
    initialized = true;
    try {
      unsubscribeProgress = downloadApi.onIntelDriverDownloadProgress(handleProgress);
    } catch {
      unsubscribeProgress = null;
    }
    try {
      unsubscribeLifecycle = subscribeLifecycle(() => { void resync(); });
    } catch {
      unsubscribeLifecycle = null;
    }
    void resync();
  }

  const subscribe = (listener: (downloads: DriverDownloadsSnapshot) => void): (() => void) => {
    init();
    listeners.add(listener);
    return () => { listeners.delete(listener); };
  };

  function clearInternal(kind: IntelDriverKind): void {
    const current = states[kind];
    tokens[kind] += 1;
    Object.assign(current, idleState(kind));
    settleWaiters(kind, current);
    invalidate();
  }

  function markReady(kind: IntelDriverKind, version: string, sizeBytes: number | null = null): void {
    const current = states[kind];
    if (isActiveStatus(current.status)) return;
    const sameVersion = current.version === version;
    const size = typeof sizeBytes === 'number' && Number.isFinite(sizeBytes) && sizeBytes >= 0
      ? sizeBytes : (sameVersion ? current.sizeBytes : null);
    const next: MutableDriverDownloadState = {
      kind,
      status: 'ready',
      version,
      installed: sameVersion ? current.installed : null,
      release: sameVersion ? current.release : null,
      bytesDownloaded: size ?? 0,
      totalBytes: size ?? 0,
      percent: 100,
      sizeBytes: size,
      error: null,
      startedAtMs: sameVersion ? current.startedAtMs : null,
    };
    if (stateEquals(current, next)) return;
    Object.assign(current, next);
    settleWaiters(kind, current);
    invalidate();
  }

  function markInstalled(kind: IntelDriverKind, version?: string): void {
    const current = states[kind];
    if (current.status !== 'ready') return;
    if (version !== undefined && current.version !== version) return;
    clearInternal(kind);
  }

  function clear(kind: IntelDriverKind, version?: string): void {
    const current = states[kind];
    if (isActiveStatus(current.status)) return;
    if (version !== undefined && current.version !== version) return;
    if (current.status === 'idle' && current.version === null) return;
    clearInternal(kind);
  }

  function dispose(): void {
    if (disposed) return;
    disposed = true;
    unsubscribeProgress?.();
    unsubscribeProgress = null;
    unsubscribeLifecycle?.();
    unsubscribeLifecycle = null;
    cancelScheduledNotify?.();
    cancelScheduledNotify = null;
    notifyScheduled = false;
    listeners.clear();
    for (const kind of KINDS) settleWaiters(kind, states[kind]);
  }

  return {
    init,
    get,
    getDownloads,
    subscribe,
    start,
    cancel,
    resync,
    markReady,
    markInstalled,
    clear,
    dispose,
  };
}

const singleton = createDriverDownloadController(api);

export function initDriverDownloads(): void {
  singleton.init();
}

export function getDriverDownload(kind: IntelDriverKind): DriverDownloadState {
  return singleton.get(kind);
}

export function getDriverDownloads(): DriverDownloadsSnapshot {
  return singleton.getDownloads();
}

export function subscribeDriverDownloads(listener: (downloads: DriverDownloadsSnapshot) => void): () => void {
  return singleton.subscribe(listener);
}

export function startDriverDownload(
  kind: IntelDriverKind,
  version: string,
  options: StartDriverDownloadOptions = {},
): Promise<DriverDownloadState> {
  return singleton.start(kind, version, options);
}

export function cancelDriverDownload(kind: IntelDriverKind): Promise<boolean> {
  return singleton.cancel(kind);
}

export function resyncDriverDownloads(): Promise<void> {
  return singleton.resync();
}

export function markDriverDownloadReady(kind: IntelDriverKind, version: string, sizeBytes: number | null = null): void {
  singleton.markReady(kind, version, sizeBytes);
}

export function markDriverDownloadInstalled(kind: IntelDriverKind, version?: string): void {
  singleton.markInstalled(kind, version);
}

export function clearDriverDownload(kind: IntelDriverKind, version?: string): void {
  singleton.clear(kind, version);
}
