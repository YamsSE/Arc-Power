#!/usr/bin/env node
// Arc Power WebView2 CDP verification driver.
//
// Replaces the Electron-only src/main/ui-verify.js for an agreed suite subset
// by driving the real WebView2 frontend of
//   arc-power-tauri.exe --mock --ui-test-port=<port>
// over the Chrome DevTools Protocol. Node 22+ built-ins only.
//
// Usage:
//   node src-tauri/tests/webview2/verify.mjs [options]
//
// Options:
//   --port <n>        CDP port passed to the host (default 9347)
//   --suites <list>   Comma list or 'all' (default all: dashboard,tuning,monitoring,profiles)
//   --evidence <dir>  Evidence directory (default %TEMP%/arcpower-webview2-evidence/<stamp>)
//   --exe <path>      Host executable (default src-tauri/target/debug then release)
//   --timeout <ms>    Endpoint/step timeout budget (default 30000)
//   --seed <file>     JSON object merged into the isolated settings.json before launch
//   --keep            Keep the isolated mock root after the run
//   --self-check      Validate CLI/suite definitions without launching the host
//   --help            Show this help
//   scroll-restoration is opt-in and is excluded from --suites all
//
// The launcher requests mock mode and isolates the initial data directories.
// This does not establish CDP endpoint ownership or prove all mock actions safe.

import { existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

import { CdpClient } from './cdp.mjs';
import { createMockRoot, launchHost, resolveExecutable, seedSettings, setRecoveredRetestFixture } from './launch.mjs';
import { SUITES } from './suites.mjs';

const HERE = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(HERE, '..', '..', '..');
const DEFAULT_SUITES = ['dashboard', 'tuning', 'monitoring', 'profiles'];
// Explicit --suites scroll-restoration still selects it. 'all' must not.
const EXCLUDED_FROM_ALL = new Set(['scroll-restoration']);

function usage() {
  return readFileSync(fileURLToPath(import.meta.url), 'utf8')
    .split('\n').slice(0, 31).filter((line) => line.startsWith('//')).map((line) => line.slice(3)).join('\n');
}

function parseArgs(argv) {
  const options = {
    port: 9347,
    suites: [...DEFAULT_SUITES],
    evidence: null,
    exe: null,
    timeout: 30000,
    seed: null,
    keep: false,
    help: false,
    selfCheck: false,
  };
  for (let index = 0; index < argv.length; index++) {
    const arg = argv[index];
    const next = () => {
      const value = argv[++index];
      if (value === undefined) throw new Error(`${arg} expects a value`);
      return value;
    };
    switch (arg) {
      case '--port': options.port = Number(next()); break;
      case '--suites': {
        const value = next();
        options.suites = value === 'all'
          ? Object.keys(SUITES).filter((name) => !EXCLUDED_FROM_ALL.has(name))
          : value.split(',').map((name) => name.trim()).filter(Boolean);
        break;
      }
      case '--evidence': options.evidence = next(); break;
      case '--exe': options.exe = next(); break;
      case '--timeout': options.timeout = Number(next()); break;
      case '--seed': options.seed = next(); break;
      case '--keep': options.keep = true; break;
      case '--self-check': options.selfCheck = true; break;
      case '--help':
      case '-h': options.help = true; break;
      default: throw new Error(`unknown argument '${arg}'`);
    }
  }
  if (!Number.isInteger(options.port) || options.port < 1024 || options.port > 65535) throw new Error('--port must be an integer in 1024..65535 (the host rejects other ports)');
  if (!Number.isFinite(options.timeout) || options.timeout < 1000) throw new Error('--timeout must be milliseconds >= 1000');
  if (options.suites.length === 0) throw new Error('--suites selected no suite');
  for (const name of options.suites) {
    if (!SUITES[name]) throw new Error(`unknown suite '${name}' (known: ${Object.keys(SUITES).join(', ')})`);
  }
  return options;
}

function loadSeed(seedPath) {
  if (!seedPath) return null;
  const parsed = JSON.parse(readFileSync(seedPath, 'utf8'));
  if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) throw new Error('--seed must contain a JSON object');
  return parsed;
}

function selfCheck(options) {
  let exe;
  try {
    exe = resolveExecutable({ exe: options.exe, repoRoot: REPO_ROOT });
  } catch (error) {
    exe = `unresolved (${error.message.split('\n')[0]})`;
  }
  console.log('Arc Power WebView2 CDP driver self-check');
  console.log(`  node:        ${process.version}`);
  console.log(`  WebSocket:   ${typeof WebSocket === 'function' ? 'available' : 'MISSING (Node 22+ required)'}`);
  console.log(`  repo root:   ${REPO_ROOT}`);
  console.log(`  host exe:    ${exe}`);
  console.log(`  port:        ${options.port}`);
  console.log(`  timeout:     ${options.timeout} ms`);
  console.log(`  seed:        ${options.seed ? `validated JSON (${loadSeed(options.seed) ? 'object' : 'empty'})` : 'none'}`);
  for (const name of options.suites) {
    console.log(`  suite ${name.padEnd(11)} ${SUITES[name].steps.length} step(s) - ${SUITES[name].description}`);
  }
  if (typeof WebSocket !== 'function') throw new Error('this Node runtime has no global WebSocket');
  console.log('SELF-CHECK OK');
}

