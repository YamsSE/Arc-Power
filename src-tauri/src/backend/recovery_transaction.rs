//! Host-coordinated Auto Tuning recovery transaction.
//!
//! One admitted recovery performs the whole interactive "Reset" or
//! "Deactivate & Revert" decision: resolve the adapter from the native
//! inventory, prove it at stock, reconcile THIS GPU's active profile and clear
//! the exact Auto-OC journal record that was inspected - under one gate order,
//! in one worker, with one read-back proof.
//!
//! The renderer's device id, device key and active-profile id are HINTS. Every
//! decision is re-derived from the host's own inventory, settings, profiles and
//! journal; a hint that disagrees is a refusal, never a target.
//!
//! LOCK ORDER: the `RecoveryFlight` admission is outermost, then the Settings
//! `SAVE_QUEUE`, then one apply FIFO turn, then the process apply lock, then the
//! journal store's internal mutex. The reset write fence is acquired inside
//! FIFO ownership, and every other fence holder already owns the
//! `RecoveryFlight`, so the two can never deadlock. The bounded apply-worker
//! drain runs in the gate implementation immediately BEFORE the FIFO turn is
//! taken: waiting for the queue while holding the turn would wait on jobs that
//! are blocked by that turn. Once the turn and the apply lock are held, every
//! other apply is serialized behind them, so the body only re-confirms the
//! reset write fence (`write_in_flight`) without blocking.

use serde_json::{json, Map, Value};
use std::time::Duration;

use super::auto_oc::{journal_pending, Journal};
use super::gpu_capabilities::DriverReset;
use super::auto_oc_journal::{PendingJournal, RecoveryAuthority};
use super::profile_store::{
    active_profile_entries, normalize_active_profile_ids, normalize_profile_gpu_key, profile_by_id,
};
use super::tuning_recovery::{
    prove_stock_logged, restore_stock_logged, ControlRead, FanSupport, HeldWriteGates,
    MAX_RECOVERY_EVIDENCE_SEQ, RecoveryDriverResetRecord, RecoveryEvidenceLog, RecoveryHardware,
    RecoveryReadResult, RecoveryTarget, RecoveryWitness, RecoveryWaiverRecord, StockVerdict, VfDefault,
};

/// The single documented acquisition order. It appears exactly once in the
/// source (this constant); every other reference names "the documented lock
/// order" instead of repeating it.
pub const LOCK_ORDER: &str =
    "RecoveryFlight -> Settings SAVE_QUEUE -> apply FIFO turn -> process apply lock -> journal mutex";

/// The caller's bound on one recovery transaction, the same 20 s the Stability
/// revert uses. A timed-out caller returns while the worker keeps its session,
/// gates and write fence until the decision is durable.
pub const RECOVERY_TRANSACTION_DEADLINE_MS: u64 = 20_000;

/// Internal retest orchestration seam. This is deliberately not a command or
/// bridge surface; only the native recovery owner can supply its flight.
pub fn admit_retest_stability(
    runtime: &super::stability_runtime::StabilityRuntime,
    payload: &Value,
    flight: &mut Option<super::stability_runtime::RecoveryFlight>,
    owner: &super::stability_runtime::RecoveryOwner,
    device_key: &str,
    run_id: &str,
    lease: &super::tuning_takeover::RunnerLease,
) -> Result<Value, String> {
    runtime.start_private_retest(payload, flight, owner, device_key, run_id, lease)
}

/// Build a retest-only patch. VRAM is observed but never written: if the
/// candidate needs a different VRAM value the retest cannot be performed.
/// Both tuples must cover exactly the same supported axes.
pub fn retest_candidate_patch(
    before: &super::tuning_checkpoint::RawTuple,
    candidate: &super::tuning_checkpoint::RawTuple,
) -> Result<Value, String> {
    use super::tuning_checkpoint::Axis;
    before.validate()?;
    candidate.validate()?;
    if before.retained_axes != candidate.retained_axes {
        return Err("retest tuple axes changed".into());
    }
    if candidate.retained_axes.contains(&Axis::Vram) {
        let axes = [Axis::Vram].into_iter().collect();
        if !super::tuning_checkpoint::RawTuple::partial(&axes, before)
            .matches(&super::tuning_checkpoint::RawTuple::partial(&axes, candidate)) {
            return Err("retest would require a VRAM write".into());
        }
    }
    let mut patch = Map::new();
    for (axis, key) in [(Axis::Power, "powerLimitW"), (Axis::Core, "gpuFreqOffsetMhz"),
        (Axis::Voltage, "gpuVoltOffsetV")] {
        if candidate.retained_axes.contains(&axis) {
            patch.insert(key.into(), json!(candidate.scalar(axis)));
        }
    }
    if let Some(curve) = &candidate.vf_curve {
        patch.insert("vfCurve".into(), serde_json::to_value(curve).map_err(|error| error.to_string())?);
    }
    Ok(Value::Object(patch))
}

/// A retest's identity-bound hardware seam. The implementation must write
/// inline using the supplied held-gate token and return the full apply reply.
pub trait RetestCandidateHardware {
    fn apply_patch(&mut self, patch: &Value, held: HeldWriteGates) -> Result<Value, String>;
    fn read_axis(&mut self, axis: super::tuning_checkpoint::Axis)
        -> Result<super::tuning_checkpoint::AxisRead, String>;
}

/// Called only after durable applying intent and while the caller owns the
/// complete write gate order. This never acquires or submits to the FIFO.
pub fn apply_retest_candidate_under_gates(
    permit: &super::stability_runtime::RetestApplyPermit,
    hardware: &mut dyn RetestCandidateHardware,
    held: HeldWriteGates,
    before: &super::tuning_checkpoint::RawTuple,
    candidate: &super::tuning_checkpoint::RawTuple,
) -> Result<(), String> {
    use super::tuning_checkpoint::Axis;
    permit.claim()?;
    let patch = retest_candidate_patch(before, candidate)?;
    let settings = patch.as_object().ok_or("retest patch is invalid")?;
    if !settings.is_empty() {
        let reply = hardware.apply_patch(&patch, held)?;
        let result = reply.get("result").ok_or("retest setter omitted its outcome")?;
        if result.get("ok").and_then(Value::as_bool) != Some(true) {
            return Err("retest setter failed or its outcome is unknown".into());
        }
        let controls = result.get("perControl").and_then(Value::as_object)
            .ok_or("retest setter omitted per-control outcomes")?;
        for key in settings.keys() {
            if controls.get(key).and_then(|entry| entry.get("ok")).and_then(Value::as_bool) != Some(true) {
                return Err(format!("retest setter did not confirm {key}"));
            }
        }
    }
    verify_retest_candidate_applied(hardware, candidate)
}

/// Independent post-window proof: one fresh identity-bound read per axis,
/// compared with the normalized model. It writes nothing.
pub fn verify_retest_candidate_applied(hardware: &mut dyn RetestCandidateHardware,
    candidate: &super::tuning_checkpoint::RawTuple) -> Result<(), String> {
    use super::tuning_checkpoint::Axis;
    candidate.validate()?;
    // One fresh identity-bound read per axis, including unchanged VRAM. A
    // setter reply or a shared pre-write snapshot is not independent proof.
    for axis in &candidate.retained_axes {
        let observed = hardware.read_axis(*axis)?;
        if observed.axis != *axis { return Err("retest read returned the wrong axis".into()); }
        let matches = match axis {
            Axis::Vf => match (candidate.vf_curve.as_deref(), observed.curve.as_deref()) {
                (Some(expected), Some(actual)) => super::auto_oc::vf_restore_curve_matches(expected, actual),
                _ => false,
            },
            _ => match (candidate.scalar(*axis), observed.value) {
                (Some(expected), Some(actual)) => super::auto_oc::stock_matches(expected, actual),
                _ => false,
            },
        };
        if !matches { return Err(format!("retest read-back mismatch on {}", axis.as_str())); }
    }
    Ok(())
}

/// Which recovery the renderer asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecoveryKind {
    /// Plain Reset: refuse when this GPU still has an active profile.
    Reset,
    /// Deactivate & Revert: clear this GPU's active profile, then reset.
    DeactivateReset,
}

/// A validated recovery request. `expected_target` keeps the renderer's
/// physical hint only so the host can REFUSE when it disagrees; it is never a
/// write target.
#[derive(Clone, Debug, PartialEq)]
pub struct RecoveryRequest {
    pub kind: RecoveryKind,
    pub expected_target: Value,
    pub expected_active_profile_id: Option<String>,
}

impl RecoveryRequest {
    pub fn parse(request: &Value) -> Result<Self, String> {
        let object = request
            .as_object()
            .ok_or_else(|| "the recovery request must be an object".to_owned())?;
        let kind = match object.get("kind").and_then(Value::as_str) {
            Some("reset") => RecoveryKind::Reset,
            Some("deactivate-reset") => RecoveryKind::DeactivateReset,
            _ => {
                return Err(
                    "the recovery request kind must be 'reset' or 'deactivate-reset'".to_owned(),
                )
            }
        };
        let expected_target = object
            .get("expectedTarget")
            .cloned()
            .ok_or_else(|| "the recovery request carries no expected target".to_owned())?;
        let target = expected_target
            .as_object()
            .ok_or_else(|| "the recovery expected target must be an object".to_owned())?;
        if target
            .get("deviceKey")
            .and_then(Value::as_str)
            .filter(|key| !key.trim().is_empty())
            .is_none()
        {
            return Err("the recovery expected target names no device key".to_owned());
        }
        if !target.get("physicalTarget").is_some_and(Value::is_object) {
            return Err("the recovery expected target carries no physical target".to_owned());
        }
        let expected_active_profile_id = match object.get("expectedActiveProfileId") {
            None | Some(Value::Null) => None,
            Some(Value::String(id)) if !id.is_empty() => Some(id.clone()),
            Some(_) => {
                return Err("expectedActiveProfileId must be a profile id or null".to_owned())
            }
        };
        Ok(Self {
            kind,
            expected_target,
            expected_active_profile_id,
        })
    }
}

/// The terminal status of one transaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecoveryStatus {
    StockProven,
    StockProvenProfileCleared,
    AlreadyStock,
    Refused,
    Failed,
    Timeout,
    JournalChanged,
    ProfileChanged,
}

impl RecoveryStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::StockProven => "stock-proven",
            Self::StockProvenProfileCleared => "stock-proven-profile-cleared",
            Self::AlreadyStock => "already-stock",
            Self::Refused => "refused",
            Self::Failed => "failed",
            Self::Timeout => "timeout",
            Self::JournalChanged => "journal-changed",
            Self::ProfileChanged => "profile-changed",
        }
    }
}

/// The machine-readable reason carried beside a non-success status.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecoveryCode {
    Busy,
    Mock,
    Identity,
    ManualLease,
    JournalUnreadable,
    ProfileChanged,
    JournalChanged,
    RestoreFailed,
    ProfileClearFailed,
    Timeout,
}

impl RecoveryCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Busy => "busy",
            Self::Mock => "mock",
            Self::Identity => "identity",
            Self::ManualLease => "manual-lease",
            Self::JournalUnreadable => "journal-unreadable",
            Self::ProfileChanged => "profile-changed",
            Self::JournalChanged => "journal-changed",
            Self::RestoreFailed => "restore-failed",
            Self::ProfileClearFailed => "profile-clear-failed",
            Self::Timeout => "timeout",
        }
    }
}

/// What the transaction did with the journal record it inspected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JournalDisposition {
    Cleared,
    Kept,
    None,
}

impl JournalDisposition {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cleared => "cleared",
            Self::Kept => "kept",
            Self::None => "none",
        }
    }
}

/// What the transaction did with this GPU's active profile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActiveProfileDisposition {
    Cleared,
    None,
    Kept,
}

impl ActiveProfileDisposition {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cleared => "cleared",
            Self::None => "none",
            Self::Kept => "kept",
        }
    }
}

const MAX_SAFE_SEQ: u64 = MAX_RECOVERY_EVIDENCE_SEQ;
#[derive(Clone, Debug, PartialEq)] struct ReadAttempt { seq: u64, source: &'static str, phase: &'static str, device_key: String, error: Option<String> }
#[derive(Clone, Debug, PartialEq)] struct StateRead { seq: u64, state: Value, verdict: Option<&'static str>, reason: Option<String> }
impl StateRead {
    fn new(seq: u64, state: Value, verdict: Option<&'static str>, reason: Option<String>) -> Result<Self, String> {
        let valid = match (verdict, reason.as_deref()) {
            (None | Some("stock"), None) => true,
            (Some("not-stock" | "unprovable"), Some(reason)) => !reason.is_empty(),
            _ => false,
        };
        if seq == 0 || seq > MAX_SAFE_SEQ || !valid { return Err("invalid state-read evidence".into()); }
        Ok(Self { seq, state, verdict, reason })
    }
}
#[derive(Clone, Debug, PartialEq)] struct RequestEvidence { kind: &'static str, expected_active_profile_id: Option<String> }
#[derive(Clone, Debug, PartialEq)] struct TargetEvidence { device_key: String, bdf: String }
#[derive(Clone, Debug, PartialEq)] struct LeaseEvidence { disposition: &'static str, inspected: &'static str, stage: Option<String>, run_id: Option<String>, clear: &'static str }
#[derive(Clone, Debug, PartialEq)] enum FinalRead { Ok(Value), Error(String) }
#[allow(dead_code)] #[derive(Clone, Debug, PartialEq)] enum DriverResetEvidence { Reset, Unavailable, Error(String) }
#[allow(dead_code)] #[derive(Clone, Debug, PartialEq)] enum WaiverEvidence { Discarded, Unavailable }
#[derive(Clone, Debug, PartialEq)] struct PartialResetWarning { state: &'static str, reason: String, read_seqs: Vec<u64>, stock_verdict: Option<&'static str> }
impl PartialResetWarning {
    #[allow(dead_code)]
    fn new(state: &'static str, reason: &str, read_seqs: Vec<u64>, write_attempted: bool,
        stock_verdict: Option<&'static str>, reads: Option<&[ReadAttempt]>) -> Result<Self, String> {
        let mut seen = std::collections::BTreeSet::new();
        let seqs_ok = read_seqs.iter().all(|&seq| seq != 0 && seq <= MAX_SAFE_SEQ && seen.insert(seq)
            && reads.is_some_and(|reads| reads.iter().any(|read| read.seq == seq)));
        if !write_attempted || reads.is_none() || !matches!(state, "possible" | "unprovable")
            || !matches!(stock_verdict, None | Some("not-stock" | "unprovable"))
            || !seqs_ok || (read_seqs.is_empty() && (state != "unprovable" || stock_verdict.is_some())) {
            return Err("invalid partial-reset warning evidence".into()); }
        Ok(Self { state, reason: reason.to_owned(), read_seqs, stock_verdict })
    }
    fn to_json(&self) -> Value { json!({"state": self.state, "reason": &self.reason, "evidence": {
        "readSeqs": &self.read_seqs, "writeAttempted": true, "stockVerdict": &self.stock_verdict}}) }
}
#[derive(Clone, Debug, Default, PartialEq)]
struct ReplyEvidence {
    witness: Option<RecoveryWitness>, driver_reset: Option<DriverResetEvidence>, waiver: Option<WaiverEvidence>,
    reads: Option<Vec<ReadAttempt>>, state_reads: Option<Vec<StateRead>>, target: Option<TargetEvidence>,
    last_attempt_unix_ms: Option<u64>, lease: Option<LeaseEvidence>, partial_reset_warning: Option<PartialResetWarning>,
    request: Option<RequestEvidence>, per_control: Option<std::collections::BTreeMap<String, Value>>, final_read: Option<FinalRead>, last_reported_w: Option<f64>,
}
impl ReplyEvidence {
    fn new(request: &RecoveryRequest, target: &RecoveryTarget) -> Self {
        let bdf = target.fingerprint().bdf; Self { request: Some(RequestEvidence { kind: match request.kind {
                RecoveryKind::Reset => "reset", RecoveryKind::DeactivateReset => "deactivate-reset" },
                expected_active_profile_id: request.expected_active_profile_id.clone() }),
            target: Some(TargetEvidence { device_key: target.device_key().to_owned(),
                bdf: format!("{}:{}.{}", bdf.0, bdf.1, bdf.2) }), ..Self::default() }
    }
    fn set_lease(&mut self, inspected: &'static str, record: Option<&Journal>, clear: &'static str, disposition: &'static str) {
        self.lease = Some(LeaseEvidence { disposition, inspected, clear, stage: record.and_then(|r| r.stage.clone()), run_id: record.map(|r| r.run_id.clone()) });
    }
    fn merge_log(&mut self, log: RecoveryEvidenceLog) -> Result<(), String> {
        let mut merged = self.clone();
        let mut expected = match self.reads.as_ref().and_then(|reads| reads.last()) {
            Some(last) if last.seq == 0 || last.seq > MAX_SAFE_SEQ => return Err("invalid existing read evidence".into()),
            Some(last) => last.seq.checked_add(1).ok_or("recovery read sequence overflow")?,
            None => 1,
        };
        let (mut attempts, mut state_reads) = (Vec::new(), Vec::new());
        for record in log.reads() {
            if record.seq == 0 || record.seq > MAX_SAFE_SEQ || record.seq != expected { return Err("invalid recovery evidence sequence".into()); }
            expected = record.seq.checked_add(1).ok_or("recovery read sequence overflow")?;
            let error = match &record.result {
                RecoveryReadResult::Ok { state, verdict } => {
                    state_reads.push(StateRead::new(record.seq, state.clone(), verdict.as_ref().map(|v| v.verdict()),
                        verdict.as_ref().and_then(|v| v.reason()).map(str::to_owned))?); None
                }
                RecoveryReadResult::Error { error } => Some(error.clone()),
            };
            attempts.push(ReadAttempt { seq: record.seq, source: record.source.as_str(), phase: record.phase.as_str(),
                device_key: record.device_key.clone(), error });
        }
        if log.next_seq() != expected { return Err("recovery evidence sequence does not continue".into()); }
        if !attempts.is_empty() {
            merged.reads.get_or_insert_with(Vec::new).extend(attempts);
            merged.state_reads.get_or_insert_with(Vec::new).extend(state_reads);
        }
        if let Some(warning) = log.partial_reset_warning() {
            if merged.partial_reset_warning.is_some() { return Err("duplicate partial-reset warning".into()); }
            let mapped = PartialResetWarning::new(warning.state.as_str(), &warning.reason, warning.read_seqs.clone(),
                warning.write_attempted, warning.stock_verdict.map(|v| v.as_str()), Some(merged.reads.as_deref().unwrap_or(&[])))?;
            merged.partial_reset_warning = Some(mapped);
        }
        merged.witness = log.witness().cloned();
        merged.driver_reset = log.driver_reset().map(|record| match record {
            RecoveryDriverResetRecord::Reset => DriverResetEvidence::Reset, RecoveryDriverResetRecord::Unavailable => DriverResetEvidence::Unavailable,
            RecoveryDriverResetRecord::Error(error) => DriverResetEvidence::Error(error.clone()),
        });
        merged.waiver = log.waiver().map(|record| match record {
            RecoveryWaiverRecord::Discarded => WaiverEvidence::Discarded, RecoveryWaiverRecord::Unavailable => WaiverEvidence::Unavailable,
        });
        *self = merged; Ok(())
    }
    fn final_read(&mut self, target: &RecoveryTarget, result: Result<Value, String>) -> Option<Value> {
        let next = match self.reads.as_ref().and_then(|reads| reads.last()) {
            None => Some(1),
            Some(last) => last.seq.checked_add(1).filter(|seq| *seq <= MAX_SAFE_SEQ),
        };
        let key = target.device_key().to_owned();
        match result {
            Ok(state) => {
                if let Some(seq) = next {
                    self.reads.get_or_insert_with(Vec::new).push(ReadAttempt { seq, source: "state", phase: "final-reply", device_key: key.clone(), error: None });
                    if let Ok(read) = StateRead::new(seq, state.clone(), None, None) { self.state_reads.get_or_insert_with(Vec::new).push(read); }
                    self.final_read = Some(FinalRead::Ok(state.clone()));
                }
                Some(state)
            }
            Err(error) => {
                if let Some(seq) = next {
                    self.reads.get_or_insert_with(Vec::new).push(ReadAttempt { seq, source: "state", phase: "final-reply", device_key: key, error: Some(error.clone()) });
                    self.final_read = Some(FinalRead::Error(error));
                }
                None
            }
        }
    }
    fn to_json(&self, proven: bool) -> Value {
        let mut map = Map::new();
        if let Some(w) = &self.witness {
            let controls: Map<String, Value> = w.controls.iter().map(|(key, read)| ((*key).into(), match read {
                ControlRead::Unsupported => json!({"support": "unsupported"}),
                ControlRead::Supported { default } => json!({"support": "supported", "default": default}) })).collect();
            let vf = match &w.vf {
                VfDefault::Unsupported => json!({"support": "unsupported"}),
                VfDefault::Supported { stock } => json!({"support": "supported", "stock": stock.as_ref().map(|points|
                    points.iter().map(|p| json!({"voltageV": p.voltage_v, "freqMhz": p.freq_mhz})).collect::<Vec<_>>())}) };
            let fan = match w.fan { FanSupport::Unsupported => "unsupported", FanSupport::Supported => "supported" };
            map.insert("witness".into(), json!({"deviceKey": &w.device_key, "ocSupported": w.oc_supported,
                "controls": controls, "fan": fan, "vf": vf}));
        }
        if let Some(reset) = &self.driver_reset { map.insert("driverReset".into(), match reset {
            DriverResetEvidence::Reset => json!({"outcome": "reset"}), DriverResetEvidence::Unavailable => json!({"outcome": "unavailable"}),
            DriverResetEvidence::Error(error) => json!({"outcome": "error", "error": error}) }); }
        if let Some(waiver) = &self.waiver { let outcome = match waiver { WaiverEvidence::Discarded => "discarded", WaiverEvidence::Unavailable => "unavailable" };
            map.insert("waiver".into(), json!({"outcome": outcome})); }
        if let Some(reads) = self.reads.as_ref().filter(|reads| !reads.is_empty()) {
            map.insert("reads".into(), Value::Array(reads.iter().map(|read| {
                let mut entry = json!({"seq": read.seq, "source": read.source, "phase": read.phase, "deviceKey": &read.device_key,
                    "outcome": if read.error.is_some() { "error" } else { "ok" }});
                if let Some(error) = &read.error { entry["error"] = json!(error); }
                entry }).collect()));
        }
        if let Some(reads) = self.state_reads.as_ref().filter(|reads| !reads.is_empty()) {
            map.insert("stateReads".into(), Value::Array(reads.iter().map(|read| {
                let mut entry = json!({"seq": read.seq, "state": &read.state});
                if let Some(verdict) = read.verdict { entry["verdict"] = json!(verdict); }
                if let Some(reason) = &read.reason { entry["reason"] = json!(reason); }
                entry }).collect()));
        }
        if let Some(target) = &self.target { map.insert("target".into(), json!({"deviceKey": &target.device_key, "bdf": &target.bdf})); }
        if let Some(lease) = &self.lease { map.insert("lease".into(), json!({"disposition": lease.disposition, "inspected": lease.inspected,
            "stage": &lease.stage, "runId": &lease.run_id, "clear": lease.clear})); }
        if let Some(warning) = &self.partial_reset_warning { map.insert("partialResetWarning".into(), warning.to_json()); }
        if let Some(request) = &self.request { map.insert("request".into(), json!({"kind": request.kind,
            "expectedActiveProfileId": &request.expected_active_profile_id})); }
        if let Some(read) = &self.final_read {
            let final_read = match read { FinalRead::Ok(state) => json!({"outcome": "ok", "state": state}),
                FinalRead::Error(error) => json!({"outcome": "error", "error": error}) };
            map.insert("readBack".into(), json!({"proven": proven, "finalRead": final_read}));
        }
        // lastAttemptUnixMs, perControl and lastReportedW are intentionally never serialized in N1.1.
        Value::Object(map)
    }
}

