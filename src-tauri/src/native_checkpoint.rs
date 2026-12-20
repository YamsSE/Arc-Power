//! Host wiring for the tuning checkpoint authority and runner takeover
//! (VRAM recovery P3).
//!
//! The pure decisions live in `backend::tuning_checkpoint` and
//! `backend::tuning_takeover`; this module binds them to the running host:
//! the native tuple read/write, the durable takeover sequence and the
//! mediation ticket an apply takes before it dispatches.
//!
//! Rules kept here, not in the pure modules:
//! - a takeover records its intent durably BEFORE it takes any gate;
//! - it drains already-admitted writes with a bounded wait, and a timeout
//!   keeps the record blocking (an unknown hardware write is never cancelled
//!   and never raced with a competing restore);
//! - recovery state is cleared only after the restore was verified axis by
//!   axis AND its durable transition succeeded;
//! - a baseline restore is never called a driver-default reset.

use arc_power_tauri::backend::{
    services,
    tuning_checkpoint::{
        Axis, AxisRead, BeginWriteRequest, CheckpointBinding, CheckpointIdentity, JournalRef,
        RawTuple, TuningCheckpointStore, WriteIntent, WriteOutcome,
    },
    tuning_takeover::{
        select_recovery_target, DrainOutcome, DrainReport, RunnerLease, RunnerLeases,
        TakeoverReason, TakeoverRecord, TakeoverRecoveryReport, TupleIo,
        WriteAdmissions,
    },
    tuning_recovery::{HeldWriteGates, RecoveryHardware, RecoveryTarget},
    vf_curve::VfCurvePoint,
    wire,
};
use serde_json::{Map, Value};
use std::collections::BTreeSet;

/// The settings keys one raw tuple writes. They are the same canonical keys
/// the journal restore and the renderer apply already use, so a restore is an
/// ordinary apply, not a second interpretation of the card.
pub fn axis_settings(tuple: &RawTuple) -> Map<String, Value> {
    let mut settings = Map::new();
    for axis in &tuple.retained_axes {
        match axis {
            Axis::Power => if let Some(value) = tuple.power_limit_raw { settings.insert("powerLimitW".into(), Value::from(value)); },
            Axis::Core => if let Some(value) = tuple.core_offset_mhz { settings.insert("gpuFreqOffsetMhz".into(), Value::from(value)); },
            Axis::Voltage => if let Some(value) = tuple.volt_offset_raw { settings.insert("gpuVoltOffsetV".into(), Value::from(value)); },
            Axis::Vram => if let Some(value) = tuple.vram_freq_raw { settings.insert("vramFreqOffsetGts".into(), Value::from(value)); },
            Axis::Vf => if let Some(curve) = &tuple.vf_curve { settings.insert("vfCurve".into(), serde_json::to_value(curve).unwrap_or(Value::Null)); },
        }
    }
    settings
}

/// Project one RAW driver state read into the complete tuple. An axis is
/// retained only when the driver actually reports a value; a null is absent
/// (unsupported or unreadable) and is never invented as zero. A state that
/// retains no axis fails `RawTuple::validate`, so an all-null read refuses the
/// capture instead of recording an empty baseline.
pub fn tuple_from_state(state: &Value) -> RawTuple {
    let scalar = |key: &str| state.get(key).and_then(Value::as_f64).filter(|value| value.is_finite());
    let curve: Option<Vec<VfCurvePoint>> = state.get("vfCurve").and_then(|value| serde_json::from_value(value.clone()).ok())
        .filter(|curve: &Vec<VfCurvePoint>| !curve.is_empty());
    let mut tuple = RawTuple {
        power_limit_raw: scalar("powerLimitW"),
        core_offset_mhz: scalar("gpuFreqOffsetMhz"),
        volt_offset_raw: scalar("gpuVoltOffsetV"),
        vram_freq_raw: scalar("vramFreqOffsetGts"),
        vf_curve: curve,
        retained_axes: BTreeSet::new(),
    };
    for axis in Axis::ALL {
        if tuple.has_value(axis) { tuple.retained_axes.insert(axis); }
    }
    tuple
}

/// One axis of a RAW driver state read.
pub fn axis_read_from_state(state: &Value, axis: Axis) -> AxisRead {
    match axis {
        Axis::Vf => AxisRead::curve(state.get("vfCurve").and_then(|value| serde_json::from_value(value.clone()).ok())),
        Axis::Power => AxisRead::scalar(axis, state.get("powerLimitW").and_then(Value::as_f64)),
        Axis::Core => AxisRead::scalar(axis, state.get("gpuFreqOffsetMhz").and_then(Value::as_f64)),
        Axis::Voltage => AxisRead::scalar(axis, state.get("gpuVoltOffsetV").and_then(Value::as_f64)),
        Axis::Vram => AxisRead::scalar(axis, state.get("vramFreqOffsetGts").and_then(Value::as_f64)),
    }
}

/// The host complete-tuple reader for pre-sweep capture.
pub struct NativeTupleReader<'a> {
    pub broker: &'a std::sync::Arc<crate::Broker>,
    pub physical_target: Value,
}

impl arc_power_tauri::backend::tuning_checkpoint::TupleReader for NativeTupleReader<'_> {
    fn read_complete_tuple(&mut self) -> Result<RawTuple, String> {
        let _ = self.broker;
        let state = services::recovery_state_for_target(&self.physical_target)?;
        Ok(tuple_from_state(&state))
    }
}

/// A reader that yields one already-read tuple. It keeps the durable
/// pre-tuple and the retest provenance outcome tied to the same hardware read.
struct OnceTupleReader(Option<RawTuple>);

impl arc_power_tauri::backend::tuning_checkpoint::TupleReader for OnceTupleReader {
    fn read_complete_tuple(&mut self) -> Result<RawTuple, String> {
        self.0.take().ok_or_else(|| "the pre-retest tuple was already read".into())
    }
}

/// Run one takeover body under the documented recovery lock order WITHOUT
/// the apply worker: while a takeover owns the run the worker refuses writes,
/// so the restore must run inline under the gates the takeover holds.
///
/// The single recovery admission (`RecoveryFlight`) is the caller's and stays
/// outermost. This takes SAVE_QUEUE, one apply FIFO turn, the process apply
/// lock and the write fence - the established order - and drops them in
/// reverse order after the body returns.
pub fn with_takeover_gates<T>(
    broker: &std::sync::Arc<crate::Broker>,
    body: impl FnOnce(HeldWriteGates) -> Result<T, String>,
) -> Result<T, String> {
    use arc_power_tauri::backend::{apply_lock, settings_patch};
    settings_patch::with_save_queue(|| {
        // Drain immediately BEFORE the FIFO turn: waiting while holding the
        // turn would wait on queued jobs blocked by that same turn.
        if !crate::native_apply_wait_idle(std::time::Duration::from_secs(3)) {
            return Err("a GPU write did not finish draining; the takeover did not start".into());
        }
        let fifo = broker.apply_transactions.acquire_internal("tuning-takeover", None)?;
        let lock = apply_lock::acquire()?;
        let fence = crate::native_tuning_safety::acquire_write_fence()?;
        let result = body(HeldWriteGates::held_by_gate_owner());
        drop(fence);
        drop(lock);
        drop(fifo);
        result
    })
}

/// Resolve one LKG candidate against the live inventory and read the facts a
/// retest admission needs. The capability read is the probe-free one: a
/// reversible fan-table write is never part of an eligibility check.
fn retest_eligibility_for(broker: &std::sync::Arc<crate::Broker>,
    candidate: &arc_power_tauri::backend::tuning_checkpoint::TuningCheckpoint)
    -> Result<arc_power_tauri::backend::tuning_checkpoint::RetestEligibility, String> {
    use arc_power_tauri::backend::{gpu_devices, tuning_checkpoint::{CheckpointIdentity, RetestEligibility}};
    let inventory = gpu_devices::list_devices_merged();
    let rows = inventory.as_array().ok_or("the native GPU inventory is unavailable")?;
    let target = RecoveryTarget::resolve_in(rows, &candidate.identity.device_key)?;
    let physical = target.physical_target();
    let capabilities = services::recovery_capabilities_for_target(&physical, &broker.native_store)?;
    let identity = CheckpointIdentity::from_capabilities(target.device_key(), &capabilities)?;
    let state = services::recovery_state_for_target(&physical)?;
    Ok(RetestEligibility {
        device_match: identity.device_key == candidate.identity.device_key,
        cap_fingerprint_match: identity.capability_fingerprint == candidate.identity.capability_fingerprint,
        fan_mode: state.get("fanMode").and_then(Value::as_str).map(str::to_owned),
        recorded_vram: candidate.tuple.vram_freq_raw,
        live_vram: state.get("vramFreqOffsetGts").and_then(Value::as_f64)
            .filter(|value| value.is_finite()),
        lkg_valid: candidate.tuple.validate().is_ok(),
    })
}

/// Status for both retest channels: durable gates plus the live facts, and the
/// host-owned one-shot offer. A consumed offer stays consumed, so the same
/// proven tuple is never retested twice by re-issuing an identical offer.
fn retest_status_with_live_gates(broker: &std::sync::Arc<crate::Broker>) -> Value {
    use arc_power_tauri::backend::tuning_checkpoint::{self, RecoverySettlement, RetestOfferGates};
    let store = broker.native_store.tuning_checkpoint();
    let checkpoint = store.read();
    let document = checkpoint.as_ref().ok().and_then(Option::as_ref);
    let mut gates = document.map(RetestOfferGates::from_checkpoint).unwrap_or_default();
    // Read from the live runtime: an unknown or absent runtime is not free.
    gates.flight_free = broker.stability.as_ref()
        .is_some_and(|stability| stability.retest_ownership_free());
    // Recovery evidence comes from the actual journal/takeover records, never
    // from the candidate itself.
    let settlement = match document {
        Some(document) => tuning_checkpoint::recovery_settlement(document,
            &boot_journal_evidence(broker.native_store.auto_oc_journal())),
        None => tuning_checkpoint::RecoverySettlement::Absent,
    };
    gates.recovery_settled_verified = matches!(settlement, RecoverySettlement::Verified { .. });
    if let Some(candidate) = document.and_then(|document| document.last_passing.as_ref()) {
        let no_transaction = document.is_some_and(|document|
            document.retest.as_ref().and_then(|journal| journal.transaction.as_ref()).is_none());
        if no_transaction {
            gates.candidate_eligible = retest_eligibility_for(broker, candidate)
                .map(|facts| tuning_checkpoint::retest_candidate_eligibility(&facts).is_ok())
                .unwrap_or(false);
        }
    }
    retest_status_from_store(&store, gates)
}

/// Durable status and offer issuance for one checkpoint store. Separate from
/// the live reads so a schema-1 document can be exercised on its own.
fn retest_status_from_store(store: &arc_power_tauri::backend::tuning_checkpoint::TuningCheckpointStore,
    gates: arc_power_tauri::backend::tuning_checkpoint::RetestOfferGates) -> Value {
    use arc_power_tauri::backend::tuning_checkpoint::{
        self, RetestOffer, CHECKPOINT_SCHEMA_VERSION,
    };
    let mut checkpoint = store.read();
    let document = checkpoint.as_ref().ok().and_then(Option::as_ref);
    // The offer is host-owned: the renderer never supplies it. A schema-1
    // document has no retest journal yet, so it is pending too - it must enter
    // migration and issuance, not report a missing offer forever.
    let pending = document.and_then(|document| {
        let candidate = document.last_passing.as_ref()?;
        if document.retest.as_ref().is_some_and(|journal|
            journal.transaction.is_some() || journal.offer.is_some()) {
            return None;
        }
        let offer_id = RetestOffer::id_for(candidate);
        Some(document.retest.as_ref().is_some_and(|journal|
            journal.consumed_offers.iter().any(|offer| offer.offer_id == offer_id)))
    });
    // A settled attempt's terminal outcome outranks "consumed": the offer id is
    // consumed by definition, but the user must still see what happened.
    let status = tuning_checkpoint::retest_offer_status(checkpoint.clone(), gates);
    if matches!(status["state"].as_str(), Some("committed" | "restored")) { return status; }
    if pending == Some(true) { return serde_json::json!({"state":"consumed"}); }
    if pending.is_some() && gates.all_proven() {
        if let Ok(inspected) = store.inspect_retest_document() {
            let inspected = if inspected.document.schema_version == CHECKPOINT_SCHEMA_VERSION {
                store.migrate_retest_schema(&inspected).unwrap_or(inspected)
            } else { inspected };
            if store.issue_retest_offer(&inspected, gates).is_ok() {
                // Report the record that now exists, not the pre-issue read.
                checkpoint = store.read();
            }
        }
    }
    tuning_checkpoint::retest_offer_status(checkpoint, gates)
}

