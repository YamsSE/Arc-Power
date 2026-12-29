//! Runner leases, liveness challenges and native takeover (VRAM-recovery P3).
//!
//! Why this exists: a tuning runner (the renderer sweep) is the only actor that
//! can mutate the checkpointed tuple, start/cancel its Stability windows, move
//! its run state or clear its recovery evidence. Once the host stops trusting
//! that runner (a WebView2 GPU-process fault it cannot acknowledge, a destroyed
//! renderer, an invalid acknowledgement), every later action it sends must be
//! refused with a typed stale-run error and perform NO side effect.
//!
//! This module owns the host-side bookkeeping for that decision:
//!
//! - a run lease (run id + monotonically increasing generation) that is
//!   issued once per run and atomically revoked for takeover;
//! - a liveness challenge bound to the run and generation. An acknowledgement
//!   proves the runner is ALIVE, never that the window was stable: the existing
//!   failure classifier alone decides whether the run continues;
//! - write admissions so a takeover drains every already-admitted operation to
//!   a KNOWN completion (bounded). A timeout never cancels an unknown hardware
//!   write: the takeover stays blocked and the evidence is retained;
//! - the durable takeover record's phase machine (persisted by
//!   `tuning_checkpoint`) and the per-axis read-back that alone may settle it.
//!
//! IDs are correlation values, never authentication secrets.

use super::tuning_checkpoint::{
    Axis, AxisRead, RawTuple, RestoreAuthority, TuningCheckpoint,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    sync::{Arc, Condvar, Mutex, MutexGuard},
    time::{Duration, Instant},
};

/// The runner must acknowledge a liveness challenge within this bound.
pub const LIVENESS_ACK_DEADLINE_MS: u64 = 2_000;
/// A takeover drains already-admitted writes within this bound before it may
/// restore anything.
pub const TAKEOVER_DRAIN_DEADLINE_MS: u64 = 5_000;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn valid_correlation_id(text: &str, max: usize) -> bool {
    !text.is_empty()
        && text.len() <= max
        && !text.contains('\0')
        && text.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

fn bounded_text(text: &str, max: usize) -> bool {
    !text.is_empty() && text.len() <= max && !text.contains('\0')
}

/// What a runner asked the host to do. Every variant can change run state,
/// recovery evidence or the checkpointed tuple, so every one carries a lease.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunnerAction {
    /// Write a tuning tuple (apply-settings, a profile apply, a journal apply).
    Apply,
    /// Start a relevant Stability window.
    StartWindow,
    /// Cancel a relevant Stability window.
    CancelWindow,
    /// Update the run state (finish, status transitions, revert decision).
    UpdateRunState,
    /// Clear or replace recovery evidence (journal, lease, checkpoint).
    ClearEvidence,
    /// Restore the tuning tuple.
    Restore,
    /// Write or resolve a recovery journal record.
    Journal,
}

impl RunnerAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Apply => "apply", Self::StartWindow => "start-window",
            Self::CancelWindow => "cancel-window", Self::UpdateRunState => "update-run-state",
            Self::ClearEvidence => "clear-evidence", Self::Restore => "restore",
            Self::Journal => "journal",
        }
    }
}

/// The host-issued lease of one runner. `generation` only increases; a
/// revocation bumps it so the old value can never match again.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RunnerLease {
    pub run_id: String,
    pub generation: u64,
}

impl RunnerLease {
    pub fn validate(&self) -> Result<(), String> {
        if !valid_correlation_id(&self.run_id, 128) {
            return Err("the runner lease run id is invalid".into());
        }
        if self.generation == 0 {
            return Err("the runner lease generation is invalid".into());
        }
        Ok(())
    }
}

/// Parse an optional runner-action options object. A present but malformed
/// lease is a stale-run refusal, never the legacy no-lease path.
pub fn runner_action_lease(options: Option<&Value>) -> Result<Option<RunnerLease>, String> {
    let Some(options) = options else { return Ok(None); };
    let invalid = || StaleRunError::new(StaleRunCode::LeaseMissing, "")
        .with_reason("invalid runner lease").to_string();
    let object = options.as_object().ok_or_else(invalid)?;
    let value = object.get("runnerLease").ok_or_else(invalid)?;
    let lease: RunnerLease = serde_json::from_value(value.clone()).map_err(|_| invalid())?;
    lease.validate().map_err(|_| invalid())?;
    Ok(Some(lease))
}

/// Why a runner action was refused. The shape is the typed stale-run error:
/// a fixed code plus the correlation values the caller needs to stop retrying.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StaleRunCode {
    /// No lease was presented, or none exists for that run.
    LeaseMissing,
    /// The presented run id is not the leased run.
    RunMismatch,
    /// The presented generation is not the current one.
    GenerationMismatch,
    /// The generation was revoked for takeover.
    Revoked,
    /// A takeover owns the run; no runner action may proceed.
    TakeoverInProgress,
}

impl StaleRunCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::LeaseMissing => "lease-missing", Self::RunMismatch => "run-mismatch",
            Self::GenerationMismatch => "generation-mismatch", Self::Revoked => "revoked",
            Self::TakeoverInProgress => "takeover-in-progress",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StaleRunError {
    pub code: StaleRunCode,
    pub run_id: String,
    #[serde(default)] pub expected_generation: Option<u64>,
    #[serde(default)] pub presented_generation: Option<u64>,
    #[serde(default)] pub reason: Option<String>,
}

impl StaleRunError {
    pub fn new(code: StaleRunCode, run_id: impl Into<String>) -> Self {
        Self { code, run_id: run_id.into(), expected_generation: None,
            presented_generation: None, reason: None }
    }
    pub fn with_generations(mut self, expected: u64, presented: u64) -> Self {
        self.expected_generation = Some(expected);
        self.presented_generation = Some(presented);
        self
    }
    pub fn with_reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }
    pub fn to_json(&self) -> Value { serde_json::to_value(self).unwrap_or(Value::Null) }
}

impl std::fmt::Display for StaleRunError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "stale-run:{} runId={}", self.code.as_str(),
            if self.run_id.is_empty() { "unknown" } else { self.run_id.as_str() })?;
        if let (Some(expected), Some(presented)) = (self.expected_generation, self.presented_generation) {
            write!(formatter, " expectedGeneration={expected} presentedGeneration={presented}")?;
        }
        if let Some(reason) = &self.reason { write!(formatter, " reason={reason}")?; }
        Ok(())
    }
}

impl std::error::Error for StaleRunError {}

/// A refusal that is not a lease verdict: a competing takeover, an illegal
/// phase transition or a recovery target that does not exist.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TakeoverRefusal {
    /// Another takeover already owns the drain.
    RecoveryBusy,
    /// A drain was requested but admission is not open for it.
    DrainInProgress,
    /// The requested phase transition is not legal from the current phase.
    InvalidTransition { from: TakeoverPhase, to: TakeoverPhase },
    /// No checkpoint and no complete pre-sweep baseline: retain evidence,
    /// block tuning.
    NoRecoveryTarget(String),
    /// The record does not belong to this run/generation.
    RecordMismatch,
    /// A restore report that is not verified cannot settle the record.
    UnverifiedRestore,
}

impl TakeoverRefusal {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::RecoveryBusy => "recovery-busy", Self::DrainInProgress => "drain-in-progress",
            Self::InvalidTransition { .. } => "invalid-transition",
            Self::NoRecoveryTarget(_) => "no-recovery-target",
            Self::RecordMismatch => "record-mismatch",
            Self::UnverifiedRestore => "unverified-restore",
        }
    }
    pub fn message(&self) -> String {
        match self {
            Self::NoRecoveryTarget(reason) => format!("no recovery target: {reason}"),
            other => other.as_str().to_owned(),
        }
    }
}

