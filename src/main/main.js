// Arc Power - Electron main process entry.
//
// Modes:
//   electron .                -> UI (M2a: design system, Dashboard, OC, Fan)
//   electron . --headless     -> M1 smoke sequence on the real A770, exit 0/1
//   electron . --headless --mock -> smoke against MockBackend (no hardware)
//   electron . --apply-worker <reqFile> <outFile> -> M2C-C elevated
//     self-worker: hidden (no window/tray), never re-elevates, exits after
//     writing the result file. Spawned by the non-elevated app via
//     Start-Process -Verb RunAs (one UAC per apply).
//   electron . --sysman-helper <reqFile> <outFile> -> M17i sysman helper:
//     the IGCL-free process running the power-limits consumer (no backend,
//     no OldIgcl - the bare-context zesInit path), spawned directly by the
//     helper proxy, exits after writing the result file.
//   electron . --sysman-helper-pipe -> M17m DETACHED sysman helper: the
//     same IGCL-free consumer process, but the transport is the Windows
//     named pipe \\.\pipe\arcpower-sysman (node's net) and the lifecycle
//     is DETACHED - a client disconnect NEVER exits the helper (only the
//     idle timeout does; RID_SYSMAN_HELPER_IDLE_MS, default 0 = NEVER -
//     M17o the never-dying helper), so its ze context (init'd when the
//     machine was idle) outlives the app sessions. M17o2: the ze init is
//     a SINGLE attempt - a fresh process's init ALWAYS lands (5/5
//     live-proven) while the in-process retry was provably permanently
//     stuck; a failed init EXITS 77 and the proxy's HEAL respawns a
//     fresh helper. Its own log file lives at
//     %TEMP%\arcpower-sysman-helper.log. NO args.
//     M17o3 (the live finding, 2026-08-14): the proxy NO LONGER spawns
//     THIS branch - it spawns the ELECTRON-FREE helper-entry.js
//     (src/main/sysman/helper-entry.js) with ELECTRON_RUN_AS_NODE=1 (a
//     PLAIN NODE process - the packaged helper spawned as the ELECTRON
//     EXE fails its ze init EVERY time, 3/3 measured, while a node
//     process's init succeeds 5/5 + the RUNASNODE probe). THIS branch
//     stays for the DIRECT-INVOCATION parity only (the pipeline's
//     live-detached-e2e + the gate harness still call it).
//     (The M17j/M17l PERSISTENT stdin form `--sysman-helper-persist` was
//     REMOVED in M17m run B - the detached pipe form supersedes it.)
//
// The smoke path constructs the backend with allowAutoWaiver: true - the
// ONLY place product code may do that (developer's own machine, no value
// changes). The normal app path never auto-accepts a waiver; the renderer
// asks the user and calls waiver-accept over IPC.

import { app, BrowserWindow, Tray, Menu, dialog, nativeImage, shell, clipboard, safeStorage, globalShortcut, ipcMain, protocol, screen, desktopCapturer } from 'electron';
import path from 'node:path';
import { randomUUID } from 'node:crypto';
import os from 'node:os';
import fs from 'node:fs';
import { execFileSync, spawn } from 'node:child_process';
import { prepareArcPowerCacheSync, resolveArcPowerCachePath, readMaintenanceAction, readMaintenanceToken, filterRelaunchArgs, compareArcPowerVersions, readArcPowerLastOpenedVersionSync, resolveCacheRestartRelaunchOptions, resetArcPowerCachesSync, resetArcPowerDataSync, ensureCacheDirectorySync, consumeMaintenanceReceiptSync, writeMaintenanceReceiptSync } from './cache-lifecycle.js';
import { fileURLToPath } from 'node:url';
import { createBackend } from './backend/index.js';
import { TELEMETRY_POLL_MS_DEFAULT } from './telemetry/constants.js';
import { collectGpuReadOnlyDiagnostics } from './gpu-read-only-diagnostics.js';
import { ARC_POWER_APP_USER_MODEL_ID, ARC_POWER_DEVELOPMENT_APP_USER_MODEL_ID, resolveTaskbarIconPath, repairArcPowerTaskbarShortcuts } from './taskbar-identity.js';
import { runSmoke } from './smoke.js';
import { createTauriServiceMode } from './tauri-service-mode.js';
import { createTauriPipeTransport } from './tauri-broker.js';
import { runUiVerify, runFeaturesetVerify, runTweaksApplyVerify, runFanGateVerify, runBootApplyVerify, runBootApplyExtVerify, runTrayApplyVerify, runNoIntelVerify, runLaptopSysinfoVerify, runOverlayVerify, runGraphicsVerify, runNoSysmanVerify, runAdvancedOverlayVerify } from './ui-verify.js';
import { collectHealth } from './health.js';
import { registerIpc } from './ipc.js';
import { guardMainFrameIpcHandler } from './restricted-renderer-ipc.js';
import { seedWaiverState, probeWaiverState, seedOcMode, resolveBootDeviceId, resolvePreferredDevice, clampOverlayScale, overlayHotkeysCollide, validateOverlayHotkeyLetter, validatePostprocessScaleHotkey, waiverProbeDue, pushRecordingActionResult } from './ipc-core.js';
import { ProfileStore, activeProfileEntries, OVERLAY_POSITIONS, OVERLAY_STAT_IDS, OVERLAY_STATS_DEFAULT, normalizeOverlayRenderer } from './store/profile-store.js';
import { setBrokerApplyTransactionDelegate } from './apply-lock.js';
import { NativeProfileStore } from './store/tauri-native-store.js';
import { NativeOverlayLayoutStore } from './store/tauri-native-layout-store.js';
import { GameProfileStore } from './store/game-profile-store.js';
import { createScreenPostprocessSharpening } from './sharpening-screen.js';
import { stageScreenSharpeningHelper } from './sharpening-helper-stage.js';
import { createMockPostprocessSharpening } from './sharpening-postprocess-mock.js';
import { RecordingStore } from './store/recording-store.js';
import { StabilityStore } from './store/stability-store.js';
import { NativeStabilityStore } from './store/tauri-native-stability-store.js';
import { NativeGameProfileStore } from './store/tauri-native-game-store.js';
import { NativeRecordingStore } from './store/tauri-native-recording-store.js';
import { NativeWindowStateStore } from './store/tauri-native-window-state-store.js';
import { createGpuWorkloadController } from './gpu-workload.js';
import { createWheaMonitor } from './whea-check.js';
import { OverlayLayoutStore } from './overlay-layout-store.js';
import { createObsStreamService } from './obs-stream.js';
import { createAscentEngine, resolveAscentRuntime } from './recording-engine.js';
import { formatDxgiLuid, recordingAbsolutePath, recordingRuntimeEncoderIdForTarget, resolveRecordingRuntimeCandidates } from './recording-pure.js';
import { normalizeDxgiLuid } from './recording-pure.js';
import { listRecordingCaptureTargets, mergeRecordingDisplayMetadata, recordingCaptureSelection } from './recording-capture.js';
import { createRecordingCaptureTargetsReader, recordingCaptureSelectionForStart } from './recording-target-inventory.js';
import { trimRecordingClipToDuration } from './recording-clip.js';
import { captureRecordingScreenshot } from './recording-screenshot.js';
import { createRecordingHotkeys, createRecordingActionHandler } from './recording-hotkeys.js';
import { createRecordingLifecycleService, persistReplayClipMetadata } from './recording-lifecycle.js';
import { createDriverMonitor } from './driver-monitor.js';
import { createRecordingMediaResponse, mediaRequestPath, mediaThumbnailRequestPath, resolveSafeRecordingPath } from './recording-media.js';
import { createRecordingThumbnailService } from './recording-thumbnails.js';
import { createRecordingEditorService } from './recording-editor.js';
import { createGameScanAdapter, findGamePosterArtwork } from './game-scan.js';
import { normalizeTheme, themeBackground } from './theme.js';
import { createOverlayWindow } from './overlay.js';
import { createRecordingToastWindow } from './recording-toast.js';
import { createRecordingStatusPillWindow } from './recording-status-pill.js';
// M23 (Part B): the ADVANCED overlay module (the AMD-Adrenaline-style
// interactive side panel - CONTROL + <letter>, stock P). The HUD's
// overlay.js stays untouched - this panel has its own lifecycle + its own
// interactivity (NO setIgnoreMouseEvents).
import { createAdvancedOverlayWindow } from './advanced-overlay.js';
import { createStartup, createMockStartup, reconcileStartupRegistration } from './startup.js';
import { createRtssStartup, createMockRtssStartup } from './rtss-startup.js';
import { createRtssProfileHelperProxy } from './rtss-profile-helper-proxy.js';
import { createNativeRtssProfileProxy } from './rtss-native-profile.js';
import { createQuitTeardownGate } from './quit-teardown-gate.js';
import { attachStartupUpdateStatus, createStartupSplash } from './splash.js';
import { checkForUpdates } from './auto-update.js';
import { createStartupUpdateCoordinator, shouldBlockStartupSplashClose } from './startup-update.js';
import { createStartupUpdateHandoff } from './startup-update-handoff.js';
import { createIntelDriverDownloadService } from './intel-driver-download.js';
import { createIntelDriverUpdateService } from './intel-driver-update.js';
import { createDriverInfo, createMockDriverInfo } from './driver-info.js';
import { REGISTRY_CATALOG, createRegistryCatalog, createMockRegistryCatalog, createMockRegistryState } from './registry-catalog.js';
import { createRegistryApply, createMockRegistryApply } from './registry-apply.js';
import { createDxgiFpsAdapter } from './fps-dxgi.js';
import { createRtssFpsLane } from './fps-rtss.js';
import { createRtssOsdPublisher } from './rtss-osd.js';
import { createForegroundApiDetector } from './foreground-api.js';
import { createMemoryUtilDetector } from './memory-util.js';
import { createSysStats, createMockSysStats } from './sys-stats.js';
import { createLhmTelemetry } from './telemetry/lhm-provider.js';
import { createMsrReader } from './msr-reader.js';
import { createMonitorLog } from './monitor-log.js';
import { collectSysinfo, createMockSysinfo, vramBytesOfDevice, applyDriverReBar, createDriverReBar } from './sysinfo.js';
import { createD3d12UploadHeapEvidence, resolveD3d12UploadHeapHelperPath } from './windows-d3d12-uploadheap.js';
import { trustedCpuRamSnapshotOf } from './backend/shared-memory-override.js';
import { applyProfile, runApplyOnStartup, applyProfileBoot, retryBootAfterIdentity, resolveApplyDeviceId } from './apply-on-boot.js';
import { waitForWritableGpuIdentity } from './wait-gpu-identity.js';
import { runBootApplyMode } from './boot-apply-mode.js';
import { readAutoOcJournal } from './auto-oc-journal.js';
import { shouldUseInstanceLock, acquireInstanceLock, focusExistingWindow } from './single-instance.js';
import { createBootSetup, taskActionMatches } from './setup-boot.js';
import { deriveBuildKind, resolvePortableStartupPath, resolvePortableWrapperPath } from './build-kind.js';
import { createTray, buildTrayMenuTemplate, trayToggleAction, TRAY_LABEL_TOGGLE, TRAY_LABEL_APPLY_PROFILE, trayBalloonForOutcome, voltageNotRestoredClause } from './tray.js';
import { trayApplyActiveProfile } from './tray-apply.js';
import { isElevated as isElevatedReal } from './elevation.js';
import { OldIgcl } from './old-igcl.js';
import { executeApply } from './apply-routing.js';
import { readAuthenticatedWorkerRequest, runApplyWorker, writeWorkerResult } from './apply-worker.js';
import {
  runSysmanHelperMode,
  runSysmanHelperPipeMode,
  createSysmanHelperLogFileWriter,
} from './sysman/helper-mode.js';
// M17i: the helper proxy - the parent-side client of the --sysman-helper
// mode (the IGCL-free process running the power-limits consumer). The REAL
// path constructs the proxy instead of the raw consumer everywhere the
// consumer would run inside an electron+IGCL process (the M17i measured
// poison); the raw consumer is constructed ONLY in the --sysman-helper
// branch itself (the bare context).
import { createSysmanHelperProxy } from './sysman/helper-proxy.js';
import { createApplyRunner } from './elevated-apply.js';
import { createMockOldIgcl } from './backend/mock-backend.js';
import { createUnifiedGpuBackend } from './gpu-inventory.js';
// M17f: the sysman power-limits consumer (the PL2 companion + the
// 'power-limits:read' source). The REAL adapter lazily loads ze_loader.dll;
// the MOCK seam (mock/ui-verify) answers the fixture limits through the
// backend and never touches the DLL.
import { createSysmanPowerLimits, createMockSysmanPowerLimits } from './sysman/power-limits.js';
import { createIgclWaiverBridge } from './backend/igcl-bindings.js';
// M17d (Run E): the --profile-boot stage-timing harness (env-gated; a no-op
// in product runs - see profile-boot.js).
import { markProfileBoot, bootProfilingEnabled, profileElapsedMs } from './profile-boot.js';
import { restoreWindowState, serializeWindowState } from './window-state.js';

function copyFileToWindowsClipboard(filePath) {
  if (process.platform !== 'win32' || typeof filePath !== 'string' || !filePath) return false;
  // Explorer consumes CF_HDROP's DROPFILES header followed by a UTF-16 file
  // list. A bare FileNameW payload looks plausible but is not pasteable as a
  // file on Windows, which made the popup action appear to do nothing.
  const fileList = Buffer.from(`${filePath}\0\0`, 'utf16le');
  const dropFiles = Buffer.alloc(20 + fileList.length);
  dropFiles.writeUInt32LE(20, 0); // pFiles: byte offset to the file list
  dropFiles.writeInt32LE(0, 4); // pt.x
  dropFiles.writeInt32LE(0, 8); // pt.y
  dropFiles.writeUInt32LE(0, 12); // fNC
  dropFiles.writeUInt32LE(1, 16); // fWide: UTF-16 list
  fileList.copy(dropFiles, 20);
  const dropEffect = Buffer.alloc(4);
  dropEffect.writeUInt32LE(5, 0);
  try {
    clipboard.clear();
    clipboard.writeBuffer('CF_HDROP', dropFiles);
    clipboard.writeBuffer('Preferred DropEffect', dropEffect);
    return true;
  } catch {
    return false;
  }
}

const __dirname = path.dirname(fileURLToPath(import.meta.url));
// About-row build commit for the app-version payload: the full git hash of
// this tree, captured once at startup. Tracked modifications append
// '-dirty' (untracked build output does not count); any failure degrades
// to 'unknown', never blank. Mock mode injects a deterministic fixture
// instead (same literal as src/renderer/pure/build-commit.ts).
const MOCK_BUILD_COMMIT = '0123456789abcdef0123456789abcdef01234567';
let cachedBuildCommit = null;
function computeBuildCommit() {
  if (cachedBuildCommit) return cachedBuildCommit;
  try {
    const cwd = path.resolve(__dirname, '..', '..');
    const hash = execFileSync('git', ['rev-parse', 'HEAD'], { cwd, encoding: 'utf8' }).trim();
    if (!/^[0-9a-f]{40}$/i.test(hash)) throw new Error('unexpected rev-parse output');
    const dirty = execFileSync('git', ['status', '--porcelain', '--untracked-files=no'], { cwd, encoding: 'utf8' }).trim().length > 0;
    cachedBuildCommit = dirty ? `${hash}-dirty` : hash;
  } catch {
    cachedBuildCommit = 'unknown';
  }
  return cachedBuildCommit;
}
// M99: the renderer never receives file:// URLs. This privileged scheme is
// registered before ready so Electron treats it as a secure media origin.
protocol.registerSchemesAsPrivileged([{
  scheme: 'arc-power-media',
  privileges: { standard: true, secure: true, supportFetchAPI: true, stream: true },
}]);

// M17d (Run E): the harness gate - ARC_POWER_PROFILE_BOOT=1 OR
// --profile-boot. When on, the boot stages log elapsed-from-launch lines and
// the window path auto-exits after the renderer boot completes (a
// measurement run, never a lingering session).
const profileBoot = bootProfilingEnabled();

const headless = process.argv.includes('--headless');
const gpuDiagnostics = process.argv.includes('--gpu-diagnostics');
const uiVerify = process.argv.includes('--ui-verify');
// 45386b0 flipped the SHIPPED mock default a770 -> b580 (so a bare `--mock`
// boots the only fixture a fresh clone tracks), but the full --ui-verify flow
// is pinned to A770 values end to end (see the M2D routing comment below: the
// default flow is pinned to A770, and every other featureset gets its own
// reduced runFeaturesetVerify flow). A bare `electron . --ui-verify` must
// therefore select its contract device explicitly; an explicit
// RID_MOCK_FEATURESET (the variant runs) still wins. runUiVerify fails fast
// with the actionable reason when the a770 fixture is missing.
if (uiVerify && !process.env.RID_MOCK_FEATURESET) process.env.RID_MOCK_FEATURESET = 'a770';
// M4-E: the ArcPowerBootApply logon task's action (`"<exe>" --boot-apply`).
// No id argument - reads the ACTIVE profile from the store like the
// window-path boot apply; exits silently when the boot setting is off and
// NEVER lingers (no long-lived tray process). The task runs ELEVATED so the
// in-process apply persists.
const bootApply = process.argv.includes('--boot-apply');
// --ui-verify is dev tooling: it ALWAYS uses the mock backend (never touches
// hardware), so treat it as mock for backend selection.
const mock = process.argv.includes('--mock') || process.env.RID_BACKEND === 'mock' || uiVerify;
const tauriBrokerMode = process.argv.includes('--tauri-broker');
// Explicit, isolated mock diagnostics for the normal startup splash path.
// This never changes backend selection or enables real update downloads.
const tauriSplashProbe = tauriBrokerMode && mock
  && ['current', 'available'].includes(process.env.RID_MOCK_STARTUP_SPLASH)
  ? process.env.RID_MOCK_STARTUP_SPLASH : null;
const tauriHostExecutable = tauriBrokerMode && path.isAbsolute(process.env.ARC_POWER_TAURI_HOST_EXECUTABLE ?? '')
  ? process.env.ARC_POWER_TAURI_HOST_EXECUTABLE : null;
let tauriMockRoot = null;
if (tauriBrokerMode && mock) {
  const suppliedRoot = process.env.ARC_POWER_TAURI_MOCK_ROOT;
  tauriMockRoot = suppliedRoot ? path.resolve(suppliedRoot) : fs.mkdtempSync(path.join(os.tmpdir(), 'ArcPower-Tauri-Mock-'));
  const relative = path.relative(os.tmpdir(), tauriMockRoot);
  if (!relative || relative.startsWith('..') || path.isAbsolute(relative) || !path.basename(tauriMockRoot).startsWith('ArcPower-Tauri-Mock-')) {
    throw new Error('Mock host data must remain in its private temporary directory');
  }
  for (const [key, folder] of Object.entries({ appData: 'Roaming', userData: 'Browser', documents: 'Documents', videos: 'Videos', pictures: 'Pictures', downloads: 'Downloads' })) {
    const directory = path.join(tauriMockRoot, folder);
    fs.mkdirSync(directory, { recursive: true });
    app.setPath(key, directory);
  }
  process.env.APPDATA = path.join(tauriMockRoot, 'Roaming');
  process.env.LOCALAPPDATA = path.join(tauriMockRoot, 'Local');
  fs.mkdirSync(process.env.LOCALAPPDATA, { recursive: true });
}
const tauriSession = tauriBrokerMode ? process.env.ARC_POWER_TAURI_SESSION : null;
if (tauriBrokerMode && (typeof tauriSession !== 'string' || !/^[a-f0-9]{64}$/i.test(tauriSession))) {
  throw new Error('The Tauri backend requires an authenticated native-host session');
}
delete process.env.ARC_POWER_TAURI_SESSION;
const tauriPipe = tauriBrokerMode ? createTauriPipeTransport() : null;
delete process.env.ARC_POWER_TAURI_PIPE;
const tauriService = tauriBrokerMode ? createTauriServiceMode({
  token: tauriSession, ...tauriPipe,
  hostProcessId: process.ppid,
  onDisconnect: reason => { console.error(`[tauri] disconnected: ${reason}`); app.quit(); },
  onWindowClosed: () => app.quit(),
}) : null;
tauriService?.start();
const nativeTemperatureRefusalCache = tauriService && !mock ? Object.freeze({
  read: (target) => tauriService.requestNativeStore('temperature-refusal-cache-read', [target]),
  record: (target, publication) => tauriService.requestNativeStore('temperature-refusal-cache-record', [target, publication]),
  poison: (reason) => tauriService.requestNativeStore('temperature-refusal-cache-poison', [String(reason ?? 'unknown refusal-cache failure')]),
  onFatal: (reason) => {
    console.error(`[tauri] temperature refusal cache authority is unavailable: ${String(reason ?? 'unknown failure')}`);
    app.quit();
  },
}) : null;
if (tauriService && !mock) {
  // The native host owns the shared FIFO for normal Tauri apply roots that
  // enter through this bridge. The broker keeps its existing apply/preflight
  // and cache work inside the granted turn during this migration step.
  setBrokerApplyTransactionDelegate(async (run, { label, timeoutMs }) => {
    const requestId = randomUUID().replaceAll('-', '');
    const cancelBeforeRun = async (reason) => {
      let acknowledgement;
      try {
        acknowledgement = await tauriService.requestNativeStore('apply-transaction-cancel', [requestId]);
      } catch (cancelError) {
        throw new Error(`Could not safely cancel the native GPU apply transaction: ${cancelError.message}`, { cause: reason });
      }
      if (!acknowledgement || typeof acknowledgement.cancelled !== 'boolean') {
        throw new Error('The native GPU apply transaction could not confirm cancellation.', { cause: reason });
      }
      throw reason;
    };
    let lease;
    try {
      lease = await tauriService.requestNativeStore('apply-transaction-begin', [requestId, label, timeoutMs]);
    } catch (error) {
      return cancelBeforeRun(error);
    }
    if (!lease || typeof lease.token !== 'string'
      || !/^[a-f0-9]{32}$/.test(lease.token)
      || !Number.isSafeInteger(lease.sequence) || lease.sequence <= 0) {
      return cancelBeforeRun(new Error('The native GPU apply transaction returned an invalid lease.'));
    }
    try {
      const started = await tauriService.requestNativeStore('apply-transaction-activate', [requestId, lease.token]);
      if (!started || started.sequence !== lease.sequence) {
        return cancelBeforeRun(new Error('The native GPU apply transaction could not confirm its start.'));
      }
    } catch (error) {
      return cancelBeforeRun(error);
    }

    let result;
    let operationError;
    try {
      result = await run(lease.sequence);
    } catch (error) {
      operationError = error;
    }
    let finishError;
    for (let attempt = 0; attempt < 2; attempt += 1) {
      try {
        const finished = await tauriService.requestNativeStore(
          'apply-transaction-finish', [requestId, lease.token], { timeoutMs: 5_000 },
        );
        if (!finished || finished.finished !== true) {
          throw new Error('The native GPU apply transaction did not confirm release.');
        }
        finishError = null;
        break;
      } catch (error) {
        finishError = error;
      }
    }
    if (finishError && operationError) {
      throw new AggregateError([operationError, finishError], 'GPU apply failed and native transaction release is unknown.');
    }
    if (finishError) throw new Error(`Native GPU apply transaction release is unknown: ${finishError.message}`, { cause: finishError });
    if (operationError) throw operationError;
    return result;
  });
}
const useNativeHostShortcuts = Boolean(tauriService);
if (tauriBrokerMode) app.on('window-all-closed', () => {});
app.on('will-quit', () => { if (tauriService) void tauriService.hostOperation('host-exit').catch(() => {}); });
// The portable launcher normally keeps the original artifact path in this
// environment variable while Electron runs from its temporary extraction
// directory. Some launch paths do not preserve that variable, so the packaged
// Windows fallback reads the immediate parent executable as a second filename
// proof. This is read-only and runs only when the environment marker is absent.
function portableParentExecutableFile() {
  if (!app.isPackaged || process.platform !== 'win32' || !process.ppid) return null;
  try {
    const output = execFileSync('powershell.exe', [
      '-NoLogo', '-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass',
      '-Command', `(Get-CimInstance Win32_Process -Filter "ProcessId=${process.ppid}").ExecutablePath`,
    ], { encoding: 'utf8', windowsHide: true, timeout: 2000 });
    const parent = String(output).trim();
    return parent || null;
  } catch {
    return null;
  }
}

// HKLM-first installed-build classification. The per-machine NSIS setup
// registers under HKLM; HKCU is the legacy per-user spelling. A hive counts
// only when its InstallLocation is the running executable's directory, the
// executable named there exists, and its FileVersion is strict x.y.z. A
// present-but-invalid HKLM entry is diagnosed and falls through to HKCU.
// Classification only: nothing here deletes or repairs a registration. The
// classifier is pure (readers injected) so fixtures can pin it, apart from
// the module-scope `path` it resolves with.
function classifyInstalledRegistryRegistration({ readRegistration, executablePath, executableExists, executableFileVersion } = {}) {
  const diagnostics = [];
  for (const source of ['HKLM', 'HKCU']) {
    let registration = null;
    try { registration = readRegistration?.(source); } catch { registration = null; }
    if (!registration) continue;
    const invalid = (reason) => diagnostics.push(`${source} registration present but invalid for installed-build classification: ${reason}; falling through to the next source`);
    const installLocation = typeof registration.InstallLocation === 'string' ? registration.InstallLocation.trim() : '';
    if (!installLocation) { invalid('InstallLocation is missing'); continue; }
    if (path.resolve(installLocation).toLowerCase() !== path.dirname(path.resolve(executablePath)).toLowerCase()) {
      invalid(`InstallLocation ${installLocation} is not the running executable directory`);
      continue;
    }
    const candidateExe = path.join(path.resolve(installLocation), path.basename(executablePath));
    if (!executableExists(candidateExe)) { invalid(`executable does not exist: ${candidateExe}`); continue; }
    const fileVersion = executableFileVersion(candidateExe);
    if (typeof fileVersion !== 'string' || !/^\d+\.\d+\.\d+$/.test(fileVersion)) {
      invalid(`executable FileVersion is not strict x.y.z: ${JSON.stringify(fileVersion ?? null)}`);
      continue;
    }
    return { source, registration, executablePath: candidateExe, fileVersion, diagnostics };
  }
  return { source: null, registration: null, executablePath: null, fileVersion: null, diagnostics };
}

function installedExecutableFileVersion(executablePath) {
  if (!executablePath || process.platform !== 'win32') return null;
  try {
    const output = execFileSync('powershell.exe', [
      '-NoLogo', '-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass',
      '-Command', `[Diagnostics.FileVersionInfo]::GetVersionInfo('${String(executablePath).replaceAll("'", "''")}').FileVersion`,
    ], { encoding: 'utf8', windowsHide: true, timeout: 2000 });
    const text = String(output).trim();
    return text || null;
  } catch {
    return null;
  }
}

function installedRegistryMatchesExecutable() {
  if (!app.isPackaged || process.platform !== 'win32') return false;
  const classification = classifyInstalledRegistryRegistration({
    readRegistration: (source) => readInstalledRegistryRegistration(source),
    executablePath: process.execPath,
    executableExists: (candidate) => { try { return fs.existsSync(candidate); } catch { return false; } },
    executableFileVersion: installedExecutableFileVersion,
  });
  for (const diagnostic of classification.diagnostics) {
    console.warn(`[installed-registry] ${diagnostic}`);
  }
  return classification.source !== null;
}

function readInstalledRegistryRegistration(hive = 'HKCU') {
  if (!app.isPackaged || process.platform !== 'win32') return null;
  // The NSIS setup registers per-machine in the 64-bit HKLM view (SetRegView
  // 64); this packaged process is 64-bit, so the default PowerShell view
  // reads the same key. The hive is chosen from internal literals only.
  const hivePath = hive === 'HKLM'
    ? 'HKLM:\\SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Arc Power'
    : 'HKCU:\\Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Arc Power';
  try {
    const output = execFileSync('powershell.exe', [
      '-NoLogo', '-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass',
      '-Command', `try { $entry = Get-ItemProperty -LiteralPath '${hivePath}' -ErrorAction Stop; [pscustomobject]@{ DisplayName = [string]$entry.DisplayName; DisplayVersion = [string]$entry.DisplayVersion; InstallLocation = [string]$entry.InstallLocation; DisplayIcon = [string]$entry.DisplayIcon; UninstallString = [string]$entry.UninstallString } | ConvertTo-Json -Compress } catch {}`,
    ], { encoding: 'utf8', windowsHide: true, timeout: 2000 });
    const text = String(output).trim();
    return text ? JSON.parse(text) : null;
  } catch {
    return null;
  }
}

const parentExecutableFile = process.env.PORTABLE_EXECUTABLE_FILE
  ? null
  : portableParentExecutableFile();
const portableStartupPath = resolvePortableStartupPath({
  portableExecutableFile: process.env.PORTABLE_EXECUTABLE_FILE ?? null,
  portableExecutableDir: process.env.PORTABLE_EXECUTABLE_DIR ?? null,
  parentExecutableFile,
});
const portableWrapperPath = resolvePortableWrapperPath({
  portableExecutableFile: process.env.PORTABLE_EXECUTABLE_FILE ?? null,
  portableExecutableDir: process.env.PORTABLE_EXECUTABLE_DIR ?? null,
  parentExecutableFile,
});
// A native portable host is transient. Persist the actual outer wrapper,
// including duplicate-download suffixes, for launches and maintenance proofs.
const tauriLaunchPath = tauriHostExecutable ? portableStartupPath ?? tauriHostExecutable : null;

const applyProfileIdx = process.argv.indexOf('--apply-profile');
const applyProfileId = applyProfileIdx >= 0 ? process.argv[applyProfileIdx + 1] : null;
// M2C-C apply-worker mode: `--apply-worker <reqFile> <outFile>`.
const applyWorkerIdx = process.argv.indexOf('--apply-worker');
const workerReqFile = applyWorkerIdx >= 0 ? process.argv[applyWorkerIdx + 1] : null;
const workerOutFile = applyWorkerIdx >= 0 ? process.argv[applyWorkerIdx + 2] : null;
// M17i sysman-helper mode: `--sysman-helper <reqFile> <outFile>` (the
// IGCL-free process running the power-limits consumer - spawned by the
// helper proxy, never by a user).
const sysmanHelperIdx = process.argv.indexOf('--sysman-helper');
const sysmanHelperReqFile = sysmanHelperIdx >= 0 ? process.argv[sysmanHelperIdx + 1] : null;
const sysmanHelperOutFile = sysmanHelperIdx >= 0 ? process.argv[sysmanHelperIdx + 2] : null;
// M17m DETACHED PIPE sysman-helper mode: `--sysman-helper-pipe` (NO args) -
// the named-pipe server form (run A ADDED the pipe mode ALONGSIDE the M17l
// stdin mode; run B REMOVED the stdin mode + its `--sysman-helper-persist`
// branch + swapped the proxy's spawn arg - no dead-flag window).
const sysmanHelperPipeIdx = process.argv.indexOf('--sysman-helper-pipe');

// M19 THE BOUNDED BOOT WARM (the PL2 fix - the user: 'PL2 needs to apply
// instantly like it should have before', 'if i do 300W it should do
// 300w/300w'). The M17k boot-order promise ('the helper's ze init lands
// while the machine is idle, before the backend load opens the arbitration
// window') was never HONORED: `void realSysmanLimits.warm?.()` is fire-and-
// forget, so the helper's ze init RACES the backend's IGCL load + the boot
// probe writes. A fresh ze init INSIDE the window fails (the M17j measured
// window: fresh inits fail for 8+ s after an IGCL write - zesInit
// ERROR_UNINITIALIZED), so the helper never establishes its ze context and
// every apply that session answers the instant not-ready verdict -> the
// V2-clamp -> PL2 = min(requested, 252) = 252 (the user's exact complaint).
// THE FIX: bound-AWAIT the warm - the fresh helper's ze init lands in
// ~0.5 s (the M17o2 live evidence: 5/5, even 2 s after a write; the Acer
// Predator tool applies its profile 300/300 instantly by spawning a fresh
// helper per apply), so the boot warm gets up to SYSMAN_WARM_BOUND_MS to
// establish the context BEFORE the backend load. The proxy now waits for the
// helper's explicit `ready` signal as part of that boot warm, rather than
// treating a connected pipe as initialized. A helper that genuinely cannot
// init never stalls the boot past the bound (the apply's own bounded
// fresh-spawn retry in runSysmanCompanion covers the rest).
const SYSMAN_WARM_BOUND_MS = 10000;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

/** M19: bound-await the proxy warm (idempotent, never throws). New proxies
 *  wait for the helper's explicit ready line; older/test doubles that only
 *  expose warm() retain the socket-connect fallback. A warm that lands inside
 *  the bound gives the whole session working PL2 (300/300 on every apply).
 *  @param {{ warm?: () => Promise<unknown>, warmUntilReady?: (timeoutMs: number) => Promise<boolean> } | null | undefined} proxy */
async function boundWarm(proxy) {
  if (!proxy || typeof proxy.warm !== 'function') return;
  try {
    const warm = typeof proxy.warmUntilReady === 'function'
      ? proxy.warmUntilReady(SYSMAN_WARM_BOUND_MS)
      : proxy.warm();
    await Promise.race([warm, sleep(SYSMAN_WARM_BOUND_MS)]);
  } catch {
    // a warm failure degrades silently - the apply's not-ready retry covers it
  }
}

// M23 CHANGE 3 / PART A (the full-close reap): the SYSMAN SHUTDOWN BOUND -
// the helper-proxy shutdown handshake bound (~1 s, the proxy's own
// shutdownBoundMs). The worker + boot-apply branches BOUND-AWAIT the
// shutdown BEFORE app.exit: those branches exit immediately after the
// apply, so a fire-and-forget socket.write would be torn down before the
// op flushes and the helper would survive (the boot task must not leave a
// helper behind either). ~1 s is fine on the sequential exit paths.
const SYSMAN_SHUTDOWN_BOUND_MS = 1000;

