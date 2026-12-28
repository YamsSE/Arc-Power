import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { MAINTENANCE_CONSEQUENCES, maintenanceConsequenceSummary } from '../pure/maintenance-consequence.ts';

const source = readFileSync(new URL('./settings.ts', import.meta.url), 'utf8');
const css = readFileSync(new URL('../styles.css', import.meta.url), 'utf8');
const card = source.slice(source.indexOf('const maintenanceCard ='), source.indexOf('// 1.0.1 Themes:'));

const CARD_COPY = [
  ['clear-cache', 'Clear', 'Removes cache. Keeps profiles, settings, downloads, clips. Relaunches.'],
  ['reset', 'Reset', 'Removes cache, settings, profiles. Keeps downloads, clips, quarantine. Relaunches.'],
  ['reset-with-drivers', 'Full Reset', 'Removes cache, settings, profiles, downloads. Keeps clips, quarantine. Relaunches.'],
];

function ruleBlocks(stylesheet) {
  const blocks = [];
  const pattern = /([^{}@][^{}]*)\{([^{}]*)\}/g;
  let match;
  while ((match = pattern.exec(stylesheet))) blocks.push({ selector: match[1], body: match[2] });
  return blocks;
}

test('maintenance is an ordered, described list driven by the exact consequence data', () => {
  assert.deepEqual(MAINTENANCE_CONSEQUENCES.map(({action,label,deletes,keeps,restarts}) => [action,label,deletes,keeps,restarts]), [
    ['clear-cache','Clear Cache','Cache','Profiles, settings, driver downloads, clips',true],
    ['reset','Stock Reset','Cache, settings, profiles','Driver downloads, clips, quarantined tunings',true],
    ['reset-with-drivers','Full Reset','Cache, settings, profiles, driver downloads','Clips, quarantined tunings',true],
  ]);
  assert.equal(maintenanceConsequenceSummary('clear-cache'), 'Deletes cache - keeps profiles, settings, driver downloads, clips - restarts Arc Power.');
  assert.equal(maintenanceConsequenceSummary('reset'), 'Deletes cache, settings, profiles - keeps driver downloads, clips, quarantined tunings - restarts Arc Power.');
  assert.equal(maintenanceConsequenceSummary('reset-with-drivers'), 'Deletes cache, settings, profiles, driver downloads - keeps clips, quarantined tunings - restarts Arc Power.');
  assert.match(card, /el\('ol',\s*\{\s*class:\s*'maintenance-list'/);
  assert.match(card, /class:\s*maintenanceRowClass\(consequence\.action\)/);
  assert.doesNotMatch(card, /maintenance-item|maintenance-facts|maintenance-fact|maintenance-intro/);
  assert.doesNotMatch(card, /el\('(table|thead|tbody|tr|th|td|dl|dt|dd)'/);
  assert.doesNotMatch(card, /text:\s*'Deletes'|text:\s*'Keeps'|text:\s*'Restarts'/);
  assert.doesNotMatch(card, /\btitle:/);
  assert.doesNotMatch(card, /What's New|settings-about-card/);
  assert.doesNotMatch(card, /appMaintenanceAndRestart/);
  assert.match(card, /consequence\.action === 'clear-cache' \? 'clear-cache-restart' : consequence\.action/);
  assert.match(card, /class: maintenanceActionClass\(consequence\.action\)/);
  assert.match(card, /disabled: maintenancePending/);
  assert.match(card, /onclick: \(\) => void onMaintenanceAction\(consequence\.action\)/);
  assert.match(source, /querySelectorAll[^\n]*maintenance-action/);
  assert.match(source, /showConfirmModal/);
  assert.match(source, /maintenanceConsequenceSummary\(action\)/);
  assert.match(source, /Reset and restart/);
  assert.match(source, /Maintenance & version/);
});

test('maintenance rows stay compact without clipping or a new hue', () => {
  const list = css.match(/(?:^|\n)\.maintenance-list\s*\{[^}]*\}/);
  assert.ok(list, 'maintenance list rule');
  assert.match(list[0], /display:\s*grid/);
  assert.match(list[0], /gap:\s*6px/);
  const row = css.match(/(?:^|\n)\.maintenance-row\s*\{[^}]*\}/);
  assert.ok(row, 'maintenance row rule');
  assert.match(row[0], /grid-template-columns:\s*minmax\(0,\s*1fr\)\s+auto/);
  assert.doesNotMatch(row[0], /inset|line-clamp|--warn|--danger/);
  const summary = css.match(/\.maintenance-summary\s*\{[^}]*\}/);
  assert.ok(summary, 'maintenance summary rule');
  assert.doesNotMatch(summary[0], /line-clamp|overflow:\s*hidden/);
  assert.match(css, /\.maintenance-action:focus-visible\s*\{[^}]*outline:\s*2px solid var\(--accent\)/);
  assert.match(css, /\.maintenance-action:disabled\s*\{[^}]*opacity:\s*\.6/);
  assert.match(css, /\.maintenance-action\.btn-danger/);
  assert.match(css, /\.maintenance-action-warn/);
  assert.match(css, /inset 2px 0 0 var\(--warn\)/);
  assert.match(css, /inset 2px 0 0 var\(--danger\)/);
  assert.doesNotMatch(css, /\.maintenance-table|\.maintenance-item|\.maintenance-facts|\.maintenance-fact/);
  assert.doesNotMatch(css, /\.maintenance-card\s*\{[^}]*min-height/);
  const compact = css.match(/\.settings-root \.maintenance-card \.maintenance-action\s*\{[^}]*\}/);
  assert.ok(compact, 'compact maintenance action rule');
  assert.match(compact[0], /height:\s*28px/);
  assert.match(compact[0], /min-height:\s*28px/);
  assert.match(compact[0], /padding:\s*4px 10px/);
  assert.match(compact[0], /font-size:\s*12px/);
  assert.match(compact[0], /border-radius:\s*4px/);
  assert.match(compact[0], /white-space:\s*nowrap/);
  assert.match(css, /\.settings-root \.overlay-settings-button,\s*\.settings-root \.maintenance-action,\s*\.settings-root \.theme-option,\s*\.settings-root \.kv-grid \{ font-size: 13px; \}/);
  const maintenance = ruleBlocks(css).filter((block) => /\.maintenance-/.test(block.selector));
  for (const block of maintenance) {
    assert.doesNotMatch(block.selector + block.body, /#[0-9a-fA-F]{3,8}\b/, block.selector.trim());
    assert.doesNotMatch(block.body, /line-clamp/);
  }
  const themed = maintenance.filter((block) => /\[data-theme=/.test(block.selector));
  assert.equal(themed.length, 2);
  for (const block of themed) {
    assert.match(block.selector, /\[data-theme="light"\]/);
    assert.match(block.body, /color:\s*var\(--text\)/);
    assert.doesNotMatch(block.body, /background|border|box-shadow|#/);
  }
  assert.doesNotMatch(css, /\[data-theme="yellow"\][^{}]*\.maintenance-/);
  assert.doesNotMatch(css, /\[data-theme="red"\][^{}]*\.maintenance-/);
  assert.doesNotMatch(css, /\[data-theme="dark"\][^{}]*\.maintenance-/);
});

test('maintenance card copy, structure, aria, and pending stay on the visible summary', () => {
  assert.deepEqual(MAINTENANCE_CONSEQUENCES.map(({action, buttonLabel, cardSummary}) => [action, buttonLabel, cardSummary]), CARD_COPY);
  assert.match(card, /el\('span',\s*\{\s*class:\s*'maintenance-name',\s*text:\s*consequence\.label\s*\}\)/);
  assert.match(card, /el\('p',\s*\{\s*class:\s*'maintenance-summary',\s*id:\s*`maintenance-summary-\$\{consequence\.action\}`,\s*text:\s*consequence\.cardSummary\s*\}\)/);
  assert.match(card, /'aria-label':\s*consequence\.label/);
  assert.match(card, /'aria-describedby':\s*`maintenance-summary-\$\{consequence\.action\}`/);
  assert.match(card, /el\('span',\s*\{\s*text:\s*consequence\.buttonLabel\s*\}\)/);
  assert.match(source, /function maintenanceRowClass\(action: MaintenanceAction\): string \{[\s\S]*return 'maintenance-row maintenance-row-danger'[\s\S]*return 'maintenance-row maintenance-row-warn'[\s\S]*return 'maintenance-row'/);
  assert.match(source, /disabled: maintenancePending/);
  assert.match(source, /querySelectorAll[^\n]*maintenance-action/);
  const renderedCall = card.replace(/onclick:\s*\(\) => void onMaintenanceAction\(consequence\.action\)/, '');
  assert.doesNotMatch(renderedCall, /onMaintenanceAction\(/);
});
