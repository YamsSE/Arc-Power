# Auto Tuning: dial visual upgrade, credit progress, and modal chrome

> 2026-12-10: Corrected the scope line to separate 5 s PL and voltage windows; VF search is historical (removed with VF Overclock on 2026-12-08).

Purpose: replace the dial's step-count readout and inner bar with an honest
**credit** dial driven by one rAF spring, restructure the progress surface into a
header band / body / footer tray with a stage chip and telemetry tiles, and stop
the modal chrome from repeating state (mode-only badge, one Close).

Status: spec only (2026-12-02). It changes the Auto Tuning progress view, its CSS,
two lines of modal chrome and the CDP probe; it does **not** change the runner,
the status contract or any apply/restore behaviour.

## Implementation order

1. **Pure `label`/`credit` math + tests** — `src/renderer/pure/auto-oc-progress.ts`,
   `test/auto-oc-progress.test.ts`.
2. **Progress view restructure** — `src/renderer/components/auto-oc-progress.ts`
   (header band / body / footer tray, chip, tiles) plus the `.auto-oc-*` block in
   `src/renderer/styles.css`.
3. **rAF spring + window painting per frame** — same two files; delete the 250 ms
   interval and the arc/window/bar transitions.
4. **Dial internals** — bezel, tip, sweep gradient, remove the inner bar.
5. **Modal chrome** — header badge to mode-only and the duplicate Close removal
   (`src/renderer/components/auto-oc-modal.ts`).
6. **`scripts/dial-verify.mjs` update** — new snapshot fields, new checks,
   880/640 screenshots.
7. **Mock verification** — screenshots at 880 and 640, reduced motion, and each
   state; paste the JSON report.

Ordering is load-bearing: 2 consumes 1's names, 3 consumes 2's nodes, 4 consumes
3's `--p`/`--tip` writes, 6 consumes all of it, 7 is the evidence gate. Step 5 is
independent and may land first.

## Files

| Concern | File |
| --- | --- |
| Credit/label math | `src/renderer/pure/auto-oc-progress.ts` |
| Progress view (DOM, rAF, dial) | `src/renderer/components/auto-oc-progress.ts` |
| Styles | `src/renderer/styles.css` — the `Auto Tuning progress dial` block (`~7540-7710`) |
| Modal chrome | `src/renderer/components/auto-oc-modal.ts` — `paint()` header (`~2010-2030`), `closeButton` (`~211`), `closeButtonRow()` (`~2180`), `focusFirst()` (`~2330`) |
| Probe | `scripts/dial-verify.mjs` |
| Tests | `test/auto-oc-progress.test.ts` |

## What must not change

- `autoOcDialState` **head/sub strings**. They are asserted verbatim by
  `test/auto-oc-progress.test.ts` and matched by the probe
  (`head.startsWith('Testing core')`, `head === 'Complete'`). The upgrade is
  additive: chip, step line, tiles and tray carry the new information.
- The `AutoOcStatus` / `AutoOcRunStep` contract. No new status fields; `startedAt`
  already exists and is used for the elapsed clock.
- Telemetry honesty: a value is painted at most 1 Hz, a missing value stays visible
  for 3 s, then becomes an honest `—` with `title="Telemetry unavailable"`. Never
  render `0` for an unknown value.
- The Details disclosure stays inside the view root (`.auto-oc-details`), because
  the modal appends the PASS table into `progressView.detailsBody` once and the
  search path hides the disclosure (`details.hidden = true`).
- Esc-to-cancel, the focus trap, `role="dialog"`, `aria-labelledby`,
  `aria-describedby` and `role="progressbar"` + `aria-labelledby`.
