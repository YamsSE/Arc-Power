//! Native owner of every privileged tuning recovery.
//!
//! One admission decides who may read or write the GPU's tuning: boot
//! recovery, a shutdown restore, a WebView-fault restore, an interactive
//! reset, or a finished Stability Lab run's revert. `NativeRecovery::admit`
//! takes the runtime's single `RecoveryFlight` gate and `RecoverySession`
//! carries that owner, gate and sequence for the whole action, so a new run
//! can never start inside a recovery and two recoveries can never overlap.
//! `BrokerHardware` performs the privileged steps - an identity-bound read,
//! the driver's whole-device reset, the per-control patch and a bounded wait -
//! behind the same apply locks/FIFO every other write uses.
//!
//! It never runs during a mock session: every write/read arm refuses a mock
//! host before it touches the broker. The driver reset is never submitted to
//! the shared `native_apply_worker`: `acquire_internal` is non-reentrant, and
//! the reset owns its own FIFO turn (it acquires `reset-to-defaults`
//! internally). Submitting it to the worker would either deadlock on that turn
//! or run two writers.
//!
//! The owner is built before `Broker` exists, so it is attached after the
//! broker's `Arc` is created. Until then every admission and every write
//! method fails closed; the host admits boot recovery immediately after
//! attachment and a revert only runs after a finished run.

use crate::Broker;
use arc_power_tauri::backend::{
    apply_lock,
    auto_oc::{journal_pending, manual_zero_stock_lease, Journal},
    auto_oc_journal::{AutoOcJournalStore, ManualLeaseAdoption, RecoveryAuthority},
    recovery_transaction::{GateFailure, RecoveryGates, RecoveryReply},
    settings_patch,
    gpu_capabilities::{self, DriverReset},
    gpu_devices,
    platform_context,
    services,
    stability_runtime::{
        RecoveryFlight, RecoveryOwner, RevertPlan, RevertTarget, RevertVerification, TuningSafetyIo,
    },
    tuning_lkg::{self, LkgEntry, LkgTuple, TuningLkgStore},
    tuning_recovery::{
        self, prove_stock, restore_lkg, restore_stock, HeldWriteGates, RecoveryEvidence,
        RecoveryHardware, RecoveryTarget, StockVerdict,
    },
    vf_curve::VfCurvePoint,
};
use serde_json::{json, Value};
use std::{
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc, Arc, Mutex, OnceLock, Weak,
    },
    time::Duration,
};

/// The finalize task must never hang a shutdown or a boot path. The worker
/// keeps its own FIFO turn; this is only the caller's bound, and a timeout is
/// reported as a failed revert with the lease kept.
pub const REVERT_DEADLINE_MS: u64 = 20_000;

fn revert_deadline() -> Duration { Duration::from_millis(REVERT_DEADLINE_MS) }

/// The note a stock-fallback revert reports: the recorded LKG tuple could not be
/// proven on the card, so the owner returned it to - and proved it at - the
/// driver's own defaults. A verified fallback is a SUCCESSFUL revert, never a
/// failure, and this note says which end state the card is in.
pub const STOCK_FALLBACK_NOTE: &str =
    "the driver re-solved the last verified curve; the card was reset to driver defaults";

/// The dedicated reset thread is not the shared apply worker. This fence is
/// set before the thread starts and cleared only when the actual reset STOPS,
/// so a timed-out caller and a shutdown never let a second run sample a card
/// that is still being written.
static REVERT_WRITE_IN_FLIGHT: AtomicBool = AtomicBool::new(false);

/// Monotonic admission counter. Every recovery action is stamped with it, so
/// the diagnostics log pairs an admission with its release and names the owner
/// that is still holding the gate.
static RECOVERY_SEQUENCE: AtomicU64 = AtomicU64::new(0);

pub fn write_in_flight() -> bool { REVERT_WRITE_IN_FLIGHT.load(Ordering::SeqCst) }

pub(crate) struct ResetWriteFence;

impl ResetWriteFence {
    fn acquire() -> Result<Self, String> {
        if REVERT_WRITE_IN_FLIGHT.swap(true, Ordering::SeqCst) {
            return Err("a tuning revert write is already in flight".into());
        }
        Ok(Self)
    }
}

impl Drop for ResetWriteFence {
    fn drop(&mut self) { REVERT_WRITE_IN_FLIGHT.store(false, Ordering::SeqCst); }
}

/// Boot recovery owns the same fence as the in-process finalizer: a direct
/// reset must keep starts refused until the write actually stops.
pub(crate) fn acquire_write_fence() -> Result<ResetWriteFence, String> {
    ResetWriteFence::acquire()
}

/// Every write path refuses a mock host before touching the broker. Kept pure
/// so the refusal is testable without constructing a Broker.
fn refuse_mock(mock_mode: bool) -> Result<(), String> {
    if mock_mode { Err("mock host".into()) } else { Ok(()) }
}

fn now_iso() -> String {
    platform_context::clock_snapshot().map(|clock| clock.now_iso)
        .unwrap_or_else(|_| "1970-01-01T00:00:00.000Z".into())
}

/// The journal record a revert lease writes. Phase `applying` for as long as
/// the revert is pending; the tuple is the plan's intended end state. Stock is
/// the all-zero/absent tuple, which is exactly what `recovery_action`'s manual
/// branch expects for a stock reset.
fn lease_document(plan: &RevertPlan) -> Value {
    let now = now_iso();
    let (freq, power, volt, vram): (Option<f64>, Option<f64>, Option<f64>, Option<f64>) =
        match plan.target() {
            RevertTarget::Stock => (Some(0.0), None, None, None),
            // An LKG lease is written by `lkg_lease_document`, which records the
            // tuple the card must return to. This zero/None shape stays total
            // for a stock plan only.
            RevertTarget::Lkg => (None, None, None, None),
        };
    let document = json!({
        "schemaVersion": 2,
        "runId": plan.run_id(),
        "deviceKey": plan.device_key(),
        "phase": "applying",
        "attempt": 0,
        "targetMhz": 0,
        "lastVerifiedMhz": 0,
        "stage": "manual",
        "stockFreqOffsetMhz": freq,
        "stockPowerLimit": power,
        "stockVoltOffsetRaw": volt,
        "stockVramFreqOffset": vram,
        "stockTempLimit": Value::Null,
        "stockFanMode": Value::Null,
        "startedAt": now,
        "updatedAt": now,
    });
    document
}

/// The durable lease an LKG revert writes BEFORE its writes.
///
/// It records the tuple the card must be returned to, so a crash between the
/// two applies leaves boot recovery the same end state the finalizer was
/// writing. The fan mode is deliberately absent: the schema-2 manual record
/// refuses `stockFanMode` (recovery cannot compare it), so the LKG store stays
/// the authority for the full tuple and the lease carries what a boot restore
/// can express.
fn lkg_lease_document(plan: &RevertPlan, entry: &LkgEntry) -> Value {
    let now = now_iso();
    let tuple = entry.tuple();
    let mut document = json!({
        "schemaVersion": 2,
        "runId": plan.run_id(),
        "deviceKey": plan.device_key(),
        "phase": "applying",
        "attempt": 0,
        "targetMhz": 0,
        "lastVerifiedMhz": 0,
        "stage": "manual",
        "stockTempLimit": Value::Null,
        "stockFanMode": Value::Null,
        "startedAt": now,
        "updatedAt": now,
    });
    if let Some(map) = document.as_object_mut() {
        // An unreadable control at record time is absent from the lease: it is
        // never invented as a zero the card must be forced back to.
        if let Some(value) = tuple.power_limit_raw { map.insert("stockPowerLimit".into(), json!(value)); }
        if let Some(value) = tuple.volt_offset_raw { map.insert("stockVoltOffsetRaw".into(), json!(value)); }
        if let Some(value) = tuple.core_offset_mhz { map.insert("stockFreqOffsetMhz".into(), json!(value)); }
        if let Some(value) = tuple.vram_freq_raw { map.insert("stockVramFreqOffset".into(), json!(value)); }
        if let Some(curve) = &tuple.vf_curve { map.insert("stockVfCurve".into(), json!(curve)); }
    }
    document
}

/// The durable lease a Tuning-page apply writes BEFORE its setter. Its stock
/// target is the zero/None tuple, exactly like the finalizer's stock lease, so
/// boot recovery treats it as a whole-device stock restore.
pub(crate) fn manual_apply_lease_document(run_id: &str, device_key: &str) -> Value {
    let now = now_iso();
    json!({
        "schemaVersion": 2,
        "runId": run_id,
        "deviceKey": device_key,
        "phase": "applying",
        "attempt": 0,
        "targetMhz": 0,
        "lastVerifiedMhz": 0,
        "stage": "manual",
        "stockFreqOffsetMhz": 0.0,
        "startedAt": now,
        "updatedAt": now,
    })
}

/// The diagnostics label for one recovery owner.
pub(crate) fn recovery_owner_label(owner: &RecoveryOwner) -> &'static str {
    match owner {
        RecoveryOwner::BootRecovery => "boot",
        RecoveryOwner::ShutdownRecovery => "shutdown",
        RecoveryOwner::WebViewFaultRecovery => "webview2-process-failed",
        RecoveryOwner::InteractiveReset => "interactive-reset",
        RecoveryOwner::RecoveredRetest => "recovered-retest",
        RecoveryOwner::RunRevert(_) => "run-revert",
    }
}

/// Who may consume the pending journal record for an owner. Boot recovery and
/// a clean shutdown own a manual tuning-revert/manual-apply lease: the run
/// finalizer owns it while this process is alive, so a renderer fault, an
/// interactive reset and a run revert leave it for whoever can still act.
fn recovery_authority(owner: &RecoveryOwner) -> RecoveryAuthority {
    match owner {
        RecoveryOwner::BootRecovery => RecoveryAuthority::Boot,
        RecoveryOwner::ShutdownRecovery => RecoveryAuthority::Shutdown,
        _ => RecoveryAuthority::NonBoot,
    }
}

/// One admitted recovery action.
///
/// The session holds the ONE admission `RecoveryFlight` (dropped only when the
/// action's decision is durable) together with the owner that took it and a
/// sequence number that makes the action attributable. Every recovery path -
/// boot, shutdown, a WebView fault, an interactive reset and a run revert -
/// goes through this type, so "who may touch the GPU's tuning" has exactly one
/// answer.
pub struct RecoverySession {
    owner: RecoveryOwner,
    sequence: u64,
    /// `None` means this action holds no gate of its own: a mock host runs no
    /// recovery at all, and a run revert is already gated by the runtime's own
    /// flight (re-admitting it here would refuse our own revert).
    flight: Option<RecoveryFlight>,
}

impl RecoverySession {
    pub fn sequence(&self) -> u64 { self.sequence }
    /// The diagnostics label of the owner that admitted this action.
    pub fn reason(&self) -> &'static str { recovery_owner_label(&self.owner) }
    /// The journal authority this action may consume under.
    pub fn authority(&self) -> RecoveryAuthority { recovery_authority(&self.owner) }
}

impl Drop for RecoverySession {
    fn drop(&mut self) {
        let Some(flight) = self.flight.take() else { return; };
        // Release the gate FIRST, then say so: the log line must never claim a
        // gate is free while the guard is still held.
        drop(flight);
        crate::append_diagnostic("auto-oc.log", &format!(
            "{} pid={} event=recovery-release seq={} owner={}",
            crate::wall_clock_ms(), std::process::id(), self.sequence, self.reason(),
        ));
    }
}

#[derive(Clone)]
pub struct NativeRecovery {
    broker: Arc<OnceLock<Weak<Broker>>>,
    /// The manual lease this finalizer owns. Verify/complete are conditional
    /// on this identity, not on whichever record happens to be on disk.
    current_lease: Arc<Mutex<Option<(String, String)>>>,
}

impl NativeRecovery {
    pub fn new() -> Self {
        Self { broker: Arc::new(OnceLock::new()), current_lease: Arc::new(Mutex::new(None)) }
    }

