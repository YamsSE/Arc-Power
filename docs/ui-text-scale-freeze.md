# UI text scale freeze (restored 2026-12-03)

The 2026-12-03 +1 px typography pass was **reverted in full**. This is the
2026-12-02 frozen state again: body text 15px, the rem reference at 14px, small
roles at 9-15.5px, headings and large values at 15px+, the Auto Tuning modal on
its pre-pass rem scale, the overlay HUD and RTSS base at 14px, and the adapter
fatal screen at 16px.

## Restored mapping (the 2026-12-02 freeze)

| before | after |
| --- | --- |
| 8 | 9 |
| 9 | 10 |
| 9.5 | 10.5 |
| 10 | 11 |
| 10.5 | 11.5 |
| 11 | 12 |
| 11.5 | 12.5 |
| 12 | 13 |
| 12.5 | 13.5 |
| 13 | 14 |
| 13.5 | 14.5 |
| 14 | 15 |
| 14.5 | 15.5 |

- 15px and larger are back to their pre-typography sizes (headings, large
  values, overlay HUD).
- `html, body` text is **15px**.
- `html { font-size: 14px; }` is the rem reference again.
- The revert operation was one uniform step: 10→9, 10.5→9.5, 11→10,
  11.5→10.5, 12→11, 12.5→11.5, 13→12, 13.5→12.5, 14→13, 14.5→13.5,
  15→14, 15.5→14.5, 16→15, 16.5→15.5, and the larger sizes down by one.
- Counts reverted: **524** simple px values (including clamp px bounds) and
  **149** `font:` shorthand size tokens across `styles.css`, `overlay.css`,
  `advanced-overlay.css`, `setup.css`, `splash.css`, `recording-toast.css`
  and `installer/installer.css`.

## Auto Tuning and HUD bases

- Auto Tuning modal: title **17px**, scope/preflight back on the 14px root
  (0.78rem = **10.92px**), footer buttons **12.5px**.
- Overlay HUD: `BASE_FONT_PX = 14` and the `overlay.css` root is **14px**.
- RTSS OSD base: **14px**.
- Adapter fatal-error screen: **16px**.
- Toasts are intentionally one px smaller than the rest of the UI: the
  toast title is **13.5px** and the toast message **12.5px**. No other text
  role changed for the toast-specific step.

## Containers

The typography-only container enlargements were reverted:

| container | restored |
| --- | --- |
| `.oc-slider-row` (base) | 26px |
| `.oc-slider-row` (tuning surface) | 34px |
| `.oc-value-input` (surface) | 30px |
| `.oc-value-input` (<=640px) | 27px |
| `.oc-card-actions .btn` | 22px / 26px |
| `.tuning-general-actions` | 34px |
| `.tuning-general-actions.is-clean` | 28px |
| `.tuning-general-actions .btn` | 27px |
| `.fan-mode-toggle .chip` | 28px / 26px |
| `.fan-apply-row .btn` | 34px / 30px |
| `.titlebar` | 52px / 44px |

- The **global Apply bar remains relocated to the right, directly above the
  Arc Hibernation Fix card**. That is a layout change, not a typography one.
- The VRAM driver column's temporary `minmax(122px, 34%)` rule was removed;
  the previous `minmax(110px, 31%)` column holds `Driver: 2375 MHz` with no
  overflow at 640 (measured scrollWidth = clientWidth = 105px).

## Modal measurement

| viewport | measured after revert | pre-pass document value |
| --- | --- | --- |
| 1280x900 | **577px** | 581.55px |
| 640x900 | **698px** | 686.36px |

The remaining difference is content, not type scale: the 60 s probe-coverage
caveat added after the original freeze wraps to an extra line at 640. The
computed modal text is back to the pre-pass sizes (17px title, 10.92px scope
and preflight, 12.5px footer buttons), and no modal scroll box reports clipping.

## Screenshots

Under `docs/screenshots/type-revert/`:

- `tuning-apply-1280.png` / `tuning-apply-640.png` (Apply placement kept)
- `auto-oc-modal-1280.png` / `auto-oc-modal-640.png`
- `profiles-1280.png` / `profiles-640.png`
- `toast-1280.png` / `toast-640.png`
- `overlay-panel-1280.png` / `overlay-panel-640.png`
- `audit.json` / `overlay-audit.json`

The only remaining overflow reports are the intentional ellipsis on the GPU
selector value and hidden-action container rows; no visible text node clips.

## Known imperfections (not text clipping)

- **Tuning hero at 640px:** the GPU selector still overflows its hero and
  overlaps the telemetry strip. This is the existing hero layout.
- **Temperature limit title at 640px** may wrap to two lines; it is not
  clipped.
- `.titlebar-brand-name` keeps its 2px glyph-box overflow at line-height 1
  ("Arc Power" has no descenders and renders fully).
- `.fan-marker` remains a dot marker whose overflow audit is a false positive.