impl std::fmt::Display for TakeoverRefusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

/// One revocation decision. `revoked_generation` is the generation a late
/// action would have to present - and cannot, because it was never issued.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Revocation {
    pub run_id: String,
    pub previous_generation: u64,
    pub revoked_generation: u64,
    pub reason: String,
    pub at_ms: u64,
}

#[derive(Clone, Default)]
struct RunLeaseState {
    generation: u64,
    revocation: Option<Revocation>,
    takeover_id: Option<String>,
}

#[derive(Default)]
struct LeaseBook {
    runs: BTreeMap<String, RunLeaseState>,
}

/// The process-wide runner lease book. Shared by the bridge admission and the
/// takeover worker; the lock is held only for one map operation.
#[derive(Clone, Default)]
pub struct RunnerLeases {
    inner: Arc<Mutex<LeaseBook>>,
    coordinator: Arc<Mutex<()>>,
}

impl RunnerLeases {
    pub fn new() -> Self { Self::default() }

    /// Serialize a runner state/evidence mutation with lease revocation.
    /// Callers validate inside the closure and keep the guard until the
    /// mutation finishes, so takeover cannot revoke between check and effect.
    pub fn with_action<T>(&self, action: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
        let _guard = lock(&self.coordinator);
        action()
    }

    /// Issue (or return) the run's lease. A revoked run is never re-leased:
    /// that is what stops a reloaded renderer from inheriting ownership.
    pub fn issue(&self, run_id: &str) -> Result<RunnerLease, StaleRunError> {
        if !valid_correlation_id(run_id, 128) {
            return Err(StaleRunError::new(StaleRunCode::LeaseMissing, run_id)
                .with_reason("the run id is invalid"));
        }
        let mut book = lock(&self.inner);
        match book.runs.get(run_id) {
            Some(state) if state.revocation.is_some() => Err(StaleRunError::new(
                StaleRunCode::Revoked, run_id,
            ).with_generations(state.generation, state.generation)),
            Some(state) => Ok(RunnerLease { run_id: run_id.to_owned(), generation: state.generation }),
            None => {
                book.runs.insert(run_id.to_owned(), RunLeaseState { generation: 1, ..Default::default() });
                Ok(RunnerLease { run_id: run_id.to_owned(), generation: 1 })
            }
        }
    }

    /// The current lease, or `None` when the run was never leased or retired.
    pub fn current(&self, run_id: &str) -> Option<RunnerLease> {
        let book = lock(&self.inner);
        book.runs.get(run_id).filter(|state| state.revocation.is_none())
            .map(|state| RunnerLease { run_id: run_id.to_owned(), generation: state.generation })
    }

    /// Dispatch admission. The same call is made again under the write
    /// coordinator immediately before a hardware call, so a revocation that
    /// lands in between is observed by the second check.
    pub fn validate(&self, presented: Option<&RunnerLease>) -> Result<RunnerLease, StaleRunError> {
        let Some(presented) = presented else {
            return Err(StaleRunError::new(StaleRunCode::LeaseMissing, ""));
        };
        presented.validate().map_err(|reason|
            StaleRunError::new(StaleRunCode::LeaseMissing, &presented.run_id).with_reason(reason))?;
        let book = lock(&self.inner);
        let Some(state) = book.runs.get(&presented.run_id) else {
            return Err(StaleRunError::new(StaleRunCode::LeaseMissing, &presented.run_id));
        };
        if let Some(revocation) = &state.revocation {
            return Err(StaleRunError::new(StaleRunCode::Revoked, &presented.run_id)
                .with_generations(revocation.revoked_generation, presented.generation)
                .with_reason(revocation.reason.clone()));
        }
        if let Some(takeover_id) = &state.takeover_id {
            return Err(StaleRunError::new(StaleRunCode::TakeoverInProgress, &presented.run_id)
                .with_generations(state.generation, presented.generation)
                .with_reason(format!("takeover {takeover_id} owns the run")));
        }
        if state.generation != presented.generation {
            return Err(StaleRunError::new(StaleRunCode::GenerationMismatch, &presented.run_id)
                .with_generations(state.generation, presented.generation));
        }
        Ok(presented.clone())
    }

    /// Transitional admission for actions that name a Stability run.
    ///
    /// A run that was never leased keeps the legacy behavior (the older
    /// renderer sends no lease). A revoked or takeover-owned run refuses even
    /// when the caller presents nothing: a reloaded renderer must never
    /// inherit work it did not own. A presented lease is always validated.
    pub fn validate_active(&self, run_id: &str, presented: Option<&RunnerLease>)
        -> Result<Option<RunnerLease>, StaleRunError> {
        let (revocation, takeover_id, generation) = {
            let book = lock(&self.inner);
            match book.runs.get(run_id) {
                Some(state) => (state.revocation.clone(), state.takeover_id.clone(), state.generation),
                None => return Ok(presented.cloned()),
            }
        };
        if let Some(revocation) = revocation {
            return Err(StaleRunError::new(StaleRunCode::Revoked, run_id)
                .with_generations(revocation.revoked_generation,
                    presented.map(|lease| lease.generation).unwrap_or(0))
                .with_reason(revocation.reason));
        }
        if let Some(takeover_id) = takeover_id {
            return Err(StaleRunError::new(StaleRunCode::TakeoverInProgress, run_id)
                .with_generations(generation,
                    presented.map(|lease| lease.generation).unwrap_or(0))
                .with_reason(format!("takeover {takeover_id} owns the run")));
        }
        match presented {
            None => Ok(None),
            Some(lease) => self.validate(Some(lease)).map(Some),
        }
    }

    /// Atomically revoke the run's generation. Every later action - with the
    /// old lease, a forged higher one, or none - is refused. Idempotent: a
    /// second revoke returns the recorded decision instead of bumping again.
    pub fn revoke(&self, run_id: &str, reason: &str, at_ms: u64)
        -> Result<Revocation, StaleRunError> {
        let _coordinator = lock(&self.coordinator);
        self.revoke_locked(run_id, reason, at_ms)
    }

    /// Revoke the active window and its durable sweep without allowing an
    /// evidence clear between the two decisions. A missing primary lease
    /// leaves the second run untouched.
    pub fn revoke_pair(&self, primary: &str, durable: Option<&str>, reason: &str, at_ms: u64)
        -> (Result<Revocation, StaleRunError>, Option<Result<Revocation, StaleRunError>>) {
        let _coordinator = lock(&self.coordinator);
        let first = self.revoke_locked(primary, reason, at_ms);
        let second = if first.is_ok() {
            durable.filter(|id| *id != primary).map(|id| self.revoke_locked(id, reason, at_ms))
        } else { None };
        (first, second)
    }

    fn revoke_locked(&self, run_id: &str, reason: &str, at_ms: u64)
        -> Result<Revocation, StaleRunError> {
        let mut book = lock(&self.inner);
        let Some(state) = book.runs.get_mut(run_id) else {
            return Err(StaleRunError::new(StaleRunCode::LeaseMissing, run_id));
        };
        if let Some(revocation) = &state.revocation { return Ok(revocation.clone()); }
        let previous_generation = state.generation;
        state.generation = previous_generation.saturating_add(1);
        let revocation = Revocation {
            run_id: run_id.to_owned(),
            previous_generation,
            revoked_generation: state.generation,
            reason: reason.to_owned(),
            at_ms,
        };
        state.revocation = Some(revocation.clone());
        Ok(revocation)
    }

