import test from 'node:test';
import assert from 'node:assert/strict';

// driver-downloads.ts imports the ipc singleton (window.arcPower at module
// load); factory tests never touch that singleton.
const previousWindow = globalThis.window;
if (previousWindow === undefined) globalThis.window = { arcPower: {} };
const {
  createDriverDownloadController,
  driverDownloadActiveLabel,
  isDriverDownloadActive,
  isDriverDownloadReady,
} = await import('./driver-downloads.ts');
if (previousWindow === undefined) delete globalThis.window;

const release = {
  version: '32.0.101.9000',
  releaseDate: '2026-10-01',
  officialPageUrl: 'https://www.intel.com/unused-in-renderer',
  changelog: ['Improved Arc stability'],
};

const tick = () => new Promise((resolve) => setTimeout(resolve, 0));

function deferred() {
  let resolve;
  let reject;
  const promise = new Promise((done, fail) => { resolve = done; reject = fail; });
  return { promise, resolve, reject };
}

function createHarness(overrides = {}) {
  const calls = {
    active: 0,
    status: [],
    start: [],
    cancel: [],
    progressSubscriptions: 0,
    progressUnsubscribes: 0,
  };
  const progressListeners = new Set();
  const starts = [];
  const api = {
    async intelDriverDownloadActive() {
      calls.active += 1;
      return { downloads: [] };
    },
    async intelDriverDownloadStatus(kind, version) {
      calls.status.push([kind, version]);
      return { downloaded: false, sizeBytes: null };
    },
    intelDriverDownloadStart(kind, version, acceptedIntelLicense) {
      calls.start.push([kind, version, acceptedIntelLicense]);
      const pending = deferred();
      starts.push({ kind, version, ...pending });
      return pending.promise;
    },
    async intelDriverDownloadCancel(kind) {
      calls.cancel.push(kind);
      return { cancelled: true };
    },
    onIntelDriverDownloadProgress(listener) {
      calls.progressSubscriptions += 1;
      progressListeners.add(listener);
      return () => {
        calls.progressUnsubscribes += 1;
        progressListeners.delete(listener);
      };
    },
    ...overrides,
  };
  let scheduled = [];
  const scheduleNotify = (flush) => {
    scheduled.push(flush);
    return () => { scheduled = scheduled.filter((item) => item !== flush); };
  };
  let lifecycleTrigger = null;
  const subscribeLifecycle = (trigger) => {
    lifecycleTrigger = trigger;
    return () => { lifecycleTrigger = null; };
  };
  const controller = createDriverDownloadController(api, { scheduleNotify, subscribeLifecycle });
  const emitProgress = (progress) => {
    for (const listener of [...progressListeners]) listener(progress);
  };
  const flush = () => {
    const pending = scheduled;
    scheduled = [];
    for (const run of pending) run();
  };
  const scheduledCount = () => scheduled.length;
  return {
    api, controller, calls, starts, progressListeners,
    emitProgress, flush, scheduledCount,
    triggerLifecycle: () => lifecycleTrigger?.(),
    lifecycleSubscribed: () => lifecycleTrigger !== null,
  };
}