- The runner's step-state vocabulary: `pending | applying | soaking | passed |
  failed | skipped`.

## Credit and label math (step 1)

All of this is pure, DOM-free and total (no throws, non-finite input becomes `0`).

### Constants

| Constant | Value | Why |
| --- | --- | --- |
| `AUTO_OC_ROW_CREDIT_MAX` | `0.9` | An in-flight row can never finish itself: only `applied` may reach 100 %. |
| `AUTO_OC_CREDIT_FRACTION_CAP` | `0.999` | Keeps a not-yet-applied run strictly below 100 %. |

### `autoOcCredit`

```ts
export interface AutoOcCreditInput {
  resolved: number;        // rows with state passed|failed
  total: number;           // plan denominator (autoOcPlannedRows().total / totalRows)
  activeFraction: number;  // 0..1 elapsed/expected of the active row, 0 when none
  applied: boolean;        // status.applied
}
export interface AutoOcCredit {
  fraction: number;        // continuous 0..1 for the ring
  percent: number;         // integer 0..100 for the label and aria-valuenow
  activeCredit: number;    // the in-flight row's credit, in rows
}
export function autoOcCredit(input: AutoOcCreditInput): AutoOcCredit;
```

Rules:

- `total` is floored and clamped to `>= 1`; `resolved` is clamped to `[0, total]`;
  `activeFraction` is clamped to `[0, 1]` and forced to `0` when `resolved >= total`.
- `activeCredit = activeFraction * AUTO_OC_ROW_CREDIT_MAX`.
- `fraction = applied ? 1 : min(AUTO_OC_CREDIT_FRACTION_CAP, (resolved + activeCredit) / total)`.
- `percent = applied ? 100 : min(99, floor(fraction * 100))`.
- Non-finite fields are treated as `0`; `total < 1` therefore yields `0 %`.

Worked examples (the tests assert these):

| resolved | total | activeFraction | applied | fraction | percent |
| --- | --- | --- | --- | --- | --- |
| 0 | 19 | 0 | no | 0 | 0 |
| 6 | 19 | 0 | no | 0.3158 | 31 |
| 6 | 19 | 0.5 | no | 0.3395 | 33 |
| 18 | 19 | 0.9 | no | 0.9900 | 99 |
| 19 | 19 | 0 | no | 0.9990 | 99 |
| 19 | 19 | 0 | yes | 1 | 100 |
| NaN | NaN | NaN | no | 0 | 0 |

`autoOcPercent(resolved, total)` stays (aria fallback, existing tests). The view
uses `autoOcCredit` and passes its `percent` into
`autoOcProgressAriaText(resolved, total, state, percent?)` — an **optional fourth
parameter** defaulting to `autoOcPercent(resolved, total)`, so every existing
three-argument call/test keeps its current string and the visible number, the ring
and `aria-valuenow` never disagree.

### Labels

| Function | Result |
| --- | --- |
| `autoOcRowLabelParts(row)` | `{ chip: string; value: string }` — a stage chip and its display value |
| `autoOcStepText(resolved, total)` | `'7 / 19 steps'`, `'0 / 19 steps'`, `'—'` when `total < 1` |
| `autoOcPassTally(rows)` | `{ passed, failed, held, skipped, pending, running, total }` (unknown states count as `pending`) |
| `autoOcTallyText(tally)` | `'12 passed'`, `'12 passed · 1 failed'`, `'0 passed'`; skips zero buckets; `'—'` when `total === 0` |
| `autoOcPlannedSeconds(plan)` | Nominal seconds or `null` (no plan → search) |
| `autoOcClockText(seconds)` | `'5:05'`, `'1:02:03'` above one hour; negatives/NaN → `'0:00'` |

`autoOcRowLabelParts` chip/value matrix:

| Row | chip | value |
| --- | --- | --- |
| `stage: 'pl'` | `power limit` | `150 W` |
| `stage: 'voltage'` | `voltage` | `+0.030 V` |
| `stage: 'core'` | `core offset` | `+75 MHz` |
| `finalValidation` | `final validation` | `+150 MHz` |
| `confirmation` | `VRAM confirmation` | `2445 MHz` |
| `stage: 'vram'` | `VRAM` | `2445 MHz` |
| `label` present (search) | `search step` | the row label verbatim (`OC +100 MHz`) |

Values reuse the existing `autoOcProgressRowLabel` formatting rules (same sign and
precision), so the table, chip and caption never print a value two ways.
`autoOcProgressRowLabel` itself is unchanged.

`autoOcPlannedSeconds` sums only the nominal windows, never reserved step-downs:

```
Σ(non-skipped stage.steps × (soakSeconds + (vram ? 3 s settle : 0)))
  + (core has steps ? 60 s validation : 0)
  + (vram has steps ? 60 s confirmation : 0)