    /// Bind the durable takeover record to the revoked run.
    pub fn mark_takeover(&self, run_id: &str, takeover_id: &str) -> Result<(), TakeoverRefusal> {
        let mut book = lock(&self.inner);
        let Some(state) = book.runs.get_mut(run_id) else {
            return Err(TakeoverRefusal::RecordMismatch);
        };
        if state.revocation.is_none() { return Err(TakeoverRefusal::RecordMismatch); }
        state.takeover_id = Some(takeover_id.to_owned());
        Ok(())
    }

    /// Clear the takeover binding only after the durable record was settled.
    pub fn clear_takeover(&self, run_id: &str, takeover_id: &str) -> bool {
        let mut book = lock(&self.inner);
        let Some(state) = book.runs.get_mut(run_id) else { return false; };
        if state.takeover_id.as_deref() != Some(takeover_id) { return false; }
        state.takeover_id = None;
        true
    }

    /// Forget the run once it is fully settled. Refused while a takeover is
    /// still bound: retiring it early would let a fresh lease be issued under
    /// the same run id while the takeover is unresolved.
    pub fn retire(&self, run_id: &str) -> bool {
        let mut book = lock(&self.inner);
        if book.runs.get(run_id).is_some_and(|state| state.takeover_id.is_some()) { return false; }
        book.runs.remove(run_id).is_some()
    }

    pub fn revocation(&self, run_id: &str) -> Option<Revocation> {
        lock(&self.inner).runs.get(run_id).and_then(|state| state.revocation.clone())
    }
}

#[derive(Debug, Default)]
struct AdmissionState { admitted: u64, draining: bool }

/// Tracks operations admitted before a takeover so the takeover can drain them
/// to a KNOWN completion. A guard is dropped only when its operation is really
/// done; a timed-out wait leaves the count intact and blocks the takeover.
#[derive(Clone, Debug)]
pub struct WriteAdmissions {
    inner: Arc<(Mutex<AdmissionState>, Condvar)>,
}

impl Default for WriteAdmissions {
    fn default() -> Self { Self::new() }
}

/// One admitted operation. Dropping it is the completion signal.
#[derive(Debug)]
pub struct WriteAdmission {
    owner: WriteAdmissions,
    completed: bool,
}

impl WriteAdmission {
    /// Mark the operation complete exactly once.
    pub fn complete(mut self) { self.finish(); }
    fn finish(&mut self) {
        if self.completed { return; }
        self.completed = true;
        let (state, changed) = &*self.owner.inner;
        let mut state = lock(state);
        state.admitted = state.admitted.saturating_sub(1);
        changed.notify_all();
    }
}

impl Drop for WriteAdmission {
    fn drop(&mut self) { self.finish(); }
}

/// The result of one bounded drain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DrainOutcome {
    /// Every admitted operation completed. A restore may proceed.
    Drained,
    /// Operations are still admitted: their hardware completion is UNKNOWN,
    /// so no restore may be issued and the takeover stays blocked.
    TimedOut { outstanding: u64 },
}

impl DrainOutcome {
    pub fn drained(self) -> bool { self == Self::Drained }
}

impl WriteAdmissions {
    pub fn new() -> Self { Self { inner: Arc::new((Mutex::new(AdmissionState::default()), Condvar::new())) } }

    /// Admit one operation, or refuse because a takeover is draining.
    pub fn admit(&self) -> Result<WriteAdmission, TakeoverRefusal> {
        let (state, _) = &*self.inner;
        let mut state = lock(state);
        if state.draining { return Err(TakeoverRefusal::DrainInProgress); }
        state.admitted = state.admitted.saturating_add(1);
        Ok(WriteAdmission { owner: self.clone(), completed: false })
    }

    /// Close admission. False when a drain is already open (the caller then
    /// joins that drain instead of starting a second one).
    pub fn begin_drain(&self) -> bool {
        let (state, _) = &*self.inner;
        let mut state = lock(state);
        if state.draining { return false; }
        state.draining = true;
        true
    }

    /// Re-open admission after a failed/abandoned takeover. Refused while any
    /// operation is still admitted: an unknown write keeps the block.
    pub fn cancel_drain(&self) -> Result<(), TakeoverRefusal> {
        let (state, _) = &*self.inner;
        let mut state = lock(state);
        if state.admitted > 0 { return Err(TakeoverRefusal::RecoveryBusy); }
        state.draining = false;
        Ok(())
    }

    /// Wait (bounded) for every admitted operation to complete.
    pub fn wait(&self, timeout: Duration) -> DrainOutcome {
        let (state, changed) = &*self.inner;
        let mut state = lock(state);
        let deadline = Instant::now() + timeout;
        loop {
            if state.admitted == 0 { return DrainOutcome::Drained; }
            let now = Instant::now();
            if now >= deadline { return DrainOutcome::TimedOut { outstanding: state.admitted }; }
            let waited = changed.wait_timeout(state, deadline - now)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state = waited.0;
        }
    }

    pub fn admitted(&self) -> u64 { lock(&self.inner.0).admitted }
    pub fn draining(&self) -> bool { lock(&self.inner.0).draining }
}

/// A run/generation-bound liveness challenge. It proves the runner process can
/// still answer; it says nothing about whether the Stability window was clean.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LivenessChallenge {
    pub challenge_id: String,
    pub run_id: String,
    pub generation: u64,
    pub issued_at_ms: u64,
    pub deadline_ms: u64,
}

impl LivenessChallenge {
    pub fn validate(&self) -> Result<(), String> {
        if !valid_correlation_id(&self.challenge_id, 160) {
            return Err("the liveness challenge id is invalid".into());
        }
        if !valid_correlation_id(&self.run_id, 128) || self.generation == 0 {
            return Err("the liveness challenge binding is invalid".into());
        }
        if self.deadline_ms == 0 { return Err("the liveness challenge deadline is invalid".into()); }
        Ok(())
    }
    pub fn expires_at_ms(&self) -> u64 { self.issued_at_ms.saturating_add(self.deadline_ms) }
}

/// The runner's answer. It carries the exact challenge it saw plus the run
/// binding, so a reloaded renderer cannot answer for a run it does not own.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LivenessAck {
    pub challenge_id: String,
    pub run_id: String,
    pub generation: u64,
}