/** M23: bound-await the proxy shutdown (idempotent, never throws). */
async function boundShutdown(proxy) {
  if (!proxy || typeof proxy.shutdown !== 'function') return;
  try {
    await Promise.race([proxy.shutdown(), sleep(SYSMAN_SHUTDOWN_BOUND_MS)]);
  } catch {
    // a shutdown failure degrades silently - the helper-side idle backstop reaps it
  }
}
let bootWindowTheme = 'dark';
// Keep one stable Windows identity for installed and Portable launches. This
// fresh desktop identity also avoids reusing the generic-document taskbar
// cache created under the earlier identity.
// Bump the shell identity after the earlier desktop identity was observed
// cached with Windows' generic document icon. Keeping this value stable for
// the repaired release lets the shell reuse the branded resource thereafter.
const APP_USER_MODEL_ID = app.isPackaged ? ARC_POWER_APP_USER_MODEL_ID : ARC_POWER_DEVELOPMENT_APP_USER_MODEL_ID;
// Set the Windows identity while this module is loading, before Electron can
// create the startup splash or the main window. Keeping this at the earliest
// possible point prevents the shell from briefly assigning the default
// Electron/document taskbar identity to the first Arc Power window.
if (process.platform === 'win32') {
  try { app.setAppUserModelId(APP_USER_MODEL_ID); } catch { /* best effort */ }
}
// Keep the native Windows identity on the same generated resources used by
// the packaged executable. Live windows use the external ICO; Portable shell
// metadata uses its stable wrapper instead of the temporary extracted path.
const APP_ICON_PATH = path.join(__dirname, '..', 'assets', 'app-icon.ico');
const APP_ICON_PNG_PATH = path.join(__dirname, '..', 'assets', 'icon.png');
const TRAY_ICON_PATH = path.join(__dirname, '..', 'assets', 'tray-icon.png');
const PACKAGED_TASKBAR_ICON_PATH = path.join(process.resourcesPath, 'ArcPowerTaskbar-blue-gradient.ico');
const PACKAGED_APP_ICON_PATH = path.join(process.resourcesPath, 'app-icon.ico');
const PACKAGED_APP_ICON_FALLBACK_PATH = path.join(process.resourcesPath, 'app-icon-fallback.ico');
const BUILD_APP_ICON_PATH = path.join(__dirname, '..', '..', 'build', 'icon.ico');
function firstExistingIconPath(candidates) {
  for (const candidate of candidates) {
    if (typeof candidate !== 'string' || candidate.length === 0) continue;
    try {
      if (fs.existsSync(candidate)) return candidate;
    } catch { /* try the next source */ }
  }
  return null;
}
// Keep every shell-facing packaged path outside app.asar. The second packaged
// copy is a build-time fallback for an incomplete release payload; only an
// unpackaged development launch may use source/build paths.
const WINDOWS_APP_ICON_PATH = firstExistingIconPath(app.isPackaged
  ? [PACKAGED_TASKBAR_ICON_PATH, PACKAGED_APP_ICON_PATH, PACKAGED_APP_ICON_FALLBACK_PATH]
  : [APP_ICON_PATH, BUILD_APP_ICON_PATH]);
const APP_ICON_PNG_FALLBACK_PATH = firstExistingIconPath([
  APP_ICON_PNG_PATH,
  path.join(__dirname, '..', '..', 'build', 'icon.png'),
]);
const APP_ICON = (() => {
  // Keep the live handle and shell metadata on the same multi-size icon.
  // The branded resource filename also gives the shell a fresh icon resource
  // when upgrading from the older logo without changing application identity.
  for (const iconPath of [WINDOWS_APP_ICON_PATH, APP_ICON_PATH]) {
    if (!iconPath) continue;
    try {
      const icon = nativeImage.createFromPath(iconPath);
      if (!icon.isEmpty()) return icon;
    } catch { /* try the PNG fallback */ }
  }
  try {
    const icon = nativeImage.createFromBuffer(fs.readFileSync(APP_ICON_PNG_PATH));
    if (!icon.isEmpty()) return icon;
  } catch { /* try the packaged/build fallback */ }
  if (APP_ICON_PNG_FALLBACK_PATH && APP_ICON_PNG_FALLBACK_PATH !== APP_ICON_PNG_PATH) {
    try {
      const icon = nativeImage.createFromBuffer(fs.readFileSync(APP_ICON_PNG_FALLBACK_PATH));
      if (!icon.isEmpty()) return icon;
    } catch { /* fall through to the external ICO */ }
  }
  return nativeImage.createEmpty();
})();

function applyWindowIdentity(win) {
  if (!APP_ICON.isEmpty()) {
    try { win.setIcon(APP_ICON); } catch { /* best effort */ }
  }
  if (process.platform !== 'win32') return;
  const taskbarExecutablePath = tauriLaunchPath ?? portableWrapperPath ?? process.execPath;
  const taskbarIconPath = resolveTaskbarIconPath({ portableWrapperPath, windowIconPath: WINDOWS_APP_ICON_PATH });
  try {
    const details = {
      appId: APP_USER_MODEL_ID,
      // Windows persists this reference beyond the Portable extraction's
      // lifetime. Its stable wrapper contains the same approved icon frames.
      appIconPath: taskbarIconPath ?? undefined,
      appIconIndex: 0,
      relaunchCommand: `"${taskbarExecutablePath}"`,
      relaunchDisplayName: 'Arc Power',
    };
    // A missing external resource must never be handed to Windows as an
    // invalid shell icon path. The stable AppUserModelId still groups the
    // window; packaged builds normally take the first candidate above.
    win.setAppDetails(details);
  } catch { /* best effort on platforms without taskbar details */ }
}

function createWindow(backgroundColor = '#0f1116', show = true, theme = bootWindowTheme, savedWindowState = null, persistWindowState = null) {
  const restoredWindowState = savedWindowState ?? {
    normalBounds: { width: 1280, height: 820 }, maximized: false,
  };
  const normalBounds = restoredWindowState.normalBounds;
  if (tauriService) {
    const bounds = { ...normalBounds };
    if (!Number.isFinite(bounds.x) || !Number.isFinite(bounds.y)) {
      const area = screen.getPrimaryDisplay().workArea;
      bounds.x = Math.round(area.x + (area.width - bounds.width) / 2);
      bounds.y = Math.round(area.y + (area.height - bounds.height) / 2);
    }
    return tauriService.createWindow({ bounds, maximized: restoredWindowState.maximized, show, persistWindowState });
  }
  const win = new BrowserWindow({
    ...normalBounds,
    minWidth: 980,
    minHeight: 640,
    title: 'Arc Power',
    // 1.0.1 Themes (M3): the persisted theme's background (the caller
    // resolves it before createWindow; the Dark Steel default here).
    backgroundColor,
    // Create every window hidden until its native identity has been applied.
    // A visible BrowserWindow can make Windows create the taskbar button with
    // the generic document icon before win.setIcon/setAppDetails run. The
    // requested `show` value is honored in the ready-to-show handler below;
    // start-minimized and splash-held windows remain hidden.
    show: false,
    // Use the same multi-size ICO at construction and on the live handle.
    icon: WINDOWS_APP_ICON_PATH ?? undefined,
    // M2b UX: no visible Electron menu bar (an Alt-key shortcut can reveal
    // it later if ever needed).
    autoHideMenuBar: true,
    // M4-D: the INTEGRATED title bar - the window is frameless and
    // the renderer draws the title bar (draggable region + brand + window
    // controls wired to window-minimize/maximize-toggle/close). Resizing
    // still works (resizable defaults true - Windows draws the edge resize
    // handles for frameless windows).
    frame: false,
    webPreferences: {
      backgroundThrottling: false,
      contextIsolation: true,
      sandbox: true,
      nodeIntegration: false,
      preload: path.join(__dirname, '..', 'preload.cjs'),
    },
  });
  // Apply the icon after the native window handle exists, then reapply it at
  // both native lifecycle points. This closes the timing gap where Windows
  // can create the taskbar button with Electron's generic document icon
  // before the renderer has finished loading.
  applyWindowIdentity(win);
  win.webContents.once('did-finish-load', () => applyWindowIdentity(win));
  win.once('ready-to-show', () => {
    applyWindowIdentity(win);
    if (show && !win.isDestroyed()) win.show();
  });
  win.webContents.on('console-message', (event) => {
    // Electron >= 30: the event object carries { level, message, ... }.
    const level = typeof event.level === 'number' ? event.level : 0;
    const message = typeof event.message === 'string' ? event.message : '';
    // M17d (Run E): the profile run forwards the renderer's info-level
    // marks too (the first-paint / first-caps / boot-complete stages live in
    // the renderer boot path - the harness's stage table needs them; a
    // product run never forwards info lines). The receipt elapsed stamps the
    // renderer marks with the same clock as the main-process stages.
    if (profileBoot && level === 0) console.log(`[renderer @+${profileElapsedMs()}ms] ${message}`);
    if (level >= 2) console.error(`[renderer] ${message}`);
  });
  // M4-D: the pushed window:maximized-changed channel - the
  // title-bar max button follows the live maximize state (the renderer
  // subscribes via preload's onWindowMaximizedChanged).
  const sendMaximized = () => {
    if (!win.isDestroyed()) {
      win.webContents.send('window:maximized-changed', { maximized: win.isMaximized() });
    }
  };
  win.on('maximize', sendMaximized);
  win.on('unmaximize', sendMaximized);
  let windowStateTimer = null;
  const flushWindowState = () => {
    if (windowStateTimer) clearTimeout(windowStateTimer);
    windowStateTimer = null;
    if (!persistWindowState || win.isDestroyed()) return;
    try {
      const state = serializeWindowState(win.getNormalBounds(), win.isMaximized());
      if (state) persistWindowState(state);
    } catch { /* window geometry is best-effort persisted */ }
  };
  const scheduleWindowStateSave = () => {
    if (!persistWindowState || win.isDestroyed()) return;
    if (windowStateTimer) clearTimeout(windowStateTimer);
    windowStateTimer = setTimeout(flushWindowState, 300);
  };
  win.on('move', scheduleWindowStateSave);
  win.on('resize', scheduleWindowStateSave);
  win.on('maximize', scheduleWindowStateSave);
  win.on('unmaximize', scheduleWindowStateSave);
  // Closing to tray prevents destruction, so flush in the close event too.
  // For an ordinary close this also protects against a fast exit before the
  // debounced move/resize write has fired.
  win.on('close', flushWindowState);
  if (restoredWindowState.maximized) {
    try { win.maximize(); } catch { /* retain normal bounds if maximize fails */ }
  }
  // M4-D: push the INITIAL state once the renderer is up - the max
  // button must reflect a window that starts (or was restored to) the
  // maximized state even before any later maximize/unmaximize event.
  win.webContents.on('did-finish-load', sendMaximized);
  // M17d (Run E): the profile window run passes the harness flag to the
  // renderer via the load query (the renderer is sandboxed - no env access;
  // its boot marks are gated on the same flag so product runs never emit
  // the harness lines).
  win.loadFile(path.join(__dirname, '..', 'renderer', 'index.html'), {
    query: {
      theme: normalizeTheme(theme),
      ...(profileBoot ? { profileBoot: '1' } : {}),
    },
  });
  return win;
}

// M23 (user): --ui-verify windows must NOT flash on the user's screen - the
// suite drives the DOM/IPC/bounds/isVisible pins (all of which work on an
// opacity-0 window: it stays SHOWN + laid out at its real coordinates, only
// the OS presentation is transparent), so every window the harness creates
// (main, HUD overlay, advanced overlay) is made invisible this way. Product
// runs never call it (opacity stays 1).
function stealthVerifyWindow(win) {
  if (!uiVerify) return;
  try {
    win.setOpacity(0);
  } catch { /* best effort - a destroyed mid-verify window never throws */ }
}

// --- system tray (normal app path only - never headless) -------------------
// The menu is rebuilt from the persisted active profile at boot; M2b-B can
// rebuild it when the profile changes. M4J (G/S2): setupTray runs BEFORE
// createWindow (it needs only the store + closures; getWindow: () => win
// resolves lazily) - a start-hidden (tray) session is never stranded without
// its tray. `createTrayImpl` is injectable: --ui-verify passes a COUNTING
// probe (the windowOps pattern - no real Tray mid-verify) that records the
// toggle handler so 'a tray click shows the hidden window' is assertable.
let trayRef = null;
async function setupTray({ getWindow, backend, store, oldIgcl, applyRunner, sysmanPowerLimits = null, createTrayImpl = createTray, iconPath = null }) {
  // M17e (the user addition): the SHOW-WINDOW action - restores a
  // minimized window + focuses it; shows + focuses a hidden one. Shared by
  // the menu toggle's show branch and the tray DOUBLE-CLICK (the user's
  // request: double-clicking the tray icon opens the app - the left-click
  // single click behavior is unchanged, the context menu owns the toggle).
  const showMainWindow = () => {
    const win = getWindow();
    if (!win) return;
    if (win.isMinimized()) {
      win.restore();
      win.focus();
    } else {
      win.show();
      win.focus();
    }
  };
  const menuTemplate = async () => {
    let hasActiveProfile = false;
    try {
      const settings = await store.loadSettings();
      const profiles = await store.loadProfiles();
      hasActiveProfile = activeProfileEntries(settings, profiles).length > 0;
    } catch {
      hasActiveProfile = false;
    }
    return buildTrayMenuTemplate({
      hasActiveProfile,
      onToggle: () => {
        const win = getWindow();
        if (!win) return;
        // M4-D Round-1 F5 (tray restore): a MINIMIZED window reports
        // isVisible() === true - the old `if (win.isVisible()) hide()` would
        // hide a minimized window instead of restoring it (the user could
        // never restore a start-hidden (tray) session from the tray). The
        // isMinimized -> restore branch runs FIRST; only a visible,
        // non-minimized window toggles to hidden.
        const action = trayToggleAction({ isMinimized: win.isMinimized(), isVisible: win.isVisible() });
        if (action === 'restore') {
          win.restore();
          win.focus();
        } else if (action === 'hide') {
          win.hide();
        } else {
          showMainWindow();
        }
      },
      onApplyProfile: () => trayApplyActiveProfile({
        backend,
        store,
        oldIgcl,
        applyRunner,
        // M17i: the tray apply is an in-process electron+IGCL apply of the
        // acceptance-1 class - the sysman companion must delegate to the
        // IGCL-free helper there too (the proxy; null in the mock seam's
        // no-sysman variant - the honest skip).
        sysmanPowerLimits,
        // M16-F1 (D2): the renderer state push needs the main window
        // (resolved lazily - the tray can exist before the window in a
        // start-minimized session; a destroyed window never receives).
        getWindow,
        // The module-level trayRef is assigned AFTER setupTray returns -
        // pass a getter so the click handler sees the LIVE tray, never a
        // stale null (the balloon path needs it).
        getTray: () => trayRef,
        log: (s) => console.error(s),
      }),
      onQuit: () => app.quit(),
    });
  };
  const tray = createTrayImpl({ tray: Tray, nativeImage, Menu, template: await menuTemplate(), iconPath });
  trayRef = tray;
  // M17e: the tray DOUBLE-CLICK shows/focuses the main window (the user's
  // request). Electron's Tray emits 'double-click' on Windows; the
  // ui-verify probe's .on records the handler so the wiring is assertable.
  if (typeof tray.on === 'function') {
    tray.on('double-click', showMainWindow);
  }
  // Rebuild the menu when the active profile changes (M2b-B calls this via
  // the window; for now the boot-time state is enough).
  tray.rebuildMenu = async () => { tray.setContextMenu(Menu.buildFromTemplate(await menuTemplate())); };
  return tray;
}

