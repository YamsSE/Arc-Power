import fs from 'node:fs';
import path from 'node:path';
import { randomUUID } from 'node:crypto';
import { spawn as spawnProcess } from 'node:child_process';
import { isPathWithinRoot, mapRecordingApmSamplesToClip, safeVideoExtension } from './recording-pure.js';
import { isOpaqueClipId, resolveSafeRecordingPath } from './recording-media.js';

export const RECORDING_EDITOR_STATES = Object.freeze(['queued', 'running', 'ready', 'cancelled', 'error']);
export const RECORDING_EDITOR_TRIM_MAX_MS = 3_600_000;
export const RECORDING_EDITOR_GIF_MIN_MS = 1_000;
export const RECORDING_EDITOR_GIF_MAX_MS = 15_000;
export const RECORDING_EDITOR_GIF_MIN_FPS = 5;
export const RECORDING_EDITOR_GIF_MAX_FPS = 30;
export const RECORDING_EDITOR_GIF_MAX_WIDTH = 1_920;
// FFmpeg's built-in GIF palette is fixed at 8x8x4 levels, which bands badly on
// the dark UI. Generate an optimal 256-color palette from the whole clip and
// dither with Sierra 2-4A instead. Recordings are opaque video, so all 256
// entries stay available for visible colors, and `diff_mode=rectangle` keeps
// unchanged pixels stable between frames. Keep this suffix identical to Rust's
// GIF_PALETTE_FILTER in src-tauri/src/backend/recording_editor.rs; the shared
// fixture src-tauri/src/backend/fixtures/recording-editor-gif-filters.json
// pins both sides.
export const RECORDING_EDITOR_GIF_PALETTE_FILTER = 'split[s0][s1];[s0]palettegen=stats_mode=full:max_colors=256:reserve_transparent=0[p];[s1][p]paletteuse=dither=sierra2_4a:diff_mode=rectangle';
// PQ (SMPTE 2084) and HLG recordings are refused for GIF until the export can
// tone-map them; quantizing HDR into an 8-bit SDR palette silently washes out.
export const RECORDING_EDITOR_HDR_GIF_MESSAGE = "HDR recordings can't be exported to GIF yet. Export an MP4 clip instead.";
export const RECORDING_EDITOR_OUTPUT_NAME_MAX = 96;
export const RECORDING_EDITOR_VERSION = 1;

const EDITOR_ID = /^[A-Za-z0-9_-]{8,128}$/;
const EDITOR_OUTPUT_EXTENSIONS = Object.freeze(['.mp4', '.gif']);
const DEFAULT_TIMEOUT_MS = 120_000;
// Re-encoding a long clip is intentionally allowed more time than the
// historical two-minute fixed ceiling. Keep a finite upper bound so a stuck
// FFmpeg process is still cleaned up instead of becoming an unbounded child.
const MAX_OPERATION_TIMEOUT_MS = 30 * 60 * 1_000;
const OPERATION_TIMEOUT_HEADROOM_MS = 30_000;
const OPERATION_TIMEOUT_PER_SECOND_MS = 20_000;
const PROBE_TIMEOUT_MS = 15_000;

export function recordingEditorOperationTimeoutMs(durationMs, configuredTimeoutMs = DEFAULT_TIMEOUT_MS) {
  const duration = Number(durationMs);
  const configured = Number(configuredTimeoutMs);
  const minimum = Number.isFinite(configured) && configured > 0
    ? Math.round(configured)
    : DEFAULT_TIMEOUT_MS;
  const durationBudget = Number.isFinite(duration) && duration > 0
    ? Math.ceil(duration / 1_000) * OPERATION_TIMEOUT_PER_SECOND_MS + OPERATION_TIMEOUT_HEADROOM_MS
    : minimum;
  return Math.min(MAX_OPERATION_TIMEOUT_MS, Math.max(minimum, durationBudget));
}

function finiteNumber(value) {
  return typeof value === 'number' && Number.isFinite(value) ? value : null;
}

function numberInRange(value, min, max, integer = false) {
  const numeric = finiteNumber(value);
  if (numeric === null || numeric < min || numeric > max) return null;
  if (integer && !Number.isSafeInteger(numeric)) return null;
  return numeric;
}