impl LivenessAck {
    pub fn parse(value: &Value) -> Result<Self, String> {
        serde_json::from_value(value.clone()).map_err(|error| format!("invalid liveness ack: {error}"))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AckRejection {
    UnknownChallenge,
    WrongRun,
    WrongGeneration,
    Expired,
    AlreadySettled,
}

impl AckRejection {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::UnknownChallenge => "unknown-challenge", Self::WrongRun => "wrong-run",
            Self::WrongGeneration => "wrong-generation", Self::Expired => "expired",
            Self::AlreadySettled => "already-settled",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AckVerdict { Accepted, Rejected(AckRejection) }

impl AckVerdict {
    pub fn accepted(&self) -> bool { *self == Self::Accepted }
    pub fn to_json(&self) -> Value {
        match self {
            Self::Accepted => json!({"accepted": true}),
            Self::Rejected(reason) => json!({"accepted": false, "reason": reason.as_str()}),
        }
    }
}

/// How one challenge ended. A settlement is final: a late ack can never
/// reauthorize the runner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LivenessSettlement {
    pub challenge_id: String,
    pub verdict: &'static str,
    pub at_ms: u64,
}

impl LivenessSettlement {
    pub fn acknowledged(&self) -> bool { self.verdict == "acknowledged" }
}

#[derive(Default)]
struct LivenessState {
    pending: Option<LivenessChallenge>,
    settlement: Option<LivenessSettlement>,
}

/// One challenge at a time per run. The gate is shared by the fault path (which
/// issues and expires) and the bridge (which acknowledges).
#[derive(Clone, Default)]
pub struct LivenessGate {
    inner: Arc<(Mutex<LivenessState>, Condvar)>,
}

impl LivenessGate {
    pub fn new() -> Self { Self::default() }

    /// Issue a challenge unless one is already pending. A settled challenge is
    /// replaced only by an explicit new issue.
    pub fn issue(&self, run_id: &str, generation: u64, now_ms: u64, sequence: u64)
        -> Option<LivenessChallenge> {
        let (state, _) = &*self.inner;
        let mut state = lock(state);
        if state.pending.is_some() { return None; }
        let challenge = LivenessChallenge {
            challenge_id: format!("live-{run_id}-{generation}-{sequence}"),
            run_id: run_id.to_owned(),
            generation,
            issued_at_ms: now_ms,
            deadline_ms: LIVENESS_ACK_DEADLINE_MS,
        };
        challenge.validate().ok()?;
        state.settlement = None;
        state.pending = Some(challenge.clone());
        Some(challenge)
    }

    /// Validate one acknowledgement against the pending challenge. A late ack
    /// settles the challenge as expired and is rejected: it cannot revive it.
    pub fn acknowledge(&self, ack: &LivenessAck, now_ms: u64) -> AckVerdict {
        let (state, changed) = &*self.inner;
        let mut state = lock(state);
        let Some(challenge) = state.pending.clone() else {
            return AckVerdict::Rejected(if state.settlement.is_some() {
                AckRejection::AlreadySettled
            } else { AckRejection::UnknownChallenge });
        };
        if ack.challenge_id != challenge.challenge_id {
            return AckVerdict::Rejected(AckRejection::UnknownChallenge);
        }
        if ack.run_id != challenge.run_id {
            return AckVerdict::Rejected(AckRejection::WrongRun);
        }
        if ack.generation != challenge.generation {
            return AckVerdict::Rejected(AckRejection::WrongGeneration);
        }
        if now_ms > challenge.expires_at_ms() {
            state.pending = None;
            state.settlement = Some(LivenessSettlement {
                challenge_id: challenge.challenge_id, verdict: "expired", at_ms: now_ms });
            changed.notify_all();
            return AckVerdict::Rejected(AckRejection::Expired);
        }
        state.pending = None;
        state.settlement = Some(LivenessSettlement {
            challenge_id: challenge.challenge_id, verdict: "acknowledged", at_ms: now_ms });
        changed.notify_all();
        AckVerdict::Accepted
    }

    /// Expire the pending challenge at its deadline. False when it was already
    /// settled (an ack won the race).
    pub fn expire(&self, challenge_id: &str, now_ms: u64) -> bool {
        let (state, changed) = &*self.inner;
        let mut state = lock(state);
        let Some(challenge) = state.pending.as_ref() else { return false; };
        if challenge.challenge_id != challenge_id { return false; }
        state.pending = None;
        state.settlement = Some(LivenessSettlement {
            challenge_id: challenge_id.to_owned(), verdict: "expired", at_ms: now_ms });
        changed.notify_all();
        true
    }

    /// Revoke the pending challenge (takeover won even before its deadline).
    pub fn revoke(&self, challenge_id: &str, now_ms: u64) -> bool {
        let (state, changed) = &*self.inner;
        let mut state = lock(state);
        let Some(challenge) = state.pending.as_ref() else { return false; };
        if challenge.challenge_id != challenge_id { return false; }
        state.pending = None;
        state.settlement = Some(LivenessSettlement {
            challenge_id: challenge_id.to_owned(), verdict: "revoked", at_ms: now_ms });
        changed.notify_all();
        true
    }

    pub fn pending(&self) -> Option<LivenessChallenge> { lock(&self.inner.0).pending.clone() }
    pub fn settlement(&self) -> Option<LivenessSettlement> { lock(&self.inner.0).settlement.clone() }

    /// Block until the pending challenge settles or the bound elapses. Returns
    /// the settlement; `None` means it is still pending.
    pub fn wait_for_settlement(&self, timeout: Duration) -> Option<LivenessSettlement> {
        let (state, changed) = &*self.inner;
        let mut state = lock(state);
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(settlement) = &state.settlement { return Some(settlement.clone()); }
            if state.pending.is_none() { return None; }
            let now = Instant::now();
            if now >= deadline { return None; }
            let waited = changed.wait_timeout(state, deadline - now)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state = waited.0;
        }
    }
}

/// Why the host stopped trusting the runner.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TakeoverReason {
    LivenessTimeout,
    RendererDestroyed,
    InvalidAcknowledgement,
    BrowserExit,
    Shutdown,
}

impl TakeoverReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::LivenessTimeout => "liveness-timeout",
            Self::RendererDestroyed => "renderer-destroyed",
            Self::InvalidAcknowledgement => "invalid-acknowledgement",
            Self::BrowserExit => "browser-exit",
            Self::Shutdown => "shutdown",
        }
    }
}

/// The durable phase of one takeover. Only `Restored` (with a verified
/// recovery report) may clear recovery state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TakeoverPhase {
    /// Intent recorded durably, before any gate was taken.
    Intent,
    /// The recovery admission or write gates could not be taken.
    Blocked,
    /// Admission taken; draining already-admitted operations.
    Draining,
    /// Drain deadline hit with operations outstanding: completion unknown.
    DrainTimeout,
    /// Every admitted operation reached a known completion.
    Drained,
    /// Restore in progress.
    Restoring,
    /// Restore verified axis by axis and durably recorded.
    Restored,
    /// Restore failed or was unprovable; evidence is retained and tuning is
    /// blocked until a later recovery settles it.
    Failed,
}

impl TakeoverPhase {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Intent => "intent", Self::Blocked => "blocked", Self::Draining => "draining",
            Self::DrainTimeout => "drain-timeout", Self::Drained => "drained",
            Self::Restoring => "restoring", Self::Restored => "restored", Self::Failed => "failed",
        }
    }
    /// Whether this phase still forbids new tuning.
    pub fn blocks_tuning(self) -> bool { self != Self::Restored }
    /// Whether recovery state may be cleared.
    pub fn may_clear(self) -> bool { self == Self::Restored }
    fn may_transition_to(self, next: Self) -> bool {
        use TakeoverPhase::*;
        match (self, next) {
            (Intent, Blocked | Draining | Failed) => true,
            (Blocked, Draining | Failed) => true,
            (Draining, DrainTimeout | Drained | Failed) => true,
            // A write that was unknown at the deadline may complete later;
            // only then may a resumed attempt drain.
            (DrainTimeout, Drained | Failed) => true,
            (Drained, Restoring | Failed) => true,
            (Restoring, Restored | Failed) => true,
            _ => false,
        }
    }
}

/// The bounded drain result recorded in the takeover.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DrainReport {
    pub drained: bool,
    pub waited_ms: u64,
    pub outstanding_at_deadline: u64,
}

