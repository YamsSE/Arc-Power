# Should a profile apply reset the GPU to stock first?

Status: decided for 1.4.x (keep the reset, report the outcome honestly).
This note records the question, the three options and their consequences, the
recommendation, and the observation that would reverse it. It does not change
the apply transaction.

## The question

Reset-before-apply is NOT uniform across every apply path, and this note does
not claim it is:

- **Profiles page** (`src/renderer/pages/profiles.ts`) - resets first, when
  needed: it calls `resetToDefaults` only when the shared stock verdict says the
  target is not stock, verifies the post-reset state, and refuses to apply the
  profile unless that verification proves stock. A verified reset that carries
  policy notes (the app's device-limits row disagreeing with the driver's own
  default - not a failure) shows a "Policy note" info toast and proceeds.
- **JS boot apply** (`src/main/apply-on-boot.js` `applyProfile`) - resets
  first through `resetProfileToStock` for the window-path boot apply, the
  logon `--boot-apply` mode and the tray "Apply active profile" that share this
  flow. It reads the adapter, skips the reset when the adapter already reads
  stock, otherwise calls `resetToDefaults`, reads again, restores a
  controllable fan to auto once, and refuses to apply the profile unless the
  shared verdict proves stock.
- **Native host apply** (`src-tauri/src/backend/host_apply.rs`) - does NOT
  call `restore_stock` (`tuning_recovery.rs`) before applying a saved profile.
  The native elevated path applies the saved controls over the current state.

The rest of this note is about the reset the shared JS flow performs.

The failure behind work item A: the apply starts from stock, and the
negative-voltage path additionally clears the IGCL voltage offset to 0 mV
before the Sysman write. The Sysman write then fails partway (the OC mode can be
enabled and `set-voltage-target` refused), and the apply correctly refuses.
Because the offset was already cleared, the adapter stays at stock voltage
instead of the profile's undervolt. P3 made that state honest: when a
post-rollback read proves the offset clear, the toast and the boot balloon say
"Voltage offset is currently 0 mV (stock); the profile's -X mV was not
restored." When the rollback cannot be verified, or a pre-write stage fails
with no provable zero baseline, they say only that the offset "may now be
0 mV" - the app does not assert a value it cannot prove - but the
transaction still loses the previous offset before the write is attempted.

## Options and consequences

### A. Keep the reset and report the outcome honestly (current, 1.4.x)

- The reset stays the one place that guarantees a profile starts from a known
  state, so a surviving offset can never silently corrupt a saved VF curve or
  stack under a new undervolt.
- A mid-transaction failure still loses the previous offset, but the user is
  told the state the app can prove, the failure names its stage, and no
  automatic retry touches the driver again.
- Cost: no transaction change. The honest copy ships with 1.4.x.

### B. Stage the reset: clear only the controls the profile overwrites

- The reset would become a per-control plan instead of one all-or-nothing
  `resetToDefaults`. `profile_vf_bracket` (`services.rs:1187`) is the existing
  precedent: the VF bracket owns both offset writes, so the scalar pass removes
  `gpuFreqOffsetMhz` and `gpuVoltOffsetV` and only the owning composite writes
  them.
- `resetToDefaults` is a single IGCL reset; there is no per-control reset
  primitive, and the Sysman offset has no staged clear independent of the OC
  mode. Staging therefore means writing each stale control to its stock value
  through its normal setter before the profile pass - a new transaction with its
  own failure modes, since a partially staged reset is itself a partial state -
  while preserving the VF-curve ordering the bracket exists for.
- Staging reduces the blast radius but does not remove this failure for the
  voltage control: clearing the stale offset is exactly the step that leaves
  0 mV when the following write fails.

### C. Drop the reset

- The profile would apply over whatever the adapter currently runs. A saved VF
  curve can conflict with a surviving offset, a stale undervolt can stack under
  the new one, and a profile stops meaning "this exact state" and starts meaning
  "merge these values into the current state".
- The boot apply would inherit an unknown state from the previous session, which
  is the opposite of what a start-at-logon profile is for.

## Recommendation

Keep the reset for 1.4.x. It is already released; it is the only option that
reduces harm without changing a transaction; and the harm this work item is
about - a lost offset after a failed write - is now reported honestly instead of
hidden. B is the candidate for a later release, where a transaction change can
be tested against hardware. C is not recommended.

## Unresolved: does a reset clear a held GPU lock?

Two sources disagree and neither is hardware truth for every driver:

- M22 (the app's current position, `src/shared/apply-copy.js`): there is no
  in-session unlock on driver 8974 - a held GPU lock is not cleared by
  `ctlOverclockResetToDefault`, and writing `gpuLock {0,0}` min-pins the card
  instead of unlocking it. The only honest guidance is a reboot.
- The 1.3.4 CHANGELOG entry (`CHANGELOG.md`) says the native reset "clears GPU
  locks and VF curves" and verifies every supported control.

Both can be true on different driver versions: whether the reset clears a held
lock is DRIVER-DEPENDENT. This tree has no fresh hardware capture that settles
it, so the question stays UNRESOLVED. The rules until it is settled: never
claim an unlock was proven, never write `gpuLock {0,0}`, and keep M22's reboot
guidance.

## Evidence that would reverse this

- A capture where `sysmanStage: "set-mode"` succeeds and
  `sysmanStage: "set-voltage-target"` fails, **and** the same profile's voltage
  write succeeds on the same machine when no reset precedes it. That isolates
  the reset as the cause rather than the driver refusing the value.
- Reports where an already-stock device never fails, while the same device fails
  after the reset. That says the reset itself puts the driver in the failing
  state.
- A machine where the reset fails to verify often enough that the profile is
  never attempted; the reset then costs more than it prevents.

Until one of those is captured, the honest copy plus the diagnostics captured in
`BootApplyDiagnostics.json` (`sysmanStage`, `sysmanContext`) is the evidence
path.
