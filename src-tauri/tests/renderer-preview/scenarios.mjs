// Scenario manifest and automated DOM check definitions for the
// collapsible-card screenshot harness.
// Baseline mode captures the current renderer's expanded cards only. After
// mode supports expanded/collapsed states at multiple widths/themes, real
// toggle clicks (with persistence/re-expand verification) and seeded
// preview-scoped localStorage collapse keys.

import {
  CARD_COLLAPSE_STORAGE,
  CARD_COLLAPSE_BODY_IDS,
  THEME_IDS,
  DEFAULT_THEME,
} from './constants.mjs';

export const MODES = ['baseline', 'after'];
export const STATES = ['expanded', 'collapsed'];
export const COLLAPSE_METHODS = ['storage', 'toggle'];

const q = (selector) => 'root.querySelector(' + JSON.stringify(selector) + ')';
const qa = (selector) => 'root.querySelectorAll(' + JSON.stringify(selector) + ')';
const vq = (selector) => 'visible(' + q(selector) + ')';
const hq = (selector) => 'heading.querySelector(' + JSON.stringify(selector) + ')';
const hv = (selector) => 'visible(' + hq(selector) + ')';
const titleVisible = (text) => 'visible(heading) && ' + hv('.card-title') + ' && text(' + hq('.card-title') + ') === ' + JSON.stringify(text);

function visibleTitleLocator(selector, text) {
  return { kind: 'title', selector, titleSelector: '.card-title', text };
}

function rowReadyCards(minCount) {
  return 'root.querySelectorAll(".game-catalog-card").length >= ' + minCount + ' && !!root.querySelector(".profile-browser-count") && /^\\d+ games?$/.test(text(root.querySelector(".profile-browser-count")))';
}

function headerBadgeVisible(selector) {
  return 'visible(' + hq(selector) + ')';
}

const PROCESS_HEADER_CHECKS = [
  {
    name: 'Display Effects eyebrow visible in header',
    expr: hv('.postprocess-suite-eyebrow') + ' && text(' + hq('.postprocess-suite-eyebrow') + ') === "DISPLAY EFFECTS"',
  },
  {
    name: 'Arc Image Scaling & Sharpening title visible in header',
    expr: titleVisible('Arc Image Scaling & Sharpening'),
  },
];

const STABILITY_READY_EXPANDED =
  '(() => { const dialog = root.querySelector(":scope > .stress-dialog[data-stability-stress-dialog]"); return visible(root.querySelector("[data-stability-start]")) && visible(root.querySelector(".stability-lab-controls")) && root.querySelectorAll(".stability-lab-controls label").length >= 4 && !!dialog && !body.contains(dialog); })()';
const STABILITY_READY_COLLAPSED =
  '(() => { const dialog = root.querySelector(":scope > .stress-dialog[data-stability-stress-dialog]"); return !!dialog && !body.contains(dialog); })()';