test('controller owns one progress subscription, keeps start metadata, coalesces progress, and settles ready', async () => {
  const harness = createHarness();
  const { controller, calls, starts, emitProgress, flush, scheduledCount } = harness;
  const seen = [];
  const unsubscribe = controller.subscribe((downloads) => seen.push(downloads));
  await tick();
  assert.equal(calls.progressSubscriptions, 1, 'init subscribes to progress exactly once');
  assert.ok(harness.lifecycleSubscribed());
  assert.equal(calls.active, 1, 'init performs one active-download resync');
  assert.ok(unsubscribe);

  const startPromise = controller.start('arc', release.version, {
    installed: '32.0.101.7000',
    release,
    acceptedIntelLicense: true,
  });
  assert.deepEqual(calls.start, [['arc', release.version, true]]);
  assert.deepEqual(controller.get('arc'), {
    kind: 'arc',
    status: 'preparing',
    version: release.version,
    installed: '32.0.101.7000',
    release,
    bytesDownloaded: 0,
    totalBytes: 0,
    percent: 0,
    sizeBytes: null,
    error: null,
    startedAtMs: null,
  });
  assert.equal(isDriverDownloadActive(controller.get('arc')), true);
  assert.equal(isDriverDownloadReady(controller.get('arc')), false);

  emitProgress({ kind: 'arc', version: release.version, bytesDownloaded: 16, totalBytes: 100, percent: 16 });
  emitProgress({ kind: 'arc', version: release.version, bytesDownloaded: 48, totalBytes: 100, percent: 48 });
  emitProgress({ kind: 'arc', version: release.version, bytesDownloaded: 64, totalBytes: 100, percent: 64 });
  assert.equal(scheduledCount(), 1, 'progress ticks coalesce into one scheduled notification');
  assert.equal(seen.length, 0, 'subscribers are not called per tick');
  assert.equal(controller.get('arc').bytesDownloaded, 64);
  assert.equal(controller.get('arc').percent, 64);
  assert.equal(controller.get('arc').status, 'downloading');
  flush();
  assert.equal(seen.length, 1);
  assert.equal(seen[0].arc.percent, 64);
  assert.equal(seen[0].arc.release, release);
  assert.equal(seen[0].pro.status, 'idle');

  emitProgress({ kind: 'pro', version: release.version, bytesDownloaded: 90, totalBytes: 100, percent: 90 });
  emitProgress({ kind: 'arc', version: '32.0.101.9999', bytesDownloaded: 70, totalBytes: 100, percent: 70 });
  emitProgress({ kind: 'arc', version: release.version, bytesDownloaded: 100, totalBytes: 100, percent: 100 });
  assert.equal(controller.get('pro').status, 'idle', 'other kinds are ignored');
  assert.equal(controller.get('arc').status, 'downloading', '100% progress still waits for verification');
  assert.equal(controller.get('arc').percent, 100);
  flush();

  starts[0].resolve({ downloaded: true, sizeBytes: 1234 });
  const settled = await startPromise;
  assert.equal(settled.status, 'ready');
  assert.equal(settled.sizeBytes, 1234);
  assert.equal(controller.get('arc').status, 'ready');
  assert.equal(controller.get('arc').percent, 100);
  assert.equal(controller.get('arc').installed, '32.0.101.7000');
  assert.equal(controller.get('arc').release, release);
  assert.equal(isDriverDownloadReady(controller.get('arc')), true);
  assert.equal(isDriverDownloadActive(controller.get('arc')), false);
  flush();
  assert.equal(seen.at(-1).arc.status, 'ready');

  const repeated = await controller.start('arc', release.version, {});
  assert.equal(repeated.status, 'ready');
  assert.equal(calls.start.length, 1, 'an already-ready version never starts a duplicate backend download');
  assert.equal(calls.progressSubscriptions, 1, 'progress subscription survives completion');
  assert.equal(controller.getDownloads().pro.version, null);
  assert.equal(driverDownloadActiveLabel(42), 'Downloading... 42% - View');
  assert.equal(driverDownloadActiveLabel(-5), 'Downloading... 0% - View');
  assert.equal(driverDownloadActiveLabel(200), 'Downloading... 100% - View');
});

test('start requires license acceptance, dedupes an active promise, ignores stale progress, and surfaces rejection', async () => {
  const harness = createHarness();
  const { controller, calls, starts, emitProgress, flush } = harness;
  controller.subscribe(() => {});
  await tick();

  await assert.rejects(() => controller.start('arc', release.version, { installed: '1', release }), /license/i);
  assert.equal(calls.start.length, 0, 'license acceptance is required before invoking the bridge');
  assert.equal(controller.get('arc').status, 'idle');

  const first = controller.start('arc', release.version, { installed: '1', release, acceptedIntelLicense: true });
  const second = controller.start('arc', release.version, { installed: '1', release, acceptedIntelLicense: true });
  assert.equal(first, second, 'duplicate start returns the in-flight promise');
  assert.equal(calls.start.length, 1, 'only one backend start is issued');
  await assert.rejects(
    () => controller.start('arc', '32.0.101.9999', { installed: '1', release, acceptedIntelLicense: true }),
    /already in progress/,
  );
  assert.equal(calls.start.length, 1, 'a different version cannot start while this kind is active');

  // Resync racing a local start must not misclassify the preparing download.
  const resync = controller.resync();
  await resync;
  assert.equal(controller.get('arc').status, 'preparing', 'empty active snapshot does not fail a pending start');
  emitProgress({ kind: 'arc', version: '32.0.101.9999', bytesDownloaded: 10, totalBytes: 10, percent: 10 });
  assert.equal(controller.get('arc').bytesDownloaded, 0, 'progress for another version is ignored');

  starts[0].reject(new Error('Intel download checksum does not match Intel'));
  const failed = await first;
  assert.equal(failed.status, 'error');
  assert.equal(failed.error, 'Intel download checksum does not match Intel');
  assert.equal(controller.get('arc').status, 'error');
  flush();

  const retry = controller.start('arc', release.version, { installed: '1', release, acceptedIntelLicense: true });
  assert.equal(controller.get('arc').status, 'preparing');
  assert.equal(calls.start.length, 2, 'an explicit retry may start again after failure');
  starts[1].resolve({ downloaded: true, sizeBytes: 77 });
  assert.equal((await retry).status, 'ready');
});