```

The test plan (PL 1 × 5 s, voltage 1 × 5 s, core 6 × 20 s, VRAM 5 × 11 s, 60 + 60)
is **305 s** → `autoOcClockText` → `5:05`. A null plan returns `null`; the tray
then shows `est. —`.

### Invariants

- The displayed percent is **monotonic while a run is in flight** (the view keeps its
  existing `latch`); it resets only on the run-start edge.
- `percent === 100` **iff** `applied`.
- `activeCredit` is `0` when every row is resolved, so a finished-but-not-applied
  run cannot creep upward.
- No function allocates or touches `document`; everything is unit-testable.

### Tests (step 1)

Extend `test/auto-oc-progress.test.ts`:

- credit: the table above, plus `resolved > total`, negative and `NaN` inputs.
- `activeFraction` is ignored when `resolved >= total`.
- `autoOcProgressAriaText` with a 4th percent argument, and its 3-arg default.
- `autoOcRowLabelParts` for all seven chip/value rows and `null` input.
- `autoOcStepText`, `autoOcPassTally` (including an unknown state), `autoOcTallyText`.
- `autoOcPlannedSeconds`: full plan 305, skipped-stage plan, `null` plan.
- `autoOcClockText`: 0, 65, 305, 3723, -5, NaN.

## Progress view structure (step 2)

One `section.auto-oc-progress` with exactly three bands. The root, the dial SVG and
the Details node are created **once** per modal and re-appended by `paint()`, so
spring position, telemetry history and the open/closed Details state survive every
status emit.

```html
<section class="auto-oc-progress" data-tone="idle" data-pace="idle" data-zero="true"
         style="--p:0;--w:0">
  <div class="auto-oc-band">
    <div class="auto-oc-dial" role="progressbar" aria-valuemin="0" aria-valuemax="100"
         aria-valuenow="0" aria-valuetext="Not started" aria-labelledby="…-head">
      <svg class="auto-oc-dial-svg" viewBox="0 0 200 200">…</svg>
      <div class="auto-oc-dial-center">
        <span class="auto-oc-dial-percent"><span class="auto-oc-dial-number">0</span><span
              class="auto-oc-dial-sign" aria-hidden="true">%</span></span>
        <span class="auto-oc-dial-count">0 / 19</span>
      </div>
    </div>
    <div class="auto-oc-band-text">
      <span class="auto-oc-chip" data-tone="active" hidden>CORE OFFSET · +75 MHz</span>
      <div class="auto-oc-caption">
        <p class="auto-oc-caption-head" id="…-head" role="status" aria-live="polite">Ready</p>
        <p class="auto-oc-caption-sub" aria-hidden="true"><span
             class="auto-oc-caption-text"></span><span
             class="auto-oc-caption-countdown"></span></p>
      </div>
      <p class="auto-oc-step">0 / 19 steps</p>
    </div>
  </div>
  <div class="auto-oc-body">
    <div class="auto-oc-tiles" role="group" aria-label="Live GPU telemetry">
      <div class="auto-oc-tile" data-metric="util">
        <span class="auto-oc-tile-label">GPU util</span>
        <span class="auto-oc-tile-readout"><span class="auto-oc-tile-value">—</span><span
              class="auto-oc-tile-unit">%</span></span>
      </div>
      <!-- ×4: util, temp, core, vram -->
    </div>
    <details class="auto-oc-details">…</details>
  </div>
  <div class="auto-oc-tray">
    <span class="auto-oc-tray-tally">—</span>
    <span class="auto-oc-tray-clock auto-oc-tray-elapsed">elapsed 0:00</span>
    <span class="auto-oc-tray-clock auto-oc-tray-est">est. —</span>
  </div>