/// Host seam for one boot retest reconciliation. The production implementation
/// binds the Broker; tests drive it with fakes so every branch is provable
/// without hardware.
pub trait BootRetestIo {
    fn evidence(&mut self) -> arc_power_tauri::backend::tuning_checkpoint::BootRetestEvidence;
    fn restore_pre_tuple(&mut self, pre: &arc_power_tauri::backend::tuning_checkpoint::RawTuple)
        -> Result<(), String>;
    fn settle_restore(&mut self) -> Result<(), String>;
    fn clear_exact(&mut self) -> Result<(), String>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BootRetestOutcome {
    Nothing,
    Restored,
    Cleared,
    Blocked(arc_power_tauri::backend::tuning_checkpoint::BootRetestBlock),
}

/// Run the boot decision over an injected host. Only an exact, readable record
/// is acted on; anything conflicting or unreadable is preserved and blocked.
pub fn run_boot_retest_reconciliation(io: &mut dyn BootRetestIo) -> Result<BootRetestOutcome, String> {
    use arc_power_tauri::backend::tuning_checkpoint::{boot_retest_action, BootRetestAction};
    let evidence = io.evidence();
    match boot_retest_action(&evidence) {
        BootRetestAction::Nothing => Ok(BootRetestOutcome::Nothing),
        BootRetestAction::Block(block) => Ok(BootRetestOutcome::Blocked(block)),
        BootRetestAction::ClearCommitted => {
            io.clear_exact()?;
            Ok(BootRetestOutcome::Cleared)
        }
        BootRetestAction::RestorePreTuple => {
            let pre = evidence.transaction
                .ok_or("the retest transaction disappeared before its restore")?.pre_tuple;
            io.restore_pre_tuple(&pre)?;
            io.settle_restore()?;
            Ok(BootRetestOutcome::Restored)
        }
    }
}

/// What the Auto-OC journal says beside a retest record at boot.
fn boot_journal_evidence(store: &arc_power_tauri::backend::auto_oc_journal::AutoOcJournalStore)
    -> arc_power_tauri::backend::tuning_checkpoint::BootJournalEvidence {
    use arc_power_tauri::backend::{
        auto_oc,
        auto_oc_journal::{inspect_pending, PendingJournal},
        tuning_checkpoint::BootJournalEvidence,
    };
    match inspect_pending(store) {
        PendingJournal::None => BootJournalEvidence::None,
        PendingJournal::Unreadable(_) => BootJournalEvidence::Unreadable,
        PendingJournal::Exact(journal) => {
            let run_id = Some(journal.run_id.clone());
            if auto_oc::journal_pending(&journal) {
                BootJournalEvidence::Pending { run_id }
            } else {
                BootJournalEvidence::Settled { run_id }
            }
        }
    }
}

/// Production boot reconciliation: identity-bound reads and the ordinary
/// retest gates, no new write path.
struct BrokerBootRetestIo<'a> {
    broker: &'a std::sync::Arc<crate::Broker>,
    inspected: Option<arc_power_tauri::backend::tuning_checkpoint::InspectedCheckpoint>,
    target: Option<RecoveryTarget>,
    restoring: Option<arc_power_tauri::backend::tuning_checkpoint::InspectedCheckpoint>,
}

impl BootRetestIo for BrokerBootRetestIo<'_> {
    fn evidence(&mut self) -> arc_power_tauri::backend::tuning_checkpoint::BootRetestEvidence {
        use arc_power_tauri::backend::tuning_checkpoint::{BootRetestEvidence, BootRetestTransaction};
        let checkpoint = self.broker.native_store.tuning_checkpoint();
        let journal = boot_journal_evidence(self.broker.native_store.auto_oc_journal());
        let unreadable = BootRetestEvidence {
            document_readable: false, transaction: None,
            journal: journal.clone(), takeover_blocks: false,
        };
        match checkpoint.read() {
            Ok(None) => return BootRetestEvidence {
                document_readable: true, transaction: None, journal, takeover_blocks: false },
            Ok(Some(_)) => {}
            Err(_) => return unreadable,
        }
        let inspected = match checkpoint.inspect_retest_document() {
            Ok(inspected) => inspected,
            Err(_) => return unreadable,
        };
        let takeover_blocks = inspected.document.takeover.as_ref()
            .is_some_and(|takeover| takeover.blocks_tuning());
        let transaction = match inspected.document.retest.as_ref()
            .and_then(|journal| journal.transaction.as_ref()) {
            Some(transaction) => {
                // The durable device key must still resolve to one adapter.
                let device_key = transaction.candidate.identity.device_key.clone();
                let resolved = RecoveryTarget::resolve(&device_key).ok();
                let device_match = resolved.as_ref().is_some_and(|target| target.device_key() == device_key);
                if device_match { self.target = resolved; }
                Some(BootRetestTransaction {
                    run_id: transaction.run_binding.run_id.clone(),
                    phase: transaction.phase,
                    restored_read: transaction.restored_read.is_some(),
                    pre_tuple: transaction.pre_tuple.clone(),
                    device_match,
                })
            }
            None => None,
        };
        self.inspected = Some(inspected);
        BootRetestEvidence { document_readable: true, transaction, journal, takeover_blocks }
    }

    fn restore_pre_tuple(&mut self, pre: &arc_power_tauri::backend::tuning_checkpoint::RawTuple)
        -> Result<(), String> {
        use arc_power_tauri::backend::tuning_checkpoint::RetestPhase;
        let inspected = self.inspected.clone().ok_or("no retest record was inspected")?;
        let store = self.broker.native_store.tuning_checkpoint();
        let current = store.inspect_retest_document()?;
        if current.document != inspected.document {
            return Err("the retest record changed; reconciliation required".into());
        }
        let phase = current.document.retest.as_ref().and_then(|journal| journal.transaction.as_ref())
            .map(|transaction| transaction.phase).ok_or("no retest transaction")?;
        let restoring = if phase == RetestPhase::Restoring {
            current
        } else {
            store.transition_retest(&current, RetestPhase::Restoring)?
        };
        let target = self.target.clone().ok_or("the retest adapter is unavailable")?;
        let broker = self.broker;
        with_retest_gates(broker, |held| {
            let mut io = GatedTupleIo { broker, target: target.clone(), held };
            let verification = arc_power_tauri::backend::tuning_takeover::restore_and_verify(&mut io, pre);
            if !verification.verified {
                return Err(format!("the recorded pre-retest tuple was not verified: {:?}",
                    verification.error.or_else(|| verification.mismatched_axes.first()
                        .map(|axis| format!("mismatch on {}", axis.as_str())))));
            }
            Ok(())
        })?;
        self.restoring = Some(restoring);
        Ok(())
    }

    fn settle_restore(&mut self) -> Result<(), String> {
        let restoring = self.restoring.clone().ok_or("no verified restore to settle")?;
        let target = self.target.clone().ok_or("the retest adapter is unavailable")?;
        let broker = self.broker;
        let store = broker.native_store.tuning_checkpoint();
        with_retest_gates(broker, |_held| {
            let mut reader = GatedRetestReader { broker, target };
            store.settle_retest_restore(&restoring, &mut reader, crate::wall_clock_ms() as u64).map(|_| ())
        })
    }

    fn clear_exact(&mut self) -> Result<(), String> {
        let inspected = self.inspected.clone().ok_or("no retest record was inspected")?;
        let store = self.broker.native_store.tuning_checkpoint();
        let current = store.inspect_retest_document()?;
        if current.document != inspected.document {
            return Err("the retest record changed; reconciliation required".into());
        }
        let transaction = current.document.retest.as_ref()
            .and_then(|journal| journal.transaction.as_ref())
            .ok_or("no retest transaction")?;
        let outcome = boot_terminal_outcome(transaction.phase, transaction.restored_read.is_some())
            .ok_or("the retest record is not settled enough to clear")?;
        // The terminal marker rides the SAME atomic replacement as the clear,
        // so a boot-cleared retest still reports what actually happened.
        let cleared = store.clear_retest_with_terminal(&current, outcome,
            crate::wall_clock_ms() as u64)?;
        if store.inspect_retest_document().map(|observed| observed.document).ok()
            != Some(cleared.document) {
            return Err("the cleared retest record could not be verified".into());
        }
        Ok(())
    }
}

/// The terminal marker a boot clear must keep for the phase it found. An
/// unmarked clear would make the status read "consumed" instead of the outcome.
fn boot_terminal_outcome(
    phase: arc_power_tauri::backend::tuning_checkpoint::RetestPhase,
    restored_read: bool,
) -> Option<arc_power_tauri::backend::tuning_checkpoint::RetestTerminalOutcome> {
    use arc_power_tauri::backend::tuning_checkpoint::{RetestPhase, RetestTerminalOutcome};
    match phase {
        RetestPhase::CommittedSuccess => Some(RetestTerminalOutcome::Committed),
        RetestPhase::Restoring if restored_read => Some(RetestTerminalOutcome::Restored),
        _ => None,
    }
}

/// Reconcile one durable retest record at boot. The caller either already holds
/// the single recovery admission (already_admitted, the non-owner branch) or
/// this takes it for the reconciliation. A blocked or failed reconciliation
/// deliberately keeps ownership so tuning stays blocked with the evidence.
pub(crate) fn reconcile_boot_retest(broker: &std::sync::Arc<crate::Broker>, already_admitted: bool)
    -> Result<BootRetestOutcome, String> {
    use arc_power_tauri::backend::{
        stability_runtime::RecoveryOwner,
        tuning_checkpoint::{boot_retest_action, BootRetestAction, BootRetestBlock},
    };
    let mut io = BrokerBootRetestIo { broker, inspected: None, target: None, restoring: None };
    let evidence = io.evidence();
    if matches!(boot_retest_action(&evidence), BootRetestAction::Nothing) {
        return Ok(BootRetestOutcome::Nothing);
    }
    let flight = if already_admitted { None } else {
        let Some(stability) = broker.stability.as_ref() else {
            return Ok(BootRetestOutcome::Blocked(BootRetestBlock::Conflict));
        };
        match stability.begin_external_recovery(RecoveryOwner::RecoveredRetest) {
            Ok(flight) => Some(flight),
            Err(_) => return Ok(BootRetestOutcome::Blocked(BootRetestBlock::Conflict)),
        }
    };
    match run_boot_retest_reconciliation(&mut io) {
        Ok(outcome @ BootRetestOutcome::Blocked(_)) => {
            if let Some(flight) = flight { std::mem::forget(flight); }
            Ok(outcome)
        }
        Ok(outcome) => { drop(flight); Ok(outcome) }
        Err(error) => {
            // Preserve the record and keep the gate: a retest whose restore is
            // unverified must never reopen tuning.
            if let Some(flight) = flight { std::mem::forget(flight); }
            Err(error)
        }
    }
}

/// Cadence the retest window samples at. The original window's cadence is not
/// part of the checkpoint, so the retest uses one documented value instead of
/// guessing from the duration.
const RETEST_CADENCE_MS: u32 = 1000;
/// How often the worker polls the runtime status while the window runs.
const RETEST_WINDOW_POLL_MS: u64 = 500;

/// The Stability request for a retest: the candidate's own adapter and a fresh
/// window no shorter than the one the tuple was proved in. Everything else is
/// the host default; the renderer supplies nothing.
fn retest_window_payload(candidate: &arc_power_tauri::backend::tuning_checkpoint::TuningCheckpoint) -> Value {
    use arc_power_tauri::backend::stability_contract::{STABILITY_DURATION_MAX_SEC, STABILITY_DURATION_MIN_SEC};
    let proved_ms = candidate.stability.duration_ms.max(candidate.stability.required_duration_ms);
    let duration_sec = ((proved_ms / 1000).max(1) as u32)
        .clamp(STABILITY_DURATION_MIN_SEC, STABILITY_DURATION_MAX_SEC);
    serde_json::json!({
        "deviceKey": candidate.identity.device_key,
        "cadenceMs": RETEST_CADENCE_MS,
        "durationSec": duration_sec,
        "onAbort": "none",
        "loadProfile": "soak",
        "probeInterval": 8,
        // Assess the TDR policy exactly like a validation start: a window that
        // may reset the driver mid-retest is not a safe retest.
        "validation": true,
    })
}

/// One host-owned retest attempt. Every step is a production piece; the worker
/// in `recovery_transaction` only decides the order and the failure path.
struct HostRetestIo {
    broker: std::sync::Arc<crate::Broker>,
    runtime: std::sync::Arc<arc_power_tauri::backend::stability_runtime::StabilityRuntime>,
    owner: arc_power_tauri::backend::stability_runtime::RecoveryOwner,
    run_id: String,
    device_key: String,
    lease: arc_power_tauri::backend::tuning_takeover::RunnerLease,
    target: RecoveryTarget,
    payload: Value,
    flight: Option<arc_power_tauri::backend::stability_runtime::RecoveryFlight>,
    /// The window was launched; only then can the full settlement run.
    window_started: bool,
}

impl HostRetestIo {
    /// Abort an intent that never reached the apply: verify the unchanged
    /// pre-tuple and clear the durable record. No GPU write is issued.
    fn abort_before_apply(&self) -> Result<(), String> {
        use arc_power_tauri::backend::tuning_checkpoint::RetestPhase;
        let store = self.broker.native_store.tuning_checkpoint();
        let inspected = store.inspect_retest_document()?;
        let Some(transaction) = inspected.document.retest.as_ref()
            .and_then(|journal| journal.transaction.as_ref()) else { return Ok(()); };
        if transaction.phase != RetestPhase::Intent {
            return Err(format!("retest advanced to {:?} without a window", transaction.phase));
        }
        let restoring = store.transition_retest(&inspected, RetestPhase::Restoring)?;
        let mut reader = NativeTupleReader {
            broker: &self.broker, physical_target: self.target.physical_target(),
        };
        store.settle_retest_restore(&restoring, &mut reader, crate::wall_clock_ms() as u64).map(|_| ())
    }
}

impl Drop for HostRetestIo {
    fn drop(&mut self) {
        // The flight was never installed in a run: give the admission back.
        // (An installed flight belongs to the run and is settled there.)
        if self.flight.is_some() {
            let _ = arc_power_tauri::backend::stability_runtime::process_tuning_admissions().cancel_drain();
            self.flight = None;
        }
    }
}

impl arc_power_tauri::backend::recovery_transaction::RetestWorkerIo for HostRetestIo {
    fn retain_flight(&mut self) -> Result<(), String> {
        if self.flight.is_none() { return Err("retest flight is missing".into()); }
        let admitted = arc_power_tauri::backend::recovery_transaction::admit_retest_stability(
            &self.runtime, &self.payload, &mut self.flight, &self.owner,
            &self.device_key, &self.run_id, &self.lease);
        match admitted {
            Ok(_) => Ok(()),
            Err(error) => match self.abort_before_apply() {
                Ok(()) => Err(error),
                Err(abort) => {
                    // An unresolved intent deliberately keeps the flight and
                    // the drained admission: tuning stays blocked rather than
                    // reopening over a record nobody settled.
                    if let Some(flight) = self.flight.take() { std::mem::forget(flight); }
                    Err(format!("retest could not start ({error}); its recorded intent is unresolved: {abort}"))
                }
            },
        }
    }

    fn apply_candidate(&mut self) -> Result<(), String> {
        let inspected = self.broker.native_store.tuning_checkpoint().inspect_retest_document()?;
        apply_reserved_retest_candidate(&self.broker, &self.runtime, &self.run_id,
            &self.device_key, &self.owner, &self.lease, self.target.clone(), &inspected)
    }

    fn start_window(&mut self) -> Result<(), String> {
        self.runtime.start_reserved_retest_window(&self.run_id, &self.device_key,
            &self.owner, &self.lease)?;
        self.window_started = true;
        Ok(())
    }