async function main() {
  let maintenanceRestartPending = false;
  // This support path exits before normal startup, profiles, fan capability
  // probes, boot apply, recording, and the RTSS controller are constructed.
  if (gpuDiagnostics) {
    const backend = createBackend({ kind: 'igcl', igcl: { allowAutoWaiver: false } });
    let exitCode = 0;
    try {
      const report = await collectGpuReadOnlyDiagnostics(backend);
      const output = path.join(app.getPath('desktop'), `Arc-Power-GPU-Report-${Date.now()}.json`);
      fs.writeFileSync(output, JSON.stringify({ appVersion: app.getVersion(), ...report }, null, 2), { flag: 'wx' });
      if (report.initError) exitCode = 1;
      console.log(`[gpu-diagnostics] Read-only GPU report saved: ${output}`);
    } catch (error) {
      exitCode = 1;
      console.error(`[gpu-diagnostics] ${error instanceof Error ? error.message : String(error)}`);
    } finally {
      try { await backend.close(); } catch { /* Preserve the diagnostic result. */ }
    }
    app.exit(exitCode);
    return;
  }
  const installedBuild = app.isPackaged && !portableWrapperPath && installedRegistryMatchesExecutable();
  // Set the Windows identity before any window is created so taskbar grouping
  // resolves to the Arc Power app and not a stale/default Electron identity.
  if (!headless && !uiVerify && !profileBoot && !mock) {
    try { app.setAppUserModelId(APP_USER_MODEL_ID); } catch { /* best effort */ }
  }
  // Register this before any startup work. The callback runs on Electron's
  // first ready turn, so the loader can paint while the rest of this function
  // prepares the cache, backend, profiles, tray, and renderer.
  let startupSplash = null;
  let startupSplashTimeout = null;
  const selectReleaseNative = tauriService && !mock
    ? (release, buildKind, currentVersion) => tauriService.requestNativeStore(
      'update-release-select', [release, buildKind, currentVersion])
    : null;
  const startupBuildKind = deriveBuildKind({ mock, installedBuild, isPackaged: app.isPackaged, portableWrapperPath });
  const nativeStartupUpdate = Boolean(tauriService && !mock && !tauriSplashProbe);
  const startupUpdate = nativeStartupUpdate ? null : createStartupUpdateCoordinator({
    check: tauriSplashProbe
      ? async () => ({ available: tauriSplashProbe === 'available', version: '9.9.9-mock' })
      : tauriService && !mock
        ? ({ intent = 'startup' }) => tauriService.requestNativeStore('update-check', [{ intent }])
      : (options) => checkForUpdates({ ...options, selectReleaseNative }),
  });
  const dismissStartupSplash = () => {
    if (startupSplashTimeout) {
      clearTimeout(startupSplashTimeout);
      startupSplashTimeout = null;
    }
    if (nativeStartupUpdate && shouldPrepareStartupSplash) {
      void tauriService.hostOperation('startup-splash-dismiss').catch((err) => {
        console.error(`[splash] unable to dismiss native startup window: ${err.message}`);
      });
      return;
    }
    if (!startupSplash) return;
    try {
      if (!startupSplash.isDestroyed()) startupSplash.close();
    } catch { /* best effort during shutdown */ }
    startupSplash = null;
  };
  const shouldPrepareStartupSplash = (app.isPackaged || tauriSplashProbe)
    && (startupBuildKind === 'installed' || startupBuildKind === 'portable')
    && !headless && !uiVerify && !profileBoot && (!mock || tauriSplashProbe) && !bootApply
    && !process.argv.includes('--clear-cache')
    && !process.argv.some((arg) => arg.startsWith('--arc-power-maintenance='))
    && !workerReqFile && !sysmanHelperReqFile && sysmanHelperPipeIdx < 0
    && !applyProfileId;
  let startupSplashReady = null;

  // Do not call app.whenReady() until the versioned cache gate has selected
  // the current userData path. Electron initializes and can lock its default
  // `%APPDATA%\\arc-power` path as soon as readiness is requested; doing that
  // before the migration reset makes the normal window path fail while the
  // headless path still appears healthy.
  const prepareStartupSplash = () => {
    if (!shouldPrepareStartupSplash) return;
    if (tauriSplashProbe) console.log(`[startup-probe] splash requested: ${tauriSplashProbe}`);
    startupSplashReady = app.whenReady().then(async () => {
      if (nativeStartupUpdate) {
        // Install the one-shot gate before publishing service readiness. The
        // native host owns the splash window and starts the update check.
        const decision = tauriService.waitForStartupUpdateDecision();
        await tauriService.publishAvailable();
        return decision;
      }
      // Start independently of splash creation: a failed BrowserWindow must
      // not remove the titlebar's startup update check.
      const startupUpdatePromise = startupUpdate.start({ buildKind: startupBuildKind });
      void startupUpdatePromise.catch((err) => console.log(`[update] startup check failed: ${err.message}`));
      const chooseStartupUpdate = guardMainFrameIpcHandler('splash:update-choice', () => startupSplash, async (_event, action) => {
        if (action !== 'skip') throw new Error('startup update choice must be skip');
        return startupUpdate.choose('skip');
      });
      ipcMain.handle('splash:update-choice', chooseStartupUpdate);
      tauriService?.register('splash:update-choice', chooseStartupUpdate);
      const startupUpdateHandoff = createStartupUpdateHandoff({
        coordinator: startupUpdate,
        buildKind: startupBuildKind,
        portableWrapperPath,
        downloadUpdate: async (...args) => {
          if (tauriSplashProbe) throw new Error('Startup splash mock probe cannot download updates');
          if (tauriService && !mock) {
            const [assetUrl] = args;
            return tauriService.requestNativeStore('update-download', [assetUrl], { timeoutMs: 30 * 60 * 1000 });
          }
          return (await import('./auto-update.js')).downloadUpdate(...args);
        },
        installUpdate: async (...args) => {
          if (tauriSplashProbe) throw new Error('Startup splash mock probe cannot install updates');
          if (tauriService && !mock) {
            const [token] = args;
            return tauriService.requestNativeStore('update-install', [token]);
          }
          return (await import('./auto-update.js')).installUpdate(...args);
        },
        completeUpdate: (handoff) => startupUpdate.completeUpdate(handoff),
      });
      const applyStartupUpdate = guardMainFrameIpcHandler('splash:update-now', () => startupSplash, async () => startupUpdateHandoff.updateNow());
      ipcMain.handle('splash:update-now', applyStartupUpdate);
      tauriService?.register('splash:update-now', applyStartupUpdate);
      try {
        startupSplash = createStartupSplash({
          ...(tauriService ? { createWindow: options => tauriService.createAuxWindow('splash', options) } : {}),
          onFatalLoad: () => {
            const failure = startupUpdate.fatalSplashFailure();
            if (failure.action === 'abort') app.quit();
          },
        });
        attachStartupUpdateStatus(startupSplash, startupUpdate);
        startupSplash.on('close', (event) => {
          // Alt+F4 or a window-manager close must not strand the main process
          // while an update is downloading or recovering from a failed
          // handoff. The user can still choose Skip once the retryable
          // available state is painted; a successful handoff is allowed to
          // close because completeUpdate() has resolved the restart decision.
          if (shouldBlockStartupSplashClose({
            updatePending: startupUpdate.updatePending(),
            restartResolved: startupUpdate.restartResolved(),
            handoffStarted: startupUpdate.handoffStarted(),
            fatalSplashFailure: startupUpdate.fatalSplashFailed(),
          })) event.preventDefault();
        });
        startupSplash.once('closed', () => startupUpdate.continueWithoutPrompt());
        // Splash choices precede full device-service registration. Publish the
        // early handlers without marking the main service composition ready.
        await tauriService?.publishAvailable();
      } catch (err) {
        console.error(`[splash] unable to create startup window: ${err.message}`);
        startupUpdate.continueWithoutPrompt();
      }
      return startupUpdate.decision();
    });
  };

  // M52: acquire the UI lock while Electron still has its default
  // %APPDATA%\arc-power userData identity. Switching to ArcPowerCache first
  // would let a legacy process and this process acquire different locks.
  const instanceLockMode = { headless, uiVerify, bootApply, applyProfileId, workerReqFile, mock };
  const instanceLockUserDataPath = app.getPath('userData');
  let windowForInstance = null;
  let pendingSecondInstance = false;
  let instanceLockAcquired = false;
  if (shouldUseInstanceLock(instanceLockMode)) {
    const { acquired } = acquireInstanceLock({
      requestSingleInstanceLock: () => app.requestSingleInstanceLock(),
      mode: instanceLockMode,
    });
    if (!acquired) {
      const currentVersion = app.getVersion();
      const previousVersion = readArcPowerLastOpenedVersionSync(app.getPath('appData'));
      if (portableWrapperPath && compareArcPowerVersions(currentVersion, '1.2.3') >= 0
        && (previousVersion === null || compareArcPowerVersions(currentVersion, previousVersion) > 0)) {
        try {
          dialog.showMessageBoxSync({
            type: 'info',
            buttons: ['OK'],
            title: 'Arc Power cache cleanup is waiting',
            message: 'A prior Portable instance is still running.',
            detail: `Arc Power ${currentVersion} will clear its caches after the older instance closes. Close the running Arc Power window, then start this Portable release again. No settings or Intel driver downloads are being removed.`,
          });
        } catch {
          console.log(`[cache] Arc Power ${currentVersion} needs to clear caches after the running Portable instance closes; close it and start this release again.`);
        }
      }
      console.log('[boot] another Arc Power instance is running - quitting');
      app.quit();
      return;
    }
    instanceLockAcquired = true;
    app.on('second-instance', () => {
      // The event may arrive while synchronous cache setup or later async
      // boot work is still in progress. Defer the restore until the window
      // exists; launches after that use the same focus path immediately.
      if (windowForInstance) {
        focusExistingWindow(windowForInstance);
      } else {
        pendingSecondInstance = true;
      }
    });
  }

  // The version-aware cache gate must run before Electron selects userData.
  // It clears every known disposable Arc Power root only when this packaged
  // build is newer than the last one opened (or when maintenance explicitly
  // requests it). The durable ArcPower profile directory is not a target.
  let cachePath;
  try {
    const maintenanceAction = readMaintenanceAction(process.argv);
    const maintenanceToken = readMaintenanceToken(process.argv);
    // One-shot maintenance flags are consumed before any downstream relaunch
    // or application code can forward them as normal renderer arguments.
    process.argv = filterRelaunchArgs(process.argv);
    if (maintenanceAction !== null && !instanceLockAcquired) {
      throw new Error('Cache maintenance requires the normal Arc Power application instance');
    }
    const appDataPath = app.getPath('appData');
    const localAppDataPath = typeof process.env.LOCALAPPDATA === 'string'
      && path.isAbsolute(process.env.LOCALAPPDATA)
      ? process.env.LOCALAPPDATA
      : null;
    if (maintenanceAction === 'reset' || maintenanceAction === 'reset-with-drivers') {
      consumeMaintenanceReceiptSync(appDataPath, {
        action: maintenanceAction,
        token: maintenanceToken,
        version: app.getVersion(),
        launchPath: tauriLaunchPath ?? portableWrapperPath ?? process.execPath,
      });
    }
    if (app.isPackaged && instanceLockAcquired) {
      cachePath = prepareArcPowerCacheSync(appDataPath, app.getVersion(), {
        localAppDataPath,
        activeLockPath: path.join(instanceLockUserDataPath, 'lockfile'),
        forceReset: maintenanceAction !== null,
      }).cachePath;
    } else {
      // Source/dev launches and helper modes do not run release migrations.
      // A headless smoke, elevated worker, or logon helper may run beside
      // an older UI and must never clear that UI's active cache folders.
      cachePath = resolveArcPowerCachePath(appDataPath);
      if (maintenanceAction !== null) {
        resetArcPowerCachesSync(appDataPath, {
          localAppDataPath,
          activeLockPath: path.join(instanceLockUserDataPath, 'lockfile'),
        });
      }
      else ensureCacheDirectorySync(cachePath);
    }
    // The shared instance lock stays held throughout both cleanup steps.
    if (maintenanceAction === 'reset' || maintenanceAction === 'reset-with-drivers') {
      resetArcPowerDataSync(appDataPath, { includeDriverDownloads: maintenanceAction === 'reset-with-drivers' });
    }
    app.setPath('userData', cachePath);
  } catch (err) {
    console.error(`[cache] unable to prepare ${cachePath}: ${err.message}`);
    app.exit(1);
    return;
  }
  if (tauriBrokerMode && !mock && process.env.RID_NATIVE_CACHE_PREFLIGHT === '1') {
    console.log('[startup-preflight] cache preparation passed; stopping before splash, GPU initialization and boot profiles');
    app.exit(0);
    return;
  }
  prepareStartupSplash();
  // --- M2C-C apply-worker mode (`--apply-worker <req> <out>`): ------------
  // hidden (no window, no tray), never re-elevates, exits after writing the
  // result file. Runs the SAME routed instant-apply core as the UI path.
  if (workerReqFile) {
    if (!workerOutFile) {
      console.error('--apply-worker requires <reqFile> <outFile>');
      app.exit(1);
      return;
    }
    // Authenticate and validate the request/output pair before warming the
    // Sysman helper or constructing any IGCL/OldIgcl object. A malformed or
    // tampered elevated request must not get a privileged native setup path
    // merely because the worker process was launched successfully.
    const workerAuth = await readAuthenticatedWorkerRequest({
      reqPath: workerReqFile,
      outPath: workerOutFile,
      workerSecret: process.env.RID_ARC_POWER_WORKER_SECRET ?? null,
    });
    if (!workerAuth.ok) {
      console.error(`[apply-worker] ${workerAuth.error}`);
      if (workerAuth.canWriteOutput) {
        await writeWorkerResult(workerOutFile, {
          requestId: workerAuth.requestId,
          op: 'worker-bootstrap',
          ok: false,
          error: workerAuth.error,
        }, process.env.RID_ARC_POWER_WORKER_SECRET ?? null);
      }
      app.exit(1);
      return;
    }
    // M17k: the EARLY warm-up in the worker branch (the same shape as the
    // window path): the proxy is constructed + WARMED BEFORE the worker's
    // backend/IGCL creation - the helper spawns while the machine is idle,
    // so its ze init lands before this process's own IGCL activity (the
    // worker's backend load) could open the arbitration window; the
    // worker's first sysman call then rides the ready helper (the
    // in-flight latch shares one connect with the warm - never a
    // double-spawn).
    const workerSysmanLimits = createSysmanHelperProxy({
      execPath: process.execPath,
      appPath: process.defaultApp ? app.getAppPath() : null,
      log: (s) => console.log(`[sysman-helper] ${s}`),
    });
    // M19: the warm is BOUND-AWAITED (not fire-and-forget) - the worker's
    // helper must be ready before ITS backend/IGCL load (the M17k shape).
    await boundWarm(workerSysmanLimits);
    // M2C-C S1: the extended-capability probe is constructed BEFORE the
    // backend and injected - the worker's getCapabilities (its clamp ranges)
    // must report the same extended ranges the UI path does.
    // M3-C-E: the worker's backend is pinned to ADVANCED mode so its caps
    // report the extended ranges whenever the 2023 runtime is capable (the
    // M3-C step-5 F1 capability refusal keys on the SAME probe result -
    // when the runtime cannot load, the worker's caps report the standard
    // ranges and extended values refuse with EXTENDED_UNAVAILABLE_MSG). The
    // worker's MODE refusal gate keys on the request's ocMode (a stock-mode
    // clamp here would silently cap extended values in advanced sessions:
    // exactly the forbidden behavior).
    const workerOldIgcl = new OldIgcl();
    let workerSystemInfo = null;
    try {
      // The elevated worker is a fresh process, so it cannot see the parent
      // renderer's lazy sysinfo cache. Build the same bounded CPU/RAM proof
      // here before constructing the backend; otherwise an eligible mobile
      // iGPU would be rejected solely because the write crossed elevation.
      workerSystemInfo = trustedCpuRamSnapshotOf(await collectSysinfo({ timeoutMs: 10000 }));
    } catch { /* the Shared Memory control remains fail-closed */ }
    const workerBackend = createBackend({
      kind: 'igcl',
      igcl: {
        extended: {
          isCapable: () => workerOldIgcl.isCapable(),
          isTempCapable: () => workerOldIgcl.isTempCapable(),
          isAvailable: () => workerOldIgcl.isAvailable(),
        },
        sysmanPowerLimits: workerSysmanLimits,
        ocMode: 'advanced',
        systemInfoOf: () => workerSystemInfo,
      },
    });
    // M30: the worker receives the durable key and uses the same routing
    // wrapper. With no OS snapshot in the short-lived worker, an OS-only key
    // cannot resolve and therefore refuses closed-loop rather than falling
    // back to IGCL adapter 0.
    const workerRoutedBackend = createUnifiedGpuBackend({ backend: workerBackend, sysinfo: null });
    const code = await runApplyWorker({
      reqPath: workerReqFile,
      outPath: workerOutFile,
      backend: workerRoutedBackend,
      oldIgcl: workerOldIgcl,
      // M17f/M17i: the worker is the ELEVATED apply process - the sysman
      // companion syncs the PL2 burst there too. M17i: the companion
      // DELEGATES to the IGCL-free helper (this process carries the IGCL
      // backend + OldIgcl - the measured zesInit poison combo) through the
      // proxy; the helper inherits the worker's elevation (the direct
      // spawn, no RunAs). M17k: the proxy is the WARMED one above (the
      // same shape as the window path).
      sysmanPowerLimits: workerSysmanLimits,
      workerSecret: process.env.RID_ARC_POWER_WORKER_SECRET ?? null,
      log: (s) => console.log(`[apply-worker] ${s}`),
    });
    // M23 CHANGE 3 (Part A): the ELEVATED worker's full close reaps the
    // helper BEFORE app.exit - the branch exits immediately after the
    // apply, so a fire-and-forget write would be torn down before the op
    // flushes (the worker must not leave a helper behind either). Bounded
    // (~1 s); the stated tradeoff (conscious): a full close mid-apply
    // kills the helper under the worker's in-flight set - the socket close
    // resolves that set as a failure. Benign - the process is exiting.
    await boundShutdown(workerSysmanLimits);
    app.exit(code);
    return;
  }

  // --- M17m --sysman-helper-pipe mode (NO args): -------------------------
  // the DETACHED machine-level sysman helper (M17m): the same IGCL-free
  // consumer process, but the transport is a Windows NAMED PIPE
  // (\\.\pipe\arcpower-sysman, node's net) and the lifecycle is DETACHED:
  // a client disconnect NEVER exits the helper - only the idle timeout
  // (RID_SYSMAN_HELPER_IDLE_MS, default 0 = NEVER - M17o the never-dying
  // helper) does, so the helper's ze context (init'd when the machine was
  // idle) outlives the app sessions. M17o2 THE MEASURED TRUTH: the
  // '12-20+ min arbitration window' NEVER EXISTED for FRESH processes - a
  // fresh process's ze init succeeds ALWAYS (5/5 live-proven, even 2 s
  // after a real elevated write), while the IN-PROCESS retry was provably
  // PERMANENTLY STUCK (PID 9404: attempt 1459+ over 50+ min; the ze
  // loader's per-process state after a failed init never recovers - a
  // FRESH PROCESS is required per retry). The init is therefore a SINGLE
  // attempt: a failed probe EXITS 77 (HELPER_INIT_FAILED_EXIT_CODE) and
  // the proxy's HEAL respawns a fresh helper. The per-connection ready
  // semantics + the globally serialized dispatch + the bind-conflict exit
  // (EADDRINUSE -> 0) live in runSysmanHelperPipeMode. THE HELPER'S OWN
  // LOG FILE (round-1 S3): %TEMP%\arcpower-sysman-helper.log carries the
  // init lines + the ready/response events + the PID + the init timestamp
  // (the same-helper assertion surface) - the consumer's log is pinned to
  // the SAME file. Like the one-shot branch, it sits BEFORE app.whenReady()
  // and therefore BEFORE the instance-lock gate: the helper is a SECOND
  // instance spawned while the UI holds the lock and must NEVER touch it
  // (single-instance.js untouched). (Run B: the M17j/M17l PERSISTENT
  // stdin branch was REMOVED in the same change as the proxy's spawn-arg
  // swap to this mode - no dead-flag window.)
  // M17o3 (the live finding, 2026-08-14): THE PROXY SPAWNS
  // src/main/sysman/helper-entry.js (the no-electron wiring of THIS
  // branch) with ELECTRON_RUN_AS_NODE=1 - a PLAIN NODE process, whose ze
  // init works (5/5 + the RUNASNODE probe: PL1 300 PL2 252 read back),
  // while the packaged helper spawned as the ELECTRON EXE fails its ze
  // init EVERY time (zesInit ERROR_UNINITIALIZED - 3/3 measured). THIS
  // BRANCH therefore stays ONLY for the DIRECT-INVOCATION parity (the
  // pipeline's live-detached-e2e + the gate harness run
  // `electron . --sysman-helper-pipe` directly) - the app never reaches
  // it anymore.
  if (sysmanHelperPipeIdx >= 0) {
    const helperLog = createSysmanHelperLogFileWriter();
    const igclWaiver = createIgclWaiverBridge({ log: (s) => helperLog(`[igcl-waiver] ${s}`) });
    let code = 1;
    try {
      code = await runSysmanHelperPipeMode({
        // M17o2 THE SINGLE INIT ATTEMPT on a FRESH consumer (the real
        // createSysmanPowerLimits LATCHES its degrade - a failed ze init
        // stays unavailable on that instance forever; the in-process retry
        // is gone, the fresh-process retry is the proxy's HEAL respawn).
        // The consumer's log is pinned to the helper's OWN log file.
        createConsumer: () => createSysmanPowerLimits({
          ensureVoltageWaiver: ({ physicalTarget, accepted }) => igclWaiver.setForTarget(physicalTarget, accepted),
          log: (s) => helperLog(`[sysman] ${s}`),
        }),
        log: (s) => helperLog(s),
      });
    } finally {
      igclWaiver.close();
    }
    app.exit(code);
    return;
  }

  // --- M17i --sysman-helper mode (`--sysman-helper <req> <out>`): --------
  // the sysman power-limits consumer in a DEDICATED IGCL-free process (the
  // M17i measured root cause: the consumer's zesInit fails with
  // ERROR_UNINITIALIZED ONLY when the IGCL is loaded inside an ELECTRON
  // process). This branch constructs NO backend and NO OldIgcl - the bare
  // context, so no IGCL DLL ever loads here. It sits BEFORE app.whenReady()
  // and therefore BEFORE the instance-lock gate: the helper is a SECOND
  // instance spawned while the UI holds the lock and must NEVER touch it
  // (single-instance.js untouched). Gated on the flag INDEX (round-1 N3) -
  // a bare `--sysman-helper` (zero args) must fail fast at the arg-count
  // guard below, never fall through to the UI path.
  if (sysmanHelperIdx >= 0) {
    if (!sysmanHelperOutFile) {
      console.error('--sysman-helper requires <reqFile> <outFile>');
      app.exit(1);
      return;
    }
    const igclWaiver = createIgclWaiverBridge({ log: (s) => console.log(`[igcl-waiver] ${s}`) });
    let code = 1;
    try {
      code = await runSysmanHelperMode({
        reqPath: sysmanHelperReqFile,
        outPath: sysmanHelperOutFile,
        consumer: createSysmanPowerLimits({
          ensureVoltageWaiver: ({ physicalTarget, accepted }) => igclWaiver.setForTarget(physicalTarget, accepted),
        }),
        log: (s) => console.log(`[sysman-helper] ${s}`),
      });
    } finally {
      igclWaiver.close();
    }
    app.exit(code);
    return;
  }

  // --- M4-E --boot-apply mode (the ArcPowerBootApply logon task's action): --
  // no id arg - reads the ACTIVE profile from the store. ocOnBoot off / no
  // active profile -> exit 0 SILENTLY (no window, no tray - the task's logon
  // spawn is invisible when off). On -> the boot-gated IN-PROCESS apply
  // (applyProfileBoot: applyRunner-less, defaults-restore fallback skipped
  // regardless of errorCode - the task runs ELEVATED so the apply persists).
  // BOTH outcomes exit: success -> right after the apply; failure -> tray
  // balloon + ~10 s dwell so it is visible, then app.exit(0). An invisible
  // elevated process + tray icon must NEVER linger after a logon apply.
  if (bootApply) {
    await app.whenReady();
    const bootStore = new ProfileStore({
      dir: mock ? path.join(os.tmpdir(), 'arcpower-mock') : undefined,
      ocModeDefault: mock ? 'advanced' : 'stock',
    });
    // M17k: the EARLY warm-up in the boot-apply branch (the same shape as
    // the window path): the REAL proxy is constructed + WARMED BEFORE the
    // backend/IGCL creation - the logon task's helper spawns while the
    // machine is idle, so its ze init lands before this process's own IGCL
    // activity (the boot apply's backend load + the waiver-probe writes)
    // could open the arbitration window; the apply then rides the ready
    // helper. The MOCK seam stays at the bootSysmanLimits const below (the
    // mock consumer wraps the backend and can only exist after it).
    const bootRealSysmanLimits = mock ? null : createSysmanHelperProxy({
      execPath: process.execPath,
      appPath: process.defaultApp ? app.getAppPath() : null,
      log: (s) => console.log(`[sysman-helper] ${s}`),
    });
    // M19: the warm is BOUND-AWAITED (not fire-and-forget) - the boot
    // helper must be ready before THIS process loads its backend/IGCL.
    if (!mock) await boundWarm(bootRealSysmanLimits);
    // Construct the V1 capability probe before backend creation, matching
    // the window and worker paths while leaving the mock seam untouched.
    const bootOldIgcl = mock ? null : new OldIgcl();
    const bootSysmanCapable = mock ? process.env.RID_MOCK_NO_SYSMAN !== '1' : bootRealSysmanLimits !== null;
    const bootBackend = createBackend({
      kind: mock ? 'mock' : 'igcl',
      igcl: {
        ...(nativeTemperatureRefusalCache ? { nativeTemperatureRefusalCache } : {}),
        ...(bootOldIgcl ? {
          extended: {
            isCapable: () => bootOldIgcl.isCapable(),
            isTempCapable: () => bootOldIgcl.isTempCapable(),
            isAvailable: () => bootOldIgcl.isAvailable(),
          },
          sysmanPowerLimits: bootRealSysmanLimits,
        } : {}),
      },
      mock: { sysmanPowerCapable: bootSysmanCapable },
    });
    // Mirror the window/apply-profile boot seeding (bootBackend): the
    // persisted waiver acceptance + OC mode must ride into the in-process
    // apply - the ELEVATED task's apply gates on them exactly like the
    // window path's (never calls the driver, never auto-accepts).
    try { await bootBackend.init(); } catch { /* health-level degrade */ }
    try { await seedWaiverState(bootBackend, bootStore); } catch (err) {
      console.log(`[boot-apply] waiver seeding skipped: ${err.message}`);
    }
    try {
      await seedOcMode(bootBackend, bootStore, { resolvePnpAliases: true });
    } catch (err) {
      console.log(`[boot-apply] oc-mode seeding skipped: ${err.message}`);
    }
    // M45: --boot-apply uses the raw IGCL backend, whose rows carry PCI/BDF
    // keys while the window path persists PNP-first inventory keys. Resolve
    // through the raw-aware resolver using a live, unique PNP-to-BDF match.
    let bootDeviceId = null;
    try {
      bootDeviceId = await resolveBootDeviceId(bootBackend, bootStore);
    } catch (err) {
      console.log(`[boot-apply] deviceId resolution skipped: ${err.message}`);
    }
    // M17f/M17i: the boot apply runs ELEVATED (the logon task) - the
    // sysman companion syncs the PL2 burst there too (the mock seam
    // in mock mode). M17i: the REAL companion DELEGATES to the IGCL-free
    // helper through the proxy (this process carries the IGCL backend +
    // OldIgcl - the measured zesInit poison combo); the helper inherits the
    // task's elevation (the direct spawn, no RunAs). Constructed ONCE for
    // this mode and shared by the apply closure and the tray closure.
    const bootSysmanLimits = mock
      ? createMockSysmanPowerLimits({ backend: bootBackend })
      : bootRealSysmanLimits;
    try {
      const out = await runBootApplyMode({
        store: bootStore,
        apply: (profileId, deviceKey) => applyProfileBoot({
          backend: bootBackend,
          store: bootStore,
          profileId,
          deviceKey,
          deviceId: bootDeviceId,
          oldIgcl: mock ? createMockOldIgcl(bootBackend) : bootOldIgcl,
          sysmanPowerLimits: bootSysmanLimits,
          log: (s) => console.log(`[boot-apply] ${s}`),
        }),
        setupTray: () => setupTray({
          getWindow: () => null,
          backend: bootBackend,
          store: bootStore,
          oldIgcl: mock ? createMockOldIgcl(bootBackend) : bootOldIgcl,
          applyRunner: null,
          sysmanPowerLimits: bootSysmanLimits,
        }),
        log: (s) => console.log(`[boot-apply] ${s}`),
      });
      console.log(`[boot-apply] ${out.action}${out.reason ? ` - ${out.reason}` : ''} - exiting 0`);
    } catch (err) {
      console.log(`[boot-apply] mode failed (${err.message}) - exiting 0`);
    } finally {
      await bootBackend.close().catch(() => {});
    }
    // M23 CHANGE 3 (Part A): the boot task's full close reaps the helper
    // BEFORE app.exit - the same bounded-await rationale as the worker
    // branch (the branch exits immediately after the apply; a
    // fire-and-forget write would be torn down before the op flushes and
    // the boot task must not leave a helper behind either). The mock seam
    // never built a proxy (bootRealSysmanLimits is null in mock mode).
    await boundShutdown(bootRealSysmanLimits);
    app.exit(0);
    return;
  }

  if (headless) {
    const readOnlySmoke = process.env.RID_SMOKE_READ_ONLY === '1';
    // M2C-C S1: the smoke path is a real-backend path too - same probe wiring
    // as the app/worker so its caps match the product path. The bundled
    // 2023-runtime probe degrades safely here: a missing/unloadable DLL makes
    // OldIgcl.isCapable() return false (cached), so the smoke's caps stay in
    // the standard range and every health line still runs - the smoke never
    // fails on the probe alone.
    // M4J (A): the smoke wires the REAL VRAM enrichment too (one CIM query -
    // the same collectSysinfo the window path uses) so the dev/packaged
    // smoke proves the "8GB GDDR6" name suffix LIVE on the real machine.
    // A query failure degrades to the plain name (the smoke never fails on
    // sysinfo).
    const smokeOldIgcl = mock ? null : new OldIgcl();
    let smokeVramBytesOf;
    if (!mock) {
      try {
        const smokeCached = await collectSysinfo({ timeoutMs: 10000 });
        smokeVramBytesOf = (device) => vramBytesOfDevice(device, smokeCached);
      } catch {
        smokeVramBytesOf = undefined;
      }
    }
    const backend = createBackend({
      kind: mock ? 'mock' : 'igcl',
      igcl: {
        allowAutoWaiver: !readOnlySmoke, // smoke/tests only
        ...(readOnlySmoke ? { fanProbe: false } : {}),
        extended: smokeOldIgcl
          ? {
            isCapable: () => smokeOldIgcl.isCapable(),
            isTempCapable: () => smokeOldIgcl.isTempCapable(),
            isAvailable: () => smokeOldIgcl.isAvailable(),
          }
          : undefined,
        sysmanPowerCapable: !mock,
        // M3-C-E: the smoke's no-op round trips must never clamp a device
        // that currently holds an extended value - expose the full range.
        ocMode: 'advanced',
        ...(smokeVramBytesOf ? { vramBytesOf: smokeVramBytesOf } : {}),
      },
      mock: { sysmanPowerCapable: true },
    });
    // Use the same identity-matched DXGI capacity source as the normal
    // window path. The CIM/registry value is a fallback, but it can under-
    // report modern adapters (for example, a 12 GiB B580 as 11 GiB).
    const smokeDxgi = mock ? null : createDxgiFpsAdapter();
    if (!mock && typeof backend?.setAdapterMemoryInfoOf === 'function') {
      backend.setAdapterMemoryInfoOf((device) => smokeDxgi?.adapterMemoryInfoOf?.(
        device?.pciDeviceId,
        device?.bdf,
        device?.pciVendorId,
      ) ?? null);
    }
    try {
      // M4-D2 (§13 smoke gate): unelevated smoke runs SKIP the no-op write
      // round trips (reported as "skipped (unelevated)") - the real A770
      // refuses/silently-lies unelevated, and the packaged gate must stay
      // exit 0. Mock smoke reports elevated (its round trips genuinely
      // pass) so the full sequence still runs in --headless --mock.
      const { lines } = await runSmoke(backend, {
        isElevated: mock ? () => true : isElevatedReal,
        readOnly: readOnlySmoke,
      });
      console.log('\nSMOKE OK - ' + lines.filter((l) => l.startsWith('[health]')).length + ' health line(s), see above for the full sequence.');
      smokeDxgi?.stop?.();
      app.exit(0);
    } catch (err) {
      smokeDxgi?.stop?.();
      console.error(`\nSMOKE FAILED: ${err.message}`);
      app.exit(1);
    }
    return;
  }

  await app.whenReady();
  if (app.isPackaged && !mock && !uiVerify && !profileBoot) {
    try {
      const repair = await repairArcPowerTaskbarShortcuts({
        appDataPath: app.getPath('appData'),
        appId: APP_USER_MODEL_ID,
        executablePath: tauriLaunchPath ?? portableWrapperPath ?? process.execPath,
        iconPath: resolveTaskbarIconPath({ portableWrapperPath, windowIconPath: WINDOWS_APP_ICON_PATH }),
        shell,
      });
      if (repair.repaired) console.log(`[taskbar] repaired ${repair.repaired} Arc Power shortcuts`);
    } catch (error) { console.log(`[taskbar] shortcut repair unavailable: ${error.message}`); }
  }
  let recordingThumbnailService = null;
  // M99: narrowly scoped range-capable media serving. The renderer supplies
  // only an opaque clip id; main resolves and revalidates the metadata and
  // path on every request, including symlink/junction containment.
  const serveRecordingMedia = async (request, { maxBodyBytes = Infinity } = {}) => {
    const thumbnailId = mediaThumbnailRequestPath(request.url);
    const id = mediaRequestPath(request.url) ?? thumbnailId;
    if (!id) return new Response('Not found', { status: 404 });
    try {
      const clip = await recordingStore.clipById(id);
      const settings = await recordingStore.settings();
      const filePath = clip ? resolveSafeRecordingPath(settings.location, clip.relativePath) : null;
      if (!filePath) return new Response('Not found', { status: 404 });
      if (thumbnailId) {
        const image = await recordingThumbnailService?.getThumbnail({ id, filePath });
        if (!image) return new Response('Not found', { status: 404 });
        const headers = {
          'Cache-Control': 'private, max-age=3600',
          'Content-Length': String(image.byteLength),
          'Content-Type': 'image/jpeg',
        };
        if (String(request.method ?? 'GET').toUpperCase() === 'HEAD') return new Response(null, { status: 200, headers });
        return new Response(image, { status: 200, headers });
      }
      return createRecordingMediaResponse(filePath, request, fs, { maxBodyBytes });
    } catch {
      return new Response('Not found', { status: 404 });
    }
  };
  protocol.handle('arc-power-media', serveRecordingMedia);
  tauriService?.setMediaHandler(serveRecordingMedia);
  if (startupSplashReady) {
    if (tauriSplashProbe) console.log('[startup-probe] awaiting splash decision');
    const startupDecision = await startupSplashReady;
    if (tauriSplashProbe) console.log(`[startup-probe] splash decision: ${startupDecision?.action ?? 'unknown'}`);
    if (startupDecision?.action === 'restart') return;
    if (startupDecision?.action === 'abort') { app.exit(1); return; }
    await tauriService?.initializing();
  }
  markProfileBoot('when-ready');
  app.on('will-quit', dismissStartupSplash);

  markProfileBoot('instance-lock');
  // M17k + M19: the EARLY helper warm-up (the boot-order fix for the 30-90 s
  // apply hangs - the M17j debug log: the persistent helper CONNECTED but
  // every request timed out because its ze init retried INSIDE the
  // arbitration window the app's own IGCL activity had opened). The REAL
  // proxy is constructed + WARMED here - AFTER the instance-lock gate (the
  // second-instance quit path above must NEVER orphan a spawned helper)
  // and BEFORE the backend/IGCL creation below - so the helper's ze init
  // lands while the machine is idle (the persist-proof: attempt 1), long
  // before the backend load + the caps probes (incl. the fan-probe WRITES)
  // + the renderer's boot caps fetch. M19: the warm is BOUND-AWAITED (the
  // M17k `void warm?.()` was fire-and-forget - the helper's ze init RACED
  // the backend's IGCL load and lost, so the session had no ze context and
  // every apply answered not-ready -> the V2-clamp -> PL2 252; the bound-
  // await gives the fresh init (~0.5 s) time to establish BEFORE the load
  // opens the window - PL2 = 300/300 on every apply; a helper that cannot
  // init never stalls the boot past SYSMAN_WARM_BOUND_MS). warm() is
  // idempotent + never throws: a failure degrades silently and the first
  // readLimits/setLimits re-attempts the connect as today. The MOCK seam
  // stays at the sysmanPowerLimits const below (the mock consumer wraps
  // the backend and can only exist after it).
  const realSysmanLimits = mock ? null : createSysmanHelperProxy({
    execPath: process.execPath,
    appPath: process.defaultApp ? app.getAppPath() : null,
    log: (s) => console.log(`[sysman-helper] ${s}`),
  });
  if (!mock) await boundWarm(realSysmanLimits);
  // --ui-verify runs against MockBackend; the env knobs act as OVERLAYS on
  // the featureset base (mock/featuresets/*.json, RID_MOCK_FEATURESET):
  //   - the a770 featureset base is the real card's TRUE editable fan fixture
  //     (canControl=true + modes ['auto','curve'] - M3-D live-verified probe
  //     path); RID_MOCK_FAN_READONLY=1 flips it to the read-only overlay (the
  //     card's modes are kept, only the control grant differs - a hasFan:false
  //     featureset always stays fan-less regardless of the overlay);
  //   - RID_MOCK_OFFGRID_FREQ_MHZ makes the mock report a freq offset off the
  //     1 MHz grid (verifies the off-grid driver readout);
  //   - RID_MOCK_EXTENDED_RANGES / RID_MOCK_EXTENDED_FAIL are session knobs
  //     on top of the featureset extendedRanges flag (a770 carries it
  //     natively).
  const mockOpts = {};
  if (uiVerify) {
    mockOpts.fanCanControl = process.env.RID_MOCK_FAN_READONLY !== '1';
  }
  // M20-B (the Alchemist fan Fixed mode): RID_MOCK_FAN_FIXED=1 runs the mock
  // in the flat-table-fixed session - the probe's flat-table fallback
  // learned 'fixed' (modes ['auto','curve','fixed']) and the read-back
  // derives 'fixed' from a flat table. The ui-verify knob variant pins the
  // enabled Fixed chip + the fixed apply round trip (the RID_MOCK_FAN_READONLY
  // pattern; the mock default keeps the honest no-fixed card - the M4-C pins
  // stay green).
  if (uiVerify && process.env.RID_MOCK_FAN_FIXED === '1') {
    mockOpts.fanFixed = true;
  }
  // M8 (the Graphics tab): RID_MOCK_GRAPHICS_UNSUPPORTED=1 runs the mock in
  // the unsupported-graphics session - the WHOLE graphics surface degrades
  // to the supported-all-false state (the honest note on all four cards);
  // the ui-verify graphics block asserts the no-controls state under the
  // knob (the RID_MOCK_FAN_READONLY pattern).
  if (uiVerify && process.env.RID_MOCK_GRAPHICS_UNSUPPORTED === '1') {
    mockOpts.graphicsUnsupported = true;
  }
  // B3: RID_MOCK_GRAPHICS_UNAVAILABLE=1 adds the P2 'unavailable' member (an
  // Intel-runtime-missing reason) ON TOP of the degraded surface - the single
  // banner path ui-verify's m8-unavailable pin drives. It deliberately does not
  // touch the RID_MOCK_GRAPHICS_UNSUPPORTED four-card pin above.
  //
  // Gated on MOCK, not on --ui-verify: the mock constructor itself honors the
  // variable in any mock run (the dev-only scripts/graphics-unavailable-cdp-probe.mjs
  // launches 'electron . --mock' with it and never passes --ui-verify). The knob
  // is mock-only and cannot reach the real or packaged path either way.
  if (mock && process.env.RID_MOCK_GRAPHICS_UNAVAILABLE === '1') {
    mockOpts.graphicsUnavailable = true;
  }
  if (uiVerify && process.env.RID_MOCK_OFFGRID_FREQ_MHZ !== undefined) {
    mockOpts.offGridFreqMhz = Number(process.env.RID_MOCK_OFFGRID_FREQ_MHZ);
  }
  mockOpts.sysmanPowerCapable = process.env.RID_MOCK_NO_SYSMAN !== '1';
  if (uiVerify && process.env.RID_MOCK_EXTENDED_RANGES === '1') mockOpts.extendedRanges = true;
  if (uiVerify && process.env.RID_MOCK_EXTENDED_FAIL === '1') mockOpts.extendedFail = true;
  // M3-C-E: RID_MOCK_STOCK_MODE=1 flips the mock's OC mode to stock - the
  // ui-verify stock variant exercises the refusal path (extended values
  // refuse with the mode message; no confirm dialog anywhere). The mock
  // default is advanced (the extended-flow pins stay green).
  if (mock && process.env.RID_MOCK_STOCK_MODE === '1') mockOpts.ocMode = 'stock';
  // 1.0.1 no-Intel round: RID_MOCK_NO_INTEL=1 runs the mock in the no-Intel
  // session - listDevices enumerates nothing + health reports igclLoaded
  // false (the exact shape a real AMD machine reports after the init
  // degrade); the ui-verify no-intel variant pins the whole no-device flow.
  if (mock && process.env.RID_MOCK_NO_INTEL === '1') mockOpts.noIntel = true;
  // M2C-C S1: the real bundled-2023-runtime adapter is constructed BEFORE
  // the backend (mock mode leaves it null - the mock adapter wraps the
  // backend instead). The backend's extended probe consults it lazily
  // (isCapable runs on the first caps query).
  const realOldIgcl = mock ? null : new OldIgcl();
  // M17d (Run E): warm the bundled-2023-runtime probe in parallel with the
  // pre-window sequence - its load + ctlInit + enum + waiver takes hundreds
  // of ms and today the FIRST extended-value consumer pays it serially (the
  // boot-apply's routing on this box, the renderer's first getCapabilities
  // on a no-boot-apply box - see pipeline/startup-boot-before.md). The
  // result is tri-state-cached + the isCapable latch shares ONE in-flight
  // sequence with any concurrent caller (never a second ctlInit of the same
  // runtime in one process). Never rejects (isCapable catches internally);
  // the caps read stays lazy - this only pre-starts the load.
  if (!mock) void realOldIgcl.isCapable();
  // M4-D: the sysinfo cache (PowerShell CIM, ONE query per session - the
  // dashboard CPU card + the real-GPU VRAM suffix source). Run BEFORE the
  // backend so the VRAM lookup can enrich the device names at enumeration
  // time. Mock/ui-verify uses the fixed fixture (never spawns PowerShell).
  // M4-D review F3: the query timeout is SHORT (10 s) - a hung PowerShell
  // must not block the first window for a minute; the timeout degrades to
  // the honest os.cpus() fallback (cpu populated, RAM speed + video
  // controllers null/empty).
  let sysinfo;
  // M4J (A): the sysinfo CACHE is hoisted OUT of the else branch - the
  // backend's vramBytesOf provider below (outside the if/else) closes over
  // it. The pre-fix wiring passed the lazy ADAPTER (`sysinfo` - a .get()
  // with no .videoControllers), so the real-path VRAM lookup ALWAYS
  // returned null (the device never gained "8GB GDDR6").
  let cached = null;
  // The lazy ReBAR seam captures this raw backend before unified wrapping.
  let rawBackend = null;
  // M17c: the laptop-sysinfo ui-verify knob (RID_MOCK_LAPTOP=1) - the mock
  // sysinfo fixture gains the PORTABLE shape (the MSI Claw: 'Micro-Star
  // International Co., Ltd.' + a portable chassis) AND the backend's
  // laptopInfoOf provider serves it, so the caps AIB decode takes the
  // laptop branch end to end (the 'MSI (<model>)' Dashboard entry).
  const laptopFixture = process.env.RID_MOCK_LAPTOP === '1'
    ? { laptop: { manufacturer: 'Micro-Star International Co., Ltd.', model: 'Claw 8 AI+', pcSystemType: 2, chassisTypes: [10] } }
    : {};
  // M17d (Run B): the no-intel ui-verify variant with the vendor lane
  // (RID_MOCK_NO_INTEL=1 + RID_MOCK_VENDOR=nvml) - the sysinfo fixture's
  // REAL controller becomes the GTX 980-class shape: the NVIDIA part whose
  // PNP SUBSYS_36811458 decodes 'Gigabyte' through the aib table (the
  // no-Intel Board-partner row pin), whose vramBytes simulates the OS
  // VRAM source (4 GiB - the AdapterRAM/registry fallback) and whose
  // rebarActive simulates the RESOLVED OS verdict (the fixed two-line-
  // pnputil / PnPEntity cross-check output - the pre-fix sources left it
  // null). The vendor lane's fixture adapter (mock/vendor/nvml.json) then
  // feeds the live clocks + the deviceInfo() seam (the NVML total + cores).
  const noIntelVendorFixture = process.env.RID_MOCK_NO_INTEL === '1' && process.env.RID_MOCK_VENDOR === 'nvml'
    ? {
        noIntelController: {
          name: 'NVIDIA GeForce GTX 980',
          vramBytes: 4294967296, // 4 GiB (the OS AdapterRAM/registry value)
          pnpDeviceId: 'PCI\\VEN_10DE&DEV_13C2&SUBSYS_36811458&REV_A1',
          driverVersion: '31.0.15.6262',
          rebarActive: false, // the resolved OS verdict (ReBAR off - a pre-ReBAR part)
        },
      }
    : {};
  if (mock) {
    sysinfo = createMockSysinfo({ ...laptopFixture, ...noIntelVendorFixture });
  } else if (applyProfileId) {
    // M4-D review F3 (logon latency): the --apply-profile flow is TRAY-ONLY -
    // the VRAM name suffix is never displayed there, so the PowerShell CIM
    // query (1-5 s typical, up to the 10 s timeout) would only delay the
    // apply. Skip it: vramBytesOfDevice(device, undefined) degrades to null
    // and formatDeviceName keeps the plain name. The window path still runs
    // the query - it enriches the real-GPU name and the CPU card.
    sysinfo = null;
  } else {
    // M4-D FIX (the CPU card was EMPTY in the product): the sysinfo:get
    // handler calls `sysinfo.get()` - the REAL path previously passed the raw
    // query RESULT here, so the handler threw and the renderer degraded to
    // null (empty card; the mock adapter masked it in tests/ui-verify). Wrap
    // the cached result in the SAME adapter shape the mock uses.
    // M4-D2 (ReBAR): the OS-assigned BAR is the PRIMARY source (ConfigMgr in
    // the native path, the exact-PNP WMI allocation join here). The driver's
    // ctlPciGetProperties flag is corroboration only: it is unpopulated on
    // many drivers, so a positive value is merged and it never turns an
    // observed large BAR off. A small WMI range is never authoritative "off":
    // it needs the driver's supported=1/enabled=0 answer, and an implausibly
    // small join is no evidence at all.
    // The driver query runs ONCE, LAZILY at the first sysinfo:get (the
    // renderer asks after boot - the backend exists by then; no boot
    // latency added).
    // M17d (Run E): the CIM query is FIRED here but not awaited - the
    // profile's #1 stage (~3.1 s; a single PowerShell spawn with the
    // per-controller pnputil ReBAR sources) overlaps the pre-window
    // construction/init/seed span; the FIRST hard await sits in the
    // sysinfoResult helper below (the sysStats block), still before the
    // boot-apply gate and the window. The vramBytesOf/laptopInfoOf
    // providers read the mutable holder - a pre-landing enumeration (the
    // first listDevices at the waiver seed) sees plain names and the
    // helper re-enriches the cached devices IN PLACE (setVramBytesOf) as
    // soon as the query lands, so every post-window consumer (the
    // renderer's listDevices + caps + sysinfo:get) sees the enriched
    // names exactly as before.
    const sysinfoPromise = collectSysinfo({
      timeoutMs: 10000,
      // The first installed launch can race PowerShell/CIM initialization.
      // Retry degraded snapshots at most twice without changing the normal collector's
      // one-query/cache contract used by other startup paths and tests.
      retryOnDegraded: true,
      retryTimeoutMs: 5000,
    });
    let sysinfoLanded = false;
    const sysinfoResult = async () => {
      if (!sysinfoLanded) {
        const result = await sysinfoPromise;
        cached = result;
        sysinfoLanded = true;
        markProfileBoot('sysinfo');
        try {
          backend.setVramBytesOf((device) => vramBytesOfDevice(device, result));
        } catch {
          // the backend is not constructible/enumerable yet - the
          // constructor provider (reading the holder) covers it
        }
      }
      return cached;
    };
    // The ReBAR readers bind to the raw backend. The unified inventory
    // wrapper's listDevices() can consult sysinfo.get(), which is this getter;
    // binding a reader to that wrapper would recurse while the first sysinfo
    // read is landing. Each reader is memoized independently so concurrent
    // sysinfo callers share each adapter's verdict without collapsing all
    // adapters onto the first raw handle.
    // M150: one driver-BAR reader per physical adapter. The previous
    // single reader intentionally selected rawBackend.listDevices()[0], so
    // only the first controller received the driver's ReBAR verdict on a
    // multi-GPU machine.  Keep each reader memoized, but merge every
    // identity-matched verdict into the corresponding OS controller.
    const driverReBars = new Map();
    const driverReBarRetries = new Map();
    const driverReBarFinalAttempts = new Map();
    const driverReBarLateAttempts = new Map();
    // A single short-lived helper checks whether each discrete adapter has
    // fully CPU-visible VRAM. It never performs GPU settings writes.
    const fullVramEvidence = createD3d12UploadHeapEvidence({
      helperPath: resolveD3d12UploadHeapHelperPath(app.getAppPath()),
    });
    const rebarD3dTarget = (device) => ({
      bdf: device?.bdf,
      vendorId: device?.pciVendorId,
      deviceId: device?.pciDeviceId,
    });
    const rebarTargetKey = (target) => {
      if (typeof target?.deviceKey === 'string' && target.deviceKey.trim()) return `key:${target.deviceKey.trim().toUpperCase()}`;
      const vendor = typeof target?.pciVendorId === 'string' ? target.pciVendorId : '';
      const device = typeof target?.pciDeviceId === 'string' ? target.pciDeviceId : '';
      const bdf = target?.bdf && typeof target.bdf === 'object'
        ? `${target.bdf.domain ?? 0}:${target.bdf.bus ?? ''}:${target.bdf.device ?? ''}.${target.bdf.function ?? 0}`
        : '';
      return vendor || device || bdf ? `physical:${vendor}|${device}|${bdf}` : null;
    };
    sysinfo = {
      get: async () => {
        let result = await sysinfoResult();
        let rawDevices = [];
        try { rawDevices = await rawBackend.listDevices(); } catch { rawDevices = []; }
        if (rawDevices.length > 0) fullVramEvidence.start(rawDevices.map(rebarD3dTarget));
        for (const target of rawDevices) {
          const key = rebarTargetKey(target);
          if (!key) continue;
          let reader = driverReBars.get(key);
          if (!reader) {
            reader = createDriverReBar(rawBackend, target);
            driverReBars.set(key, reader);
          }
          let verdict = await reader();
          if (verdict === null || verdict === undefined) {
            // createDriverReBar deliberately memoizes a null verdict for its
            // own session contract. A new reader is the bounded main-path
            // recovery for a transient first IGCL read; concurrent callers
            // share the same retry promise and never fan out duplicate reads.
            let retryState = driverReBarRetries.get(key);
            if (!retryState) {
              const retryReader = createDriverReBar(rawBackend, target);
              driverReBars.set(key, retryReader);
              retryState = { promise: retryReader() };
              driverReBarRetries.set(key, retryState);
            }
            verdict = await retryState.promise;
            // If both immediate reads are unknown, make one final fresh-reader
            // probe after a short bounded backoff. The promise is stored before
            // awaiting it so concurrent sysinfo.get() calls share this read.
            if (verdict === null || verdict === undefined) {
              let finalAttempt = driverReBarFinalAttempts.get(key);
              if (!finalAttempt) {
                finalAttempt = (async () => {
                  await new Promise((resolve) => setTimeout(resolve, 150));
                  const finalReader = createDriverReBar(rawBackend, target);
                  driverReBars.set(key, finalReader);
                  return finalReader();
                })();
                driverReBarFinalAttempts.set(key, finalAttempt);
              }
              verdict = await finalAttempt;
              if (verdict === null || verdict === undefined) {
                let late = driverReBarLateAttempts.get(key);
                if (!late) {
                  late = { readyAt: Date.now() + 3000, promise: null };
                  driverReBarLateAttempts.set(key, late);
                }
                if (Date.now() >= late.readyAt) {
                  if (!late.promise) {
                    late.promise = (async () => {
                      const lateReader = createDriverReBar(rawBackend, target);
                      driverReBars.set(key, lateReader);
                      return lateReader();
                    })();
                  }
                  verdict = await late.promise;
                }
              }
            }
          }
          if (verdict !== null && verdict !== undefined) {
            const resolvedReader = driverReBars.get(key);
            result = applyDriverReBar(result, verdict, resolvedReader?.target ?? reader.target ?? target);
          }
          // Per the user's display policy, full discrete VRAM CPU access is
          // direct positive evidence: it wins over a disabled driver report
          // and over an observed small BAR (which WMI may have truncated).
          if (fullVramEvidence.get(rebarD3dTarget(target)) === true) {
            result = applyDriverReBar(result, true, target, { requireBdf: true, force: true });
          }
        }
        return result;
      },
    };
  }
  let backend = createBackend({
    kind: mock ? 'mock' : 'igcl',
    igcl: {
      ...(nativeTemperatureRefusalCache ? { nativeTemperatureRefusalCache } : {}),
      ...(realOldIgcl ? {
        extended: {
          isCapable: () => realOldIgcl.isCapable(),
          isTempCapable: () => realOldIgcl.isTempCapable(),
          isAvailable: () => realOldIgcl.isAvailable(),
        },
        sysmanPowerLimits: realSysmanLimits,
          // M4J (A): pass the CACHED CIM data (with .videoControllers) - the
          // pre-fix adapter passed `sysinfo` (the lazy .get() wrapper), so
          // the lookup ALWAYS returned null on the real path and the A770
          // never gained its "8GB GDDR6" suffix.
          vramBytesOf: (device) => vramBytesOfDevice(device, cached),
          // M17c: the laptop sysinfo provider - the CACHED CIM laptop
          // fields (Win32_ComputerSystem Manufacturer/Model/PCSystemType +
          // Win32_SystemEnclosure ChassisTypes), the vramBytesOf injection
          // pattern; the caps AIB decode's laptop branch consumes them
          // lazily ONCE (a desktop's non-portable shape -> the subsystem
          // decode stays authoritative).
          laptopInfoOf: () => (cached && cached.laptop ? cached.laptop : null),
          // M140: the shared-memory control has a stricter product gate than
          // the adapter's integrated bit. Read only the trusted, cached CPU
          // and RAM snapshot; missing data must fail closed.
          systemInfoOf: () => cached,
      } : {}),
    },
    // M17c: the mock mirrors the laptop provider shape (the mock caps
    // decode's laptop branch; the mock fixture's laptop field rides the
    // caps through the constructor opt in tests / the Run-B verify knob -
    // RID_MOCK_LAPTOP=1 serves the portable fixture to BOTH the sysinfo
    // payload and the caps AIB decode).
    mock: { ...mockOpts, laptopInfoOf: () => (cached && cached.laptop ? cached.laptop : (Object.keys(laptopFixture).length > 0 ? laptopFixture.laptop : null)) },
  });
  // Capture the concrete backend before the unified inventory wrapper is
  // installed. The lazy ReBAR seam above is first reached after this point.
  rawBackend = backend;
  // M30: all later consumers use the same Windows/IGCL inventory.  The
  // wrapper is intentionally installed before oldIgcl, boot/profile/tray,
  // IPC, and sysman closures are created so no path can bypass its target
  // resolution or accidentally apply an OS-only adapter.
  // The sysinfo query is already running in parallel. Allow the first
  // inventory request to paint from IGCL's own stable identity, then merge
  // the Windows controller/ReBAR/VRAM snapshot on the renderer's immediate
  // post-paint refresh. This removes the multi-second CIM wait from the
  // first interactive window without changing write-target identity rules.
  backend = createUnifiedGpuBackend({ backend, sysinfo, deferInitialSysinfo: !mock });
  // 1.4.0 (A3): RID_MOCK_FAN_RESUME_DELAY_MS (--ui-verify only) widens the
  // fan-resume status read - fan-resume:get awaits listDevices through this
  // inventory - so the renderer's honest loading state is observable. The
  // inventory caches its refresh, so the delay belongs here, not in the mock;
  // it is inert unless the knob is set.
  if (uiVerify && mock && process.env.RID_MOCK_FAN_RESUME_DELAY_MS !== undefined) {
    const readInventory = backend.listDevices.bind(backend);
    const resumeDelayMs = Math.max(0, Number(process.env.RID_MOCK_FAN_RESUME_DELAY_MS) || 0);
    backend.listDevices = async () => {
      if (resumeDelayMs > 0) await new Promise((resolve) => setTimeout(resolve, resumeDelayMs));
      return readInventory();
    };
  }
  // M2C-C: the bundled 2023 IGCL runtime adapter (extended-range writes).
  // Mock mode (incl. --ui-verify) uses the mock adapter - the real DLL is
  // never loaded there. In the real path the OLD runtime is probed lazily
  // (isCapable runs on the first extended write or caps query) and both
  // runtimes can coexist in one process (probe-verified, §8c). S1: the real
  // adapter is constructed BEFORE the backend so the backend's extended
  // probe (above) can consult it - the extended ranges are wired into
  // getCapabilities on hardware, never dead code.
  const oldIgcl = mock ? createMockOldIgcl(backend) : realOldIgcl;
  // M17f/M17i: the sysman power-limits source - the PL2 companion + the
  // 'power-limits:read' channel. M17i: the REAL path is the HELPER PROXY -
  // the consumer runs in the dedicated IGCL-free `--sysman-helper` process
  // (this window process carries the IGCL backend + OldIgcl - the measured
  // zesInit poison combo; the raw consumer would degrade to the honest
  // null + the '-' read-out here). Constructed ONCE per process and shared
  // by the window-path boot apply, the tray apply, the IPC apply + the
  // 'power-limits:read' source. The MOCK seam is UNCHANGED: the mock
  // consumer answers the fixture limits through the backend (the applied
  // powerLimitW for both domains - the deterministic ui-verify read-out)
  // and never touches the DLL. M17g: RID_MOCK_NO_SYSMAN=1 knocks the mock
  // seam OUT entirely (sysmanPowerLimits null) - the ui-verify variant
  // pins the honest '-' read-out + the envelope-fed '(set)' render on the
  // power-limit card.
  const sysmanPowerLimits = mock
    ? (process.env.RID_MOCK_NO_SYSMAN === '1' ? null : createMockSysmanPowerLimits({ backend }))
    : realSysmanLimits;
  // M2C-C elevation probe: real detection in the product path; ui-verify
  // knobs let the mock report elevated (RID_MOCK_ELEVATED=1) so the
  // elevated-in-app UI state is verifiable without elevation. Declared HERE
  // (before the applyRunner block below) - the runner's deps evaluate this
  // identifier eagerly, so any later declaration would be a TDZ crash on the
  // real product path (step-5 S1).
  const isElevated = mock
    ? () => process.env.RID_MOCK_ELEVATED === '1'
    : isElevatedReal;
  // M2C-C: the elevation-aware apply runner. The product path (non-mock)
  // delegates applies to the elevated self-worker when not elevated; mock
  // mode applies in-process (applyRunner null) - ui-verify's worker-apply
  // toast variant injects a FAKE runner (never spawns anything).
  let applyRunner = null;
  if (!mock) {
    applyRunner = createApplyRunner({
      isElevated,
      execPath: process.execPath,
      // Timeout quarantines must survive Arc Power cache cleanup and process
      // restarts. Keep them beside the durable profiles under %APPDATA%.
      quarantineDirectory: path.join(app.getPath('appData'), 'ArcPower', 'TuningQuarantine'),
      // Dev mode (`electron .`): process.execPath is electron.exe - the
      // worker spawn must pass the app path along. Packaged EXEs ignore it.
      appPath: process.defaultApp ? app.getAppPath() : null,
      inProcess: {
        // M4O: forward the profileApply flag into executeApply's opts - the
        // clamp then uses the driver's TRUE limits (extendedRangesFor) and
        // the safety-net capability refusal keys on the runtime probe.
        // M17d (Run D): forward the ocMode too - executeApply threads it
        // into splitByRuntime (the V1-call pin: the mode-based W/C routing).
        apply: async ({ deviceId, deviceKey, physicalTarget, settings, waiverAccepted, ocMode, profileApply }) => { await backend.assertDeviceTarget?.(deviceId, deviceKey, physicalTarget); return executeApply({ backend, oldIgcl, deviceId, deviceKey, physicalTarget, settings, opts: { profileApply, waiverAccepted }, ocMode, sysmanPowerLimits }); },
        waiverAccept: async (deviceId, deviceKey, physicalTarget) => { await backend.assertDeviceTarget?.(deviceId, deviceKey, physicalTarget); await backend.setWaiverAccepted(deviceId); },
        reset: async (deviceId, deviceKey, physicalTarget) => {
          await backend.assertDeviceTarget?.(deviceId, deviceKey, physicalTarget);
          await backend.resetToDefaults(deviceId);
          const state = await backend.getCurrentSettings(deviceId);
          return { state };
        },
        // M8 (the Graphics tab): the in-process graphics executor - the
        // DEDICATED apply path (no OC waiver, no OC-mode gate). Returns the
        // { ok, perControl, graphicsState } envelope with the FRESH read-back.
        graphicsApply: async ({ deviceId, deviceKey, physicalTarget, settings }) => {
          await backend.assertDeviceTarget?.(deviceId, deviceKey, physicalTarget);
          const out = await backend.setGraphicsSettings(deviceId, settings);
          let graphicsState = null;
          try { graphicsState = await backend.getGraphicsSettings(deviceId); } catch { /* degraded */ }
          return { ok: out.ok, perControl: out.perControl, graphicsState };
        },
        // Display writes use a stable adapter key + driver encoder key and
        // are verified by the backend against a fresh enumeration.
        displayApply: async ({ deviceId, deviceKey, physicalTarget, displayKey, settings }) => {
          await backend.assertDeviceTarget?.(deviceId, deviceKey, physicalTarget);
          const out = await backend.setDisplaySettings(deviceId, { deviceKey, displayKey, patch: settings });
          let displayState = null;
          try { displayState = await backend.getDisplaySettings(deviceId); } catch { /* degraded */ }
          return { ok: out.ok, perControl: out.perControl, displayState };
        },
      },
      log: (s) => console.log(s),
    });
  } else if (uiVerify && process.env.RID_MOCK_WORKER_APPLY === '1') {
    // Dev-only: report the worker-apply path (elevation toast UX) while
    // still applying in-process - never spawns a worker in mock mode.
    // M4O: forward the profileApply flag like the real runner - a
    // RID_MOCK_WORKER_APPLY + stock combo must behave like the real worker
    // (which is pinned advanced).
    applyRunner = {
      needsWorker: () => true,
      // M17f: the fake worker carries the sysman companion too (the real
      // elevated worker wires it - the mock mirrors the apply core).
      apply: async ({ deviceId, deviceKey, physicalTarget, settings, waiverAccepted, ocMode, profileApply }) => { await backend.assertDeviceTarget?.(deviceId, deviceKey, physicalTarget); return executeApply({ backend, oldIgcl, deviceId, deviceKey, physicalTarget, settings, opts: { profileApply, waiverAccepted }, ocMode, sysmanPowerLimits }); },
      waiverAccept: async (deviceId, deviceKey, physicalTarget) => { await backend.assertDeviceTarget?.(deviceId, deviceKey, physicalTarget); await backend.setWaiverAccepted(deviceId); },
      reset: async (deviceId, deviceKey, physicalTarget) => {
        await backend.assertDeviceTarget?.(deviceId, deviceKey, physicalTarget);
        await backend.resetToDefaults(deviceId);
        return { ok: true, state: await backend.getCurrentSettings(deviceId) };
      },
      // M8: the fake runner's graphics path (in-process - never spawns).
      graphicsApply: async ({ deviceId, deviceKey, physicalTarget, settings }) => {
        await backend.assertDeviceTarget?.(deviceId, deviceKey, physicalTarget);
        const out = await backend.setGraphicsSettings(deviceId, settings);
        let graphicsState = null;
        try { graphicsState = await backend.getGraphicsSettings(deviceId); } catch { /* degraded */ }
        return { ok: out.ok, perControl: out.perControl, graphicsState };
      },
      displayApply: async ({ deviceId, deviceKey, physicalTarget, displayKey, settings }) => {
        await backend.assertDeviceTarget?.(deviceId, deviceKey, physicalTarget);
        const out = await backend.setDisplaySettings(deviceId, { deviceKey, displayKey, patch: settings });
        let displayState = null;
        try { displayState = await backend.getDisplaySettings(deviceId); } catch { /* degraded */ }
        return { ok: out.ok, perControl: out.perControl, displayState };
      },
    };
  }
  // M3-C-E: the store's OC-mode default - real product stock; mock/ui-verify
  // advanced (extended-flow pins stay green), except RID_MOCK_STOCK_MODE=1
  // which flips the whole mock session to stock (the refusal-path variant).
  // M3-C review F4: mock/ui-verify sessions NEVER touch the real
  // %APPDATA%\ArcPower\settings.json - they read/write an ISOLATED temp
  // data dir (%TEMP%\arcpower-mock). A default mock run used to silently
  // flip the real product's persisted mode to advanced (and a stock variant
  // made the next real launch refuse a saved 300 W profile); with the
  // isolated dir the real settings.json stays untouched forever. Variant-to-
  // variant isolation is kept by the explicit session seed below (each mock
  // session seeds its own mode into the isolated store before anything
  // reads it).
  const mockDataDir = mock
    ? tauriMockRoot ? path.join(tauriMockRoot, 'Roaming', 'ArcPower') : path.join(os.tmpdir(), process.env.RID_MOCK_GAME_SCAN === '1' || process.env.RID_MOCK_FAN_RESUME_VERIFY === '1' || process.env.RID_MOCK_OVERLAY_HOTKEY_VERIFY === '1'
      ? `arcpower-mock-ui-${process.pid}` : 'arcpower-mock')
    : null;
  const Store = tauriService ? NativeProfileStore : ProfileStore;
  const store = new Store({
    dir: mockDataDir ?? undefined,
    ocModeDefault: mock ? (process.env.RID_MOCK_STOCK_MODE === '1' ? 'stock' : 'advanced') : 'stock',
    ...(tauriService ? { request: (...args) => tauriService.requestNativeStore(...args) } : {}),
  });
  // A native `profiles-settings-save` never passes through this process, so the
  // host pushes the whole settings snapshot after each landed save and the
  // compatibility cache follows it (close policy, toast gate, pill preference).
  if (tauriService) {
    tauriService.setSettingsSnapshotHandler?.((settings) => store.acceptSettingsSnapshot(settings));
    // The sync gate below reads only this cache. It starts null, so until the
    // first native settings save pushes a snapshot the recording-toast opt-in
    // looked disabled and every notification was silently skipped. Seed it
    // once from the authoritative native store at startup.
    try { await store.loadSettings(); } catch { /* degrade to the pushed snapshot */ }
  }
  const GamesStore = tauriService ? NativeGameProfileStore : GameProfileStore;
  const gameProfiles = new GamesStore({ dir: store.dir,
    ...(tauriService ? { request: (...args) => tauriService.requestNativeStore(...args) } : {}),
  });
  // M99: recording state is isolated from settings.json so future recording
  // migrations cannot alter the GPU/profile schema. The default capture
  // directory is created only when the user starts recording or chooses it.
  const CaptureStore = tauriService ? NativeRecordingStore : RecordingStore;
  const recordingStore = new CaptureStore({
    dir: store.dir,
    defaultLocation: path.join(app.getPath('videos'), 'Arc Power'),
    ...(tauriService ? { request: (...args) => tauriService.requestNativeStore(...args) } : {}),
  });
  if (tauriService) await recordingStore.load();
  const HistoryStore = tauriService ? NativeStabilityStore : StabilityStore;
  const stabilityStore = new HistoryStore({ dir: store.dir,
    ...(tauriService ? { request: (...args) => tauriService.requestNativeStore(...args) } : {}),
  });
  const stabilityWorkload = mock ? null : createGpuWorkloadController();
  const wheaMonitor = mock ? null : createWheaMonitor();
  const LayoutStore = tauriService ? NativeOverlayLayoutStore : OverlayLayoutStore;
  const overlayLayoutStore = new LayoutStore({ dir: store.dir,
    ...(tauriService ? { request: (...args) => tauriService.requestNativeStore(...args) } : {}), defaults: () => {
    const current = store.loadSettingsSync() ?? {};
    return {
      position: current.overlayPosition ?? 'top-left', scale: current.overlayScale ?? 1,
      theme: 'classic', stats: current.overlayStats ?? [],
      deviceKeys: current.overlayDeviceKeys ?? null,
      background: { enabled: current.overlayBgEnabled === true, color: current.overlayBgColor ?? '#000000', opacity: current.overlayBgOpacity ?? .5 },
      advancedPosition: current.advancedOverlayPosition ?? 'right',
    };
  } });
  const streamCredentialKey = 'obs-stream-password';
  const nativeStreamCredentials = tauriService ? {
    get: async () => {
      const value = await tauriService.requestNativeStore('obs-credential-load', []).catch(() => null);
      if (typeof value === 'string') return value;
      // Legacy Electron safeStorage migration: decrypt once, then let the Rust
      // DPAPI owner take over the same fixed file.
      try {
        if (safeStorage.isEncryptionAvailable()) {
          const legacy = safeStorage.decryptString(Buffer.from(fs.readFileSync(path.join(store.dir, `${streamCredentialKey}.bin`))));
          if (typeof legacy === 'string') {
            void tauriService.requestNativeStore('obs-credential-save', [legacy]).catch(() => {});
            return legacy;
          }
        }
      } catch { /* no legacy credential */ }
      return null;
    },
    set: (password) => { void tauriService.requestNativeStore('obs-credential-save', [password]).catch(() => {}); },
  } : null;
  const streamCredentials = nativeStreamCredentials ?? {
    get: () => {
      try { return safeStorage.isEncryptionAvailable() ? safeStorage.decryptString(Buffer.from(fs.readFileSync(path.join(store.dir, `${streamCredentialKey}.bin`)))) : null; } catch { return null; }
    },
    set: (password) => {
      try { if (safeStorage.isEncryptionAvailable() && typeof password === 'string' && password.length <= 512) { fs.mkdirSync(store.dir, { recursive: true }); fs.writeFileSync(path.join(store.dir, `${streamCredentialKey}.bin`), safeStorage.encryptString(password)); } } catch { /* credentials remain session-only */ }
    },
  };
  const obsStream = createObsStreamService({ passwordProvider: async () => streamCredentials.get(), passwordSink: streamCredentials.set });
  const driverMonitor = createDriverMonitor({ dir: store.dir });
  const recordingCaptureTargetsReader = createRecordingCaptureTargetsReader({
    listTargets: listRecordingCaptureTargets,
    mergeTargets: (nativeTargets) => mergeRecordingDisplayMetadata(nativeTargets, screen.getAllDisplays()),
  });
  const readRecordingCaptureTargets = recordingCaptureTargetsReader.read;
  // Screenshot capture can use Electron's source ids directly. Do not run the
  // PowerShell display/window enumeration first: that query is useful for the
  // recording engine's native HMONITOR geometry, but it adds several seconds
  // to a hotkey that should feel immediate. The screenshot helper matches the
  // persisted window handle or display id and reports a stale source honestly.
  const captureScreenshot = async ({ target, outputPath }) => captureRecordingScreenshot({ desktopCapturer, target, outputPath });
  const resolveRecordingFfmpegPath = () => {
    let configuredPath = null;
    try { configuredPath = recordingStore.loadSync().settings.runtimePath || null; } catch { /* candidate paths still work */ }
    const runtimeOptions = {
      configuredPath,
      portableWrapperPath,
      resourcesPath: app.isPackaged ? process.resourcesPath : null,
      devPath: app.isPackaged ? null : path.join(__dirname, '..', '..'),
    };
    for (const root of resolveRecordingRuntimeCandidates(runtimeOptions)) {
      const executable = path.join(root, 'bin', '64bit', 'ffmpeg.exe');
      try {
        if (fs.statSync(executable).isFile()) return executable;
      } catch { /* try the next bundled/runtime candidate */ }
    }
    return null;
  };
  const resolveRecordingFfprobePath = () => {
    const ffmpegPath = resolveRecordingFfmpegPath();
    if (!ffmpegPath) return null;
    const candidate = path.join(path.dirname(ffmpegPath), 'ffprobe.exe');
    try { return fs.statSync(candidate).isFile() ? candidate : null; } catch { return null; }
  };
  const recordingEditor = createRecordingEditorService({
    recordingStore,
    resolveFfmpegPath: resolveRecordingFfmpegPath,
    resolveFfprobePath: resolveRecordingFfprobePath,
    openFile: async (filePath) => {
      const error = await shell.openPath(filePath);
      return !error;
    },
    copyFile: async (filePath) => copyFileToWindowsClipboard(filePath),
    openFolder: async (parentPath) => {
      const error = await shell.openPath(parentPath);
      return !error;
    },
    shareFile: async (filePath, parentPath) => {
      clipboard.writeText(filePath);
      const error = await shell.openPath(parentPath);
      return !error;
    },
  });
  recordingThumbnailService = createRecordingThumbnailService({
    cacheDir: path.join(app.getPath('userData'), 'recording-thumbnails'),
    resolveFfmpegPath: resolveRecordingFfmpegPath,
  });
  // The page lease keeps Ascent warm while Recording is open. Active video
  // or Instant Replay captures are an implicit demand of their own; once
  // neither exists, the engine can close its child again.
  let recordingRuntimeDemand = 0;
  const recordingMemorySavingEnabled = () => {
    try { return store.loadSettingsSync()?.memorySavingMode === true; } catch { return false; }
  };
  const recordingEngine = createAscentEngine({
    // A disabled Memory Saving Mode is an explicit warm-runtime lease. It
    // keeps the child alive even when no page/capture lease is held, while
    // active captures and the Recording page still use the normal demand.
    getRuntimeDemand: () => recordingRuntimeDemand + (recordingMemorySavingEnabled() ? 0 : 1),
    onEncoderDemoted: (encoderId, _error, context = {}) => recordingStore.demoteEncoder(
      context.selectionId ?? encoderId,
      context.adapterTarget ?? null,
    ),
    resolveEncoderTarget: async (target, encoderId) => {
      // The recording page stores a stable GPU key/BDF in its concrete
      // GPU+codec selection. Resolve that physical row to the DXGI LUID at
      // start time so the patched recording runtime can initialize QSV on
      // the requested adapter instead of its default adapter 0.
      if (!target || typeof target !== 'object') return target;
      const devices = await backend.listDevices();
      const targetUnavailable = (reason) => {
        const error = new Error(`Recording adapter target could not be resolved to a DXGI LUID${reason ? `: ${reason}` : ''}.`);
        error.code = 'ENCODER_TARGET_UNAVAILABLE';
        return error;
      };
      const bdfText = (value) => {
        if (typeof value === 'string') {
          const match = value.trim().match(/^(?:0x)?[0-9a-f]+:([0-9a-f]{1,2}):([0-9a-f]{1,2})\.([0-7])$/i)
            ?? value.trim().match(/^([0-9a-f]{1,2}):([0-9a-f]{1,2})\.([0-7])$/i);
          if (match) return `${Number.parseInt(match[1], 16)}:${Number.parseInt(match[2], 16)}.${Number.parseInt(match[3], 10)}`;
          return null;
        }
        if (!value || typeof value !== 'object') return null;
        const bus = Number(value.bus);
        const device = Number(value.device);
        const func = Number(value.function ?? value.func ?? 0);
        return [bus, device, func].every(Number.isInteger) ? `${bus}:${device}.${func}` : null;
      };
      const luidText = (value) => {
        if (typeof value === 'string' && value.trim()) return value.trim();
        if (!value || typeof value !== 'object') return null;
        const low = Number(value.low ?? value.LowPart ?? value.lowPart);
        const high = Number(value.high ?? value.HighPart ?? value.highPart);
        return Number.isSafeInteger(low) && Number.isSafeInteger(high) ? `${high >>> 0}:${low >>> 0}` : null;
      };
      const wantedBdf = bdfText(target.bdf);
      const wantedLuid = luidText(target.luid ?? target.adapterLuid ?? target.adapter_luid);
      const matches = devices.filter((device) => {
        const keyMatch = typeof target.deviceKey === 'string'
          && typeof device.deviceKey === 'string'
          && target.deviceKey === device.deviceKey;
        const bdfMatch = wantedBdf !== null && bdfText(device.bdf) === wantedBdf;
        const deviceLuid = luidText(device.osLuid ?? device.osController?.luid ?? device.luid ?? device.adapterLuid);
        const luidMatch = wantedLuid !== null && deviceLuid === wantedLuid;
        return keyMatch || bdfMatch || luidMatch;
      });
      if (matches.length !== 1) throw targetUnavailable(matches.length === 0 ? 'the selected GPU is no longer present' : 'the physical identity is ambiguous');
      const device = matches[0];
      const deviceId = typeof device.pciDeviceId === 'string'
        ? device.pciDeviceId.match(/0x0*([0-9a-fA-F]{1,4})$/)?.[1]
        : null;
      if (!deviceId) throw targetUnavailable('the selected GPU has no PCI device id');
      // The raw IGCL device list does not always carry displayActive. Resolve
      // it from the same physical adapter's display-output route before
      // choosing the QSV runtime variant. A replay that captures the primary
      // monitor from another GPU must use the non-display/soft QSV path;
      // sending the display-texture encoder with a foreign LUID is accepted by
      // Ascent and then immediately stops with REPLAY_STOPPED (-8).
      let displayActive = device.displayActive;
      if (displayActive !== true && displayActive !== false && typeof backend.getDisplaySettings === 'function') {
        try {
          const displayState = await backend.getDisplaySettings(device.id);
          if (Array.isArray(displayState?.displays)) {
            displayActive = displayState.displays.some((display) => display?.flags?.active === true);
          }
        } catch { /* preserve the conservative legacy encoder when display probing is unavailable */ }
      }
      // The unified Windows inventory already carries the exact DXGI LUID
      // for many adapters. Prefer that direct physical proof: resolving it
      // again by PCI/BDF can miss a provider-enriched BDF and previously left
      // the recording runtime free to fall back to adapter 0 (the display GPU).
      const inventoryLuid = normalizeDxgiLuid(device.osLuid ?? device.osController?.luid ?? device.luid ?? device.adapterLuid);
      const runtimeEncoderId = recordingRuntimeEncoderIdForTarget(encoderId, displayActive);
      if (inventoryLuid) return {
        luid: inventoryLuid,
        ...(runtimeEncoderId !== encoderId ? { runtimeEncoderId } : {}),
      };
      const luid = await fpsAdapter.adapterLuidOf?.(`0x${deviceId}`, device.bdf) ?? null;
      if (!formatDxgiLuid(luid)) throw targetUnavailable('DXGI did not report the selected adapter');
      // The runtime's adapter selector must receive one unambiguous physical
      // identity. Keep BDF/deviceKey in the app-side selection, but send only
      // the resolved DXGI LUID to Ascent so it cannot fall back to adapter 0.
      return {
        luid: formatDxgiLuid(luid),
        ...(runtimeEncoderId !== encoderId ? { runtimeEncoderId } : {}),
      };
    },
    // Resolve the selected native display/window at the moment capture
    // starts. Electron's display.id is not an HMONITOR, so the helper keeps
    // the persisted stable name separate from the runtime handle.
    getCaptureDimensions: async (settings) => {
      const target = settings?.captureTarget;
      // A primary-display start should never be held up by the optional
      // PowerShell inventory. The inventory is warmed at boot and refreshed
      // by the UI; only a selected secondary display/window needs to wait for
      // it when no cached native geometry exists yet.
      let targets = recordingCaptureTargetsReader.getCache() ?? { displays: [], windows: [] };
      if (target?.type === 'window') {
        // A cached inventory can still contain a destroyed HWND, including a
        // handle Windows has already reused. Always refresh the selected
        // window immediately before giving its HWND to the encoder.
        try {
          return await recordingCaptureSelectionForStart(target, readRecordingCaptureTargets, screen.getPrimaryDisplay());
        } catch {
          targets = { ...targets, windows: [] };
        }
      } else if (target?.type === 'display' && target.displayId && target.displayId !== 'primary'
        && recordingCaptureTargetsReader.getCache() === null) {
        try { targets = await readRecordingCaptureTargets(); } catch { /* use the primary-display fallback below */ }
      }
      return recordingCaptureSelection(settings?.captureTarget, targets, screen.getPrimaryDisplay());
    },
    trimReplayClip: ({ path: clipPath, destinationPath, durationMs }) => trimRecordingClipToDuration(clipPath, durationMs, {
      ffmpegPath: resolveRecordingFfmpegPath(),
      ffprobePath: resolveRecordingFfprobePath(),
      destinationPath,
    }),
    runtimeResolver: () => {
      let configuredPath = null;
      try { configuredPath = recordingStore.loadSync().settings.runtimePath || null; } catch { /* unavailable store -> candidate paths only */ }
      return resolveAscentRuntime({
        configuredPath,
        // PORTABLE_EXECUTABLE_FILE points to the stable outer artifact. The
        // resolver intentionally derives the runtime beside that file, not
        // beside Electron's temporary extraction directory.
        portableWrapperPath,
        resourcesPath: app.isPackaged ? process.resourcesPath : null,
        devPath: app.isPackaged ? null : path.join(__dirname, '..', '..'),
      });
    },
  });
  // Memory Saving Mode is a Recorder preference, not a separate process
  // switch. Keep the runtime lazy in either mode; when the user turns the
  // mode off, an already-started runtime remains warm after the last page or
  // capture demand is released. Turning it back on closes it at the next idle
  // boundary. A failed/corrupt sidecar must never make the runtime immortal.
  const recordingMemorySavingModeEnabled = () => {
    try { return recordingStore.loadSync()?.settings?.memorySavingMode === true; } catch { return false; }
  };
  // Serialize page-lease transitions with idle shutdown. Without this queue,
  // a Recording page could re-enter while the previous page's Ascent child
  // was still closing, receive the old ready state, and skip its new probe.
  let recordingRuntimeTransition = Promise.resolve();
  const recordingRuntimeLeases = new Set();
  const enqueueRecordingRuntimeTransition = (operation) => {
    const next = recordingRuntimeTransition.then(operation, operation);
    recordingRuntimeTransition = next.catch(() => {});
    return next;
  };
  const recordingRuntimeLeaseKey = (event) => {
    const senderId = Number.isInteger(event?.sender?.id) ? event.sender.id : 'unknown';
    const frameId = Number.isInteger(event?.senderFrame?.routingId) ? event.senderFrame.routingId : 'main';
    return `${senderId}:${frameId}`;
  };
  const acquireRecordingRuntime = (event) => enqueueRecordingRuntimeTransition(() => {
    recordingRuntimeLeases.add(recordingRuntimeLeaseKey(event));
    recordingRuntimeDemand = recordingRuntimeLeases.size;
    return recordingEngine.getState();
  });
  const releaseRecordingRuntime = (event) => enqueueRecordingRuntimeTransition(async () => {
    recordingRuntimeLeases.delete(recordingRuntimeLeaseKey(event));
    recordingRuntimeDemand = recordingRuntimeLeases.size;
    if (recordingMemorySavingModeEnabled()) await recordingEngine.shutdownIfIdle?.();
    return recordingEngine.getState();
  });
  const clearRecordingRuntimeDemand = () => enqueueRecordingRuntimeTransition(async () => {
    const hadPageDemand = recordingRuntimeLeases.size > 0;
    recordingRuntimeLeases.clear();
    recordingRuntimeDemand = 0;
    // The first renderer load can overlap explicit Instant Replay auto-start;
    // with no page lease to clear, do not tear down that boot-time capture.
    if (hadPageDemand && recordingMemorySavingModeEnabled()) await recordingEngine.shutdownIfIdle?.();
    return recordingEngine.getState();
  });
  const shutdownRecordingRuntimeIfIdle = () => enqueueRecordingRuntimeTransition(async () => {
    if (recordingMemorySavingModeEnabled()) await recordingEngine.shutdownIfIdle?.();
    return recordingEngine.getState();
  });
  const applyRecordingMemorySavingSettings = async (enabled) => {
    if (enabled === false) {
      // Turning the preference off is an immediate request to keep the
      // runtime ready. The mock/UI verifier remains deterministic and does
      // not spawn the bundled child as a side effect of saving Settings.
      if (!mock && !uiVerify) await recordingEngine.probe();
      return recordingEngine.getState();
    }
    await shutdownRecordingRuntimeIfIdle();
    return recordingEngine.getState();
  };
  const recordingLifecycle = createRecordingLifecycleService({ recordingStore, recordingEngine });
  const mockGameDir = mock && process.env.RID_MOCK_GAME_SCAN === '1'
    ? path.join(os.tmpdir(), 'arcpower-mock-games')
    : null;
  if (mockGameDir) {
    fs.mkdirSync(mockGameDir, { recursive: true });
    for (const name of ['RID-Verify-One.exe', 'Cyberpunk2077.exe', '3DMark.exe']) {
      const fixturePath = path.join(mockGameDir, name);
      if (!fs.existsSync(fixturePath)) fs.writeFileSync(fixturePath, 'Arc Power UI verification fixture');
    }
  }
  const gameScan = mock
    ? {
      scan: async () => process.env.RID_MOCK_GAME_SCAN === '1'
        ? {
          apps: [
            { exePath: path.join(mockGameDir, 'RID-Verify-One.exe'), processName: 'RID-Verify-One.exe', displayName: 'RID Verify One', artwork: 'data:image/png;base64,AA==', source: 'fixture' },
            { exePath: path.join(mockGameDir, 'Cyberpunk2077.exe'), processName: 'Cyberpunk2077.exe', displayName: 'Cyberpunk 2077', source: 'fixture' },
            { exePath: path.join(mockGameDir, '3DMark.exe'), processName: '3DMark.exe', displayName: '3DMark', source: 'fixture' },
          ],
        }
        : { apps: [] },
    }
    : createGameScanAdapter({
      getArtwork: async (exePath) => {
        try {
          const icon = await app.getFileIcon(exePath, { size: 'large' });
          const dataUrl = icon.toDataURL();
          return /^data:image\/(?:png|jpeg|webp);base64,/.test(dataUrl) ? dataUrl : null;
        } catch { return null; }
      },
      getBanner: async (exePath) => findGamePosterArtwork(exePath),
    });
  // Mock/ui-verify sessions seed the session mode into the ISOLATED store
  // (never the real settings.json - F4 above). The real product path never
  // writes at boot.
  if (mock) {
    // M30: mock sessions are independent verification runs. Always start on
    // the first writable inventory row (or the first synthetic OS row when
    // no writable adapter exists) so a previous multi-GPU run's persisted
    // iGPU selection cannot suppress the boot waiver or change the surface
    // under test. Real-product durable selection remains untouched.
    try {
      const devices = await backend.listDevices();
      const preferred = devices.find((device) => device.synthetic !== true && device.backendKind !== 'os')
        ?? devices[0]
        ?? null;
      const cur = await store.loadSettings();
      await store.saveSettings({
        ...cur,
        deviceId: preferred?.id ?? null,
        deviceKey: preferred?.deviceKey ?? null,
      });
    } catch (err) {
      console.log(`[boot] mock device-selection seed skipped: ${err.message}`);
    }
    try {
      const cur = await store.loadSettings();
      await store.saveSettings({ ...cur, ocMode: process.env.RID_MOCK_STOCK_MODE === '1' ? 'stock' : 'advanced' });
    } catch (err) {
      console.log(`[boot] oc-mode session seed skipped: ${err.message}`);
    }
    // 1.0.1 Themes (M2): every mock session seeds theme 'dark' like the
    // ocMode/waiver seeds - a leaked light/midnight theme from an
    // interrupted run must never bleed into the next variant (the isolated
    // mock dir is shared across variants). RID_MOCK_THEME=light flips the
    // session (the light-boot sanity pin).
    // M24: the overlay THEME is seeded DETERMINISTICALLY the same way -
    // every non-overlay session resets overlayTheme to the PRODUCT default
    // 'arc' (the m24-theme-default pin asserts it on the fresh store; the
    // RID_MOCK_OVERLAY seed block BELOW then overrides to 'classic' when
    // its knob is on, so the overlay variant still boots classic).
    try {
      const cur = await store.loadSettings();
      await store.saveSettings({
        ...cur,
        theme: ['light', 'red', 'yellow'].includes(process.env.RID_MOCK_THEME) ? process.env.RID_MOCK_THEME : 'dark',
        overlayTheme: 'classic',
      });
    } catch (err) {
      console.log(`[boot] theme session seed skipped: ${err.message}`);
    }
    // M4J (G): RID_MOCK_START_MINIMIZED=1 seeds startMinimized:true into
    // the isolated mock store - the pre-create read then creates the window
    // HIDDEN (tray-only) and the ui-verify tray-start probe drives the
    // block (a tray click shows it). Seeded DETERMINISTICALLY like the
    // ocMode/theme/waiver seeds: a leaked 'true' from a previous
    // start-minimized run must never bleed into the next variant (the
    // shared isolated mock dir).
    try {
      const cur = await store.loadSettings();
      await store.saveSettings({ ...cur, startMinimized: process.env.RID_MOCK_START_MINIMIZED === '1' });
    } catch (err) {
      console.log(`[boot] start-minimized session seed skipped: ${err.message}`);
    }
    // M5: RID_MOCK_OVERLAY=1 seeds overlayEnabled:true into the isolated
    // mock store - the overlay variant boots with the overlay SHOWN (the
    // same deterministic session-seed pattern; a leaked 'false' from an
    // interrupted run must never hide the overlay for the next variant).
    // The OTHER overlay fields reset to their defaults under the knob too -
    // a crashed run that left letter 'P' / bottom-right / scale 2 must
    // never bleed into the next overlay run (the variant's pins are
    // deterministic).
    // M6: the color + the stats reset the same way (the new pins change
    // them mid-run - a crashed run must never bleed a non-white color or a
    // trimmed stat set into the next overlay variant).
    // M17g: the stats reset to the DEFAULT set now (the user's 11 ON / the
    // others OFF - the M6 full-set default FLIPS; the overlay variant's
    // boot pins + the round trips are deterministic against it).
    // M7b: the background box resets the same way (the new pins toggle it
    // mid-run - a crashed run must never bleed a visible box / non-black
    // color / non-0.5 opacity into the next overlay variant).
    // M24: the overlay THEME resets the same way - the overlay variant is
    // CLASSIC-seeded (the M5-M17g backdrop pins assert the .visible/var/
    // display mechanics that arc's always-visible backdrop would break);
    // the PRODUCT default stays 'arc' (the non-overlay variants never
    // touch the theme).
    try {
      const cur = await store.loadSettings();
      const overlayOn = process.env.RID_MOCK_OVERLAY === '1'
        || process.env.RID_MOCK_DUPLICATE_PNP_OVERLAY === '1';
      await store.saveSettings({
        ...cur,
        overlayEnabled: overlayOn,
        overlayHotkeyLetter: overlayOn ? 'O' : cur.overlayHotkeyLetter,
        overlayPosition: overlayOn ? 'top-left' : cur.overlayPosition,
        overlayScale: overlayOn ? 1 : cur.overlayScale,
        overlayColor: overlayOn ? '#ffffff' : cur.overlayColor,
        overlayStats: overlayOn ? OVERLAY_STATS_DEFAULT : cur.overlayStats,
        overlayBgEnabled: overlayOn ? false : cur.overlayBgEnabled,
        overlayBgColor: overlayOn ? '#000000' : cur.overlayBgColor,
        overlayBgOpacity: overlayOn ? 0.5 : cur.overlayBgOpacity,
        overlayTheme: 'classic',
        // M145: the status-pill verifier starts from the product default OFF;
        // keep the isolated mock store deterministic between variants.
        overlayRecordingPill: overlayOn ? false : cur.overlayRecordingPill,
        // M53: reset the HUD device-name/multi-GPU fields with the rest of
        // the overlay seed so a failed verifier cannot bleed state forward.
        overlayChipNames: overlayOn ? false : cur.overlayChipNames,
        overlayDeviceKeys: overlayOn ? null : cur.overlayDeviceKeys,
        overlayPollMs: overlayOn ? TELEMETRY_POLL_MS_DEFAULT : cur.overlayPollMs,
      });
    } catch (err) {
      console.log(`[boot] overlay session seed skipped: ${err.message}`);
    }
    // M23 (Part B): RID_MOCK_ADV_OVERLAY=1 seeds advancedOverlayEnabled:true
    // into the isolated mock store - the advanced-overlay variant boots with
    // the panel SHOWN (the HUD-overlay parity - the same deterministic
    // session-seed pattern; a leaked 'false' from an interrupted run must
    // never hide the panel for the next variant). The OTHER advanced fields
    // reset to their defaults under the knob too (letter 'P' / right) - a
    // crashed run that left another letter/edge must never bleed into the
    // next advanced-overlay run (the variant's pins are deterministic).
    // The HUD overlay fields are ALSO reset under the knob (the two overlay
    // variants may share the isolated dir - the advanced pins must not see a
    // leaked HUD letter 'P' that would collide with the advanced defaults).
    try {
      const cur = await store.loadSettings();
      const advOn = process.env.RID_MOCK_ADV_OVERLAY === '1';
      const hudOn = process.env.RID_MOCK_OVERLAY === '1'
        || process.env.RID_MOCK_DUPLICATE_PNP_OVERLAY === '1';
      await store.saveSettings({
        ...cur,
        overlayEnabled: hudOn,
        overlayHotkeyLetter: 'O',
        // Reset HUD fields for either overlay verifier variant. They share
        // the isolated mock store, so an advanced-only run must not inherit
        // state left by a prior stock-HUD run.
        overlayChipNames: hudOn || advOn ? false : cur.overlayChipNames,
        overlayDeviceKeys: hudOn || advOn ? null : cur.overlayDeviceKeys,
        overlayPollMs: hudOn || advOn ? TELEMETRY_POLL_MS_DEFAULT : cur.overlayPollMs,
        advancedOverlayEnabled: advOn,
        advancedOverlayHotkeyLetter: advOn ? 'P' : cur.advancedOverlayHotkeyLetter,
        advancedOverlayPosition: advOn ? 'right' : cur.advancedOverlayPosition,
      });
    } catch (err) {
      console.log(`[boot] advanced-overlay session seed skipped: ${err.message}`);
    }
    // M4-A/M4-B: deterministic waiver session seed - every mock session    // boots UNACCEPTED so the boot waiver prompt shows in the classic
    // Cancel/Accept state (ui-verify F4: the prompt would otherwise hit
    // every variant unpredictably, and a previous run's persisted
    // acceptance would change its state). The RID_MOCK_WAIVER_PERSISTED=1
    // ui-verify variant seeds an ACCEPTED store instead - M4-D (PERMANENT
    // acceptance: "skipped IF permanently accepted after accepting
    // once"): the accepted store means the boot prompt is SKIPPED entirely
    // (the accepted-state reminder dialog is REMOVED - the dashboard health
    // row remains the status display), and an apply-time waiver-not-set is
    // silently re-set + retried in main.
    try {
      const cur = await store.loadSettings();
      await store.saveSettings({ ...cur, waiverAccepted: process.env.RID_MOCK_WAIVER_PERSISTED === '1' });
    } catch (err) {
      console.log(`[boot] waiver session seed skipped: ${err.message}`);
    }
    // M4M (F6): the deterministic boot-apply session seed - every mock
    // session writes ocOnBoot: RID_MOCK_BOOT_APPLY === '1' + activeProfileId
    // (the variant's probe profile id, else null) into the ISOLATED store,
    // so a failed/crashed run that leaked ocOnBoot=true can never make the
    // NEXT variant boot an automatic apply (the M4-F device-0 baseline pin
    // requires the clean state). Runs AFTER the waiver seed (which writes
    // false for this variant and would clobber it) and BEFORE
    // seedWaiverState (the device-side in-memory flag lands too -
    // applyProfileBoot refuses on a false store flag). The variant ALSO
    // seeds waiverAccepted: true + the probe profile itself.
    // M4O: the seed keys on RID_MOCK_BOOT_APPLY_EXT too (NEVER combined -
    // it branches the PROFILE seed, not piggybacks) - the EXT variant seeds
    // the SAME probe profile id with the EXTENDED 315 W values so the
    // window-path boot apply exercises the profileApply path against a
    // stock-mode session (the report shape).
    // M16-F1 (D2): RID_MOCK_TRAY_APPLY=1 seeds the SAME probe profile (the
    // in-range 230 W values) WITHOUT ocOnBoot - the active profile exists
    // for the tray "Apply active profile" click, and the boot NEVER
    // auto-applies (the tray-apply ui-verify pin drives the recorded tray
    // handler itself and asserts the renderer state push flips the OC row).
    try {
      const cur = await store.loadSettings();
      const bootApplyOn = process.env.RID_MOCK_BOOT_APPLY === '1';
      const bootApplyExtOn = process.env.RID_MOCK_BOOT_APPLY_EXT === '1';
      const trayApplyOn = process.env.RID_MOCK_TRAY_APPLY === '1';
      const seedOn = bootApplyOn || bootApplyExtOn || trayApplyOn;
      await store.saveSettings({
        ...cur,
        ocOnBoot: bootApplyOn || bootApplyExtOn,
        activeProfileId: seedOn ? 'boot-apply-probe' : null,
        activeProfileIds: {},
        waiverAccepted: seedOn ? true : cur.waiverAccepted,
      }, cur.activeProfileIds ?? {});
      if (seedOn) {
        await store.saveProfile({
          id: 'boot-apply-probe',
          name: 'Boot Apply Probe',
          settings: bootApplyExtOn
            ? {
                // M4O: the EXT variant's profile carries ADVANCED values
                // (315 W - beyond the stock ceiling); the plain BOOT
                // variant keeps the in-range 230 W seed.
                powerLimitW: 315,
                gpuFreqOffsetMhz: 100,
                tempLimitC: 90,
                gpuVoltOffsetV: 0.05,
                fanMode: 'auto',
              }
            : {
                powerLimitW: 230,
                gpuFreqOffsetMhz: 100,
                tempLimitC: 90,
                gpuVoltOffsetV: 0.05,
                fanMode: 'auto',
              },
          ocOnBoot: false,
        });
      }
    } catch (err) {
      console.log(`[boot] boot-apply session seed skipped: ${err.message}`);
    }
    // M4-B (fix)/M4-D: RID_MOCK_WAIVER_LOST=1 reproduces the
    // report - the store says the waiver is ACCEPTED (persisted) but the
    // DRIVER lost it. The boot probe (probeWaiverState) writes the current
    // power limit (value-neutral) and surfaces the waiver-not-set. M4-D
    // (PERMANENT acceptance): with the persisted acceptance true the probe
    // now RESTORES the driver waiver (setWaiverAccepted) - the consent
    // stands, the store is never flipped to false, and the boot prompt
    // stays SKIPPED like the plain persisted variant (ui-verify:
    // RID_MOCK_WAIVER_PERSISTED=1 + RID_MOCK_WAIVER_LOST=1 asserts NO boot
    // dialog + waiver-get accepted).
    if (process.env.RID_MOCK_WAIVER_LOST === '1') {
      try {
        backend.injectFail('powerLimitW', 'waiver-not-set', true);
        await probeWaiverState(backend, store);
      } catch (err) {
        console.log(`[boot] waiver probe skipped: ${err.message}`);
      }
    }
    // M4-B: deterministic Advanced-mode-warning session seed - every
    // mock session boots with the warning UNACCEPTED so the first
    // Stock->Advanced toggle shows the disclaimer (the shared isolated mock
    // dir would otherwise leak a previous run's acceptance). The
    // RID_MOCK_ADVANCED_ACCEPTED=1 ui-verify variant seeds an ACCEPTED
    // store instead - its step asserts the toggle then shows NO dialog
    // ("once accepted, saved, next boot doesn't need this accept").
    try {
      const cur = await store.loadSettings();
      await store.saveSettings({ ...cur, advancedModeAccepted: process.env.RID_MOCK_ADVANCED_ACCEPTED === '1' });
    } catch (err) {
      console.log(`[boot] advanced-mode session seed skipped: ${err.message}`);
    }
    // M4-A review F2: seed the backend's IN-MEMORY waiver flag HERE, before
    // createWindow - the renderer's FIRST getCapabilities (right after the
    // window loads) must already see the seeded flag. A post-window seed
    // races the renderer boot: the persisted variant would show the boot
    // prompt despite the accepted store. Same pattern as seedOcMode above
    // (seedWaiverState only touches the in-memory flag - safe pre-init in
    // mock mode; listDevices is fixture-backed).
    try {
      await seedWaiverState(backend, store);
    } catch (err) {
      console.log(`[boot] waiver flag pre-seed skipped: ${err.message}`);
    }
  } else {
    // M4-A review F1 (M4-B/M4-D update): the REAL path must pre-seed the
    // waiver flag BEFORE createWindow too - the renderer's FIRST
    // getCapabilities (right after the window loads) must already see a
    // persisted acceptance, or the M4-D boot decision renders wrong: the
    // accepted store must SKIP the boot prompt entirely (permanent
    // acceptance), and an unaccepted store must show the classic dialog.
    // backend.init() is idempotent and
    // bootBackend re-runs it below; an init failure here degrades into the
    // health system (collectHealth reports the init error and the window
    // stays up degraded).
    try {
      await backend.init();
    } catch {
      // health() reports the init error; the window stays up degraded.
    }
    markProfileBoot('backend-init');
    try {
      await seedWaiverState(backend, store);
    } catch (err) {
      console.log(`[boot] waiver flag pre-seed skipped: ${err.message}`);
    }
    markProfileBoot('seed-waiver');
    // M4-B (fix): boot-time driver-truth probe - the persisted
    // acceptance can be STALE (the driver lost the waiver while settings.json
    // still says accepted - the report: "the popup said already
    // accepted, then voltage changes threw a no-accepted-waiver error").
    // Only when ELEVATED (the packaged EXE always is): a value-neutral write
    // of the current power limit surfaces waiver-not-set when the driver
    // lost it; probeWaiverState then clears the stale flag + store so the
    // boot prompt shows the REAL state and applies work first-try. Never in
    // non-elevated dev (a probe write there would raise a UAC prompt).
    // M17d (Run E): the probe is gated to the FIRST boot per driver version
    // (waiverProbeDue) - a driver round trip that exists for
    // driver-version-bound waiver losses (reinstall / IGS reset) is
    // redundant on every later boot of the SAME version; the gate key is
    // persisted only AFTER a successful probe (a failure re-probes next
    // boot - the safe side).
    if (isElevated()) {
      try {
        const verdict = await waiverProbeDue(backend, store);
        if (verdict.due) {
          await probeWaiverState(backend, store);
          if (verdict.key !== null) {
            const s = await store.loadSettings();
            await store.saveSettings({ ...s, waiverProbedDriverVersion: verdict.key });
          }
        }
      } catch (err) {
        console.log(`[boot] waiver truth probe skipped: ${err.message}`);
      }
    }
    markProfileBoot('probe-waiver');
  }
  // M3-C review F3: seed the persisted OC mode into the backend BEFORE the
  // window and the IPC surface exist - the renderer's FIRST getCapabilities
  // must already expose the right range set (a persisted-advanced session
  // must never render 252 W / 90 C sliders until a later self-heal). For
  // mock/ui-verify this reads the ISOLATED store (the variant's mode seeded
  // above), so the backend gets the same mode the variant expects. setOcMode
  // is an in-memory caps-cache invalidation - safe before backend.init().
  // Wait only when a saved GPU identity has not yet appeared in the initial
  // inventory. This finishes before the window can accept mode changes.
  const waitForStartupIdentity = (keys = []) => mock
    ? Promise.resolve(false)
    : waitForWritableGpuIdentity(() => backend.listDevices(), keys);
  const seededMode = await seedOcMode(backend, store, { waitForIdentity: waitForStartupIdentity });
  if (seededMode) console.log(`[boot] oc-mode pre-seed: ${seededMode}`);
  markProfileBoot('seed-oc-mode');
  // Startup adapter: dev/mock keeps the lightweight HKCU Run path. Packaged
  // Windows builds use an explicitly approved elevated logon task because a
  // bare HKCU Run value cannot reliably launch this administrator-manifested
  // executable at logon. The task target is the stable portable wrapper when
  // present, otherwise the installed executable; it is verified on every
  // read before the UI reports startup active.
  const startup = mock
    ? createMockStartup()
    : createStartup({
        // The portable wrapper path is already proven by its stable filename
        // and wrapper markers. Installed builds must always register their
        // own executable; querying an Installer parent here could otherwise
        // leave a startup task pointing back at a deleted setup EXE.
        logonExecPath: portableStartupPath ?? tauriHostExecutable ?? process.execPath,
        useElevatedTask: app.isPackaged && process.platform === 'win32',
      });
  // A prior packaged release could persist the user's startup intent while
  // task creation failed. On the next manual launch, retry that registration
  // from the saved intent so Windows can launch Arc Power on the next sign-in.
  // Keep this off the critical startup path: a task query or UAC response must
  // never hold the window or the current session's profile apply.
  let startupRegistrationRepair = Promise.resolve();
  if (!mock && startup.registrationMode === 'task' && !tauriService) {
    const expectedIntentRevision = startup.getIntentRevision();
    startupRegistrationRepair = Promise.all([store.loadSettings(), store.loadProfiles()])
      .then(([settings, profiles]) => maintenanceRestartPending ? null : reconcileStartupRegistration({
        startup,
        settings,
        profiles,
        expectedIntentRevision,
        log: (message) => console.log(`[startup] ${message}`),
      }))
      .catch((err) => console.log(`[startup] saved startup intent could not be restored: ${err.message}`));
  }
  // RTSS startup is always an independent, unelevated HKCU Run value. It
  // must never reuse Arc Power's elevated startup task.
  const rtssStartup = mock
    ? createMockRtssStartup({ available: process.env.RID_MOCK_RTSS_AVAILABLE !== '0' })
    : createRtssStartup();
  // RTSS owns the native HUD's final paint step. When the HUD is enabled,
  // ask RTSS to use its smoother Vector2D renderer and ensure the target app
  // is detected. This is intentionally optional and global-profile only;
  // Arc Power still owns the text, colors, scale tag, and telemetry content.
  const rtssProfile = mock
    ? null
    : tauriService
      ? createNativeRtssProfileProxy((method, args) => tauriService.requestNativeStore(method, args))
      : createRtssProfileHelperProxy({
          entryPath: app.isPackaged
            ? path.join(app.getAppPath(), 'src', 'main', 'rtss-profile-helper-entry.js')
            : path.join(__dirname, 'rtss-profile-helper-entry.js'),
          getRuntime: async () => {
            try {
              if (typeof rtssStartup.getRuntime === 'function') {
                return await rtssStartup.getRuntime();
              }
              // Compatibility for injected startup adapters predating the
              // runtime-only read seam.
              const startupState = await rtssStartup.get();
              return {
                executablePath: startupState?.executablePath ?? null,
                isRunning: await rtssStartup.isRunning?.() === true,
              };
            } catch {
              // An unavailable RTSS process probe is passed through as current
              // state; the controller will return its normal fallback result.
              return { executablePath: null, isRunning: false };
            }
          },
          log: (message) => console.warn(`[rtss] ${message}`),
        });
  // The product telemetry HUD is rendered by RTSS itself. Keep the FPS lane
  // mutable because the foreground/process ownership seam is created after
  // the overlay lifecycle objects below; the publisher can safely queue its
  // first sample until that lane is available.
  let fpsLane = null;
  let rtssCpuNamePromise = null;
  const rtssOverlay = mock
    ? null
    : createRtssOsdPublisher({
        sharedMemory: !(tauriService && !mock),
        getFpsSample: async () => fpsLane?.poll(0) ?? null,
        getCpuName: async () => {
          rtssCpuNamePromise ??= Promise.resolve(sysinfo?.get?.()).then((info) => info?.cpu?.name ?? null, () => null);
          return rtssCpuNamePromise;
        },
      });
  if (rtssOverlay) {
    try {
      const initialOverlaySettings = store.loadSettingsSync() ?? {};      rtssOverlay.updateSettings({
        enabled: initialOverlaySettings.overlayEnabled === true
          && initialOverlaySettings.overlayRenderer !== 'arcpower',
        position: initialOverlaySettings.overlayPosition,
        scale: initialOverlaySettings.overlayScale,
        color: initialOverlaySettings.overlayColor,
        labelColor: initialOverlaySettings.overlayLabelColor ?? initialOverlaySettings.overlayColor,
        valueColor: initialOverlaySettings.overlayValueColor ?? initialOverlaySettings.overlayColor,
        temperatureUnit: initialOverlaySettings.overlayTemperatureUnit,
        // RTSS is the only telemetry surface; legacy persisted theme and
        // background values must never alter its Classic output.
        theme: 'classic',
        stats: initialOverlaySettings.overlayStats,
        monitoredDeviceKeys: initialOverlaySettings.overlayDeviceKeys,
        overlayBgEnabled: false,
        overlayBgColor: '#000000',
        overlayBgOpacity: 0.5,
        overlayChipNames: initialOverlaySettings.overlayChipNames === true,
        pollMs: initialOverlaySettings.overlayPollMs,
        // The initial push precedes the later activeOverlayRows declaration;
        // read the selected layout directly so RTSS boots with its order.
        rows: (() => {
          try {
            const doc = overlayLayoutStore?.load?.();
            if (!doc || typeof doc.then === 'function' || !Array.isArray(doc.layouts)) return null;
            const layout = doc.layouts.find((item) => item.id === doc.activeId) ?? doc.layouts[0];
            return Array.isArray(layout?.rows) ? layout.rows : null;
          } catch {
            return null;
          }
        })(),
      });
      const rtssSelected = initialOverlaySettings.overlayRenderer !== 'arcpower';
      rtssOverlay.setVisible(initialOverlaySettings.overlayEnabled === true && rtssSelected);
      void rtssProfile?.apply({ enabled: initialOverlaySettings.overlayEnabled === true && rtssSelected });
    } catch {
      // A settings read failure leaves the optional publisher disabled until
      // the normal settings reaction supplies a valid envelope.
      rtssOverlay.setVisible(false);
    }
  }
  // Native telemetry owns the renderer sample stream; relay each composed
  // sample to the unchanged RTSS publisher until that surface is ported.
  tauriService?.setNativeTelemetryHandler?.((sample) => {
    try { void rtssOverlay?.publish?.({ telemetry: sample })?.catch?.(() => {}); } catch { /* optional OSD consumer */ }
  });
  // Driver-date adapter: real reg.exe query in the product path; mock mode
  // (incl. --ui-verify) returns the fixture date and never spawns reg.exe.
  const driverInfo = mock ? createMockDriverInfo() : createDriverInfo();
  // M3-A/M3-B registry-catalog + registry-apply adapters (Tweaks page):
  // real read-only reg.exe queries; the already-elevated non-mock Tauri
  // apply route is handled in Rust, while this adapter keeps direct reg.exe
  // and unelevated PowerShell/UAC compatibility paths. Mock mode (incl.
  // --ui-verify) returns fixture states and flips the SAME in-memory state
  // (never spawns, never elevates) so the post-apply refresh sees the write.
  const mockRegistryState = mock ? createMockRegistryState() : null;
  const registryCatalog = mock ? createMockRegistryCatalog(REGISTRY_CATALOG, { state: mockRegistryState }) : createRegistryCatalog();
  // ui-verify knobs: RID_MOCK_REGAPPLY_FAIL='<entryId>:<action>' simulates a
  // mid-way reg failure (clamped to the action's last step, so single-step
  // actions still exercise a step-1 failure); RID_MOCK_REGAPPLY_CANCEL=1
  // simulates a UAC decline for the mpo entry; RID_MOCK_REGAPPLY_DELAY_MS
  // adds simulated elevation latency so the in-flight disabled button state
  // can be asserted - all exercise the honest partial/cancel/in-flight UI
  // paths.
  const regApplyFail = process.env.RID_MOCK_REGAPPLY_FAIL;
  const regApplyDelay = Number(process.env.RID_MOCK_REGAPPLY_DELAY_MS);
  const registryApply = mock
    ? createMockRegistryApply(REGISTRY_CATALOG, {
        state: mockRegistryState,
        failAt: regApplyFail
          ? (() => {
              const [entryId, action] = regApplyFail.split(':');
              // The reason the toast must carry: a bare step index is never a
              // diagnosis (this is exactly what the TDR Enable reported live).
              return { entryId, action, step: 1, error: 'access denied (0x5)' };
            })()
          : null,
        canceledActions: process.env.RID_MOCK_REGAPPLY_CANCEL === '1' ? new Set(['mpo']) : new Set(),
        delayMs: regApplyDelay > 0 ? regApplyDelay : 0,
      })
    : // M3-C-B: the real adapter is elevation-aware - an elevated process
      // (the packaged EXE always is) runs reg.exe directly with per-step
      // honest reporting; non-elevated dev keeps the PowerShell RunAs chain.
      // M4-B: the CATALOG is the first argument (a deps-only call used to
      // land the deps in `catalog` -> "catalog.find is not a function").
      createRegistryApply(REGISTRY_CATALOG, {
        isElevated,
        ...(tauriService && !mock ? {
          planApply: (entryId, action) => tauriService.requestNativeStore('registry-apply-plan', [entryId, action]),
        } : {}),
      });
  markProfileBoot('adapters');
  // FPS adapter (M4-D2): DXGI GetFrameStatistics - unelevated, system-wide,
  // no service. Mock mode reports unavailable (never loads dxgi.dll/koffi),
  // counts polls so --ui-verify can assert the Monitoring page stops
  // polling on navigation away (M2b review F4), and returns a FIXED sample
  // ONLY under RID_MOCK_FPS=1 (the new pin). M7a: the fixed sample carries
  // the percentile stats (52 / 58 - the ui-verify FPS-row pins).
  // M12: the fixed sample also carries avgFps 58 + low01Pct 42 (the new
  // percentile fields - the ui-verify AVG / 0.1% Low pins); the
  // frameTimeMs 16.7 passthrough + the gpuBusy 0.6 MUST stay - the
  // frametime-canvas + the '16.7 ms' value-line pins depend on them (N7).
  // M10a: RID_MOCK_API=1 rides the SAME inline sample (api 'dx12' - the
  // fixture) - the knobs travel together (RID_MOCK_API without
  // RID_MOCK_FPS=1 produces nothing, because the poll returns null).
  let fpsPolls = 0;
  const fpsAdapter = mock
    ? {
        poll: async () => {
          fpsPolls += 1;
          if (process.env.RID_MOCK_FPS === '1') {
            const sample = { fps: 60, avgFps: 58, frameTimeMs: 16.7, gpuBusy: 0.6, low1Pct: 52, low01Pct: 42, p99: 58 };
            if (process.env.RID_MOCK_API === '1') sample.api = 'dx12';
            return sample;
          }
          return null;
        },
      }
    : createDxgiFpsAdapter();
  // DXGI is the synchronous static-capacity provider for the real IGCL
  // backend. Install it only after the FPS adapter exists; mock/headless
  // paths keep their deterministic/no-hardware behavior.
  if (!mock && typeof rawBackend?.setAdapterMemoryInfoOf === 'function') {
    rawBackend.setAdapterMemoryInfoOf((device) => fpsAdapter.adapterMemoryInfoOf?.(
      device?.pciDeviceId,
      device?.bdf,
      device?.pciVendorId,
    ) ?? null);
  }
  // M10a: the foreground-window Graphics-API detector. THE DETERMINISM
  // SEAM (plan-review M-3): the REAL koffi detector runs ONLY in the
  // non-mock path - mock/ui-verify mode leaves the null-returning DEFAULT
  // in place, because the verify machine's own Electron/Chromium
  // foreground process would honestly report 'dx11' and break the
  // none-case pins nondeterministically.
  const foregroundApi = mock ? undefined : createForegroundApiDetector();
  const sharpeningDetector = foregroundApi ?? { detectProcess: async () => null };
  const sharpeningHelperPath = app.isPackaged
    ? path.join(process.resourcesPath, 'app.asar.unpacked', 'src', 'main', 'sharpening-runtime', 'ArcPower.ScreenSharpen.exe')
    : undefined;
  const postprocessSharpening = mock
    ? createMockPostprocessSharpening()
    : createScreenPostprocessSharpening({ dir: store.dir, detector: sharpeningDetector,
      helperPath: sharpeningHelperPath,
      stageHelper: app.isPackaged && process.platform === 'win32' ? stageScreenSharpeningHelper : null,
      allowCaptureOverlay: true,
      allowAsrCapture: true });
  // Global sharpening and ASR share one explicitly selected window path. The
  // helper stays stopped until Scale or its global shortcut selects a target.
  void postprocessSharpening.start().catch((error) => console.error(`[sharpening] ${error.message}`));
  // M12/M14: the RAM detector (GlobalMemoryStatusEx -> the USED RAM in
  // bytes - total - avail - the Memory row's source). THE DETERMINISM
  // SEAM (the foregroundApi pattern): the REAL koffi detector runs ONLY
  // in the non-mock path - mock/ui-verify mode leaves the null-returning
  // DEFAULT in place and the sysStats fixture's memoryUsedBytes
  // 12400000000 wins (the fixture-wins composition, pinned by the
  // 'RAM 12.4 GB' ui-verify pin).
  const memoryUtil = mock ? undefined : createMemoryUtilDetector();
  // M4-D2: the system-stats adapter (CPU util/freq/temp + GPU memory used).
  // M17p: the sysStats MUTABLE HOLDER - the sysStats block (the CIM
  // query's first hard await) now lands AFTER registerIpc (the window +
  // the IPC surface exist first; the block still awaits the SAME in-flight
  // sysinfoPromise, so its absolute landing time is unchanged). registerIpc
  // receives the HOLDER (a by-value capture would freeze null - the block
  // runs after registration); createIpcHandlers unwraps it per-access via
  // its ONE normalize line, so the telemetry consumption sites see the
  // adapter assigned after registration. The declarations + the
  // before-quit teardown stay here. Mock: fixed deterministic values.
  // Real: the rolling-delta CIM adapter; its GPU-memory match needs
  // the backend device's LUID - the IGCL bindings expose none, so the DXGI
  // display-enumeration link resolves it (GetDesc1: DeviceId -> LUID),
  // matched against the backend's OWN enumerated PCI id (the exact
  // monitored device - the pre-M17d source was the CIM controller list's
  // first pnpDeviceId, which could name a different adapter on multi-GPU
  // boxes). Unmatched -> null (honest '-').
  const sysStatsHolder = { current: null, onReady: null };
  const assignSysStats = (adapter) => {
    sysStatsHolder.current = adapter;
    try { sysStatsHolder.onReady?.(); } catch { /* best effort */ }
  };
  let nativeTelemetryTarget = null;
  const applyNativeTelemetryTarget = () => {
    const stats = sysStatsHolder.current;
    if (!stats) return;
    try { void stats.setTarget?.(nativeTelemetryTarget); } catch { /* optional OS-stats consumer */ }
    try { void stats.startSlowLane?.(); } catch { /* optional OS-stats consumer */ }
  };
  sysStatsHolder.onReady = applyNativeTelemetryTarget;
  tauriService?.setNativeTelemetryTargetHandler?.((target) => {
    nativeTelemetryTarget = target ?? null;
    applyNativeTelemetryTarget();
  });
  let msrReader = null;
  // Production hardware readouts use one shared LibreHardwareMonitor bridge;
  // mock/ui-verify stays deterministic and never starts a privileged helper.
  const lhmTelemetry = mock ? null : createLhmTelemetry();
  // M4-D2: the Monitoring log-to-file writer. RID_MOCK_LOG_DIR redirects
  // the directory (ui-verify); the default is <Documents>\Arc Power.
  const monitorLog = createMonitorLog({
    getDocumentsDir: () => app.getPath('documents'),
  });
  // The writer buffers at most one flush interval of samples; quit must land
  // them before the process exits.
  app.on('will-quit', () => { try { monitorLog.close(); } catch { /* best effort */ } });

  let teardown = null;
  let maintenanceQuiesced = false;
  // M4-D: close-to-tray - the tray's Quit (app.quit) must NOT be
  // swallowed by the window close interception (the close event fires
  // during a quit too; the flag lets it through).
  let isQuitting = false;
  let rtssProfileClosed = false;
  const closeRtssProfile = () => {
    if (rtssProfileClosed) return;
    rtssProfileClosed = true;
    // RTSSHooks can hang inside synchronous native code. The proxy's close
    // kills that isolated child without waiting and prevents any later call.
    try { rtssProfile?.close?.(); } catch { /* best effort */ }
  };
  const handleQuitTeardown = createQuitTeardownGate({
    getTeardown: () => maintenanceQuiesced ? null : teardown,
    closeRtssHelper: closeRtssProfile,
    quit: () => app.quit(),
  });
  app.on('before-quit', (event) => {
    isQuitting = true;
    void postprocessSharpening.stop().catch(() => {});
    if (!maintenanceQuiesced) {
      try { recordingEditor.shutdown(); } catch { /* editor child cleanup is best effort */ }
    }
    // M99: Electron otherwise proceeds while the async Ascent SHUTDOWN is
    // still queued. Hold the first quit event, await the bounded teardown,
    // then re-enter app.quit once so the child has a chance to finalize.
    handleQuitTeardown(event);
    if (maintenanceQuiesced) return;
    if (tauriService && teardown) return; // The native-host teardown drains requests before native cleanup.
    void backend.close().catch(() => {});
    void oldIgcl?.close?.().catch(() => {});
    void lhmTelemetry?.close?.().catch(() => {});
    // M4L (N2): release the PawnIO device handle (msr-reader close hygiene).
    try { msrReader?.close?.(); } catch { /* best effort */ }
    // M23 CHANGE 3 (Part A): the window path's full close reaps the
    // sysman helper - BOUNDED + FIRE-AND-FORGET, never blocks quit (the
    // window-close teardown normally flushes the small write; the helper-
    // side idle backstop covers a dropped op). Unconditional: this
    // session's proxy kills the machine-level helper even if a prior
    // session spawned it (there is only ONE helper - EADDRINUSE dedupes;
    // the user wants NO 'Arc Power Helper' tasks after full close).
    // M17o2's live proof (a FRESH process's ze init ALWAYS lands, 5/5)
    // makes the reap safe - the next session's warm() respawns a fresh
    // helper.
    void realSysmanLimits?.shutdown?.().catch(() => {});
  });

  // Boot-time health + waiver seeding (shared by the window path and the
  // apply-on-startup path).
  const bootBackend = async () => {
    try {
      await backend.init();
    } catch {
      // health() reports the init error; the window stays up degraded.
    }
    try { await seedWaiverState(backend, store); } catch (err) {
      console.log(`[boot] waiver seeding skipped: ${err.message}`);
    }
  };

  // --- apply-on-startup (`--apply-profile <id>`): no window, tray only ----
  if (applyProfileId && !uiVerify) {
    await bootBackend();
    // M2b review F2: the flow creates exactly ONE tray (it keeps the app
    // alive in this tray-only mode) and reuses it for the failure balloon.
    // M2C-C: the boot task runs with /rl highest (elevated) so applies are
    // in-process here (applyRunner stays null - a manual non-elevated run
    // fails honestly per control instead of prompting).
    const bootOldIgcl = mock ? createMockOldIgcl(backend) : new OldIgcl();
    // M4-F (S2): the logon apply targets the persisted/selected device -
    // never silently devices[0] (the 2-GPU iGPU trap).
    let applyDeviceId = null;
    try {
      applyDeviceId = await resolveApplyDeviceId(backend, store, null);
    } catch (err) {
      console.log(`[apply-profile] deviceId resolution skipped: ${err.message}`);
    }
    // M17f/M17i/M17k: the logon apply is ELEVATED (the /rl highest task) -
    // the sysman companion runs there too. M17i: the REAL companion
    // DELEGATES to the IGCL-free helper through the proxy (this process
    // carries the IGCL backend - the measured zesInit poison combo). M17k:
    // the branch REUSES the window path's WARMED shared proxy
    // (sysmanPowerLimits - constructed + warmed above, before the backend
    // block) - the duplicate construction is DELETED and the flow rides the
    // warm helper, whose init landed before this branch's waiver-truth
    // probe write (the apply-profile's PL2 landing is ACTUALLY fixed, not
    // just warmed). The branch's MOCK flow now honors RID_MOCK_NO_SYSMAN
    // too (the shared mock branch's knob - a behavior change, recorded +
    // pinned).
    await runApplyOnStartup({
      backend,
      store,
      profileId: applyProfileId,
      deviceId: applyDeviceId,
      oldIgcl: bootOldIgcl,
      sysmanPowerLimits,
      setupTray: () => setupTray({ getWindow: () => null, backend, store, oldIgcl: bootOldIgcl, applyRunner: null, sysmanPowerLimits }),
      log: (s) => console.log(s),
    });
    return;
  }

  // M4-E (setup gate - UI window path ONLY): placed IMMEDIATELY before
  // createWindow and AFTER the --apply-profile early return above - the gate
  // feeds ONLY the window-path boot-apply decision at the bottom, so it must
  // NEVER run on the --apply-profile path (the tray-only, latency-optimized
  // logon apply: no gate queries, no UAC prompt) nor in --headless /
  // --boot-apply / --ui-verify (all return earlier); the dev tree and the
  // PORTABLE build never run it either (installedBuild - that env var is set
  // ONLY by the portable wrapper). Gate GREEN = the ArcPowerBootApply task
  // exists AND its action's exe path equals the CURRENT installed exe AND
  // the task is enabled (unelevated reads; a reinstall to a different dir
  // must never leave a dead-action task silently - the stale-action hole; a
  // DISABLED task reads NOT green so the elevated setup re-runs with /f and
  // self-heals). Gate NOT green -> the elevated setup spawns ONCE per launch
  // (create/overwrite with /f; a declined UAC is non-fatal - the gate
  // re-triggers next launch) and the window-path boot apply below STAYS
  // (never a silent-dead logon apply on installed builds until the setup
  // lands). The schtasks reads are unelevated + quick; a check failure
  // degrades to "gate unknown" (the in-app apply stays - the safe side).
  // The check is started WITHOUT awaiting (a hung schtasks must never stall
  // the first window). M4M (F): the verdict is INFORMATIONAL ONLY - the
  // in-app boot apply ALWAYS runs on the window path (the old gate-green
  // skip is REMOVED: the logon task still owns LOGON applies, and a logon
  // double-apply with the Run-launched app is idempotent).
  let bootGate = null; // { green: boolean } | null - null = not applicable/unknown
  let bootGateCheck = null; // the in-flight check promise (informational since M4M)
  let bootSetupForMaintenance = null;
  let bootSetupOperation = Promise.resolve();
  if (installedBuild && !mock) {
    const bootSetup = bootSetupForMaintenance = createBootSetup();
    // NOT awaited: the first window must never wait on schtasks (two
    // queries, 10 s timeout each). The promise never rejects - the catch
    // degrades to null ("gate unknown" -> the in-app apply stays).
    bootGateCheck = bootSetup.check()
      .then((task) => {
        bootGate = { green: taskActionMatches(task, process.execPath) };
        console.log(`[boot] setup gate: ${bootGate.green ? 'GREEN' : 'NOT GREEN'} (task ${task.exists ? 'exists' : 'missing'}, action exe ${task.command ? `'${task.command}'` : 'unknown'})`);
        if (!bootGate.green && !maintenanceRestartPending) {
          // Fire-and-forget: the UAC prompt must not block the window boot.
          // createBootSetup latches - exactly ONE elevated spawn per launch.
          bootSetupOperation = bootSetup.setup({ execPath: process.execPath })
            .then((r) => {
              if (r.ok) console.log('[boot] elevated setup OK - ArcPowerBootApply task created/overwritten');
              else if (r.alreadyStarted) console.log('[boot] elevated setup already started this launch');
              else console.log('[boot] elevated setup declined or failed - the gate re-triggers next launch');
            })
            .catch((err) => console.log(`[boot] elevated setup spawn failed: ${err.message}`));
        }
        return bootGate;
      })
      .catch((err) => {
        console.log(`[boot] setup gate check failed: ${err.message}`);
        bootGate = null; // unknown -> keep the in-app apply (never a silent-dead logon apply)
        return null;
      });
  }

  // 1.0.1 Themes (M3): the BrowserWindow backgroundColor follows the
  // persisted theme - a light theme with a dark flash at open would look
  // broken (and the seed/probe sequence above already has the settings in
  // hand on the mock path; the real path reads its own settings.json).
  // Best effort - a read failure keeps the Dark Steel default.
  // M4J (G): the SAME pre-create read decides the Start-minimized behavior -
  // the window is created HIDDEN (show:false, tray-only) when the persisted
  // setting is on; ready-to-show does nothing (never a visible-then-hidden
  // window, never a minimize race). RID_MOCK_START_MINIMIZED=1 lets the
  // --ui-verify tray-start probe drive the block (the seed above wrote
  // startMinimized:true into the isolated mock store).
  let windowBackground = themeBackground('dark');
  let windowTheme = 'dark';
  let startMinimizedAtBoot = false;
  try {
    const bootSettings = await store.loadSettings();
    windowTheme = normalizeTheme(bootSettings.theme);
    bootWindowTheme = windowTheme;
    windowBackground = themeBackground(windowTheme);
    startMinimizedAtBoot = bootSettings.startMinimized === true;
  } catch {
    // keep the Dark Steel default - never block the window on a settings read
  }
  // M4J (G/S2): the ui-verify TRAY probe (the windowOps pattern) - counts
  // the menu builds + records the Show/Hide toggle handler so the verify
  // can assert 'a tray click shows the hidden window' without a real Tray
  // (creating one mid-verify would disrupt the assertions).
  const trayProbe = {
    builds: 0,
    toggleHandler: null,
    // M16-F1 (D2): the "Apply active profile" click handler - the
    // tray-apply ui-verify pin drives it (main-side apply -> pushed
    // device:state-updated -> the dashboard OC row flips in place).
    applyHandler: null,
    // M17e: the DOUBLE-CLICK handler - setupTray registers it via
    // tray.on('double-click') (the REAL Tray's event); the probe's .on
    // records it so the verify pin can assert the wiring + fire it.
    doubleClickHandler: null,
    probe: {
      setContextMenu: () => {},
      setToolTip: () => {},
      displayBalloon: () => {},
      isDestroyed: () => false,
      on: (event, handler) => {
        if (event === 'double-click') trayProbe.doubleClickHandler = typeof handler === 'function' ? handler : null;
      },
    },
  };
  const createTrayProbe = ({ template }) => {
    trayProbe.builds += 1;
    const toggle = template.find((i) => i.label === TRAY_LABEL_TOGGLE);
    trayProbe.toggleHandler = toggle && typeof toggle.click === 'function' ? toggle.click : null;
    const apply = template.find((i) => i.label === TRAY_LABEL_APPLY_PROFILE);
    trayProbe.applyHandler = apply && typeof apply.click === 'function' ? apply.click : null;
    return trayProbe.probe;
  };
  let recordingActionHandler = async () => {};
  let trayReplayActionHandler = async () => {};
  let trayOverlayActionHandler = async () => {};
  // M4J (G/S2): setupTray runs BEFORE createWindow - the tray exists from
  // the FIRST moment (a start-hidden (tray) session is never stranded without
  // it); getWindow: () => win resolves lazily. --ui-verify injects the
  // counting probe. In the Tauri host the native tray owns this surface.
  if (tauriService) {
    tauriService.setTrayActionHandler?.((payload) => {
      switch (payload?.action) {
        case 'apply-profile':
        case 'apply-profile-id':
          void trayApplyActiveProfile({
            backend,
            store,
            profileId: payload.action === 'apply-profile-id' && typeof payload.profileId === 'string'
              ? payload.profileId : null,
            oldIgcl, applyRunner, sysmanPowerLimits,
            onProfileActivated: ({ profileId, deviceKey }) => tauriService.hostOperation(
              'tray-profile-activated', { profileId, deviceKey },
            ),
            getWindow: () => win, getTray: () => null,
          });
          break;
        case 'record-toggle':
          void recordingActionHandler('toggle').catch((error) => console.error(`[tray] recording toggle failed: ${error?.message ?? error}`));
          break;
        case 'replay-toggle':
          void trayReplayActionHandler().catch((error) => console.error(`[tray] Instant Replay toggle failed: ${error?.message ?? error}`));
          break;
        case 'overlay-toggle':
          void trayOverlayActionHandler().catch((error) => console.error(`[tray] overlay toggle failed: ${error?.message ?? error}`));
          break;
        default:
          break;
      }
    });
  } else {
    await setupTray({
      getWindow: () => win,
      backend,
      store,
      oldIgcl,
      applyRunner,
      // M17i: the window path's ONE proxy (constructed above) - the tray
      // "Apply active profile" lands PL2 through the IGCL-free helper too.
      sysmanPowerLimits,
      iconPath: TRAY_ICON_PATH,
      createTrayImpl: uiVerify ? createTrayProbe : createTray,
    });
  }
  markProfileBoot('tray');

  // M4M (F): the boot-apply decision runs BEFORE createWindow - the
  // renderer's boot device-state-get (right after the window loads) reads
  // the POST-apply state, so the sliders/readout show the applied profile
  // on the first paint (the old post-window position made even a successful
  // apply invisible in that launch - the "checked the box, started the app,
  // nothing applied" report). The M4-E setup gate (above) still spawns the
  // first-run elevated logon-task setup; the old gate-green SKIP is REMOVED
  // - the boot-gated in-app apply (applyProfileBoot: applyRunner-less,
  // defaults-restore fallback skipped regardless of errorCode) runs on
  // EVERY window-path launch when ocOnBoot + an active profile are set
  // (installed, portable, and dev alike - the logon task still owns LOGON
  // applies; a logon double-apply with the Run-launched app is idempotent).
  // The failure balloon: the ELEVATED product path (isElevated - the
  // packaged app always is) balloons the honest apply reason via
  // trayBalloonForOutcome; the unelevated dev tree keeps the old
  // admin-approval line. Mock mode records the attempt in the mock
  // boot-apply log. Never crashes - every failure is a logged balloon or a
  // console line.
  const mockBootApplyLog = [];
  const recordBootApply = (profileId, out) => {
    mockBootApplyLog.push({
      profileId,
      applied: out.applied === true,
      reason: out.reason ?? null,
      at: Date.now(),
    });
  };
  // M4N (A.1): the WINDOW-PATH boot apply's OUTCOME record - the renderer's
  // boot fetch reads it ('boot-apply-outcome'). M16: the dashboard OC
  // Status row NO LONGER displays this record - the row derives its
  // stock-state verdict from the LIVE driver read-back (the post-apply
  // state the boot fetch also receives), so this record is kept for the
  // boot fetch contract + the boot-apply ui-verify pins, not for the row's
  // text. Null when no boot apply ran this session. The mock-only
  // mock:run-boot-apply channel does NOT update this record (documented
  // decision: the mid-session probe leaves the OC row as the boot outcome -
  // the record is the window-path apply's own).
  let bootApplyOutcome = null;
  // M4-F (§4 boot resolution): a matching durable key selects its device.
  // Legacy numeric-only settings remain read-only/self-healed to the
  // preferred row, but a disappeared persisted key returns null so the
  // regular boot profile path reaches stale-target refusal rather than
  // silently writing another GPU.
  let bootDeviceId = null;
  try {
    bootDeviceId = await resolveBootDeviceId(backend, store);
  } catch (err) {
    console.log(`[boot] deviceId resolution skipped: ${err.message}`);
  }
  markProfileBoot('device-resolve');
  try {
    const bootSettings = await store.loadSettings();
    const bootProfiles = await store.loadProfiles();
    const activeEntries = activeProfileEntries(bootSettings, bootProfiles);
    // In an elevated Tauri run the native host owns this apply (it sets the
    // flag on the broker process). Skipping here prevents a second, racing
    // apply; mock/unelevated runs keep this broker path.
    //
    // M1: a pending Auto-OC sweep journal must block THIS compatibility boot
    // apply too (the native gate only covers the elevated native owner). Fail
    // closed on an unreadable journal and never delete it - the native
    // recovery owns the file.
    const bootApplyByCompatibility = process.env.ARC_POWER_NATIVE_BOOT_APPLY !== '1'
      && bootSettings.ocOnBoot === true && activeEntries.length > 0;
    const bootAutoOcJournal = bootApplyByCompatibility ? readAutoOcJournal(store.dir) : null;
    if (bootApplyByCompatibility && bootAutoOcJournal
      && (bootAutoOcJournal.state === 'pending' || bootAutoOcJournal.state === 'invalid')) {
      console.log(`[boot] Auto-OC journal ${bootAutoOcJournal.state === 'pending'
        ? 'is pending'
        : `could not be read (${bootAutoOcJournal.error ?? 'unknown error'})`} - skipping the boot profile apply`);
      bootApplyOutcome = {
        ok: false,
        at: Date.now(),
        detail: 'Boot apply blocked: an Auto-OC sweep journal is pending.',
      };
    } else if (bootApplyByCompatibility) {
      // M152: apply every active profile to its own physical adapter. The
      // legacy scalar is only one fallback entry for pre-M152 stores.
      const outcomes = [];
      for (const entry of activeEntries) {
        let out;
        try {
          const applyEntry = () => applyProfileBoot({
            backend,
            store,
            profileId: entry.profileId,
            deviceKey: entry.deviceKey,
            deviceId: bootDeviceId,
            oldIgcl,
            // M17i: the window-path boot apply is an in-process electron+IGCL
            // apply of the acceptance-1 class - the sysman companion delegates
            // to the IGCL-free helper through the window path's proxy (the
            // mock seam in mock mode; null under RID_MOCK_NO_SYSMAN).
            sysmanPowerLimits,
            log: (s) => console.log(s),
          });
          out = await applyEntry();
          if (!mock && typeof sysinfo?.get === 'function') {
            out = await retryBootAfterIdentity({
              outcome: out,
              waitForIdentity: () => waitForStartupIdentity([entry.deviceKey ?? entry.profile?.deviceKey ?? bootSettings.deviceKey]),
              isStillActive: async () => {
                const currentSettings = await store.loadSettings();
                if (currentSettings.ocOnBoot !== true) return false;
                const current = activeProfileEntries(currentSettings, await store.loadProfiles());
                return current.some((item) => item.profileId === entry.profileId && item.deviceKey === entry.deviceKey);
              },
              apply: applyEntry,
            });
          }
        } catch (err) {
          out = { applied: false, reason: `profile apply threw: ${err.message}` };
        }
        outcomes.push({ entry, out });
        if (mock) recordBootApply(entry.profileId, out);
      }
      // M4N (A.1): retain one compact aggregate outcome for the renderer's
      // boot fetch while the mock log records each physical adapter.
      const failed = outcomes.find(({ out }) => out.applied !== true && out.stateMayHaveChanged === true)
        ?? outcomes.find(({ out }) => out.applied !== true);
      const names = outcomes.map(({ entry }) => entry.profile?.name ?? entry.profileId);
      // The reason alone never claims a value: name the voltage state only
      // when the result proves it, or leaves it possible.
      const failedVoltage = failed
        ? voltageNotRestoredClause(failed.out.result?.perControl?.gpuVoltOffsetV)
        : null;
      bootApplyOutcome = {
        ok: !failed,
        at: Date.now(),
        detail: failed
          ? `Profile apply failed: ${failed.out.reason}${failedVoltage ? ` ${failedVoltage}` : ''}`
          : names.length === 1
            ? `Profile '${names[0]}' applied`
            : `Profiles '${names.join("', '")}' applied`,
      };
      // Diagnostic/profile-boot launches exercise the real startup apply path
      // against the host hardware, but they are not user sessions. Do not
      // leak one Windows balloon per active GPU into the desktop while a
      // verification run is measuring boot behavior. Product launches keep
      // the honest administrator-approval warning below.
      const notifyBootApplyFailure = !profileBoot && !headless && !uiVerify && !mock;
      if (notifyBootApplyFailure && trayRef && !trayRef.isDestroyed()) {
        for (const { entry, out } of outcomes) {
          if (out.applied) continue;
          const content = isElevated() || out.stateMayHaveChanged === true
            ? trayBalloonForOutcome(out, entry.profile?.name ?? entry.profileId)
            : 'Profile apply needs administrator approval - the elevated logon apply is not set up.';
          if (content) trayRef.displayBalloon({ title: 'Arc Power', content });
        }
      }
    }
  } catch (err) {
    console.log(`[boot] in-app boot apply skipped: ${err.message}`);
    // M4N (A.1): a THROWN apply records the failure. M16: the OC row's
    // stock-state verdict derives from the driver read-back, never from
    // this record - it is kept for the boot fetch + the verify pins.
    bootApplyOutcome = { ok: false, at: Date.now(), detail: `Profile apply failed: ${err.message}` };
  }
  markProfileBoot('boot-apply-gate');

  const holdMainWindowForSplash = !!startupSplash || (nativeStartupUpdate && shouldPrepareStartupSplash);
  const windowStatePath = path.join(store.dir, 'window-state.json');
  let restoredWindowState = null;
  const shouldPersistWindowState = !mock && !uiVerify && !profileBoot;
  const windowStateStore = shouldPersistWindowState && tauriService
    ? new NativeWindowStateStore({ dir: store.dir, request: (...args) => tauriService.requestNativeStore(...args) })
    : null;
  if (shouldPersistWindowState) {
    try {
      if (windowStateStore) {
        const workAreas = screen.getAllDisplays().map((display) => {
          const area = display?.workArea ?? {};
          return { workArea: { x: area.x, y: area.y, width: area.width, height: area.height } };
        });
        restoredWindowState = await windowStateStore.restore(workAreas);
      } else {
        const saved = JSON.parse(fs.readFileSync(windowStatePath, 'utf8'));
        if (saved) restoredWindowState = restoreWindowState(saved, screen.getAllDisplays());
      }
    } catch { /* missing or malformed state uses the established default size */ }
  }
  const saveWindowState = shouldPersistWindowState ? (stateOrBounds, maximized) => {
    if (windowStateStore) {
      void windowStateStore.saveCurrent(stateOrBounds, maximized).catch(() => {});
      return;
    }
    const temporaryPath = `${windowStatePath}.${process.pid}.tmp`;
    try {
      fs.mkdirSync(store.dir, { recursive: true });
      fs.writeFileSync(temporaryPath, JSON.stringify(stateOrBounds), 'utf8');
      fs.renameSync(temporaryPath, windowStatePath);
    } catch {
      try { fs.rmSync(temporaryPath, { force: true }); } catch { /* best effort cleanup */ }
    }
  } : null;
  // Identity may have settled while boot profiles were being resolved. Finish
  // the last mode restore before renderer IPC can change a device's mode.
  await seedOcMode(backend, store);
  const win = createWindow(
    windowBackground,
    holdMainWindowForSplash ? false : !startMinimizedAtBoot,
    bootWindowTheme,
    restoredWindowState,
    saveWindowState,
  );
  stealthVerifyWindow(win);
  windowForInstance = win;
  // A renderer reload, navigation, crash, or destruction can strand the
  // page-owned lease before its finally/leave hook runs. Clear that lease at
  // the BrowserWindow boundary so a dead renderer cannot keep Ascent warm.
  const releaseRecordingRuntimeOnRendererLifecycle = () => {
    void clearRecordingRuntimeDemand().catch(() => {});
  };
  win.webContents.on('did-start-loading', releaseRecordingRuntimeOnRendererLifecycle);
  win.webContents.on('will-navigate', releaseRecordingRuntimeOnRendererLifecycle);
  win.webContents.on('render-process-gone', releaseRecordingRuntimeOnRendererLifecycle);
  win.webContents.on('destroyed', releaseRecordingRuntimeOnRendererLifecycle);
  if (pendingSecondInstance) {
    pendingSecondInstance = false;
    focusExistingWindow(win);
  }
  markProfileBoot('window');
  if (holdMainWindowForSplash) {
    let revealed = false;
    let revealTimeout = null;
    const revealMainWindow = () => {
      if (revealed) return;
      revealed = true;
      if (revealTimeout) clearTimeout(revealTimeout);
      dismissStartupSplash();
      if (startMinimizedAtBoot || win.isDestroyed()) return;
      try {
        win.show();
        win.focus();
      } catch { /* best effort if the window closed during boot */ }
    };
    win.webContents.on('console-message', (event) => {
      const message = typeof event.message === 'string' ? event.message : '';
      if (message.includes('renderer:boot-complete') || message.includes('[renderer] boot complete')) {
        revealMainWindow();
      }
    });
    win.webContents.on('did-fail-load', revealMainWindow);
    revealTimeout = setTimeout(revealMainWindow, 30000);
  }
  // M17d (Run E): the profile window run exits by itself - after the
  // renderer's boot-complete mark lands, dwell briefly (the trailing main
  // marks - bootBackend/health - run concurrently with the renderer boot)
  // and exit 0. A 60 s fallback keeps a renderer-load failure from hanging
  // the measurement. Mock/ui-verify never auto-exit (their own flows own
  // the session).
  if (profileBoot && !mock && !uiVerify) {
    let exited = false;
    const exitProfileRun = () => {
      if (exited) return;
      exited = true;
      markProfileBoot('profile-exit');
      app.exit(0);
    };
    win.webContents.on('console-message', (event) => {
      const message = typeof event.message === 'string' ? event.message : '';
      if (message.includes('renderer:boot-complete')) setTimeout(exitProfileRun, 1000);
    });
    setTimeout(exitProfileRun, 60000);
  }
  // M4-D2 (§1 close-to-tray FIX): the close handler reads the SYNC settings
  // cache (loadSettingsSync) and calls event.preventDefault() IN THE SAME
  // TICK - the old async loadSettings().then(...) ran preventDefault too
  // late (the window had already closed - the "toggle doesn't
  // work"). The handler is registered in EVERY mode (incl. --ui-verify,
  // plan-review F2): the mock store updates the sync cache correctly, and
  // the REAL close-interception probe needs the handler live. A settings
  // read failure degrades to the normal close (never silently swallows a
  // quit - isQuitting lets the tray Quit through).
  win.on('close', (event) => {
    if (event.defaultPrevented) return;
    if (win.isDestroyed() || isQuitting) return;
    try {
      const settings = store.loadSettingsSync();
      if (settings && settings.closeToTray === true) {
        event.preventDefault();
        win.hide();
      }
    } catch {
      // fall through: normal close
    }
  });
  // M5 (S2): the overlay LIFECYCLE rule - the product path has NO
  // window-all-closed handler (Electron's default quit fires only when
  // EVERY window closes; with the overlay alive, closing the main window
  // with closeToTray OFF would leave the app running headless forever).
  // The main window's closed event destroys the overlay + unregisters the
  // hotkey (the pre-M5 exit behavior is preserved); will-quit closes both
  // (the tray-Quit path already works via app.quit).
  win.on('closed', () => {
    releaseRecordingRuntimeOnRendererLifecycle();
    overlayHandle?.destroy();
    void rtssOverlay?.stop?.();
    unregisterOverlayHotkey();
    recordingStatusPillHandle?.destroy();
    recordingStatusPillHandle = null;
    recordingToastHandle?.destroy();
    recordingToastHandle = null;
    // M23 (Part B): the ADVANCED overlay rides the SAME lifecycle rule - the
    // main window's close destroys the panel + unregisters its hotkey (the
    // panel NEVER keeps the app alive by itself). The handle is NULLED (not
    // just destroyed) - an onAdvancedOverlaySettings reaction in flight at
    // the close instant must not re-create the panel via apply()
    // (step-5 N2: the `if (!advancedOverlayHandle) return` guards make the
    // reaction a no-op after the null).
    advancedOverlayHandle?.destroy();
    advancedOverlayHandle = null;
    unregisterAdvancedOverlayHotkey();
  });

  // --- M5: the software overlay / RTSS telemetry HUD ----------------------
  // The product path can publish the native RTSS HUD or the independent,
  // hook-free Arc Power Overlay renderer. The optional Chromium renderer is
  // created only by its shortcut (and released again when hidden).
  // M7b (fix 5): the hotkey/shortcut NEVER shows the HUD while the master
  // overlayEnabled is OFF.
  let overlayHandle = null;
  let rtssOverlayVisible = true;
  let rtssOverlayHotkeyRegistered = false;
  let recordingStatusPillHandle = null;
  let recordingToastHandle = null;
  let nativeRecordingState = null;
  let overlayHotkeyAccelerator = null;
  const overlayRendererOf = (settings = {}) => normalizeOverlayRenderer(settings.overlayRenderer)
    ?? 'rtss';
  const currentOverlayRenderer = () => {
    try { return overlayRendererOf(store.loadSettingsSync() ?? {}); } catch { return 'rtss'; }
  };
  // The hotkey seam (M6): product path - a REAL globalShortcut registration
  // ('Control+<letter>' - CTRL fixed, only the letter is user-changeable),
  // unregistered on will-quit + re-registered on a letter change. ui-verify
  // injects a COUNTING probe that NEVER registers (a real system hotkey
  // mid-verify would disrupt the session) + a mid-run settable failure fake
  // (the register-failure honesty pin). register() returning false (the
  // accelerator taken by another app) surfaces hotkeyRegistered:false -
  // the Overlay page then shows the honest note (the Show-the-overlay
  // toggle still works; the hotkey does not).
  const overlayHotkeyProbe = { registrations: [], failRegister: false };
  const getRtssOverlayState = () => {
    if (!rtssOverlay) return null;
    try {
      // Opening here is intentional: the Overlay page should report the
      // actual RTSS capability as soon as it asks for live state, rather than
      // waiting for the next telemetry tick to claim an OSD slot.
      rtssOverlay.available?.();
    } catch { /* capability remains unavailable */ }
    return {
      ...rtssOverlay.getState(),
      hotkeyRegistered: rtssOverlayHotkeyRegistered,
    };
  };
  const toggleRtssOverlay = async () => {
    if (!rtssOverlay || currentOverlayRenderer() !== 'rtss') return;
    let current = {};
    try { current = store.loadSettingsSync() ?? {}; } catch { current = {}; }
    // The hotkey and session toggle never override the persisted master. This
    // mirrors the old HUD contract while changing the rendering owner to RTSS.
    if (current.overlayEnabled !== true) return;
    rtssOverlayVisible = !rtssOverlayVisible;
    rtssOverlay.setVisible(rtssOverlayVisible);
  };
  trayOverlayActionHandler = async () => {
    if (currentOverlayRenderer() === 'arcpower') {
      if (overlayHandle) await overlayHandle.toggle();
    } else {
      await toggleRtssOverlay();
    }
  };
  const overlayAcceleratorOf = (value, fallback) => {
    if (value === 'None') return 'None';
    try { return validateOverlayHotkeyLetter(value); } catch { return validateOverlayHotkeyLetter(fallback); }
  };
  const registerOverlayHotkey = (letter) => {
    if (!overlayHandle && !rtssOverlay) return;
    const accel = overlayAcceleratorOf(letter, 'O');
    if (uiVerify) {
      if (accel !== 'None') overlayHotkeyProbe.registrations.push(accel);
      overlayHotkeyProbe.failRegister = overlayHotkeyProbe.failRegister === true;
      if (overlayHandle) overlayHandle.setHotkeyRegistered(accel !== 'None' && !overlayHotkeyProbe.failRegister);
      rtssOverlayHotkeyRegistered = accel !== 'None' && !overlayHotkeyProbe.failRegister;
      return;
    }
    if (useNativeHostShortcuts) {
      overlayHotkeyAccelerator = accel === 'None' ? null : accel;
      rtssOverlayHotkeyRegistered = accel !== 'None';
      if (overlayHandle) overlayHandle.setHotkeyRegistered(accel !== 'None');
      return;
    }
    if (overlayHotkeyAccelerator) {
      try { globalShortcut.unregister(overlayHotkeyAccelerator); } catch { /* best effort */ }
      overlayHotkeyAccelerator = null;
    }
    if (accel === 'None') {
      rtssOverlayHotkeyRegistered = false;
      if (overlayHandle) overlayHandle.setHotkeyRegistered(false);
      return;
    }
    let ok = false;
    try {
      ok = globalShortcut.register(accel, () => {
        if (currentOverlayRenderer() === 'arcpower' && overlayHandle) void overlayHandle.toggle();
        else void toggleRtssOverlay();
      });
    } catch {
      ok = false;
    }
    overlayHotkeyAccelerator = ok ? accel : null;
    rtssOverlayHotkeyRegistered = ok;
    if (overlayHandle) overlayHandle.setHotkeyRegistered(ok);
    if (!ok) {
      console.log(`[overlay] hotkey ${accel} registration failed (taken by another application?)`);
    }
  };
  const unregisterOverlayHotkey = () => {
    if (overlayHotkeyAccelerator) {
      try { globalShortcut.unregister(overlayHotkeyAccelerator); } catch { /* best effort */ }
      overlayHotkeyAccelerator = null;
    }
    rtssOverlayHotkeyRegistered = false;
    overlayHandle?.setHotkeyRegistered(false);
  };
  // The overlay settings reaction (the rebuildTray pattern): re-apply the
  // geometry/visibility from the FRESH store + re-register the hotkey on a
  // letter change. 'overlay:settings' is NOT an ipc-core push - the overlay
  // module sends it DIRECTLY to the overlay window (webContents.send);
  // ipc.js's emit stays telemetry-only (N1).
  const onOverlaySettings = async (patch) => {
    let settings = {};
    try { settings = store.loadSettingsSync() ?? {}; } catch { settings = {}; }
    const renderer = overlayRendererOf(settings);
    const masterChanged = patch
      && typeof patch === 'object'
      && Object.prototype.hasOwnProperty.call(patch, 'overlayEnabled');
    const rendererChanged = patch
      && typeof patch === 'object'
      && Object.prototype.hasOwnProperty.call(patch, 'overlayRenderer');
    const electronSelected = renderer === 'arcpower' || uiVerify;
    if (overlayHandle && electronSelected) {
      applyOverlaySettings({ preserveVisibility: !masterChanged && !rendererChanged });
      // The software HUD is an optional Chromium renderer.  Release it when
      // it is disabled so switching back to RTSS, or simply turning the HUD
      // off, immediately gives the memory back to Windows.  ui-verify keeps
      // its real sibling window alive because the verifier exercises the
      // disable/re-enable lifecycle in one session.
      if (!uiVerify && !(renderer === 'arcpower' && settings.overlayEnabled === true)) {
        overlayHandle.destroy();
      }
    } else if (overlayHandle && (rendererChanged || masterChanged)) {
      // Keep the inactive renderer out of the way while the selected
      // provider owns visibility, then release its Chromium window in the
      // product path so the inactive provider cannot retain its RAM.
      overlayHandle.apply({
        enabled: false,
        renderer: 'rtss',
        position: settings.overlayPosition,
        scale: settings.overlayScale,
        color: settings.overlayColor,
        labelColor: settings.overlayLabelColor ?? settings.overlayColor,
        valueColor: settings.overlayValueColor ?? settings.overlayColor,
        temperatureUnit: settings.overlayTemperatureUnit,
        stats: settings.overlayStats,
        deviceKeys: settings.overlayDeviceKeys,
        overlayChipNames: settings.overlayChipNames === true,
        overlayPollMs: settings.overlayPollMs,
        theme: 'classic',
      }, { preserveVisibility: false });
      if (!uiVerify) overlayHandle.destroy();
    }
    if (patch && typeof patch.overlayHotkeyLetter === 'string') {
      registerOverlayHotkey(patch.overlayHotkeyLetter);
    }
    if (rtssOverlay) {
      rtssOverlay.updateSettings({
        enabled: settings.overlayEnabled === true && renderer === 'rtss',
        position: settings.overlayPosition,
        scale: settings.overlayScale,
        color: settings.overlayColor,
        labelColor: settings.overlayLabelColor ?? settings.overlayColor,
        valueColor: settings.overlayValueColor ?? settings.overlayColor,
        temperatureUnit: settings.overlayTemperatureUnit,
        // Keep stale profile values from reviving the removed Arc/background
        // RTSS variants. The publisher itself enforces this too.
        theme: 'classic',
        stats: settings.overlayStats,
        monitoredDeviceKeys: settings.overlayDeviceKeys,
        overlayBgEnabled: false,
        overlayBgColor: '#000000',
        overlayBgOpacity: 0.5,
        overlayChipNames: settings.overlayChipNames === true,
        pollMs: settings.overlayPollMs,
        rows: activeOverlayRows,
      });
      void rtssProfile?.apply({ enabled: settings.overlayEnabled === true && renderer === 'rtss' });
      if (masterChanged || rendererChanged) rtssOverlayVisible = settings.overlayEnabled === true;
      rtssOverlay.setVisible(settings.overlayEnabled === true && renderer === 'rtss' && rtssOverlayVisible);
    }
    // M143: a status-pill preference change applies independently of the HUD
    // master toggle; the pill is a separate desktop-level overlay surface.
    applyRecordingStatusPillSettings();
  };
  // Layout v2: the selected layout's rows for the software-HUD push. The
  // Tauri-native push owns this in normal runs; the Electron/sync store is
  // the standalone/mock owner. A promise-returning store (the native
  // adapter) leaves it null so the HUD keeps its flat stack.
  let activeOverlayRows = null;
  const readActiveOverlayRows = () => {
    try {
      const doc = overlayLayoutStore?.load?.();
      if (!doc || typeof doc.then === 'function') return null;
      const layout = Array.isArray(doc.layouts)
        ? doc.layouts.find((item) => item.id === doc.activeId) ?? doc.layouts[0]
        : null;
      return Array.isArray(layout?.rows) ? layout.rows : null;
    } catch {
      return null;
    }
  };
  const applyOverlaySettings = ({ preserveVisibility = false } = {}) => {
    if (!overlayHandle) return;
    // The first call can precede the explicit boot read below.
    if (activeOverlayRows === null) activeOverlayRows = readActiveOverlayRows();
    let settings = {};
    try {
      settings = store.loadSettingsSync() ?? {};
    } catch {
      settings = {};
    }
    overlayHandle.apply({
      enabled: settings.overlayEnabled === true,
      renderer: overlayRendererOf(settings),
      softwareRenderer: uiVerify,
      position: OVERLAY_POSITIONS.includes(settings.overlayPosition) ? settings.overlayPosition : 'top-left',
      scale: clampOverlayScale(settings.overlayScale),
      hotkeyLetter: settings.overlayHotkeyLetter === 'None' ? 'None' : typeof settings.overlayHotkeyLetter === 'string'
        && (/^[A-Za-z]$/.test(settings.overlayHotkeyLetter) || /^(?:Control|Alt|Shift)(?:\+(?:Control|Alt|Shift)){0,2}\+(?:[A-Za-z0-9]|F(?:[1-9]|1[0-9]|2[0-4]))$/.test(settings.overlayHotkeyLetter))
        ? settings.overlayHotkeyLetter
        : 'O',
      // M6: the text color + the enabled stats ride the same envelope -
      // the renderer applies them via CSSOM on the push (a color/stats
      // change must re-render the HUD immediately). Garbage degrades to
      // the stock white + the full set - the overlay.js normalize is the
      // final gate.
      color: typeof settings.overlayColor === 'string' && /^#[0-9a-fA-F]{6}$/.test(settings.overlayColor)
        ? settings.overlayColor
        : '#ffffff',
      labelColor: settings.overlayLabelColor ?? settings.overlayColor,
      valueColor: settings.overlayValueColor ?? settings.overlayColor,
      temperatureUnit: settings.overlayTemperatureUnit,
      stats: Array.isArray(settings.overlayStats) ? settings.overlayStats : undefined,
      // M35: the selected overlay GPU identities ride the same settings
      // envelope so the renderer can restart only the requested telemetry
      // lanes without changing the main window's device selection.
      deviceKeys: Array.isArray(settings.overlayDeviceKeys)
        ? settings.overlayDeviceKeys
        : null,
      // M7b (fix 4, plan-review F2): the background box - the three fields
      // MUST be forwarded here or payload() always pushes the defaults and
      // the box never appears (a required-but-insufficient owner set would
      // silently ship a dead feature). The overlay.js normalize is the
      // final gate for garbage.
      overlayBgEnabled: settings.overlayBgEnabled === true,
      overlayBgColor: typeof settings.overlayBgColor === 'string'
        && /^#[0-9a-fA-F]{6}$/.test(settings.overlayBgColor)
        ? settings.overlayBgColor
        : '#000000',
      overlayBgOpacity: typeof settings.overlayBgOpacity === 'number'
        && Number.isFinite(settings.overlayBgOpacity)
        ? Math.min(1, Math.max(0, settings.overlayBgOpacity))
        : 0.5,
      // M17b: the chip-name row labels - forwarded like the background box
      // (a required-but-insufficient owner set would silently ship a dead
      // feature; the overlay.js normalize is the final gate for garbage).
      overlayChipNames: settings.overlayChipNames === true,
      // M17e: the overlay polling-rate - forwarded like the rest (the
      // payload carries it so the ui-verify pins + the overlay renderer
      // know the cadence; ipc-core's startTelemetry + the live restart are
      // the cadence owners; garbage degrades to the 600 ms default - M17g:
      // the stock polling rate is 600 ms).
      overlayPollMs: typeof settings.overlayPollMs === 'number'
        && Number.isFinite(settings.overlayPollMs)
        ? Math.min(2000, Math.max(100, Math.round(settings.overlayPollMs)))
        : TELEMETRY_POLL_MS_DEFAULT,
      // Layout v2: the selected layout's rows (null keeps the flat stack).
      rows: activeOverlayRows,
      // M24: the overlay THEME - forwarded like the rest (the payload
      // shortens to 'theme'; classic is the stock theme. A stored 'arc' is
      // ignored at read time; the push always carries classic.
      theme: 'classic',
    }, { preserveVisibility });
  };
  if (!uiVerify
    || process.env.RID_MOCK_OVERLAY === '1'
    || process.env.RID_MOCK_DUPLICATE_PNP_OVERLAY === '1') {
    overlayHandle = createOverlayWindow({
      ...(tauriService ? { createWindow: options => tauriService.createAuxWindow('overlay', options) } : {}),
      // The CURRENT persisted settings - the sync cache (the same cache the
      // close handler reads; a read failure degrades to the defaults).
      getOverlaySettings: () => {
        try {
          return store.loadSettingsSync() ?? {};
        } catch {
          return {};
        }
      },
      // Keep the optional software HUD out of the product process tree until
      // its shortcut is actually pressed. The handle still owns settings,
      // hotkey state, and the first-use build.
      deferBuild: !uiVerify,
    });
    // M23: the harness must not flash the HUD overlay on the user's screen.
    if (uiVerify) stealthVerifyWindow(overlayHandle.getWindow?.() ?? null);
    activeOverlayRows = readActiveOverlayRows();
    applyOverlaySettings();
    // Boot the hotkey with the persisted letter (default 'O').
    let bootLetter = 'O';
    try {
      const s = store.loadSettingsSync() ?? {};
      bootLetter = overlayAcceleratorOf(s.overlayHotkeyLetter, 'O');
    } catch { /* default O */ }
    registerOverlayHotkey(bootLetter);
  } else if (rtssOverlay) {
    let bootLetter = 'O';
    try {
      const s = store.loadSettingsSync() ?? {};
      bootLetter = overlayAcceleratorOf(s.overlayHotkeyLetter, 'O');
    } catch { /* default O */ }
    registerOverlayHotkey(bootLetter);
  }

  // M143: the recording status pill is a separate, click-through desktop
  // overlay. Product builds keep its Chromium window absent until recording
  // or Instant Replay is active; ui-verify keeps the eager sibling window and
  // immediately stealths it so verification cannot flash the desktop.
  // Normal Tauri startup waits for the native host's ownership signal before
  // suppressing this Electron-compatible lifecycle. Mock Tauri and standalone
  // Electron keep the existing implementation.
  const nativeRecordingStatusPillPath = Boolean(tauriService && !mock);
  let nativeRecordingStatusPillOwnerReady = false;
  if (nativeRecordingStatusPillPath) {
    nativeRecordingStatusPillOwnerReady = await tauriService.waitForRecordingStatusPillOwner();
    if (!nativeRecordingStatusPillOwnerReady) {
      console.log('[recording-pill] native ownership unavailable or unconfirmed; continuing without a compatibility pill');
    }
  }
  // Normal Tauri never starts a second owner if its one-shot confirmation is
  // delayed or lost. A late native confirmation can still receive settings.
  const shouldCreateRecordingStatusPill = nativeRecordingStatusPillPath
    ? false
    : uiVerify ? process.env.RID_MOCK_OVERLAY === '1' : true;
  const applyRecordingStatusPillSettings = () => {
    let settings = {};
    try { settings = store.loadSettingsSync() ?? {}; } catch { settings = {}; }
    const enabled = settings.overlayRecordingPill === true;
    if (nativeRecordingStatusPillPath && nativeRecordingStatusPillOwnerReady) {
      void tauriService.hostOperation('recording-pill-settings', { enabled })
        .catch((error) => console.log(`[recording-pill] native settings update skipped: ${error?.message ?? String(error)}`));
      return;
    }
    if (nativeRecordingStatusPillPath) return;
    recordingStatusPillHandle?.apply(enabled);
  };
  if (shouldCreateRecordingStatusPill) {
    recordingStatusPillHandle = createRecordingStatusPillWindow({
      ...(tauriService ? { createWindow: options => tauriService.createAuxWindow('recording-status-pill', options) } : {}),
      getAnchorWindow: () => win,
      getRecordingState: () => nativeRecordingState ?? recordingEngine.getState(),
      deferBuild: !uiVerify,
    });
    // M145: keep the verifier's sibling window available even though the
    // product default is OFF; the hidden window lets the harness prove the
    // opt-in transition without showing anything to the user.
    if (uiVerify) {
      recordingStatusPillHandle.apply(true);
      stealthVerifyWindow(recordingStatusPillHandle.getWindow?.() ?? null);
    }
  }
  if (nativeRecordingStatusPillPath) {
    tauriService.setRecordingStatusPillOwnerHandler(() => {
      nativeRecordingStatusPillOwnerReady = true;
      applyRecordingStatusPillSettings();
    });
  }
  applyRecordingStatusPillSettings();

  // Recording notifications are a separate, non-interactive desktop layer.
  // They are deliberately independent from the telemetry HUD: disabling or
  // hiding the HUD must never hide a recording/clip result notification.
  // The handle is not created in ui-verify so verification runs stay silent.
  const nativeRecordingToast = process.env.ARC_POWER_NATIVE_RECORDING_TOAST === '1';
  if (!uiVerify && !nativeRecordingToast) {
    recordingToastHandle = createRecordingToastWindow({
      ...(tauriService ? { createWindow: options => tauriService.createAuxWindow('recording-toast', options) } : {}),
      getAnchorWindow: () => win,
    });
  }

  app.on('will-quit', () => {
    overlayHandle?.destroy();
    void rtssOverlay?.stop?.();
    unregisterOverlayHotkey();
    recordingStatusPillHandle?.destroy();
    recordingStatusPillHandle = null;
    recordingToastHandle?.destroy();
    recordingToastHandle = null;
  });

  // --- M23 (Part B): the ADVANCED overlay (the AMD-Adrenaline-style        ---
  // interactive side panel - CONTROL + <letter>, stock P). Created lazily
  // only when enabled (or when the overlay verification variant requests it)
  // so a disabled feature does not keep a hidden Chromium renderer alive.
  // NEVER in headless/boot-apply/apply-profile (they return earlier);
  // ui-verify creates it only under RID_MOCK_ADV_OVERLAY=1 (the variant's
  // real-window pins). M7b (fix-5 semantics): the hotkey/shortcut NEVER
  // shows the panel while the master advancedOverlayEnabled is OFF - the
  // gate lives in advanced-overlay.js toggle().
  let advancedOverlayHandle = null;
  let advancedOverlayHotkeyAccelerator = null;
  // The SECOND hotkey seam (the registerOverlayHotkey mirror): product path -
  // a REAL globalShortcut registration ('Control+<letter>' - CTRL fixed,
  // only the letter is user-changeable), unregistered on will-quit + window
  // closed + a letter change. ui-verify injects a COUNTING probe that NEVER
  // registers (a real system hotkey mid-verify would disrupt the session) +
  // a mid-run settable failure fake (the register-failure honesty pin).
  // register() returning false (the accelerator taken by another app / the
  // COLLIDING HUD letter - the renderer refuses the same-letter save with a
  // toast, but the seam still handles a failed register honestly) surfaces
  // hotkeyRegistered:false - the Overlay view then shows the honest note.
  const advancedOverlayHotkeyProbe = { registrations: [], failRegister: false };
  const registerAdvancedOverlayHotkey = (letter) => {
    if (!advancedOverlayHandle) return;
    const accel = overlayAcceleratorOf(letter, 'P');
    if (uiVerify) {
      if (accel !== 'None') advancedOverlayHotkeyProbe.registrations.push(accel);
      advancedOverlayHandle.setHotkeyRegistered(accel !== 'None' && !advancedOverlayHotkeyProbe.failRegister);
      return;
    }
    if (useNativeHostShortcuts) {
      advancedOverlayHotkeyAccelerator = accel === 'None' ? null : accel;
      advancedOverlayHandle.setHotkeyRegistered(accel !== 'None');
      return;
    }
    if (advancedOverlayHotkeyAccelerator) {
      try { globalShortcut.unregister(advancedOverlayHotkeyAccelerator); } catch { /* best effort */ }
      advancedOverlayHotkeyAccelerator = null;
    }
    if (accel === 'None') {
      advancedOverlayHandle.setHotkeyRegistered(false);
      return;
    }
    let ok = false;
    try {
      ok = globalShortcut.register(accel, () => { void advancedOverlayHandle.toggle(); });
    } catch {
      ok = false;
    }
    advancedOverlayHotkeyAccelerator = ok ? accel : null;
    advancedOverlayHandle.setHotkeyRegistered(ok);
    if (!ok) {
      console.log(`[advanced-overlay] hotkey ${accel} registration failed (taken by another application?)`);
    }
  };
  const unregisterAdvancedOverlayHotkey = () => {
    if (advancedOverlayHotkeyAccelerator) {
      try { globalShortcut.unregister(advancedOverlayHotkeyAccelerator); } catch { /* best effort */ }
      advancedOverlayHotkeyAccelerator = null;
    }
    advancedOverlayHandle?.setHotkeyRegistered(false);
  };
  const applyAdvancedOverlaySettings = ({ preserveVisibility = false } = {}) => {
    if (!advancedOverlayHandle) return;
    let settings = {};
    try {
      settings = store.loadSettingsSync() ?? {};
    } catch {
      settings = {};
    }
    advancedOverlayHandle.apply({
      enabled: settings.advancedOverlayEnabled === true,
      position: settings.advancedOverlayPosition === 'left' || settings.advancedOverlayPosition === 'right'
        ? settings.advancedOverlayPosition
        : 'right',
      hotkeyLetter: overlayAcceleratorOf(settings.advancedOverlayHotkeyLetter, 'P'),
      theme: normalizeTheme(settings.theme),
      stats: Array.isArray(settings.overlayStats) ? settings.overlayStats : OVERLAY_STATS_DEFAULT,
    }, { preserveVisibility });
  };

  const createAdvancedOverlay = () => {
    if (advancedOverlayHandle) return advancedOverlayHandle;
    advancedOverlayHandle = createAdvancedOverlayWindow({
      ...(tauriService ? { createWindow: options => tauriService.createAuxWindow('advanced-overlay', options) } : {}),
      // The CURRENT persisted settings - the sync cache (like the HUD).
      getOverlaySettings: () => {
        try {
          return store.loadSettingsSync() ?? {};
        } catch {
          return {};
        }
      },
      // The product shortcut owns the advanced panel's Chromium lifetime.
      // ui-verify keeps the eager build so its existing window contract stays
      // deterministic for the harness.
      deferBuild: !uiVerify,
    });
    // M23: the harness must not flash the advanced panel on the user's screen.
    stealthVerifyWindow(advancedOverlayHandle.getWindow?.() ?? null);
    applyAdvancedOverlaySettings();

    // Boot the hotkey with the persisted letter (default 'P').
    let bootLetter = 'P';
    try {
      const s = store.loadSettingsSync() ?? {};
      bootLetter = overlayAcceleratorOf(s.advancedOverlayHotkeyLetter, 'P');
    } catch { /* default P */ }
    // M23 (step-5 N1): reconcile collisions between both persisted overlay
    // accelerators, including legacy single-letter Control+letter values.
    // Same-app
    // register REPLACES and returns true, so one hotkey dies silently with
    // hotkeyRegistered still true on both cards. At BOOT and on a later
    // re-enable, skip the advanced registration and surface the honest state.
    let hudBootAccelerator = overlayAcceleratorOf('O', 'O');
    try {
      const s = store.loadSettingsSync() ?? {};
      hudBootAccelerator = overlayAcceleratorOf(s.overlayHotkeyLetter, 'O');
    } catch { /* default O */ }
    if (overlayAcceleratorOf(bootLetter, 'P') !== 'None'
      && hudBootAccelerator !== 'None'
      && overlayHotkeysCollide(overlayAcceleratorOf(bootLetter, 'P'), hudBootAccelerator)) {
      console.log(`[advanced-overlay] boot hotkey ${overlayAcceleratorOf(bootLetter, 'P')} collides with the HUD hotkey - the advanced registration is SKIPPED (the honest note shows; the user picks another shortcut)`);
      advancedOverlayHandle.setHotkeyRegistered(false);
    } else {
      registerAdvancedOverlayHotkey(bootLetter);
    }
    return advancedOverlayHandle;
  };

  // The advanced-overlay settings reaction (the onOverlaySettings pattern):
  // create the handle with the master switch, re-apply geometry from the
  // FRESH store, and re-register the hotkey on a letter change. In product
  // mode the handle can remain lightweight while its Chromium panel is
  // demand-built and released by the shortcut/close lifecycle.
  // 'advanced-overlay:settings' is NOT an ipc-core push - the advanced-overlay
  // module sends it DIRECTLY to the panel window (webContents.send).
  const onAdvancedOverlaySettings = async (patch) => {
    const masterChanged = patch
      && typeof patch === 'object'
      && Object.prototype.hasOwnProperty.call(patch, 'advancedOverlayEnabled');
    const enabled = masterChanged
      ? patch.advancedOverlayEnabled === true
      : (() => {
          try { return store.loadSettingsSync()?.advancedOverlayEnabled === true; } catch { return false; }
        })();
    if (enabled && !advancedOverlayHandle) createAdvancedOverlay();
    if (!advancedOverlayHandle) return;
    applyAdvancedOverlaySettings({ preserveVisibility: !masterChanged });
    if (patch && typeof patch.advancedOverlayHotkeyLetter === 'string') {
      registerAdvancedOverlayHotkey(patch.advancedOverlayHotkeyLetter);
    } else if (masterChanged && enabled) {
      let letter = 'P';
      try {
        const s = store.loadSettingsSync() ?? {};
        letter = overlayAcceleratorOf(s.advancedOverlayHotkeyLetter, 'P');
      } catch { /* default P */ }
      registerAdvancedOverlayHotkey(letter);
    }
    if (masterChanged && !enabled) {
      unregisterAdvancedOverlayHotkey();
      // The panel module hides and releases its renderer in product mode;
      // destroy explicitly as well so disabling the master switch always
      // returns the memory even if no panel was visible at the time.
      if (!uiVerify) advancedOverlayHandle.destroy();
    }
  };
  // The dedicated panel-close op (the 'advanced-overlay:close' channel's
  // handler): a SESSION hide - the panel's own close button never closes the
  // main window and never touches the persisted master.
  const advancedOverlayClose = async () => {
    if (advancedOverlayHandle) await advancedOverlayHandle.closePanel();
  };
  let advancedSettingsAtBoot = {};
  try { advancedSettingsAtBoot = store.loadSettingsSync() ?? {}; } catch { /* defaults */ }
  if (uiVerify
    ? process.env.RID_MOCK_ADV_OVERLAY === '1'
    : advancedSettingsAtBoot.advancedOverlayEnabled === true) {
    createAdvancedOverlay();
  }
  app.on('will-quit', () => {
    unregisterAdvancedOverlayHotkey();
    advancedOverlayHandle?.destroy();
    advancedOverlayHandle = null;
  });
  // M99: the Recording shortcuts are owned by main and are reconciled after
  // every settings save. They never compete silently with the two existing
  // Control+letter overlay shortcuts.
  let postprocessScaleHotkeyAccelerator = null;
  let postprocessScaleHotkeyRegistered = false;
  let postprocessScaleHotkeyReason = null;
  let resolvePostprocessScaleHotkeyStartup;
  const postprocessScaleHotkeyStartupReady = new Promise((resolve) => {
    resolvePostprocessScaleHotkeyStartup = resolve;
  });
  const recordingHotkeys = createRecordingHotkeys({
    shortcut: uiVerify || (tauriService && !mock) ? { register: () => false, unregister: () => {} } : globalShortcut,
    getSettings: () => recordingStore.settings(),
    reserved: () => [overlayHotkeyAccelerator, advancedOverlayHotkeyAccelerator, postprocessScaleHotkeyAccelerator],
    onAction: (action) => recordingActionHandler(action),
  });
  app.on('will-quit', () => recordingHotkeys.unregister());
  const registerPostprocessScaleHotkey = async () => {
    if (postprocessScaleHotkeyAccelerator) {
      try { globalShortcut.unregister(postprocessScaleHotkeyAccelerator); } catch { /* best effort */ }
      postprocessScaleHotkeyAccelerator = null;
    }
    let settings = {};
    try { settings = store.loadSettingsSync() ?? {}; } catch { /* validated default below */ }
    let accelerator;
    try { accelerator = validatePostprocessScaleHotkey(settings.postprocessScaleHotkey ?? 'Alt+F10'); }
    catch (error) {
      postprocessScaleHotkeyRegistered = false;
      postprocessScaleHotkeyReason = error.message;
      return { registered: false, reason: postprocessScaleHotkeyReason };
    }
    const conflicts = [overlayHotkeyAccelerator, advancedOverlayHotkeyAccelerator,
      ...Object.values(recordingHotkeys.getState().registered ?? {})].filter(Boolean);
    if (conflicts.includes(accelerator)) {
      postprocessScaleHotkeyRegistered = false;
      postprocessScaleHotkeyReason = `Scale hotkey ${accelerator} conflicts with another Arc Power shortcut.`;
      console.log(`[postprocess] ${postprocessScaleHotkeyReason}`);
      return { registered: false, reason: postprocessScaleHotkeyReason };
    }
    if (useNativeHostShortcuts) {
      postprocessScaleHotkeyAccelerator = accelerator;
      postprocessScaleHotkeyRegistered = true;
      postprocessScaleHotkeyReason = null;
      resolvePostprocessScaleHotkeyStartup?.();
      return { registered: true };
    }
    if (uiVerify) {
      postprocessScaleHotkeyRegistered = false;
      postprocessScaleHotkeyReason = 'Global shortcut registration is disabled in UI verification mode.';
      return { registered: false, reason: postprocessScaleHotkeyReason };
    }
    let ok = false;
    try {
      ok = globalShortcut.register(accelerator, () => {
        void postprocessSharpening.toggleScaleFromHotkey().catch((error) => {
          postprocessScaleHotkeyReason = error.message;
          console.log(`[postprocess] Scale shortcut failed: ${error.message}`);
        });
      });
    } catch (error) {
      postprocessScaleHotkeyReason = error.message;
    }
    postprocessScaleHotkeyAccelerator = ok ? accelerator : null;
    postprocessScaleHotkeyRegistered = ok;
    postprocessScaleHotkeyReason = ok ? null : postprocessScaleHotkeyReason ?? `Could not register ${accelerator}; another application may use it.`;
    if (!ok) console.log(`[postprocess] hotkey ${accelerator} registration failed (taken by another application?)`);
    await recordingHotkeys.register();
    return { registered: postprocessScaleHotkeyRegistered, reason: postprocessScaleHotkeyReason };
  };
  const getPostprocessScaleHotkeyState = async () => {
    // registerIpc is exposed before boot awaits the globalShortcut attempt.
    // A fast renderer may ask during that gap; wait for the real first result
    // so it doesn't cache the initial false value as an unavailable shortcut.
    await postprocessScaleHotkeyStartupReady;
    return {
      registered: postprocessScaleHotkeyRegistered,
      reason: postprocessScaleHotkeyReason,
    };
  };
  app.on('will-quit', () => {
    if (postprocessScaleHotkeyAccelerator) {
      try { globalShortcut.unregister(postprocessScaleHotkeyAccelerator); } catch { /* best effort */ }
      postprocessScaleHotkeyAccelerator = null;
    }
  });
  // M4J (G): the OLD post-window start-minimized block (minimize-to-taskbar
  // after ready-to-show) is REMOVED - the window is created show:false when
  // the pre-create settings read says startMinimized (see createWindow
  // above), and the tray toggle's hidden->show branch restores it. A
  // hidden tray-only window has NO taskbar entry and NO minimize race.
  // M2D: the mock-featureset IPC surface exists ONLY in mock mode - real
  // mode has no such channel (the renderer's dropdown never renders either).
  // M4-D2: mock mode ALSO records every boot-apply attempt in a session
  // mock apply log + exposes the REAL boot-apply flow as a mock-only
  // channel (mock:run-boot-apply) - ui-verify proves the flow: the log
  // records the active profile with no refusal. (mockBootApplyLog +
  // recordBootApply live ABOVE the window-path apply block - the moved
  // block calls recordBootApply and the defs must precede it.)
  const runMockBootApply = async () => {
    let settings;
    try {
      settings = await store.loadSettings();
    } catch (err) {
      return { applied: false, reason: `settings read failed: ${err.message}`, log: mockBootApplyLog.slice() };
    }
    let activeEntries = [];
    try {
      activeEntries = activeProfileEntries(settings, await store.loadProfiles());
    } catch {
      activeEntries = [];
    }
    if (settings.ocOnBoot !== true || activeEntries.length === 0) {
      return { applied: false, reason: 'Start-at-boot is disabled or no active profile', log: mockBootApplyLog.slice() };
    }
    // The REAL boot-apply code path: boot-gated, applyRunner-less
    // (in-process only), defaults-restore skipped regardless of errorCode.
    // M4-F (S2): targets the persisted/selected device (the run-2 pin
    // "boot apply targets the selected device" asserts the OTHER device is
    // untouched through this resolution).
    let mockBootDeviceId = null;
    try {
      mockBootDeviceId = await resolveApplyDeviceId(backend, store, null);
    } catch (err) {
      console.log(`[mock-boot-apply] deviceId resolution skipped: ${err.message}`);
    }
    const outcomes = [];
    for (const entry of activeEntries) {
      let out;
      try {
        out = await applyProfileBoot({
          backend,
          store,
          profileId: entry.profileId,
          deviceKey: entry.deviceKey,
          deviceId: mockBootDeviceId,
          oldIgcl,
          sysmanPowerLimits,
          log: (s) => console.log(`[mock-boot-apply] ${s}`),
        });
      } catch (err) {
        out = { applied: false, reason: `profile apply threw: ${err.message}` };
      }
      outcomes.push(out);
      recordBootApply(entry.profileId, out);
    }
    const failed = outcomes.find((out) => out.applied !== true);
    return {
      ...(failed ?? outcomes[0]),
      applied: !failed,
      reason: failed?.reason ?? null,
      results: outcomes,
      log: mockBootApplyLog.slice(),
    };
  };
  const mockCtl = mock
    ? {
        listFeaturesets: () => backend.listFeaturesets(),
        setFeatureset: async (id) => {
          // M30: the proxy fallback invokes the raw MockBackend with its
          // receiver, so this first response keeps the feature metadata and
          // health while the device payload is normalized below.
          const response = await backend.setFeatureset(id);
          const unifiedDevices = await backend.listDevices();
          if (!Array.isArray(unifiedDevices) || unifiedDevices.length === 0) {
            return response;
          }

          // The raw mock and the unified inventory normalize PCI ids
          // differently (zero-padded vs canonical). Keep the durable-key
          // match first, then bridge the response's raw session id to the
          // unified backendId before falling back to the first writable row.
          const responseActive = Array.isArray(response?.devices)
            ? response.devices.find((device) => device.deviceKey === response?.activeDeviceKey)
            : null;
          const active = unifiedDevices.find((device) => device.deviceKey === response?.activeDeviceKey)
            ?? (Number.isInteger(responseActive?.id)
              ? unifiedDevices.find((device) => device.backendId === responseActive.id)
              : null)
            ?? unifiedDevices.find((device) => device.synthetic !== true
              && device.backendKind !== 'os'
              && Number.isInteger(device.backendId))
              ?? unifiedDevices[0];
          const devices = unifiedDevices.filter((device) => !device.synthetic || device.deviceKey === active.deviceKey);

          return {
            ...response,
            devices,
            activeDeviceKey: active.deviceKey,
            caps: await backend.getCapabilities(active.id),
            state: await backend.getCurrentSettings(active.id),
          };
        },
        runBootApply: runMockBootApply,
        bootApplyLog: async () => mockBootApplyLog.slice(),
      }
    : null;
  // Native RTSS is the preferred FPS/frametime source in the product path.
  // It reads the target game's RTSSSharedMemoryV2 entry lazily on the first
  // fps-poll and retargets by foreground PID. The separate rtssOverlay
  // publisher owns the Arc telemetry OSD slot; this lane remains read-only.
  // Mock/ui-verify mode keeps the deterministic inline fixture and never
  // opens the mapping. If RTSS is absent or a game is not hooked, ipc-core
  // falls back to the DXGI desktop-presentation provider honestly.
  if (!mock) {
    fpsLane = createRtssFpsLane({
      resolveForegroundPid: async () => await foregroundApi.detectPid(),
      isOwnPid: async (pid) => {
        const own = new Set([process.pid]);
        for (const w of [win, overlayHandle?.getWindow?.(), advancedOverlayHandle?.getWindow?.()]) {
          if (w && !w.isDestroyed()) {
            try { own.add(w.webContents.getOSProcessId()); } catch { /* best effort */ }
          }
        }
        return own.has(pid);
      },
    });
  }
  // Whitelisted IPC + telemetry ownership; the renderer drives everything.
  // --ui-verify never creates a tray, so rebuildTray guards the null ref.
  let trayRebuilds = 0;
  // M4-D: the injected window ops for the integrated title bar. The product
  // path performs the real BrowserWindow ops; --ui-verify mode injects
  // COUNTING probes instead (performing minimize/close mid-verify would
  // disrupt the assertions) - run 2 pins the title-bar buttons through
  // getWindowOpCounts.
  let windowOpCounts = { minimize: 0, maximizeToggle: 0, close: 0 };
  const windowOps = uiVerify
    ? {
        minimize: async () => { windowOpCounts.minimize += 1; },
        maximizeToggle: async () => { windowOpCounts.maximizeToggle += 1; },
        close: async () => { windowOpCounts.close += 1; },
      }
    : {
        minimize: async () => { if (!win.isDestroyed()) win.minimize(); },
        maximizeToggle: async () => {
          if (win.isDestroyed()) return;
          if (win.isMaximized()) win.unmaximize();
          else win.maximize();
        },
        close: async () => { if (!win.isDestroyed()) win.close(); },
      };
  // M52: product restarts relaunch with a one-shot reset flag; ui-verify
  // counts the request and deliberately remains alive for the next pin.
  let appClearCacheRestarts = 0;
  const intelDriverUpdateService = createIntelDriverUpdateService();
  const intelDriverDownloadService = createIntelDriverDownloadService({
    appDataPath: app.getPath('appData'),
    appApi: app,
    intelDriverUpdateService,
  });
  const awaitMaintenanceStep = async (label, operation, timeoutMs = 15_000) => {
    let timer;
    try {
      return await Promise.race([
        Promise.resolve().then(operation),
        new Promise((_, reject) => { timer = setTimeout(() => reject(new Error(`${label} did not finish within ${timeoutMs} ms`)), timeoutMs); }),
      ]);
    } finally { clearTimeout(timer); }
  };
  if (tauriService && !mock) {
    // The native clear-cache restart waits for this acknowledgement before it
    // gates bridge calls or quiesces native services. Match the old broker
    // maintenance ordering: settle startup registration repair, the boot gate
    // check, and any resulting task setup before declaring startup drained.
    void (async () => {
      try {
        await startupRegistrationRepair;
        await bootGateCheck;
        await bootSetupOperation;
        await tauriService.hostOperation('maintenance-drained');
      } catch (error) {
        console.error(`[maintenance] startup drain coordination failed: ${error?.message ?? String(error)}`);
      }
    })();
  }
  const maintenanceAndRestart = async (action, { waitForPendingRequests = async () => {} } = {}) => {
    if (!['clear-cache', 'reset', 'reset-with-drivers'].includes(action)) throw new Error('maintenance action is invalid');
    if (uiVerify) {
      appClearCacheRestarts += 1;
      return { ok: true, restarting: false };
    }
    if (maintenanceRestartPending) return { ok: false, restarting: false };
    maintenanceRestartPending = true;
    let teardownStarted = false;
    try {
      // Stop a partial Intel download first, then drain all previously
      // accepted IPC work before stopping the recording/native services.
      await awaitMaintenanceStep('driver downloads', () => intelDriverDownloadService.quiesce({ timeoutMs: 10_000 }), 12_000);
      await awaitMaintenanceStep('existing Arc Power requests', waitForPendingRequests, 16_000);
      // Elevated registration operations cannot be cancelled by a JS timer.
      // Keep maintenance gated until UAC settles so a late create/delete
      // cannot mutate registrations after a failed reset resumes the UI.
      await startupRegistrationRepair;
      await awaitMaintenanceStep('apply-on-boot check', () => bootGateCheck, 25_000);
      await bootSetupOperation;
      if (action !== 'clear-cache') {
        await startup.set(false);
        await awaitMaintenanceStep('RTSS startup registration cleanup', async () => {
          const result = await rtssStartup.set(false);
          // The Tauri host persists the RTSS boot intent separately from the
          // HKCU value. Clear it too so a reset does not leave a stale toggle
          // preference behind.
          if (tauriService) {
            try {
              const settings = await tauriService.requestNativeStore('load-settings', []);
              if (settings && typeof settings === 'object' && settings.rtssOnBoot === true) {
                await tauriService.requestNativeStore('save-settings', [{ ...settings, rtssOnBoot: false }]);
              }
            } catch { /* the Run value is already removed */ }
          }
          return result;
        }, 15_000);
        const bootSetup = bootSetupForMaintenance ?? createBootSetup();
        await bootSetup.remove();
      }

      teardownStarted = true;
      await awaitMaintenanceStep('existing quit teardown', () => teardown?.(), 15_000);
      await awaitMaintenanceStep('recording editor shutdown', () => recordingEditor.shutdown(), 5_000);
      // Every store mutation already accepted by IPC has now finished. These
      // serialized queues also cover writes started by a handler that settled
      // before the maintenance request took its in-flight snapshot.
      await awaitMaintenanceStep('queued store writes', () => Promise.all([
        store?._settingsWriteQueue,
        recordingStore?._mutationQueue,
        gameProfiles?._mutation,
        stabilityStore?._mutationQueue,
      ].filter(Boolean)), 15_000);
      closeRtssProfile();
      await awaitMaintenanceStep('native controller shutdown', () => Promise.all([
        Promise.resolve().then(() => backend.close()),
        Promise.resolve().then(() => oldIgcl?.close?.()),
        Promise.resolve().then(() => lhmTelemetry?.close?.()),
        Promise.resolve().then(() => realSysmanLimits?.shutdown?.()),
      ]), 10_000);
      try { msrReader?.close?.(); } catch (error) { throw new Error(`MSR handle shutdown failed: ${error.message}`); }

      const resetToken = action === 'clear-cache' ? null : randomUUID();
      if (resetToken) {
        writeMaintenanceReceiptSync(app.getPath('appData'), {
          action,
          token: resetToken,
          version: app.getVersion(),
          launchPath: path.resolve(tauriLaunchPath ?? portableWrapperPath ?? process.execPath),
          createdAt: Date.now(),
        });
      }
      const relaunchOptions = resolveCacheRestartRelaunchOptions({
        argv: process.argv.slice(1),
        action,
        isPackaged: app.isPackaged,
        platform: process.platform,
        portableWrapperPath,
        token: resetToken,
      });
      if (tauriService) await tauriService.hostOperation('host-relaunch', {
        args: relaunchOptions.args.filter(arg => arg === '--mock' || arg === '--profile-boot' || arg === '--clear-cache' || arg.startsWith('--arc-power-maintenance=')),
      });
      else app.relaunch(relaunchOptions);
      maintenanceQuiesced = true;
      app.exit(0);
      return { ok: true, restarting: true };
    } catch (error) {
      if (teardownStarted) {
        // Services cannot safely resume after partial teardown. Restart
        // without any cleanup flags so the user's saved data stays intact.
        console.error(`[maintenance] restarting without reset after teardown failure: ${error?.message ?? error}`);
        try {
          dialog.showErrorBox('Arc Power maintenance could not finish', 'Arc Power will restart without resetting your saved data. Please try the maintenance action again after it restarts.');
          const recovery = resolveCacheRestartRelaunchOptions({
            argv: process.argv.slice(1), action: 'clear-cache', isPackaged: app.isPackaged,
            platform: process.platform, portableWrapperPath,
          });
          if (tauriService) await tauriService.hostOperation('host-relaunch', {
            args: filterRelaunchArgs(recovery.args).filter(arg => arg === '--mock' || arg === '--profile-boot'),
          });
          else app.relaunch({ ...recovery, args: filterRelaunchArgs(recovery.args) });
        } finally { app.exit(1); }
        return { ok: false, restarting: true };
      }
      try { intelDriverDownloadService.resume(); } catch { /* preserve the maintenance failure */ }
      maintenanceRestartPending = false;
      console.error(`[maintenance] restart preparation failed: ${error?.message ?? String(error)}`);
      throw new Error(`Maintenance restart could not be prepared: ${error?.message ?? String(error)}`);
    }
  };
  const appLifecycle = {
    maintenanceAndRestart,
    clearCacheAndRestart: () => maintenanceAndRestart('clear-cache'),
  };
  // M4-H (D1): the open-external op - shell.openExternal in the product
  // path; --ui-verify injects a COUNTING probe (opening a real browser
  // mid-verify would disrupt the assertions) - the GitHub-link pin asserts
  // the count ticked and the strict URL validation rejects bad hosts.
  let openExternalCount = 0;
  const openExternal = uiVerify
    ? async () => { openExternalCount += 1; }
    : async (url) => { await shell.openExternal(url); };
  const recordingToastsEnabled = async () => {
    try {
      // The compatibility cache is push-maintained and can be stale or absent.
      // In Tauri mode read the authoritative native store on every gate check;
      // the toast is a rare event, so the extra store call is insignificant.
      const settings = tauriService ? await store.loadSettings() : store.loadSettingsSync();
      return settings?.recordingToastsEnabled === true;
    } catch { return false; }
  };
  const showRecordingActionToast = async (result) => {
    if (nativeRecordingToast) return;
    if (!result || typeof result !== 'object') return;
    const action = result.action;
    const replay = result.requestedMode === 'replay' || result.preActionMode === 'replay';
    // Screenshot notifications remain independent. Recording and Instant
    // Replay notifications are an explicit opt-in and stay silent by stock.
    if (!(await recordingToastsEnabled()) && action !== 'screenshot') return;
    if (!result.ok) {
      const title = action === 'saveClip'
        ? 'Save Instant Replay failed'
        : action === 'screenshot'
          ? 'Screenshot failed'
        : action === 'start'
          ? replay ? 'Instant Replay failed' : 'Recording failed'
          : 'Recording action failed';
      recordingToastHandle?.show({
        variant: 'error',
        title,
        message: String(result.error ?? 'The recording action failed.'),
      });
      return;
    }
    // Start/stop success is announced from the engine state transition so
    // button clicks and global hotkeys share one notification path. Clip
    // saving has no running-state transition, so it is announced here.
    if (action === 'saveClip') {
      recordingToastHandle?.show({
        variant: 'success',
        title: 'Instant Replay saved',
        message: 'The latest moments were added to the clip library.',
      });
    } else if (action === 'screenshot') {
      recordingToastHandle?.show({
        variant: 'success',
        title: 'Screenshot saved',
        message: result.outputPath ? `${result.outputPath} was saved to your capture folder.` : 'The screenshot was saved to your capture folder.',
      });
    }
  };
  trayReplayActionHandler = async () => {
    const before = recordingEngine.getState?.() ?? null;
    const activeModes = before?.activeModes;
    const replayActive = typeof activeModes?.replay === 'boolean'
      ? activeModes.replay
      : before?.running === true && before?.mode === 'replay';
    const action = replayActive ? 'stop' : 'start';
    let error = null;
    try {
      if (replayActive) {
        await recordingEngine.stop('replay');
        await shutdownRecordingRuntimeIfIdle();
      } else {
        const settings = await recordingStore.settings();
        const location = recordingAbsolutePath(settings.location, 'location');
        fs.mkdirSync(location, { recursive: true });
        await recordingEngine.startReplay({ ...settings });
      }
    } catch (failure) {
      error = failure instanceof Error ? failure.message : String(failure);
      await Promise.resolve(shutdownRecordingRuntimeIfIdle()).catch(() => {});
    }
    const result = {
      action,
      requestedMode: 'replay',
      preActionMode: before?.mode ?? null,
      ok: error === null,
      error,
      state: recordingEngine.getState?.() ?? null,
    };
    pushRecordingActionResult({ getWindow: () => win, result });
    void showRecordingActionToast(result).catch(() => {});
  };
  const showRecordingStateToast = async (state, previous) => {
    if (nativeRecordingToast) return;
    // The tray icon is a second, desktop-wide status surface. Update it from
    // the engine stream so button actions and global hotkeys stay identical.
    try { trayRef?.setRecordingState?.(state); } catch { /* tray status is best effort */ }
    try { recordingStatusPillHandle?.setRecordingState?.(state); } catch { /* status pill is best effort */ }
    if (!state || !previous) return;
    if (!(await recordingToastsEnabled())) return;
    const previousModes = previous.activeModes ?? { video: previous.mode === 'video' && previous.running === true, replay: previous.mode === 'replay' && previous.running === true };
    const stateModes = state.activeModes ?? { video: state.mode === 'video' && state.running === true, replay: state.mode === 'replay' && state.running === true };
    for (const mode of ['video', 'replay']) {
      const wasActive = previousModes[mode] === true;
      const isActive = stateModes[mode] === true;
      if (wasActive === isActive) continue;
      const replay = mode === 'replay';
      recordingToastHandle?.show({
        variant: 'success',
        title: isActive ? replay ? 'Instant Replay started' : 'Recording started' : replay ? 'Instant Replay stopped' : 'Recording stopped',
        message: isActive
          ? replay ? 'Recent gameplay is now being kept for Instant Replay.' : 'Video capture is now active.'
          : replay ? 'Instant Replay is no longer active.' : 'Video capture has finished.',
      });
    }
  };
  const overlayOps = (overlayHandle || rtssOverlay) ? {
    getState: async () => {
      if (currentOverlayRenderer() === 'arcpower' && overlayHandle) {
        return { ...overlayHandle.getState(), provider: 'electron', renderer: 'arcpower' };
      }
      if (rtssOverlay) return { ...getRtssOverlayState(), provider: 'rtss', renderer: 'rtss' };
      if (overlayHandle) return { ...overlayHandle.getState(), provider: 'electron', renderer: currentOverlayRenderer() };
      return { exists: false, visible: false, bounds: null, position: 'top-left', scale: 1, enabled: false, hotkeyRegistered: false };
    },
    toggle: async () => {
      if (currentOverlayRenderer() === 'arcpower' && overlayHandle) await overlayHandle.toggle();
      else if (!rtssOverlay && overlayHandle) await overlayHandle.toggle();
      else await toggleRtssOverlay();
    },
    resize: async (deviceCount) => {
      if (overlayHandle && (currentOverlayRenderer() === 'arcpower' || !rtssOverlay)) await overlayHandle.resize(deviceCount);
    },
  } : undefined;
  tauriService?.setRecordingStateHandler?.((state) => {
    // Native recording owns the engine in the Tauri host. Keep the desktop
    // status pill, tray badge and opt-in toasts on the same state stream.
    const previous = nativeRecordingState;
    nativeRecordingState = state;
    void showRecordingStateToast(state, previous).catch(() => { /* desktop indicators are best effort */ });
  });
  tauriService?.setRecordingActionResultHandler?.((result) => {
    void showRecordingActionToast(result).catch(() => { /* desktop toasts are best effort */ });
  });
  tauriService?.setShortcutHandler?.((payload) => {
    const action = payload?.action;
    if (action === 'overlay') {
      if (currentOverlayRenderer() === 'arcpower' && overlayHandle) void overlayHandle.toggle();
      else void toggleRtssOverlay();
    } else if (action === 'advanced-overlay') {
      void advancedOverlayHandle?.toggle();
    } else if (action === 'postprocess-scale') {
      void postprocessSharpening?.toggleScaleFromHotkey?.().catch?.(() => {});
    }
  });
  teardown = registerIpc({
    tauriTransport: tauriService,
    nativeTelemetry: Boolean(tauriService) && lhmTelemetry?.status?.().available === true,
    nativeFanResume: Boolean(tauriService) && !mock,
    // Arc Sleep is native only in an elevated Tauri host: the limiter writers
    // need elevation, so an unelevated host leaves the controller to Electron.
    nativeArcSleep: Boolean(tauriService) && !mock && isElevatedReal(),
    backend,
    store,
    getWindow: () => win,
    // M5: the RTSS publisher consumes telemetry directly through rtssOverlay
    // in the normal product path. The Electron renderer is also a real
    // telemetry consumer when the Arc Power Overlay is selected, and stays exposed
    // to the ui-verify seam regardless of the provider default.
    getOverlayWindow: () => (overlayHandle
      && (currentOverlayRenderer() === 'arcpower' || uiVerify)
      ? overlayHandle.getWindow()
      : null),
    // M23 (Part B): the ADVANCED overlay window - the telemetry push's THIRD
    // consumer (the panel's live clock/temp/fan/power readout strip rides
    // the same sample stream; null when no panel exists - the emit
    // null-guards it).
    getAdvancedOverlayWindow: () => (advancedOverlayHandle ? advancedOverlayHandle.getWindow() : null),
    // M5: the injected overlay ops - the selected provider is resolved at
    // call time so changing the renderer does not require rebuilding the IPC
    // surface. When no overlay exists (other ui-verify variants), preserve
    // the optional no-window seam used by the harness.
    overlayOps,
    // M23 (Part B): the injected ADVANCED-overlay ops - dynamically
    // dereference the lazy panel handle so enabling the feature after boot
    // can create its renderer without rebuilding the IPC surface. When no
    // panel exists (disabled product or another ui-verify variant), the
    // default no-window handlers keep the channels honest.
    advancedOverlayOps: {
      getState: async () => advancedOverlayHandle
        ? advancedOverlayHandle.getState()
        : { exists: false, visible: false, bounds: null, position: 'right', enabled: false, hotkeyRegistered: false },
      toggle: async () => { if (advancedOverlayHandle) await advancedOverlayHandle.toggle(); },
    },
    // M23 (Part B): the panel's custom close op (the dedicated
    // 'advanced-overlay-close' channel - never the main window's close).
    advancedOverlayClose,
    // M23 (Part B): the advanced-overlay settings reaction (the
    // onOverlaySettings pattern) - called by profiles-settings-save when an
    // advancedOverlay* field changed.
    onAdvancedOverlaySettings,
    onPostprocessScaleHotkeySettings: registerPostprocessScaleHotkey,
    getPostprocessScaleHotkeyState,
    onRecordingMemorySavingSettings: applyRecordingMemorySavingSettings,
    // M5: the overlay settings reaction (the rebuildTray pattern) - called
    // by profiles-settings-save when an overlay field changed.
    onOverlaySettings,
    startup,
    rtssStartup,
    driverInfo,
    driverMonitor,
    sysinfo,
    windowOps,
    openExternal,
    registryCatalog,
    appLifecycle,
    intelDriverUpdateService,
    intelDriverDownloadService,
    registryApply,
    fpsAdapter,
    fpsLane,
    rtssOverlay,
    // The RTSS profile bridge also owns the optional native frame limiter;
    // its IPC path falls back to IGCL when the profile API cannot verify a
    // read or write.
    rtssFrameLimiter: rtssProfile,
    foregroundApi,
    memoryUtil,
    // M17p: the sysStats MUTABLE HOLDER (never the by-value null - the
    // sysStats block below lands AFTER registerIpc; createIpcHandlers
    // unwraps the holder per-access).
    sysStats: sysStatsHolder,
    lhmTelemetry,
    monitorLog,
    oldIgcl,
    applyRunner,
    isElevated,
    // M4-E: the distribution kind for app:build-info (the Settings
    // start-with-Windows hint differentiates by it). Mock/ui-verify reports
    // 'portable' (the mock applies in-process like the portable build); the
    // packaged PORTABLE build (PORTABLE_EXECUTABLE_DIR set) reports
    // 'portable' too - never 'dev' (deriveBuildKind pin).
    buildKind: startupBuildKind,
    // About-row build commit (app-version payload): real git hash in
    // product/dev, deterministic fixture in mock.
    buildCommit: mock ? MOCK_BUILD_COMMIT : computeBuildCommit(),
    portableWrapperPath,
    startupUpdateCheck: ({ buildKind, intent }) => startupUpdate
      ? startupUpdate.check({ buildKind, intent })
      : tauriService.requestNativeStore('update-check', [{ intent }]),
    // M4N (A.1): the window-path boot apply's outcome record (the renderer
    // boot fetch reads it; M16: the dashboard OC row no longer displays it -
    // the row derives its stock-state verdict from the driver read-back -
    // the record is kept for the boot fetch contract + the ui-verify pins;
    // null when no boot apply ran this session).
    bootApplyOutcome: () => bootApplyOutcome,
    mock: mockCtl,
    // M17f: the sysman power-limits consumer (the PL2 companion + the
    // 'power-limits:read' source).
    sysmanPowerLimits,
    gameProfiles,
    gameScan,
    postprocessSharpening,
    chooseGameExecutable: async () => {
      const result = await dialog.showOpenDialog(...(tauriBrokerMode ? [] : [win]), {
        title: 'Add game executable',
        properties: ['openFile'],
        filters: [{ name: 'Executable', extensions: ['exe'] }],
      });
      return result.canceled ? null : (result.filePaths[0] ?? null);
    },
    gameArtwork: async (exePath) => {
      const banner = await findGamePosterArtwork(exePath);
      try {
        const icon = await app.getFileIcon(exePath, { size: 'large' });
        const dataUrl = icon.toDataURL();
        return {
          banner,
          artwork: /^data:image\/(?:png|jpeg|webp);base64,/.test(dataUrl) ? dataUrl : null,
        };
      } catch { return { banner, artwork: null }; }
    },
    recordingStore,
    recordingCopyFile: async (filePath) => copyFileToWindowsClipboard(filePath),
    recordingEngine,
    recordingRuntimeAcquire: acquireRecordingRuntime,
    recordingRuntimeRelease: releaseRecordingRuntime,
    recordingRuntimeShutdownIfIdle: shutdownRecordingRuntimeIfIdle,
    recordingLifecycle,
    recordingEditor,
    stabilityStore,
    stabilityWorkload,
    wheaMonitor,
    overlayLayoutStore,
    obsStream,
    applyOverlayLayout: async (layout, { alreadyPersisted = false } = {}) => {
      activeOverlayRows = Array.isArray(layout?.rows) ? layout.rows : null;
      if (!alreadyPersisted && typeof store.applyOverlayLayout === 'function') {
        await store.applyOverlayLayout(layout);
      } else if (!alreadyPersisted) {
        const current = await store.loadSettings();
        await store.saveSettings({
          ...current,
          overlayPosition: layout.position,
          overlayScale: layout.scale,
          overlayTheme: 'classic',
          overlayStats: layout.stats,
          overlayDeviceKeys: layout.deviceKeys,
          overlayBgEnabled: layout.background?.enabled === true,
          overlayBgColor: layout.background?.color,
          overlayBgOpacity: layout.background?.opacity,
          advancedOverlayPosition: layout.advancedPosition,
        });
      }
      applyOverlaySettings();
      applyAdvancedOverlaySettings();
    },
    chooseRecordingDirectory: async () => {
      const result = await dialog.showOpenDialog(...(tauriBrokerMode ? [] : [win]), {
        title: 'Choose recording location',
        properties: ['openDirectory', 'createDirectory'],
      });
      return result.canceled ? null : (result.filePaths[0] ?? null);
    },
    openRecordingFolder: async (directory) => { await shell.openPath(directory); },
    recordingCaptureTargets: (refresh = false) => readRecordingCaptureTargets(refresh === true),
    refreshRecordingHotkeys: () => recordingHotkeys.register(),
    getRecordingHotkeyState: () => recordingHotkeys.getState(),
    onRecordingActionResult: showRecordingActionToast,
    getRecordingMemorySavingMode: recordingMemorySavingEnabled,
    // M143: keep the pill on the same authoritative engine subscription as
    // the main renderer and desktop notifications. Instant Replay save
    // progress is carried by the engine state envelope.
    onRecordingState: showRecordingStateToast,
    rebuildTray: async () => {
      try { await trayRef?.rebuildMenu?.(); } catch { /* tray unavailable */ }
      // Dev-only probe: lets --ui-verify assert that profile changes reach
      // the tray rebuild hook without a real tray existing.
      if (uiVerify) trayRebuilds += 1;
    },
  });
  if (tauriService) {
    const stopServices = teardown;
    teardown = async () => {
      try { await tauriService.drain(); }
      finally {
        try { await stopServices(); }
        finally {
          await Promise.allSettled([backend.close(), oldIgcl?.close?.(), lhmTelemetry?.close?.(), realSysmanLimits?.shutdown?.()]);
          try { msrReader?.close?.(); } catch { /* bounded native cleanup */ }
        }
      }
    };
  }
  const saveReplayClipForAction = async (request) => {
    try {
      const response = await recordingEngine.saveReplayClip(request);
      const settings = await recordingStore.settings();
      const location = recordingAbsolutePath(settings.location, 'location');
      const responsePath = typeof response?.path === 'string' && path.dirname(path.resolve(response.path)) === path.resolve(location)
        ? response.path
        : request.path;
      const metadata = await persistReplayClipMetadata({
        recordingStore,
        recordingRoot: location,
        outputPath: responsePath,
        readyPayload: response,
      });
      return { response, ...metadata };
    } finally {
      await Promise.resolve(shutdownRecordingRuntimeIfIdle()).catch(() => {});
    }
  };
  const persistCompletedVideoCapture = async (mode = null) => {
    if (mode !== 'video') return null;
    const completed = recordingEngine.takeCompletedCapture?.('video');
    if (!completed || !recordingStore?.recordClip) return null;
    try {
      const settings = await recordingStore.settings();
      const location = recordingAbsolutePath(settings.location, 'location');
      const outputPath = path.resolve(completed.outputPath);
      if (path.dirname(outputPath) !== path.resolve(location)) return null;
      const metadata = await persistReplayClipMetadata({
        recordingStore,
        recordingRoot: location,
        outputPath,
        readyPayload: completed,
      });
      return metadata.clip ?? null;
    } catch (error) {
      console.log(`[recording] completed capture metadata skipped: ${error?.message ?? String(error)}`);
      return null;
    }
  };
  recordingActionHandler = createRecordingActionHandler({
    getSettings: () => recordingStore.settings(),
    recordingEngine,
    shutdownRecordingRuntimeIfIdle,
    addMarker: (payload) => recordingLifecycle.addReplayMarker(payload),
    saveReplayClip: saveReplayClipForAction,
    onCaptureStopped: async (mode) => {
      try {
        return await persistCompletedVideoCapture(mode);
      } finally {
        await shutdownRecordingRuntimeIfIdle();
      }
    },
    captureScreenshot,
    onActionResult: (result) => {
      pushRecordingActionResult({ getWindow: () => win, result });
      void showRecordingActionToast(result).catch(() => { /* desktop toasts are best effort */ });
    },
  });
  await recordingHotkeys.register();
  try {
    await registerPostprocessScaleHotkey();
  } finally {
    resolvePostprocessScaleHotkeyStartup();
  }
  if (tauriService) await tauriService.ready();

  // Keep the bundled capture runtime out of the idle process tree when
  // Memory Saving Mode is enabled. With that setting off, probe once at boot
  // and keep the child warm so the user's explicit latency preference is
  // honored. Instant Replay auto-start remains a separate boot-time demand.
  // The native Tauri host owns recording startup in normal runs. Electron's
  // capture engine is only the compatibility/mock fallback now.
  if (!uiVerify && (!tauriService || mock)) {
    const probeWithRetry = async () => {
      let lastError = null;
      for (let attempt = 1; attempt <= 3; attempt += 1) {
        try { return await recordingEngine.probe(); } catch (error) {
          lastError = error;
          console.log(`[recording] startup probe attempt ${attempt}/3 unavailable: ${error?.message ?? String(error)}`);
          if (attempt < 3) await new Promise((resolve) => setTimeout(resolve, 750 * attempt));
        }
      }
      throw lastError ?? new Error('Recording runtime probe failed');
    };
    void recordingStore.settings().then(async (settings) => {
      const keepWarm = recordingMemorySavingEnabled() === false;
      const autoStart = settings?.instantReplayAutoStart === true;
      if (!keepWarm && !autoStart) return null;
      let probeState;
      try {
        probeState = await probeWithRetry();
      } catch (error) {
        console.log(`[recording] startup probe unavailable after retries: ${error?.message ?? String(error)}`);
        return null;
      }
      if (!autoStart) return probeState;
      try {
        return await recordingLifecycle.autoStartInstantReplay();
      } catch (error) {
        console.log(`[recording] Instant Replay auto-start unavailable: ${error?.message ?? String(error)}`);
        return null;
      }
    }).catch((error) => {
      console.log(`[recording] auto-start settings check unavailable: ${error?.message ?? String(error)}`);
      return null;
    }).finally(() => {
      // Re-check the preference after the asynchronous probe/auto-start. A
      // user or profile migration may have changed it while the child was
      // starting; the demand lease then decides whether cleanup is allowed.
      if (recordingMemorySavingEnabled()) return Promise.resolve(shutdownRecordingRuntimeIfIdle()).catch(() => null);
      return null;
    });
  }
  if (!uiVerify) {
    void Promise.all([backend.listDevices(), driverInfo.get()])
      .then(([devices, info]) => driverMonitor.observe(devices, { driverDate: info?.driverDate ?? null }))
      .catch((error) => console.log(`[driver-monitor] startup observation skipped: ${error?.message ?? String(error)}`));
  }
  // Warm the optional native display/window geometry in parallel with the
  // engine probe. Capture actions can then start without launching
  // PowerShell on their critical path.
  if (!mock && !uiVerify) void readRecordingCaptureTargets().catch((error) => {
    console.log(`[recording] capture target inventory unavailable: ${error?.message ?? String(error)}`);
  });

  // M17p: the sysStats/MSR assignment (MOVED here from its pre-window
  // position - the fast-boot reorder: boot-apply gate -> createWindow ->
  // registerIpc -> THIS block -> the rest). The window AND the IPC surface
  // exist before the CIM query's first hard await (registerIpc MUST run
  // before this block - a 3.1-s block between the window and registerIpc
  // would reject every renderer invoke during boot). The block still
  // awaits the SAME in-flight sysinfoPromise (fired above), so its
  // ABSOLUTE landing time is unchanged (~+3.3 s) - only the window no
  // longer waits for it. Everything the block consumes (sysinfo, backend,
  // fpsAdapter) exists by now and nothing after registerIpc uses
  // sysStats/msrReader before this block (the before-quit teardown reads
  // msrReader at quit). The assignments write the MUTABLE HOLDER
  // (sysStatsHolder) that registerIpc already received - createIpcHandlers
  // unwraps it per-access (the by-value capture fix, S4/N1-r2). The
  // landing re-enriches the enumerated device names (setVramBytesOf in
  // sysinfoResult); the renderer's FIRST listDevices (right after the
  // window loads, ~2.9 s before the landing) saw plain names - the app.ts
  // boot re-fetches devices after sysinfo:get so the header/dashboard/
  // dropdown get the enriched names.
  if (mock) {
    assignSysStats(createMockSysStats());
  } else {
    // M4L (B): the PawnIO MSR reader (CPU temp + wattage - the HWiNFO-class
    // route). Lazy open + module load once per session (the reader's
    // contract); every read returns null on any error (device absent,
    // install failed, AV quarantine) - the honest degrade. The install
    // state is checked by the reader at the first sample (the bundled
    // official setup runs silently once when the device is absent).
    // M15 (F2): Win32_Processor.Manufacturer (the CIM payload - awaited at
    // the sysinfo landing inside this block) selects the module - an AMD
    // vendor string loads AMDFamily17.bin (SMN temp + the RAPL pair),
    // anything else the IntelMSR.bin path. The module itself re-checks the
    // CPUID vendor + family 0x17-0x1A.
    let deviceIdHex = null;
    let initialTarget = null;
    try {
      const cached = await sysinfo?.get?.();
      // The GPU-memory match's PCI id now comes from the backend's OWN
      // enumerated device payload (the exact monitored device), not the
      // CIM controller list's first pnpDeviceId (a multi-GPU box could
      // name a different adapter).
      const devices = await backend.listDevices();
      // Use the same display-output-aware dGPU preference as the renderer.
      // Telemetry must not initialize from enumeration order because that can
      // bind the first slow query to an iGPU or to a non-driving adapter.
      const row = await resolvePreferredDevice(backend, devices);
      initialTarget = row;
      const m = typeof row?.pciDeviceId === 'string' ? row.pciDeviceId.match(/0x0*([0-9a-fA-F]{1,4})$/) : null;
      if (m) deviceIdHex = `0x${m[1].toLowerCase()}`;
      msrReader = createMsrReader({ cpuVendor: cached?.cpu?.manufacturer ?? null });
    } catch {
      deviceIdHex = null;
      msrReader = createMsrReader({ cpuVendor: null });
    }
    assignSysStats(createSysStats({
      deviceKey: initialTarget?.deviceKey ?? null,
      pnpDeviceId: initialTarget?.pnpDeviceId ?? initialTarget?.osController?.pnpDeviceId ?? null,
      pciVendorId: initialTarget?.pciVendorId ?? null,
      deviceIdHex,
      bdf: initialTarget?.bdf ?? null,
      osLuid: initialTarget?.osLuid ?? initialTarget?.osController?.luid ?? null,
      integrated: initialTarget?.integrated === true,
      mobile: initialTarget?.mobile === true,
      dedicatedCapacityBytes: initialTarget?.vramBytes ?? null,
      // M4-I: keep the Task Manager-aligned GPU Engine counter on its own
      // sampler so the slow CIM query cannot leave utilization stale.
      enableDedicatedGpuSampler: true,
      luidOf: async (devId, bdf) => fpsAdapter.adapterLuidOf?.(devId, bdf) ?? null,
      msrReader,
      // M4L (B4): the once-per-session honest degrade note (the pawnio.eu
      // download link included) - logged when the MSR path is unavailable.
      onMsrDegrade: (text) => {
        console.log(`[sys-stats] ${text}`);
      },
      // M17g: the RAM detector (GlobalMemoryStatusEx - native) - the FAST
      // lane's memoryUsedBytes source (the M17g move: the emit-site
      // composition is replaced by the fast-lane field; undefined in mock
      // mode - the createSysStats null-returning default keeps the
      // determinism seam, and the mock adapter is used there anyway).
      memoryUtil,
    }));
  }

  if (uiVerify) {
    // Dev-only end-to-end check against MockBackend (never hardware). The
    // waiver flag is already seeded above (pre-window, F2) - no re-seed.
    await backend.init();
    await new Promise((resolve) => {
      if (win.webContents.isLoading()) win.webContents.once('did-finish-load', resolve);
      else resolve();
    });
    if (process.env.RID_MOCK_OVERLAY_HOTKEY_VERIFY === '1') {
      const { verifyOverlayHotkeyNoneUi } = await import('../../test/overlay-hotkey-none-ui.js');
      await verifyOverlayHotkeyNoneUi(win);
      app.exit(0);
      return;
    }
    if (process.env.RID_MOCK_ADV_OVERLAY_SETTINGS_VERIFY === '1') {
      const { verifyAdvancedOverlayGlobalSettingsUi } = await import('../../test/advanced-overlay-global-settings-ui.js');
      await verifyAdvancedOverlayGlobalSettingsUi(win, advancedOverlayHandle, postprocessSharpening);
      app.exit(0);
      return;
    }
    // Focused rendered Chromium regression for global and per-game
    // sharpening. The mock backend is mandatory in --ui-verify; this early
    // branch bypasses every unrelated full ui-verify flow.
    if (process.env.RID_MOCK_DISPLAY_SCALING_VERIFY === '1') {
      const { runDisplayScalingUiVerification } = await import('../../test/display-scaling-ui.js');
      await runDisplayScalingUiVerification(win, backend);
      app.exit(0);
      return;
    }
    if (process.env.RID_MOCK_FAN_RESUME_VERIFY === '1') {
      // The focused fan-resume harness lives in test/, which is deliberately
      // git-ignored (local-only). A CI checkout must not fail because the
      // opt-in harness is absent; fall through to the tracked ui-verify flow.
      const fanResumeTest = path.join(__dirname, '..', '..', 'test', 'fan-resume-ui.js');
      if (fs.existsSync(fanResumeTest)) {
        const { powerMonitor } = await import('electron');
        const { runFanResumeUiVerification } = await import('../../test/fan-resume-ui.js');
        await runFanResumeUiVerification(win, backend, () => powerMonitor.emit('resume'));
        app.exit(0);
        return;
      }
      console.log('[ui-verify] fan-resume-ui.js is local-only and absent; skipping focused harness');
    }
    if (process.env.RID_MOCK_DISPLAY_COLOR_VERIFY === '1') {
      const { verifyManagedDisplayColorUi } = await import('../../test/managed-display-color-ui.js');
      await verifyManagedDisplayColorUi(win, backend);
      app.exit(0);
      return;
    }
    if (process.env.RID_MOCK_POSTPROCESS_VERIFY === '1' || process.env.RID_MOCK_SHARPENING_VERIFY === '1') {
      const { verifyPostprocessSharpeningUi } = await import('../../test/postprocess-sharpening-ui.js');
      await verifyPostprocessSharpeningUi(win, postprocessSharpening, gameProfiles, backend);
      app.exit(0);
      return;
    }
    if (process.env.RID_MOCK_VF_TEXT_EDITOR_VERIFY === '1') {
      const { verifyVfTextEditor } = await import('../../test/vf-text-editor-ui.js');
      console.log('[ui-verify][vf-text-editor]', await verifyVfTextEditor(win, backend));
      app.exit(0);
      return;
    }
    // M2D featureset variant: RID_MOCK_FEATURESET=<id> (b580 / pro-b50 /
    // arc-igpu) runs the reduced per-featureset verification flow - the full
    // default flow is pinned to A770 values.
    const fsVariant = process.env.RID_MOCK_FEATURESET;
    if (process.env.RID_MOCK_NO_INTEL === '1') {
      // 1.0.1 no-Intel round: the no-intel variant - an EARLY-diverging
      // reduced flow (no waiver boot step: the no-device boot never prompts)
      // pinning the whole no-Intel behavior end to end.
      await runNoIntelVerify(win);
    } else if (process.env.RID_MOCK_LAPTOP === '1') {
      // M17c: the laptop-sysinfo variant - the mock sysinfo fixture +
      // the caps AIB decode both serve the PORTABLE shape (the MSI Claw):
      // the Dashboard Board partner row reads 'MSI (Claw 8 AI+)' (the
      // laptop-manufacturer branch, round-3 N2).
      await runLaptopSysinfoVerify(win);
    } else if (fsVariant && fsVariant !== 'a770') {
      await runFeaturesetVerify(win, fsVariant, backend);
    } else if (process.env.RID_MOCK_NO_SYSMAN === '1') {
      // M17g: the no-sysman variant - the sysman layer is ABSENT (the
      // main.js sysman wiring is null under the knob) - pins the honest
      // '-' read-out at boot, the envelope-fed '(set)' marker + the
      // refused-ceiling sentence on the power-limit card, and the V2
      // companion's recorded calls (the advanced-only recording gate).
      await runNoSysmanVerify(win, backend);
    } else if (process.env.RID_MOCK_TWEAKS_APPLY === '1') {
      // M3-B tweaks-apply variant: drives the full apply flow (mock adapter,
      // no elevation) - enable/disable/revert round trips, per-step toasts,
      // the partial-failure + UAC-cancel honesty paths.
      await runTweaksApplyVerify(win);
    } else if (process.env.RID_MOCK_FAN_GATE === '1') {
      // M4-A fan-gate variant: the unaccepted-waiver fan apply regression -
      // dialog -> Cancel aborts with the honest toast, dialog -> Accept
      // lands, and the G2 self-heal re-shows the dialog after the driver
      // loses the waiver (the "fan applies fail without a prompt" bug).
      await runFanGateVerify(win, backend);
    } else if (process.env.RID_MOCK_BOOT_APPLY === '1') {
      // M4M (F7): the boot-apply variant - the session seed wrote
      // ocOnBoot:true + activeProfileId 'boot-apply-probe' + an accepted
      // waiver, so the WINDOW-PATH apply (moved BEFORE createWindow above)
      // ran automatically at boot. Asserts the mock apply log recorded it
      // AND the tuning page reflects the POST-apply state (the regression
      // assertion for the ordering fix).
      await runBootApplyVerify(win, backend, store);
    } else if (process.env.RID_MOCK_BOOT_APPLY_EXT === '1') {
      // M4O: the boot-apply-EXT variant (run WITH RID_MOCK_STOCK_MODE=1) -
      // the seed wrote the EXTENDED 315 W probe profile, so the automatic
      // window-path apply must land it against a STOCK-mode session (the
      // profileApply path ignores the OC-mode gate - the regression pin for
      // the report: stock mode + advanced profile values used to fail
      // at boot with the "Nothing was changed" mode message).
      await runBootApplyExtVerify(win, backend, store);
    } else if (process.env.RID_MOCK_TRAY_APPLY === '1') {
      // M16-F1 (D2): the tray-apply variant - the seed wrote an ACTIVE
      // profile (230 W, no ocOnBoot - the boot NEVER auto-applies) so the
      // tray menu's "Apply active profile" item is enabled. The recorded
      // tray click handler runs the REAL main-side apply; the variant
      // asserts the pushed post-apply read-back flips the dashboard OC
      // status row IN PLACE (the D2 regression: the tray path used to
      // leave the stale pre-apply verdict for the rest of the session).
      await runTrayApplyVerify(win, backend, store, () => trayProbe);
    } else if (process.env.RID_MOCK_OVERLAY === '1'
      || process.env.RID_MOCK_DUPLICATE_PNP_OVERLAY === '1') {
      // M5: the overlay variant - the overlay window is REAL (created above
      // under the knob, seeded overlayEnabled:true); the hotkey is the
      // counting probe (never a real registration). Three matrix configs:
      // 'overlay' alone (the 'FPS   -  AVG -  1% Low -  0.1% Low -  99% FPS
      // -' pin), 'overlay+fps' (RID_MOCK_FPS=1 - 'FPS   60  AVG 58  1% Low
      // 52  0.1% Low 42  99% FPS 58') and 'overlay+fps+api'
      // (RID_MOCK_API=1 - the standalone API row reads the padded
      // 'API   DX12' - M13: the api field LEFT the FPS row; M19b: the
      // SIXTH labeled row with the 'API' header after the divider).
      // M8: the graphics block runs FIRST (runOverlayVerify exits the app).
      // M53's duplicate-PNP fixture adds an intentionally ambiguous OS row;
      // it is scoped to the overlay identity regression and does not run the
      // unrelated single-primary graphics flow.
      if (process.env.RID_MOCK_DUPLICATE_PNP_OVERLAY !== '1') {
        await runGraphicsVerify(win, backend);
      }
      await runOverlayVerify(win, overlayHandle, store, overlayHotkeyProbe, () => fpsPolls, recordingStatusPillHandle);
    } else if (process.env.RID_MOCK_ADV_OVERLAY === '1') {
      // M23 (Part B): the ADVANCED-overlay variant - the panel window is
      // REAL (created above under the knob, seeded advancedOverlayEnabled:
      // true - the panel boots SHOWN); the hotkey is the counting probe
      // (never a real registration). The mock backend is passed so the
      // M22-safe payload pins can record the apply-settings payloads (the
      // NO-gpuLock-key shape assertions).
      await runAdvancedOverlayVerify(win, advancedOverlayHandle, store, advancedOverlayHotkeyProbe, backend, postprocessSharpening);
    } else {
      // M4-D: the window-ops probe rides along - run 2 pins the title-bar
      // buttons via getWindowOpCounts. M4-H: the open-external probe rides
      // too (the GitHub-link pin asserts the counting op ticked). M4J (G):
      // the tray probe rides as well (the tray-start pin).
      await runUiVerify(win, backend, store, () => trayRebuilds, () => fpsPolls, () => windowOpCounts, () => openExternalCount, () => trayProbe, sysmanPowerLimits, () => appClearCacheRestarts);
    }
    return;
  }

  await bootBackend();
  markProfileBoot('boot-backend');
  const health = await collectHealth(backend);
  markProfileBoot('health');
  console.log(`[health] ${JSON.stringify(health)}`);
}

main().catch((err) => {
  console.error(`FATAL: ${err.message}\n${err.stack}`);
  app.exit(1);
});