</section>
```

Layout contract:

| Band | Contents | Wide (≥ 720 px) | Narrow (< 720 px) |
| --- | --- | --- | --- |
| `.auto-oc-band` | dial + chip/head/sub/step | `display:flex`, dial `176×176` fixed, text column `min-width:0` | stacked: dial first, `148×148`, text below |
| `.auto-oc-body` | tiles + Details | 4 tiles in one row (`repeat(4, minmax(0,1fr))`) | `repeat(2, minmax(0,1fr))` |
| `.auto-oc-tray` | tally, elapsed, est. | one row, `justify-content: space-between` | wraps to two rows, `gap: .25rem` |

Band rules:

- The **chip** is the active-stage chip and nothing else: `textContent =
  chip.toUpperCase() + ' · ' + value`, `data-tone="active"` while a row is
  `applying`/`soaking`, `data-tone="warn"` while the message starts with
  `Stepping back`. `hidden` whenever there is no active row (idle, terminal,
  restoring) — the caption head already names those states, so the chip never
  duplicates them.
- `.auto-oc-caption` becomes a `div` (a `p` may not contain `p`). The
  `.auto-oc-caption-head` / `-sub` / `-countdown` element names and their text
  come from `autoOcDialState` **unchanged**; the countdown stays inline in the sub
  line (the tray carries clocks, not a second countdown).
- `.auto-oc-step` is `autoOcStepText(resolved, total)`, `aria-hidden="true"`
  (the progressbar's `aria-valuetext` already states the step count).

Tile rules:

- Four fixed tiles in a stable order: GPU util (`%`), Temperature (`°C`), Core
  clock (`MHz`), VRAM clock (`MHz`). The `METRICS` table is reused verbatim.
- Label: 10.5 px, uppercase, `letter-spacing: .06em`, `--text-muted`.
  Value: 24 px mono, tabular-nums, right-aligned inside the readout. Unit: 11 px muted.
- Missing/stale value: value text `—`, unit `hidden`, `data-missing="true"`
  (muted + `opacity: .55`) and `title="Telemetry unavailable"`. The 3 s freshness
  window and the 1 Hz leading+trailing throttle are unchanged.
- Tiles are `--bg-elev` cards with `1px solid var(--border)`, `border-radius: 10px`,
  padding `.5rem .6rem`; no per-tile accent colours (telemetry is neutral data).

Tray rules:

- `autoOcTallyText(autoOcPassTally(status?.steps))`. Colour the `failed` part via a
  nested `span[data-tone]` only — the text always names the state.
- `elapsed`: `status.startedAt` when finite, else a component-local stamp taken on
  the running→true edge; `autoOcClockText((now - start) / 1000)`, recomputed in the
  rAF frame (not a second timer). Terminal states freeze the last value.
- `est.`: `autoOcPlannedSeconds(plan)` → `autoOcClockText(max(0, planned - elapsed))`
  with the literal prefix `est.`; `est. —` when the plan is null (search) or the run
  is idle.
- The tray is `font-size: .72rem`, `--text-dim`, mono for the numbers.

Deleted from the view: `.auto-oc-progress-top`, `.auto-oc-stats`, `.auto-oc-stat`,
`.auto-oc-stat-label`, `.auto-oc-stat-readout`, `.auto-oc-stat-value`,
`.auto-oc-stat-unit`, `.auto-oc-dial-bar`, `.auto-oc-dial-bar-fill` (DOM **and**
CSS). No compatibility aliases.

## Motion: one rAF spring (step 3)

A single `requestAnimationFrame` loop owns the ring and the window ring. The
`setInterval(updateWindow, 250)` ticker, its visibility handling and the
`suppressTransitions` one-frame hack are removed.

| Parameter | Value | Note |
| --- | --- | --- |
| Spring target | `credit.fraction * 100` (percent units) | retargeted by every `set()` |
| Stiffness `k` | `170` (1/s²) | |
| Damping `c` | `26` (1/s) | critically damped (`2√k ≈ 26.1`); settles in ≈ .55 s |
| Integration | semi-implicit Euler, `dt = min((now-last)/1000, 1/30)`, substepped at `1/120` (max 4) | stable at 15-144 Hz |
| Settle | `abs(target - x) < 0.05 && abs(v) < 0.05` → `x = target; v = 0` | stops the loop when nothing else is painted |
| Snap | on the **first** `set()` after creation and on the run-start edge | a reopened modal or a new run never animates from the previous value |
| Loop lifetime | starts on `set()`/visibility resume, cancels on `dispose()` | never restarted by a repaint (`paint()` re-appends the same root) |

Per-frame writes (all guarded, no redundant DOM churn):

| Write | Guard | Purpose |
| --- | --- | --- |
| `root.style.setProperty('--p', x.toFixed(2))` | abs delta >= 0.05 | arc offset via CSS `calc(100 - var(--p))` |
| `windowRing` via `--w` (`ratio × 100`, 0.1 precision, cap .98) | value changed | the 60 s window creeps per frame |
| `.auto-oc-dial-number` text | integer changed | `min(99, floor(x))`, `100` only when `applied` |
| `.auto-oc-dial-count` text | text changed | `resolved / total` |
| `tip.setAttribute('transform', 'rotate(' + deg + ' 100 100)')` | abs delta >= 0.1 deg | the tip leads the arc |
| `root.dataset.zero` | boolean changed | hides arc + tip at 0 |
| `arc.setAttribute('stroke-linecap', …)` | crossing 99.5 | `butt` at full to avoid round-cap overdraw |
| `aria-valuenow` | integer changed | credit integer, matches the label |
| tray elapsed / est. text | whole second changed | clocks |

CSS that must stop animating (the spring owns the value):

- `.auto-oc-dial-arc`: drop `transition: stroke-dashoffset …` (keep `stroke`/`opacity`
  240 ms linear so tone changes stay soft).
- `.auto-oc-dial-window`: `transition: none` (per-frame painting).
- `.auto-oc-dial-bar-fill`: deleted with the bar.
- `[data-no-transition="true"]` rule: keep as a legacy no-op **or** delete both rule
  and attribute. Delete: nothing sets it any more.

Reduced motion (`prefers-reduced-motion: reduce`):

- No spring: every frame sets `x = target` directly (and the settle check never runs).
- The window ratio is quantized to whole seconds (`floor(ratio × expected) / expected`)
  so the ring steps instead of sweeping; no shimmer (existing CSS rule keeps
  `animation: none`).
- The loop still runs at rAF cadence because the window paint is a clock, not an
  animation; a paused/background document stops it.
- The `matchMedia` change listener re-reads the mode; no interval to restart.

Visibility: `document.visibilityState !== 'visible'` cancels the frame; on resume the
loop restarts with `last = now` and **does not** rewind `windowStart` — the elapsed
window jumps forward, which is the honest reading.

`dispose()` cancels the frame, clears the telemetry timers and the flash timer, and
removes the visibility/motion listeners (unchanged except the frame).

## Dial internals (step 4)

ViewBox `0 0 200 200`, painted at 176 px (148 px narrow). Centre `(100, 100)`.

| Layer | Element | Geometry | Stroke | Notes |
| --- | --- | --- | --- | --- |
| Bezel body | `circle.auto-oc-dial-bezel` | `r=92` | `12` | `url(#bezelGrad)`: `stop-color: var(--border-strong)`, `stop-opacity` `.55 → .08` |
| Bezel hairline | `circle.auto-oc-dial-bezel-line` | `r=85` | `1` | `var(--border-strong)` at 30 %, no dash |
| Track | `circle.auto-oc-dial-track` | `r=78` | `8` | `--border-strong` 45 %, `butt` |
| Sweep (arc) | `circle.auto-oc-dial-arc` | `r=78` | `8` | `url(#sweepGrad)`, `pathLength=100`, `dasharray 100 100`, `dashoffset calc(100 - var(--p))`, `rotate(-90 100 100)`, round cap |
| Shimmer | `circle.auto-oc-dial-shimmer` | `r=78` | `8` | `dasharray 6 94`, `opacity .35` while `data-pace="in-flight"` |
| Window track | `circle.auto-oc-dial-window-track` | `r=58` | `2` | 35 % |
| Window ring | `circle.auto-oc-dial-window` | `r=58` | `2` | `--accent` 70 %, `pathLength=100`, round cap |
| Tip | `g.auto-oc-dial-tip-rot > circle.auto-oc-dial-tip` | `cx=100 cy=22 r=3.6` | — | `fill: currentColor` |

Tip rules:

- Rotation is applied as an **attribute** on the group
  (`transform="rotate(<deg> 100 100)"`), not a CSS var — SVG CSS `transform` with
  `transform-origin` in user units is the one place WebView2 behaviour is not worth
  betting on.
- `deg = -90 + 3.6 × min(p, applied ? 100 : 99.4)`. At `p = 0` the tip is hidden
  (`data-zero="true"` rule) rather than parked at 12 o'clock.
- `color` follows the tone (below) and the glow is
  `filter: drop-shadow(0 0 5px currentColor)` on the circle; no SVG filter node.
- The tip is never the only progress signal: the number, the arc and `aria-valuetext`
  all move too.

Gradient ids stay instance-unique via the existing `gradientSeq` (`sweepGrad<seq>`,
`bezelGrad<seq>`). Gradients use `var(--accent)` → `var(--accent-strong)` for the
sweep and are **colour-overridden** by tone, not rebuilt:

| `data-tone` | arc stroke | tip colour | window ring |
| --- | --- | --- | --- |
| `idle` | gradient (opacity 0 at `data-zero`) | `--accent-strong` | `--accent` |
| `running` | gradient | `--accent-strong` | `--accent` 70 % |
| `warn` | `--warn` | `--warn` | `--warn` 55 % |
| `success` | `--success` | `--success` | `--success` 55 % |
| `error` | `--error` | `--error` | `--error` 55 % |
| `neutral` | `--text-muted` | `--text-muted` | `--text-muted` 55 % |

Removed: the inner bar (`.auto-oc-dial-bar` + `.auto-oc-dial-bar-fill`, their CSS,
and the `width: calc(var(--p) * 1%)` rule). Its slot in the centre stack is taken by
`.auto-oc-dial-count` (`7 / 19`, 11 px mono, `--text-dim`, tabular-nums).

Centre stack: `.auto-oc-dial-center` — `place-content: center`, `gap: .3rem`,
`pointer-events: none`; percent `2.05rem` (`1.7rem` narrow) mono tabular-nums,
`%` `.95rem` muted.

## Modal chrome (step 5)

Badge = **mode only**. It never encodes gate state or run state (the preflight
summary, the gate reason, the disabled Run button and the progress chip already do).

| `scanMode` | Badge text | `data-mode` |
| --- | --- | --- |
| `core` | `Auto Tuning` | `core` |
| `vf` | `Auto Tuning` | `vf-undervolt` |

The badge names the FEATURE (`Auto Tuning`) on both tabs; the mode-specific id
stays in `data-mode` for styling and in the mode control/tab labels.

VF Overclock was removed on 2026-12-08, so the `vf` badge has a single text:
the old `vfTargetMode` sub-control and its `VF OVERCLOCK` / `vf-overclock`
values are gone from the modal.

- Mode is known synchronously (`scanMode` initialises to `'core'`), so `loading`
  no longer forces `CHECKING`, and `preview`/`READY`/`LOCKED`/`RUNNING` disappear
  from the badge. The preview stays disclosed by the scope line, the gate chip and the
  footer button label.
- Implementation: `const badge = el('span', { class: 'auto-oc-badge', dataset: { mode } , text })`;
  delete the `['auto-oc-badge', badge.toLowerCase(), running ? 'running' : '']`
  class assembly and the `.locked/.ready/.preview/.running` CSS rules (neutral pill
  only: `--text-muted`, `--border-strong`, `.7rem`, `letter-spacing: .06em`).

One Close:

- Delete the header `closeButton` append. The header keeps title + scope + badge only.
- `closeButtonRow()` returns the **single** shared button, class
  `btn btn-ghost btn-sm auto-oc-close`, `aria-label="Close Auto Tuning"`, kept as
  the last control of every actions row (loading, error, no-device, core, VF, search,
  running).
- `document.querySelectorAll('.auto-oc-close').length === 1` becomes a probe check.
- `focusFirst()` keeps its `.auto-oc-close:not([disabled])` fallback — the class
  survives on the footer button, so no selector edit is needed.

## Probe: `scripts/dial-verify.mjs` (step 6)

The probe keeps its structure (CDP over `127.0.0.1:9222`, one mock page, JSON report)
and is updated for the new DOM.

Snapshot additions (`snapshot()`):

| Field | Selector |
| --- | --- |
| `chip` / `chipHidden` | `.auto-oc-chip` text + `hidden` |
| `step` | `.auto-oc-step` text |
| `count` | `.auto-oc-dial-count` text |
| `tipPresent` / `tipTransform` | `.auto-oc-dial-tip` count + parent `transform` |
| `bezel` | `.auto-oc-dial-bezel` present |
| `barPresent` | `.auto-oc-dial-bar` count |
| `tiles` | `.auto-oc-tile` → `{ metric, label, value, unit, missing }` |
| `tray` | `.auto-oc-tray-tally`, `-elapsed`, `-est` text |
| `badge` | `.auto-oc-badge` text + `dataset.mode` |
| `closeCount` | `document.querySelectorAll('.auto-oc-close').length` |
| `bandLayout` | computed `display`/`flex-direction` of `.auto-oc-band` |
| `elapsedText` | `.auto-oc-tray-elapsed` |

New checks:

| Check | Assertion |
| --- | --- |
| `barRemoved` | `barPresent === 0` |
| `bezelPresent` | `bezel === true` |
| `tipTracksProgress` | while running, `tipTransform` parses to `rotate(<deg>` and the degree grows between two samples ≥ 1 s apart |
| `perFramePaint` | two `--p` reads 120 ms apart while running differ (the old build only moved on a status emit) |
| `springSettles` | after success, `--p` reads twice 300 ms apart are equal and `percent === '100'` |
| `arcNoTransition` | `getComputedStyle(arc).transitionDuration` does not include the dash offset (only `0.24s` stroke/opacity) |
| `chipNamesStage` | during a core soak the chip matches `/^CORE OFFSET · \+\d+ MHz$/` |
| `chipHiddenIdle` | at idle `chipHidden === true` |
| `stepText` | matches `/^\d+ \/ \d+ steps$/` and the numerator is non-decreasing |
| `tileCount` | 4 tiles, labels `GPU util, Temperature, Core clock, VRAM clock` |
| `trayTally` | non-empty, contains `passed` once any row resolved |
| `badgeModeOnly` | `badge === 'Auto Tuning' && mode === 'core'` (the feature name; the mode stays in `data-mode`); never `READY`, `LOCKED`, `PREVIEW` or `RUNNING` |
| `singleClose` | `closeCount === 1` |
| `bandStackedAt640` | at 640 px the band `flex-direction` is `column` |
| `reducedNoSpring` | under reduced motion `--p` jumps straight to its target on the next frame and `--w` only changes on second boundaries |
| `toneErrorStroke` | set `root.dataset.tone = 'error'`, read the arc's computed `stroke`, restore — proves the tone table without a failing run |

Existing checks stay: `idleZero`, `idleAria`, `sawCountdown`, `complete`,
`completePercent`, `passGlyphs`, `failGlyphs`, `rowCount`, `cancelHead`,
`narrowDial`, `detailsOpen`.

Screenshots (names fixed so runs are diffable):

| File | State |
| --- | --- |
| `01-idle-880.png` | preflight idle |
| `02-running-880.png` | first core soak |
| `03-validation-880.png` | final 60 s validation |
| `04-success-880.png` | `Complete` |
| `05-details-880.png` | Details expanded (PASS audit) |
| `06-cancel-880.png` | cancelling mid-flight |
| `07-reduced-880.png` | reduced motion mid-run |
| `08-idle-640.png` | idle, stacked band |
| `09-running-640.png` | core soak, 2 × 2 tiles |
| `10-validation-640.png` | validation, countdown visible |
| `11-success-640.png` | `Complete`, tray clocks |
| `12-cancel-640.png` | cancelling |

Widths come from `Emulation.setDeviceMetricsOverride({ width: 880|640, height: 900,
deviceScaleFactor: 1 })`; restore with `clearDeviceMetricsOverride` before the next
state. Reduced motion uses `Emulation.setEmulatedMedia({ features: [{ name:
'prefers-reduced-motion', value: 'reduce' }] })` and is cleared afterwards.

## Mock verification (step 7)

```powershell
# 1. Build the host + frontend (no launch).
powershell -File ./scripts/run-tauri.ps1 -Mock -BuildOnly

# 2. Launch the mock host with a devtools port (no GPU writes in mock).
& ./src-tauri/target/debug/arc-power-tauri.exe --mock --ui-test-port=9222

# 3. Drive + capture.
node scripts/dial-verify.mjs "$env:TEMP\dial-verify"

# 4. Type + unit gates.
npx tsc --noEmit
node --test test/auto-oc-progress.test.ts
```

`scripts/` is git-ignored, so `run-tauri.ps1` and the other helpers used
here are local-only and absent in a fresh clone. Without them, build from
`src-tauri` with `cargo build`; the probe itself then needs a local copy of
`scripts/dial-verify.mjs`.

Evidence to keep with the change:

- The probe's JSON report (`opened: true`, every `checks.*` truthy, `states` showing
  `idle → running → validation → done`).
