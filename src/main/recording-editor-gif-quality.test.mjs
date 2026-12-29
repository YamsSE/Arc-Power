import test from 'node:test';
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { recordingEditorGifArguments } from './recording-editor.js';

// Synthetic-only regression test for GIF export colour quality. It never reads
// a user recording, the GPU or the running app: the source clip is generated
// with FFmpeg's lavfi sources and the GIF is inspected as bytes and raw video.
const here = path.dirname(fileURLToPath(import.meta.url));
const repo = path.resolve(here, '..', '..');
const runtime = path.join(repo, 'recording-runtime', 'bin', '64bit');
const ffmpeg = process.env.ARC_POWER_FFMPEG || path.join(runtime, 'ffmpeg.exe');
const ffprobe = process.env.ARC_POWER_FFPROBE || path.join(runtime, 'ffprobe.exe');
const skip = !fs.existsSync(ffmpeg) || !fs.existsSync(ffprobe) ? 'bundled FFmpeg/FFprobe is unavailable' : false;

const FPS = 15;
const WIDTH = 640;
const RANGE_MS = 2000;
// Solid dark-UI-like patches, including the dark blues the default GIF palette
// used to crush. Coordinates are in the 640x360 source.
const PATCHES = [
  ['navy', 0, 0, 160, 120, '0x0a1428'],
  ['blue', 180, 20, 160, 120, '0x123c78'],
  ['azure', 360, 40, 160, 120, '0x1e5aa0'],
  ['black', 0, 180, 160, 120, '0x061018'],
  ['red', 180, 200, 160, 120, '0x7a1f1f'],
  ['green', 360, 220, 160, 120, '0x1f7a3d'],
];

function run(executable, args, binary = true) {
  const result = spawnSync(executable, args, { maxBuffer: 512 * 1024 * 1024 });
  if (result.error) throw result.error;
  if (result.status !== 0) throw new Error(path.basename(executable) + ' failed (' + result.status + '): ' + String(result.stderr).slice(-800));
  return binary ? result.stdout : result.stdout.toString();
}

function gifInfo(file) {
  const data = fs.readFileSync(file);
  const packed = data[10];
  const gctSize = (packed & 0x80) ? 3 * 2 ** ((packed & 0x07) + 1) : 0;
  const gct = data.subarray(13, 13 + gctSize);
  const colors = new Set();
  const blue = new Set();
  for (let index = 0; index < gct.length; index += 3) {
    colors.add(gct[index] + ',' + gct[index + 1] + ',' + gct[index + 2]);
    blue.add(gct[index + 2]);
  }
  return { bytes: data.length, width: data.readUInt16LE(6), height: data.readUInt16LE(8), colors: colors.size, blue: blue.size };
}

function decodeFrames(file, width, height) {
  const raw = run(ffmpeg, ['-hide_banner', '-loglevel', 'error', '-i', file, '-fps_mode', 'passthrough', '-f', 'rawvideo', '-pix_fmt', 'rgb24', 'pipe:1']);
  const size = width * height * 3;
  const frames = [];
  for (let offset = 0; offset + size <= raw.length; offset += size) frames.push(raw.subarray(offset, offset + size));
  return frames;
}

function referenceFrame(ms) {
  return run(ffmpeg, ['-hide_banner', '-loglevel', 'error', '-ss', (ms / 1000).toFixed(3), '-i', referenceInput,
    '-vf', 'fps=' + FPS + ',scale=' + WIDTH + ':-2:flags=lanczos', '-frames:v', '1', '-f', 'rawvideo', '-pix_fmt', 'rgb24', 'pipe:1']);
}

function channelMae(left, right) {
  assert.equal(left.length, right.length);
  const sums = [0, 0, 0];
  for (let index = 0; index < left.length; index += 3) for (let channel = 0; channel < 3; channel += 1) sums[channel] += Math.abs(left[index + channel] - right[index + channel]);
  return sums.map((sum) => sum / (left.length / 3));
}

