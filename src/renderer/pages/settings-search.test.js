import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

const source = readFileSync(new URL('./settings.ts', import.meta.url), 'utf8');
const css = readFileSync(new URL('../styles.css', import.meta.url), 'utf8');
const searchBlock = source.slice(source.indexOf('const search = el('), source.indexOf("search.addEventListener('input', filterSettings);"));

test('search result count names the visible cards, never sections', () => {
  assert.match(searchBlock, /text: `\$\{settingCards\.length\} cards`/);
  assert.match(searchBlock, /resultCount\.textContent = needle === ''[\s\S]*?\$\{settingCards\.length\} cards[\s\S]*?\$\{visible\} of \$\{settingCards\.length\} cards/);
  assert.doesNotMatch(source, /settings-search-count[^\n]*sections|\bfilterSettings[\s\S]*?sections/);
  assert.match(source, /role: 'status',\s*'aria-live': 'polite',/);
});

test('group headings are searchable and their cards stay visible as one group', () => {
  assert.match(searchBlock, /querySelectorAll\('\.settings-group-heading h2, \.settings-group-heading p'\)/);
  assert.match(searchBlock, /const groupMatches = needle !== '' && groupHeadingText\(group\.node\)\.toLowerCase\(\)\.includes\(needle\);/);
  assert.match(searchBlock, /const matches = !needle \|\| groupMatches \|\| \(card\.textContent \?\? ''\)\.toLowerCase\(\)\.includes\(needle\);/);
  assert.match(searchBlock, /group\.node\.hidden = !groupVisible;/);
});

test('no results shows an accessible empty state with a working Clear search button', () => {
  assert.match(searchBlock, /class: 'card settings-empty-state', hidden: true/);
  assert.match(searchBlock, /text: 'No settings found'/);
  assert.match(searchBlock, /const clearSearch = el\('button', \{[\s\S]*?text: 'Clear search',[\s\S]*?search\.value = '';[\s\S]*?filterSettings\(\);[\s\S]*?search\.focus\(\);/);
  assert.match(searchBlock, /const noResults = needle !== '' && visible === 0;/);
  assert.match(searchBlock, /emptyState\.hidden = !noResults;/);
  assert.match(searchBlock, /emptyStateNote\.textContent = noResults/);
  assert.match(source, /root\.append\(\s*settingsHero,\s*el\('div', \{ class: 'settings-toolbar arc-page-toolbar' \}, \[search, resultCount\]\),\s*emptyState,/);
});

test('empty state and clear affordance styles span the settings grid and respect hidden', () => {
  assert.match(css, /\.settings-empty-state \{[^}]*grid-column: 1 \/ -1;[^}]*display: flex;/);
  assert.match(css, /\.settings-empty-state\[hidden\] \{ display: none; \}/);
  assert.match(css, /\.settings-search-clear \{ min-height: 32px; \}/);
});