- The 12 screenshots above, at 880 and 640.
- Zero uncaught exceptions: the probe fails the run if
  `Runtime.evaluate` reports `exceptionDetails`; also confirm no
  `Uncaught` lines in the host log.
- `npx tsc --noEmit` clean and the progress test file green.

## Risks and limits

- **Repaint vs spring.** `paint()` re-appends the cached root on every status emit
  (~2 s). The `frame` handle must live outside `paint()` and the spring must **not**
  snap on those emits, otherwise the ring steps twice a second. Snapping is limited to
  mount and run start.
- **Two clocks.** `startedAt` comes from the status for a staged run and from the
  component for the search run (its synthetic status has no `startedAt`). Do not
  derive elapsed from `windowStart` (that is the per-row window, not the run).
- **Estimate honesty.** `est.` uses the nominal plan (no step-downs, no retries), so
  a failing run beats the estimate. It is labelled `est.` and never used for a pass
  claim.
- **Credit is not proof.** The ring can show 55 % while the run later fails; the
  verdict stays in the caption/tone, which always names the state.
- **Unreachable states in mock.** `error`, `warn` (held) and a real step-back cannot
  be produced by the write-free preview; they are covered by the pure matrix tests
  plus `toneErrorStroke`, not by a screenshot claim.
- **SVG colour interpolation.** Bezel gradients use `stop-color:
  var(--border-strong)` with `stop-opacity`; `color-mix()` is not used inside SVG
  stops.