/// The reply the bridge returns. `state` is the RAW identity-bound GPU state
/// read back after the transaction (the same document the apply surface takes),
/// or null when no read was possible.
#[derive(Clone, Debug, PartialEq)]
pub struct RecoveryReply {
    pub status: RecoveryStatus,
    pub code: Option<RecoveryCode>,
    pub message: String,
    pub state: Option<Value>,
    pub read_back_proven: bool,
    pub journal: JournalDisposition,
    pub active_profile: ActiveProfileDisposition,
    pub steps: Value,
    evidence: Option<ReplyEvidence>,
}

impl RecoveryReply {
    pub fn refused(code: Option<RecoveryCode>, message: impl Into<String>) -> Self {
        Self::new(RecoveryStatus::Refused, code, message, None, false,
            JournalDisposition::None, ActiveProfileDisposition::None, json!({}))
    }

    pub fn failed(code: Option<RecoveryCode>, message: impl Into<String>) -> Self {
        Self::new(RecoveryStatus::Failed, code, message, None, false,
            JournalDisposition::None, ActiveProfileDisposition::None, json!({}))
    }

    pub fn timeout(message: impl Into<String>) -> Self {
        // A timeout never claims a journal change: the worker may still be
        // running, so the only honest disposition is "kept".
        Self::new(RecoveryStatus::Timeout, Some(RecoveryCode::Timeout), message, None, false,
            JournalDisposition::Kept, ActiveProfileDisposition::Kept, json!({}))
    }

    #[allow(clippy::too_many_arguments)]
    fn new(
        status: RecoveryStatus,
        code: Option<RecoveryCode>,
        message: impl Into<String>,
        state: Option<Value>,
        read_back_proven: bool,
        journal: JournalDisposition,
        active_profile: ActiveProfileDisposition,
        steps: Value,
    ) -> Self {
        Self {
            status,
            code,
            message: message.into(),
            state,
            read_back_proven,
            journal,
            active_profile,
            steps,
            evidence: None,
        }
    }

    fn with_evidence(mut self, evidence: ReplyEvidence) -> Self { self.evidence = Some(evidence); self }

    pub fn to_json(&self) -> Value {
        let mut map = Map::new();
        map.insert("status".into(), json!(self.status.as_str()));
        if let Some(code) = self.code {
            map.insert("code".into(), json!(code.as_str()));
        }
        map.insert("message".into(), json!(self.message));
        map.insert("state".into(), self.state.clone().unwrap_or(Value::Null));
        map.insert("readBackProven".into(), json!(self.read_back_proven));
        map.insert("journal".into(), json!(self.journal.as_str()));
        map.insert("activeProfile".into(), json!(self.active_profile.as_str()));
        map.insert("steps".into(), self.steps.clone());
        if let Some(evidence) = &self.evidence {
            let value = evidence.to_json(self.read_back_proven);
            if value.as_object().is_some_and(|e| !e.is_empty()) { map.insert("recoveryEvidence".into(), value); }
        }
        Value::Object(map)
    }
}

/// Why the gate order could not run the body.
#[derive(Debug)]
pub enum GateFailure {
    Timeout(String),
    Busy(String),
    Unavailable(String),
    Body(RecoveryReply),
}

/// The write-gate owner. The implementation owns the documented lock order for
/// the whole body: `SAVE_QUEUE`, one FIFO turn, the process apply lock, the
/// reset write fence and (through the body) the journal mutex.
pub trait RecoveryGates {
    fn with_write_gates(
        &self,
        body: &mut dyn FnMut(HeldWriteGates) -> Result<RecoveryReply, RecoveryReply>,
    ) -> Result<RecoveryReply, GateFailure>;
}

/// The journal seam. `inspect` is called exactly once per transaction and must
/// never write or touch the GPU; `clear_if_matches` is the exact-record
/// conditional clear.
pub trait RecoveryJournalIo {
    fn inspect(&self) -> PendingJournal;
    /// `Ok(true)` when the exact record was cleared, `Ok(false)` when the
    /// store now holds a different record (left alone), `Err` when the store
    /// could not be read or written.
    fn clear_if_matches(&self, expected: &Journal) -> Result<bool, String>;
}

/// The persisted documents the profile reconciliation decides from.
#[derive(Clone, Debug, PartialEq)]
pub struct SettingsDocuments {
    pub settings: Value,
    pub profiles: Vec<Value>,
}

/// A settings save failure. `committed` is the persisted settings document
/// when the failure happened AFTER the write (a startup-registration failure),
/// so the transaction can still publish and report the committed state.
#[derive(Clone, Debug, PartialEq)]
pub struct SettingsSaveFailure {
    pub message: String,
    pub committed: Option<Value>,
}

/// The settings seam. `save_deactivation` runs while the gate owns
/// `SAVE_QUEUE`; `publish_commit` runs AFTER the gates are released.
pub trait RecoverySettingsIo {
    fn load(&self) -> Result<SettingsDocuments, String>;
    fn save_deactivation(&self, patch: &Value) -> Result<Value, SettingsSaveFailure>;
    fn publish_commit(&self, settings: &Value);
}

/// Everything one transaction needs. `device_id` is the renderer's selected
/// ordinal; it is resolved against the native inventory and never trusted as
/// an identity by itself.
pub struct RecoveryContext<'a> {
    pub device_id: u64,
    pub mock: bool,
    pub hardware: &'a dyn RecoveryHardware,
    pub journal: &'a dyn RecoveryJournalIo,
    pub settings: &'a dyn RecoverySettingsIo,
    pub gates: &'a dyn RecoveryGates,
}

/// Run one recovery transaction. The caller has already admitted the
/// `RecoveryFlight` (or is a mock host, which admits nothing).
pub fn run_recovery_transaction(
    request: &RecoveryRequest,
    context: &RecoveryContext<'_>,
) -> RecoveryReply {
    if context.mock {
        return RecoveryReply::refused(
            Some(RecoveryCode::Mock),
            "The recovery transaction is not available in mock mode.",
        );
    }
    let target = match resolve_target(context.hardware, context.device_id, &request.expected_target)
    {
        Ok(target) => target,
        Err(error) => {
            return RecoveryReply::refused(Some(RecoveryCode::Identity), error);
        }
    };
    let mut committed: Option<Value> = None;
    let outcome = context.gates.with_write_gates(&mut |held| {
        execute_under_gates(request, context, &target, held, &mut committed)
    });
    // A profile clear that committed is published even when a later step (the
    // journal clear) failed: the persisted state changed and the UI must see it.
    if let Some(settings) = committed.take() {
        context.settings.publish_commit(&settings);
    }
    match outcome {
        Ok(reply) => reply,
        Err(GateFailure::Body(reply)) => reply,
        Err(GateFailure::Timeout(message)) => RecoveryReply::timeout(message),
        Err(GateFailure::Busy(message)) => {
            RecoveryReply::refused(Some(RecoveryCode::Busy), message)
        }
        Err(GateFailure::Unavailable(message)) => RecoveryReply::failed(None, message),
    }
}

/// Resolve the adapter from the native inventory by ordinal AND key. A moved
/// ordinal, a mismatched key or a physical hint that disagrees fails closed.
fn resolve_target(
    hardware: &dyn RecoveryHardware,
    device_id: u64,
    expected: &Value,
) -> Result<RecoveryTarget, String> {
    let rows = hardware.inventory()?;
    let ordinal_row = rows
        .iter()
        .find(|row| row.get("id").and_then(Value::as_u64) == Some(device_id))
        .ok_or_else(|| "the selected GPU is no longer available".to_owned())?;
    let ordinal_key = ordinal_row
        .get("deviceKey")
        .and_then(Value::as_str)
        .filter(|key| !key.is_empty())
        .ok_or_else(|| "the selected GPU has no stable device key".to_owned())?;
    let expected_key = expected
        .get("deviceKey")
        .and_then(Value::as_str)
        .filter(|key| !key.is_empty())
        .ok_or_else(|| "the expected target names no device key".to_owned())?;
    if !super::tuning_recovery::same_physical_device_in(&rows, ordinal_key, expected_key) {
        return Err(format!(
            "the expected target '{expected_key}' does not name the adapter at device {device_id}"
        ));
    }
    let target = RecoveryTarget::resolve_in(&rows, ordinal_key)?;
    let physical = expected
        .get("physicalTarget")
        .ok_or_else(|| "the expected target carries no physical identity".to_owned())?;
    super::services::recovery_identity_matches_row(&target.physical_target(), physical)
        .map_err(|error| format!("the expected target does not match the resolved adapter: {error}"))?;
    Ok(target)
}