    fn await_window(&mut self) -> Result<bool, String> {
        let duration = self.payload.get("durationSec").and_then(Value::as_u64).unwrap_or(0);
        let deadline = std::time::Instant::now()
            + std::time::Duration::from_secs((duration + 120).clamp(60, 1200));
        loop {
            let status = self.runtime.status(Some(&self.run_id))
                .ok_or("the retest window status is unavailable")?;
            let state = status.get("state").and_then(Value::as_str).unwrap_or("");
            if matches!(state, "completed" | "aborted" | "cancelled" | "unavailable" | "failed") {
                return Ok(status.get("verdictClass").and_then(Value::as_str) == Some("pass"));
            }
            if std::time::Instant::now() >= deadline {
                return Err("the retest window did not finish in time".into());
            }
            std::thread::sleep(std::time::Duration::from_millis(RETEST_WINDOW_POLL_MS));
        }
    }

    fn commit_success(&mut self) -> Result<(), String> {
        settle_reserved_retest_candidate(&self.broker, &self.runtime, &self.run_id,
            &self.device_key, &self.owner, &self.lease, self.target.clone()).map(|_| ())
    }

    fn finalize_restore(&mut self) -> Result<(), String> {
        let store = self.broker.native_store.tuning_checkpoint();
        let inspected = store.inspect_retest_document()?;
        let Some(transaction) = inspected.document.retest.as_ref()
            .and_then(|journal| journal.transaction.as_ref()) else {
            // A commit or a verified restore already settled the record.
            return Ok(());
        };
        if self.window_started {
            return settle_reserved_retest_candidate(&self.broker, &self.runtime, &self.run_id,
                &self.device_key, &self.owner, &self.lease, self.target.clone()).map(|_| ());
        }
        // No window ever ran (apply/read-back or window start failed): restore
        // the captured pre-tuple under the held gates and settle the record,
        // then release only if that restore is durable and verified.
        let pre = transaction.pre_tuple.clone();
        let broker = self.broker.clone();
        let target = self.target.clone();
        self.runtime.settle_reserved_retest_before_window(&self.run_id, &self.device_key,
            &self.owner, &self.lease, || restore_captured_tuple(&broker, &target, &pre))
    }
}

/// Start one host-owned retest. The durable offer is consumed and the intent
/// recorded before this returns; the apply, window and settlement run in the
/// background worker. The synchronous half never writes the GPU.
fn start_recovered_retest(broker: &std::sync::Arc<crate::Broker>,
    request: &Map<String, Value>) -> Result<Value, String> {
    use arc_power_tauri::backend::{
        recovery_transaction,
        stability_runtime::{self, RecoveryOwner},
        tuning_checkpoint::{
            self, RecoveryKind, RecoveryOutcome, RetestPhase, RetestRecoveryProvenance, TupleReader,
        },
    };
    let rejected = |status: Value| serde_json::json!({"outcome":"rejected","status":status});
    let offer_id = request.get("offerId").and_then(Value::as_str).ok_or("stale retest offer")?;
    let revision = request.get("revision").and_then(Value::as_str).ok_or("stale retest offer")?;
    let store = broker.native_store.tuning_checkpoint();
    let document = store.read()?.ok_or("stale retest offer")?;
    let candidate = document.last_passing.clone().ok_or("no retest candidate")?;
    let offer = document.retest.as_ref().and_then(|journal| journal.offer.as_ref())
        .cloned().ok_or("stale retest offer")?;
    if offer.offer_id != offer_id || offer.revision != revision
        || document.retest.as_ref().is_some_and(|journal| journal.transaction.is_some()) {
        return Ok(rejected(serde_json::json!({"state":"stale"})));
    }
    // Recovery evidence is read from the actual journal/takeover records.
    let settlement = tuning_checkpoint::recovery_settlement(&document,
        &boot_journal_evidence(broker.native_store.auto_oc_journal()));
    let (recovery_kind, recovery_run_id, recovery_device_key, recovery_target_digest) =
        match settlement {
            tuning_checkpoint::RecoverySettlement::Verified { kind, run_id, device_key, target_digest } =>
                (kind, run_id, device_key, target_digest),
            other => return Ok(rejected(serde_json::json!({"state":"blocked","reason":
                match other { tuning_checkpoint::RecoverySettlement::Pending => "recovery_pending",
                    _ => "authority_unproven" }}))),
        };
    if recovery_device_key != candidate.identity.device_key {
        return Ok(rejected(serde_json::json!({"state":"blocked","reason":"device_unavailable"})));
    }
    let target = RecoveryTarget::resolve(&candidate.identity.device_key)
        .map_err(|error| format!("recovered-retest-start: {error}"))?;
    let facts = retest_eligibility_for(broker, &candidate)
        .map_err(|error| format!("recovered-retest-start: {error}"))?;
    if let Err(block) = tuning_checkpoint::retest_candidate_eligibility(&facts) {
        return Ok(rejected(serde_json::json!({"state":"blocked","reason":block.reason()})));
    }
    let stability = broker.stability.clone().ok_or("Stability test is unavailable")?;
    if !stability.retest_ownership_free() {
        return Ok(rejected(serde_json::json!({"state":"blocked","reason":"recovery_pending"})));
    }
    let owner = RecoveryOwner::RecoveredRetest;
    // The offer id is host-generated and bounded; the run reuses it so the
    // durable run binding, the lease and the runtime run all name one id.
    let run_id = offer.offer_id.clone();
    let lease = stability.leases().issue(&run_id).map_err(|error| error.to_string())?;
    let admissions = stability_runtime::process_tuning_admissions();
    let mut flight = match stability.begin_retest_recovery_using(owner.clone(), admissions) {
        Ok(flight) => Some(flight),
        Err(error) => { let _ = stability.leases().retire(&run_id); return Err(error); }
    };
    enum Prepared { Recorded, Unchanged(String), Uncertain(String) }
    let prepared = (|| -> Result<Prepared, String> {
        let session = tuning_checkpoint::host_session()?;
        let inspected = store.inspect_retest_document()?;
        let inspected = if inspected.document.schema_version == tuning_checkpoint::CHECKPOINT_SCHEMA_VERSION {
            store.migrate_retest_schema(&inspected)?
        } else { inspected };
        let generation = inspected.document.ledger.generation;
        let binding = session.binding(&run_id, generation);
        let mut reader = NativeTupleReader {
            broker, physical_target: target.physical_target(),
        };
        // ONE live read serves both the durable pre-tuple and the outcome.
        let pre = reader.read_complete_tuple()?;
        pre.validate()?;
        let recovery_outcome = match recovery_kind {
            RecoveryKind::Takeover => RecoveryOutcome::Restored,
            RecoveryKind::Journal if pre.digest() == recovery_target_digest => RecoveryOutcome::AlreadyStock,
            RecoveryKind::Journal => RecoveryOutcome::Restored,
        };
        let provenance = RetestRecoveryProvenance {
            recovery_kind,
            recovery_run_id,
            recovery_outcome,
            verified_target_digest: recovery_target_digest,
            device_key: candidate.identity.device_key.clone(),
            host_session_id: session.session_id.clone(),
            host_session_epoch: session.session_epoch,
            write_generation: generation,
        };
        let mut once = OnceTupleReader(Some(pre));
        match store.begin_retest(&inspected, &run_id, offer_id, revision, &binding,
            &provenance, &mut once, crate::wall_clock_ms() as u64) {
            Ok(_) => Ok(Prepared::Recorded),
            Err(error) => Ok(match store.classify_retest_intent_after_error(
                &inspected.document, offer_id, revision) {
                tuning_checkpoint::RetestIntentWrite::Recorded(_) => Prepared::Recorded,
                tuning_checkpoint::RetestIntentWrite::Unchanged => Prepared::Unchanged(error),
                tuning_checkpoint::RetestIntentWrite::Uncertain => Prepared::Uncertain(error),
            }),
        }
    })();
    match prepared {
        Ok(Prepared::Recorded) => {}
        Ok(Prepared::Unchanged(error)) => {
            // The exact record is untouched: releasing ownership is safe.
            let _ = admissions.cancel_drain();
            drop(flight.take());
            let _ = stability.leases().retire(&run_id);
            return Err(error);
        }
        Ok(Prepared::Uncertain(error)) | Err(error) => {
            // The replacement may have landed. Keep the flight and the drained
            // admission until the record is reconciled.
            if let Some(flight) = flight.take() { std::mem::forget(flight); }
            return Err(format!("retest intent outcome is unresolved; tuning stays blocked: {error}"));
        }
    }
    let payload = retest_window_payload(&candidate);
    let io = HostRetestIo {
        broker: broker.clone(), runtime: stability.clone(), owner,
        run_id, device_key: candidate.identity.device_key.clone(), lease, target, payload,
        flight, window_started: false,
    };
    tauri::async_runtime::spawn_blocking(move || {
        let mut io = io;
        // The durable checkpoint phase is the report; the worker's own result
        // is only the final witness and never a bridge claim.
        let _ = recovery_transaction::run_retest_worker(&mut io);
    });
    Ok(serde_json::json!({"outcome":"started","status":
        tuning_checkpoint::retest_phase_status(RetestPhase::Intent, false)}))
}

/// Host-only recovered-retest channels. Intercepted in the binary so the
/// Broker owns the decision; the status computation matches the former
/// service-layer one byte for byte for the same inputs.
pub(crate) fn recovered_retest_host(broker: &std::sync::Arc<crate::Broker>,
    channel: &str, args: &Value) -> Result<Value, String> {
    use arc_power_tauri::backend::wire;
    let status = || {
        if broker.mock_mode {
            let fixture = std::fs::read(broker.native_store.root().join("recovered-retest-fixture.txt"))
                .ok().filter(|bytes| bytes.len() <= 64)
                .and_then(|bytes| String::from_utf8(bytes).ok());
            match fixture.as_deref().map(str::trim) {
                Some("available") => return serde_json::json!({"state":"available","offerId":"mock-offer","revision":"mock-revision"}),
                Some(reason @ ("recovery_pending" | "authority_unproven" | "reconciliation_required" | "device_unavailable")) => return serde_json::json!({"state":"blocked","reason":reason}),
                Some(reason @ ("no_proven_candidate" | "not_supported")) => return serde_json::json!({"state":"unavailable","reason":reason}),
                Some(state @ ("consumed" | "stale")) => return serde_json::json!({"state":state}),
                _ => {}
            }
        }
        retest_status_with_live_gates(broker)
    };
    let decoded = wire::decode(args)?.into_json()?;
    if channel == "recovered-retest-status" {
        if !decoded.as_array().is_some_and(|items| items.is_empty()) {
            return Err("recovered-retest-status takes no payload".into());
        }
        return wire::encode_json(&status());
    }
    let request = decoded.as_array().filter(|items| items.len() == 1)
        .and_then(|items| items[0].as_object());
    let valid = request.is_some_and(|object| object.len() == 2
        && ["offerId", "revision"].iter().all(|key| object.get(*key)
            .and_then(Value::as_str).is_some_and(|text| !text.is_empty() && text.len() <= 128
                && text.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_'))));
    let current = status();
    let associated = current["state"] != "available" || request.is_some_and(|object|
        object.get("offerId") == current.get("offerId")
            && object.get("revision") == current.get("revision"));
    if !valid || !associated {
        return wire::encode_json(&serde_json::json!({"outcome":"rejected","status":{"state":"stale"}}));
    }
    if broker.mock_mode || current["state"] != "available" {
        // The mock fixture exercises the union only; it never starts a run.
        return wire::encode_json(&serde_json::json!({"outcome":"rejected","status":current}));
    }
    let object = request.ok_or("stale retest offer")?;
    wire::encode_json(&start_recovered_retest(broker, object)?)
}

/// The tuple IO that runs INSIDE the held gates: the write is the ordinary
/// inline patch lane and every axis proof is one identity-bound read.
pub struct GatedTupleIo<'a> {
    pub broker: &'a std::sync::Arc<crate::Broker>,
    pub target: RecoveryTarget,
    pub held: HeldWriteGates,
}

/// Retest candidate writes keep the full per-control reply and never enqueue
/// onto the FIFO already held by the caller.
struct GatedRetestIo<'a> {
    broker: &'a std::sync::Arc<crate::Broker>,
    target: RecoveryTarget,
    before: RawTuple,
}

impl arc_power_tauri::backend::recovery_transaction::RetestCandidateHardware for GatedRetestIo<'_> {
    fn apply_patch(&mut self, patch: &Value, held: HeldWriteGates) -> Result<Value, String> {
        let mut settings = patch.clone();
        if settings.get("vfCurve").is_some() {
            let baseline = self.before.vf_curve.as_ref().ok_or("retest VF baseline is missing")?;
            settings["vfCurveBaseline"] = serde_json::to_value(baseline).map_err(|error| error.to_string())?;
        }
        crate::native_tuning_safety::BrokerHardware::new(self.broker)
            .patch_with_gates_reply(&self.target, &settings, held)
    }

    fn read_axis(&mut self, axis: Axis) -> Result<AxisRead, String> {
        let hardware = crate::native_tuning_safety::BrokerHardware::new(self.broker);
        Ok(axis_read_from_state(&hardware.read_state(&self.target)?, axis))
    }
}

