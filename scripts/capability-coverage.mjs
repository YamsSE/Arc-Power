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
// label is unmatched. Role labels come from roles.rs::AUXILIARY, tray_menu.rs
// owns LABEL, and main.rs creation sites supply "main" and the splash window.
// Nothing here is special-cased by name: adding a role to AUXILIARY or a window
// to main.rs protects the next window too.
import { existsSync, readFileSync, readdirSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const projectRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');

// Window label ids must clear roles::role's 1_000_000 floor, but every accepted
// value is matched by the same "role-*" glob, so one sample label per role
// proves coverage.
const SAMPLE_ROLE_ID = '1000000';

// Every place the host creates a WebView window. Both take the label as the
// second argument.
const WINDOW_CREATORS = ['WebviewWindowBuilder::new', 'create_auxiliary_window'];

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

export function parseAuxiliaryRoles(rolesSource) {
  const list = rolesSource.match(/pub const AUXILIARY:\s*&\[&str\]\s*=\s*&\[([\s\S]*?)\];/);
  if (!list) throw new Error('Cannot find AUXILIARY in src-tauri/src/roles.rs');
  const roles = [...list[1].matchAll(/"([^"]+)"/g)].map((match) => match[1]);
  if (roles.length === 0) throw new Error('AUXILIARY lists no roles');
  return roles;
}

/// Window labels live in "*_LABEL" constants. Plain ROLE-like constants hold
/// role names, not labels, and are deliberately excluded.
export function parseLabelConstants(source) {
  return [...source.matchAll(/\bconst\s+([A-Z][A-Z0-9_]*):\s*&str\s*=\s*"([^"]+)";/g)]
    .filter((match) => match[1] === 'LABEL' || match[1].endsWith('_LABEL'))
    .map((match) => ({ name: match[1], label: match[2] }));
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

/// Every label a Rust source passes to a window creator. A label that cannot be
/// resolved to a literal or a known "*_LABEL" constant must still be proven to
/// come from a validated role, otherwise it fails: an unenumerated window is
/// exactly the defect this guards. create_auxiliary_window(app, label, role,
/// ...) is the one forwarding shape, and roles::role has already checked its
/// role, so a literal role must be one AUXILIARY declares.
export function windowCreationLabels(source, labelConstants, sourceName = 'source', roles = []) {
  const constants = new Map(labelConstants.map(({ name, label }) => [name, label]));
  const labels = [];
  for (const creator of WINDOW_CREATORS) {
    let index = source.indexOf(creator + '(');
    while (index !== -1) {
      const lineStart = source.lastIndexOf('\n', index) + 1;
      const prefix = source.slice(lineStart, index);
      const openIndex = index + creator.length;
      index = source.indexOf(creator + '(', openIndex);
      if (prefix.includes('//')) continue; // A comment, not a call.
      if (/^\s*(?:pub(?:\([^)]*\))?\s+)?(?:async\s+)?fn\s+$/.test(prefix)) continue; // The definition itself.
      const args = callArguments(source, openIndex);
      if (!args || args.length < 2) throw new Error('Cannot read the label argument of ' + creator + ' in ' + sourceName);
      const argument = args[1];
      const literal = argument.match(/^"([^"]*)"$/);
      if (literal) { labels.push(literal[1]); continue; }
      if (constants.has(argument)) { labels.push(constants.get(argument)); continue; }
      if (creator === 'create_auxiliary_window') {
        const role = (args[2] || '').replace(/^&/, '');
        const roleLiteral = role.match(/^"([^"]*)"$/);
        if (role === 'role') continue; // Generic forwarding inside the helper; every role is enumerated.
        if (roleLiteral && roles.includes(roleLiteral[1])) continue; // Covered by the role enumeration.
      } else if (argument === 'target') {
        // create_auxiliary_window builds the window for the target it was given;
        // that caller is checked above, and its role comes from AUXILIARY.
        continue;
      }
      throw new Error('Unrecognized window label argument ' + JSON.stringify(argument) + ' at ' + creator + ' in ' + sourceName
        + '; use a string literal or a *_LABEL constant so capability coverage can be verified');
    }
  }
  return labels;
}

/// The full set of labels the host creates.
export function requiredWindowLabels({ rolesSource, trayMenuSource, mainSource }) {
  const labels = new Set(['main']); // roles::role and trusted_url pin the main window's label.
  const roles = parseAuxiliaryRoles(rolesSource);
  for (const role of roles) labels.add(role + '-' + SAMPLE_ROLE_ID);
  for (const [source, name] of [[trayMenuSource, 'tray_menu.rs'], [mainSource, 'main.rs']]) {
    const constants = parseLabelConstants(source);
    for (const { label } of constants) labels.add(label);
    for (const label of windowCreationLabels(source, constants, name, roles)) labels.add(label);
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
  const read = (key, file) => readFileSync(options[key] || path.join(root, 'src-tauri', 'src', file), 'utf8');
  const labels = requiredWindowLabels({
    rolesSource: read('rolesPath', 'roles.rs'),
    trayMenuSource: read('trayMenuPath', 'tray_menu.rs'),
    mainSource: read('mainPath', 'main.rs'),
  });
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