    /// Attach the broker once it exists. The host wires the runtime before it
    /// can hold an `Arc<Broker>`; the seam is a no-op until this runs. A weak
    /// handle avoids a Broker -> runtime -> seam -> Broker strong cycle.
    pub fn attach(&self, broker: Arc<Broker>) { let _ = self.broker.set(Arc::downgrade(&broker)); }

    /// The attached host, or a fail-closed error. Attachment only: admission
    /// is not a write, so a mock host may still be admitted (it gets a session
    /// that holds no gate and whose writes all refuse).
    fn host(&self) -> Result<Arc<Broker>, String> {
        self.broker.get()
            .ok_or_else(|| "the recovery owner is not attached".to_owned())?
            .upgrade()
            .ok_or_else(|| "the recovery owner's host is gone".to_owned())
    }

    fn live(&self) -> Result<Arc<Broker>, String> {
        let broker = self.host()?;
        refuse_mock(broker.mock_mode)?;
        Ok(broker)
    }

    /// Admit one recovery through the runtime's single gate. The gate is the
    /// SAME one a Stability run start takes, so a start can never slip into a
    /// recovery and a second recovery can never begin inside the first.
    ///
    /// A run revert is not re-admitted: the runtime took the flight before it
    /// spawned the finalize task, and taking it again would refuse our own
    /// revert. The returned session still records that owner and sequence.
    ///
    /// The caller owns the returned session for the WHOLE action and drops it
    /// only after the decision is durable (journal cleared, or kept+logged).
    pub fn admit(&self, owner: RecoveryOwner) -> Result<RecoverySession, String> {
        let broker = self.host()?;
        let flight = if broker.mock_mode {
            None
        } else {
            match &owner {
                RecoveryOwner::RunRevert(_) => None,
                _ => {
                    let stability = broker.stability.as_ref()
                        .ok_or_else(|| "this host has no recovery gate".to_owned())?;
                    Some(stability.begin_external_recovery(owner.clone())?)
                }
            }
        };
        let sequence = RECOVERY_SEQUENCE.fetch_add(1, Ordering::SeqCst) + 1;
        // A mock host admits nothing (it has no gate and no write path), so it
        // writes no diagnostics line either.
        if !broker.mock_mode {
            crate::append_diagnostic("auto-oc.log", &format!(
                "{} pid={} event=recovery-admit seq={sequence} owner={} gated={}",
                crate::wall_clock_ms(), std::process::id(), recovery_owner_label(&owner),
                flight.is_some(),
            ));
        }
        Ok(RecoverySession { owner, sequence, flight })
    }

    /// Claim the durable manual-apply lease before a Tuning-page setter runs.
    ///
    /// The lease is evidence, not a gate: the caller still runs the setter. It
    /// is written only when the host is real (mock refuses before any broker
    /// access), no other record is pending (`write_manual_lease` is atomic),
    /// and the current tuple can be read at all - one identity-bound read and
    /// one journal write per apply. The claimed identity is remembered so a
    /// later validated pass can complete exactly this record.
    pub fn claim_manual_apply_lease(&self, physical_target: &Value, device_key: &str)
        -> Result<(), String> {
        let broker = self.live()?;
        if write_in_flight() { return Err("a tuning revert write is already in flight".into()); }
        // The lease's stock target is zero/None; the only tuple we need is the
        // proof that the device is readable before we claim a restore for it.
        services::recovery_state_for_target(physical_target)?;
        let run_id = format!("manual-apply-{}-{}", crate::wall_clock_ms(), std::process::id());
        // A leftover SAME-DEVICE manual lease (a revert that could not be
        // verified, or a crash) must not block this supervised write forever:
        // the incoming zero/None stock lease supersedes it in one atomic write,
        // so the durable evidence is replaced rather than dropped and a crash
        // still restores stock. Another device and a pending sweep refuse.
        let claim = broker.native_store.auto_oc_journal().supersede_manual_lease(
            &manual_apply_lease_document(&run_id, device_key), device_key,
            &|plan_key, record_key| tuning_recovery::same_physical_device(plan_key, record_key))?;
        let mut current = self.current_lease.lock()
            .map_err(|_| "the manual-apply lease owner is unavailable")?;
        *current = Some(claim);
        Ok(())
    }

    /// Write an Auto-OC sweep journal record, first resolving a stale
    /// same-device manual-apply lease that would otherwise refuse it forever.
    ///
    /// The ONLY resolution is the pending zero/None manual-apply record: the
    /// card is returned to stock through the recovery owner (one admission,
    /// bounded worker, identity-bound reset), the adopted record is completed,
    /// and the sweep's restore target is rewritten to that stock tuple so a
    /// crash during the sweep still restores stock. A different device, a
    /// pending sweep or a tuple-bearing manual lease is left to the store's
    /// existing loud refusal.
/// B1 provenance plan (pure): a sweep record carrying a VF restore
/// target, bound to (device, run, start), with the target curve taken
/// from the NATIVE device read -- never from the renderer record. The
/// record's own restoreCurve is only a presence signal, not evidence.
fn sweep_provenance_plan(record: &Value, evidence_state: &Value) -> Option<(String, String, String, Vec<VfCurvePoint>, Option<Vec<VfCurvePoint>>)> {
    let device_key = record.get("deviceKey")?.as_str()?.to_owned();
    let run_id = record.get("runId")?.as_str()?.to_owned();
    let started_at = record.get("startedAt")?.as_str()?.to_owned();
    if device_key.is_empty() || run_id.is_empty() || started_at.is_empty() {
        return None;
    }
    // B1.3: obligations are native-read only. The baseline is the LIVE
    // curve at admission; STOCK is the driver default table. Neither
    // comes from the renderer record (schema-v1 carries no target at
    // all; schema-v2 records STOCK while finally restoring baseline).
    let baseline: Vec<VfCurvePoint> = serde_json::from_value(evidence_state.get("vfCurve")?.clone()).ok()?;
    if baseline.len() < 2 { return None; }
    let stock: Option<Vec<VfCurvePoint>> = evidence_state.get("vfCurveDefault")
        .and_then(|value| serde_json::from_value::<Vec<VfCurvePoint>>(value.clone()).ok())
        .filter(|curve| curve.len() >= 2);
    Some((device_key, run_id, started_at, baseline, stock))
}

/// Explicit admission orchestration (B1.1a/b): the store transaction
/// owns classify-write-begin under one lock; native evidence is
/// gathered outside it and completion revalidates journal identity.
fn admit_sweep_record(
    store: &AutoOcJournalStore, record: &Value,
    evidence: impl FnOnce(&str) -> Option<(Vec<VfCurvePoint>, Option<Vec<VfCurvePoint>>)>,
) -> Result<Value, String> {
    store.admit_sweep_record(record, evidence)
}

/// Post-resolution capture (B1.2): the lease-resolution path calls this
/// after its Ok, reading the verified post-resolution device state and
/// completing (or failing) capture under store revalidation.
fn capture_initial_after_resolution(broker: &Arc<Broker>, store: &AutoOcJournalStore, record: &Value) {
    let (Some(device_key), Some(run_id), Some(started_at)) = (
        record.get("deviceKey").and_then(Value::as_str),
        record.get("runId").and_then(Value::as_str),
        record.get("startedAt").and_then(Value::as_str)) else { return; };
    let evidence = RecoveryTarget::resolve(device_key).ok()
        .and_then(|target| BrokerHardware::new(broker).evidence(&target).ok())
        .and_then(|evidence| Self::sweep_provenance_plan(record, &evidence.state))
        .map(|(_, _, _, baseline, stock)| (baseline, stock));
    let _ = store.complete_restore_capture(device_key, run_id, started_at, evidence);
}

    pub fn write_sweep_journal(&self, record: &Value) -> Result<Value, String> {
        let broker = self.live()?;
        let store = broker.native_store.auto_oc_journal();
        let stage = record.get("stage").and_then(Value::as_str).unwrap_or("");
        let device_key = record.get("deviceKey").and_then(Value::as_str).unwrap_or("");
        let needs_resolution = if stage == "manual" || device_key.is_empty() {
            false
        } else {
            match store.read()? {
                Some(current) if journal_pending(&current)
                    && current.stage.as_deref() == Some("manual")
                    && manual_zero_stock_lease(&current) => {
                    let rows = BrokerHardware::new(&broker).inventory()?;
                    tuning_recovery::same_physical_device_in(
                        &rows, &current.device_key, device_key)
                }
                _ => false,
            }
        };
        if !needs_resolution {
            // B1.1a/b: explicit initial-vs-update admission. Capture runs
            // only on initial admission, after the journal write succeeds
            // and before returning (the caller cannot mutate until then).
            let evidence_record = record.clone();
            let evidence_broker = broker.clone();
            return Self::admit_sweep_record(store, record, move |device_key: &str| {
                let target = RecoveryTarget::resolve(device_key).ok()?;
                let evidence = BrokerHardware::new(&evidence_broker).evidence(&target).ok()?;
                Self::sweep_provenance_plan(&evidence_record, &evidence.state)
                    .map(|(_, _, _, baseline, stock)| (baseline, stock))
            });
        }
        // One admission covers the stock restore; a start or another recovery
        // is refused instead of racing it.
        let _session = self.admit(RecoveryOwner::InteractiveReset)?;
        if write_in_flight() { return Err("a tuning revert write is already in flight".into()); }
        let fence = ResetWriteFence::acquire()?;
        let (sender, receiver) = mpsc::channel();
        let task_broker = broker.clone();
        let run_id = format!("sweep-resolve-{}-{}", crate::wall_clock_ms(), std::process::id());
        let thread_record = record.clone();
        let spawned = std::thread::Builder::new().name("arc-sweep-lease-resolve".into())
            .spawn(move || {
                let store = task_broker.native_store.auto_oc_journal();
                let result = arc_power_tauri::backend::auto_oc_journal::write_sweep_journal(
                    store, &BrokerHardware::new(&task_broker), &thread_record, &run_id);
                drop(fence);
                let _ = sender.send(result);
            });
        if spawned.is_err() {
            return Err("the sweep lease resolution thread could not start".into());
        }
        match receiver.recv_timeout(revert_deadline()) {
            Ok(result) => {
                // B1.2: capture AFTER lease resolution rewrote the target
                // to verified stock and before returning to the caller
                // (still before any sweep mutation), so the baseline
                // obligation is the post-resolution device state.
                if result.is_ok() { Self::capture_initial_after_resolution(&broker, store, record); }
                result
            },
            Err(_) => Err(format!(
                "the stale manual lease could not be resolved within {} s; the sweep was not started",
                REVERT_DEADLINE_MS / 1000)),
        }
    }

    /// The fixed last-known-good store: the same `%APPDATA%\ArcPower` root the
    /// rest of the durable tuning data uses.
    fn lkg_store(&self) -> Result<TuningLkgStore, String> {
        let broker = self.host()?;
        TuningLkgStore::new(broker.native_store.root().to_path_buf())
    }

    /// The store key for an adapter: the runtime names a durable alias and the
    /// LKG is keyed by the canonical physical identity, so two spellings of one
    /// card never produce two records.
    fn lkg_device_key(device_key: &str) -> Result<String, String> {
        Ok(RecoveryTarget::resolve(device_key)?.device_key().to_owned())
    }

    /// THIS session's verified LKG record for an adapter.
    fn session_lkg_entry(&self, device_key: &str) -> Result<Option<LkgEntry>, String> {
        let store = self.lkg_store()?;
        tuning_lkg::session_entry(&store, &Self::lkg_device_key(device_key)?)
    }

    /// Read the live tuple through the SAME identity-bound decode the recovery
    /// evidence read uses, and decode it into the LKG tuple. `Ok(None)` when
    /// there is nothing worth remembering: a mock host, an all-stock card, or
    /// an unreadable tuple.
    fn live_lkg_tuple(&self, device_key: &str) -> Result<Option<(String, LkgTuple)>, String> {
        let Some(broker) = self.broker.get().and_then(Weak::upgrade) else {
            return Err("the recovery owner is not attached".into());
        };
        // A mock host has no card, so it has no tuple to remember.
        if broker.mock_mode { return Ok(None); }
        let target = RecoveryTarget::resolve(device_key)?;
        let evidence = BrokerHardware::new(&broker).evidence(&target)?;
        // A card that is already at the driver's own defaults has nothing to
        // restore: stock is the same end state, and remembering it would let a
        // failed run "revert" to the tuple that just failed.
        if evidence.witness.prove(&evidence.state, target.device_key()) == StockVerdict::Stock {
            return Ok(None);
        }
        let tuple = LkgTuple::from_state(&evidence.state);
        if tuple.is_empty() { return Ok(None); }
        Ok(Some((target.device_key().to_owned(), tuple)))
    }