/// Apply a previously persisted retest intent to the reserved run. No bridge
/// channel exposes this host-only entry; the retained runtime flight and lease
/// are checked before the writer drain closes and before any setter runs.
pub(crate) fn apply_reserved_retest_candidate(
    broker: &std::sync::Arc<crate::Broker>,
    runtime: &arc_power_tauri::backend::stability_runtime::StabilityRuntime,
    run_id: &str,
    device_key: &str,
    owner: &arc_power_tauri::backend::stability_runtime::RecoveryOwner,
    lease: &RunnerLease,
    target: RecoveryTarget,
    inspected: &arc_power_tauri::backend::tuning_checkpoint::InspectedCheckpoint,
) -> Result<(), String> {
    use arc_power_tauri::backend::{recovery_transaction::apply_retest_candidate_under_gates,
        tuning_checkpoint::RetestPhase};
    runtime.with_reserved_retest_apply(run_id, device_key, owner, lease, |permit| {
        let store = broker.native_store.tuning_checkpoint();
        // A failed or uncertain intent transition never authorizes a write.
        let applying = store.transition_retest(inspected, RetestPhase::Applying)?;
        let transaction = applying.document.retest.as_ref().and_then(|journal| journal.transaction.as_ref())
            .ok_or("retest intent is missing")?;
        if transaction.run_binding.run_id != run_id
            || transaction.candidate.identity.device_key != device_key
            || transaction.run_binding.write_generation != applying.document.ledger.generation {
            return Err("retest intent binding changed".into());
        }
        let before = transaction.pre_tuple.clone();
        let candidate = transaction.candidate.tuple.clone();
        let mut verified_applying = store.inspect_retest_document()?;
        if verified_applying.document != applying.document {
            return Err("retest applying intent could not be verified".into());
        }
        with_retest_gates(broker, |held| {
            let hardware = crate::native_tuning_safety::BrokerHardware::new(broker);
            let rows = hardware.inventory()?;
            target.revalidate_in(&rows)?;
            if !arc_power_tauri::backend::tuning_recovery::same_physical_device_in(
                &rows, target.device_key(), device_key) {
                return Err("retest target changed".into());
            }
            let state = hardware.read_state(&target)?;
            let fresh = tuple_from_state(&state);
            fresh.validate()?;
            if !fresh.matches(&before) { return Err("pre-retest tuple changed before apply".into()); }
            let mut io = GatedRetestIo { broker, target: target.clone(), before: before.clone() };
            apply_retest_candidate_under_gates(permit, &mut io, held, &before, &candidate)
        })?;
        let running = store.transition_retest(&verified_applying, RetestPhase::Running)?;
        verified_applying = store.inspect_retest_document()?;
        if verified_applying.document != running.document {
            return Err("verified retest state could not be persisted".into());
        }
        // Admission remains closed and the run stays reserved. The next
        // lifecycle slice will start and settle the validated window.
        Ok(())
    })
}

/// Complete-tuple reader for the post-restore proof: it runs inside the
/// already-held gates and performs one identity-bound state read.
struct GatedRetestReader<'a> {
    broker: &'a std::sync::Arc<crate::Broker>,
    target: RecoveryTarget,
}

impl arc_power_tauri::backend::tuning_checkpoint::TupleReader for GatedRetestReader<'_> {
    fn read_complete_tuple(&mut self) -> Result<RawTuple, String> {
        let state = crate::native_tuning_safety::BrokerHardware::new(self.broker)
            .read_state(&self.target)?;
        Ok(tuple_from_state(&state))
    }
}

/// Commit or restore a verified retest under its retained flight. The success
/// marker is durable and verified before the runtime releases anything; the
/// failure path restores only the captured pre-tuple behind the held gates.
pub(crate) fn settle_reserved_retest_candidate(
    broker: &std::sync::Arc<crate::Broker>,
    runtime: &arc_power_tauri::backend::stability_runtime::StabilityRuntime,
    run_id: &str,
    device_key: &str,
    owner: &arc_power_tauri::backend::stability_runtime::RecoveryOwner,
    lease: &RunnerLease,
    target: RecoveryTarget,
) -> Result<arc_power_tauri::backend::stability_runtime::RetestSettlement<String>, String> {
    use arc_power_tauri::backend::tuning_checkpoint::RetestPhase;
    let store = broker.native_store.tuning_checkpoint();
    let inspected = store.inspect_retest_document()?;
    let transaction = inspected.document.retest.as_ref().and_then(|journal| journal.transaction.as_ref())
        .ok_or("no retest transaction to settle")?;
    let pre = transaction.pre_tuple.clone();
    let candidate = transaction.candidate.tuple.clone();
    if transaction.phase != RetestPhase::Running {
        return Err("retest is not in its validated running phase".into());
    }
    runtime.settle_reserved_retest(run_id, device_key, owner, lease,
        |status| {
            if status.get("verdictClass").and_then(Value::as_str) != Some("pass") {
                return Err("the Stability window did not pass".into());
            }
            // Independent proof the candidate is still applied.
            let state = crate::native_tuning_safety::BrokerHardware::new(broker).read_state(&target)?;
            let fresh = tuple_from_state(&state);
            fresh.validate()?;
            if !fresh.matches(&candidate) { return Err("the retest candidate is no longer applied".into()); }
            let current = store.inspect_retest_document()?;
            let live = current.document.retest.as_ref().and_then(|journal| journal.transaction.as_ref())
                .ok_or("the retest record disappeared")?;
            if live.run_binding.run_id != run_id
                || live.run_binding.write_generation != current.document.ledger.generation {
                return Err("retest identity or write generation changed".into());
            }
            match store.commit_retest_success(&inspected) {
                Ok(committed) => {
                    // The marker is already valid; a cleanup failure must not
                    // turn a committed retest into a restore. The terminal
                    // marker outlives the transaction so status can report it.
                    let _ = store.clear_retest_with_terminal(&committed,
                        arc_power_tauri::backend::tuning_checkpoint::RetestTerminalOutcome::Committed,
                        crate::wall_clock_ms() as u64);
                    Ok("committed".into())
                }
                Err(commit_error) => {
                    let observed = store.inspect_retest_document()?;
                    let marker = observed.document.retest.as_ref().and_then(|journal| journal.transaction.as_ref())
                        .is_some_and(|transaction| transaction.committed_success);
                    if marker {
                        let _ = store.clear_retest_with_terminal(&observed,
                            arc_power_tauri::backend::tuning_checkpoint::RetestTerminalOutcome::Committed,
                            crate::wall_clock_ms() as u64);
                        Ok("reconciled".into())
                    } else { Err(commit_error) }
                }
            }
        },
        || {
            // Durable restore intent before any write.
            let restoring = store.transition_retest(&inspected, RetestPhase::Restoring)?;
            with_retest_gates(broker, |held| {
                let mut io = GatedTupleIo { broker, target: target.clone(), held };
                let verification = arc_power_tauri::backend::tuning_takeover::restore_and_verify(&mut io, &pre);
                if !verification.verified {
                    return Err(format!("the captured pre-retest tuple was not verified: {:?}",
                        verification.error.or_else(|| verification.mismatched_axes.first()
                            .map(|axis| format!("mismatch on {}", axis.as_str())))));
                }
                let mut reader = GatedRetestReader { broker, target: target.clone() };
                store.settle_retest_restore(&restoring, &mut reader, crate::wall_clock_ms() as u64)?;
                Ok(())
            })
        })
}

/// Restore the captured pre-tuple after a failed apply or window start, prove
/// every axis by an independent read and settle the durable record. Runs as
/// the restore closure of a retained-flight settlement, so it never releases
/// ownership itself.
fn restore_captured_tuple(broker: &std::sync::Arc<crate::Broker>,
    target: &RecoveryTarget,
    pre: &arc_power_tauri::backend::tuning_checkpoint::RawTuple) -> Result<(), String> {
    use arc_power_tauri::backend::tuning_checkpoint::RetestPhase;
    let store = broker.native_store.tuning_checkpoint();
    let inspected = store.inspect_retest_document()?;
    let Some(transaction) = inspected.document.retest.as_ref()
        .and_then(|journal| journal.transaction.as_ref()) else { return Ok(()); };
    if transaction.phase == RetestPhase::Restoring {
        // A previous attempt already recorded restoring evidence: keep it
        // blocking instead of overwriting the only record of that attempt.
        return Err("the retest restore was already attempted but not settled".into());
    }
    if !matches!(transaction.phase, RetestPhase::Applying | RetestPhase::Running) {
        return Err(format!("retest cannot restore from {:?}", transaction.phase));
    }
    let restoring = store.transition_retest(&inspected, RetestPhase::Restoring)?;
    with_retest_gates(broker, |held| {
        let mut io = GatedTupleIo { broker, target: target.clone(), held };
        let verification = arc_power_tauri::backend::tuning_takeover::restore_and_verify(&mut io, pre);
        if !verification.verified {
            return Err(format!("the captured pre-retest tuple was not verified: {:?}",
                verification.error.or_else(|| verification.mismatched_axes.first()
                    .map(|axis| format!("mismatch on {}", axis.as_str())))));
        }
        let mut reader = GatedRetestReader { broker, target: target.clone() };
        store.settle_retest_restore(&restoring, &mut reader, crate::wall_clock_ms() as u64).map(|_| ())
    })
}

fn with_retest_gates<T>(broker: &std::sync::Arc<crate::Broker>,
    body: impl FnOnce(HeldWriteGates) -> Result<T, String>) -> Result<T, String> {
    use arc_power_tauri::backend::{apply_lock, settings_patch, stability_runtime::process_tuning_admissions};
    settings_patch::with_save_queue(|| {
        if !process_tuning_admissions().wait(std::time::Duration::from_secs(3)).drained()
            || !crate::native_apply_wait_idle(std::time::Duration::from_secs(3)) {
            return Err("a GPU write did not finish draining; the retest did not start".into());
        }
        let fifo = broker.apply_transactions.acquire_internal("tuning-retest", None)?;
        let lock = apply_lock::acquire()?;
        let fence = crate::native_tuning_safety::acquire_write_fence()?;
        let result = body(HeldWriteGates::held_by_gate_owner());
        drop(fence);
        drop(lock);
        drop(fifo);
        result
    })
}

impl TupleIo for GatedTupleIo<'_> {
    fn write_tuple(&mut self, tuple: &RawTuple) -> Result<(), String> {
        let settings = Value::Object(axis_settings(tuple));
        let hardware = crate::native_tuning_safety::BrokerHardware::new(self.broker);
        hardware.patch_reset_with_gates(&self.target, &settings, self.held).map(|_| ())
    }

    fn read_axis(&mut self, axis: Axis) -> Result<AxisRead, String> {
        let hardware = crate::native_tuning_safety::BrokerHardware::new(self.broker);
        let state = hardware.read_state(&self.target)?;
        Ok(axis_read_from_state(&state, axis))
    }
}

/// One takeover request. `run_id` is the checkpoint/journal run the durable
/// evidence belongs to; `lease_run_id` is the Stability run whose lease is
/// revoked.
#[derive(Clone)]
pub struct TakeoverRequest<'a> {
    pub takeover_id: &'a str,
    pub run_id: &'a str,
    pub lease_run_id: &'a str,
    pub generation: u64,
    pub reason: TakeoverReason,
    pub at_ms: u64,
    pub identity: CheckpointIdentity,
    pub policy_allows: bool,
    pub journal: Option<JournalRef<'a>>,
}

impl TakeoverRequest<'_> {
    fn drain_deadline_ms() -> u64 {
        arc_power_tauri::backend::tuning_takeover::TAKEOVER_DRAIN_DEADLINE_MS
    }
}

#[derive(Debug)]
pub enum TakeoverStep {
    /// Restore verified and durably recorded; the record is cleared.
    Settled(TakeoverRecord),
    /// No safe completion yet (no target, failed restore, competing owner).
    /// The record stays durable and blocks tuning.
    Blocked { record: TakeoverRecord, reason: String },
    /// Writes were still admitted at the deadline: their hardware completion
    /// is UNKNOWN. Keep the gates and evidence; never issue a competing
    /// restore.
    DrainTimeout(TakeoverRecord),
}

/// The state after the durable half of a takeover.
#[derive(Debug)]
pub enum TakeoverBegin {
    /// The intent is durable and every admitted write drained: the caller
    /// holds the single recovery admission and may settle.
    Ready(TakeoverRecord),
    /// The intent is durable but nothing may be restored yet (a competing
    /// drain owner, or an intent that could not be recorded). The record
    /// stays blocking.
    Blocked { record: TakeoverRecord, reason: String },
    /// Writes were still admitted at the deadline: their hardware completion
    /// is UNKNOWN. Keep the gates and evidence; never issue a competing
    /// restore.
    DrainTimeout(TakeoverRecord),
}

/// The durable-first half of a takeover, run BEFORE the single recovery
/// admission: revoke the runner generation and persist the intent. Any
/// observer - or a crash - then sees the takeover before any in-memory gate
/// is taken.
#[derive(Debug)]
pub enum TakeoverIntent {
    /// The intent is on disk; the caller may take the recovery admission and
    /// drain.
    Recorded(TakeoverRecord),
    /// The intent could not be recorded (an unresolved takeover owns the
    /// record). Nothing drained and no gate was taken.
    Blocked { record: TakeoverRecord, reason: String },
}

pub fn record_takeover_intent(
    store: &TuningCheckpointStore,
    leases: &RunnerLeases,
    request: &TakeoverRequest<'_>,
) -> Result<TakeoverIntent, String> {
    // 1. Revoke first: every later runner action is stale from this point.
    leases.revoke(request.lease_run_id, request.reason.as_str(), request.at_ms)
        .map_err(|error| error.to_string())?;
    // 2. Durable intent BEFORE any gate.
    let mut record = TakeoverRecord::new(request.takeover_id, request.run_id,
        request.generation, request.reason, request.at_ms)
        .map_err(|error| error.message())?;
    match store.record_takeover(&record) {
        Ok(stored) => record = stored,
        Err(error) => {
            return Ok(TakeoverIntent::Blocked { record,
                reason: format!("the takeover intent could not be recorded: {error}") });
        }
    }
    let _ = leases.mark_takeover(request.lease_run_id, request.takeover_id);
    Ok(TakeoverIntent::Recorded(record))
}

/// Close write admission and drain every already-admitted operation, bounded.
/// Runs under the caller's single recovery admission: a timed-out drain keeps
/// the record blocking and issues no restore.
pub fn drain_takeover(
    store: &TuningCheckpointStore,
    admissions: &WriteAdmissions,
    request: &TakeoverRequest<'_>,
) -> Result<TakeoverBegin, String> {
    if !admissions.begin_drain() {
        let record = store.takeover()?
            .ok_or("another takeover owns the drain but no record is readable")?;
        return Ok(TakeoverBegin::Blocked { record,
            reason: "another takeover already owns the drain".into() });
    }
    let started = std::time::Instant::now();
    let outcome = admissions.wait(std::time::Duration::from_millis(TakeoverRequest::drain_deadline_ms()));
    let waited_ms = started.elapsed().as_millis() as u64;
    let report = match outcome {
        DrainOutcome::Drained => DrainReport { drained: true, waited_ms, outstanding_at_deadline: 0 },
        DrainOutcome::TimedOut { outstanding } =>
            DrainReport { drained: false, waited_ms, outstanding_at_deadline: outstanding },
    };
    let record = store.record_takeover_drain(request.takeover_id, report)
        .map_err(|error| format!("the takeover drain could not be recorded: {error}"))?;
    if !matches!(outcome, DrainOutcome::Drained) {
        // An unknown write keeps the block: no restore is issued.
        return Ok(TakeoverBegin::DrainTimeout(record));
    }
    Ok(TakeoverBegin::Ready(record))
}