/// The body of the transaction, run while the gate order is held.
fn execute_under_gates(
    request: &RecoveryRequest,
    context: &RecoveryContext<'_>,
    target: &RecoveryTarget,
    held: HeldWriteGates,
    committed: &mut Option<Value>,
) -> Result<RecoveryReply, RecoveryReply> {
    let hardware = context.hardware;
    let gated = GatedHardware { hardware, held };
    let mut steps = Steps::new(target); let mut evidence = ReplyEvidence::new(request, target);

    // The ordinal was resolved before admission; another owner may have moved
    // the inventory while we waited. Revalidate under the gates.
    let rows = hardware
        .inventory()
        .map_err(|error| RecoveryReply::failed(None, error))?;
    if let Err(error) = target.revalidate_in(&rows) {
        return Err(RecoveryReply::refused(Some(RecoveryCode::Identity), error));
    }

    // No drain and no fence re-check here. The gate drained the apply worker
    // and checked the reset fence BEFORE it took the FIFO turn and acquired
    // that fence: owning the turn serializes every later apply, and while the
    // RecoveryFlight is held no other fence owner can exist, so check+acquire
    // is authoritative. Asking the hardware now would observe the gate's OWN
    // fence and refuse every real transaction as busy.

    // Inspect the journal ONCE, before any GPU read or write. An unreadable
    // document is refused with no hardware IO, exactly like boot recovery.
    let inspected = context.journal.inspect();
    let mut expected_record: Option<Journal> = None;
    let mut journal_disposition = JournalDisposition::None;
    match &inspected {
        PendingJournal::Unreadable(error) => {
            steps.journal("unreadable", None, "kept"); evidence.set_lease("unreadable", None, "kept", "unknown");
            return Err(RecoveryReply::new(
                RecoveryStatus::Refused,
                Some(RecoveryCode::JournalUnreadable),
                format!("The Auto-OC journal could not be read: {error}"),
                None,
                false,
                JournalDisposition::Kept,
                ActiveProfileDisposition::None,
                steps.value(),
            ).with_evidence(evidence));
        }
        PendingJournal::None => {
            steps.journal("none", None, "not-needed"); evidence.set_lease("none", None, "not-needed", "none");
        }
        PendingJournal::Exact(journal) if journal_pending(journal) => {
            // An interactive reset is a NonBoot authority: a manual
            // tuning-revert lease belongs to the finalizer/boot and is left
            // untouched with no write.
            if !RecoveryAuthority::NonBoot.may_consume(journal) {
                steps.journal("exact", Some(journal), "kept"); evidence.set_lease("exact", Some(journal), "kept", "kept");
                return Err(RecoveryReply::new(
                    RecoveryStatus::Refused,
                    Some(RecoveryCode::ManualLease),
                    "A manual tuning-revert lease is pending; it can only be consumed at boot or a clean shutdown.",
                    None,
                    false,
                    JournalDisposition::Kept,
                    ActiveProfileDisposition::None,
                    steps.value(),
                ).with_evidence(evidence));
            }
            // The record must belong to THIS adapter: restoring one card
            // to stock and then clearing another card's sweep evidence
            // would destroy the only durable restore target it has.
            if !super::tuning_recovery::same_physical_device(
                &journal.device_key, target.device_key()) {
                steps.journal("exact", Some(journal), "kept"); evidence.set_lease("exact", Some(journal), "kept", "kept");
                return Err(RecoveryReply::new(
                    RecoveryStatus::Refused,
                    Some(RecoveryCode::JournalChanged),
                    "The Auto-OC journal belongs to another GPU; finish that recovery first.",
                    None,
                    false,
                    JournalDisposition::Kept,
                    ActiveProfileDisposition::None,
                    steps.value(),
                ).with_evidence(evidence));
            }
            steps.journal("exact", Some(journal), "pending"); evidence.set_lease("exact", Some(journal), "pending", "kept");
            journal_disposition = JournalDisposition::Kept;
            expected_record = Some(journal.clone());
        }
        PendingJournal::Exact(_completed) => {
            // A completed record is not pending: it is not this transaction's.
            steps.journal("completed", None, "not-needed"); evidence.set_lease("completed", None, "not-needed", "none");
        }
    }

    // Prove the card at stock (or reset it there) through the shared owner.
    // The pre-prove is what lets the reply distinguish "already stock" from
    // "I reset it"; restore_stock still runs in both arms so its
    // two-consecutive-prove rule owns the VF cleanup latch.
    let mut log = RecoveryEvidenceLog::new();
    let was_stock = match prove_stock_logged(&gated, target, &mut log) {
        Ok(StockVerdict::Stock) => true,
        Ok(_) => false,
        Err(error) => {
            steps.stock("unreadable", false);
            let _ = evidence.merge_log(log);
            return Err(RecoveryReply::new(
                RecoveryStatus::Failed,
                Some(RecoveryCode::RestoreFailed),
                format!("The GPU state could not be read: {error}"),
                None,
                false,
                journal_disposition,
                ActiveProfileDisposition::None,
                steps.value(),
            ).with_evidence(evidence));
        }
    };
    if !was_stock {
        // restore_stock owns revalidation, the reset/patch arm and the
        // read-back proof. It never routes the patch through the apply worker
        // while the FIFO turn is held (GatedHardware carries the token).
        let restore = restore_stock_logged(&gated, target, &mut log);
        let _ = evidence.merge_log(log);
        match restore {
            Ok(StockVerdict::Stock) => {
                steps.stock("restored", true);
            }
            Ok(StockVerdict::NotStock(reason)) | Ok(StockVerdict::Unprovable(reason)) => {
                steps.stock("failed", false);
                return Err(RecoveryReply::new(
                    RecoveryStatus::Failed,
                    Some(RecoveryCode::RestoreFailed),
                    format!("The GPU could not be proven at stock: {reason}"),
                    evidence.final_read(target, hardware.read_state(target)),
                    false,
                    journal_disposition,
                    ActiveProfileDisposition::None,
                    steps.value(),
                ).with_evidence(evidence));
            }
            Err(error) => {
                steps.stock("failed", false);
                return Err(RecoveryReply::new(
                    RecoveryStatus::Failed,
                    Some(RecoveryCode::RestoreFailed),
                    format!("The GPU could not be restored to stock: {error}"),
                    evidence.final_read(target, hardware.read_state(target)),
                    false,
                    journal_disposition,
                    ActiveProfileDisposition::None,
                    steps.value(),
                ).with_evidence(evidence));
            }
        }
    } else {
        // Run the shared restore anyway: it confirms stock with a second
        // consecutive prove and is the only owner allowed to clear the VF
        // cleanup latch.
        let restore = restore_stock_logged(&gated, target, &mut log);
        let _ = evidence.merge_log(log);
        match restore {
            Ok(StockVerdict::Stock) => steps.stock("already-stock", true),
            Ok(StockVerdict::NotStock(reason)) | Ok(StockVerdict::Unprovable(reason)) => {
                steps.stock("failed", false);
                return Err(RecoveryReply::new(
                    RecoveryStatus::Failed,
                    Some(RecoveryCode::RestoreFailed),
                    format!("The GPU could not be confirmed at stock: {reason}"),
                    evidence.final_read(target, hardware.read_state(target)),
                    false,
                    journal_disposition,
                    ActiveProfileDisposition::None,
                    steps.value(),
                ).with_evidence(evidence));
            }
            Err(error) => {
                steps.stock("failed", false);
                return Err(RecoveryReply::new(
                    RecoveryStatus::Failed,
                    Some(RecoveryCode::RestoreFailed),
                    format!("The GPU could not be confirmed at stock: {error}"),
                    evidence.final_read(target, hardware.read_state(target)),
                    false,
                    journal_disposition,
                    ActiveProfileDisposition::None,
                    steps.value(),
                ).with_evidence(evidence));
            }
        }
    }

    // Profile reconciliation runs AFTER the stock proof and BEFORE the journal
    // clear: a profile left active is a refusal that keeps the record for the
    // next attempt, never a silent reset behind the user's back.
    let mut active_profile = ActiveProfileDisposition::None;
    {
        let documents = match context.settings.load() {
            Ok(documents) => documents,
            Err(error) => {
                steps.profile("unreadable", None, "kept");
                return Err(RecoveryReply::new(
                    RecoveryStatus::Failed,
                    Some(RecoveryCode::ProfileClearFailed),
                    format!("The saved profile state could not be read: {error}"),
                    evidence.final_read(target, hardware.read_state(target)),
                    true,
                    journal_disposition,
                    ActiveProfileDisposition::Kept,
                    steps.value(),
                ).with_evidence(evidence));
            }
        };
        let resolved = resolved_active_profile_id(
            &documents.settings, &documents.profiles, target.device_key());
        match request.kind {
            RecoveryKind::Reset => {
                if let Some(id) = resolved {
                    steps.profile("refused", Some(&id), "kept");
                    return Err(RecoveryReply::new(
                        RecoveryStatus::ProfileChanged,
                        Some(RecoveryCode::ProfileChanged),
                        "An active profile was found; use Deactivate & Revert.",
                        evidence.final_read(target, hardware.read_state(target)),
                        true,
                        journal_disposition,
                        ActiveProfileDisposition::Kept,
                        steps.value(),
                    ).with_evidence(evidence));
                }
                steps.profile("none", None, "none");
            }
            RecoveryKind::DeactivateReset => {
                let expected = request.expected_active_profile_id.as_deref();
                if resolved.as_deref() != expected {
                    steps.profile("refused", resolved.as_deref(), "kept");
                    return Err(RecoveryReply::new(
                        RecoveryStatus::ProfileChanged,
                        Some(RecoveryCode::ProfileChanged),
                        "The active profile changed; refresh the tuning page and try again.",
                        evidence.final_read(target, hardware.read_state(target)),
                        true,
                        journal_disposition,
                        ActiveProfileDisposition::Kept,
                        steps.value(),
                    ).with_evidence(evidence));
                }
                match clear_active_profile(
                    context.settings, target.device_key(), &documents, committed,
                ) {
                    Ok(ProfileClear::Nothing) => {
                        steps.profile("none", resolved.as_deref(), "none");
                    }
                    // Only the boot flag changed: nothing was deactivated, so
                    // this is NOT a profile-cleared success.
                    Ok(ProfileClear::BootFlagOnly) => {
                        steps.profile("boot-flag", resolved.as_deref(), "none");
                    }
                    Ok(ProfileClear::MappingCleared) => {
                        steps.profile("cleared", resolved.as_deref(), "cleared");
                        active_profile = ActiveProfileDisposition::Cleared;
                    }
                    Err(error) => {
                        steps.profile("failed", resolved.as_deref(), error.active_profile.as_str());
                        return Err(RecoveryReply::new(
                            RecoveryStatus::Failed,
                            Some(RecoveryCode::ProfileClearFailed),
                            error.message,
                            evidence.final_read(target, hardware.read_state(target)),
                            true,
                            journal_disposition,
                            error.active_profile,
                            steps.value(),
                        ).with_evidence(evidence));
                    }
                }
            }
        }
    }

    // Clear LAST: only the exact inspected record, only after the stock proof
    // (and the profile decision) succeeded.
    if let Some(expected) = expected_record.as_ref() {
        match context.journal.clear_if_matches(expected) {
            Ok(true) => {
                steps.journal("exact", Some(expected), "cleared"); evidence.set_lease("exact", Some(expected), "cleared", "cleared");
                journal_disposition = JournalDisposition::Cleared;
            }
            Ok(false) => {
                steps.journal("exact", Some(expected), "changed"); evidence.set_lease("exact", Some(expected), "changed", "kept");
                return Err(RecoveryReply::new(
                    RecoveryStatus::JournalChanged,
                    Some(RecoveryCode::JournalChanged),
                    "The Auto-OC journal changed before it could be cleared.",
                    evidence.final_read(target, hardware.read_state(target)),
                    true,
                    JournalDisposition::Kept,
                    active_profile,
                    steps.value(),
                ).with_evidence(evidence));
            }
            Err(error) => {
                steps.journal("exact", Some(expected), "failed"); evidence.set_lease("exact", Some(expected), "failed", "kept");
                return Err(RecoveryReply::new(
                    RecoveryStatus::JournalChanged,
                    Some(RecoveryCode::JournalChanged),
                    format!("The Auto-OC journal could not be cleared: {error}"),
                    evidence.final_read(target, hardware.read_state(target)),
                    true,
                    JournalDisposition::Kept,
                    active_profile,
                    steps.value(),
                ).with_evidence(evidence));
            }
        }
    }

    let status = if was_stock {
        RecoveryStatus::AlreadyStock
    } else if active_profile == ActiveProfileDisposition::Cleared {
        RecoveryStatus::StockProvenProfileCleared
    } else {
        RecoveryStatus::StockProven
    };
    let message = match status {
        RecoveryStatus::AlreadyStock => "The GPU was already at the driver's stock defaults.",
        RecoveryStatus::StockProvenProfileCleared =>
            "The GPU was restored to stock and this GPU's active profile was deactivated.",
        _ => "The GPU was restored to stock.",
    };
    Ok(RecoveryReply::new(
        status,
        None,
        message,
        evidence.final_read(target, hardware.read_state(target)),
        true,
        journal_disposition,
        active_profile,
        steps.value(),
    ).with_evidence(evidence))
}

/// The result of the profile-clear step.
enum ProfileClear {
    Nothing,
    /// The per-GPU mapping and/or its owned legacy scalar were removed.
    MappingCleared,
    /// Only `ocOnBoot` was turned off; no profile was deactivated.
    BootFlagOnly,
}

/// A profile-clear failure. `active_profile` is what the reply may claim:
/// `Cleared` when the settings document committed the mapping removal before
/// a post-commit step (the startup registration) failed, `None` when only the
/// boot flag was being written, and `Kept` when nothing was proven.
struct ProfileClearError {
    message: String,
    active_profile: ActiveProfileDisposition,
}

/// Clear THIS GPU's active profile under `SAVE_QUEUE` and verify it.
fn clear_active_profile(
    settings_io: &dyn RecoverySettingsIo,
    device_key: &str,
    documents: &SettingsDocuments,
    committed: &mut Option<Value>,
) -> Result<ProfileClear, ProfileClearError> {
    let patch = deactivation_patch(&documents.settings, &documents.profiles, device_key);
    let next = merge_patch(&documents.settings, &patch);
    let mut patch = patch;
    if documents.settings.get("ocOnBoot").and_then(Value::as_bool) == Some(true)
        && active_profile_entries(&next, &documents.profiles).is_empty()
    {
        if let Some(object) = patch.as_object_mut() {
            object.insert("ocOnBoot".into(), json!(false));
        }
    }
    let map_changed = normalize_active_profile_ids(
        documents.settings.get("activeProfileIds").unwrap_or(&Value::Null),
    ) != patch.get("activeProfileIds").cloned().unwrap_or(Value::Null);
    let scalar_cleared = patch.get("activeProfileId") == Some(&Value::Null);
    let boot_cleared = patch.get("ocOnBoot") == Some(&json!(false));
    let mapping_changed = map_changed || scalar_cleared;
    if !mapping_changed && !boot_cleared {
        return Ok(ProfileClear::Nothing);
    }
    let saved = match settings_io.save_deactivation(&patch) {
        Ok(saved) => saved,
        Err(failure) => {
            // A post-commit registration failure still cleared the profile in
            // the persisted document: publish it and say so.
            if let Some(committed_settings) = failure.committed {
                *committed = Some(committed_settings);
                return Err(if mapping_changed {
                    ProfileClearError {
                        message: format!(
                            "The profile was deactivated, but the startup registration could not be updated: {}",
                            failure.message
                        ),
                        active_profile: ActiveProfileDisposition::Cleared,
                    }
                } else {
                    ProfileClearError {
                        message: format!(
                            "The active-profile mapping was already clear, but the start-at-boot registration could not be updated: {}",
                            failure.message
                        ),
                        active_profile: ActiveProfileDisposition::None,
                    }
                });
            }
            return Err(ProfileClearError {
                message: failure.message,
                active_profile: ActiveProfileDisposition::Kept,
            });
        }
    };
    *committed = Some(saved);
    // The proof is a fresh read, not the save's own reply.
    let after = settings_io.load().map_err(|error| ProfileClearError {
        message: error,
        active_profile: ActiveProfileDisposition::Kept,
    })?;
    if !deactivation_complete(&after.settings, &after.profiles, device_key) {
        return Err(ProfileClearError {
            message: "The active profile could not be cleared on this GPU.".to_owned(),
            active_profile: ActiveProfileDisposition::Kept,
        });
    }
    Ok(if mapping_changed { ProfileClear::MappingCleared } else { ProfileClear::BootFlagOnly })
}

/// True when this GPU owns no active mapping and no owned legacy scalar.
fn deactivation_complete(settings: &Value, profiles: &[Value], device_key: &str) -> bool {
    let map_has_key = normalize_active_profile_ids(
        settings.get("activeProfileIds").unwrap_or(&Value::Null),
    )
    .get(device_key)
    .is_some();
    let patch = deactivation_patch(settings, profiles, device_key);
    let scalar_still_owned = patch.get("activeProfileId") == Some(&Value::Null);
    !map_has_key
        && !scalar_still_owned
        && resolved_active_profile_id(settings, profiles, device_key).is_none()
}

fn merge_patch(settings: &Value, patch: &Value) -> Value {
    let mut next = settings.as_object().cloned().unwrap_or_default();
    if let Some(patch) = patch.as_object() {
        for (key, value) in patch {
            next.insert(key.clone(), value.clone());
        }
    }
    Value::Object(next)
}

/// This GPU's active profile id, resolved exactly like the renderer's
/// `resolveActiveProfileId`: the per-key map first, then the legacy scalar
/// only when its row belongs here (a keyless legacy row is globally active).
pub fn resolved_active_profile_id(
    settings: &Value,
    profiles: &[Value],
    device_key: &str,
) -> Option<String> {
    active_profile_entries(settings, profiles)
        .into_iter()
        .find(|entry| match entry.get("deviceKey").and_then(Value::as_str) {
            Some(key) => key == device_key,
            // Only the legacy scalar entry can be keyless; a map entry always
            // carries its effective map key.
            None => true,
        })
        .and_then(|entry| entry.get("profileId").and_then(Value::as_str).map(str::to_owned))
}

/// The native mirror of the renderer's `deactivationPatch`: remove only this
/// GPU's map entry, and clear the legacy scalar only when it is this GPU's.
pub fn deactivation_patch(settings: &Value, profiles: &[Value], device_key: &str) -> Value {
    let mut map = normalize_active_profile_ids(
        settings.get("activeProfileIds").unwrap_or(&Value::Null),
    );
    let per_key = map
        .as_object()
        .and_then(|map| map.get(device_key))
        .and_then(Value::as_str)
        .map(str::to_owned);
    if let Some(object) = map.as_object_mut() {
        object.remove(device_key);
    }
    let resolved = resolved_active_profile_id(settings, profiles, device_key);
    let scalar = settings
        .get("activeProfileId")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty());
    let mut patch = Map::new();
    patch.insert("activeProfileIds".into(), map);
    if let Some(scalar) = scalar {
        let scalar_profile = profile_by_id(profiles, scalar);
        let scalar_key = scalar_profile.and_then(|profile| {
            normalize_profile_gpu_key(profile.get("deviceKey").unwrap_or(&Value::Null))
        });
        // A scalar bound to ANOTHER adapter is not ours to clear.
        let bound_elsewhere =
            scalar_profile.is_some() && scalar_key.as_deref().is_some_and(|key| key != device_key);
        // A keyless (legacy) row is globally active: the moment this GPU's
        // per-key entry is gone it becomes this GPU's profile again, so it must
        // be cleared with this GPU, not left behind.
        let owned = Some(scalar) == per_key.as_deref()
            || Some(scalar) == resolved.as_deref()
            || (scalar_profile.is_some() && scalar_key.is_none());
        if !bound_elsewhere && owned {
            patch.insert("activeProfileId".into(), Value::Null);
        }
    }
    Value::Object(patch)
}

/// The hardware wrapper that carries the held-gate token. Every write arm asks
/// the inner hardware for the no-reacquire variant.
struct GatedHardware<'a> {
    hardware: &'a dyn RecoveryHardware,
    held: HeldWriteGates,
}

impl RecoveryHardware for GatedHardware<'_> {
    fn inventory(&self) -> Result<Vec<Value>, String> {
        self.hardware.inventory()
    }
    fn evidence(&self, t: &RecoveryTarget) -> Result<super::tuning_recovery::RecoveryEvidence, String> {
        self.hardware.evidence(t)
    }
    fn read_state(&self, t: &RecoveryTarget) -> Result<Value, String> {
        self.hardware.read_state(t)
    }
    fn driver_reset(&self, t: &RecoveryTarget) -> Result<DriverReset, String> {
        self.hardware.driver_reset_with_gates(t, self.held)
    }
    fn patch_reset(&self, t: &RecoveryTarget, settings: &Value) -> Result<Value, String> {
        self.hardware.patch_reset_with_gates(t, settings, self.held)
    }
    fn patch_temperature(&self, _t: &RecoveryTarget, _settings: &Value) -> Result<Value, String> {
        // The leased temperature lane acquires its own apply turn; running it
        // under externally held gates would deadlock. No path in this
        // transaction needs it (the stock reset is not a journal-tuple
        // restore), so it fails closed instead.
        Err("recovery: the temperature lane cannot run under externally held write gates".to_owned())
    }
    fn wait_idle(&self, deadline: Duration) -> bool {
        self.hardware.wait_idle(deadline)
    }
    fn write_in_flight(&self) -> bool {
        self.hardware.write_in_flight()
    }
    fn stock_proven(&self, t: &RecoveryTarget) {
        // Forward, never shadow: the trait default is a no-op, so a wrapper
        // that does not forward would silently skip the host's guard drop.
        self.hardware.stock_proven(t)
    }
    fn read_a380_power_pair(&self, t: &RecoveryTarget) -> Result<Option<super::tuning_recovery::A380PowerPair>, String> {
        self.hardware.read_a380_power_pair(t)
    }
    fn restore_a380_stock_power(
        &self,
        t: &RecoveryTarget,
        stock: &super::tuning_recovery::A380StockPowerRestore,
    ) -> Result<(), String> {
        self.hardware.restore_a380_stock_power(t, stock)
    }
}

/// A small per-transaction step log so a failed reply still says how far the
/// transaction got.
struct Steps {
    map: Map<String, Value>,
}

impl Steps {
    fn new(target: &RecoveryTarget) -> Self {
        let bdf = target.fingerprint().bdf;
        let mut map = Map::new();
        map.insert("target".into(), json!({
            "deviceKey": target.device_key(),
            "bdf": format!("{}:{}.{}", bdf.0, bdf.1, bdf.2),
        }));
        Self { map }
    }

    fn journal(&mut self, inspected: &str, record: Option<&Journal>, clear: &str) {
        self.map.insert("journal".into(), json!({
            "inspected": inspected,
            "stage": record.and_then(|record| record.stage.clone()),
            "runId": record.map(|record| record.run_id.clone()),
            "clear": clear,
        }));
    }

    fn stock(&mut self, verdict: &str, read_back_proven: bool) {
        self.map.insert("stock".into(), json!({
            "verdict": verdict,
            "readBackProven": read_back_proven,
        }));
    }

    fn profile(&mut self, action: &str, resolved_id: Option<&str>, disposition: &str) {
        self.map.insert("profile".into(), json!({
            "resolvedId": resolved_id,
            "action": action,
            "disposition": disposition,
        }));
    }

    fn value(&self) -> Value {
        Value::Object(self.map.clone())
    }
}

/// Run a worker on its own thread and wait at most `deadline` for its reply.
///
/// The worker keeps running after a timeout - it owns the recovery session,
/// the gates and the write fence until its decision is durable - so this
/// function never joins it. A worker that stops without a reply is a failure,
/// never a timeout.
pub fn run_bounded<F>(deadline: Duration, worker: F) -> RecoveryReply
where
    F: FnOnce() -> RecoveryReply + Send + 'static,
{
    let (sender, receiver) = std::sync::mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("arc-recovery-transaction".into())
        .spawn(move || {
            let reply = worker();
            let _ = sender.send(reply);
        });
    if let Err(error) = spawned {
        return RecoveryReply::failed(
            None,
            format!("The recovery worker could not start: {error}"),
        );
    }
    match receiver.recv_timeout(deadline) {
        Ok(reply) => reply,
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => RecoveryReply::timeout(format!(
            "The recovery did not finish within {} s; it continues in the background.",
            deadline.as_secs().max(1)
        )),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => RecoveryReply::failed(
            None,
            "The recovery worker stopped without a decision.",
        ),
    }
}

/// One retest worker over injected host operations. The worker never touches
/// hardware directly, so the chain order and every failure path are testable.
pub trait RetestWorkerIo {
    /// Install the retained flight and close writer admission.
    fn retain_flight(&mut self) -> Result<(), String>;
    /// Apply the candidate inline under the held gates and verify read-back.
    fn apply_candidate(&mut self) -> Result<(), String>;
    /// Start the fresh validation window.
    fn start_window(&mut self) -> Result<(), String>;
    /// Wait for the window and report whether it qualified.
    fn await_window(&mut self) -> Result<bool, String>;
    /// Persist and verify the committed success marker.
    fn commit_success(&mut self) -> Result<(), String>;
    /// Restore the captured pre-tuple, verify every axis and durably settle.
    fn finalize_restore(&mut self) -> Result<(), String>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RetestWorkerOutcome {
    Committed,
    /// The candidate failed and the captured tuple was restored and verified.
    Restored,
}

impl RetestWorkerOutcome {
    pub fn as_str(self) -> &'static str {
        match self { Self::Committed => "committed", Self::Restored => "restored" }
    }
}

