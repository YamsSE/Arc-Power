# Auto Tune Result — visual review correction

**renderer preview (fixture backend, software raster) — not native-host proof**

These screenshots replace neither the earlier preview evidence nor native-host
verification. The isolated fixture renders the production `createApplyFlyin`
component and production `styles.css`, with synthetic values and no preload,
application or native bridge. Its fixture backend denies every channel and the
action handlers deny tuning and recovery writes.

Method: `node src-tauri/tests/renderer-preview/result-capture.mjs --allow-headless-edge`.
The driver uses headless Edge with `--disable-gpu`, unique temporary
staging/profile, ephemeral loopback and CDP ports, and cleans up its own child,
server and temporary files. `manifest.json` records each image's dimensions,
SHA-256 and DOM checks. No existing evidence was overwritten.

- `undervolt-normal-900.png` (900×720): a real CDP-dispatched Tab moved
  focus to Apply tested; the capture verified `:focus-visible`, a 3 px
  outline and the focused action before capture.
- `recovery-unverified-900.png` (900×720): unverified recovery with retained
  journal warning and explicit exit.
- `undervolt-narrow-360.png` (360×800): normal Undervolt with stacked actions;
  the panel measured 338 px scroll width and 338 px client width. The revised
  warning and headings are visible; no keyboard focus is claimed in this image.
- `busy-900.png` (900×720): simulated applying state with `aria-busy=true`.

Visual inspection shows the keyboard ring distinct from the filled button, and
the warning explicitly names the safer step. Screenshots do not prove
screen-reader behavior, other theme contrast, native-host state, real recovery
or hardware rendering. Journal retention is not a claim that boot recovery is
safe.


## Final designer review: pass with observations

**renderer preview (fixture backend, software raster) — not native-host proof**

- **Normal, 900 px:** The comparison is aligned, the tested action has a
  visible focus ring, and the concise warning unambiguously names the safer
  step.
- **Unverified recovery, 900 px:** The copy honestly identifies the retained
  journal and unverified boot recovery. Recovery-action focus was not captured.
- **Normal, 360 px:** No horizontal overflow was observed; the text is compact.
- **Busy, 900 px:** Applying is clear, and the manifest records
  `aria-busy=true`.

Coverage gaps remain for screen readers, real actions and the native host,
recovery focus, narrow recovery and busy states, display scaling, other themes,
and long values. These images do not establish safe recovery or hardware
behavior.