test('cancel calls the backend, settles cancelled on rejection, and does not orphan an active state', async () => {
  const harness = createHarness();
  const { controller, calls, starts, flush } = harness;
  controller.subscribe(() => {});
  await tick();

  assert.equal(await controller.cancel('arc'), false, 'idle cancel is a no-op');
  assert.deepEqual(calls.cancel, []);

  const pending = controller.start('pro', release.version, { installed: '1', release, acceptedIntelLicense: true });
  assert.equal(await controller.cancel('pro'), true);
  assert.deepEqual(calls.cancel, ['pro']);
  assert.equal(controller.get('pro').status, 'cancelled');
  flush();
  starts[0].reject(new Error('Intel download cancelled'));
  const cancelled = await pending;
  assert.equal(cancelled.status, 'cancelled');
  assert.equal(cancelled.error, null);

  // A clear request never drops a still-active transfer.
  const active = controller.start('arc', release.version, { installed: '1', release, acceptedIntelLicense: true });
  controller.clear('arc', release.version);
  assert.equal(controller.get('arc').status, 'preparing', 'clear is ignored while a download is active');
  starts[1].resolve({ downloaded: true, sizeBytes: 12 });
  await active;
  controller.clear('arc', release.version);
  assert.equal(controller.get('arc').status, 'idle');
  assert.equal(controller.get('arc').version, null);
});

test('resync rediscovers active downloads, merges progress, and confirms ready vs missed completion', async () => {
  let activeDownloads = [
    { kind: 'arc', version: release.version, bytesDownloaded: 0, totalBytes: 0, percent: 0, startedAtMs: 1000 },
  ];
  let statusResult = { downloaded: false, sizeBytes: null };
  const harness = createHarness({
    async intelDriverDownloadActive() {
      harness.calls.active += 1;
      return { downloads: activeDownloads };
    },
    async intelDriverDownloadStatus(kind, version) {
      harness.calls.status.push([kind, version]);
      return kind === 'arc' ? statusResult : { downloaded: false, sizeBytes: null };
    },
  });
  const { controller, calls } = harness;
  const seen = [];
  controller.subscribe((downloads) => seen.push(downloads));
  await controller.resync();
  harness.flush();
  assert.equal(seen.length, 1);
  const rediscovered = controller.get('arc');
  assert.equal(rediscovered.status, 'preparing');
  assert.equal(rediscovered.version, release.version);
  assert.equal(rediscovered.installed, null, 'rediscovered metadata starts unknown');
  assert.equal(rediscovered.release, null);
  assert.equal(rediscovered.startedAtMs, 1000);
  assert.equal(seen[0].arc.version, release.version);

  activeDownloads = [
    { kind: 'arc', version: release.version, bytesDownloaded: 40, totalBytes: 100, percent: 40, startedAtMs: 1000 },
    { kind: 'pro', version: '32.0.101.8805', bytesDownloaded: 0, totalBytes: 0, percent: 0, startedAtMs: 2000 },
  ];
  await controller.resync();
  harness.flush();
  assert.equal(controller.get('arc').status, 'downloading');
  assert.equal(controller.get('arc').bytesDownloaded, 40);
  assert.equal(controller.get('arc').percent, 40);
  assert.equal(controller.get('pro').status, 'preparing');
  assert.equal(controller.get('pro').version, '32.0.101.8805');

  // Stale snapshot progress never regresses a newer tracked value.
  activeDownloads = [
    { kind: 'arc', version: release.version, bytesDownloaded: 10, totalBytes: 100, percent: 10, startedAtMs: 1000 },
    { kind: 'pro', version: '32.0.101.8805', bytesDownloaded: 0, totalBytes: 0, percent: 0, startedAtMs: 2000 },
  ];
  await controller.resync();
  assert.equal(controller.get('arc').bytesDownloaded, 40);
  assert.equal(controller.get('arc').percent, 40);

  // The arc transfer vanished: status confirms it completed while hidden.
  activeDownloads = [];
  statusResult = { downloaded: true, sizeBytes: 100 };
  await controller.resync();
  assert.deepEqual(calls.status, [['arc', release.version], ['pro', '32.0.101.8805']]);
  assert.equal(controller.get('arc').status, 'ready');
  assert.equal(controller.get('arc').sizeBytes, 100);
  assert.equal(controller.get('arc').percent, 100);
  assert.equal(controller.get('pro').status, 'error', 'missing pro transfer with downloaded=false is a missed failure');
  assert.match(controller.get('pro').error, /did not complete/);

  // A delayed active snapshot from the finished transfer must not roll the
  // ready state backwards.
  activeDownloads = [
    { kind: 'arc', version: release.version, bytesDownloaded: 90, totalBytes: 100, percent: 90, startedAtMs: 1000 },
  ];
  await controller.resync();
  assert.equal(controller.get('arc').status, 'ready');
  assert.equal(controller.get('arc').sizeBytes, 100);

  // A later resync must not keep re-querying terminal states.
  activeDownloads = [];
  const statusCalls = calls.status.length;
  await controller.resync();
  assert.equal(calls.status.length, statusCalls);
});

