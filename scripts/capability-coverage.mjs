// Capability coverage guard for Tauri windows.
//
// A capability file grants its permissions only to windows whose label is
// matched by one of its "windows" globs. A window that no capability matches
// still opens and renders, but every capability-gated API fails at runtime:
// the packaged 1.4.0 build shipped an inert custom tray menu because
// capabilities/main.json listed every auxiliary role except "tray-menu-*", so
// plugin:event|listen was denied and the renderer silently fell back to the
// native menu. The unit suite could not see it; only a binary inspection did.
//
// The guard enumerates the labels the host actually creates, unions the globs
// declared across src-tauri/capabilities/*.json, and refuses to build when a
// label is unmatched. The labels come from the creation sites themselves, never
// from a sample: literal labels passed to a window creator, "*_LABEL"
// constants, and generated families whose seed is parsed from the counter the
// label is built from and from the format! template that renders it. A label
// the guard cannot resolve is an error, because an unenumerated window is
// exactly the defect this guards.
//
// Residual (deliberate, not fixed here): the union of the globs is used, not a
// per-window permission table. A glob that covers one window of a role also
// counts for every other window of that role, and labels built from runtime
// strings (the compatibility "create-auxiliary" bridge) are only sampled
// through the role family the declaring creation sites establish. Both are
// separate decisions: the globs must cover the families, not every possible id.
import { existsSync, readFileSync, readdirSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const projectRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');

// Every place the host creates a WebView window. Both take the label as the
// second argument: WebviewWindowBuilder::new(app, label, url) and
// create_auxiliary_window(app, label, role, ...).
const WINDOW_CREATORS = ['WebviewWindowBuilder::new', 'create_auxiliary_window'];

/// The one helper every auxiliary window is built through. It rejects a label
/// whose role prefix roles::role does not accept, so a label is only real when
/// it came from this helper's callers (or the main window's own builder).
const AUXILIARY_HELPER = 'create_auxiliary_window';

/// Tauri window globs support "*" (any run of characters) and "?" (one
/// character), not exact-string equality.
export function matchesWindowGlob(glob, label) {
  const source = glob.replace(/[.*+?^${}()|[\]\\]/g, '\\$&').replace(/\\\*/g, '.*').replace(/\\\?/g, '.');
  return new RegExp('^' + source + '$').test(label);
}

/// Labels no glob matches, in input order.
export function uncoveredWindowLabels(windowGlobs, labels) {
  return labels.filter((label) => !windowGlobs.some((glob) => matchesWindowGlob(glob, label)));
}

/// A capability must name its windows explicitly. An omitted or empty list
/// would make the guard reason about Tauri's platform-wide default instead of
/// the declared intent, so it is refused rather than guessed.
export function capabilityWindowGlobs(capability, source = 'capability') {
  if (!Array.isArray(capability.windows) || capability.windows.length === 0) {
    throw new Error(source + ' must declare a non-empty "windows" array');
  }
  for (const glob of capability.windows) {
    if (typeof glob !== 'string' || glob.length === 0) throw new Error(source + ' declares an invalid window glob');
  }
  return capability.windows;
}

/// End (exclusive) of the string, raw-string or char literal starting at index,
/// or -1 when no literal starts there. Lifetimes ("'static") are left alone.
function stringLiteralEnd(source, index) {
  const char = source[index];
  if (char === 'r') {
    const raw = /^r(#*)"/.exec(source.slice(index, index + 8));
    if (raw) {
      const terminator = '"' + raw[1];
      const end = source.indexOf(terminator, index + 2 + raw[1].length);
      return end === -1 ? source.length : end + terminator.length;
    }
    return -1;
  }
  if (char === '"') {
    let cursor = index + 1;
    while (cursor < source.length) {
      if (source[cursor] === '\\') { cursor += 2; continue; }
      if (source[cursor] === '"') return cursor + 1;
      cursor += 1;
    }
    return source.length;
  }
  if (char === "'") {
    if (source[index + 1] === '\\') {
      let cursor = index + 2;
      while (cursor < source.length) {
        if (source[cursor] === '\\') { cursor += 2; continue; }
        if (source[cursor] === "'") return cursor + 1;
        cursor += 1;
      }
      return source.length;
    }
    if (source[index + 1] !== '\n' && source[index + 2] === "'") return index + 3;
  }
  return -1;
}

/// A copy of a Rust source with comments blanked and every other byte kept in
/// place. Parsing comments away (instead of guessing from a "//" prefix) is what
/// keeps a URL literal from hiding a real call and a commented-out declaration
/// from being read as code. Offsets match the original source, so literals can
/// still be read from the untouched text.
export function stripRustComments(source) {
  let output = '';
  let index = 0;
  while (index < source.length) {
    if (source.startsWith('//', index)) {
      const end = source.indexOf('\n', index);
      const stop = end === -1 ? source.length : end;
      output += ' '.repeat(stop - index);
      index = stop;
      continue;
    }
    if (source.startsWith('/*', index)) {
      let depth = 0;
      let cursor = index;
      while (cursor < source.length) {
        if (source.startsWith('/*', cursor)) { depth += 1; cursor += 2; continue; }
        if (source.startsWith('*/', cursor)) { depth -= 1; cursor += 2; if (depth === 0) break; continue; }
        cursor += 1;
      }
      output += source.slice(index, cursor).replace(/[^\n]/g, ' ');
      index = cursor;
      continue;
    }
    const literalEnd = stringLiteralEnd(source, index);
    if (literalEnd !== -1) {
      output += source.slice(index, literalEnd);
      index = literalEnd;
      continue;
    }
    output += source[index];
    index += 1;
  }
  return output;
}

export function parseAuxiliaryRoles(rolesSource) {
  const source = stripRustComments(rolesSource);
  const list = source.match(/pub const AUXILIARY:\s*&\[&str\]\s*=\s*&\[([\s\S]*?)\];/);
  if (!list) throw new Error('Cannot find AUXILIARY in src-tauri/src/roles.rs');
  const roles = [...list[1].matchAll(/"([^"]+)"/g)].map((match) => match[1]);
  if (roles.length === 0) throw new Error('AUXILIARY lists no roles');
  return roles;
}

const STRING_CONST_TYPE = /^&(?:\s*'static)?\s*str$/;

/// Window labels live in "*_LABEL" string constants. Plain ROLE-like constants
/// hold role names, not labels, and are deliberately excluded; numeric limits
/// such as MAX_ROW_LABEL are not labels either.
export function parseLabelConstants(source) {
  const text = stripRustComments(source);
  const constants = [];
  for (const declaration of text.matchAll(/\bconst\s+([A-Z][A-Z0-9_]*)\s*:\s*([^=;]+?)\s*=\s*([^;]*);/g)) {
    const [, name, type, value] = declaration;
    if (name !== 'LABEL' && !name.endsWith('_LABEL')) continue;
    if (!STRING_CONST_TYPE.test(type.trim())) continue;
    const literal = value.trim().match(/^"([^"]*)"$/);
    if (literal) {
      constants.push({ name, label: literal[1] });
      continue;
    }
    throw new Error('Unrecognized window label constant ' + name + ' = ' + value.trim()
      + '; capability coverage can only resolve const NAME: &str = "label";'
      + ' a static-str type, concat! or raw string would hide the label from the guard');
  }
  return constants;
}
/// Split the argument list of a call whose "(" sits at openIndex, at top-level
/// commas only, so nested calls and string literals cannot confuse it.
function callArguments(source, openIndex) {
  const args = [];
  let current = '';
  let depth = 0;
  let quoted = false;
  for (let index = openIndex + 1; index < source.length; index += 1) {
    const char = source[index];
    if (quoted) {
      current += char;
      if (char === '"' && source[index - 1] !== '\\') quoted = false;
      continue;
    }
    if (char === '"') {
      quoted = true;
      current += char;
      continue;
    }
    if (char === '(') {
      depth += 1;
      current += char;
      continue;
    }
    if (char === ')') {
      if (depth === 0) {
        args.push(current.trim());
        return args;
      }
      depth -= 1;
      current += char;
      continue;
    }
    if (char === ',' && depth === 0) {
      args.push(current.trim());
      current = '';
      continue;
    }
    current += char;
  }
  return null;
}

/// Index of the matching close delimiter, skipping literal contents so a brace
/// inside a format! string cannot unbalance a function body.
function balancedIndex(source, openIndex, open, close) {
  let depth = 0;
  for (let index = openIndex; index < source.length; index += 1) {
    const literalEnd = stringLiteralEnd(source, index);
    if (literalEnd !== -1) { index = literalEnd - 1; continue; }
    if (source[index] === open) depth += 1;
    else if (source[index] === close) {
      depth -= 1;
      if (depth === 0) return index;
    }
  }
  return -1;
}

function creatorPattern(creator) {
  return new RegExp(creator.replace(/::/g, '\\s*::\\s*') + '\\s*\\(', 'g');
}

/// Every call (not the definition) to a window creator, as source offsets.
function creatorCalls(source, creator) {
  const calls = [];
  for (const match of source.matchAll(creatorPattern(creator))) {
    const lineStart = source.lastIndexOf('\n', match.index) + 1;
    const prefix = source.slice(lineStart, match.index);
    if (/^\s*(?:pub(?:\([^)]*\))?\s+)?(?:async\s+)?fn\s+$/.test(prefix)) continue; // The definition itself.
    calls.push(match.index);
  }
  return calls;
}

/// The function a call sits in, so the auxiliary helper's own builder call can
/// be told apart from a direct builder call anywhere else.
function enclosingFunctionName(source, index) {
  let name = null;
  for (const match of source.matchAll(/\bfn\s+([A-Za-z_][A-Za-z0-9_]*)/g)) {
    if (match.index > index) break;
    name = match[1];
  }
  return name;
}

function functionBodies(source, name) {
  const pattern = new RegExp('\\bfn\\s+' + name + '\\b', 'g');
  const bodies = [];
  for (const match of source.matchAll(pattern)) {
    const open = source.indexOf('(', match.index + match[0].length);
    if (open === -1) continue;
    const close = balancedIndex(source, open, '(', ')');
    if (close === -1) continue;
    const brace = source.indexOf('{', close);
    if (brace === -1) continue;
    const end = balancedIndex(source, brace, '{', '}');
    if (end === -1) continue;
    bodies.push({ start: brace, end });
  }
  return bodies;
}

/// format! templates inside a function body. A body with several is ambiguous
/// for a label, so the caller refuses instead of guessing which one it returns.
function formatTemplates(source, body) {
  const templates = [];
  for (const match of source.slice(body.start, body.end).matchAll(/format!\s*\(/g)) {
    const open = body.start + match.index + match[0].length - 1;
    const args = callArguments(source, open);
    if (!args || args.length === 0) throw new Error('Cannot read a format! window label template');
    templates.push(args[0]);
  }
  return templates;
}

function fileContext(source) {
  const constants = new Map();
  for (const match of source.matchAll(/\bconst\s+([A-Z][A-Z0-9_]*)\s*:\s*&(?:\s*'static)?\s*str\s*=\s*"([^"]*)";/g)) {
    constants.set(match[1], match[2]);
  }
  const counters = new Map();
  for (const match of source.matchAll(
    /\b(?:static|const)\s+([A-Z][A-Z0-9_]*)\s*:\s*[^=;]+=\s*[^;]*?\bAtomic(?:U64|I64|U32|I32|Usize|Isize)::new\(\s*([0-9][0-9_]*)\s*\)/g)) {
    counters.set(match[1], match[2].replaceAll('_', ''));
  }
  const bindings = new Map();
  for (const match of source.matchAll(/\blet\s+(?:mut\s+)?([a-z_][a-z0-9_]*)\s*=\s*([^;]+);/g)) {
    if (!bindings.has(match[1])) bindings.set(match[1], []);
    bindings.get(match[1]).push(match[2].trim());
  }
  return { constants, counters, bindings };
}

/// Resolve one "{name}" placeholder to its value. A literal constant resolves
/// to that constant; a counter placeholder must be fed by an
/// Atomic*::new(<number>) seed, so the first real generation is the number the
/// host starts counting from. Anything else is an error, never a sample.
function resolveTemplate(template, source, context, sourceName) {
  const literal = template.trim().match(/^"((?:[^"\\]|\\.)*)"$/);
  if (!literal) {
    throw new Error('Unsupported format! window label template in ' + sourceName + ': ' + template.trim()
      + '; use a plain string literal template');
  }
  let generated = false;
  const label = literal[1].replace(/\{\{|\}\}|\{([^{}]*)\}/g, (whole, placeholder) => {
    if (whole === '{{') return '{';
    if (whole === '}}') return '}';
    if (!/^[A-Za-z_][A-Za-z0-9_]*$/.test(placeholder)) {
      throw new Error('Unsupported placeholder {' + placeholder + '} in a window label template in ' + sourceName);
    }
    if (context.constants.has(placeholder)) return context.constants.get(placeholder);
    const counter = new RegExp('\\blet\\s+' + placeholder + '\\s*=\\s*([A-Z][A-Z0-9_]*)\\.fetch_add\\(').exec(source);
    if (counter && context.counters.has(counter[1])) {
      generated = true;
      return context.counters.get(counter[1]);
    }
    throw new Error('Cannot resolve {' + placeholder + '} in the window label template ' + template.trim()
      + ' in ' + sourceName + '; the generation base is not a literal AtomicU64::new(<number>)');
  });
  return [{ label, generated }];
}

/// Resolve a label argument to the labels it can actually produce. Returns null
/// when nothing in this file explains it, which the caller treats as an error
/// unless the argument is the helper's own validated forwarding shape.
function resolveExpression(expression, source, context, sourceName, depth = 0, seen = new Set()) {
  if (depth > 6) throw new Error('Window label expression is too indirect in ' + sourceName + ': ' + expression);
  let expr = expression.trim();
  for (;;) {
    const next = expr.replace(/^&+/, '').trim().replace(/\.(?:as_str|as_ref|to_owned|to_string|clone)\(\)$/, '').trim();
    if (next === expr) break;
    expr = next;
  }
  const literal = expr.match(/^"([^"]*)"$/);
  if (literal) return [{ label: literal[1], generated: false }];
  // A binding such as `let target = target.to_owned();` refers back to itself;
  // it explains nothing about the label and is not an error on its own.
  if (seen.has(expr)) return null;
  seen.add(expr);

  if (/^format!\s*\(/.test(expr)) {
    const args = callArguments(expr, expr.search(/\(/));
    if (!args || args.length !== 1) {
      throw new Error('Unsupported format! window label in ' + sourceName + ': ' + expr);
    }
    return resolveTemplate(args[0], source, context, sourceName);
  }

  if (/^[A-Za-z_][A-Za-z0-9_]*$/.test(expr)) {
    if (context.constants.has(expr)) return [{ label: context.constants.get(expr), generated: false }];
    const resolved = [];
    for (const binding of context.bindings.get(expr) || []) {
      const entries = resolveExpression(binding, source, context, sourceName, depth + 1, seen);
      if (entries) resolved.push(...entries);
    }
    if (resolved.length === 0) return null;
    const distinct = [...new Set(resolved.map((entry) => entry.label))];
    if (distinct.length > 1) {
      throw new Error('Window label variable ' + expr + ' has several possible labels in ' + sourceName + ': '
        + distinct.join(', ') + '; use one *_LABEL constant so coverage is unambiguous');
    }
    return resolved;
  }

  const call = expr.match(/^([a-z_][a-z0-9_:]*)\s*\(/);
  if (call) {
    const name = call[1].split('::').pop();
    const bodies = functionBodies(source, name);
    if (bodies.length === 0) return null;
    const templates = [...new Set(bodies.flatMap((body) => formatTemplates(source, body)))];
    if (templates.length === 0) return null;
    if (templates.length > 1) {
      throw new Error(name + ' in ' + sourceName + ' builds its window label from several format! templates ('
        + templates.join(', ') + '); capability coverage cannot tell which one it returns');
    }
    return resolveTemplate(templates[0], source, context, sourceName);
  }
  return null;
}

/// A generated family is unbounded, so its seed is not one point: requiring the
/// next generation too means an exact glob cannot pass here and then start
/// failing one window generation later.
function successorLabel(label, sourceName) {
  if (!/\d$/.test(label)) {
    throw new Error('Generated window label ' + label + ' in ' + sourceName + ' does not end in a number');
  }
  return label.replace(/(\d+)$/, (digits) => (BigInt(digits) + 1n).toString());
}

function expandLabels(entries, sourceName) {
  const labels = new Set();
  for (const entry of entries) {
    labels.add(entry.label);
    if (entry.generated) labels.add(successorLabel(entry.label, sourceName));
  }
  return [...labels];
}

/// A role passed to the auxiliary helper must be one roles.rs declares, or the
/// helper rejects the window at runtime. A role read from a runtime value is
/// left to roles::role, which already validated it.
function checkAuxiliaryRole(args, context, roles, sourceName) {
  const raw = (args[2] || '').trim().replace(/^&+/, '').trim();
  if (!raw) return;
  const literal = raw.match(/^"([^"]*)"$/);
  const role = literal ? literal[1] : context.constants.get(raw);
  if (role === undefined) return;
  if (!roles.includes(role)) {
    throw new Error('Auxiliary window role ' + JSON.stringify(role) + ' in ' + sourceName
      + ' is not in roles::AUXILIARY; create_auxiliary_window rejects it at runtime');
  }
}

function createdLabelEntries(source, sourceName, roles, labelConstants) {
  if (!WINDOW_CREATORS.some((creator) => creatorPattern(creator).test(source))) return [];
  const context = fileContext(source);
  for (const { name, label } of labelConstants) if (!context.constants.has(name)) context.constants.set(name, label);
  const entries = [];
  for (const creator of WINDOW_CREATORS) {
    for (const index of creatorCalls(source, creator)) {
      const args = callArguments(source, index + source.slice(index).search(/\(/));
      if (!args || args.length < 2) {
        throw new Error('Cannot read the label argument of ' + creator + ' in ' + sourceName);
      }
      const argument = args[1];
      if (creator === AUXILIARY_HELPER) checkAuxiliaryRole(args, context, roles, sourceName);
      // The helper's own builder call builds the window for the label its
      // callers passed; those callers are enumerated below.
      if (argument === 'target' && creator !== AUXILIARY_HELPER && enclosingFunctionName(source, index) === AUXILIARY_HELPER) {
        continue;
      }
      const resolved = resolveExpression(argument, source, context, sourceName);
      if (resolved) {
        entries.push(...resolved);
        continue;
      }
      // Generic forwarding inside create_auxiliary(app, args): the label is a
      // runtime string and roles::role has already accepted it, so every
      // declared role can appear and each role is enumerated from its own
      // creation site.
      if (creator === AUXILIARY_HELPER && (args[2] || '').trim().replace(/^&+/, '').trim() === 'role') continue;
      throw new Error('Unrecognized window label argument ' + JSON.stringify(argument) + ' at ' + creator + ' in ' + sourceName
        + '; use a string literal, a *_LABEL constant or a format! built from a literal Atomic*::new(<number>) seed'
        + ' so capability coverage can verify it');
    }
  }
  return entries;
}

/// Every label a Rust source passes to a window creator.
export function windowCreationLabels(source, labelConstants, sourceName = 'source', roles = []) {
  const code = stripRustComments(source);
  return expandLabels(createdLabelEntries(code, sourceName, roles, labelConstants), sourceName);
}

/// Recursively read the native host sources so a creation site in any module is
/// scanned, not only the two files that happened to hold one in 1.4.0.
export function readHostSources(directory) {
  if (!existsSync(directory)) throw new Error('Missing native host source directory: ' + directory);
  const files = [];
  const visit = (current) => {
    const entries = readdirSync(current, { withFileTypes: true }).sort((left, right) => left.name.localeCompare(right.name));
    for (const entry of entries) {
      const full = path.join(current, entry.name);
      if (entry.isDirectory()) { visit(full); continue; }
      if (entry.isFile() && entry.name.endsWith('.rs')) files.push(full);
    }
  };
  visit(directory);
  if (files.length === 0) throw new Error('No Rust sources to scan in ' + directory);
  return files.map((file) => ({
    name: path.relative(directory, file).split(path.sep).join('/'),
    source: readFileSync(file, 'utf8'),
  }));
}

/// A rename, an alias or a different builder makes the creation sites invisible,
/// which would silently shrink the required set. Refuse instead.
export function assertCreatorSeams(sources) {
  const joined = sources.map(({ source }) => stripRustComments(source)).join('\n');
  if (/\bcreate_auxiliary_window\s+as\s+/.test(joined)) {
    throw new Error('create_auxiliary_window must not be imported under an alias;'
      + ' capability coverage would miss every window created through the alias');
  }
  for (const match of joined.matchAll(/WebviewWindowBuilder(?!\s*::\s*new\s*\()/g)) {
    throw new Error('Unsupported window builder in the native sources: '
      + JSON.stringify(joined.slice(match.index, match.index + 60).split('\n')[0].trim())
      + '; only WebviewWindowBuilder::new can be enumerated, and an alias or from_config must not create windows silently');
  }
  for (const creator of WINDOW_CREATORS) {
    if (!creatorPattern(creator).test(joined)) {
      throw new Error('Capability coverage found no ' + creator + ' in the scanned native sources;'
        + ' a renamed or aliased window creator (or a macro-built window) is invisible to the guard,'
        + ' so every label it creates would go unchecked');
    }
  }
}

/// The full set of labels the host creates, derived from the creation sites.
export function requiredWindowLabels({ rolesSource, sources }) {
  if (!Array.isArray(sources) || sources.length === 0) {
    throw new Error('requiredWindowLabels needs the native host sources to scan');
  }
  const roles = parseAuxiliaryRoles(rolesSource);
  const labels = new Set(['main']); // The main window label is the literal in its own builder call.
  for (const { name, source } of sources) {
    const constants = parseLabelConstants(source);
    for (const { label } of constants) labels.add(label);
    for (const label of windowCreationLabels(source, constants, name, roles)) labels.add(label);
  }
  const missing = roles.filter((role) => ![...labels].some((label) => label.startsWith(role + '-')));
  if (missing.length > 0) {
    throw new Error('No window label was found for roles::AUXILIARY ' + missing.join(', ')
      + '; a renamed or aliased creator, WebviewWindowBuilder::from_config or a macro-built window hides it from capability coverage');
  }
  return [...labels];
}

/// Union of the "windows" globs across every capability file.
export function readCapabilityGlobs(capabilitiesDir) {
  if (!existsSync(capabilitiesDir)) throw new Error('Missing capability directory: ' + capabilitiesDir);
  const files = readdirSync(capabilitiesDir).filter((name) => name.endsWith('.json')).sort();
  if (files.length === 0) throw new Error('No capability files in ' + capabilitiesDir);
  const globs = [];
  for (const file of files) {
    let capability;
    try {
      capability = JSON.parse(readFileSync(path.join(capabilitiesDir, file), 'utf8'));
    } catch (error) {
      throw new Error('Cannot parse ' + file + ': ' + error.message);
    }
    globs.push(...capabilityWindowGlobs(capability, file));
  }
  return [...new Set(globs)];
}

/// Throw unless every created window is matched by a capability glob.
export function assertCapabilityCoverage(options = {}) {
  const root = options.root || projectRoot;
  const sources = options.sources || readHostSources(path.join(root, 'src-tauri', 'src'));
  const rolesSource = options.rolesSource || readFileSync(path.join(root, 'src-tauri', 'src', 'roles.rs'), 'utf8');
  assertCreatorSeams(sources);
  const labels = requiredWindowLabels({ rolesSource, sources });
  const globs = readCapabilityGlobs(options.capabilitiesDir || path.join(root, 'src-tauri', 'capabilities'));
  const uncovered = uncoveredWindowLabels(globs, labels);
  if (uncovered.length > 0) {
    throw new Error([
      'Capability coverage gap: no "windows" glob in src-tauri/capabilities/*.json matches ' + uncovered.join(', ') + '.',
      'The window still opens, but every capability-gated call in it is denied at runtime and the renderer falls back silently.',
      'Add the matching glob (for example "tray-menu-*") to the capability that grants that window its permissions.',
      'Declared globs: ' + globs.join(', '),
    ].join('\n'));
  }
  return { labels, globs };
}