export const TARGET_ROWS = [
  {
    row: 1,
    id: 'monitoring-stability',
    slug: 'monitoring-stability',
    page: 'Monitoring',
    route: 'monitoring',
    label: 'Monitoring – Stability test card',
    targetKind: 'collapse-control',
    selector: 'section.stability-lab-panel[data-stability-lab]',
    locator: { kind: 'css', selector: 'section.stability-lab-panel[data-stability-lab]' },
    collapseId: 'monitoringStability',
    headingSelector: '.telemetry-section-heading.collapsible-card-heading',
    primaryBodyControls: ['[data-stability-start]', '.stability-lab-controls', '[data-stability-params]', '[data-stability-counters]'],
    readyExpanded: STABILITY_READY_EXPANDED,
    readyCollapsed: STABILITY_READY_COLLAPSED,
    headerChecks: [
      { name: 'Stability title visible in header', expr: titleVisible('Stability test') },
      { name: 'Stability status badge visible in header', expr: headerBadgeVisible('[data-stability-status]') + ' && text(' + hq('[data-stability-status]') + ') === "Ready"' },
    ],
    expandedChecks: [
      { name: 'Stability controls visible', expr: vq('[data-stability-start]') + ' && ' + vq('[data-stability-cancel]') + ' && root.querySelectorAll(".stability-lab-controls label").length >= 4' },
      { name: 'Stability params/counters visible', expr: vq('[data-stability-params]') + ' && ' + vq('[data-stability-counters]') },
      { name: 'Stability stress dialog direct sibling', expr: '(() => { const d = root.querySelector(":scope > .stress-dialog[data-stability-stress-dialog]"); return !!d && !body.contains(d) && !!d.querySelector(".sd-close"); })()' },
      { name: 'Stability Load/GPU dropdowns contained in card box', expr: '(() => { const card = root.getBoundingClientRect(); const tol = 2; const load = root.querySelector(".stability-lab-load-profile"); const device = root.querySelector(".stability-lab-device"); if (!load || !device) return false; const lr = load.getBoundingClientRect(); const dr = device.getBoundingClientRect(); if (lr.width <= 0 || dr.width <= 0) return false; if (lr.left < card.left - tol || lr.right > card.right + tol || lr.top < card.top - tol || lr.bottom > card.bottom + tol) return false; if (dr.left < card.left - tol || dr.right > card.right + tol) return false; return text(device).includes("B580") && text(load).includes("Autonomous"); })()' },
    ],
    collapsedChecks: [
      { name: 'Stability body controls hidden', expr: '!visible(root.querySelector(".stability-lab-controls")) && !visible(root.querySelector("[data-stability-start]"))' },
      { name: 'Stability stress dialog stays direct sibling', expr: '(() => { const d = root.querySelector(":scope > .stress-dialog[data-stability-stress-dialog]"); return !!d && !body.contains(d); })()' },
    ],
  },
  {
    row: 2,
    id: 'monitoring-metrics',
    slug: 'monitoring-metrics',
    page: 'Monitoring',
    route: 'monitoring',
    label: 'Monitoring – Metrics outer card',
    targetKind: 'collapse-control',
    selector: 'section.telemetry-metrics-card',
    locator: { kind: 'css', selector: 'section.telemetry-metrics-card' },
    collapseId: 'monitoringMetrics',
    headingSelector: '.telemetry-section-heading.collapsible-card-heading',
    primaryBodyControls: ['.telemetry-panel', '.telemetry-metric'],
    readyExpanded: '(() => { const cs = [...document.querySelectorAll("canvas.telemetry-metric-sparkline")]; return document.querySelectorAll(".telemetry-panel").length >= 2 && document.querySelectorAll(".telemetry-metric").length >= 4 && cs.length >= 4 && cs.every((c) => c.width > 0 && c.height > 0 && c.clientWidth > 0 && c.clientHeight > 0); })()',
    readyCollapsed: 'document.querySelectorAll(".telemetry-panel").length >= 2',
    headerChecks: [
      { name: 'Metrics title visible in header', expr: titleVisible('Metrics') },
      { name: 'Metrics GPU count badge visible in header', expr: headerBadgeVisible('.telemetry-live-badge') + ' && /^\\d+ GPUs?$/.test(text(' + hq('.telemetry-live-badge') + '))' },
    ],
    expandedChecks: [
      { name: 'Metrics panels visible', expr: '(() => { const panels = [...root.querySelectorAll(".telemetry-panel")]; return panels.length >= 2 && panels.every((p) => visible(p)); })()' },
      { name: 'Metrics values visible', expr: '(() => { const values = [...root.querySelectorAll(".telemetry-metric")]; return values.length >= 4 && values.every((v) => visible(v)); })()' },
      { name: 'Metrics sparkline canvases sized and painted', expr: '(() => { const cs = [...root.querySelectorAll("canvas.telemetry-metric-sparkline")]; if (cs.length < 4 || !cs.every((c) => c.width > 0 && c.height > 0 && c.clientWidth > 0 && c.clientHeight > 0)) return false; const painted = cs.filter((c) => { const ctx = c.getContext("2d"); if (!ctx) return false; const data = ctx.getImageData(0, 0, c.width, c.height).data; for (let i = 3; i < data.length; i += 4) if (data[i] !== 0) return true; return false; }); return painted.length >= 3; })()' },
    ],
    collapsedChecks: [
      { name: 'Metrics panels hidden when collapsed', expr: '(() => { const panels = [...root.querySelectorAll(".telemetry-panel")]; return panels.length >= 2 && panels.every((p) => !visible(p)); })()' },
      { name: 'Metrics sparkline canvases hidden when collapsed', expr: '(() => [...root.querySelectorAll("canvas.telemetry-metric-sparkline")].every((c) => !visible(c)))()' },
    ],
  },
  {
    row: 3,
    id: 'profiles-start-at-boot',
    slug: 'profiles-start-at-boot',
    page: 'Profiles',
    route: 'profiles',
    label: 'Profiles – Start at boot card',
    targetKind: 'collapse-control',
    selector: 'section.boot-card',
    locator: { kind: 'css', selector: 'section.boot-card' },
    collapseId: 'profilesStartAtBoot',
    headingSelector: '.arc-card-heading.collapsible-card-heading',
    primaryBodyControls: ['.boot-checkbox', '.boot-row', '.boot-reason'],
    readyExpanded: 'visible(root.querySelector(".boot-checkbox")) && visible(root.querySelector(".boot-reason"))',
    readyCollapsed: '!!root.querySelector(".boot-reason")',
    headerChecks: [
      { name: 'Start at boot title visible in header', expr: titleVisible('Start at boot') },
      { name: 'Start at boot status badge visible in header', expr: headerBadgeVisible('.arc-card-status') + ' && /^(ENABLED|DISABLED)$/.test(text(' + hq('.arc-card-status') + '))' },
    ],
    expandedChecks: [
      { name: 'Start at boot toggle visible', expr: vq('.boot-checkbox') + ' && ' + vq('.boot-toggle') },
      { name: 'Start at boot reason visible', expr: vq('.boot-reason') },
    ],
    collapsedChecks: [
      { name: 'Start at boot body controls hidden', expr: '!visible(root.querySelector(".boot-checkbox")) && !visible(root.querySelector(".boot-reason"))' },
    ],
  },
  {
    row: 4,
    id: 'profiles-list',
    slug: 'profiles-list',
    page: 'Profiles',
    route: 'profiles',
    label: 'Profiles – Profiles card',
    targetKind: 'collapse-control',
    selector: 'section.profile-list-card',
    locator: { kind: 'css', selector: 'section.profile-list-card' },
    collapseId: 'profilesList',
    headingSelector: '.profile-browser-head.collapsible-card-heading',
    primaryBodyControls: ['.profile-create', '.profile-browser-toolbar', '.profile-row', '.profile-gpu-badge'],
    readyExpanded: 'root.querySelectorAll(".profile-row").length >= 2 && visible(root.querySelector(".profile-row"))',
    readyCollapsed: 'root.querySelectorAll(".profile-row").length >= 2',
    headerChecks: [
      { name: 'Profiles title visible in header', expr: titleVisible('Profiles') },
    ],
    expandedChecks: [
      { name: 'Profiles toolbar controls visible', expr: 'visible(root.querySelector(".profile-create")) && root.querySelectorAll(".profile-browser-toolbar button").length >= 3 && [...root.querySelectorAll(".profile-browser-toolbar button")].every((b) => visible(b))' },
      { name: 'Profile rows and badges visible', expr: '(() => { const rows = [...root.querySelectorAll(".profile-row")]; const gpu = [...root.querySelectorAll(".profile-gpu-badge")]; const active = [...root.querySelectorAll(".profile-badge")]; return rows.length >= 2 && rows.every((r) => visible(r)) && gpu.length >= 2 && gpu.every((b) => visible(b)) && active.length >= 1 && active.every((b) => visible(b)); })()' },
    ],
    collapsedChecks: [
      { name: 'Profiles body toolbar and rows hidden', expr: '!visible(root.querySelector(".profile-create")) && [...root.querySelectorAll(".profile-row")].every((r) => !visible(r))' },
    ],
  },
  {
    row: 5,
    id: 'profiles-installed-games',
    slug: 'profiles-installed-games',
    page: 'Profiles',
    route: 'profiles',
    label: 'Profiles – Installed Games card',
    targetKind: 'collapse-control',
    selector: 'section.game-catalog-browser',
    locator: { kind: 'css', selector: 'section.game-catalog-browser' },
    collapseId: 'profilesInstalledGames',
    headingSelector: '.profile-browser-head.collapsible-card-heading',
    primaryBodyControls: ['.game-catalog-add', '.game-catalog-grid', '.game-catalog-card'],
    prepare: [
      { waitFor: '!!document.querySelector("[data-view-mode=\\"game\\"]")', click: '[data-view-mode="game"]' },
    ],
    readyExpanded: rowReadyCards(2) + ' && visible(root.querySelector(".game-catalog-card"))',
    readyCollapsed: rowReadyCards(2),
    headerChecks: [
      { name: 'Installed Games title visible in header', expr: titleVisible('Installed Games') },
      { name: 'Installed Games count visible in header', expr: headerBadgeVisible('.profile-browser-count') + ' && /^\\d+ games?$/.test(text(' + hq('.profile-browser-count') + '))' },
    ],
    expandedChecks: [
      { name: 'Installed Games actions visible', expr: 'visible(root.querySelector(".game-catalog-add")) && visible(root.querySelector(".game-catalog-scan")) && visible(root.querySelector(".game-catalog-refresh"))' },
      { name: 'Installed game cards visible', expr: '(() => { const cards = [...root.querySelectorAll(".game-catalog-card")]; return cards.length >= 2 && cards.every((c) => visible(c)); })()' },
      { name: 'Installed Games count shown', expr: '/^3 games$/.test(text(heading.querySelector(".profile-browser-count")))' },
    ],
    collapsedChecks: [
      { name: 'Installed Games body controls hidden', expr: '!visible(root.querySelector(".game-catalog-add")) && [...root.querySelectorAll(".game-catalog-card")].every((c) => !visible(c))' },
    ],
  },
  {
    row: 6,
    id: 'arc-sleep-runtime',
    slug: 'arc-sleep-runtime',
    page: 'Arc Sleep',
    route: 'arc-sleep',
    label: 'Arc Sleep – Runtime summary card',
    targetKind: 'collapse-control',
    selector: 'section.arc-sleep-runtime',
    locator: { kind: 'css', selector: 'section.arc-sleep-runtime' },
    collapseId: 'arcSleepRuntime',
    headingSelector: '.arc-sleep-runtime-heading.collapsible-card-heading',
    primaryBodyControls: ['.arc-sleep-summary', '[data-arc-sleep-status]', '[data-arc-sleep-diagnostics]'],
    readyExpanded: '!!root.querySelector("[data-arc-sleep-status]") && text(root.querySelector("[data-arc-sleep-status]")).length > 0 && !text(root.querySelector("[data-arc-sleep-status]")).includes("Loading runtime status")',
    readyCollapsed: '!!root.querySelector("[data-arc-sleep-status]") && text(root.querySelector("[data-arc-sleep-status]")).length > 0 && !text(root.querySelector("[data-arc-sleep-status]")).includes("Loading runtime status")',
    headerChecks: [
      { name: 'Runtime summary title visible in header', expr: titleVisible('Runtime summary') },
    ],
    expandedChecks: [
      { name: 'Runtime summary values visible', expr: 'root.querySelectorAll(".arc-sleep-summary > div").length === 3 && visible(root.querySelector(".arc-sleep-summary")) && /IGCL|RTSS/.test(text(root.querySelector(".arc-sleep-summary")))' },
      { name: 'Runtime status and diagnostics visible', expr: vq('[data-arc-sleep-status]') + ' && ' + vq('[data-arc-sleep-diagnostics]') },
    ],
    collapsedChecks: [
      { name: 'Runtime summary body hidden', expr: '!visible(root.querySelector(".arc-sleep-summary")) && !visible(root.querySelector("[data-arc-sleep-status]"))' },
    ],
  },
  {
    row: 7,
    id: 'arc-sleep-idle-cap',
    slug: 'arc-sleep-idle-cap',
    page: 'Arc Sleep',
    route: 'arc-sleep',
    label: 'Arc Sleep – Idle Cap panel',
    targetKind: 'collapse-control',
    selector: ".arc-sleep-panel whose .card-title is 'Idle Cap'",
    locator: visibleTitleLocator('.arc-sleep-panel', 'Idle Cap'),
    collapseId: 'arcSleepIdleCap',
    headingSelector: '.arc-sleep-panel-heading.collapsible-card-heading',
    primaryBodyControls: ['.arc-sleep-toggle', '.arc-sleep-panel-enable', '.arc-sleep-number', '.arc-sleep-panel-note'],
    readyExpanded: '(() => { const input = root.querySelector(".arc-sleep-toggle"); return !!input && input.disabled === false && visible(input) && root.querySelectorAll(".arc-sleep-number").length === 2; })()',
    readyCollapsed: '(() => { const input = root.querySelector(".arc-sleep-toggle"); return !!input && input.disabled === false && root.querySelectorAll(".arc-sleep-number").length === 2; })()',
    headerChecks: [
      { name: 'Idle Cap title visible in header', expr: titleVisible('Idle Cap') },
      { name: 'Idle Cap subtitle visible in header', expr: hv('.card-note') + ' && text(' + hq('.card-note') + ') === "Save power during input inactivity."' },
    ],
    expandedChecks: [
      { name: 'Idle Cap switch and fields visible', expr: vq('.arc-sleep-toggle') + ' && root.querySelectorAll(".arc-sleep-number").length === 2 && [...root.querySelectorAll(".arc-sleep-number")].every((n) => visible(n))' },
      { name: 'Idle Cap note visible', expr: vq('.arc-sleep-panel-note') },
    ],
    collapsedChecks: [
      { name: 'Idle Cap body controls hidden', expr: '!visible(root.querySelector(".arc-sleep-toggle")) && [...root.querySelectorAll(".arc-sleep-number")].every((n) => !visible(n)) && !visible(root.querySelector(".arc-sleep-panel-note"))' },
    ],
  },
  {
    row: 8,
    id: 'arc-sleep-load-adaptive',
    slug: 'arc-sleep-load-adaptive',
    page: 'Arc Sleep',
    route: 'arc-sleep',
    label: 'Arc Sleep – Load Adaptive panel',
    targetKind: 'collapse-control',
    selector: ".arc-sleep-panel whose .card-title is 'Load Adaptive'",
    locator: visibleTitleLocator('.arc-sleep-panel', 'Load Adaptive'),
    collapseId: 'arcSleepLoadAdaptive',
    headingSelector: '.arc-sleep-panel-heading.collapsible-card-heading',
    primaryBodyControls: ['.arc-sleep-toggle', '.arc-sleep-panel-enable', '.arc-sleep-number', '.arc-sleep-panel-note'],
    readyExpanded: '(() => { const input = root.querySelector(".arc-sleep-toggle"); return !!input && input.disabled === false && visible(input) && root.querySelectorAll(".arc-sleep-number").length === 3; })()',
    readyCollapsed: '(() => { const input = root.querySelector(".arc-sleep-toggle"); return !!input && input.disabled === false && root.querySelectorAll(".arc-sleep-number").length === 3; })()',
    headerChecks: [
      { name: 'Load Adaptive title visible in header', expr: titleVisible('Load Adaptive') },
      { name: 'Load Adaptive subtitle visible in header', expr: hv('.card-note') + ' && text(' + hq('.card-note') + ') === "Adjust the frame cap to your GPU workload."' },
    ],
    expandedChecks: [
      { name: 'Load Adaptive switch and fields visible', expr: vq('.arc-sleep-toggle') + ' && root.querySelectorAll(".arc-sleep-number").length === 3 && [...root.querySelectorAll(".arc-sleep-number")].every((n) => visible(n))' },
      { name: 'Load Adaptive note visible', expr: vq('.arc-sleep-panel-note') },
    ],
    collapsedChecks: [
      { name: 'Load Adaptive body controls hidden', expr: '!visible(root.querySelector(".arc-sleep-toggle")) && [...root.querySelectorAll(".arc-sleep-number")].every((n) => !visible(n)) && !visible(root.querySelector(".arc-sleep-panel-note"))' },
    ],
  },
  {
    row: 9,
    id: 'arc-sleep-base-fps-cap',
    slug: 'arc-sleep-base-fps-cap',
    page: 'Arc Sleep',
    route: 'arc-sleep',
    label: 'Arc Sleep – Base FPS Cap panel',
    targetKind: 'collapse-control',
    selector: 'section.arc-sleep-base-cap[data-arc-sleep-base-cap]',
    locator: { kind: 'css', selector: 'section.arc-sleep-base-cap[data-arc-sleep-base-cap]' },
    collapseId: 'arcSleepBaseCap',
    headingSelector: '.arc-sleep-cap-heading.collapsible-card-heading',
    primaryBodyControls: ['.arc-sleep-base-toggle', 'input[type="range"].graphics-slider', '.graphics-fps-value', '[data-arc-sleep-base-cap-status]'],
    readyExpanded: '(() => { const s = root.querySelector("[data-arc-sleep-base-cap-status]"); return !!s && text(s).length > 0 && !text(s).includes("Checking FPS limiter support") && visible(root.querySelector(".arc-sleep-base-toggle")); })()',
    readyCollapsed: '(() => { const s = root.querySelector("[data-arc-sleep-base-cap-status]"); return !!s && text(s).length > 0 && !text(s).includes("Checking FPS limiter support"); })()',
    headerChecks: [
      { name: 'Base FPS Cap title visible in header', expr: titleVisible('Base FPS Cap') },
      { name: 'Base FPS GPU chip visible in header', expr: '(() => { const chip = heading.querySelector(".arc-sleep-cap-device"); return visible(chip) && text(chip).length > 0 && !toggle.contains(chip); })()' },
    ],
    expandedChecks: [
      { name: 'Base FPS controls visible', expr: vq('.arc-sleep-base-toggle') + ' && ' + vq('input[type="range"].graphics-slider') + ' && ' + vq('.graphics-fps-value') + ' && /FPS$/.test(text(root.querySelector(".graphics-fps-value")))' },
      { name: 'Base FPS status visible', expr: vq('[data-arc-sleep-base-cap-status]') + ' && /IGCL|RTSS/.test(text(root.querySelector("[data-arc-sleep-base-cap-status]")))' },
    ],
    collapsedChecks: [
      { name: 'Base FPS body controls hidden', expr: '!visible(root.querySelector(".arc-sleep-base-toggle")) && !visible(root.querySelector("input[type=\\"range\\"].graphics-slider")) && !visible(root.querySelector(".graphics-fps-value")) && !visible(root.querySelector("[data-arc-sleep-base-cap-status]"))' },
    ],
  },
  {
    row: 10,
    id: 'graphics-display-effects',
    slug: 'graphics-display-effects',
    page: 'Graphics',
    route: 'graphics',
    label: 'Graphics – Display Effects / Arc Image Scaling & Sharpening outer card',
    targetKind: 'collapse-control',
    selector: 'section.postprocess-suite-card',
    locator: { kind: 'css', selector: 'section.postprocess-suite-card' },
    collapseId: 'graphicsDisplayEffects',
    headingSelector: '.postprocess-suite-header.collapsible-card-heading',
    primaryBodyControls: ['.postprocess-feature-grid', '.postprocess-window-panel', '.postprocess-scale', '.postprocess-feature-panel', '.postprocess-window-status'],
    readyExpanded: '(() => { const scale = root.querySelector(".postprocess-scale"); const hotkey = [...root.querySelectorAll(".postprocess-window-panel button")].find((b) => text(b).includes("Hotkey:")); return !!scale && !scale.disabled && visible(scale) && !!hotkey && text(hotkey).includes("Alt+F10") && visible(hotkey) && root.querySelectorAll(".postprocess-feature-panel").length >= 2; })()',
    readyCollapsed: '(() => { const scale = root.querySelector(".postprocess-scale"); const hotkey = [...root.querySelectorAll(".postprocess-window-panel button")].find((b) => text(b).includes("Hotkey:")); return !!scale && !scale.disabled && !!hotkey && text(hotkey).includes("Alt+F10") && root.querySelectorAll(".postprocess-feature-panel").length >= 2; })()',
    headerChecks: PROCESS_HEADER_CHECKS,
    expandedChecks: [
      { name: 'Graphics feature panels visible', expr: '(() => { const panels = [...root.querySelectorAll(".postprocess-feature-grid .postprocess-feature-panel")]; return panels.length === 2 && panels.every((p) => visible(p)); })()' },
      { name: 'Graphics feature titles visible', expr: '(() => { const titles = [...root.querySelectorAll(".postprocess-feature-panel .card-title")]; return titles.some((n) => text(n) === "Arc Image Sharpening" && visible(n)) && titles.some((n) => text(n) === "Arc Super Resolution (ASR)" && visible(n)); })()' },
      { name: 'Graphics Scale window selector visible', expr: vq('.postprocess-window-panel .postprocess-scale') + ' && ' + vq('.postprocess-window-panel .postprocess-stop') + ' && ' + vq('.postprocess-window-panel .postprocess-window-status') },
    ],
    collapsedChecks: [
      { name: 'Graphics body feature grid and window panel hidden', expr: '!visible(root.querySelector(".postprocess-feature-grid")) && !visible(root.querySelector(".postprocess-window-panel")) && [...root.querySelectorAll(".postprocess-feature-panel")].every((p) => !visible(p))' },
    ],
  },
  {
    row: 11,
    id: 'graphics-inner-feature-grid-scale',
    slug: 'graphics-inner-feature-grid-scale',
    page: 'Graphics',
    route: 'graphics',
    label: 'Graphics – inner feature grid + Scale a game window selector (regression detail)',
    targetKind: 'regression-detail',
    selector: 'union of .postprocess-suite-card .postprocess-feature-grid and .postprocess-suite-card .postprocess-window-panel',
    collapsedSelector: 'section.postprocess-suite-card (outer collapsed card regression proof; inner grid/window panel hidden)',
    locator: {
      kind: 'union',
      selectors: [
        '.postprocess-suite-card .postprocess-feature-grid',
        '.postprocess-suite-card .postprocess-window-panel',
      ],
      rootSelector: '.postprocess-suite-card',
    },
    collapsedLocator: { kind: 'css', selector: 'section.postprocess-suite-card' },
    collapseId: null,
    stateCollapseId: 'graphicsDisplayEffects',
    headingSelector: '.postprocess-suite-header.collapsible-card-heading',
    primaryBodyControls: ['.postprocess-feature-grid', '.postprocess-window-panel', '.postprocess-scale', '.postprocess-feature-panel'],
    readyExpanded: '(() => { const scale = document.querySelector(".postprocess-suite-card .postprocess-scale"); const hotkey = [...document.querySelectorAll(".postprocess-suite-card .postprocess-window-panel button")].find((b) => text(b).includes("Hotkey:")); const grid = document.querySelector(".postprocess-suite-card .postprocess-feature-grid"); const win = document.querySelector(".postprocess-suite-card .postprocess-window-panel"); return !!grid && !!win && visible(grid) && visible(win) && !!scale && !scale.disabled && visible(scale) && !!hotkey && text(hotkey).includes("Alt+F10") && visible(hotkey); })()',
    readyCollapsed: '(() => { const grid = document.querySelector(".postprocess-suite-card .postprocess-feature-grid"); const win = document.querySelector(".postprocess-suite-card .postprocess-window-panel"); const scale = document.querySelector(".postprocess-suite-card .postprocess-scale"); const hotkey = [...document.querySelectorAll(".postprocess-suite-card .postprocess-window-panel button")].find((b) => text(b).includes("Hotkey:")); return !!grid && !!win && !!scale && !scale.disabled && !!hotkey && text(hotkey).includes("Alt+F10"); })()',
    headerChecks: PROCESS_HEADER_CHECKS,
    expandedChecks: [
      { name: 'Regression detail region sized', expr: 'clipRect.width >= 200 && clipRect.height >= 140' },
      { name: 'Inner feature panels visible', expr: '(() => { const panels = [...document.querySelectorAll(".postprocess-suite-card .postprocess-feature-grid .postprocess-feature-panel")]; return panels.length === 2 && panels.every((p) => visible(p)); })()' },
      { name: 'Inner feature titles visible', expr: '(() => { const titles = [...document.querySelectorAll(".postprocess-suite-card .postprocess-feature-grid .card-title")]; return titles.some((n) => text(n) === "Arc Image Sharpening" && visible(n)) && titles.some((n) => text(n) === "Arc Super Resolution (ASR)" && visible(n)); })()' },
      { name: 'Inner Scale window selector visible', expr: 'text(document.querySelector(".postprocess-suite-card .postprocess-window-panel .card-title")) === "Scale a game" && visible(document.querySelector(".postprocess-suite-card .postprocess-window-panel .postprocess-scale")) && visible(document.querySelector(".postprocess-suite-card .postprocess-window-panel .postprocess-stop"))' },
      { name: 'Inner Scale hotkey control visible', expr: '[...document.querySelectorAll(".postprocess-suite-card .postprocess-window-panel button")].some((b) => text(b).includes("Alt+F10") && visible(b))' },
    ],
    collapsedChecks: [
      { name: 'Inner feature grid hidden inside collapsed body', expr: '(() => { const grid = document.querySelector(".postprocess-suite-card .postprocess-feature-grid"); return !!grid && body.contains(grid) && !visible(grid); })()' },
      { name: 'Inner window panel hidden inside collapsed body', expr: '(() => { const win = document.querySelector(".postprocess-suite-card .postprocess-window-panel"); return !!win && body.contains(win) && !visible(win); })()' },
      { name: 'Inner feature panels and Scale button hidden', expr: '[...document.querySelectorAll(".postprocess-suite-card .postprocess-feature-panel")].every((p) => !visible(p)) && !visible(document.querySelector(".postprocess-suite-card .postprocess-scale"))' },
      { name: 'Collapsed outer card clip sized', expr: 'clipRect.width >= 200 && clipRect.height >= 40' },
    ],
    note: 'Regression detail inside the expanded postprocess-suite-card (inner feature grid + Scale a game window selector region); this is NOT an 11th collapse control.',
    collapsedNote: 'Collapsed regression proof: the inner feature grid + Scale a game window selector are asserted hidden inside the collapsed outer Display Effects body; the clip targets the outer collapsed card as a bounded equivalent because invisible inner content is not captured. This is NOT an 11th collapse control.',
  },
];

