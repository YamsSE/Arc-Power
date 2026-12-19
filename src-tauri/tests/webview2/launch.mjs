// Launch orchestration for the WebView2 mock host.
//
// Isolation contract (src-tauri/src/lifecycle.rs prepare_mock_environment):
//   ARC_POWER_TAURI_MOCK_ROOT must be a direct child of the temporary
//   directory named ArcPower-Tauri-Mock-*. Set APPDATA and LOCALAPPDATA
//   before spawn: the host can log before its mock initialization. This does
//   not prove that every host or CDP action is isolated.
//
// The host exposes CDP only in mock mode (--mock --ui-test-port=<port>, bound
// to 127.0.0.1). This module spawns it, polls /json/list, and always tears the
// process tree down.

import { spawn, spawnSync } from 'node:child_process';
import { existsSync, lstatSync, mkdirSync, mkdtempSync, realpathSync, writeFileSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';

export class LaunchError extends Error {}

const delay = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

function tail(text, limit = 20000) {
  return text.length > limit ? text.slice(-limit) : text;
}

export function resolveExecutable({ exe, repoRoot }) {
  if (exe) {
    const resolved = path.resolve(exe);
    if (!existsSync(resolved)) throw new LaunchError(`--exe does not exist: ${resolved}`);
    return resolved;
  }
  const candidates = [
    path.join(repoRoot, 'src-tauri', 'target', 'debug', 'arc-power-tauri.exe'),
    path.join(repoRoot, 'src-tauri', 'target', 'release', 'arc-power-tauri.exe'),
  ];
  const found = candidates.find((candidate) => existsSync(candidate));
  if (!found) {
    throw new LaunchError(`No arc-power-tauri.exe found. Build it first (scripts/run-tauri.ps1 -BuildOnly) or pass --exe. Looked in:\n  ${candidates.join('\n  ')}`);
  }
  return found;
}

export function createMockRoot() {
  const root = mkdtempSync(path.join(os.tmpdir(), 'ArcPower-Tauri-Mock-'));
  mkdirSync(path.join(root, 'Roaming', 'ArcPower'), { recursive: true });
  mkdirSync(path.join(root, 'Local'), { recursive: true });
  return root;
}

// Lifecycle requires the root to be a direct child of the host temp dir, so
// TEMP/TMP cannot be moved inside the root without failing that validation.
export function buildHostEnv(mockRoot, parentEnv = process.env, extraEnv = {}) {
  if (typeof mockRoot !== 'string' || !path.isAbsolute(mockRoot)
      || mockRoot.split(/[\\/]/).includes('..')
      || !path.basename(mockRoot).startsWith('ArcPower-Tauri-Mock-')) {
    throw new LaunchError('Invalid isolated mock root');
  }
  try {
    const temporary = realpathSync(os.tmpdir());
    if (realpathSync(path.dirname(mockRoot)).toLowerCase() !== temporary.toLowerCase()) throw new Error('parent');
    for (const dir of [mockRoot, path.join(mockRoot, 'Roaming'), path.join(mockRoot, 'Local'), path.join(mockRoot, 'Roaming', 'ArcPower')]) {
      const info = lstatSync(dir);
      if (!info.isDirectory() || info.isSymbolicLink()
          || realpathSync(dir).toLowerCase() !== path.join(temporary, path.relative(os.tmpdir(), dir)).toLowerCase()) throw new Error('directory');
    }
  } catch {
    throw new LaunchError('Invalid isolated mock root or data directories');
  }
  const env = {};
  for (const [key, value] of Object.entries({ ...parentEnv, ...extraEnv })) {
    // Windows environment names are case-insensitive; preserve toolchain vars.
    if (/^(APPDATA|LOCALAPPDATA|TEMP|TMP)$/i.test(key) || /^(ARC_POWER_|RID_|WEBVIEW2_)/i.test(key)) continue;
    env[key] = value;
  }
  return { ...env, ARC_POWER_TAURI_MOCK_ROOT: mockRoot,
    APPDATA: path.join(mockRoot, 'Roaming'), LOCALAPPDATA: path.join(mockRoot, 'Local'),
    TEMP: os.tmpdir(), TMP: os.tmpdir() };
}

/// Writes a settings.json seed BEFORE launch. The caller supplies a plain
/// object; schemaVersion 3 is filled in so the host accepts the file.
export function seedSettings(mockRoot, settings) {
  if (!settings) return null;
  const target = path.join(mockRoot, 'Roaming', 'ArcPower', 'settings.json');
  writeFileSync(target, JSON.stringify({ schemaVersion: 3, ...settings }, null, 2));
  return target;
}

const RETEST_FIXTURES = new Set(['available', 'recovery_pending', 'authority_unproven',
  'reconciliation_required', 'device_unavailable', 'no_proven_candidate', 'not_supported', 'consumed', 'stale']);
export function setRecoveredRetestFixture(mockRoot, fixture) {
  if (!RETEST_FIXTURES.has(fixture)) throw new LaunchError('Invalid retest fixture');
  buildHostEnv(mockRoot, {}); // Recheck the isolated root before writing.
  writeFileSync(path.join(mockRoot, 'Roaming', 'ArcPower', 'recovered-retest-fixture.txt'), fixture);
}

async function fetchTargets(port) {
  const response = await fetch(`http://127.0.0.1:${port}/json/list`, { signal: AbortSignal.timeout(2000) });
  if (!response.ok) throw new Error(`HTTP ${response.status} from /json/list`);
  const targets = await response.json();
  if (!Array.isArray(targets)) throw new Error('/json/list did not return an array');
  return targets;
}

/// The main window is the renderer document; the splash is also a page target.
export function findMainTarget(targets) {
  const pages = targets.filter((target) => target.type === 'page' && target.webSocketDebuggerUrl);
  return pages.find((target) => /renderer\/index\.html/.test(target.url ?? ''))
    ?? pages.find((target) => /Arc Power/i.test(target.title ?? ''))
    ?? (pages.length === 1 ? pages[0] : null);
}

export async function launchHost({ exe, port, mockRoot, timeoutMs = 30000, extraEnv = {}, spawnFn = spawn }) {
  const env = buildHostEnv(mockRoot, process.env, extraEnv);
  const child = spawnFn(exe, ['--mock', `--ui-test-port=${port}`], {
    cwd: path.dirname(exe),
    env,
    stdio: ['ignore', 'pipe', 'pipe'],
    windowsHide: false,
  });

  let stdout = '';
  let stderr = '';
  child.stdout.on('data', (chunk) => { stdout = tail(stdout + chunk); });
  child.stderr.on('data', (chunk) => { stderr = tail(stderr + chunk); });
  let exitInfo = null;
  child.once('exit', (code, signal) => { exitInfo = { code, signal }; });

  const handle = {
    child, exe, port, mockRoot,
    stdoutTail: () => stdout,
    stderrTail: () => stderr,
    exitInfo: () => exitInfo,
    stop: () => stopHost(child),
  };

  const deadline = Date.now() + timeoutMs;
  let lastError = null;
  while (Date.now() < deadline) {
    if (exitInfo) {
      throw new LaunchError(`The mock host exited before its CDP endpoint appeared (code ${exitInfo.code}, signal ${exitInfo.signal ?? 'none'}). Another Arc Power instance may own the single-instance mutex.\nhost stderr:\n${stderr || '(empty)'}`);
    }
    try {
      const target = findMainTarget(await fetchTargets(port));
      if (target) {
        handle.target = target;
        return handle;
      }
      lastError = new Error(`CDP is up on port ${port} but no main renderer page target exists yet`);
    } catch (error) {
      lastError = error;
    }
    await delay(150);
  }
  await handle.stop();
  throw new LaunchError(`Timed out after ${timeoutMs} ms waiting for the WebView2 CDP endpoint on 127.0.0.1:${port}: ${lastError?.message ?? 'no target'}\nhost stderr:\n${stderr || '(empty)'}`);
}

export async function stopHost(child, { graceMs = 3000 } = {}) {
  if (!child || child.exitCode !== null || child.signalCode !== null) return;
  child.kill();
  const exited = await Promise.race([
    new Promise((resolve) => child.once('exit', () => resolve(true))),
    delay(graceMs).then(() => false),
  ]);
  if (!exited && process.platform === 'win32') {
    // Kill the whole tree: the mock mode compatibility broker is a child.
    spawnSync('taskkill', ['/PID', String(child.pid), '/T', '/F'], { windowsHide: true, stdio: 'ignore' });
  }
}