function patchMean(frame, width, [, x, y, w, h]) {
  const sums = [0, 0, 0];
  let count = 0;
  for (let row = y; row < y + h; row += 1) for (let column = x; column < x + w; column += 1) {
    const index = (row * width + column) * 3;
    sums[0] += frame[index]; sums[1] += frame[index + 1]; sums[2] += frame[index + 2];
    count += 1;
  }
  return sums.map((sum) => sum / count);
}

let referenceInput = '';

test('GIF export keeps dark colours, a stable static region, and the requested duration', { skip }, () => {
  const work = fs.mkdtempSync(path.join(os.tmpdir(), 'arc-gif-quality-'));
  try {
    const fixture = path.join(work, 'fixture.mp4');
    referenceInput = fixture;
    const boxes = PATCHES.map(([, x, y, w, h, color]) => 'drawbox=x=' + x + ':y=' + y + ':w=' + w + ':h=' + h + ':color=' + color + '@1:t=fill').join(',');
    run(ffmpeg, ['-hide_banner', '-loglevel', 'error', '-f', 'lavfi', '-i', 'testsrc2=size=640x360:rate=30:duration=2',
      '-vf', boxes, '-t', '2', '-c:v', 'libx264', '-preset', 'ultrafast', '-pix_fmt', 'yuv420p',
      '-colorspace', 'bt709', '-color_primaries', 'bt709', '-color_trc', 'bt709', '-y', fixture]);

    const output = path.join(work, 'export.gif');
    const args = recordingEditorGifArguments(fixture, output, 0, RANGE_MS, FPS, WIDTH);
    assert.ok(args, 'the production argument builder rejected a valid range');
    run(ffmpeg, args);
    const info = gifInfo(output);
    assert.ok(info.blue >= 64, 'blue palette levels ' + info.blue + ' < 64');

    // Red/green guard: the bare fps/scale chain must fail the palette assertion.
    const legacy = path.join(work, 'legacy.gif');
    run(ffmpeg, ['-hide_banner', '-loglevel', 'error', '-nostdin', '-ss', '0.000', '-i', fixture, '-t', '2.000',
      '-vf', 'fps=' + FPS + ',scale=' + WIDTH + ':-2:flags=lanczos', '-loop', '0', '-f', 'gif', '-y', legacy]);
    assert.ok(gifInfo(legacy).blue < 64, 'the bare fps/scale chain unexpectedly passed the palette assertion');

    const frames = decodeFrames(output, info.width, info.height);
    assert.ok(frames.length >= 25, 'decoded ' + frames.length + ' frames');
    const sample = 7;
    const reference = referenceFrame(Math.round((sample * 1000) / FPS));
    const mae = channelMae(frames[sample], reference);
    assert.ok(mae.every((value) => value <= 6), 'per-channel MAE ' + mae.map((value) => value.toFixed(2)));
    for (const patch of PATCHES) {
      const [label, ...rect] = patch;
      const got = patchMean(frames[sample], info.width, patch);
      const want = patchMean(reference, info.width, patch);
      const error = Math.max(...got.map((value, channel) => Math.abs(value - want[channel])));
      assert.ok(error <= 1.5, label + ' patch error ' + error.toFixed(2));
    }

    // diff_mode=rectangle copies unchanged pixels, so a static patch cannot flicker.
    let staticDeviation = 0;
    for (let row = 20; row < 80; row += 1) for (let column = 20; column < 80; column += 1) {
      const index = (row * info.width + column) * 3;
      for (let channel = 0; channel < 3; channel += 1) {
        const base = frames[0][index + channel];
        for (const frame of frames) staticDeviation = Math.max(staticDeviation, Math.abs(frame[index + channel] - base));
      }
    }
    assert.ok(staticDeviation <= 1, 'static region flicker ' + staticDeviation);

    const durationMs = Number(run(ffprobe, ['-v', 'error', '-show_entries', 'format=duration', '-of', 'default=nw=1:nk=1', output], false).trim()) * 1000;
    assert.ok(Math.abs(durationMs - RANGE_MS) <= 250, 'GIF duration ' + durationMs.toFixed(0) + ' ms');
  } finally {
    fs.rmSync(work, { recursive: true, force: true });
  }
});