// Keep the legacy checks alias for any external callers inspecting rows.
for (const row of TARGET_ROWS) {
  if (!row.checks) row.checks = row.expandedChecks;
}

export function getTarget(rowNumber) {
  const row = TARGET_ROWS.find((candidate) => candidate.row === rowNumber);
  if (!row) throw new Error('Unknown target row: ' + rowNumber);
  return row;
}

export function effectiveCollapseId(row) {
  return row.stateCollapseId ?? row.collapseId ?? null;
}

export function collapseStorageKey(row) {
  const id = effectiveCollapseId(row);
  if (!id) return null;
  const key = CARD_COLLAPSE_STORAGE[id];
  if (!key) throw new Error('Unknown collapse id: ' + id);
  return key;
}

export function collapseBodyId(row) {
  const id = effectiveCollapseId(row);
  if (!id) return null;
  const bodyId = CARD_COLLAPSE_BODY_IDS[id];
  if (!bodyId) throw new Error('Unknown collapse id: ' + id);
  return bodyId;
}

export function collapseToggleSelector(row) {
  const bodyId = collapseBodyId(row);
  return bodyId ? 'button[aria-controls="' + bodyId + '"]' : null;
}

export function locatorForState(row, state) {
  if (state === 'collapsed' && row.collapsedLocator) return row.collapsedLocator;
  return row.locator;
}

