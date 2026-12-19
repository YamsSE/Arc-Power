// Static Edge discovery, launch, and teardown helpers for the isolated
// renderer preview. Only installed Microsoft Edge msedge.exe under the known
// Program Files roots is considered. No live process enumeration, no fixed
// CDP port, no user Edge profile, no native Arc Power host.

import fs from 'node:fs';
import path from 'node:path';
import { execFile, spawn } from 'node:child_process';

export const DEFAULT_EDGE_ROOTS = [
  'C:\\Program Files (x86)\\Microsoft\\EdgeCore',
  'C:\\Program Files\\Microsoft\\EdgeCore',
  'C:\\Program Files (x86)\\Microsoft\\Edge\\Application',
  'C:\\Program Files\\Microsoft\\Edge\\Application',
];

function compareVersions(a, b) {
  const pa = String(a).split('.').map((part) => Number.parseInt(part, 10) || 0);
  const pb = String(b).split('.').map((part) => Number.parseInt(part, 10) || 0);
  const length = Math.max(pa.length, pb.length);
  for (let i = 0; i < length; i += 1) {
    const diff = (pa[i] ?? 0) - (pb[i] ?? 0);
    if (diff !== 0) return diff;
  }
  return 0;
}

function isFile(maybeFile, existsSync) {
  try {
    return existsSync(maybeFile);
  } catch {
    return false;
  }
}

/**
 * Locate the newest installed Edge msedge.exe under static Program Files
 * roots. Injected deps keep the ordering logic unit-testable.
 */
export function locateEdge({
  roots = DEFAULT_EDGE_ROOTS,
  existsSync = fs.existsSync,
  readdirSync = fs.readdirSync,
} = {}) {
  const candidates = [];
  for (const root of roots) {
    if (!isFile(root, existsSync)) continue;
    let entries = [];
    try {
      entries = readdirSync(root, { withFileTypes: true });
    } catch {
      entries = [];
    }
    for (const entry of entries) {
      if (!entry || !entry.isDirectory()) continue;
      const exe = path.join(root, entry.name, 'msedge.exe');
      if (isFile(exe, existsSync)) candidates.push({ exe, version: entry.name });
    }
    const direct = path.join(root, 'msedge.exe');
    if (isFile(direct, existsSync)) candidates.push({ exe: direct, version: '0.0.0.0' });
  }
  if (candidates.length === 0) throw new Error(`Microsoft Edge msedge.exe was not found under: ${roots.join('; ')}`);
  candidates.sort((a, b) => compareVersions(b.version, a.version));
  const chosen = candidates[0];
  if (path.basename(chosen.exe).toLowerCase() !== 'msedge.exe') throw new Error(`Unexpected Edge executable: ${chosen.exe}`);
  return chosen;
}

export function buildEdgeLaunchArgs({
  profileDir,
  windowSize = { width: 1280, height: 900 },
  initialUrl = 'about:blank',
}) {
  if (typeof profileDir !== 'string' || profileDir.trim() === '' || !path.isAbsolute(profileDir)) {
    throw new Error('buildEdgeLaunchArgs requires an absolute temporary profileDir');
  }
  if (initialUrl !== 'about:blank' && !/^(?:https?:\/\/127\.0\.0\.1(?::\d+)?\/|about:blank)/.test(initialUrl)) {
    throw new Error(`Unsupported initial URL for isolated preview: ${initialUrl}`);
  }
  return [
    '--headless',
    '--disable-gpu',
    `--user-data-dir=${profileDir}`,
    '--remote-debugging-port=0',
    '--no-first-run',
    '--no-default-browser-check',
    '--disable-extensions',
    '--disable-sync',
    '--disable-background-networking',
    '--disable-component-update',
    '--disable-default-apps',
    '--disable-client-side-phishing-detection',
    '--disable-domain-reliability',
    '--disable-breakpad',
    '--disable-crash-reporter',
    '--metrics-recording-only',
    '--no-pings',
    '--mute-audio',
    '--disable-features=Translate,OptimizationHints,MediaRouter',
    '--disable-backgrounding-occluded-windows',
    '--disable-renderer-backgrounding',
    '--disable-background-timer-throttling',
    '--force-color-profile=srgb',
    '--remote-allow-origins=*',
    `--window-size=${Math.round(windowSize.width)},${Math.round(windowSize.height)}`,
    initialUrl,
  ];
}

export function parseDevToolsActivePort(text) {
  const lines = String(text ?? '').replace(/\r/g, '').split('\n').map((line) => line.trim()).filter(Boolean);
  if (lines.length < 2) throw new Error('DevToolsActivePort is incomplete');
  const port = Number(lines[0]);
  if (!Number.isInteger(port) || port <= 0 || port > 65535) throw new Error(`DevToolsActivePort has an invalid port: ${lines[0]}`);
  const browserPath = lines[1];
  if (!browserPath.startsWith('/devtools/')) throw new Error(`DevToolsActivePort has an invalid browser path: ${browserPath}`);
  return { port, browserPath };
}