    /// Complete the held manual lease iff it belongs to `device_key`.
    fn clear_owned_manual_lease_for_pass(&self, device_key: &str) -> Result<(), String> {
        let owned = self.current_lease.lock()
            .map_err(|_| "the manual-apply lease owner is unavailable")?
            .clone();
        let Some((run_id, owned_key)) = owned else { return Ok(()); };
        // The pass names the device canonically; the lease may keep an alias.
        if !tuning_recovery::same_physical_device(&owned_key, device_key) { return Ok(()); }
        let broker = self.live()?;
        // `complete_manual_lease` revalidates the run/device/stage under the
        // store lock, so a record replaced underneath this holder is refused.
        broker.native_store.auto_oc_journal().complete_manual_lease(&run_id, &owned_key)?;
        if let Ok(mut current) = self.current_lease.lock() { *current = None; }
        Ok(())
    }

    /// Escalate an unverified LKG read-back to the driver's own stock defaults.
    ///
    /// ONE escalation, on its own thread under the process-wide reset fence
    /// (exactly like every other revert write): restore stock through the driver
    /// reset/patch arm, then prove stock from a fresh identity-bound read. A
    /// proven card comes back as the documented fallback end state, so a card
    /// that IS at stock is never reported as a failed revert; anything else is
    /// this revert's failure. The lease is kept on every non-proven outcome: boot
    /// recovery still owns the next attempt.
    fn stock_fallback(&self, broker: &Arc<Broker>, plan: &RevertPlan)
        -> Result<RevertVerification, String> {
        let fence = ResetWriteFence::acquire()?;
        let (sender, receiver) = mpsc::channel();
        let task_broker = broker.clone();
        let key = plan.device_key().to_owned();
        let spawned = std::thread::Builder::new().name("arc-tuning-stock-fallback".into())
            .spawn(move || {
                let result: Result<Option<String>, String> = (|| {
                    let target = RecoveryTarget::resolve(&key)?;
                    let hardware = BrokerHardware::new(&task_broker);
                    restore_stock(&hardware, &target)?;
                    match prove_stock(&hardware, &target)? {
                        StockVerdict::Stock => Ok(None),
                        StockVerdict::NotStock(reason) => Ok(Some(reason)),
                        StockVerdict::Unprovable(reason) =>
                            Err(format!("stock cannot be proven: {reason}")),
                    }
                })();
                drop(fence);
                let _ = sender.send(result);
            });
        if spawned.is_err() {
            return Err("the stock fallback thread could not start".into());
        }
        let not_proven = match receiver.recv_timeout(revert_deadline()) {
            Ok(result) => result?,
            Err(_) => return Err(format!(
                "the stock fallback did not finish within {} s; the lease is kept and the write gate stays closed",
                REVERT_DEADLINE_MS / 1000)),
        };
        Ok(stock_fallback_verification(not_proven))
    }
}

/// The D5 arbitration: what a stock fallback reports.
///
/// A card proven at the driver's own defaults is a SUCCESSFUL revert of a
/// documented fallback end state - never "Revert FAILED" for a card that is
/// verifiably at stock. Only an unproven card is a failure, and the reason
/// travels with the missed verification. Pure, so the decision is testable
/// without a GPU.
fn stock_fallback_verification(not_proven: Option<String>) -> RevertVerification {
    match not_proven {
        None => RevertVerification::landed(RevertTarget::Stock, STOCK_FALLBACK_NOTE),
        Some(reason) => RevertVerification::missed(RevertTarget::Stock, Some(format!(
            "the last-known-good read-back did not match and the card is not at stock: {reason}"))),
    }
}

impl Default for NativeRecovery {
    fn default() -> Self { Self::new() }
}

impl TuningSafetyIo for NativeRecovery {
    fn write_lease(&self, plan: &RevertPlan) -> Result<(), String> {
        let broker = self.live()?;
        if write_in_flight() { return Err("a tuning revert write is already in flight".into()); }
        let store: &AutoOcJournalStore = broker.native_store.auto_oc_journal();
        // An LKG revert journals the tuple it is about to write, not the stock
        // zero/None shape: a crash between the two applies must leave boot the
        // same end state. Losing this session's record between the runtime's
        // decision and this claim is a real failure - never a silent stock
        // write behind an LKG claim.
        let document = match plan.target() {
            RevertTarget::Stock => lease_document(plan),
            RevertTarget::Lkg => {
                let entry = self.session_lkg_entry(plan.device_key())?.ok_or_else(||
                    "the session's last-known-good tuning is no longer recorded".to_owned())?;
                lkg_lease_document(plan, &entry)
            }
        };
        // Claim under the store lock. BOTH revert targets adopt a pending
        // zero/None manual-apply lease for the same device: a stock revert
        // writes stock, and an LKG revert writes the session's LKG tuple then
        // completes the adopted record. Adoption writes nothing, so there is
        // no crash window without durable evidence. The device match is the
        // canonical physical identity, so an alias spelling of one adapter is
        // the same device. A pending sweep, another device or a manual record
        // that records a tuple still refuses; ownership never widens.
        let adoption = match plan.target() {
            RevertTarget::Stock => ManualLeaseAdoption::Stock,
            RevertTarget::Lkg => ManualLeaseAdoption::Lkg,
        };
        let claim = store.adopt_or_claim_manual_lease(
            &document, plan.device_key(), adoption,
            &|plan_key, record_key| tuning_recovery::same_physical_device(plan_key, record_key))?;
        let mut current = self.current_lease.lock()
            .map_err(|_| "the tuning-revert lease owner is unavailable")?;
        *current = Some(claim);
        Ok(())
    }

    fn apply_revert(&self, plan: &RevertPlan) -> Result<(), String> {
        let broker = self.live()?;
        // The runtime already holds this run's flight; the session records the
        // owner and sequence without re-admitting (see `admit`).
        let session = self.admit(RecoveryOwner::RunRevert(plan.run_id().to_owned()))?;
        match plan.target() {
            RevertTarget::Stock => {
                // The fence is acquired BEFORE the thread starts and is held
                // by the thread until the reset actually returns. A timed-out
                // caller therefore never releases the write gate early.
                let fence = ResetWriteFence::acquire()?;
                let (sender, receiver) = mpsc::channel();
                let task_broker = broker.clone();
                let key = plan.device_key().to_owned();
                let seq = session.sequence();
                let spawned = std::thread::Builder::new().name("arc-tuning-revert".into())
                    .spawn(move || {
                        // The reset owns its own FIFO turn; do not wrap it in
                        // `native_apply_worker` (see the module comment). The
                        // driver's own defaults decide the outlook, never the
                        // journal's scalar tuple.
                        let result = RecoveryTarget::resolve(&key)
                            .and_then(|target| restore_stock(&BrokerHardware::new(&task_broker), &target))
                            .map(|_| ());
                        if let Err(error) = result.as_ref() {
                            crate::append_diagnostic("auto-oc.log", &format!(
                                "{} pid={} event=tuning-revert seq={seq} outcome=failed error={error}",
                                crate::wall_clock_ms(), std::process::id(),
                            ));
                        }
                        drop(fence);
                        let _ = sender.send(result);
                    });
                if spawned.is_err() { return Err("the tuning revert thread could not start".into()); }
                match receiver.recv_timeout(revert_deadline()) {
                    Ok(result) => result,
                    Err(_) => Err(format!(
                        "the stock reset did not finish within {} s; the lease is kept and the write gate stays closed",
                        REVERT_DEADLINE_MS / 1000)),
                }
            }
            // The LKG tuple is written as at most TWO applies on the shared
            // FIFO: every scalar control first, then the curve alone. The
            // record must still be THIS session's: the runtime chose LKG from
            // exactly this lookup, so losing it now fails loudly instead of
            // writing stock behind an LKG claim.
            RevertTarget::Lkg => {
                let entry = self.session_lkg_entry(plan.device_key())?.ok_or_else(||
                    "the session's last-known-good tuning is no longer recorded".to_owned())?;
                let fence = ResetWriteFence::acquire()?;
                let (sender, receiver) = mpsc::channel();
                let task_broker = broker.clone();
                let key = plan.device_key().to_owned();
                let seq = session.sequence();
                let spawned = std::thread::Builder::new().name("arc-tuning-lkg-revert".into())
                    .spawn(move || {
                        let result = RecoveryTarget::resolve(&key)
                            .and_then(|target| restore_lkg(
                                &BrokerHardware::new(&task_broker), &target, &entry.tuple()));
                        if let Err(error) = result.as_ref() {
                            crate::append_diagnostic("auto-oc.log", &format!(
                                "{} pid={} event=tuning-lkg-revert seq={seq} outcome=failed error={error}",
                                crate::wall_clock_ms(), std::process::id(),
                            ));
                        }
                        drop(fence);
                        let _ = sender.send(result);
                    });
                if spawned.is_err() { return Err("the tuning revert thread could not start".into()); }
                match receiver.recv_timeout(revert_deadline()) {
                    Ok(result) => result,
                    Err(_) => Err(format!(
                        "the last-known-good restore did not finish within {} s; the lease is kept and the write gate stays closed",
                        REVERT_DEADLINE_MS / 1000)),
                }
            }
        }
    }

    fn verify_revert(&self, plan: &RevertPlan) -> Result<RevertVerification, String> {
        let broker = self.live()?;
        // A timed-out reset may still be writing. Reading the tuple now would
        // verify against a half-applied state.
        if write_in_flight() { return Err("a tuning revert write is still in flight".into()); }
        if !crate::native_apply_wait_idle(Duration::from_secs(3)) {
            return Err("a GPU write is still in flight".into());
        }
        let claimed = self.current_lease.lock()
            .map_err(|_| "the tuning-revert lease owner is unavailable")?
            .clone();
        let journal = broker.native_store.auto_oc_journal().read()
            .map_err(|error| format!("the revert lease is unreadable: {error}"))?
            .ok_or_else(|| "the revert lease is missing".to_owned())?;
        // The plan names the device canonically; an adopted record may keep
        // its own (alias) spelling. Ownership is the same physical adapter.
        let same_device = claimed.as_ref().is_some_and(|(_, owned_key)|
            tuning_recovery::same_physical_device(owned_key, plan.device_key()));
        owned_applying_lease(claimed.as_ref(), &journal, plan, same_device)?;
        // The proof is a fresh identity-bound read compared to the plan's
        // target, never the journal's scalar tuple: a zero/None stock lease
        // cannot express PL/VRAM/curve/fan, and a witness that strayed to
        // another adapter is `Unprovable` rather than stock.
        match plan.target() {
            RevertTarget::Stock => {
                let target = RecoveryTarget::resolve(plan.device_key())
                    .map_err(|error| format!("the stock read-back cannot be bound to a target: {error}"))?;
                match prove_stock(&BrokerHardware::new(&broker), &target)? {
                    StockVerdict::Stock => Ok(RevertVerification::verified(RevertTarget::Stock)),
                    StockVerdict::NotStock(reason) => {
                        crate::append_diagnostic("auto-oc.log", &format!(
                            "{} pid={} event=tuning-revert-verify outcome=not-stock reason={reason}",
                            crate::wall_clock_ms(), std::process::id(),
                        ));
                        Ok(RevertVerification::missed(RevertTarget::Stock, Some(
                            "the stock read-back does not match the driver's defaults".into())))
                    }
                    StockVerdict::Unprovable(reason) =>
                        Err(format!("the stock read-back cannot be proven: {reason}")),
                }
            }
            // The LKG read-back is the same raw state compared value by value
            // (scalars with the stock tolerance, the curve with the documented
            // LKG adoption allowance). Every recorded control must be
            // readable: an unreadable value can never prove the restore.
            //
            // A miss is NOT immediately a failure: the card may be provably at
            // the driver's own defaults (the driver re-solved the curve, or a
            // reset landed), and reporting "Revert FAILED" for a card at stock
            // is the shape this escalation exists to end. Escalate ONCE to
            // stock; only a failed stock proof fails the revert.
            RevertTarget::Lkg => {
                let entry = self.session_lkg_entry(plan.device_key())?.ok_or_else(||
                    "the session's last-known-good tuning is no longer recorded".to_owned())?;
                let target = RecoveryTarget::resolve(plan.device_key())
                    .map_err(|error| format!("the last-known-good read-back cannot be bound to a target: {error}"))?;
                let live = BrokerHardware::new(&broker).read_state(&target)?;
                if tuning_lkg::live_matches(&entry, &live) {
                    return Ok(RevertVerification::verified(RevertTarget::Lkg));
                }
                crate::append_diagnostic("auto-oc.log", &format!(
                    "{} pid={} event=tuning-revert-verify outcome=not-lkg runId={} escalation=stock",
                    crate::wall_clock_ms(), std::process::id(), entry.run_id,
                ));
                self.stock_fallback(&broker, plan)
            }
        }
    }