/// The restore evidence recorded in the takeover. A verified report is the
/// ONLY way the record may reach `Restored`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TakeoverRecoveryReport {
    /// `checkpoint` or `pre-sweep-baseline`; never "defaults".
    pub authority: String,
    pub target_axes: std::collections::BTreeSet<Axis>,
    pub verified: bool,
    #[serde(default)] pub mismatched_axes: Vec<Axis>,
    #[serde(default)] pub error: Option<String>,
    pub settled_at_ms: u64,
}

impl TakeoverRecoveryReport {
    fn validate(&self) -> Result<(), String> {
        if self.authority != "checkpoint" && self.authority != "pre-sweep-baseline" {
            return Err("the takeover restore authority is invalid".into());
        }
        if self.target_axes.is_empty() { return Err("the takeover restore has no axes".into()); }
        if self.verified && !self.mismatched_axes.is_empty() {
            return Err("a verified restore cannot have mismatched axes".into());
        }
        if let Some(error) = &self.error {
            if !bounded_text(error, 512) { return Err("the takeover restore error is invalid".into()); }
        }
        Ok(())
    }
}

/// The durable takeover record. It is persisted in the checkpoint document
/// BEFORE any gate is taken, so a crash mid-takeover is visible on the next
/// start instead of looking like a clean run.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TakeoverRecord {
    pub takeover_id: String,
    pub run_id: String,
    pub generation: u64,
    pub reason: TakeoverReason,
    pub requested_at_ms: u64,
    pub phase: TakeoverPhase,
    #[serde(default)] pub drain: Option<DrainReport>,
    #[serde(default)] pub recovery: Option<TakeoverRecoveryReport>,
}

impl TakeoverRecord {
    pub fn new(takeover_id: &str, run_id: &str, generation: u64, reason: TakeoverReason,
        at_ms: u64) -> Result<Self, TakeoverRefusal> {
        let record = Self {
            takeover_id: takeover_id.to_owned(), run_id: run_id.to_owned(), generation,
            reason, requested_at_ms: at_ms, phase: TakeoverPhase::Intent,
            drain: None, recovery: None,
        };
        record.validate().map_err(|_| TakeoverRefusal::RecordMismatch)?;
        Ok(record)
    }

    pub fn validate(&self) -> Result<(), String> {
        if !valid_correlation_id(&self.takeover_id, 160) { return Err("the takeover id is invalid".into()); }
        if !valid_correlation_id(&self.run_id, 128) { return Err("the takeover run id is invalid".into()); }
        if self.generation == 0 { return Err("the takeover generation is invalid".into()); }
        match &self.drain {
            Some(report) => {
                if report.drained && report.outstanding_at_deadline != 0 {
                    return Err("a drained takeover cannot report outstanding writes".into());
                }
                if !report.drained && self.phase != TakeoverPhase::DrainTimeout
                    && self.phase != TakeoverPhase::Failed {
                    return Err("a timed-out drain must stay in the drain-timeout phase".into());
                }
            }
            None => {
                if matches!(self.phase, TakeoverPhase::Drained | TakeoverPhase::Restoring
                    | TakeoverPhase::Restored) {
                    return Err("a takeover without a drain cannot claim a restore".into());
                }
            }
        }
        if let Some(recovery) = &self.recovery {
            recovery.validate()?;
            if recovery.verified != (self.phase == TakeoverPhase::Restored) {
                return Err("only a verified restore reaches the restored phase".into());
            }
        } else if self.phase == TakeoverPhase::Restored {
            return Err("a restored takeover must carry its recovery evidence".into());
        }
        Ok(())
    }

    /// New tuning is forbidden while any unresolved takeover exists.
    pub fn blocks_tuning(&self) -> bool { self.phase.blocks_tuning() }

    /// Whether the durable record may be cleared: only a verified restore.
    pub fn may_clear(&self) -> bool {
        self.phase.may_clear()
            && self.recovery.as_ref().is_some_and(|recovery| recovery.verified)
    }

    fn advance(&mut self, next: TakeoverPhase) -> Result<(), TakeoverRefusal> {
        if !self.phase.may_transition_to(next) {
            return Err(TakeoverRefusal::InvalidTransition { from: self.phase, to: next });
        }
        self.phase = next;
        Ok(())
    }

    /// Record the bounded drain. A timeout keeps the record blocked.
    pub fn record_drain(&mut self, report: DrainReport) -> Result<(), TakeoverRefusal> {
        if matches!(self.phase, TakeoverPhase::Intent | TakeoverPhase::Blocked) {
            self.advance(TakeoverPhase::Draining)?;
        }
        self.advance(if report.drained { TakeoverPhase::Drained } else { TakeoverPhase::DrainTimeout })?;
        self.drain = Some(report);
        Ok(())
    }

    /// Record a restore attempt. An unverified attempt is retained as a
    /// `Failed` record (visible, blocking); it is never silently dropped and
    /// never clears the recovery state.
    pub fn record_recovery(&mut self, report: TakeoverRecoveryReport)
        -> Result<(), TakeoverRefusal> {
        report.validate().map_err(|_| TakeoverRefusal::UnverifiedRestore)?;
        if self.phase == TakeoverPhase::Drained {
            self.advance(TakeoverPhase::Restoring)?;
        }
        if !report.verified {
            self.phase = TakeoverPhase::Failed;
            self.recovery = Some(report);
            return Ok(());
        }
        self.advance(TakeoverPhase::Restored)?;
        self.recovery = Some(report);
        Ok(())
    }
}

/// What a recovery will write.
#[derive(Clone, Debug, PartialEq)]
pub enum RecoverySelection {
    Checkpoint(Box<TuningCheckpoint>),
    PreSweepBaseline(RawTuple),
}

impl RecoverySelection {
    pub fn tuple(&self) -> &RawTuple {
        match self {
            Self::Checkpoint(checkpoint) => &checkpoint.tuple,
            Self::PreSweepBaseline(tuple) => tuple,
        }
    }
    /// The recorded authority name. Never "defaults": a driver-default reset is
    /// a separate, explicitly verified operation.
    pub fn authority(&self) -> &'static str {
        match self {
            Self::Checkpoint(_) => "checkpoint",
            Self::PreSweepBaseline(_) => "pre-sweep-baseline",
        }
    }
}

/// Apply the checkpoint store's pure decision. Only an eligible checkpoint or
/// a COMPLETE baseline may be restored; an incomplete/unreadable baseline is a
/// refusal that keeps the evidence and blocks tuning.
pub fn select_recovery_target(authority: RestoreAuthority)
    -> Result<RecoverySelection, TakeoverRefusal> {
    match authority {
        RestoreAuthority::Checkpoint { checkpoint, .. } => Ok(RecoverySelection::Checkpoint(checkpoint)),
        RestoreAuthority::BaselineOnly { tuple: Some(tuple), .. } => Ok(RecoverySelection::PreSweepBaseline(tuple)),
        RestoreAuthority::BaselineOnly { tuple: None, reason } => Err(TakeoverRefusal::NoRecoveryTarget(reason)),
    }
}

/// The hardware seam for a takeover restore. Reads are independent of the
/// write: a successful setter reply proves nothing.
pub trait TupleIo {
    /// Write exactly the target axes.
    fn write_tuple(&mut self, tuple: &RawTuple) -> Result<(), String>;
    /// Re-read ONE axis from the device, bound to the expected physical
    /// identity by the implementation.
    fn read_axis(&mut self, axis: Axis) -> Result<AxisRead, String>;
}

