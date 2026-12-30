// Stage the native host and the remaining compatibility service without
// rewriting PE resources or using Electron Builder for the distribution.
import { cpSync, existsSync, mkdirSync, readFileSync, readdirSync, renameSync, statSync, writeFileSync } from 'node:fs';
import { createHash } from 'node:crypto';
import path from 'node:path';
import { spawnSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import { compileSetup, locateNsisCompiler } from './build-nsis-setup.mjs';
import { assertCapabilityCoverage } from './capability-coverage.mjs';

const projectRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const sha256 = (file) => createHash('sha256').update(readFileSync(file)).digest('hex');

// The host verifies the screen-sharpening helper by SHA-256 before spawning it
// (helper_integrity in src-tauri/src/backend/postprocess_sharpening.rs). That
// Rust pin is the single source of truth: a host compiled against a different
// pin than the helper that ships is a HELPER_MISSING build, and mtimes cannot
// detect it (see assertNativeHostFresh).
const HELPER_PIN_SITES = [
  ['src-tauri/src/backend/postprocess_sharpening.rs',
    /const\s+HELPER_SHA256\s*:\s*&str\s*=\s*"([0-9A-Fa-f]{64})"/,
    'pin compiled into the native host'],
];
// Where the packaged helper lives inside both payload shapes: the native-only
// resources root and the compatibility payload's app.asar.unpacked tree.
const PACKAGED_HELPER_RELATIVE = 'resources/app.asar.unpacked/src/main/sharpening-runtime/ArcPower.ScreenSharpen.exe';

/// Read the helper pin from every source pin site and require them to agree.
/// Returns { pin, sites } so callers can name the sources in their failures.
export function readHelperPin(projectRootOverride) {
  const root = projectRootOverride ? path.resolve(projectRootOverride) : projectRoot;
  const sites = HELPER_PIN_SITES.map(([relative, pattern, label]) => {
    const file = path.join(root, relative);
    if (!existsSync(file)) throw new Error(`Helper pin source is missing (${label}): ${file}`);
    const match = readFileSync(file, 'utf8').match(pattern);
    if (!match) throw new Error(`Helper pin source no longer declares HELPER_SHA256 (${label}): ${file}`);
    return { relative, label, pin: match[1].toUpperCase() };
  });
  const pins = [...new Set(sites.map((site) => site.pin))];
  if (pins.length !== 1) {
    throw new Error([
      'The helper pin source sites disagree, so the staged helper would not match the host:',
      ...sites.map((site) => `  ${site.relative} (${site.label}): ${site.pin}`),
      'Align every pin with the SHA-256 of src-tauri/resources/sharpening-runtime/ArcPower.ScreenSharpen.exe.',
    ].join('\n'));
  }
  return { pin: pins[0], sites };
}

function embeddedPinOffsets(image, pin) {
  const ascii = Buffer.from(pin, 'latin1');
  const utf16 = Buffer.from(pin.split('').join('\u0000') + '\u0000', 'latin1');
  return { ascii: image.indexOf(ascii), utf16: image.indexOf(utf16) };
}

/// Refuse to package a host that does not embed the current helper pin. The
/// executable compares the helper's SHA-256 with this literal at runtime, so a
/// host built before the pin changed rejects the correct helper even though
/// both files look current.
export function assertHostEmbedsHelperPin(nativeExecutable, helperPin) {
  const file = path.resolve(nativeExecutable);
  if (!existsSync(file)) throw new Error(`Native executable is missing: ${file}`);
  const offsets = embeddedPinOffsets(readFileSync(file), helperPin.pin);
  if (offsets.ascii >= 0) return offsets.ascii;
  if (offsets.utf16 >= 0) return offsets.utf16;
  throw new Error([
    `The native executable does not embed the helper pin it verifies: ${file}`,
    `  pin from ${helperPin.sites.map((site) => site.relative).join(' and ')}: ${helperPin.pin}`,
    'A host compiled against an older pin rejects the packaged helper, so helper_integrity() fails and the app reports HELPER_MISSING.',
    'Copying an executable refreshes its mtime, so the host-freshness gate cannot see this: rebuild the host from this tree (./scripts/run-tauri.ps1 -BuildOnly -Release) and stage again.',
  ].join('\n'));
}

/// Refuse to package a helper whose bytes do not hash to the pin the host
/// verifies. This is the packaged file, not the source: it proves the copy that
/// ships is the one the host accepts.
export function assertPackagedHelperPin(helperFile, helperPin) {
  const file = path.resolve(helperFile);
  if (!existsSync(file)) throw new Error(`The packaged screen sharpening helper is missing: ${file}`);
  const actual = sha256(file).toUpperCase();
  if (actual === helperPin.pin) return actual;
  throw new Error([
    `The packaged helper does not match the pin the host verifies: ${file}`,
    `  pin from ${helperPin.sites.map((site) => site.relative).join(' and ')}: ${helperPin.pin}`,
    `  packaged helper: ${actual}`,
    'helper_integrity() would reject it at runtime (HELPER_MISSING); rebuild the helper and update every pin site together.',
  ].join('\n'));
}

export function assertAdministratorExecutable(file) {
  const image = readFileSync(file);
  const invalid = () => { throw new Error(`Executable must contain a valid PE RT_MANIFEST ID 1 requireAdministrator resource: ${file}`); };
  const bounds = (offset, size) => {
    if (!Number.isSafeInteger(offset) || !Number.isSafeInteger(size) || offset < 0 || size < 0 || offset + size > image.length) invalid();
    return offset;
  };
  const u16 = (offset) => image.readUInt16LE(bounds(offset, 2));
  const u32 = (offset) => image.readUInt32LE(bounds(offset, 4));
  if (u16(0) !== 0x5a4d) invalid();
  const pe = u32(0x3c);
  if (u32(pe) !== 0x4550) invalid();
  const sectionCount = u16(pe + 6);
  const optionalSize = u16(pe + 20);
  const optional = pe + 24;
  bounds(optional, optionalSize);
  const magic = u16(optional);
  const directoryOffset = magic === 0x10b ? 96 : magic === 0x20b ? 112 : invalid();
  if (optionalSize < directoryOffset + 24 || u32(optional + directoryOffset - 4) < 3) invalid();
  const resourceRva = u32(optional + directoryOffset + 16);
  const resourceSize = u32(optional + directoryOffset + 20);
  if (!resourceRva || resourceSize < 16 || !sectionCount) invalid();
  const sections = optional + optionalSize;
  bounds(sections, sectionCount * 40);
  const rvaOffset = (rva, size) => {
    for (let i = 0; i < sectionCount; i++) {
      const section = sections + i * 40;
      const start = u32(section + 12), rawSize = u32(section + 16), raw = u32(section + 20);
      const delta = rva - start;
      if (delta >= 0 && delta < rawSize && size <= rawSize - delta) return bounds(raw + delta, size);
    }
    invalid();
  };
  const resourceBase = rvaOffset(resourceRva, resourceSize);
  const resourceOffset = (offset, size) => {
    if (offset < 0 || size < 0 || offset + size > resourceSize) invalid();
    return bounds(resourceBase + offset, size);
  };
  const entries = (directory) => {
    const header = resourceOffset(directory, 16);
    const count = u16(header + 12) + u16(header + 14);
    resourceOffset(directory + 16, count * 8);
    return Array.from({ length: count }, (_, i) => {
      const entry = header + 16 + i * 8;
      return { id: u32(entry), target: u32(entry + 4) };
    });
  };
  const childDirectory = (directory, id) => {
    const matches = entries(directory).filter((entry) => entry.id === id);
    if (matches.length !== 1 || !(matches[0].target & 0x80000000)) invalid();
    return matches[0].target & 0x7fffffff;
  };
  const languages = entries(childDirectory(childDirectory(0, 24), 1));
  if (!languages.length) invalid();
  // Windows selects a language fallback at runtime. Require every language of
  // the process manifest to request elevation, rather than guessing its choice.
  const manifests = languages.map(({ id, target }) => {
    if (id & 0x80000000 || target & 0x80000000) invalid();
    const data = resourceOffset(target, 16);
    const size = u32(data + 4);
    if (!size || size > 1024 * 1024) invalid();
    const bytes = image.subarray(rvaOffset(u32(data), size), rvaOffset(u32(data), size) + size);
    const utf16 = (bytes[0] === 0xff && bytes[1] === 0xfe) || (bytes[0] === 0x3c && bytes[1] === 0);
    const xml = bytes.toString(utf16 ? 'utf16le' : 'utf8').replace(/<!--[\s\S]*?-->/g, '');
    const declarations = [...xml.matchAll(/<requestedExecutionLevel\b[^>]*\blevel\s*=\s*(["'])([^"']+)\1[^>]*>/g)];
    if (declarations.length !== 1 || declarations[0][2] !== 'requireAdministrator') invalid();
    return { languageId: id, level: declarations[0][2], sha256: createHash('sha256').update(bytes).digest('hex') };
  });
  return { type: 24, id: 1, manifests };
}

export function stageNativeDistribution({ nativeExecutable, compatibilityDirectory, outputDirectory, testMockFixturesDirectory, nativeOnly = !compatibilityDirectory, projectRoot: projectRootOverride }) {
  nativeExecutable = path.resolve(nativeExecutable);
  compatibilityDirectory = compatibilityDirectory ? path.resolve(compatibilityDirectory) : null;
  outputDirectory = path.resolve(outputDirectory);
  const runtimeRoot = projectRootOverride ? path.resolve(projectRootOverride) : projectRoot;
  if (existsSync(outputDirectory)) throw new Error(`Output must be a new directory: ${outputDirectory}`);
  if (!nativeOnly && !compatibilityDirectory) throw new Error('Compatibility packaging requires a compatibility input directory');
  const resourceSource = compatibilityDirectory ? path.join(compatibilityDirectory, 'resources') : null;
  if (compatibilityDirectory) {
  const relative = path.relative(compatibilityDirectory, outputDirectory);
  if (!relative || (!relative.startsWith(`..${path.sep}`) && relative !== '..' && !path.isAbsolute(relative))) {
    throw new Error('Output must not be inside the compatibility payload');
  }
  }
  const nativeManifest = assertAdministratorExecutable(nativeExecutable);
  // Run the host-freshness gate here, in the shared staging path, so
  // buildNativePortable and a direct stageNativeDistribution cannot skip it.
  // A stale staged bundle and a stale host are different failures: the first
  // means the bundle predates the sources, the second means the executable
  // embeds older content than the staged copy even though the bundle is
  // current. Only the CLI entry checks the staged bundle; this check covers
  // every caller.
  assertNativeHostFresh(nativeExecutable, runtimeRoot);
  // The committed helper is a binary checked in beside its sources. A pin can
  // be "updated to the old bytes", so pin agreement alone still ships a helper
  // that predates the cursor/ASR fixes; this gate makes the stale binary loud.
  assertHelperFresh(runtimeRoot);
  let compatibilityManifest = null;
  const rootIcons = ['app-icon.ico', 'ArcPowerTaskbar-blue-gradient.ico'];
  for (const icon of rootIcons) {
    if (resourceSource && !existsSync(path.join(resourceSource, icon))) throw new Error(`Missing required native root icon: ${icon}`);
  }
  let backendExecutable = null;
  let archive = null;
  if (!nativeOnly) {
    backendExecutable = path.join(compatibilityDirectory, 'Arc Power.exe');
    archive = path.join(resourceSource, 'app.asar');
    if (!existsSync(archive)) throw new Error(`Missing compatibility archive: ${archive}`);
    if (existsSync(path.join(compatibilityDirectory, 'ArcPower.Backend.exe'))) throw new Error('Input payload already contains the reserved backend executable');
    compatibilityManifest = assertAdministratorExecutable(backendExecutable);
    const pawnioSetup = path.join(compatibilityDirectory, 'resources', 'app.asar.unpacked', 'src', 'main', 'backend', 'PawnIO_setup.exe');
    if (!existsSync(pawnioSetup)) throw new Error(`Missing bundled PawnIO installer: ${pawnioSetup}`);
  }
  if (testMockFixturesDirectory && !existsSync(path.join(testMockFixturesDirectory, 'b580.json'))) {
    throw new Error('Mock fixture directory must include b580.json; launch tests with RID_MOCK_FEATURESET=b580');
  }
  // Pin pairing, before anything is staged: a copied executable passes the
  // mtime gate, so the host's embedded pin and the helper that ships must be
  // compared directly. Both checks read their inputs, so a failure here leaves
  // no partial output directory behind.
  const helperPin = readHelperPin(runtimeRoot);
  assertHostEmbedsHelperPin(nativeExecutable, helperPin);
  const helperSource = nativeOnly
    ? path.join(runtimeRoot, 'src-tauri/resources/sharpening-runtime/ArcPower.ScreenSharpen.exe')
    : path.join(compatibilityDirectory, PACKAGED_HELPER_RELATIVE);
  assertPackagedHelperPin(helperSource, helperPin);
  mkdirSync(outputDirectory, { recursive: true });
  const unpacked = path.join(outputDirectory, 'win-unpacked');
  const backend = path.join(unpacked, 'compatibility-backend');
  // The portable wrapper places its own elevation helper here independently
  // of the nested service resources.
  mkdirSync(path.join(unpacked, 'resources'), { recursive: true });
  for (const icon of rootIcons) {
    cpSync(resourceSource ? path.join(resourceSource, icon) : path.join(runtimeRoot, 'src/assets/app-icon.ico'),
      path.join(unpacked, 'resources', icon));
  }
  // The native host uses the same positive-only D3D12 evidence helper as the
  // Electron service. Keep a stable top-level resource path for native-only
  // packages and for installation/update payload validation.
  const d3d12HelperName = 'ArcPower.D3D12UploadHeapQuery.exe';
  const d3d12HelperCandidates = [
    ...(resourceSource ? [path.join(resourceSource, 'app.asar.unpacked', 'src', 'main', 'native', d3d12HelperName)] : []),
    path.join(runtimeRoot, 'src-tauri', 'resources', 'native', d3d12HelperName),
  ];
  const d3d12HelperSource = d3d12HelperCandidates.find((candidate) => existsSync(candidate));
  if (!d3d12HelperSource) throw new Error(`Missing bundled D3D12 ReBAR helper: ${d3d12HelperName}`);
  cpSync(d3d12HelperSource, path.join(unpacked, 'resources', d3d12HelperName));
  if (!nativeOnly) {
    cpSync(compatibilityDirectory, backend, { recursive: true, errorOnExist: true, force: false });
    renameSync(path.join(backend, 'Arc Power.exe'), path.join(backend, 'ArcPower.Backend.exe'));
  } else {
    const runtimeFiles = [
      ['src-tauri/resources/lhm-runtime', 'lhm'],
      ['recording-runtime', 'recording-runtime'],
      ['src-tauri/resources/igcl2023/IntelControlLib.dll', 'app.asar.unpacked/src/main/backend/igcl2023/IntelControlLib.dll'],
      ['src-tauri/resources/presentmon', 'presentmon'],
      ['src-tauri/resources/sharpening-runtime/ArcPower.ScreenSharpen.exe', 'app.asar.unpacked/src/main/sharpening-runtime/ArcPower.ScreenSharpen.exe'],
      ['src-tauri/resources/sharpening-runtime/fsr1', 'app.asar.unpacked/src/main/sharpening-runtime/fsr1'],
      ['src-tauri/resources/PawnIO_setup.exe', 'PawnIO_setup.exe'],
    ];
    for (const [source, destination] of runtimeFiles) {
      const target = path.join(unpacked, 'resources', destination);
      mkdirSync(path.dirname(target), { recursive: true });
      cpSync(path.join(runtimeRoot, source), target, { recursive: true, errorOnExist: true, force: false });
    }
    // Fail the build rather than silently shipping another telemetry-less
    // package. Every native runtime probe below must resolve in the payload.
    const required = [
      'resources/lhm/ArcPower.LhmBridge.exe',
      'resources/recording-runtime/bin/64bit/ffmpeg.exe',
      'resources/recording-runtime/bin/64bit/ffprobe.exe',
      'resources/recording-runtime/bin/64bit/ascent-obs.exe',
      'resources/app.asar.unpacked/src/main/backend/igcl2023/IntelControlLib.dll',
      'resources/presentmon/PresentMon64.exe',
      'resources/presentmon/LICENSE',
      'resources/app.asar.unpacked/src/main/sharpening-runtime/ArcPower.ScreenSharpen.exe',
      'resources/app.asar.unpacked/src/main/sharpening-runtime/fsr1/ArcPower.Fsr1.hlsl',
      'resources/app.asar.unpacked/src/main/sharpening-runtime/fsr1/ffx_a.h',
      'resources/app.asar.unpacked/src/main/sharpening-runtime/fsr1/ffx_fsr1.h',
      'resources/app.asar.unpacked/src/main/sharpening-runtime/fsr1/LICENSE.txt',
      'resources/ArcPower.D3D12UploadHeapQuery.exe',
      'resources/PawnIO_setup.exe',
    ];
    for (const relative of required) {
      if (!existsSync(path.join(unpacked, relative))) throw new Error(`Missing native runtime in payload: ${relative}`);
    }
  }
  const packagedHost = path.join(unpacked, 'Arc Power.exe');
  cpSync(nativeExecutable, packagedHost);
  if (testMockFixturesDirectory) {
    const fixturesTarget = nativeOnly
      ? path.join(unpacked, 'resources/mock/featuresets')
      : path.join(backend, 'resources/mock/featuresets');
    cpSync(path.resolve(testMockFixturesDirectory), fixturesTarget,
      { recursive: true, errorOnExist: true, force: false });
  }
  // Verify the bytes that will ship, not just the inputs they came from.
  assertHostEmbedsHelperPin(packagedHost, helperPin);
  const packagedHelper = nativeOnly
    ? path.join(unpacked, PACKAGED_HELPER_RELATIVE)
    : path.join(backend, PACKAGED_HELPER_RELATIVE);
  const packagedHelperSha256 = assertPackagedHelperPin(packagedHelper, helperPin);
  const provenance = {
    frontend: 'Rust/Tauri/WebView2',
    compatibilityBackend: nativeOnly ? 'none (native-only package)' : 'Electron compatibility service (remaining channels)',
    nativeExecutableSha256: sha256(nativeExecutable),
    helperPin: helperPin.pin,
    packagedHelperSha256,
    ...(nativeOnly ? {} : {
      compatibilityExecutableSha256: sha256(backendExecutable),
      compatibilityArchiveSha256: sha256(archive),
    }),
    nativeManifest,
    ...(compatibilityManifest ? { compatibilityManifest } : {}),
    packaging: 'standalone native Tauri host folder and ZIP archive; no Electron Builder wrapper',
    installer: 'standard per-machine NSIS setup (Arc-Power_Installer.exe)',
    portable: 'native Tauri application entry point (Arc-Power_Portable.exe)',
    testMockFixturesIncluded: Boolean(testMockFixturesDirectory),
  };
  writeFileSync(path.join(outputDirectory, 'native-distribution.json'), JSON.stringify(provenance, null, 2) + '\n');
  return { unpacked, provenance };
}

/// D5 release version-consistency gate. Every version source that reaches a
/// shipped artifact must agree exactly, and each must be strict x.y.z:
/// package.json, the Cargo.toml [package] version (dependency versions are
/// never the crate version), tauri.conf.json, the NSIS VERSION define in
/// build/setup.nsi, and the staged executable's FileVersion. The gate runs
/// after the packaged-exe staging proof and before NSIS packaging, so a
/// mismatch fails closed with nothing published.
const RELEASE_VERSION_PATTERN = /^\d+\.\d+\.\d+$/;

/// Read the NSIS VERSION source value from build/setup.nsi text. The setup
/// takes VERSION from the compiler command line (/DVERSION=...), so its
/// only in-file literal is a !define VERSION or the example in the !ifndef
/// guard. Either counts only when ${VERSION} actually drives the FileVersion
/// version key and the registered DisplayVersion; an unconsumed literal (or
/// a setup that stopped consuming the define) reads as null and fails.
export function readNsisVersionDefine(setupText) {
  const text = String(setupText ?? '');
  const consumesVersion = /VIAddVersionKey[^\n]*"FileVersion"\s*"\$\{VERSION\}"/.test(text)
    && /WriteRegStr\s+HKLM[^\n]*"DisplayVersion"\s*"\$\{VERSION\}"/.test(text);
  if (!consumesVersion) return null;
  const defined = text.match(/!define\s+VERSION\s+"?([^"\s]+)"?/)?.[1];
  if (defined) return defined;
  return text.match(/\/DVERSION=([^\s"]+)/)?.[1] ?? null;
}

/// Read a PE string FileVersion through Windows FileVersionInfo (the same
/// source the sharpening postprocess probe uses). Returns null when the
/// file is missing or carries no FileVersion, which the gate treats as a
/// failed source, never as a pass.
export function readExecutableFileVersion(file) {
  const target = path.resolve(file);
  if (process.platform !== 'win32' || !existsSync(target)) return null;
  try {
    const result = spawnSync('powershell.exe', [
      '-NoLogo', '-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass',
      '-Command', `[Diagnostics.FileVersionInfo]::GetVersionInfo('${target.replaceAll("'", "''")}').FileVersion`,
    ], { encoding: 'utf8', windowsHide: true, timeout: 30000 });
    if (result.status !== 0) return null;
    const text = String(result.stdout ?? '').trim();
    return text || null;
  } catch {
    return null;
  }
}

/// Gather every release version source under `root` plus the staged
/// executable's FileVersion. Missing or unparseable sources read as null so
/// the assertion can print each one instead of dying on the first read.
export function readReleaseVersionSources({ root, stagedExecutable, readFileVersion } = {}) {
  const base = root ? path.resolve(root) : projectRoot;
  const readText = (relative) => {
    const file = path.join(base, relative);
    return existsSync(file) ? readFileSync(file, 'utf8') : null;
  };
  const jsonVersion = (relative) => {
    const text = readText(relative);
    if (text === null) return null;
    try {
      const version = JSON.parse(text).version;
      return typeof version === 'string' ? version : null;
    } catch {
      return null;
    }
  };
  const cargoText = readText('src-tauri/Cargo.toml');
  let cargoVersion = null;
  if (cargoText !== null) {
    const section = cargoText.split(/^\[package\]\s*$/m)[1]?.split(/^\[/m)[0] ?? '';
    cargoVersion = section.match(/^version\s*=\s*"([^"]+)"/m)?.[1] ?? null;
  }
  const nsiText = readText('build/setup.nsi');
  const staged = stagedExecutable ? path.resolve(stagedExecutable) : null;
  const stagedVersion = staged
    ? (readFileVersion ? readFileVersion(staged) : readExecutableFileVersion(staged))
    : null;
  return {
    root: base,
    packageVersion: jsonVersion('package.json'),
    cargoVersion,
    tauriVersion: jsonVersion('src-tauri/tauri.conf.json'),
    nsisVersion: nsiText === null ? null : readNsisVersionDefine(nsiText),
    stagedExeFileVersion: typeof stagedVersion === 'string' ? stagedVersion : null,
    stagedExecutable: staged,
  };
}

/// Fail closed unless every source is strict x.y.z and all five agree.
/// The failure prints every source and value so the odd one out is visible
/// without re-running probes. Returns the agreed version.
export function assertReleaseVersionConsistency(sources) {
  const entries = [
    ['package.json version', sources.packageVersion],
    ['src-tauri/Cargo.toml [package] version', sources.cargoVersion],
    ['src-tauri/tauri.conf.json version', sources.tauriVersion],
    ['build/setup.nsi VERSION define', sources.nsisVersion],
    [`staged executable FileVersion (${sources.stagedExecutable ?? 'unknown path'})`, sources.stagedExeFileVersion],
  ];
  const problems = [];
  for (const [label, value] of entries) {
    if (typeof value !== 'string' || !RELEASE_VERSION_PATTERN.test(value)) {
      problems.push(`${label} is missing or not strict x.y.z: ${JSON.stringify(value ?? null)}`);
    }
  }
  const wellFormed = new Set(entries
    .map(([, value]) => value)
    .filter((value) => typeof value === 'string' && RELEASE_VERSION_PATTERN.test(value)));
  if (problems.length === 0 && wellFormed.size !== 1) {
    problems.push(`release versions disagree: ${[...wellFormed].join(', ')}`);
  }
  if (problems.length > 0) {
    throw new Error([
      'Release version sources are inconsistent; refusing to package:',
      ...entries.map(([label, value]) => `  ${label}: ${JSON.stringify(value ?? null)}`),
      ...problems.map((problem) => `  - ${problem}`),
      'Make package.json, the Cargo.toml [package] version, tauri.conf.json, the NSIS VERSION define and the staged executable FileVersion agree, then rebuild the host and stage again.',
    ].join('\n'));
  }
  return entries[0][1];
}

/// Gate a staged distribution: read all five sources and require agreement.
export function assertPackagedReleaseVersion({ root, stagedExecutable, readFileVersion } = {}) {
  return assertReleaseVersionConsistency(readReleaseVersionSources({ root, stagedExecutable, readFileVersion }));
}

export function buildNativePortable(options, { runBuilder = spawnSync, readFileVersion } = {}) {
  if (process.platform !== 'win32') throw new Error('Windows is required to build the native distribution wrappers');
  const { unpacked, provenance } = stageNativeDistribution(options);
  const output = path.resolve(options.outputDirectory);
  // D5 gate: the packaged-exe staging proof inside stageNativeDistribution
  // is done; refuse here, before NSIS packaging (compileSetup below), the
  // portable wrapper, asset staging into the output, or any publish step.
  // The agreed version also becomes the NSIS /DVERSION= value, so the define
  // the compiler receives is the gated one, not a fresh re-read.
  const packageVersion = assertPackagedReleaseVersion({
    root: options.projectRoot,
    stagedExecutable: path.join(unpacked, 'Arc Power.exe'),
    readFileVersion,
  });
  const changelog = path.join(projectRoot, 'CHANGELOG.md');
  if (existsSync(changelog)) {
    cpSync(changelog, path.join(output, 'CHANGELOG.md'));
    cpSync(changelog, path.join(unpacked, 'CHANGELOG.md'));
  }
  const makensis = locateNsisCompiler();
  const withInstaller = options.withInstaller === true;
  const installer = path.join(output, 'Arc-Power_Installer.exe');
  const portable = path.join(output, 'Arc-Power_Portable.exe');
  if (withInstaller) {
    // One compile path with scripts/build-nsis-setup.mjs: keep-list
    // generation, payload validation and the NSIS setup source cannot drift
    // between the two entry points.
    compileSetup({ payload: unpacked, version: packageVersion, output: installer, makensis, runBuilder });
  }
  buildNativeWrapper({ makensis, payload: unpacked, output: portable, runBuilder });
  provenance.portableManifest = assertAdministratorExecutable(portable);
  provenance.portableSha256 = sha256(portable);
  if (withInstaller) {
    provenance.installer = 'standard per-machine NSIS setup compiled from build/setup.nsi, with its own WriteUninstaller';
    provenance.installerManifest = assertAdministratorExecutable(installer);
    provenance.installerSha256 = sha256(installer);
  }
  provenance.wrapperTechnology = withInstaller
    ? 'standard NSIS per-machine setup plus NSIS portable self-extractor; no Electron runtime'
    : 'NSIS portable self-extractor; no Electron runtime';
  writeFileSync(path.join(output, 'native-distribution.json'), JSON.stringify(provenance, null, 2) + '\n');
  const archive = path.join(output, 'Arc-Power_Tauri.zip');
  const archiveFiles = ['Arc-Power_Portable.exe', 'native-distribution.json'];
  if (withInstaller) archiveFiles.unshift('Arc-Power_Installer.exe');
  if (existsSync(changelog)) archiveFiles.push('CHANGELOG.md');
  const result = runBuilder('tar.exe', ['-a', '-c', '-f', archive, '-C', output, ...archiveFiles],
    { cwd: projectRoot, stdio: 'inherit', windowsHide: true });
  if (result.error) throw result.error;
  if (result.status !== 0) throw new Error(`Tauri wrapper archive failed with exit ${result.status}`);
  // One pointer format everywhere: folder is relative to the repository root
  // (POSIX separators), so the same text resolves identically from the repo
  // root and from any output folder, and kind marks local test staging instead
  // of leaving a reader to infer it from the folder name. The repository-root
  // latest.json is canonical; the copy beside the output keeps a staged folder
  // self-describing. Both are written from the same object, so they cannot
  // disagree. A pointer is a hint: check that folder still exists before use.
  const relativeOutput = path.relative(projectRoot, output);
  const insideProject = relativeOutput !== '' && relativeOutput !== '..' &&
    !relativeOutput.startsWith(`..${path.sep}`) && !path.isAbsolute(relativeOutput);
  const latest = {
    kind: /^dist-test(-|$)/.test(path.basename(output)) ? 'test' : 'release',
    version: packageVersion,
    builtAt: new Date().toISOString(),
    folder: insideProject ? relativeOutput.split(path.sep).join('/') : output,
    portable: { file: 'Arc-Power_Portable.exe', sha256: provenance.portableSha256 },
    installer: withInstaller ? {
      file: 'Arc-Power_Installer.exe',
      sha256: provenance.installerSha256,
      kind: 'nsis-setup',
    } : null,
    archive: existsSync(archive) ? 'Arc-Power_Tauri.zip' : null,
    note: insideProject
      ? 'Supersedes every other folder in this checkout. folder is relative to the repository root; kind marks local test staging. Build a new version instead of guessing.'
      : 'Supersedes every other folder in this checkout. folder is an absolute path outside the repository; kind marks local test staging. Build a new version instead of guessing.',
  };
  const pointer = JSON.stringify(latest, null, 2) + '\n';
  const parentPointer = path.join(path.dirname(output), 'latest.json');
  writeFileSync(parentPointer, pointer);
  const rootPointer = path.join(projectRoot, 'latest.json');
  if (insideProject && parentPointer !== rootPointer) writeFileSync(rootPointer, pointer);
  return portable;
}

function nsisLiteral(value) {
  return `"${path.resolve(value).replaceAll('$', '$$').replaceAll('"', '$\\"')}"`;
}

function buildNativeWrapper({ makensis, payload, output, runBuilder }) {
  const source = path.join(path.dirname(output), 'native-portable.nsi');
  // The staged payload carries the real application icon. Without an explicit
  // Icon directive NSIS brands the portable wrapper with its own default icon.
  const icon = path.join(payload, 'resources', 'app-icon.ico');
  if (!existsSync(icon)) throw new Error(`Missing wrapper icon: ${icon}`);
  const packageVersion = JSON.parse(readFileSync(path.join(projectRoot, 'package.json'), 'utf8')).version;
  const fileVersion = packageVersion.split('.').map((part) => Number.parseInt(part, 10) || 0)
    .concat([0, 0, 0, 0]).slice(0, 4).join('.');
  const sourceText = [
    'Unicode true',
    'Name "Arc Power"',
    `Icon ${nsisLiteral(icon)}`,
    'SetCompressor /SOLID lzma',
    '!include "FileFunc.nsh"',
    'RequestExecutionLevel admin',
    // Same system-DPI awareness the setup declares (build/setup.nsi), so the
    // portable wrapper's wizard-free Properties/dialog behaviour matches it
    // instead of falling back to bitmap-stretched or virtualized scaling.
    'ManifestDPIAware true',
    'SilentInstall silent',
    `OutFile ${nsisLiteral(output)}`,
    `VIProductVersion "${fileVersion}"`,
    'VIAddVersionKey "ProductName" "Arc Power"',
    `VIAddVersionKey "FileVersion" "${packageVersion}"`,
    `VIAddVersionKey "ProductVersion" "${packageVersion}"`,
    'VIAddVersionKey "FileDescription" "Arc Power Portable"',
    'VIAddVersionKey "CompanyName" "Arc Power ~ Yams"',
    'VIAddVersionKey "LegalCopyright" "Arc Power ~ Yams"',
    'Var payloadRoot',
    'Var childExit',
    'Var cmdArgs',
    'Var wrapperPid',
    'Section',
    '  ${GetParameters} $cmdArgs',
    '  GetTempFileName $payloadRoot',
    '  Delete "$payloadRoot"',
    '  CreateDirectory "$payloadRoot"',
    '  SetOutPath "$payloadRoot"',
    `  File /r ${nsisLiteral(path.join(payload, '*'))}`,
    '  System::Call \'kernel32::SetEnvironmentVariableW(w "PORTABLE_EXECUTABLE_FILE", w "$EXEPATH") i .r0\'',
    '  System::Call \'kernel32::SetEnvironmentVariableW(w "PORTABLE_EXECUTABLE_DIR", w "$EXEDIR") i .r0\'',
    '  System::Call \'kernel32::GetCurrentProcessId() i .r0\'',
    '  IntFmt $wrapperPid "%u" $0',
    '  System::Call \'kernel32::SetEnvironmentVariableW(w "ARC_POWER_PORTABLE_WRAPPER_PID", w "$wrapperPid") i .r1\'',
    '  ExecWait \'"$payloadRoot\\Arc Power.exe" $cmdArgs\' $childExit',
    'cleanup:',
    '  SetOutPath "$TEMP"',
    '  RMDir /r "$payloadRoot"',
    '  SetErrorLevel $childExit',
    'SectionEnd',
    '',
  ].join('\n');
  writeFileSync(source, sourceText);
  const result = runBuilder(makensis, ['/V2', source], { cwd: path.dirname(source), stdio: 'inherit', windowsHide: true });
  if (result.error) throw result.error;
  if (result.status !== 0) throw new Error(`portable NSIS packaging failed with exit ${result.status}; set MAKENSIS_PATH if NSIS is not on the build host`);
}

export const NATIVE_DISTRIBUTION_USAGE = [
  'Usage: node scripts/build-tauri-dist.mjs <release-host.exe> <output-directory> [--with-installer] [--native-only]',
  '   or: node scripts/build-tauri-dist.mjs <release-host.exe> <compatibility-unpacked> <output-directory> [--test-mock-fixtures] [--with-installer] [--native-only]',
  '',
  'Stages a packaged Arc Power distribution from an already-built release host.',
  '  <release-host.exe>        src-tauri/target/release/arc-power-tauri.exe (build it with scripts/run-tauri.ps1 -BuildOnly -Release)',
  '  <output-directory>        new folder for this staging, e.g. dist-tauri/1.4.2; never reuse or delete an existing one',
  '  --native-only             native host only (the two-argument form implies it); stage the renderer first with node scripts/build-tauri-frontend.mjs',
  '  --with-installer          also compile Arc-Power_Installer.exe (per-machine NSIS setup)',
  '  <compatibility-unpacked>  win-unpacked tree for the remaining Electron compatibility channels',
  '  --test-mock-fixtures      include mock/featuresets fixtures (mock builds only)',
].join('\n');

export function parseNativeDistributionArgs(args) {
  const nativeOnlyFlags = ['--with-installer', '--native-only'];
  if (args.length >= 2 && args.slice(2).every((flag) => nativeOnlyFlags.includes(flag))) {
    const [nativeExecutable, outputDirectory, ...flags] = args;
    return {
      nativeExecutable,
      outputDirectory,
      nativeOnly: true,
      withInstaller: flags.includes('--with-installer'),
    };
  }
  const [nativeExecutable, compatibilityDirectory, outputDirectory, ...flags] = args;
  const allowed = ['--test-mock-fixtures', ...nativeOnlyFlags];
  if (!nativeExecutable || !compatibilityDirectory || !outputDirectory ||
      [nativeExecutable, compatibilityDirectory, outputDirectory].some((value) => value.startsWith('--')) ||
      flags.some((flag) => !allowed.includes(flag)) || new Set(flags).size !== flags.length) {
    throw new Error(NATIVE_DISTRIBUTION_USAGE);
  }
  return { nativeExecutable, compatibilityDirectory, outputDirectory, withInstaller: flags.includes('--with-installer'),
    nativeOnly: flags.includes('--native-only'),
    testMockFixturesDirectory: flags.includes('--test-mock-fixtures') ? path.join(projectRoot, 'mock/featuresets') : undefined };
}

function newestMtimeMs(root, skipTopLevel = null) {
  let newest = 0;
  const visit = (directory, top) => {
    for (const entry of readdirSync(directory, { withFileTypes: true })) {
      if (top && skipTopLevel?.has(entry.name)) continue;
      const full = path.join(directory, entry.name);
      if (entry.isDirectory()) visit(full, false);
      else newest = Math.max(newest, statSync(full).mtimeMs);
    }
  };
  visit(root, true);
  return newest;
}

/// Refuse to package a renderer bundle that predates the current frontend
/// sources. The 1.3.4 settings fix was once absent from the staged bundle
/// even though the version string was correct; this gate makes that loud.
export function assertFrontendFresh(projectRootOverride) {
  const root = projectRootOverride ? path.resolve(projectRootOverride) : projectRoot;
  const bundle = path.join(root, 'tauri-dist/frontend/renderer/out/tauri-main.js');
  if (!existsSync(bundle)) throw new Error('Renderer bundle is missing; run node scripts/build-tauri-frontend.mjs');
  const source = Math.max(
    newestMtimeMs(path.join(root, 'src/renderer'), GENERATED_RENDERER_OUTPUT),
    statSync(path.join(root, 'src/preload.cjs')).mtimeMs,
  );
  if (source > statSync(bundle).mtimeMs) {
    throw new Error('Renderer bundle is stale; run node scripts/build-tauri-frontend.mjs before packaging');
  }
}

/// Generated build output, never a source. `npm run build:renderer` writes the
/// Electron bundles into `src/renderer/out/`, and build-tauri-frontend.mjs
/// copies that directory into the staged payload, where the rewritten HTML never
/// references it (the packaged pages load ./out/tauri-*.js). Scanning it would
/// make every native package look stale whenever any session rebuilds the
/// Electron bundle - that is an unrelated edit, so it is skipped at the top
/// level of src/renderer only. The .ts/.css/.html sources stay gated.
const GENERATED_RENDERER_OUTPUT = new Set(['out']);

/// Every local input the native host embeds at cargo-build time. `generate_context!`
/// bakes in `frontendDist`, the Rust sources are compiled, and the remaining
/// entries are include_str! files or the embedded Tauri configuration. A third
/// element skips generated subdirectories of that input.
const FRESHNESS_INPUTS = [
  ['tauri-dist/frontend', 'staged frontend embedded by generate_context!'],
  ['src/renderer', 'renderer sources that feed the staged frontend', GENERATED_RENDERER_OUTPUT],
  ['src/preload.cjs', 'public preload bridge'],
  ['src-tauri/src', 'native host sources'],
  ['src-tauri/capabilities', 'declared window capability globs'],
  ['src-tauri/generated', 'generated bridge contract (include_str!)'],
  ['src-tauri/Cargo.toml', 'crate manifest and version'],
  ['src-tauri/tauri.conf.json', 'embedded Tauri configuration'],
  ['build/icon.ico', 'embedded window icon (bundle.icon)'],
  ['src/shared/registry-catalog.json', 'embedded registry catalog (include_str!)'],
];

function newestInputMtimeMs(root, relative, skipTopLevel = null) {
  const full = path.join(root, relative);
  if (!existsSync(full)) return null;
  const stats = statSync(full);
  return stats.isDirectory() ? newestMtimeMs(full, skipTopLevel) : stats.mtimeMs;
}

/// Refuse to package a native executable older than the frontend/source inputs
/// it embeds. Nothing ages or verifies the executable after `cargo build`:
/// editing the renderer, rebuilding only `tauri-dist/frontend`, then packaging
/// (skipping cargo) passes the staged-bundle gate while the shipped binary
/// still contains the previous frontend. Tauri brotli-bundles the assets into
/// the PE with no readable manifest, so a cheap reliable embedded-asset hash is
/// not available without instrumenting the Rust build; mtimes are the honest
/// signal here, and they fail closed for every embedded input.
///
/// Mtimes alone are not sufficient: a copied executable gets a fresh mtime, so
/// a stale binary staged from an existing win-unpacked payload passes. Staging
/// therefore also runs readHelperPin + assertHostEmbedsHelperPin +
/// assertPackagedHelperPin on the same executable, which compare the pin the
/// host verifies with the helper that actually gets packaged. Keep the mtime
/// gate: it is the only check that sees a stale frontend bundle or capability
/// set, neither of which is separately addressable in the PE.
export function assertNativeHostFresh(nativeExecutable, projectRootOverride) {
  nativeExecutable = path.resolve(nativeExecutable);
  if (!existsSync(nativeExecutable)) throw new Error(`Native executable is missing: ${nativeExecutable}`);
  const root = projectRootOverride ? path.resolve(projectRootOverride) : projectRoot;
  const executableMtime = statSync(nativeExecutable).mtimeMs;
  const stale = [];
  for (const [relative, label, skip] of FRESHNESS_INPUTS) {
    const mtimeMs = newestInputMtimeMs(root, relative, skip);
    if (mtimeMs !== null && mtimeMs > executableMtime) stale.push({ relative, label, mtimeMs });
  }
  if (stale.length === 0) return;
  stale.sort((a, b) => b.mtimeMs - a.mtimeMs);
  const listed = stale.slice(0, 5).map(({ relative, label, mtimeMs }) =>
    `  ${relative} (${label}) is newer: ${new Date(mtimeMs).toISOString()}`);
  if (stale.length > listed.length) listed.push(`  ...and ${stale.length - listed.length} more newer input(s)`);
  throw new Error([
    `The native executable predates the frontend/source inputs it embeds: ${nativeExecutable}`,
    `  executable mtime: ${new Date(executableMtime).toISOString()}`,
    ...listed,
    'The executable embeds its frontend and sources at compile time; rebuilding only the staged bundle does not update it.',
    'Rebuild the host, then package again: node scripts/build-tauri-frontend.mjs, then cargo build --locked (add --release for the release host) in src-tauri, or ./scripts/run-tauri.ps1 -BuildOnly -Release on this host.',
  ].join('\n'));
}

/// Every local input build-screen-sharpen.ps1 compiles into the committed
/// helper exe. The exe is checked in, so a source fix does not touch the bytes
/// that ship until someone rebuilds it - and updating the pins to those old
/// bytes makes every pin gate agree while the fix is still absent.
const HELPER_FRESHNESS_INPUTS = [
  ['src-tauri/resources/sharpening-runtime/ArcPower.ScreenSharpen.cpp', 'helper source'],
  ['src-tauri/resources/sharpening-runtime/ArcPower.ThumbnailAsr.h', 'ASR header'],
  ['src-tauri/resources/sharpening-runtime/ArcPower.WindowCapture.h', 'window capture header'],
  ['src-tauri/resources/sharpening-runtime/ArcPower.CursorTransform.h', 'cursor transform header'],
  ['src-tauri/resources/sharpening-runtime/fsr1/ArcPower.Fsr1.hlsl', 'FSR shader'],
  ['src-tauri/resources/sharpening-runtime/fsr1/ffx_a.h', 'FSR header'],
  ['src-tauri/resources/sharpening-runtime/fsr1/ffx_fsr1.h', 'FSR header'],
];

/// Refuse to stage a committed helper older than any source it is built from.
/// Returns the helper mtime, or null when the committed helper is absent (a
/// compatibility-only tree: the payload gates still refuse a missing helper,
/// and the freshness question only exists once the exe does). Inputs that do
/// not exist are skipped for the same reason: a missing input cannot be newer
/// than the helper, and the compiler is the authority on its own inputs.
export function assertHelperFresh(projectRootOverride) {
  const root = projectRootOverride ? path.resolve(projectRootOverride) : projectRoot;
  const helper = path.join(root, 'src-tauri/resources/sharpening-runtime/ArcPower.ScreenSharpen.exe');
  if (!existsSync(helper)) return null;
  const helperMtime = statSync(helper).mtimeMs;
  const stale = [];
  for (const [relative, label] of HELPER_FRESHNESS_INPUTS) {
    const file = path.join(root, relative);
    if (!existsSync(file)) continue;
    const mtimeMs = statSync(file).mtimeMs;
    if (mtimeMs > helperMtime) stale.push({ relative, label, mtimeMs });
  }
  if (stale.length === 0) return helperMtime;
  stale.sort((a, b) => b.mtimeMs - a.mtimeMs);
  const [newest, ...others] = stale;
  throw new Error([
    `The committed screen sharpening helper predates its native sources: ${helper}`,
    `  helper mtime: ${new Date(helperMtime).toISOString()}`,
    `  newest input: ${newest.relative} (${newest.label}) is newer: ${new Date(newest.mtimeMs).toISOString()}`,
    ...others.slice(0, 4).map(({ relative, label, mtimeMs }) =>
      `  also newer: ${relative} (${label}) at ${new Date(mtimeMs).toISOString()}`),
    'Updating the pins to the old bytes cannot fix this: the bytes themselves predate the fix.',
    'Rebuild the helper from this tree, then repin every site: powershell -NoProfile -ExecutionPolicy Bypass -File src-tauri/resources/sharpening-runtime/build-screen-sharpen.ps1 (writes ArcPower.ScreenSharpen.exe).',
  ].join('\n'));
}

/// The packaging CLI is the path that produced the shipped 1.4.0 binary, so it
/// runs every pre-build gate itself. The capability guard comes first: it is
/// the only check that knows what the packaged window set actually needs, and a
/// capability-only edit must fail here instead of shipping an inert window.
export function runNativeDistributionCli(argv, { root = projectRoot, build = buildNativePortable } = {}) {
  assertCapabilityCoverage({ root });
  assertFrontendFresh(root);
  const options = parseNativeDistributionArgs(argv);
  build(options);
  return options;
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const argv = process.argv.slice(2);
  if (argv.length === 0 || argv.includes('--help') || argv.includes('-h')) {
    console.log(NATIVE_DISTRIBUTION_USAGE);
    // A bare invocation asked for a build but gave no inputs: report that with
    // a non-zero exit instead of a stack trace. --help is a successful request.
    if (argv.length === 0) process.exitCode = 1;
  } else {
    const options = runNativeDistributionCli(argv);
    if (options.withInstaller) {
      console.log(`Created installer (standard per-machine NSIS setup): ${path.resolve(options.outputDirectory, 'Arc-Power_Installer.exe')}`);
    }
    console.log(`Created native portable entry: ${path.resolve(options.outputDirectory, 'Arc-Power_Portable.exe')}`);
    console.log(`Created Tauri distribution archive: ${path.resolve(options.outputDirectory, 'Arc-Power_Tauri.zip')}`);
  }
}
