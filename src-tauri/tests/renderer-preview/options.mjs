// CLI option parsing and validation for the isolated renderer preview capture
// driver. Enforces baseline-expanded-only runs, bounded widths/themes/rows,
// and output path isolation (repository screenshots directory or temp only).

import os from 'node:os';
import path from 'node:path';
import { REPO_ROOT } from './dataset.mjs';
import { THEME_IDS } from './constants.mjs';
import { TARGET_ROWS, MODES, STATES, COLLAPSE_METHODS } from './scenarios.mjs';

export function defaultScreenshotsDir(repoRoot = REPO_ROOT) {
  return path.join(repoRoot, 'docs', 'agent-reference', 'card-collapse', 'screenshots');
}

export function isPathInside(candidate, base) {
  const resolvedCandidate = path.resolve(candidate);
  const resolvedBase = path.resolve(base);
  if (resolvedCandidate === resolvedBase) return true;
  const prefix = resolvedBase.endsWith(path.sep) ? resolvedBase : resolvedBase + path.sep;
  const caseAdjusted = process.platform === 'win32'
    ? [resolvedCandidate.toLowerCase(), prefix.toLowerCase()]
    : [resolvedCandidate, prefix];
  return caseAdjusted[0].startsWith(caseAdjusted[1]);
}

function parseIntegerList(raw, label) {
  const parts = String(raw).split(',').map((part) => part.trim()).filter(Boolean);
  if (parts.length === 0) throw new Error(`--${label} requires at least one value`);
  return parts.map((part) => {
    if (!/^\d+$/.test(part)) throw new Error(`--${label} contains a non-integer value: ${part}`);
    return Number.parseInt(part, 10);
  });
}

export function parseCliArgs(argv) {
  const options = {
    allowHeadlessEdge: false,
  };
  for (let index = 0; index < argv.length; index += 1) {
    const token = argv[index];
    if (!token.startsWith('--')) throw new Error(`Unexpected argument: ${token}`);
    const equals = token.indexOf('=');
    const name = equals >= 0 ? token.slice(2, equals) : token.slice(2);
    let value = equals >= 0 ? token.slice(equals + 1) : null;
    const takeValue = () => {
      if (value !== null) return value;
      index += 1;
      if (index >= argv.length) throw new Error(`Missing value for --${name}`);
      value = argv[index];
      return value;
    };
    switch (name) {
      case 'allow-headless-edge':
        if (value !== null) throw new Error('--allow-headless-edge takes no value');
        options.allowHeadlessEdge = true;
        break;
      case 'mode': options.mode = takeValue(); break;
      case 'state': options.state = takeValue(); break;
      case 'states': options.states = takeValue().split(',').map((item) => item.trim()).filter(Boolean); break;
      case 'collapse-method': options.collapseMethod = takeValue(); break;
      case 'widths': options.widths = parseIntegerList(takeValue(), 'widths'); break;
      case 'themes': options.themes = takeValue().split(',').map((item) => item.trim()).filter(Boolean); break;
      case 'rows': options.rows = parseIntegerList(takeValue(), 'rows'); break;
      case 'height': options.baseHeight = Number.parseInt(takeValue(), 10); break;
      case 'out': options.outDir = takeValue(); break;
      case 'prefix': options.prefix = takeValue(); break;
      default: throw new Error(`Unknown option: --${name}`);
    }
  }
  return options;
}

export function validateOptions(raw, { repoRoot = REPO_ROOT, tempBase = os.tmpdir() } = {}) {
  if (!raw || typeof raw !== 'object') throw new Error('Options object is required');
  const mode = raw.mode ?? 'baseline';
  if (!MODES.includes(mode)) throw new Error(`Invalid --mode: ${mode} (expected ${MODES.join('|')})`);
  const states = raw.states ?? (raw.state !== undefined ? [raw.state] : ['expanded']);
  if (!Array.isArray(states) || states.length === 0) throw new Error('At least one state is required');
  for (const candidate of states) {
    if (!STATES.includes(candidate)) throw new Error(`Invalid --state: ${candidate} (expected ${STATES.join('|')})`);
  }
  if (new Set(states).size !== states.length) throw new Error('Duplicate state');
  if (mode === 'baseline' && states.some((candidate) => candidate !== 'expanded')) throw new Error('Baseline mode captures expanded states only');
  const state = states[0];
  const collapseMethod = raw.collapseMethod ?? 'storage';
  if (!COLLAPSE_METHODS.includes(collapseMethod)) throw new Error(`Invalid --collapse-method: ${collapseMethod}`);

  const widths = raw.widths ?? [1280];
  if (!Array.isArray(widths) || widths.length === 0) throw new Error('At least one viewport width is required');
  for (const width of widths) {
    if (!Number.isInteger(width) || width < 320 || width > 3840) throw new Error(`Invalid viewport width: ${width} (expected 320..3840)`);
  }
  if (new Set(widths).size !== widths.length) throw new Error('Duplicate viewport width');

  const themes = raw.themes ?? ['classic'];
  if (!Array.isArray(themes) || themes.length === 0) throw new Error('At least one theme is required');
  for (const theme of themes) {
    if (!THEME_IDS.includes(theme)) throw new Error(`Unknown theme: ${theme} (expected ${THEME_IDS.join('|')})`);
  }
  if (new Set(themes).size !== themes.length) throw new Error('Duplicate theme');

  const rows = raw.rows ?? TARGET_ROWS.map((row) => row.row);
  if (!Array.isArray(rows) || rows.length === 0) throw new Error('At least one target row is required');
  for (const row of rows) {
    if (!Number.isInteger(row) || !TARGET_ROWS.some((target) => target.row === row)) throw new Error(`Invalid target row: ${row}`);
  }
  if (new Set(rows).size !== rows.length) throw new Error('Duplicate target row');

  const baseHeight = raw.baseHeight ?? 900;
  if (!Number.isInteger(baseHeight) || baseHeight < 480 || baseHeight > 4000) throw new Error(`Invalid base viewport height: ${baseHeight}`);

  const prefix = raw.prefix ?? (mode === 'baseline' ? 'before' : 'after');
  if (!['before', 'after'].includes(prefix)) throw new Error(`Invalid --prefix: ${prefix} (expected before|after)`);
  if (mode === 'baseline' && prefix !== 'before') throw new Error('Baseline mode requires --prefix before');

  const defaultOut = defaultScreenshotsDir(repoRoot);
  const outDir = path.resolve(raw.outDir ?? defaultOut);
  if (!isPathInside(outDir, defaultOut) && !isPathInside(outDir, tempBase)) {
    throw new Error(`Refusing --out outside the screenshots directory or temp: ${outDir}`);
  }
  if (!raw.allowHeadlessEdge) throw new Error('Live Edge capture requires explicit --allow-headless-edge');

  return {
    mode,
    state,
    states,
    collapseMethod,
    widths,
    themes,
    rows,
    baseHeight,
    prefix,
    outDir,
    allowHeadlessEdge: true,
  };
}

export function parseAndValidate(argv, opts = {}) {
  return validateOptions(parseCliArgs(argv), opts);
}
