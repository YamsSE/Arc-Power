# Auto Tune Result — isolated preview

**renderer preview (fixture backend, software raster) — not native-host proof**

These captures render the production `createApplyFlyin` component and
`src/renderer/styles.css` through the isolated result-preview entry. Fixture
values and state are synthetic. The entry does not load the application,
preload, or native bridge; its fixture backend denies every channel and the
action handlers deny tuning and recovery writes.

Method: `node src-tauri/tests/renderer-preview/result-capture.mjs --allow-headless-edge`.
The driver stages the bundle in its own unique temporary directory, starts
only headless Edge with `--disable-gpu`, a unique temporary profile and an
ephemeral CDP port, and serves the staged files on ephemeral loopback. It
closes its own CDP connection, Edge child and server and removes its temporary
staging/profile. It refuses to overwrite an existing evidence directory.
`manifest.json` records hashes, dimensions and DOM checks.

## Views and feedback

- `undervolt-normal-900.png`: 900×720 normal Undervolt; the tested button has
  focus. Before-test, tested and safer-step values are synthetic.
- `recovery-unverified-900.png`: 900×720 failed deferred recovery; the full
  unverified/journal-retention copy and explicit exit are shown.
- `undervolt-narrow-360.png`: 360×800 normal Undervolt. The captured panel
  is 340 px wide with no measured horizontal overflow; actions stack. On visual
  inspection all four headings and both value rows remain visible, though the
  small narrow-screen values warrant human legibility review.
- `busy-900.png`: 900×720 simulated applying state; `aria-busy=true`.

These images do not verify native-host state, real recovery, device writes,
screen-reader behavior or actual hardware rendering. No claim is made that
retaining the journal makes subsequent boot recovery safe.
