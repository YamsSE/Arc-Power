import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { withVfNormalizationMode } from '../pure/vf-normalization-mode.ts';

const source = readFileSync(new URL('./tuning.ts', import.meta.url), 'utf8');
const css = readFileSync(new URL('../styles.css', import.meta.url), 'utf8');

const STATIC_NOTE = 'The driver may normalize a point by up to 10 MHz or 1 mV. The verified effective curve is then adopted as your clean draft.';
const LATCH_NOTE = 'Bounded normalization does not unlock VF while cleanup is pending.';
const LEGACY_HINT = 'Saved with an older normalization option';

function sliceFrom(text, start, end) {
  const from = text.indexOf(start);
  assert.notEqual(from, -1, start);
  const to = text.indexOf(end, from + start.length);
  assert.notEqual(to, -1, end);
  return text.slice(from, to);
}

function elementCall(text, tag, marker) {
  const at = text.indexOf(marker);
  assert.notEqual(at, -1, marker);
  const start = text.lastIndexOf("el('" + tag + "'", at);
  assert.ok(start !== -1 && at - start < 240, marker + ' must belong to el(\'' + tag + '\')');
  let depth = 0;
  for (let i = start; i < text.length; i += 1) {
    if (text[i] === '(') depth += 1;
    else if (text[i] === ')') {
      depth -= 1;
      if (depth === 0) return text.slice(start, i + 1);
    }
  }
  assert.fail('unclosed el() call for ' + marker);
}

const editor = sliceFrom(source, 'const curveHelpLead', 'updateVfCurveEditorNote = updateNote');
const note = elementCall(editor, 'p', "class: 'card-note vf-normalization-status'");

test('the VF card has one static Bounded note and no mode controls', () => {
  assert.match(note, /class:\s*'card-note vf-normalization-status'/);
  assert.match(note, /normalizationMode:\s*'bounded'|'data-normalization-mode':\s*'bounded'/);
  assert.match(note, /el\('strong',\s*\{\s*text:\s*'Bounded normalization\.'\s*\}/);
  assert.match(note, /The driver may normalize a point by up to 10 MHz or 1 mV\. The verified effective curve is then adopted as your clean draft\./);
  assert.equal(note.includes(STATIC_NOTE), true);
  assert.doesNotMatch(note, /role:|aria-|tabindex|\(default\)|type:\s*'radio'|fieldset|legend/);
  assert.doesNotMatch(editor, /name:\s*'vf-normalization-mode'|el\('fieldset'|el\('legend'|vf-normalization-group|vf-normalization-option|vf-normalization-subtitle/);
  assert.doesNotMatch(editor, /text:\s*'Strict'|text:\s*'Adaptive'|value:\s*'strict'|value:\s*'adaptive'|\bStrict\b|\bAdaptive\b/);
  assert.doesNotMatch(source, /vf-normalization-legacy|vfNormalizationMode|vfNormalizationHelpText|vfNormalizationInputsDisabled|VF_NORMALIZATION_STRICT_SUBTITLE|VF_NORMALIZATION_ADAPTIVE_SUBTITLE|VF_NORMALIZATION_BOUNDED_SUBTITLE/);
  assert.equal(source.includes(LEGACY_HINT), false);
  assert.equal(css.includes(LEGACY_HINT), false);
  assert.doesNotMatch(css, /vf-normalization-legacy/);
  assert.match(source, /host\.append\(\s*curveHelpNode,\s*vfNormalizationStatusNode,\s*vfLatchModeNote,/);
});

test('the latch note says Bounded normalization does not unlock a pending cleanup', () => {
  assert.equal(editor.includes(LATCH_NOTE), true);
  assert.equal(source.includes("Bounded / Adaptive doesn't unlock VF while cleanup is pending."), false);
  const latch = elementCall(editor, 'p', "class: 'card-note vf-latch-mode-note'");
  assert.match(latch, /hidden:\s*true/);
  assert.equal(latch.includes(LATCH_NOTE), true);
});

test('every manual VF apply composes bounded and omits both normalization flags', () => {
  assert.match(source, /withVfNormalizationMode\(\s*settings,\s*'bounded',\s*vfCurveNativeApplyDraft !== null,/);
  assert.doesNotMatch(source, /withVfNormalizationMode\(\s*settings,\s*vfNormalizationMode/);
  assert.doesNotMatch(source, /vfCurveStrictNormalization\s*[:=]/);
  assert.doesNotMatch(source, /vfCurveAdaptiveNormalization\s*[:=]/);
  const composed = withVfNormalizationMode({
    vfCurve: [{ voltageV: 0.8, freqMhz: 2100 }],
    vfCurveStrictNormalization: true,
    vfCurveAdaptiveNormalization: true,
  }, 'bounded', false);
  assert.equal(Object.hasOwn(composed, 'vfCurveStrictNormalization'), false);
  assert.equal(Object.hasOwn(composed, 'vfCurveAdaptiveNormalization'), false);
  assert.equal(composed.vfCurve[0].freqMhz, 2100);
});

test('normalization CSS keeps only the static status rule', () => {
  assert.match(css, /\.tuning-control-surface \.vf-normalization-status \{ margin: 0; line-height: 1\.45; \}/);
  assert.doesNotMatch(css, /\.vf-normalization-group|\.vf-normalization-option|\.vf-normalization-subtitle/);
});