export function normalizeRecordingEditorOutputName(value, fallback = 'Arc Edit') {
  const source = value === undefined || value === null || value === '' ? fallback : value;
  if (typeof source !== 'string' || source.length > RECORDING_EDITOR_OUTPUT_NAME_MAX) return null;
  const trimmed = source.trim();
  if (!trimmed || trimmed === '.' || trimmed === '..' || /[\\/\0\r\n]/.test(trimmed) || /[<>:"|?*]/.test(trimmed)) return null;
  const basename = path.basename(trimmed);
  if (basename !== trimmed || basename.startsWith('.')) return null;
  const withoutKnownExtension = basename.replace(/\.(?:mp4|gif)$/i, '').trim();
  if (!withoutKnownExtension || withoutKnownExtension === '.' || withoutKnownExtension === '..') return null;
  return withoutKnownExtension.slice(0, RECORDING_EDITOR_OUTPUT_NAME_MAX);
}

export function normalizeRecordingEditorRequest(payload = {}) {
  if (!payload || typeof payload !== 'object' || Array.isArray(payload)) throw new Error('recording-editor-start: payload must be an object');
  if (!isOpaqueClipId(payload.sourceId)) throw new Error('recording-editor-start: invalid source id');
  if (payload.operation !== 'trim' && payload.operation !== 'gif') throw new Error('recording-editor-start: operation must be trim or gif');
  const startMs = numberInRange(payload.startMs, 0, RECORDING_EDITOR_TRIM_MAX_MS, true);
  const endMs = numberInRange(payload.endMs, 0, RECORDING_EDITOR_TRIM_MAX_MS, true);
  if (startMs === null || endMs === null || startMs >= endMs) throw new Error('recording-editor-start: invalid time range');
  const durationMs = endMs - startMs;
  const audio = payload.audio === undefined ? 'original' : payload.audio;
  if (!['original', 'mute', 'system', 'microphone'].includes(audio)) throw new Error('recording-editor-start: invalid audio selection');
  const maxDurationMs = payload.maxDurationMs === undefined ? null : numberInRange(payload.maxDurationMs, 1, RECORDING_EDITOR_TRIM_MAX_MS, true);
  if (payload.maxDurationMs !== undefined && maxDurationMs === null) throw new Error('recording-editor-start: invalid maximum duration');
  if (maxDurationMs !== null && durationMs > maxDurationMs) throw new Error('recording-editor-start: selected range exceeds maximum duration');
  const fps = payload.fps === undefined ? 15 : numberInRange(payload.fps, RECORDING_EDITOR_GIF_MIN_FPS, RECORDING_EDITOR_GIF_MAX_FPS, true);
  const width = payload.width === undefined ? 640 : numberInRange(payload.width, 2, RECORDING_EDITOR_GIF_MAX_WIDTH, true);
  if (payload.operation === 'gif') {
    if (durationMs < RECORDING_EDITOR_GIF_MIN_MS || durationMs > RECORDING_EDITOR_GIF_MAX_MS) throw new Error('recording-editor-start: GIF duration must be 1 to 15 seconds');
    if (fps === null) throw new Error('recording-editor-start: GIF FPS must be 5 to 30');
    if (width === null) throw new Error('recording-editor-start: GIF width must be 2 to 1920');
  } else if (payload.fps !== undefined && fps === null) {
    throw new Error('recording-editor-start: invalid GIF FPS');
  } else if (payload.width !== undefined && width === null) {
    throw new Error('recording-editor-start: invalid GIF width');
  }
  const outputName = normalizeRecordingEditorOutputName(payload.outputName);
  if (outputName === null) throw new Error('recording-editor-start: invalid output name');
  return {
    sourceId: payload.sourceId,
    operation: payload.operation,
    startMs,
    endMs,
    durationMs,
    audio,
    maxDurationMs,
    fps,
    width,
    outputName,
  };
}

function seconds(ms) {
  return (ms / 1000).toFixed(3);
}

export function recordingEditorTrimArguments(inputPath, outputPath, startMs, endMs, audio = 'original', audioStreamIndex = null) {
  const start = numberInRange(startMs, 0, RECORDING_EDITOR_TRIM_MAX_MS, true);
  const end = numberInRange(endMs, 1, RECORDING_EDITOR_TRIM_MAX_MS, true);
  if (start === null || end === null || start >= end || typeof inputPath !== 'string' || typeof outputPath !== 'string') return null;
  const args = [
    '-hide_banner', '-loglevel', 'error', '-nostdin', '-progress', 'pipe:1', '-nostats',
    '-ss', seconds(start), '-i', inputPath, '-t', seconds(end - start),
    ...(Array.isArray(audioStreamIndex) && audioStreamIndex.length === 2 && audioStreamIndex.every(Number.isInteger)
      ? ['-filter_complex', `[0:${audioStreamIndex[0]}][0:${audioStreamIndex[1]}]amix=inputs=2:duration=longest:normalize=0[clip_audio]`, '-map', '0:v:0', '-map', '[clip_audio]']
      : Number.isInteger(audioStreamIndex) && audioStreamIndex >= 0 ? ['-map', '0:v:0', '-map', `0:${audioStreamIndex}`]
        : ['-map', '0:v:0', ...(audio === 'mute' ? [] : ['-map', '0:a?'])]),
    '-c:v', 'libx264', '-preset', 'veryfast', '-crf', '18',
    ...(audio === 'mute' ? ['-an'] : ['-c:a', 'aac']),
    ...(audioStreamIndex !== null ? ['-metadata:s:a:0', `handler_name=${audio === 'system' ? 'System Audio' : audio === 'microphone' ? 'Microphone' : 'Combined Audio'}`] : []),
    '-avoid_negative_ts', 'make_zero', '-movflags', '+faststart',
    '-f', 'mp4', '-y', outputPath,
  ];
  return args;
}

export function recordingEditorCopyArguments(inputPath, outputPath, startMs, endMs) {
  const start = numberInRange(startMs, 0, RECORDING_EDITOR_TRIM_MAX_MS, true);
  const end = numberInRange(endMs, 1, RECORDING_EDITOR_TRIM_MAX_MS, true);
  if (start === null || end === null || start >= end || typeof inputPath !== 'string' || typeof outputPath !== 'string') return null;
  return [
    '-hide_banner', '-loglevel', 'error', '-nostdin', '-progress', 'pipe:1', '-nostats',
    '-ss', seconds(start), '-i', inputPath, '-t', seconds(end - start),
    '-map', '0:v:0', '-map', '0:a?', '-c', 'copy',
    '-avoid_negative_ts', 'make_zero', '-movflags', '+faststart',
    '-f', 'mp4', '-y', outputPath,
  ];
}

export function recordingEditorGifFilter(fps, width) {
  return `fps=${fps},scale=${width}:-2:flags=lanczos,${RECORDING_EDITOR_GIF_PALETTE_FILTER}`;
}

export function recordingEditorGifArguments(inputPath, outputPath, startMs, endMs, fps = 15, width = 640) {
  const start = numberInRange(startMs, 0, RECORDING_EDITOR_TRIM_MAX_MS, true);
  const end = numberInRange(endMs, 1, RECORDING_EDITOR_TRIM_MAX_MS, true);
  const frameRate = numberInRange(fps, RECORDING_EDITOR_GIF_MIN_FPS, RECORDING_EDITOR_GIF_MAX_FPS, true);
  const maxWidth = numberInRange(width, 2, RECORDING_EDITOR_GIF_MAX_WIDTH, true);
  if (start === null || end === null || start >= end || end - start < RECORDING_EDITOR_GIF_MIN_MS || end - start > RECORDING_EDITOR_GIF_MAX_MS || frameRate === null || maxWidth === null || typeof inputPath !== 'string' || typeof outputPath !== 'string') return null;
  return [
    '-hide_banner', '-loglevel', 'error', '-nostdin', '-progress', 'pipe:1', '-nostats',
    '-ss', seconds(start), '-i', inputPath, '-t', seconds(end - start),
    '-vf', recordingEditorGifFilter(frameRate, maxWidth),
    '-loop', '0', '-f', 'gif', '-y', outputPath,
  ];
}

function artifactExtension(operation) { return operation === 'gif' ? '.gif' : '.mp4'; }

function isRegular(stat) { return Boolean(stat?.isFile?.()) && !stat?.isSymbolicLink?.(); }

function isReparse(stat) {
  return Boolean(stat?.isSymbolicLink?.() || stat?.isJunction?.() || stat?.isReparsePoint?.() || stat?.reparsePoint === true || stat?.attributes?.reparsePoint === true);
}

function realpath(fsImpl, value) {
  try {
    const fn = fsImpl.realpathSync?.native ?? fsImpl.realpathSync;
    return fn.call(fsImpl.realpathSync, value);
  } catch { return null; }
}

function safeArtifactPath(root, relativePath, fsImpl = fs, { allowMissing = false, allowedExtensions = EDITOR_OUTPUT_EXTENSIONS } = {}) {
  if (typeof root !== 'string' || typeof relativePath !== 'string' || !relativePath || path.isAbsolute(relativePath)) return null;
  const candidate = path.resolve(root, relativePath);
  if (!isPathWithinRoot(root, candidate) || !allowedExtensions.includes(path.extname(candidate).toLowerCase())) return null;
  const rootResolved = path.resolve(root);
  let current = candidate;
  const chain = [];
  while (true) {
    let stat;
    try { stat = fsImpl.lstatSync(current); }
    catch (error) {
      if (allowMissing && current === candidate && error?.code === 'ENOENT') {
        current = path.dirname(current);
        continue;
      }
      return null;
    }
    if (isReparse(stat)) return null;
    const canonical = realpath(fsImpl, current);
    if (!canonical) return null;
    chain.push({ path: current, canonical });
    if (current === rootResolved) break;
    const parent = path.dirname(current);
    if (parent === current || !isPathWithinRoot(rootResolved, parent, { allowRoot: true })) return null;
    current = parent;
  }
  if (chain.length === 0 || path.resolve(chain.at(-1).path) !== rootResolved) return null;
  if (!allowMissing) {
    try { if (!isRegular(fsImpl.statSync(candidate))) return null; } catch { return null; }
  }
  const realRoot = chain.at(-1).canonical;
  const realCandidate = allowMissing && chain.length === 1 ? candidate : (realpath(fsImpl, candidate) ?? candidate);
  if (!isPathWithinRoot(realRoot, realCandidate)) return null;
  return candidate;
}

export function resolveSafeRecordingEditorPath(root, relativePath, fsImpl = fs, options = {}) {
  return safeArtifactPath(root, relativePath, fsImpl, options);
}

function sameIdentity(a, b) {
  if (!a || !b) return false;
  for (const key of ['dev', 'ino', 'size', 'mtimeMs']) {
    if (a[key] !== undefined && b[key] !== undefined && String(a[key]) !== String(b[key])) return false;
  }
  return true;
}

function hasUsableFile(fsImpl, filePath, extension = null) {
  try {
    const stat = fsImpl.statSync(filePath);
    return isRegular(stat) && stat.size > 0 && (!extension || path.extname(filePath).toLowerCase() === extension);
  } catch { return false; }
}

function uniqueName(root, baseName, extension, fsImpl, random = randomUUID) {
  const safeBase = normalizeRecordingEditorOutputName(baseName) ?? 'Arc Edit';
  for (let attempt = 0; attempt < 100; attempt += 1) {
    const suffix = attempt === 0 ? '' : ` (${attempt + 1})`;
    const candidate = path.join(root, `${safeBase.slice(0, Math.max(1, RECORDING_EDITOR_OUTPUT_NAME_MAX - suffix.length - extension.length))}${suffix}${extension}`);
    if (!isPathWithinRoot(root, candidate)) throw new Error('editor output escaped recording folder');
    try { fsImpl.lstatSync(candidate); } catch (error) {
      if (error?.code === 'ENOENT') return candidate;
    }
  }
  const randomSuffix = String(random()).replace(/[^A-Za-z0-9_-]/g, '').slice(0, 12) || 'output';
  return path.join(root, `Arc Edit ${randomSuffix}${extension}`);
}

function tempPath(outputPath, id) { return `${outputPath}.arc-editor-${id}.tmp`; }

function publicJob(job) {
  const result = { jobId: job.jobId, state: job.state, progress: job.progress };
  if (job.clip) result.clip = job.clip;
  if (job.artifact) result.artifact = job.artifact;
  if (job.error) result.error = job.error;
  return result;
}

/** FFmpeg progress in seconds from `-progress pipe:1` (`out_time_us`,
 *  and the historical `out_time_ms`, both microseconds) or the human
 *  `time=` stats line. `N/A` blocks are ignored so callers never see NaN. */
export function ffmpegProgressSeconds(output) {
  const text = String(output ?? '');
  for (const key of ['out_time_us=', 'out_time_ms=']) {
    const marker = text.lastIndexOf(key);
    if (marker < 0) continue;
    const value = Number.parseFloat(text.slice(marker + key.length));
    if (Number.isFinite(value) && value >= 0) return value / 1_000_000;
  }
  // Match the stats field itself, not `out_time=` from machine progress.
  const matches = [...text.matchAll(/(?:^|\s)time=(\d+):(\d+):(\d+(?:\.\d+)?)/g)];
  const last = matches.at(-1);
  if (!last) return null;
  return Number(last[1]) * 3600 + Number(last[2]) * 60 + Number(last[3]);
}

/** Percentage for the clip dialog from encoded media time. Capped at 95 so
 *  100 is only reported when the finished file is published; invalid totals
 *  keep the initial 1 % instead of producing NaN. */
export function recordingEditorProgressPercent(elapsedSeconds, selectedSeconds) {
  const elapsed = Number(elapsedSeconds);
  const selected = Number(selectedSeconds);
  if (!Number.isFinite(elapsed) || !Number.isFinite(selected) || selected <= 0) return 1;
  return Math.min(95, Math.max(1, Math.round((Math.max(0, elapsed) / selected) * 95)));
}

function spawnOnce(spawn, executable, args, timeoutMs, { onProgress, cancelled, onChild } = {}) {
  return new Promise((resolve) => {
    let child = null;
    let settled = false;
    let stderr = '';
    let stdout = '';
    const finish = (value) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      resolve({ ...value, stderr, stdout });
    };
    const timer = setTimeout(() => {
      try { child?.kill(); } catch {}
      finish({ ok: false, timedOut: true, stderr });
    }, timeoutMs);
    try {
      child = spawn(executable, args, { windowsHide: true, shell: false, stdio: ['ignore', 'pipe', 'pipe'] });
      onChild?.(child);
      const reportProgress = (text) => {
        const seconds = ffmpegProgressSeconds(text);
        if (seconds !== null) onProgress?.(seconds);
      };
      const handleProgress = (chunk) => {
        stderr = `${stderr}${String(chunk)}`.slice(-8192);
        reportProgress(stderr);
      };
      child.stdout?.on?.('data', (chunk) => {
        stdout = `${stdout}${String(chunk)}`.slice(-8192);
        reportProgress(stdout);
      });
      child.stderr?.on?.('data', handleProgress);
      child.once('error', (error) => finish({ ok: false, error, stderr }));
      child.once('close', (code, signal) => finish({ ok: code === 0 && !cancelled?.(), code, signal, stderr }));
    } catch (error) { finish({ ok: false, error, stderr }); }
    // A mocked child can expose no stderr/event methods. The timer remains the
    // bounded fail-safe for that case.
  });
}

async function probeFile({ fsImpl, spawn, executable, filePath, expectedDurationMs }) {
  if (!hasUsableFile(fsImpl, filePath)) return false;
  if (!executable) return true;
  const result = await spawnOnce(spawn, executable, ['-v', 'error', '-show_entries', 'format=duration', '-of', 'json', '-i', filePath], PROBE_TIMEOUT_MS);
  if (!result.ok) return false;
  try {
    const parsed = JSON.parse(String(result.stdout ?? ''));
    const duration = Number(parsed?.format?.duration);
    // A nonempty file is not proof that the selected range was exported.
    // Allow one low-frame-rate frame plus AAC padding, never extra seconds.
    return Number.isFinite(duration) && duration > 0
      && Math.abs(duration * 1000 - expectedDurationMs) <= 250;
  } catch { return false; }
}

export function recordingEditorIsHdrTransfer(transfer) {
  const value = typeof transfer === 'string' ? transfer.toLowerCase() : '';
  return value === 'smpte2084' || value === 'arib-std-b67';
}

export function recordingAudioStreams(streams) {
  const audio = (Array.isArray(streams) ? streams : []).filter((stream) => stream.codec_type === 'audio' && Number.isInteger(stream.index));
  const named = (pattern) => {
    const matches = audio.filter((stream) => pattern.test(`${stream.tags?.title ?? ''} ${stream.tags?.handler_name ?? ''}`));
    return matches.length === 1 ? matches[0].index : null;
  };
  // Never guess that the first audio track is system-only: older files have
  // one combined track and cannot be separated after recording.
  return { system: named(/\b(system|desktop|game|output_game)\b/i), microphone: named(/\b(microphone|mic|input_mic)\b/i), mixed: audio.length > 0 };
}

export function createRecordingEditorService({
  recordingStore,
  resolveFfmpegPath = () => null,
  resolveFfprobePath = () => null,
  spawn = spawnProcess,
  fsImpl = fs,
  now = () => new Date().toISOString(),
  randomId = () => randomUUID().replace(/-/g, ''),
  maxConcurrent = 1,
  timeoutMs = DEFAULT_TIMEOUT_MS,
  openFile = async () => false,
  copyFile = async () => false,
  openFolder = async () => false,
  shareFile = async () => false,
} = {}) {
  const jobs = new Map();
  const queue = [];
  let running = 0;

  async function colorTransferForPath(filePath) {
    const executable = resolveFfprobePath();
    if (!executable) return null;
    const result = await spawnOnce(spawn, executable, ['-v', 'error', '-select_streams', 'v:0', '-show_entries', 'stream=color_transfer', '-of', 'json', '-i', filePath], PROBE_TIMEOUT_MS);
    if (!result.ok) return null;
    try { return JSON.parse(result.stdout)?.streams?.[0]?.color_transfer ?? null; } catch { return null; }
  }

  async function audioStreamsForPath(filePath) {
    const executable = resolveFfprobePath();
    if (!executable) return { system: null, microphone: null, mixed: false, durationMs: null };
    const result = await spawnOnce(spawn, executable, ['-v', 'error', '-show_streams', '-show_format', '-of', 'json', '-i', filePath], PROBE_TIMEOUT_MS);
    if (!result.ok) throw new Error('Could not inspect recording audio');
    try {
      const parsed = JSON.parse(result.stdout);
      const duration = Number(parsed?.format?.duration);
      return {
        ...recordingAudioStreams(parsed?.streams),
        durationMs: Number.isFinite(duration) && duration > 0 ? duration * 1000 : null,
      };
    }
    catch { throw new Error('Could not inspect recording audio'); }
  }

  const update = (job, patch) => Object.assign(job, patch, { progress: Math.min(100, Math.max(0, Number(patch.progress ?? job.progress) || 0)) });
  const fail = (job, message) => update(job, { state: 'error', progress: 0, error: String(message || 'Recording editor failed').slice(0, 256), child: null });
  const processQueue = () => {
    while (running < Math.max(1, maxConcurrent) && queue.length) {
      const job = queue.shift();
      if (!job || job.state !== 'queued') continue;
      running += 1;
      void runJob(job).finally(() => { running -= 1; processQueue(); });
    }
  };

  async function runJob(job) {
    update(job, { state: 'running', progress: 1 });
    let temp = null;
    let outputPath = null;
    let published = false;
    try {
      const settings = await recordingStore?.settings?.();
      const root = typeof settings?.location === 'string' ? path.resolve(settings.location) : null;
      const sourceClip = await recordingStore?.clipById?.(job.request.sourceId);
      if (!root || !sourceClip || !safeVideoExtension(sourceClip.relativePath)) throw new Error('Source clip is unavailable');
      const sourcePath = resolveSafeRecordingPath(root, sourceClip.relativePath, fsImpl);
      if (!sourcePath) throw new Error('Source clip path is unsafe');
      const sourceStat = fsImpl.statSync(sourcePath);
      if (!isRegular(sourceStat)) throw new Error('Source clip is not a regular file');
      const outputExtension = artifactExtension(job.request.operation);
      outputPath = uniqueName(root, job.request.outputName, outputExtension, fsImpl, randomId);
      if (!safeArtifactPath(root, path.relative(root, outputPath), fsImpl, { allowMissing: true })) throw new Error('Output path is unsafe');
      temp = tempPath(outputPath, job.jobId);
      if (!safeArtifactPath(root, path.relative(root, temp), fsImpl, { allowMissing: true, allowedExtensions: ['.tmp'] })) throw new Error('Temporary output path is unsafe');
      const executable = resolveFfmpegPath();
      if (!executable) throw new Error('Bundled FFmpeg is unavailable');
      if (job.request.operation === 'gif' && recordingEditorIsHdrTransfer(await colorTransferForPath(sourcePath))) {
        throw new Error(RECORDING_EDITOR_HDR_GIF_MESSAGE);
      }
      let audioStreamIndex = null;
      let outputDurationVerified = false;
      if (job.request.audio === 'system' || job.request.audio === 'microphone') {
        const tracks = await audioStreamsForPath(sourcePath);
        audioStreamIndex = tracks[job.request.audio];
        if (audioStreamIndex === null) throw new Error(`This recording has no separate ${job.request.audio} audio track`);
      } else if (job.request.audio === 'original' && resolveFfprobePath()) {
        const tracks = await audioStreamsForPath(sourcePath);
        if (tracks.system !== null && tracks.microphone !== null && tracks.system !== tracks.microphone) audioStreamIndex = [tracks.system, tracks.microphone];
      }
      const progressOptions = {
        cancelled: () => job.cancelRequested,
        onProgress: (elapsedSec) => {
          const progress = recordingEditorProgressPercent(elapsedSec, job.request.durationMs / 1000);
          update(job, { progress: Math.max(job.progress, progress) });
        },
        onChild: (child) => { job.child = child; },
      };
      const operationTimeoutMs = recordingEditorOperationTimeoutMs(job.request.durationMs, timeoutMs);
      let result = null;
      // Existing encoded video with the original audio can be clipped by
      // copying packets. This makes Create Clip feel immediate; the exact
      // encoder path remains the fallback when a keyframe makes the copy
      // exceed the selected range or when audio needs mixing/removal.
      if (job.request.operation === 'trim' && job.request.audio === 'original' && audioStreamIndex === null) {
        const copyArgs = recordingEditorCopyArguments(sourcePath, temp, job.request.startMs, job.request.endMs);
        if (copyArgs) {
          result = await spawnOnce(spawn, executable, copyArgs, operationTimeoutMs, progressOptions);
          const copyValid = result.ok && hasUsableFile(fsImpl, temp)
            && await probeFile({ fsImpl, spawn, executable: resolveFfprobePath(), filePath: temp, expectedDurationMs: job.request.durationMs });
          if (!copyValid) {
            try { fsImpl.unlinkSync(temp); } catch { /* next attempt replaces it */ }
            result = null;
          } else outputDurationVerified = true;
        }
      }
      if (!result) {
        const args = job.request.operation === 'gif'
          ? recordingEditorGifArguments(sourcePath, temp, job.request.startMs, job.request.endMs, job.request.fps, job.request.width)
          : recordingEditorTrimArguments(sourcePath, temp, job.request.startMs, job.request.endMs, job.request.audio, audioStreamIndex);
        if (!args) throw new Error('Invalid editor bounds');
        result = await spawnOnce(spawn, executable, args, operationTimeoutMs, progressOptions);
      }
      if (job.cancelRequested || result.signal === 'SIGTERM' || result.signal === 'SIGKILL') {
        update(job, { state: 'cancelled', progress: 0, child: null });
        return;
      }
      if (!result.ok) throw new Error(result.timedOut ? 'FFmpeg timed out' : (result.error?.message || 'FFmpeg failed'));
      if (!hasUsableFile(fsImpl, temp)) throw new Error('FFmpeg produced an invalid output');
      const currentSource = fsImpl.statSync(sourcePath);
      if (!sameIdentity(sourceStat, currentSource)) throw new Error('Source clip changed during editing');
      if (!outputDurationVerified
        && !await probeFile({ fsImpl, spawn, executable: resolveFfprobePath(), filePath: temp, expectedDurationMs: job.request.durationMs })) throw new Error('Output duration does not match the selected range');
      if (job.cancelRequested) {
        update(job, { state: 'cancelled', progress: 0, child: null });
        return;
      }
      try { fsImpl.lstatSync(outputPath); throw new Error('Output collision'); } catch (error) { if (error?.code !== 'ENOENT') throw error; }
      fsImpl.renameSync(temp, outputPath);
      temp = null;
      published = true;
      const outputRelative = path.relative(root, outputPath);
      if (!safeArtifactPath(root, outputRelative, fsImpl) || !hasUsableFile(fsImpl, outputPath, outputExtension)) throw new Error('Published output is unsafe');
      if (job.request.operation === 'trim') {
        const sourceMarkers = Array.isArray(sourceClip.markerSummaries) ? sourceClip.markerSummaries : [];
        const markerSummaries = sourceMarkers
          .filter((marker) => Number.isFinite(marker?.atMs) && marker.atMs >= job.request.startMs && marker.atMs <= job.request.endMs)
          .slice(0, 500)
          .map((marker) => ({ ...marker, atMs: Math.max(0, Math.round(marker.atMs - job.request.startMs)) }));
        const apmSamples = mapRecordingApmSamplesToClip(sourceClip.apmSamples, { sourceStartMs: job.request.startMs, sourceEndMs: job.request.endMs });
        const apmValues = apmSamples.map((sample) => sample.apm);
        const clip = await recordingStore.recordClip({
          relativePath: outputRelative,
          fileName: path.basename(outputPath),
          editorVersion: RECORDING_EDITOR_VERSION,
          markerSummaries,
          apmSamples,
          apmAverage: apmValues.length ? Math.round(apmValues.reduce((sum, value) => sum + value, 0) / apmValues.length) : null,
          apmPeak: apmValues.length ? Math.max(...apmValues) : null,
          ...(typeof sourceClip.apmAvailable === 'boolean' ? { apmAvailable: sourceClip.apmAvailable } : {}),
        });
        update(job, { state: 'ready', progress: 100, child: null, clip });
      } else {
        update(job, { state: 'ready', progress: 100, child: null, artifact: { kind: 'gif', fileName: path.basename(outputPath), relativePath: outputRelative, extension: '.gif', durationMs: job.request.durationMs, fps: job.request.fps, width: job.request.width } });
      }
    } catch (error) {
      if (job.cancelRequested) update(job, { state: 'cancelled', progress: 0, child: null });
      else fail(job, error?.message ?? error);
    } finally {
      if (temp) { try { fsImpl.unlinkSync(temp); } catch {} }
      if (published && outputPath && job.state !== 'ready') { try { fsImpl.unlinkSync(outputPath); } catch {} }
      job.child = null;
    }
  }

  return {
    async audio(sourceId) {
      if (!isOpaqueClipId(sourceId)) throw new Error('Invalid source clip');
      const settings = await recordingStore?.settings?.();
      const clip = await recordingStore?.clipById?.(sourceId);
      const sourcePath = settings?.location && clip ? resolveSafeRecordingPath(path.resolve(settings.location), clip.relativePath, fsImpl) : null;
      if (!sourcePath) throw new Error('Source clip is unavailable');
      const tracks = await audioStreamsForPath(sourcePath);
      return { system: tracks.system !== null, microphone: tracks.microphone !== null, mixed: tracks.mixed };
    },
    async start(payload) {
      const request = normalizeRecordingEditorRequest(payload);
      const jobId = randomId();
      if (!EDITOR_ID.test(jobId)) throw new Error('Could not allocate editor job id');
      const job = { jobId, request, state: 'queued', progress: 0, error: null, clip: null, artifact: null, child: null, cancelRequested: false, createdAt: now() };
      jobs.set(jobId, job);
      queue.push(job);
      queueMicrotask(processQueue);
      return publicJob(job);
    },
    status(jobId) {
      if (!EDITOR_ID.test(jobId) || !jobs.has(jobId)) throw new Error('recording-editor-status: job not found');
      return publicJob(jobs.get(jobId));
    },
    cancel(jobId) {
      if (!EDITOR_ID.test(jobId) || !jobs.has(jobId)) throw new Error('recording-editor-cancel: job not found');
      const job = jobs.get(jobId);
      if (job.state === 'queued') {
        job.cancelRequested = true;
        update(job, { state: 'cancelled', progress: 0 });
      } else if (job.state === 'running') {
        job.cancelRequested = true;
        try { job.child?.kill?.(); } catch {}
      }
      return publicJob(job);
    },
    async open(jobId) {
      if (!EDITOR_ID.test(jobId) || !jobs.has(jobId)) throw new Error('recording-editor-open: job not found');
      const job = jobs.get(jobId);
      if (job.state !== 'ready') throw new Error('recording-editor-open: job is not ready');
      const artifact = job.artifact ?? (job.clip ? { kind: 'clip', fileName: job.clip.fileName, relativePath: job.clip.relativePath } : null);
      if (!artifact || typeof artifact.relativePath !== 'string') throw new Error('recording-editor-open: artifact is unavailable');
      const settings = await recordingStore?.settings?.();
      const root = path.resolve(settings?.location ?? '');
      const filePath = resolveSafeRecordingEditorPath(root, artifact.relativePath, fsImpl);
      if (!filePath) throw new Error('recording-editor-open: artifact path is unsafe');
      if (!(await openFile(filePath))) throw new Error('recording-editor-open: could not open artifact');
      return { ok: true };
    },
    async share(jobId) {
      if (!EDITOR_ID.test(jobId) || !jobs.has(jobId)) throw new Error('recording-editor-share: job not found');
      const job = jobs.get(jobId);
      if (job.state !== 'ready') throw new Error('recording-editor-share: job is not ready');
      const artifact = job.artifact ?? (job.clip ? { kind: 'clip', fileName: job.clip.fileName, relativePath: job.clip.relativePath } : null);
      if (!artifact || typeof artifact.relativePath !== 'string') throw new Error('recording-editor-share: artifact is unavailable');
      const settings = await recordingStore?.settings?.();
      const root = path.resolve(settings?.location ?? '');
      const filePath = resolveSafeRecordingEditorPath(root, artifact.relativePath, fsImpl);
      if (!filePath) throw new Error('recording-editor-share: artifact path is unsafe');
      if (!(await shareFile(filePath, path.dirname(filePath)))) throw new Error('recording-editor-share: could not share artifact');
      return { ok: true };
    },
    async copy(jobId) {
      if (!EDITOR_ID.test(jobId) || !jobs.has(jobId)) throw new Error('recording-editor-copy: job not found');
      const job = jobs.get(jobId);
      if (job.state !== 'ready') throw new Error('recording-editor-copy: job is not ready');
      const artifact = job.artifact ?? (job.clip ? { kind: 'clip', fileName: job.clip.fileName, relativePath: job.clip.relativePath } : null);
      if (!artifact || typeof artifact.relativePath !== 'string') throw new Error('recording-editor-copy: artifact is unavailable');
      const settings = await recordingStore?.settings?.();
      const root = path.resolve(settings?.location ?? '');
      const filePath = resolveSafeRecordingEditorPath(root, artifact.relativePath, fsImpl);
      if (!filePath) throw new Error('recording-editor-copy: artifact path is unsafe');
      if (!(await copyFile(filePath))) throw new Error('recording-editor-copy: could not copy artifact');
      return { ok: true };
    },
    async folder(jobId) {
      if (!EDITOR_ID.test(jobId) || !jobs.has(jobId)) throw new Error('recording-editor-folder: job not found');
      const job = jobs.get(jobId);
      if (job.state !== 'ready') throw new Error('recording-editor-folder: job is not ready');
      const artifact = job.artifact ?? (job.clip ? { kind: 'clip', fileName: job.clip.fileName, relativePath: job.clip.relativePath } : null);
      if (!artifact || typeof artifact.relativePath !== 'string') throw new Error('recording-editor-folder: artifact is unavailable');
      const settings = await recordingStore?.settings?.();
      const root = path.resolve(settings?.location ?? '');
      const filePath = resolveSafeRecordingEditorPath(root, artifact.relativePath, fsImpl);
      if (!filePath) throw new Error('recording-editor-folder: artifact path is unsafe');
      if (!(await openFolder(path.dirname(filePath)))) throw new Error('recording-editor-folder: could not open artifact folder');
      return { ok: true };
    },
    shutdown() {
      for (const job of jobs.values()) if (job.state === 'queued' || job.state === 'running') {
        job.cancelRequested = true;
        try { job.child?.kill?.(); } catch {}
        if (job.state === 'queued') update(job, { state: 'cancelled', progress: 0 });
      }
    },
    _jobs: jobs,
  };
}

export const editorTrimArguments = recordingEditorTrimArguments;
export const editorGifArguments = recordingEditorGifArguments;
