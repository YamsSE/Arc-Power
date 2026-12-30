# Renderer preview harness

Isolated screenshot and DOM-check harness for the real renderer bundle backed
by the fixture backend. It stages `src/renderer` plus the real preload bridge
into a temp directory with esbuild, serves it from an ephemeral loopback
server, and drives headless Microsoft Edge with software rasterisation and a
unique temp profile. It never launches the native host, the mock host, or any
live hardware probe.

All preview evidence is labelled:

`renderer preview (fixture backend, software raster) — not native-host proof`

## Collapse-row mode (existing)

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -Command ". .opencode/scripts/toolchain-env.ps1; node src-tauri/tests/renderer-preview/capture.mjs --allow-headless-edge --mode after --states expanded,collapsed --collapse-method toggle --widths 1280,760 --themes classic --out <temp-or-screenshots-dir>"
```

Requires `--allow-headless-edge`. Output is restricted to the existing
card-collapse screenshots directory or temp. See `docs/agent-reference/card-collapse/`
for the approved evidence runs.

## Copy-matrix mode

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -Command ". .opencode/scripts/toolchain-env.ps1; node src-tauri/tests/renderer-preview/capture.mjs --allow-headless-edge --mode copy-matrix --out <temp-dir>"
```

Defaults from `copy-matrix-manifest.mjs`:

- **Surfaces:** `monitoring`, `profiles`, `arc-sleep`, `graphics`,
  `dashboard`, `tuning`, `tuning-auto-tuning` (Auto Tuning modal opened from
  Tuning), `settings`, `recording` (mock/read-only fixture state), `overlay`,
  `rgb` (accepted unsupported-board fixture state), `tweaks`, and
  `driver-library`.
- **Capture matrix:** widths `1280,760` × themes `classic,dark` → 52 PNGs.
- **Check matrix:** width `1280` × all six themes
  (`classic,dark,midnight,light,red,yellow`) → 78 surface/theme matrix entries.
  Every loaded combination also runs the checks, so classic/dark at 760 are
  checked as well.
- **Known coverage boundary:** the RGB page is verified in its fixture
  unsupported-board state. Simulating an RGB-supported A770 LE board renders
  native RGB controls whose preset swatch applies an inline style, which the
  preserved repository CSP (`style-src 'self'`) rejects; that product-side CSP
  violation is reported rather than weakening the CSP or staging rules.
  Dialog surfaces (waiver, confirm, changelog, recording hotkey) are not part
  of the accepted matrix yet.
- **Checks per surface/theme/width:** exact visible text presence for the
  manifest copy, horizontal overflow (document, body, surface, and visible
  element bounds), and clipped/truncated text (ellipsis, line clamp, hidden
  overflow, and clipping ancestors).
- **Output:** `copy-<surface>-<theme>-<width>.png` for capture combinations,
  plus `manifest.json` (capture metadata, dimensions, SHA-256) and
  `report.json` (full matrix, per-check details, diagnostics). If `--out` is
  omitted, a temp directory is created automatically; `--out` is restricted to
  the `docs/agent-reference/copy-matrix` evidence directory or temp.

Optional flags: `--surfaces <ids>`, `--widths <capture widths>`,
`--themes <capture themes>`, `--check-widths <widths>`,
`--check-themes <themes>`, `--height <base height>`, `--prefix <prefix>`.

Unknown fixture channels, page exceptions, console errors, and browser log
errors abort the run (fail closed); they are never ignored or silenced. Unknown
channels must be added explicitly to the preview fixture dataset rather than
weakened.

## Focused validation

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -Command ". .opencode/scripts/toolchain-env.ps1; node --test src-tauri/tests/renderer-preview/copy-matrix.test.mjs src-tauri/tests/renderer-preview/safety.test.mjs src-tauri/tests/renderer-preview/fixture-backend.test.mjs"
```

Opt-in headless smoke (same environment flag as the collapse smoke):

```powershell
$env:ARC_PREVIEW_ENABLE_EDGE_CAPTURE = '1'
powershell -NoProfile -ExecutionPolicy Bypass -Command ". .opencode/scripts/toolchain-env.ps1; node --test src-tauri/tests/renderer-preview/copy-matrix.smoke.test.mjs"
```