/// Run exactly one retest attempt. Any failure after the candidate may have
/// been written restores and verifies; an unverified restore is an error that
/// keeps ownership blocked, never a success.
pub fn run_retest_worker(io: &mut dyn RetestWorkerIo) -> Result<RetestWorkerOutcome, String> {
    io.retain_flight()?;
    let applied = io.apply_candidate();
    if let Err(error) = applied {
        return io.finalize_restore()
            .map(|()| RetestWorkerOutcome::Restored)
            .map_err(|restore| format!("retest apply failed ({error}) and restore is unverified: {restore}"));
    }
    if let Err(error) = io.start_window() {
        return io.finalize_restore()
            .map(|()| RetestWorkerOutcome::Restored)
            .map_err(|restore| format!("retest window did not start ({error}) and restore is unverified: {restore}"));
    }
    match io.await_window() {
        Ok(true) => match io.commit_success() {
            Ok(()) => Ok(RetestWorkerOutcome::Committed),
            Err(error) => io.finalize_restore()
                .map(|()| RetestWorkerOutcome::Restored)
                .map_err(|restore| format!("retest commit failed ({error}) and restore is unverified: {restore}")),
        },
        Ok(false) => io.finalize_restore()
            .map(|()| RetestWorkerOutcome::Restored)
            .map_err(|restore| format!("retest window did not qualify and restore is unverified: {restore}")),
        Err(error) => io.finalize_restore()
            .map(|()| RetestWorkerOutcome::Restored)
            .map_err(|restore| format!("retest window failed ({error}) and restore is unverified: {restore}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use super::super::auto_oc_journal::PendingJournal;
    use super::super::gpu_capabilities::DriverReset;
    use super::super::tuning_recovery::{
        ControlRead, FanSupport, RecoveryEvidence, RecoveryWitness, VfDefault, VfPoint,
    };

    #[test]
    fn retest_worker_commits_once_or_restores_on_every_failure() {
        struct Fake {
            log: Vec<&'static str>, apply: Result<(), &'static str>, start: Result<(), &'static str>,
            window: Result<bool, &'static str>, commit: Result<(), &'static str>,
            restore: Result<(), &'static str>,
        }
        impl RetestWorkerIo for Fake {
            fn retain_flight(&mut self) -> Result<(), String> { self.log.push("retain"); Ok(()) }
            fn apply_candidate(&mut self) -> Result<(), String> { self.log.push("apply"); self.apply.map_err(str::to_owned) }
            fn start_window(&mut self) -> Result<(), String> { self.log.push("start"); self.start.map_err(str::to_owned) }
            fn await_window(&mut self) -> Result<bool, String> { self.log.push("await"); self.window.map_err(str::to_owned) }
            fn commit_success(&mut self) -> Result<(), String> { self.log.push("commit"); self.commit.map_err(str::to_owned) }
            fn finalize_restore(&mut self) -> Result<(), String> { self.log.push("restore"); self.restore.map_err(str::to_owned) }
        }
        let fake = |apply, start, window, commit, restore| Fake {
            log: Vec::new(), apply, start, window, commit, restore,
        };
        let mut success = fake(Ok(()), Ok(()), Ok(true), Ok(()), Ok(()));
        assert_eq!(run_retest_worker(&mut success).unwrap(), RetestWorkerOutcome::Committed);
        // A committed retest never restores: the marker is the final step.
        assert_eq!(success.log, ["retain", "apply", "start", "await", "commit"]);
        for (mut fake, expected_log, expected) in [
            // Apply failed before any window existed: restore anyway.
            (fake(Err("setter"), Ok(()), Ok(true), Ok(()), Ok(())),
                &["retain", "apply", "restore"][..], "retest apply failed"),
            // Window start failed after a verified apply: restore.
            (fake(Ok(()), Err("no window"), Ok(true), Ok(()), Ok(())),
                &["retain", "apply", "start", "restore"][..], "window did not start"),
            (fake(Ok(()), Ok(()), Ok(false), Ok(()), Ok(())),
                &["retain", "apply", "start", "await", "restore"][..], "did not qualify"),
            (fake(Ok(()), Ok(()), Err("timeout"), Ok(()), Ok(())),
                &["retain", "apply", "start", "await", "restore"][..], "window failed"),
            (fake(Ok(()), Ok(()), Ok(true), Err("commit"), Ok(())),
                &["retain", "apply", "start", "await", "commit", "restore"][..], "commit failed"),
        ] {
            assert_eq!(run_retest_worker(&mut fake).unwrap(), RetestWorkerOutcome::Restored);
            // Every failure after retain takes the restore exactly once, after
            // the step that failed.
            assert_eq!(fake.log, expected_log, "{expected}");
        }
        let mut uncertain = fake(Ok(()), Ok(()), Ok(true), Err("commit"), Err("mismatch"));
        let error = run_retest_worker(&mut uncertain).unwrap_err();
        assert!(error.contains("restore is unverified"), "{error}");
    }

    #[test]
    fn retest_candidate_patch_never_writes_vram_and_refuses_a_mismatch() {
        use super::super::tuning_checkpoint::{Axis, RawTuple};
        let before = RawTuple {
            power_limit_raw: Some(100.0), core_offset_mhz: Some(20.0),
            vram_freq_raw: Some(125.0),
            retained_axes: [Axis::Power, Axis::Core, Axis::Vram].into(),
            ..RawTuple::default()
        };
        let mut candidate = before.clone();
        candidate.core_offset_mhz = Some(50.0);
        let patch = retest_candidate_patch(&before, &candidate).unwrap();
        assert_eq!(patch, json!({"powerLimitW":100.0, "gpuFreqOffsetMhz":50.0}));
        assert!(patch.get("vramFreqOffsetGts").is_none());
        candidate.vram_freq_raw = Some(250.0);
        assert!(retest_candidate_patch(&before, &candidate).is_err());
        candidate = before.clone();
        candidate.retained_axes.remove(&Axis::Vram);
        candidate.vram_freq_raw = None;
        assert!(retest_candidate_patch(&before, &candidate).is_err());
    }

    #[test]
    fn retest_inline_apply_checks_setter_result_and_every_axis() {
        use super::super::tuning_checkpoint::{Axis, AxisRead, RawTuple};
        use std::collections::BTreeMap;
        struct Fake {
            state: BTreeMap<Axis, f64>,
            writes: Vec<Value>,
            fail_setter: bool,
            mismatch: bool,
            reads: Vec<Axis>,
        }
        impl RetestCandidateHardware for Fake {
            fn apply_patch(&mut self, patch: &Value, _held: HeldWriteGates) -> Result<Value, String> {
                self.writes.push(patch.clone());
                Ok(json!({"result":{"ok": true, "perControl":{
                    "powerLimitW":{"ok": !self.fail_setter}, "gpuFreqOffsetMhz":{"ok":true}
                }}}))
            }
            fn read_axis(&mut self, axis: Axis) -> Result<AxisRead, String> {
                self.reads.push(axis);
                let mut value = self.state.get(&axis).copied();
                if self.mismatch && axis == Axis::Core { value = Some(-1.0); }
                Ok(AxisRead::scalar(axis, value))
            }
        }
        let before = RawTuple { power_limit_raw: Some(100.0), core_offset_mhz: Some(20.0),
            vram_freq_raw: Some(125.0), retained_axes: [Axis::Power, Axis::Core, Axis::Vram].into(),
            ..RawTuple::default() };
        let candidate = RawTuple { core_offset_mhz: Some(50.0), ..before.clone() };
        let make_fake = || Fake { state: [(Axis::Power,100.0),(Axis::Core,50.0),(Axis::Vram,125.0)].into(),
            writes: Vec::new(), fail_setter: false, mismatch: false, reads: Vec::new() };
        let mut good = make_fake();
        let permit = super::super::stability_runtime::RetestApplyPermit::for_test();
        apply_retest_candidate_under_gates(&permit, &mut good, HeldWriteGates::held_by_gate_owner(), &before, &candidate).unwrap();
        assert_eq!(good.writes.len(), 1);
        assert!(good.writes[0].get("vramFreqOffsetGts").is_none());
        assert_eq!(good.reads, vec![Axis::Power, Axis::Core, Axis::Vram]);
        let mut failed = make_fake();
        failed.fail_setter = true;
        let failed_permit = super::super::stability_runtime::RetestApplyPermit::for_test();
        assert!(apply_retest_candidate_under_gates(&failed_permit, &mut failed, HeldWriteGates::held_by_gate_owner(), &before, &candidate).is_err(),
            "matching state cannot override a failed setter");
        let mut mismatch = make_fake();
        mismatch.mismatch = true;
        let mismatch_permit = super::super::stability_runtime::RetestApplyPermit::for_test();
        assert!(apply_retest_candidate_under_gates(&mismatch_permit, &mut mismatch, HeldWriteGates::held_by_gate_owner(), &before, &candidate).is_err());
        assert!(apply_retest_candidate_under_gates(&permit, &mut good, HeldWriteGates::held_by_gate_owner(), &before, &candidate).is_err());
        assert_eq!(good.writes.len(), 1, "one permit cannot dispatch twice");
    }

    #[test]
    fn post_window_verification_reads_every_axis_without_writing() {
        use super::super::tuning_checkpoint::{Axis, AxisRead, RawTuple};
        struct Fake { values: std::collections::BTreeMap<Axis, f64>, writes: usize, reads: usize }
        impl RetestCandidateHardware for Fake {
            fn apply_patch(&mut self, _patch: &Value, _held: HeldWriteGates) -> Result<Value, String> {
                self.writes += 1; Ok(Value::Null)
            }
            fn read_axis(&mut self, axis: Axis) -> Result<AxisRead, String> {
                self.reads += 1; Ok(AxisRead::scalar(axis, self.values.get(&axis).copied()))
            }
        }
        let tuple = RawTuple { power_limit_raw: Some(100.0), core_offset_mhz: Some(50.0),
            retained_axes: [Axis::Power, Axis::Core].into(), ..RawTuple::default() };
        let mut fake = Fake { values: [(Axis::Power, 100.0), (Axis::Core, 50.0)].into(), writes: 0, reads: 0 };
        assert!(verify_retest_candidate_applied(&mut fake, &tuple).is_ok());
        assert_eq!((fake.writes, fake.reads), (0, 2));
        fake.values.insert(Axis::Core, 51.0);
        assert!(verify_retest_candidate_applied(&mut fake, &tuple).is_err());
        assert_eq!(fake.writes, 0);
    }

    #[test]
    fn retest_readback_uses_normalized_vf_shape_not_raw_origin() {
        use super::super::{tuning_checkpoint::{Axis, AxisRead, RawTuple}, vf_curve::VfCurvePoint};
        struct Fake { curve: Vec<VfCurvePoint> }
        impl RetestCandidateHardware for Fake {
            fn apply_patch(&mut self, _patch: &Value, _held: HeldWriteGates) -> Result<Value, String> {
                Ok(json!({"result":{"ok":true,"perControl":{"vfCurve":{"ok":true}}}}))
            }
            fn read_axis(&mut self, axis: Axis) -> Result<AxisRead, String> {
                Ok(AxisRead::curve((axis == Axis::Vf).then(|| self.curve.clone())))
            }
        }
        let curve = vec![VfCurvePoint { voltage_v: 0.8, freq_mhz: 2000.0 },
            VfCurvePoint { voltage_v: 0.9, freq_mhz: 2400.0 }];
        let tuple = RawTuple { vf_curve: Some(curve.clone()), retained_axes: [Axis::Vf].into(),
            ..RawTuple::default() };
        let mut shifted = Fake { curve: curve.iter().map(|point| VfCurvePoint {
            voltage_v: point.voltage_v + 0.05, freq_mhz: point.freq_mhz }).collect() };
        let permit = super::super::stability_runtime::RetestApplyPermit::for_test();
        assert!(apply_retest_candidate_under_gates(&permit, &mut shifted,
            HeldWriteGates::held_by_gate_owner(), &tuple, &tuple).is_ok());
        shifted.curve[1].freq_mhz += 1.0;
        let mismatch_permit = super::super::stability_runtime::RetestApplyPermit::for_test();
        assert!(apply_retest_candidate_under_gates(&mismatch_permit, &mut shifted,
            HeldWriteGates::held_by_gate_owner(), &tuple, &tuple).is_err());
    }

    #[test]
    fn native_retest_wiring_persists_intent_before_one_inline_gate_turn() {
        let host = include_str!("../native_checkpoint.rs");
        let start = host.find("fn apply_reserved_retest_candidate(").unwrap();
        let end = host[start..].find("\nfn with_retest_gates").unwrap() + start;
        let body = &host[start..end];
        let applying = body.find("store.transition_retest(inspected, RetestPhase::Applying)").unwrap();
        let verify = body.find("store.inspect_retest_document()").unwrap();
        let gated = body.find("with_retest_gates(broker").unwrap();
        let write = body.find("apply_retest_candidate_under_gates(").unwrap();
        assert!(applying < verify && verify < gated && gated < write);
        let gates_end = host[end..].find("\nimpl TupleIo").unwrap() + end;
        let gates = &host[end..gates_end];
        assert_eq!(gates.matches("acquire_internal(").count(), 1);
        assert!(gates.find("settings_patch::with_save_queue").unwrap()
            < gates.find("process_tuning_admissions().wait").unwrap());
        assert!(gates.find("process_tuning_admissions().wait").unwrap()
            < gates.find("acquire_internal(").unwrap());
        let native = include_str!("../native_tuning_safety.rs");
        let start = native.find("fn patch_with_gates_reply(").unwrap();
        let end = native[start..].find("\n    }\n}").unwrap() + start;
        let setter = &native[start..end];
        assert!(setter.contains("services::invoke("));
        assert!(!setter.contains("run_native_apply"));
        assert!(!setter.contains("acquire_internal("));
    }

    fn gpu_row(id: u64, bus: u32, luid: &str) -> Value {
        let key = format!("pci:0x00008086:0x0000e20b@{bus}:0.0");
        json!({
            "id": id,
            "deviceKey": key,
            "deviceKeys": [key],
            "pciVendorId": "0x00008086",
            "pciDeviceId": "0x0000e20b",
            "bdf": {"bus": bus, "device": 0, "function": 0},
            "luid": luid,
        })
    }

    fn rows() -> Vec<Value> {
        vec![gpu_row(0, 4, "luid-b"), gpu_row(1, 3, "luid-a")]
    }

    fn key_a() -> String { "pci:0x00008086:0x0000e20b@3:0.0".into() }
    fn key_b() -> String { "pci:0x00008086:0x0000e20b@4:0.0".into() }

    fn expected_target(key: &str) -> Value {
        let rows = rows();
        let target = RecoveryTarget::resolve_in(&rows, key).unwrap();
        json!({"deviceKey": target.device_key(), "physicalTarget": target.physical_target()})
    }

    fn request(kind: RecoveryKind, expected_active: Option<&str>) -> RecoveryRequest {
        RecoveryRequest {
            kind,
            expected_target: expected_target(&key_a()),
            expected_active_profile_id: expected_active.map(str::to_owned),
        }
    }

    fn stock_state() -> Value { json!({"powerLimitW": 100.0}) }
    fn tuned_state() -> Value { json!({"powerLimitW": 150.0}) }

    fn sweep_record() -> Journal {
        serde_json::from_value(json!({
            "schemaVersion": 2, "runId": "run-1", "deviceKey": key_a(),
            "phase": "applying", "attempt": 0, "targetMhz": 0, "lastVerifiedMhz": 0,
            "stage": "core", "stockFreqOffsetMhz": 0.0,
            "startedAt": "2026-12-08T00:00:00Z", "updatedAt": "2026-12-08T00:00:01Z"
        })).unwrap()
    }

    fn manual_record() -> Journal {
        serde_json::from_value(json!({
            "schemaVersion": 2, "runId": "manual-1", "deviceKey": key_a(),
            "phase": "applying", "attempt": 0, "targetMhz": 0, "lastVerifiedMhz": 0,
            "stage": "manual", "stockFreqOffsetMhz": 0.0,
            "startedAt": "2026-12-08T00:00:00Z", "updatedAt": "2026-12-08T00:00:01Z"
        })).unwrap()
    }

    fn profile(id: &str, device_key: Option<&str>) -> Value {
        json!({"id": id, "name": id, "deviceKey": device_key, "settings": {}})
    }

    fn documents(settings: Value, profiles: Vec<Value>) -> SettingsDocuments {
        SettingsDocuments { settings, profiles }
    }

    fn active_settings(map: Value, scalar: Value, oc_on_boot: bool) -> Value {
        json!({"activeProfileIds": map, "activeProfileId": scalar, "ocOnBoot": oc_on_boot})
    }

    #[derive(Clone, Copy, PartialEq)]
    enum ResetBehaviour { Reset, Unavailable, Fail }

    struct FakeHardware {
        rows: Vec<Value>,
        key: String,
        state: Mutex<Value>,
        reset: Mutex<ResetBehaviour>,
        calls: Mutex<Vec<&'static str>>,
        held_resets: AtomicUsize,
        nested_resets: AtomicUsize,
        held_patches: AtomicUsize,
        nested_patches: AtomicUsize,
        wait_idle_calls: AtomicUsize,
        /// How often the host hook ran. It is reached only through the gated
        /// wrapper, so a shadowing wrapper leaves this at zero.
        stock_proven_calls: AtomicUsize,
        /// The same flag the gate sets while it owns the reset write fence:
        /// the hardware must not observe the gate owner's own fence as busy.
        write_fence: Arc<AtomicBool>,
        /// The state a whole-device reset leaves behind (default stock).
        post_reset: Option<Value>,
        /// A failing guarded patch after the reset.
        patch_error: Option<String>,
        /// Whether the read-only witness reports a controllable fan.
        fan_supported: bool,
        /// What the guarded patch leaves behind (default: stock with fan auto).
        patch_state: Option<Value>,
        inventory_calls: AtomicUsize,
        inventory_override: Mutex<Option<Result<Vec<Value>, String>>>,
        evidence_error: Option<String>,
        core_offset: bool,
        read_calls: AtomicUsize, read_failures: Mutex<BTreeMap<usize, String>>,
    }

    impl FakeHardware {
        fn new(state: Value) -> Self {
            Self {
                rows: rows(),
                key: key_a(),
                state: Mutex::new(state),
                reset: Mutex::new(ResetBehaviour::Reset),
                calls: Mutex::new(Vec::new()),
                held_resets: AtomicUsize::new(0),
                nested_resets: AtomicUsize::new(0),
                held_patches: AtomicUsize::new(0),
                nested_patches: AtomicUsize::new(0),
                wait_idle_calls: AtomicUsize::new(0),
                stock_proven_calls: AtomicUsize::new(0),
                read_calls: AtomicUsize::new(0), read_failures: Mutex::new(BTreeMap::new()),
                write_fence: Arc::new(AtomicBool::new(false)),
                post_reset: None,
                patch_error: None,
                fan_supported: false,
                patch_state: None,
                inventory_calls: AtomicUsize::new(0), inventory_override: Mutex::new(None),
                evidence_error: None, core_offset: false,
            }
        }

        fn a770(state: Value) -> Self {
            let mut hardware = Self::new(state);
            hardware.rows = vec![a770_row()];
            hardware.key = a770_key();
            hardware.fan_supported = true;
            hardware.post_reset = Some(json!({"powerLimitW": 100.0, "fanMode": "curve"}));
            hardware
        }

        fn with_write_fence(mut self, fence: Arc<AtomicBool>) -> Self {
            self.write_fence = fence;
            self
        }

        fn with_reset(state: Value, reset: ResetBehaviour) -> Self {
            let hardware = Self::new(state);
            *hardware.reset.lock().unwrap() = reset;
            hardware
        }

        fn note(&self, call: &'static str) { self.calls.lock().unwrap().push(call); }
        fn calls(&self) -> Vec<&'static str> { self.calls.lock().unwrap().clone() }
        fn fail_reads(&self, failures: &[(usize, &str)]) {
            for (index, error) in failures { self.read_failures.lock().unwrap().insert(*index, (*error).to_owned()); }
        }

        fn witness(&self) -> RecoveryWitness {
            let mut controls = BTreeMap::new();
            controls.insert("powerLimitW", ControlRead::Supported { default: Some(if self.rows.iter().any(|row| row["pciDeviceId"] == "0x000056a5") { 43.0 } else { 100.0 }) });
            controls.insert("fan", if self.fan_supported {
                ControlRead::Supported { default: Some(0.0) }
            } else {
                ControlRead::Unsupported
            });
            if self.core_offset {
                controls.insert("gpuFreqOffsetMhz", ControlRead::Supported { default: Some(0.0) });
            }
            RecoveryWitness {
                device_key: self.key.clone(),
                controls,
                fan: if self.fan_supported { FanSupport::Supported } else { FanSupport::Unsupported },
                vf: VfDefault::Unsupported,
                oc_supported: false,
                a380_stock_power: None,
            }
        }
    }

    impl RecoveryHardware for FakeHardware {
        fn inventory(&self) -> Result<Vec<Value>, String> {
            self.note("inventory");
            let call = self.inventory_calls.fetch_add(1, Ordering::SeqCst) + 1;
            if call >= 2 { if let Some(result) = self.inventory_override.lock().unwrap().clone() { return result; } }
            Ok(self.rows.clone())
        }
        fn evidence(&self, _t: &RecoveryTarget) -> Result<RecoveryEvidence, String> {
            self.note("evidence");
            if let Some(error) = &self.evidence_error { return Err(error.clone()); }
            Ok(RecoveryEvidence { witness: self.witness(), state: self.state.lock().unwrap().clone() })
        }
        fn read_state(&self, _t: &RecoveryTarget) -> Result<Value, String> {
            self.note("read-state");
            let call = self.read_calls.fetch_add(1, Ordering::SeqCst) + 1;
            if let Some(error) = self.read_failures.lock().unwrap().get(&call).cloned() { return Err(error); }
            Ok(self.state.lock().unwrap().clone())
        }
        fn driver_reset(&self, _t: &RecoveryTarget) -> Result<DriverReset, String> {
            self.nested_resets.fetch_add(1, Ordering::SeqCst);
            Err("the reset re-acquired the FIFO turn".into())
        }
        fn driver_reset_with_gates(&self, _t: &RecoveryTarget, _held: HeldWriteGates) -> Result<DriverReset, String> {
            self.note("reset");
            self.held_resets.fetch_add(1, Ordering::SeqCst);
            match *self.reset.lock().unwrap() {
                ResetBehaviour::Reset => {
                    *self.state.lock().unwrap() = self.post_reset.clone().unwrap_or_else(stock_state);
                    Ok(DriverReset::Reset)
                }
                ResetBehaviour::Unavailable => Ok(DriverReset::Unavailable),
                ResetBehaviour::Fail => Err("the driver refused the reset".into()),
            }
        }
        fn patch_reset(&self, _t: &RecoveryTarget, _settings: &Value) -> Result<Value, String> {
            self.nested_patches.fetch_add(1, Ordering::SeqCst);
            Err("the patch re-entered the apply worker".into())
        }
        fn patch_reset_with_gates(&self, _t: &RecoveryTarget, _settings: &Value, _held: HeldWriteGates) -> Result<Value, String> {
            self.note("patch");
            self.held_patches.fetch_add(1, Ordering::SeqCst);
            if let Some(error) = &self.patch_error { return Err(error.clone()); }
            // A controlled fan is restored to auto by the guarded patch; the
            // other controls land on the driver's stock scalar defaults.
            let patched = self.patch_state.clone()
                .unwrap_or_else(|| json!({"powerLimitW": 100.0, "fanMode": "auto"}));
            *self.state.lock().unwrap() = patched.clone();
            Ok(patched)
        }
        fn read_a380_power_pair(&self, _t: &RecoveryTarget) -> Result<Option<super::super::tuning_recovery::A380PowerPair>, String> {
            if self.rows.iter().any(|row| row["pciDeviceId"] == "0x000056a5") {
                self.note("read-a380-pair");
                Ok(Some(super::super::tuning_recovery::A380PowerPair { sustained_w: 64.0, burst_w: 43.0 }))
            } else {
                Ok(None)
            }
        }
        fn wait_idle(&self, _deadline: Duration) -> bool {
            self.wait_idle_calls.fetch_add(1, Ordering::SeqCst);
            true
        }
        fn write_in_flight(&self) -> bool { self.write_fence.load(Ordering::SeqCst) }
        fn stock_proven(&self, _t: &RecoveryTarget) {
            self.stock_proven_calls.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[derive(Clone)]
    enum ClearBehaviour { Clear, Changed, Fail(String) }

    struct FakeJournal {
        pending: Mutex<PendingJournal>,
        clear: Mutex<ClearBehaviour>,
        inspections: AtomicUsize,
        clears: Mutex<Vec<String>>,
        log: Arc<Mutex<Vec<&'static str>>>,
    }

    impl FakeJournal {
        fn new(pending: PendingJournal) -> (Self, Arc<Mutex<Vec<&'static str>>>) {
            let log = Arc::new(Mutex::new(Vec::new()));
            (Self {
                pending: Mutex::new(pending),
                clear: Mutex::new(ClearBehaviour::Clear),
                inspections: AtomicUsize::new(0),
                clears: Mutex::new(Vec::new()),
                log: log.clone(),
            }, log)
        }

        fn clears(&self) -> Vec<String> { self.clears.lock().unwrap().clone() }
        fn set_clear(&self, behaviour: ClearBehaviour) { *self.clear.lock().unwrap() = behaviour; }
    }

    impl RecoveryJournalIo for FakeJournal {
        fn inspect(&self) -> PendingJournal {
            self.inspections.fetch_add(1, Ordering::SeqCst);
            self.log.lock().unwrap().push("journal-inspect");
            self.pending.lock().unwrap().clone()
        }
        fn clear_if_matches(&self, expected: &Journal) -> Result<bool, String> {
            self.clears.lock().unwrap().push(expected.run_id.clone());
            match self.clear.lock().unwrap().clone() {
                ClearBehaviour::Clear => {
                    *self.pending.lock().unwrap() = PendingJournal::None;
                    Ok(true)
                }
                ClearBehaviour::Changed => Ok(false),
                ClearBehaviour::Fail(error) => Err(error),
            }
        }
    }

    struct FakeGates {
        acquisitions: AtomicUsize,
        log: Arc<Mutex<Vec<&'static str>>>,
        /// Models ResetWriteFence: set for the whole body, exactly like the
        /// production gate that acquires the real fence before calling it.
        write_fence: Arc<AtomicBool>,
    }

    impl FakeGates {
        fn new(log: Arc<Mutex<Vec<&'static str>>>) -> Self {
            Self {
                acquisitions: AtomicUsize::new(0),
                log,
                write_fence: Arc::new(AtomicBool::new(false)),
            }
        }

        fn with_write_fence(mut self, fence: Arc<AtomicBool>) -> Self {
            self.write_fence = fence;
            self
        }
    }

    impl RecoveryGates for FakeGates {
        fn with_write_gates(
            &self,
            body: &mut dyn FnMut(HeldWriteGates) -> Result<RecoveryReply, RecoveryReply>,
        ) -> Result<RecoveryReply, GateFailure> {
            let mut log = self.log.lock().unwrap();
            log.push("save-queue");
            log.push("fifo-turn");
            log.push("apply-lock");
            log.push("write-fence");
            drop(log);
            self.acquisitions.fetch_add(1, Ordering::SeqCst);
            // The fence is OURS while the body runs; a body that asks the
            // hardware "is a write in flight?" must not see its own gate.
            self.write_fence.store(true, Ordering::SeqCst);
            let result = body(HeldWriteGates::held_by_gate_owner());
            self.write_fence.store(false, Ordering::SeqCst);
            result.map_err(GateFailure::Body)
        }
    }

    struct FakeSettings {
        documents: Mutex<SettingsDocuments>,
        saves: Mutex<Vec<Value>>,
        published: Mutex<Vec<Value>>,
        /// (message, committed document): a post-commit failure reports the
        /// settings that already persisted.
        failure: Mutex<Option<(String, Option<Value>)>>,
        load_failure: Mutex<Option<String>>,
    }

    impl FakeSettings {
        fn new(documents: SettingsDocuments) -> Self {
            Self {
                documents: Mutex::new(documents),
                saves: Mutex::new(Vec::new()),
                published: Mutex::new(Vec::new()),
                failure: Mutex::new(None),
                load_failure: Mutex::new(None),
            }
        }

        fn with_load_failure(self, error: &str) -> Self { *self.load_failure.lock().unwrap() = Some(error.to_owned()); self }

        fn failing(documents: SettingsDocuments) -> Self {
            let settings = Self::new(documents);
            *settings.failure.lock().unwrap() =
                Some(("the settings file is read-only".into(), None));
            settings
        }

        fn failing_after_commit(documents: SettingsDocuments, committed: Value) -> Self {
            let settings = Self::new(documents);
            *settings.failure.lock().unwrap() = Some((
                "startup registration is unavailable".into(),
                Some(committed),
            ));
            settings
        }

        fn saves(&self) -> Vec<Value> { self.saves.lock().unwrap().clone() }
        fn published(&self) -> Vec<Value> { self.published.lock().unwrap().clone() }
    }

    impl RecoverySettingsIo for FakeSettings {
        fn load(&self) -> Result<SettingsDocuments, String> {
            if let Some(error) = self.load_failure.lock().unwrap().clone() { return Err(error); }
            Ok(self.documents.lock().unwrap().clone())
        }
        fn save_deactivation(&self, patch: &Value) -> Result<Value, SettingsSaveFailure> {
            if let Some((message, committed)) = self.failure.lock().unwrap().clone() {
                if let Some(committed) = &committed {
                    self.documents.lock().unwrap().settings = committed.clone();
                }
                return Err(SettingsSaveFailure { message, committed });
            }
            self.saves.lock().unwrap().push(patch.clone());
            let mut documents = self.documents.lock().unwrap();
            documents.settings = merge_patch(&documents.settings, patch);
            Ok(documents.settings.clone())
        }
        fn publish_commit(&self, settings: &Value) {
            self.published.lock().unwrap().push(settings.clone());
        }
    }

    fn run_with(
        hardware: &FakeHardware,
        journal: &FakeJournal,
        settings: &FakeSettings,
        gates: &FakeGates,
        request: &RecoveryRequest,
    ) -> RecoveryReply {
        run_recovery_transaction(request, &RecoveryContext {
            device_id: 1,
            mock: false,
            hardware,
            journal,
            settings,
            gates,
        })
    }

    fn empty_settings() -> FakeSettings {
        FakeSettings::new(documents(active_settings(json!({}), Value::Null, false), Vec::new()))
    }

    #[test]
    fn a380_stock_power_interactive_unverified_reset_keeps_journal() {
        let key = "pci:0x00008086:0x000056a5@3:0.0";
        let row = json!({"id": 1, "deviceKey": key, "deviceKeys": [key],
            "pciVendorId":"0x00008086", "pciDeviceId":"0x000056a5",
            "bdf":{"bus":3,"device":0,"function":0}, "luid":"luid-a"});
        let target = RecoveryTarget::resolve_in(&[row.clone()], key).unwrap();
        let request = RecoveryRequest { kind: RecoveryKind::Reset,
            expected_target: json!({"deviceKey": key, "physicalTarget": target.physical_target()}),
            expected_active_profile_id: None };
        let mut hardware = FakeHardware::new(json!({"powerLimitW":64.0}));
        hardware.rows = vec![row];
        hardware.key = key.into();
        hardware.post_reset = Some(json!({"powerLimitW":43.0}));
        let mut journal_record = sweep_record();
        journal_record.device_key = key.into();
        let (journal, log) = FakeJournal::new(PendingJournal::Exact(journal_record));
        let settings = empty_settings();
        let gates = FakeGates::new(log);
        let reply = run_with(&hardware, &journal, &settings, &gates, &request);
        assert_eq!(reply.status, RecoveryStatus::Failed, "{reply:?}");
        assert!(!reply.read_back_proven);
        assert!(reply.message.contains("reset attempted") && reply.message.contains("unverified"), "{reply:?}");
        assert!(journal.clears().is_empty());
        assert_eq!(hardware.held_resets.load(Ordering::SeqCst), 1);
        assert_eq!(hardware.held_patches.load(Ordering::SeqCst), 0);
        assert_eq!(hardware.stock_proven_calls.load(Ordering::SeqCst), 0);
        assert!(hardware.calls().iter().filter(|&&c| c == "read-a380-pair").count() >= 2);
    }

    #[test]
    fn a_happy_reset_proves_stock_and_clears_the_exact_journal_record() {
        let hardware = FakeHardware::new(tuned_state());
        let (journal, log) = FakeJournal::new(PendingJournal::Exact(sweep_record()));
        let settings = empty_settings();
        let gates = FakeGates::new(log.clone());
        let reply = run_with(&hardware, &journal, &settings, &gates,
            &request(RecoveryKind::Reset, None));
        assert_eq!(reply.status, RecoveryStatus::StockProven, "{reply:?}");
        assert!(reply.read_back_proven);
        assert_eq!(reply.journal, JournalDisposition::Cleared);
        assert_eq!(reply.active_profile, ActiveProfileDisposition::None);
        assert_eq!(journal.inspections.load(Ordering::SeqCst), 1,
            "the journal is inspected exactly once");
        assert_eq!(journal.clears(), vec!["run-1".to_owned()]);
        assert_eq!(gates.acquisitions.load(Ordering::SeqCst), 1);
        assert_eq!(hardware.held_resets.load(Ordering::SeqCst), 1);
        assert_eq!(hardware.nested_resets.load(Ordering::SeqCst), 0,
            "the reset never re-acquires the FIFO turn");
        assert_eq!(hardware.wait_idle_calls.load(Ordering::SeqCst), 0,
            "the body never waits for the queue it is serializing behind its own turn");
        assert_eq!(*log.lock().unwrap(),
            vec!["save-queue", "fifo-turn", "apply-lock", "write-fence", "journal-inspect"],
            "the documented lock order is the observed one");
    }

    #[test]
    fn a_proven_restore_reaches_the_hosts_stock_proven_hook_through_the_gated_wrapper() {
        // The live symptom of a shadowing wrapper: the reset succeeds and the
        // reply says stock-proven, but the session frequency-offset guard is
        // never dropped, so the Tuning page keeps showing the old offset.
        // The hook is asserted on the hardware reached THROUGH GatedHardware,
        // not on a bare fake.
        let hardware = FakeHardware::new(tuned_state());
        let (journal, log) = FakeJournal::new(PendingJournal::None);
        let settings = empty_settings();
        let gates = FakeGates::new(log);
        let reply = run_with(&hardware, &journal, &settings, &gates,
            &request(RecoveryKind::Reset, None));
        assert_eq!(reply.status, RecoveryStatus::StockProven, "{reply:?}");
        assert_eq!(hardware.stock_proven_calls.load(Ordering::SeqCst), 1,
            "the gated wrapper must forward stock_proven to the host hardware");
    }

    #[test]
    fn the_gate_owned_write_fence_is_not_observed_as_busy() {
        // The production gate acquires ResetWriteFence BEFORE it calls the
        // body. The body must not ask the hardware whether a write is in
        // flight and see the gate's own fence - that would refuse every
        // real transaction as busy.
        let fence = Arc::new(AtomicBool::new(false));
        let hardware = FakeHardware::new(tuned_state()).with_write_fence(fence.clone());
        let (journal, log) = FakeJournal::new(PendingJournal::None);
        let settings = empty_settings();
        let gates = FakeGates::new(log).with_write_fence(fence);
        let reply = run_with(&hardware, &journal, &settings, &gates,
            &request(RecoveryKind::Reset, None));
        assert_eq!(reply.status, RecoveryStatus::StockProven, "{reply:?}");
    }

    #[test]
    fn an_already_stock_card_reports_already_stock_with_no_journal()
    {
        let hardware = FakeHardware::new(stock_state());
        let (journal, log) = FakeJournal::new(PendingJournal::None);
        let settings = empty_settings();
        let gates = FakeGates::new(log);
        let reply = run_with(&hardware, &journal, &settings, &gates,
            &request(RecoveryKind::Reset, None));
        assert_eq!(reply.status, RecoveryStatus::AlreadyStock, "{reply:?}");
        assert!(reply.read_back_proven);
        assert_eq!(reply.journal, JournalDisposition::None);
        assert_eq!(hardware.held_resets.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_failed_restore_keeps_the_journal()
    {
        let hardware = FakeHardware::with_reset(tuned_state(), ResetBehaviour::Fail);
        let (journal, log) = FakeJournal::new(PendingJournal::Exact(sweep_record()));
        let settings = empty_settings();
        let gates = FakeGates::new(log);
        let reply = run_with(&hardware, &journal, &settings, &gates,
            &request(RecoveryKind::Reset, None));
        assert_eq!(reply.status, RecoveryStatus::Failed, "{reply:?}");
        assert_eq!(reply.code, Some(RecoveryCode::RestoreFailed));
        assert!(!reply.read_back_proven);
        assert_eq!(reply.journal, JournalDisposition::Kept);
        assert!(journal.clears().is_empty(), "a failed restore never clears the journal");
    }

    #[test]
    fn a_changed_journal_record_is_never_consumed()
    {
        let hardware = FakeHardware::new(tuned_state());
        let (journal, log) = FakeJournal::new(PendingJournal::Exact(sweep_record()));
        journal.set_clear(ClearBehaviour::Changed);
        let settings = empty_settings();
        let gates = FakeGates::new(log);
        let reply = run_with(&hardware, &journal, &settings, &gates,
            &request(RecoveryKind::Reset, None));
        assert_eq!(reply.status, RecoveryStatus::JournalChanged, "{reply:?}");
        assert_eq!(reply.code, Some(RecoveryCode::JournalChanged));
        assert_eq!(reply.journal, JournalDisposition::Kept);
        assert_eq!(journal.inspections.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_manual_lease_is_left_for_its_owner_with_no_gpu_io()
    {
        let hardware = FakeHardware::new(tuned_state());
        let (journal, log) = FakeJournal::new(PendingJournal::Exact(manual_record()));
        let settings = empty_settings();
        let gates = FakeGates::new(log);
        let reply = run_with(&hardware, &journal, &settings, &gates,
            &request(RecoveryKind::Reset, None));
        assert_eq!(reply.status, RecoveryStatus::Refused, "{reply:?}");
        assert_eq!(reply.code, Some(RecoveryCode::ManualLease));
        assert_eq!(reply.journal, JournalDisposition::Kept);
        let calls = hardware.calls();
        assert!(!calls.contains(&"evidence"), "no GPU read under a manual lease: {calls:?}");
        assert!(!calls.contains(&"reset") && !calls.contains(&"patch"));
        assert!(journal.clears().is_empty());
    }

    #[test]
    fn another_devices_journal_is_never_consumed() {
        let hardware = FakeHardware::new(tuned_state());
        let mut record = sweep_record();
        record.device_key = key_b();
        let (journal, log) = FakeJournal::new(PendingJournal::Exact(record));
        let settings = empty_settings();
        let gates = FakeGates::new(log);
        let reply = run_with(&hardware, &journal, &settings, &gates,
            &request(RecoveryKind::Reset, None));
        assert_eq!(reply.status, RecoveryStatus::Refused, "{reply:?}");
        assert_eq!(reply.code, Some(RecoveryCode::JournalChanged));
        assert_eq!(reply.journal, JournalDisposition::Kept);
        assert!(!hardware.calls().contains(&"evidence"),
            "another adapter's record is refused before any GPU IO");
        assert!(journal.clears().is_empty());
    }

    #[test]
    fn an_unreadable_journal_takes_no_gpu_io()
    {
        let hardware = FakeHardware::new(tuned_state());
        let (journal, log) = FakeJournal::new(PendingJournal::Unreadable("corrupt".into()));
        let settings = empty_settings();
        let gates = FakeGates::new(log);
        let reply = run_with(&hardware, &journal, &settings, &gates,
            &request(RecoveryKind::Reset, None));
        assert_eq!(reply.status, RecoveryStatus::Refused, "{reply:?}");
        assert_eq!(reply.code, Some(RecoveryCode::JournalUnreadable));
        assert_eq!(reply.journal, JournalDisposition::Kept);
        let calls = hardware.calls();
        assert!(!calls.contains(&"evidence") && !calls.contains(&"read-state"), "{calls:?}");
        assert!(journal.clears().is_empty());
    }

    fn a770_key() -> String { "pci:0x00008086:0x000056a0@3:0.0".into() }

    fn a770_row() -> Value {
        json!({"id":1,"name":"Intel Arc A770 Graphics","deviceKey":a770_key(),
            "pciVendorId":"0x00008086","pciDeviceId":"0x000056a0",
            "bdf":{"bus":3,"device":0,"function":0},"luid":"0x00000001:0x00000009"})
    }

    fn a770_request() -> RecoveryRequest {
        let target = {a770_row()};
        let resolved = RecoveryTarget::resolve_in(&[target], &a770_key()).unwrap();
        RecoveryRequest { kind: RecoveryKind::Reset, expected_active_profile_id: None,
            expected_target: json!({"deviceKey": resolved.device_key(),
                "physicalTarget": resolved.physical_target()}) }
    }

    #[test]
    fn a770_fan_patch_failure_keeps_the_journal_and_deactivates_no_profile() {
        let mut hardware = FakeHardware::a770(tuned_state());
        hardware.patch_error = Some("the driver refused the fan write".into());
        let (journal, log) = FakeJournal::new(PendingJournal::None);
        let settings = empty_settings();
        let gates = FakeGates::new(log);
        let reply = run_with(&hardware, &journal, &settings, &gates, &a770_request());
        assert_eq!(reply.status, RecoveryStatus::Failed, "{reply:?}");
        assert_eq!(reply.code, Some(RecoveryCode::RestoreFailed));
        assert!(!reply.read_back_proven);
        assert!(reply.message.contains("guarded fan Auto patch failed"), "{}", reply.message);
        assert!(reply.message.contains("partly reset"), "{}", reply.message);
        assert_eq!(hardware.held_patches.load(Ordering::SeqCst), 1, "at most one fan patch");
        assert_eq!(hardware.held_resets.load(Ordering::SeqCst), 1, "no retry or rollback reset");
        assert!(settings.saves().is_empty(), "no profile deactivation after an unproven stock");
        assert!(settings.published().is_empty());
        assert!(reply.steps.get("profile").is_none(),
            "the profile step must never run: {}", reply.steps);
    }

    #[test]
    fn a770_fan_patch_unproven_readback_is_not_stock_and_has_no_profile_step() {
        let mut hardware = FakeHardware::a770(tuned_state());
        // The patch succeeds but leaves the fan on curve: the independent
        // read-back must reject it.
        hardware.patch_state = Some(json!({"powerLimitW": 100.0, "fanMode": "curve"}));
        let (journal, log) = FakeJournal::new(PendingJournal::None);
        let settings = empty_settings();
        let gates = FakeGates::new(log);
        let reply = run_with(&hardware, &journal, &settings, &gates, &a770_request());
        assert_eq!(reply.status, RecoveryStatus::Failed, "{reply:?}");
        assert!(reply.message.contains("did not prove full stock"), "{}", reply.message);
        assert!(reply.message.contains("partly reset"), "{}", reply.message);
        assert_eq!(hardware.held_patches.load(Ordering::SeqCst), 1);
        assert!(settings.saves().is_empty());
        assert!(reply.steps.get("profile").is_none(), "{}", reply.steps);
    }

    #[test]
    fn a_profile_mismatch_is_refused_after_the_stock_proof()
    {
        let hardware = FakeHardware::new(tuned_state());
        let (journal, log) = FakeJournal::new(PendingJournal::Exact(sweep_record()));
        let settings = FakeSettings::new(documents(
            active_settings(json!({ key_a(): "p2" }), json!("p2"), false),
            vec![profile("p1", Some(&key_a())), profile("p2", Some(&key_a()))],
        ));
        let gates = FakeGates::new(log);
        let reply = run_with(&hardware, &journal, &settings, &gates,
            &request(RecoveryKind::DeactivateReset, Some("p1")));
        assert_eq!(reply.status, RecoveryStatus::ProfileChanged, "{reply:?}");
        assert_eq!(reply.code, Some(RecoveryCode::ProfileChanged));
        assert_eq!(reply.active_profile, ActiveProfileDisposition::Kept);
        assert_eq!(reply.journal, JournalDisposition::Kept);
        assert_eq!(hardware.held_resets.load(Ordering::SeqCst), 1,
            "the stock proof runs before the profile decision");
        assert!(settings.saves().is_empty());
    }

    #[test]
    fn a_plain_reset_refuses_an_active_profile_with_the_deactivate_copy()
    {
        let hardware = FakeHardware::new(tuned_state());
        let (journal, log) = FakeJournal::new(PendingJournal::None);
        let settings = FakeSettings::new(documents(
            active_settings(json!({ key_a(): "p1" }), json!("p1"), false),
            vec![profile("p1", Some(&key_a()))],
        ));
        let gates = FakeGates::new(log);
        let reply = run_with(&hardware, &journal, &settings, &gates,
            &request(RecoveryKind::Reset, None));
        assert_eq!(reply.status, RecoveryStatus::ProfileChanged, "{reply:?}");
        assert_eq!(reply.message, "An active profile was found; use Deactivate & Revert.");
        assert_eq!(reply.active_profile, ActiveProfileDisposition::Kept);
        assert!(settings.saves().is_empty());
    }

    #[test]
    fn a_merged_deactivation_clears_only_this_gpu_and_preserves_the_foreign_scalar()
    {
        let hardware = FakeHardware::new(tuned_state());
        let (journal, log) = FakeJournal::new(PendingJournal::None);
        let settings = FakeSettings::new(documents(
            active_settings(
                json!({ key_a(): "p1", key_b(): "p2" }), json!("p2"), true),
            vec![profile("p1", Some(&key_a())), profile("p2", Some(&key_b()))],
        ));
        let gates = FakeGates::new(log);
        let reply = run_with(&hardware, &journal, &settings, &gates,
            &request(RecoveryKind::DeactivateReset, Some("p1")));
        assert_eq!(reply.status, RecoveryStatus::StockProvenProfileCleared, "{reply:?}");
        assert_eq!(reply.active_profile, ActiveProfileDisposition::Cleared);
        assert_eq!(reply.journal, JournalDisposition::None);
        let saves = settings.saves();
        assert_eq!(saves.len(), 1);
        let patch = &saves[0];
        assert_eq!(patch["activeProfileIds"], json!({ key_b(): "p2" }),
            "another GPU's mapping is preserved");
        assert!(patch.get("activeProfileId").is_none(),
            "a scalar bound to another adapter is not cleared");
        assert!(patch.get("ocOnBoot").is_none(),
            "another adapter is still active, so start-at-boot stays on");
        assert_eq!(settings.published().len(), 1, "the tray/cache publish runs after commit");
    }

    #[test]
    fn a_keyless_legacy_profile_is_cleared_with_this_gpu() {
        let hardware = FakeHardware::new(tuned_state());
        let (journal, log) = FakeJournal::new(PendingJournal::None);
        let settings = FakeSettings::new(documents(
            active_settings(json!({}), json!("legacy"), false),
            vec![profile("legacy", None)],
        ));
        let gates = FakeGates::new(log);
        let reply = run_with(&hardware, &journal, &settings, &gates,
            &request(RecoveryKind::DeactivateReset, Some("legacy")));
        assert_eq!(reply.status, RecoveryStatus::StockProvenProfileCleared, "{reply:?}");
        let saves = settings.saves();
        assert_eq!(saves[0]["activeProfileId"], Value::Null,
            "a globally-active legacy scalar is cleared with this GPU");
    }

    #[test]
    fn oc_on_boot_is_disabled_only_when_no_adapter_remains_active()
    {
        let hardware = FakeHardware::new(tuned_state());
        let (journal, log) = FakeJournal::new(PendingJournal::None);
        let settings = FakeSettings::new(documents(
            active_settings(json!({ key_a(): "p1" }), json!("p1"), true),
            vec![profile("p1", Some(&key_a()))],
        ));
        let gates = FakeGates::new(log);
        let reply = run_with(&hardware, &journal, &settings, &gates,
            &request(RecoveryKind::DeactivateReset, Some("p1")));
        assert_eq!(reply.status, RecoveryStatus::StockProvenProfileCleared, "{reply:?}");
        let saves = settings.saves();
        assert_eq!(saves[0]["ocOnBoot"], json!(false));
    }

    #[test]
    fn a_profile_save_failure_keeps_the_profile_and_the_journal() {
        let hardware = FakeHardware::new(tuned_state());
        let (journal, log) = FakeJournal::new(PendingJournal::Exact(sweep_record()));
        let settings = FakeSettings::failing(documents(
            active_settings(json!({ key_a(): "p1" }), json!("p1"), false),
            vec![profile("p1", Some(&key_a()))],
        ));
        let gates = FakeGates::new(log);
        let reply = run_with(&hardware, &journal, &settings, &gates,
            &request(RecoveryKind::DeactivateReset, Some("p1")));
        assert_eq!(reply.status, RecoveryStatus::Failed, "{reply:?}");
        assert_eq!(reply.code, Some(RecoveryCode::ProfileClearFailed));
        assert_eq!(reply.active_profile, ActiveProfileDisposition::Kept);
        assert_eq!(reply.journal, JournalDisposition::Kept,
            "the exact-record clear runs last, after the profile step");
        assert!(journal.clears().is_empty());
    }

    #[test]
    fn a_registration_failure_after_the_commit_reports_the_cleared_profile() {
        let hardware = FakeHardware::new(tuned_state());
        let (journal, log) = FakeJournal::new(PendingJournal::None);
        let live = active_settings(json!({ key_a(): "p1" }), json!("p1"), true);
        let committed = merge_patch(&live, &json!({
            "activeProfileIds": {}, "activeProfileId": null, "ocOnBoot": false,
        }));
        let settings = FakeSettings::failing_after_commit(
            documents(live, vec![profile("p1", Some(&key_a()))]),
            committed,
        );
        let gates = FakeGates::new(log);
        let reply = run_with(&hardware, &journal, &settings, &gates,
            &request(RecoveryKind::DeactivateReset, Some("p1")));
        assert_eq!(reply.status, RecoveryStatus::Failed, "{reply:?}");
        assert_eq!(reply.code, Some(RecoveryCode::ProfileClearFailed));
        assert_eq!(reply.active_profile, ActiveProfileDisposition::Cleared,
            "the persisted mapping was cleared even though the registration failed");
        assert!(reply.message.contains("profile was deactivated"), "{}", reply.message);
        assert_eq!(settings.published().len(), 1,
            "the committed state is published even on the post-commit failure");
    }

    #[test]
    fn a_boot_flag_only_clear_is_not_a_profile_clear() {
        let hardware = FakeHardware::new(tuned_state());
        let (journal, log) = FakeJournal::new(PendingJournal::None);
        let settings = FakeSettings::new(documents(
            active_settings(json!({}), Value::Null, true), Vec::new()));
        let gates = FakeGates::new(log);
        let reply = run_with(&hardware, &journal, &settings, &gates,
            &request(RecoveryKind::DeactivateReset, None));
        assert_eq!(reply.status, RecoveryStatus::StockProven, "{reply:?}");
        assert_eq!(reply.active_profile, ActiveProfileDisposition::None,
            "turning off ocOnBoot deactivates no profile");
        let saves = settings.saves();
        assert_eq!(saves.len(), 1);
        assert_eq!(saves[0]["ocOnBoot"], json!(false));
    }

    #[test]
    fn a_boot_flag_registration_failure_is_not_a_profile_clear() {
        let hardware = FakeHardware::new(tuned_state());
        let (journal, log) = FakeJournal::new(PendingJournal::None);
        let live = active_settings(json!({}), Value::Null, true);
        let committed = merge_patch(&live, &json!({"ocOnBoot": false}));
        let settings = FakeSettings::failing_after_commit(
            documents(live, Vec::new()),
            committed,
        );
        let gates = FakeGates::new(log);
        let reply = run_with(&hardware, &journal, &settings, &gates,
            &request(RecoveryKind::DeactivateReset, None));
        assert_eq!(reply.status, RecoveryStatus::Failed, "{reply:?}");
        assert_eq!(reply.code, Some(RecoveryCode::ProfileClearFailed));
        assert_eq!(reply.active_profile, ActiveProfileDisposition::None,
            "only the boot flag was being written; no profile was cleared");
        assert!(reply.message.contains("start-at-boot"), "{}", reply.message);
        assert_eq!(settings.published().len(), 1,
            "the committed boot flag is published even on the failure");
    }

    #[test]
    fn a_timeout_returns_without_claiming_a_journal_change()
    {
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
        let reply = run_bounded(Duration::from_millis(20), move || {
            let _ = release_rx.recv();
            let _ = done_tx.send(());
            RecoveryReply::failed(None, "late")
        });
        assert_eq!(reply.status, RecoveryStatus::Timeout);
        assert_eq!(reply.code, Some(RecoveryCode::Timeout));
        assert_eq!(reply.journal, JournalDisposition::Kept);
        release_tx.send(()).unwrap();
        done_rx.recv_timeout(Duration::from_secs(5)).expect("the worker finishes after the caller leaves");
    }

    #[test]
    fn a_crash_before_the_clear_is_idempotent()
    {
        let hardware = FakeHardware::new(tuned_state());
        let (journal, log) = FakeJournal::new(PendingJournal::Exact(sweep_record()));
        journal.set_clear(ClearBehaviour::Fail("the journal file is locked".into()));
        let settings = empty_settings();
        let gates = FakeGates::new(log);
        let first = run_with(&hardware, &journal, &settings, &gates,
            &request(RecoveryKind::Reset, None));
        assert_eq!(first.status, RecoveryStatus::JournalChanged, "{first:?}");
        assert_eq!(first.journal, JournalDisposition::Kept);
        // The card is already stock; the retained record is retried and cleared.
        journal.set_clear(ClearBehaviour::Clear);
        let second = run_with(&hardware, &journal, &settings, &gates,
            &request(RecoveryKind::Reset, None));
        assert_eq!(second.status, RecoveryStatus::AlreadyStock, "{second:?}");
        assert_eq!(second.journal, JournalDisposition::Cleared);
        assert_eq!(journal.clears(), vec!["run-1".to_owned(), "run-1".to_owned()]);
    }

    #[test]
    fn a_mock_host_refuses_before_any_read()
    {
        let hardware = FakeHardware::new(tuned_state());
        let (journal, log) = FakeJournal::new(PendingJournal::Exact(sweep_record()));
        let settings = empty_settings();
        let gates = FakeGates::new(log);
        let reply = run_recovery_transaction(&request(RecoveryKind::Reset, None),
            &RecoveryContext { device_id: 1, mock: true, hardware: &hardware,
                journal: &journal, settings: &settings, gates: &gates });
        assert_eq!(reply.status, RecoveryStatus::Refused, "{reply:?}");
        assert_eq!(reply.code, Some(RecoveryCode::Mock));
        assert!(hardware.calls().is_empty(), "no inventory, no read, no write");
        assert_eq!(gates.acquisitions.load(Ordering::SeqCst), 0);
        assert_eq!(journal.inspections.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn an_identity_mismatch_refuses_before_the_gates()
    {
        let hardware = FakeHardware::new(tuned_state());
        let (journal, log) = FakeJournal::new(PendingJournal::None);
        let settings = empty_settings();
        let gates = FakeGates::new(log);
        let mut mismatched = request(RecoveryKind::Reset, None);
        mismatched.expected_target = expected_target(&key_b());
        let reply = run_with(&hardware, &journal, &settings, &gates, &mismatched);
        assert_eq!(reply.status, RecoveryStatus::Refused, "{reply:?}");
        assert_eq!(reply.code, Some(RecoveryCode::Identity));
        assert_eq!(gates.acquisitions.load(Ordering::SeqCst), 0);
        assert_eq!(hardware.held_resets.load(Ordering::SeqCst), 0);
        assert!(!hardware.calls().contains(&"evidence"));
    }

    #[test]
    fn the_patch_arm_writes_under_the_held_gates_and_never_resubmits()
    {
        let hardware = FakeHardware::with_reset(tuned_state(), ResetBehaviour::Unavailable);
        let (journal, log) = FakeJournal::new(PendingJournal::None);
        let settings = empty_settings();
        let gates = FakeGates::new(log);
        let reply = run_with(&hardware, &journal, &settings, &gates,
            &request(RecoveryKind::Reset, None));
        assert_eq!(reply.status, RecoveryStatus::StockProven, "{reply:?}");
        assert_eq!(hardware.held_patches.load(Ordering::SeqCst), 1);
        assert_eq!(hardware.nested_patches.load(Ordering::SeqCst), 0,
            "the patch never routes through the apply worker while the FIFO turn is held");
    }

    #[test]
    fn a_request_is_validated_before_anything_runs()
    {
        assert!(RecoveryRequest::parse(&json!({"kind": "other"})).is_err());
        assert!(RecoveryRequest::parse(&json!({"kind": "reset"})).is_err());
        assert!(RecoveryRequest::parse(
            &json!({"kind": "reset", "expectedTarget": {"deviceKey": "k"}})).is_err());
        assert!(RecoveryRequest::parse(&json!({
            "kind": "reset",
            "expectedTarget": {"deviceKey": "k", "physicalTarget": {}},
            "expectedActiveProfileId": 7,
        })).is_err());
        let parsed = RecoveryRequest::parse(&json!({
            "kind": "deactivate-reset",
            "expectedTarget": {"deviceKey": "k", "physicalTarget": {}},
            "expectedActiveProfileId": "p1",
        })).unwrap();
        assert_eq!(parsed.kind, RecoveryKind::DeactivateReset);
        assert_eq!(parsed.expected_active_profile_id.as_deref(), Some("p1"));
    }

    #[test]
    fn the_lock_order_literal_is_documented_once()
    {
        const SOURCE: &str = include_str!("recovery_transaction.rs");
        assert_eq!(SOURCE.matches(LOCK_ORDER).count(), 1,
            "the lock order is written once; other references name it indirectly");
        let docs = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../docs/tuning-safety-model.md"),
        ).unwrap();
        assert!(docs.contains(LOCK_ORDER), "the safety model documents the same order");
    }

    #[test]
    fn the_bridge_declares_the_native_recovery_transaction()
    {
        // Self-contained on S6's OWN tracked surface: the bridge declaration
        // and its exported request/reply types. (The renderer-side journal-clear
        // pin belongs to the slice that adds that code.)
        let renderer = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../src/renderer");
        let bridge = std::fs::read_to_string(renderer.join("arcpower.d.ts")).unwrap();
        assert!(bridge.contains("recoveryTransaction(deviceId: number, request: RecoveryTransactionRequest)"),
            "the bridge declares the native recovery transaction");
        assert!(bridge.contains("RecoveryTransactionReply") && bridge.contains("RecoveryTransactionRequest"));
        let types = std::fs::read_to_string(renderer.join("types.ts")).unwrap();
        assert!(types.contains("export interface RecoveryTransactionRequest"));
        assert!(types.contains("export interface RecoveryTransactionReply"));
    }

    #[test]
    fn legacy_reply_and_early_steps_remain_compatible() {
        assert_eq!(RecoveryReply::refused(Some(RecoveryCode::Mock), "nope").to_json(), json!({"status":"refused","code":"mock","message":"nope","state":null,"readBackProven":false,"journal":"none","activeProfile":"none","steps":{}}));
        let failed = RecoveryReply::failed(None, "bad").to_json(); assert_eq!(failed, json!({"status":"failed","message":"bad","state":null,"readBackProven":false,"journal":"none","activeProfile":"none","steps":{}}));
        assert!(failed.get("code").is_none() && failed.get("recoveryEvidence").is_none());
        assert_eq!(RecoveryReply::timeout("late").to_json(), json!({"status":"timeout","code":"timeout","message":"late","state":null,"readBackProven":false,"journal":"kept","activeProfile":"kept","steps":{}}));
        let steps = json!({"target":{"deviceKey":key_a(),"bdf":"3:0.0"},"journal":{"inspected":"none","stage":null,"runId":null,"clear":"not-needed"},"stock":{"verdict":"restored","readBackProven":true},"profile":{"resolvedId":null,"action":"none","disposition":"none"}});
        let legacy = RecoveryReply::new(RecoveryStatus::StockProven, Some(RecoveryCode::Busy), "ok", Some(stock_state()), true, JournalDisposition::Cleared, ActiveProfileDisposition::None, steps.clone()).to_json();
        assert_eq!(legacy, json!({"status":"stock-proven","code":"busy","message":"ok","state":stock_state(),"readBackProven":true,"journal":"cleared","activeProfile":"none","steps":steps}));
        assert_eq!(legacy.as_object().unwrap().len(), 8); assert!(legacy.get("recoveryEvidence").is_none());
    }
    #[test]
    fn eleven_final_reply_reads_preserve_state_and_explicit_errors() {
        let build = |case: usize| -> (FakeHardware, FakeJournal, FakeSettings, FakeGates, RecoveryRequest) {
            let stock = || FakeHardware::new(stock_state());
            let settings = |map: Value, id: &str, profiles: Vec<Value>, failing: bool| { let docs = documents(active_settings(map, json!(id), false), profiles); if failing { FakeSettings::failing(docs) } else { FakeSettings::new(docs) } };
            match case {
                0 => { let (j, l) = FakeJournal::new(PendingJournal::Exact(sweep_record())); (FakeHardware::with_reset(tuned_state(), ResetBehaviour::Fail), j, empty_settings(), FakeGates::new(l), request(RecoveryKind::Reset, None)) }
                1 => { let hw = stock(); hw.fail_reads(&[(1, "confirmation read failed")]); let (j, l) = FakeJournal::new(PendingJournal::None); (hw, j, empty_settings(), FakeGates::new(l), request(RecoveryKind::Reset, None)) }
                2 => { let (j, l) = FakeJournal::new(PendingJournal::None); (stock(), j, empty_settings().with_load_failure("settings unreadable"), FakeGates::new(l), request(RecoveryKind::Reset, None)) }
                3 => { let (j, l) = FakeJournal::new(PendingJournal::None); (stock(), j, settings(json!({key_a():"p1"}), "p1", vec![profile("p1", Some(&key_a()))], false), FakeGates::new(l), request(RecoveryKind::Reset, None)) }
                4 => { let (j, l) = FakeJournal::new(PendingJournal::None); (stock(), j, settings(json!({key_a():"p2"}), "p2", vec![profile("p1", Some(&key_a())), profile("p2", Some(&key_a()))], false), FakeGates::new(l), request(RecoveryKind::DeactivateReset, Some("p1"))) }
                5 => { let (j, l) = FakeJournal::new(PendingJournal::None); (stock(), j, settings(json!({key_a():"p1"}), "p1", vec![profile("p1", Some(&key_a()))], true), FakeGates::new(l), request(RecoveryKind::DeactivateReset, Some("p1"))) }
                6 => { let (j, l) = FakeJournal::new(PendingJournal::Exact(sweep_record())); j.set_clear(ClearBehaviour::Changed); (stock(), j, empty_settings(), FakeGates::new(l), request(RecoveryKind::Reset, None)) }
                7 => { let (j, l) = FakeJournal::new(PendingJournal::Exact(sweep_record())); j.set_clear(ClearBehaviour::Fail("the journal file is locked".into())); (stock(), j, empty_settings(), FakeGates::new(l), request(RecoveryKind::Reset, None)) }
                _ => { let (j, l) = FakeJournal::new(PendingJournal::Exact(sweep_record())); (FakeHardware::new(tuned_state()), j, empty_settings(), FakeGates::new(l), request(RecoveryKind::Reset, None)) }
            }
        };
        let labels = ["676 restore error while not stock","709 restore error while already stock","732 settings load failure","750 plain reset active profile","767 deactivate profile mismatch","795 profile clear failure","821 journal clear changed","834 journal clear failure","861 success"];
        for (case, label) in labels.iter().enumerate() {
            let (hw, j, s, g, r) = build(case); let ok_reply = run_with(&hw, &j, &s, &g, &r);
            let total = hw.read_calls.load(Ordering::SeqCst); let ok_json = ok_reply.to_json(); let raw = ok_json["state"].clone(); let ev = &ok_json["recoveryEvidence"];
            assert!(total > 0 && !raw.is_null(), "{label}: final read");
            let reads = ev["reads"].as_array().unwrap(); let last = reads.last().unwrap();
            assert!(reads.iter().enumerate().all(|(i, read)| read["seq"] == json!(i as u64 + 1)), "{label}: one sequence from 1");
            assert_eq!((last["source"].clone(), last["phase"].clone(), last["outcome"].clone()), (json!("state"), json!("final-reply"), json!("ok")), "{label}");
            assert_eq!(last["deviceKey"], key_a(), "{label}");
            let states = ev["stateReads"].as_array().unwrap(); let final_state = states.last().unwrap();
            assert_eq!(final_state, &json!({"seq":last["seq"],"state":raw}), "{label}");
            assert_eq!(ev["readBack"], json!({"proven":ok_reply.read_back_proven,"finalRead":{"outcome":"ok","state":raw}}), "{label}");
            let (hw, j, s, g, r) = build(case); hw.fail_reads(&[(total, "final reply read failed")]);
            let err_reply = run_with(&hw, &j, &s, &g, &r); let err_json = err_reply.to_json(); let ev = &err_json["recoveryEvidence"];
            assert!(err_json["state"].is_null(), "{label}: state null on read error");
            let reads = ev["reads"].as_array().unwrap(); let last = reads.last().unwrap();
            assert!(reads.iter().enumerate().all(|(i, read)| read["seq"] == json!(i as u64 + 1)), "{label}: one sequence from 1");
            assert_eq!(last, &json!({"seq":reads.len() as u64,"source":"state","phase":"final-reply","deviceKey":key_a(),"outcome":"error","error":"final reply read failed"}), "{label}");
            assert!(!ev["stateReads"].as_array().is_some_and(|states| states.iter().any(|read| read["seq"] == last["seq"])), "{label}");
            assert_eq!(ev["readBack"], json!({"proven":err_reply.read_back_proven,"finalRead":{"outcome":"error","error":"final reply read failed"}}), "{label}");
            for key in ["status","code","message","readBackProven","journal","activeProfile","steps"] { assert_eq!(err_json.get(key), ok_json.get(key), "{label}: {key}"); }
        }
        let source = include_str!("recovery_transaction.rs"); // 663/696 defensive restore_stock arms pinned by the eleven-site count
        assert!(!source.contains(&[".read_state(target)", ".ok()"].concat()) && source.matches(&["final_read(target, ", "hardware.read_state(target))"].concat()).count() == 11, "eleven explicit sites");
    }
    #[test]
    fn reads_and_state_reads_empty_and_nonempty_follow_s2_oracle() {
        let none = fixture_evidence().to_json(false); assert!(none.get("reads").is_none() && none.get("stateReads").is_none());
        let mut e = fixture_evidence(); e.reads = Some(Vec::new()); e.state_reads = Some(Vec::new());
        let empty = e.to_json(false); assert!(empty.get("reads").is_none() && empty.get("stateReads").is_none() && !empty.to_string().contains("[]"));
        let mut only_reads = fixture_evidence(); only_reads.reads = Some(vec![ok_read(1)]); only_reads.state_reads = Some(Vec::new());
        let v = only_reads.to_json(false);
        assert_eq!(v["reads"], json!([{"seq":1,"source":"state","phase":"final-reply","deviceKey":key_a(),"outcome":"ok"}]));
        assert_eq!(v["reads"].as_array().unwrap().len(), 1); assert!(v.get("stateReads").is_none());
        let mut only_states = fixture_evidence(); only_states.reads = Some(Vec::new()); only_states.state_reads = Some(vec![state_read(1)]);
        let v = only_states.to_json(false); assert!(v.get("reads").is_none()); assert_eq!(v["stateReads"], json!([{"seq":1,"state":stock_state()}]));
        let mut linked = fixture_evidence(); linked.reads = Some(vec![ok_read(1)]); linked.state_reads = Some(vec![state_read(1)]);
        let v = linked.to_json(false); assert_eq!(v["reads"][0]["seq"], v["stateReads"][0]["seq"]);
        assert_eq!((v["reads"].as_array().unwrap().len(), v["stateReads"].as_array().unwrap().len()), (1, 1));
    }
    #[test]
    fn per_control_empty_nonempty_and_retest_are_never_serialized() {
        let mut e = fixture_evidence(); e.per_control = Some(BTreeMap::new()); assert!(e.to_json(false).get("perControl").is_none());
        e.per_control = Some(BTreeMap::from([("powerLimitW".into(), json!({"outcome":"ok","requested":150.0,"readBack":100.0})), ("gpuFreqOffsetMhz".into(), json!({"outcome":"error","requested":50.0,"error":"refused"}))]));
        let v = e.to_json(false); let text = v.to_string().to_lowercase();
        assert!(v.get("perControl").is_none() && !text.contains("control") && !text.contains("retest") && !text.contains("150.0") && !text.contains("refused"));
        assert_eq!(v.as_object().unwrap().len(), 2); assert!(v.get("request").is_some() && v.get("target").is_some());
        assert_eq!(ReplyEvidence { per_control: e.per_control.clone(), ..ReplyEvidence::default() }.to_json(false), json!({}));
    }
    #[test]
    fn witness_controls_empty_is_present_without_stock_inference() {
        let mut e = fixture_evidence();
        e.witness = Some(RecoveryWitness { device_key: key_a(), controls: BTreeMap::new(), fan: FanSupport::Unsupported, vf: VfDefault::Unsupported, oc_supported: false, a380_stock_power: None });
        let v = e.to_json(false);
        assert_eq!(v["witness"], json!({"deviceKey":key_a(),"ocSupported":false,"controls":{},"fan":"unsupported","vf":{"support":"unsupported"}}));
        assert!(v["witness"]["controls"].as_object().is_some_and(|c| c.is_empty())); assert!(!v.to_string().to_lowercase().contains("stock"));
        e.witness = Some(RecoveryWitness { device_key: key_a(), controls: BTreeMap::from([("powerLimitW", ControlRead::Supported { default: None }), ("tempLimitC", ControlRead::Unsupported)]), fan: FanSupport::Supported, vf: VfDefault::Unsupported, oc_supported: true, a380_stock_power: None });
        let v = e.to_json(false);
        assert_eq!(v["witness"]["controls"]["powerLimitW"], json!({"support":"supported","default":null}));
        assert_eq!(v["witness"]["controls"]["tempLimitC"], json!({"support":"unsupported"})); assert_eq!((v["witness"]["fan"].clone(), v["witness"]["ocSupported"].clone()), (json!("supported"), json!(true)));
    }
    #[test]
    fn supported_vf_stock_distinguishes_empty_null_and_unsupported() {
        let vf = |value: VfDefault| {
            let mut e = fixture_evidence();
            e.witness = Some(RecoveryWitness { device_key: key_a(), controls: BTreeMap::new(), fan: FanSupport::Supported, vf: value, oc_supported: true, a380_stock_power: None });
            e.to_json(false)["witness"]["vf"].clone()
        };
        let (empty, null) = (vf(VfDefault::Supported { stock: Some(vec![]) }), vf(VfDefault::Supported { stock: None }));
        assert_eq!(empty, json!({"support":"supported","stock":[]})); assert_eq!(null, json!({"support":"supported","stock":null})); assert_ne!(empty, null);
        let unsupported = vf(VfDefault::Unsupported); assert_eq!(unsupported, json!({"support":"unsupported"})); assert!(unsupported.get("stock").is_none());
        assert_eq!(vf(VfDefault::Supported { stock: Some(vec![VfPoint { voltage_v: 0.8, freq_mhz: 2000.0 }]) }), json!({"support":"supported","stock":[{"voltageV":0.8,"freqMhz":2000.0}]}));
    }
    #[test]
    fn warning_read_seqs_empty_and_possible_cross_field_rules() {
        let reads = vec![ok_read(1)]; let mut e = fixture_evidence(); e.reads = Some(reads.clone());
        e.partial_reset_warning = Some(PartialResetWarning::new("unprovable", "not enough evidence", vec![], true, None, Some(&reads)).unwrap());
        let v = e.to_json(false); assert_eq!(v["partialResetWarning"], json!({"state":"unprovable","reason":"not enough evidence","evidence":{"readSeqs":[],"writeAttempted":true,"stockVerdict":null}})); assert_eq!(v["partialResetWarning"]["evidence"]["readSeqs"], json!([]));
        let invalid: [(&str, Vec<u64>, bool, Option<&str>, Option<&[ReadAttempt]>); 5] = [
            ("possible", vec![], true, None, Some(reads.as_slice())), ("unprovable", vec![], true, Some("not-stock"), Some(reads.as_slice())),
            ("possible", vec![9], true, None, Some(reads.as_slice())), ("possible", vec![1], false, None, Some(reads.as_slice())),
            ("possible", vec![1], true, None, None)];
        for (state, read_seqs, write_attempted, stock_verdict, actual) in invalid {
            assert!(PartialResetWarning::new(state, "r", read_seqs.clone(), write_attempted, stock_verdict, actual).is_err(), "{state}: must reject {read_seqs:?}");
        }
        e.partial_reset_warning = Some(PartialResetWarning::new("possible", "wrote", vec![1], true, Some("not-stock"), Some(&reads)).unwrap());
        let v = e.to_json(false); assert_eq!(v["partialResetWarning"]["state"], "possible");
        assert_eq!(v["partialResetWarning"]["evidence"], json!({"readSeqs":[1],"writeAttempted":true,"stockVerdict":"not-stock"}));
    }
    #[test]
    fn request_target_lease_and_read_back_projections_are_exact() {
        let target = fixture_target();
        let parsed = RecoveryRequest::parse(&json!({"kind":"deactivate-reset","expectedTarget":expected_target(&key_a()),"expectedActiveProfileId":"p1"})).unwrap();
        let evidence = ReplyEvidence::new(&parsed, &target).to_json(false);
        assert_eq!(evidence["request"], json!({"kind":"deactivate-reset","expectedActiveProfileId":"p1"})); assert_eq!(evidence["target"], json!({"deviceKey":key_a(),"bdf":"3:0.0"}));
        assert_eq!((evidence["request"].as_object().unwrap().len(), evidence["target"].as_object().unwrap().len()), (2, 2));
        let text = evidence.to_string(); assert!(!["expectedTarget","physicalTarget","deviceKeys","ordinal"].iter().any(|key| text.contains(key)), "{text}");
        assert_eq!(ReplyEvidence::new(&request(RecoveryKind::Reset, None), &target).to_json(false)["request"], json!({"kind":"reset","expectedActiveProfileId":null}));
        let lease = |pending: PendingJournal, clear: Option<ClearBehaviour>, settings: FakeSettings, hardware: FakeHardware, req: RecoveryRequest| {
            let (journal, log) = FakeJournal::new(pending); if let Some(clear) = clear { journal.set_clear(clear); }
            run_with(&hardware, &journal, &settings, &FakeGates::new(log), &req).to_json()["recoveryEvidence"]["lease"].clone()
        };
        let mut done = sweep_record(); done.phase = "completed".into();
        let cases = [
            (PendingJournal::Unreadable("corrupt".into()), None, empty_settings(), FakeHardware::new(tuned_state()), json!({"disposition":"unknown","inspected":"unreadable","stage":null,"runId":null,"clear":"kept"})),
            (PendingJournal::None, None, empty_settings(), FakeHardware::new(stock_state()), json!({"disposition":"none","inspected":"none","stage":null,"runId":null,"clear":"not-needed"})),
            (PendingJournal::Exact(sweep_record()), None, empty_settings(), FakeHardware::new(stock_state()), json!({"disposition":"cleared","inspected":"exact","stage":"core","runId":"run-1","clear":"cleared"})),
            (PendingJournal::Exact(manual_record()), None, empty_settings(), FakeHardware::new(tuned_state()), json!({"disposition":"kept","inspected":"exact","stage":"manual","runId":"manual-1","clear":"kept"})),
            (PendingJournal::Exact(done), None, empty_settings(), FakeHardware::new(stock_state()), json!({"disposition":"none","inspected":"completed","stage":null,"runId":null,"clear":"not-needed"})),
            (PendingJournal::Exact(sweep_record()), Some(ClearBehaviour::Changed), empty_settings(), FakeHardware::new(stock_state()), json!({"disposition":"kept","inspected":"exact","stage":"core","runId":"run-1","clear":"changed"})),
            (PendingJournal::Exact(sweep_record()), Some(ClearBehaviour::Fail("the journal file is locked".into())), empty_settings(), FakeHardware::new(stock_state()), json!({"disposition":"kept","inspected":"exact","stage":"core","runId":"run-1","clear":"failed"})),
            (PendingJournal::Exact(sweep_record()), None, FakeSettings::new(documents(active_settings(json!({key_a():"p1"}), json!("p1"), false), vec![profile("p1", Some(&key_a()))])), FakeHardware::new(stock_state()), json!({"disposition":"kept","inspected":"exact","stage":"core","runId":"run-1","clear":"pending"})),
        ];
        for (pending, clear, settings, hardware, expected) in cases { assert_eq!(lease(pending, clear, settings, hardware, request(RecoveryKind::Reset, None)), expected); }
        let rb_error = ReplyEvidence { final_read: Some(FinalRead::Error("boom".into())), ..ReplyEvidence::default() };
        assert_eq!(rb_error.to_json(true), json!({"readBack":{"proven":true,"finalRead":{"outcome":"error","error":"boom"}}}));
        let rb_ok = ReplyEvidence { final_read: Some(FinalRead::Ok(stock_state())), ..ReplyEvidence::default() };
        assert_eq!(rb_ok.to_json(false), json!({"readBack":{"proven":false,"finalRead":{"outcome":"ok","state":stock_state()}}}));
    }
    #[test]
    fn unavailable_and_forbidden_leaves_are_omitted() {
        let none = RecoveryReply::new(RecoveryStatus::AlreadyStock, None, "ok", Some(stock_state()), true, JournalDisposition::None, ActiveProfileDisposition::None, json!({})).with_evidence(ReplyEvidence::default()).to_json();
        assert!(none.get("recoveryEvidence").is_none(), "no-leaf evidence omits recoveryEvidence");
        let mut e = fixture_evidence(); e.last_attempt_unix_ms = Some(1_700_000_000_000); e.last_reported_w = Some(123.5);
        e.per_control = Some(BTreeMap::from([("powerLimitW".into(), json!(150.0))])); let v = e.to_json(true);
        assert_eq!(v.as_object().unwrap().len(), 2); assert!(v.get("request").is_some() && v.get("target").is_some());
        let text = v.to_string(); for bad in ["lastAttemptUnixMs","lastReportedW","perControl","1700000000000","123.5"] { assert!(!text.contains(bad), "{bad} must never be serialized"); }
        let (hw, (journal, log)) = (FakeHardware::new(tuned_state()), FakeJournal::new(PendingJournal::Exact(sweep_record())));
        let json = run_with(&hw, &journal, &empty_settings(), &FakeGates::new(log), &request(RecoveryKind::Reset, None)).to_json(); let evidence = json["recoveryEvidence"].as_object().unwrap();
        assert!(evidence.get("witness").is_some() && evidence.get("driverReset").is_some() && evidence.get("waiver").is_some());
        for bad in ["partialResetWarning","lastAttemptUnixMs","lastReportedW","perControl"] { assert!(!evidence.contains_key(bad), "{bad} must be absent"); }
        let text = Value::Object(evidence.clone()).to_string().to_lowercase();
        for bad in ["partialreset","lastattempt","lastreported","percontrol","stockverdict","lkg","retest","expectedtarget","physicaltarget"] { assert!(!text.contains(bad), "{bad} fabricated"); }
    }
    #[test]
    fn waiver_serializer_allows_only_discarded_or_unavailable() {
        for (outcome, expected) in [(WaiverEvidence::Discarded, "discarded"), (WaiverEvidence::Unavailable, "unavailable")] {
            match &outcome { WaiverEvidence::Discarded | WaiverEvidence::Unavailable => {} }
            let value = ReplyEvidence { waiver: Some(outcome), ..ReplyEvidence::default() }.to_json(false);
            assert_eq!(value, json!({"waiver":{"outcome":expected}})); assert_eq!(value["waiver"].as_object().unwrap().len(), 1);
        }
        for (reset, expected) in [(DriverResetEvidence::Reset, json!({"outcome":"reset"})), (DriverResetEvidence::Unavailable, json!({"outcome":"unavailable"})), (DriverResetEvidence::Error("boom".into()), json!({"outcome":"error","error":"boom"}))] {
            assert_eq!(ReplyEvidence { driver_reset: Some(reset), ..ReplyEvidence::default() }.to_json(false)["driverReset"], expected);
        }
    }
    #[test]
    fn n1_2_wires_logged_prove_and_restore_evidence_into_recovery_reply() {
        let mut a770 = FakeHardware::a770(tuned_state()); a770.core_offset = true;
        let post_reset = json!({"powerLimitW":100.0,"fanMode":"curve","gpuFreqOffsetMhz":0.0}); let patched = json!({"powerLimitW":100.0,"fanMode":"auto","gpuFreqOffsetMhz":0.0});
        a770.post_reset = Some(post_reset.clone()); a770.patch_state = Some(patched.clone());
        let mut record = sweep_record(); record.device_key = a770_key(); let (journal, log) = FakeJournal::new(PendingJournal::Exact(record));
        let reply = run_with(&a770, &journal, &empty_settings(), &FakeGates::new(log), &a770_request()); assert_eq!(reply.status, RecoveryStatus::StockProven, "{reply:?}");
        let json = reply.to_json(); let ev = &json["recoveryEvidence"]; let reason = "powerLimitW is 150, stock default is 100";
        let read = |seq: u64, source: &str, phase: &str| json!({"seq":seq,"source":source,"phase":phase,"deviceKey":a770_key(),"outcome":"ok"});
        assert_eq!(ev["reads"], json!([read(1,"evidence","initial-prove"),read(2,"evidence","restore-initial"),read(3,"state","post-reset"),read(4,"state","fan-patch"),read(5,"state","confirmation"),read(6,"state","core-offset"),read(7,"state","final-reply")]));
        assert_eq!(ev["stateReads"], json!([{"seq":1,"state":tuned_state(),"verdict":"not-stock","reason":reason},{"seq":2,"state":tuned_state(),"verdict":"not-stock","reason":reason},{"seq":3,"state":post_reset,"verdict":"not-stock","reason":"fan mode is curve, stock is auto"},{"seq":4,"state":patched,"verdict":"stock"},{"seq":5,"state":patched,"verdict":"stock"},{"seq":6,"state":patched},{"seq":7,"state":patched}]));
        assert_eq!(ev["witness"], json!({"deviceKey":a770_key(),"ocSupported":false,"controls":{"fan":{"support":"supported","default":0.0},"gpuFreqOffsetMhz":{"support":"supported","default":0.0},"powerLimitW":{"support":"supported","default":100.0}},"fan":"supported","vf":{"support":"unsupported"}}));
        assert_eq!((ev["driverReset"].clone(),ev["waiver"].clone(),ev["request"].clone(),ev["target"].clone()), (json!({"outcome":"reset"}),json!({"outcome":"discarded"}),json!({"kind":"reset","expectedActiveProfileId":null}),json!({"deviceKey":a770_key(),"bdf":"3:0.0"})));
        assert_eq!(ev["lease"], json!({"disposition":"cleared","inspected":"exact","stage":"core","runId":"run-1","clear":"cleared"}));
        assert_eq!((ev["readBack"].clone(),json["state"].clone(),json["readBackProven"].clone()), (json!({"proven":true,"finalRead":{"outcome":"ok","state":patched}}),patched.clone(),json!(true)));
        assert_eq!(ev["readBack"]["finalRead"]["state"], json["state"]); assert_eq!(ev.as_object().unwrap().len(), 9); assert!(ev["readBack"].get("stockVerdict").is_none() && ev["readBack"].get("reason").is_none());
        for bad in ["perControl","lastAttemptUnixMs","lastReportedW","partialResetWarning"] { assert!(ev.get(bad).is_none(), "{bad}"); }
        let text = ev.to_string().to_lowercase(); for bad in ["percontrol","lastattempt","lastreported","retest","lkg","stockverdict"] { assert!(!text.contains(bad), "{bad}"); }
        let mut warned = FakeHardware::a770(tuned_state()); warned.patch_state = Some(json!({"powerLimitW":100.0,"fanMode":"curve"}));
        let (journal, log) = FakeJournal::new(PendingJournal::None); let json = run_with(&warned, &journal, &empty_settings(), &FakeGates::new(log), &a770_request()).to_json(); let ev = &json["recoveryEvidence"];
        assert_eq!(ev["partialResetWarning"], json!({"state":"possible","reason":"recovery: the fan Auto patch did not prove full stock (fan mode is curve, stock is auto). The GPU may be partly reset","evidence":{"readSeqs":[4],"writeAttempted":true,"stockVerdict":"not-stock"}}));
        assert_eq!((ev["reads"].as_array().unwrap().len(),ev["reads"][3]["seq"].clone(),ev["reads"][3]["phase"].clone(),ev["reads"][4]["phase"].clone(),ev["driverReset"].clone(),ev["waiver"].clone()), (5,json!(4),json!("fan-patch"),json!("final-reply"),json!({"outcome":"reset"}),json!({"outcome":"discarded"})));
        let mut unreadable = FakeHardware::new(tuned_state()); unreadable.evidence_error = Some("evidence read failed".into());
        let (journal, log) = FakeJournal::new(PendingJournal::None); let reply = run_with(&unreadable, &journal, &empty_settings(), &FakeGates::new(log), &request(RecoveryKind::Reset, None));
        assert_eq!((reply.status,reply.code,reply.state.clone()), (RecoveryStatus::Failed,Some(RecoveryCode::RestoreFailed),None));
        let json = reply.to_json(); let ev = &json["recoveryEvidence"];
        assert_eq!(ev["reads"], json!([{"seq":1,"source":"evidence","phase":"initial-prove","deviceKey":key_a(),"outcome":"error","error":"evidence read failed"}]));
        assert!(ev.get("stateReads").is_none() && ev.get("readBack").is_none() && ev.get("witness").is_none()); assert_eq!((ev["request"].clone(),ev["target"].clone()), (json!({"kind":"reset","expectedActiveProfileId":null}),json!({"deviceKey":key_a(),"bdf":"3:0.0"})));
        let failed = FakeHardware::with_reset(tuned_state(), ResetBehaviour::Fail); let (journal, log) = FakeJournal::new(PendingJournal::None);
        let reply = run_with(&failed, &journal, &empty_settings(), &FakeGates::new(log), &request(RecoveryKind::Reset, None)); let json = reply.to_json(); let ev = &json["recoveryEvidence"];
        assert_eq!(json["message"], "The GPU could not be restored to stock: the driver refused the reset"); assert_eq!((ev["driverReset"].clone(),ev["waiver"].clone()), (json!({"outcome":"error","error":"the driver refused the reset"}),json!({"outcome":"unavailable"})));
        assert_eq!(ev["reads"], json!([{"seq":1,"source":"evidence","phase":"initial-prove","deviceKey":key_a(),"outcome":"ok"},{"seq":2,"source":"evidence","phase":"restore-initial","deviceKey":key_a(),"outcome":"ok"},{"seq":3,"source":"state","phase":"final-reply","deviceKey":key_a(),"outcome":"ok"}]));
        assert_eq!(ev["stateReads"], json!([{"seq":1,"state":tuned_state(),"verdict":"not-stock","reason":reason},{"seq":2,"state":tuned_state(),"verdict":"not-stock","reason":reason},{"seq":3,"state":tuned_state()}])); assert_eq!(ev["readBack"], json!({"proven":false,"finalRead":{"outcome":"ok","state":tuned_state()}}));
        let inventory_error = FakeHardware::new(tuned_state()); *inventory_error.inventory_override.lock().unwrap() = Some(Err("inventory failed under gates".into()));
        let (journal, log) = FakeJournal::new(PendingJournal::None); let json = run_with(&inventory_error, &journal, &empty_settings(), &FakeGates::new(log), &request(RecoveryKind::Reset, None)).to_json();
        assert_eq!((json["status"].clone(),json["steps"].clone(),json.get("recoveryEvidence").is_some()), (json!("failed"),json!({}),false));
        let revalidation = FakeHardware::new(tuned_state()); *revalidation.inventory_override.lock().unwrap() = Some(Ok(vec![gpu_row(0, 4, "luid-b")]));
        let (journal, log) = FakeJournal::new(PendingJournal::None); let json = run_with(&revalidation, &journal, &empty_settings(), &FakeGates::new(log), &request(RecoveryKind::Reset, None)).to_json();
        assert_eq!((json["status"].clone(),json["code"].clone(),json["steps"].clone(),json.get("recoveryEvidence").is_some()), (json!("refused"),json!("identity"),json!({}),false));
        let timeout = RecoveryReply::timeout("late").to_json(); assert_eq!(timeout["steps"], json!({})); assert!(timeout.get("recoveryEvidence").is_none());
    }
    #[test]
    fn n1_2_rejects_unlinked_or_duplicated_warning_seqs_and_invalid_state_verdict_pairs() {
        let reads = vec![ok_read(1), ok_read(2)]; let max = MAX_RECOVERY_EVIDENCE_SEQ;
        for (state, seqs, verdict) in [("possible", vec![1], Some("not-stock")), ("possible", vec![1, 2], None), ("unprovable", vec![], None), ("unprovable", vec![1], Some("not-stock")), ("unprovable", vec![1], Some("unprovable")), ("unprovable", vec![1], None)] { let w = PartialResetWarning::new(state, "r", seqs.clone(), true, verdict, Some(&reads)).unwrap(); assert_eq!((w.state, w.read_seqs, w.stock_verdict), (state, seqs, verdict)); }
        for (state, seqs, write, verdict) in [("possible", vec![1, 1], true, Some("not-stock")), ("unprovable", vec![1, 1], true, None), ("possible", vec![9], true, None), ("unprovable", vec![9], true, None), ("possible", vec![0], true, None), ("unprovable", vec![0], true, None), ("possible", vec![max + 1], true, None), ("unprovable", vec![max + 1], true, None), ("possible", vec![], true, None), ("unprovable", vec![], true, Some("not-stock")), ("possible", vec![1], false, None), ("unprovable", vec![1], false, None), ("other", vec![1], true, None), ("possible", vec![1], true, Some("other"))] { assert!(PartialResetWarning::new(state, "r", seqs.clone(), write, verdict, Some(&reads)).is_err(), "{state} {seqs:?} {write} {verdict:?}"); }
        let invalid: [(u64, Option<&'static str>, Option<&str>); 7] = [(1, Some("stock"), Some("r")), (1, Some("not-stock"), None), (1, Some("unprovable"), Some("")), (1, None, Some("r")), (1, Some("other"), None), (0, None, None), (max + 1, None, None)];
        for (seq, verdict, reason) in invalid { assert!(StateRead::new(seq, stock_state(), verdict, reason.map(str::to_owned)).is_err(), "{seq} {verdict:?}"); }
        for (verdict, reason) in [(None, None), (Some("stock"), None), (Some("not-stock"), Some("differs")), (Some("unprovable"), Some("unknown"))] { let read = StateRead::new(1, stock_state(), verdict, reason.map(str::to_owned)).unwrap(); assert_eq!((read.seq, read.verdict, read.reason.as_deref()), (1, verdict, reason)); }
        let mut evidence = fixture_evidence(); let before = evidence.to_json(false); assert!(evidence.merge_log(RecoveryEvidenceLog::starting_at(2).unwrap()).is_err()); assert_eq!(evidence.to_json(false), before);
        let mut invalid = fixture_evidence(); invalid.reads = Some(reads.clone()); invalid.partial_reset_warning = PartialResetWarning::new("possible", "r", vec![1, 1], true, Some("not-stock"), Some(&reads)).ok();
        assert!(invalid.partial_reset_warning.is_none() && invalid.to_json(false).get("partialResetWarning").is_none());
    }
    #[test]
    fn n1_2_sequence_exhaustion_fails_closed_before_final_read_without_panic() {
        let max = MAX_RECOVERY_EVIDENCE_SEQ; let target = fixture_target(); let mut direct = fixture_evidence(); direct.reads = Some(vec![ok_read(max)]); let before = direct.to_json(false);
        let hardware = FakeHardware::new(stock_state()); let raw = hardware.read_state(&target).unwrap(); assert_eq!(direct.final_read(&target, Ok(raw.clone())), Some(raw.clone())); assert_eq!(hardware.read_calls.load(Ordering::SeqCst), 1);
        assert_eq!(direct.reads.as_ref().unwrap().len(), 1); assert!(direct.state_reads.is_none() && direct.final_read.is_none()); assert_eq!(direct.to_json(false), before);
        let mut evidence = fixture_evidence(); evidence.reads = Some(vec![ok_read(max - 1)]); let mut log = RecoveryEvidenceLog::starting_at(max).unwrap();
        assert_eq!(prove_stock_logged(&FakeHardware::new(stock_state()), &target, &mut log), Ok(StockVerdict::Stock)); assert_eq!(log.next_seq(), max + 1);
        evidence.merge_log(log).unwrap(); let reads_before = evidence.reads.clone(); let states_before = evidence.state_reads.clone();
        let hardware = FakeHardware::new(stock_state()); let raw = hardware.read_state(&target).unwrap(); assert_eq!(evidence.final_read(&target, Ok(raw.clone())), Some(raw.clone())); assert_eq!(hardware.read_calls.load(Ordering::SeqCst), 1);
        assert_eq!((evidence.reads.clone(), evidence.state_reads.clone(), evidence.final_read.clone()), (reads_before.clone(), states_before.clone(), None)); assert_eq!(evidence.witness.as_ref().unwrap().device_key.as_str(), key_a()); let json = evidence.to_json(false); assert!(json.get("readBack").is_none() && json.get("witness").is_some() && json.get("reads").is_some());
        let seqs: Vec<u64> = evidence.reads.as_ref().unwrap().iter().map(|r| r.seq).collect(); assert_eq!(seqs, vec![max - 1, max]); assert!(seqs.iter().all(|seq| *seq <= max)); assert!(evidence.state_reads.as_ref().unwrap().iter().all(|r| r.seq <= max));
        let hardware = FakeHardware::new(stock_state()); hardware.fail_reads(&[(1, "final reply read failed")]); assert_eq!(evidence.final_read(&target, hardware.read_state(&target)), None); assert_eq!(hardware.read_calls.load(Ordering::SeqCst), 1);
        assert_eq!((evidence.reads.clone(), evidence.state_reads.clone(), evidence.final_read.clone()), (reads_before, states_before, None));
        let mut available = fixture_evidence(); available.reads = Some(vec![ok_read(max - 2)]); let mut log = RecoveryEvidenceLog::starting_at(max - 1).unwrap();
        assert_eq!(prove_stock_logged(&FakeHardware::new(stock_state()), &target, &mut log), Ok(StockVerdict::Stock)); assert_eq!(log.next_seq(), max); available.merge_log(log).unwrap();
        let hardware = FakeHardware::new(stock_state()); let raw = hardware.read_state(&target).unwrap(); assert_eq!(available.final_read(&target, Ok(raw.clone())), Some(raw.clone())); assert_eq!(hardware.read_calls.load(Ordering::SeqCst), 1);
        let seqs: Vec<u64> = available.reads.as_ref().unwrap().iter().map(|r| r.seq).collect(); assert_eq!(seqs, vec![max - 2, max - 1, max]); let last_state = available.state_reads.as_ref().unwrap().last().unwrap();
        assert_eq!((last_state.seq, last_state.state.clone()), (max, raw.clone())); assert!(last_state.verdict.is_none() && last_state.reason.is_none()); assert_eq!(available.to_json(true)["readBack"], json!({"proven":true,"finalRead":{"outcome":"ok","state":raw}}));
    }

    fn fixture_target() -> RecoveryTarget { RecoveryTarget::resolve_in(&rows(), &key_a()).unwrap() }
    fn fixture_evidence() -> ReplyEvidence { ReplyEvidence::new(&request(RecoveryKind::Reset, None), &fixture_target()) }
    fn ok_read(seq: u64) -> ReadAttempt { ReadAttempt { seq, source: "state", phase: "final-reply", device_key: key_a(), error: None } }
    fn state_read(seq: u64) -> StateRead { StateRead { seq, state: stock_state(), verdict: None, reason: None } }
}