    fn clear_lease(&self) -> Result<(), String> {
        let broker = self.live()?;
        if write_in_flight() { return Err("a tuning revert write is still in flight".into()); }
        let (run_id, device_key) = self.current_lease.lock()
            .map_err(|_| "the tuning-revert lease owner is unavailable")?
            .clone().ok_or_else(|| "no manual tuning-revert lease is owned by this finalizer".to_owned())?;
        // `complete_manual_lease` marks THIS identity completed and removes
        // it under the store lock; a competing record is never touched.
        broker.native_store.auto_oc_journal().complete_manual_lease(&run_id, &device_key)?;
        if let Ok(mut current) = self.current_lease.lock() { *current = None; }
        Ok(())
    }

    fn clear_lease_on_validation_pass(&self, device_key: &str) {
        // No GPU write and no panic path: a failed completion is logged and
        // the lease stays for the shutdown/boot recovery that owns it.
        if let Err(error) = self.clear_owned_manual_lease_for_pass(device_key) {
            crate::append_diagnostic("auto-oc.log", &format!(
                "{} pid={} event=manual-lease-clear outcome=failed deviceKey={} error={error}",
                crate::wall_clock_ms(), std::process::id(), device_key,
            ));
        }
    }

    fn session_lkg(&self, device_key: &str) -> Option<Value> {
        // Store-only, fail-closed: no record, a corrupt document and another
        // session's record all mean "no LKG", and the runtime then reverts to
        // stock. This read never touches the card and never writes the file.
        let store = self.lkg_store().ok()?;
        let key = Self::lkg_device_key(device_key).ok()?;
        tuning_lkg::session_lkg(&store, &key)
    }

    fn lkg_unavailable_note(&self, device_key: &str) -> Option<String> {
        let store = self.lkg_store().ok()?;
        let key = Self::lkg_device_key(device_key).ok()?;
        tuning_lkg::unavailable_note(&store, &key)
    }

    fn record_lkg(&self, device_key: &str, run_id: &str) -> Result<Option<Value>, String> {
        // A tuple that cannot be read is nothing to remember, not a failure:
        // the run's verdict stands and `restore-lkg` falls back to stock.
        let (key, tuple) = match self.live_lkg_tuple(device_key) {
            Ok(Some(read)) => read,
            Ok(None) => return Ok(None),
            Err(error) => {
                crate::append_diagnostic("auto-oc.log", &format!(
                    "{} pid={} event=lkg-record outcome=skipped deviceKey={} runId={} error={error}",
                    crate::wall_clock_ms(), std::process::id(), device_key, run_id,
                ));
                return Ok(None);
            }
        };
        let store = self.lkg_store()?;
        let result = tuning_lkg::record_lkg(&store, &key, run_id, &tuple);
        if let Err(error) = result.as_ref() {
            crate::append_diagnostic("auto-oc.log", &format!(
                "{} pid={} event=lkg-record outcome=failed deviceKey={} runId={} error={error}",
                crate::wall_clock_ms(), std::process::id(), key, run_id,
            ));
        }
        result
    }

    fn revert_write_in_flight(&self) -> bool { write_in_flight() }

    fn manual_lease_pending(&self, device_key: &str) -> bool {
        // Read-only decision input, so attachment is enough: a mock host must
        // still be able to answer "no lease" instead of refusing the question.
        let Ok(broker) = self.host() else { return false; };
        let store = broker.native_store.auto_oc_journal();
        // Only a pending manual-apply record (the Tuning page's zero/None
        // stock lease) says a supervised write is being held. A sweep record, a
        // completed record or an unreadable store authorizes nothing.
        let Ok(Some(journal)) = store.read() else { return false; };
        if !journal_pending(&journal) || journal.stage.as_deref() != Some("manual") {
            return false;
        }
        if !manual_zero_stock_lease(&journal) { return false; }
        // Fast path: the claim this finalizer already holds for THIS record
        // proves the identity without enumerating the adapters. Otherwise the
        // record's own device key is compared to the run's (string-equal in the
        // common case, alias-resolved otherwise).
        let owned = self.current_lease.lock().ok().and_then(|slot| slot.clone());
        if let Some((run_id, owned_key)) = owned {
            if run_id == journal.run_id
                && tuning_recovery::same_physical_device(&owned_key, device_key) {
                return true;
            }
        }
        tuning_recovery::same_physical_device(&journal.device_key, device_key)
    }
}

/// The finalizer may only verify the manual lease IT claimed: the record on
/// disk must still be the same run/device and still be `applying`. A record
/// that was completed, cleared or replaced belongs to another decision, and
/// clearing an unverified revert would hide the evidence the next boot needs.
///
/// The claimed run id may be an ADOPTED manual-apply lease whose id predates
/// this plan; the device must still be the plan's device, and the record must
/// still match the claimed identity exactly.
fn owned_applying_lease(claimed: Option<&(String, String)>, journal: &Journal,
    _plan: &RevertPlan, same_device: bool) -> Result<(), String> {
    let (run_id, device_key) = claimed
        .ok_or_else(|| "no manual tuning-revert lease is owned by this finalizer".to_owned())?;
    // The claimed device may be an alias spelling of the plan's canonical
    // device; the caller proves the physical identity, never string equality.
    if !same_device {
        return Err("the manual tuning-revert lease belongs to another run or device".into());
    }
    if journal.stage.as_deref() != Some("manual") || journal.run_id != *run_id
        || journal.device_key != *device_key {
        return Err("the manual tuning-revert lease belongs to another run or device".into());
    }
    if journal.phase != "applying" {
        return Err("the manual tuning-revert lease is no longer applying".into());
    }
    Ok(())
}

/// The production `RecoveryHardware`. Every arm binds to the target's
/// canonical physical identity and refuses a mock host before it reaches the
/// driver; the write arms take the same apply locks/FIFO as every other write.
pub(crate) struct BrokerHardware<'a> {
    broker: &'a Arc<Broker>,
}

impl<'a> BrokerHardware<'a> {
    pub(crate) fn new(broker: &'a Arc<Broker>) -> Self { Self { broker } }

    /// The attached, non-mock host. This is the ONLY way a hardware arm reaches
    /// the broker, so a mock host is refused before any read or write.
    fn host(&self) -> Result<&'a Arc<Broker>, String> {
        refuse_mock(self.broker.mock_mode)?;
        Ok(self.broker)
    }

    /// Inline held-gate apply preserving every per-control outcome. The
    /// retest caller must inspect this reply and independently re-read state.
    pub(crate) fn patch_with_gates_reply(&self, t: &RecoveryTarget, settings: &Value,
        _held: HeldWriteGates) -> Result<Value, String> {
        let broker = self.host()?;
        let args = arc_power_tauri::backend::wire::encode_json(&json!([
            t.ordinal(), settings, {"expectedTarget": t.expected_target()},
        ]))?;
        let store = broker.native_store.clone();
        let native = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            services::invoke("apply-settings", &args, services::ServiceContext {
                build_kind: broker.build_kind, mock_mode: broker.mock_mode, store: &store,
            })
        }));
        match native {
            Ok(Some(Ok(encoded))) => {
                crate::native_checkpoint::note_unaccounted_mutation(
                    broker.native_store.tuning_checkpoint(), "gated recovery patch",
                    crate::wall_clock_ms() as u64);
                arc_power_tauri::backend::wire::decode(&encoded)?.into_json()
            }
            Ok(Some(Err(error))) => {
                if crate::is_device_lost_error(&error) {
                    arc_power_tauri::backend::stability_runtime::note_device_lost_during_apply();
                }
                Err(error)
            }
            Ok(None) => Err("recovery: the native apply declined the restore before any write".into()),
            Err(_) => Err("recovery: the native apply panicked before completion".into()),
        }
    }
}

/// True when an identity-bound state read already carries the recorded
/// temperature limit. The read is the trustworthy proof for skipping the
/// leased write on an already-default (or already-restored) card.
fn temperature_readback_matches(state: &Value, settings: &Value) -> bool {
    let want = settings.get("tempLimitC").and_then(Value::as_f64).filter(|value| value.is_finite());
    let got = state.get("tempLimitC").and_then(Value::as_f64).filter(|value| value.is_finite());
    match (want, got) {
        (Some(want), Some(got)) => (want - got).abs() <= 0.01,
        _ => false,
    }
}