test('resync runs on visibilitychange->visible and window focus, and dispose tears listeners down', async () => {
  const previousDocument = globalThis.document;
  const previousFocusWindow = globalThis.window;
  const documentListeners = new Map();
  const windowListeners = new Map();
  const add = (map) => (name, listener) => {
    map.set(name, [...(map.get(name) ?? []), listener]);
  };
  const remove = (map) => (name, listener) => {
    map.set(name, (map.get(name) ?? []).filter((item) => item !== listener));
  };
  const dispatch = (map) => (name, event = {}) => {
    for (const listener of [...(map.get(name) ?? [])]) listener({ preventDefault() {}, ...event });
  };
  const fakeDocument = {
    visibilityState: 'hidden',
    hidden: true,
    addEventListener: add(documentListeners),
    removeEventListener: remove(documentListeners),
  };
  const fakeWindow = {
    addEventListener: add(windowListeners),
    removeEventListener: remove(windowListeners),
  };
  globalThis.document = fakeDocument;
  globalThis.window = fakeWindow;
  try {
    let activeCalls = 0;
    const controller = createDriverDownloadController({
      async intelDriverDownloadActive() { activeCalls += 1; return { downloads: [] }; },
      async intelDriverDownloadStatus() { return { downloaded: false, sizeBytes: null }; },
      async intelDriverDownloadStart() { throw new Error('unused'); },
      async intelDriverDownloadCancel() { return { cancelled: false }; },
      onIntelDriverDownloadProgress() { return () => {}; },
    }, { scheduleNotify: (flush) => { flush(); return () => {}; } });
    controller.subscribe(() => {});
    await tick();
    const initialCalls = activeCalls;
    assert.ok(initialCalls >= 1);
    dispatch(documentListeners)('visibilitychange');
    await tick();
    assert.equal(activeCalls, initialCalls, 'hidden visibility does not resync');
    fakeDocument.visibilityState = 'visible';
    fakeDocument.hidden = false;
    dispatch(documentListeners)('visibilitychange');
    await tick();
    assert.equal(activeCalls, initialCalls + 1, 'visible visibilitychange resyncs');
    dispatch(windowListeners)('focus');
    await tick();
    assert.equal(activeCalls, initialCalls + 2, 'window focus resyncs');
    controller.dispose();
    dispatch(windowListeners)('focus');
    await tick();
    assert.equal(activeCalls, initialCalls + 2, 'dispose removes focus resync');
    assert.equal((documentListeners.get('visibilitychange') ?? []).length, 0);
    assert.equal((windowListeners.get('focus') ?? []).length, 0);
  } finally {
    if (previousDocument === undefined) delete globalThis.document;
    else globalThis.document = previousDocument;
    if (previousFocusWindow === undefined) delete globalThis.window;
    else globalThis.window = previousFocusWindow;
  }
});

test('markReady, markInstalled, clear, and dispose manage terminal state and release the one subscription', async () => {
  const harness = createHarness();
  const { controller, calls, emitProgress } = harness;
  const seen = [];
  controller.subscribe((downloads) => seen.push(downloads));
  await tick();

  controller.markReady('arc', release.version, 555);
  harness.flush();
  assert.equal(controller.get('arc').status, 'ready');
  assert.equal(controller.get('arc').sizeBytes, 555);
  assert.equal(controller.get('arc').error, null);
  assert.equal(seen.at(-1).arc.status, 'ready');

  controller.markInstalled('arc', release.version);
  harness.flush();
  assert.equal(controller.get('arc').status, 'idle');
  assert.equal(controller.get('arc').version, null);

  controller.markReady('pro', release.version, null);
  assert.equal(controller.get('pro').status, 'ready');
  assert.equal(controller.get('pro').sizeBytes, null);
  controller.clear('pro');
  assert.equal(controller.get('pro').status, 'idle');

  const pending = controller.start('arc', release.version, { acceptedIntelLicense: true });
  assert.equal(calls.progressSubscriptions, 1);
  controller.dispose();
  assert.equal(calls.progressUnsubscribes, 1, 'dispose releases the controller progress subscription');
  assert.equal(harness.lifecycleSubscribed(), false);
  emitProgress({ kind: 'arc', version: release.version, bytesDownloaded: 99, totalBytes: 100, percent: 99 });
  assert.equal(controller.get('arc').percent, 0, 'disposed controller ignores progress');
  harness.starts[0].resolve({ downloaded: true, sizeBytes: 1 });
  const settled = await pending;
  assert.equal(settled.status, 'preparing', 'disposed controller ignores a late start settlement');
});