export function locatorSource(locator) {
  if (locator.kind === 'css') {
    return '() => { const el = document.querySelector(' + JSON.stringify(locator.selector) + '); return el ? [el] : []; }';
  }
  if (locator.kind === 'title') {
    return '() => { const el = [...document.querySelectorAll(' + JSON.stringify(locator.selector) + ')].find((candidate) => candidate.querySelector(' + JSON.stringify(locator.titleSelector) + ')?.textContent?.trim() === ' + JSON.stringify(locator.text) + '); return el ? [el] : []; }';
  }
  if (locator.kind === 'union') {
    return '() => { const selectors = ' + JSON.stringify(locator.selectors) + '; const elements = selectors.map((selector) => document.querySelector(selector)); return elements.every(Boolean) ? elements : []; }';
  }
  throw new Error('Unsupported locator kind: ' + locator.kind);
}

export function rootSourceForState(row, state) {
  const locator = locatorForState(row, state);
  if (locator.kind === 'union' && locator.rootSelector) {
    return 'document.querySelector(' + JSON.stringify(locator.rootSelector) + ')';
  }
  return '(' + locatorSource(locator) + ')()[0] ?? null';
}

export function cardReadyExpression(row) {
  const rootExpr = rootSourceForState(row, 'expanded');
  const bodyId = collapseBodyId(row);
  const toggleSelector = collapseToggleSelector(row);
  return '(() => {' +
    ' const root = ' + rootExpr + ';' +
    ' if (!root) return false;' +
    ' const toggle = root.querySelector(' + JSON.stringify(toggleSelector) + ');' +
    ' const body = document.getElementById(' + JSON.stringify(bodyId) + ');' +
    ' const heading = root.querySelector(' + JSON.stringify(row.headingSelector) + ');' +
    ' return !!(toggle && body && heading);' +
    ' })()';
}