function consoleArgText(arg) {
  if (!arg) return '';
  if ('value' in arg) return typeof arg.value === 'string' ? arg.value : JSON.stringify(arg.value);
  return arg.description ?? arg.type ?? '';
}

async function settleBoot(cdp, timeoutMs) {
  const deadline = Date.now() + Math.max(5000, Math.min(timeoutMs, 20000));
  let cardSeenAt = 0;
  for (;;) {
    const state = await cdp.evaluate(`(() => ({
      title: document.querySelector('.modal .modal-title')?.textContent ?? '',
      cards: document.querySelectorAll('.card-grid .device-card').length,
    }))()`);
    if (state.title === 'Warranty waiver') {
      const buttons = await cdp.evaluate(`Array.from(document.querySelectorAll('.modal button')).map((button) => ({
        text: (button.textContent ?? '').trim(),
        ghost: button.classList.contains('btn-ghost'),
        danger: button.classList.contains('btn-danger'),
        primary: button.classList.contains('btn-primary'),
      }))`);
      const choice = buttons.find((button) => button.ghost) ? 'btn-ghost'
        : buttons.find((button) => button.primary) ? 'btn-primary'
        : buttons.find((button) => button.danger) ? 'btn-danger' : null;
      if (!choice) return { appeared: true, closedWith: null, note: 'boot waiver prompt had no clickable button' };
      await cdp.evaluate(`document.querySelector('.modal button.${choice}')?.click()`);
      await cdp.waitFor(`!document.querySelector('.modal')`, { timeoutMs: 5000, description: 'boot waiver prompt to close' });
      return { appeared: true, closedWith: choice, buttons };
    }
    if (state.cards > 0) {
      if (!cardSeenAt) cardSeenAt = Date.now();
      if (Date.now() - cardSeenAt > 1500) return { appeared: false, closedWith: null };
    }
    if (Date.now() >= deadline) return { appeared: false, closedWith: null, note: 'no boot waiver prompt within the settle window' };
    await new Promise((resolve) => setTimeout(resolve, 100));
  }
}

async function runStep(context, step) {
  const started = Date.now();
  try {
    const detail = await step.run(context);
    if (detail && typeof detail === 'object' && 'skip' in detail) {
      return { name: step.name, status: 'skip', detail: String(detail.skip), durationMs: Date.now() - started };
    }
    return { name: step.name, status: 'pass', detail: typeof detail === 'string' ? detail : '', durationMs: Date.now() - started };
  } catch (error) {
    return { name: step.name, status: 'fail', detail: error.message, durationMs: Date.now() - started };
  }
}

function pngSize(buffer) {
  if (buffer.length < 24 || buffer.toString('ascii', 1, 4) !== 'PNG') return { width: null, height: null };
  return { width: buffer.readUInt32BE(16), height: buffer.readUInt32BE(20) };
}

async function captureEvidence(cdp, evidenceDir, suite, failed) {
  const png = await cdp.screenshot({ width: 1280, height: 820 });
  const file = path.join(evidenceDir, `${suite}-${failed ? 'failure' : 'key'}.png`);
  writeFileSync(file, png);
  const size = pngSize(png);
  return { path: file, width: size.width, height: size.height, requested: { width: 1280, height: 820 } };
}

function renderLog(summary) {
  const lines = [
    'Arc Power WebView2 CDP verification',
    `started:   ${summary.startedAt}`,
    `finished:  ${summary.finishedAt ?? '(running)'}`,
    `exe:       ${summary.exe ?? '(none)'}`,
    `port:      ${summary.port}`,
    `mock root: ${summary.mockRoot ?? '(none)'}`,
    `user agent: ${summary.userAgent ?? '(unknown)'}`,
    `boot waiver: ${summary.boot ? JSON.stringify(summary.boot) : '(not settled)'}`,
    '',
  ];
  for (const suite of summary.suites) {
    lines.push(`[${suite.name}] ${suite.status.toUpperCase()} - ${suite.description}`);
    for (const step of suite.steps) {
      lines.push(`  ${step.status.toUpperCase().padEnd(4)} ${step.name} (${step.durationMs} ms)${step.detail ? ` - ${step.detail}` : ''}`);
    }
    if (suite.screenshot) lines.push(`  screenshot: ${suite.screenshot.path} (${suite.screenshot.width}x${suite.screenshot.height})`);
    lines.push('');
  }
  for (const warning of summary.warnings ?? []) lines.push(`WARN ${warning}`);
  if (summary.console?.length) {
    lines.push('Console output captured (last entries):');
    for (const entry of summary.console.slice(-20)) lines.push(`  ${entry.kind}/${entry.type ?? '-'}: ${entry.text}`);
  }
  if (summary.error) lines.push(`FATAL ${summary.error}`);
  lines.push(`failures: ${summary.failures}`);
  return `${lines.join('\n')}\n`;
}

