# Sharing boot apply diagnostics

After running a build containing this feature, open File Explorer and enter
`%APPDATA%\ArcPower\BootApplyDiagnostics.json`. Copy that one file and
attach it to the support conversation. Inspect it before sharing if desired.
It is a bounded, best-effort record of the **latest captured native boot
coordinator run**, not a continuously appended history.

For a non-technical collection procedure for a boot apply that left the GPU
voltage offset at 0 mV (what to attach and which five questions to answer), see
`docs/manual-verification/boot-voltage-offset.md`.

The file includes the application version, build kind, the boot-apply owner,
Unix timestamps in milliseconds, coordinator phases, intent when observed,
target readiness, entry statuses and allowlisted per-control error codes,
stages and `stateMayHaveChanged` where provided by the existing apply result. Null means
not reported or not on the allowlist, not false. It omits profile names and
IDs, settings values other than the voltage offset documented below, device
identity, paths, usernames, free-form errors, and credentials. Registration is
`not-observed`: diagnostic capture does not query Windows startup registration.
No extra GPU reads or writes are made.

`disabled` and `no-active-entries` are skips; `not-run` means this process
owns no boot apply at all (see `owner` below); `completed`, `partial`,
`failed`, `preflight-blocked`, `store-failure` and `inventory-failure`
have distinct meanings. A nonterminal `starting` or `applying` may mean
the process was interrupted, is still running, or a later diagnostic write
failed. It does **not** prove whether a setter ran. Entry indices are anonymous
and correspond only to that run. Older events can be dropped; the counter
records this. For an execution failure without a reply, state may have changed
even if no individual control could be reported. Schema versions 2 and 3 keep
the latest observed outcome for each anonymous entry-index/control pair in
`controlSummaries`, independently of the transient event ring. It retains up
to 128 pairs; `controlSummariesTruncated` counts further observations for
pairs that could not be added, not necessarily distinct pairs. Updates to
already-retained pairs still replace their summaries. Truncation means later
entries may be absent. Only known fixed producer codes are emitted; unknown
codes and free-form messages are not included.

Schema version 3 adds Sysman voltage failure detail to the summary. For a
failed Sysman voltage control, the entry gains `sysmanStage` - exactly one of
the fixed literals `read-before`, `scale`, `target`, `frequency`,
`set-mode`, `set-frequency-target`, `set-voltage-target`, `read-after` or
`verify` - and `sysmanContext`, an object of ten numeric readings: `scale`,
`requestedOffsetV`, `offsetV`, `targetV`, `targetNative`, `offsetNative`,
`frequencyTargetMhz`, `baselineTargetNative`, `baselineOffsetNative` and
`baselineFrequencyMhz`. Unavailable or genuinely unknown values are `null`, not
absent; a string is never stored. `scale` is the native units per volt the write
used: `1000` means the driver reports millivolt-style integers and `1` means
volts. `target` and `frequency` name the two pre-write derivation failures - no
usable voltage target, no usable core-frequency target - so both occur before any
setter and carry no `stateMayHaveChanged`. `sysmanContext` is always the
pre-write/derived state the apply held when it failed; for a `verify` failure the
top-level `targetV` and `offsetV` are the post-write read-back that failed
verification, while the context still describes the request. The two fields are
present only on a failed voltage summary (and at most the eight most recent
contexts are kept). Every value is captured from reads the apply already
performs - the diagnostics layer adds no extra GPU read or write. The precise
failure site is also mapped into the existing coarse `stage` field (`read`,
`preflight`, `write`, `readback` or `verify`), which previously stayed null for
Sysman failures; `target` and `frequency` map to `preflight`. The voltage offset
value is included deliberately: it is the subject of this report and is not
identifying. Profile names and IDs, settings payloads, paths and usernames
remain excluded. The file location is unchanged:
`%APPDATA%\ArcPower\BootApplyDiagnostics.json`.

Every write is bounded at 65,536 bytes. When the composed document would
exceed that - 128 summary pairs, a full event ring and eight contexts at their
caps can do it - the writer evicts the oldest observations instead of refusing
the write, in this order: the oldest `sysmanContext` objects (the newest is
always kept because it belongs to the failure being recorded), then the oldest
events, then the oldest summary pairs. The newest summary is never evicted, and
its `ok`, `errorCode`, `stage`, `stateMayHaveChanged`, `sysmanStage` and
`sysmanContext` are never rewritten. A trimmed file sets the top-level
`truncated` field to `true`; `false` means nothing was dropped. Before this
field existed the write was dropped instead, which left the previous, smaller
snapshot in place exactly when the largest failure detail arrived.

`owner` names the process that performs the boot apply: `native` for the
elevated host, or `none` when this packaged process is not elevated and
therefore performs no apply at all. `ownerReason` carries the fixed token for
that case (`unelevated`); it is null otherwise. A packaged, unelevated run is
the only writer of `owner: "none"`, and the Profiles card's start-at-boot copy
derives from the same predicate (`bootApply.owner === "native"`), so the file
and the card cannot disagree about whether this launch can apply. A process
that owns no apply also reports `status: "not-run"` and records one
`boot-apply-skipped` event with the same reason, so a no-op run can never be mistaken for an interrupted
coordinator or for missing evidence.

The witness is initialized when a non-mock packaged host enters broker startup,
not at Windows logon itself. An absent file does **not** prove the app was not
launched: the process might never have reached this point, used another
account, or failed to create the file. Conversely, an existing file may be from
an earlier launch; compare its timestamp with the reboot. An unelevated
packaged run replaces an older record with its own honest `not-run` entry
instead of leaving stale evidence in place. A concurrent host cannot overwrite
the current writer's record; its own run may therefore be absent. The lock
sidecar is internal and need not be shared. Diagnostic writes run on a
separate worker with a bounded, non-waiting queue: slow or failed storage,
queue saturation, or process exit can lose observations, including the final
result. The last successfully replaced file can remain stale; none of these
failures stops the apply coordinator.

## Verifying the boot-path voltage payload locally

`test/apply-volt-payload-parity.test.js` is kept locally (the repository
git-ignores `test/`) and is therefore not shipped. It runs the JavaScript boot
path (`applyProfile`) and the manual `apply-settings` handler against fake
backends and asserts that both clamp one saved offset identically and reach
`sysmanPowerLimits.setVoltageOffset` with byte-equal arguments. Run it from the
repository root with `node --test test/apply-volt-payload-parity.test.js`. It
proves the two JavaScript callers agree; the packaged native boot apply runs
through `host_apply`/`services.rs`, which this test does not reach.