- **Reduced motion is not "no motion".** The window ring still advances, in whole
  seconds; only the spring and the shimmer are gone.

## Acceptance criteria

1. `src/renderer/pure/auto-oc-progress.ts` exports `autoOcCredit`,
   `AUTO_OC_ROW_CREDIT_MAX`, `autoOcRowLabelParts`, `autoOcStepText`,
   `autoOcPassTally`, `autoOcTallyText`, `autoOcPlannedSeconds` and
   `autoOcClockText`; none of them touches the DOM and none throws on
   `NaN`/negative/`null` input.
2. `percent === 100` only when `applied`, and a run with every row resolved but not
   applied reads `99`.
3. `test/auto-oc-progress.test.ts` covers the credit example table, the label-part
   matrix, the tally/tally-text, the 305 s planned-seconds case, the clock text and
   the 4-argument aria text; `node --test test/auto-oc-progress.test.ts` passes and
   every pre-existing assertion in that file still passes unchanged.
4. The progress root has exactly three children: `.auto-oc-band`, `.auto-oc-body`
   (tiles + `.auto-oc-details`), `.auto-oc-tray`; no `.auto-oc-progress-top`,
   `.auto-oc-stats` or `.auto-oc-dial-bar` node exists (`barPresent === 0`).
5. The chip shows `<STAGE> · <VALUE>` while a row is active, is hidden at idle and
   after the run ends, and never repeats the caption head's state word.
