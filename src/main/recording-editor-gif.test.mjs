import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { EventEmitter } from 'node:events';
import { fileURLToPath } from 'node:url';
import {
  RECORDING_EDITOR_GIF_PALETTE_FILTER,
  RECORDING_EDITOR_HDR_GIF_MESSAGE,
  createRecordingEditorService,
  recordingEditorGifArguments,
  recordingEditorGifFilter,
  recordingEditorIsHdrTransfer,
} from './recording-editor.js';

const here = path.dirname(fileURLToPath(import.meta.url));
const fixturePath = path.resolve(here, '..', '..', 'src-tauri', 'src', 'backend', 'fixtures', 'recording-editor-gif-filters.json');

test('GIF filter matches the shared cross-language fixture', () => {
  // src-tauri/src/backend/recording_editor.rs reads this same JSON, so the
  // native host and this JS oracle can only agree on one filter string.
  const fixture = JSON.parse(fs.readFileSync(fixturePath, 'utf8'));
  assert.ok(Array.isArray(fixture.cases) && fixture.cases.length > 0);
  for (const { label, fps, width, filter } of fixture.cases) {
    assert.equal(recordingEditorGifFilter(fps, width), filter, label);
    const args = recordingEditorGifArguments('in.mp4', 'out.gif', 0, 2000, fps, width);
    assert.ok(args, label);
    assert.equal(args[args.indexOf('-vf') + 1], filter, label);
  }
});

test('GIF palette keeps every entry for opaque video and stabilizes unchanged pixels', () => {
  assert.match(RECORDING_EDITOR_GIF_PALETTE_FILTER, /palettegen=stats_mode=full:max_colors=256:reserve_transparent=0/);
  assert.match(RECORDING_EDITOR_GIF_PALETTE_FILTER, /paletteuse=dither=sierra2_4a:diff_mode=rectangle/);
});

test('HDR transfers are classified as unsupported for GIF', () => {
  assert.equal(recordingEditorIsHdrTransfer('smpte2084'), true);
  assert.equal(recordingEditorIsHdrTransfer('SMPTE2084'), true);
  assert.equal(recordingEditorIsHdrTransfer('arib-std-b67'), true);
  assert.equal(recordingEditorIsHdrTransfer('bt709'), false);
  assert.equal(recordingEditorIsHdrTransfer(undefined), false);
  assert.match(RECORDING_EDITOR_HDR_GIF_MESSAGE, /HDR recordings can't be exported to GIF yet/);
  // The job error is truncated to 256 characters before it reaches the UI.
  assert.ok(RECORDING_EDITOR_HDR_GIF_MESSAGE.length <= 256);
});

function probeChild(stdoutText) {
  const child = new EventEmitter();
  child.stdout = new EventEmitter();
  child.stderr = new EventEmitter();
  child.kill = () => {};
  queueMicrotask(() => {
    child.stdout.emit('data', stdoutText);
    child.emit('close', 0, null);
  });
  return child;
}

test('an HDR source fails the GIF job before FFmpeg runs', async () => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'arc-editor-hdr-'));
  fs.writeFileSync(path.join(root, 'source.mp4'), Buffer.alloc(64));
  const spawned = [];
  const store = {
    settings: async () => ({ location: root }),
    clipById: async (id) => ({ id, relativePath: 'source.mp4', markerSummaries: [], apmSamples: [] }),
    recordClip: async () => { throw new Error('must not publish an HDR GIF'); },
  };
  const service = createRecordingEditorService({
    recordingStore: store,
    resolveFfmpegPath: () => 'ffmpeg.exe',
    resolveFfprobePath: () => 'ffprobe.exe',
    spawn: (executable, args) => {
      spawned.push([executable, args]);
      return probeChild(JSON.stringify({ streams: [{ codec_type: 'video', color_transfer: 'smpte2084' }] }));
    },
  });
  try {
    const job = await service.start({ sourceId: 'abcdefgh', operation: 'gif', startMs: 0, endMs: 2000, audio: 'mute', outputName: 'HDR GIF' });
    let final = service.status(job.jobId);
    for (let turn = 0; turn < 1000 && final.state !== 'error' && final.state !== 'ready'; turn += 1) {
      await new Promise((resolve) => setImmediate(resolve));
      final = service.status(job.jobId);
    }
    assert.equal(final.state, 'error', JSON.stringify(final));
    assert.equal(final.error, RECORDING_EDITOR_HDR_GIF_MESSAGE);
    assert.deepEqual(spawned.map(([executable]) => path.basename(executable)), ['ffprobe.exe'], 'FFmpeg must never run for an HDR GIF');
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});