/// Run one takeover end to end: intent, drain, then restore. Used where
/// admission is already held (tests and callers with no recovery gate); the
/// host records the intent before its recovery admission and drains after it.
pub fn run_takeover(
    store: &TuningCheckpointStore,
    leases: &RunnerLeases,
    admissions: &WriteAdmissions,
    request: &TakeoverRequest<'_>,
    restore: impl FnOnce(&RawTuple) -> arc_power_tauri::backend::tuning_takeover::RestoreVerification,
) -> Result<TakeoverStep, String> {
    match record_takeover_intent(store, leases, request)? {
        TakeoverIntent::Recorded(_) => {}
        TakeoverIntent::Blocked { record, reason } => return Ok(TakeoverStep::Blocked { record, reason }),
    }
    match drain_takeover(store, admissions, request)? {
        TakeoverBegin::Ready(record) =>
            settle_takeover(store, leases, admissions, request, record, restore),
        TakeoverBegin::Blocked { record, reason } => Ok(TakeoverStep::Blocked { record, reason }),
        TakeoverBegin::DrainTimeout(record) => Ok(TakeoverStep::DrainTimeout(record)),
    }
}

/// The restoring half: select a target from the durable evidence, restore it
/// under the caller's GPU write gates, verify EVERY axis by an independent
/// read, record the result and only then clear. The caller holds the single
/// recovery admission until this returns and the decision is durable.
pub fn settle_takeover(
    store: &TuningCheckpointStore,
    leases: &RunnerLeases,
    admissions: &WriteAdmissions,
    request: &TakeoverRequest<'_>,
    mut record: TakeoverRecord,
    restore: impl FnOnce(&RawTuple) -> arc_power_tauri::backend::tuning_takeover::RestoreVerification,
) -> Result<TakeoverStep, String> {
    if record.takeover_id != request.takeover_id {
        return Err("the takeover record changed; evidence is kept".into());
    }
    if record.phase != arc_power_tauri::backend::tuning_takeover::TakeoverPhase::Drained {
        return Err("the takeover was not drained; no restore is issued".into());
    }
    // 4. Select a target from the durable evidence.
    let authority = store.restore_authority(&request.identity, request.policy_allows, request.journal);
    let selection = match select_recovery_target(authority) {
        Ok(selection) => selection,
        Err(refusal) => {
            return Ok(TakeoverStep::Blocked { record, reason: refusal.message() });
        }
    };
    // 5. Restore and verify EVERY axis by an independent read. The closure
    //    owns the write gates; it is never called before the drain is proven.
    let verification = restore(selection.tuple());
    let recovery = TakeoverRecoveryReport {
        authority: selection.authority().into(),
        target_axes: selection.tuple().retained_axes.clone(),
        verified: verification.verified,
        mismatched_axes: verification.mismatched_axes.clone(),
        error: verification.error.clone(),
        settled_at_ms: request.at_ms,
    };
    record = store.record_takeover_recovery(request.takeover_id, recovery)
        .map_err(|error| format!("the takeover restore could not be recorded: {error}"))?;
    // 6. Only a verified, durably recorded restore may clear the state.
    if !record.may_clear() {
        return Ok(TakeoverStep::Blocked { record, reason: "the restore was not verified".into() });
    }
    store.clear_takeover(request.takeover_id)?;
    let _ = leases.clear_takeover(request.lease_run_id, request.takeover_id);
    let _ = leases.retire(request.lease_run_id);
    // The decision is durable: admission may reopen for the next run. A
    // refused reopen (a write still admitted) leaves it closed, never open
    // with an unknown write.
    let _ = admissions.cancel_drain();
    Ok(TakeoverStep::Settled(record))
}

/// A checkpoint needs fresh identity; failed reads retain baseline-only policy.
pub fn checkpoint_identity_for_takeover(
    previous: &CheckpointIdentity,
    policy_allows: bool,
    read_current: impl FnOnce() -> Result<CheckpointIdentity, String>,
) -> (CheckpointIdentity, bool) {
    if !policy_allows { return (previous.clone(), false); }
    match read_current() {
        Ok(current) if current.validate().is_ok() => (current, true),
        _ => (previous.clone(), false),
    }
}

/// Select against the journal observed inside the caller's recovery gates.
/// A journal read failure refuses without restoring or clearing the intent.
pub fn settle_takeover_with_journal(
    store: &TuningCheckpointStore,
    journal_store: &arc_power_tauri::backend::auto_oc_journal::AutoOcJournalStore,
    leases: &RunnerLeases,
    admissions: &WriteAdmissions,
    request: &TakeoverRequest<'_>,
    record: TakeoverRecord,
    read_identity: impl FnOnce() -> Result<CheckpointIdentity, String>,
    restore: impl FnOnce(&RawTuple) -> arc_power_tauri::backend::tuning_takeover::RestoreVerification,
) -> Result<TakeoverStep, String> {
    let journal = arc_power_tauri::backend::tuning_checkpoint::takeover_journal_association(journal_store)?;
    let document = store.read()?;
    let eligible_for_recheck = request.policy_allows
        && document.as_ref().is_some_and(|doc| doc.mediation_complete && doc.last_passing.is_some())
        && journal.as_ref().is_some_and(|record| !arc_power_tauri::backend::auto_oc::journal_pending(record)
            && record.run_id == request.run_id && record.device_key == request.identity.device_key);
    let (identity, policy_allows) = if eligible_for_recheck {
        checkpoint_identity_for_takeover(&request.identity, true, read_identity)
    } else {
        // Preserve the actual policy so the authority can report the real
        // reason (pending journal, missing proof, or incomplete mediation).
        (request.identity.clone(), request.policy_allows)
    };
    let checked = TakeoverRequest {
        journal: journal.as_ref().map(JournalRef::from_journal),
        identity,
        policy_allows,
        ..request.clone()
    };
    settle_takeover(store, leases, admissions, &checked, record, restore)
}

/// The runner lease an `apply-settings` payload presents, when it carries one.
/// The options are the third wire argument. A malformed lease is refused
/// rather than ignored: an unreadable fence is never an absent fence.
pub fn presented_runner_lease(channel: &str, args: &Value) -> Result<Option<RunnerLease>, String> {
    if channel != "apply-settings" { return Ok(None); }
    let decoded = wire::decode(args)
        .map_err(|error| format!("the apply payload is unreadable: {error}"))?
        .into_json()
        .map_err(|error| format!("the apply payload is unreadable: {error}"))?;
    let Some(options) = decoded.as_array().and_then(|items| items.get(2)).and_then(Value::as_object)
    else { return Ok(None); };
    let Some(lease) = options.get("runnerLease").filter(|lease| !lease.is_null()) else { return Ok(None); };
    let run_id = lease.get("runId").and_then(Value::as_str)
        .ok_or("the apply runner lease has no run id")?;
    let generation = lease.get("generation").and_then(|value| value.as_u64().or_else(||
        value.as_f64().filter(|number| number.is_finite() && *number >= 1.0 && number.fract() == 0.0)
            .map(|number| number as u64)))
        .ok_or("the apply runner lease has no generation")?;
    let lease = RunnerLease { run_id: run_id.to_owned(), generation };
    lease.validate()?;
    Ok(Some(lease))
}

/// One mediated apply. The intent was persisted before dispatch; completing it
/// accounts for the write. If completion cannot be persisted the mutation is
/// recorded as unaccounted (sticky), never silently forgotten.
pub struct MediationTicket<'a> {
    store: &'a TuningCheckpointStore,
    intent: WriteIntent,
}

impl std::fmt::Debug for MediationTicket<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("MediationTicket")
            .field("generation", &self.intent.generation)
            .field("axes", &self.intent.axes)
            .finish()
    }
}

impl<'a> MediationTicket<'a> {
    /// Take the write intent for one apply, when a checkpointed run is active.
    /// `None` means there is nothing to mediate (no run, no checkpointed axis).
    /// An error means the caller must NOT dispatch: the write is stale, a
    /// takeover owns the card, or the write could not be made recoverable.
    ///
    /// The presented runner lease is validated against the LIVE lease book,
    /// never only against the durable checkpoint record: a revocation may not
    /// have reached the record yet, and only the book knows it.
    pub fn begin(store: &'a TuningCheckpointStore, leases: &RunnerLeases,
        channel: &str, args: &Value, at_ms: u64) -> Result<Option<Self>, String> {
        let presented = presented_runner_lease(channel, args)?;
        if let Some(lease) = &presented {
            leases.validate(Some(lease)).map_err(|error| error.to_string())?;
        }
        let document = match store.read() {
            Ok(Some(document)) => document,
            Ok(None) => return Ok(None),
            // An unreadable authority is unknown, never absent: a write that
            // could be under an unresolved takeover is refused.
            Err(error) => return Err(format!("the tuning checkpoint is unreadable: {error}")),
        };
        if let Some(takeover) = document.takeover.as_ref().filter(|takeover| takeover.blocks_tuning()) {
            // A takeover owns the card: a runner write is stale work and must
            // not reach the setter. The takeover's own restore runs inline
            // under its gates, never through this worker.
            return Err(format!("stale-run:takeover-in-progress runId={} takeoverId={}",
                takeover.run_id, takeover.takeover_id));
        }
        let Some(pre_sweep) = document.pre_sweep.as_ref() else { return Ok(None) };
        // The checkpointed run is fenced even when the caller sends no lease
        // (the legacy renderer): a revoked or takeover-owned run refuses.
        leases.validate_active(&pre_sweep.binding.run_id, None)
            .map_err(|error| error.to_string())?;
        let Some((axes, target)) = intended_axes(channel, args) else { return Ok(None) };
        if axes.is_empty() { return Ok(None); }
        let binding = CheckpointBinding {
            write_generation: document.ledger.generation,
            ..pre_sweep.binding.clone()
        };
        let intent = store.begin_write(BeginWriteRequest {
            axes, target, reason: format!("native apply on {channel}"), binding, at_ms,
        })?;
        Ok(Some(Self { store, intent }))
    }

    /// Account for the dispatched write. A failure to record it makes the
    /// mutation unaccounted instead of pretending it never happened.
    pub fn complete(self, outcome: WriteOutcome, observed: Option<&RawTuple>, at_ms: u64) {
        if let Err(error) = self.store.complete_write(&self.intent, outcome, observed, at_ms) {
            let _ = self.store.note_unaccounted(
                &format!("a write could not be accounted: {error}"), at_ms);
        }
    }

    #[cfg(test)]
    pub fn intent(&self) -> &WriteIntent { &self.intent }
}

/// The checkpointed axes and intended values one apply names. Unknown payloads
/// are unmediated rather than guessed: a wrong target in the ledger would be
/// worse than an honest "not mediated" (which keeps accepted-tuple recovery
/// disabled).
pub fn intended_axes(channel: &str, args: &Value) -> Option<(BTreeSet<Axis>, RawTuple)> {
    if channel != "apply-settings" { return None; }
    let decoded = wire::decode(args).ok()?.into_json().ok()?;
    let settings = decoded.as_array()?.get(1)?.as_object()?;
    let mut tuple = RawTuple::default();
    let mut axes = BTreeSet::new();
    for (key, axis) in [
        ("powerLimitW", Axis::Power), ("gpuFreqOffsetMhz", Axis::Core),
        ("gpuVoltOffsetV", Axis::Voltage), ("vramFreqOffsetGts", Axis::Vram),
    ] {
        if let Some(value) = settings.get(key).and_then(Value::as_f64).filter(|value| value.is_finite()) {
            axes.insert(axis);
            match axis {
                Axis::Power => tuple.power_limit_raw = Some(value),
                Axis::Core => tuple.core_offset_mhz = Some(value),
                Axis::Voltage => tuple.volt_offset_raw = Some(value),
                Axis::Vram => tuple.vram_freq_raw = Some(value),
                Axis::Vf => {}
            }
        }
    }
    if let Some(curve) = settings.get("vfCurve").and_then(|value| serde_json::from_value(value.clone()).ok()) {
        axes.insert(Axis::Vf);
        tuple.vf_curve = Some(curve);
    }
    if axes.is_empty() { return None; }
    tuple.retained_axes = axes.clone();
    Some((axes, tuple))
}

/// The post-write tuple a native apply reply observed, when it carries the
/// RAW state. A reply without one is accounted for without an observation.
pub fn observed_from_reply(encoded: &Value) -> Option<RawTuple> {
    let reply = wire::decode(encoded).ok()?.into_json().ok()?;
    let state = reply.get("state").unwrap_or(&reply);
    let tuple = tuple_from_state(state);
    if tuple.retained_axes.is_empty() { None } else { Some(tuple) }
}