/// The outcome of one restore. Only `verified` may settle a takeover.
#[derive(Clone, Debug, PartialEq)]
pub struct RestoreVerification {
    pub verified: bool,
    pub checked_axes: std::collections::BTreeSet<Axis>,
    pub mismatched_axes: Vec<Axis>,
    pub read_back: RawTuple,
    pub error: Option<String>,
}

impl RestoreVerification {
    /// A restore that could not even run (gate acquisition failure). Nothing
    /// was proven, so the takeover evidence is kept.
    pub fn unverified(error: impl Into<String>) -> Self {
        Self {
            verified: false, checked_axes: Default::default(), mismatched_axes: Vec::new(),
            read_back: RawTuple::default(), error: Some(error.into()),
        }
    }
}

fn axis_matches(axis: Axis, expected: &RawTuple, observed: &AxisRead) -> bool {
    if observed.axis != axis { return false; }
    match axis {
        Axis::Vf => match (expected.vf_curve.as_deref(), observed.curve.as_deref()) {
            (Some(expected), Some(observed)) => expected.len() == observed.len()
                && expected.iter().zip(observed).all(|(left, right)|
                    left.freq_mhz == right.freq_mhz && (left.voltage_v - right.voltage_v).abs() <= 1e-6),
            (None, None) => true,
            _ => false,
        },
        other => match (expected.scalar(other), observed.value) {
            (Some(expected), Some(observed)) => expected.is_finite() && observed.is_finite()
                && (expected - observed).abs() <= 1e-6,
            _ => false,
        },
    }
}