export async function waitForDevToolsActivePort(profileDir, {
  child = null,
  timeoutMs = 20000,
  intervalMs = 50,
} = {}) {
  const portFile = path.join(profileDir, 'DevToolsActivePort');
  const deadline = Date.now() + timeoutMs;
  for (;;) {
    if (child && child.exitCode !== null) {
      throw new Error(`Headless Edge exited before publishing DevToolsActivePort (exit ${child.exitCode})`);
    }
    try {
      const text = fs.readFileSync(portFile, 'utf8');
      return parseDevToolsActivePort(text);
    } catch (error) {
      if (error && error.code !== 'ENOENT') {
        // Windows can briefly hold the file while Edge is writing it.
        if (Date.now() >= deadline) throw error;
      }
    }
    if (Date.now() >= deadline) throw new Error(`Timed out waiting for ${portFile}`);
    await new Promise((resolve) => setTimeout(resolve, intervalMs));
  }
}

function assertLoopbackEndpoint(port) {
  if (!Number.isInteger(port) || port <= 0 || port > 65535) throw new Error(`Invalid ephemeral CDP port: ${port}`);
}

export function validateCdpWebSocketUrl(wsUrl, expectedPort) {
  let parsed;
  try {
    parsed = new URL(wsUrl);
  } catch {
    throw new Error(`Invalid CDP WebSocket URL: ${wsUrl}`);
  }
  if (parsed.protocol !== 'ws:') throw new Error(`CDP WebSocket URL must use ws: ${wsUrl}`);
  if (parsed.hostname !== '127.0.0.1' && parsed.hostname !== 'localhost') {
    throw new Error(`CDP WebSocket host must be loopback: ${wsUrl}`);
  }
  if (Number(parsed.port) !== expectedPort) throw new Error(`CDP WebSocket port mismatch: ${wsUrl}`);
  // Normalize localhost to the explicit loopback IPv4 literal.
  const normalized = new URL(parsed.href);
  normalized.hostname = '127.0.0.1';
  return normalized.href;
}

export async function fetchCdpJson(port, pathname, { timeoutMs = 2000 } = {}) {
  assertLoopbackEndpoint(port);
  const response = await fetch(`http://127.0.0.1:${port}${pathname}`, { signal: AbortSignal.timeout(timeoutMs) });
  if (!response.ok) throw new Error(`CDP HTTP ${pathname} returned ${response.status}`);
  return response.json();
}

export async function getCdpBrowserInfo(port) {
  return fetchCdpJson(port, '/json/version');
}

export async function waitForCdpPageTarget(port, { timeoutMs = 15000, intervalMs = 100 } = {}) {
  assertLoopbackEndpoint(port);
  const deadline = Date.now() + timeoutMs;
  let lastError = null;
  for (;;) {
    try {
      const targets = await fetchCdpJson(port, '/json/list');
      const page = Array.isArray(targets)
        ? targets.find((target) => target && target.type === 'page' && typeof target.webSocketDebuggerUrl === 'string')
        : null;
      if (page) return { ...page, webSocketDebuggerUrl: validateCdpWebSocketUrl(page.webSocketDebuggerUrl, port) };
      lastError = new Error('No page target with a CDP WebSocket URL yet');
    } catch (error) {
      lastError = error;
    }
    if (Date.now() >= deadline) throw new Error(`Timed out waiting for a CDP page target: ${lastError?.message ?? 'unknown error'}`);
    await new Promise((resolve) => setTimeout(resolve, intervalMs));
  }
}

export function launchHeadlessEdge({ edgePath, profileDir, windowSize, initialUrl = 'about:blank' }) {
  if (typeof edgePath !== 'string' || path.basename(edgePath).toLowerCase() !== 'msedge.exe') {
    throw new Error(`Refusing to launch non-Edge executable: ${String(edgePath)}`);
  }
  if (!fs.existsSync(edgePath)) throw new Error(`Edge executable does not exist: ${edgePath}`);
  const args = buildEdgeLaunchArgs({ profileDir, windowSize, initialUrl });
  const child = spawn(edgePath, args, {
    stdio: ['ignore', 'pipe', 'pipe'],
    windowsHide: true,
    shell: false,
  });
  let stderr = '';
  child.stderr?.on('data', (chunk) => {
    stderr = (stderr + chunk.toString('utf8')).slice(-20000);
  });
  child.stdout?.on('data', () => {});
  return { child, args, stderrText: () => stderr };
}

export async function stopEdgeProcess(child) {
  if (!child || child.exitCode !== null) return;
  await new Promise((resolve) => {
    let settled = false;
    const done = () => {
      if (settled) return;
      settled = true;
      resolve();
    };
    child.once('exit', done);
    try { child.kill(); } catch { done(); }
    setTimeout(async () => {
      if (settled || child.exitCode !== null) { done(); return; }
      try {
        if (child.pid && process.platform === 'win32') {
          await new Promise((res) => execFile('taskkill', ['/PID', String(child.pid), '/T', '/F'], { windowsHide: true }, () => res()));
        } else {
          try { child.kill('SIGKILL'); } catch { /* already gone */ }
        }
      } catch { /* best effort */ }
      setTimeout(done, 250);
    }, 1500).unref?.();
  });
}