/// Capture the complete pre-sweep tuple before a sweep's FIRST journal write,
/// or refuse the sweep. The capability identity is read natively (the same
/// read-only channel the renderer uses); the tuple is one identity-bound
/// complete read. A previous run's evidence is superseded only when it is
/// settled (no pending journal for it and no unresolved takeover).
pub fn capture_pre_sweep_for_sweep(broker: &std::sync::Arc<crate::Broker>, record: &Value)
    -> Result<(), String> {
    use arc_power_tauri::backend::{
        auto_oc,
        auto_oc_journal::{inspect_pending, PendingJournal},
        tuning_checkpoint::{host_session, TupleReader},
    };
    if broker.mock_mode { return Ok(()); }
    let journal: auto_oc::Journal = serde_json::from_value(record.clone())
        .map_err(|error| format!("auto-oc-journal-write: {error}"))?;
    if !auto_oc::journal_pending(&journal) { return Ok(()); }
    // A manual lease is not a sweep and has its own durable evidence.
    if journal.stage.as_deref() == Some("manual") { return Ok(()); }
    // Bind the durable run identity to the runner lease book: after a
    // takeover revokes it, every later journal action for this run is stale.
    if let Some(stability) = broker.stability.as_ref() {
        let _ = stability.leases().issue(&journal.run_id);
    }
    // Only the first record of a sweep captures; later updates carry the run id.
    let pending = inspect_pending(&broker.native_store.auto_oc_journal());
    if let PendingJournal::Exact(existing) = &pending {
        if auto_oc::journal_pending(existing) && existing.run_id == journal.run_id { return Ok(()); }
    }
    let store = broker.native_store.tuning_checkpoint();
    let target = RecoveryTarget::resolve(&journal.device_key)
        .map_err(|error| format!("the sweep's GPU cannot be bound: {error}"))?;
    let capabilities = services::invoke(
        "get-capabilities",
        &wire::encode_json(&serde_json::json!([target.ordinal()]))?,
        services::ServiceContext {
            build_kind: broker.build_kind, mock_mode: false, store: &broker.native_store,
        },
    ).ok_or("get-capabilities is unavailable")??;
    let capabilities = wire::decode(&capabilities)?.into_json()?;
    let identity = CheckpointIdentity::from_capabilities(target.device_key(), &capabilities)?;
    let session = host_session()?;
    let generation = store.current()?.ledger.generation;
    let binding = session.binding(&journal.run_id, generation);
    let mut reader = NativeTupleReader {
        broker,
        physical_target: target.expected_target()["physicalTarget"].clone(),
    };
    let tuple = reader.read_complete_tuple()
        .map_err(|error| format!("the pre-sweep tuple could not be read: {error}"))?;
    // A different run's evidence may be superseded only when it is settled.
    let previous_settled = store.takeover()?.is_none()
        && !matches!(&pending, PendingJournal::Exact(existing)
            if auto_oc::journal_pending(existing) && existing.run_id != journal.run_id);
    store.begin_sweep(&identity, &binding, &tuple, crate::wall_clock_ms() as u64,
        previous_settled)?;
    Ok(())
}

/// Record an out-of-band mutation (a whole-device reset, a driver default
/// reset) against the checkpoint authority. Sticky for every checkpoint at or
/// below the current generation.
pub fn note_unaccounted_mutation(store: &TuningCheckpointStore, reason: &str, at_ms: u64) {
    if store.read().ok().flatten().is_none() { return; }
    let _ = store.note_unaccounted(reason, at_ms);
}

/// Clear the sweep journal for a runner action. Validate any presented window
/// lease and independently fence the pending durable run. An unreadable record
/// or unresolved takeover keeps the evidence until it can safely settle.
pub fn clear_sweep_journal_for_runner(
    broker: &std::sync::Arc<crate::Broker>,
    args: &Value,
) -> Result<Value, String> {
    let items = match wire::decode(args)? {
        wire::WireValue::Array(items) if items.len() <= 1 => items,
        _ => return Err("stale-run:lease-missing runId=unknown".into()),
    };
    let options = match items.first() {
        None | Some(wire::WireValue::Undefined) => None,
        Some(value) => Some(value.clone().into_json().map_err(|_| "stale-run:lease-missing runId=unknown".to_owned())?),
    };
    let presented = arc_power_tauri::backend::tuning_takeover::runner_action_lease(options.as_ref())?;
    let leases = broker.stability.as_ref().map(|stability| stability.leases()).unwrap_or_default();
    clear_sweep_journal_checked(broker.native_store.auto_oc_journal(),
        broker.native_store.tuning_checkpoint(), &leases, &broker.tuning_admissions, presented.as_ref())
}