6. The step line reads `N / M steps`, the dial centre reads the same `N / M`, and
   neither regresses while a run is in flight.
7. Four telemetry tiles render with label/value/unit; an unavailable sample is `—`
   with `title="Telemetry unavailable"` and `data-missing="true"`, never `0`; the
   1 Hz throttle and the 3 s staleness window are unchanged.
8. The tray shows a passing-tally, an `elapsed m:ss` clock that advances while
   running and freezes after the run, and `est. m:ss` from the plan (`est. —` when
   the plan is `null`).
9. One `requestAnimationFrame` loop drives `--p`, the tip rotation and the window
   ring; `--p` changes between two reads 120 ms apart while running
   (`perFramePaint`), and after success it settles: `percent === '100'`, `--p`
   stable across two reads 300 ms apart (`springSettles`).
10. The arc has no `stroke-dashoffset` transition left and the window ring has none;
    `[data-no-transition]` and the `suppressTransitions` option are gone from the
    view API and both modal call sites.
11. The dial renders a bezel (body + hairline), a track, a gradient sweep, the two-ring
    window, and a tone-coloured tip whose rotation increases with progress; the centre
    shows percent + count and **no** inner bar.
12. Reduced motion removes the spring (values snap to target), quantizes the window
    ring to whole seconds, keeps the shimmer off, and leaves the probe's
    `reducedNoSpring` check green.