export function waitForRowExpression(row, state) {
  const locator = locatorForState(row, state);
  const bodyId = collapseBodyId(row);
  const toggleSelector = collapseToggleSelector(row);
  const ready = state === 'expanded' ? row.readyExpanded : row.readyCollapsed;
  return '(() => {' +
    ' const locate = ' + locatorSource(locator) + ';' +
    ' const root = ' + rootSourceForState(row, state) + ';' +
    ' if (!root) return false;' +
    ' const toggle = root.querySelector(' + JSON.stringify(toggleSelector) + ');' +
    ' const body = document.getElementById(' + JSON.stringify(bodyId) + ');' +
    ' const heading = root.querySelector(' + JSON.stringify(row.headingSelector) + ');' +
    ' if (!toggle || !body || !heading) return false;' +
    ' const visible = (el) => { if (!el) return false; if (el.getClientRects().length === 0) return false; const r = el.getBoundingClientRect(); if (r.width <= 0 || r.height <= 0) return false; const style = getComputedStyle(el); return style.display !== "none" && style.visibility !== "hidden"; };' +
    ' const text = (el) => (typeof el === "string" ? el.trim() : (el && el.textContent ? el.textContent.replace(/\\s+/g, " ").trim() : ""));' +
    ' const expanded = toggle.getAttribute("aria-expanded") === "true";' +
    ' if (expanded !== ' + (state === 'expanded' ? 'true' : 'false') + ') return false;' +
    ' if (' + (state === 'expanded' ? 'body.hidden || body.classList.contains("is-hidden")' : '!body.hidden || !body.classList.contains("is-hidden")') + ') return false;' +
    ' return !!(' + ready + ');' +
    ' })()';
}