impl RecoveryHardware for BrokerHardware<'_> {
    fn inventory(&self) -> Result<Vec<Value>, String> {
        // Read-only enumeration: it names adapters, never writes one, so it is
        // safe on a mock host and is what the identity proof revalidates.
        gpu_devices::list_devices_merged().as_array().cloned()
            .ok_or_else(|| "recovery: the native GPU inventory is unavailable".to_owned())
    }

    fn evidence(&self, t: &RecoveryTarget) -> Result<RecoveryEvidence, String> {
        self.host()?;
        services::recovery_evidence_for_target(&t.expected_target()["physicalTarget"])
    }

    fn read_state(&self, t: &RecoveryTarget) -> Result<Value, String> {
        self.host()?;
        services::recovery_state_for_target(&t.expected_target()["physicalTarget"])
    }

    fn driver_reset(&self, t: &RecoveryTarget) -> Result<DriverReset, String> {
        let broker = self.host()?;
        // The reset owns its own FIFO turn and the process-wide apply lock.
        let _fifo = broker.apply_transactions.acquire_internal("reset-to-defaults", None)?;
        let _lock = apply_lock::acquire()?;
        // Revalidate UNDER the write gates: the ordinal the caller resolved is
        // only a hint, and the inventory may have reordered while the turn was
        // claimed.
        t.revalidate()?;
        self.driver_reset_with_gates(t, HeldWriteGates::held_by_gate_owner())
    }

    fn driver_reset_with_gates(
        &self,
        t: &RecoveryTarget,
        _held: HeldWriteGates,
    ) -> Result<DriverReset, String> {
        // The gate owner already holds the FIFO turn and the apply lock, and
        // revalidated the target under them. Acquiring them again here would
        // deadlock on the non-reentrant FIFO.
        let _broker = self.host()?;
        let path = gpu_devices::locate_dll()
            .ok_or_else(|| "reset-to-defaults: Intel graphics runtime was not found".to_owned())?;
        let result = gpu_capabilities::reset_to_default_for_identity(&path, &t.expected_target()["physicalTarget"]);
        if result.is_ok() {
            // A whole-device reset is outside the write ledger: no checkpoint
            // at or below this generation may be trusted afterwards.
            crate::native_checkpoint::note_unaccounted_mutation(
                _broker.native_store.tuning_checkpoint(), "whole-device driver reset",
                crate::wall_clock_ms() as u64);
        }
        result
    }

    fn patch_reset(&self, t: &RecoveryTarget, settings: &Value) -> Result<Value, String> {
        let broker = self.host()?;
        let args = arc_power_tauri::backend::wire::encode_json(&json!([
            t.ordinal(), settings, {"expectedTarget": t.expected_target()},
        ]))?;
        // Tracked: a timed-out patch keeps the write alive (and starts
        // refused) until the queue actually drains.
        match crate::run_native_apply_tracked(broker, "apply-settings", &args) {
            crate::NativeApplyRun::Replied(encoded) => {
                let reply = arc_power_tauri::backend::wire::decode(&encoded)?.into_json()?;
                Ok(reply.get("state").cloned().unwrap_or(reply))
            }
            crate::NativeApplyRun::Declined =>
                Err("recovery: the native apply declined the restore before any write".to_owned()),
            crate::NativeApplyRun::Failed(error) => Err(error),
        }
    }

    fn patch_reset_with_gates(
        &self,
        t: &RecoveryTarget,
        settings: &Value,
        held: HeldWriteGates,
    ) -> Result<Value, String> {
        let reply = self.patch_with_gates_reply(t, settings, held)?;
        Ok(reply.get("state").cloned().unwrap_or(reply))
    }

    fn patch_temperature(&self, t: &RecoveryTarget, settings: &Value) -> Result<Value, String> {
        let broker = self.host()?;
        let object = settings.as_object()
            .ok_or("recovery: the temperature restore settings must be an object")?;
        if object.len() != 1 || !object.contains_key("tempLimitC") {
            return Err("recovery: the leased temperature restore accepts exactly one tempLimitC setting".to_owned());
        }
        if !object["tempLimitC"].as_f64().is_some_and(|value| value.is_finite()) {
            return Err("recovery: the leased temperature restore needs one finite tempLimitC value".to_owned());
        }
        // Already at the recorded value: the identity-bound read is the
        // trustworthy proof, and skipping the lease write keeps a retry
        // after a partial restore from churning the setter.
        let live = self.read_state(t)?;
        if temperature_readback_matches(&live, settings) {
            return Ok(live);
        }
        if !arc_power_tauri::backend::arc_sleep_system::host_elevated() {
            return Err("recovery: the leased temperature restore needs an elevated Arc Power host".to_owned());
        }
        // The real leased lane: the broker lease begin supplies the fresh
        // snapshot/refusal cache and holds the apply FIFO while the native
        // body runs with the target's canonical identity proof.
        let args = arc_power_tauri::backend::wire::encode_json(&json!([
            t.ordinal(), settings, {"expectedTarget": t.expected_target()},
        ]))?;
        let request = services::NativeTemperatureApplyRequest {
            device_id: t.ordinal(),
            device_key: t.device_key().to_owned(),
            physical_target: t.expected_target()["physicalTarget"].clone(),
            settings: settings.clone(),
        };
        let encoded = crate::execute_native_temperature_apply(broker, "main", &args, request)?;
        let reply = arc_power_tauri::backend::wire::decode(&encoded)?.into_json()?;
        Ok(reply.get("state").cloned().unwrap_or(reply))
    }

    fn wait_idle(&self, deadline: Duration) -> bool { crate::native_apply_wait_idle(deadline) }

    fn write_in_flight(&self) -> bool { write_in_flight() }

    fn stock_proven(&self, t: &RecoveryTarget) {
        // The renderer read is masked by the session frequency-offset guard
        // after an Auto Tuning apply; a proven stock state is the driver's
        // own, so drop the mask instead of showing the stale offset.
        services::forget_frequency_offset_guard(t.device_key());
    }

    fn read_a380_power_pair(
        &self,
        t: &RecoveryTarget,
    ) -> Result<Option<tuning_recovery::A380PowerPair>, String> {
        self.host()?;
        services::read_a380_power_pair_for_target(&t.expected_target()["physicalTarget"])
    }

    fn restore_a380_stock_power(
        &self,
        t: &RecoveryTarget,
        stock: &tuning_recovery::A380StockPowerRestore,
    ) -> Result<(), String> {
        self.host()?;
        // Same-thread recursive apply mutex. Do not take the apply FIFO:
        // restore_stock through GatedHardware already holds that non-reentrant
        // turn, and an interactive reset does not. Hold the mutex across the
        // Sysman pair write and the one IGCL write.
        let _lock = apply_lock::acquire()?;
        services::restore_a380_stock_power_for_target(&t.expected_target()["physicalTarget"], stock)
    }
}

/// The production write-gate owner for the Auto Tuning recovery transaction.
///
/// It takes the one documented lock order for the whole body: the Settings
/// SAVE_QUEUE first, then one apply FIFO turn, the process apply lock and the
/// reset write fence; the journal mutex is entered by the body through its
/// store. The bounded apply-worker drain runs immediately before the FIFO turn
/// - waiting while holding the turn would wait on jobs blocked by that turn.
pub(crate) struct HostWriteGates<'a> {
    pub(crate) broker: &'a Arc<Broker>,
}