fn clear_sweep_journal_checked(
    store: &arc_power_tauri::backend::auto_oc_journal::AutoOcJournalStore,
    checkpoint: &TuningCheckpointStore,
    leases: &RunnerLeases,
    admissions: &WriteAdmissions,
    presented: Option<&RunnerLease>,
) -> Result<Value, String> {
    use arc_power_tauri::backend::{auto_oc, auto_oc_journal::{inspect_pending, PendingJournal}};
    let _admission = admissions.admit()
        .map_err(|_| "stale-run:takeover-in-progress runId=unknown".to_owned())?;
    leases.with_action(|| {
        if let Some(lease) = presented {
            leases.validate(Some(lease)).map_err(|error| error.to_string())?;
        }
        let journal = match inspect_pending(store) {
            PendingJournal::Exact(journal) if auto_oc::journal_pending(&journal) => {
                leases.validate_active(&journal.run_id, None).map_err(|error| error.to_string())?;
                Some(journal)
            }
            PendingJournal::Unreadable(error) => return Err(format!(
                "auto-oc-journal-clear: the journal is unreadable ({error}); evidence is kept")),
            PendingJournal::Exact(journal) => Some(journal),
            PendingJournal::None => None,
        };
        match checkpoint.takeover() {
            Ok(Some(takeover)) if takeover.blocks_tuning() => return Err(format!(
                "stale-run:takeover-in-progress runId={}", takeover.run_id)),
            Ok(_) => {}
            Err(error) => return Err(format!(
                "auto-oc-journal-clear: the tuning checkpoint is unreadable ({error}); evidence is kept")),
        }
        match journal { Some(journal) => store.clear_if_unchanged(&journal)?, None => store.clear_if_absent()? }
        Ok(Value::Null)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use arc_power_tauri::backend::tuning_checkpoint::{
        CheckpointBinding, CheckpointIdentity, TuningCheckpointStore,
    };
    use arc_power_tauri::backend::tuning_takeover::{
        TakeoverPhase, WriteAdmissions,
    };
    use arc_power_tauri::backend::tuning_takeover::restore_and_verify;
    use std::path::PathBuf;

    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            let root = std::env::temp_dir()
                .join(format!("arc-native-checkpoint-{:032x}", rand::random::<u128>()));
            std::fs::create_dir(&root).unwrap();
            Self(root)
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); }
    }

    fn identity() -> CheckpointIdentity {
        CheckpointIdentity {
            device_key: "pci:0x8086:0xe20b@3:0.0".into(),
            capability_fingerprint: "a".repeat(64),
            unit_fingerprint: "b".repeat(64),
        }
    }

    fn binding() -> CheckpointBinding {
        CheckpointBinding {
            run_id: "run-7".into(), session_id: "session-1".into(),
            session_epoch: 9, write_generation: 0,
        }
    }

    fn tuple() -> RawTuple {
        RawTuple {
            power_limit_raw: Some(115.0), core_offset_mhz: Some(175.0),
            volt_offset_raw: Some(-0.05), vram_freq_raw: Some(500.0),
            vf_curve: Some(vec![
                VfCurvePoint { voltage_v: 0.9, freq_mhz: 2450.0 },
                VfCurvePoint { voltage_v: 1.0, freq_mhz: 2700.0 },
            ]),
            retained_axes: [Axis::Power, Axis::Core, Axis::Voltage, Axis::Vram, Axis::Vf].into(),
        }
    }

    fn prepared_store() -> (Temp, TuningCheckpointStore) {
        let temp = Temp::new();
        let store = TuningCheckpointStore::new(temp.0.clone()).unwrap();
        store.begin_sweep(&identity(), &binding(), &tuple(), 10, true).unwrap();
        (temp, store)
    }

    #[test]
    fn presented_runner_clear_fences_evidence_and_preserves_legacy_fence() {
        use arc_power_tauri::backend::auto_oc_journal::AutoOcJournalStore;
        use arc_power_tauri::backend::tuning_takeover::runner_action_lease;
        let (temp, checkpoint) = prepared_store();
        let journal = AutoOcJournalStore::new(temp.0.clone()).unwrap();
        let record = serde_json::json!({
            "schemaVersion": 1, "runId": "run-7", "deviceKey": "pci:0x8086:0xe20b@3:0.0",
            "phase": "applying", "attempt": 0, "targetMhz": 50, "lastVerifiedMhz": 0,
            "stage": "pl", "stockPowerLimit": 140.0, "stockTempLimit": 85.0,
            "stockFanMode": "auto", "startedAt": "2026-12-08T00:00:00Z", "updatedAt": "2026-12-08T00:00:01Z"
        });
        journal.write(&record).unwrap();
        let leases = RunnerLeases::new();
        leases.issue("run-7").unwrap();
        let lease = leases.issue("stability-7").unwrap();
        let admissions = WriteAdmissions::new();
        let stale = RunnerLease { generation: lease.generation + 1, ..lease.clone() };
        assert!(clear_sweep_journal_checked(&journal, &checkpoint, &leases, &admissions, Some(&stale))
            .unwrap_err().contains("stale-run:generation-mismatch"));
        assert!(runner_action_lease(Some(&serde_json::json!({"runnerLease":{"runId":"stability-7"}})))
            .unwrap_err().starts_with("stale-run:"));
        assert!(journal.read().unwrap().is_some());
        assert!(admissions.begin_drain());
        assert!(clear_sweep_journal_checked(&journal, &checkpoint, &leases, &admissions, Some(&lease))
            .unwrap_err().contains("stale-run:takeover-in-progress"));
        assert!(journal.read().unwrap().is_some());
        admissions.cancel_drain().unwrap();
        leases.revoke("stability-7", "timeout", 1).unwrap();
        assert!(clear_sweep_journal_checked(&journal, &checkpoint, &leases, &admissions, Some(&lease))
            .unwrap_err().contains("stale-run:revoked"));
        leases.revoke("run-7", "timeout", 1).unwrap();
        assert!(clear_sweep_journal_checked(&journal, &checkpoint, &leases, &admissions, None)
            .unwrap_err().contains("stale-run:revoked"));
        assert!(journal.read().unwrap().is_some());
        let fresh = RunnerLeases::new();
        fresh.issue("run-7").unwrap();
        let fresh_lease = fresh.issue("stability-8").unwrap();
        checkpoint.record_takeover(&TakeoverRecord::new("takeover-1", "run-7", 1,
            TakeoverReason::LivenessTimeout, 5).unwrap()).unwrap();
        assert!(clear_sweep_journal_checked(&journal, &checkpoint, &fresh, &admissions, Some(&fresh_lease))
            .unwrap_err().contains("stale-run:takeover-in-progress"));
        assert!(journal.read().unwrap().is_some());
        checkpoint.clear_takeover("takeover-1").unwrap_err(); // unresolved takeovers stay durable
        let (temp2, checkpoint2) = prepared_store();
        let journal2 = AutoOcJournalStore::new(temp2.0.clone()).unwrap();
        journal2.write(&record).unwrap();
        assert!(clear_sweep_journal_checked(&journal2, &checkpoint2, &fresh, &admissions, Some(&fresh_lease)).is_ok());
        assert!(journal2.read().unwrap().is_none());
        journal2.write(&record).unwrap();
        assert!(clear_sweep_journal_checked(&journal2, &checkpoint2, &fresh, &admissions, None).is_ok());
        assert!(journal2.read().unwrap().is_none());
    }

    struct FakeIo {
        written: Vec<RawTuple>,
        mismatch: Option<Axis>,
    }

    impl FakeIo {
        fn honest() -> Self { Self { written: Vec::new(), mismatch: None } }
    }

    impl TupleIo for FakeIo {
        fn write_tuple(&mut self, tuple: &RawTuple) -> Result<(), String> {
            self.written.push(tuple.clone());
            Ok(())
        }
        fn read_axis(&mut self, axis: Axis) -> Result<AxisRead, String> {
            if self.mismatch == Some(axis) {
                return Ok(AxisRead::scalar(axis, Some(-1.0)));
            }
            let tuple = tuple();
            Ok(match axis {
                Axis::Vf => AxisRead::curve(tuple.vf_curve),
                other => AxisRead::scalar(other, tuple.scalar(other)),
            })
        }
    }

    fn request<'a>(takeover_id: &'a str) -> TakeoverRequest<'a> {
        TakeoverRequest {
            takeover_id, run_id: "run-7", lease_run_id: "stability-7", generation: 2,
            reason: TakeoverReason::LivenessTimeout, at_ms: 1000,
            identity: identity(), policy_allows: true, journal: None,
        }
    }

    #[test]
    fn the_axis_mapping_round_trips_every_checkpointed_axis() {
        let tuple = tuple();
        let settings = Value::Object(axis_settings(&tuple));
        for key in ["powerLimitW", "gpuFreqOffsetMhz", "gpuVoltOffsetV", "vramFreqOffsetGts", "vfCurve"] {
            assert!(settings.get(key).is_some(), "missing {key}");
        }
        let state = settings;
        assert_eq!(tuple_from_state(&state), tuple);
        for axis in Axis::ALL {
            let read = axis_read_from_state(&state, axis);
            assert_eq!(read.axis, axis);
        }
    }

    #[test]
    fn an_all_null_state_is_not_a_baseline() {
        let tuple = tuple_from_state(&serde_json::json!({}));
        assert!(tuple.retained_axes.is_empty());
        assert!(tuple.validate().is_err(), "an empty read must refuse the capture");
    }

    #[test]
    fn a_timed_out_drain_blocks_recovery_and_writes_nothing() {
        let (_temp, store) = prepared_store();
        let admissions = WriteAdmissions::new();
        let in_flight = admissions.admit().unwrap();
        let leases = RunnerLeases::new();
        let _lease = leases.issue("stability-7").unwrap();
        let mut io = FakeIo::honest();
        let step = run_takeover(&store, &leases, &admissions, &request("takeover-1"), |tuple| restore_and_verify(&mut io, tuple)).unwrap();
        let TakeoverStep::DrainTimeout(record) = step else { panic!("expected a drain timeout") };
        assert_eq!(record.phase, TakeoverPhase::DrainTimeout);
        assert!(record.blocks_tuning());
        assert!(io.written.is_empty(), "an unknown write is never raced with a restore");
        assert!(store.takeover().unwrap().unwrap().blocks_tuning());
        in_flight.complete();
    }

    #[test]
    fn the_durable_intent_precedes_the_recovery_gate_and_the_drain_follows_it() {
        let (_temp, store) = prepared_store();
        let admissions = WriteAdmissions::new();
        let leases = RunnerLeases::new();
        let _lease = leases.issue("stability-7").unwrap();
        // The caller has NOT taken any recovery admission yet: only the
        // durable intent is recorded at this point.
        let intent = record_takeover_intent(&store, &leases, &request("takeover-1")).unwrap();
        assert!(matches!(intent, TakeoverIntent::Recorded(_)), "got {intent:?}");
        assert!(store.takeover().unwrap().unwrap().blocks_tuning());
        // Admission is still open: closing and draining belongs under the gate.
        let probe = admissions.admit().expect("the drain has not started");
        drop(probe);
        // Under the caller's admission: drain, then settle.
        let begin = drain_takeover(&store, &admissions, &request("takeover-1")).unwrap();
        let TakeoverBegin::Ready(record) = begin else { panic!("expected a drained begin, got {begin:?}") };
        assert_eq!(record.phase, TakeoverPhase::Drained);
        assert!(admissions.admit().is_err(), "admission is closed by the drain");
        let mut io = FakeIo::honest();
        let step = settle_takeover(&store, &leases, &admissions, &request("takeover-1"),
            record, |tuple| restore_and_verify(&mut io, tuple)).unwrap();
        assert!(matches!(step, TakeoverStep::Settled(_)), "got {step:?}");
        assert!(store.takeover().unwrap().is_none());
        assert!(admissions.admit().is_ok(), "a settled takeover reopens admission");
    }

    #[test]
    fn an_unrecordable_intent_takes_no_gate_and_keeps_the_first_record() {
        let (_temp, store) = prepared_store();
        store.record_takeover(&TakeoverRecord::new("takeover-1", "run-7", 2,
            TakeoverReason::LivenessTimeout, 10).unwrap()).unwrap();
        let admissions = WriteAdmissions::new();
        let leases = RunnerLeases::new();
        let _lease = leases.issue("stability-7").unwrap();
        let intent = record_takeover_intent(&store, &leases, &request("takeover-2")).unwrap();
        assert!(matches!(intent, TakeoverIntent::Blocked { .. }), "got {intent:?}");
        // Nothing drained: the first record still owns the block, and a new
        // write is still admitted (only the record refuses it downstream).
        assert_eq!(store.takeover().unwrap().unwrap().takeover_id, "takeover-1");
        assert!(admissions.admit().is_ok());
    }

    #[test]
    fn a_verified_baseline_restore_is_durable_before_the_takeover_clears() {
        let (_temp, store) = prepared_store();
        let admissions = WriteAdmissions::new();
        let leases = RunnerLeases::new();
        let _lease = leases.issue("stability-7").unwrap();
        let mut io = FakeIo::honest();
        let step = run_takeover(&store, &leases, &admissions, &request("takeover-1"), |tuple| restore_and_verify(&mut io, tuple)).unwrap();
        let TakeoverStep::Settled(record) = step else { panic!("expected settled, got {step:?}") };
        assert_eq!(record.phase, TakeoverPhase::Restored);
        assert!(record.may_clear());
        assert_eq!(io.written, vec![tuple()], "the recorded pre-sweep tuple is what was restored");
        assert!(store.takeover().unwrap().is_none());
        // The lease is retired, so a new run can issue a fresh one.
        assert!(leases.validate(Some(&arc_power_tauri::backend::tuning_takeover::RunnerLease {
            run_id: "stability-7".into(), generation: 2 })).is_err());
    }

    #[test]
    fn unreadable_takeover_journal_never_restores_or_clears_intent() {
        use arc_power_tauri::backend::auto_oc_journal::AutoOcJournalStore;
        use std::cell::Cell;
        let (temp, store) = prepared_store();
        let journal = AutoOcJournalStore::new(temp.0.clone()).unwrap();
        std::fs::write(temp.0.join("auto-oc-journal.json"), b"{invalid").unwrap();
        let admissions = WriteAdmissions::new();
        let leases = RunnerLeases::new();
        leases.issue("stability-7").unwrap();
        let request = request("takeover-unreadable");
        assert!(matches!(record_takeover_intent(&store, &leases, &request).unwrap(), TakeoverIntent::Recorded(_)));
        let TakeoverBegin::Ready(record) = drain_takeover(&store, &admissions, &request).unwrap()
            else { panic!("the empty drain must finish") };
        let called = Cell::new(false);
        let result = settle_takeover_with_journal(&store, &journal, &leases, &admissions,
            &request, record, || panic!("unreadable journal must not read capabilities"), |_| {
                called.set(true);
                panic!("unreadable journal must never trigger a restore")
            });
        assert!(result.unwrap_err().contains("journal is unreadable"));
        assert!(!called.get());
        assert!(store.takeover().unwrap().unwrap().blocks_tuning());
        assert!(admissions.draining());
    }

    #[test]
    fn takeover_checkpoint_authority_requires_fresh_identity() {
        use std::cell::Cell;
        let expected = identity();
        let calls = Cell::new(0);
        let (current, allowed) = checkpoint_identity_for_takeover(&expected, false, || {
            calls.set(calls.get() + 1);
            Ok(expected.clone())
        });
        assert_eq!(current, expected);
        assert!(!allowed);
        assert_eq!(calls.get(), 0, "baseline-only recovery does not read capabilities");
        let (current, allowed) = checkpoint_identity_for_takeover(&expected, true, || Err("unavailable".into()));
        assert_eq!(current, expected);
        assert!(!allowed, "an unreadable capability identity cannot authorize a checkpoint");
        let (current, allowed) = checkpoint_identity_for_takeover(&expected, true, || Ok(expected.clone()));
        assert_eq!(current, expected);
        assert!(allowed);
        let mut changed = expected.clone();
        changed.capability_fingerprint = "c".repeat(64);
        let (current, allowed) = checkpoint_identity_for_takeover(&expected, true, || Ok(changed.clone()));
        assert_eq!(current, changed);
        assert!(allowed, "the authority compares the fresh identity to the checkpoint");
    }

    #[test]
    fn baseline_only_takeover_does_not_read_checkpoint_capabilities() {
        use arc_power_tauri::backend::auto_oc_journal::AutoOcJournalStore;
        let (temp, store) = prepared_store();
        let journal = AutoOcJournalStore::new(temp.0.clone()).unwrap();
        journal.write(&serde_json::json!({
            "schemaVersion": 1, "runId": "run-7", "deviceKey": "pci:0x8086:0xe20b@3:0.0",
            "phase": "completed", "attempt": 0, "targetMhz": 50, "lastVerifiedMhz": 0,
            "stockPowerLimit": 140.0, "stockTempLimit": 85.0, "stockFanMode": "auto",
            "startedAt": "2026-12-08T00:00:00Z", "updatedAt": "2026-12-08T00:00:01Z"
        })).unwrap();
        let admissions = WriteAdmissions::new();
        let leases = RunnerLeases::new();
        leases.issue("stability-7").unwrap();
        let request = request("takeover-baseline");
        assert!(matches!(record_takeover_intent(&store, &leases, &request).unwrap(), TakeoverIntent::Recorded(_)));
        let TakeoverBegin::Ready(record) = drain_takeover(&store, &admissions, &request).unwrap()
            else { panic!("the empty drain must finish") };
        let mut io = FakeIo::honest();
        let result = settle_takeover_with_journal(&store, &journal, &leases, &admissions,
            &request, record, || panic!("baseline-only must not read capabilities"),
            |tuple| restore_and_verify(&mut io, tuple)).unwrap();
        let TakeoverStep::Settled(record) = result else { panic!("baseline restore must settle") };
        assert_eq!(record.recovery.unwrap().authority, "pre-sweep-baseline");
        assert_eq!(io.written, vec![tuple()]);
    }

    #[test]
    fn takeover_uses_only_a_settled_matching_journal_for_checkpoint_restore() {
        use arc_power_tauri::backend::{auto_oc_journal::AutoOcJournalStore,
            tuning_checkpoint::{self, HostWindowFacts, StabilityWindow, StabilityWindowRunner, TupleReader}};
        use std::{cell::Cell, collections::BTreeSet};
        struct Reader;
        impl TupleReader for Reader {
            fn read_complete_tuple(&mut self) -> Result<RawTuple, String> { Ok(tuple()) }
        }
        struct Windows;
        impl StabilityWindowRunner for Windows {
            fn run_qualifying_window(&mut self, identity: &CheckpointIdentity, binding: &CheckpointBinding,
                axes: &BTreeSet<Axis>) -> Result<StabilityWindow, String> {
                tuning_checkpoint::qualify_host_window(HostWindowFacts {
                    window_id: "fake-window".into(), identity: identity.clone(), binding: binding.clone(),
                    observed_axes: axes.clone(), required_axes: axes.clone(), artifact_checks: 12,
                    required_artifact_checks: 1, whea_available: true, other_coverage_complete: true,
                    duration_ms: 30_000, required_duration_ms: 30_000, started_at_ms: 100, finished_at_ms: 30_100,
                }, &serde_json::json!({"sampleCount": 10, "workloadEvidence": true,
                    "artifactChecks": 12, "wheaAvailable": true})).map_err(|error| error.to_string())
            }
        }
        for (phase, changed) in [("applying", false), ("completed", false), ("completed", true)] {
            let (temp, store) = prepared_store();
            let candidate = tuning_checkpoint::run_candidate(&store, &mut Reader, &mut Windows,
                &identity(), &binding(), 1, "checkpoint-1", 31_000).unwrap();
            store.publish(&candidate).unwrap();
            // Test-only policy assertion. Production never calls this method.
            store.enable_accepted_tuple_recovery().unwrap();
            let journal = AutoOcJournalStore::new(temp.0.clone()).unwrap();
            journal.write(&serde_json::json!({
                "schemaVersion": 1, "runId": "run-7", "deviceKey": "pci:0x8086:0xe20b@3:0.0",
                "phase": phase, "attempt": 0, "targetMhz": 50, "lastVerifiedMhz": 0,
                "stockPowerLimit": 140.0, "stockTempLimit": 85.0, "stockFanMode": "auto",
                "startedAt": "2026-12-08T00:00:00Z", "updatedAt": "2026-12-08T00:00:01Z"
            })).unwrap();
            let admissions = WriteAdmissions::new();
            let leases = RunnerLeases::new();
            leases.issue("stability-7").unwrap();
            let request = request("takeover-selection");
            assert!(matches!(record_takeover_intent(&store, &leases, &request).unwrap(), TakeoverIntent::Recorded(_)));
            let TakeoverBegin::Ready(record) = drain_takeover(&store, &admissions, &request).unwrap()
                else { panic!("the empty drain must finish") };
            let identity_reads = Cell::new(0);
            let mut io = FakeIo::honest();
            let result = settle_takeover_with_journal(&store, &journal, &leases, &admissions,
                &request, record, || {
                    identity_reads.set(identity_reads.get() + 1);
                    let mut current = identity();
                    if changed { current.capability_fingerprint = "c".repeat(64); }
                    Ok(current)
                }, |tuple| restore_and_verify(&mut io, tuple)).unwrap();
            if changed {
                assert!(matches!(result, TakeoverStep::Blocked { .. }));
                assert!(io.written.is_empty());
            } else {
                let TakeoverStep::Settled(record) = result else { panic!("eligible restore must settle") };
                assert_eq!(record.recovery.unwrap().authority,
                    if phase == "completed" { "checkpoint" } else { "pre-sweep-baseline" });
                assert_eq!(io.written, vec![tuple()]);
            }
            assert_eq!(identity_reads.get(), usize::from(phase == "completed"));
        }
    }

    #[test]
    fn a_mismatched_read_back_keeps_the_takeover_and_blocks_tuning() {
        let (_temp, store) = prepared_store();
        let admissions = WriteAdmissions::new();
        let leases = RunnerLeases::new();
        let _lease = leases.issue("stability-7").unwrap();
        let mut io = FakeIo { written: Vec::new(), mismatch: Some(Axis::Vram) };
        let step = run_takeover(&store, &leases, &admissions, &request("takeover-1"), |tuple| restore_and_verify(&mut io, tuple)).unwrap();
        let TakeoverStep::Blocked { record, .. } = step else { panic!("expected blocked, got {step:?}") };
        assert_eq!(record.phase, TakeoverPhase::Failed);
        assert!(!record.may_clear());
        assert!(store.takeover().unwrap().unwrap().blocks_tuning(), "evidence is retained");
    }

    #[test]
    fn an_incomplete_baseline_blocks_without_a_write() {
        let temp = Temp::new();
        let store = TuningCheckpointStore::new(temp.0.clone()).unwrap();
        let admissions = WriteAdmissions::new();
        let leases = RunnerLeases::new();
        let _lease = leases.issue("stability-7").unwrap();
        let mut io = FakeIo::honest();
        let step = run_takeover(&store, &leases, &admissions, &request("takeover-1"), |tuple| restore_and_verify(&mut io, tuple)).unwrap();
        let TakeoverStep::Blocked { reason, .. } = step else { panic!("expected blocked, got {step:?}") };
        assert!(reason.contains("no recovery target"));
        assert!(io.written.is_empty());
    }

    #[test]
    fn a_second_takeover_is_busy_while_the_first_is_unresolved() {
        let (_temp, store) = prepared_store();
        let admissions = WriteAdmissions::new();
        let leases = RunnerLeases::new();
        let _lease = leases.issue("stability-7").unwrap();
        let in_flight = admissions.admit().unwrap();
        let mut io = FakeIo::honest();
        run_takeover(&store, &leases, &admissions, &request("takeover-1"), |tuple| restore_and_verify(&mut io, tuple)).unwrap();
        // The first drain is still open with an unknown write.
        let step = run_takeover(&store, &leases, &admissions, &request("takeover-2"), |tuple| restore_and_verify(&mut io, tuple)).unwrap();
        assert!(matches!(step, TakeoverStep::Blocked { .. } | TakeoverStep::DrainTimeout(_)));
        in_flight.complete();
    }

    #[test]
    fn mediation_is_skipped_without_a_run_and_refused_after_a_takeover() {
        let temp = Temp::new();
        let store = TuningCheckpointStore::new(temp.0.clone()).unwrap();
        let leases = RunnerLeases::new();
        let args = wire::encode_json(&serde_json::json!([0, {"powerLimitW": 100.0}])).unwrap();
        assert!(MediationTicket::begin(&store, &leases, "apply-settings", &args, 5).unwrap().is_none());
        let (_temp, store) = prepared_store();
        store.record_takeover(&TakeoverRecord::new("takeover-1", "run-7", 2,
            TakeoverReason::LivenessTimeout, 10).unwrap()).unwrap();
        // A takeover owns the card: the runner write is refused, not mediated.
        let refusal = MediationTicket::begin(&store, &leases, "apply-settings", &args, 5).unwrap_err();
        assert!(refusal.contains("stale-run:takeover-in-progress"), "{refusal}");
    }

    #[test]
    fn a_revoked_run_refuses_a_mediated_apply_even_without_a_presented_lease() {
        let (_temp, store) = prepared_store();
        let leases = RunnerLeases::new();
        let _lease = leases.issue("run-7").unwrap();
        leases.revoke("run-7", "liveness-timeout", 10).unwrap();
        let args = wire::encode_json(&serde_json::json!([0, {"gpuFreqOffsetMhz": 150.0}])).unwrap();
        // The durable record names the run, so the legacy no-lease payload is
        // still fenced against the live lease book.
        let refusal = MediationTicket::begin(&store, &leases, "apply-settings", &args, 5).unwrap_err();
        assert!(refusal.contains("stale-run:revoked"), "{refusal}");
    }

    #[test]
    fn a_presented_lease_must_be_current_and_well_formed() {
        let (_temp, store) = prepared_store();
        let leases = RunnerLeases::new();
        let lease = leases.issue("run-7").unwrap();
        let payload = |lease: Value| wire::encode_json(&serde_json::json!(
            [0, {"gpuFreqOffsetMhz": 150.0}, {"runnerLease": lease}])).unwrap();
        // The current lease mediates the write.
        assert!(MediationTicket::begin(&store, &leases,
            "apply-settings", &payload(serde_json::json!({"runId": "run-7", "generation": lease.generation})), 5)
            .unwrap().is_some());
        // A forged generation is refused by the live book.
        let refusal = MediationTicket::begin(&store, &leases, "apply-settings",
            &payload(serde_json::json!({"runId": "run-7", "generation": 99})), 5).unwrap_err();
        assert!(refusal.contains("stale-run:generation-mismatch"), "{refusal}");
        // An unknown run cannot borrow authority.
        let refusal = MediationTicket::begin(&store, &leases, "apply-settings",
            &payload(serde_json::json!({"runId": "run-9", "generation": 1})), 5).unwrap_err();
        assert!(refusal.contains("stale-run:lease-missing"), "{refusal}");
        // A malformed lease is refused, never treated as absent.
        let refusal = MediationTicket::begin(&store, &leases, "apply-settings",
            &payload(serde_json::json!({"runId": "run-7"})), 5).unwrap_err();
        assert!(refusal.contains("no generation"), "{refusal}");
        // After revocation the same presented lease is stale.
        leases.revoke("run-7", "liveness-timeout", 10).unwrap();
        let refusal = MediationTicket::begin(&store, &leases, "apply-settings",
            &payload(serde_json::json!({"runId": "run-7", "generation": lease.generation})), 5).unwrap_err();
        assert!(refusal.contains("stale-run:revoked"), "{refusal}");
    }

    #[test]
    fn the_renderer_apply_shape_with_a_runner_lease_is_classified_and_then_mediated() {
        use arc_power_tauri::backend::services::native_apply_transaction_candidate;
        let (_temp, store) = prepared_store();
        let leases = RunnerLeases::new();
        let lease = leases.issue("run-7").unwrap();
        let expected = serde_json::json!({
            "deviceKey": "pci:0x00008086:0x0000e20b@3:0.0",
            "physicalTarget": {
                "deviceKey": "pci:0x00008086:0x0000e20b@3:0.0",
                "pciVendorId": "0x00008086", "pciDeviceId": "0x0000e20b",
                "bdf": {"bus": 3, "device": 0, "function": 0},
                "luid": "0x00000001:0x00000002",
            },
        });
        let payload = |lease: Value| wire::encode_json(&serde_json::json!(
            [0, {"gpuFreqOffsetMhz": 25}, {"expectedTarget": expected, "runnerLease": lease}])).unwrap();
        // The exact renderer shape: proof and lease in the third argument.
        // The classifier must claim it before mediation can see it; the old
        // strict opts check declined here and the write fell to the broker.
        let args = payload(serde_json::json!({"runId": "run-7", "generation": lease.generation}));
        assert!(native_apply_transaction_candidate(&args),
            "the apply classifier must admit the runner lease");
        let ticket = MediationTicket::begin(&store, &leases, "apply-settings", &args, 5).unwrap()
            .expect("a classified payload is mediated");
        ticket.complete(WriteOutcome::Completed, Some(&tuple()), 20);
        // A malformed lease is still claimed, then refused by mediation -
        // never treated as absent.
        let malformed = payload(serde_json::json!({"runId": "run-7"}));
        assert!(native_apply_transaction_candidate(&malformed));
        let refusal = MediationTicket::begin(&store, &leases, "apply-settings", &malformed, 5).unwrap_err();
        assert!(refusal.contains("no generation"), "{refusal}");
    }

    #[test]
    fn an_unreadable_checkpoint_refuses_a_mediated_apply() {
        let temp = Temp::new();
        std::fs::write(temp.0.join("tuning-checkpoint.json"), b"{not json").unwrap();
        let store = TuningCheckpointStore::new(temp.0.clone()).unwrap();
        let leases = RunnerLeases::new();
        let args = wire::encode_json(&serde_json::json!([0, {"gpuFreqOffsetMhz": 150.0}])).unwrap();
        let refusal = MediationTicket::begin(&store, &leases, "apply-settings", &args, 5).unwrap_err();
        assert!(refusal.contains("unreadable"), "{refusal}");
    }

    struct FakeBoot {
        evidence: arc_power_tauri::backend::tuning_checkpoint::BootRetestEvidence,
        log: Vec<&'static str>,
        restore: Result<(), &'static str>,
        settle: Result<(), &'static str>,
        clear: Result<(), &'static str>,
    }

    impl BootRetestIo for FakeBoot {
        fn evidence(&mut self) -> arc_power_tauri::backend::tuning_checkpoint::BootRetestEvidence {
            self.evidence.clone()
        }
        fn restore_pre_tuple(&mut self, _pre: &arc_power_tauri::backend::tuning_checkpoint::RawTuple)
            -> Result<(), String> {
            self.log.push("restore");
            self.restore.map_err(str::to_owned)
        }
        fn settle_restore(&mut self) -> Result<(), String> {
            self.log.push("settle");
            let result = self.settle.map_err(str::to_owned);
            if result.is_ok() { self.evidence.transaction = None; }
            result
        }
        fn clear_exact(&mut self) -> Result<(), String> {
            self.log.push("clear");
            let result = self.clear.map_err(str::to_owned);
            if result.is_ok() { self.evidence.transaction = None; }
            result
        }
    }

    #[test]
    fn boot_clear_keeps_the_terminal_outcome_of_the_phase_it_found() {
        use arc_power_tauri::backend::tuning_checkpoint::{RetestPhase, RetestTerminalOutcome};
        assert_eq!(boot_terminal_outcome(RetestPhase::CommittedSuccess, false),
            Some(RetestTerminalOutcome::Committed));
        assert_eq!(boot_terminal_outcome(RetestPhase::Restoring, true),
            Some(RetestTerminalOutcome::Restored));
        for (phase, restored) in [(RetestPhase::Intent, false), (RetestPhase::Applying, false),
            (RetestPhase::Running, false), (RetestPhase::Restoring, false)] {
            assert_eq!(boot_terminal_outcome(phase, restored), None, "{phase:?}");
        }
    }

    fn fake_boot(phase: arc_power_tauri::backend::tuning_checkpoint::RetestPhase) -> FakeBoot {
        use arc_power_tauri::backend::tuning_checkpoint::{
            BootJournalEvidence, BootRetestEvidence, BootRetestTransaction,
        };
        FakeBoot {
            evidence: BootRetestEvidence {
                document_readable: true,
                transaction: Some(BootRetestTransaction {
                    run_id: "retest-run".into(), phase, restored_read: false,
                    pre_tuple: tuple(), device_match: true,
                }),
                journal: BootJournalEvidence::None,
                takeover_blocks: false,
            },
            log: Vec::new(), restore: Ok(()), settle: Ok(()), clear: Ok(()),
        }
    }

    #[test]
    fn boot_retest_restores_uncommitted_and_clears_committed_without_rollback() {
        use arc_power_tauri::backend::tuning_checkpoint::RetestPhase;
        // Uncommitted work restores and settles, then a repeated boot is a no-op.
        let mut uncommitted = fake_boot(RetestPhase::Running);
        assert_eq!(run_boot_retest_reconciliation(&mut uncommitted).unwrap(), BootRetestOutcome::Restored);
        assert_eq!(uncommitted.log, ["restore", "settle"]);
        assert_eq!(run_boot_retest_reconciliation(&mut uncommitted).unwrap(), BootRetestOutcome::Nothing);
        assert_eq!(uncommitted.log, ["restore", "settle"], "idempotent across boots");
        // A committed success is only cleared: the pre-tuple is never written back.
        let mut committed = fake_boot(RetestPhase::CommittedSuccess);
        assert_eq!(run_boot_retest_reconciliation(&mut committed).unwrap(), BootRetestOutcome::Cleared);
        assert_eq!(committed.log, ["clear"]);
        assert_eq!(run_boot_retest_reconciliation(&mut committed).unwrap(), BootRetestOutcome::Nothing);
    }

    #[test]
    fn boot_retest_preserves_conflicts_and_retries_a_failed_restore() {
        use arc_power_tauri::backend::tuning_checkpoint::{
            BootJournalEvidence, BootRetestBlock, RetestPhase,
        };
        // A pending journal, an unresolved takeover or an unreadable record
        // blocks with nothing acted on and both records kept.
        let mut conflict = fake_boot(RetestPhase::Running);
        conflict.evidence.journal = BootJournalEvidence::Pending { run_id: Some("retest-run".into()) };
        assert_eq!(run_boot_retest_reconciliation(&mut conflict).unwrap(),
            BootRetestOutcome::Blocked(BootRetestBlock::Conflict));
        assert!(conflict.log.is_empty());
        assert!(conflict.evidence.transaction.is_some());
        let mut unreadable = fake_boot(RetestPhase::Running);
        unreadable.evidence.document_readable = false;
        assert_eq!(run_boot_retest_reconciliation(&mut unreadable).unwrap(),
            BootRetestOutcome::Blocked(BootRetestBlock::Unreadable));
        assert!(unreadable.log.is_empty());
        // A restore that cannot be verified keeps the record for the next boot.
        let mut failing = fake_boot(RetestPhase::Applying);
        failing.restore = Err("read-back mismatch");
        assert!(run_boot_retest_reconciliation(&mut failing).is_err());
        assert_eq!(failing.log, ["restore"], "never settles an unverified restore");
        assert!(failing.evidence.transaction.is_some(), "evidence is preserved");
        failing.restore = Ok(());
        assert_eq!(run_boot_retest_reconciliation(&mut failing).unwrap(), BootRetestOutcome::Restored);
        assert_eq!(failing.log, ["restore", "restore", "settle"]);
    }

    #[test]
    fn a_schema_one_checkpoint_enters_migration_and_offer_from_status() {
        use arc_power_tauri::backend::tuning_checkpoint::{
            self, Axis, HostWindowFacts, RawTuple, RetestOfferGates, StabilityWindow,
            StabilityWindowRunner, TupleReader,
        };
        use std::collections::BTreeSet;
        struct Reader;
        impl TupleReader for Reader {
            fn read_complete_tuple(&mut self) -> Result<RawTuple, String> { Ok(tuple()) }
        }
        struct Windows;
        impl StabilityWindowRunner for Windows {
            fn run_qualifying_window(&mut self, identity: &CheckpointIdentity,
                binding: &CheckpointBinding, axes: &BTreeSet<Axis>) -> Result<StabilityWindow, String> {
                tuning_checkpoint::qualify_host_window(HostWindowFacts {
                    window_id: "fake-window".into(), identity: identity.clone(), binding: binding.clone(),
                    observed_axes: axes.clone(), required_axes: axes.clone(), artifact_checks: 12,
                    required_artifact_checks: 1, whea_available: true, other_coverage_complete: true,
                    duration_ms: 30_000, required_duration_ms: 30_000, started_at_ms: 100, finished_at_ms: 30_100,
                }, &serde_json::json!({"sampleCount": 10, "workloadEvidence": true,
                    "artifactChecks": 12, "wheaAvailable": true})).map_err(|error| error.to_string())
            }
        }
        let (_temp, store) = prepared_store();
        let candidate = tuning_checkpoint::run_candidate(&store, &mut Reader, &mut Windows,
            &identity(), &binding(), 1, "checkpoint-1", 31_000).unwrap();
        store.publish(&candidate).unwrap();
        assert_eq!(store.read().unwrap().unwrap().schema_version, 1, "starts from schema 1");
        let gates = RetestOfferGates { recovery_settled_verified: true, pre_tuple_complete: true,
            flight_free: true, admission_proven: true, candidate_eligible: true };
        // The production status path, not a direct migration call, must
        // migrate the exact document and issue the offer.
        let status = retest_status_from_store(&store, gates);
        assert_eq!(status["state"], serde_json::json!("available"), "{status}");
        let document = store.read().unwrap().unwrap();
        assert_eq!(document.schema_version, 2);
        assert!(document.retest.unwrap().offer.is_some());
        // Both terminal outcomes stay visible on the same production path
        // instead of collapsing to "consumed".
        let offer_id = status["offerId"].clone();
        for (outcome, expected) in [("committed", "committed"), ("restored", "restored")] {
            let mut raw = serde_json::to_value(store.read().unwrap().unwrap()).unwrap();
            raw["retest"]["terminal"] = serde_json::json!({
                "outcome": outcome,
                "candidateDigest": candidate.tuple.digest(),
                "offerId": offer_id,
                "atMs": 1234,
            });
            std::fs::write(store.path(), serde_json::to_vec(&raw).unwrap()).unwrap();
            assert_eq!(retest_status_from_store(&store, gates),
                serde_json::json!({"state": expected}));
        }
    }

    #[test]
    fn a_mediated_apply_persists_its_intent_before_dispatch_and_accounts_for_it() {
        let (_temp, store) = prepared_store();
        let leases = RunnerLeases::new();
        let args = wire::encode_json(&serde_json::json!([0, {"gpuFreqOffsetMhz": 150.0}])).unwrap();
        let ticket = MediationTicket::begin(&store, &leases, "apply-settings", &args, 5).unwrap()
            .expect("a checkpointed run mediates the write");
        assert_eq!(ticket.intent().generation, 1);
        assert!(store.current().unwrap().ledger.pending.is_some());
        ticket.complete(WriteOutcome::Completed, Some(&tuple()), 20);
        let document = store.current().unwrap();
        assert!(document.ledger.pending.is_none());
        assert_eq!(document.ledger.records.len(), 1);
    }
}