export function checksForRow(row, state) {
  const bodyId = collapseBodyId(row);
  const toggleSelector = collapseToggleSelector(row);
  const collapseId = effectiveCollapseId(row);
  const stateChecks = state === 'expanded' ? row.expandedChecks : row.collapsedChecks;
  const interiorSelector = 'button,input,select,textarea,a,[role="button"],[role="switch"],[role="checkbox"]';
  const primary = JSON.stringify(row.primaryBodyControls);
  const checks = [
    {
      name: 'card frame sized',
      expr: 'clipRect.width >= 200 && clipRect.height >= 32',
    },
    {
      name: 'collapsible card root present',
      expr: 'root.classList.contains("collapsible-card")',
    },
    {
      name: 'header heading visible',
      expr: 'visible(heading)',
    },
    {
      name: 'toggle exists with exact aria-controls and is the only interactive heading control',
      expr: '(() => { if (!heading || !toggle || !root.contains(body) || !heading.contains(toggle)) return false; if (toggle.tagName !== "BUTTON" || toggle.getAttribute("aria-controls") !== ' + JSON.stringify(bodyId) + ') return false; const interactive = [...heading.querySelectorAll(' + JSON.stringify(interiorSelector) + ')]; if (interactive.length !== 1 || interactive[0] !== toggle) return false; if (toggle.querySelectorAll(' + JSON.stringify(interiorSelector) + ').length !== 0) return false; return true; })()',
    },
  ];
  if (state === 'expanded') {
    checks.push(
      {
        name: 'toggle expanded state, Collapse label, down chevron',
        expr: 'visible(toggle) && toggle.getAttribute("aria-expanded") === "true" && text(toggle.getAttribute("aria-label")).startsWith("Collapse ") && text(toggle.querySelector(".collapsible-section-chevron")) === "\u25BE"',
      },
      {
        name: 'collapse body visible (no hidden/is-hidden, non-zero height)',
        expr: '(() => { if (!body) return false; const style = getComputedStyle(body); return body.hidden === false && !body.classList.contains("is-hidden") && style.display !== "none" && body.getClientRects().length > 0 && body.getBoundingClientRect().height > 0; })()',
      },
      {
        name: 'expected body controls visible',
        expr: '(() => { const selectors = ' + primary + '; return selectors.every((sel) => { const els = [...root.querySelectorAll(sel)]; return els.length > 0 && els.every((el) => visible(el)); }); })()',
      },
    );
  } else {
    checks.push(
      {
        name: 'toggle collapsed state, Expand label, right chevron',
        expr: 'visible(toggle) && toggle.getAttribute("aria-expanded") === "false" && text(toggle.getAttribute("aria-label")).startsWith("Expand ") && text(toggle.querySelector(".collapsible-section-chevron")) === "\u25B8"',
      },
      {
        name: 'collapse body hidden (hidden + is-hidden + zero height/no rects)',
        expr: '(() => { if (!body) return false; const style = getComputedStyle(body); return body.hidden === true && body.classList.contains("is-hidden") && style.display === "none" && body.getClientRects().length === 0 && body.getBoundingClientRect().height === 0; })()',
      },
      {
        name: 'body controls not visually present',
        expr: '(() => { const selectors = ' + primary + '; if (!selectors.every((sel) => { const els = [...root.querySelectorAll(sel)]; return els.length > 0 && els.every((el) => !visible(el)); })) return false; const interactive = [...body.querySelectorAll(' + JSON.stringify(interiorSelector) + ')]; return interactive.every((el) => !visible(el)); })()',
      },
    );
  }
  checks.push(...row.headerChecks, ...stateChecks);
  return checks;
}

