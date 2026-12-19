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
        select_recovery_target, DrainOutcome, DrainReport, RunnerLeases,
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

/// The tuple IO that runs INSIDE the held gates: the write is the ordinary
/// inline patch lane and every axis proof is one identity-bound read.
pub struct GatedTupleIo<'a> {
    pub broker: &'a std::sync::Arc<crate::Broker>,
    pub target: RecoveryTarget,
    pub held: HeldWriteGates,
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

/// Run one takeover after the caller has finished the run and taken the single
/// recovery admission. The admission (and its GPU write gates) is the caller's
/// to hold until this returns and the decision is durable.
///
/// The sequence is fixed: revoke the lease, durably record the intent, close
/// admission, drain (bounded), select a target, restore, verify every axis,
/// record, and only then clear.
pub fn run_takeover(
    store: &TuningCheckpointStore,
    leases: &RunnerLeases,
    admissions: &WriteAdmissions,
    request: &TakeoverRequest<'_>,
    restore: impl FnOnce(&RawTuple) -> arc_power_tauri::backend::tuning_takeover::RestoreVerification,
) -> Result<TakeoverStep, String> {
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
            return Ok(TakeoverStep::Blocked { record,
                reason: format!("the takeover intent could not be recorded: {error}") });
        }
    }
    let _ = leases.mark_takeover(request.lease_run_id, request.takeover_id);
    // 3. Close admission and drain every already-admitted operation.
    if !admissions.begin_drain() {
        return Ok(TakeoverStep::Blocked { record,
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
    record = store.record_takeover_drain(request.takeover_id, report)
        .map_err(|error| format!("the takeover drain could not be recorded: {error}"))?;
    if !matches!(outcome, DrainOutcome::Drained) {
        // An unknown write keeps the block: no restore is issued.
        return Ok(TakeoverStep::DrainTimeout(record));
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
    /// `None` means there is nothing to mediate (no run, no checkpointed axis,
    /// or a takeover owns the write). An error means the caller must NOT
    /// dispatch: the write could not be made recoverable.
    pub fn begin(store: &'a TuningCheckpointStore, channel: &str, args: &Value, at_ms: u64)
        -> Result<Option<Self>, String> {
        let document = match store.read() { Ok(Some(document)) => document, _ => return Ok(None) };
        if let Some(takeover) = document.takeover.as_ref().filter(|takeover| takeover.blocks_tuning()) {
            // A takeover owns the card: a runner write is stale work and must
            // not reach the setter. The takeover's own restore runs inline
            // under its gates, never through this worker.
            return Err(format!("stale-run:takeover-in-progress runId={} takeoverId={}",
                takeover.run_id, takeover.takeover_id));
        }
        let Some(pre_sweep) = document.pre_sweep.as_ref() else { return Ok(None) };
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
        let args = wire::encode_json(&serde_json::json!([0, {"powerLimitW": 100.0}])).unwrap();
        assert!(MediationTicket::begin(&store, "apply-settings", &args, 5).unwrap().is_none());
        let (_temp, store) = prepared_store();
        store.record_takeover(&TakeoverRecord::new("takeover-1", "run-7", 2,
            TakeoverReason::LivenessTimeout, 10).unwrap()).unwrap();
        // A takeover owns the card: the runner write is refused, not mediated.
        let refusal = MediationTicket::begin(&store, "apply-settings", &args, 5).unwrap_err();
        assert!(refusal.contains("stale-run:takeover-in-progress"), "{refusal}");
    }

    #[test]
    fn a_mediated_apply_persists_its_intent_before_dispatch_and_accounts_for_it() {
        let (_temp, store) = prepared_store();
        let args = wire::encode_json(&serde_json::json!([0, {"gpuFreqOffsetMhz": 150.0}])).unwrap();
        let ticket = MediationTicket::begin(&store, "apply-settings", &args, 5).unwrap()
            .expect("a checkpointed run mediates the write");
        assert_eq!(ticket.intent().generation, 1);
        assert!(store.current().unwrap().ledger.pending.is_some());
        ticket.complete(WriteOutcome::Completed, Some(&tuple()), 20);
        let document = store.current().unwrap();
        assert!(document.ledger.pending.is_none());
        assert_eq!(document.ledger.records.len(), 1);
    }
}
