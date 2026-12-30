# A-series apply hardening (Phase A: JS/renderer)

Status: Phase A (T1-T5) implemented in the JS/renderer surfaces. The native
A380 safety work now lives in `docs/tuning-safety-model.md`; the private
identity and Sysman diagnostic seams remain mock/fake-only and uninvoked. The
JS A380 Advanced power gate mirrors the native 75 W guarded V1 policy ceiling
(see R5 and C5).

Evidence class: **mock/fixture only**. Phase A ran no live Sysman/IGCL probe,
performed no voltage write and no fan capability probe; every result below
comes from `node --test` with mock backends and fixtures. The Phase A results
are not a hardware capability claim; the A380 75 W guarded V1 ceiling is
separately user-confirmed live (reported 2026-12-30, see C7).

## Policies

### R2 - one shared "stock" verdict

`src/shared/reset-verdict.js` exports `resetStockVerdict(state, caps)`:
`{ stock, failures, policyNotes, lockHeld }`. It is the single classifier for
the broker's reset verification (`src/main/ipc-core.js`) and the Profiles page
(through `tuningStateIsStock` in `src/renderer/pure/settings.ts`). The legacy
Electron boot/tray apply that also used it was removed in the Electron-free
1.4.2 tree.

- A supported control that is non-finite or outside the driver's live
  `[min, max]` is a failure. A key absent from the state was never read and is
  skipped; a PRESENT null/undefined value is an unreadable read-back and fails.
- A value that differs from its policy default is a failure, except for the
  policy controls `powerLimitW`/`tempLimitC`: when the live value equals the
  RAW driver default (`caps.driverRanges[key].default`, the native DriverStore
  witness), it is a POLICY NOTE instead - the app's device-limits row disagrees
  with the driver, the driver itself is at its own default.
- Without a raw driver default there is no way to separate the two, so the
  mismatch STAYS a failure naming both numbers. No silent acceptance.
- A held `gpuLock`, a controllable fan that is not `auto`, or a supported VF
  control whose live curve is missing or different are failures. The VF rule
  now covers every device with `caps.controls.vfCurve === true` (length and
  frequencies for every card; the mV-spacing comparison stays Battlemage-only).
- `stock` is true exactly when `failures` is empty; policy notes never make it
  false.

### R3 - the voltage preflight cannot unwind a whole apply

In `src/main/apply-routing.js`:

- Zero request: the IGCL clear runs first. If it left uncertain state, the
  Sysman clear is SKIPPED with `dependency-failed` instead of writing over it.
  A Sysman failure after a successful IGCL clear reports
  `stateMayHaveChanged: true` and keeps the "cleared first; driver state may
  have changed" wording.
- Positive and negative requests stay per-control. A thrown Sysman read or
  clear becomes one per-control failure with its own error code and
  uncertainty wording; it never unwinds the rest of the apply.
- A negative request the Alchemist apply-path floor reduces is a SUCCESS with
  a note: `requested -0.600 V, applied -0.200 V (the Alchemist apply-path
  floor)`. The floor itself is unchanged.

### R5 - named A-series ceiling messages

`ocModeRefusal` in `src/main/apply-routing.js` names the card, the saved value
and the resolved cap for an A-series LISTED card in Advanced mode, e.g.
`Arc A380: the profile's power limit is 120 W, above the 75 W Advanced cap for
this card. Lower the saved value to 75 W or below, then apply again. Nothing
was changed.` Temperature uses the same template. For every listed A-series
card except the A380 Advanced power ceiling, the cap is the device-limits row
value, never a hardcoded number. The A380 device-limit row is 66 W stock /
225 W Advanced in both the renderer (`src/renderer/pure/device-limits.ts`) and
the native table (`src-tauri/src/backend/device_limits.rs`); the A380 Advanced
power cap itself is the guarded V1 exception ceiling
(`A380_V1_POWER_POLICY_MAX_W = 75.0` in `src-tauri/src/backend/apply_gates.rs`),
finalized through the raw V2 power witness: `a380_v1_power_ceiling` is defined
in `src-tauri/src/backend/apply_gates.rs` (~97-107; the largest raw min/step
grid point at or below 75 W) and called from
`src-tauri/src/backend/gpu_capabilities.rs` (`finalize_ranges_with_witness`,
~461). The JS gate mirrors that
policy ceiling: `deviceGateThresholds` and `extendedRangesFor` derive the
A380 Advanced power cap from the finalized/witness range grid bounded by
`A380_V1_POWER_POLICY_MAX_W = 75`, falling back to 75 W when no valid grid is
available, never taking the 225 W row. Controls, the `out-of-range`
per-control code and the capability-ceiling flags are unchanged;
non-A-series/unlisted cards keep `OC_CEILING_REFUSAL_MSG`.