impl RecoveryGates for HostWriteGates<'_> {
    fn with_write_gates(
        &self,
        body: &mut dyn FnMut(HeldWriteGates) -> Result<RecoveryReply, RecoveryReply>,
    ) -> Result<RecoveryReply, GateFailure> {
        let mut outcome: Option<Result<RecoveryReply, GateFailure>> = None;
        let entered = settings_patch::with_save_queue(|| {
            if !crate::native_apply_wait_idle(Duration::from_secs(3)) {
                outcome = Some(Err(GateFailure::Timeout(
                    "a GPU write did not finish draining; the recovery did not start".into(),
                )));
                return Ok(());
            }
            let run = (|| -> Result<RecoveryReply, GateFailure> {
                let fifo = self
                    .broker
                    .apply_transactions
                    .acquire_internal("tuning-recovery-transaction", None)
                    .map_err(GateFailure::Busy)?;
                let lock = apply_lock::acquire().map_err(GateFailure::Busy)?;
                if write_in_flight() {
                    return Err(GateFailure::Busy(
                        "a tuning revert write is already in flight".into(),
                    ));
                }
                let fence = ResetWriteFence::acquire().map_err(GateFailure::Busy)?;
                let result = body(HeldWriteGates::held_by_gate_owner());
                drop(fence);
                drop(lock);
                drop(fifo);
                result.map_err(GateFailure::Body)
            })();
            outcome = Some(run);
            Ok(())
        });
        match entered {
            Ok(()) => outcome.unwrap_or_else(|| {
                Err(GateFailure::Unavailable(
                    "the recovery gate closed without a decision".into(),
                ))
            }),
            Err(error) => Err(GateFailure::Unavailable(error)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// D5: a proven stock fallback is a SUCCESSFUL revert naming the card's real
    /// end state, and only an unproven card fails. This is the arbitration the
    /// seam reports after an LKG read-back miss.
    #[test]
    fn a_proven_stock_fallback_is_a_successful_revert_and_an_unproven_one_fails() {
        let landed = stock_fallback_verification(None);
        assert!(landed.verified, "a card at stock is never a failed revert");
        assert_eq!(landed.target, RevertTarget::Stock);
        assert_eq!(landed.note.as_deref(), Some(STOCK_FALLBACK_NOTE));
        assert!(STOCK_FALLBACK_NOTE.contains("reset to driver defaults"));

        let missed = stock_fallback_verification(Some("vfCurve differs".into()));
        assert!(!missed.verified, "an unproven fallback is a failure");
        assert_eq!(missed.target, RevertTarget::Stock);
        let note = missed.note.unwrap_or_default();
        assert!(note.contains("vfCurve differs"), "{note}");
        assert!(note.contains("not at stock"), "{note}");
    }
    #[test]
    fn sweep_provenance_plan_takes_the_target_from_the_native_read_not_the_forged_record() {
        // B1.3: obligations come only from the native evidence read:
        // baseline = LIVE vfCurve, stock = vfCurveDefault. A forged
        // record target never enters the plan, and a schema-v1 record
        // (no renderer target at all) still plans both obligations.
        let evidence_state = json!({
            "vfCurve": [{"voltageV": 0.8, "freqMhz": 2000}, {"voltageV": 1.0, "freqMhz": 2500}],
            "vfCurveDefault": [{"voltageV": 0.8, "freqMhz": 1900}, {"voltageV": 1.0, "freqMhz": 2400}],
        });
        let forged_record = json!({
            "deviceKey": "gpu-a", "runId": "run-1", "startedAt": "t0",
            "vf": {"restoreCurve": [{"voltageV": 0.8, "freqMhz": 2100}, {"voltageV": 1.0, "freqMhz": 2500}]},
        });
        let plan = NativeRecovery::sweep_provenance_plan(&forged_record, &evidence_state)
            .expect("native evidence curves become the provenance obligations");
        assert_eq!(plan.0, "gpu-a");
        assert_eq!(plan.1, "run-1");
        assert_eq!(plan.2, "t0");
        assert_eq!(plan.3[0].freq_mhz, 2000.0, "baseline obligation is the evidence LIVE curve, never the forged record target");
        assert_eq!(plan.4.as_ref().unwrap()[0].freq_mhz, 1900.0, "stock obligation is the evidence STOCK curve");
        // Schema-v1 shaped record (no vf block, no stockVfCurve): the
        // plan still binds both native obligations from evidence alone.
        let v1_record = json!({"deviceKey": "gpu-a", "runId": "run-1", "startedAt": "t0", "schemaVersion": 1});
        let v1_plan = NativeRecovery::sweep_provenance_plan(&v1_record, &evidence_state)
            .expect("v1 records plan from native evidence without any renderer target");
        assert_eq!(v1_plan.3, plan.3);
        assert_eq!(v1_plan.4, plan.4);
        // No native evidence curve -> no plan (fail closed downstream).
        assert!(NativeRecovery::sweep_provenance_plan(&forged_record, &json!({})).is_none());
        assert!(NativeRecovery::sweep_provenance_plan(&forged_record, &json!({"vfCurve": []})).is_none());
        // Missing stock evidence is not fatal: baseline alone still plans.
        let live_only = json!({"vfCurve": [{"voltageV": 0.8, "freqMhz": 2000}, {"voltageV": 1.0, "freqMhz": 2500}]});
        let live_plan = NativeRecovery::sweep_provenance_plan(&v1_record, &live_only).unwrap();
        assert!(live_plan.4.is_none());
        // Missing binding fields -> no plan.
        let unbound = json!({"runId": "run-1", "vf": {"restoreCurve": []}});
        assert!(NativeRecovery::sweep_provenance_plan(&unbound, &evidence_state).is_none());
    }

    fn temp_journal_store() -> (std::path::PathBuf, AutoOcJournalStore) {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!("arc-s4-admit-{}-{}", std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir(&root).unwrap();
        let store = AutoOcJournalStore::new(root.clone()).unwrap();
        (root, store)
    }

    fn v1_record(run_id: &str, started_at: &str, phase: &str) -> Value {
        json!({"schemaVersion": 1, "runId": run_id, "deviceKey": "gpu-a", "phase": phase,
            "attempt": 1, "targetMhz": 0, "lastVerifiedMhz": 0,
            "stockPowerLimit": null, "stockTempLimit": null, "stockFanMode": null,
            "startedAt": started_at, "updatedAt": started_at})
    }

    fn admit_evidence_curves() -> (Vec<VfCurvePoint>, Option<Vec<VfCurvePoint>>) {
        (vec![VfCurvePoint { voltage_v: 0.8, freq_mhz: 2000.0 }, VfCurvePoint { voltage_v: 1.0, freq_mhz: 2500.0 }],
         Some(vec![VfCurvePoint { voltage_v: 0.8, freq_mhz: 1900.0 }, VfCurvePoint { voltage_v: 1.0, freq_mhz: 2400.0 }]))
    }

    #[test]
    fn failed_initial_capture_never_recaptures_after_mutation_update_or_restart() {
        // B1.1a: initial evidence failure bars recapture for this identity while retained;
        // this run -- a later update (after candidate mutation) must not
        // recapture the mutated curve as the baseline, even post-restart.
        use std::cell::Cell;
        let (root, store) = temp_journal_store();
        let calls = Cell::new(0);
        let admitted = NativeRecovery::admit_sweep_record(&store, &v1_record("run-1", "t0", "applying"),
            |_device: &str| { calls.set(calls.get() + 1); None }).unwrap();
        assert_eq!(calls.get(), 1, "initial admission attempts capture exactly once");
        let failed = store.restore_provenance("gpu-a", "run-1", "t0").unwrap();
        assert!(failed.capture_failed && !failed.retired && failed.baseline_target_curve.is_empty());
        let _ = admitted;
        // Candidate mutation + subsequent update: evidence closure would
        // now return the mutated curve -- it must never be consulted.
        let mutated = (vec![VfCurvePoint { voltage_v: 0.8, freq_mhz: 2100.0 }, VfCurvePoint { voltage_v: 1.0, freq_mhz: 2600.0 }], None);
        NativeRecovery::admit_sweep_record(&store, &v1_record("run-1", "t0", "soaking"),
            |_device: &str| { calls.set(calls.get() + 1); Some(mutated.clone()) }).unwrap();
        assert_eq!(calls.get(), 1, "updates never recapture");
        assert!(store.restore_provenance("gpu-a", "run-1", "t0").unwrap().capture_failed);
        drop(store);
        let reopened = AutoOcJournalStore::new(root.clone()).unwrap();
        assert!(reopened.restore_provenance("gpu-a", "run-1", "t0").unwrap().capture_failed,
            "capture failure is durable across restart");
        drop(reopened);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn admission_rejects_identity_change_and_pending_replacement() {
        // B1.1b: a pending run's identity is immutable -- changed
        // startedAt and replacement by another run are both refused.
        let (root, store) = temp_journal_store();
        let (baseline, stock) = admit_evidence_curves();
        NativeRecovery::admit_sweep_record(&store, &v1_record("run-1", "t0", "applying"),
            |_d: &str| Some((baseline.clone(), stock.clone()))).unwrap();
        assert!(NativeRecovery::admit_sweep_record(&store, &v1_record("run-1", "t-forged", "applying"),
            |_d: &str| Some((baseline.clone(), stock.clone()))).is_err(),
            "changed startedAt on a pending run is rejected");
        assert_eq!(store.read().unwrap().unwrap().started_at, "t0", "journal unchanged by rejected rebind");
        assert!(NativeRecovery::admit_sweep_record(&store, &v1_record("run-2", "t0", "applying"),
            |_d: &str| Some((baseline.clone(), stock.clone()))).is_err(),
            "pending-run replacement is rejected");
        assert_eq!(store.read().unwrap().unwrap().run_id, "run-1");
        drop(store);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn retired_identity_never_regains_authority_a_b_a() {
        // B1.1b/c: A completes (tombstone), B is admitted, then A replay
        // is refused admission and A keeps no authority; B stays active.
        let (root, store) = temp_journal_store();
        let (baseline, stock) = admit_evidence_curves();
        NativeRecovery::admit_sweep_record(&store, &v1_record("run-a", "t0", "applying"),
            |_d: &str| Some((baseline.clone(), stock.clone()))).unwrap();
        let journal_a = store.read().unwrap().unwrap();
        store.clear_if_matches(&journal_a).unwrap();
        assert!(store.restore_provenance("gpu-a", "run-a", "t0").unwrap().retired);
        NativeRecovery::admit_sweep_record(&store, &v1_record("run-b", "t0", "applying"),
            |_d: &str| Some((baseline.clone(), stock.clone()))).unwrap();
        assert!(!store.restore_provenance("gpu-a", "run-b", "t0").unwrap().retired, "genuine new admission is active");
        assert!(NativeRecovery::admit_sweep_record(&store, &v1_record("run-a", "t0", "applying"),
            |_d: &str| Some((baseline.clone(), stock.clone()))).is_err(),
            "A->B->A: replayed retired identity is refused admission");
        assert!(store.restore_provenance("gpu-a", "run-a", "t0").unwrap().retired);
        assert!(!store.restore_provenance("gpu-a", "run-b", "t0").unwrap().retired, "B authority untouched by A replay");
        drop(store);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn concurrent_initial_admissions_have_exactly_one_winner() {
        // B1.1b race: two synchronized initial admissions through the
        // production admit path. The winner holds its evidence phase
        // open while the loser is submitted: the loser is rejected as
        // pending replacement and never replaces journal or authority.
        use std::sync::{mpsc, Arc};
        use std::time::Duration;
        let (root, store) = temp_journal_store();
        let store = Arc::new(store);
        let (entered_tx, entered_rx) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let winner_store = store.clone();
        let winner_record = v1_record("run-a", "t0", "applying");
        let winner = std::thread::spawn(move || {
            NativeRecovery::admit_sweep_record(&winner_store, &winner_record, move |_d: &str| {
                let _ = entered_tx.send(());
                let _ = release_rx.recv_timeout(Duration::from_secs(15));
                Some(admit_evidence_curves())
            })
        });
        entered_rx.recv_timeout(Duration::from_secs(15)).expect("winner reached evidence phase");
        let loser = NativeRecovery::admit_sweep_record(&store, &v1_record("run-b", "t0", "applying"),
            |_d: &str| Some(admit_evidence_curves()));
        assert!(loser.is_err(), "concurrent pending replacement rejected: {loser:?}");
        release_tx.send(()).unwrap();
        let winner_result = winner.join().unwrap();
        assert!(winner_result.is_ok(), "{winner_result:?}");
        let journal = store.read().unwrap().unwrap();
        assert_eq!(journal.run_id, "run-a", "winner journal survives");
        let provenance = store.restore_provenance("gpu-a", "run-a", "t0").unwrap();
        assert!(!provenance.retired && !provenance.capture_failed && !provenance.baseline_target_curve.is_empty());
        assert!(store.restore_provenance("gpu-a", "run-b", "t0").is_none(), "loser holds no authority");
        drop(store);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn retired_identity_rejected_while_retained_then_fresh_capture_after_eviction() {
        // Human contract (32-run cap retained): retired IDs are rejected
        // while their tombstone is retained; after eviction by 33 newer
        // admissions the identity may return ONLY via fresh native
        // capture -- the new baseline differs from the retired one.
        let (root, store) = temp_journal_store();
        let curve_with_freq = |freq: f64| (vec![
            VfCurvePoint { voltage_v: 0.8, freq_mhz: freq },
            VfCurvePoint { voltage_v: 1.0, freq_mhz: 2500.0 },
        ], None);
        let admit_and_clear = |run: &str, freq: f64| {
            NativeRecovery::admit_sweep_record(&store, &v1_record(run, "t0", "applying"),
                |_d: &str| Some(curve_with_freq(freq))).unwrap();
            let journal = store.read().unwrap().unwrap();
            store.clear_if_matches(&journal).unwrap();
        };
        admit_and_clear("run-a", 2000.0);
        admit_and_clear("run-b", 2000.0);
        for i in 3..=32 { admit_and_clear(&format!("run-{i}"), 2000.0); }
        // 32 records retained (run-a .. run-32): A tombstone still present.
        assert!(store.restore_provenance("gpu-a", "run-a", "t0").is_some_and(|p| p.retired));
        assert!(NativeRecovery::admit_sweep_record(&store, &v1_record("run-a", "t0", "applying"),
            |_d: &str| Some(curve_with_freq(2100.0))).is_err(),
            "retired identity rejected while retained (bounded contract)");
        // One newer cleared run evicts A's tombstone (33rd record).
        admit_and_clear("run-33", 2000.0);
        assert!(store.restore_provenance("gpu-a", "run-a", "t0").is_none(), "A tombstone evicted at the cap");
        // Fresh admission with NEW evidence: authority is the new capture,
        // never the retired record (baseline freq differs: 2100 not 2000).
        NativeRecovery::admit_sweep_record(&store, &v1_record("run-a", "t0", "applying"),
            |_d: &str| Some(curve_with_freq(2100.0))).unwrap();
        let fresh = store.restore_provenance("gpu-a", "run-a", "t0").unwrap();
        assert!(!fresh.retired && !fresh.capture_failed);
        assert_eq!(fresh.baseline_target_curve[0].freq_mhz, 2100.0, "post-eviction authority is the fresh native capture, not reused tombstone data");
        drop(store);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn temperature_readback_matches_only_a_finite_recorded_value() {
        let settings = json!({"tempLimitC": 90.0});
        assert!(temperature_readback_matches(&json!({"tempLimitC": 90.0}), &settings));
        assert!(temperature_readback_matches(&json!({"tempLimitC": 90.005}), &settings), "rounding tolerance");
        assert!(!temperature_readback_matches(&json!({"tempLimitC": 70.0}), &settings));
        assert!(!temperature_readback_matches(&json!({}), &settings), "missing is not matched");
        assert!(!temperature_readback_matches(&json!({"tempLimitC": null}), &settings));
        assert!(!temperature_readback_matches(&json!({"tempLimitC": 90.0}), &json!({"tempLimitC": "hot"})),
            "a non-numeric recorded value never matches");
    }

    #[test]
    fn the_recovery_gate_takes_the_documented_order() {
        const SOURCE: &str = include_str!("native_tuning_safety.rs");
        let start = SOURCE.find("impl RecoveryGates for HostWriteGates").expect("gate impl");
        let end = SOURCE.find("#[cfg(test)]\nmod tests").expect("tests module");
        let body = &SOURCE[start..end];
        let position = |needle: &str| {
            body.find(needle).unwrap_or_else(|| panic!("missing {needle}"))
        };
        let save = position("with_save_queue");
        let drain = position("native_apply_wait_idle");
        let fifo = position("acquire_internal");
        let lock = position("apply_lock::acquire");
        let fence = position("ResetWriteFence::acquire");
        let run = position("body(HeldWriteGates::held_by_gate_owner())");
        assert!(save < drain, "SAVE_QUEUE is outermost");
        assert!(drain < fifo, "the drain waits before the FIFO turn is taken");
        assert!(fifo < lock && lock < fence && fence < run,
            "FIFO turn -> apply lock -> write fence -> transaction body");
    }

    #[test]
    fn a_mock_host_is_refused_before_any_broker_access() {
        assert_eq!(refuse_mock(true).unwrap_err(), "mock host");
        assert!(refuse_mock(false).is_ok());
    }

    #[test]
    fn an_unattached_owner_fails_closed() {
        let owner = NativeRecovery::new();
        let plan = RevertPlan::new("run-1", "pci:0x8086:0xe20b", RevertTarget::Stock, Some("tdr".into()));
        assert_eq!(owner.write_lease(&plan).unwrap_err(), "the recovery owner is not attached");
        assert_eq!(owner.apply_revert(&plan).unwrap_err(), "the recovery owner is not attached");
        assert_eq!(owner.verify_revert(&plan).unwrap_err(), "the recovery owner is not attached");
        assert_eq!(owner.clear_lease().unwrap_err(), "the recovery owner is not attached");
        assert_eq!(owner.admit(RecoveryOwner::BootRecovery).err().unwrap(),
            "the recovery owner is not attached");
    }

    #[test]
    fn only_boot_and_a_clean_shutdown_may_consume_a_manual_tuning_revert_lease() {
        assert_eq!(recovery_authority(&RecoveryOwner::BootRecovery), RecoveryAuthority::Boot);
        assert_eq!(recovery_authority(&RecoveryOwner::ShutdownRecovery),
            RecoveryAuthority::Shutdown);
        for owner in [
            RecoveryOwner::WebViewFaultRecovery,
            RecoveryOwner::InteractiveReset,
            RecoveryOwner::RunRevert("run-1".into()),
        ] {
            assert_eq!(recovery_authority(&owner), RecoveryAuthority::NonBoot, "{owner:?}");
        }
    }

    #[test]
    fn the_manual_apply_lease_is_zero_stock_and_schema_two() {
        let document = manual_apply_lease_document("manual-apply-1-42", "pci:0x8086:0xe20b");
        assert_eq!(document["schemaVersion"], json!(2));
        assert_eq!(document["stage"], json!("manual"));
        assert_eq!(document["phase"], json!("applying"));
        assert_eq!(document["stockFreqOffsetMhz"], json!(0.0));
        assert_eq!(document["stockPowerLimit"], Value::Null);
        assert_eq!(document["stockVoltOffsetRaw"], Value::Null);
        assert_eq!(document["stockVramFreqOffset"], Value::Null);
        assert!(document.get("vf").is_none());
        let journal: Journal = serde_json::from_value(document).unwrap();
        arc_power_tauri::backend::auto_oc::validate_journal(&journal).unwrap();
        assert!(arc_power_tauri::backend::auto_oc::manual_zero_stock_lease(&journal));
    }

    struct TempLease(std::path::PathBuf);
    impl TempLease {
        fn new() -> Self {
            let root = std::env::temp_dir()
                .join(format!("arc-manual-lease-{:032x}", rand::random::<u128>()));
            std::fs::create_dir(&root).unwrap();
            Self(root)
        }
    }
    impl Drop for TempLease {
        fn drop(&mut self) {
            if self.0.parent() == Some(std::env::temp_dir().as_path()) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    }

    #[test]
    fn the_manual_apply_lease_is_written_before_the_setter_and_never_replaced() {
        let temp = TempLease::new();
        let store = AutoOcJournalStore::new(temp.0.clone()).unwrap();
        let mut order = Vec::new();
        // The fake setter observes what the real store already holds. The
        // lease must be durable before it runs, not after.
        let mut setter = |store: &AutoOcJournalStore| {
            order.push(if store.pending() { "setter-sees-lease" } else { "setter-sees-nothing" });
        };
        store.write_manual_lease(&manual_apply_lease_document("manual-apply-1", "pci:0x8086:0xe20b"))
            .unwrap();
        setter(&store);
        assert_eq!(order, vec!["setter-sees-lease"]);

        // A second apply while the record is pending refuses the write and
        // leaves the exact first record untouched.
        let error = store
            .write_manual_lease(&manual_apply_lease_document("manual-apply-2", "pci:0x8086:0xe20b"))
            .unwrap_err();
        assert!(error.contains("already pending"), "{error}");
        let held = store.read().unwrap().unwrap();
        assert_eq!(held.run_id, "manual-apply-1");
        assert_eq!(held.phase, "applying");
        assert_eq!(held.stage.as_deref(), Some("manual"));
    }

    #[test]
    fn every_owner_has_one_reason_label() {
        assert_eq!(recovery_owner_label(&RecoveryOwner::BootRecovery), "boot");
        assert_eq!(recovery_owner_label(&RecoveryOwner::ShutdownRecovery), "shutdown");
        assert_eq!(recovery_owner_label(&RecoveryOwner::WebViewFaultRecovery),
            "webview2-process-failed");
        assert_eq!(recovery_owner_label(&RecoveryOwner::InteractiveReset), "interactive-reset");
        assert_eq!(recovery_owner_label(&RecoveryOwner::RunRevert("run-1".into())), "run-revert");
    }

    #[test]
    fn the_lease_is_journal_first_stock_and_schema_two_manual() {
        let plan = RevertPlan::new("run-1", "pci:0x8086:0xe20b", RevertTarget::Stock, Some("tdr".into()));
        let document = lease_document(&plan);
        assert_eq!(document["schemaVersion"], json!(2));
        assert_eq!(document["phase"], json!("applying"));
        assert_eq!(document["stage"], json!("manual"));
        assert_eq!(document["stockFreqOffsetMhz"], json!(0.0));
        assert_eq!(document["stockPowerLimit"], Value::Null);
        assert_eq!(document["stockVoltOffsetRaw"], Value::Null);
        assert_eq!(document["stockVramFreqOffset"], Value::Null);
        assert!(document.get("stockVfCurve").is_none());
        // The document must validate as a real journal (manual has no vf block).
        let journal: arc_power_tauri::backend::auto_oc::Journal =
            serde_json::from_value(document).unwrap();
        arc_power_tauri::backend::auto_oc::validate_journal(&journal).unwrap();
    }

    #[test]
    fn the_stock_lease_does_not_record_temperature_or_fan_values() {
        let plan = RevertPlan::new("run-1", "pci:0x8086:0xe20b", RevertTarget::Stock, Some("whea".into()));
        let document = lease_document(&plan);
        assert_eq!(document["stockTempLimit"], Value::Null);
        assert_eq!(document["stockFanMode"], Value::Null);
        let journal: arc_power_tauri::backend::auto_oc::Journal = serde_json::from_value(document).unwrap();
        arc_power_tauri::backend::auto_oc::validate_journal(&journal).unwrap();
        assert!(arc_power_tauri::backend::auto_oc::manual_zero_stock_lease(&journal));
    }

    fn lkg_entry() -> LkgEntry {
        use arc_power_tauri::backend::vf_curve::VfCurvePoint;
        LkgEntry {
            run_id: "stability-1".into(), session_id: "1766000000123-456".into(),
            verified_at: "2026-12-08T00:00:00.000Z".into(), outcome: "passed".into(),
            core_offset_mhz: Some(150.0), power_limit_raw: Some(115.0),
            volt_offset_raw: Some(-0.05), vram_freq_raw: Some(0.0),
            fan_mode: Some("auto".into()),
            vf_curve: Some(vec![
                VfCurvePoint { voltage_v: 0.7, freq_mhz: 1200.0 },
                VfCurvePoint { voltage_v: 0.9, freq_mhz: 2800.0 },
            ]),
        }
    }

    #[test]
    fn the_lkg_lease_records_the_tuple_it_is_about_to_restore() {
        let plan = RevertPlan::new("stability-2", "pci:0x8086:0xe20b", RevertTarget::Lkg,
            Some("gpu-temperature".into()));
        let document = lkg_lease_document(&plan, &lkg_entry());
        assert_eq!(document["schemaVersion"], json!(2), "the journal schema does not change");
        assert_eq!(document["stage"], json!("manual"));
        assert_eq!(document["phase"], json!("applying"));
        assert_eq!(document["stockFreqOffsetMhz"], json!(150.0));
        assert_eq!(document["stockPowerLimit"], json!(115.0));
        assert_eq!(document["stockVoltOffsetRaw"], json!(-0.05));
        assert_eq!(document["stockVramFreqOffset"], json!(0.0));
        assert_eq!(document["stockVfCurve"][1], json!({"voltageV": 0.9, "freqMhz": 2800.0}));
        // The manual schema refuses a fan mode, so the LKG store stays the
        // authority for it and the lease never claims one.
        assert_eq!(document["stockFanMode"], Value::Null);
        let journal: Journal = serde_json::from_value(document).unwrap();
        arc_power_tauri::backend::auto_oc::validate_journal(&journal).unwrap();
        assert!(!arc_power_tauri::backend::auto_oc::manual_zero_stock_lease(&journal),
            "an LKG lease describes the LKG tuple, never a whole-device stock reset");
    }

    #[test]
    fn the_lkg_lease_never_invents_a_control_the_record_did_not_carry() {
        let plan = RevertPlan::new("stability-2", "pci:0x8086:0xe20b", RevertTarget::Lkg, None);
        let entry = LkgEntry { power_limit_raw: None, volt_offset_raw: None, vram_freq_raw: None,
            fan_mode: None, vf_curve: None, ..lkg_entry() };
        let document = lkg_lease_document(&plan, &entry);
        for key in ["stockPowerLimit", "stockVoltOffsetRaw", "stockVramFreqOffset", "stockVfCurve"] {
            assert!(document.get(key).is_none(), "an unreadable control is absent: {key}");
        }
        assert_eq!(document["stockFreqOffsetMhz"], json!(150.0));
        let journal: Journal = serde_json::from_value(document).unwrap();
        arc_power_tauri::backend::auto_oc::validate_journal(&journal).unwrap();
        assert!(journal.stock_power_limit.is_none());
        assert_eq!(journal.stock_freq_offset_mhz, Some(150.0));
    }

    #[test]
    fn the_lkg_lease_is_durable_and_is_never_replaced_or_adopted() {
        let temp = TempLease::new();
        let store = AutoOcJournalStore::new(temp.0.clone()).unwrap();
        let plan = RevertPlan::new("stability-2", ADOPT_DEVICE, RevertTarget::Lkg,
            Some("gpu-temperature".into()));
        let claim = store.adopt_or_claim_manual_lease(
            &lkg_lease_document(&plan, &lkg_entry()), plan.device_key(),
            ManualLeaseAdoption::Lkg, &same_device_aliases).unwrap();
        assert_eq!(claim, ("stability-2".to_owned(), ADOPT_DEVICE.to_owned()));
        let journal = store.read().unwrap().unwrap();
        assert_eq!(journal.stage.as_deref(), Some("manual"));
        assert_eq!(journal.phase, "applying");
        assert_eq!(journal.stock_freq_offset_mhz, Some(150.0));
        assert_eq!(journal.stock_power_limit, Some(115.0));
        assert_eq!(journal.stock_vf_curve.as_ref().map(Vec::len), Some(2));
        // The pending LKG evidence is never overwritten by a second revert...
        assert!(store.adopt_or_claim_manual_lease(
            &lkg_lease_document(&plan, &lkg_entry()), plan.device_key(),
            ManualLeaseAdoption::Lkg, &same_device_aliases).is_err());
        // ...and a stock revert may not adopt it: it describes another end state.
        assert!(store.adopt_or_claim_manual_lease(
            &lease_document(&plan), plan.device_key(),
            ManualLeaseAdoption::Stock, &same_device_aliases).is_err());
    }

    /// A store-backed tuning owner: the real `AutoOcJournalStore` plus a fake
    /// card, mirroring the `NativeRecovery` finalizer sequence. The runtime's
    /// `finalize_revert` calls exactly these four trait methods in this order,
    /// so `Ok(())` here is the `reverted:true` outcome.
    struct StoreBackedOwner {
        store: AutoOcJournalStore,
        card_stock: Mutex<bool>,
        card_lkg: Mutex<bool>,
        claimed: Mutex<Option<(String, String)>>,
        adopted: Mutex<Option<String>>,
        calls: Mutex<Vec<&'static str>>,
    }

    impl StoreBackedOwner {
        fn new(store: AutoOcJournalStore) -> Self {
            Self { store, card_stock: Mutex::new(false), card_lkg: Mutex::new(false),
                claimed: Mutex::new(None), adopted: Mutex::new(None),
                calls: Mutex::new(Vec::new()) }
        }
    }

    impl TuningSafetyIo for StoreBackedOwner {
        fn write_lease(&self, plan: &RevertPlan) -> Result<(), String> {
            self.calls.lock().unwrap().push("write_lease");
            let document = match plan.target() {
                RevertTarget::Stock => lease_document(plan),
                RevertTarget::Lkg => lkg_lease_document(plan, &lkg_entry()),
            };
            let adoption = match plan.target() {
                RevertTarget::Stock => ManualLeaseAdoption::Stock,
                RevertTarget::Lkg => ManualLeaseAdoption::Lkg,
            };
            let claim = self.store.adopt_or_claim_manual_lease(
                &document, plan.device_key(), adoption, &same_device_aliases)?;
            *self.adopted.lock().unwrap() = Some(claim.0.clone());
            *self.claimed.lock().unwrap() = Some(claim);
            Ok(())
        }
        fn apply_revert(&self, plan: &RevertPlan) -> Result<(), String> {
            self.calls.lock().unwrap().push("apply_revert");
            match plan.target() {
                RevertTarget::Stock => *self.card_stock.lock().unwrap() = true,
                RevertTarget::Lkg => *self.card_lkg.lock().unwrap() = true,
            }
            Ok(())
        }
        fn verify_revert(&self, plan: &RevertPlan) -> Result<RevertVerification, String> {
            self.calls.lock().unwrap().push("verify_revert");
            let claimed = self.claimed.lock().unwrap().clone();
            let journal = self.store.read()?
                .ok_or_else(|| "the revert lease is missing".to_owned())?;
            let same_device = claimed.as_ref().is_some_and(|(_, owned_key)|
                same_device_aliases(owned_key, plan.device_key()));
            owned_applying_lease(claimed.as_ref(), &journal, plan, same_device)?;
            let verified = match plan.target() {
                RevertTarget::Stock => *self.card_stock.lock().unwrap(),
                RevertTarget::Lkg => *self.card_lkg.lock().unwrap(),
            };
            Ok(if verified {
                RevertVerification::verified(plan.target())
            } else {
                RevertVerification::missed(plan.target(), None)
            })
        }
        fn clear_lease(&self) -> Result<(), String> {
            self.calls.lock().unwrap().push("clear_lease");
            let (run_id, device_key) = self.claimed.lock().unwrap().clone()
                .ok_or_else(|| "no manual tuning-revert lease is owned by this finalizer".to_owned())?;
            self.store.complete_manual_lease(&run_id, &device_key)?;
            *self.claimed.lock().unwrap() = None;
            Ok(())
        }
        fn session_lkg(&self, _device_key: &str) -> Option<Value> { None }
        fn record_lkg(&self, _device_key: &str, _run_id: &str) -> Result<Option<Value>, String> {
            Ok(None)
        }
    }

    /// Exactly `stability_runtime::finalize_revert`'s body: the read-back
    /// decides, and a verified revert names the end state it actually reached.
    fn finalize_like(tuning: &dyn TuningSafetyIo, plan: &RevertPlan)
        -> Result<RevertVerification, String> {
        tuning.write_lease(plan)?;
        tuning.apply_revert(plan)?;
        let landed = tuning.verify_revert(plan)?;
        if !landed.verified {
            return Err(landed.note
                .unwrap_or_else(|| "the revert read-back does not match the target".into()));
        }
        tuning.clear_lease()?;
        Ok(landed)
    }

    const ADOPT_DEVICE: &str = "pci:0x8086:0xe20b";
    const CANONICAL_ADOPT_DEVICE: &str = "pci:0x00008086:0x0000e20b@3:0.0";
    const OTHER_ADOPT_DEVICE: &str = "pci:0x00008086:0x0000e20c@4:0.0";

    fn alias_rows() -> Vec<Value> {
        vec![
            json!({
                "id": 0, "name": "Intel Arc B580", "deviceKey": CANONICAL_ADOPT_DEVICE,
                "pciVendorId": "0x00008086", "pciDeviceId": "0x0000e20b",
                "bdf": {"bus": 3, "device": 0, "function": 0},
                "luid": "0x00000000:0x00000001",
            }),
            json!({
                "id": 1, "name": "Intel Arc B580", "deviceKey": OTHER_ADOPT_DEVICE,
                "pciVendorId": "0x00008086", "pciDeviceId": "0x0000e20c",
                "bdf": {"bus": 4, "device": 0, "function": 0},
                "luid": "0x00000000:0x00000002",
            }),
        ]
    }

    /// The production comparator over a fixed inventory (the owner's live
    /// comparator reads the merged native inventory).
    fn same_device_aliases(left: &str, right: &str) -> bool {
        tuning_recovery::same_physical_device_in(&alias_rows(), left, right)
    }

    #[test]
    fn a_failed_validation_finalizer_adopts_the_manual_apply_lease_and_reverts() {
        let temp = TempLease::new();
        let store = AutoOcJournalStore::new(temp.0.clone()).unwrap();
        // The Tuning-page apply wrote its durable lease before the setter.
        store.write_manual_lease(&manual_apply_lease_document("manual-apply-1", ADOPT_DEVICE))
            .unwrap();
        let owner = StoreBackedOwner::new(store);
        let plan = RevertPlan::new("stability-run-1", ADOPT_DEVICE, RevertTarget::Stock,
            Some("whea".into()));

        // The failed validation's finalizer must succeed, not report
        // `reverted:false`: it adopts the pending manual lease, resets the
        // fake card to stock and completes that exact record.
        assert!(finalize_like(&owner, &plan).is_ok());
        assert_eq!(*owner.adopted.lock().unwrap(), Some("manual-apply-1".to_owned()),
            "the adopted record keeps its own run id; the plan id is not written");
        assert_eq!(*owner.card_stock.lock().unwrap(), true, "the card was restored to stock");
        assert!(owner.store.read().unwrap().is_none(), "the manual lease was completed");
        assert_eq!(*owner.calls.lock().unwrap(),
            vec!["write_lease", "apply_revert", "verify_revert", "clear_lease"]);
    }

    #[test]
    fn the_failed_validation_finalizer_refuses_another_device_or_a_non_stock_lease() {
        // A pending lease for a DIFFERENT device is never adopted.
        let temp = TempLease::new();
        let store = AutoOcJournalStore::new(temp.0.clone()).unwrap();
        store.write_manual_lease(&manual_apply_lease_document(
            "manual-apply-1", "pci:0x8086:0xe20c")).unwrap();
        let owner = StoreBackedOwner::new(store);
        let plan = RevertPlan::new("stability-run-1", ADOPT_DEVICE, RevertTarget::Stock,
            Some("whea".into()));
        assert!(finalize_like(&owner, &plan).is_err());
        assert_eq!(*owner.card_stock.lock().unwrap(), false, "no write to another device's plan");
        assert!(owner.store.pending(), "the other record is left pending");
        assert_eq!(owner.store.read().unwrap().unwrap().run_id, "manual-apply-1");

        // A pending manual lease that is NOT the zero/None stock tuple is never
        // adopted either: it describes a different end state.
        let temp = TempLease::new();
        let store = AutoOcJournalStore::new(temp.0.clone()).unwrap();
        let mut non_stock = manual_apply_lease_document("manual-apply-2", ADOPT_DEVICE);
        non_stock["stockFreqOffsetMhz"] = json!(25.0);
        store.write_manual_lease(&non_stock).unwrap();
        let owner = StoreBackedOwner::new(store);
        assert!(finalize_like(&owner, &plan).is_err());
        assert_eq!(*owner.card_stock.lock().unwrap(), false);
        assert!(owner.store.pending());
    }
    #[test]
    fn a_timed_out_reset_keeps_the_write_fence_until_the_writer_stops() {
        let (release, gate) = std::sync::mpsc::channel::<()>();
        let (started_tx, started_rx) = std::sync::mpsc::channel::<()>();
        let writer = std::thread::spawn(move || {
            let _fence = acquire_write_fence().expect("the fence starts clear");
            let _ = started_tx.send(());
            let _ = gate.recv();
        });
        started_rx.recv_timeout(Duration::from_secs(2)).expect("the writer acquired the fence");
        assert!(write_in_flight(), "the writer owns the fence");
        assert!(acquire_write_fence().is_err(), "a second automatic reset is refused");
        let _ = release.send(());
        writer.join().unwrap();
        assert!(!write_in_flight(), "the fence clears only after the writer stops");
    }

    #[test]
    fn only_the_unchanged_applying_lease_this_finalizer_claimed_may_be_verified() {
        let plan = RevertPlan::new("run-1", "pci:0x8086:0xe20b", RevertTarget::Stock, Some("tdr".into()));
        let claimed = ("run-1".to_owned(), "pci:0x8086:0xe20b".to_owned());
        let record = |phase: &str| -> Journal {
            serde_json::from_value(json!({
                "schemaVersion": 2, "runId": "run-1", "deviceKey": "pci:0x8086:0xe20b",
                "phase": phase, "attempt": 0, "targetMhz": 0, "lastVerifiedMhz": 0,
                "stage": "manual", "stockFreqOffsetMhz": 0.0,
                "startedAt": "2026-12-08T00:00:00Z", "updatedAt": "2026-12-08T00:00:01Z"
            })).unwrap()
        };
        assert!(owned_applying_lease(Some(&claimed), &record("applying"), &plan, true).is_ok());
        // The claimed record's own spelling is the plan's device when the
        // canonical identity proof agrees; a false proof refuses even though
        // the strings would have matched.
        assert_eq!(
            owned_applying_lease(Some(&claimed), &record("applying"), &plan, false).unwrap_err(),
            "the manual tuning-revert lease belongs to another run or device");
        assert_eq!(
            owned_applying_lease(None, &record("applying"), &plan, true).unwrap_err(),
            "no manual tuning-revert lease is owned by this finalizer");
        for phase in ["completed", "soaking", "restoring"] {
            assert_eq!(
                owned_applying_lease(Some(&claimed), &record(phase), &plan, true).unwrap_err(),
                "the manual tuning-revert lease is no longer applying", "{phase}");
        }
        let other_run = ("run-2".to_owned(), "pci:0x8086:0xe20b".to_owned());
        assert_eq!(
            owned_applying_lease(Some(&other_run), &record("applying"), &plan, true).unwrap_err(),
            "the manual tuning-revert lease belongs to another run or device");
        let other_device = ("run-1".to_owned(), "pci:0x8086:0xe20c".to_owned());
        assert_eq!(
            owned_applying_lease(Some(&other_device), &record("applying"), &plan, false).unwrap_err(),
            "the manual tuning-revert lease belongs to another run or device");
    }

    #[test]
    fn an_lkg_finalizer_adopts_the_same_device_manual_apply_lease_and_completes_it() {
        let temp = TempLease::new();
        let store = AutoOcJournalStore::new(temp.0.clone()).unwrap();
        // The supervised Tuning apply wrote its durable manual-apply lease.
        store.write_manual_lease(&manual_apply_lease_document("manual-apply-1", ADOPT_DEVICE))
            .unwrap();
        let owner = StoreBackedOwner::new(store);
        let plan = RevertPlan::new("stability-run-1", ADOPT_DEVICE, RevertTarget::Lkg,
            Some("gpu-temperature".into()));

        // onAbort:'restore-lkg': the finalizer adopts the pending lease,
        // restores the session's LKG tuple and completes that exact record.
        assert!(finalize_like(&owner, &plan).is_ok(),
            "the supervised LKG revert must not report reverted:false");
        assert_eq!(*owner.adopted.lock().unwrap(), Some("manual-apply-1".to_owned()),
            "the adopted record keeps its own run id");
        assert_eq!(*owner.card_lkg.lock().unwrap(), true, "the LKG tuple was restored");
        assert_eq!(*owner.card_stock.lock().unwrap(), false);
        assert!(owner.store.read().unwrap().is_none(), "the adopted manual lease was completed");
        assert_eq!(*owner.calls.lock().unwrap(),
            vec!["write_lease", "apply_revert", "verify_revert", "clear_lease"]);
    }

    #[test]
    fn an_lkg_finalizer_adopts_an_alias_spelling_and_refuses_another_device() {
        // The manual lease was recorded under the legacy model-only spelling;
        // the plan names the canonical key. Same physical adapter, so adopt.
        let temp = TempLease::new();
        let store = AutoOcJournalStore::new(temp.0.clone()).unwrap();
        store.write_manual_lease(&manual_apply_lease_document("manual-apply-1", ADOPT_DEVICE))
            .unwrap();
        let owner = StoreBackedOwner::new(store);
        let plan = RevertPlan::new("stability-run-1", CANONICAL_ADOPT_DEVICE, RevertTarget::Lkg,
            Some("gpu-temperature".into()));
        assert!(finalize_like(&owner, &plan).is_ok());
        assert_eq!(*owner.adopted.lock().unwrap(), Some("manual-apply-1".to_owned()));
        assert!(owner.store.read().unwrap().is_none());

        // A genuinely different device is never adopted and stays pending.
        let temp = TempLease::new();
        let store = AutoOcJournalStore::new(temp.0.clone()).unwrap();
        store.write_manual_lease(&manual_apply_lease_document("manual-apply-2", OTHER_ADOPT_DEVICE))
            .unwrap();
        let owner = StoreBackedOwner::new(store);
        assert!(finalize_like(&owner, &plan).is_err());
        assert_eq!(*owner.card_lkg.lock().unwrap(), false, "no write to another device");
        assert_eq!(*owner.card_stock.lock().unwrap(), false);
        let held = owner.store.read().unwrap().unwrap();
        assert_eq!(held.run_id, "manual-apply-2");
        assert_eq!(held.device_key, OTHER_ADOPT_DEVICE);
    }
}