export function captureFileName(row, { prefix = 'before', state = 'expanded', theme = DEFAULT_THEME, width }) {
  if (typeof width !== 'number' || !Number.isInteger(width) || width < 320) throw new Error('Invalid capture width: ' + width);
  if (!THEME_IDS.includes(theme)) throw new Error('Invalid capture theme: ' + theme);
  if (!['expanded', 'collapsed'].includes(state)) throw new Error('Invalid capture state: ' + state);
  return prefix + '-' + String(row.row).padStart(2, '0') + '-' + row.slug + '-' + state + '-' + theme + '-' + width + '.png';
}

/** Script installed before any page script runs: clears/seeds preview-scoped localStorage keys. */
export function localStorageSeedScript({ state = 'expanded', collapseKeys }) {
  const keys = Array.isArray(collapseKeys) ? collapseKeys.filter(Boolean) : [];
  const actions = keys.map((key) => state === 'collapsed'
    ? 'localStorage.setItem(' + JSON.stringify(key) + ', "true");'
    : 'localStorage.removeItem(' + JSON.stringify(key) + ');').join('\n      ');
  return '(() => { try { ' + actions + ' } catch (_) { /* storage unavailable before an http(s) document */ } })();';
}

export function buildCaptureEntries({ widths, themes, states = ['expanded'], state, prefix = 'before', rows = TARGET_ROWS }) {
  const stateList = state ? [state] : states;
  const entries = [];
  for (const theme of themes) {
    for (const width of widths) {
      for (const captureState of stateList) {
        for (const row of rows) {
          entries.push({
            row,
            width,
            theme,
            state: captureState,
            fileName: captureFileName(row, { prefix, state: captureState, theme, width }),
            collapseKey: collapseStorageKey(row),
            bodyId: collapseBodyId(row),
            toggleSelector: collapseToggleSelector(row),
            checks: checksForRow(row, captureState),
          });
        }
      }
    }
  }
  return entries;
}