13. The header badge reads exactly `Auto Tuning` on both tabs (the feature
    name; the mode-specific id stays in `data-mode`), has `data-mode` set, and
    never renders `CHECKING`, `READY`, `LOCKED`, `PREVIEW` or `RUNNING`.
14. Exactly one Close button exists in the document (`.auto-oc-close`) and it lives in
    the footer actions row; Esc and the focus trap still work and `focusFirst()`
    still finds it.
15. `scripts/dial-verify.mjs` runs end to end against `--mock --ui-test-port=9222`,
    emits every new check as truthy, and writes the 12 screenshots named above at 880
    and 640 px with no `exceptionDetails` and no uncaught host errors.
16. `npx tsc --noEmit` is clean, the runner/status contract is untouched
    (`git diff` shows no change under `src/renderer/auto-oc-runner.ts`,
    `src/renderer/vf-scan-runner.ts` or `src-tauri/`), and no other page or dialog changed appearance.
    (Superseded 2026-12-08: `src/renderer/vf-scan-runner.ts` was deleted with
    VF Overclock - see item 13.)

## v3 follow-up — compact preflight, one-line scope

Presentation-only pass over the modal chrome; the preflight model, gate and
runner contracts are unchanged.

- **Preflight is one summary line by default**: `Preflight ✓ All checks passed`,
  `Preflight ✓ 9 of 10 · 1 optional skipped`, or
  `Preflight ⚠ 1 blocking check · Fan Auto` (up to three names, then `+N more`).
  The full check list lives in a `<button aria-expanded aria-controls>` disclosure with
  a CSS chevron, collapsed by default; expanding shows the same glyphs and states
  as before. The separate refusal sentence under the checklist is gone when the
  summary already names the blocking check.
- **A blocking preflight disables Run in every mode.** The write-free mock preview
  used to bypass the refusal, which produced a `Blocked` caption beside an enabled
  `Run preview`; the enable predicate is now `!refusal && (preview || (gate &&
  expectedTarget))`. The VF preview follows the same rule with `vfRefusal`.
- **The scope sentence is one spec line per mode**, built by `scopeLine()`:
  - core: `5 s PL · 5 s voltage · 20 s per core step · 60 s validation · VRAM 25 MHz → 2500`
  - VF undervolt: `UV anchor lift · 24 s windows · 60 s validation`
  - VF search: `14-row search · 8 s windows · 60 s validation` (historical; removed with VF Overclock on 2026-12-08)
- **Layout evidence**: at 880 px with everything collapsed the modal is
  **581.55 px** (previously 620.27 px, −38.72 px). At 640 px it is 686.36 px and
  its actions sit at 792 px inside a 900 px viewport; expanding preflight reaches
  764.58 px, still above the fold. Details at 640 opens to 774 px.
- `scripts/dial-verify.mjs` writes `docs/screenshots/auto-oc-dial-v3/`:
  `01`–`06` at 880, `07`–`12` at 640 (idle, running, validation, success,
  Details open, preflight expanded), plus `13`–`14` for the blocked summary and
  its expanded failing row.

## v4 correction — VRAM confirmations removed

The runner no longer emits per-candidate VRAM 60 s confirmations. The VRAM
path ends with **one combined 60 s validation** of the full tuple. The dial's
denominator and estimate now match that:

- `autoOcPlannedRows`: full plan **14 rows** (13 stage rows + 1 validation),
  `validationRows === 1`, `confirmRows === 0` (was 19 / 3 / 3).
- `autoOcPlannedSeconds`: full plan **245 s** (`4:05`), was 305 s (`5:05`).
- The `confirmation` row flag, the `VRAM confirmation` label, the
  `Confirming <value>` caption and the per-candidate confirmation imports
  are removed. The no-VRAM core path still reserves its real step-downs.
- A fully resolved VRAM run credits **99 %** before `applied` (100 %), not
  ~73 %.

## v5 correction — title-only header and single-axis step-back

- The one-line scope sentence under **Auto Tuning** is removed; the title stands
  alone. `scopeLine()` and the `.auto-oc-modal-scope` node are gone.
- The validation isolation search is reason-driven and single-axis; scopes are
  reported by the progress rows instead of a header sentence.