### R6 - documentation matches the code

This note and the corrected reset-coverage section in
`docs/profile-reset-before-apply.md` (the native host apply does not call
`restore_stock`; the M22 vs 1.3.4-CHANGELOG lock claim is recorded as
driver-dependent and unresolved). The A380 ceiling statements here match the
merged code: the device-limit row is 66 W stock / 225 W Advanced in both
`src/renderer/pure/device-limits.ts` and
`src-tauri/src/backend/device_limits.rs`, while the 75 W Advanced power
ceiling is owned by the guarded V1 policy (`A380_V1_POWER_POLICY_MAX_W = 75.0`
and `a380_v1_power_ceiling`, defined in
`src-tauri/src/backend/apply_gates.rs`) and finalized through the raw V2
witness by `finalize_ranges_with_witness` in
`src-tauri/src/backend/gpu_capabilities.rs` (~461); the JS gate in
`src/main/apply-routing.js` mirrors it (see `docs/tuning-safety-model.md`,
A380 guarded V1 power exception).

## Contradictions

### C2 - voltage floor layering (-200 mV apply path vs -0.500/-0.800 product floors)

Three layers disagree by design:

1. the device-limits product rows: A-series `-0.200 V` in both modes
   (`ALCHEMIST_VOLT_FLOOR_V`), but the DEFAULT row is `-0.500 V` stock /
   `-0.800 V` advanced (Battlemage);
2. `executeApply`'s effective clamp, which forces `gpuVoltOffsetV.min =
   -0.200 V` for V-unit devices before any write;
3. `applySettingsRouted`, which independently reduces a negative request to
   `-0.200 V` (`ALCHEMIST_NEGATIVE_VOLT_OFFSET_MIN_V`).

An A-series card whose PCI id is not in the table can be OFFERED the default
`-0.500/-0.800` row in the UI (the name-based safety net only fires when the
device name identifies it), while the apply path always clamps to `-0.200 V`.
Phase A does not change any floor; it makes the reduction visible with the
"requested/applied (the Alchemist apply-path floor)" note instead of a silent
cap. The historical `-1000 mV` probe must never be repeated.

### C5 - the device rows are app policy, not hardware truth

The `DeviceLimits` rows (A380 66 W stock / 225 W Advanced, A750 270 W, A770
375 W, the 90/115 C temperature shapes) are documented or app-verified POLICY
numbers. They cap what the UI offers and what the gates accept; they are not
driver-reported capabilities and must never be presented as measured hardware
ceilings. The A380 row itself notes the driver-reported max may be lower
(~55 W) and the row overrides it. The A380 Advanced 75 W ceiling is not a
device-limit row: it is the guarded V1 exception policy
(`A380_V1_POWER_POLICY_MAX_W = 75.0` in
`src-tauri/src/backend/apply_gates.rs`, finalized through the raw V2 witness
in `src-tauri/src/backend/gpu_capabilities.rs`), mirrored by the JS gate in
`src/main/apply-routing.js`. The driver props and the runtime remain the
authority; a refusal names the app's resolved cap (the row for other listed
cards, the 75 W policy ceiling for the A380 Advanced power limit) - not the
card's physical limit.

### C6 - the 90 C row vs the 115 C clamp

The A-series temperature rows are 90 C (the A380 row in BOTH shapes, the A750/A770 stock rows), while the driver/KMD class clamps at 115 C
(`docs/igcl-integration.md` 8c: 125 -> 115 KMD clamp; 100/110 persist). The
A380 Advanced row deliberately stays 90 C - there is no evidence for a higher
A380 KMD ceiling - and the 115 C extended path exists for the A770/A750.
The native path keeps the A380 row at 90 C in both shapes; Phase A changes
no ceiling.

### C7 - evidence class: mock-only JS proof is not a hardware claim

Every Phase A result is mock/fixture evidence: the classifier, the per-control
voltage results, the named refusals and the copy are proven in JS tests, not on
a card. A green test means the logic and wording are consistent; it does not
mean any A-series GPU accepts a value, exposes a range, or survives a voltage.
Hardware capability claims still require an approved live probe - never a mock.
Separately, the A380 owner reports the 75 W Advanced guarded V1 ceiling works
on live A380 hardware (user-confirmed 2026-12-30); no probe log, range dump or
read-back detail is recorded here, and Phase A evidence above stays mock-only.

## What did not change

- No hardware ceiling (power, temperature, voltage) changed.
- No live GPU access, voltage write or fan capability probe was added.
- Reset proofs are not weakened: a held lock, a differing VF curve and a
  failed voltage clear remain hard failures. Policy notes are limited to
  power/temperature defaults and never turn a failure into a pass.
- `gpuLock {0,0}` is never written; reboot remains the only honest unlock
  guidance.