async function run(options) {
  const startedAt = new Date();
  const stamp = startedAt.toISOString().replace(/[:.]/g, '-');
  const evidenceDir = path.resolve(options.evidence ?? path.join(os.tmpdir(), 'arcpower-webview2-evidence', stamp));
  mkdirSync(evidenceDir, { recursive: true });
  const seed = loadSeed(options.seed);
  const exe = resolveExecutable({ exe: options.exe, repoRoot: REPO_ROOT });
  const mockRoot = createMockRoot();
  const seededFile = seedSettings(mockRoot, seed);
  const summary = {
    startedAt: startedAt.toISOString(),
    exe,
    port: options.port,
    mockRoot,
    evidence: evidenceDir,
    seededFile,
    userAgent: null,
    boot: null,
    suites: [],
    console: [],
    warnings: [],
    failures: 0,
  };
  let host = null;
  let cdp = null;
  let exitCode = 1;
  try {
    host = await launchHost({ exe, port: options.port, mockRoot, timeoutMs: options.timeout });
    cdp = await CdpClient.connect(host.target.webSocketDebuggerUrl, { timeoutMs: options.timeout });
    await cdp.send('Runtime.enable');
    await cdp.send('Page.enable');
    const consoleEntries = [];
    cdp.on('Runtime.consoleAPICalled', (params) => consoleEntries.push({
      kind: 'console',
      type: params.type,
      text: (params.args ?? []).map(consoleArgText).join(' '),
      timestamp: params.timestamp,
    }));
    cdp.on('Runtime.exceptionThrown', (params) => consoleEntries.push({
      kind: 'exception',
      text: params.exceptionDetails?.exception?.description ?? params.exceptionDetails?.text ?? 'exception',
      timestamp: params.timestamp,
    }));
    await cdp.waitFor(`document.readyState === 'complete' || document.readyState === 'interactive'`, { timeoutMs: options.timeout, description: 'document ready' });
    summary.userAgent = await cdp.evaluate('navigator.userAgent');
    summary.boot = await settleBoot(cdp, options.timeout);
    const context = { cdp, timeoutMs: options.timeout, boot: summary.boot,
      setRecoveredRetestFixture: fixture => setRecoveredRetestFixture(mockRoot, fixture) };
    for (const name of options.suites) {
      const suite = SUITES[name];
      const steps = [];
      let failed = false;
      for (const step of suite.steps) {
        const record = await runStep(context, step);
        steps.push(record);
        console.log(`[${name}] ${record.status.toUpperCase().padEnd(4)} ${record.name} (${record.durationMs} ms)${record.detail ? ` - ${record.detail}` : ''}`);
        if (record.status === 'fail') { failed = true; break; }
      }
      let screenshot = null;
      try {
        screenshot = await captureEvidence(cdp, evidenceDir, name, failed);
        if (screenshot.width !== 1280 || screenshot.height !== 820) {
          summary.warnings.push(`${name} screenshot is ${screenshot.width}x${screenshot.height} (requested 1280x820)`);
        }
      } catch (error) {
        summary.warnings.push(`screenshot for ${name} failed: ${error.message}`);
      }
      summary.suites.push({ name, description: suite.description, status: failed ? 'fail' : 'pass', steps, screenshot });
      if (failed) summary.failures++;
    }
    summary.console = consoleEntries.slice(-200);
    exitCode = summary.failures === 0 ? 0 : 1;
  } catch (error) {
    summary.error = error.message;
    if (host) summary.host = { exit: host.exitInfo(), stdout: host.stdoutTail(), stderr: host.stderrTail() };
    console.error(`[driver] FATAL ${error.message}`);
    if (host?.stderrTail()) console.error(`[host stderr]\n${host.stderrTail()}`);
  } finally {
    summary.finishedAt = new Date().toISOString();
    if (cdp) cdp.close();
    if (host) await host.stop();
    if (!options.keep) {
      // WebView2 cache handles can outlive the killed process tree briefly;
      // retry instead of turning cleanup into a driver failure.
      try { rmSync(mockRoot, { recursive: true, force: true, maxRetries: 10, retryDelay: 250 }); }
      catch (error) { summary.warnings.push(`could not remove the mock root ${mockRoot}: ${error.message}`); console.warn(`WARN could not remove the mock root ${mockRoot}: ${error.message}`); }
    } else console.log(`Mock root kept: ${mockRoot}`);
    writeFileSync(path.join(evidenceDir, 'summary.json'), JSON.stringify(summary, null, 2));
    writeFileSync(path.join(evidenceDir, 'steps.log'), renderLog(summary));
    console.log(`\nEvidence: ${evidenceDir}`);
  }
  return exitCode;
}

async function main() {
  let options;
  try {
    options = parseArgs(process.argv.slice(2));
  } catch (error) {
    console.error(`verify: ${error.message}`);
    console.error('Run with --help for usage.');
    process.exitCode = 2;
    return;
  }
  if (options.help) { console.log(usage()); return; }
  if (options.selfCheck) {
    try { selfCheck(options); } catch (error) { console.error(`verify: ${error.message}`); process.exitCode = 1; }
    return;
  }
  process.exitCode = await run(options);
}

await main();
