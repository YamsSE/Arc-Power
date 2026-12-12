# Tuning section collapse — verification evidence (2026-12-12)

Electron `--mock` + CDP, 1600×1000 unless noted. Feature-set: b580 (default
mock) for the persistence/hover matrix; a770 for the same-session re-render
because it owns the Stock/Advanced control. No live GPU access.

## Persistence matrix

| Scenario | Result | Evidence |
|---|---|---|
| Default (no keys) | Both expanded, `aria-expanded="true"` | `01-default-expanded-1600.png`; keys `{}` |
| Tab switch Tuning → Dashboard → Tuning | Tuning Controls still collapsed (`aria-expanded="false"`, body height 0), fan untouched | `04-controls-collapsed-1600.png`; key `…controlsCollapsed.v1=true` |
| Same-session full re-render (a770 OC mode Advanced→Stock→Advanced; heading/body DOM nodes replaced) | Both stayed collapsed after both renders | `12-after-rerender-a770-collapsed-1600.png`; `domReplaced=true` |
| Full app restart (kill Electron, relaunch, return to Tuning) | Both still collapsed, chevrons `▸`, body heights 0 | `06-before-restart-1600.png` → `07-after-restart-1600.png`; keys both `true` |
| Corrupt values `"yes"` / `"{}"` / `"TRUE"` / `""` | Falls back to expanded, no crash, no half-state, keys left untouched | `09-corrupt-values-expanded-1600.png` |
| Independent keys | Collapsing fan left controls key `false`; collapsing controls left fan expanded | `05-independence-fan-collapsed-1600.png` |
| Default heading metrics | Unchanged from pre-change baseline: heading 56.58px, title top 347.08/left 212, subtitle top 373.27, controls body top 401.66 | CDP measurements |

Unit coverage: `node --test src/renderer/pure/tuning-sections.test.js` → 4/4 pass
(default, round-trip, garbage values, unavailable storage).

## Hover affordance

- The whole title + subtitle block is one `<button class="tuning-section-toggle">`
  inside an `h2.tuning-section-heading`; the Auto Tuning entry point remains a
  sibling control, never a nested button.
- Hover (Tuning Controls): button background `rgba(0, 0, 0, 0)` → `rgb(27, 33, 48)`
  (`--bg-inset`); chevron `opacity .5 → 1`, `color rgb(139,147,168) → rgb(232,235,242)`
  (`--text-muted` → `--text`); cursor `pointer`. Screenshot `02-hover-controls-heading-1600.png`.
- Hover (Fan Curve): same background/chevron change; screenshot
  `03-hover-fan-heading-1600.png` / `10-hover-fan-heading-measured-1600.png`.
- Position stability: heading/title/subtitle/button rects and the next
  section's top were byte-identical before vs during hover (e.g. controls body
  top 401.66 → 401.66; fan heading 415.66 → 415.66, fan body top 472.23 → 472.23).
- Focus-visible (real Tab): chevron full opacity/colour, `outline: 2px solid
  rgb(76,194,255)`; Space toggles and keeps focus (`aria-expanded` false→true).
  Screenshot `08-focus-visible-controls-1600.png`.
- Mid-animation hover: sampled body height 375.7 → 335.5 → 247.4 → 138.5 → 50 →
  9.5 → 0 px, one running animation throughout; hovering did not restart or
  jump the transition.
- Clicking the subtitle (not the chevron) toggles; `elementFromPoint` hits
  `.tuning-control-description` inside the toggle.
- Narrow width: `.tuning-control-heading` wraps the action note onto its own
  line instead of squeezing the title (640px: title 378px wide, no overlap, no
  horizontal overflow). `13-narrow-640-expanded.png`.

## Tweaks rows (correction: no persistence)

- Already whole-row buttons (`.tweak-title`) with `background: var(--bg-inset)`
  hover, `cursor: pointer`, `aria-expanded`; no change needed for the hit area.
  Added only chevron brightening on hover/focus for consistency.
- Entry: 6 rows, 0 expanded, all bodies `is-hidden`; no `tweak`-named storage keys.
- Expand a row, leave, return → 0 expanded. Expand a different row, leave,
  return → 0 expanded. Row heights 0.
- Hover: background `rgba(0,0,0,0)` → `rgb(27,33,48)`, chevron
  `rgb(139,147,168)` → `rgb(232,235,242)`, row top 268.39/height 68 unchanged,
  next row top 358.39 unchanged. `11-hover-tweak-row-1600.png`.

## Regression checks

- Settings shortcut rows remain 36px (7 rows measured at 36.0).
- Tuning heading height 56.58px, unchanged; actions block does not overlap the
  title/subtitle at 1600 (`overlap=false`).
- `npx tsc --noEmit` pass; `npm run build:renderer` pass.
- Full `node --test` was run once: the tuning/tweaks suites pass. The run also
  reports pre-existing failures in unrelated areas (README release-version
  expectation, Tauri store/dist tests, UI-runner scripts that need a harness,
  NSIS/sharpening parity). None touch `src/renderer/pages/tuning.ts`,
  `src/renderer/styles.css`, or the collapse module, and the same failures are
  outside this diff.