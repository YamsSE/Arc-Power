# ADR 0001: Host-owned VRAM recovery authority and retest-only checkpoints

- Status: Accepted
- Date: 2026-12-20
- Related: [tuning safety model](../tuning-safety-model.md),
  [Tauri migration](../tauri-migration.md)

## Context

Auto Tuning can leave a tuned tuple on the card when a VRAM window fails or the
renderer dies. In-run fallback covers a live runner that can still step back,
but a crash or a WebView2 GPU-process fault leaves no trusted actor to decide
what was proved. The renderer cannot be that actor: it is the component that
may have just died, and it does not own the GPU writes.

Two recoveries are in scope:

- **in-run fallback** - the runner steps back to the last verified rung and
  revalidates a fresh combined window;
- **post-run retest** - the host re-applies ONE previously proved tuple and
  runs a new validation on it.

The second needs durable evidence across a process boundary, and that proof is
not established today: WHEA has no proven live watermark, and the other
evidence producers cannot prove that a cut-off event belongs to the window
under test. This record is therefore fail-closed.

## Decision

### 1. Host-owned same-window proof

Only the native host may author recovery evidence. A Stability window carries
host provenance, a host window id, the native classifier's outcome and verdict
class, coverage of every required axis, and artifact/workload/WHEA coverage. An
explicit driver default (`Some(0)`) stays distinct from an unsupported axis
(absent). A renderer-asserted window is refused. Checkpoint publication
requires the pre-window read, a qualifying identity-bound window and the
post-window read to agree, with no intervening write, device change, reset,
unknown mutation, timeout or competing operation.

### 2. Retest-only authority

Checkpoint authority may only authorize a retest of the SAME tuple that was
proved - never generic accepted-tuple recovery. The offer is bound to one
tuple and one device identity. A checkpoint is a historical restore candidate
across later accounted writes, never proof that the hardware is currently at
that tuple. Accepted-tuple recovery stays disabled until the host admission
asserts `mediationComplete`; production never asserts it, so recovery is
baseline-only.

### 3. Atomic sidecar, one-shot offer, pre-retest tuple

The proof lives in the host-owned `%APPDATA%\ArcPower\tuning-checkpoint.json`
sidecar, written by whole-document atomic replace with an exact schema version
and `deny_unknown_fields`. A corrupt, torn, future or mismatched document
grants no authority and is never overwritten. Any enabling slice must make the
retest offer one-shot - consuming it is a single atomic transition - and must
record the tuple under retest BEFORE the retest starts, so a crash cannot leave
an offer that outlives its evidence or a retest whose tuple is unknown. The
typed status contract and persistence primitives create no offer and start no
retest on their own.

#### Schema-2 persistence and downgrade restriction

The host checkpoint store can migrate an inspected, valid schema-1 document
to schema 2 before recording a retest intent. Schema 2 retains the checkpoint
fields and mediation state, carries the consumed offer and transaction evidence,
and remains schema 2 after settlement. Its bounded consumed-offer history is
never evicted to make room: when full, another retest is refused. Migration or
a transaction replacement returning an error is not admission; after an
uncertain replacement the host must re-read and reconcile the entire record.
The transaction includes journal/takeover recovery provenance as structured
data. Its validation does not establish that the recovery occurred or that its
target was verified; later host integration must obtain that proof from the
settled recovery, bind it and the candidate to the offer and revision, and
revalidate them under retained ownership at click. Boot reconciliation must
inspect retests on both journal branches and block conflicting recovery records
without guessing precedence. These persistence primitives alone do not enable
retest or prove a live window.

Schema-1 checkpoint code refuses schema 2, but that is **not a whole-host
downgrade fence**. The old host's journal recovery returns before checkpoint
inspection when no journal exists; its whole-device reset is issued before
the best-effort checkpoint notification, which ignores an unreadable record.
Do not run a schema-1 host against an application-data directory containing a
schema-2 checkpoint, even if its retest has settled. Use a schema-2-aware host
to reconcile it; do not delete or rewrite evidence to force a downgrade.
Running an old executable was not available for this verification. The frozen
schema-1 parser/write code was exercised against schema 2; source-order checks
establish the early-return and best-effort reset-notification facts above, not
the complete runtime behavior of an old executable. Production retest
admission remains gated.

Checkpoint instances in the same process share a serialization lock. The
store re-reads and compares the entire validated JSON record immediately
before replacement; an external change observed at that point is refused.
The application is single-instance, but no cross-process lock is assumed: an
uncooperative external replacement after that final comparison and before the
OS replacement cannot be excluded.

### 4. Gapless ownership transfer

Every GPU mutation takes a persisted write intent that advances the generation
BEFORE dispatch. A crash leaves the intent pending, so a later tuple can never
look untouched, and an unaccounted mutation is sticky. Every run holds a host
lease `{runId, generation}`; revocation bumps the generation so the old value
can never match again. A takeover revokes first, finishes the unresponsive run,
persists its intent, takes the single recovery admission, drains admitted
writes, restores and verifies EVERY axis, and clears only after the restore is
verified and durably recorded. Ownership is never released between proving a
tuple and starting the retest: there is no window in which another writer
could claim the card.

### 5. Fail-closed boot reconciliation

An unresolved takeover record refuses journal writes and recovery at boot. An
unreadable journal blocks recovery instead of being treated as absent. A
failed or partial restore stays visible and blocking. Boot reconciliation
never guesses an order between conflicting recovery records: a record is
consumed only when it is the exact record inspected, and a replaced record is
left for its owner.

## Feasibility

Live-window checkpoint proof is NOT established. WHEA exposes no proven live
watermark, and the other producers cannot prove cut-off attribution, so a
window cannot be tied to the tuple that was live when an event landed. The
typed retest contract ships fail-closed: production always reports
`unavailable/not_supported`, no retest CTA is rendered, and the legacy
notice-derived retest is disabled.

## Rejected alternatives

- **Renderer-authored proof** - the renderer may be the failed component and
  does not own the writes; it cannot be the evidence source.
- **Duplicate validation window** - re-running validation does not attribute
  the original window's evidence to the tuple under test; it proves a new
  window and re-exposes the card to the unproven tuple.
- **Generic accepted-tuple recovery** - restoring any previously accepted
  tuple would bypass the same-window proof and the retest binding.
- **Releasing the flight before start** - a gap between proof and retest lets
  another writer claim the card; ownership transfers gaplessly into the
  retest's own admission instead.
- **Post-hoc mutation markers** - recording a write after dispatch cannot
  distinguish an accounted write from a crash; the intent is persisted first.
- **Guessing an order for conflicting recovery records** - a wrong order can
  consume another owner's evidence; conflicting records fail closed.

## Consequences

- The retest CTA may remain unavailable indefinitely. That is accepted:
  fail-closed is preferable to a retest that cannot prove which tuple it
  validated.
- In-run fallback remains the only automatic recovery that continues
  tuning; the journal/takeover paths restore a safe tuple, and the manual
  Reset / Deactivate & Revert path remains the explicit exit.
- Enabling retest later requires a host-attributable cut-off proof plus the
  one-shot offer, pre-retest tuple and admission work above; the typed contract
  can stay unchanged.
- No live-hardware proof has been performed for these paths; a live run
  remains an approval gate.
