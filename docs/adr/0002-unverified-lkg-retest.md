# ADR 0002: Explicitly requested UNVERIFIED-LKG retest

- Status: Accepted
- Date: 2026-12-20
- Supersedes: [ADR 0001](0001-vram-recovery-authority.md) **for the
  recovered-settings retest feature only**. ADR 0001 stays the record for
  checkpoint authority, takeover and same-window recovery.
- Related: [tuning safety model](../tuning-safety-model.md),
  [Tauri migration](../tauri-migration.md)

## Context

ADR 0001 left the retest CTA unavailable because live-window checkpoint proof
was not established. That conclusion answers a different question from the one
this feature asks. Three authorities must stay separate:

1. **Explicitly requested UNVERIFIED-LKG retest.** The user asks the host to
   re-apply ONE previously proved tuple and run a FRESH validation window on
   it. The candidate is historical: nothing claims the original window was
   live, and nothing claims the candidate matches the card right now. The
   fresh window is the evidence.
2. **Checkpoint same-window proof.** Binding a Stability window to the tuple
   that was actually live when it ran. This is still NOT established: WHEA has
   no proven live watermark and the other producers cannot prove cut-off
   attribution.
3. **Generic accepted-tuple recovery.** Restoring any accepted tuple without a
   retest binding. This stays disabled because the host never asserts
   `mediationComplete`.

The retest may proceed without (2) precisely because it does not reuse the old
window, and it is not (3) because the offer is bound to one tuple, one device
and one recovery evidence record.

## Decision

### Scope and authority

The main renderer may request a retest with `{offerId, revision}` only. Those
are opaque host-generated correlation values, never authorization credentials;
the request cannot name a device or a tuple. The host derives the candidate,
device, gates and offer from its own durable checkpoint, re-resolves the device
key against the current inventory, and compares the live capability
fingerprint, fan mode (`auto` only), recorded versus live VRAM and LKG
validity before offering anything. One action is rendered for an `available`
offer; every other state renders text with no action.

### Schema 2 and the downgrade restriction

Retest evidence lives in the host-owned `%APPDATA%\ArcPower\tuning-checkpoint.json`
sidecar as schema 2, written by whole-document atomic replace with
`deny_unknown_fields`. Schema 2 retains the schema-1 checkpoint fields and adds
the consumed-offer history and at most one transaction. Migration happens only
for an inspected, valid schema-1 document; a failed or uncertain replacement
authorizes nothing.

A schema-1 host refuses schema 2, but that is **not a whole-host downgrade
fence**: the old host's journal recovery can return before checkpoint
inspection, and its whole-device reset notification is best effort. Do not run
a schema-1 host against an application-data directory containing a schema-2
checkpoint, even a settled one. Reconcile with a schema-2-aware host; never
delete or rewrite evidence to force a downgrade.

### Gapless retained flight and pre-tuple rollback

Retest ownership is one flight, held continuously from admission through
settlement. The host closes writer admission BEFORE taking the flight, drains
admitted writes, and records the pre-retest tuple durably in the same atomic
replacement that consumes the offer. There is no window between proving a
tuple and starting the retest in which another writer could claim the card.

The candidate is applied inline under the held gates and proved by an
independent per-axis read-back. VRAM is observed but never written: a candidate
that would change it is refused. If the apply, read-back or window start fails,
the finalizer restores the captured pre-tuple through the same gates, verifies
every axis and settles the record. An unverified restore keeps the run, lease
and flight installed and tuning blocked; it is never reported as success. No
retest resumes automatically after a process restart.

### The committed-success boundary

Success is claimed only after the committed marker is persisted AND verified
by an exact-record read. Until then the record is a pending transaction. After
commit, cleanup may clear the record but may never turn a committed retest into
a restore. A reload maps the same durable phase to the same status: success is
never inferred from the window alone.

### Both boot branches

Boot reconciliation inspects the retest record together with the journal and
takeover evidence BEFORE IPC exposure and before any profile apply, in both
the native boot-apply-owner branch and the non-owner branch.

- Uncommitted, readable, identity-matched record: restore the recorded
  pre-tuple, verify every affected axis, persist the verified settlement and
  clear only the exact inspected record after verifying the settlement write.
  Repeated boots are idempotent.
- Committed success: no rollback to the pre-tuple; clear only the exact record
  after bookkeeping.
- Conflict, corrupt/future schema, device mismatch, ambiguous durability or a
  partial restore: preserve both records and block tuning and profile apply
  with a recovery-required state. Precedence is never guessed.
- The non-owner branch participates under its held boot gate, or keeps that
  gate and stays blocked; it never skips an unresolved record.

### Mediation stays unasserted

This feature does not assert `mediationComplete` and does not enable generic
accepted-tuple recovery. Every GPU mutation still goes through the write-intent
ledger and the single recovery admission.

## Consequences

- The requested retest has a host-owned offer, a one-shot start, a durable
  phase, a verified commit/restore boundary and boot reconciliation.
- Same-window proof remains open; a future slice may establish it, but this
  retest does not depend on it.
- No live-hardware retest has been performed. A live run remains an approval
  gate, and the mock WebView2 suite proves UI/bridge behavior only.