/// Write the target, then verify EVERY axis by an independent read. A read
/// failure, a mismatched axis or a failed write leaves `verified` false with
/// the evidence retained; nothing here can be interpreted as success.
pub fn restore_and_verify(io: &mut dyn TupleIo, target: &RawTuple) -> RestoreVerification {
    let mut result = RestoreVerification {
        verified: false, checked_axes: Default::default(), mismatched_axes: Vec::new(),
        read_back: RawTuple::default(), error: None,
    };
    if let Err(error) = target.validate() {
        result.error = Some(format!("the recovery target is incomplete: {error}"));
        return result;
    }
    if let Err(error) = io.write_tuple(target) {
        result.error = Some(format!("the recovery write failed: {error}"));
        return result;
    }
    for axis in &target.retained_axes {
        match io.read_axis(*axis) {
            Ok(read) => {
                result.checked_axes.insert(*axis);
                match axis {
                    Axis::Vf => { result.read_back.vf_curve = read.curve.clone(); }
                    other => {
                        let slot = match other {
                            Axis::Power => &mut result.read_back.power_limit_raw,
                            Axis::Core => &mut result.read_back.core_offset_mhz,
                            Axis::Voltage => &mut result.read_back.volt_offset_raw,
                            Axis::Vram => &mut result.read_back.vram_freq_raw,
                            Axis::Vf => unreachable!(),
                        };
                        *slot = read.value;
                    }
                }
                if !axis_matches(*axis, target, &read) { result.mismatched_axes.push(*axis); }
            }
            Err(error) => {
                result.mismatched_axes.push(*axis);
                result.error = Some(format!("the {} axis could not be re-read: {error}", axis.as_str()));
            }
        }
    }
    result.read_back.retained_axes = result.checked_axes.clone();
    result.verified = result.mismatched_axes.is_empty() && result.error.is_none()
        && result.checked_axes == target.retained_axes;
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    fn lease() -> RunnerLease { RunnerLease { run_id: "run-7".into(), generation: 1 } }

    #[test]
    fn takeover_revokes_window_and_durable_run_together() {
        let leases = RunnerLeases::new();
        let window = leases.issue("window-1").unwrap();
        leases.issue("sweep-1").unwrap();
        let (first, second) = leases.revoke_pair("window-1", Some("sweep-1"), "timeout", 5);
        assert!(first.is_ok() && second.unwrap().is_ok());
        assert_eq!(leases.validate(Some(&window)).unwrap_err().code, StaleRunCode::Revoked);
        assert_eq!(leases.validate_active("sweep-1", None).unwrap_err().code, StaleRunCode::Revoked);
        let fresh = RunnerLeases::new();
        fresh.issue("sweep-2").unwrap();
        let (first, second) = fresh.revoke_pair("missing", Some("sweep-2"), "timeout", 5);
        assert!(first.is_err() && second.is_none());
        assert!(fresh.validate_active("sweep-2", None).is_ok());
    }

    fn ack(challenge: &LivenessChallenge) -> LivenessAck {
        LivenessAck { challenge_id: challenge.challenge_id.clone(),
            run_id: challenge.run_id.clone(), generation: challenge.generation }
    }

    fn tuple(axes: &[Axis]) -> RawTuple {
        let mut tuple = RawTuple { retained_axes: axes.iter().copied().collect(), ..Default::default() };
        for axis in axes {
            match axis {
                Axis::Power => tuple.power_limit_raw = Some(115.0),
                Axis::Core => tuple.core_offset_mhz = Some(175.0),
                Axis::Voltage => tuple.volt_offset_raw = Some(-0.05),
                Axis::Vram => tuple.vram_freq_raw = Some(500.0),
                Axis::Vf => tuple.vf_curve = Some(vec![
                    super::super::vf_curve::VfCurvePoint { voltage_v: 0.9, freq_mhz: 2450.0 },
                    super::super::vf_curve::VfCurvePoint { voltage_v: 1.0, freq_mhz: 2700.0 },
                ]),
            }
        }
        tuple
    }

    fn read_of(axis: Axis, tuple: &RawTuple) -> AxisRead {
        if axis == Axis::Vf { AxisRead::curve(tuple.vf_curve.clone()) }
        else { AxisRead::scalar(axis, tuple.scalar(axis)) }
    }

    /// A fake hardware seam: every write is recorded and each axis read is
    /// answered from a script, so an independent read can disagree with the
    /// write exactly like a driver that did not land the value.
    struct ScriptedIo {
        written: Vec<RawTuple>,
        reads: VecDeque<Result<AxisRead, String>>,
        write_failure: Option<String>,
    }

    impl ScriptedIo {
        fn honest(target: &RawTuple) -> Self {
            let reads = target.retained_axes.iter()
                .map(|axis| Ok(read_of(*axis, target))).collect();
            Self { written: Vec::new(), reads, write_failure: None }
        }
    }

    impl TupleIo for ScriptedIo {
        fn write_tuple(&mut self, tuple: &RawTuple) -> Result<(), String> {
            if let Some(error) = &self.write_failure { return Err(error.clone()); }
            self.written.push(tuple.clone());
            Ok(())
        }
        fn read_axis(&mut self, _axis: Axis) -> Result<AxisRead, String> {
            self.reads.pop_front().unwrap_or_else(|| Err("no scripted read".into()))
        }
    }

    fn checkpoint_json() -> TuningCheckpoint {
        serde_json::from_value(json!({
            "checkpointId": "cp-1", "rung": 2,
            "identity": {
                "deviceKey": "pci:0x8086:0x56a0@3:0.0",
                "capabilityFingerprint": "a".repeat(64),
                "unitFingerprint": "b".repeat(64)
            },
            "binding": {"runId": "run-7", "sessionId": "session-1", "sessionEpoch": 9, "writeGeneration": 3},
            "tuple": {"powerLimitRaw": 115.0, "retainedAxes": ["power"]},
            "preSweepDigest": "digest",
            "stability": {
                "windowId": "w-1",
                "identity": {
                    "deviceKey": "pci:0x8086:0x56a0@3:0.0",
                    "capabilityFingerprint": "a".repeat(64),
                    "unitFingerprint": "b".repeat(64)
                },
                "binding": {"runId": "run-7", "sessionId": "session-1", "sessionEpoch": 9, "writeGeneration": 3},
                "source": "host", "runOutcome": "passed", "outcome": "pass",
                "coverage": {
                    "observedAxes": ["power"], "requiredAxes": ["power"],
                    "artifactChecks": 4, "requiredArtifactChecks": 4,
                    "wheaAvailable": true, "workloadEvidence": true, "otherCoverageComplete": true
                },
                "durationMs": 60000, "requiredDurationMs": 60000,
                "startedAtMs": 10, "finishedAtMs": 60010
            },
            "readBefore": {
                "source": "host", "sessionId": "session-1", "sessionEpoch": 9,
                "writeGeneration": 3, "readAtMs": 10, "tupleDigest": "c".repeat(64),
                "axesRead": ["power"]
            },
            "readAfter": {
                "source": "host", "sessionId": "session-1", "sessionEpoch": 9,
                "writeGeneration": 3, "readAtMs": 60011, "tupleDigest": "c".repeat(64),
                "axesRead": ["power"]
            },
            "createdAtMs": 60012
        })).expect("checkpoint fixture")
    }

    #[test]
    fn a_valid_ack_before_revocation_keeps_runner_ownership() {
        let leases = RunnerLeases::new();
        let lease = leases.issue("run-7").unwrap();
        let gate = LivenessGate::new();
        let challenge = gate.issue("run-7", lease.generation, 1000, 1).unwrap();
        assert_eq!(gate.acknowledge(&ack(&challenge), 1500), AckVerdict::Accepted);
        // The ack proves liveness only: the lease is untouched and the run
        // keeps its ownership.
        assert_eq!(leases.validate(Some(&lease)).unwrap(), lease);
        assert!(leases.revocation("run-7").is_none());
        assert!(gate.settlement().unwrap().acknowledged());
    }

    #[test]
    fn a_timeout_or_invalid_ack_revokes_every_later_runner_action() {
        let leases = RunnerLeases::new();
        let lease = leases.issue("run-7").unwrap();
        let gate = LivenessGate::new();
        let challenge = gate.issue("run-7", lease.generation, 1000, 1).unwrap();
        // Wrong generation is an invalid ack, not a weaker one.
        let mut forged = ack(&challenge);
        forged.generation = lease.generation + 1;
        assert_eq!(gate.acknowledge(&forged, 1100), AckVerdict::Rejected(AckRejection::WrongGeneration));
        // A late ack after the 2 s bound is expired and settles the challenge.
        assert_eq!(gate.acknowledge(&ack(&challenge), 3001), AckVerdict::Rejected(AckRejection::Expired));
        let revocation = leases.revoke("run-7", "liveness-timeout", 3002).unwrap();
        assert_eq!(revocation.previous_generation, 1);
        assert_eq!(revocation.revoked_generation, 2);
        for action in [RunnerAction::Apply, RunnerAction::StartWindow, RunnerAction::CancelWindow,
            RunnerAction::UpdateRunState, RunnerAction::ClearEvidence, RunnerAction::Restore,
            RunnerAction::Journal] {
            let _ = action;
            let error = leases.validate(Some(&lease)).unwrap_err();
            assert_eq!(error.code, StaleRunCode::Revoked);
        }
    }

    #[test]
    fn a_late_ack_after_revocation_cannot_reauthorize_or_clear_the_journal() {
        let leases = RunnerLeases::new();
        let lease = leases.issue("run-7").unwrap();
        let gate = LivenessGate::new();
        let challenge = gate.issue("run-7", lease.generation, 1000, 1).unwrap();
        leases.revoke("run-7", "renderer-destroyed", 1200).unwrap();
        assert!(gate.revoke(&challenge.challenge_id, 1200));
        // The runner is late: the settlement is final.
        assert_eq!(gate.acknowledge(&ack(&challenge), 1300), AckVerdict::Rejected(AckRejection::AlreadySettled));
        assert_eq!(leases.validate(Some(&lease)).unwrap_err().code, StaleRunCode::Revoked);
        // A forged "next generation" is still revoked: revocation is checked
        // before the generation.
        let forged = RunnerLease { run_id: "run-7".into(), generation: 99 };
        assert_eq!(leases.validate(Some(&forged)).unwrap_err().code, StaleRunCode::Revoked);
    }

    #[test]
    fn a_stale_action_with_no_lease_is_the_same_typed_error() {
        let leases = RunnerLeases::new();
        let error = leases.validate(None).unwrap_err();
        assert_eq!(error.code, StaleRunCode::LeaseMissing);
        assert!(error.to_string().starts_with("stale-run:lease-missing"));
        // An unleased run is never implicitly authorized.
        let unknown = RunnerLease { run_id: "run-9".into(), generation: 1 };
        assert_eq!(leases.validate(Some(&unknown)).unwrap_err().code, StaleRunCode::LeaseMissing);
    }

    #[test]
    fn a_write_admitted_before_revocation_drains_before_takeover() {
        let admissions = WriteAdmissions::new();
        let in_flight = admissions.admit().unwrap();
        assert!(admissions.begin_drain());
        // New work is refused while draining.
        assert_eq!(admissions.admit().unwrap_err(), TakeoverRefusal::DrainInProgress);
        // The admitted write is still running: the drain times out and is
        // never reported as a known completion.
        assert_eq!(admissions.wait(Duration::from_millis(40)),
            DrainOutcome::TimedOut { outstanding: 1 });
        // When it really completes, the retried drain proves completion.
        in_flight.complete();
        assert_eq!(admissions.wait(Duration::from_millis(40)), DrainOutcome::Drained);
    }

    #[test]
    fn an_unknown_write_completion_blocks_recovery_and_tuning() {
        let admissions = WriteAdmissions::new();
        let _in_flight = admissions.admit().unwrap();
        assert!(admissions.begin_drain());
        let outcome = admissions.wait(Duration::from_millis(20));
        assert!(!outcome.drained());
        let mut record = TakeoverRecord::new("takeover-1", "run-7", 2,
            TakeoverReason::LivenessTimeout, 5000).unwrap();
        record.record_drain(DrainReport { drained: false, waited_ms: 20, outstanding_at_deadline: 1 }).unwrap();
        assert_eq!(record.phase, TakeoverPhase::DrainTimeout);
        assert!(record.blocks_tuning());
        assert!(!record.may_clear());
        // A competing drain is refused rather than started twice.
        assert!(!admissions.begin_drain());
        // Recovery cannot be attempted from an unknown-completion state.
        assert!(matches!(record.record_recovery(TakeoverRecoveryReport {
            authority: "pre-sweep-baseline".into(), target_axes: [Axis::Power].into(),
            verified: true, mismatched_axes: vec![], error: None, settled_at_ms: 5100,
        }), Err(TakeoverRefusal::InvalidTransition { .. })));
    }

    #[test]
    fn a_reloaded_renderer_cannot_inherit_the_lease() {
        let leases = RunnerLeases::new();
        let lease = leases.issue("run-7").unwrap();
        leases.revoke("run-7", "renderer-destroyed", 10).unwrap();
        leases.mark_takeover("run-7", "takeover-1").unwrap();
        // A fresh request from the reloaded renderer is refused: it cannot
        // obtain a lease while the takeover is unresolved.
        assert_eq!(leases.issue("run-7").unwrap_err().code, StaleRunCode::Revoked);
        assert_eq!(leases.validate(Some(&lease)).unwrap_err().code, StaleRunCode::Revoked);
        // The takeover binding is only cleared by its owner.
        assert!(!leases.clear_takeover("run-7", "takeover-other"));
        assert!(!leases.retire("run-7"), "an unresolved takeover cannot be retired");
        assert!(leases.clear_takeover("run-7", "takeover-1"));
        assert!(leases.retire("run-7"));
    }

    #[test]
    fn a_competing_recovery_request_gets_busy_instead_of_a_parallel_write() {
        let admissions = WriteAdmissions::new();
        assert!(admissions.begin_drain());
        // A second takeover joins the open drain; it never opens a second one.
        assert!(!admissions.begin_drain());
        // Reopening admission is allowed only when no write is admitted...
        assert_eq!(admissions.cancel_drain().unwrap(), ());
        let held = admissions.admit().unwrap();
        // ...and once one may still be writing, the drain cannot be abandoned.
        assert!(admissions.begin_drain());
        assert_eq!(admissions.cancel_drain().unwrap_err(), TakeoverRefusal::RecoveryBusy);
        drop(held);
    }

    #[test]
    fn only_a_verified_restore_may_clear_the_takeover() {
        let mut record = TakeoverRecord::new("takeover-1", "run-7", 2,
            TakeoverReason::InvalidAcknowledgement, 100).unwrap();
        assert_eq!(record.phase, TakeoverPhase::Intent);
        assert!(record.blocks_tuning());
        record.record_drain(DrainReport { drained: true, waited_ms: 3, outstanding_at_deadline: 0 }).unwrap();
        assert_eq!(record.phase, TakeoverPhase::Drained);
        assert!(!record.may_clear());
        record.record_recovery(TakeoverRecoveryReport {
            authority: "checkpoint".into(), target_axes: [Axis::Power, Axis::Core].into(),
            verified: true, mismatched_axes: vec![], error: None, settled_at_ms: 200,
        }).unwrap();
        assert_eq!(record.phase, TakeoverPhase::Restored);
        assert!(record.may_clear());
        assert!(!record.blocks_tuning());
        record.validate().unwrap();
    }

    #[test]
    fn an_unverified_restore_stays_visible_and_blocks() {
        let mut record = TakeoverRecord::new("takeover-1", "run-7", 2,
            TakeoverReason::LivenessTimeout, 100).unwrap();
        record.record_drain(DrainReport { drained: true, waited_ms: 3, outstanding_at_deadline: 0 }).unwrap();
        record.record_recovery(TakeoverRecoveryReport {
            authority: "pre-sweep-baseline".into(), target_axes: [Axis::Power].into(),
            verified: false, mismatched_axes: vec![Axis::Power],
            error: Some("read-back mismatch".into()), settled_at_ms: 200,
        }).unwrap();
        assert_eq!(record.phase, TakeoverPhase::Failed);
        assert!(record.blocks_tuning());
        assert!(!record.may_clear());
        record.validate().unwrap();
    }

    #[test]
    fn every_restored_axis_is_verified_by_an_independent_read() {
        let target = tuple(&[Axis::Power, Axis::Core]);
        let mut io = ScriptedIo::honest(&target);
        let verification = restore_and_verify(&mut io, &target);
        assert!(verification.verified);
        assert_eq!(verification.checked_axes, target.retained_axes);
        assert!(verification.mismatched_axes.is_empty());
        assert_eq!(io.written, vec![target]);
    }

    #[test]
    fn a_mismatched_or_unreadable_axis_never_claims_restored() {
        let target = tuple(&[Axis::Power, Axis::Core]);
        let mut io = ScriptedIo::honest(&target);
        // The driver did not land the core value even though the write said ok.
        io.reads[1] = Ok(AxisRead::scalar(Axis::Core, Some(150.0)));
        let verification = restore_and_verify(&mut io, &target);
        assert!(!verification.verified);
        assert_eq!(verification.mismatched_axes, vec![Axis::Core]);

        let mut io = ScriptedIo::honest(&target);
        io.reads[0] = Err("IGCL read failed".into());
        let verification = restore_and_verify(&mut io, &target);
        assert!(!verification.verified);
        assert!(verification.error.as_deref().unwrap_or_default().contains("power"));

        let mut io = ScriptedIo::honest(&target);
        io.write_failure = Some("setter refused".into());
        let verification = restore_and_verify(&mut io, &target);
        assert!(!verification.verified);
        assert!(verification.checked_axes.is_empty(), "no read may run after a failed write");
    }

    #[test]
    fn the_curve_axis_is_verified_point_by_point() {
        let target = tuple(&[Axis::Vf]);
        let mut io = ScriptedIo::honest(&target);
        let verification = restore_and_verify(&mut io, &target);
        assert!(verification.verified);

        let mut io = ScriptedIo::honest(&target);
        io.reads[0] = Ok(AxisRead::curve(Some(vec![
            super::super::vf_curve::VfCurvePoint { voltage_v: 0.9, freq_mhz: 2450.0 },
            super::super::vf_curve::VfCurvePoint { voltage_v: 1.0, freq_mhz: 2600.0 },
        ])));
        let verification = restore_and_verify(&mut io, &target);
        assert!(!verification.verified);
        assert_eq!(verification.mismatched_axes, vec![Axis::Vf]);
    }

    #[test]
    fn an_incomplete_baseline_is_a_refusal_not_a_defaults_restore() {
        let authority = RestoreAuthority::BaselineOnly {
            tuple: None, reason: "the pre-sweep tuple was unreadable".into(),
        };
        let refusal = select_recovery_target(authority).unwrap_err();
        assert_eq!(refusal.as_str(), "no-recovery-target");
        assert!(refusal.message().contains("unreadable"));

        let authority = RestoreAuthority::BaselineOnly {
            tuple: Some(tuple(&[Axis::Power])), reason: "baseline only".into(),
        };
        let selection = select_recovery_target(authority).unwrap();
        assert_eq!(selection.authority(), "pre-sweep-baseline");
        assert_eq!(selection.tuple(), &tuple(&[Axis::Power]));
        assert_ne!(selection.authority(), "defaults",
            "a baseline restore is never labelled a driver-default reset");

        let authority = RestoreAuthority::Checkpoint {
            checkpoint: Box::new(checkpoint_json()), current_proof: false,
        };
        let selection = select_recovery_target(authority).unwrap();
        assert_eq!(selection.authority(), "checkpoint");
        assert_eq!(selection.tuple().power_limit_raw, Some(115.0));
    }

    #[test]
    fn a_deadline_wait_settles_exactly_once() {
        let gate = LivenessGate::new();
        let challenge = gate.issue("run-7", 1, 0, 1).unwrap();
        assert!(gate.issue("run-7", 1, 0, 2).is_none(), "one challenge at a time");
        let thread_gate = gate.clone();
        let handle = std::thread::spawn(move || thread_gate.wait_for_settlement(Duration::from_secs(2)));
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(gate.acknowledge(&ack(&challenge), 10), AckVerdict::Accepted);
        let settlement = handle.join().unwrap().unwrap();
        assert!(settlement.acknowledged());
        // The second ack never revives the settled challenge.
        assert_eq!(gate.acknowledge(&ack(&challenge), 20),
            AckVerdict::Rejected(AckRejection::AlreadySettled));
    }
}
