import test from 'node:test';
import assert from 'node:assert/strict';
import { displayBuildCommit, normalizeBuildCommit, MOCK_BUILD_COMMIT, UNKNOWN_BUILD_COMMIT } from './build-commit.ts';

const FULL = 'aa885f91ef77c23ea26f7b9da0d0fd1745df55c4';

test('known commit renders as a short label with the full-hash title', () => {
  assert.equal(normalizeBuildCommit(FULL), FULL);
  const shown = displayBuildCommit(FULL);
  assert.equal(shown.label, FULL.slice(0, 12));
  assert.equal(shown.title, FULL);
});

test('unknown and missing values render explicitly, never blank', () => {
  for (const value of [undefined, null, '', '   ', 42]) {
    assert.equal(normalizeBuildCommit(value), UNKNOWN_BUILD_COMMIT);
    const shown = displayBuildCommit(value);
    assert.equal(shown.label, 'unknown');
    assert.equal(shown.title, 'unknown');
  }
  assert.equal(displayBuildCommit('unknown').label, 'unknown');
});

test('mock fixture value renders deterministically', () => {
  assert.match(MOCK_BUILD_COMMIT, /^[0-9a-f]{40}$/);
  const shown = displayBuildCommit(MOCK_BUILD_COMMIT);
  assert.equal(shown.label, '0123456789ab');
  assert.equal(shown.title, MOCK_BUILD_COMMIT);
});

test('dirty marker stays in the full title while the label stays short', () => {
  const shown = displayBuildCommit(`${FULL}-dirty`);
  assert.equal(shown.label, FULL.slice(0, 12));
  assert.equal(shown.title, `${FULL}-dirty`);
});
