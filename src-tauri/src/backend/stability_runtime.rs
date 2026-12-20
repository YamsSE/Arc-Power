//! Native Stability Lab run controller.
//! One active run is keyed by the durable GPU key. Sampling, WHEA, workload,
//! persistence, timers and event emission are injected seams so the lifecycle
//! can be verified without a GPU, the Event Log or `%APPDATA%`.
use super::{
    stability_contract::{
        classify_stability_run, first_non_pass_segment, js_number, normalize_stability_report,
        normalize_stability_request, normalize_stability_sample, normalize_stable_device_key,
        tdr_policy_view, tdr_policy_warning, workload_evidence_of, StabilityClock,
        STABILITY_CADENCE_DEFAULT_MS,
    },
    stability_store::StabilityStore,
    stability_sysman::SysmanLane,
    stability_whea::WheaLane,
    stability_workload::{
        validation_load_gate, CurveCoverage, SweepLevel, WorkloadProfile, ValidationLoad, WorkloadController, COMPUTE_ORACLE_MODE,
        COMPUTE_ORACLE_NOT_MEASURED, PROBE_BANDS_PER_CHECK, PROBE_BUDGET_MS, PROBE_LAG_SUBMISSIONS,
        PROBE_MODE, VALIDATION_MIN_ARTIFACT_CHECKS, VALIDATION_MIN_CHECKS_PER_SEC, VALIDATION_MIN_FRAMES_IN_FLIGHT,
        VALIDATION_MIN_POWER_FRACTION, VALIDATION_MIN_UNIQUE_PLAN_RATIO, VALIDATION_MIN_UTIL_PCT,
        WORKLOAD_DRAM_PEAK_BYTES_PER_SEC, WORKLOAD_NOT_STRESSING,
    },
    tdr_policy::{TdrSource, TdrVerdict, TdrState, CODE_UNKNOWN, CODE_UNSAFE},
    tuning_takeover::{AckRejection, AckVerdict, LivenessAck, LivenessChallenge, LivenessGate, RunnerLease, RunnerLeases, WriteAdmissions},
    wire::{self, WireValue},
};
use serde_json::{json, Map, Value};
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// Device-lost/DXGI-removed errors observed while a native GPU write was in
/// flight. Reported with every stability run so a black screen inside the sweep
/// is attributable instead of anonymous.
static DEVICE_LOST_DURING_APPLY: AtomicU64 = AtomicU64::new(0);

/// Shared with the host's apply routes and autonomous library writers. A
/// drain must cover all of them before recovery may inspect the device.
pub fn process_tuning_admissions() -> &'static WriteAdmissions {
    static ADMISSIONS: std::sync::OnceLock<WriteAdmissions> = std::sync::OnceLock::new();
    ADMISSIONS.get_or_init(WriteAdmissions::new)
}

/// Keep an admitted writer visible until its whole operation really returns.
pub fn with_tuning_writer<T>(admissions: &WriteAdmissions,
    operation: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    let _admission = admissions.admit().map_err(|_| "GPU tuning is blocked by recovery".to_owned())?;
    operation()
}

pub fn note_device_lost_during_apply() {
    DEVICE_LOST_DURING_APPLY.fetch_add(1, Ordering::SeqCst);
}

pub fn device_lost_during_apply() -> u64 { DEVICE_LOST_DURING_APPLY.load(Ordering::SeqCst) }

/// The last exit attribution the process recorded. A run finished while the
/// host is unwinding carries it, so a report is never mistaken for a voluntary
/// stop.
static EXIT_REASON: Mutex<Option<String>> = Mutex::new(None);

pub fn set_exit_reason(reason: &str) {
    if let Ok(mut slot) = EXIT_REASON.lock() { *slot = Some(reason.to_owned()); }
}

fn exit_reason() -> Value {
    EXIT_REASON.lock().ok()
        .and_then(|reason| reason.clone())
        .map(Value::String)
        .unwrap_or(Value::Null)
}

const ALREADY_ACTIVE: &str = "A Stability test run is already active";
/// The refusal for a run revert that owns the gate, or for a native reset that
/// outlived its guard (the surviving write fence). Kept verbatim: the UI and
/// the B1 tests document this wording.
const REVERT_REFUSAL: &str = "a tuning revert is still completing";
const RECOVERY_RUN_ACTIVE: &str =
    "a Stability test run is active; wait for it to finish before recovery";
const DEVICE_CHANGED: &str = "selected device changed or is no longer available";
const IMMEDIATE_UNAVAILABLE: &str = "selected device is unavailable or changed";
const WHEA_UNAVAILABLE: &str = "WHEA check unavailable";
const FALLBACK_POWER_THRESHOLD_W: f64 = 200.0;
const FALLBACK_TEMPERATURE_THRESHOLD_C: f64 = 85.0;
/// A cold-start inventory can enrich the same adapter from a `pci:` key to a
/// `pnp:` key shortly after launch. Start retries the resolution for this
/// bounded window before reporting the device unavailable.
const DEVICE_KEY_ENRICHMENT_ATTEMPTS: usize = 10;
const DEVICE_KEY_ENRICHMENT_POLL_MS: u64 = 100;

pub trait RunClock: Send + Sync {
    fn now_ms(&self) -> f64;
    fn now_iso(&self) -> String;
}

pub struct SystemRunClock;

impl RunClock for SystemRunClock {
    fn now_ms(&self) -> f64 {
        super::platform_context::clock_snapshot().map(|clock| clock.now_ms).unwrap_or_else(|_| {
            SystemTime::now().duration_since(UNIX_EPOCH).map(|elapsed| elapsed.as_millis() as f64).unwrap_or(0.0)
        })
    }
    fn now_iso(&self) -> String {
        super::platform_context::clock_snapshot().map(|clock| clock.now_iso)
            .unwrap_or_else(|_| "1970-01-01T00:00:00.000Z".into())
    }
}

pub trait RunSleeper: Send + Sync { fn sleep(&self, duration: Duration); }
pub struct ThreadSleeper;
impl RunSleeper for ThreadSleeper { fn sleep(&self, duration: Duration) { thread::sleep(duration); } }

pub trait RunSpawner: Send + Sync { fn spawn(&self, task: Box<dyn FnOnce() + Send>) -> Result<(), String>; }
pub struct ThreadSpawner;
impl RunSpawner for ThreadSpawner {
    fn spawn(&self, task: Box<dyn FnOnce() + Send>) -> Result<(), String> {
        thread::Builder::new().name("arc-stability-run".into()).spawn(task)
            .map(|_| ()).map_err(|error| error.to_string())
    }
}

pub trait ReportSink: Send + Sync { fn append(&self, report: &Value) -> Result<Value, String>; }

pub struct NativeReportSink { store: StabilityStore }
impl NativeReportSink {
    pub fn new(root: PathBuf) -> Result<Self, String> {
        Ok(Self { store: StabilityStore::new(root, &Value::Null)? })
    }
}
impl ReportSink for NativeReportSink {
    fn append(&self, report: &Value) -> Result<Value, String> {
        let clock = super::platform_context::clock_snapshot().map_err(|error| error.to_string())?;
        self.store.append(report, &clock)
    }
}

/// The tuning state a failed run must be returned to. The runtime never names
/// a host type: the owner of the GPU writes (the binary crate) resolves what
/// "stock" or the session's last-known-good tuple means for this adapter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RevertTarget { Stock, Lkg }

impl RevertTarget {
    pub fn as_str(self) -> &'static str {
        match self { RevertTarget::Stock => "stock", RevertTarget::Lkg => "lkg" }
    }
}

/// What a revert's read-back actually proved.
///
/// A verified revert can land on a documented end state other than the plan's
/// original target: an LKG restore the driver re-solved is verified at the
/// driver's own stock defaults, and the report then names stock and carries the
/// owner's note. Reporting that as "Revert FAILED" was a lie about a card that
/// is provably at stock, so the verification (not the request) names the
/// target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RevertVerification {
    pub verified: bool,
    pub target: RevertTarget,
    /// Why the read-back missed (a failure), or what the verified end state is
    /// (a success note). Travels as the report's `revertError` field, which is
    /// already the documented decision-note channel.
    pub note: Option<String>,
}

impl RevertVerification {
    /// The plan's own target was proven on the card.
    pub fn verified(target: RevertTarget) -> Self {
        Self { verified: true, target, note: None }
    }
    /// A verified revert that landed on another documented end state.
    pub fn landed(target: RevertTarget, note: impl Into<String>) -> Self {
        Self { verified: true, target, note: Some(note.into()) }
    }
    /// The read-back did not prove the target; the note is the reason when the
    /// owner can state one.
    pub fn missed(target: RevertTarget, note: Option<String>) -> Self {
        Self { verified: false, target, note }
    }
}

/// Who owns the GPU's tuning while a recovery is in flight. ONE admission
/// decision covers boot recovery and the Stability active slot, so a start can
/// never slip into a run while boot recovery is reading or resetting the card.
///
/// The owner is stored in the gate itself, so the refusal a start sees names
/// what is actually happening: a boot recovery is not a revert, and reporting
/// it as one sent the user looking for a run that never existed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecoveryOwner {
    BootRecovery,
    ShutdownRecovery,
    WebViewFaultRecovery,
    /// A finished run's revert, carrying the run id that owns the lease.
    RunRevert(String),
    InteractiveReset,
    /// The host-owned retest of a proven LKG tuple, started from the recovered
    /// settings surface. It owns the card from offer consumption to settlement.
    RecoveredRetest,
}

impl RecoveryOwner {
    /// The message a `stability-run-start` returns while this owner holds the
    /// gate.
    pub fn start_refusal(&self) -> String {
        match self {
            RecoveryOwner::BootRecovery =>
                "the host is recovering GPU tuning after an unclean exit".into(),
            RecoveryOwner::ShutdownRecovery =>
                "the host is restoring GPU tuning during shutdown".into(),
            RecoveryOwner::WebViewFaultRecovery =>
                "the host is restoring GPU tuning after a renderer fault".into(),
            RecoveryOwner::RunRevert(_) => REVERT_REFUSAL.into(),
            RecoveryOwner::InteractiveReset => "a tuning reset is still completing".into(),
            RecoveryOwner::RecoveredRetest => "a recovered-settings retest is still completing".into(),
        }
    }
}

/// One revert decision. The run id makes the lease attributable; the device key
/// lets the writer resolve the adapter without the runtime carrying a device
/// type; `reason` is the run verdict that triggered the revert.
pub struct RevertPlan {
    run_id: String,
    device_key: String,
    target: RevertTarget,
    reason: Option<String>,
}

impl RevertPlan {
    pub fn new(run_id: impl Into<String>, device_key: impl Into<String>, target: RevertTarget,
        reason: Option<String>) -> Self {
        Self { run_id: run_id.into(), device_key: device_key.into(), target, reason }
    }
    pub fn run_id(&self) -> &str { &self.run_id }
    pub fn device_key(&self) -> &str { &self.device_key }
    pub fn target(&self) -> RevertTarget { self.target }
    pub fn reason(&self) -> Option<&str> { self.reason.as_deref() }
}

/// The host's tuning-safety owner. The runtime decides *whether* and *to what*
/// a run reverts; this seam performs the journal-first, bounded write and
/// proves the read-back. A host with no owner publishes `unavailable` instead
/// of claiming a revert it cannot perform.
pub trait TuningSafetyIo: Send + Sync {
    /// Journal an intent to restore the plan's target before any GPU write.
    fn write_lease(&self, plan: &RevertPlan) -> Result<(), String>;
    /// Perform the revert write. It must be bounded by the owner.
    fn apply_revert(&self, plan: &RevertPlan) -> Result<(), String>;
    /// Prove the live tuple matches the plan. An unverified read-back is a
    /// failure, not a success, and the returned verification names the end
    /// state the card is actually in - which may be a documented fallback (an
    /// LKG restore the driver re-solved, proven at stock) rather than the plan's
    /// own target.
    fn verify_revert(&self, plan: &RevertPlan) -> Result<RevertVerification, String>;
    /// Drop the lease only after a verified revert.
    fn clear_lease(&self) -> Result<(), String>;
    /// A validated run passed: the tuning it exercised is now trusted, so the
    /// host's pending manual-apply lease for that device may be completed.
    /// Identity-conditional by design; a host with no lease, or a pass for a
    /// different device, is a no-op. This never writes the GPU.
    fn clear_lease_on_validation_pass(&self, _device_key: &str) {}
    /// The session's last-known-good tuple, when one was captured.
    fn session_lkg(&self, device_key: &str) -> Option<Value>;
    /// Why the session's LKG cannot be used, when the owner can explain it. A
    /// corrupt store is a decision input, not a failure: the run still reverts
    /// to stock and reports this note instead of pretending LKG was offered.
    fn lkg_unavailable_note(&self, _device_key: &str) -> Option<String> { None }
    /// Record a passed validation run as the session's LKG tuple. A failure is
    /// reported and never fails the run.
    fn record_lkg(&self, device_key: &str, run_id: &str) -> Result<Option<Value>, String>;
    /// True while the owner's actual reset thread is still writing. The
    /// runtime uses this in addition to the run's in-flight gate, because a
    /// timed-out finalize can release the gate before the write stops.
    fn revert_write_in_flight(&self) -> bool { false }
    /// True when a supervised manual-apply lease is pending for this device.
    ///
    /// A supervised window holds the tuning in place, so a run that produced no
    /// samples at all (an immediate-unavailable window, a start that never
    /// reached the card) still has tuning at stake. The runtime asks this
    /// before deciding that a non-pass must revert; a host with no lease, no
    /// owner, or a lease for another device answers false. Read-only and
    /// identity-bound: it never writes the GPU and never clears a lease.
    fn manual_lease_pending(&self, _device_key: &str) -> bool { false }
}

pub struct StabilityRuntimeDeps {
    pub resolve_target: Box<dyn Fn(&str) -> Option<Value> + Send + Sync>,
    pub sample_target: Box<dyn Fn(&Value) -> Value + Send + Sync>,
    /// Per-engine and per-node utilization for the stressed adapter, used only
    /// for the end-of-run diagnostic log. Returns
    /// `{"engines":[{"name":"copy","utilPct":97.0}],"nodes":[{"node":1,"utilPct":97.0}]}`.
    pub engine_detail: Box<dyn Fn(&Value) -> Value + Send + Sync>,
    pub settings_snapshot: Box<dyn Fn(&Value) -> Value + Send + Sync>,
    pub ensure_telemetry: Box<dyn Fn(&Value) -> Result<(), String> + Send + Sync>,
    pub workload: Option<Box<dyn WorkloadController>>,
    pub whea: Option<Box<dyn WheaLane>>,
    /// Read-only Sysman device-health lane (wedged/repaired without a TDR).
    pub sysman: Option<Box<dyn SysmanLane>>,
    /// Read-only TDR policy assessment. A run start evaluates it once through
    /// the source's cached seam; `None` publishes the fail-closed unknown shape.
    pub tdr_policy: Option<Box<dyn TdrSource>>,
    /// Revert-on-abort owner. `None` means this host cannot perform a tuning
    /// write; an opted-in failed run reports `unavailable`.
    pub tuning: Option<Box<dyn TuningSafetyIo>>,
    pub reports: Box<dyn ReportSink>,
    pub emit: Box<dyn Fn(&Value) + Send + Sync>,
    pub clock: Box<dyn RunClock>,
    pub sleeper: Box<dyn RunSleeper>,
    pub spawner: Box<dyn RunSpawner>,
}

struct RuntimeInner {
    resolve_target: Box<dyn Fn(&str) -> Option<Value> + Send + Sync>,
    sample_target: Box<dyn Fn(&Value) -> Value + Send + Sync>,
    engine_detail: Box<dyn Fn(&Value) -> Value + Send + Sync>,
    settings_snapshot: Box<dyn Fn(&Value) -> Value + Send + Sync>,
    ensure_telemetry: Box<dyn Fn(&Value) -> Result<(), String> + Send + Sync>,
    workload: Option<Box<dyn WorkloadController>>,
    whea: Option<Box<dyn WheaLane>>,
    sysman: Option<Box<dyn SysmanLane>>,
    tdr_policy: Option<Box<dyn TdrSource>>,
    tuning: Option<Box<dyn TuningSafetyIo>>,
    reports: Box<dyn ReportSink>,
    emit: Box<dyn Fn(&Value) + Send + Sync>,
    clock: Box<dyn RunClock>,
    sleeper: Box<dyn RunSleeper>,
    spawner: Box<dyn RunSpawner>,
    active: Mutex<Option<Arc<Run>>>,
    /// Runner ownership of every Stability run: one host-issued lease per run,
    /// atomically revocable when a takeover stops trusting the runner.
    leases: RunnerLeases,
    /// The run/generation-bound liveness challenge of a render-process fault.
    liveness: LivenessGate,
    /// The last finished run's terminal status and report, keyed by run id, so
    /// a poller that asks by id still gets `completed`/`aborted` with the
    /// run's summary after the run leaves the active slot. Dropping it with the
    /// active slot answered `null` instead, which was indistinguishable from
    /// "wrong id" and left every id-based poller racing the push event.
    finished: Mutex<Option<FinishedRun>>,
    /// The recovery that currently owns the GPU's tuning: a finished run's
    /// revert, boot/shutdown/WebView recovery, or an interactive reset. A new
    /// run is refused while this is set; a panic in the finalize task still
    /// clears it (guard Drop). It is the SAME gate `start` takes, so recovery
    /// and the active slot can never both be claimed.
    revert_in_flight: Mutex<Option<RecoveryOwner>>,
}

#[derive(Clone)]
struct FinishedRun { id: String, status: Value, report: Value }

struct Run {
    id: String,
    state: Mutex<RunState>,
    tick: Mutex<()>,
    /// Retests retain the original recovery flight until their own settlement.
    retained_flight: Mutex<Option<RecoveryFlight>>,
    retest_apply_started: Mutex<bool>,
    /// The closed process writer admission transferred with this retest.
    retest_writer_admission: Mutex<Option<WriteAdmissions>>,
    retest_window_started: Mutex<bool>,
    retest_settled: Mutex<bool>,
    /// The runtime that owns this run, so the finalize task can re-publish and
    /// re-append without taking the run's tick gate.
    inner: std::sync::Weak<RuntimeInner>,
}

/// Scoped proof that the host owns an installed retest and its closed writer
/// admission. Only `with_reserved_retest_apply` can construct this capability.
pub struct RetestApplyPermit { used: std::sync::atomic::AtomicBool }

/// The durable outcome of one retest settlement.
#[derive(Debug, PartialEq)]
pub enum RetestSettlement<T> {
    /// The success marker was persisted and verified before any release.
    Committed(T),
}

impl RetestApplyPermit {
    pub(crate) fn claim(&self) -> Result<(), String> {
        if self.used.swap(true, Ordering::SeqCst) {
            Err("retest apply permit was already used".into())
        } else { Ok(()) }
    }
}

#[cfg(test)]
impl RetestApplyPermit {
    pub(crate) fn for_test() -> Self { Self { used: std::sync::atomic::AtomicBool::new(false) } }
}

struct PrivateRetestAdmission<'a> {
    flight: &'a mut Option<RecoveryFlight>,
    owner: &'a RecoveryOwner,
    device_key: &'a str,
    run_id: &'a str,
    lease: &'a RunnerLease,
}

/// The revert decision carried by one run. `state` is the documented
/// vocabulary; `target`/`reverted`/`error` are the report fields.
#[derive(Clone, Debug)]
struct RevertState {
    state: &'static str,
    target: Option<RevertTarget>,
    reverted: Option<bool>,
    error: Option<String>,
}

impl RevertState {
    fn none() -> Self { Self { state: "none", target: None, reverted: None, error: None } }
}

struct RunState {
    state: &'static str,
    /// The normalized start request, so a reserved retest can launch the
    /// same window setup after its candidate is verified.
    request: Value,
    target: Value,
    cadence_ms: u32,
    duration_sec: u32,
    load_profile: WorkloadProfile,
    curve_coverage: CurveCoverage,
    curve_samples: std::collections::VecDeque<Value>,
    started_ms: f64,
    started_at: String,
    ended_at: Option<String>,
    settings_snapshot: Value,
    sample_count: u64,
    fresh_sample_count: u64,
    foreground_count: u64,
    present_evidence_count: u64,
    util_evidence_count: u64,
    missing_metrics: Vec<String>,
    threshold_breaches: u64,
    thresholds: Vec<Value>,
    threshold_power_w: Option<f64>,
    threshold_temperature_c: f64,
    threshold_sources: Value,
    threshold_fallbacks: Vec<String>,
    /// Unit-explicit power gate (active vs skipped) and each gate's units.
    threshold_power_gate: Value,
    threshold_units: Value,
    driver_error_count: u64,
    metrics: Value,
    limits: Value,
    whea: Value,
    whea_baseline_count: f64,
    /// The read-only Sysman health snapshot for this run.
    sysman: Value,
    /// The last established VRAM-temperature source ("igcl"/"lhm"). Reported
    /// even when the final sample was null so the run's value is attributable.
    vram_temp_source: Option<String>,
    workload_active: bool,
    workload_status: &'static str,
    workload_reason: Option<String>,
    workload_submits: u64,
    workload_errors: u64,
    workload_error: Option<String>,
    workload_thread_finished: Option<bool>,
    workload_adapter_luid: Option<String>,
    /// Device-removed/TDR events reported by the workload. Non-zero is a run
    /// failure, not a diagnostic.
    tdr_count: u64,
    /// Render-integrity mismatches reported by the workload probe.
    artifact_error_count: u64,
    /// Completed probe readbacks. Zero means "not measured", not "clean".
    artifact_checks: u64,
    /// WebView2 process-failure evidence recorded while THIS run was active
    /// (kind, timestamp, run id). A GPU-process exit can corrupt what the user
    /// sees without moving any workload counter, so it is evidence of its own.
    render_faults: Vec<Value>,
    /// The host-issued lease this run's runner actions must carry.
    runner_lease: Option<RunnerLease>,
    /// A render fault the runner acknowledged in time. The fault stays in the
    /// evidence, but it no longer forces the next tick to finish: the normal
    /// classifier decides the window (an ack proves liveness, not stability).
    render_fault_acknowledged: bool,
    /// The pending liveness challenge pushed to the renderer, if any.
    liveness_challenge: Option<LivenessChallenge>,
    /// The TDR policy in force when this run started. `None` means the host
    /// wired no source; every surface still publishes the unknown shape.
    tdr_policy: Option<TdrVerdict>,
    /// The requested abort target, or `None` for "none". A failed run with a
    /// target restores the tuning it started from; a missing target leaves the
    /// current state alone.
    on_abort: Option<RevertTarget>,
    /// True when the caller asked for the validation gate (safe TDR policy).
    validation: bool,
    /// True once THIS run's workload actually started. Evidence reads are
    /// gated on it: a previous run's retained counter must never fail (or
    /// revert) a run that never started a workload.
    workload_started: bool,
    /// True when this window became unavailable/device-changed. Carried
    /// separately from `reason` because late TDR evidence can rewrite the
    /// displayed reason to "tdr" before finish runs; the no-revert rule must
    /// survive that rewrite.
    no_revert_window: bool,
    /// The per-run revert decision and its final outcome.
    revert: RevertState,
    /// Progress baseline for the stall watchdog: the last
    /// (`workloadSubmits`, `artifactChecks`) pair that advanced. A workload
    /// that freezes both for N ticks is wedged, not merely slow.
    last_workload_submits: u64,
    last_artifact_checks: u64,
    stalled_ticks: u32,
    /// True once a clean sample with a matching identity has arrived. A missing
    /// telemetry sample only counts as a driver error after that baseline; a
    /// cold lane is "not measured", not a hardware fault.
    identity_baseline: bool,
    /// `device_lost_during_apply()` when this run started. Growth during the
    /// run is a device-loss signal that outranks "unavailable".
    device_lost_baseline: u64,
    /// Workload error count when the workload started. Growth after that is a
    /// run failure, not a pre-existing condition.
    workload_errors_baseline: u64,
    /// Highest per-engine and per-node utilization seen during the run. A
    /// single instantaneous sample can land in a gap, so the summary reports
    /// peaks: `nodes=3d:0,copy:97` means the copy engine peaked at 97 % while
    /// the 3-D node never rose above zero.
    engine_peaks: std::collections::BTreeMap<String, f64>,
    node_peaks: std::collections::BTreeMap<u32, f64>,
    /// Power, temperature, clock and utilization summary for the whole run.
    metric_stats: [MetricAggregate; AGGREGATE_METRICS.len()],
    /// Autonomous profile: the string the workload target carries is
    /// "autonomous" while `load_profile` stays the Soak enum (the workload
    /// enum is T2's surface; this flag is how status/report name the run).
    autonomous: bool,
    schedule_seed: u64,
    /// Per-segment sampler aggregates, in the order segments were observed.
    segments: Vec<SegmentAgg>,
    /// The per-sample utilization series, one entry per sample (null when the
    /// sample carried no reading). Node percentages have been misread three
    /// times; the raw series is what makes the next review decode the run
    /// instead of inferring it.
    util_series: Vec<Value>,
    /// Per sample: the wall interval and every node's raw tick delta behind the
    /// published percentage. Bounded, so a 30 s run is a few KB.
    util_samples: Vec<Value>,
    telemetry_status: &'static str,
    telemetry_reason: Option<String>,
    vram_target_bytes: Option<u64>,
    vram_allocated_bytes: Option<u64>,
    vram_allocation_complete: Option<bool>,
    abort_reason: Option<String>,
    abort_details: Value,
    /// The additive verdict taxonomy for this run, filled at finish: the
    /// classifier's class and ordered reasons, and the first non-pass segment.
    /// Options so a status built before finish (or a host that never
    /// classified) emits none of them and keeps its exact legacy key set.
    verdict_class: Option<String>,
    verdict_reasons: Option<Vec<Value>>,
    segment_summary: Option<Value>,
    outcome: Option<&'static str>,
    reason: Option<String>,
    finished: bool,
    report: Option<Value>,
}

impl RunState {
    fn counters(&self) -> Value {
        json!({
            "sampleCount":self.sample_count,
            "workloadActive":self.workload_active,
            "foregroundCount":self.foreground_count,
            "presentEvidenceCount":self.present_evidence_count,
            "utilEvidenceCount":self.util_evidence_count,
        })
    }
}

pub struct StabilityRuntime { inner: Arc<RuntimeInner> }

/// What a WebView2 process fault did to the active run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RenderFaultDisposition {
    /// No run was active: the host treats the process failure as a notice.
    NoRun,
    /// The run was finished because no lease existed to challenge.
    Finished,
    /// The fault was recorded and a run/generation-bound liveness challenge
    /// was issued. The run continues only when the runner acknowledges it in
    /// time; the classifier still decides the window on its evidence.
    Challenged(LivenessChallenge),
}

impl RenderFaultDisposition {
    /// Whether the fault was consumed as run evidence (the view must stay).
    pub fn is_run_evidence(&self) -> bool { !matches!(self, Self::NoRun) }
}

/// Metrics summarized across the whole run. The node/engine peaks prove the
/// card was loaded at some point; min/mean/max prove it stayed loaded; count
/// proves how many samples carried the metric at all. Aggregates only, so a
/// report stays small enough to keep the whole history on disk.
///
/// VRAM temperature belongs here for the same reason as the core temperature: a
/// saved report keeps the per-sample value and its source, so without an
/// aggregate the only way to see VRAM thermal behaviour offline is to reparse
/// the samples. Samples with no VRAM reading are skipped by
/// `MetricAggregate::observe`, so a null can never drag min/mean/max to zero.
const AGGREGATE_METRICS: [&str; 6] = ["powerW", "currentTempC", "coreClockMhz", "vramClockMhz", "gpuUtilPct", "vramTempC"];

/// Upper bound on the persisted per-sample diagnostics. A 30 s run at 600 ms is
/// ~50 samples; the cap only protects a pathologically short cadence.
const MAX_UTIL_SAMPLES: usize = 600;

#[derive(Clone, Copy, Debug, Default)]
struct MetricAggregate {
    count: u64,
    sum: f64,
    min: f64,
    max: f64,
}

impl MetricAggregate {
    fn observe(&mut self, value: Option<f64>) {
        let Some(value) = value.filter(|value| value.is_finite()) else { return; };
        if self.count == 0 {
            self.min = value;
            self.max = value;
        } else {
            self.min = self.min.min(value);
            self.max = self.max.max(value);
        }
        self.count += 1;
        self.sum += value;
    }

    /// A metric that never arrived reports a zero count and null values rather
    /// than a fabricated 0 W / 0 °C.
    fn to_json(&self) -> Value {
        if self.count == 0 {
            return json!({"count":0,"min":Value::Null,"mean":Value::Null,"max":Value::Null});
        }
        json!({"count":self.count,"min":self.min,"mean":self.sum / self.count as f64,"max":self.max})
    }
}

/// Map a run-level abort reason onto the segment gate that failed, or `None`
/// when the reason is not a hard segment failure. This is a naming map over
/// the EXISTING abort vocabulary (`abort_reason_for`, `workload_abort_reason`,
/// the stall watchdog), never a new reason.
fn segment_gate_for_abort(reason: &str) -> Option<&'static str> {
    match reason {
        "tdr" => Some("tdr"),
        "artifact-error" => Some("artifact"),
        "whea" => Some("whea"),
        "gpu-temperature" => Some("gpu-temperature"),
        "sysman-reset-required" | "sysman-memory-degraded" => Some("sysman-reset"),
        "workload-hung" => Some("workload-hung"),
        "workload-stalled" => Some("workload-stalled"),
        "workload-error" => Some("workload-error"),
        "driver-fault" => Some("driver-fault"),
        _ => None,
    }
}

/// The fail-closed verdict for one autonomous segment. A hard abort fails
/// the segment (and, through the classifier, the whole run). Anything that
/// was not actually measured — no samples, no completed artifact checks,
/// no power/utilization reading, an idle segment, or a segment whose mode
/// the workload never published — is `inconclusive`, never a fabricated
/// pass: an idle or burst gap that ran no checks cannot claim checks.
/// The copy engine is judged by its own utilization, not probe checks:
/// its segments run no render-integrity probes by design (not-measured),
/// so a pass requires a measured copy-engine peak at or above this floor
/// AND workload-reported copies inside the segment. Anything else — no
/// engine reading, a peak below the floor, or zero copies — is
/// inconclusive, never a fabricated pass.
const COPY_ENGINE_MIN_PEAK_UTIL_PCT: f64 = 50.0;
/// Short autonomous runs (core steps, quick checks) take the Auto-Tuning
/// subset schedule; longer windows take the full schedule.
const AUTONOMOUS_SUBSET_MAX_DURATION_SEC: u32 = 20;

fn autonomous_segment_verdict(mode: &str, hard_abort: Option<&'static str>, samples: u64,
    artifact_checks: u64, has_power: bool, has_util: bool,
    copy_peak_util: Option<f64>, segment_copies: Option<u64>) -> (&'static str, Option<&'static str>) {
    if let Some(gate) = hard_abort { return ("fail", Some(gate)); }
    if mode == "copy-engine" {
        let judged = matches!((copy_peak_util, segment_copies),
            (Some(peak), Some(copies)) if peak >= COPY_ENGINE_MIN_PEAK_UTIL_PCT && copies > 0);
        return if judged { ("pass", None) } else { ("inconclusive", Some("copy-evidence")) };
    }
    if mode == "idle" || mode == "unknown" || samples == 0 || artifact_checks == 0 || !has_power || !has_util {
        return ("inconclusive", Some("not-measured"));
    }
    ("pass", None)
}

/// One autonomous segment's runtime-side telemetry aggregate. The workload
/// owns what a segment MEANS (its plan and expectations); the runtime owns
/// what the sampler MEASURED during it, so the report can show both without
/// either side inventing the other's numbers.
#[derive(Clone, Debug)]
struct SegmentAgg {
    mode: String,
    index: u64,
    started_ms: f64,
    segment_elapsed_ms: Option<f64>,
    samples: u64,
    power: MetricAggregate,
    util: MetricAggregate,
    freq: MetricAggregate,
    voltage: MetricAggregate,
    throttle_raw: Option<u32>,
    throttle_seen: bool,
    /// Artifact checks completed inside this segment: the workload's
    /// cumulative counter minus its value when the segment opened. Zero is
    /// an honest not-measured, never a claim that a probe ran.
    artifact_checks: u64,
    checks_baseline: u64,
    /// Latest measured rate from the workload's per-segment unique-byte
    /// counter over this segment's elapsed time; `None` when the seam
    /// publishes no such counter (never fabricated from run totals).
    unique_bytes_per_sec: Option<f64>,
    /// Internal-only copy-engine evidence (never on the wire): the peak
    /// copy-engine utilization the sampler reported during this segment,
    /// and the workload's latest per-segment copy count. `None` means the
    /// lane never published the reading — absent, not zero.
    copy_engine_peak: Option<f64>,
    copy_engine_samples: u64,
    segment_copies: Option<u64>,
}

impl SegmentAgg {
    fn new(mode: String, index: u64, started_ms: f64, checks_baseline: u64) -> Self {
        Self { mode, index, started_ms, segment_elapsed_ms: None, samples: 0,
            power: MetricAggregate::default(), util: MetricAggregate::default(),
            freq: MetricAggregate::default(), voltage: MetricAggregate::default(),
            throttle_raw: None, throttle_seen: false, artifact_checks: 0, checks_baseline,
            unique_bytes_per_sec: None, copy_engine_peak: None, copy_engine_samples: 0,
            segment_copies: None }
    }
    #[allow(clippy::too_many_arguments)]
    fn observe(&mut self, power: Option<f64>, util: Option<f64>, freq: Option<f64>, voltage: Option<f64>,
        throttle_raw: Option<u32>, throttle_seen: bool, cumulative_checks: u64, elapsed_ms: Option<f64>, segment_checks: Option<u64>) {
        self.samples += 1;
        self.power.observe(power);
        self.util.observe(util);
        self.freq.observe(freq);
        self.voltage.observe(voltage);
        if let Some(raw) = throttle_raw {
            self.throttle_raw = Some(self.throttle_raw.map_or(raw, |acc| acc | raw));
        }
        self.throttle_seen |= throttle_seen || self.throttle_raw.is_some_and(|raw| raw > 0);
        // The workload's own per-segment counter is authoritative when it
        // publishes one; the cumulative delta is the fallback for seams
        // that only carry the run-total counter.
        self.artifact_checks = segment_checks.unwrap_or_else(|| cumulative_checks.saturating_sub(self.checks_baseline));
        if let Some(elapsed) = elapsed_ms.filter(|v| v.is_finite() && *v >= 0.0) { self.segment_elapsed_ms = Some(elapsed); }
    }
    fn mean(agg: &MetricAggregate) -> Option<f64> {
        (agg.count > 0).then(|| agg.sum / agg.count as f64).filter(|v| v.is_finite())
    }
    fn to_json(&self, ended_ms: f64, hard_abort: Option<&'static str>) -> Value {
        let (verdict, failing_gate) = autonomous_segment_verdict(&self.mode, hard_abort,
            self.samples, self.artifact_checks, self.power.count > 0, self.util.count > 0,
            self.copy_engine_peak, self.segment_copies);
        let dwell = self.segment_elapsed_ms.unwrap_or_else(|| (ended_ms - self.started_ms).max(0.0));
        json!({
            "mode": self.mode,
            "segmentIndex": self.index,
            "dwellMs": dwell,
            "meanPowerW": Self::mean(&self.power),
            "maxPowerW": (self.power.count > 0).then_some(self.power.max),
            "meanUtilPct": Self::mean(&self.util),
            "maxUtilPct": (self.util.count > 0).then_some(self.util.max),
            "freqMinMhz": (self.freq.count > 0).then_some(self.freq.min),
            "freqMaxMhz": (self.freq.count > 0).then_some(self.freq.max),
            "voltageMinV": (self.voltage.count > 0).then_some(self.voltage.min),
            "voltageMaxV": (self.voltage.count > 0).then_some(self.voltage.max),
            "throttleReasonsRaw": self.throttle_raw,
            "throttleSeen": self.throttle_seen,
            "artifactChecks": self.artifact_checks,
            "uniqueBytesPerSec": self.unique_bytes_per_sec,
            "copyEnginePeakUtilPct": self.copy_engine_peak,
            "copyEngineSamples": self.copy_engine_samples,
            "segmentCopies": self.segment_copies,
            "verdict": verdict,
            "failingGate": failing_gate,
        })
    }
}

/// The finished segment evidence for an autonomous run. A workload that
/// publishes its own per-segment rows (plan-relative expectations included)
/// keeps them; the runtime only fills readings the workload did not carry
/// from its own sampler aggregate, matched by segment index. Without
/// workload rows the runtime aggregate is the evidence. The hard-abort
/// gate applies to the LAST segment only: that is where an abort happened.
fn autonomous_evidence(state: &RunState, snapshot: &Value, hard_abort: Option<&'static str>, ended_ms: f64) -> Value {
    let last = state.segments.len().saturating_sub(1);
    let own: Vec<Value> = state.segments.iter().enumerate()
        .map(|(i, seg)| seg.to_json(ended_ms, if i == last { hard_abort } else { None })).collect();
    let Some(rows) = snapshot.get("segmentEvidence").and_then(Value::as_array).filter(|rows| !rows.is_empty()) else {
        return Value::Array(own);
    };
    let filled: Vec<Value> = rows.iter().enumerate().map(|(i, row)| {
        let mut entry = row.clone();
        let agg = own.get(i).filter(|_| snapshot_index_matches(row, i))
            .or_else(|| own.iter().find(|agg| agg.get("segmentIndex") == row.get("segmentIndex")));
        if let Some(agg) = agg {
            if let (Some(map), Some(agg_map)) = (entry.as_object_mut(), agg.as_object()) {
                for (key, value) in agg_map {
                    match map.get(key) {
                        None | Some(Value::Null) => { map.insert(key.clone(), value.clone()); }
                        _ => {}
                    }
                }
            }
        }
        entry
    }).collect();
    Value::Array(filled)
}

fn snapshot_index_matches(row: &Value, position: usize) -> bool {
    row.get("segmentIndex").and_then(Value::as_u64).is_none_or(|index| index as usize == position)
}

/// Fold one tick's sample into the current autonomous segment and return
/// the `(currentMode, segmentElapsedMs)` stamp for that sample. The segment
/// identity comes from the workload status (`mode`/`currentMode` +
/// `segmentIndex`, the names T2 publishes); the readings come from the
/// sampler. A segment change opens a new aggregate whose artifact-check
/// baseline is the workload's cumulative counter at that moment, so the
/// segment count is measured, never assumed. Raw throttle bits are carried
/// only when a lane actually published a number: the sampler's throttle
/// object proves presence, and no bit meaning is decoded here.
/// The copy engine's utilization in one sampler reading — the same
/// `engines[]` rows `record_engine_peaks` folds into the run-level peaks.
fn copy_engine_util(detail: &Value) -> Option<f64> {
    detail.get("engines").and_then(Value::as_array).and_then(|rows| rows.iter()
        .find(|row| row.get("name").and_then(Value::as_str).is_some_and(|name| name.eq_ignore_ascii_case("copy")))
        .and_then(|row| row.get("utilPct").and_then(Value::as_f64))
        .filter(|value| value.is_finite() && *value >= 0.0 && *value <= 100.0))
}

fn record_autonomous_segment(state: &mut RunState, health: &Value, metrics: &Value,
    normalized: &Value, engine_detail: &Value, now_ms: f64) -> Option<(String, f64)> {
    if !state.autonomous { return None; }
    let sample = normalized.get("sample").cloned().unwrap_or(Value::Null);
    let mode = health.get("currentMode").and_then(Value::as_str)
        .or_else(|| health.get("mode").and_then(Value::as_str))
        .map(str::to_owned);
    let index = health.get("segmentIndex").and_then(Value::as_u64)
        .or_else(|| health.get("currentSegmentIndex").and_then(Value::as_u64))
        .or_else(|| state.segments.last().map(|seg| seg.index))
        .unwrap_or(state.segments.len() as u64);
    let mode = mode.unwrap_or_else(|| state.segments.last()
        .filter(|seg| seg.index == index).map(|seg| seg.mode.clone())
        .unwrap_or_else(|| "unknown".to_owned()));
    let cumulative_checks = workload_count(health, "artifactChecks");
    let needs_new = state.segments.last().is_none_or(|seg| seg.mode != mode || seg.index != index);
    if needs_new {
        state.segments.push(SegmentAgg::new(mode.clone(), index, now_ms, cumulative_checks));
    }
    let raw_in = |value: &Value, key: &str| value.get(key).and_then(Value::as_u64)
        .filter(|raw| *raw <= u32::MAX as u64).map(|raw| raw as u32);
    let throttle_raw = raw_in(&sample, "throttleReasonsRaw").or_else(|| raw_in(&sample, "throttleRaw"))
        .or_else(|| raw_in(metrics, "throttleReasonsRaw")).or_else(|| raw_in(health, "throttleReasonsRaw"));
    let object_seen = |value: Option<&Value>| value.and_then(Value::as_object)
        .is_some_and(|map| map.values().any(|v| !matches!(v, Value::Null | Value::Bool(false))));
    let throttle_seen = health.get("throttleSeen").and_then(Value::as_bool).unwrap_or(false)
        || object_seen(metrics.get("throttle")) || object_seen(sample.get("throttle"));
    let elapsed_field = health.get("segmentElapsedMs").and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v >= 0.0);
    let power = normalized.get("powerW").and_then(Value::as_f64).or_else(|| metrics.get("powerW").and_then(Value::as_f64));
    let util = metrics.get("gpuUtilPct").and_then(Value::as_f64).or_else(|| normalized.get("utilPct").and_then(Value::as_f64));
    let seg = state.segments.last_mut()?;
    let segment_checks = health.get("segmentChecks").and_then(Value::as_u64);
    seg.observe(power, util, metrics.get("gpuClockMhz").and_then(Value::as_f64),
        metrics.get("gpuVoltageV").and_then(Value::as_f64), throttle_raw, throttle_seen,
        cumulative_checks, elapsed_field, segment_checks);
    if let Some(peak) = copy_engine_util(engine_detail) {
        seg.copy_engine_samples += 1;
        seg.copy_engine_peak = Some(seg.copy_engine_peak.map_or(peak, |current| current.max(peak)));
    }
    if let Some(copies) = health.get("segmentCopies").and_then(Value::as_u64) {
        seg.segment_copies = Some(seg.segment_copies.map_or(copies, |current| current.max(copies)));
    }
    if let Some(unique) = health.get("segmentUniqueBytes").and_then(Value::as_f64).filter(|v| v.is_finite() && *v >= 0.0) {
        let elapsed_s = seg.segment_elapsed_ms.unwrap_or_else(|| (now_ms - seg.started_ms).max(0.0)) / 1000.0;
        if elapsed_s > 0.0 { seg.unique_bytes_per_sec = Some(unique / elapsed_s); }
    }
    let elapsed = seg.segment_elapsed_ms.unwrap_or_else(|| (now_ms - seg.started_ms).max(0.0));
    Some((seg.mode.clone(), elapsed))
}

fn record_metric_aggregates(stats: &mut [MetricAggregate; AGGREGATE_METRICS.len()], metrics: &Value) {
    for (index, key) in AGGREGATE_METRICS.iter().enumerate() {
        // The sampler calls the core clock `gpuClockMhz`; the report names it
        // `coreClockMhz`, matching the label the UI shows.
        let source = if *key == "coreClockMhz" { "gpuClockMhz" } else { *key };
        stats[index].observe(metrics.get(source).and_then(Value::as_f64));
    }
}

/// One aggregate metric's mean, or `None` when the window never measured it.
///
/// The load gate uses this instead of the report JSON so a value that was never
/// sampled can never read as a measured zero (or a measured pass).
fn metric_mean(stats: &[MetricAggregate; AGGREGATE_METRICS.len()], key: &str) -> Option<f64> {
    let index = AGGREGATE_METRICS.iter().position(|name| *name == key)?;
    (stats[index].count > 0).then(|| stats[index].sum / stats[index].count as f64)
        .filter(|mean| mean.is_finite())
}

fn metric_stats_json(stats: &[MetricAggregate; AGGREGATE_METRICS.len()]) -> Value {
    let mut out = Map::new();
    for (index, key) in AGGREGATE_METRICS.iter().enumerate() {
        out.insert((*key).into(), stats[index].to_json());
    }
    Value::Object(out)
}

/// Keep the utilization reading *and* the numbers it came from. The scalar is
/// what a reader watches; the per-node tick deltas and the wall interval are
/// what let the next review prove or disprove it without guessing. The raw
/// fields come from the telemetry sample (`gpuUtilWallMs`, `gpuUtilNodes`), so a
/// report produced before those existed simply carries nulls.
fn record_util_diagnostics(state: &mut RunState, data: &Value, normalized: &Value) {
    let raw_sample = data.get("sample").cloned().unwrap_or(Value::Null);
    let util = normalized.get("utilPct").and_then(Value::as_f64)
        .or_else(|| raw_sample.get("gpuUtilPct").and_then(Value::as_f64))
        .filter(|value| value.is_finite());
    if state.util_series.len() < MAX_UTIL_SAMPLES { state.util_series.push(json!(util)); }
    if state.util_samples.len() >= MAX_UTIL_SAMPLES { return; }
    let at_ms = raw_sample.get("t").filter(|value| value.is_number()).cloned()
        .or_else(|| data.get("receivedAtMs").filter(|value| value.is_number()).cloned())
        .or_else(|| normalized.get("sampledAtMs").filter(|value| value.is_number()).cloned())
        .unwrap_or(Value::Null);
    state.util_samples.push(json!({
        "atMs": at_ms,
        "wallMs": raw_sample.get("gpuUtilWallMs").filter(|value| value.is_number()).cloned().unwrap_or(Value::Null),
        "nodes": raw_sample.get("gpuUtilNodes").filter(|value| value.is_array()).cloned().unwrap_or(Value::Null),
    }));
}

/// Per-engine peaks keyed by engine family (`3d`, `copy`, ...). Reference
/// values are reported as measured, never clamped or smoothed.
fn engine_peaks_json(peaks: &std::collections::BTreeMap<String, f64>) -> Value {
    if peaks.is_empty() { return Value::Null; }
    Value::Object(peaks.iter().map(|(name, value)| (name.clone(), json!(value))).collect())
}

/// Per-node peaks keyed by the raw D3DKMT node ordinal, so `7:6` can be traced
/// back to the copy engine node on this driver.
fn node_peaks_json(peaks: &std::collections::BTreeMap<u32, f64>) -> Value {
    if peaks.is_empty() { return Value::Null; }
    Value::Object(peaks.iter().map(|(node, value)| (node.to_string(), json!(value))).collect())
}

#[derive(Clone, Debug)]
struct ResolvedThresholds {
    /// `None` skips the power gate: no watt value could be derived, so a
    /// measurement in watts must never be compared against a percent limit.
    power_w: Option<f64>,
    temperature_c: f64,
    sources: Value,
    fallbacks: Vec<String>,
    /// Unit-explicit power-gate record carried into the status and report so a
    /// skipped gate or a percent-derived threshold is visible, not inferred.
    power_gate: Value,
    /// The units of each threshold's limit and of the measurement it gates.
    units: Value,
}

fn finite_number(value: Option<&Value>) -> Option<f64> {
    value.and_then(Value::as_f64).filter(|value| value.is_finite())
}

fn resolve_thresholds(inputs: &Value) -> ResolvedThresholds {
    let read = |metric: &str| -> Option<(f64, String)> {
        let row = inputs.get(metric)?;
        let value = finite_positive(row.get("value"))?;
        let source = row.get("source").and_then(Value::as_str)
            .filter(|source| !source.is_empty()).unwrap_or("device-limit").to_owned();
        Some((value, source))
    };
    let mut fallbacks = Vec::new();
    // Power first so a fallback keeps its historical `["powerW","currentTempC"]`
    // order.
    let (power_w, power_source, power_gate, power_limit_unit) = resolve_power_gate(inputs, &mut fallbacks);
    let temperature = read("currentTempC");
    let (temperature_c, temperature_source) = temperature.unwrap_or_else(|| {
        fallbacks.push("currentTempC".to_owned());
        (FALLBACK_TEMPERATURE_THRESHOLD_C, "fallback-default".to_owned())
    });
    let mut sources = json!({"currentTempC":temperature_source});
    if let Some(source) = power_source { sources["powerW"] = json!(source); }
    ResolvedThresholds {
        power_w,
        temperature_c,
        sources,
        fallbacks,
        power_gate,
        units: json!({
            "powerLimit":power_limit_unit,
            "powerThreshold":"W",
            "powerMeasurement":"W",
            "temperatureLimit":"C",
            "temperatureMeasurement":"C",
        }),
    }
}

/// Resolve the power threshold without ever comparing a percent to a watt.
///
/// A structured `power` record from
/// [`device_threshold_inputs_with_control`] carries an already-derived
/// `thresholdWatts`, or `null` when no watt threshold could be derived and
/// the gate must be skipped. Legacy inputs that only carry `powerW` keep
/// their existing watts/fallback contract.
fn resolve_power_gate(inputs: &Value, fallbacks: &mut Vec<String>)
    -> (Option<f64>, Option<String>, Value, String) {
    if let Some(power) = inputs.get("power").filter(|value| value.is_object()) {
        let threshold = finite_positive(power.get("thresholdWatts"));
        let raw_unit = power.get("rawUnit").and_then(Value::as_str)
            .filter(|unit| !unit.is_empty()).map(str::to_owned);
        let source = power.get("source").and_then(Value::as_str)
            .filter(|source| !source.is_empty()).map(str::to_owned);
        let mut gate = power.clone();
        gate["measurementUnit"] = json!("W");
        if let Some(watts) = threshold {
            gate["gate"] = json!("active");
            gate["unit"] = json!("W");
            gate["thresholdWatts"] = json!(watts);
            (Some(watts), Some(source.unwrap_or_else(|| "device-limit".into())), gate,
                raw_unit.unwrap_or_else(|| "W".into()))
        } else {
            gate["gate"] = json!("skipped");
            gate["thresholdWatts"] = Value::Null;
            gate["unit"] = json!("W");
            if gate.get("reason").is_none_or(Value::is_null) {
                gate["reason"] = json!("no watt threshold could be derived from the configured power limit");
            }
            (None, None, gate, raw_unit.unwrap_or_else(|| "W".into()))
        }
    } else {
        let power = read_legacy_power(inputs);
        let (watts, source) = match power {
            Some((value, source)) => (Some(value), Some(source)),
            None => {
                fallbacks.push("powerW".to_owned());
                (Some(FALLBACK_POWER_THRESHOLD_W), Some("fallback-default".to_owned()))
            }
        };
        let gate = json!({
            "gate":if watts.is_some() { "active" } else { "skipped" },
            "unit":"W","measurementUnit":"W","derived":false,
            "source":source.clone(),
            "rawValue":Value::Null,"rawUnit":Value::Null,
            "boardPowerDefaultW":Value::Null,"reason":Value::Null,
        });
        (watts, source, gate, "W".into())
    }
}

fn read_legacy_power(inputs: &Value) -> Option<(f64, String)> {
    let row = inputs.get("powerW")?;
    let value = finite_positive(row.get("value"))?;
    let source = row.get("source").and_then(Value::as_str)
        .filter(|source| !source.is_empty()).unwrap_or("device-limit").to_owned();
    Some((value, source))
}

fn battlemage_power_reference_w(name: &str) -> Option<f64> {
    let name = name.to_ascii_lowercase();
    if name.contains("b580") { Some(217.0) }
    else if name.contains("b570") { Some(150.0) }
    else if name.contains("b50") { Some(70.0) }
    else if name.contains("battlemage") { Some(217.0) }
    else { None }
}

/// A Battlemage power-limit control reports percent-scale values (default
/// 100, percent-shaped range). Some driver builds still label that control
/// `W`; when the value's own range or the Sysman read-back proves it is a
/// percentage, the raw number must not be treated as watts.
fn looks_like_percent_power_limit(
    raw: f64,
    range: Option<&Value>,
    board_power: Option<f64>,
    sysman_sustained: Option<f64>,
) -> bool {
    // A percent control defaults to 100 inside a percent-shaped range. Require
    // a board-power figure so a genuine 100 W card with no derivation source is
    // never reclassified (its derived and raw values would coincide anyway).
    let derived = board_power.map(|board| raw * board / 100.0);
    let sysman_agrees = match (derived, sysman_sustained) {
        (Some(derived), Some(sysman)) => (derived - sysman).abs() <= (sysman * 0.05).max(5.0),
        _ => true,
    };
    let range_shaped = board_power.is_some() && range.is_some_and(|range| {
        finite_number(range.get("default")).is_some_and(|default| (default - 100.0).abs() <= 1.0)
            && finite_number(range.get("max")).is_some_and(|max| max > 0.0 && max <= 200.0)
    });
    // When the device also reports actual watts, the percent-scaled value must
    // land on that read-back. This keeps a genuine watt control whose range
    // merely resembles a percent shape from being rescaled.
    if range_shaped && sysman_agrees { return true; }
    // Corroborate without range metadata: a percent value scaled by the board
    // power lands on the measured sustained watts, while the raw number does
    // not.
    match (derived, sysman_sustained) {
        (Some(derived), Some(sysman)) => {
            raw <= 200.0
                && (raw - sysman).abs() > 5.0
                && (derived - sysman).abs() <= (sysman * 0.05).max(5.0)
        }
        _ => false,
    }
}

/// Resolve raw driver state into the same watts/Celsius shown by Tuning.
/// PL1 from Sysman is the first source for cards whose Tuning page displays
/// the `power-limits:read` value; Battlemage's percent-shaped slider is shown
/// in watts using its existing board-power reference.
pub fn device_threshold_inputs(
    target_name: &str,
    settings: &Value,
    power_units: Option<&str>,
    temperature_units: Option<&str>,
    power_limits: &Value,
) -> Value {
    device_threshold_inputs_with_control(
        target_name, settings, power_units, temperature_units, power_limits, &Value::Null)
}

/// Unit-aware threshold inputs. `control_info` is the capability control-value
/// map (`powerLimitRange` with min/max/default/step/units) so a mislabeled
/// percent control can still be recognised instead of being read as watts.
pub fn device_threshold_inputs_with_control(
    target_name: &str,
    settings: &Value,
    power_units: Option<&str>,
    temperature_units: Option<&str>,
    power_limits: &Value,
    control_info: &Value,
) -> Value {
    let battlemage_reference = battlemage_power_reference_w(target_name);
    let current_power = finite_positive(settings.get("powerLimitW"));
    let power_unit = power_units.filter(|unit| !unit.is_empty());
    let sysman_power = finite_positive(power_limits.get("sustainedW"));
    // Prefer the published board-power class the tuning display already uses;
    // otherwise use the device's own Sysman peak/sustained read-back.
    let board_power = battlemage_reference
        .or_else(|| finite_positive(power_limits.get("peakW")))
        .or_else(|| finite_positive(power_limits.get("sustainedW")));
    let range = control_info.get("powerLimitRange").filter(|value| value.is_object());
    let percent_scale = match power_unit {
        Some("%") => current_power.is_some(),
        Some("W") => current_power.is_some_and(|raw| {
            looks_like_percent_power_limit(raw, range, board_power, sysman_power)
        }),
        _ => false,
    };

    let mut selected_power: Option<(f64, &'static str)> = None;
    let mut power_gate = Value::Null;
    if percent_scale {
        match (current_power, board_power) {
            (Some(raw), Some(board)) => {
                let watts = raw * board / 100.0;
                selected_power = Some((watts, "tuning-display.powerLimitW"));
                power_gate = json!({
                    "gate":"active","unit":"W","measurementUnit":"W",
                    "rawValue":raw,"rawUnit":power_unit.unwrap_or("%"),"percentScale":true,
                    "derived":true,"derivedFrom":"percent-of-board-power",
                    "boardPowerDefaultW":board,"thresholdWatts":watts,
                    "source":"tuning-display.powerLimitW","reason":Value::Null,
                });
            }
            (Some(raw), None) => {
                // Never compare a percent limit to a watt measurement. Skip the
                // gate and say why; a false breach is worse than an absent one.
                power_gate = json!({
                    "gate":"skipped","unit":"W","measurementUnit":"W",
                    "rawValue":raw,"rawUnit":power_unit.unwrap_or("%"),"percentScale":true,
                    "derived":false,"derivedFrom":Value::Null,
                    "boardPowerDefaultW":Value::Null,"thresholdWatts":Value::Null,
                    "source":Value::Null,
                    "reason":"configured power limit is percent-scale but no board-power default is available; the power gate was skipped instead of comparing watts to a percent",
                });
            }
            _ => {}
        }
    } else if current_power.is_some() {
        let tuning_power = match (current_power, power_unit) {
            (Some(value), Some("W")) => Some((value, "current-settings.powerLimitW")),
            _ => None,
        };
        let sysman_power_pair = sysman_power.map(|value| (value, "power-limits:read.sustainedW"));
        let selected = if battlemage_reference.is_some() {
            tuning_power.or(sysman_power_pair)
        } else {
            sysman_power_pair.or(tuning_power)
        };
        if let Some((watts, source)) = selected {
            selected_power = Some((watts, source));
            power_gate = json!({
                "gate":"active","unit":"W","measurementUnit":"W",
                "rawValue":current_power,"rawUnit":power_unit,"percentScale":false,
                "derived":false,"derivedFrom":Value::Null,
                "boardPowerDefaultW":board_power,"thresholdWatts":watts,
                "source":source,"reason":Value::Null,
            });
        }
    }
    let current_temperature = finite_positive(settings.get("tempLimitC"));
    let temperature = match (current_temperature, temperature_units) {
        (Some(value), Some("C")) => Some((value, "current-settings.tempLimitC")),
        (Some(value), Some("%")) if battlemage_reference.is_some() => Some((value, "tuning-display.tempLimitC")),
        _ => None,
    };
    json!({
        "powerW":selected_power.map(|(value, source)| json!({"value":value,"source":source})),
        "power":power_gate,
        "currentTempC":temperature.map(|(value, source)| json!({"value":value,"source":source})),
    })
}

/// The tuning snapshot stores the driver's raw value under a unit-named key:
/// `powerLimitW` holds whatever the OC control reports, and on Battlemage that
/// is a percentage of the board reference power, so 100 means 100 %, not 100 W.
/// Annotate the snapshot with the real units and, when the reference is known,
/// the derived watts, so a persisted report cannot be misread. The raw value is
/// left untouched for every other consumer, and the verdict path already
/// converts through `device_threshold_inputs`.
pub fn snapshot_unit_fields(target_name: &str, settings: &Value, units: &Value) -> Value {
    let power_units = units.get("powerLimitW").and_then(Value::as_str).filter(|units| !units.is_empty());
    let temperature_units = units.get("tempLimitC").and_then(Value::as_str).filter(|units| !units.is_empty());
    let mut fields = Map::new();
    if let Some(units) = power_units { fields.insert("powerLimitUnits".into(), json!(units)); }
    if let Some(units) = temperature_units { fields.insert("tempLimitUnits".into(), json!(units)); }
    if power_units == Some("%") {
        // Only a known board reference can be turned into watts; an unknown
        // adapter keeps the percentage and gets no invented number.
        if let Some(reference) = battlemage_power_reference_w(target_name) {
            if let Some(percent) = finite_positive(settings.get("powerLimitW")) {
                fields.insert("powerLimitWatts".into(), json!(percent * reference / 100.0));
            }
        }
    }
    Value::Object(fields)
}

impl StabilityRuntime {
    pub fn new(deps: StabilityRuntimeDeps) -> Self {
        Self { inner: Arc::new(RuntimeInner {
            resolve_target: deps.resolve_target,
            sample_target: deps.sample_target,
            engine_detail: deps.engine_detail,
            settings_snapshot: deps.settings_snapshot,
            ensure_telemetry: deps.ensure_telemetry,
            workload: deps.workload,
            whea: deps.whea,
            sysman: deps.sysman,
            tdr_policy: deps.tdr_policy,
            tuning: deps.tuning,
            reports: deps.reports,
            emit: deps.emit,
            clock: deps.clock,
            sleeper: deps.sleeper,
            spawner: deps.spawner,
            leases: RunnerLeases::new(),
            liveness: LivenessGate::new(),
            active: Mutex::new(None),
            finished: Mutex::new(None),
            revert_in_flight: Mutex::new(None),
        }) }
    }

    pub fn handles(channel: &str) -> bool {
        matches!(channel, "stability-run-start" | "stability-run-status" | "stability-run-cancel"
            | "stability-run-liveness-ack")
    }

    pub fn should_handle(channel: &str, mock_mode: bool) -> bool {
        !mock_mode && Self::handles(channel)
    }

    pub fn handle(&self, channel: &str, args: &Value) -> Result<Value, String> {
        match channel {
            "stability-run-start" => self.start(&start_payload(channel, args)?),
            "stability-run-status" => Ok(self.status(run_id_arg(channel, args)?.as_deref()).unwrap_or(Value::Null)),
            "stability-run-cancel" => {
                let (run_id, lease) = cancel_args(args)?;
                self.cancel_admitted(run_id.as_deref(), lease.as_ref())
            },
            "stability-run-liveness-ack" => {
                let ack = liveness_ack_arg(args)?;
                Ok(self.acknowledge_liveness(&ack).to_json())
            }
            _ => Err("Unknown Stability test channel".into()),
        }
    }

    /// Admit one external recovery — boot, shutdown, a WebView fault or an
    /// interactive reset — through the SAME gates a Stability run takes. The
    /// `active` lock is taken FIRST, matching `start` and `finish`, so a
    /// recovery can never begin inside a run and a run can never start inside a
    /// recovery: one admission decision covers both.
    ///
    /// The returned guard holds the gate until it is dropped. Drop it only after
    /// the recovery's decision is durable (journal cleared, or kept+logged); a
    /// caller that drops it earlier reopens the window it just closed.
    pub fn begin_external_recovery(&self, owner: RecoveryOwner) -> Result<RecoveryFlight, String> {
        begin_recovery(&self.inner, owner)
    }

    /// Retest ownership closes ordinary writer admission BEFORE the flight is
    /// taken, so no writer can dispatch between ownership and the drain. The
    /// caller reopens admission only after settlement; a failed flight leaves
    /// admission open, and an unreopenable drain fails closed.
    pub fn begin_retest_recovery_using(&self, owner: RecoveryOwner, admissions: &WriteAdmissions)
        -> Result<RecoveryFlight, String> {
        if !admissions.begin_drain() && !admissions.draining() {
            return Err("another tuning drain owns admission".into());
        }
        match begin_recovery(&self.inner, owner) {
            Ok(flight) => Ok(flight),
            Err(error) => { let _ = admissions.cancel_drain(); Err(error) }
        }
    }

    /// Host-internal retest apply scope; never routed through a bridge channel.
    /// Writer admission stays closed after every outcome for the finalizer.
    pub fn with_reserved_retest_apply<T>(&self, run_id: &str, device_key: &str,
        owner: &RecoveryOwner, lease: &RunnerLease,
        apply: impl FnOnce(&RetestApplyPermit) -> Result<T, String>) -> Result<T, String> {
        self.inner.leases.with_action(|| {
            let run = self.inner.active.lock().map_err(|_| "Stability test lock failed")?
                .clone().ok_or("retest run is not active")?;
            let _tick = run.tick.lock().map_err(|_| "retest tick lock failed")?;
            let active = self.inner.active.lock().map_err(|_| "Stability test lock failed")?;
            let slot = self.inner.revert_in_flight.lock().map_err(|_| "retest flight lock failed")?;
            let flight = run.retained_flight.lock().map_err(|_| "retest flight storage failed")?;
            let state = run.state.lock().map_err(|_| "retest state lock failed")?;
            let retained = flight.as_ref().ok_or("retest flight is missing")?;
            if !active.as_ref().is_some_and(|active| Arc::ptr_eq(active, &run))
                || !Arc::ptr_eq(&retained.inner, &self.inner) || &retained.owner != owner
                || slot.as_ref() != Some(owner) || run.id != run_id || lease.run_id != run_id
                || state.target.get("deviceKey").and_then(Value::as_str) != Some(device_key)
                || state.runner_lease.as_ref() != Some(lease) || state.finished {
                return Err("retest apply binding is no longer active".into());
            }
            self.inner.leases.validate(Some(lease)).map_err(|error| error.to_string())?;
            let mut started = run.retest_apply_started.lock().map_err(|_| "retest apply lock failed")?;
            let mut writer_admission = run.retest_writer_admission.lock()
                .map_err(|_| "retest writer admission lock failed")?;
            if *started { return Err("retest apply was already attempted".into()); }
            *started = true;
            if !process_tuning_admissions().begin_drain() && !process_tuning_admissions().draining() {
                return Err("another tuning drain owns admission".into());
            }
            *writer_admission = Some(process_tuning_admissions().clone());
            drop(writer_admission);
            drop(started);
            drop(state);
            drop(flight);
            drop(slot);
            drop(active);
            let permit = RetestApplyPermit { used: std::sync::atomic::AtomicBool::new(false) };
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| apply(&permit)))
                .unwrap_or_else(|_| Err("retest apply panicked; recovery remains owned".into()))
        })
    }

    /// True only when neither a run nor a recovery owns the GPU. The retest
    /// offer's flightFree gate reads this from the runtime, never from a
    /// renderer-supplied value.
    pub fn retest_ownership_free(&self) -> bool {
        let active_free = self.inner.active.lock().map(|slot| slot.is_none()).unwrap_or(false);
        let flight_free = self.inner.revert_in_flight.lock()
            .map(|slot| slot.is_none()).unwrap_or(false);
        active_free && flight_free
    }

    /// Launch the validated window for a reserved retest. Only after the
    /// candidate apply was durable and verified, and with the same retained
    /// flight, run identity and live lease. Not a bridge channel.
    pub fn start_reserved_retest_window(&self, run_id: &str, device_key: &str,
        owner: &RecoveryOwner, lease: &RunnerLease) -> Result<Value, String> {
        self.inner.leases.with_action(|| {
            let run = self.inner.active.lock().map_err(|_| "Stability test lock failed")?
                .clone().ok_or("retest run is not active")?;
            {
                let slot = self.inner.revert_in_flight.lock().map_err(|_| "retest flight lock failed")?;
                let retained = run.retained_flight.lock().map_err(|_| "retest flight storage failed")?;
                let state = run.state.lock().map_err(|_| "retest state lock failed")?;
                let flight = retained.as_ref().ok_or("retest flight is missing")?;
                if run.id != run_id || !Arc::ptr_eq(&flight.inner, &self.inner)
                    || &flight.owner != owner || slot.as_ref() != Some(owner)
                    || state.target.get("deviceKey").and_then(Value::as_str) != Some(device_key)
                    || state.runner_lease.as_ref() != Some(lease) || state.finished
                    || !run.retest_apply_started.lock().map(|started| *started).unwrap_or(true) {
                    return Err("retest window binding is no longer active".into());
                }
                self.inner.leases.validate(Some(lease)).map_err(|error| error.to_string())?;
            }
            let mut started = run.retest_window_started.lock().map_err(|_| "retest window lock failed")?;
            if *started { return Err("retest window was already started".into()); }
            *started = true;
            drop(started);
            self.launch_window(&run)
        })
    }

    /// Atomic retest settlement. The flight stays held while the caller commits
    /// the success marker or restores the pre-retest tuple. Run, lease and
    /// flight are released only after that decision is durable and verified.
    pub fn settle_reserved_retest<T>(&self, run_id: &str, device_key: &str,
        owner: &RecoveryOwner, lease: &RunnerLease,
        commit: impl FnOnce(&Value) -> Result<T, String>,
        restore: impl FnOnce() -> Result<(), String>) -> Result<RetestSettlement<T>, String> {
        self.inner.leases.with_action(|| {
            let run = self.inner.active.lock().map_err(|_| "Stability test lock failed")?
                .clone().ok_or("retest run is not active")?;
            let mut settled = run.retest_settled.lock().map_err(|_| "retest settlement lock failed")?;
            if *settled { return Err("retest was already settled".into()); }
            let flight = {
                let slot = self.inner.revert_in_flight.lock().map_err(|_| "retest flight lock failed")?;
                let mut retained = run.retained_flight.lock().map_err(|_| "retest flight storage failed")?;
                let state = run.state.lock().map_err(|_| "retest state lock failed")?;
                let flight = retained.as_ref().ok_or("retest flight is missing")?;
                if run.id != run_id || !Arc::ptr_eq(&flight.inner, &self.inner)
                    || &flight.owner != owner || slot.as_ref() != Some(owner)
                    || state.target.get("deviceKey").and_then(Value::as_str) != Some(device_key)
                    || state.runner_lease.as_ref() != Some(lease) || !state.finished
                    || !run.retest_window_started.lock().map(|started| *started).unwrap_or(false) {
                    return Err("retest settlement binding is no longer active".into());
                }
                self.inner.leases.validate(Some(lease)).map_err(|error| error.to_string())?;
                retained.take().ok_or("retest flight is missing")?
            };
            *settled = true;
            let status = self.inner.status_of(&run);
            let report = run.state.lock().ok().and_then(|state| state.report.clone()).unwrap_or(Value::Null);
            match commit(&status) {
                Ok(value) => {
                    // The marker is durable; only now may the window be
                    // published and the run, lease and flight be released.
                    self.inner.publish_terminal(&run, &report);
                    Self::release_retest(&self.inner, &run, flight, run_id)?;
                    Ok(RetestSettlement::Committed(value))
                }
                Err(commit_error) => {
                    // Transfer while the same flight is held: clear active
                    // only after ownership is already continuous.
                    if let Ok(mut slot) = self.inner.active.lock() {
                        if slot.as_ref().is_some_and(|active| Arc::ptr_eq(active, &run)) { *slot = None; }
                    }
                    if let Ok(mut state) = run.state.lock() {
                        state.outcome = Some("unavailable");
                        state.reason = append_reason(state.reason.clone(), "retest settlement did not commit");
                        if let Some(map) = state.report.as_mut().and_then(Value::as_object_mut) {
                            map.insert("retestSettlement".into(), json!("failed"));
                        }
                    }
                    let report = run.state.lock().ok().and_then(|state| state.report.clone()).unwrap_or(Value::Null);
                    match restore() {
                        Ok(()) => {
                            self.inner.publish_terminal(&run, &report);
                            Self::release_retest(&self.inner, &run, flight, run_id)?;
                            Err(format!("retest did not commit; the captured pre-retest tuple was restored: {commit_error}"))
                        }
                        Err(restore_error) => {
                            if let Ok(mut slot) = self.inner.active.lock() {
                                if slot.is_none() { *slot = Some(run.clone()); }
                            }
                            *run.retained_flight.lock().map_err(|_| "retest flight storage failed")? = Some(flight);
                            self.inner.publish_terminal(&run, &report);
                            Err(format!("retest did not commit and its restore is unverified; tuning stays blocked: {commit_error}; {restore_error}"))
                        }
                    }
                }
            }
        })
    }

    /// Restore-only settlement for a reserved retest whose window never
    /// started: the candidate apply or the window start failed. The same
    /// flight, run and lease transfer rules as \`settle_reserved_retest\` apply:
    /// the restore runs while ownership is retained, and the run is released
    /// only when it durably settled. An unverified restore keeps everything
    /// installed and blocking.
    pub fn settle_reserved_retest_before_window(&self, run_id: &str, device_key: &str,
        owner: &RecoveryOwner, lease: &RunnerLease,
        restore: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
        self.inner.leases.with_action(|| {
            let run = self.inner.active.lock().map_err(|_| "Stability test lock failed")?
                .clone().ok_or("retest run is not active")?;
            let mut settled = run.retest_settled.lock().map_err(|_| "retest settlement lock failed")?;
            if *settled { return Err("retest was already settled".into()); }
            let flight = {
                let slot = self.inner.revert_in_flight.lock().map_err(|_| "retest flight lock failed")?;
                let mut retained = run.retained_flight.lock().map_err(|_| "retest flight storage failed")?;
                let state = run.state.lock().map_err(|_| "retest state lock failed")?;
                let flight = retained.as_ref().ok_or("retest flight is missing")?;
                if run.id != run_id || !Arc::ptr_eq(&flight.inner, &self.inner)
                    || &flight.owner != owner || slot.as_ref() != Some(owner)
                    || state.target.get("deviceKey").and_then(Value::as_str) != Some(device_key)
                    || state.runner_lease.as_ref() != Some(lease)
                    || !run.retest_apply_started.lock().map(|started| *started).unwrap_or(false)
                    || run.retest_window_started.lock().map(|started| *started).unwrap_or(true) {
                    return Err("retest pre-window settlement binding is no longer active".into());
                }
                self.inner.leases.validate(Some(lease)).map_err(|error| error.to_string())?;
                retained.take().ok_or("retest flight is missing")?
            };
            *settled = true;
            if let Ok(mut slot) = self.inner.active.lock() {
                if slot.as_ref().is_some_and(|active| Arc::ptr_eq(active, &run)) { *slot = None; }
            }
            if let Ok(mut state) = run.state.lock() {
                state.finished = true;
                state.state = "unavailable";
                state.outcome = Some("unavailable");
                state.reason = append_reason(state.reason.clone(), "retest did not start its window");
                if let Some(map) = state.report.as_mut().and_then(Value::as_object_mut) {
                    map.insert("retestSettlement".into(), json!("failed"));
                }
            }
            let report = run.state.lock().ok().and_then(|state| state.report.clone()).unwrap_or(Value::Null);
            match restore() {
                Ok(()) => {
                    self.inner.publish_terminal(&run, &report);
                    Self::release_retest(&self.inner, &run, flight, run_id)
                }
                Err(restore_error) => {
                    if let Ok(mut slot) = self.inner.active.lock() {
                        if slot.is_none() { *slot = Some(run.clone()); }
                    }
                    *run.retained_flight.lock().map_err(|_| "retest flight storage failed")? = Some(flight);
                    self.inner.publish_terminal(&run, &report);
                    Err(format!("retest did not start its window and its restore is unverified; tuning stays blocked: {restore_error}"))
                }
            }
        })
    }

    fn release_retest(inner: &Arc<RuntimeInner>, run: &Arc<Run>, flight: RecoveryFlight,
        run_id: &str) -> Result<(), String> {
        // Flight is still held: clearing the slot cannot open an admission gap.
        if let Ok(mut slot) = inner.active.lock() {
            if slot.as_ref().is_some_and(|active| Arc::ptr_eq(active, run)) { *slot = None; }
        }
        if inner.leases.current(run_id).is_some() && !inner.leases.retire(run_id) {
            if let Ok(mut slot) = inner.active.lock() {
                if slot.is_none() { *slot = Some(run.clone()); }
            }
            *run.retained_flight.lock().map_err(|_| "retest flight storage failed")? = Some(flight);
            return Err("the retest lease could not be retired; tuning stays blocked".into());
        }
        drop(flight);
        // Reopen only after the flight is gone, so no writer can dispatch
        // while retest ownership still exists. Uncertainty keeps it closed.
        if let Ok(mut slot) = run.retest_writer_admission.lock() {
            if let Some(admissions) = slot.take() { let _ = admissions.cancel_drain(); }
        }
        Ok(())
    }

    pub fn start(&self, payload: &Value) -> Result<Value, String> {
        self.start_internal(payload, None)
    }

    /// Host-only retest seam. It is not exposed by `handle` or any bridge
    /// channel. On refusal the caller still owns `flight`.
    pub(crate) fn start_private_retest(&self, payload: &Value, flight: &mut Option<RecoveryFlight>,
        owner: &RecoveryOwner, device_key: &str, run_id: &str, lease: &RunnerLease)
        -> Result<Value, String> {
        self.start_internal(payload, Some(PrivateRetestAdmission {
            flight, owner, device_key, run_id, lease,
        }))
    }

    fn start_internal(&self, payload: &Value, mut retest: Option<PrivateRetestAdmission<'_>>) -> Result<Value, String> {
        // A recovery is a GPU write of its own. A new run would sample a card
        // that is still being restored, and could race the reset. The fence
        // stays set even after a timed-out finalize releases its own gate.
        // The refusal names the owner: boot recovery is not a revert.
        if retest.is_none() {
            if let Some(refusal) = self.inner.recovery_refusal() { return Err(refusal); }
            if self.inner.tuning.as_ref().is_some_and(|tuning| tuning.revert_write_in_flight()) {
                return Err(REVERT_REFUSAL.into());
            }
        }
        if self.inner.active.lock().map(|slot| slot.is_some()).unwrap_or(true) {
            return Err(ALREADY_ACTIVE.into());
        }
        let request = normalize_stability_request(payload)?;
        let device_key = request["deviceKey"].as_str().ok_or("stability request requires a stable device key")?.to_owned();
        let cadence_ms = request["cadenceMs"].as_u64().ok_or("stability cadence or duration is invalid")? as u32;
        let duration_sec = request["durationSec"].as_u64().ok_or("stability cadence or duration is invalid")? as u32;
        let on_abort = match request["onAbort"].as_str() {
            Some("restore-lkg") => Some(RevertTarget::Lkg),
            Some("reset-default") => Some(RevertTarget::Stock),
            _ => None,
        };
        let validation = request["validation"].as_bool().unwrap_or(false);
        let autonomous = request["loadProfile"] == "autonomous";
        let schedule_seed = request["scheduleSeed"].as_u64().unwrap_or(1);
        let load_profile = if request["loadProfile"] == "curve-sweep" { WorkloadProfile::CurveSweep } else { WorkloadProfile::Soak };
        // A validation run is only meaningful under a policy that cannot reset
        // the driver mid-window. Assess it BEFORE the active slot is taken, so
        // a refusal creates no run, performs no write and consumes nothing.
        let pre_assessed = if validation {
            let Some(source) = self.inner.tdr_policy.as_ref() else {
                return Err(format!("stability-run-start refused: {CODE_UNKNOWN}"));
            };
            source.invalidate();
            let verdict = source.cached();
            let code = verdict.code.or(match verdict.state {
                TdrState::Unsafe => Some(CODE_UNSAFE),
                TdrState::Unknown => Some(CODE_UNKNOWN),
                TdrState::Safe => None,
            });
            if verdict.state != TdrState::Safe || verdict.reboot_pending || code.is_some() {
                return Err(format!("stability-run-start refused: {}", code.unwrap_or(CODE_UNKNOWN)));
            }
            Some(verdict)
        } else { None };

        let is_retest = retest.is_some();
        let create_run = || -> Result<(Arc<Run>, bool), String> {
            let mut slot = self.inner.active.lock().map_err(|_| "Stability test lock failed")?;
            if slot.is_some() { return Err(ALREADY_ACTIVE.into()); }
            // The early checks can race a validation assessment. Re-check BOTH
            // gates under the active lock: finish and begin_external_recovery
            // acquire active before they set the gate, so this pair is atomic
            // in that order.
            let flight_slot = if let Some(binding) = retest.as_ref() {
                let flight = binding.flight.as_ref().ok_or("retest flight is missing")?;
                let flight_slot = self.inner.revert_in_flight.lock().map_err(|_| "retest flight lock failed")?;
                if !Arc::ptr_eq(&flight.inner, &self.inner) || &flight.owner != binding.owner
                    || flight_slot.as_ref() != Some(binding.owner) {
                    return Err("retest flight does not belong to this runtime and owner".into());
                }
                if device_key != binding.device_key || binding.run_id != binding.lease.run_id {
                    return Err("retest binding does not match the request".into());
                }
                self.inner.leases.validate(Some(binding.lease)).map_err(|error| error.to_string())?;
                Some(flight_slot)
            } else {
                if let Some(refusal) = self.inner.recovery_refusal() { return Err(refusal); }
                if self.inner.tuning.as_ref().is_some_and(|tuning| tuning.revert_write_in_flight()) {
                    return Err(REVERT_REFUSAL.into());
                }
                None
            };
            // A cold-start inventory can enrich the same adapter's key shortly
            // after launch. Wait briefly for a match instead of rejecting the
            // Start Test click on a race; the wait is bounded and injectable.
            let resolved = resolve_with_bounded_wait(
                self.inner.resolve_target.as_ref(), &device_key, self.inner.sleeper.as_ref());
            let missing_target = resolved.is_none();
            let (target_snapshot, immediate_unavailable) = match resolved {
                Some(target) => {
                    let resolved_key = normalize_stable_device_key(target.get("deviceKey").unwrap_or(&Value::Null));
                    let mut snapshot = if target.is_object() { target.clone() } else { json!({}) };
                    if !snapshot.is_object() { snapshot = json!({}); }
                    snapshot["id"] = target.get("id").and_then(Value::as_i64).map(|id| json!(id)).unwrap_or(Value::Null);
                    // Keep the durable key the caller started with as the target
                    // id (the run is keyed by it); carry every known form,
                    // including the resolved canonical key, in `deviceKeys` so
                    // telemetry identity checks accept the enriched row.
                    snapshot["deviceKey"] = json!(device_key);
                    let mut keys: Vec<Value> = snapshot.get("deviceKeys").and_then(Value::as_array)
                        .map(|keys| keys.clone()).unwrap_or_default();
                    keys.push(json!(device_key));
                    if let Some(resolved_key) = resolved_key {
                        keys.push(json!(resolved_key));
                    }
                    let mut seen = std::collections::HashSet::new();
                    keys.retain(|key| key.as_str().is_some_and(|text| seen.insert(text.to_owned())));
                    snapshot["deviceKeys"] = json!(keys);
                    snapshot["name"] = target.get("name").filter(|value| !value.is_null()).cloned().unwrap_or(Value::Null);
                    let unavailable = !target_has_key(&target, &device_key);
                    (snapshot, unavailable)
                }
                None => (json!({"id":Value::Null,"deviceKey":device_key.clone(),"name":Value::Null}), true),
            };
            let immediate_unavailable = missing_target || immediate_unavailable;
            if is_retest && immediate_unavailable {
                return Err("retest device is unavailable or changed".into());
            }
            // Evaluate the TDR policy exactly once for THIS run start. The
            // source is held for the process lifetime, so invalidate its cache
            // first: an in-session registry edit (the consented `tdr-delay`
            // tweak or its revert) must reach this run's observed/rebootPending.
            // A validation start already assessed it before taking the slot and
            // reuses that verdict; assessing again could disagree with the gate.
            let tdr_policy = match pre_assessed {
                Some(verdict) => Some(verdict),
                None => self.inner.tdr_policy.as_ref().map(|source| {
                    source.invalidate();
                    source.cached()
                }),
            };
            let started_ms = self.inner.clock.now_ms();
            let started_at = self.inner.clock.now_iso();
            let thresholds = resolve_thresholds(&Value::Null);
            let limits = stress_limits(&target_snapshot, &thresholds);
            let run = Arc::new(Run {
                id: retest.as_ref().map(|binding| binding.run_id.to_owned()).unwrap_or_else(new_run_id),
                tick: Mutex::new(()),
                retained_flight: Mutex::new(None),
                retest_apply_started: Mutex::new(false),
                retest_writer_admission: Mutex::new(None),
                retest_window_started: Mutex::new(false),
                retest_settled: Mutex::new(false),
                inner: Arc::downgrade(&self.inner),
                state: Mutex::new(RunState {
                    state: "running",
                    request: request.clone(),
                    target: target_snapshot,
                    cadence_ms,
                    duration_sec,
                    load_profile,
                    curve_coverage: CurveCoverage::default(),
                    curve_samples: std::collections::VecDeque::new(),
                    started_ms,
                    started_at,
                    ended_at: None,
                    settings_snapshot: json!({}),
                    sample_count: 0,
                    fresh_sample_count: 0,
                    foreground_count: 0,
                    present_evidence_count: 0,
                    util_evidence_count: 0,
                    missing_metrics: Vec::new(),
                    threshold_breaches: 0,
                    thresholds: Vec::new(),
                    threshold_power_w: thresholds.power_w,
                    threshold_temperature_c: thresholds.temperature_c,
                    threshold_sources: thresholds.sources,
                    threshold_fallbacks: thresholds.fallbacks,
                    threshold_power_gate: thresholds.power_gate,
                    threshold_units: thresholds.units,
                    driver_error_count: 0,
                    metrics: empty_metrics(),
                    limits,
                    whea: initial_whea(self.inner.whea.is_some()),
                    whea_baseline_count: 0.0,
                    sysman: json!({}),
                    vram_temp_source: None,
                    workload_active: false,
                    workload_status: if self.inner.workload.is_some() { "starting" } else { "monitor-only" },
                    workload_reason: None,
                    workload_submits: 0,
                    workload_errors: 0,
                    workload_error: None,
                    workload_thread_finished: None,
                    workload_adapter_luid: None,
                    tdr_count: 0,
                    artifact_error_count: 0,
                    artifact_checks: 0,
                    render_faults: Vec::new(),
                    runner_lease: retest.as_ref().map(|binding| binding.lease.clone()),
                    render_fault_acknowledged: false,
                    liveness_challenge: None,
                    tdr_policy,
                    on_abort,
                    validation,
                    workload_started: false,
                    no_revert_window: immediate_unavailable,
                    revert: RevertState::none(),
                    last_workload_submits: 0,
                    last_artifact_checks: 0,
                    stalled_ticks: 0,
                    identity_baseline: false,
                    device_lost_baseline: device_lost_during_apply(),
                    workload_errors_baseline: 0,
                    engine_peaks: std::collections::BTreeMap::new(),
                    node_peaks: std::collections::BTreeMap::new(),
                    metric_stats: [MetricAggregate::default(); AGGREGATE_METRICS.len()],
                    autonomous,
                    schedule_seed,
                    segments: Vec::new(),
                    util_series: Vec::new(),
                    util_samples: Vec::new(),
                    telemetry_status: "starting",
                    telemetry_reason: None,
                    vram_target_bytes: None,
                    vram_allocated_bytes: None,
                    vram_allocation_complete: None,
                    abort_reason: None,
                    abort_details: Value::Null,
                    verdict_class: None,
                    verdict_reasons: None,
                    segment_summary: None,
                    outcome: None,
                    reason: None,
                    finished: false,
                    report: None,
                }),
            });
            if let Some(binding) = retest.as_mut() {
                *run.retained_flight.lock().map_err(|_| "retest flight storage failed")? = binding.flight.take();
            }
            *slot = Some(run.clone());
            drop(flight_slot);
            Ok((run, immediate_unavailable))
        };
        // Cancel/revoke already takes the lease coordinator before `active`;
        // preserve that order while binding the lease to the active slot.
        let (run, immediate_unavailable) = if is_retest {
            self.inner.leases.with_action(create_run)?
        } else {
            create_run()?
        };

        // The run is the unit of runner ownership: issue its lease while it is
        // the active run, so a takeover can never race the issue. A fresh run
        // id cannot be revoked; an error means the lease book is unsettled and
        // the start fails closed instead of running unleased.
        if !is_retest {
            match self.inner.leases.issue(&run.id) {
                Ok(lease) => {
                    if let Ok(mut state) = run.state.lock() { state.runner_lease = Some(lease); }
                }
                Err(error) => {
                    let _ = self.inner.finish(&run, "unavailable", Some(format!("runner lease refused: {error}")));
                    return Err(format!("stability-run-start refused: {error}"));
                }
            }
        }

        if immediate_unavailable {
            return Ok(self.inner.finish(&run, "unavailable", Some(IMMEDIATE_UNAVAILABLE.into())));
        }

        // A retest run is only reserved here. The candidate must be applied
        // and independently verified before any telemetry or workload starts.
        if is_retest {
            return Ok(self.inner.status_of(&run));
        }

        self.launch_window(&run)
    }

    /// Shared window setup for an ordinary run and a verified reserved retest.
    /// The run's own state is the request source, so a later launch cannot
    /// substitute a different cadence, duration or profile.
    fn launch_window(&self, run: &Arc<Run>) -> Result<Value, String> {
        let (request, autonomous, schedule_seed, duration_sec) = run.state.lock()
            .map(|state| (state.request.clone(), state.autonomous, state.schedule_seed, state.duration_sec))
            .map_err(|_| "Stability test lock failed")?;
        // Setup shares the tick gate with cancellation so a run cancelled
        // while the adapter/settings/WHEA/workload are opening cannot leak a
        // workload or a WHEA poll thread that finish already looked past.
        let setup = run.tick.lock().map_err(|_| "Stability test lock failed")?;
        if run.state.lock().map(|state| state.finished).unwrap_or(true) {
            return Ok(self.inner.status_of(&run));
        }
        let mut target = self.inner.target_of(&run);
        // Per-run probe cadence: the VRAM stage asks for a tight interval, long
        // validations keep the cheap one. The workload clamps it again.
        target["probeInterval"] = request.get("probeInterval").cloned().unwrap_or(json!(8));
        target["workloadProfile"] = request["loadProfile"].clone();
        if autonomous {
            target["scheduleSeed"] = json!(schedule_seed);
            // Short autonomous runs take the Auto-Tuning subset schedule
            // (ramp-steps -> alu-compute -> dram-sweep); longer windows
            // take the full schedule. Explicit either way so a stale
            // target field can never flip the selection.
            target["autonomousSubset"] = json!(duration_sec <= AUTONOMOUS_SUBSET_MAX_DURATION_SEC);
        }
        target["durationSec"] = json!(duration_sec);
        let settings = std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || (self.inner.settings_snapshot)(&target))).unwrap_or(Value::Null);
        let settings = if settings.is_object() { settings } else { json!({}) };
        let thresholds = resolve_thresholds(settings.get("stabilityThresholdInputs").unwrap_or(&Value::Null));
        let settings = settings.as_object().cloned().map(|mut settings| {
            settings.remove("stabilityThresholdInputs");
            Value::Object(settings)
        }).unwrap_or_else(|| json!({}));
        let limits = stress_limits(&target, &thresholds);
        if let Ok(mut state) = run.state.lock() {
            state.settings_snapshot = settings;
            state.threshold_power_w = thresholds.power_w;
            state.threshold_temperature_c = thresholds.temperature_c;
            state.threshold_sources = thresholds.sources;
            state.threshold_fallbacks = thresholds.fallbacks;
            state.threshold_power_gate = thresholds.power_gate;
            state.threshold_units = thresholds.units;
            state.limits = limits;
        }

        let telemetry_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || (self.inner.ensure_telemetry)(&target)))
            .unwrap_or_else(|_| Err("main telemetry lane could not be started".into()));
        let telemetry_available = telemetry_result.is_ok();
        if let Ok(mut state) = run.state.lock() {
            match telemetry_result {
                Ok(()) => state.telemetry_status = "running",
                Err(error) => {
                    state.telemetry_status = "unavailable";
                    state.telemetry_reason = Some(error_limit(&error));
                    push_missing(&mut state.missing_metrics, "telemetry");
                }
            }
        }

        let started_ms = run.state.lock().map(|state| state.started_ms).unwrap_or(0.0);
        let mut setup_abort = None;
        if let Some(whea) = self.inner.whea.as_ref() {
            let update = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| whea.start(started_ms, &target))) {
                Ok(Ok(value)) => value,
                Ok(Err(error)) => whea_process_failure(&error),
                Err(_) => whea_process_failure("WHEA monitor failed"),
            };
            if let Ok(mut state) = run.state.lock() {
                state.whea = merge_whea(&state.whea, &update);
                let count = whea_error_count(&state.whea);
                state.whea_baseline_count = update.get("baselineErrorCount")
                    .and_then(Value::as_f64).filter(|value| value.is_finite()).unwrap_or(0.0).max(0.0);
                if count > state.whea_baseline_count {
                    setup_abort = Some("whea");
                    state.abort_reason = Some("whea".into());
                    state.abort_details = json!({"wheaErrorCount":count,"wheaDelta":count-state.whea_baseline_count,
                        "whea":state.whea.clone()});
                }
            }
        }

        if let Some(sysman) = self.inner.sysman.as_ref() {
            let update = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| sysman.start(&target))) {
                Ok(Ok(value)) => value,
                Ok(Err(error)) => json!({"available":false,"checked":true,"error":error_limit(&error)}),
                Err(_) => json!({"available":false,"checked":true,"error":"Sysman monitor failed"}),
            };
            if let Ok(mut state) = run.state.lock() {
                state.sysman = merge_objects(&state.sysman, &update);
                if let Some(reason) = sysman_fault_reason(&state.sysman) {
                    setup_abort = Some(reason);
                    state.abort_reason = Some(reason.into());
                    state.abort_details = json!({
                        "bdf": state.sysman.get("bdf").cloned().unwrap_or(Value::Null),
                        "reset": state.sysman.get("reset").cloned().unwrap_or(Value::Null),
                        "repaired": state.sysman.get("repaired").cloned().unwrap_or(Value::Null),
                        "memory": state.sysman.get("memory").cloned().unwrap_or(Value::Null),
                        "sysman": state.sysman.clone(),
                    });
                }
            }
        }

        if setup_abort.is_none() {
            if !telemetry_available {
                if let Ok(mut state) = run.state.lock() {
                    if self.inner.workload.is_some() {
                        state.workload_status = "unavailable";
                        state.workload_reason = state.telemetry_reason.clone();
                    }
                }
            } else if let Some(workload) = self.inner.workload.as_ref() {
                let update = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| workload.start(&target)))
                    .unwrap_or_else(|_| Err("stability workload failed".into()));
                if let Ok(mut state) = run.state.lock() {
                    if let Ok(value) = &update {
                        if let Some(allocation) = value.get("allocation").filter(|value| value.is_object()) {
                            state.vram_target_bytes = allocation.get("targetBytes").and_then(Value::as_u64);
                            state.vram_allocated_bytes = allocation.get("allocatedBytes").and_then(Value::as_u64);
                            state.vram_allocation_complete = allocation.get("complete").and_then(Value::as_bool);
                        }
                    }
                    match update {
                        Ok(value) if value.get("started") == Some(&Value::Bool(true)) => {
                            state.workload_active = true;
                            state.workload_started = true;
                            state.workload_status = if state.vram_allocation_complete == Some(false) { "partial" } else { "running" };
                            state.workload_adapter_luid = value.get("adapterLuid").and_then(Value::as_str).map(str::to_owned);
                            if state.workload_status == "partial" {
                                state.workload_reason = value.get("allocation").and_then(|allocation| allocation.get("reason"))
                                    .and_then(Value::as_str).map(str::to_owned);
                            }
                        }
                        Ok(value) => {
                            state.workload_status = "unavailable";
                            let reason = value.get("reason").and_then(Value::as_str).map(str::to_owned)
                                .or_else(|| value.get("allocation").and_then(|allocation| allocation.get("reason"))
                                    .and_then(Value::as_str).map(str::to_owned))
                                .unwrap_or_else(|| "the selected GPU workload could not be started".into());
                            state.workload_reason = Some(reason.clone());
                            state.workload_errors += 1;
                            state.workload_error = Some(reason);
                        }
                        Err(error) => {
                            state.workload_status = "unavailable";
                            let reason = error_limit(&error);
                            state.workload_reason = Some(reason.clone());
                            state.workload_errors += 1;
                            state.workload_error = Some(reason);
                        }
                    }
                    // Baseline after the workload has started: a pre-existing
                    // error count is the start state, not a new failure.
                    let baseline_status = std::panic::catch_unwind(
                        std::panic::AssertUnwindSafe(|| workload.status())).unwrap_or(Value::Null);
                    state.workload_errors_baseline = workload_count(&baseline_status, "workloadErrors");
                    // Seed the stall watchdog at the workload's own start state so
                    // a pre-existing counter is not mistaken for tick progress.
                    state.last_workload_submits = workload_count(&baseline_status, "workloadSubmits");
                    state.last_artifact_checks = workload_count(&baseline_status, "artifactChecks");
                }
            }
        }

        if let Some(reason) = setup_abort {
            drop(setup);
            self.inner.finish(&run, "aborted", Some(reason.into()));
            return Ok(self.inner.status_of(&run));
        }
        self.inner.publish(&run);
        drop(setup);
        let inner = self.inner.clone();
        let loop_run = run.clone();
        if let Err(error) = self.inner.spawner.spawn(Box::new(move || run_loop(inner, loop_run))) {
            return Ok(self.inner.finish(&run, "unavailable", Some(format!("stability run could not start: {error}"))));
        }
        Ok(self.inner.status_of(&run))
    }

    /// The status surface. Total for a run id:
    ///
    /// * the active run (or an empty/absent id while one is active) answers
    ///   with its live status;
    /// * the run that just finished still answers with its terminal status
    ///   (`state` completed/aborted plus outcome and reason) after it leaves
    ///   the active slot, so a 1 s poller never has to race the push event;
    /// * an id that names no run in this process answers with an explicit
    ///   `state: "unknown"` record instead of `null`, so the renderer can tell
    ///   "wrong id" from "no data".
    ///
    /// `None` still means "no run id and no active run" (no data).
    pub fn status(&self, run_id: Option<&str>) -> Option<Value> {
        // An empty id means "the current run", exactly like an absent one.
        let requested = run_id.filter(|id| !id.is_empty());
        let active = self.inner.active.lock().ok().and_then(|slot| slot.clone());
        if let Some(run) = active.as_ref() {
            if requested.is_none_or(|id| id == run.id) { return Some(self.inner.status_of(run)); }
        }
        let requested = requested?;
        Some(self.inner.finished_status(requested).unwrap_or_else(|| unknown_run_status(requested)))
    }

    pub fn cancel(&self, run_id: Option<&str>) -> Value {
        let Some(run) = self.inner.active.lock().ok().and_then(|slot| slot.clone()) else {
            // The run left the active slot at finish, before its revert could
            // complete. A cancel arriving in that window must not deadlock or
            // start a second revert: it answers the stored report.
            return self.inner.pending_revert_report(run_id).unwrap_or(Value::Null);
        };
        if run_id.is_some_and(|id| !id.is_empty() && id != run.id) { return self.inner.status_of(&run); }
        self.inner.finish(&run, "cancelled", Some("cancelled by user".into()))
    }

    /// Cancel admission: a runner action that moves run state. A revoked or
    /// takeover-owned run is refused with the typed stale-run error and its
    /// state is untouched; status stays readable.
    fn cancel_admitted(&self, run_id: Option<&str>, presented: Option<&RunnerLease>) -> Result<Value, String> {
        self.inner.leases.with_action(|| {
            let active_id = self.inner.active.lock().ok().and_then(|slot| slot.clone())
                .map(|run| run.id.clone());
            let id = run_id.filter(|id| !id.is_empty()).map(str::to_owned).or(active_id);
            if let Some(lease) = presented {
                self.inner.leases.validate(Some(lease)).map_err(|error| error.to_string())?;
                if id.as_deref() != Some(lease.run_id.as_str()) {
                    return Err(format!("stale-run:run-mismatch runId={}", lease.run_id));
                }
            }
            if let Some(id) = &id {
                self.inner.leases.validate_active(id, None).map_err(|error| error.to_string())?;
            }
            match id {
                Some(id) => Ok(self.cancel(Some(&id))),
                None => Ok(self.inner.pending_revert_report(None).unwrap_or(Value::Null)),
            }
        })
    }

    /// Record a WebView2 process failure against the ACTIVE run and fail that
    /// window with reason `render-fault`.
    ///
    /// A GPU-process exit is recoverable for the app but not for the evidence:
    /// the user can be watching corrupted output while every workload counter
    /// is clean. The fault is recorded as run evidence (`kind`, timestamp,
    /// active run id) and finishes the run as an abort, so the runner's next
    /// poll fails the row and applies its normal step-back. With no run active
    /// this returns false and the host shows its ordinary process notice.
    ///
    /// `render-fault` is deliberately DISTINCT from `driver-fault`: this is a
    /// UI-process fault (WebView2 GPU/render process), so the taxonomy files it
    /// as an inconclusive host gap, while a real Display driver fault from the
    /// WHEA display lane stays fatal.
    pub fn note_render_fault(&self, kind: &str) -> RenderFaultDisposition {
        let Some(run) = self.inner.active.lock().ok().and_then(|slot| slot.clone()) else {
            return RenderFaultDisposition::NoRun;
        };
        let Ok(tick) = run.tick.lock() else { return RenderFaultDisposition::NoRun; };
        let at = self.inner.clock.now_ms();
        let at_ms = if at.is_finite() && at > 0.0 { at as u64 } else { 1 };
        let challenge = {
            let Ok(mut state) = run.state.lock() else { return RenderFaultDisposition::NoRun; };
            if state.finished { return RenderFaultDisposition::NoRun; }
            let evidence = json!({"kind": kind, "at": at, "runId": run.id});
            state.render_faults.push(evidence.clone());
            state.abort_reason = Some("render-fault".into());
            state.abort_details = json!({
                "source": "webview2",
                "kind": kind,
                "at": at,
                "runId": run.id,
                "renderFaults": state.render_faults.clone(),
            });
            // One challenge, bound to the run and to the lease generation the
            // runner must present back. A run without a lease (a host that
            // could not issue one) keeps the old fail-fast behavior.
            state.liveness_challenge = state.runner_lease.clone().and_then(|lease|
                self.inner.liveness.issue(&run.id, lease.generation, at_ms, at_ms));
            state.liveness_challenge.clone()
        };
        self.inner.publish(&run);
        drop(tick);
        match challenge {
            Some(challenge) => RenderFaultDisposition::Challenged(challenge),
            None => {
                let _ = self.inner.finish(&run, "aborted", Some("render-fault".into()));
                RenderFaultDisposition::Finished
            }
        }
    }

    /// Validate a runner's liveness acknowledgement. The lease decides first:
    /// a revoked or stale generation can never acknowledge, and a challenge
    /// that already expired cannot be revived. An accepted ack only marks the
    /// fault as acknowledged - it never clears the evidence and never turns the
    /// window into a pass.
    pub fn acknowledge_liveness(&self, ack: &LivenessAck) -> AckVerdict {
        if self.inner.leases.validate(Some(&RunnerLease {
            run_id: ack.run_id.clone(), generation: ack.generation,
        })).is_err() {
            return AckVerdict::Rejected(AckRejection::WrongGeneration);
        }
        let at = self.inner.clock.now_ms();
        let at_ms = if at.is_finite() && at > 0.0 { at as u64 } else { 1 };
        let verdict = self.inner.liveness.acknowledge(ack, at_ms);
        if verdict.accepted() {
            if let Some(run) = self.inner.active.lock().ok().and_then(|slot| slot.clone()) {
                if run.id == ack.run_id {
                    if let Ok(mut state) = run.state.lock() {
                        state.render_fault_acknowledged = true;
                        state.liveness_challenge = None;
                    }
                }
            }
        }
        verdict
    }

    /// Finish the run whose liveness challenge expired (or was revoked).
    /// False when the challenge was acknowledged first or no matching run is
    /// active: a late ack can never reauthorize, a valid one is never killed.
    pub fn finish_unresponsive_run(&self, run_id: &str) -> bool {
        match self.inner.liveness.settlement() {
            // A valid ack won the race: the run keeps its ownership.
            Some(settlement) if settlement.acknowledged() => return false,
            // Still pending: only the deadline may decide.
            None if self.inner.liveness.pending().is_some() => return false,
            _ => {}
        }
        let Some(run) = self.inner.active.lock().ok().and_then(|slot| slot.clone()) else {
            return false;
        };
        if run.id != run_id { return false; }
        let acknowledged = run.state.lock().map(|state| state.render_fault_acknowledged).unwrap_or(true);
        if acknowledged { return false; }
        let _ = self.inner.finish(&run, "aborted", Some("render-fault".into()));
        true
    }

    /// The runner lease book shared with the host's bridge admission and
    /// takeover worker.
    pub fn leases(&self) -> RunnerLeases { self.inner.leases.clone() }

    /// The liveness gate shared with the WebView fault path.
    pub fn liveness(&self) -> LivenessGate { self.inner.liveness.clone() }

    pub fn shutdown(&self) {
        if let Some(run) = self.inner.active.lock().ok().and_then(|slot| slot.clone()) {
            let _ = self.inner.finish(&run, "cancelled", Some("application shutdown".into()));
        }
    }
}

fn target_has_key(target: &Value, device_key: &str) -> bool {
    if target.get("deviceKey").and_then(Value::as_str) == Some(device_key)
        || target.get("deviceKeys").and_then(Value::as_array)
            .is_some_and(|keys| keys.iter().any(|key| key.as_str() == Some(device_key))) {
        return true;
    }
    // The same adapter may be stored under the other key form (`pci:` vs
    // `pnp:`) after inventory enrichment. Accept a unique physical-identity
    // match so a resolved row is not failed as "device changed" on the next
    // tick.
    let requested = identity_from_key(device_key);
    requested.has_identity() && identities_match(&requested, &device_key_identities(target))
}

fn record_threshold(state: &mut RunState, metric: &str, value: f64, limit: f64, unit: &str) {
    if !value.is_finite() || !limit.is_finite() { return; }
    // Keep the unit explicit in the breach record: a watts-vs-percent
    // comparison regressed once and must be visible on the evidence itself.
    let observation = json!({"metric":metric,"value":value,"limit":limit,
        "unit":unit,"limitUnit":unit,"measuredUnit":unit});
    if let Some(existing) = state.thresholds.iter_mut()
        .find(|existing| existing.get("metric").and_then(Value::as_str) == Some(metric)) {
        *existing = observation;
    } else {
        state.thresholds.push(observation);
    }
}

/// The one admission path for every recovery. `active` is taken FIRST,
/// exactly as `start` and `finish` take it, so "no run active" and "gate free"
/// are one atomic step and never two observations. A free function so the
/// runtime and the fixture both drive the production path.
fn begin_recovery(inner: &Arc<RuntimeInner>, owner: RecoveryOwner) -> Result<RecoveryFlight, String> {
    let slot = inner.active.lock().map_err(|_| "Stability test lock failed")?;
    if slot.is_some() { return Err(RECOVERY_RUN_ACTIVE.into()); }
    // Still inside the `active` critical section.
    RecoveryFlight::acquire(inner.clone(), owner)
}

impl RuntimeInner {
    /// The start refusal for whatever recovery currently owns the GPU, or
    /// `None` when a run may start. A held gate names its owner, so a boot
    /// recovery is never reported as a tuning revert. A poisoned gate cannot
    /// prove the GPU is free, so it fails closed with the revert wording.
    fn recovery_refusal(&self) -> Option<String> {
        match self.revert_in_flight.lock() {
            Ok(slot) => slot.as_ref().map(RecoveryOwner::start_refusal),
            Err(_) => Some(REVERT_REFUSAL.to_owned()),
        }
    }

    fn target_of(&self, run: &Arc<Run>) -> Value {
        run.state.lock().map(|state| state.target.clone()).unwrap_or(Value::Null)
    }

    fn status_of(&self, run: &Arc<Run>) -> Value {
        let workload = self.workload.as_ref().and_then(|workload| {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| workload.status())).ok()
        }).unwrap_or(Value::Null);
        let Ok(state) = run.state.lock() else { return Value::Null; };
        // Only THIS run's workload is evidence. A controller can retain its
        // last status after a run that never started one; reading it would let
        // a previous TDR/fault leak into an immediate-unavailable window.
        let workload = if state.workload_started { workload } else { Value::Null };
        let evidence = workload_evidence_of(&state.counters());
        let workload_submits = workload_count_opt(&workload, "workloadSubmits")
            .unwrap_or(state.workload_submits).max(state.workload_submits);
        let workload_errors = workload_count_opt(&workload, "workloadErrors")
            .unwrap_or(state.workload_errors).max(state.workload_errors);
        let workload_error = workload.get("workloadError").and_then(Value::as_str)
            .filter(|error| !error.is_empty()).map(str::to_owned).or_else(|| state.workload_error.clone());
        let workload_thread_finished = workload.get("workloadThreadFinished").and_then(Value::as_bool)
            .or(state.workload_thread_finished);
        // Workload health is monotonic: the fake seam (and the real submit
        // thread) only ever adds, so the status reports the larger of the
        // controller value and the last value the run observed.
        let tdr_count = workload_count(&workload, "tdrCount").max(state.tdr_count);
        let artifact_error_count = workload_count(&workload, "artifactErrorCount").max(state.artifact_error_count);
        let artifact_checks = workload_count(&workload, "artifactChecks").max(state.artifact_checks);
        // These three live counters were computed by the workload but never
        // copied through the bridge-visible status, so a live run could not
        // see frames in flight, sweep passes or measured bandwidth.
        let workload_frames_in_flight = workload_count(&workload, "workloadFramesInFlight");
        let workload_sweep_passes = workload_count(&workload, "workloadSweepPasses");
        let workload_bandwidth_bytes_per_sec = workload_count(&workload, "workloadBandwidthBytesPerSec");
        // The legacy counter accumulates issued traffic, not DRAM throughput:
        // publish its basis and the DRAM-comparable unique figure next to it. A
        // workload seam that predates the fields still gets the honest default.
        let workload_bandwidth_basis = workload.get("workloadBandwidthBasis")
            .and_then(Value::as_str).filter(|basis| !basis.is_empty())
            .unwrap_or("issued").to_owned();
        let workload_unique_bytes = workload_count(&workload, "workloadUniqueBytes");
        let workload_unique_bytes_per_sec = workload_count(&workload, "workloadUniqueBytesPerSec");
        let workload_peak_bytes_per_sec = workload_count_opt(&workload, "workloadPeakBytesPerSec")
            .unwrap_or(WORKLOAD_DRAM_PEAK_BYTES_PER_SEC);
        let workload_unique_bytes_exceeds_peak = workload.get("workloadUniqueBytesExceedsPeak")
            .and_then(Value::as_bool)
            .unwrap_or(workload_unique_bytes_per_sec > workload_peak_bytes_per_sec);
        // The probe window is what lets a reader attribute a frozen submit
        // counter to the blocking readback rather than a wedged device.
        let workload_probe_in_flight = workload.get("workloadProbeInFlight")
            .and_then(Value::as_bool).unwrap_or(false);
        let workload_probe_wait_ms = workload_count(&workload, "workloadProbeWaitMs");
        // The cadence and its worst observed wait: an interval-1 window whose
        // readback stalled every submission must be readable as such from the
        // live status and the stored report, not only from a logged counter.
        let workload_probe_interval = workload_count(&workload, "workloadProbeInterval");
        let workload_probe_wait_ms_max = workload_count(&workload, "workloadProbeWaitMsMax");
        // Probe residency: a live reader must be able to tell a DRAM-reach
        // probe from a cache-warm one, so the contract travels on the status.
        let workload_probe_mode = workload.get("workloadProbeMode").and_then(Value::as_str)
            .filter(|mode| !mode.is_empty()).unwrap_or(PROBE_MODE);
        let workload_probe_lag = workload_count_opt(&workload, "workloadProbeLagSubmissions")
            .unwrap_or(PROBE_LAG_SUBMISSIONS);
        let workload_probe_bands = workload_count_opt(&workload, "workloadProbeBandsPerCheck")
            .unwrap_or(PROBE_BANDS_PER_CHECK as u64);
        let workload_probe_targets = workload_count(&workload, "workloadProbeVerificationTargets");
        // One full (target, band) cycle: the coverage unit a rung must read.
        let workload_probe_cycle = workload_count(&workload, "workloadProbeCycleSubmissions");
        let workload_probe_cycle_checks = workload_count(&workload, "workloadProbeCycleChecks");
        // Attribution of the first render-integrity failure (band probe vs
        // exact-ALU oracle, target/band/tick). Absent on a clean run.
        let workload_artifact_failure = workload.get("workloadArtifactFailure")
            .filter(|value| value.is_object()).cloned();
        // Whether this allocation built the exact-ALU oracle. Absent on an idle
        // or legacy seam, which must read as "not measured", never as a pass.
        let workload_probe_compute_oracle = workload.get("workloadProbeComputeOracle")
            .and_then(Value::as_str)
            .filter(|mode| [COMPUTE_ORACLE_MODE, COMPUTE_ORACLE_NOT_MEASURED].contains(mode))
            .unwrap_or(COMPUTE_ORACLE_NOT_MEASURED);
        // The VRAM temperature the sampler already collected, flat next to its
        // source: a memory-clock run that cannot show its own VRAM temperature
        // is missing the evidence the check exists to gather.
        let vram_temp_c = state.metrics.get("vramTempC").and_then(Value::as_f64)
            .filter(|value| value.is_finite());
        let mut status = json!({
            "runId":run.id,
            "state":state.state,
            "target":state.target.clone(),
            "effectiveCadenceMs":state.cadence_ms,
            "effectiveDurationSec":state.duration_sec,
            "sampleCount":state.sample_count,
            "freshSampleCount":state.fresh_sample_count,
            "missingMetrics":state.missing_metrics.clone(),
            "workloadEvidence":evidence,
            "foregroundCount":state.foreground_count,
            "presentEvidenceCount":state.present_evidence_count,
            "utilEvidenceCount":state.util_evidence_count,
            "workloadActive":state.workload_active,
            "workloadStatus":state.workload_status,
            "workloadReason":state.workload_reason.clone(),
            "workloadSubmits":workload_submits,
            "workloadErrors":workload_errors,
            "workloadError":workload_error,
            "workloadThreadFinished":workload_thread_finished,
            "workloadAdapterLuid":state.workload_adapter_luid.clone(),
            "thresholdBreaches":state.threshold_breaches,
            "thresholds":state.thresholds.clone(),
            "thresholdLimits":{"powerW":state.threshold_power_w,"currentTempC":state.threshold_temperature_c},
            "thresholdSources":state.threshold_sources.clone(),
            "thresholdFallback":!state.threshold_fallbacks.is_empty(),
            "thresholdFallbacks":state.threshold_fallbacks.clone(),
            "telemetryStatus":state.telemetry_status,
            "telemetryReason":state.telemetry_reason.clone(),
            "vramTargetBytes":state.vram_target_bytes,
            "vramAllocatedBytes":state.vram_allocated_bytes,
            "vramAllocationComplete":state.vram_allocation_complete,
            "abortReason":state.abort_reason.clone(),
            "abortDetails":state.abort_details.clone(),
            "metrics":state.metrics.clone(),
            "limits":state.limits.clone(),
            "whea":whea_wire(&state.whea),
            "outcome":state.outcome,
            "reason":state.reason.clone(),
            "startedAt":state.started_at.clone(),
            "endedAt":state.ended_at.clone(),
        });
        // Appended outside the literal: two more keys inside it exceed the
        // crate's `json!` macro recursion budget.
        status["wheaWarning"] = whea_warning(&state.whea);
        status["wheaAvailable"] = whea_wire(&state.whea)["available"].clone();
        status["wheaRecords"] = whea_wire(&state.whea)["records"].clone();
        add_curve_evidence(&mut status, &state, &workload);
        status["tdrCount"] = json!(tdr_count);
        status["artifactErrorCount"] = json!(artifact_error_count);
        status["artifactChecks"] = json!(artifact_checks);
        if let Some(coverage) = state.report.as_ref().and_then(|report| report.get("probeCoverage")) {
            status["probeCoverage"] = coverage.clone();
        }
        status["workloadFramesInFlight"] = json!(workload_frames_in_flight);
        status["workloadSweepPasses"] = json!(workload_sweep_passes);
        status["workloadBandwidthBytesPerSec"] = json!(workload_bandwidth_bytes_per_sec);
        status["workloadBandwidthBasis"] = json!(workload_bandwidth_basis);
        status["workloadUniqueBytes"] = json!(workload_unique_bytes);
        status["workloadUniqueBytesPerSec"] = json!(workload_unique_bytes_per_sec);
        status["workloadUniqueBytesBasis"] = json!("unique");
        status["workloadUniqueBytesExceedsPeak"] = json!(workload_unique_bytes_exceeds_peak);
        status["workloadPeakBytesPerSec"] = json!(workload_peak_bytes_per_sec);
        status["workloadProbeInFlight"] = json!(workload_probe_in_flight);
        status["workloadProbeWaitMs"] = json!(workload_probe_wait_ms);
        status["workloadProbeInterval"] = json!(workload_probe_interval);
        status["workloadProbeWaitMsMax"] = json!(workload_probe_wait_ms_max);
        status["vramTempSource"] = state.vram_temp_source.as_deref().map_or(Value::Null, |source| json!(source));
        status["vramTempC"] = vram_temp_c.map_or(Value::Null, |value| json!(value));
        status["workloadProbeMode"] = json!(workload_probe_mode);
        status["workloadProbeLagSubmissions"] = json!(workload_probe_lag);
        status["workloadProbeBandsPerCheck"] = json!(workload_probe_bands);
        status["workloadProbeVerificationTargets"] = json!(workload_probe_targets);
        status["workloadProbeComputeOracle"] = json!(workload_probe_compute_oracle);
        status["workloadProbeCycleSubmissions"] = json!(workload_probe_cycle);
        status["workloadProbeCycleChecks"] = json!(workload_probe_cycle_checks);
        if let Some(failure) = &workload_artifact_failure {
            status["workloadArtifactFailure"] = failure.clone();
        }
        // Publish Sysman and Display evidence; WHEA read failures warn separately.
        status["sysman"] = state.sysman.clone();
        status["driverFaultCount"] = json!(state.whea.get("displayFaultCount")
            .and_then(Value::as_f64).unwrap_or(0.0));
        status["displayFaults"] = state.whea.get("displayFaults").cloned().unwrap_or(Value::Null);
        // Render-process evidence is part of the live status so the Auto-OC
        // runner can fail the row even when the workload counters stayed clean.
        status["renderFaults"] = Value::Array(state.render_faults.clone());
        // Runner ownership is observable but never inheritable: the lease book
        // refuses a revoked generation even if a reloaded renderer replays it.
        status["runnerLease"] = state.runner_lease.as_ref()
            .and_then(|lease| serde_json::to_value(lease).ok()).unwrap_or(Value::Null);
        status["livenessChallenge"] = state.liveness_challenge.as_ref()
            .and_then(|challenge| serde_json::to_value(challenge).ok()).unwrap_or(Value::Null);
        // Unit-explicit threshold evidence: the power gate says whether it was
        // compared in watts or skipped, and every gate names its units.
        status["thresholdUnits"] = state.threshold_units.clone();
        status["powerThreshold"] = state.threshold_power_gate.clone();
        // Read-only TDR verdict for this run. Present on every surface even
        // when the host wired no source, so a gate never has to guess.
        let policy = tdr_policy_view(state.tdr_policy.as_ref());
        status["tdrPolicy"] = policy.clone();
        status["tdrPolicyState"] = policy["state"].clone();
        status["tdrPolicyCode"] = policy["code"].clone();
        status["tdrRebootPending"] = policy["rebootPending"].clone();
        status["tdrPolicyWarning"] = json!(tdr_policy_warning(state.tdr_policy.as_ref()));
        // Revert-on-abort evidence. Present on every status (the run's own
        // decision, its target and the final outcome), so a poller can tell
        // "still reverting" from "reverted" and from a loud failure without
        // unpacking the report.
        status["revertState"] = json!(state.revert.state);
        status["reverted"] = state.revert.reverted.map_or(Value::Null, |reverted| json!(reverted));
        status["revertTarget"] = state.revert.target.map_or(Value::Null, |target| json!(target.as_str()));
        status["revertError"] = state.revert.error.as_deref().map_or(Value::Null, |error| json!(error));
        // The normalized request is echoed on the start reply (including the
        // immediate-report path), so a renderer never has to remember what it
        // asked for or guess the default.
        status["onAbort"] = json!(match state.on_abort {
            Some(RevertTarget::Stock) => "reset-default",
            Some(RevertTarget::Lkg) => "restore-lkg",
            None => "none",
        });
        status["validation"] = json!(state.validation);
        // Verdict taxonomy, additive and opt-in: only a finished run carries
        // it, so a fresh status keeps its exact legacy key set.
        if let Some(class) = &state.verdict_class { status["verdictClass"] = json!(class); }
        if let Some(reasons) = &state.verdict_reasons { status["verdictReasons"] = Value::Array(reasons.clone()); }
        if let Some(summary) = &state.segment_summary { status["segmentSummary"] = summary.clone(); }
        // Autonomous surface, additive and autonomous-only so existing
        // status shapes stay byte-identical: the segment the workload is
        // in, how far into it, and the seed that built the schedule.
        // Per-segment counters the workload status already carries are
        // copied through under their own names; nothing is invented here.
        if state.autonomous {
            let seg = state.segments.last();
            status["mode"] = health_mode(&workload).map_or_else(
                || seg.map_or(Value::Null, |seg| json!(seg.mode.clone())),
                |mode| json!(mode));
            status["segmentIndex"] = workload.get("segmentIndex").and_then(Value::as_u64)
                .or_else(|| workload.get("currentSegmentIndex").and_then(Value::as_u64))
                .map_or_else(|| seg.map_or(Value::Null, |seg| json!(seg.index)), |index| json!(index));
            status["segmentElapsedMs"] = workload.get("segmentElapsedMs").cloned()
                .filter(|value| value.as_f64().is_some_and(f64::is_finite))
                .unwrap_or_else(|| seg.map_or(Value::Null, |seg| json!(seg.segment_elapsed_ms.unwrap_or_else(|| (self.clock.now_ms() - seg.started_ms).max(0.0)))));
            status["scheduleSeed"] = json!(state.schedule_seed);
            if let Some(schedule) = workload.get("autonomousSchedule") {
                status["autonomousSchedule"] = schedule.clone();
            }
            if let Some(map) = workload.as_object() {
                for (key, value) in map {
                    if key.starts_with("segment") && !["segmentIndex", "segmentElapsedMs", "segmentEvidence"].contains(&key.as_str()) {
                        status[key.clone()] = value.clone();
                    }
                }
            }
        }
        status
    }

    fn publish(&self, run: &Arc<Run>) {
        let status = self.status_of(run);
        if status.is_null() { return; }
        let emit = &self.emit;
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| emit(&status)));
    }

    /// The terminal status of the run that finished most recently, if the id
    /// names it. Read while the active slot may be empty or hold a newer run.
    fn finished_status(&self, run_id: &str) -> Option<Value> {
        self.finished.lock().ok().and_then(|slot| slot.clone())
            .filter(|finished| finished.id == run_id)
            .map(|finished| finished.status)
    }

    /// The stored report while its revert is still pending, so a late
    /// `stability-run-cancel` answers the run's own report instead of null.
    fn pending_revert_report(&self, run_id: Option<&str>) -> Option<Value> {
        let finished = self.finished.lock().ok().and_then(|slot| slot.clone())?;
        if run_id.is_some_and(|id| !id.is_empty() && id != finished.id) { return None; }
        (finished.report.get("revertState").and_then(Value::as_str) == Some("pending"))
            .then_some(finished.report)
    }

    /// Publish and retain ONE terminal status. Building it twice could give the
    /// push event and the request surface different live counters (the workload
    /// advances between reads), so the same value is emitted and stored before
    /// the active slot is cleared. A status that could not be built is never
    /// retained.
    fn publish_terminal(&self, run: &Arc<Run>, report: &Value) {
        let status = self.status_of(run);
        if status.is_null() { return; }
        let emit = &self.emit;
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| emit(&status)));
        if let Ok(mut slot) = self.finished.lock() {
            *slot = Some(FinishedRun { id: run.id.clone(), status, report: report.clone() });
        }
    }

    fn tick_body(&self, run: &Arc<Run>) -> TickOutcome {
        let _tick = match run.tick.lock() { Ok(guard) => guard, Err(_) => return TickOutcome::Stop };
        let (finished, started_ms, duration_sec, cadence_ms, device_key, workload_active,
            workload_errors_baseline, state_tdr_count, device_lost_baseline, state_workload_error,
            workload_started) = {
            let Ok(state) = run.state.lock() else { return TickOutcome::Stop; };
            if state.finished { return TickOutcome::Stop; }
            // A WebView2 process fault recorded by the host is authoritative:
            // the next tick must finish with `render-fault` (a UI-process
            // gap, never a display driver failure), never race the duration
            // check into a clean completion.
            if !state.render_faults.is_empty() && !state.render_fault_acknowledged {
                return TickOutcome::Finish("aborted", Some("render-fault".into()));
            }
            (state.finished, state.started_ms, state.duration_sec, state.cadence_ms,
                state.target.get("deviceKey").and_then(Value::as_str).map(str::to_owned),
                state.workload_active, state.workload_errors_baseline, state.tdr_count,
                state.device_lost_baseline, state.workload_error.clone(), state.workload_started)
        };
        if finished { return TickOutcome::Stop; }
        let Some(device_key) = device_key else {
            // The durable key is gone. A device-loss/TDR signal already recorded
            // earlier in this run outranks the generic "unavailable" outcome:
            // the report names the hardware event instead of a vanished adapter.
            return self.unavailable_outcome(run, IMMEDIATE_UNAVAILABLE, 0,
                state_tdr_count, device_lost_baseline, state_workload_error.as_deref());
        };
        // Workload health comes before duration sampling: a removed device or a
        // corrupted probe is a failure even if the clock says the run is done.
        // The counters live on the workload status, which is the seam a fake
        // workload uses to inject a TDR or an artifact mismatch.
        let health = if workload_started {
            self.workload.as_ref().map(|workload| {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| workload.status()))
            }).and_then(Result::ok).unwrap_or(Value::Null)
        } else { Value::Null };
        let observed_tdr = workload_count(&health, "tdrCount");
        let observed_artifacts = workload_count(&health, "artifactErrorCount");
        let observed_checks = workload_count(&health, "artifactChecks");
        let observed_submits = workload_count(&health, "workloadSubmits");
        let observed_errors = workload_count(&health, "workloadErrors");
        let observed_hangs = workload_count(&health, "workloadHangs");
        let observed_thread_finished = health.get("workloadThreadFinished")
            .and_then(Value::as_bool).unwrap_or(false);
        // A probe readback is asynchronous now (ordered copies, a polled query
        // and a map only after it signals), so it no longer freezes the submit
        // thread. The window is still published because a driver whose `Map`
        // waits anyway - and a readback marked overdue - must be attributable
        // to the probe rather than read as an unexplained freeze.
        let probe_in_flight = health.get("workloadProbeInFlight")
            .and_then(Value::as_bool).unwrap_or(false);
        let probe_wait_ms = workload_count(&health, "workloadProbeWaitMs");
        // A device that stops retiring work is NOT a TDR: it gets its own
        // reason so the UI can say the GPU stopped retiring work.
        if observed_hangs > 0 {
            if let Ok(mut state) = run.state.lock() {
                state.abort_reason = Some("workload-hung".into());
                state.workload_status = "unavailable";
                state.workload_active = false;
                state.workload_reason = Some("the stability workload stopped retiring work".into());
                state.artifact_checks = state.artifact_checks.max(observed_checks);
            }
            self.publish(run);
            return TickOutcome::Finish("aborted", Some("workload-hung".into()));
        }
        // A dead or failing submit thread is a CAUSE, not a stall. The stall
        // watchdog below can only see "the counters stopped moving", and it runs
        // first in the old order, so a thread that exited (or a workload that
        // reported errors) was reported as `workload-stalled` while the actual
        // driver error text never left the submit thread's stderr. Health wins
        // here, before the watchdog can label it: a finished thread aborts as
        // `workload-error` and its error text is carried into the report.
        //
        // A TDR and a render-integrity mismatch still outrank it (they are
        // hardware evidence, and `workload_abort_reason` ranks them above the
        // exit), and a monitor-only run has no workload to fail by design.
        if let Some(reason) = workload_abort_reason(
            observed_tdr, observed_artifacts, workload_active,
            observed_thread_finished, observed_errors > workload_errors_baseline)
        {
            let workload_error = health.get("workloadError").and_then(Value::as_str)
                .filter(|error| !error.is_empty()).map(error_limit);
            if let Ok(mut state) = run.state.lock() {
                state.tdr_count = state.tdr_count.max(observed_tdr);
                state.artifact_error_count = state.artifact_error_count.max(observed_artifacts);
                state.artifact_checks = state.artifact_checks.max(observed_checks);
                state.workload_errors = state.workload_errors.max(observed_errors);
                if let Some(error) = workload_error.clone() {
                    state.workload_error = Some(error);
                }
                if observed_thread_finished { state.workload_thread_finished = Some(true); }
                // The submit thread has stopped (or this abort is about to stop
                // it); never advertise it as active.
                state.workload_active = false;
                state.workload_status = "unavailable";
                if state.workload_reason.is_none() {
                    state.workload_reason = Some(workload_error.unwrap_or_else(|| match reason {
                        "tdr" => "the stability workload stopped on a device-removed event".into(),
                        "artifact-error" => "the stability workload stopped on a render-integrity mismatch".into(),
                        _ => "the stability workload stopped before the run finished".into(),
                    }));
                }
                // abortDetails stays untouched: the counters are top-level
                // fields and the status type does not describe duplicated keys.
                state.abort_reason = Some(reason.into());
            }
            self.publish(run);
            return TickOutcome::Finish("aborted", Some(reason.into()));
        }
        // Progress-stall watchdog. A healthy workload advances BOTH counters:
        // submissions issued and probe readbacks completed. Neither moving for
        // N consecutive ticks means the submit thread is wedged, not merely
        // slow, so the run cannot be claimed clean. A single stalled tick never
        // fails, and a monitor-only run has no workload by design.
        //
        // The render-integrity probe is the one exception, and only while it is
        // a healthy one: the workload publishes its map window (and, for a
        // readback that has outstayed its budget, the readback's own issue
        // time, so the wait reads past the budget). A probe still inside
        // PROBE_BUDGET_MS is exempt; past it the probe is wedged - the GPU is
        // no longer producing readbacks - and the run aborts as a stall
        // exactly as a frozen submitter does.
        //
        // N is 3 at the normal cadence and 2 below 400 ms (floor 2 at the
        // 250 ms minimum), so the wall-clock window stays under ~1.2 s.
        let stall_limit = if cadence_ms >= 400 { 3 } else { 2 };
        let workload_stalled = if workload_active {
            if let Ok(mut state) = run.state.lock() {
                state.artifact_checks = state.artifact_checks.max(observed_checks);
                let submits_advanced = observed_submits > state.last_workload_submits;
                let checks_advanced = observed_checks > state.last_artifact_checks;
                // A probe inside its budget is a queue drain, not a wedge: the
                // blocking Map holds the submit thread for the whole readback,
                // so neither counter can move until it returns. Refresh the
                // baselines and skip this tick. Past the budget the probe is
                // wedged (a Map that never returns) and the normal stall path
                // still aborts the run.
                let probe_draining = probe_in_flight && probe_wait_ms < PROBE_BUDGET_MS;
                if probe_draining {
                    state.last_workload_submits = state.last_workload_submits.max(observed_submits);
                    state.last_artifact_checks = state.last_artifact_checks.max(observed_checks);
                    false
                } else if submits_advanced || checks_advanced {
                    state.last_workload_submits = state.last_workload_submits.max(observed_submits);
                    state.last_artifact_checks = state.last_artifact_checks.max(observed_checks);
                    state.stalled_ticks = 0;
                    false
                } else {
                    state.stalled_ticks = state.stalled_ticks.saturating_add(1);
                    state.stalled_ticks >= stall_limit
                }
            } else { false }
        } else { false };
        if workload_stalled {
            if let Ok(mut state) = run.state.lock() {
                state.abort_reason = Some("workload-stalled".into());
                state.workload_status = "unavailable";
                state.workload_active = false;
                if state.workload_reason.is_none() {
                    state.workload_reason = Some("the stability workload stopped submitting work".into());
                }
            }
            self.publish(run);
            return TickOutcome::Finish("aborted", Some("workload-stalled".into()));
        }
        let now = self.clock.now_ms();
        if now - started_ms >= duration_sec as f64 * 1000.0 {
            let whea = self.whea.as_ref().map(|whea| whea.snapshot()).unwrap_or_else(|| json!({}));
            let abort = if let Ok(mut state) = run.state.lock() {
                state.whea = merge_whea(&state.whea, &whea);
                let count = whea_error_count(&state.whea);
                let delta = (count - state.whea_baseline_count).max(0.0);
                let abort = abort_reason_for(None, delta);
                if let Some(reason) = abort {
                    state.abort_reason = Some(reason.into());
                    state.abort_details = json!({"wheaErrorCount":count,"wheaDelta":delta,"whea":state.whea.clone()});
                }
                abort
            } else { None };
            return abort.map(|reason| TickOutcome::Finish("aborted", Some(reason.into())))
                .unwrap_or(TickOutcome::Finish("completed", None));
        }

        let (state_tdr_count, device_lost_baseline) = run.state.lock()
            .map(|state| (state.tdr_count, state.device_lost_baseline)).unwrap_or((0, 0));
        let health_error = health.get("workloadError").and_then(Value::as_str)
            .filter(|error| !error.is_empty());
        let Some(live) = (self.resolve_target)(&device_key) else {
            return self.unavailable_outcome(run, DEVICE_CHANGED, observed_tdr,
                state_tdr_count, device_lost_baseline, health_error);
        };
        if !target_has_key(&live, &device_key) {
            return self.unavailable_outcome(run, DEVICE_CHANGED, observed_tdr,
                state_tdr_count, device_lost_baseline, health_error);
        }
        let target = {
            let Ok(mut state) = run.state.lock() else { return TickOutcome::Stop; };
            let mut target = state.target.clone();
            if !target.is_object() { target = json!({}); }
            target["id"] = live.get("id").and_then(Value::as_i64).map(|id| json!(id)).unwrap_or(Value::Null);
            target["name"] = live.get("name").filter(|value| !value.is_null()).cloned()
                .or_else(|| state.target.get("name").filter(|value| !value.is_null()).cloned())
                .unwrap_or(Value::Null);
            target["deviceKey"] = json!(device_key);
            state.target = target.clone();
            target
        };

        let data = (self.sample_target)(&target);
        let engine_detail = std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || (self.engine_detail)(&target))).unwrap_or(Value::Null);
        let received_ms = self.clock.now_ms();
        let contract_clock = ContractClock { ms: received_ms, iso: self.clock.now_iso() };
        let normalized = normalize_stability_sample(&data, Some(&json!(received_ms)), &contract_clock)
            .unwrap_or_else(|error| fallback_sample(received_ms, &error));

        let whea = self.whea.as_ref().map(|whea| whea.snapshot()).unwrap_or_else(|| json!({}));
        let mut abort_reason = None;
        if let Ok(mut state) = run.state.lock() {
            let source = normalized.get("sample").cloned().unwrap_or_else(|| json!({}));
            let mut metrics = metrics_of(&source, &normalized);
            if let Some(source) = metrics.get("vramTempSource").and_then(Value::as_str) {
                state.vram_temp_source = Some(source.to_owned());
            }
            if let (Some(level), Some(clock)) = (health.get("workloadLevel").and_then(Value::as_str).and_then(sweep_level), metrics.get("gpuClockMhz").and_then(Value::as_f64).filter(|v| v.is_finite())) {
                state.curve_coverage.observe(level, clock);
                let seq = state.sample_count;
                record_curve_sample(&mut state.curve_samples, seq, level, clock);
            }
            if let Some((mode, elapsed)) = record_autonomous_segment(&mut state, &health, &metrics, &normalized, &engine_detail, received_ms) {
                metrics["currentMode"] = json!(mode);
                metrics["segmentElapsedMs"] = json!(elapsed);
            }
            state.metrics = metrics.clone();
            {
                // One `deref_mut` for both maps: two field borrows through the
                // guard would be rejected as overlapping.
                let RunState { engine_peaks, node_peaks, metric_stats, .. } = &mut *state;
                record_engine_peaks(engine_peaks, node_peaks, &engine_detail);
                record_metric_aggregates(metric_stats, &metrics);
            }
            record_util_diagnostics(&mut state, &data, &normalized);
            state.whea = merge_whea(&state.whea, &whea);
            state.sample_count += 1;
            let read_error = normalized.get("readError").and_then(Value::as_str).filter(|text| !text.is_empty());
            let received = normalized.get("sampledAtMs").and_then(Value::as_f64).unwrap_or(received_ms);
            let age = (received_ms - received).max(0.0);
            if read_error.is_none() && age <= 1000.0f64.max(cadence_ms as f64 * 2.5) { state.fresh_sample_count += 1; }
            if normalized.get("foreground") == Some(&Value::Bool(true)) { state.foreground_count += 1; }
            if normalized.get("present") == Some(&Value::Bool(true)) { state.present_evidence_count += 1; }
            if normalized.get("utilPct").and_then(Value::as_f64).is_some_and(|value| value >= 10.0) {
                state.util_evidence_count += 1;
            }
            if read_error.is_some() { push_missing(&mut state.missing_metrics, "telemetry"); }
            if normalized.get("temperatureC").is_none_or(|value| value.is_null()) { push_missing(&mut state.missing_metrics, "temperature"); }
            if normalized.get("powerW").is_none_or(|value| value.is_null()) { push_missing(&mut state.missing_metrics, "power"); }
            // Live driver-error lane. A sample flagged by the host (identity
            // mismatch or an IGCL DEVICE_LOST read) is a driver error; a plain
            // missing sample only becomes one after this run has seen a clean,
            // identity-matched sample. Missing before that baseline is "not
            // measured", never a hardware fault.
            let driver_error = normalized.get("driverError") == Some(&Value::Bool(true));
            if driver_error { state.driver_error_count += 1; }
            if data.get("sampleMissing") == Some(&Value::Bool(true)) {
                if state.identity_baseline { state.driver_error_count += 1; }
            } else if !driver_error {
                state.identity_baseline = true;
            }
            let temperature = normalized.get("temperatureC").and_then(Value::as_f64);
            let power = normalized.get("powerW").and_then(Value::as_f64);
            let thermal_limit = state.threshold_temperature_c;
            // `None` means the power gate was deliberately skipped because no
            // watt threshold could be derived. Absence is not a breach.
            let power_limit = state.threshold_power_w;
            if thermal_limit.is_finite() && temperature.is_some_and(|value| value > thermal_limit) {
                state.threshold_breaches += 1;
                if let Some(value) = temperature {
                    record_threshold(&mut state, "tempC", value, thermal_limit, "C");
                }
            }
            if let Some(power_limit) = power_limit {
                if power.is_some_and(|value| value > power_limit) {
                    state.threshold_breaches += 1;
                    if let Some(value) = power {
                        record_threshold(&mut state, "powerW", value, power_limit, "W");
                    }
                }
            }
            let whea_count = whea_error_count(&state.whea);
            let whea_delta = (whea_count - state.whea_baseline_count).max(0.0);
            abort_reason = abort_reason_for(temperature, whea_delta);
            if let Some(reason) = abort_reason {
                state.abort_reason = Some(reason.into());
                state.abort_details = match reason {
                    "gpu-temperature" => json!({"temperatureC":temperature,"wheaErrorCount":whea_error_count(&state.whea),
                        "whea":state.whea.clone()}),
                    "whea" => json!({"wheaErrorCount":whea_count,"wheaDelta":whea_delta,"whea":state.whea.clone()}),
                    _ => Value::Null,
                };
            }
            if abort_reason.is_none() {
                let sysman = self.sysman.as_ref().map(|lane| lane.snapshot()).unwrap_or_else(|| json!({}));
                state.sysman = merge_objects(&state.sysman, &sysman);
                // A DXGI TDR is the primary device-loss reason; a Display
                // driver-fault or Sysman reset is only used when no TDR exists.
                let workload_tdr = if workload_started {
                    self.workload.as_ref()
                        .and_then(|workload| std::panic::catch_unwind(
                            std::panic::AssertUnwindSafe(|| workload.status())).ok())
                        .map(|status| workload_count(&status, "tdrCount"))
                        .unwrap_or(0)
                } else { 0 };
                state.tdr_count = state.tdr_count.max(workload_tdr as u64);
                if state.tdr_count == 0 {
                    let sysman_fault = sysman_fault_reason(&state.sysman);
                    let display_faults = state.whea.get("displayFaultCount")
                        .and_then(Value::as_f64).unwrap_or(0.0);
                    if let Some(reason) = sysman_fault {
                        abort_reason = Some(reason);
                        state.abort_reason = Some(reason.into());
                        state.abort_details = json!({
                            "bdf": state.sysman.get("bdf").cloned().unwrap_or(Value::Null),
                            "reset": state.sysman.get("reset").cloned().unwrap_or(Value::Null),
                            "repaired": state.sysman.get("repaired").cloned().unwrap_or(Value::Null),
                            "memory": state.sysman.get("memory").cloned().unwrap_or(Value::Null),
                            "sysman": state.sysman.clone(),
                        });
                    } else if display_faults > 0.0 {
                        abort_reason = Some("driver-fault");
                        state.abort_reason = Some("driver-fault".into());
                        state.abort_details = json!({
                            "displayFaultCount": display_faults,
                            "displayFaults": state.whea.get("displayFaults").cloned().unwrap_or(Value::Null),
                        });
                    }
                }
            }
        }
        self.publish(run);
        if let Some(reason) = abort_reason {
            return TickOutcome::Finish("aborted", Some(reason.into()));
        }
        let ended = self.clock.now_ms();
        if ended - started_ms >= duration_sec as f64 * 1000.0 { TickOutcome::Finish("completed", None) }
        else { TickOutcome::Continue }
    }

    /// Finish a run whose target disappeared. The requested outcome is
    /// `unavailable`, but any device-loss evidence recorded for THIS run makes
    /// it `aborted`/`tdr`: a TDR must never be filed as vanished data.
    fn unavailable_outcome(&self, run: &Arc<Run>, reason: &'static str, observed_tdr: u64,
        tdr_count: u64, device_lost_baseline: u64, workload_error: Option<&str>) -> TickOutcome {
        // `tdr_count` already carries the observed value at the call sites that
        // read it; `max` keeps a value recorded earlier in the run.
        let tdr_count = tdr_count.max(observed_tdr);
        // Record the no-revert disposition before any escalation rewrites the
        // reason to "tdr". This is the actual tick -> finish handoff.
        if let Ok(mut state) = run.state.lock() {
            if matches!(reason, IMMEDIATE_UNAVAILABLE | DEVICE_CHANGED) {
                state.no_revert_window = true;
            }
        }
        let escalate = tdr_count > 0
            || device_lost_during_apply() > device_lost_baseline
            || workload_error.is_some_and(mentions_device_loss);
        if !escalate { return TickOutcome::Finish("unavailable", Some(reason.into())); }
        if let Ok(mut state) = run.state.lock() {
            state.tdr_count = state.tdr_count.max(tdr_count);
            state.abort_reason = Some("tdr".into());
            if state.workload_active {
                state.workload_active = false;
                state.workload_status = "unavailable";
                if state.workload_reason.is_none() {
                    state.workload_reason = Some("the stability workload stopped on a device-removed event".into());
                }
            }
        }
        self.publish(run);
        TickOutcome::Finish("aborted", Some("tdr".into()))
    }

    fn finish(&self, run: &Arc<Run>, outcome: &'static str, reason: Option<String>) -> Value {
        let _tick = match run.tick.lock() { Ok(guard) => guard, Err(_) => return Value::Null };
        // A second finish (cancel after the loop already finished) must return
        // the stored report without stopping the workload again.
        if let Ok(state) = run.state.lock() {
            if state.finished { return state.report.clone().unwrap_or(Value::Null); }
        }
        // The caller's own reason, before late evidence can rewrite it. An
        // unavailable/device-changed window never performed a tuning write.
        let requested_reason = reason.clone();
        let latest_whea = self.whea.as_ref().map(|whea| whea.snapshot()).unwrap_or_else(|| json!({}));
        let (workload_active, errors_baseline, device_lost_baseline, state_tdr_count, state_workload_reason,
            on_abort, validation, device_key, workload_started, no_revert_window) =
            run.state.lock()
                .map(|state| (state.workload_active, state.workload_errors_baseline,
                    state.device_lost_baseline, state.tdr_count, state.workload_reason.clone(),
                    state.on_abort, state.validation,
                    state.target.get("deviceKey").and_then(Value::as_str).map(str::to_owned),
                    state.workload_started, state.no_revert_window))
                .unwrap_or((false, 0, device_lost_during_apply(), 0, None, None, false, None, false, false));
        // Pre-stop health is the only place "finished early" is distinguishable
        // from the stop this function is about to perform.
        let pre_stop = if workload_started {
            self.workload.as_ref()
                .map(|workload| std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| workload.status())))
                .and_then(Result::ok).unwrap_or(Value::Null)
        } else { Value::Null };
        let pre_stop_thread_finished = pre_stop.get("workloadThreadFinished")
            .and_then(Value::as_bool).unwrap_or(false);
        let pre_stop_errors = workload_count(&pre_stop, "workloadErrors");
        let whea_stop = match self.whea.as_ref() {
            Some(whea) => match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| whea.stop())) {
                Ok(Ok(value)) => value,
                Ok(Err(error)) => whea_process_failure(&error),
                Err(_) => whea_process_failure("WHEA monitor failed"),
            },
            None => json!({}),
        };
        // Stop the workload before the report: the post-stop snapshot is the
        // authoritative counter state, including anything raised while stopping
        // (pinned by `the_report_uses_the_post_stop_workload_snapshot`).
        //
        // `stop()` joins the submit thread through `join_with_deadline` (2 s),
        // then detaches a wedged thread instead of blocking the report. The
        // post-stop snapshot is read after that bounded wait, so the
        // late-counter contract above still holds; a detached thread is
        // reported as `workloadThreadDetached` and never as finished.
        let cleanup_started = Instant::now();
        let mut cleanup_error = None;
        // Stop the read-only fault lanes before the report: their stop-time
        // snapshots are the last observation and must reach the verdict.
        let sysman_stop = match self.sysman.as_ref() {
            Some(lane) => match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| lane.stop())) {
                Ok(Ok(value)) => value,
                Ok(Err(error)) => json!({"available":false,"checked":true,"error":error_limit(&error)}),
                Err(_) => json!({"available":false,"checked":true,"error":"Sysman monitor failed"}),
            },
            None => json!({}),
        };
        if let Some(workload) = self.workload.as_ref() {
            if let Err(error) = std::panic::catch_unwind(
                std::panic::AssertUnwindSafe(|| workload.stop()))
                .unwrap_or_else(|_| Err("stability workload failed".into()))
            {
                cleanup_error = Some(error);
            }
        }
        let finish_cleanup_ms = cleanup_started.elapsed().as_millis() as u64;
        let workload_snapshot = if workload_started {
            self.workload.as_ref()
                .map(|workload| std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| workload.status())))
                .and_then(Result::ok).unwrap_or(Value::Null)
        } else { Value::Null };
        let observed_tdr = workload_count(&workload_snapshot, "tdrCount");
        let observed_artifacts = workload_count(&workload_snapshot, "artifactErrorCount");
        let observed_checks = workload_count(&workload_snapshot, "artifactChecks");
        let observed_errors = workload_count(&workload_snapshot, "workloadErrors");
        let workload_error = workload_snapshot.get("workloadError").and_then(Value::as_str)
            .filter(|error| !error.is_empty()).map(error_limit);
        // A stress counter or an early workload stop observed only at finish
        // still fails a "completed" run; an explicit cancel/unavailable keeps
        // its own outcome.
        let early_finish = workload_active
            && (pre_stop_thread_finished || pre_stop_errors > errors_baseline);
        let observed_reason = if observed_tdr > 0 { Some("tdr") }
            else if observed_artifacts > 0 { Some("artifact-error") }
            else if workload_count(&workload_snapshot, "workloadHangs") > 0 { Some("workload-hung") }
            else if early_finish { Some("workload-error") }
            else { None };
        // A completed window is failed by evidence found only at the end-of-window
        // probe. A window the runner cancelled keeps its "cancelled" outcome (an
        // explicit cancel is pinned), but the late artifact/TDR counters are
        // merged first, so the runner can still fail the row.
        let mut outcome = if outcome == "completed" && observed_reason.is_some() { "aborted" } else { outcome };
        let mut reason = if outcome == "aborted" && reason.is_none() {
            observed_reason.map(str::to_owned).or(reason)
        } else {
            reason
        };
        // A device-removed event outranks an "unavailable" outcome: a vanished
        // device is a TDR to report, never missing data to write off. Evidence
        // is the run's own counters, growth of the process-wide device-lost
        // lane, or a device-removal reason already recorded for this run.
        let tdr_evidence = observed_tdr > 0 || state_tdr_count > 0
            || device_lost_during_apply() > device_lost_baseline
            || reason.as_deref().is_some_and(mentions_device_loss)
            || workload_error.as_deref().is_some_and(mentions_device_loss)
            || state_workload_reason.as_deref().is_some_and(mentions_device_loss);
        if outcome == "unavailable" && tdr_evidence {
            outcome = "aborted";
            reason = Some("tdr".into());
        }
        let workload_failed = observed_reason.is_some() || cleanup_error.is_some();
        {
            let Ok(mut state) = run.state.lock() else { return Value::Null; };
            if state.finished { return state.report.clone().unwrap_or(Value::Null); }
            state.whea = merge_whea(&state.whea, &latest_whea);
            if !sysman_stop.as_object().is_some_and(|object| object.is_empty()) {
                state.sysman = merge_objects(&state.sysman, &sysman_stop);
            }
            // The stop-time refresh is the LAST observation: a WHEA record
            // raised while the workload stopped must reach the verdict.
            state.whea = merge_whea(&state.whea, &whea_stop);
            state.finished = true;
            state.state = if outcome == "aborted" { "aborted" } else { "completed" };
            state.outcome = Some(outcome);
            state.reason = reason;
            state.tdr_count = state.tdr_count.max(observed_tdr);
            state.artifact_error_count = state.artifact_error_count.max(observed_artifacts);
            state.artifact_checks = state.artifact_checks.max(observed_checks);
            state.workload_errors = state.workload_errors.max(observed_errors);
            state.workload_submits = state.workload_submits.max(workload_count(&workload_snapshot, "workloadSubmits"));
            if let Some(finished) = workload_snapshot.get("workloadThreadFinished").and_then(Value::as_bool) {
                state.workload_thread_finished = Some(finished);
            }
            if let Some(error) = &workload_error { state.workload_error = Some(error_limit(error)); }
            if workload_failed {
                // A stopped or failed submit thread is never advertised active.
                state.workload_active = false;
                state.workload_status = "unavailable";
                if state.workload_reason.is_none() {
                    state.workload_reason = Some(match observed_reason {
                        Some("tdr") => "the stability workload stopped on a device-removed event".into(),
                        Some("artifact-error") => "the stability workload stopped on a render-integrity mismatch".into(),
                        _ => "the stability workload stopped before the run finished".into(),
                    });
                }
            }
            // Late evidence is the cause; the tick watchdog's label is only
            // the symptom. A run aborted as `workload-stalled` whose post-stop
            // snapshot carries a TDR/artifact/hang/exit is re-labelled here,
            // and the displayed reason is rewritten with it so the report never
            // shows a stall next to a removed device.
            if outcome == "aborted" {
                let current = state.abort_reason.clone();
                let upgraded = upgrade_abort_reason(current.as_deref(), observed_reason);
                if upgraded.as_deref() != current.as_deref() {
                    state.reason = upgraded.clone();
                }
                state.abort_reason = upgraded;
            }
            state.ended_at = Some(self.clock.now_iso());
        }

        let mut revert_plan = None;
        let mut validation_passed = false;
        let report = {
            let Ok(mut state) = run.state.lock() else { return Value::Null; };
            let elapsed_sec = (self.clock.now_ms() - state.started_ms).max(0.0) / 1000.0;
            let seconds = if elapsed_sec > 0.0 { elapsed_sec } else { state.duration_sec as f64 };
            let checks_per_sec = if seconds > 0.0 { state.artifact_checks as f64 / seconds } else { 0.0 };
            let whea_count = whea_error_count(&state.whea);
            let whea_delta = (whea_count - state.whea_baseline_count).max(0.0);
            let display_faults = state.whea.get("displayFaultCount").and_then(Value::as_f64).unwrap_or(0.0);
            // A fault found only in the stop-time snapshots still names its
            // reason, unless a stronger reason was already recorded.
            if state.reason.is_none() {
                if let Some(reason) = sysman_fault_reason(&state.sysman) {
                    state.reason = Some(reason.into());
                } else if display_faults > 0.0 {
                    state.reason = Some("driver-fault".into());
                }
            }
            // A cancelled run keeps the user's reason; the stop-time WHEA
            // record still lands in the counters and the verdict fields.
            if outcome != "aborted" && outcome != "cancelled" {
                state.reason = append_whea_reason(state.reason.clone(), whea_delta);
            }
            // Autonomous segment evidence is built BEFORE the verdict so
            // the classifier itself enforces fail-closed segment outcomes:
            // a failed segment aborts, an inconclusive one can never pass.
            // The hard gate names the segment the abort landed in.
            let hard_gate = state.abort_reason.as_deref().and_then(segment_gate_for_abort)
                .or_else(|| state.reason.as_deref().and_then(segment_gate_for_abort))
                .or_else(|| observed_reason.and_then(segment_gate_for_abort))
                .or_else(|| (whea_delta > 0.0).then_some("whea"));
            let segment_evidence = autonomous_evidence(&state, &workload_snapshot, hard_gate, self.clock.now_ms());
            let mut verdict_input = json!({
                "sampleCount":state.sample_count,
                "freshSampleCount":state.fresh_sample_count,
                "missingMetrics":state.missing_metrics.clone(),
                "workloadActive":state.workload_active,
                "foregroundCount":state.foreground_count,
                "presentEvidenceCount":state.present_evidence_count,
                "utilEvidenceCount":state.util_evidence_count,
                "driverErrorCount":state.driver_error_count,
                "thresholdBreaches":state.threshold_breaches,
                "thresholds":state.thresholds.clone(),
                // The verdict uses the run's WHEA DELTA. A pre-existing error
                // record (baseline == lifetime total) must not turn a clean run
                // into a warning; only new entries during this run can.
                "wheaErrorCount":whea_delta,
                // The Sysman lane is absent in some hosts; absence is not a
                // failure. A lane that ran but could not read is "not verified".
                // An interface the driver does not implement is explicitly
                // supported=false at the lane level, and must not fail the run.
                "sysmanAvailable":state.sysman.as_object().is_none_or(|object| object.is_empty())
                    || state.sysman.get("available")!=Some(&Value::Bool(false))
                    || state.sysman.get("status")==Some(&json!("unsupported")),
                "sysmanUnsupported":state.sysman.get("status")==Some(&json!("unsupported")),
                "sysmanResetRequired":state.sysman.get("requiresReset")==Some(&Value::Bool(true)),
                "sysmanMemoryDegraded":state.sysman.get("memoryDegraded")==Some(&Value::Bool(true)),
                "driverFaultCount":state.whea.get("displayFaultCount").and_then(Value::as_f64).unwrap_or(0.0),
                "artifactChecks":state.artifact_checks,
                // The live TDR backstop: a run that recorded a device-removed
                // event can never be classified as a pass, even when the
                // device key became unresolvable and no other evidence lane
                // (WHEA/Sysman/counters) fired.
                "tdrCount":state.tdr_count,
                // Render faults are host evidence: the ack only suppresses
                // the forced abort, so the taxonomy still sees them and can
                // never call such a window a pass.
                "renderFaultCount":state.render_faults.len(),
                "allocationComplete":state.vram_allocation_complete,
                "outcomeHint":outcome,
                "cancelled":outcome=="cancelled",
                "aborted":outcome=="aborted",
                "unavailable":outcome=="unavailable",
            });
            if state.autonomous { verdict_input["segmentEvidence"] = segment_evidence.clone(); }
            let mut verdict = classify_stability_run(&verdict_input);
            // ---- Host load gate -------------------------------------------------
            // A supervised window only promotes the tuning it exercised when the
            // window actually loaded the card. The renderer has its own floors,
            // but it is not sufficient: the host is what records the last-known-
            // good tuple and completes the manual-apply lease, so a hole here is
            // a hole in the tuning journal even when every UI surface is
            // correct (an older renderer, another caller, or a report read
            // offline all skip that gate).
            //
            // The interval-1 blocking probe made this real: ~83 % of cycles were
            // a stalled readback, the card idled at ~52 W, frames in flight fell
            // under two and the run still classified as "passed", recording an
            // LKG and clearing the lease on a GPU nobody had stressed.
            //
            // The gate only rewrites a verdict that would otherwise PASS: a run
            // already failed by a TDR, a WHEA record or a threshold keeps its own
            // (stronger) reason.
            if validation && verdict["outcome"] == json!("passed") {
                let checks = state.artifact_checks.max(observed_checks);
                // The decision uses the raw rate shared with the report, never a display-rounded value.
                let unique_bytes_per_sec = workload_count(&workload_snapshot, "workloadUniqueBytesPerSec");
                // The plan's own unique-bytes rate travels with the workload
                // status, so the byte floor is a RATIO of what this window was
                // supposed to deliver. A status without it reads as a zero plan
                // and fails the ratio (fail-closed, never a free pass).
                let plan_bytes_per_sec = workload_count_opt(
                    &workload_snapshot, "workloadPlanUniqueBytesPerSec").unwrap_or(0);
                let frames_in_flight = workload_count(&workload_snapshot, "workloadFramesInFlight");
                // The measured load of the card itself: the window's own mean
                // board power against the limit it was APPLIED with, and its
                // mean utilization. Checks and queued submissions can both be
                // satisfied by a lightly loaded card; power and utilization
                // cannot.
                let load = ValidationLoad {
                    artifact_checks: checks,
                    plan_intensity_fraction: if (state.load_profile == WorkloadProfile::CurveSweep
                        && workload_snapshot.get("workloadProfile").and_then(Value::as_str) == Some("curve-sweep"))
                        || (state.autonomous
                        && workload_snapshot.get("workloadProfile").and_then(Value::as_str) == Some("autonomous")) {
                        workload_snapshot.get("workloadPlanIntensity").and_then(Value::as_f64)
                            .filter(|value| value.is_finite() && (0.25..=1.0).contains(value)).unwrap_or(1.0)
                    } else { 1.0 },
                    checks_per_sec,
                    unique_bytes_per_sec: unique_bytes_per_sec as f64,
                    plan_bytes_per_sec: plan_bytes_per_sec as f64,
                    frames_in_flight: frames_in_flight as f64,
                    mean_power_w: metric_mean(&state.metric_stats, "powerW"),
                    power_limit_w: state.threshold_power_w,
                    mean_util_pct: metric_mean(&state.metric_stats, "gpuUtilPct"),
                };
                if let Some(floor) = validation_load_gate(&load) {
                    verdict["outcome"] = json!("aborted");
                    state.abort_reason = Some(WORKLOAD_NOT_STRESSING.into());
                    state.reason = Some(WORKLOAD_NOT_STRESSING.into());
                    state.abort_details = json!({
                        "kind": WORKLOAD_NOT_STRESSING,
                        "failedFloor": floor,
                        "checks": checks,
                        "checksPerSec": (checks_per_sec * 100.0).round() / 100.0,
                        "elapsedSec": (elapsed_sec * 10.0).round() / 10.0,
                        "windowSec": state.duration_sec,
                        "workloadUniqueBytesPerSec": unique_bytes_per_sec,
                        "workloadPlanUniqueBytesPerSec": plan_bytes_per_sec,
                        "workloadFramesInFlight": frames_in_flight,
                        "meanPowerW": load.mean_power_w,
                        "powerLimitW": load.power_limit_w,
                        "meanUtilPct": load.mean_util_pct,
                        "required": {
                            "checks": VALIDATION_MIN_ARTIFACT_CHECKS,
                            "checksPerSec": VALIDATION_MIN_CHECKS_PER_SEC,
                            "workloadUniqueBytesRatioToPlan": VALIDATION_MIN_UNIQUE_PLAN_RATIO,
                            "workloadFramesInFlight": VALIDATION_MIN_FRAMES_IN_FLIGHT,
                            "meanPowerFraction": VALIDATION_MIN_POWER_FRACTION,
                            "meanUtilPct": VALIDATION_MIN_UTIL_PCT,
                        },
                    });
                }
            }
            // The classifier's `tdrCount` branch is the last live backstop: a
            // device-removed event that only the run state recorded still makes
            // the run aborted. Name it, so a report never carries a nameless
            // abort once the counter has left the workload snapshot.
            if verdict["outcome"] == json!("aborted") && state.reason.is_none() && state.tdr_count > 0 {
                state.reason = Some("tdr".into());
                if state.abort_reason.is_none() { state.abort_reason = Some("tdr".into()); }
            }
            // The additive taxonomy is the classifier's verdict on the FINAL
            // run: the load gate above can rewrite a pass into a named abort
            // after the first classification, so the actual abort reason is
            // fed back in and the class is re-derived. A stored class can then
            // never contradict the stored outcome, and a named abort is filed
            // by its reason instead of as unattributed. The legacy outcome,
            // the revert decision and the run's reason are untouched.
            verdict_input["aborted"] = json!(verdict["outcome"] == json!("aborted"));
            if let Some(reason) = state.abort_reason.as_deref() { verdict_input["abortReason"] = json!(reason); }
            // The metrics the sampler could not read are a measurement gap of
            // their own. They reach only the taxonomy, never the legacy
            // outcome: the contract preserves the outcome vocabulary and the
            // revert decision, while the class (which the renderer already
            // treats as fail-closed) records that the window was not fully
            // measured.
            verdict_input["missingMetricsCount"] = json!(state.missing_metrics.len());
            let taxonomy = classify_stability_run(&verdict_input);
            state.verdict_class = taxonomy.get("verdictClass").and_then(Value::as_str).map(str::to_owned);
            state.verdict_reasons = taxonomy.get("verdictReasons").and_then(Value::as_array).cloned();
            state.segment_summary = first_non_pass_segment(Some(&segment_evidence));
            // Transport the CLASSIFIED verdict on the run itself, before the
            // report and every status surface are built, so the terminal status
            // (live and retained) agrees with the report. Without this a
            // classified "passed" left the status saying "completed" and every
            // supervised pass read as "not passed / no revert".
            if let Some(name) = verdict_outcome_name(&verdict["outcome"]) {
                state.outcome = Some(name);
            }
            // Revert-on-abort decision, computed once from the FINAL verdict.
            //
            // A run only leaves tuning behind when it actually wrote or
            // sampled: a device that was unavailable or changed at start never
            // performed a write, so it must not trigger a restore. A validation
            // pass keeps the tuning. A TDR, a device-loss growth or a
            // reset/degraded Sysman verdict always targets stock, because the
            // session's LKG may be what just failed.
            let device_lost_growth = device_lost_during_apply() > state.device_lost_baseline;
            let run_reason = state.reason.as_deref();
            let validation_pass = verdict["outcome"] == json!("passed");
            if validation_pass { validation_passed = true; }
            let wrote_or_sampled = state.sample_count > 0 || state.tdr_count > 0 || device_lost_growth
                || matches!(run_reason, Some("tdr" | "whea" | "gpu-temperature"
                    | "sysman-reset-required" | "sysman-memory-degraded" | "driver-fault" | "render-fault"));
            // A SUPERVISED non-pass has tuning at stake even when the window
            // observed nothing: the manual-apply lease says a Tuning-page write
            // is being held only for this run's clean verdict. A window that
            // never sampled (immediate unavailable, a refused workload start,
            // an abort before the first tick) is exactly the case the
            // "wrote or sampled" rule used to exclude - and keeping a tuning
            // nobody validated is the unsafe end state. The lease must name
            // THIS device; an Auto-OC or Stability-Lab run sends
            // `onAbort:'none'` and never reaches the owner.
            let supervised_at_stake = validation && on_abort.is_some()
                && device_key.as_deref().is_some_and(|key| self.tuning.as_ref()
                    .is_some_and(|tuning| tuning.manual_lease_pending(key)));
            // The no-write exclusion survives late evidence rewriting the
            // displayed reason: an immediate-unavailable/device-changed finish
            // performed no write in this window - unless a supervised lease is
            // pending, where the write the run was validating is still live.
            let untouched_device = !supervised_at_stake && (no_revert_window
                || matches!(requested_reason.as_deref(), Some(IMMEDIATE_UNAVAILABLE | DEVICE_CHANGED))
                || matches!(run_reason, Some(IMMEDIATE_UNAVAILABLE | DEVICE_CHANGED)));
            let revert_required = on_abort.is_some() && !validation_pass
                && (wrote_or_sampled || supervised_at_stake) && !untouched_device;
            // Sysman fault flags are the run's own snapshot; read them
            // directly so a cancellation/other displayed reason cannot drop
            // the forced-stock decision.
            let sysman_force_stock = state.sysman.get("requiresReset") == Some(&Value::Bool(true))
                || state.sysman.get("memoryDegraded") == Some(&Value::Bool(true));
            let force_stock = state.tdr_count > 0 || device_lost_growth || sysman_force_stock
                || matches!(run_reason, Some("tdr" | "sysman-reset-required" | "sysman-memory-degraded"));
            let mut revert = RevertState::none();
            if revert_required {
                // An LKG target needs THIS session's verified tuple. Without
                // one the run falls back to stock - the safe end state - and
                // the owner's explanation of why is carried as the plan's
                // decision note, so a stocked card is never a silent surprise.
                let mut note = None;
                let target = match on_abort {
                    Some(RevertTarget::Lkg) if !force_stock => {
                        let key = device_key.as_deref().unwrap_or("");
                        let tuning = self.tuning.as_ref();
                        if tuning.and_then(|tuning| tuning.session_lkg(key)).is_some() {
                            RevertTarget::Lkg
                        } else {
                            note = tuning.and_then(|tuning| tuning.lkg_unavailable_note(key));
                            RevertTarget::Stock
                        }
                    }
                    _ => RevertTarget::Stock,
                };
                revert = if self.tuning.is_some() {
                    RevertState { state: "pending", target: Some(target), reverted: None, error: note }
                } else {
                    RevertState { state: "unavailable", target: Some(target), reverted: None,
                        error: Some("no tuning-safety owner in this host".into()) }
                };
                if revert.state == "pending" {
                    revert_plan = Some(RevertPlan::new(run.id.clone(),
                        device_key.clone().unwrap_or_default(), target, state.reason.clone()));
                }
            }
            state.revert = revert;
            // Bandwidth provenance, read from the post-stop snapshot once so the
            // status and the report cannot disagree. The legacy counter is
            // issued traffic, not DRAM throughput, and the unique figure is the
            // DRAM-comparable one; the flag says whether it is itself plausible.
            let workload_bandwidth_basis = workload_snapshot.get("workloadBandwidthBasis")
                .and_then(Value::as_str).filter(|basis| !basis.is_empty()).unwrap_or("issued");
            let workload_unique_bytes = workload_count(&workload_snapshot, "workloadUniqueBytes");
            let workload_unique_bytes_per_sec = workload_count(&workload_snapshot, "workloadUniqueBytesPerSec");
            let workload_peak_bytes_per_sec = workload_count_opt(&workload_snapshot, "workloadPeakBytesPerSec")
                .unwrap_or(WORKLOAD_DRAM_PEAK_BYTES_PER_SEC);
            let workload_unique_bytes_exceeds_peak = workload_snapshot.get("workloadUniqueBytesExceedsPeak")
                .and_then(Value::as_bool)
                .unwrap_or(workload_unique_bytes_per_sec > workload_peak_bytes_per_sec);
            // The run-start verdict is persisted with the report, so an offline
            // reader sees the policy the run actually started under.
            let policy = tdr_policy_view(state.tdr_policy.as_ref());
            let policy_state = policy["state"].clone();
            let policy_code = policy["code"].clone();
            let policy_reboot_pending = policy["rebootPending"].as_bool().unwrap_or(false);
            let mut report_input = json!({
                "runId":run.id,
                "target":state.target.clone(),
                "settingsSnapshot":state.settings_snapshot.clone(),
                "sampleCount":state.sample_count,
                "freshSampleCount":state.fresh_sample_count,
                "missingMetrics":state.missing_metrics.clone(),
                "workloadEvidence":verdict["workloadEvidence"],
                "outcome":verdict["outcome"],
                "effectiveCadenceMs":state.cadence_ms,
                "effectiveDurationSec":state.duration_sec,
                "startedAt":state.started_at.clone(),
                "endedAt":state.ended_at.clone(),
                "tdrPolicy":policy,
                "reason":state.reason.clone(),
                "abortReason":state.abort_reason.clone(),
                "abortDetails":state.abort_details.clone(),
                "thresholdBreaches":state.threshold_breaches,
                "thresholds":state.thresholds.clone(),
                "thresholdLimits":{"powerW":state.threshold_power_w,"currentTempC":state.threshold_temperature_c},
                "thresholdSources":state.threshold_sources.clone(),
                "thresholdFallback":!state.threshold_fallbacks.is_empty(),
                "thresholdFallbacks":state.threshold_fallbacks.clone(),
                "driverErrorCount":state.driver_error_count,
                // Lifetime total stays as evidence; wheaDelta is the verdict
                // basis above (the renderer reads baselineErrorCount).
                "wheaErrorCount":whea_count,
                "wheaDelta":whea_delta,
                // Stress-check evidence: these counters are what makes a
                // "passed" run defensible and a TDR/artifact run fail.
                "tdrCount":state.tdr_count,
                "artifactErrorCount":state.artifact_error_count,
                // Proof the probe actually ran. Zero means "not measured", so the
                // Auto-OC classifier must require > 0 before claiming "verified".
                "artifactChecks":state.artifact_checks,
                "workloadThreadFinished":state.workload_thread_finished.unwrap_or(false),
                "vramTargetBytes":state.vram_target_bytes,
                "vramAllocatedBytes":state.vram_allocated_bytes,
                "vramAllocationComplete":state.vram_allocation_complete,
                // Offline review of a finished run: what the card actually did,
                // not only whether the verdict found a breach.
                "metricStats":metric_stats_json(&state.metric_stats),
                "enginePeaks":engine_peaks_json(&state.engine_peaks),
                "nodePeaks":node_peaks_json(&state.node_peaks),
                // The diagnostic trail: one utilization float per sample, and
                // per sample the wall interval plus every node's raw tick delta.
                "utilSeries":Value::Array(state.util_series.clone()),
                "utilSamples":Value::Array(state.util_samples.clone()),
                // Workload counters were log-only; the report has to stand on
                // its own or the next review needs the console again.
                "workloadSubmits":workload_count(&workload_snapshot, "workloadSubmits"),
                "workloadDraws":workload_count(&workload_snapshot, "workloadDraws"),
                "workloadCopies":workload_count(&workload_snapshot, "workloadCopies"),
            });
            add_curve_evidence(&mut report_input, &state, &workload_snapshot);
            if state.autonomous {
                report_input["segmentEvidence"] = segment_evidence.clone();
                report_input["scheduleSeed"] = json!(state.schedule_seed);
            }
            report_input["metrics"] = state.metrics.clone();
            // Diagnostics for a run that died with the host: how long the
            // stop/cleanup took, how many writes hit a lost device, and the exit
            // attribution if the process was already unwinding.
            if let Some(map) = report_input.as_object_mut() {
                // Revert-on-abort evidence (kept out of the literal: four more
                // keys exceed the crate's json! recursion budget).
                map.insert("revertState".into(), json!(state.revert.state));
                map.insert("reverted".into(),
                    state.revert.reverted.map_or(Value::Null, |reverted| json!(reverted)));
                map.insert("revertTarget".into(),
                    state.revert.target.map_or(Value::Null, |target| json!(target.as_str())));
                map.insert("revertError".into(),
                    state.revert.error.clone().map_or(Value::Null, |error| json!(error)));
                // Echo the normalized request on every start reply path,
                // including the immediate-unavailable report.
                map.insert("onAbort".into(), json!(match state.on_abort {
                    Some(RevertTarget::Stock) => "reset-default",
                    Some(RevertTarget::Lkg) => "restore-lkg",
                    None => "none",
                }));
                map.insert("validation".into(), json!(state.validation));
                // Verdict taxonomy: additive and opt-in. A run that carries
                // none persists no key, so a legacy report stays byte-identical;
                // the contract whitelist owns their stored shape.
                if let Some(class) = &state.verdict_class { map.insert("verdictClass".into(), json!(class)); }
                if let Some(reasons) = &state.verdict_reasons { map.insert("verdictReasons".into(), Value::Array(reasons.clone())); }
                if let Some(summary) = &state.segment_summary { map.insert("segmentSummary".into(), summary.clone()); }
                // The persisted report must say whether the power gate ran in
                // watts or was skipped, and which unit each limit used.
                map.insert("thresholdUnits".into(), state.threshold_units.clone());
                map.insert("powerThreshold".into(), state.threshold_power_gate.clone());
                let whea = whea_wire(&state.whea);
                map.insert("wheaAvailable".into(), whea["available"].clone());
                map.insert("wheaRecords".into(), whea["records"].clone());
                map.insert("whea".into(), whea);
                map.insert("wheaWarning".into(), whea_warning(&state.whea));
                map.insert("driverFaultCount".into(), json!(display_faults));
                map.insert("driverFaults".into(), state.whea.get("displayFaults").cloned().unwrap_or(Value::Null));
                // WebView2 process-failure evidence survives the run: the kind,
                // the timestamp and the run id that was active at the time.
                map.insert("renderFaults".into(), Value::Array(state.render_faults.clone()));
                // Live workload observability: these three counters existed in
                // the workload status but were never copied to the report.
                map.insert("workloadFramesInFlight".into(), json!(workload_count(&workload_snapshot, "workloadFramesInFlight")));
                map.insert("workloadSweepPasses".into(), json!(workload_count(&workload_snapshot, "workloadSweepPasses")));
                map.insert("workloadBandwidthBytesPerSec".into(), json!(workload_count(&workload_snapshot, "workloadBandwidthBytesPerSec")));
                map.insert("workloadBandwidthBasis".into(), json!(workload_bandwidth_basis));
                map.insert("workloadUniqueBytes".into(), json!(workload_unique_bytes));
                map.insert("workloadUniqueBytesPerSec".into(), json!(workload_unique_bytes_per_sec));
                map.insert("workloadUniqueBytesBasis".into(), json!("unique"));
                map.insert("workloadUniqueBytesExceedsPeak".into(), json!(workload_unique_bytes_exceeds_peak));
                map.insert("workloadPeakBytesPerSec".into(), json!(workload_peak_bytes_per_sec));
                // Probe window evidence: whether the run ended inside a
                // readback and how long that readback had been waiting. A
                // probe-budget abort carries its own wait here.
                map.insert("workloadProbeInFlight".into(),
                    json!(workload_snapshot.get("workloadProbeInFlight").and_then(Value::as_bool).unwrap_or(false)));
                map.insert("workloadProbeWaitMs".into(),
                    json!(workload_count(&workload_snapshot, "workloadProbeWaitMs")));
                // Cadence and worst observed wait. Persisted flat (and inside
                // `probeCoverage`) so the interval-1 blocking-probe regression
                // - a probe that waited seconds on every submission - is
                // diagnosable from `stability.json` alone.
                map.insert("workloadProbeInterval".into(),
                    json!(workload_count(&workload_snapshot, "workloadProbeInterval")));
                map.insert("workloadProbeWaitMsMax".into(),
                    json!(workload_count(&workload_snapshot, "workloadProbeWaitMsMax")));
                map.insert("workloadProbeCycleSubmissions".into(),
                    json!(workload_count(&workload_snapshot, "workloadProbeCycleSubmissions")));
                map.insert("workloadProbeCycleChecks".into(),
                    json!(workload_count(&workload_snapshot, "workloadProbeCycleChecks")));
                // First render-integrity failure attribution: band probe vs
                // exact-ALU oracle, with target/band/tick for a band failure.
                if let Some(failure) = workload_snapshot.get("workloadArtifactFailure")
                    .filter(|value| value.is_object()) {
                    map.insert("workloadArtifactFailure".into(), failure.clone());
                }
                // The submit thread's own explanation of why it stopped (a
                // failed device creation, an HLSL compile, a lost query).
                // Without it a persisted report carried `workloadErrors: 1` and
                // no cause, which is exactly the gap that made an aborted UV
                // baseline unreadable offline. Kept out of the literal above
                // because two more keys exceed the crate's json! recursion
                // budget.
                map.insert("workloadErrors".into(),
                    json!(workload_count(&workload_snapshot, "workloadErrors")));
                map.insert("workloadError".into(),
                    state.workload_error.clone().map_or(Value::Null, |error| json!(error)));
                map.insert("vramTempSource".into(), state.vram_temp_source.as_deref().map_or(Value::Null, |source| json!(source)));
                // The VRAM temperature the run actually reached, flat next to
                // its source. It was already collected per sample (and averaged
                // into `metricStats.vramTempC`); a memory-clock test that
                // cannot show what the memory ran at was the missing evidence.
                map.insert("vramTempC".into(), state.metrics.get("vramTempC")
                    .and_then(Value::as_f64).filter(|value| value.is_finite())
                    .map_or(Value::Null, |value| json!(value)));
                // Effective probe coverage for the session, so a report reader
                // does not have to derive it from checks/duration. The checks
                // are completed readbacks, not proof that the user's screen was
                // clean (see the probe-coverage copy).
                //
                // The rate is measured over ELAPSED time, not the declared
                // window: every aborted run used to report 0.0 checks/s because
                // an abort ends a 60 s window after a couple of seconds. The
                // declared window and the measured elapsed are both published
                // so the two numbers can never be confused.
                let checks = state.artifact_checks;
                // Probe residency: how the readback reached DRAM (reserved
                // targets, submission lag, bands per blocking map), from the
                // post-stop workload snapshot so the report describes the
                // allocation that actually ran.
                let probe_mode = workload_snapshot.get("workloadProbeMode")
                    .and_then(Value::as_str).filter(|mode| !mode.is_empty())
                    .unwrap_or(PROBE_MODE);
                // Whether this run's readback included the exact-ALU oracle.
                // "not-measured" is the honest value when the allocation could
                // not build one: a pass is memory evidence, not ALU evidence.
                let compute_oracle = workload_snapshot.get("workloadProbeComputeOracle")
                    .and_then(Value::as_str)
                    .filter(|mode| [COMPUTE_ORACLE_MODE, COMPUTE_ORACLE_NOT_MEASURED].contains(mode))
                    .unwrap_or(COMPUTE_ORACLE_NOT_MEASURED);
                map.insert("probeCoverage".into(), json!({
                    "checks": checks,
                    "checksPerSec": (checks_per_sec * 10.0).round() / 10.0,
                    "checksPerSecRaw": checks_per_sec,
                    "windowSec": state.duration_sec,
                    "elapsedSec": (elapsed_sec * 10.0).round() / 10.0,
                    "elapsedSecRaw": elapsed_sec,
                    "mode": probe_mode,
                    "lagSubmissions": workload_count_opt(&workload_snapshot, "workloadProbeLagSubmissions")
                        .unwrap_or(PROBE_LAG_SUBMISSIONS),
                    "bandsPerCheck": workload_count_opt(&workload_snapshot, "workloadProbeBandsPerCheck")
                        .unwrap_or(PROBE_BANDS_PER_CHECK as u64),
                    "verificationTargets": workload_count_opt(&workload_snapshot, "workloadProbeVerificationTargets")
                        .unwrap_or(0),
                    // One full (target, band) cycle: submissions and the
                    // checks that read every pair once. A rung window below
                    // this is low coverage, not a pass.
                    "cycleSubmissions": workload_count(&workload_snapshot, "workloadProbeCycleSubmissions"),
                    "cycleChecks": workload_count(&workload_snapshot, "workloadProbeCycleChecks"),
                    // The compute-side contract, additive next to the memory
                    // side: "exact-alu" says the integer oracle ran and matched
                    // byte-exactly, "not-measured" says it did not run and a
                    // pass proves memory integrity only.
                    "computeOracle": compute_oracle,
                    "aluBands": if compute_oracle == COMPUTE_ORACLE_MODE { 1 } else { 0 },
                    // The cadence this window ran and its worst probe wait, so
                    // "a probe every submission that stalled every submission"
                    // is visible from the report itself. `probeInterval` 0 means
                    // the workload published no cadence (a legacy seam).
                    "probeInterval": workload_count(&workload_snapshot, "workloadProbeInterval"),
                    "probeWaitMsMax": workload_count(&workload_snapshot, "workloadProbeWaitMsMax"),
                }));
                map.insert("sysman".into(), state.sysman.clone());
                map.insert("finishCleanupMs".into(), json!(finish_cleanup_ms));
                map.insert("deviceLostDuringApply".into(), json!(device_lost_during_apply()));
                map.insert("exitReason".into(), exit_reason());
                // Flat mirrors of the TDR verdict: what the renderer reads
                // without unpacking the object, and what the report whitelist
                // preserves for an offline review.
                map.insert("tdrPolicyState".into(), policy_state.clone());
                map.insert("tdrPolicyCode".into(), policy_code.clone());
                map.insert("tdrRebootPending".into(), json!(policy_reboot_pending));
                map.insert("tdrPolicyWarning".into(),
                    json!(tdr_policy_warning(state.tdr_policy.as_ref())));
            }
            let clock = ContractClock { ms:self.clock.now_ms(), iso:self.clock.now_iso() };
            let report = normalize_stability_report(&report_input, &clock).ok().flatten().unwrap_or(Value::Null);
            state.report = Some(report.clone());
            report
        };

        // A validated pass means the tuning this run exercised is trusted. The
        // host may complete the manual-apply lease it wrote before the Tuning
        // page setter, but only for the run's own device. This is a journal
        // decision, never a GPU write: the finish path must stay off the card.
        //
        // The pass also records the run's tuple as the SESSION's last-known-
        // good tuning, BEFORE the lease is cleared: this run is the only
        // evidence a later `restore-lkg` can rely on, and a cleared lease must
        // never outlive the tuple it vouched for. A read or write failure is
        // logged by the owner, reported here and never fails the run.
        let mut record_error = None;
        if validation && validation_passed {
            if let Some(tuning) = self.tuning.as_ref() {
                if let Some(key) = device_key.as_deref().filter(|key| !key.is_empty()) {
                    if let Err(error) = tuning.record_lkg(key, &run.id) {
                        record_error = Some(error);
                    }
                    tuning.clear_lease_on_validation_pass(key);
                }
            }
        }

        // The LKG bookkeeping is not part of the GPU verdict, so it cannot
        // fail the run - but a reader of the report must still see that the
        // pass was not remembered.
        let mut report = report;
        if let Some(error) = &record_error {
            if let Some(map) = report.as_object_mut() {
                map.insert("lkgError".into(), json!(error_limit(error)));
            }
            if let Ok(mut state) = run.state.lock() {
                if state.report.is_some() { state.report = Some(report.clone()); }
            }
        }
        // A retest's report is evidence held privately until settlement; it
        // is persisted only after the committed marker (or a settled restore).
        let is_retest = run.retained_flight.lock().map(|flight| flight.is_some()).unwrap_or(true);
        let append_error = if is_retest {
            None
        } else if report.is_null() {
            Some("Invalid stability report".to_owned())
        } else {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.reports.append(&report)))
                .unwrap_or_else(|_| Err("report store failed".into())).err()
        };
        if let Some(error) = append_error {
            if let Ok(mut state) = run.state.lock() {
                state.reason = append_reason(state.reason.clone(), &format!("report persistence failed: {error}"));
            }
        }

        let workload_draws = workload_count(&workload_snapshot, "workloadDraws");
        let workload_copies = workload_count(&workload_snapshot, "workloadCopies");
        if let Some(error) = &cleanup_error {
            if let Ok(mut state) = run.state.lock() {
                state.workload_errors += 1;
                state.workload_error = Some(format!("GPU workload cleanup failed: {error}"));
                state.workload_reason = append_reason(state.workload_reason.clone(), &format!("GPU workload cleanup failed: {error}"));
            }
        }
        let (workload_submits, workload_errors, workload_thread_finished, workload_error, engine_summary, node_summary) =
            run.state.lock().map(|state| (
                state.workload_submits, state.workload_errors, state.workload_thread_finished.unwrap_or(false),
                state.workload_error.clone(), engine_peak_summary(&state.engine_peaks), node_peak_summary(&state.node_peaks)))
            .unwrap_or_else(|_| (0, 0, false, None, String::new(), String::new()));
        let error_suffix = workload_error.map(|error| {
            let line = error.replace('\r', " ").replace('\n', " ").replace('"', "'");
            format!(" error=\"{line}\"")
        }).unwrap_or_default();
        // Engine detail is diagnostic only: `nodes=` is the peak per engine
        // family for the stressed adapter and `d3dNodes=` the raw D3DKMT node
        // ordinals, so a copy-bound run is visible without a debugger.
        let engine_suffix = if engine_summary.is_empty() { String::new() } else { format!(" nodes={engine_summary}") };
        let node_suffix = if node_summary.is_empty() { String::new() } else { format!(" d3dNodes={node_summary}") };
        eprintln!("[stability] runId={} submits={} errors={} threadFinished={} draws={} copies={}{}{}{}", run.id,
            workload_submits, workload_errors, workload_thread_finished, workload_draws, workload_copies,
            engine_suffix, node_suffix, error_suffix);

        // A retest keeps its run, lease and flight until settlement. The
        // window report is evidence, never a committed retest claim, so it is
        // stored but not published here.
        if is_retest { return report; }
        self.publish_terminal(run, &report);
        // Transition active -> reverting atomically: hold the active lock,
        // set the flight gate, then clear the slot. A start that loses the
        // unlock race still sees the gate. The task itself never takes
        // `run.tick`, so nothing here waits on the GPU write.
        let mut spawn_task = None;
        let mut spawn_failure = None;
        if let Some(plan) = revert_plan {
            let inner = run.inner.upgrade();
            let mut slot = self.active.lock().ok();
            let acquired = match &inner {
                Some(inner) => RecoveryFlight::acquire(
                    inner.clone(), RecoveryOwner::RunRevert(run.id.clone())),
                None => Err("the tuning revert lost its runtime".to_string()),
            };
            if let Some(guard) = slot.as_mut() {
                if guard.as_ref().is_some_and(|active| Arc::ptr_eq(active, run)) { **guard = None; }
            }
            drop(slot);
            match (inner, acquired) {
                (Some(inner), Ok(flight)) => spawn_task = Some((inner, plan, flight)),
                (_, Err(error)) => spawn_failure = Some(error),
                _ => spawn_failure = Some("the tuning revert lost its runtime".into()),
            }
        } else if let Ok(mut slot) = self.active.lock() {
            if slot.as_ref().is_some_and(|active| Arc::ptr_eq(active, run)) { *slot = None; }
        }
        if let Some((inner, plan, flight)) = spawn_task {
            self.spawn_revert(run, plan, inner, flight);
        } else if let Some(error) = spawn_failure {
            self.commit_revert(run, false, Some(error), None);
        }
        report
    }

    /// Start the finalize task with the flight gate already held. The gate was
    /// set before the active slot cleared, so a start in the same window is
    /// refused even on a spawner that defers the task.
    fn spawn_revert(&self, run: &Arc<Run>, plan: RevertPlan,
        inner: Arc<RuntimeInner>, flight: RecoveryFlight) {
        let task_run = run.clone();
        if let Err(error) = self.spawner.spawn(Box::new(move || {
            run_revert_finalize(inner, task_run, plan, flight)
        })) {
            // The boxed closure is dropped with the flight guard, so the gate
            // is already clear; surface the failure loudly instead of leaving
            // a "pending" report forever.
            self.commit_revert(run, false,
                Some(format!("the tuning revert could not start: {error}")), None);
        }
    }

    /// Apply the final revert outcome to the run's live status and its stored
    /// report, re-publish the terminal status and re-append the SAME run id.
    /// A failed revert keeps the lease: the boot recovery owns the next attempt.
    ///
    /// `landed` is the read-back's verdict. A verified revert that landed on a
    /// documented fallback (an LKG restore the driver re-solved, proven at
    /// stock) rewrites `revertTarget` and carries the owner's note, so the
    /// report describes the state the card is actually in.
    fn commit_revert(&self, run: &Arc<Run>, success: bool, error: Option<String>,
        landed: Option<RevertVerification>) {
        let report = {
            let Ok(mut state) = run.state.lock() else { return; };
            state.revert.state = if success { "reverted" } else { "failed" };
            state.revert.reverted = Some(success);
            if success {
                if let Some(landed) = landed {
                    state.revert.target = Some(landed.target);
                    if let Some(note) = landed.note {
                        state.revert.error = Some(error_limit(&note));
                    }
                }
            }
            state.revert.error = match error {
                Some(error) => Some(error_limit(&error)),
                // A decision note recorded at finish (an LKG fallback to
                // stock) explains WHY the target is stock; a successful
                // revert keeps it. A failure always reports its own error.
                None => state.revert.error.take().map(|note| error_limit(&note)),
            };
            let mut report = state.report.clone().unwrap_or(Value::Null);
            if let Some(map) = report.as_object_mut() {
                map.insert("revertState".into(), json!(state.revert.state));
                map.insert("reverted".into(), json!(success));
                map.insert("revertTarget".into(),
                    state.revert.target.map_or(Value::Null, |target| json!(target.as_str())));
                map.insert("revertError".into(),
                    state.revert.error.clone().map_or(Value::Null, |error| json!(error)));
            }
            if !report.is_null() { state.report = Some(report.clone()); }
            report
        };
        let append_error = if report.is_null() {
            None
        } else {
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.reports.append(&report))) {
                Ok(Ok(_)) => None,
                Ok(Err(error)) => Some(error),
                Err(_) => Some("the report store panicked".into()),
            }
        };
        if let Some(error) = append_error {
            // The GPU outcome is still the truth; surface the persistence
            // failure on the same block instead of claiming the revert failed
            // or leaving the live status silently out of sync with history.
            let mut report = report;
            if let Ok(mut state) = run.state.lock() {
                // Put the persistence warning FIRST: the 240-unit budget
                // must not let a long earlier revert diagnostic truncate the
                // fact that saved history still says pending.
                let warning = format!("the revert report could not be saved: {error}");
                let message = match state.revert.error.as_deref() {
                    Some(previous) => format!("{warning}; revert: {previous}"),
                    None => warning,
                };
                state.revert.error = Some(error_limit(&message));
                if let Some(map) = report.as_object_mut() {
                    map.insert("revertError".into(),
                        state.revert.error.clone().map_or(Value::Null, |error| json!(error)));
                }
                if !report.is_null() { state.report = Some(report.clone()); }
            }
            self.publish_terminal(run, &report);
            return;
        }
        self.publish_terminal(run, &report);
    }
}

/// Clears the recovery gate on every exit path, including a panic in the
/// finalize or recovery task. The guard is created before the work starts and
/// moved into it, so the gate spans the whole window a start must be refused.
pub struct RecoveryFlight { inner: Arc<RuntimeInner>, owner: RecoveryOwner }

impl RecoveryFlight {
    /// Claim the gate and record who owns it. The caller already owns the
    /// `active` critical section (or has proven no run is active), so "no run"
    /// and "gate free" are one atomic step against `start`, which takes the same
    /// two locks in the same order: `active` first, then this slot.
    fn acquire(inner: Arc<RuntimeInner>, owner: RecoveryOwner) -> Result<Self, String> {
        let mut slot = inner.revert_in_flight.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(existing) = slot.as_ref() { return Err(existing.start_refusal()); }
        *slot = Some(owner.clone());
        drop(slot);
        Ok(Self { inner, owner })
    }
}

impl Drop for RecoveryFlight {
    fn drop(&mut self) {
        let mut slot = self.inner.revert_in_flight.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Clear only OUR gate: a recovery that took the slot afterwards owns it
        // now, and dropping this guard must not reopen the window.
        if slot.as_ref() == Some(&self.owner) { *slot = None; }
    }
}

/// The finalize task. It never takes `run.tick`: `finish` already cleared the
/// active slot, and the status/report locks are the only thing this needs.
/// A panic still releases the in-flight gate through `RecoveryFlight::drop`.
fn run_revert_finalize(inner: Arc<RuntimeInner>, run: Arc<Run>, plan: RevertPlan, flight: RecoveryFlight) {
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        finalize_revert(&inner, &plan)
    }));
    match outcome {
        Ok(Ok(landed)) => inner.commit_revert(&run, true, None, Some(landed)),
        Ok(Err(error)) => inner.commit_revert(&run, false, Some(error), None),
        Err(_) => inner.commit_revert(&run, false,
            Some("the tuning revert panicked".into()), None),
    }
    drop(flight);
}

/// Journal first, then the bounded write, then the read-back, then clear. On
/// any failure the lease stays: clearing an unverified revert would hide the
/// very evidence the next boot needs.
///
/// The read-back decides the outcome, and it may name a documented fallback
/// end state (`RevertVerification`) - an LKG restore the driver re-solved and
/// the owner then proved at stock. That is a SUCCESSFUL revert of a card that
/// is verifiably at the driver's defaults, so the lease is cleared and the
/// report carries the landed target plus the owner's note.
fn finalize_revert(inner: &RuntimeInner, plan: &RevertPlan)
    -> Result<RevertVerification, String> {
    let Some(tuning) = inner.tuning.as_ref() else {
        return Err("no tuning-safety owner in this host".into());
    };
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

enum TickOutcome {
    Continue,
    Stop,
    Finish(&'static str, Option<String>),
}

fn run_loop(inner: Arc<RuntimeInner>, run: Arc<Run>) {
    loop {
        if run.state.lock().map(|state| state.finished).unwrap_or(true) { return; }
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| inner.tick_body(&run)));
        let outcome = match outcome {
            Ok(outcome) => outcome,
            Err(_) => TickOutcome::Finish("unavailable", Some("stability sampling failed".into())),
        };
        match outcome {
            TickOutcome::Continue => {}
            TickOutcome::Stop => return,
            TickOutcome::Finish(outcome, reason) => { inner.finish(&run, outcome, reason); return; }
        }
        let cadence = run.state.lock().map(|state| state.cadence_ms).unwrap_or(STABILITY_CADENCE_DEFAULT_MS) as u64;
        let mut remaining = cadence;
        while remaining > 0 {
            if run.state.lock().map(|state| state.finished).unwrap_or(true) { return; }
            let step = remaining.min(25);
            inner.sleeper.sleep(Duration::from_millis(step));
            remaining -= step;
        }
    }
}

struct ContractClock { ms: f64, iso: String }
impl StabilityClock for ContractClock {
    fn now_ms(&self) -> f64 { self.ms }
    fn now_iso(&self) -> &str { &self.iso }
}

fn start_payload(channel: &str, args: &Value) -> Result<Value, String> {
    let WireValue::Array(items) = wire::decode(args)? else { return Err("Expected argument array".into()); };
    if items.len() > 1 { return Err(format!("{channel} takes one payload")); }
    match items.into_iter().next() {
        None | Some(WireValue::Undefined) => Ok(json!({})),
        Some(value) => value.into_json(),
    }
}

/// The liveness ack payload: one object `{challengeId, runId, generation}`.
fn liveness_ack_arg(args: &Value) -> Result<LivenessAck, String> {
    let WireValue::Array(items) = wire::decode(args)? else { return Err("Expected argument array".into()); };
    if items.len() != 1 { return Err("stability-run-liveness-ack takes one acknowledgement".into()); }
    let value = items.into_iter().next().unwrap_or(WireValue::Undefined).into_json()?;
    LivenessAck::parse(&value)
}

fn cancel_args(args: &Value) -> Result<(Option<String>, Option<RunnerLease>), String> {
    let WireValue::Array(items) = wire::decode(args)? else { return Err("Expected argument array".into()); };
    if items.len() > 2 { return Err("stability-run-cancel takes at most two arguments".into()); }
    let run_id = match items.first() {
        None | Some(WireValue::Undefined) | Some(WireValue::Null) => None,
        Some(WireValue::String(value)) => Some(value.clone()),
        _ => return Err("stability-run-cancel: run id must be a string".into()),
    };
    let options = match items.get(1) {
        None | Some(WireValue::Undefined) => None,
        Some(value) => Some(value.clone().into_json().map_err(|_| "stale-run:lease-missing runId=unknown".to_owned())?),
    };
    let lease = super::tuning_takeover::runner_action_lease(options.as_ref())?;
    Ok((run_id, lease))
}

fn run_id_arg(channel: &str, args: &Value) -> Result<Option<String>, String> {
    let WireValue::Array(items) = wire::decode(args)? else { return Err("Expected argument array".into()); };
    if items.len() > 1 { return Err(format!("{channel} takes at most one run id")); }
    match items.into_iter().next() {
        None | Some(WireValue::Undefined) | Some(WireValue::Null) => Ok(None),
        Some(WireValue::String(value)) => Ok(Some(value)),
        Some(_) => Err(format!("{channel}: run id must be a string")),
    }
}

/// Retry a missing durable-key resolution for a short, bounded window. A
/// cold-start inventory enriches the same adapter to another key form shortly
/// after launch, so rejecting the Start Test click immediately is a false
/// rejection. The window is finite: a genuinely unknown device still fails,
/// and an injected sleeper keeps the wait testable without real delays.
fn resolve_with_bounded_wait(
    resolve: &(dyn Fn(&str) -> Option<Value> + Send + Sync),
    device_key: &str,
    sleeper: &dyn RunSleeper,
) -> Option<Value> {
    for attempt in 0..DEVICE_KEY_ENRICHMENT_ATTEMPTS {
        let resolved = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| resolve(device_key)))
            .ok().flatten();
        if resolved.is_some() { return resolved; }
        if attempt + 1 < DEVICE_KEY_ENRICHMENT_ATTEMPTS {
            sleeper.sleep(Duration::from_millis(DEVICE_KEY_ENRICHMENT_POLL_MS));
        }
    }
    None
}

/// A physical adapter identity parsed from either key form or an inventory
/// row. LUID and exact PNP ids are strongest; vendor/device plus BDF identify
/// the `pci:` and `pnp:` forms of one adapter.
#[derive(Clone, Debug, Default, PartialEq)]
struct DeviceIdentity {
    pnp: Option<String>,
    luid: Option<String>,
    vendor: Option<u32>,
    device: Option<u32>,
    bdf: Option<(u32, u32, u32)>,
}

impl DeviceIdentity {
    fn has_identity(&self) -> bool {
        self.luid.is_some() || self.pnp.is_some()
            || (self.vendor.is_some() && self.device.is_some()) || self.bdf.is_some()
    }

    fn merge(&mut self, other: DeviceIdentity) {
        if self.pnp.is_none() { self.pnp = other.pnp; }
        if self.luid.is_none() { self.luid = other.luid; }
        if self.vendor.is_none() { self.vendor = other.vendor; }
        if self.device.is_none() { self.device = other.device; }
        if self.bdf.is_none() { self.bdf = other.bdf; }
    }
}

fn parse_hex_u32(text: &str) -> Option<u32> {
    let text = text.trim();
    let text = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")).unwrap_or(text);
    u32::from_str_radix(text, 16).ok()
}

fn normalize_pnp(text: &str) -> String { text.trim().to_ascii_uppercase() }

/// Extract the PCI vendor/device ids embedded in a Windows PNP id
/// (`PCI\VEN_8086&DEV_E20B&SUBSYS_...`).
fn pnp_vendor_device(pnp: &str) -> (Option<u32>, Option<u32>) {
    let upper = pnp.to_ascii_uppercase();
    let field = |prefix: &str| -> Option<u32> {
        let start = upper.find(prefix)? + prefix.len();
        let digits: String = upper[start..].chars()
            .take_while(|character| character.is_ascii_hexdigit()).collect();
        if digits.len() < 4 { return None; }
        u32::from_str_radix(&digits[..4], 16).ok()
    };
    (field("VEN_"), field("DEV_"))
}

/// Parse both BDF spellings in use: `bus:device.function` (decimal, as
/// `deviceKey` writes it) and `domain:bus:device.function` (hex, as the
/// legacy alias writes it).
fn parse_bdf(text: &str) -> Option<(u32, u32, u32)> {
    let text = text.trim();
    if text.is_empty() { return None; }
    let parts: Vec<&str> = text.split(':').collect();
    let number = |value: &str| value.trim().parse::<u32>().ok();
    let hex = |value: &str| u32::from_str_radix(value.trim(), 16).ok();
    match parts.as_slice() {
        [bus, device_function] => {
            let (device, function) = device_function.split_once('.')?;
            Some((number(bus)?, number(device)?, number(function)?))
        }
        [_domain, bus, device_function] => {
            let (device, function) = device_function.split_once('.')?;
            Some((hex(bus)?, hex(device)?, hex(function)?))
        }
        _ => None,
    }
}

fn identity_from_key(key: &str) -> DeviceIdentity {
    if let Some(pnp) = key.strip_prefix("pnp:") {
        let (vendor, device) = pnp_vendor_device(pnp);
        return DeviceIdentity { pnp: Some(normalize_pnp(pnp)), vendor, device, ..DeviceIdentity::default() };
    }
    if let Some(rest) = key.strip_prefix("pci:") {
        let (ids, bdf_text) = rest.split_once('@').unwrap_or((rest, ""));
        let mut ids = ids.split(':');
        let vendor = ids.next().and_then(parse_hex_u32);
        let device = ids.next().and_then(parse_hex_u32);
        return DeviceIdentity { vendor, device, bdf: parse_bdf(bdf_text), ..DeviceIdentity::default() };
    }
    if let Some(luid) = key.strip_prefix("luid:") {
        return DeviceIdentity { luid: Some(luid.trim().to_ascii_lowercase()), ..DeviceIdentity::default() };
    }
    DeviceIdentity::default()
}

fn device_key_identities(device: &Value) -> DeviceIdentity {
    let mut identity = DeviceIdentity::default();
    if let Some(pnp) = device.get("pnpDeviceId").and_then(Value::as_str).filter(|value| !value.is_empty()) {
        let (vendor, device_id) = pnp_vendor_device(pnp);
        identity.merge(DeviceIdentity {
            pnp: Some(normalize_pnp(pnp)), vendor, device: device_id, ..DeviceIdentity::default()
        });
    }
    if let Some(luid) = device.get("luid").and_then(Value::as_str).filter(|value| !value.is_empty()) {
        identity.merge(DeviceIdentity { luid: Some(luid.trim().to_ascii_lowercase()), ..DeviceIdentity::default() });
    }
    identity.merge(DeviceIdentity {
        vendor: device.get("pciVendorId").and_then(Value::as_str).and_then(parse_hex_u32),
        device: device.get("pciDeviceId").and_then(Value::as_str).and_then(parse_hex_u32),
        ..DeviceIdentity::default()
    });
    if let Some(bdf) = device.get("bdf").filter(|value| value.is_object()) {
        if let (Some(bus), Some(device_id), Some(function)) = (
            bdf.get("bus").and_then(Value::as_u64),
            bdf.get("device").and_then(Value::as_u64),
            bdf.get("function").and_then(Value::as_u64),
        ) {
            if bus != 0 || device_id != 0 || function != 0 {
                identity.merge(DeviceIdentity {
                    bdf: Some((bus as u32, device_id as u32, function as u32)),
                    ..DeviceIdentity::default()
                });
            }
        }
    }
    if let Some(keys) = device.get("deviceKeys").and_then(Value::as_array) {
        for key in keys.iter().filter_map(Value::as_str) {
            identity.merge(identity_from_key(key));
        }
    }
    if let Some(key) = device.get("deviceKey").and_then(Value::as_str) {
        identity.merge(identity_from_key(key));
    }
    identity
}

fn identities_match(left: &DeviceIdentity, right: &DeviceIdentity) -> bool {
    if let (Some(left), Some(right)) = (&left.luid, &right.luid) {
        if left == right { return true; }
    }
    if let (Some(left), Some(right)) = (&left.pnp, &right.pnp) {
        if left == right { return true; }
    }
    let same_pci_ids = match (left.vendor, left.device, right.vendor, right.device) {
        (Some(left_vendor), Some(left_device), Some(right_vendor), Some(right_device)) =>
            left_vendor == right_vendor && left_device == right_device,
        _ => false,
    };
    if !same_pci_ids { return false; }
    // When both sides know the BDF it must agree. When one side does not, the
    // caller's uniqueness check decides; two identical adapters stay ambiguous.
    match (left.bdf, right.bdf) {
        (Some(left), Some(right)) => left == right,
        _ => true,
    }
}

/// Resolve a durable key exactly first, then by physical identity so the
/// `pci:` and `pnp:` forms of one adapter both work. Ambiguous matches (a
/// shared alias or two same-model adapters that identity cannot separate)
/// fail closed instead of guessing.
pub fn match_device_by_key(devices: &[Value], device_key: &str) -> Option<Value> {
    let exact: Vec<usize> = devices.iter().enumerate().filter(|(_, device)| {
        device.get("deviceKey").and_then(Value::as_str) == Some(device_key)
            || device.get("deviceKeys").and_then(Value::as_array)
                .is_some_and(|keys| keys.iter().any(|key| key.as_str() == Some(device_key)))
    }).map(|(index, _)| index).collect();
    if exact.len() == 1 { return Some(devices[exact[0]].clone()); }
    if exact.len() > 1 { return None; }
    let requested = identity_from_key(device_key);
    if !requested.has_identity() { return None; }
    let matches: Vec<usize> = devices.iter().enumerate().filter(|(_, device)| {
        identities_match(&requested, &device_key_identities(device))
    }).map(|(index, _)| index).collect();
    (matches.len() == 1).then(|| devices[matches[0]].clone())
}

/// The reply for an id that names no run in this process: an explicit record,
/// never `null`, so a renderer can distinguish a stale id from "no data".
fn unknown_run_status(run_id: &str) -> Value {
    // Status-shaped, so every reader can keep using the same fields it reads
    // on a live run (only `known`/`state` say there is no data behind them).
    json!({
        "runId": run_id,
        "state": "unknown",
        "known": false,
        "target": Value::Null,
        "effectiveCadenceMs": 0,
        "effectiveDurationSec": 0,
        "sampleCount": 0,
        "freshSampleCount": 0,
        "missingMetrics": [],
        "workloadEvidence": false,
        "workloadActive": false,
        "workloadStatus": "unavailable",
        "metrics": {},
        "limits": {},
        "whea": {},
        "outcome": Value::Null,
        "reason": "unknown-run",
        "startedAt": Value::Null,
        "endedAt": Value::Null,
    })
}

fn new_run_id() -> String {
    use rand::RngCore;
    let mut bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut bytes);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!("{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15])
}

fn whea_process_failure(error: &str) -> Value {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    json!({"available":false,"checked":true,"stage":"process","reasonCode":"command-failed",
        "_processFailure":true,
        "error":error_limit(error),
        "coverage":{"samples":1,"failures":1,"firstFailureAtUnix":now,"lastFailureAtUnix":now,"continuous":false},
        "wheaWarning":{"code":"whea-unreadable","stage":"process","reasonCode":"command-failed",
            "message":"Check Windows Event Log access and retry the stability run."}})
}
fn merge_whea(old: &Value, update: &Value) -> Value {
    let mut result = merge_objects(old, update);
    if update.get("_processFailure") == Some(&Value::Bool(true)) {
        let previous = &old["coverage"];
        let latest = &update["coverage"];
        let samples = previous["samples"].as_u64().unwrap_or(0);
        let failures = previous["failures"].as_u64().unwrap_or(0);
        result["coverage"] = json!({"samples":samples.saturating_add(1),"failures":failures.saturating_add(1),
            "firstFailureAtUnix":previous["firstFailureAtUnix"].as_u64().or_else(|| latest["firstFailureAtUnix"].as_u64()),
            "lastFailureAtUnix":latest["lastFailureAtUnix"],"continuous":false});
        result.as_object_mut().unwrap().remove("_processFailure");
    }
    if !old["wheaWarning"].is_null() && result["wheaWarning"].is_null() {
        result["wheaWarning"] = old["wheaWarning"].clone();
    }
    let old_failures = old["coverage"]["failures"].as_u64().unwrap_or(0);
    if old_failures > 0 && result["coverage"]["failures"].as_u64().unwrap_or(0) == 0 {
        result["coverage"] = old["coverage"].clone();
    }
    result
}
fn whea_warning(state: &Value) -> Value {
    if !state["wheaWarning"].is_null() { return state["wheaWarning"].clone(); }
    let wire = whea_wire(state);
    if wire["available"] == true { return Value::Null; }
    json!({"code":"whea-unreadable","stage":wire["stage"],"reasonCode":wire["reasonCode"],
        "message":"Check Windows Event Log access and retry the stability run."})
}

fn whea_wire(state: &Value) -> Value {
    let checked = state.get("checked").and_then(Value::as_bool).unwrap_or(false);
    let available = checked && state.get("available").and_then(Value::as_bool).unwrap_or(false);
    let count = whea_error_count(state) as u64;
    let mut result = state.clone();
    if !result.is_object() { result = json!({}); }
    result["available"] = json!(available);
    result["checked"] = json!(checked);
    result["records"] = json!(count);
    if result.get("stage").is_none() {
        result["stage"] = json!(if !checked { "unchecked" } else if available { "ok" } else { "process" });
    }
    if result.get("reasonCode").is_none() {
        result["reasonCode"] = if !checked { json!("unchecked") } else if available { Value::Null } else { json!("command-failed") };
    }
    if result.get("coverage").is_none() {
        result["coverage"] = json!({"samples":0,"failures":0,"firstFailureAtUnix":null,
            "lastFailureAtUnix":null,"continuous":false});
    }
    result.as_object_mut().unwrap().remove("wheaWarning");
    result
}

fn initial_whea(available: bool) -> Value {
    json!({
        "available":available,
        "checked":false,
        "errorCount":0,
        "baselineErrorCount":0,
        "error":if available { Value::Null } else { json!(WHEA_UNAVAILABLE) },
        "lastCheckedAt":Value::Null,
    })
}

fn abort_reason_for(temperature_c: Option<f64>, whea_error_count: f64) -> Option<&'static str> {
    if temperature_c.is_some_and(|temperature| temperature >= 90.0) {
        Some("gpu-temperature")
    } else if whea_error_count > 0.0 {
        Some("whea")
    } else {
        None
    }
}

fn plan_intensity(workload: &Value) -> f64 {
    workload.get("workloadPlanIntensity").and_then(Value::as_f64)
        .filter(|value| value.is_finite()).map(|value| value.clamp(0.25, 1.0)).unwrap_or(1.0)
}

fn sweep_level(level: &str) -> Option<SweepLevel> {
    match level.to_ascii_lowercase().as_str() {
        "h" => Some(SweepLevel::H), "m" => Some(SweepLevel::M), "l" => Some(SweepLevel::L), _ => None,
    }
}

fn record_curve_sample(samples: &mut std::collections::VecDeque<Value>, seq: u64, level: SweepLevel, clock: f64) {
    if !clock.is_finite() { return; }
    if samples.len() == 512 { samples.pop_front(); }
    samples.push_back(json!({"s":seq,"l":level.as_str(),"f":clock}));
}

/// The profile name every surface carries for this run. Autonomous keeps
/// its own name even though the workload enum stays Soak internally: the
/// string on the workload target is what T2's controller dispatches on.
fn load_profile_name(state: &RunState) -> &'static str {
    if state.autonomous { "autonomous" }
    else if state.load_profile == WorkloadProfile::CurveSweep { "curve-sweep" } else { "soak" }
}

fn health_mode(workload: &Value) -> Option<String> {
    workload.get("currentMode").and_then(Value::as_str).or_else(|| workload.get("mode").and_then(Value::as_str)).map(str::to_owned)
}

fn curve_coverage_json(state: &RunState, workload: &Value) -> Value {
    let applicable = state.load_profile == WorkloadProfile::CurveSweep && state.workload_started && state.workload_active;
    let cycle = workload.get("workloadCycleMs").and_then(Value::as_f64)
        .filter(|value| value.is_finite() && *value >= 0.0).unwrap_or(0.0);
    let mut coverage = state.curve_coverage.to_json(applicable, cycle, plan_intensity(workload));
    coverage["profile"] = json!(load_profile_name(state));
    coverage
}

fn add_curve_evidence(output: &mut Value, state: &RunState, workload: &Value) {
    let profile = load_profile_name(state);
    output["loadProfile"] = json!(profile);
    // Coverage is cumulative; per-window verdicts must be derived from curveSamples by the renderer.
    output["curveCoverage"] = curve_coverage_json(state, workload);
    output["curveSamples"] = json!(state.curve_samples);
    output["workloadProfile"] = workload.get("workloadProfile").and_then(Value::as_str)
        .map_or(json!(profile), |value| json!(value));
    for key in ["workloadLevel", "workloadLevelTicks", "workloadCycleMs"] {
        output[key] = workload.get(key).cloned().unwrap_or(Value::Null);
    }
    output["workloadPlanIntensity"] = json!(plan_intensity(workload));
}

fn empty_metrics() -> Value {
    json!({
        "gpuClockMhz":Value::Null,"vramClockMhz":Value::Null,"powerW":Value::Null,"fanRpm":Value::Null,
        "currentTempC":Value::Null,"vramTempC":Value::Null,"vramTempSource":Value::Null,
        "gpuUtilPct":Value::Null,"vramUsedBytes":Value::Null,"gpuVoltageV":Value::Null,"throttle":Value::Null,
    })
}

fn finite_positive(value: Option<&Value>) -> Option<f64> {
    let number = js_number(value);
    (number.is_finite() && number > 0.0).then_some(number)
}

fn stress_limits(target: &Value, thresholds: &ResolvedThresholds) -> Value {
    let graphics_clock = finite_positive(target.get("graphicsClockMHz"));
    let vram_bytes = finite_positive(target.get("vramBytes"));
    json!({
        "gpuClockMhz":3000.0f64.max(graphics_clock.map(|clock| clock * 1.25).unwrap_or(0.0)),
        "vramClockMhz":3000.0,
        "powerW":thresholds.power_w,
        "fanRpm":3000.0,
        "vramTempC":100.0,
        "currentTempC":thresholds.temperature_c,
        "gpuUtilPct":100.0,
        "vramUsedBytes":vram_bytes.unwrap_or(8.0 * 1024.0 * 1024.0 * 1024.0),
    })
}

fn merge_objects(base: &Value, update: &Value) -> Value {
    let mut result = base.as_object().cloned().unwrap_or_else(Map::new);
    if let Some(update) = update.as_object() {
        for (key, value) in update { result.insert(key.clone(), value.clone()); }
    }
    Value::Object(result)
}

fn append_reason(base: Option<String>, extra: &str) -> Option<String> {
    let base = base.filter(|text| !text.is_empty());
    Some(match base {
        Some(base) => format!("{base}; {extra}"),
        None => extra.to_owned(),
    })
}

fn append_whea_reason(reason: Option<String>, whea_count: f64) -> Option<String> {
    if whea_count <= 0.0 { return reason; }
    let suffix = format!("{} WHEA error{} detected during the test",
        whea_count as u64, if whea_count == 1.0 { "" } else { "s" });
    Some(append_reason(reason, &suffix).unwrap_or(suffix))
}

fn whea_error_count(whea: &Value) -> f64 {
    whea.get("errorCount").and_then(Value::as_f64).filter(|value| value.is_finite()).unwrap_or(0.0).max(0.0)
}

/// Reads an integer-ish workload counter. Accepts a JSON float (a fake seam can
/// inject `1.0`) so a real health counter is never silently read as zero, and
/// rejects negatives/non-numbers.
fn workload_count_opt(status: &Value, key: &str) -> Option<u64> {
    status.get(key).and_then(Value::as_f64)
        .filter(|value| value.is_finite() && *value >= 0.0)
        .map(|value| value.trunc().min(u64::MAX as f64) as u64)
}

fn workload_count(status: &Value, key: &str) -> u64 {
    workload_count_opt(status, key).unwrap_or(0)
}

/// The stress-check abort policy. Device-removed and render-integrity evidence
/// outranks a generic workload stop, and a workload that only ever ran
/// monitor-only (never active) is not a failure.
/// Device-loss wording a workload raises through its error text. Used only to
/// escalate an "unavailable" outcome; it never invents a TDR from a clean run.
fn mentions_device_loss(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    ["device removed", "device hung", "device_lost", "device lost", "0x887a0005", "0x887a0006"]
        .iter().any(|token| lower.contains(token))
}

fn workload_abort_reason(tdr_count: u64, artifact_error_count: u64, workload_active: bool,
    thread_finished: bool, workload_errors_grew: bool) -> Option<&'static str> {
    if tdr_count > 0 { Some("tdr") }
    else if artifact_error_count > 0 { Some("artifact-error") }
    else if workload_active && (workload_errors_grew || thread_finished) { Some("workload-error") }
    else { None }
}

/// Post-stop evidence outranks a reason the tick watchdog could only guess at.
///
/// `workload-stalled` describes a *symptom* - the progress counters stopped
/// moving - not a cause. Evidence found at the stop is the cause, so it
/// replaces that label in the same order the rest of the run uses:
/// `tdr` > `artifact-error` > `workload-hung` > `workload-error`. A TDR
/// always wins, because a removed device is the hardware event the run exists
/// to catch. Every other reason (a thermal/WHEA abort, a display driver fault,
/// a user cancel) is itself a cause and keeps its own label.
/// The classified verdict as the static string the status field carries.
///
/// `state.outcome` used to transport the RAW tick outcome ("completed"), while
/// the report carried the classifier's answer ("passed"), so a supervised run
/// that passed reached the renderer as "completed": its strict
/// `outcome === 'passed'` gate never fired and every pass was treated as "not
/// passed". The name is the only thing that changes here - `state.state` stays
/// the raw lifecycle value, and the classifier itself is untouched. An unknown
/// name keeps the raw outcome instead of inventing a verdict.
fn verdict_outcome_name(verdict: &Value) -> Option<&'static str> {
    match verdict.as_str()? {
        "passed" => Some("passed"),
        "warning" => Some("warning"),
        "no-workload" => Some("no-workload"),
        "unavailable" => Some("unavailable"),
        "aborted" => Some("aborted"),
        "cancelled" => Some("cancelled"),
        _ => None,
    }
}

fn upgrade_abort_reason(current: Option<&str>, late: Option<&str>) -> Option<String> {
    let Some(late) = late else { return current.map(str::to_owned); };
    match current {
        None => Some(late.to_owned()),
        // Hardware evidence win condition; never downgrade a recorded TDR.
        Some("tdr") => Some("tdr".to_owned()),
        _ if late == "tdr" => Some("tdr".to_owned()),
        // A progress/exit diagnosis is replaceable by real evidence.
        Some("workload-stalled" | "workload-hung" | "workload-error") => Some(late.to_owned()),
        Some(other) => Some(other.to_owned()),
    }
}

/// Only genuine Sysman faults fail a run. An unsupported interface is a lane
/// status, and an unreadable lane is "not verified" (unavailable), neither of
/// which is hardware evidence captured here.
fn sysman_fault_reason(sysman: &Value) -> Option<&'static str> {
    if sysman.get("requiresReset") == Some(&Value::Bool(true)) { Some("sysman-reset-required") }
    else if sysman.get("memoryDegraded") == Some(&Value::Bool(true)) { Some("sysman-memory-degraded") }
    else { None }
}

fn error_limit(error: &str) -> String {
    // Bound at 240 UTF-16 units without splitting a surrogate pair (which
    // would make `from_utf16` drop the whole message).
    let mut units: Vec<u16> = error.encode_utf16().take(240).collect();
    if units.last().is_some_and(|unit| (0xD800..=0xDBFF).contains(unit)) { units.pop(); }
    String::from_utf16(&units).unwrap_or_default()
}

fn push_missing(list: &mut Vec<String>, metric: &str) {
    if !list.iter().any(|item| item == metric) { list.push(metric.to_owned()); }
}

/// The engine families in the order a Stability log should read them. Copy and
/// 3-D first because that pair answers "was this a copy-only run".
const ENGINE_ORDER: &[&str] = &["3d", "copy", "compute", "videoDecode", "videoEncode", "other"];

/// Records the highest per-engine and per-node utilization seen so far. Util
/// only steps when a submission retires, so one sample can land in a gap; the
/// run summary keeps peaks instead of whatever the last sample happened to see.
fn record_engine_peaks(
    engines: &mut std::collections::BTreeMap<String, f64>,
    nodes: &mut std::collections::BTreeMap<u32, f64>,
    detail: &Value,
) {
    if let Some(rows) = detail.get("engines").and_then(Value::as_array) {
        for row in rows {
            let Some(name) = row.get("name").and_then(Value::as_str).filter(|name| !name.is_empty()) else { continue; };
            let Some(value) = row.get("utilPct").and_then(Value::as_f64).filter(|value| value.is_finite()) else { continue; };
            let slot = engines.entry(name.to_owned()).or_insert(value);
            *slot = slot.max(value);
        }
    }
    if let Some(rows) = detail.get("nodes").and_then(Value::as_array) {
        for row in rows {
            let Some(id) = row.get("node").and_then(Value::as_u64).and_then(|id| u32::try_from(id).ok()) else { continue; };
            let Some(value) = row.get("utilPct").and_then(Value::as_f64).filter(|value| value.is_finite()) else { continue; };
            let slot = nodes.entry(id).or_insert(value);
            *slot = slot.max(value);
        }
    }
}

fn engine_peak_summary(peaks: &std::collections::BTreeMap<String, f64>) -> String {
    let mut names: Vec<&String> = peaks.keys().collect();
    names.sort_by_key(|name| ENGINE_ORDER.iter().position(|known| known == name).unwrap_or(ENGINE_ORDER.len()));
    names.iter().map(|name| format!("{}:{:.0}", name, peaks[*name])).collect::<Vec<_>>().join(",")
}

fn node_peak_summary(peaks: &std::collections::BTreeMap<u32, f64>) -> String {
    peaks.iter().map(|(id, value)| format!("{id}:{value:.0}")).collect::<Vec<_>>().join(",")
}

fn finite_metric(source: &Value, key: &str) -> Value {
    source.get(key).and_then(Value::as_f64).filter(|value| value.is_finite()).map(|value| json!(value)).unwrap_or(Value::Null)
}

fn metrics_of(source: &Value, normalized: &Value) -> Value {
    let fan_rpm = source.get("fanRpm").and_then(Value::as_array).and_then(|values| values.first())
        .and_then(Value::as_f64).filter(|value| value.is_finite());
    let vram_temp = source.get("vramTempC").and_then(Value::as_f64).filter(|value| value.is_finite())
        .or_else(|| source.get("memTempC").and_then(Value::as_f64).filter(|value| value.is_finite()));
    let gpu_util = source.get("gpuUtilPct").and_then(Value::as_f64).filter(|value| value.is_finite())
        .or_else(|| normalized.get("utilPct").and_then(Value::as_f64).filter(|value| value.is_finite()));
    json!({
        "gpuVoltageV":finite_metric(source, "gpuVoltageV"),
        "throttle":source.get("throttle").filter(|v| v.is_object()).cloned().unwrap_or(Value::Null),
        "gpuClockMhz":finite_metric(source, "gpuClockMhz"),
        "vramClockMhz":finite_metric(source, "memClockMhz"),
        "powerW":normalized.get("powerW").filter(|value| !value.is_null()).cloned().unwrap_or(Value::Null),
        "fanRpm":fan_rpm.map(|value| json!(value)).unwrap_or(Value::Null),
        "currentTempC":normalized.get("temperatureC").filter(|value| !value.is_null()).cloned().unwrap_or(Value::Null),
        "vramTempC":vram_temp.map(|value| json!(value)).unwrap_or(Value::Null),
        "vramTempSource":source.get("vramTempSource").and_then(Value::as_str)
            .filter(|source| ["igcl","lhm"].contains(source)).map(|source| json!(source)).unwrap_or(Value::Null),
        "gpuUtilPct":gpu_util.map(|value| json!(value)).unwrap_or(Value::Null),
        "vramUsedBytes":finite_metric(source, "gpuMemUsedBytes"),
    })
}

fn fallback_sample(received_ms: f64, error: &str) -> Value {
    json!({
        "sampledAtMs":received_ms,"receivedAtMs":received_ms,"sourceTimestampMs":received_ms,
        "sample":{},"utilPct":Value::Null,"temperatureC":Value::Null,"powerW":Value::Null,
        "fps":Value::Null,"present":false,"foreground":false,
        "readError":error_limit(error),"driverError":false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::tdr_policy::{TdrState, TdrValues, TdrVerdict, CODE_REBOOT_PENDING, CODE_UNSAFE};
    use std::{collections::VecDeque, sync::atomic::{AtomicUsize, Ordering}};

    #[test]
    fn curve_runtime_metrics_and_intensity_are_defensive() {
        let metrics = metrics_of(&json!({"gpuVoltageV":0.95,"throttle":{"power":true}}), &json!({}));
        assert_eq!(metrics["gpuVoltageV"], json!(0.95));
        assert_eq!(metrics["throttle"]["power"], json!(true));
        assert_eq!(plan_intensity(&json!({"workloadPlanIntensity":0.1})), 0.25);
        assert_eq!(plan_intensity(&json!({})), 1.0);
    }

    #[test]
    fn engine_peaks_keep_the_busiest_sample_and_read_in_engine_order() {
        let mut engines = std::collections::BTreeMap::new();
        let mut nodes = std::collections::BTreeMap::new();
        record_engine_peaks(&mut engines, &mut nodes, &json!({
            "engines":[{"name":"copy","utilPct":97.0},{"name":"3d","utilPct":0.0}],
            "nodes":[{"node":0,"utilPct":0.0},{"node":1,"utilPct":97.0}],
        }));
        // A later, quieter sample must not overwrite the busy phase: the whole
        // point of reporting peaks is that 0 % is often just a sampling gap.
        record_engine_peaks(&mut engines, &mut nodes, &json!({
            "engines":[{"name":"copy","utilPct":12.0},{"name":"3d","utilPct":41.0}],
            "nodes":[{"node":1,"utilPct":12.0}],
        }));
        assert_eq!(engine_peak_summary(&engines), "3d:41,copy:97");
        assert_eq!(node_peak_summary(&nodes), "0:0,1:97");
        record_engine_peaks(&mut engines, &mut nodes, &Value::Null);
        assert_eq!(engine_peak_summary(&engines), "3d:41,copy:97");
        assert_eq!(engine_peak_summary(&std::collections::BTreeMap::new()), "");
    }

    #[test]
    fn metric_aggregates_summarize_count_min_mean_max() {
        let mut stats = [MetricAggregate::default(); AGGREGATE_METRICS.len()];
        for sample in [
            json!({"powerW":100.0,"currentTempC":60.0,"gpuClockMhz":2800.0,"vramClockMhz":2375.0,"gpuUtilPct":80.0}),
            json!({"powerW":140.0,"currentTempC":64.0,"gpuClockMhz":2600.0,"vramClockMhz":2375.0,"gpuUtilPct":100.0}),
            // A sample with a missing metric must not drag the statistics to 0.
            json!({"powerW":Value::Null,"currentTempC":62.0,"gpuClockMhz":Value::Null,"vramClockMhz":2375.0,"gpuUtilPct":90.0}),
        ] { record_metric_aggregates(&mut stats, &sample); }
        let out = metric_stats_json(&stats);
        assert_eq!(out["powerW"]["count"], json!(2));
        assert_eq!(out["powerW"]["min"], json!(100.0));
        assert_eq!(out["powerW"]["mean"], json!(120.0));
        assert_eq!(out["powerW"]["max"], json!(140.0));
        // The sampler's `gpuClockMhz` is reported as `coreClockMhz`.
        assert_eq!(out["coreClockMhz"]["count"], json!(2));
        assert_eq!(out["coreClockMhz"]["min"], json!(2600.0));
        assert_eq!(out["coreClockMhz"]["max"], json!(2800.0));
        assert_eq!(out["vramClockMhz"]["count"], json!(3));
        assert_eq!(out["gpuUtilPct"]["max"], json!(100.0));
        assert_eq!(out["currentTempC"]["mean"], json!(62.0));
    }

    #[test]
    fn a_single_sample_run_reports_min_mean_max_and_an_absent_metric_stays_null() {
        let mut stats = [MetricAggregate::default(); AGGREGATE_METRICS.len()];
        record_metric_aggregates(&mut stats, &json!({
            "powerW":122.0,"currentTempC":60.0,"gpuClockMhz":2850.0,"vramClockMhz":2375.0,"gpuUtilPct":100.0,
        }));
        assert_eq!(metric_stats_json(&stats)["powerW"], json!({"count":1,"min":122.0,"mean":122.0,"max":122.0}));
        // A metric that never arrived keeps a zero count instead of a fake 0 W.
        let mut empty = [MetricAggregate::default(); AGGREGATE_METRICS.len()];
        empty[0].observe(None);
        assert_eq!(metric_stats_json(&empty)["powerW"]["count"], json!(0));
        assert!(metric_stats_json(&empty)["powerW"]["mean"].is_null());
    }

    #[test]
    fn vram_temperature_aggregates_skip_nulls_and_report_nothing_when_never_measured() {
        // All present: the same count/min/mean/max shape as the core temperature.
        let mut present = [MetricAggregate::default(); AGGREGATE_METRICS.len()];
        for value in [55.0, 61.0, 58.0] {
            record_metric_aggregates(&mut present, &json!({"vramTempC": value}));
        }
        assert_eq!(metric_stats_json(&present)["vramTempC"],
            json!({"count":3,"min":55.0,"mean":58.0,"max":61.0}));

        // Mixed: nulls, absent keys and non-numbers are skipped, not counted as
        // 0 °C, so one missing reading cannot drag the aggregate down.
        let mut mixed = [MetricAggregate::default(); AGGREGATE_METRICS.len()];
        for sample in [
            json!({"vramTempC": Value::Null}),
            json!({"vramTempC": 70.0}),
            json!({}),
            json!({"vramTempC": "71"}),
            json!({"vramTempC": 66.0}),
        ] { record_metric_aggregates(&mut mixed, &sample); }
        let mixed_stats = metric_stats_json(&mixed);
        assert_eq!(mixed_stats["vramTempC"]["count"], json!(2));
        assert_eq!(mixed_stats["vramTempC"]["min"], json!(66.0));
        assert_eq!(mixed_stats["vramTempC"]["mean"], json!(68.0));
        assert_eq!(mixed_stats["vramTempC"]["max"], json!(70.0));

        // All null: count 0 with null values here. The normaliser then omits the
        // key entirely, exactly like every other aggregate - never a fake 0 °C.
        let mut absent = [MetricAggregate::default(); AGGREGATE_METRICS.len()];
        record_metric_aggregates(&mut absent, &json!({"vramTempC": Value::Null}));
        assert_eq!(metric_stats_json(&absent)["vramTempC"],
            json!({"count":0,"min":Value::Null,"mean":Value::Null,"max":Value::Null}));
    }

    #[test]
    fn the_vram_aggregate_reads_the_sampler_field_and_its_lhm_fallback() {
        // IGCL reports vramTempC; an LHM-only sample carries memTempC. Both feed
        // the same aggregate, as they already do the per-sample metric.
        let mut stats = [MetricAggregate::default(); AGGREGATE_METRICS.len()];
        record_metric_aggregates(&mut stats, &metrics_of(
            &json!({"vramTempC": 64.0}), &json!({})));
        record_metric_aggregates(&mut stats, &metrics_of(
            &json!({"memTempC": 68.0}), &json!({})));
        assert_eq!(metric_stats_json(&stats)["vramTempC"],
            json!({"count":2,"min":64.0,"mean":66.0,"max":68.0}));
    }

    #[test]
    fn snapshot_units_flag_percent_devices_and_derive_watts_only_when_known() {
        // A B580 reports the power limit as a percentage of its reference power.
        let percent = snapshot_unit_fields("Intel(R) Arc(TM) B580 Graphics 12GB GDDR6",
            &json!({"powerLimitW":100.0,"tempLimitC":100.0}),
            &json!({"powerLimitW":"%","tempLimitC":"%"}));
        assert_eq!(percent["powerLimitUnits"], json!("%"));
        assert_eq!(percent["tempLimitUnits"], json!("%"));
        assert_eq!(percent["powerLimitWatts"], json!(217.0));
        // A genuine watt device keeps its own units and gains no derived value.
        let watts = snapshot_unit_fields("Intel(R) Arc(TM) A770 Graphics",
            &json!({"powerLimitW":190.0,"tempLimitC":90.0}),
            &json!({"powerLimitW":"W","tempLimitC":"C"}));
        assert_eq!(watts["powerLimitUnits"], json!("W"));
        assert_eq!(watts["tempLimitUnits"], json!("C"));
        assert!(watts.get("powerLimitWatts").is_none());
        // A percentage on an unknown board is labelled, but no watts are invented.
        let unknown = snapshot_unit_fields("Some GPU", &json!({"powerLimitW":80.0}), &json!({"powerLimitW":"%"}));
        assert_eq!(unknown["powerLimitUnits"], json!("%"));
        assert!(unknown.get("powerLimitWatts").is_none());
        // No reported units means no annotation at all.
        assert_eq!(snapshot_unit_fields("Intel Arc B580", &json!({}), &Value::Null), json!({}));
    }

    struct TestClock { ms: Mutex<f64> }
    impl TestClock {
        fn new(ms: f64) -> Arc<Self> { Arc::new(Self { ms: Mutex::new(ms) }) }
        fn advance(&self, ms: f64) { *self.ms.lock().unwrap() += ms; }
    }
    impl RunClock for TestClock {
        fn now_ms(&self) -> f64 { *self.ms.lock().unwrap() }
        fn now_iso(&self) -> String { "2026-01-01T00:00:00.000Z".into() }
    }

    struct TestSleeper { clock: Arc<TestClock> }
    impl RunSleeper for TestSleeper {
        fn sleep(&self, duration: Duration) { self.clock.advance(duration.as_millis() as f64); }
    }

    #[derive(Default)]
    struct ManualSpawner { tasks: Mutex<Vec<Box<dyn FnOnce() + Send>>> }
    impl RunSpawner for ManualSpawner {
        fn spawn(&self, task: Box<dyn FnOnce() + Send>) -> Result<(), String> {
            self.tasks.lock().unwrap().push(task); Ok(())
        }
    }
    impl ManualSpawner {
        fn run_all(&self) {
            loop {
                let task = { let mut tasks = self.tasks.lock().unwrap(); if tasks.is_empty() { None } else { Some(tasks.remove(0)) } };
                match task { Some(task) => task(), None => break }
            }
        }
    }

    struct FakeWorkload {
        log: Arc<Mutex<Vec<&'static str>>>,
        result: Value,
        starts: AtomicUsize,
        stops: AtomicUsize,
        status: Mutex<Value>,
        /// A status the fake installs when it is stopped, so tests can prove
        /// the report reads the post-stop snapshot.
        stop_status: Mutex<Option<Value>>,
        /// The target the runtime asked the workload to start with, so the
        /// per-run probe interval is observable at this seam.
        start_target: Mutex<Option<Value>>,
        /// Advanced when a live status carries no explicit `workloadSubmits`,
        /// so the stall watchdog sees the progress a real submit thread makes.
        submits: AtomicU64,
    }
    impl FakeWorkload {
        fn new(log: Arc<Mutex<Vec<&'static str>>>, result: Value) -> Arc<Self> {
            Arc::new(Self { log, result, starts: AtomicUsize::new(0), stops: AtomicUsize::new(0),
                status: Mutex::new(json!({"active":false})), stop_status: Mutex::new(None),
                start_target: Mutex::new(None), submits: AtomicU64::new(0) })
        }
    }
    impl WorkloadController for FakeWorkload {
        fn start(&self, _target: &Value) -> Result<Value, String> {
            self.starts.fetch_add(1, Ordering::SeqCst);
            *self.start_target.lock().unwrap() = Some(_target.clone());
            self.log.lock().unwrap().push("workload.start");
            // A real workload's status() reports the live counters; the fake
            // seeds them from its start result so the probe counters are
            // observable through the same seam.
            let counter = |key: &str| self.result.get(key).cloned().unwrap_or(json!(0));
            let mut status = self.status.lock().unwrap();
            // Never overwrite a status a test injected BEFORE start.
            let untouched = status.as_object().is_some_and(|map| {
                map.len() == 1 && map.get("active") == Some(&Value::Bool(false))
            });
            if untouched {
                *status = json!({
                    "active":true,
                    "workloadProfile":_target.get("workloadProfile").cloned().unwrap_or(json!("soak")),
                    "workloadLevel":self.result.get("workloadLevel").cloned().unwrap_or(Value::Null),
                    "workloadLevelTicks":self.result.get("workloadLevelTicks").cloned().unwrap_or(Value::Null),
                    "workloadCycleMs":self.result.get("workloadCycleMs").cloned().unwrap_or(Value::Null),
                    "workloadPlanIntensity":self.result.get("workloadPlanIntensity").cloned().unwrap_or(json!(1.0)),
                    "tdrCount":counter("tdrCount"),
                    "artifactErrorCount":counter("artifactErrorCount"),
                    "artifactChecks":counter("artifactChecks"),
                    "workloadFramesInFlight":counter("workloadFramesInFlight"),
                    "workloadSweepPasses":counter("workloadSweepPasses"),
                    "workloadBandwidthBytesPerSec":counter("workloadBandwidthBytesPerSec"),
                    // Basis and the DRAM-comparable unique figure travel with
                    // the legacy counter, exactly as the real workload emits them.
                    "workloadBandwidthBasis":"issued",
                    "workloadUniqueBytes":counter("workloadUniqueBytes"),
                    "workloadUniqueBytesPerSec":counter("workloadUniqueBytesPerSec"),
                    "workloadUniqueBytesBasis":"unique",
                    "workloadUniqueBytesExceedsPeak":false,
                    "workloadPeakBytesPerSec":self.result.get("workloadPeakBytesPerSec")
                        .cloned().unwrap_or(json!(WORKLOAD_DRAM_PEAK_BYTES_PER_SEC)),
                    // The plan's own unique rate: the host load gate compares
                    // the measured window to this, exactly as the real status
                    // publishes it.
                    "workloadPlanUniqueBytesPerSec":counter("workloadPlanUniqueBytesPerSec"),
                    // Cadence and worst probe wait, so the report telemetry is
                    // observable through the same seam the real thread uses.
                    "workloadProbeInterval":counter("workloadProbeInterval"),
                    "workloadProbeWaitMsMax":counter("workloadProbeWaitMsMax"),
                });
            }
            Ok(self.result.clone())
        }
        fn stop(&self) -> Result<(), String> {
            self.stops.fetch_add(1, Ordering::SeqCst);
            self.log.lock().unwrap().push("workload.stop");
            if let Some(status) = self.stop_status.lock().unwrap().clone() {
                *self.status.lock().unwrap() = status;
            }
            Ok(())
        }
        fn status(&self) -> Value {
            let mut status = self.status.lock().unwrap().clone();
            // A real workload's submit counter advances every poll. A live fake
            // status with no explicit counter gets one; a test that wants a
            // frozen workload injects its own `workloadSubmits`.
            if status.get("active") == Some(&Value::Bool(true))
                && status.get("workloadSubmits").is_none() {
                let next = self.submits.fetch_add(1, Ordering::SeqCst) + 1;
                if let Some(map) = status.as_object_mut() {
                    map.insert("workloadSubmits".into(), json!(next));
                }
            }
            status
        }
    }

    struct FakeSysman { state: Arc<Mutex<Value>> }
    impl SysmanLane for FakeSysman {
        fn start(&self, _target: &Value) -> Result<Value, String> { Ok(self.state.lock().unwrap().clone()) }
        fn snapshot(&self) -> Value { self.state.lock().unwrap().clone() }
        fn stop(&self) -> Result<Value, String> { Ok(self.snapshot()) }
    }

    struct FakeWhea { log: Arc<Mutex<Vec<&'static str>>>, state: Mutex<Value>, stop_state: Value }
    impl FakeWhea {
        fn new(log: Arc<Mutex<Vec<&'static str>>>, stop_state: Value) -> Arc<Self> {
            Arc::new(Self { log, state: Mutex::new(json!({"available":true,"checked":true,"errorCount":0,"error":null})), stop_state })
        }
    }
    impl WheaLane for FakeWhea {
        fn start(&self, _started_at_ms: f64, _target: &Value) -> Result<Value, String> {
            self.log.lock().unwrap().push("whea.start");
            let mut state = self.state.lock().unwrap();
            let baseline = state["errorCount"].as_f64().unwrap_or(0.0);
            state["baselineErrorCount"] = json!(baseline);
            Ok(state.clone())
        }
        fn snapshot(&self) -> Value { self.state.lock().unwrap().clone() }
        fn stop(&self) -> Result<Value, String> {
            self.log.lock().unwrap().push("whea.stop");
            let mut stopped = self.stop_state.clone();
            let observed = whea_error_count(&self.state.lock().unwrap());
            if whea_error_count(&stopped) < observed { stopped["errorCount"] = json!(observed); }
            *self.state.lock().unwrap() = stopped.clone();
            Ok(stopped)
        }
    }

    struct RecordingSink {
        log: Arc<Mutex<Vec<&'static str>>>,
        reports: Mutex<Vec<Value>>,
        fail: Mutex<Option<String>>,
        /// 0 = never; otherwise the 1-based append call that fails. Lets a
        /// test succeed the pending append and fail only the final one.
        fail_after: AtomicUsize,
        appends: AtomicUsize,
    }
    impl ReportSink for RecordingSink {
        fn append(&self, report: &Value) -> Result<Value, String> {
            self.log.lock().unwrap().push("append");
            let call = self.appends.fetch_add(1, Ordering::SeqCst) + 1;
            if let Some(error) = self.fail.lock().unwrap().clone() { return Err(error); }
            if self.fail_after.load(Ordering::SeqCst) == call {
                return Err("the report store rejected the append".into());
            }
            self.reports.lock().unwrap().push(report.clone());
            Ok(report.clone())
        }
    }

    /// Fake tuning-safety owner. Every call is recorded in order, so the
    /// journal-first sequence and the no-clear-on-failure rule are observable
    /// without a GPU.
    struct FakeTuningSafety {
        calls: Mutex<Vec<&'static str>>,
        lkg: Mutex<Option<Value>>,
        apply_error: Mutex<Option<String>>,
        verify: Mutex<Result<bool, String>>,
        lease: std::sync::atomic::AtomicBool,
        write_fence: std::sync::atomic::AtomicBool,
        clears: AtomicUsize,
        /// The device the held lease belongs to (the manual-apply lease the
        /// host claimed before a Tuning-page setter).
        owned_device: Mutex<Option<String>>,
        /// Validation-pass clears that matched the held device.
        validation_clears: AtomicUsize,
        /// Every `record_lkg` call, as (device, run id).
        recorded: Mutex<Vec<(String, String)>>,
        /// An injected LKG write failure (the run must still finish).
        record_error: Mutex<Option<String>>,
        /// The end state a verification LANDS on, when it is not the plan's
        /// target: the owner's documented fallback (an LKG read-back that
        /// missed and was proven at stock). None verifies the plan's target.
        landed: Mutex<Option<(RevertTarget, Option<String>)>>,
        /// Why no session LKG could be used, when the fake host knows.
        lkg_note: Mutex<Option<String>>,
    }

    impl FakeTuningSafety {
        fn new() -> Arc<Self> {
            Arc::new(Self { calls: Mutex::new(Vec::new()), lkg: Mutex::new(None),
                apply_error: Mutex::new(None), verify: Mutex::new(Ok(true)),
                lease: std::sync::atomic::AtomicBool::new(false),
                write_fence: std::sync::atomic::AtomicBool::new(false),
                clears: AtomicUsize::new(0),
                owned_device: Mutex::new(None),
                validation_clears: AtomicUsize::new(0),
                recorded: Mutex::new(Vec::new()),
                record_error: Mutex::new(None),
                landed: Mutex::new(None),
                lkg_note: Mutex::new(None) })
        }
        fn recorded(&self) -> Vec<(String, String)> { self.recorded.lock().unwrap().clone() }
        fn calls(&self) -> Vec<&'static str> { self.calls.lock().unwrap().clone() }
        fn lease_pending(&self) -> bool { self.lease.load(Ordering::SeqCst) }
        fn clears(&self) -> usize { self.clears.load(Ordering::SeqCst) }
        fn validation_clears(&self) -> usize { self.validation_clears.load(Ordering::SeqCst) }
        /// Hold a manual-apply lease for `device`, as the Tuning-page hook does.
        fn hold_manual_lease(&self, device: &str) {
            self.lease.store(true, Ordering::SeqCst);
            *self.owned_device.lock().unwrap() = Some(device.to_owned());
        }
    }

    impl TuningSafetyIo for FakeTuningSafety {
        fn write_lease(&self, plan: &RevertPlan) -> Result<(), String> {
            self.calls.lock().unwrap().push("write_lease");
            // The production owner ADOPTS a pending same-device zero/None
            // manual-apply lease instead of refusing it (store-backed test in
            // native_tuning_safety.rs), and still refuses another device's
            // record. This fake models exactly that split, so a runtime test
            // cannot pass by assuming an overwrite of a foreign lease.
            if self.lease.load(Ordering::SeqCst) {
                let owned = self.owned_device.lock().unwrap().clone();
                if owned.as_deref() != Some(plan.device_key()) {
                    return Err("an Auto-OC journal is already pending; the revert lease was not written".into());
                }
                return Ok(());
            }
            self.lease.store(true, Ordering::SeqCst);
            *self.owned_device.lock().unwrap() = Some(plan.device_key().to_owned());
            Ok(())
        }
        fn apply_revert(&self, _plan: &RevertPlan) -> Result<(), String> {
            self.calls.lock().unwrap().push("apply_revert");
            self.apply_error.lock().unwrap().clone().map_or(Ok(()), Err)
        }
        fn verify_revert(&self, plan: &RevertPlan) -> Result<RevertVerification, String> {
            self.calls.lock().unwrap().push("verify_revert");
            if let Some((target, note)) = self.landed.lock().unwrap().clone() {
                return Ok(match note {
                    Some(note) => RevertVerification::landed(target, note),
                    None => RevertVerification::verified(target),
                });
            }
            match self.verify.lock().unwrap().clone()? {
                true => Ok(RevertVerification::verified(plan.target())),
                false => Ok(RevertVerification::missed(plan.target(), None)),
            }
        }
        fn clear_lease(&self) -> Result<(), String> {
            self.calls.lock().unwrap().push("clear_lease");
            if !self.lease.load(Ordering::SeqCst) { return Err("no lease is pending".into()); }
            self.lease.store(false, Ordering::SeqCst);
            self.clears.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
        fn clear_lease_on_validation_pass(&self, device_key: &str) {
            self.calls.lock().unwrap().push("clear_lease_on_validation_pass");
            let owned = self.owned_device.lock().unwrap().clone();
            if owned.as_deref() != Some(device_key) { return; }
            if self.lease.swap(false, Ordering::SeqCst) {
                self.validation_clears.fetch_add(1, Ordering::SeqCst);
            }
        }
        fn session_lkg(&self, _device_key: &str) -> Option<Value> { self.lkg.lock().unwrap().clone() }
        fn lkg_unavailable_note(&self, _device_key: &str) -> Option<String> {
            self.lkg_note.lock().unwrap().clone()
        }
        fn record_lkg(&self, device_key: &str, run_id: &str) -> Result<Option<Value>, String> {
            self.calls.lock().unwrap().push("record_lkg");
            self.recorded.lock().unwrap().push((device_key.to_owned(), run_id.to_owned()));
            self.record_error.lock().unwrap().clone().map_or(Ok(None), Err)
        }
        fn revert_write_in_flight(&self) -> bool { self.write_fence.load(Ordering::SeqCst) }
        fn manual_lease_pending(&self, device_key: &str) -> bool {
            self.lease.load(Ordering::SeqCst)
                && self.owned_device.lock().unwrap().as_deref() == Some(device_key)
        }
    }

    struct FakeTuningSafetyRef(Arc<FakeTuningSafety>);
    impl TuningSafetyIo for FakeTuningSafetyRef {
        fn write_lease(&self, plan: &RevertPlan) -> Result<(), String> { self.0.write_lease(plan) }
        fn apply_revert(&self, plan: &RevertPlan) -> Result<(), String> { self.0.apply_revert(plan) }
        fn verify_revert(&self, plan: &RevertPlan) -> Result<RevertVerification, String> {
            self.0.verify_revert(plan)
        }
        fn clear_lease(&self) -> Result<(), String> { self.0.clear_lease() }
        fn clear_lease_on_validation_pass(&self, device_key: &str) {
            self.0.clear_lease_on_validation_pass(device_key)
        }
        fn session_lkg(&self, device_key: &str) -> Option<Value> { self.0.session_lkg(device_key) }
        fn lkg_unavailable_note(&self, device_key: &str) -> Option<String> {
            self.0.lkg_unavailable_note(device_key)
        }
        fn record_lkg(&self, device_key: &str, run_id: &str) -> Result<Option<Value>, String> {
            self.0.record_lkg(device_key, run_id)
        }
        fn revert_write_in_flight(&self) -> bool { self.0.revert_write_in_flight() }
        fn manual_lease_pending(&self, device_key: &str) -> bool {
            self.0.manual_lease_pending(device_key)
        }
    }

    fn push(log: &Arc<Mutex<Vec<&'static str>>>, entry: &'static str) { log.lock().unwrap().push(entry); }

    fn emitter(log: Arc<Mutex<Vec<&'static str>>>, statuses: Arc<Mutex<Vec<Value>>>) -> Box<dyn Fn(&Value) + Send + Sync> {
        Box::new(move |status| {
            if status["state"] == json!("completed") || status["state"] == json!("aborted") { push(&log, "publish"); }
            statuses.lock().unwrap().push(status.clone());
        })
    }

    fn target(key: &str) -> Value {
        json!({"id":2,"name":"Intel Arc B580","deviceKey":key,"pciVendorId":"0x8086","pciDeviceId":"0x56a0",
            "luid":"0:1","graphicsClockMHz":2800,"vramBytes":12_000_000_000u64})
    }

    fn good_sample() -> Value {
        json!({
            "sample":{"gpuClockMhz":2400,"memClockMhz":9500,"gpuUtilPct":95,"tempC":60,"powerW":150,
                "fanRpm":[1800],"vramTempC":65,"gpuMemUsedBytes":1234},
            "fpsSample":{"fps":60},"foregroundProcess":{"pid":42},
        })
    }

    fn static_resolver(value: Option<Value>) -> Box<dyn Fn(&str) -> Option<Value> + Send + Sync> {
        Box::new(move |_| value.clone())
    }

    struct Harness {
        runtime: StabilityRuntime,
        spawner: Arc<ManualSpawner>,
        workload: Option<Arc<FakeWorkload>>,
        whea: Arc<FakeWhea>,
        reports: Arc<RecordingSink>,
        statuses: Arc<Mutex<Vec<Value>>>,
        log: Arc<Mutex<Vec<&'static str>>>,
        telemetry_ensures: Arc<AtomicUsize>,
        telemetry_error: Arc<Mutex<Option<String>>>,
    }

    fn harness(target_value: Option<Value>, sample: impl Fn(&Value) -> Value + Send + Sync + 'static,
        settings: Value, workload_result: Option<Value>, whea_stop: Value, fail_append: Option<String>) -> Harness {
        harness_with_engine_detail(target_value, sample, settings, workload_result, whea_stop, fail_append, Value::Null, None)
    }

    fn harness_with_engine_detail(target_value: Option<Value>, sample: impl Fn(&Value) -> Value + Send + Sync + 'static,
        settings: Value, workload_result: Option<Value>, whea_stop: Value, fail_append: Option<String>,
        engine_detail: Value, sysman: Option<Box<dyn SysmanLane>>) -> Harness {
        let log = Arc::new(Mutex::new(Vec::new()));
        let workload = workload_result.map(|result| FakeWorkload::new(log.clone(), result));
        harness_full(static_resolver(target_value), sample, settings, workload, log, whea_stop,
            fail_append, engine_detail, sysman, None)
    }

    /// The one construction site for every fake seam. Callers that need to
    /// observe or drive the workload between ticks pass their own
    /// `FakeWorkload` and the log it should write to.
    fn harness_full(
        resolve_target: Box<dyn Fn(&str) -> Option<Value> + Send + Sync>,
        sample: impl Fn(&Value) -> Value + Send + Sync + 'static,
        settings: Value,
        workload: Option<Arc<FakeWorkload>>,
        log: Arc<Mutex<Vec<&'static str>>>,
        whea_stop: Value,
        fail_append: Option<String>,
        engine_detail: Value,
        sysman: Option<Box<dyn SysmanLane>>,
        tdr_policy: Option<Box<dyn TdrSource>>,
    ) -> Harness {
        harness_build(resolve_target, sample, settings, workload, log, whea_stop, fail_append,
            engine_detail, sysman, tdr_policy, None)
    }

    #[allow(clippy::too_many_arguments)]
    fn harness_build(
        resolve_target: Box<dyn Fn(&str) -> Option<Value> + Send + Sync>,
        sample: impl Fn(&Value) -> Value + Send + Sync + 'static,
        settings: Value,
        workload: Option<Arc<FakeWorkload>>,
        log: Arc<Mutex<Vec<&'static str>>>,
        whea_stop: Value,
        fail_append: Option<String>,
        engine_detail: Value,
        sysman: Option<Box<dyn SysmanLane>>,
        tdr_policy: Option<Box<dyn TdrSource>>,
        tuning: Option<Arc<FakeTuningSafety>>,
    ) -> Harness {
        let clock = TestClock::new(1_800_000_000_000.0);
        let spawner = Arc::new(ManualSpawner::default());
        let statuses = Arc::new(Mutex::new(Vec::new()));
        let whea = FakeWhea::new(log.clone(), whea_stop);
        let reports = Arc::new(RecordingSink { log: log.clone(), reports: Mutex::new(Vec::new()),
            fail: Mutex::new(fail_append), fail_after: AtomicUsize::new(0), appends: AtomicUsize::new(0) });
        let telemetry_ensures = Arc::new(AtomicUsize::new(0));
        let telemetry_ensure_count = telemetry_ensures.clone();
        let telemetry_error = Arc::new(Mutex::new(None));
        let telemetry_failure = telemetry_error.clone();
        let runtime = StabilityRuntime::new(StabilityRuntimeDeps {
            resolve_target,
            sample_target: Box::new(sample),
            engine_detail: Box::new(move |_| engine_detail.clone()),
            settings_snapshot: Box::new(move |_| settings.clone()),
            ensure_telemetry: Box::new(move |_| {
                telemetry_ensure_count.fetch_add(1, Ordering::SeqCst);
                telemetry_failure.lock().unwrap().clone().map_or(Ok(()), Err)
            }),
            workload: workload.clone().map(|workload| Box::new(FakeWorkloadRef(workload)) as Box<dyn WorkloadController>),
            whea: Some(Box::new(FakeWheaRef(whea.clone()))),
            sysman,
            tdr_policy,
            tuning: tuning.clone().map(|tuning| Box::new(FakeTuningSafetyRef(tuning)) as Box<dyn TuningSafetyIo>),
            reports: Box::new(RecordingSinkRef(reports.clone())),
            emit: emitter(log.clone(), statuses.clone()),
            clock: Box::new(TestClockRef(clock.clone())),
            sleeper: Box::new(TestSleeper { clock: clock.clone() }),
            spawner: Box::new(ManualSpawnerRef(spawner.clone())),
        });
        Harness { runtime, spawner, workload, whea, reports, statuses, log, telemetry_ensures, telemetry_error }
    }

    // Thin forwarding wrappers keep the shared test doubles inspectable while
    // the runtime owns boxed trait objects.
    struct FakeWorkloadRef(Arc<FakeWorkload>);
    impl WorkloadController for FakeWorkloadRef {
        fn start(&self, target: &Value) -> Result<Value, String> { self.0.start(target) }
        fn stop(&self) -> Result<(), String> { self.0.stop() }
        fn status(&self) -> Value { self.0.status() }
    }
    struct FakeWheaRef(Arc<FakeWhea>);
    impl WheaLane for FakeWheaRef {
        fn start(&self, started_at_ms: f64, target: &Value) -> Result<Value, String> { self.0.start(started_at_ms, target) }
        fn snapshot(&self) -> Value { self.0.snapshot() }
        fn stop(&self) -> Result<Value, String> { self.0.stop() }
    }
    struct RecordingSinkRef(Arc<RecordingSink>);
    impl ReportSink for RecordingSinkRef {
        fn append(&self, report: &Value) -> Result<Value, String> { self.0.append(report) }
    }
    struct TestClockRef(Arc<TestClock>);
    impl RunClock for TestClockRef {
        fn now_ms(&self) -> f64 { self.0.now_ms() }
        fn now_iso(&self) -> String { self.0.now_iso() }
    }
    struct ManualSpawnerRef(Arc<ManualSpawner>);
    impl RunSpawner for ManualSpawnerRef {
        fn spawn(&self, task: Box<dyn FnOnce() + Send>) -> Result<(), String> { self.0.spawn(task) }
    }

    fn default_harness() -> Harness {
        harness(Some(target("gpu-a")), |_| good_sample(), json!({}),
            Some(json!({"started":true,"adapterLuid":"0:1","artifactChecks":4})), json!({"available":true,"checked":true,"errorCount":0,"error":null}), None)
    }

    /// The default fake host plus a tuning-safety owner.
    fn harness_with_tuning(tuning: Arc<FakeTuningSafety>) -> Harness {
        let log = Arc::new(Mutex::new(Vec::new()));
        let workload = FakeWorkload::new(log.clone(), json!({"started":true,"adapterLuid":"0:1","artifactChecks":4}));
        harness_build(static_resolver(Some(target("gpu-a"))), |_| good_sample(), json!({}),
            Some(workload), log, json!({"available":true,"checked":true,"errorCount":0,"error":null}),
            None, Value::Null, None, None, Some(tuning))
    }

    fn abort_payload(on_abort: &str, validation: bool) -> Value {
        json!({"deviceKey":"gpu-a","cadenceMs":500,"durationSec":30,
            "onAbort":on_abort,"validation":validation})
    }

    fn default_harness_with_sysman(state: Value) -> Harness {
        harness_with_engine_detail(Some(target("gpu-a")), |_| good_sample(), json!({}),
            Some(json!({"started":true,"adapterLuid":"0:1","artifactChecks":4})),
            json!({"available":true,"checked":true,"errorCount":0,"error":null}), None, Value::Null,
            Some(Box::new(FakeSysman { state: Arc::new(Mutex::new(state)) })))
    }

    fn start_payload(cadence: u64, duration: u64) -> Value {
        json!({"deviceKey":"gpu-a","cadenceMs":cadence,"durationSec":duration})
    }

    #[test]
    fn abort_policy_covers_temperature_whea_and_workload_health() {
        assert_eq!(abort_reason_for(Some(89.9), 0.0), None);
        assert_eq!(abort_reason_for(Some(90.0), 0.0), Some("gpu-temperature"));
        assert_eq!(abort_reason_for(Some(70.0), 1.0), Some("whea"));
        assert_eq!(abort_reason_for(None, 0.0), None);
        // Stress-check failures have distinct reasons, and the device-removed
        // signal outranks an artifact mismatch.
        assert_eq!(workload_abort_reason(1, 1, true, true, true), Some("tdr"));
        assert_eq!(workload_abort_reason(0, 1, true, true, true), Some("artifact-error"));
        assert_eq!(workload_abort_reason(0, 0, true, true, false), Some("workload-error"));
        assert_eq!(workload_abort_reason(0, 0, true, false, true), Some("workload-error"));
        // A monitor-only run never becomes a workload failure.
        assert_eq!(workload_abort_reason(0, 0, false, true, true), None);
        assert_eq!(workload_abort_reason(0, 0, true, false, false), None);
    }

    #[test]
    fn unreadable_whea_warns_on_status_and_report_without_failing_run() {
        let h = default_harness();
        *h.whea.state.lock().unwrap() = json!({"available":false,"checked":true,"errorCount":0,
            "stage":"display-baseline","reasonCode":"channel-unreadable","error":"Display unavailable",
            "coverage":{"samples":1,"failures":1,"firstFailureAtUnix":10,"lastFailureAtUnix":10,"continuous":false},
            "wheaWarning":{"code":"whea-unreadable","stage":"display-baseline","reasonCode":"channel-unreadable","message":"Check Display log access."}});
        let status=h.runtime.start(&start_payload(500, 30)).unwrap();
        assert_eq!(status["whea"]["stage"],"display-baseline");
        assert_eq!(status["wheaWarning"]["stage"],"display-baseline");
        h.spawner.run_all();
        let report=h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_ne!(report["outcome"],"unavailable");
        assert_eq!(report["wheaWarning"]["stage"],"display-baseline");
        assert_eq!(report["whea"]["coverage"]["firstFailureAtUnix"],10);
        assert_eq!(report["whea"]["coverage"]["continuous"],false);
    }

    #[test]
    fn stop_process_failure_preserves_earlier_coverage() {
        let previous=json!({"coverage":{"samples":3,"failures":1,"firstFailureAtUnix":10,
            "lastFailureAtUnix":10,"continuous":false}});
        let merged=merge_whea(&previous,&whea_process_failure("failed"));
        assert_eq!(merged["coverage"]["firstFailureAtUnix"],10);
        assert_eq!(merged["coverage"]["samples"],4);
        assert_eq!(merged["coverage"]["failures"],2);
        assert_eq!(merged["coverage"]["continuous"],false);
    }

    #[test]
    fn active_whea_error_aborts_once_and_preserves_the_latest_metrics() {
        let h = default_harness();
        h.runtime.start(&start_payload(500, 30)).unwrap();
        h.whea.state.lock().unwrap()["errorCount"] = json!(1);
        h.spawner.run_all();

        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["outcome"], json!("aborted"));
        assert_eq!(report["reason"], json!("whea"));
        assert_eq!(report["abortReason"], json!("whea"));
        assert_eq!(report["wheaErrorCount"], json!(1.0));
        assert_eq!(report["wheaDelta"], json!(1.0));
        assert_eq!(report["sampleCount"], json!(1.0));
        assert_eq!(h.runtime.status(None), None);
        let status = h.statuses.lock().unwrap();
        let aborted: Vec<_> = status.iter().filter(|status| status["state"] == json!("aborted")).collect();
        assert_eq!(aborted.len(), 1);
        assert_eq!(aborted[0]["metrics"]["gpuUtilPct"], json!(95.0));
        assert_eq!(aborted[0]["whea"]["errorCount"], json!(1.0));
        assert_eq!(aborted[0]["abortDetails"]["wheaDelta"], json!(1.0));
    }

    #[test]
    fn preexisting_whea_entries_are_reported_but_do_not_abort() {
        let h = default_harness();
        h.whea.state.lock().unwrap()["errorCount"] = json!(4);
        let status = h.runtime.start(&start_payload(1000, 10)).unwrap();
        assert_eq!(status["state"], json!("running"));
        assert_eq!(status["whea"]["baselineErrorCount"], json!(4.0));
        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        // The verdict is the run delta (0), not the lifetime total (4): a
        // pre-existing WHEA record does not fail an otherwise clean run.
        assert_eq!(report["outcome"], json!("passed"));
        assert_eq!(report["wheaErrorCount"], json!(4.0));
        assert_eq!(report["wheaDelta"], json!(0.0));
        assert!(report["reason"].is_null());
    }

    #[test]
    fn a_new_whea_entry_over_a_preexisting_baseline_fails_the_run() {
        let h = default_harness();
        h.whea.state.lock().unwrap()["errorCount"] = json!(4);
        let status = h.runtime.start(&start_payload(1000, 10)).unwrap();
        assert_eq!(status["whea"]["baselineErrorCount"], json!(4.0));
        // One new entry after the baseline is a real run failure.
        h.whea.state.lock().unwrap()["errorCount"] = json!(5);
        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["outcome"], json!("aborted"));
        assert_eq!(report["reason"], json!("whea"));
        assert_eq!(report["abortReason"], json!("whea"));
        assert_eq!(report["wheaErrorCount"], json!(5.0));
        assert_eq!(report["wheaDelta"], json!(1.0));
    }

    #[test]
    fn a_whea_record_raised_only_at_stop_time_reaches_the_verdict() {
        // The live monitor stays clean for the whole run; the only record is
        // returned by the stop-time refresh. It must still fail the verdict.
        let h = harness(Some(target("gpu-a")), |_| good_sample(), json!({}),
            Some(json!({"started":true,"adapterLuid":"0:1","artifactChecks":4})),
            json!({"available":true,"checked":true,"errorCount":1,"error":null}), None);
        let status = h.runtime.start(&start_payload(1000, 10)).unwrap();
        assert_eq!(status["whea"]["errorCount"], json!(0));
        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["wheaDelta"], json!(1.0));
        assert_eq!(report["outcome"], json!("warning"));
        assert!(report["reason"].as_str().is_some_and(|reason| reason.contains("WHEA")));
        assert_eq!(h.whea.stop_state["available"], json!(true));
    }

    #[test]
    fn whea_observed_after_user_cancel_does_not_change_the_abort_reason() {
        let h = harness(Some(target("gpu-a")), |_| good_sample(), json!({}),
            Some(json!({"started":true})),
            json!({"available":true,"checked":true,"errorCount":1,"baselineErrorCount":0}), None);
        h.runtime.start(&start_payload(500, 30)).unwrap();
        let report = h.runtime.cancel(None);
        assert_eq!(report["outcome"], json!("cancelled"));
        assert_eq!(report["reason"], json!("cancelled by user"));
        assert!(report["abortReason"].is_null());
        // The stop-time refresh is merged: a record raised while the workload
        // stopped is still evidence, even though the user's reason stands.
        assert_eq!(report["wheaErrorCount"], json!(1.0));
        assert_eq!(report["wheaDelta"], json!(1.0));
        assert_eq!(h.statuses.lock().unwrap().last().unwrap()["state"], json!("completed"));
        h.spawner.run_all();
    }

    #[test]
    fn temperature_at_ninety_aborts_but_eighty_nine_point_nine_completes() {
        let at_limit = harness(Some(target("gpu-a")), |_| {
            let mut sample = good_sample();
            sample["sample"]["tempC"] = json!(90.0);
            sample
        }, json!({"stabilityThresholdInputs":{
            "powerW":{"value":217,"source":"test-device"},
            "currentTempC":{"value":100,"source":"test-device"}
        }}), Some(json!({"started":true})),
            json!({"available":true,"checked":true,"errorCount":0}), None);
        at_limit.runtime.start(&start_payload(500, 30)).unwrap();
        at_limit.spawner.run_all();
        let aborted = at_limit.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(aborted["outcome"], json!("aborted"));
        assert_eq!(aborted["reason"], json!("gpu-temperature"));
        assert_eq!(aborted["abortReason"], json!("gpu-temperature"));
        assert_eq!(at_limit.statuses.lock().unwrap().last().unwrap()["abortDetails"]["temperatureC"], json!(90.0));

        let below_limit = harness(Some(target("gpu-a")), |_| {
            let mut sample = good_sample();
            sample["sample"]["tempC"] = json!(89.9);
            sample
        }, json!({"stabilityThresholdInputs":{
            "powerW":{"value":217,"source":"test-device"},
            "currentTempC":{"value":100,"source":"test-device"}
        }}), Some(json!({"started":true,"artifactChecks":4})),
            json!({"available":true,"checked":true,"errorCount":0}), None);
        below_limit.runtime.start(&start_payload(1000, 10)).unwrap();
        below_limit.spawner.run_all();
        let completed = below_limit.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(completed["outcome"], json!("passed"));
        assert!(completed["abortReason"].is_null());
    }

    #[test]
    fn a_webview_process_fault_challenges_the_runner_and_keeps_the_fault_as_evidence() {
        let h = default_harness();
        let started = h.runtime.start(&start_payload(500, 30)).unwrap();
        let run_id = started["runId"].as_str().unwrap().to_owned();
        assert_eq!(started["state"], json!("running"));
        let lease = started["runnerLease"].clone();
        assert_eq!(lease["runId"], json!(run_id));

        // The fault is recorded and a run/generation-bound challenge goes out;
        // the fault alone does not fail the run.
        let challenge = match h.runtime.note_render_fault("gpu-process-exited") {
            RenderFaultDisposition::Challenged(challenge) => challenge,
            other => panic!("expected a liveness challenge, got {other:?}"),
        };
        assert_eq!(challenge.run_id, run_id);
        assert_eq!(challenge.generation, lease["generation"].as_u64().unwrap());
        assert!(h.reports.reports.lock().unwrap().is_empty());

        // A forged ack is rejected and authorizes nothing.
        let forged = LivenessAck { challenge_id: challenge.challenge_id.clone(),
            run_id: run_id.clone(), generation: challenge.generation + 1 };
        assert!(!h.runtime.acknowledge_liveness(&forged).accepted());

        // The valid ack proves liveness only: the fault remains evidence and
        // the normal classifier still decides the window.
        let ack = LivenessAck { challenge_id: challenge.challenge_id.clone(),
            run_id: run_id.clone(), generation: challenge.generation };
        assert_eq!(h.runtime.acknowledge_liveness(&ack), AckVerdict::Accepted);
        // A second ack cannot revive the settled challenge.
        assert_eq!(h.runtime.acknowledge_liveness(&ack),
            AckVerdict::Rejected(AckRejection::AlreadySettled));

        h.runtime.cancel(Some(&run_id));
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["renderFaults"][0]["kind"], json!("gpu-process-exited"));
        assert_eq!(report["renderFaults"][0]["runId"], json!(run_id));
        assert!(report["renderFaults"][0]["at"].as_f64().is_some());
        // The ack never turned the fault into a pass: the taxonomy files it as
        // a host measurement gap, not a driver failure.
        assert_eq!(report["verdictClass"], json!("inconclusive"), "{report}");
    }

    #[test]
    fn an_acknowledged_render_fault_can_complete_but_never_passes() {
        // The ack suppresses the forced abort, not the evidence: a run that
        // reaches its duration after the ack completes, yet the render fault
        // keeps the window inconclusive and abortReason aligned with it.
        let h = default_harness();
        let started = h.runtime.start(&start_payload(100, 1)).unwrap();
        let run_id = started["runId"].as_str().unwrap().to_owned();
        let challenge = match h.runtime.note_render_fault("gpu-process-exited") {
            RenderFaultDisposition::Challenged(challenge) => challenge,
            other => panic!("expected a liveness challenge, got {other:?}"),
        };
        let ack = LivenessAck { challenge_id: challenge.challenge_id.clone(),
            run_id: run_id.clone(), generation: challenge.generation };
        assert_eq!(h.runtime.acknowledge_liveness(&ack), AckVerdict::Accepted);
        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        // The run really completed (the ack was honored)...
        assert_eq!(report["reason"], Value::Null, "{report}");
        // ...but a render fault is never a pass, and the abort reason it
        // carries is filed by the taxonomy instead of being unattributed.
        assert_ne!(report["outcome"], json!("passed"), "{report}");
        assert_eq!(report["outcome"], json!("warning"), "{report}");
        assert_eq!(report["abortReason"], json!("render-fault"), "{report}");
        assert_eq!(report["verdictClass"], json!("inconclusive"), "{report}");
        assert!(report["verdictReasons"].as_array().unwrap().iter()
            .any(|reason| reason["code"] == json!("render-fault")), "{report}");
    }

    #[test]
    fn cancel_presented_lease_fences_stale_or_malformed_actions() {
        let h = default_harness();
        let started = h.runtime.start(&start_payload(500, 30)).unwrap();
        let run_id = started["runId"].as_str().unwrap().to_owned();
        let lease = started["runnerLease"].clone();
        let payload = |lease: Value| wire::encode_json(&json!([run_id, {"runnerLease": lease}])).unwrap();
        h.runtime.leases().issue("other-run").unwrap();
        for invalid in [json!({"runId":run_id,"generation":999}), json!({"runId":run_id}),
            json!({"runId":run_id,"generation":0}), json!({"runId":"other-run","generation":1})] {
            let error = h.runtime.handle("stability-run-cancel", &payload(invalid)).unwrap_err();
            assert!(error.starts_with("stale-run:"), "{error}");
            assert_eq!(h.runtime.status(Some(&run_id)).unwrap()["state"], json!("running"));
        }
        assert_eq!(h.runtime.handle("stability-run-cancel", &payload(lease)).unwrap()["outcome"], json!("cancelled"));
    }

    #[test]
    fn a_revoked_run_may_observe_status_but_never_cancel() {
        let h = default_harness();
        let started = h.runtime.start(&start_payload(500, 30)).unwrap();
        let run_id = started["runId"].as_str().unwrap().to_owned();
        let lease = started["runnerLease"].clone();
        h.runtime.leases().revoke(&run_id, "liveness-timeout", 1).unwrap();
        // Status stays observable during the takeover...
        assert_eq!(h.runtime.status(Some(&run_id)).unwrap()["runId"], json!(run_id));
        // ...but cancel moves run state and is refused with no side effect.
        let error = h.runtime.handle("stability-run-cancel",
            &wire::encode_json(&json!([run_id])).unwrap()).unwrap_err();
        assert!(error.starts_with("stale-run:"), "{error}");
        let error = h.runtime.handle("stability-run-cancel",
            &wire::encode_json(&json!([run_id, {"runnerLease": lease}])).unwrap()).unwrap_err();
        assert!(error.starts_with("stale-run:revoked"), "{error}");
        assert!(h.runtime.status(Some(&run_id)).is_some(), "the run was not cancelled");
    }

    #[test]
    fn an_unacknowledged_render_fault_blocks_until_the_takeover_finishes_it() {
        let h = default_harness();
        let started = h.runtime.start(&start_payload(500, 30)).unwrap();
        let run_id = started["runId"].as_str().unwrap().to_owned();
        let challenge = match h.runtime.note_render_fault("gpu-process-exited") {
            RenderFaultDisposition::Challenged(challenge) => challenge,
            other => panic!("expected a liveness challenge, got {other:?}"),
        };
        // Still pending: the run is not silently finished and not silently resumed.
        assert!(!h.runtime.finish_unresponsive_run(&run_id));
        // The 2 s deadline expires; only then does the takeover finisher end it.
        assert!(h.runtime.liveness().expire(&challenge.challenge_id, u64::MAX));
        assert!(h.runtime.finish_unresponsive_run(&run_id));
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["outcome"], json!("aborted"));
        assert_eq!(report["reason"], json!("render-fault"));
        // No run is active now: an idle process failure is a host notice only.
        assert_eq!(h.runtime.note_render_fault("gpu-process-exited"), RenderFaultDisposition::NoRun);
    }

    #[test]
    fn run_start_ensures_telemetry_or_exposes_the_failure() {
        let available = default_harness();
        let status = available.runtime.start(&start_payload(500, 30)).unwrap();
        assert_eq!(available.telemetry_ensures.load(Ordering::SeqCst), 1);
        assert_eq!(status["telemetryStatus"], json!("running"));
        available.runtime.cancel(None);

        let unavailable = default_harness();
        *unavailable.telemetry_error.lock().unwrap() = Some("telemetry lane unavailable".into());
        let status = unavailable.runtime.start(&start_payload(500, 30)).unwrap();
        assert_eq!(status["telemetryStatus"], json!("unavailable"));
        assert_eq!(status["telemetryReason"], json!("telemetry lane unavailable"));
        assert_eq!(status["workloadStatus"], json!("unavailable"));
        assert_eq!(unavailable.workload.as_ref().unwrap().starts.load(Ordering::SeqCst), 0);
        assert!(status["missingMetrics"].as_array().unwrap().contains(&json!("telemetry")));
        unavailable.runtime.cancel(None);
    }

    #[test]
    fn partial_vram_allocation_is_reported_and_cannot_pass_as_full_success() {
        let h = harness(Some(target("gpu-a")), |_| good_sample(), json!({}),
            Some(json!({"started":true,"allocation":{
                "targetBytes":9_600_000_000u64,"allocatedBytes":3_774_873_600u64,
                "complete":false,"reason":"target not reached"
            }})),
            json!({"available":true,"checked":true,"errorCount":0}), None);
        let status = h.runtime.start(&start_payload(1000, 10)).unwrap();
        assert_eq!(status["workloadStatus"], json!("partial"));
        assert_eq!(status["vramTargetBytes"], json!(9_600_000_000u64));
        assert_eq!(status["vramAllocatedBytes"], json!(3_774_873_600u64));
        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["outcome"], json!("warning"));
        assert_eq!(report["vramTargetBytes"], json!(9_600_000_000.0));
        assert_eq!(report["vramAllocatedBytes"], json!(3_774_873_600.0));
        assert_eq!(report["vramAllocationComplete"], json!(false));

        let unavailable = harness(Some(target("gpu-a")), |_| good_sample(), json!({}),
            Some(json!({"started":false,"reason":"render target allocation failed","allocation":{
                "targetBytes":9_600_000_000u64,"allocatedBytes":0u64,"complete":false,
                "reason":"render target allocation failed"
            }})),
            json!({"available":true,"checked":true,"errorCount":0}), None);
        let status = unavailable.runtime.start(&start_payload(500, 30)).unwrap();
        assert_eq!(status["workloadStatus"], json!("unavailable"));
        assert_eq!(status["workloadReason"], json!("render target allocation failed"));
        assert_eq!(status["vramAllocatedBytes"], json!(0));
        assert_eq!(status["vramAllocationComplete"], json!(false));
        unavailable.runtime.cancel(None);
        let failed = unavailable.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(failed["vramTargetBytes"], json!(9_600_000_000.0));
        assert_eq!(failed["vramAllocatedBytes"], json!(0.0));
    }

    #[test]
    fn status_shape_matches_status_of_run_exactly() {
        let h = default_harness();
        let status = h.runtime.start(&start_payload(500, 30)).unwrap();
        let keys: std::collections::HashSet<&str> = status.as_object().unwrap().keys().map(String::as_str).collect();
        let expected: std::collections::HashSet<&str> = [
            "runId", "state", "target", "effectiveCadenceMs", "effectiveDurationSec",
            "sampleCount", "freshSampleCount", "missingMetrics", "workloadEvidence",
            "foregroundCount", "presentEvidenceCount", "utilEvidenceCount", "workloadActive",
            "workloadStatus", "workloadReason", "workloadSubmits", "workloadErrors",
            "workloadError", "workloadThreadFinished", "workloadAdapterLuid",
            "tdrCount", "artifactErrorCount", "artifactChecks",
            "workloadFramesInFlight", "workloadSweepPasses", "workloadBandwidthBytesPerSec",
            "workloadBandwidthBasis", "workloadUniqueBytes", "workloadUniqueBytesPerSec",
            "workloadUniqueBytesBasis", "workloadUniqueBytesExceedsPeak", "workloadPeakBytesPerSec",
            "workloadProbeInFlight", "workloadProbeWaitMs",
            "workloadProbeInterval", "workloadProbeWaitMsMax",
            "workloadProbeMode", "workloadProbeLagSubmissions", "workloadProbeBandsPerCheck",
            "workloadProbeVerificationTargets", "workloadProbeCycleSubmissions",
            "workloadProbeCycleChecks", "workloadProbeComputeOracle",
            "loadProfile", "workloadProfile", "workloadLevel", "workloadLevelTicks",
            "workloadCycleMs", "workloadPlanIntensity", "curveCoverage", "curveSamples",
            "vramTempSource", "vramTempC",
            "sysman", "driverFaultCount", "displayFaults", "renderFaults",
            "runnerLease", "livenessChallenge",
            "thresholdBreaches", "thresholds", "thresholdLimits", "thresholdSources",
            "thresholdFallback", "thresholdFallbacks", "thresholdUnits", "powerThreshold",
            "telemetryStatus", "telemetryReason",
            "vramTargetBytes", "vramAllocatedBytes", "vramAllocationComplete",
            "abortReason", "abortDetails", "metrics", "limits", "whea", "wheaWarning", "wheaAvailable", "wheaRecords", "outcome",
            "reason", "startedAt", "endedAt",
            "tdrPolicy", "tdrPolicyState", "tdrPolicyCode", "tdrRebootPending", "tdrPolicyWarning",
            "revertState", "reverted", "revertTarget", "revertError",
            "onAbort", "validation",
        ].into_iter().collect();
        assert_eq!(keys, expected);
        assert_eq!(status["target"]["deviceKey"], json!("gpu-a"));
        let metric_keys: std::collections::HashSet<&str> = status["metrics"].as_object().unwrap().keys().map(String::as_str).collect();
        let expected_metrics: std::collections::HashSet<&str> = [
            "gpuClockMhz", "vramClockMhz", "powerW", "fanRpm", "currentTempC",
            "vramTempC", "vramTempSource", "gpuUtilPct", "vramUsedBytes", "gpuVoltageV", "throttle",
        ].into_iter().collect();
        assert_eq!(metric_keys, expected_metrics);
        let clock = ContractClock { ms: 0.0, iso: "fixed".into() };
        let report = normalize_stability_report(&status, &clock).unwrap().unwrap();
        for key in ["loadProfile", "workloadProfile", "workloadLevel", "workloadLevelTicks",
            "workloadCycleMs", "workloadPlanIntensity", "curveCoverage"] {
            assert!(report.get(key).is_some(), "normalized report dropped {key}");
        }
        for key in ["gpuVoltageV", "throttle"] {
            assert!(report["metrics"].get(key).is_some(), "normalized report dropped metrics.{key}");
        }
        assert_eq!(status["limits"].as_object().unwrap().len(), 8);
        assert_eq!(status["workloadReason"], Value::Null);
        assert_eq!(status["outcome"], Value::Null);
        assert_eq!(status["endedAt"], Value::Null);
        h.runtime.cancel(None);
        h.spawner.run_all();
    }

    #[test]
    fn request_validation_and_clamps_match_the_contract() {
        let h = default_harness();
        assert_eq!(h.runtime.start(&json!("nope")).unwrap_err(), "stability request must be an object");
        assert_eq!(h.runtime.start(&json!({})).unwrap_err(), "stability request requires a stable device key");
        assert_eq!(h.runtime.start(&json!({"deviceKey":"gpu-a"})).unwrap_err(), "stability cadence or duration is invalid");
        let status = h.runtime.start(&json!({"deviceKey":"  gpu-a  ","cadenceMs":1,"durationSec":5000})).unwrap();
        assert_eq!(status["effectiveCadenceMs"], json!(250));
        assert_eq!(status["effectiveDurationSec"], json!(900));
        h.runtime.shutdown();
        h.spawner.run_all();

        let status = h.runtime.start(&json!({"deviceKey":"gpu-a","cadenceMs":99999,"durationSec":1})).unwrap();
        assert_eq!(status["effectiveCadenceMs"], json!(2000));
        assert_eq!(status["effectiveDurationSec"], json!(10));
        h.runtime.shutdown();
        h.spawner.run_all();
    }

    #[test]
    fn immediate_unavailable_returns_a_report_and_clears_the_run() {
        let h = harness(None, |_| good_sample(), json!({}), Some(json!({"started":true})),
            json!({"available":true,"checked":true,"errorCount":0}), None);
        let report = h.runtime.start(&start_payload(500, 30)).unwrap();
        assert_eq!(report["outcome"], json!("unavailable"));
        assert_eq!(report["reason"], json!(IMMEDIATE_UNAVAILABLE));
        assert_eq!(report["target"]["deviceKey"], json!("gpu-a"));
        assert_eq!(report["sampleCount"], json!(0.0));
        assert_eq!(h.reports.reports.lock().unwrap().len(), 1);
        assert_eq!(h.workload.as_ref().unwrap().starts.load(Ordering::SeqCst), 0);
        assert_eq!(h.workload.as_ref().unwrap().stops.load(Ordering::SeqCst), 1);
        assert!(h.runtime.status(None).is_none());
        assert_eq!(h.statuses.lock().unwrap().last().unwrap()["state"], json!("completed"));
    }

    #[test]
    fn a_second_start_is_refused_while_a_run_is_active() {
        let h = default_harness();
        let status = h.runtime.start(&start_payload(500, 30)).unwrap();
        assert_eq!(status["state"], json!("running"));
        assert_eq!(h.runtime.start(&start_payload(500, 30)).unwrap_err(), ALREADY_ACTIVE);
        h.runtime.shutdown();
        h.spawner.run_all();
        assert!(h.runtime.status(None).is_none());
    }

    #[test]
    fn status_answers_live_progress_then_the_terminal_state_for_the_run_id() {
        let h = default_harness();
        let run = h.runtime.start(&start_payload(1000, 10)).unwrap();
        let run_id = run["runId"].as_str().unwrap().to_owned();
        // While the run is live its own id answers with the run, never null.
        let live = h.runtime.status(Some(&run_id)).unwrap();
        assert_eq!(live["runId"], json!(run_id));
        assert_eq!(live["state"], json!("running"));
        assert_eq!(live["sampleCount"], json!(0));

        h.spawner.run_all();
        // The terminal state outlives the active slot: the same id must answer
        // the status the push event carried instead of null.
        let terminal_push = h.statuses.lock().unwrap().last().cloned().unwrap();
        let terminal = h.runtime.status(Some(&run_id)).unwrap();
        assert_eq!(terminal["runId"], json!(run_id));
        // The status carries the CLASSIFIED verdict, not the raw lifecycle
        // outcome: the renderer's strict `outcome === 'passed'` gate reads this
        // field, and "completed" made every supervised pass read as "not
        // passed / no revert". `state` stays the raw lifecycle value.
        assert_eq!(terminal["state"], json!("completed"));
        assert_eq!(terminal["outcome"], json!("passed"));
        assert_eq!(terminal["sampleCount"], json!(10));
        assert!(terminal["endedAt"].is_string());
        assert_eq!(terminal, terminal_push,
            "the request surface must answer the same terminal status the push event carried");
        assert!(h.runtime.status(None).is_none(), "no run is active any more");
    }

    #[test]
    fn an_unknown_run_id_is_an_explicit_result_never_null() {
        let h = default_harness();
        let idle = h.runtime.handle("stability-run-status", &wire::encode_json(&json!(["missing-run"])).unwrap()).unwrap();
        assert_eq!(idle["runId"], json!("missing-run"));
        assert_eq!(idle["state"], json!("unknown"));
        assert_eq!(idle["known"], json!(false));
        assert_eq!(idle["reason"], json!("unknown-run"));

        let run = h.runtime.start(&start_payload(1000, 10)).unwrap();
        let run_id = run["runId"].as_str().unwrap().to_owned();
        // A stale id while another run is active is "no such run", not null
        // and not the active run's status.
        let stale = h.runtime.status(Some("missing-run")).unwrap();
        assert_eq!(stale["state"], json!("unknown"));
        assert_eq!(stale["known"], json!(false));
        h.spawner.run_all();

        // A later run does not take the finished run's answer away.
        h.runtime.start(&start_payload(1000, 10)).unwrap();
        assert_eq!(h.runtime.status(Some(&run_id)).unwrap()["state"], json!("completed"));
        assert_eq!(h.runtime.status(None).unwrap()["state"], json!("running"));
        assert_eq!(h.runtime.status(Some("missing-run")).unwrap()["state"], json!("unknown"));
        h.runtime.shutdown();
        h.spawner.run_all();
    }

    #[test]
    fn status_and_cancel_keep_the_run_id_rules_for_cancel() {
        let h = default_harness();
        assert!(h.runtime.status(None).is_none());
        assert!(h.runtime.cancel(None).is_null());

        let run = h.runtime.start(&start_payload(500, 30)).unwrap();
        let run_id = run["runId"].as_str().unwrap().to_owned();
        assert_eq!(h.runtime.status(None).unwrap()["runId"], json!(run_id));
        assert_eq!(h.runtime.status(Some("")).unwrap()["runId"], json!(run_id));

        let mismatch = h.runtime.cancel(Some("another-run"));
        assert_eq!(mismatch["runId"], json!(run_id));
        assert_eq!(mismatch["state"], json!("running"));
        assert!(h.runtime.status(None).is_some());

        let report = h.runtime.cancel(Some(&run_id));
        assert_eq!(report["outcome"], json!("cancelled"));
        assert_eq!(report["reason"], json!("cancelled by user"));
        assert!(report["abortReason"].is_null());
        assert!(h.runtime.status(None).is_none());
        assert_eq!(h.runtime.status(Some(&run_id)).unwrap()["outcome"], json!("cancelled"));
        assert!(h.runtime.cancel(Some(&run_id)).is_null());
        h.spawner.run_all();
    }

    #[test]
    fn wire_channels_validate_payloads_and_run_ids() {
        let h = default_harness();
        assert_eq!(h.runtime.handle("stability-run-start", &wire::encode_json(&json!([])).unwrap()).unwrap_err(),
            "stability request requires a stable device key");
        assert_eq!(h.runtime.handle("stability-run-start", &wire::encode_json(&json!([null])).unwrap()).unwrap_err(),
            "stability request must be an object");
        let start_args = wire::encode_json(&json!([{"deviceKey":"gpu-a","cadenceMs":500,"durationSec":30}])).unwrap();
        let status = h.runtime.handle("stability-run-start", &start_args).unwrap();
        let run_id = status["runId"].as_str().unwrap().to_owned();
        assert_eq!(h.runtime.handle("stability-run-start", &start_args).unwrap_err(), ALREADY_ACTIVE);

        assert_eq!(h.runtime.handle("stability-run-status", &wire::encode_json(&json!([])).unwrap()).unwrap()["runId"],
            json!(run_id));
        let unknown = h.runtime.handle("stability-run-status", &wire::encode_json(&json!(["another"])).unwrap()).unwrap();
        assert_eq!(unknown["state"], json!("unknown"));
        assert_eq!(unknown["known"], json!(false));
        assert_eq!(unknown["runId"], json!("another"));
        assert_eq!(h.runtime.handle("stability-run-status", &wire::encode_json(&json!([7])).unwrap()).unwrap_err(),
            "stability-run-status: run id must be a string");
        assert_eq!(h.runtime.handle("stability-run-cancel", &wire::encode_json(&json!([null])).unwrap()).unwrap()["outcome"],
            json!("cancelled"));
        assert_eq!(h.runtime.handle("stability-run-cancel", &wire::encode_json(&json!([{}])).unwrap()).unwrap_err(),
            "stability-run-cancel: run id must be a string");
        assert!(h.runtime.handle("stability-run-cancel", &wire::encode_json(&json!([])).unwrap()).unwrap().is_null());
        // The cancelled run stays answerable by its id through the wire too.
        let terminal = h.runtime.handle("stability-run-status", &wire::encode_json(&json!([run_id])).unwrap()).unwrap();
        assert_eq!(terminal["state"], json!("completed"));
        assert_eq!(terminal["outcome"], json!("cancelled"));
        h.spawner.run_all();
    }

    #[test]
    fn duration_samples_at_zero_then_cadence_and_finishes_in_required_order() {
        let h = default_harness();
        h.runtime.start(&start_payload(1000, 10)).unwrap();
        h.log.lock().unwrap().clear();
        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["sampleCount"], json!(10.0));
        assert_eq!(report["freshSampleCount"], json!(10.0));
        assert_eq!(report["effectiveCadenceMs"], json!(1000));
        assert_eq!(report["effectiveDurationSec"], json!(10));
        assert_eq!(report["outcome"], json!("passed"));
        assert_eq!(report["workloadEvidence"], json!(true));
        assert_eq!(*h.log.lock().unwrap(), vec!["whea.stop", "workload.stop", "append", "publish"]);
        assert_eq!(h.workload.as_ref().unwrap().stops.load(Ordering::SeqCst), 1);
        assert_eq!(h.whea.stop_state["available"], json!(true));
        assert!(h.runtime.status(None).is_none());
    }

    #[test]
    fn durable_key_re_resolution_finishes_unavailable() {
        let first = target("gpu-a");
        let second = target("gpu-b");
        let resolutions = Arc::new(Mutex::new(VecDeque::from(vec![Some(first), Some(second)])));
        let clock = TestClock::new(1_800_000_000_000.0);
        let spawner = Arc::new(ManualSpawner::default());
        let log = Arc::new(Mutex::new(Vec::new()));
        let statuses = Arc::new(Mutex::new(Vec::new()));
        let whea = FakeWhea::new(log.clone(), json!({"available":true,"checked":true,"errorCount":0}));
        let reports = Arc::new(RecordingSink { log: log.clone(), reports: Mutex::new(Vec::new()),
            fail: Mutex::new(None), fail_after: AtomicUsize::new(0), appends: AtomicUsize::new(0) });
        let runtime = StabilityRuntime::new(StabilityRuntimeDeps {
            resolve_target: Box::new(move |_| resolutions.lock().unwrap().pop_front().flatten()),
            sample_target: Box::new(|_| good_sample()),
            engine_detail: Box::new(|_| Value::Null),
            settings_snapshot: Box::new(|_| json!({})),
            ensure_telemetry: Box::new(|_| Ok(())),
            workload: None,
            whea: Some(Box::new(FakeWheaRef(whea))),
            sysman: None,
            tdr_policy: None,
            tuning: None,
            reports: Box::new(RecordingSinkRef(reports.clone())),
            emit: emitter(log.clone(), statuses),
            clock: Box::new(TestClockRef(clock.clone())),
            sleeper: Box::new(TestSleeper { clock }),
            spawner: Box::new(ManualSpawnerRef(spawner.clone())),
        });
        let status = runtime.start(&start_payload(500, 30)).unwrap();
        assert_eq!(status["target"]["deviceKey"], json!("gpu-a"));
        spawner.run_all();
        let report = reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["outcome"], json!("unavailable"));
        assert_eq!(report["reason"], json!(DEVICE_CHANGED));
        assert_eq!(report["sampleCount"], json!(0.0));
        assert!(runtime.status(None).is_none());
    }

    #[test]
    fn monitor_only_idle_telemetry_classifies_no_workload() {
        let idle = |_: &Value| json!({"sample":{"tempC":50,"powerW":40},"foregroundProcess":Value::Null});
        let h = harness(Some(target("gpu-a")), idle, json!({}), None,
            json!({"available":true,"checked":true,"errorCount":0}), None);
        let run = h.runtime.start(&start_payload(1000, 10)).unwrap();
        assert_eq!(run["workloadStatus"], json!("monitor-only"));
        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["outcome"], json!("no-workload"));
        assert_eq!(report["workloadEvidence"], json!(false));
        assert_eq!(report["sampleCount"], json!(10.0));
    }

    #[test]
    fn workload_start_refusal_stays_monitor_only_for_the_rest_of_the_run() {
        let idle = |_: &Value| json!({"sample":{"tempC":50,"powerW":40}});
        let h = harness(Some(target("gpu-a")), idle, json!({}),
            Some(json!({"started":false,"reason":"adapter busy"})),
            json!({"available":true,"checked":true,"errorCount":0}), None);
        let run = h.runtime.start(&start_payload(1000, 10)).unwrap();
        assert_eq!(run["workloadStatus"], json!("unavailable"));
        assert_eq!(run["workloadReason"], json!("adapter busy"));
        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["outcome"], json!("no-workload"));
        assert_eq!(h.workload.as_ref().unwrap().starts.load(Ordering::SeqCst), 1);
        assert_eq!(h.workload.as_ref().unwrap().stops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn run_thresholds_use_device_limits_or_report_the_fixed_fallbacks() {
        let device_limits = harness(Some(target("gpu-a")), |_| good_sample(), json!({
            "powerLimitW":100,
            "tempLimitC":100,
            "stabilityThresholdInputs":{
                "powerW":{"value":190,"source":"power-limits:read.sustainedW"},
                "currentTempC":{"value":100,"source":"current-settings.tempLimitC"}
            }
        }), Some(json!({"started":true})),
            json!({"available":true,"checked":true,"errorCount":0}), None);
        let status = device_limits.runtime.start(&start_payload(1000, 10)).unwrap();
        assert_eq!(status["thresholdLimits"], json!({"powerW":190.0,"currentTempC":100.0}));
        assert_eq!(status["thresholdSources"], json!({
            "powerW":"power-limits:read.sustainedW",
            "currentTempC":"current-settings.tempLimitC"
        }));
        assert_eq!(status["thresholdFallback"], json!(false));
        assert_eq!(status["thresholdFallbacks"], json!([]));
        let report = device_limits.runtime.cancel(None);
        assert!(report["settingsSnapshot"].get("stabilityThresholdInputs").is_none());
        assert_eq!(report["thresholdLimits"], status["thresholdLimits"]);
        assert_eq!(report["thresholdSources"], status["thresholdSources"]);
        assert_eq!(report["thresholdFallback"], json!(false));
        assert_eq!(report["thresholdFallbacks"], json!([]));

        let missing_limits = harness(Some(target("gpu-a")), |_| good_sample(), json!({
            "powerLimitW":100,
            "tempLimitC":100,
            "stabilityThresholdInputs":null
        }), Some(json!({"started":true})),
            json!({"available":true,"checked":true,"errorCount":0}), None);
        let status = missing_limits.runtime.start(&start_payload(1000, 10)).unwrap();
        assert_eq!(status["thresholdLimits"], json!({"powerW":200.0,"currentTempC":85.0}));
        assert_eq!(status["thresholdSources"], json!({
            "powerW":"fallback-default",
            "currentTempC":"fallback-default"
        }));
        assert_eq!(status["thresholdFallback"], json!(true));
        assert_eq!(status["thresholdFallbacks"], json!(["powerW","currentTempC"]));
        let report = missing_limits.runtime.cancel(None);
        assert_eq!(report["thresholdFallback"], json!(true));
        assert_eq!(report["thresholdLimits"], status["thresholdLimits"]);
        assert_eq!(report["thresholdFallbacks"], json!(["powerW","currentTempC"]));
    }

    #[test]
    fn device_threshold_inputs_match_tuning_units_and_power_limit_read() {
        let b580 = device_threshold_inputs(
            "Intel Arc B580",
            &json!({"powerLimitW":100,"tempLimitC":100}),
            Some("%"),
            Some("%"),
            &json!({"sustainedW":190}),
        );
        assert_eq!(b580["powerW"], json!({"value":217.0,"source":"tuning-display.powerLimitW"}));
        assert_eq!(b580["currentTempC"], json!({"value":100.0,"source":"tuning-display.tempLimitC"}));

        let alchemist = device_threshold_inputs(
            "Intel Arc A770",
            &json!({"powerLimitW":220,"tempLimitC":90}),
            Some("W"),
            Some("C"),
            &json!({"sustainedW":190}),
        );
        assert_eq!(alchemist["powerW"], json!({"value":190.0,"source":"power-limits:read.sustainedW"}));
        assert_eq!(alchemist["currentTempC"], json!({"value":90.0,"source":"current-settings.tempLimitC"}));

        let unavailable = device_threshold_inputs("Unknown GPU", &json!({}), None, None, &Value::Null);
        assert!(unavailable["powerW"].is_null());
        assert!(unavailable["currentTempC"].is_null());
    }

    fn structured_power_inputs(threshold: Option<f64>, reason: Option<&str>) -> Value {
        json!({
            "power": {
                "gate": if threshold.is_some() { "active" } else { "skipped" },
                "unit":"W","measurementUnit":"W",
                "rawValue":114,"rawUnit":"%","percentScale":true,
                "derived":threshold.is_some(),
                "derivedFrom": if threshold.is_some() { Some("percent-of-board-power") } else { None },
                "boardPowerDefaultW": if threshold.is_some() { Some(217.0) } else { None },
                "thresholdWatts":threshold,
                "source": if threshold.is_some() { Some("tuning-display.powerLimitW") } else { None },
                "reason":reason,
            },
            "currentTempC":{"value":90,"source":"current-settings.tempLimitC"},
        })
    }

    #[test]
    fn percent_power_limit_derives_watts_from_the_device_board_power() {
        let percent = device_threshold_inputs_with_control(
            "Intel(R) Arc(TM) B580 Graphics",
            &json!({"powerLimitW":114,"tempLimitC":100}),
            Some("%"), Some("%"),
            &json!({"sustainedW":247.0,"peakW":217.0}),
            &json!({"powerLimitRange":{"min":48,"max":114,"step":1,"default":100,"units":"%"}}),
        );
        let watts = percent["power"]["thresholdWatts"].as_f64().unwrap();
        assert!((watts - 247.38).abs() < 0.001, "expected 247.38 W, got {watts}");
        assert_eq!(percent["power"]["gate"], json!("active"));
        assert_eq!(percent["power"]["rawUnit"], json!("%"));
        assert_eq!(percent["power"]["derivedFrom"], json!("percent-of-board-power"));
        assert_eq!(percent["power"]["boardPowerDefaultW"], json!(217.0));
        assert_eq!(percent["powerW"], json!({"value":watts,"source":"tuning-display.powerLimitW"}));

        // Some driver builds label the percent control "W". The percent-shaped
        // default (100) and the board-power figure still prove what it is.
        let mislabeled = device_threshold_inputs_with_control(
            "Intel Arc B580",
            &json!({"powerLimitW":114}),
            Some("W"), None,
            &json!({"sustainedW":247.0}),
            &json!({"powerLimitRange":{"min":48,"max":114,"step":1,"default":100,"units":"W"}}),
        );
        assert_eq!(mislabeled["power"]["percentScale"], json!(true));
        assert!((mislabeled["power"]["thresholdWatts"].as_f64().unwrap() - 247.38).abs() < 0.001);
    }

    #[test]
    fn a_percent_limit_without_board_power_skips_the_gate_visibly() {
        let skipped = device_threshold_inputs_with_control(
            "Unknown GPU",
            &json!({"powerLimitW":114}),
            Some("%"), None, &Value::Null, &Value::Null,
        );
        assert!(skipped["powerW"].is_null());
        assert_eq!(skipped["power"]["gate"], json!("skipped"));
        assert!(skipped["power"]["reason"].as_str()
            .is_some_and(|reason| reason.contains("board-power")));
    }

    #[test]
    fn a_run_below_the_derived_power_threshold_has_zero_breaches() {
        let sample = |_: &Value| json!({"sample":{"gpuClockMhz":2400,"gpuUtilPct":95,
            "tempC":60,"powerW":162},"fpsSample":{"fps":60},"foregroundProcess":{"pid":42}});
        let h = harness(Some(target("gpu-a")), sample, json!({
            "stabilityThresholdInputs":structured_power_inputs(Some(247.38), None)
        }), Some(json!({"started":true})),
            json!({"available":true,"checked":true,"errorCount":0}), None);
        h.runtime.start(&start_payload(1000, 10)).unwrap();
        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["thresholdBreaches"], json!(0.0));
        assert_eq!(report["thresholdLimits"]["powerW"], json!(247.38));
        assert_eq!(report["powerThreshold"]["gate"], json!("active"));
        assert_eq!(report["thresholdUnits"]["powerMeasurement"], json!("W"));
    }

    #[test]
    fn a_run_above_the_derived_power_threshold_breaches_in_watts() {
        let sample = |_: &Value| json!({"sample":{"gpuClockMhz":2400,"gpuUtilPct":95,
            "tempC":60,"powerW":300},"fpsSample":{"fps":60},"foregroundProcess":{"pid":42}});
        let h = harness(Some(target("gpu-a")), sample, json!({
            "stabilityThresholdInputs":structured_power_inputs(Some(247.38), None)
        }), Some(json!({"started":true})),
            json!({"available":true,"checked":true,"errorCount":0}), None);
        h.runtime.start(&start_payload(1000, 10)).unwrap();
        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["thresholdBreaches"], json!(10.0));
        assert_eq!(report["outcome"], json!("warning"));
        let row = &report["thresholds"][0];
        assert_eq!(row["metric"], json!("powerW"));
        assert_eq!(row["limit"], json!(247.38));
        assert_eq!(row["unit"], json!("W"));
        assert_eq!(row["limitUnit"], json!("W"));
        assert_eq!(row["measuredUnit"], json!("W"));
    }

    #[test]
    fn a_run_with_a_skipped_power_gate_has_zero_power_breaches() {
        let sample = |_: &Value| json!({"sample":{"gpuClockMhz":2400,"gpuUtilPct":95,
            "tempC":60,"powerW":9999},"fpsSample":{"fps":60},"foregroundProcess":{"pid":42}});
        let h = harness(Some(target("gpu-a")), sample, json!({
            "stabilityThresholdInputs":structured_power_inputs(None, Some("no board-power default"))
        }), Some(json!({"started":true})),
            json!({"available":true,"checked":true,"errorCount":0}), None);
        h.runtime.start(&start_payload(1000, 10)).unwrap();
        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["thresholdBreaches"], json!(0.0));
        assert_eq!(report["powerThreshold"]["gate"], json!("skipped"));
        assert!(report["powerThreshold"]["reason"].as_str().is_some());
        assert!(report["thresholdLimits"].get("powerW").is_none());
    }

    #[test]
    fn stale_samples_and_threshold_breaches_warn_and_persist_counts() {
        let clock = TestClock::new(1_800_000_000_000.0);
        let stale_clock = clock.clone();
        let stale = move |_: &Value| {
            let mut sample = good_sample();
            sample["receivedAtMs"] = json!(stale_clock.now_ms() - 5000.0);
            sample["sample"]["tempC"] = json!(80);
            sample["sample"]["powerW"] = json!(300);
            sample
        };
        let h = harness(Some(target("gpu-a")), stale, json!({
            "tempLimitC":70,"powerLimitW":250,
            "stabilityThresholdInputs":{
                "powerW":{"value":250,"source":"current-settings.powerLimitW"},
                "currentTempC":{"value":70,"source":"current-settings.tempLimitC"}
            }
        }),
            Some(json!({"started":true})), json!({"available":true,"checked":true,"errorCount":0}), None);
        h.runtime.start(&start_payload(1000, 10)).unwrap();
        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["outcome"], json!("warning"));
        assert_eq!(report["sampleCount"], json!(10.0));
        assert_eq!(report["freshSampleCount"], json!(0.0));
        assert_eq!(report["thresholdBreaches"], json!(20.0));
        assert_eq!(report["thresholds"], json!([
            {"metric":"tempC","value":80.0,"limit":70.0,
                "unit":"C","limitUnit":"C","measuredUnit":"C"},
            {"metric":"powerW","value":300.0,"limit":250.0,
                "unit":"W","limitUnit":"W","measuredUnit":"W"}
        ]));
        let status = h.statuses.lock().unwrap().last().cloned().unwrap();
        assert_eq!(status["thresholds"], report["thresholds"]);
    }

    #[test]
    fn workload_submit_diagnostics_are_published_and_persisted() {
        let h = default_harness();
        *h.workload.as_ref().unwrap().status.lock().unwrap() = json!({
            "active":true,"workloadSubmits":12,"workloadErrors":1,
            "workloadDraws":176,"workloadCopies":704,
            "workloadError":"D3D11 event query read failed (0x887a0005)",
            "workloadThreadFinished":true
        });
        let started = h.runtime.start(&start_payload(1000, 10)).unwrap();
        assert_eq!(started["workloadSubmits"], json!(12));
        assert_eq!(started["workloadErrors"], json!(1));
        assert_eq!(started["workloadError"], json!("D3D11 event query read failed (0x887a0005)"));

        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        let status = h.statuses.lock().unwrap().last().cloned().unwrap();
        assert_eq!(status["workloadSubmits"], json!(12));
        assert_eq!(status["workloadErrors"], json!(1));
        assert_eq!(status["workloadError"], json!("D3D11 event query read failed (0x887a0005)"));
        assert_eq!(status["workloadThreadFinished"], json!(true));
        assert_eq!(report["thresholdBreaches"], json!(0.0));
        // The worked counters are part of the persisted report, not log-only.
        assert_eq!(report["workloadSubmits"], json!(12.0));
        assert_eq!(report["workloadDraws"], json!(176.0));
        assert_eq!(report["workloadCopies"], json!(704.0));
    }

    #[test]
    fn a_device_removed_event_fails_the_run_and_is_reported() {
        let h = default_harness();
        *h.workload.as_ref().unwrap().status.lock().unwrap() = json!({
            "active":true,"tdrCount":1,"artifactErrorCount":0,
            "workloadError":"D3D11 device hung (TDR) (0x887a0006) during the stability workload"
        });
        let started = h.runtime.start(&start_payload(1000, 10)).unwrap();
        assert_eq!(started["tdrCount"], json!(1));
        assert_eq!(started["artifactErrorCount"], json!(0));

        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["outcome"], json!("aborted"));
        assert_eq!(report["reason"], json!("tdr"));
        assert_eq!(report["abortReason"], json!("tdr"));
        assert_eq!(report["tdrCount"], json!(1.0));
        assert_eq!(report["artifactErrorCount"], json!(0.0));
        // The run must not keep sampling after a removed device: the fake
        // workload is stopped exactly once and the report has no samples.
        assert_eq!(report["sampleCount"], json!(0.0));
        assert_eq!(h.workload.as_ref().unwrap().stops.load(Ordering::SeqCst), 1);
        let published = h.statuses.lock().unwrap().last().cloned().unwrap();
        assert_eq!(published["state"], json!("aborted"));
        assert_eq!(published["tdrCount"], json!(1));
        assert_eq!(published["artifactChecks"], json!(0));
        // The failed submit thread is never advertised as active, and the
        // duplicated abortDetails keys are gone (counters are top-level).
        assert_eq!(published["workloadActive"], json!(false));
        assert_eq!(published["workloadStatus"], json!("unavailable"));
        assert!(published["abortDetails"].is_null());
        assert!(h.runtime.status(None).is_none());
    }

    #[test]
    fn an_artifact_mismatch_fails_the_run_and_is_reported() {
        let h = default_harness();
        *h.workload.as_ref().unwrap().status.lock().unwrap() = json!({
            "active":true,"tdrCount":0,"artifactErrorCount":1,
            "workloadError":"stability workload render-integrity check failed"
        });
        let started = h.runtime.start(&start_payload(1000, 10)).unwrap();
        assert_eq!(started["artifactErrorCount"], json!(1));
        assert_eq!(started["tdrCount"], json!(0));

        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["outcome"], json!("aborted"));
        assert_eq!(report["reason"], json!("artifact-error"));
        assert_eq!(report["abortReason"], json!("artifact-error"));
        assert_eq!(report["tdrCount"], json!(0.0));
        assert_eq!(report["artifactErrorCount"], json!(1.0));
        assert_eq!(h.workload.as_ref().unwrap().stops.load(Ordering::SeqCst), 1);
        let published = h.statuses.lock().unwrap().last().cloned().unwrap();
        assert_eq!(published["state"], json!("aborted"));
        assert_eq!(published["artifactErrorCount"], json!(1));
        assert_eq!(published["workloadActive"], json!(false));
        assert!(published["abortDetails"].is_null());
    }

    #[test]
    fn a_run_with_zero_artifact_checks_is_never_passed() {
        // The workload reports no integrity readback at all: "not measured"
        // can never be a pass, whatever the other counters say.
        let h = harness(Some(target("gpu-a")), |_| good_sample(), json!({}),
            Some(json!({"started":true,"adapterLuid":"0:1"})),
            json!({"available":true,"checked":true,"errorCount":0,"error":null}), None);
        h.runtime.start(&start_payload(1000, 10)).unwrap();
        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["outcome"], json!("warning"));
        assert_eq!(report["tdrCount"], json!(0.0));
        assert_eq!(report["artifactErrorCount"], json!(0.0));
        assert_eq!(report["artifactChecks"], json!(0.0));
        assert_eq!(report["workloadThreadFinished"], json!(false));
        let published = h.statuses.lock().unwrap().last().cloned().unwrap();
        assert_eq!(published["tdrCount"], json!(0));
        assert_eq!(published["artifactErrorCount"], json!(0));
        assert_eq!(published["artifactChecks"], json!(0));
    }

    #[test]
    fn a_non_retiring_device_aborts_with_its_own_reason() {
        let h = default_harness();
        *h.workload.as_ref().unwrap().status.lock().unwrap() = json!({
            "active":true,"artifactChecks":4,"workloadHangs":1,
            "workloadError":"the stability workload stopped retiring work"
        });
        h.runtime.start(&start_payload(1000, 10)).unwrap();
        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["outcome"], json!("aborted"));
        assert_eq!(report["abortReason"], json!("workload-hung"));
        assert_eq!(report["reason"], json!("workload-hung"));
    }

    #[test]
    fn a_frozen_workload_without_a_probe_flag_still_aborts_after_the_stall_window() {
        let h = default_harness();
        // Both progress counters are frozen: the submit thread is wedged even
        // though the telemetry lane still samples. Three ticks at the default
        // cadence is a stall, not a slow probe.
        *h.workload.as_ref().unwrap().status.lock().unwrap() =
            json!({"active":true,"workloadSubmits":9,"artifactChecks":4,"tdrCount":0,"artifactErrorCount":0});
        h.runtime.start(&start_payload(1000, 60)).unwrap();
        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["outcome"], json!("aborted"));
        assert_eq!(report["reason"], json!("workload-stalled"));
        assert_eq!(report["abortReason"], json!("workload-stalled"));
        // The published status names the workload unavailable, not running.
        let published = h.statuses.lock().unwrap().last().cloned().unwrap();
        assert_eq!(published["state"], json!("aborted"));
        assert_eq!(published["workloadStatus"], json!("unavailable"));
        assert_eq!(published["abortReason"], json!("workload-stalled"));
        // Fail-fast unchanged: the third frozen health read aborts the run
        // before that tick's sample, so only two samples were taken.
        assert_eq!(report["sampleCount"], json!(2.0));
    }

    #[test]
    fn a_probe_in_flight_inside_its_budget_is_not_a_workload_stall() {
        // The render-integrity probe maps a staging texture, which drains the
        // whole queue: for its duration the submit thread advances neither the
        // submit nor the check counter. Four such ticks at the default cadence
        // must not abort a healthy run, and submissions resume afterwards.
        let log = Arc::new(Mutex::new(Vec::new()));
        let workload = FakeWorkload::new(log.clone(),
            json!({"started":true,"adapterLuid":"0:1","artifactChecks":4}));
        *workload.status.lock().unwrap() = json!({
            "active":true,"workloadSubmits":1,"artifactChecks":4,
            "tdrCount":0,"artifactErrorCount":0
        });
        let handle = workload.clone();
        let ticks = Arc::new(AtomicUsize::new(0));
        let sample = move |_: &Value| {
            let tick = ticks.fetch_add(1, Ordering::SeqCst) + 1;
            let mut status = handle.status.lock().unwrap();
            match tick {
                // The submit thread advances for two ticks.
                1 => status["workloadSubmits"] = json!(2),
                2 => status["workloadSubmits"] = json!(3),
                // Four ticks inside the blocking readback, both counters frozen
                // and the wait well under the 5 s probe budget.
                3..=6 => {
                    status["workloadProbeInFlight"] = json!(true);
                    status["workloadProbeWaitMs"] = json!(900);
                }
                // The Map returned: the probe clears and submissions resume,
                // and every later tick keeps advancing like a live submitter.
                tick if tick >= 7 => {
                    status["workloadProbeInFlight"] = json!(false);
                    status["workloadProbeWaitMs"] = json!(0);
                    let submits = if tick == 7 { 4 } else {
                        status["workloadSubmits"].as_u64().unwrap_or(4) + 1
                    };
                    status["workloadSubmits"] = json!(submits);
                }
                _ => {}
            }
            good_sample()
        };
        let h = harness_full(static_resolver(Some(target("gpu-a"))), sample, json!({}),
            Some(workload), log, json!({"available":true,"checked":true,"errorCount":0,"error":null}),
            None, Value::Null, None, None);
        h.runtime.start(&start_payload(500, 10)).unwrap();
        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["outcome"], json!("passed"), "{report}");
        assert!(report["abortReason"].is_null(), "{}", report["abortReason"]);
        assert_eq!(report["artifactChecks"], json!(4.0));
    }

    #[test]
    fn a_probe_past_its_budget_aborts_as_workload_stalled() {
        // A Map that never returns leaves the probe in flight past the 5 s
        // budget. That is a wedged readback, not a drain, and the run must
        // still fail fast with the same reason as a frozen submitter.
        let h = default_harness();
        *h.workload.as_ref().unwrap().status.lock().unwrap() = json!({
            "active":true,"workloadSubmits":7,"artifactChecks":4,
            "workloadProbeInFlight":true,"workloadProbeWaitMs":9000,
            "tdrCount":0,"artifactErrorCount":0
        });
        h.runtime.start(&start_payload(1000, 60)).unwrap();
        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["outcome"], json!("aborted"));
        assert_eq!(report["reason"], json!("workload-stalled"));
        assert_eq!(report["abortReason"], json!("workload-stalled"));
        // Three stalled ticks at the default cadence, exactly like the
        // no-probe case.
        assert_eq!(report["sampleCount"], json!(2.0));
    }

    #[test]
    fn one_frozen_tick_never_aborts_a_run() {
        // The fake workload starts frozen for its first health read, then
        // resumes advancing; a single stalled tick must not fail the run.
        let log = Arc::new(Mutex::new(Vec::new()));
        let workload = FakeWorkload::new(log.clone(),
            json!({"started":true,"adapterLuid":"0:1","artifactChecks":4}));
        *workload.status.lock().unwrap() = json!({
            "active":true,"workloadSubmits":5,"artifactChecks":4,"tdrCount":0,"artifactErrorCount":0
        });
        let handle = workload.clone();
        let ticks = Arc::new(AtomicUsize::new(0));
        let sample = move |_: &Value| {
            // Tick 1's health read is frozen; every later tick sees progress.
            if ticks.fetch_add(1, Ordering::SeqCst) + 1 > 1 {
                let mut status = handle.status.lock().unwrap();
                let submits = status["workloadSubmits"].as_u64().unwrap_or(0) + 1;
                status["workloadSubmits"] = json!(submits);
            }
            good_sample()
        };
        let h = harness_full(static_resolver(Some(target("gpu-a"))), sample, json!({}),
            Some(workload), log, json!({"available":true,"checked":true,"errorCount":0,"error":null}),
            None, Value::Null, None, None);
        h.runtime.start(&start_payload(500, 4)).unwrap();
        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["outcome"], json!("passed"));
        assert!(report["reason"].is_null(), "{}", report["reason"]);
    }

    #[test]
    fn the_stall_window_shrinks_to_two_ticks_below_400_ms() {
        // Same frozen workload as the 3-tick case, but at the 250 ms cadence it
        // aborts after two ticks.
        let log = Arc::new(Mutex::new(Vec::new()));
        let workload = FakeWorkload::new(log.clone(),
            json!({"started":true,"adapterLuid":"0:1","artifactChecks":4}));
        *workload.status.lock().unwrap() = json!({
            "active":true,"workloadSubmits":9,"artifactChecks":4,"tdrCount":0,"artifactErrorCount":0
        });
        let h = harness_full(static_resolver(Some(target("gpu-a"))), |_| good_sample(), json!({}),
            Some(workload), log, json!({"available":true,"checked":true,"errorCount":0,"error":null}),
            None, Value::Null, None, None);
        h.runtime.start(&start_payload(250, 30)).unwrap();
        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["outcome"], json!("aborted"));
        assert_eq!(report["reason"], json!("workload-stalled"));
        // Two ticks at 250 ms: the run never reaches its 30 s duration.
        assert!(report["sampleCount"].as_f64().unwrap() < 5.0, "{}", report["sampleCount"]);
    }

    /// AC1: a submit thread that exited is the CAUSE of the abort, so it must
    /// not be reported as a progress stall. The error text it left behind is
    /// the only explanation available offline, so it must be persisted.
    #[test]
    fn a_finished_submit_thread_aborts_as_workload_error_with_its_text() {
        let h = default_harness();
        // Five submissions, then the thread exits on a driver error while the
        // counters freeze - exactly the shape that produced a bogus
        // `workload-stalled` on the UV baseline run.
        *h.workload.as_ref().unwrap().status.lock().unwrap() = json!({
            "active":true,"workloadThreadFinished":true,
            "workloadSubmits":5,"workloadDraws":120,"workloadCopies":320,
            "workloadErrors":1,
            "workloadError":"D3D11 SHADER compilation failed (0x80070057): error X3014",
            "tdrCount":0,"artifactErrorCount":0,"artifactChecks":4
        });
        h.runtime.start(&start_payload(1000, 60)).unwrap();
        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["outcome"], json!("aborted"));
        // The cause, not the symptom the watchdog would have published.
        assert_eq!(report["reason"], json!("workload-error"));
        assert_eq!(report["abortReason"], json!("workload-error"));
        assert!(report["workloadErrors"].as_f64().unwrap() >= 1.0);
        assert_eq!(report["workloadError"],
            json!("D3D11 SHADER compilation failed (0x80070057): error X3014"));
        // The run ends at the first health read: an exited thread must not be
        // sampled around for another two ticks.
        assert_eq!(report["sampleCount"], json!(0.0));
        let published = h.statuses.lock().unwrap().last().cloned().unwrap();
        assert_eq!(published["abortReason"], json!("workload-error"));
        assert_eq!(published["workloadError"],
            json!("D3D11 SHADER compilation failed (0x80070057): error X3014"));
    }

    /// AC2: the watchdog still owns the one case it can actually diagnose - a
    /// live submit thread whose counters stopped moving.
    #[test]
    fn an_alive_but_frozen_submitter_is_still_reported_as_workload_stalled() {
        let h = default_harness();
        *h.workload.as_ref().unwrap().status.lock().unwrap() = json!({
            "active":true,"workloadSubmits":9,"artifactChecks":4,
            "tdrCount":0,"artifactErrorCount":0
        });
        h.runtime.start(&start_payload(1000, 60)).unwrap();
        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["outcome"], json!("aborted"));
        assert_eq!(report["reason"], json!("workload-stalled"));
        assert_eq!(report["abortReason"], json!("workload-stalled"));
        // No workload error was invented for a thread that never reported one.
        assert_eq!(report["workloadErrors"], json!(0.0));
        assert!(report["workloadError"].is_null(), "{}", report["workloadError"]);
    }

    /// AC3: a device removed while the workload is being stopped is the first
    /// evidence of it. It must upgrade the watchdog's label, because a stall
    /// was only ever the symptom of the removal.
    #[test]
    fn a_tdr_observed_only_at_finish_upgrades_a_watchdog_stall_to_tdr() {
        let h = default_harness();
        // Alive and frozen: the tick watchdog aborts as workload-stalled.
        *h.workload.as_ref().unwrap().status.lock().unwrap() = json!({
            "active":true,"workloadSubmits":9,"artifactChecks":4,
            "tdrCount":0,"artifactErrorCount":0
        });
        // The device is removed while the workload stops; the post-stop
        // snapshot is the first place the TDR appears.
        *h.workload.as_ref().unwrap().stop_status.lock().unwrap() = Some(json!({
            "active":false,"workloadThreadFinished":true,
            "tdrCount":1,"artifactErrorCount":0,"artifactChecks":4,"workloadSubmits":9
        }));
        h.runtime.start(&start_payload(1000, 60)).unwrap();
        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["outcome"], json!("aborted"));
        assert_eq!(report["abortReason"], json!("tdr"));
        assert_eq!(report["reason"], json!("tdr"), "the displayed reason travels with it");
        assert_eq!(report["tdrCount"], json!(1.0));
        // A TDR is never rewritten to anything weaker by the upgrade rule.
        assert_eq!(upgrade_abort_reason(Some("tdr"), Some("artifact-error")), Some("tdr".into()));
        assert_eq!(upgrade_abort_reason(Some("workload-stalled"), Some("tdr")), Some("tdr".into()));
        assert_eq!(upgrade_abort_reason(Some("workload-stalled"), Some("workload-error")),
            Some("workload-error".into()));
        // A real cause already recorded keeps its own label.
        assert_eq!(upgrade_abort_reason(Some("whea"), Some("workload-error")), Some("whea".into()));
        assert_eq!(upgrade_abort_reason(Some("gpu-temperature"), Some("tdr")), Some("tdr".into()));
        assert_eq!(upgrade_abort_reason(None, None), None);
    }

    /// AC6: coverage is measured over the time the run actually took. Against
    /// the declared window, every aborted run reported 0.0 checks/s.
    #[test]
    fn probe_coverage_uses_elapsed_time_on_an_aborted_run() {
        let h = default_harness();
        *h.workload.as_ref().unwrap().status.lock().unwrap() = json!({
            "active":true,"workloadSubmits":9,"artifactChecks":4,
            "tdrCount":0,"artifactErrorCount":0
        });
        h.runtime.start(&start_payload(1000, 60)).unwrap();
        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["outcome"], json!("aborted"));
        let coverage = &report["probeCoverage"];
        assert_eq!(coverage["checks"], json!(4.0));
        assert_eq!(coverage["windowSec"], json!(60.0), "the declared window is kept");
        let elapsed = coverage["elapsedSec"].as_f64().unwrap();
        assert!(elapsed > 0.0 && elapsed < 60.0, "elapsed {elapsed} must be the run's own span");
        let rate = coverage["checksPerSec"].as_f64().unwrap();
        assert!(rate > 0.0, "an aborted run must not report 0.0 checks/s: {coverage}");
        // 4 checks inside a couple of seconds, not inside sixty.
        assert!((rate - (4.0 / elapsed * 10.0).round() / 10.0).abs() < 1e-9, "{coverage}");
    }

    /// The exact-ALU oracle's contract travels on the live status and lands in
    /// the report's probeCoverage additively. A seam that never published it -
    /// an older workload, or an allocation that could not build the oracle -
    /// must report `not-measured` with zero bands, never a silent pass.
    #[test]
    fn the_exact_alu_oracle_is_published_on_the_status_and_the_report() {
        let h = default_harness();
        *h.workload.as_ref().unwrap().status.lock().unwrap() = json!({
            "active":true,"workloadSubmits":9,"artifactChecks":4,
            "tdrCount":0,"artifactErrorCount":0,
            "workloadProbeMode":"lagged-dram","workloadProbeLagSubmissions":2,
            "workloadProbeBandsPerCheck":4,"workloadProbeVerificationTargets":4,
            "workloadProbeComputeOracle":"exact-alu"
        });
        let status = h.runtime.start(&start_payload(1000, 60)).unwrap();
        assert_eq!(status["workloadProbeComputeOracle"], json!("exact-alu"),
            "the live status must carry the ALU contract next to the memory one");
        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["probeCoverage"]["computeOracle"], json!("exact-alu"));
        assert_eq!(report["probeCoverage"]["aluBands"], json!(1.0),
            "one exact-ALU band rides the same readback as the lagged bands");
        assert_eq!(report["probeCoverage"]["mode"], json!("lagged-dram"),
            "the memory plan is unchanged");

        let absent = default_harness();
        *absent.workload.as_ref().unwrap().status.lock().unwrap() = json!({
            "active":true,"workloadSubmits":9,"artifactChecks":4,
            "tdrCount":0,"artifactErrorCount":0
        });
        absent.runtime.start(&start_payload(1000, 60)).unwrap();
        absent.spawner.run_all();
        let report = absent.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["probeCoverage"]["computeOracle"], json!("not-measured"),
            "a seam without the field must not be read as ALU evidence");
        assert_eq!(report["probeCoverage"]["aluBands"], json!(0.0));
    }
    // ---- Phase 2: the TDR verdict on every host surface ----------------------

    struct FakeTdrSource {
        /// Swappable so a test can model an in-session registry edit between
        /// two run starts.
        verdict: Mutex<TdrVerdict>,
        reads: AtomicUsize,
        invalidates: AtomicUsize,
        writes: AtomicUsize,
    }
    impl TdrSource for Arc<FakeTdrSource> {
        fn verdict(&self) -> TdrVerdict {
            self.reads.fetch_add(1, Ordering::SeqCst);
            self.verdict.lock().unwrap().clone()
        }
        fn invalidate(&self) {
            self.invalidates.fetch_add(1, Ordering::SeqCst);
        }
    }
    fn unsafe_tdr_source() -> Arc<FakeTdrSource> {
        let values = TdrValues { level: Some(3), delay_sec: Some(60), ddi_delay_sec: Some(60) };
        Arc::new(FakeTdrSource {
            verdict: Mutex::new(TdrVerdict {
                state: TdrState::Unsafe,
                code: Some(CODE_UNSAFE),
                reboot_pending: false,
                effective: Some(values),
                observed: Some(values),
                reasons: vec!["TdrDelay=60s (> 5s)".into()],
                detail: "TDR policy is unsafe: TdrDelay=60s (> 5s).".into(),
            }),
            reads: AtomicUsize::new(0),
            invalidates: AtomicUsize::new(0),
            writes: AtomicUsize::new(0),
        })
    }

    #[test]
    fn the_tdr_verdict_is_on_the_start_status_and_saved_report() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let workload = FakeWorkload::new(log.clone(), json!({"started":true,"artifactChecks":4}));
        let source = unsafe_tdr_source();
        let h = harness_full(static_resolver(Some(target("gpu-a"))), |_| good_sample(), json!({}),
            Some(workload), log, json!({"available":true,"checked":true,"errorCount":0,"error":null}),
            None, Value::Null, None, Some(Box::new(source.clone())));

        let started = h.runtime.start(&start_payload(500, 4)).unwrap();
        assert_eq!(started["tdrPolicy"]["state"], json!("unsafe"));
        assert_eq!(started["tdrPolicy"]["code"], json!(CODE_UNSAFE));
        assert_eq!(started["tdrPolicy"]["rebootPending"], json!(false));
        assert_eq!(started["tdrPolicy"]["effective"]["delaySec"], json!(60));
        assert_eq!(started["tdrPolicy"]["observed"]["delaySec"], json!(60));
        assert_eq!(started["tdrPolicy"]["reasons"], json!(["TdrDelay=60s (> 5s)"]));
        assert!(started["tdrPolicy"]["detail"].as_str().is_some_and(|text| text.contains("TdrDelay=60s")));
        assert_eq!(started["tdrPolicyState"], json!("unsafe"));
        assert_eq!(started["tdrPolicyCode"], json!(CODE_UNSAFE));
        assert_eq!(started["tdrRebootPending"], json!(false));
        assert!(started["tdrPolicyWarning"].as_str()
            .is_some_and(|text| text.contains("may reset the GPU driver")));

        // The running status by id carries the same verdict.
        let run_id = started["runId"].as_str().unwrap().to_owned();
        let running = h.runtime.status(Some(&run_id)).unwrap();
        assert_eq!(running["tdrPolicy"]["state"], json!("unsafe"));
        assert_eq!(running["tdrPolicyCode"], json!(CODE_UNSAFE));
        assert_eq!(source.reads.load(Ordering::SeqCst), 1, "one assessment per run start");
        assert_eq!(source.invalidates.load(Ordering::SeqCst), 1, "the process cache is dropped first");
        assert_eq!(source.writes.load(Ordering::SeqCst), 0, "the source is read-only");

        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["tdrPolicy"]["state"], json!("unsafe"));
        assert_eq!(report["tdrPolicy"]["code"], json!(CODE_UNSAFE));
        assert_eq!(report["tdrPolicyState"], json!("unsafe"));
        assert_eq!(report["tdrPolicyCode"], json!(CODE_UNSAFE));
        assert_eq!(report["tdrRebootPending"], json!(false));
        assert!(report["tdrPolicyWarning"].as_str().is_some());
        assert_eq!(source.reads.load(Ordering::SeqCst), 1, "the run never re-assesses");
        assert_eq!(source.writes.load(Ordering::SeqCst), 0, "no TDR lane writes HKLM");
    }

    #[test]
    fn each_run_start_invalidates_and_reassesses_the_tdr_verdict() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let workload = FakeWorkload::new(log.clone(), json!({"started":true,"artifactChecks":4}));
        let source = unsafe_tdr_source();
        let h = harness_full(static_resolver(Some(target("gpu-a"))), |_| good_sample(), json!({}),
            Some(workload), log, json!({"available":true,"checked":true,"errorCount":0,"error":null}),
            None, Value::Null, None, Some(Box::new(source.clone())));

        let first = h.runtime.start(&start_payload(500, 4)).unwrap();
        assert_eq!(first["tdrPolicy"]["observed"]["delaySec"], json!(60));
        assert_eq!(source.invalidates.load(Ordering::SeqCst), 1,
            "the run start drops the process-lifetime cache before assessing");
        h.spawner.run_all();

        // An in-session edit: the `tdr-delay` revert lands while the host is
        // alive. The boot record still carries the unsafe effective values.
        let effective = TdrValues { level: Some(3), delay_sec: Some(60), ddi_delay_sec: Some(60) };
        let observed = TdrValues { level: Some(3), delay_sec: Some(2), ddi_delay_sec: Some(5) };
        *source.verdict.lock().unwrap() = TdrVerdict {
            state: TdrState::Unsafe,
            code: Some(CODE_UNSAFE),
            reboot_pending: true,
            effective: Some(effective),
            observed: Some(observed),
            reasons: vec!["TdrDelay=60s (> 5s)".into()],
            detail: "TDR policy is unsafe: TdrDelay=60s (> 5s). The live registry differs from the values Windows loaded at boot, so the change takes effect after a reboot.".into(),
        };

        let second = h.runtime.start(&start_payload(500, 4)).unwrap();
        assert_eq!(second["tdrPolicy"]["observed"]["delaySec"], json!(2),
            "the next run sees the live edit");
        assert_eq!(second["tdrPolicy"]["effective"]["delaySec"], json!(60),
            "the effective (boot) policy stays boot-scoped");
        assert_eq!(second["tdrPolicy"]["rebootPending"], json!(true));
        assert_eq!(second["tdrPolicyCode"], json!(CODE_UNSAFE));
        assert_eq!(source.invalidates.load(Ordering::SeqCst), 2);
        h.spawner.run_all();
    }

    #[test]
    fn an_unresolvable_device_with_an_injected_tdr_count_still_reports_aborted() {
        // The key resolves at start and then disappears; the live/stop workload
        // snapshot reports no TDR. The run state's injected counter is the only
        // hardware evidence, and the live path must still fail as a TDR.
        let resolutions = Arc::new(Mutex::new(VecDeque::from(vec![Some(target("gpu-a")), None])));
        let log = Arc::new(Mutex::new(Vec::new()));
        let workload = FakeWorkload::new(log.clone(), json!({"started":true,"artifactChecks":4}));
        *workload.status.lock().unwrap() = json!({
            "active":true,"workloadSubmits":2,"artifactChecks":4,"tdrCount":0,"artifactErrorCount":0
        });
        let h = harness_full(Box::new(move |_| resolutions.lock().unwrap().pop_front().flatten()),
            |_| good_sample(), json!({}), Some(workload), log,
            json!({"available":true,"checked":true,"errorCount":0,"error":null}),
            None, Value::Null, None, None);
        h.runtime.start(&start_payload(500, 30)).unwrap();
        {
            let run = h.runtime.inner.active.lock().unwrap().as_ref().unwrap().clone();
            run.state.lock().unwrap().tdr_count = 1;
        }
        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["outcome"], json!("aborted"), "a recorded TDR never becomes unavailable");
        assert_eq!(report["reason"], json!("tdr"));
        assert_eq!(report["abortReason"], json!("tdr"));
        assert_eq!(report["tdrCount"], json!(1.0));
    }

    #[test]
    fn a_completed_run_whose_only_tdr_evidence_is_the_run_state_is_aborted() {
        // The counter was observed during the run, then the post-stop workload
        // snapshot was reset to zero. `finish` has no counter to escalate on,
        // so the classifier's `tdrCount` input is the live backstop.
        let h = default_harness();
        h.runtime.start(&start_payload(500, 30)).unwrap();
        let run = h.runtime.inner.active.lock().unwrap().as_ref().unwrap().clone();
        run.state.lock().unwrap().tdr_count = 1;
        let report = h.runtime.inner.finish(&run, "completed", None);
        assert_eq!(report["outcome"], json!("aborted"));
        assert_eq!(report["reason"], json!("tdr"));
        assert_eq!(report["abortReason"], json!("tdr"));
        assert_eq!(report["tdrCount"], json!(1.0));
        h.spawner.run_all();
    }

    #[test]
    fn a_host_without_a_tdr_source_still_publishes_the_unknown_shape() {
        let h = default_harness();
        let status = h.runtime.start(&start_payload(500, 4)).unwrap();
        assert_eq!(status["tdrPolicy"]["state"], json!("unknown"));
        assert_eq!(status["tdrPolicy"]["code"], json!("tdr-policy-unknown"));
        assert_eq!(status["tdrPolicy"]["effective"], Value::Null);
        assert_eq!(status["tdrPolicyState"], json!("unknown"));
        assert_eq!(status["tdrPolicyCode"], json!("tdr-policy-unknown"));
        assert_eq!(status["tdrRebootPending"], json!(false));
        assert!(status["tdrPolicyWarning"].is_string(), "an unknown policy is not safe");
        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["tdrPolicy"]["state"], json!("unknown"));
        assert_eq!(report["tdrPolicyCode"], json!("tdr-policy-unknown"));
    }

    #[test]
    fn an_unavailable_finish_with_a_tdr_counter_is_aborted_tdr() {
        let h = default_harness();
        h.runtime.start(&start_payload(500, 30)).unwrap();
        // The workload reports a TDR and the host then asks for an
        // "unavailable" finish (the adapter disappeared while stopping).
        *h.workload.as_ref().unwrap().status.lock().unwrap() = json!({
            "active":true,"workloadSubmits":3,"artifactChecks":4,"tdrCount":1,"artifactErrorCount":0
        });
        let run = h.runtime.inner.active.lock().unwrap().as_ref().unwrap().clone();
        let report = h.runtime.inner.finish(&run, "unavailable", Some(IMMEDIATE_UNAVAILABLE.into()));
        assert_eq!(report["outcome"], json!("aborted"), "a TDR is never unavailable");
        assert_eq!(report["reason"], json!("tdr"));
        assert_eq!(report["abortReason"], json!("tdr"));
        assert_eq!(report["tdrCount"], json!(1.0));
    }

    #[test]
    fn a_device_removed_workload_error_turns_a_vanished_target_into_tdr() {
        // The durable key resolves once at start, then disappears. The
        // workload's own device-removed error is the only hardware evidence, so
        // the run must name a TDR instead of "device unavailable".
        let resolutions = Arc::new(Mutex::new(VecDeque::from(vec![Some(target("gpu-a"))])));
        let log = Arc::new(Mutex::new(Vec::new()));
        let workload = FakeWorkload::new(log.clone(), json!({"started":true,"artifactChecks":4}));
        *workload.status.lock().unwrap() = json!({
            "active":true,"workloadSubmits":2,"artifactChecks":4,"tdrCount":0,"artifactErrorCount":0,
            "workloadError":"D3D11 device hung (TDR) (0x887a0006) during the stability workload"
        });
        let h = harness_full(Box::new(move |_| resolutions.lock().unwrap().pop_front().flatten()),
            |_| good_sample(), json!({}), Some(workload), log,
            json!({"available":true,"checked":true,"errorCount":0,"error":null}),
            None, Value::Null, None, None);
        h.runtime.start(&start_payload(500, 30)).unwrap();
        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["outcome"], json!("aborted"));
        assert_eq!(report["reason"], json!("tdr"));
        assert_eq!(report["abortReason"], json!("tdr"));
    }

    #[test]
    fn a_tdr_with_an_unresolvable_device_key_is_never_unavailable() {
        // The durable key resolves once at start, then the adapter disappears.
        // The workload also reports a TDR: the run is aborted/tdr, never
        // "unavailable", on all three surfaces.
        let resolutions = Arc::new(Mutex::new(VecDeque::from(vec![Some(target("gpu-a"))])));
        let log = Arc::new(Mutex::new(Vec::new()));
        let workload = FakeWorkload::new(log.clone(), json!({"started":true,"artifactChecks":4}));
        *workload.status.lock().unwrap() = json!({
            "active":true,"workloadSubmits":2,"artifactChecks":4,"tdrCount":1,"artifactErrorCount":0
        });
        let h = harness_full(Box::new(move |_| resolutions.lock().unwrap().pop_front().flatten()),
            |_| good_sample(), json!({}), Some(workload), log,
            json!({"available":true,"checked":true,"errorCount":0,"error":null}),
            None, Value::Null, None, None);
        h.runtime.start(&start_payload(500, 30)).unwrap();
        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["outcome"], json!("aborted"), "a TDR is never unavailable");
        assert_eq!(report["reason"], json!("tdr"));
        assert_eq!(report["abortReason"], json!("tdr"));
        assert_eq!(report["tdrCount"], json!(1.0));
    }

    // ---- Phase 4: live driver-error lane ------------------------------------

    #[test]
    fn a_missing_sample_after_a_clean_baseline_is_a_driver_error() {
        let ticks = Arc::new(AtomicUsize::new(0));
        let sample = move |_: &Value| {
            if ticks.fetch_add(1, Ordering::SeqCst) == 0 {
                good_sample()
            } else {
                json!({"sampleMissing":true,"readError":"telemetry sample unavailable"})
            }
        };
        let h = harness(Some(target("gpu-a")), sample, json!({}),
            Some(json!({"started":true,"artifactChecks":4})),
            json!({"available":true,"checked":true,"errorCount":0,"error":null}), None);
        h.runtime.start(&start_payload(500, 2)).unwrap();
        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert!(report["driverErrorCount"].as_f64().unwrap() >= 1.0, "{report}");
        assert_ne!(report["outcome"], json!("passed"), "a driver error can never pass");
    }

    #[test]
    fn missing_samples_before_any_baseline_are_not_a_driver_error() {
        let h = harness(Some(target("gpu-a")),
            |_| json!({"sampleMissing":true,"readError":"telemetry sample unavailable"}),
            json!({}), Some(json!({"started":true,"artifactChecks":4})),
            json!({"available":true,"checked":true,"errorCount":0,"error":null}), None);
        h.runtime.start(&start_payload(500, 2)).unwrap();
        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["driverErrorCount"], json!(0.0), "a cold lane is not a hardware fault");
    }

    #[test]
    fn an_identity_mismatch_or_device_lost_sample_sets_the_driver_error_lane() {
        let h = harness(Some(target("gpu-a")),
            |_| json!({"sample":{"tempC":50,"powerW":40},"driverError":true,
                "readError":"telemetry sample identity mismatch"}),
            json!({}), Some(json!({"started":true,"artifactChecks":4})),
            json!({"available":true,"checked":true,"errorCount":0,"error":null}), None);
        h.runtime.start(&start_payload(500, 2)).unwrap();
        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert!(report["driverErrorCount"].as_f64().unwrap() >= 1.0, "{report}");
        assert_ne!(report["outcome"], json!("passed"));
    }

    #[test]
    fn an_early_finished_workload_thread_fails_the_run_and_publishes_the_proof() {
        let h = default_harness();
        *h.workload.as_ref().unwrap().status.lock().unwrap() = json!({
            "active":true,"workloadThreadFinished":true,
            "tdrCount":0,"artifactErrorCount":0,"artifactChecks":7
        });
        let started = h.runtime.start(&start_payload(1000, 10)).unwrap();
        assert_eq!(started["artifactChecks"], json!(7));
        assert_eq!(started["workloadThreadFinished"], json!(true));
        assert_eq!(started["workloadActive"], json!(true));

        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        // A dead submit thread with good samples is not a passed run.
        assert_eq!(report["outcome"], json!("aborted"));
        assert_eq!(report["reason"], json!("workload-error"));
        assert_eq!(report["abortReason"], json!("workload-error"));
        assert_eq!(report["tdrCount"], json!(0.0));
        assert_eq!(report["artifactErrorCount"], json!(0.0));
        assert_eq!(report["artifactChecks"], json!(7.0));
        assert_eq!(report["workloadThreadFinished"], json!(true));
        assert_eq!(h.workload.as_ref().unwrap().stops.load(Ordering::SeqCst), 1);
        let published = h.statuses.lock().unwrap().last().cloned().unwrap();
        assert_eq!(published["state"], json!("aborted"));
        assert_eq!(published["workloadActive"], json!(false));
        assert_eq!(published["workloadStatus"], json!("unavailable"));
        assert_eq!(published["artifactChecks"], json!(7));
    }

    #[test]
    fn workload_errors_that_grow_during_the_run_fail_it() {
        let h = default_harness();
        h.runtime.start(&start_payload(1000, 10)).unwrap();
        // The workload starts clean (baseline 0) and then reports two errors
        // without a TDR or artifact count.
        *h.workload.as_ref().unwrap().status.lock().unwrap() = json!({
            "active":true,"workloadErrors":2,"tdrCount":0,"artifactErrorCount":0
        });
        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["outcome"], json!("aborted"));
        assert_eq!(report["reason"], json!("workload-error"));
        assert_eq!(report["tdrCount"], json!(0.0));
        let published = h.statuses.lock().unwrap().last().cloned().unwrap();
        assert_eq!(published["workloadActive"], json!(false));
        assert_eq!(published["workloadErrors"], json!(2));
        assert_eq!(h.workload.as_ref().unwrap().stops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn the_report_uses_the_post_stop_workload_snapshot() {
        let h = default_harness();
        // The workload looks healthy while it runs; the counters appear only
        // when it is stopped. Stopping before the report is what keeps them.
        *h.workload.as_ref().unwrap().stop_status.lock().unwrap() = Some(json!({
            "active":false,"workloadThreadFinished":true,
            "tdrCount":1,"artifactErrorCount":0,"artifactChecks":4,
            "workloadSubmits":5,"workloadDraws":7,"workloadCopies":9
        }));
        h.runtime.start(&start_payload(1000, 10)).unwrap();
        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        // A counter observed only at stop still fails the completed run.
        assert_eq!(report["outcome"], json!("aborted"));
        assert_eq!(report["reason"], json!("tdr"));
        assert_eq!(report["tdrCount"], json!(1.0));
        assert_eq!(report["artifactChecks"], json!(4.0));
        assert_eq!(report["workloadSubmits"], json!(5.0));
        assert_eq!(report["workloadDraws"], json!(7.0));
        assert_eq!(report["workloadCopies"], json!(9.0));
        assert_eq!(report["workloadThreadFinished"], json!(true));
    }

    #[test]
    fn a_display_driver_fault_aborts_with_driver_fault_and_evidence() {
        let h = default_harness();
        *h.whea.state.lock().unwrap() = json!({
            "available":true,"checked":true,"errorCount":0,
            "displayFaultCount":1,
            "displayFaults":[{"id":4101,"recordId":900,"time":"2026-12-02T21:46:16.000Z",
                "message":"Display driver stopped responding and has recovered"}],
            "error":null
        });
        h.runtime.start(&start_payload(1000, 10)).unwrap();
        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["outcome"], json!("aborted"));
        assert_eq!(report["reason"], json!("driver-fault"));
        // A REAL display driver fault stays fatal - only the WebView2 process
        // fault is an inconclusive host gap.
        assert_eq!(report["verdictClass"], json!("fatal"), "{report}");
        assert_eq!(report["driverFaultCount"], json!(1.0));
        assert_eq!(report["driverFaults"][0]["id"], json!(4101.0));
        assert_eq!(report["driverFaults"][0]["recordId"], json!(900.0));
    }

    #[test]
    fn a_display_recovery_notice_does_not_fault_a_run() {
        let h = default_harness();
        *h.whea.state.lock().unwrap() = json!({
            "available":true,"checked":true,"errorCount":0,
            "displayFaultCount":0,"displayFaults":[],"error":null
        });
        h.runtime.start(&start_payload(1000, 10)).unwrap();
        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["outcome"], json!("passed"));
        assert_eq!(report["driverFaultCount"], json!(0.0));
    }

    #[test]
    fn a_sysman_reset_requirement_aborts_with_the_bdf() {
        let h = default_harness_with_sysman(json!({
            "available":true,"checked":true,"bdf":"0000:03:00.0",
            "reset":1,"repaired":false,"requiresReset":true,
            "memory":{"health":1,"label":"ok","freeBytes":0,"sizeBytes":0},
            "error":null
        }));
        h.runtime.start(&start_payload(1000, 10)).unwrap();
        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["outcome"], json!("aborted"));
        assert_eq!(report["reason"], json!("sysman-reset-required"));
        assert_eq!(report["abortReason"], json!("sysman-reset-required"));
        assert_eq!(report["sysman"]["bdf"], json!("0000:03:00.0"));
        assert_eq!(report["sysman"]["requiresReset"], json!(true));
        assert_eq!(report["sysman"]["reset"], json!(1.0));
    }

    #[test]
    fn a_sysman_lane_that_cannot_read_is_not_verified() {
        let h = default_harness_with_sysman(json!({
            "available":false,"checked":true,"bdf":"0000:03:00.0",
            "error":"zesDeviceGetState failed (0x78000009)"
        }));
        h.runtime.start(&start_payload(1000, 10)).unwrap();
        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["outcome"], json!("unavailable"), "a lane that cannot read cannot pass");
        assert_eq!(report["sysman"]["available"], json!(false));
    }

    #[test]
    fn an_unsupported_sysman_interface_degrades_the_lane_not_the_verdict() {
        let h = default_harness_with_sysman(json!({
            "available":false,"checked":true,"status":"unsupported","bdf":"0000:03:00.0",
            "reset":0,"repaired":false,"requiresReset":false,"memoryDegraded":false,
            "memory":null,"memoryStatus":"absent","memoryError":null,
            "error":"zesDeviceGetState failed (0x78000003)"
        }));
        h.runtime.start(&start_payload(1000, 10)).unwrap();
        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["outcome"], json!("passed"), "an unsupported interface must not fail a clean workload");
        assert_eq!(report["sysman"]["available"], json!(false));
        assert_eq!(report["sysman"]["status"], json!("unsupported"));
        assert_eq!(report["sysman"]["error"], json!("zesDeviceGetState failed (0x78000003)"));
    }

    #[test]
    fn degraded_sysman_memory_still_fails_the_window() {
        let h = default_harness_with_sysman(json!({
            "available":true,"checked":true,"status":"ok","bdf":"0000:03:00.0",
            "reset":0,"repaired":false,"requiresReset":false,"memoryDegraded":true,
            "memory":{"health":2,"label":"degraded","freeBytes":0,"sizeBytes":0},
            "memoryStatus":"ok","memoryError":null,"error":null
        }));
        h.runtime.start(&start_payload(1000, 10)).unwrap();
        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["outcome"], json!("aborted"));
        assert_eq!(report["reason"], json!("sysman-memory-degraded"));
        assert_eq!(report["sysman"]["memoryDegraded"], json!(true));
    }

    #[test]
    fn a_genuine_sysman_read_failure_keeps_the_unavailable_verdict() {
        let h = default_harness_with_sysman(json!({
            "available":false,"checked":true,"status":"error","bdf":"0000:03:00.0",
            "reset":0,"repaired":false,"requiresReset":false,"memoryDegraded":false,
            "error":"zesDeviceGetState failed (0x70000001)"
        }));
        h.runtime.start(&start_payload(1000, 10)).unwrap();
        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["outcome"], json!("unavailable"));
        assert_eq!(report["sysman"]["status"], json!("error"));
    }

    #[test]
    fn live_workload_counters_reach_the_status_and_report() {
        let h = harness(Some(target("gpu-a")), |_| good_sample(), json!({}),
            Some(json!({"started":true,"tdrCount":0,"artifactErrorCount":0,"artifactChecks":80,
                "workloadFramesInFlight":2,"workloadSweepPasses":256,
                "workloadBandwidthBytesPerSec":349_000_000_000u64,
                "workloadUniqueBytes":54_000_000_000u64,
                "workloadUniqueBytesPerSec":262_000_000_000u64})),
            json!({"available":true,"checked":true,"errorCount":0,"error":null}), None);
        h.runtime.start(&start_payload(1000, 10)).unwrap();
        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["workloadFramesInFlight"], json!(2.0));
        assert_eq!(report["workloadSweepPasses"], json!(256.0));
        // The legacy field keeps its name and value; its basis is now explicit
        // and the DRAM-comparable unique figure is reported next to it.
        assert_eq!(report["workloadBandwidthBytesPerSec"], json!(349_000_000_000.0));
        assert_eq!(report["workloadBandwidthBasis"], json!("issued"));
        assert_eq!(report["workloadUniqueBytes"], json!(54_000_000_000.0));
        assert_eq!(report["workloadUniqueBytesPerSec"], json!(262_000_000_000.0));
        assert_eq!(report["workloadUniqueBytesBasis"], json!("unique"));
        assert_eq!(report["workloadUniqueBytesExceedsPeak"], json!(false));
        assert_eq!(report["workloadPeakBytesPerSec"], json!(WORKLOAD_DRAM_PEAK_BYTES_PER_SEC as f64));
        let published = h.statuses.lock().unwrap().last().cloned().unwrap();
        assert_eq!(published["workloadFramesInFlight"], json!(2));
        assert_eq!(published["workloadSweepPasses"], json!(256));
        assert_eq!(published["workloadBandwidthBytesPerSec"], json!(349_000_000_000u64));
        assert_eq!(published["workloadBandwidthBasis"], json!("issued"));
        assert_eq!(published["workloadUniqueBytes"], json!(54_000_000_000u64));
        assert_eq!(published["workloadUniqueBytesPerSec"], json!(262_000_000_000u64));
        assert_eq!(published["workloadUniqueBytesExceedsPeak"], json!(false));
    }

    #[test]
    fn a_window_end_probe_mismatch_fails_an_otherwise_clean_window() {
        let h = default_harness();
        // The periodic probes were clean; only the probe that runs while the
        // workload stops (the end of the window) finds the mismatch.
        *h.workload.as_ref().unwrap().stop_status.lock().unwrap() = Some(json!({
            "active":false,"workloadThreadFinished":true,
            "tdrCount":0,"artifactErrorCount":1,"artifactChecks":41
        }));
        h.runtime.start(&start_payload(1000, 10)).unwrap();
        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["outcome"], json!("aborted"));
        assert_eq!(report["reason"], json!("artifact-error"));
        assert_eq!(report["artifactErrorCount"], json!(1.0));
        assert_eq!(report["artifactChecks"], json!(41.0));
    }

    #[test]
    fn a_clean_window_end_probe_keeps_the_window_passed() {
        let h = default_harness();
        *h.workload.as_ref().unwrap().stop_status.lock().unwrap() = Some(json!({
            "active":false,"workloadThreadFinished":true,
            "tdrCount":0,"artifactErrorCount":0,"artifactChecks":40
        }));
        h.runtime.start(&start_payload(1000, 10)).unwrap();
        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["outcome"], json!("passed"));
        assert_eq!(report["artifactErrorCount"], json!(0.0));
        assert_eq!(report["artifactChecks"], json!(40.0));
    }

    #[test]
    fn the_probe_interval_is_forwarded_per_run_and_defaults_to_eight() {
        let h = default_harness();
        let mut payload = start_payload(1000, 10);
        payload["probeInterval"] = json!(2);
        h.runtime.start(&payload).unwrap();
        assert_eq!(
            h.workload.as_ref().unwrap().start_target.lock().unwrap().as_ref().unwrap()["probeInterval"],
            json!(2), "a VRAM window asks for the tight cadence");
        h.spawner.run_all();
        let h2 = default_harness();
        h2.runtime.start(&start_payload(1000, 10)).unwrap();
        assert_eq!(
            h2.workload.as_ref().unwrap().start_target.lock().unwrap().as_ref().unwrap()["probeInterval"],
            json!(8), "a validation window keeps the cheap default");
        h2.spawner.run_all();
    }

    #[test]
    fn float_health_counters_from_a_fake_seam_are_read_as_counts() {
        let h = default_harness();
        *h.workload.as_ref().unwrap().status.lock().unwrap() = json!({
            "active":true,"tdrCount":1.0,"artifactErrorCount":0.0,"artifactChecks":3.0
        });
        let started = h.runtime.start(&start_payload(1000, 10)).unwrap();
        assert_eq!(started["tdrCount"], json!(1));
        assert_eq!(started["artifactChecks"], json!(3));
        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["tdrCount"], json!(1.0));
        assert_eq!(report["artifactChecks"], json!(3.0));
        assert_eq!(report["outcome"], json!("aborted"));
    }

    #[test]
    fn finish_merges_a_late_stress_counter_without_overriding_an_explicit_cancel() {
        let h = default_harness();
        h.runtime.start(&start_payload(1000, 10)).unwrap();
        // The workload reports the TDR after start but before any tick. A user
        // cancel keeps its own outcome, while the counter is still persisted so
        // the report cannot hide the event.
        *h.workload.as_ref().unwrap().status.lock().unwrap() = json!({
            "active":true,"tdrCount":1,"artifactErrorCount":0
        });
        let report = h.runtime.cancel(None);
        assert_eq!(report["outcome"], json!("cancelled"));
        assert_eq!(report["reason"], json!("cancelled by user"));
        assert!(report["abortReason"].is_null());
        assert_eq!(report["tdrCount"], json!(1.0));
        assert_eq!(h.workload.as_ref().unwrap().stops.load(Ordering::SeqCst), 1);
        h.spawner.run_all();
    }

    #[test]
    fn the_report_keeps_the_utilization_series_and_the_deltas_behind_it() {
        let h = harness(Some(target("gpu-a")), |_| json!({
            "sample":{"gpuClockMhz":2400,"memClockMhz":9500,"gpuUtilPct":93.2,"utilPct":93.2,
                "tempC":60,"powerW":100,"fanRpm":[1800],
                "gpuUtilWallMs":600.0,
                "gpuUtilNodes":[[0,5_592_000,93.2],[7,81_600,1.36]]},
            "fpsSample":{"fps":60},"foregroundProcess":{"pid":42},
        }), json!({}), Some(json!({"started":true,"adapterLuid":"0:1"})),
            json!({"available":true,"checked":true,"errorCount":0,"error":null}), None);
        h.runtime.start(&start_payload(600, 10)).unwrap();
        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        let series = report["utilSeries"].as_array().expect("series must persist");
        let samples = report["utilSamples"].as_array().expect("samples must persist");
        // One entry per sample, in order, so the series can be indexed against
        // the run's own cadence.
        assert_eq!(series.len(), samples.len());
        assert_eq!(series.len(), report["sampleCount"].as_f64().unwrap() as usize);
        assert_eq!(series[0], json!(93.2));
        // The raw interval and per-node tick deltas are what make 93.2 auditable.
        assert_eq!(samples[0]["wallMs"], json!(600.0));
        assert_eq!(samples[0]["nodes"][0], json!([0.0, 5_592_000.0, 93.2]));
        assert_eq!(samples[0]["nodes"][1], json!([7.0, 81_600.0, 1.36]));
        // A sample without a reading is a null slot, never a fabricated zero.
        assert!(samples[0]["atMs"].is_number());
    }

    #[test]
    fn the_persisted_report_carries_metric_aggregates_and_engine_peaks() {
        let h = harness_with_engine_detail(Some(target("gpu-a")), |_| good_sample(), json!({}),
            Some(json!({"started":true,"adapterLuid":"0:1","artifactChecks":4})),
            json!({"available":true,"checked":true,"errorCount":0,"error":null}), None,
            json!({"engines":[{"name":"3d","utilPct":99.0},{"name":"copy","utilPct":97.0}],
                "nodes":[{"node":0,"utilPct":83.0},{"node":7,"utilPct":6.0}]}), None);
        h.runtime.start(&start_payload(600, 2)).unwrap();
        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        // The 2 s request clamps to the 10 s minimum duration, so the run samples
        // t=0..9600 ms every 600 ms: 17 samples.
        assert_eq!(report["sampleCount"], json!(17.0));
        assert_eq!(report["effectiveCadenceMs"], json!(600));
        assert_eq!(report["enginePeaks"]["3d"], json!(99.0));
        assert_eq!(report["enginePeaks"]["copy"], json!(97.0));
        assert_eq!(report["nodePeaks"]["0"], json!(83.0));
        assert_eq!(report["nodePeaks"]["7"], json!(6.0));
        let stats = &report["metricStats"];
        assert_eq!(stats["powerW"]["count"], json!(17.0));
        assert_eq!(stats["powerW"]["mean"], json!(150.0));
        assert_eq!(stats["currentTempC"]["max"], json!(60.0));
        assert_eq!(stats["gpuUtilPct"]["min"], json!(95.0));
        // VRAM temperature is aggregated in the same shape as the core
        // temperature, so offline review can see VRAM thermals from the report.
        assert_eq!(stats["vramTempC"]["count"], json!(17.0));
        assert_eq!(stats["vramTempC"]["min"], json!(65.0));
        assert_eq!(stats["vramTempC"]["mean"], json!(65.0));
        assert_eq!(stats["vramTempC"]["max"], json!(65.0));
        // Existing fields keep their names and meaning.
        assert_eq!(report["outcome"], json!("passed"));
        assert_eq!(report["workloadEvidence"], json!(true));
    }

    #[test]
    fn cancellation_and_append_failures_are_reported_without_losing_cleanup_order() {
        let h = harness(Some(target("gpu-a")), |_| good_sample(), json!({}),
            Some(json!({"started":true})), json!({"available":true,"checked":true,"errorCount":0}),
            Some("disk full".into()));
        h.runtime.start(&start_payload(500, 30)).unwrap();
        h.log.lock().unwrap().clear();
        let report = h.runtime.cancel(None);
        assert_eq!(report["outcome"], json!("cancelled"));
        assert_eq!(*h.log.lock().unwrap(), vec!["whea.stop", "workload.stop", "append", "publish"]);
        let published = h.statuses.lock().unwrap().last().cloned().unwrap();
        assert_eq!(published["reason"], json!("cancelled by user; report persistence failed: disk full"));
        assert!(h.runtime.status(None).is_none());
        h.spawner.run_all();
    }

    #[test]
    fn native_report_sink_appends_to_the_stability_store() {
        struct Clock;
        impl StabilityClock for Clock {
            fn now_ms(&self) -> f64 { 1_800_000_000_000.0 }
            fn now_iso(&self) -> &str { "2027-01-15T08:00:00.000Z" }
        }
        let root = std::env::temp_dir().join(format!("arc-stability-sink-{:032x}", rand::random::<u128>()));
        std::fs::create_dir(&root).unwrap();
        let sink = NativeReportSink::new(root.clone()).unwrap();
        sink.append(&json!({"runId":"run-1","deviceKey":"gpu-a","outcome":"passed","sampleCount":3})).unwrap();
        let store = StabilityStore::new(root.clone(), &Value::Null).unwrap();
        assert_eq!(store.list(&Clock).unwrap()[0]["runId"], json!("run-1"));
        assert_eq!(store.list(&Clock).unwrap()[0]["sampleCount"], json!(3.0));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn exactly_one_device_matches_a_durable_key() {
        let devices = vec![target("gpu-a"), target("gpu-b")];
        assert_eq!(match_device_by_key(&devices, "gpu-a").unwrap()["name"], json!("Intel Arc B580"));
        let alias = json!({"deviceKey":"pnp:test","deviceKeys":["pnp:test","pci:test"]});
        assert_eq!(match_device_by_key(&[alias.clone()], "pci:test").unwrap()["deviceKey"], json!("pnp:test"));
        assert!(match_device_by_key(&[alias.clone(), alias], "pci:test").is_none());
        assert!(match_device_by_key(&devices, "gpu-missing").is_none());
    }

    fn b580_pnp() -> &'static str {
        "PCI\\VEN_8086&DEV_E20B&SUBSYS_10201849&REV_00"
    }

    #[test]
    fn a_pci_key_resolves_to_a_row_stored_under_pnp() {
        let pnp = b580_pnp();
        let row = json!({
            "id":1,"name":"Intel Arc B580",
            "deviceKey":format!("pnp:{pnp}"),
            "deviceKeys":[format!("pnp:{pnp}")],
            "pciVendorId":"0x8086","pciDeviceId":"0xe20b",
            "bdf":{"bus":3,"device":0,"function":0},
        });
        let resolved = match_device_by_key(&[row], "pci:0x8086:0xe20b@3:0.0")
            .expect("the pci form must resolve the pnp row");
        assert_eq!(resolved["deviceKey"], json!(format!("pnp:{pnp}")));
        // The canonical Windows BDF spelling resolves through the same identity.
        assert_eq!(match_device_by_key(&[resolved], "pci:0x00008086:0x0000e20b@0000:03:00.0")
            .unwrap()["deviceKey"], json!(format!("pnp:{pnp}")));
    }

    #[test]
    fn a_pnp_key_resolves_to_a_row_stored_under_pci() {
        let pnp = b580_pnp();
        let row = json!({
            "id":1,"name":"Intel Arc B580",
            "deviceKey":"pci:0x00008086:0x0000e20b@3:0.0",
            "pciVendorId":"0x8086","pciDeviceId":"0xe20b",
            "bdf":{"bus":3,"device":0,"function":0},
            "luid":"0x00000000:0x00000001",
        });
        let resolved = match_device_by_key(&[row], &format!("pnp:{pnp}"))
            .expect("the pnp form must resolve the pci row");
        assert_eq!(resolved["deviceKey"], json!("pci:0x00008086:0x0000e20b@3:0.0"));
    }

    #[test]
    fn an_unknown_device_key_still_fails_to_resolve() {
        let row = json!({
            "deviceKey":"pci:0x00008086:0x0000e20b@3:0.0",
            "pciVendorId":"0x8086","pciDeviceId":"0xe20b",
            "bdf":{"bus":3,"device":0,"function":0},
        });
        assert!(match_device_by_key(&[row], "pci:0x8086:0x56a0@4:0.0").is_none());
    }

    #[test]
    fn two_candidate_adapters_fail_closed_for_an_ambiguous_identity() {
        let pnp = b580_pnp();
        let first = json!({
            "deviceKey":"pci:0x00008086:0x0000e20b@3:0.0",
            "pciVendorId":"0x8086","pciDeviceId":"0xe20b",
            "bdf":{"bus":3,"device":0,"function":0},
        });
        let second = json!({
            "deviceKey":"pci:0x00008086:0x0000e20b@4:0.0",
            "pciVendorId":"0x8086","pciDeviceId":"0xe20b",
            "bdf":{"bus":4,"device":0,"function":0},
        });
        // A pnp key carries no BDF, so two same-model adapters are ambiguous:
        // the resolver must not guess one of them.
        assert!(match_device_by_key(&[first, second], &format!("pnp:{pnp}")).is_none());
    }

    struct CountingSleeper { slept: Mutex<Vec<Duration>> }
    impl Default for CountingSleeper {
        fn default() -> Self { Self { slept: Mutex::new(Vec::new()) } }
    }
    impl RunSleeper for CountingSleeper {
        fn sleep(&self, duration: Duration) { self.slept.lock().unwrap().push(duration); }
    }

    #[test]
    fn the_enrichment_wait_is_bounded_when_no_row_appears() {
        let sleeper = CountingSleeper::default();
        let calls = AtomicUsize::new(0);
        let resolver = |_: &str| -> Option<Value> {
            calls.fetch_add(1, Ordering::SeqCst);
            None
        };
        assert!(resolve_with_bounded_wait(&resolver, "pci:0x8086:0xe20b@3:0.0", &sleeper).is_none());
        assert_eq!(calls.load(Ordering::SeqCst), DEVICE_KEY_ENRICHMENT_ATTEMPTS);
        assert_eq!(sleeper.slept.lock().unwrap().len(), DEVICE_KEY_ENRICHMENT_ATTEMPTS - 1);
        assert!(sleeper.slept.lock().unwrap().iter()
            .all(|duration| *duration == Duration::from_millis(DEVICE_KEY_ENRICHMENT_POLL_MS)));
    }

    #[test]
    fn the_bounded_wait_recovers_the_adapter_once_enrichment_lands() {
        let pnp = b580_pnp();
        let row = json!({
            "deviceKey":format!("pnp:{pnp}"),
            "deviceKeys":[format!("pnp:{pnp}")],
            "pciVendorId":"0x8086","pciDeviceId":"0xe20b",
            "bdf":{"bus":3,"device":0,"function":0},
        });
        let sleeper = CountingSleeper::default();
        let calls = AtomicUsize::new(0);
        let resolver = move |key: &str| -> Option<Value> {
            let attempt = calls.fetch_add(1, Ordering::SeqCst);
            if attempt < 2 { None } else { match_device_by_key(&[row.clone()], key) }
        };
        let resolved = resolve_with_bounded_wait(&resolver, "pci:0x8086:0xe20b@3:0.0", &sleeper)
            .expect("the enriched row must be found inside the wait window");
        assert_eq!(resolved["deviceKey"], json!(format!("pnp:{pnp}")));
        assert_eq!(sleeper.slept.lock().unwrap().len(), 2);
    }

    // ---- Revert-on-abort (B1) ------------------------------------------------

    fn fake_tdr(verdict: TdrVerdict) -> Arc<FakeTdrSource> {
        Arc::new(FakeTdrSource { verdict: Mutex::new(verdict), reads: AtomicUsize::new(0),
            invalidates: AtomicUsize::new(0), writes: AtomicUsize::new(0) })
    }

    fn verdict(state: TdrState, code: Option<&'static str>, reboot_pending: bool) -> TdrVerdict {
        let values = TdrValues { level: Some(3), delay_sec: Some(60), ddi_delay_sec: Some(60) };
        TdrVerdict { state, code, reboot_pending, effective: Some(values), observed: Some(values),
            reasons: vec!["fixture".into()], detail: "fixture".into() }
    }

    fn harness_with_tdr_source(verdict_value: TdrVerdict, tuning: Option<Arc<FakeTuningSafety>>)
        -> (Harness, Arc<FakeTdrSource>) {
        let source = fake_tdr(verdict_value);
        let log = Arc::new(Mutex::new(Vec::new()));
        let workload = FakeWorkload::new(log.clone(), stressing_workload_result());
        let h = harness_build(static_resolver(Some(target("gpu-a"))), |_| good_sample(), json!({}),
            Some(workload), log, json!({"available":true,"checked":true,"errorCount":0,"error":null}),
            None, Value::Null, None, Some(Box::new(source.clone())), tuning);
        (h, source)
    }

    /// The plan's own unique-bytes rate for the fake reference allocation. The
    /// load gate compares a window to this, so a fake window has to publish it
    /// exactly as the real workload does.
    fn plan_unique_bytes_per_sec() -> f64 {
        crate::backend::stability_workload::TickWork::plan(283)
            .plan_unique_bytes_per_sec(283)
    }

    /// A fake workload status that clears the host load gate: ~6 completed
    /// readbacks per second over the harness window, several hundred GB/s of
    /// unique traffic against the plan, and a submission ring above its floor.
    /// A validation run must publish all of it, or the gate (correctly) refuses
    /// to promote the window.
    fn stressing_workload_result() -> Value {
        json!({"started":true,"artifactChecks":240,"workloadFramesInFlight":3,
            "workloadUniqueBytesPerSec":262_000_000_000u64,
            "workloadPlanUniqueBytesPerSec":plan_unique_bytes_per_sec()})
    }

    fn finish_active(h: &Harness, outcome: &'static str, reason: &str) -> Value {
        let run = h.runtime.inner.active.lock().unwrap().as_ref().unwrap().clone();
        h.runtime.inner.finish(&run, outcome, Some(reason.into()))
    }

    /// The harness variant the load-gate tests need: a validation-capable host
    /// whose fake workload publishes whatever load evidence the case is about.
    fn harness_with_validation_workload(result: Value, tuning: Option<Arc<FakeTuningSafety>>) -> Harness {
        let log = Arc::new(Mutex::new(Vec::new()));
        let workload = FakeWorkload::new(log.clone(), result);
        harness_build(static_resolver(Some(target("gpu-a"))), |_| good_sample(), json!({}),
            Some(workload), log, json!({"available":true,"checked":true,"errorCount":0,"error":null}),
            None, Value::Null, None,
            Some(Box::new(fake_tdr(verdict(TdrState::Safe, None, false)))), tuning)
    }

    /// AC5/H6/H7: the host load gate, in `finish`, over the same fake seam the
    /// renderer gate is tested on. Each case publishes a window that would
    /// classify as "passed" with only the other two floors cleared, and must
    /// abort `not-stressing` WITHOUT recording an LKG or completing the lease.
    #[test]
    fn a_validation_window_that_did_not_stress_the_card_cannot_pass_or_record_lkg() {
        let plan = plan_unique_bytes_per_sec();
        let cases = [
            ("checksPerSec", json!({"started":true,"artifactChecks":10,
                "workloadFramesInFlight":3,"workloadUniqueBytesPerSec":262_000_000_000u64,
                "workloadPlanUniqueBytesPerSec":plan})),
            // The byte floor is a RATIO of the plan, not an absolute number: a
            // window delivering a third of what it planned is not a load even
            // though it is far above the old absolute 50 GB/s floor.
            ("workloadUniqueBytesPerSec", json!({"started":true,"artifactChecks":240,
                "workloadFramesInFlight":3,
                "workloadUniqueBytesPerSec":112_000_000_000u64,
                "workloadPlanUniqueBytesPerSec":plan * 4.0})),
            ("workloadFramesInFlight", json!({"started":true,"artifactChecks":240,
                "workloadFramesInFlight":1,"workloadUniqueBytesPerSec":262_000_000_000u64,
                "workloadPlanUniqueBytesPerSec":plan})),
            // The exact regression: interval 1 + a blocking readback left ~0.05
            // checks/s, ~20 GB/s of unique traffic and a drained ring, and the
            // run still recorded an LKG and cleared the lease.
            ("interval-1-stall", json!({"started":true,"artifactChecks":2,"workloadFramesInFlight":1,
                "workloadUniqueBytesPerSec":20_000_000_000u64,"workloadProbeInterval":1,
                "workloadProbeWaitMsMax":2_100u64,
                "workloadPlanUniqueBytesPerSec":plan})),
            // A status that never publishes a plan cannot meet one: the ratio
            // floor fails closed instead of reading as "no plan, no problem".
            ("workloadUniqueBytesPerSec", json!({"started":true,"artifactChecks":240,
                "workloadFramesInFlight":3,"workloadUniqueBytesPerSec":262_000_000_000u64})),
        ];
        for (name, result) in cases {
            let tuning = FakeTuningSafety::new();
            tuning.hold_manual_lease("gpu-a");
            let h = harness_with_validation_workload(result, Some(tuning.clone()));
            let run_id = h.runtime.start(&abort_payload("none", true)).unwrap()["runId"]
                .as_str().unwrap().to_owned();
            h.spawner.run_all();
            let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
            assert_eq!(report["outcome"], json!("aborted"), "{name}");
            assert_eq!(report["reason"], json!("not-stressing"), "{name}");
            assert_eq!(report["abortReason"], json!("not-stressing"), "{name}");
            // The live status names WHICH floor failed; the persisted report
            // keeps the reason and the measurements it already carries
            // (`probeCoverage`, `workloadUniqueBytesPerSec`, frames).
            let status = h.runtime.status(Some(&run_id)).unwrap();
            assert_eq!(status["abortDetails"]["kind"], json!("not-stressing"), "{name}");
            assert!(status["abortDetails"]["failedFloor"].is_string(), "{name}: {status}");
            assert_eq!(status["abortDetails"]["required"]["checksPerSec"], json!(4.0), "{name}");
            assert_eq!(status["abortDetails"]["required"]["workloadUniqueBytesRatioToPlan"],
                json!(0.60), "{name}");
            assert_eq!(status["abortDetails"]["required"]["workloadFramesInFlight"], json!(2.0), "{name}");
            assert_eq!(status["abortDetails"]["required"]["meanPowerFraction"], json!(0.35), "{name}");
            assert_eq!(status["abortDetails"]["required"]["meanUtilPct"], json!(60.0), "{name}");
            // Promotion holes closed: no LKG tuple, no lease completion, and the
            // lease is still held for the shutdown/boot owner.
            assert!(tuning.recorded().is_empty(), "{name}: {:?}", tuning.calls());
            assert_eq!(tuning.validation_clears(), 0, "{name}");
            assert!(tuning.calls().iter().all(|call| *call != "record_lkg"), "{name}");
            assert!(tuning.lease_pending(), "{name}: an unvalidated lease stays");
            h.runtime.shutdown();
            h.spawner.run_all();
        }
    }

    #[test]
    fn swept_validation_promotes_regardless_of_coverage() {
        for (samples, expected) in [
            (vec![("H", 2200), ("M", 1600), ("H", 2200), ("M", 1600), ("H", 2200), ("M", 1600), ("H", 2200), ("M", 1600)], Some("levels-too-few")),
            (vec![("H", 2200), ("M", 2100), ("L", 1900), ("H", 2200), ("M", 2100), ("L", 1900), ("H", 2200), ("M", 2100)], Some("spread-too-small")),
            (vec![("H", 2400), ("M", 2100), ("L", 1800), ("H", 2400), ("M", 2100), ("L", 1800), ("H", 2400)], Some("too-few-samples")),
            (vec![("H", 2400), ("M", 2100), ("L", 1800), ("H", 2400), ("M", 2100), ("L", 1800), ("H", 2400), ("M", 2100)], None),
        ] {
            let tuning = FakeTuningSafety::new();
            tuning.hold_manual_lease("gpu-a");
            let log = Arc::new(Mutex::new(Vec::new()));
            let workload = FakeWorkload::new(log.clone(), stressing_workload_result());
            let clock = Arc::new(AtomicU64::new(2400));
            let sample_clock = clock.clone();
            let h = harness_build(static_resolver(Some(target("gpu-a"))), move |_| {
                let mut sample = good_sample();
                sample["sample"]["gpuClockMhz"] = json!(sample_clock.load(Ordering::SeqCst));
                sample["sample"]["gpuVoltageV"] = json!(0.95);
                sample["sample"]["throttle"] = json!({"power":true});
                sample
            }, json!({}), Some(workload.clone()), log,
                json!({"available":true,"checked":true,"errorCount":0,"error":null}),
                None, Value::Null, None,
                Some(Box::new(fake_tdr(verdict(TdrState::Safe, None, false)))), Some(tuning.clone()));
            let mut payload = abort_payload("none", true);
            payload["loadProfile"] = json!("curve-sweep");
            let started = h.runtime.start(&payload).unwrap();
            assert_eq!(started["loadProfile"], "curve-sweep");
            let start_target = workload.start_target.lock().unwrap().clone().unwrap();
            assert_eq!(start_target["workloadProfile"], "curve-sweep");
            assert_eq!(start_target["durationSec"], 30);
            let run = h.runtime.inner.active.lock().unwrap().as_ref().unwrap().clone();
            let sample_count = samples.len();
            for (level, mhz) in samples {
                workload.status.lock().unwrap()["workloadLevel"] = json!(level);
                clock.store(mhz, Ordering::SeqCst);
                assert!(matches!(h.runtime.inner.tick_body(&run), TickOutcome::Continue));
            }
            let status = h.runtime.status(None).unwrap();
            assert_eq!(status["metrics"]["gpuVoltageV"], json!(0.95));
            assert_eq!(status["metrics"]["throttle"]["power"], true);
            assert_eq!(status["curveCoverage"]["reason"], json!(expected));
            assert_eq!(status["curveCoverage"]["clockLevels"], if expected == Some("levels-too-few") { 2 } else { 3 });
            assert_eq!(status["curveSamples"].as_array().unwrap().len(), sample_count);
            let report = h.runtime.inner.finish(&run, "completed", None);
            assert_eq!(report["curveCoverage"]["covered"], expected.is_none());
            assert_eq!(report["curveCoverage"]["reason"], json!(expected));
            assert_eq!(report["metrics"]["gpuVoltageV"], json!(0.95));
            assert_eq!(report["metrics"]["throttle"]["power"], true);
            assert_eq!(report["outcome"], "passed");
            assert_eq!(tuning.recorded().len(), 1);
            assert_eq!(tuning.validation_clears(), 1);
        }
    }

    #[test]
    fn autonomous_run_threads_profile_and_seed_and_aggregates_segment_evidence() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let workload = FakeWorkload::new(log.clone(), stressing_workload_result());
        let h = harness_build(static_resolver(Some(target("gpu-a"))), move |_| {
            let mut sample = good_sample();
            sample["sample"]["gpuVoltageV"] = json!(0.95);
            sample["sample"]["throttle"] = json!({"power":true});
            sample["sample"]["throttleReasonsRaw"] = json!(8);
            sample
        }, json!({}), Some(workload.clone()), log,
            json!({"available":true,"checked":true,"errorCount":0,"error":null}),
            None, Value::Null, None, None, None);
        let mut payload = start_payload(500, 30);
        payload["loadProfile"] = json!("autonomous");
        payload["scheduleSeed"] = json!(7);
        let started = h.runtime.start(&payload).unwrap();
        assert_eq!(started["loadProfile"], "autonomous");
        assert_eq!(started["scheduleSeed"], json!(7));
        let start_target = workload.start_target.lock().unwrap().clone().unwrap();
        assert_eq!(start_target["workloadProfile"], "autonomous");
        assert_eq!(start_target["scheduleSeed"], json!(7));
        {
            let mut status = workload.status.lock().unwrap();
            status["currentMode"] = json!("load");
            status["segmentIndex"] = json!(0);
            status["segmentElapsedMs"] = json!(1200);
            status["artifactChecks"] = json!(10);
        }
        let run = h.runtime.inner.active.lock().unwrap().as_ref().unwrap().clone();
        assert!(matches!(h.runtime.inner.tick_body(&run), TickOutcome::Continue));
        {
            let mut status = workload.status.lock().unwrap();
            status["artifactChecks"] = json!(14);
            status["segmentElapsedMs"] = json!(2400);
        }
        assert!(matches!(h.runtime.inner.tick_body(&run), TickOutcome::Continue));
        let live = h.runtime.status(None).unwrap();
        assert_eq!(live["mode"], "load");
        assert_eq!(live["segmentIndex"], json!(0));
        assert_eq!(live["segmentElapsedMs"], json!(2400));
        assert_eq!(live["scheduleSeed"], json!(7));
        assert_eq!(live["metrics"]["currentMode"], "load");
        assert!(live["metrics"]["segmentElapsedMs"].as_f64().is_some_and(|v| v >= 0.0));
        let report = h.runtime.inner.finish(&run, "completed", None);
        assert_eq!(report["loadProfile"], "autonomous");
        assert_eq!(report["scheduleSeed"], json!(7));
        assert_eq!(report["segmentEvidence"].as_array().unwrap().len(), 1);
        let segment = &report["segmentEvidence"][0];
        assert_eq!(segment["mode"], "load");
        assert_eq!(segment["segmentIndex"], json!(0));
        assert_eq!(segment["meanPowerW"], json!(150.0));
        assert_eq!(segment["maxUtilPct"], json!(95.0));
        assert_eq!(segment["voltageMinV"], json!(0.95));
        assert_eq!(segment["voltageMaxV"], json!(0.95));
        assert_eq!(segment["throttleReasonsRaw"], json!(8));
        assert_eq!(segment["throttleSeen"], json!(true));
        assert_eq!(segment["artifactChecks"], json!(4));
        assert_eq!(segment["uniqueBytesPerSec"], Value::Null);
        assert_eq!(segment["verdict"], "pass");
        assert_eq!(report["outcome"], "passed");
    }

    #[test]
    fn autonomous_idle_segment_is_inconclusive_and_never_passes() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let workload = FakeWorkload::new(log.clone(), stressing_workload_result());
        let h = harness_build(static_resolver(Some(target("gpu-a"))), |_| good_sample(),
            json!({}), Some(workload.clone()), log,
            json!({"available":true,"checked":true,"errorCount":0,"error":null}),
            None, Value::Null, None, None, None);
        let mut payload = start_payload(500, 30);
        payload["loadProfile"] = json!("autonomous");
        h.runtime.start(&payload).unwrap();
        {
            let mut status = workload.status.lock().unwrap();
            status["currentMode"] = json!("idle");
            status["segmentIndex"] = json!(0);
            status["artifactChecks"] = json!(3);
        }
        let run = h.runtime.inner.active.lock().unwrap().as_ref().unwrap().clone();
        assert!(matches!(h.runtime.inner.tick_body(&run), TickOutcome::Continue),
            "an idle tick with advancing submits is not a stall");
        let report = h.runtime.inner.finish(&run, "completed", None);
        assert_eq!(report["scheduleSeed"], json!(1));
        let segment = &report["segmentEvidence"][0];
        assert_eq!(segment["verdict"], "inconclusive");
        assert_eq!(segment["failingGate"], "not-measured");
        assert_eq!(segment["artifactChecks"], json!(0));
        assert_eq!(report["outcome"], "warning");
    }

    #[test]
    fn copy_engine_segment_passes_on_peak_util_and_copies() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let workload = FakeWorkload::new(log.clone(), stressing_workload_result());
        let engine_detail = json!({"engines":[{"name":"3d","utilPct":10},{"name":"copy","utilPct":80}],"nodes":[]});
        let h = harness_build(static_resolver(Some(target("gpu-a"))), |_| good_sample(),
            json!({}), Some(workload.clone()), log,
            json!({"available":true,"checked":true,"errorCount":0,"error":null}),
            None, engine_detail, None, None, None);
        let mut payload = start_payload(500, 30);
        payload["loadProfile"] = json!("autonomous");
        h.runtime.start(&payload).unwrap();
        {
            let mut status = workload.status.lock().unwrap();
            status["currentMode"] = json!("copy-engine");
            status["segmentIndex"] = json!(0);
            status["artifactChecks"] = json!(5);
            status["segmentCopies"] = json!(42);
        }
        let run = h.runtime.inner.active.lock().unwrap().as_ref().unwrap().clone();
        assert!(matches!(h.runtime.inner.tick_body(&run), TickOutcome::Continue));
        assert!(matches!(h.runtime.inner.tick_body(&run), TickOutcome::Continue));
        let report = h.runtime.inner.finish(&run, "completed", None);
        let segment = &report["segmentEvidence"][0];
        assert_eq!(segment["mode"], "copy-engine");
        assert_eq!(segment["copyEnginePeakUtilPct"], json!(80.0));
        assert_eq!(segment["copyEngineSamples"], json!(2), "one sampler reading folded per tick");
        assert_eq!(segment["segmentCopies"], json!(42));
        assert_eq!(segment["verdict"], "pass", "copy is judged by copy-engine util + copies, not artifact checks: {segment}");
        assert_eq!(segment["failingGate"], Value::Null);
        assert_eq!(report["outcome"], "passed");
    }

    #[test]
    fn copy_engine_segment_is_inconclusive_without_peak_util_or_copies() {
        for (label, engine_detail, copies) in [
            ("peak below threshold", json!({"engines":[{"name":"copy","utilPct":20}],"nodes":[]}), json!(42)),
            ("no copies issued", json!({"engines":[{"name":"copy","utilPct":80}],"nodes":[]}), json!(0)),
            ("no engine data", Value::Null, json!(42)),
        ] {
            let log = Arc::new(Mutex::new(Vec::new()));
            let workload = FakeWorkload::new(log.clone(), stressing_workload_result());
            let h = harness_build(static_resolver(Some(target("gpu-a"))), |_| good_sample(),
                json!({}), Some(workload.clone()), log,
                json!({"available":true,"checked":true,"errorCount":0,"error":null}),
                None, engine_detail, None, None, None);
            let mut payload = start_payload(500, 30);
            payload["loadProfile"] = json!("autonomous");
            h.runtime.start(&payload).unwrap();
            {
                let mut status = workload.status.lock().unwrap();
                status["currentMode"] = json!("copy-engine");
                status["segmentIndex"] = json!(0);
                status["artifactChecks"] = json!(5);
                status["segmentCopies"] = copies;
            }
            let run = h.runtime.inner.active.lock().unwrap().as_ref().unwrap().clone();
            assert!(matches!(h.runtime.inner.tick_body(&run), TickOutcome::Continue), "{label}");
            let report = h.runtime.inner.finish(&run, "completed", None);
            let segment = &report["segmentEvidence"][0];
            assert_eq!(segment["verdict"], "inconclusive", "{label}: {segment}");
            assert_eq!(segment["failingGate"], "copy-evidence", "{label}");
            assert_eq!(report["outcome"], "warning", "{label}: an inconclusive copy segment can never pass");
        }
    }

    #[test]
    fn copy_engine_segment_diagnostics_distinguish_not_observed_from_zero() {
        for (label, engine_detail, copies, expected_peak, expected_samples, expected_copies) in [
            ("absent copy family",
                json!({"engines":[{"name":"3d","utilPct":80}],"nodes":[]}),
                42u64, None::<f64>, 0u64, 42u64),
            ("observed zero",
                json!({"engines":[{"name":"copy","utilPct":0}],"nodes":[]}),
                42, Some(0.0), 1, 42),
            ("out of range high",
                json!({"engines":[{"name":"copy","utilPct":101}],"nodes":[]}),
                42, None, 0, 42),
            ("out of range negative",
                json!({"engines":[{"name":"copy","utilPct":-1}],"nodes":[]}),
                42, None, 0, 42),
        ] {
            let log = Arc::new(Mutex::new(Vec::new()));
            let workload = FakeWorkload::new(log.clone(), stressing_workload_result());
            let h = harness_build(static_resolver(Some(target("gpu-a"))), |_| good_sample(),
                json!({}), Some(workload.clone()), log,
                json!({"available":true,"checked":true,"errorCount":0,"error":null}),
                None, engine_detail, None, None, None);
            let mut payload = start_payload(500, 30);
            payload["loadProfile"] = json!("autonomous");
            h.runtime.start(&payload).unwrap();
            {
                let mut status = workload.status.lock().unwrap();
                status["currentMode"] = json!("copy-engine");
                status["segmentIndex"] = json!(0);
                status["artifactChecks"] = json!(5);
                status["segmentCopies"] = json!(copies);
            }
            let run = h.runtime.inner.active.lock().unwrap().as_ref().unwrap().clone();
            assert!(matches!(h.runtime.inner.tick_body(&run), TickOutcome::Continue), "{label}");
            let report = h.runtime.inner.finish(&run, "completed", None);
            let segment = &report["segmentEvidence"][0];
            assert_eq!(segment["copyEnginePeakUtilPct"],
                expected_peak.map_or(Value::Null, |value| json!(value)), "{label}");
            assert_eq!(segment["copyEngineSamples"], json!(expected_samples), "{label}");
            assert_eq!(segment["segmentCopies"], json!(expected_copies), "{label}");
            assert_eq!(segment["verdict"], "inconclusive", "{label}: {segment}");
            assert_eq!(segment["failingGate"], "copy-evidence", "{label}");
            assert_eq!(report["outcome"], "warning", "{label}");
        }
    }

    #[test]
    fn copy_engine_segment_folds_segment_copies_as_within_segment_maximum() {
        for (label, second_copies, expected_copies) in [
            ("a transient zero never overwrites observed copies", 0u64, 42u64),
            ("a larger later count is kept", 64u64, 64u64),
        ] {
            let log = Arc::new(Mutex::new(Vec::new()));
            let workload = FakeWorkload::new(log.clone(), stressing_workload_result());
            let engine_detail = json!({"engines":[{"name":"copy","utilPct":80}],"nodes":[]});
            let h = harness_build(static_resolver(Some(target("gpu-a"))), |_| good_sample(),
                json!({}), Some(workload.clone()), log,
                json!({"available":true,"checked":true,"errorCount":0,"error":null}),
                None, engine_detail, None, None, None);
            let mut payload = start_payload(500, 30);
            payload["loadProfile"] = json!("autonomous");
            h.runtime.start(&payload).unwrap();
            {
                let mut status = workload.status.lock().unwrap();
                status["currentMode"] = json!("copy-engine");
                status["segmentIndex"] = json!(0);
                status["artifactChecks"] = json!(5);
                status["segmentCopies"] = json!(42);
            }
            let run = h.runtime.inner.active.lock().unwrap().as_ref().unwrap().clone();
            assert!(matches!(h.runtime.inner.tick_body(&run), TickOutcome::Continue), "{label}");
            workload.status.lock().unwrap()["segmentCopies"] = json!(second_copies);
            assert!(matches!(h.runtime.inner.tick_body(&run), TickOutcome::Continue), "{label}");
            let report = h.runtime.inner.finish(&run, "completed", None);
            let segment = &report["segmentEvidence"][0];
            assert_eq!(segment["segmentCopies"], json!(expected_copies), "{label}");
            assert_eq!(segment["copyEnginePeakUtilPct"], json!(80.0), "{label}");
            assert_eq!(segment["copyEngineSamples"], json!(2), "{label}");
            assert_eq!(segment["verdict"], "pass", "{label}: {segment}");
            assert_eq!(report["outcome"], "passed", "{label}");
        }
    }

    #[test]
    fn copy_engine_segment_explicit_null_copies_stays_null_and_never_passes() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let workload = FakeWorkload::new(log.clone(), stressing_workload_result());
        let engine_detail = json!({"engines":[{"name":"copy","utilPct":80}],"nodes":[]});
        let h = harness_build(static_resolver(Some(target("gpu-a"))), |_| good_sample(),
            json!({}), Some(workload.clone()), log,
            json!({"available":true,"checked":true,"errorCount":0,"error":null}),
            None, engine_detail, None, None, None);
        let mut payload = start_payload(500, 30);
        payload["loadProfile"] = json!("autonomous");
        h.runtime.start(&payload).unwrap();
        {
            let mut status = workload.status.lock().unwrap();
            status["currentMode"] = json!("copy-engine");
            status["segmentIndex"] = json!(0);
            status["artifactChecks"] = json!(5);
            status["segmentCopies"] = Value::Null;
        }
        let run = h.runtime.inner.active.lock().unwrap().as_ref().unwrap().clone();
        assert!(matches!(h.runtime.inner.tick_body(&run), TickOutcome::Continue));
        let report = h.runtime.inner.finish(&run, "completed", None);
        let segment = &report["segmentEvidence"][0];
        assert_eq!(segment["segmentCopies"], Value::Null, "explicit null must not become 0");
        assert_eq!(segment["copyEnginePeakUtilPct"], json!(80.0));
        assert_eq!(segment["copyEngineSamples"], json!(1));
        assert_eq!(segment["verdict"], "inconclusive");
        assert_eq!(segment["failingGate"], "copy-evidence");
        assert_eq!(report["outcome"], "warning");
    }

    #[test]
    fn copy_engine_segment_fails_on_hard_abort() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let workload = FakeWorkload::new(log.clone(), stressing_workload_result());
        let engine_detail = json!({"engines":[{"name":"copy","utilPct":80}],"nodes":[]});
        let h = harness_build(static_resolver(Some(target("gpu-a"))), |_| good_sample(),
            json!({}), Some(workload.clone()), log,
            json!({"available":true,"checked":true,"errorCount":0,"error":null}),
            None, engine_detail, None, None, None);
        let mut payload = start_payload(500, 30);
        payload["loadProfile"] = json!("autonomous");
        h.runtime.start(&payload).unwrap();
        {
            let mut status = workload.status.lock().unwrap();
            status["currentMode"] = json!("copy-engine");
            status["segmentIndex"] = json!(0);
            status["artifactChecks"] = json!(5);
            status["segmentCopies"] = json!(42);
        }
        let run = h.runtime.inner.active.lock().unwrap().as_ref().unwrap().clone();
        assert!(matches!(h.runtime.inner.tick_body(&run), TickOutcome::Continue));
        workload.status.lock().unwrap()["tdrCount"] = json!(1);
        assert!(matches!(h.runtime.inner.tick_body(&run), TickOutcome::Finish("aborted", _)));
        let report = h.runtime.inner.finish(&run, "aborted", Some("tdr".into()));
        let segment = &report["segmentEvidence"][0];
        assert_eq!(segment["verdict"], "fail", "{segment}");
        assert_eq!(segment["failingGate"], "tdr");
        assert_eq!(report["outcome"], "aborted");
    }

    #[test]
    fn autonomous_subset_threads_only_for_short_autonomous_runs() {
        for (profile, duration, expected) in [
            ("autonomous", 20u64, Some(true)),
            ("autonomous", 21u64, Some(false)),
            ("autonomous", 60u64, Some(false)),
            ("soak", 20u64, None),
            ("curve-sweep", 20u64, None),
        ] {
            let h = default_harness();
            let workload = h.workload.clone().unwrap();
            let mut payload = start_payload(500, duration);
            payload["loadProfile"] = json!(profile);
            h.runtime.start(&payload).unwrap();
            let start_target = workload.start_target.lock().unwrap().clone().unwrap();
            match expected {
                Some(value) => assert_eq!(start_target["autonomousSubset"], json!(value), "{profile} {duration}s"),
                None => assert!(start_target.get("autonomousSubset").is_none(), "{profile} {duration}s must carry no subset key: {start_target}"),
            }
            if profile == "autonomous" {
                assert_eq!(start_target["workloadProfile"], "autonomous");
                assert_eq!(start_target["scheduleSeed"], json!(1));
            }
        }
    }

    #[test]
    fn passing_uncovered_validation_report_keeps_curve_evidence() {
        let tuning = FakeTuningSafety::new();
        tuning.hold_manual_lease("gpu-a");
        let log = Arc::new(Mutex::new(Vec::new()));
        let workload = FakeWorkload::new(log.clone(), stressing_workload_result());
        let h = harness_build(static_resolver(Some(target("gpu-a"))), |_| good_sample(),
            json!({}), Some(workload.clone()), log,
            json!({"available":true,"checked":true,"errorCount":0,"error":null}),
            None, Value::Null, None,
            Some(Box::new(fake_tdr(verdict(TdrState::Safe, None, false)))), Some(tuning));
        let mut payload = abort_payload("none", true);
        payload["loadProfile"] = json!("curve-sweep");
        h.runtime.start(&payload).unwrap();
        let run = h.runtime.inner.active.lock().unwrap().as_ref().unwrap().clone();
        workload.status.lock().unwrap()["workloadLevel"] = json!("H");
        assert!(matches!(h.runtime.inner.tick_body(&run), TickOutcome::Continue));
        let status = h.runtime.status(None).unwrap();
        let report = h.runtime.inner.finish(&run, "completed", None);
        assert_eq!(report["outcome"], "passed");
        assert_eq!(report["curveCoverage"]["covered"], false);
        assert_eq!(report["curveCoverage"]["reason"], "too-few-samples");
        assert_eq!(report["curveSamples"], status["curveSamples"]);
        assert_eq!(report["curveSamples"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn curve_sample_ring_is_bounded_ordered_and_lowercase() {
        let mut ring = std::collections::VecDeque::new();
        for n in 0..600 {
            record_curve_sample(&mut ring, n, [SweepLevel::H, SweepLevel::M, SweepLevel::L][n as usize % 3], n as f64);
        }
        record_curve_sample(&mut ring, 600, SweepLevel::H, f64::NAN);
        assert_eq!(ring.len(), 512);
        for (i, sample) in ring.iter().enumerate() {
            let seq = i as u64 + 88;
            assert_eq!(sample["s"], seq);
            assert_eq!(sample["l"], ["h","m","l"][seq as usize % 3]);
            assert_eq!(sample["f"], seq as f64);
        }
    }

    #[test]
    fn fallback_power_floor_and_sweep_intensity() {
        for (profile, intensity, power, fails) in [
            ("soak", 0.5, 60, true),
            ("curve-sweep", 1.0, 60, true),
            ("curve-sweep", -1.0, 60, true),
            ("curve-sweep", 0.5, 30, true),
            ("curve-sweep", 0.5, 60, false),
        ] {
            let log = Arc::new(Mutex::new(Vec::new()));
            let mut result = stressing_workload_result();
            result["workloadPlanIntensity"] = json!(intensity);
            let workload = FakeWorkload::new(log.clone(), result);
            let h = harness_build(static_resolver(Some(target("gpu-a"))), move |_| {
                let mut sample = good_sample(); sample["sample"]["powerW"] = json!(power); sample
            }, json!({}), Some(workload), log,
                json!({"available":true,"checked":true,"errorCount":0,"error":null}),
                None, Value::Null, None,
                Some(Box::new(fake_tdr(verdict(TdrState::Safe, None, false)))), None);
            let mut payload = abort_payload("none", true);
            payload["loadProfile"] = json!(profile);
            let started = h.runtime.start(&payload).unwrap();
            assert!(started["thresholdFallbacks"].as_array().unwrap().contains(&json!("powerW")));
            h.spawner.run_all();
            let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
            assert_eq!(report["reason"] == "not-stressing", fails, "{profile} {intensity} {power}: {report}");
        }
    }

    #[test]
    fn actual_workload_status_survives_runtime_and_report() {
        let producer = super::super::stability_workload::test_curve_workload_status();
        let log = Arc::new(Mutex::new(Vec::new()));
        let workload = FakeWorkload::new(log.clone(), stressing_workload_result());
        *workload.status.lock().unwrap() = producer.clone();
        let h = harness_build(static_resolver(Some(target("gpu-a"))), |_| good_sample(), json!({}),
            Some(workload), log, json!({"available":true,"checked":true,"errorCount":0,"error":null}),
            None, Value::Null, None, Some(Box::new(fake_tdr(verdict(TdrState::Safe, None, false)))), None);
        let mut payload = abort_payload("none", false); payload["loadProfile"] = json!("curve-sweep");
        h.runtime.start(&payload).unwrap();
        let run = h.runtime.inner.active.lock().unwrap().as_ref().unwrap().clone();
        for level in [SweepLevel::H, SweepLevel::M, SweepLevel::L] {
            run.state.lock().unwrap().curve_coverage.observe(level, 2000.0);
        }
        let status = h.runtime.inner.status_of(&run);
        let clock = ContractClock { ms: 0.0, iso: "fixed".into() };
        let report = normalize_stability_report(&status, &clock).unwrap().unwrap();
        assert_eq!(producer["workloadLevel"], "m");
        assert_eq!(producer["workloadLevelTicks"], json!({"h":2,"m":3,"l":4}));
        for key in ["workloadLevel", "workloadLevelTicks"] {
            assert_eq!(status[key], producer[key]);
            assert_eq!(report[key], producer[key]);
        }
        assert_eq!(status["curveCoverage"]["clockLevels"], 3);
        assert_eq!(report["curveCoverage"]["clockLevels"], 3);
    }

    #[test]
    fn scaled_intensity_changes_power_floor() {
        let mut load = ValidationLoad {
            plan_intensity_fraction: 0.79, artifact_checks: 0, checks_per_sec: 5.0,
            unique_bytes_per_sec: 100.0, plan_bytes_per_sec: 100.0, frames_in_flight: 3.0,
            mean_power_w: Some(30.0), power_limit_w: Some(100.0), mean_util_pct: Some(95.0),
        };
        assert_eq!(validation_load_gate(&load), None);
        load.plan_intensity_fraction = 1.0;
        assert_eq!(validation_load_gate(&load), Some("meanPowerW"));
    }

    #[test]
    fn validation_check_rate_boundaries_use_the_raw_rate() {
        for (checks, elapsed, expected) in [
            (98_u64, 24.51, Some("checksPerSec")),
            (99_u64, 25.0, Some("checksPerSec")),
            (149, 61.55, Some("checksPerSec")),
            (246, 61.55, None),
            (150, 100.0, None),
        ] {
            let rate = checks as f64 / elapsed;
            let load = ValidationLoad {
                plan_intensity_fraction: 1.0, artifact_checks: checks, checks_per_sec: rate,
                unique_bytes_per_sec: 100.0, plan_bytes_per_sec: 100.0, frames_in_flight: 3.0,
                mean_power_w: Some(80.0), power_limit_w: Some(100.0), mean_util_pct: Some(95.0),
            };
            assert_eq!(validation_load_gate(&load), expected, "{checks} / {elapsed}");
            let h = harness_with_validation_workload(json!({"started":true,"artifactChecks":checks}), None);
            let run_id = h.runtime.start(&abort_payload("none", false)).unwrap()["runId"].as_str().unwrap().to_owned();
            let run = h.runtime.inner.active.lock().unwrap().as_ref().unwrap().clone();
            let now = h.runtime.inner.clock.now_ms();
            run.state.lock().unwrap().started_ms = now - elapsed * 1000.0;
            let report = finish_active(&h, "aborted", "test");
            let coverage = &report["probeCoverage"];
            assert!((coverage["elapsedSecRaw"].as_f64().unwrap() - elapsed).abs() < 1e-12, "{coverage}");
            assert!((coverage["checksPerSecRaw"].as_f64().unwrap() - rate).abs() < 1e-12, "{coverage}");
            assert_eq!(h.runtime.status(Some(&run_id)).unwrap()["probeCoverage"], *coverage);
            if checks == 99 { assert_eq!(coverage["checksPerSec"], json!(4.0)); }
        }
    }

    #[test]
    fn soak_publishes_non_applicable_coverage() {
        let h = harness_with_validation_workload(stressing_workload_result(), None);
        let status = h.runtime.start(&abort_payload("none", false)).unwrap();
        assert_eq!(status["workloadProfile"], "soak");
        assert_eq!(status["curveCoverage"]["applicable"], false);
        assert_eq!(status["curveCoverage"]["reason"], "not-swept");
        assert_eq!(status["curveCoverage"]["intensity"], 1.0);
        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["workloadProfile"], "soak");
        assert_eq!(report["curveCoverage"]["reason"], "not-swept");
    }

    /// D7: the measured-load floor. A window can clear the check rate, the ring
    /// depth and the plan ratio and still be padding: the card drew ~52 W on a
    /// ~217 W limit at ~42 % utilization while delivering ~112 GB/s. That window
    /// used to be promoted - an LKG recorded and the lease completed - while the
    /// GPU idled. It is `not-stressing` now, and retryable: nothing was recorded
    /// and nothing was cleared.
    #[test]
    fn an_idle_power_window_above_the_byte_floor_is_not_stressing() {
        let tuning = FakeTuningSafety::new();
        tuning.hold_manual_lease("gpu-a");
        let log = Arc::new(Mutex::new(Vec::new()));
        let workload = FakeWorkload::new(log.clone(), json!({
            "started":true,"artifactChecks":240,"workloadFramesInFlight":3,
            "workloadUniqueBytesPerSec":112_000_000_000u64,
            // The plan is 1.25x the delivered rate and not a 112 GB/s absolute
            // floor, so the byte ratio clears and the measured load decides.
            "workloadPlanUniqueBytesPerSec":plan_unique_bytes_per_sec() * 1.25,
        }));
        let idle = |_: &Value| json!({
            "sample":{"gpuClockMhz":2400,"memClockMhz":9500,"gpuUtilPct":42,"tempC":60,
                "powerW":52,"fanRpm":[1800],"vramTempC":65,"gpuMemUsedBytes":1234},
            "fpsSample":{"fps":60},"foregroundProcess":{"pid":42},
        });
        let h = harness_build(static_resolver(Some(target("gpu-a"))), idle,
            json!({"stabilityThresholdInputs":{
                "power":{"thresholdWatts":217.0,"source":"device-limit"}}}),
            Some(workload), log,
            json!({"available":true,"checked":true,"errorCount":0,"error":null}), None, Value::Null,
            None, Some(Box::new(fake_tdr(verdict(TdrState::Safe, None, false)))),
            Some(tuning.clone()));
        // onAbort:'none' keeps the tuning journal out of the picture so the
        // test proves the GATE: no LKG recorded and no lease completed. (A
        // supervised run with a lease reverts on the same verdict, exactly as
        // the sibling gate test documents.)
        let run_id = h.runtime.start(&abort_payload("none", true)).unwrap()["runId"]
            .as_str().unwrap().to_owned();
        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["outcome"], json!("aborted"), "{report}");
        assert_eq!(report["reason"], json!("not-stressing"));
        assert_eq!(report["abortDetails"]["failedFloor"], json!("meanPowerW"));
        assert_eq!(report["abortDetails"]["required"]["checks"], json!(150.0));
        assert_eq!(report["thresholdLimits"]["powerW"], json!(217.0));
        let status = h.runtime.status(Some(&run_id)).unwrap();
        assert_eq!(status["abortDetails"]["failedFloor"], json!("meanPowerW"), "{status}");
        assert_eq!(status["abortDetails"]["meanPowerW"], json!(52.0));
        assert_eq!(status["abortDetails"]["powerLimitW"], json!(217.0));
        assert_eq!(status["abortDetails"]["meanUtilPct"], json!(42.0));
        // Retryable and safe: no tuple, no completion, lease still held.
        assert!(tuning.recorded().is_empty(), "{:?}", tuning.calls());
        assert_eq!(tuning.validation_clears(), 0);
        assert!(tuning.lease_pending(), "an unvalidated lease stays for the next attempt");
        h.runtime.shutdown();
        h.spawner.run_all();
    }
    /// AC1/AC7: an interval-1 window that keeps the ring loaded and probes at a
    /// bounded cost passes, and the report carries the cadence and the worst
    /// probe wait so that claim is auditable offline. The gate is exactly a set
    /// of floors, not a new verdict rule: a window above all three still passes.
    #[test]
    fn an_interval_one_window_that_keeps_the_ring_loaded_passes_with_probe_telemetry() {
        let tuning = FakeTuningSafety::new();
        tuning.hold_manual_lease("gpu-a");
        let h = harness_with_validation_workload(json!({
            "started":true,"artifactChecks":240,"workloadFramesInFlight":3,
            "workloadUniqueBytesPerSec":262_000_000_000u64,
            "workloadPlanUniqueBytesPerSec":plan_unique_bytes_per_sec(),
            "workloadProbeInterval":1,"workloadProbeWaitMsMax":180u64,
        }), Some(tuning.clone()));
        h.runtime.start(&abort_payload("reset-default", true)).unwrap();
        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["outcome"], json!("passed"), "{report}");
        // Telemetry: cadence and worst wait on the report and in probeCoverage.
        assert_eq!(report["workloadProbeInterval"], json!(1.0));
        assert_eq!(report["workloadProbeWaitMsMax"], json!(180.0));
        assert_eq!(report["probeCoverage"]["probeInterval"], json!(1.0));
        assert_eq!(report["probeCoverage"]["probeWaitMsMax"], json!(180.0));
        // The bounded probe is what makes interval 1 promotable at all: the
        // readback rate is well above the 4/s floor and the wait is far below
        // the budget the old blocking map blew through every submission.
        let checks_per_sec = report["probeCoverage"]["checksPerSec"].as_f64().unwrap();
        assert!(checks_per_sec >= 4.0, "checksPerSec {checks_per_sec}");
        assert!(report["workloadProbeWaitMsMax"].as_f64().unwrap() < 5000.0);
        assert_eq!(tuning.recorded().len(), 1, "a stressing pass records the tuple");
        assert_eq!(tuning.validation_clears(), 1);
        h.runtime.shutdown();
        h.spawner.run_all();
    }

    /// The gate is scoped to promotion: the same idle numbers on a run that is
    /// not supervised evidence (the Stability Lab, `onAbort:'none'`,
    /// `validation:false`) keep their own verdict, and no tuning journal is
    /// touched either way.
    #[test]
    fn the_load_gate_only_governs_validation_promotion() {
        let tuning = FakeTuningSafety::new();
        let h = harness_with_validation_workload(json!({"started":true,"artifactChecks":10,
            "workloadFramesInFlight":0,"workloadUniqueBytesPerSec":1_000_000_000u64}),
            Some(tuning.clone()));
        h.runtime.start(&abort_payload("none", false)).unwrap();
        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["outcome"], json!("passed"), "an unsupervised run keeps its verdict");
        assert!(tuning.calls().is_empty(), "and never reaches the tuning owner");
        h.runtime.shutdown();
        h.spawner.run_all();
    }
    #[test]
    fn a_validation_start_is_refused_for_every_non_safe_tdr_policy() {
        let cases: Vec<(&str, Option<TdrVerdict>, &str)> = vec![
            ("unsafe", Some(verdict(TdrState::Unsafe, Some(CODE_UNSAFE), false)), CODE_UNSAFE),
            ("reboot", Some(verdict(TdrState::Safe, Some(CODE_REBOOT_PENDING), true)), CODE_REBOOT_PENDING),
            ("unknown", Some(verdict(TdrState::Unknown, Some(CODE_UNKNOWN), false)), CODE_UNKNOWN),
            ("absent", None, CODE_UNKNOWN),
        ];
        for (name, verdict_value, code) in cases {
            let (h, source) = match verdict_value {
                Some(value) => { let (h, source) = harness_with_tdr_source(value, None); (h, Some(source)) }
                None => (default_harness(), None),
            };
            let error = h.runtime.start(&abort_payload("reset-default", true)).unwrap_err();
            assert_eq!(error, format!("stability-run-start refused: {code}"), "{name}");
            // No run, no write, no report and no consumed active slot.
            assert!(h.runtime.status(None).is_none(), "{name}");
            assert!(h.reports.reports.lock().unwrap().is_empty(), "{name}");
            assert!(h.workload.as_ref().unwrap().starts.load(Ordering::SeqCst) == 0, "{name}");
            assert!(h.runtime.start(&abort_payload("reset-default", false)).is_ok(),
                "{name}: the same host still starts without the validation gate");
            h.runtime.shutdown();
            h.spawner.run_all();
            if let Some(source) = source {
                assert_eq!(source.reads.load(Ordering::SeqCst), 2,
                    "{name}: one assessment per start (refused + ordinary)");
                assert_eq!(source.invalidates.load(Ordering::SeqCst), 2, "{name}");
            }
        }
    }

    #[test]
    fn a_safe_validation_start_is_allowed_and_keeps_the_verdict() {
        let (h, source) = harness_with_tdr_source(verdict(TdrState::Safe, None, false), None);
        let status = h.runtime.start(&abort_payload("reset-default", true)).unwrap();
        assert_eq!(status["tdrPolicyState"], json!("safe"));
        assert_eq!(source.reads.load(Ordering::SeqCst), 1);
        assert_eq!(source.invalidates.load(Ordering::SeqCst), 1);
        h.runtime.shutdown();
        h.spawner.run_all();
    }

    #[test]
    fn an_aborted_validation_reverts_off_the_run_thread_in_order() {
        let tuning = FakeTuningSafety::new();
        let (h, _source) = harness_with_tdr_source(verdict(TdrState::Safe, None, false), Some(tuning.clone()));
        let started = h.runtime.start(&abort_payload("reset-default", true)).unwrap();
        let run_id = started["runId"].as_str().unwrap().to_owned();
        let report = finish_active(&h, "aborted", "gpu-temperature");
        assert_eq!(report["revertState"], json!("pending"));
        assert_eq!(report["revertTarget"], json!("stock"));
        assert_eq!(report["reverted"], Value::Null);
        assert_eq!(tuning.calls(), Vec::<&str>::new(), "finish never writes; the task does");
        assert!(h.spawner.tasks.lock().unwrap().len() >= 1, "the revert task is queued");
        // The window is visible to a start and to the id poller.
        assert_eq!(h.runtime.start(&abort_payload("reset-default", false)).unwrap_err(),
            "a tuning revert is still completing");
        assert_eq!(h.runtime.status(Some(&run_id)).unwrap()["revertState"], json!("pending"));

        h.spawner.run_all();
        assert_eq!(tuning.calls(),
            vec!["write_lease", "apply_revert", "verify_revert", "clear_lease"]);
        assert!(!tuning.lease_pending());
        assert_eq!(tuning.clears(), 1);
        let stored = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(stored["runId"], json!(run_id));
        assert_eq!(stored["revertState"], json!("reverted"));
        assert_eq!(stored["reverted"], json!(true));
        assert_eq!(stored["revertTarget"], json!("stock"));
        assert_eq!(h.runtime.status(Some(&run_id)).unwrap()["revertState"], json!("reverted"));
    }

    #[test]
    fn on_abort_none_never_touches_the_tuning_owner() {
        let tuning = FakeTuningSafety::new();
        let h = harness_with_tuning(tuning.clone());
        h.runtime.start(&abort_payload("none", false)).unwrap();
        let report = finish_active(&h, "aborted", "gpu-temperature");
        h.spawner.run_all();
        assert_eq!(report["revertState"], json!("none"));
        assert_eq!(report["revertTarget"], Value::Null);
        assert_eq!(report["reverted"], Value::Null);
        assert_eq!(tuning.calls(), Vec::<&str>::new());
    }

    #[test]
    fn a_validation_pass_clears_only_the_owned_manual_lease_once() {
        let tuning = FakeTuningSafety::new();
        tuning.hold_manual_lease("gpu-a");
        let (h, _source) = harness_with_tdr_source(verdict(TdrState::Safe, None, false), Some(tuning.clone()));
        h.runtime.start(&abort_payload("reset-default", true)).unwrap();
        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["outcome"], json!("passed"));
        assert_eq!(tuning.validation_clears(), 1, "the owned lease is completed exactly once");
        assert!(!tuning.lease_pending());
        assert_eq!(tuning.calls(), vec!["record_lkg", "clear_lease_on_validation_pass"],
            "a pass records the tuple first, then completes the lease: never a revert write");
        h.runtime.shutdown();
        h.spawner.run_all();
    }

    #[test]
    fn a_validation_pass_for_a_different_device_does_not_clear_the_lease() {
        let tuning = FakeTuningSafety::new();
        tuning.hold_manual_lease("gpu-b");
        let (h, _source) = harness_with_tdr_source(verdict(TdrState::Safe, None, false), Some(tuning.clone()));
        h.runtime.start(&abort_payload("reset-default", true)).unwrap();
        h.spawner.run_all();
        assert_eq!(h.reports.reports.lock().unwrap().last().unwrap()["outcome"], json!("passed"));
        assert_eq!(tuning.validation_clears(), 0);
        assert!(tuning.lease_pending(), "another device's lease is not this run's proof");
        h.runtime.shutdown();
        h.spawner.run_all();
    }

    #[test]
    fn a_validation_run_that_does_not_pass_keeps_the_lease() {
        let tuning = FakeTuningSafety::new();
        tuning.hold_manual_lease("gpu-a");
        let (h, _source) = harness_with_tdr_source(verdict(TdrState::Safe, None, false), Some(tuning.clone()));
        // `none` on abort so the failing run performs no revert of its own:
        // the only thing under test is the validation clear.
        h.runtime.start(&abort_payload("none", true)).unwrap();
        h.whea.state.lock().unwrap()["errorCount"] = json!(1);
        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["outcome"], json!("aborted"));
        assert_eq!(tuning.validation_clears(), 0);
        assert!(tuning.calls().iter().all(|call| *call != "clear_lease_on_validation_pass"));
        assert!(tuning.lease_pending(), "an unvalidated lease stays for the shutdown/boot owner");
        h.runtime.shutdown();
        h.spawner.run_all();
    }

    /// D1: a passing supervised run publishes the CLASSIFIED verdict on the
    /// live status and the retained terminal status, keeps the raw lifecycle
    /// state, and never touches the tuning owner.
    #[test]
    fn a_pass_publishes_the_classified_verdict_and_never_reverts() {
        let tuning = FakeTuningSafety::new();
        tuning.hold_manual_lease("gpu-a");
        let (h, _source) = harness_with_tdr_source(verdict(TdrState::Safe, None, false), Some(tuning.clone()));
        let started = h.runtime.start(&abort_payload("reset-default", true)).unwrap();
        let run_id = started["runId"].as_str().unwrap().to_owned();
        h.spawner.run_all();
        let pushed = h.statuses.lock().unwrap().last().cloned().unwrap();
        let terminal = h.runtime.status(Some(&run_id)).unwrap();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["outcome"], json!("passed"));
        for status in [&pushed, &terminal] {
            assert_eq!(status["state"], json!("completed"), "the lifecycle state stays raw");
            assert_eq!(status["outcome"], json!("passed"),
                "the status transports the classified verdict, not \"completed\"");
            assert_eq!(status["revertState"], json!("none"));
        }
        assert_eq!(terminal, pushed, "push and request surfaces agree");
        assert!(!tuning.calls().contains(&"write_lease"),
            "a pass never reverts: {:?}", tuning.calls());
        h.runtime.shutdown();
        h.spawner.run_all();
    }

    /// D3: a supervised window that observed nothing still has the Tuning-page
    /// write at stake. The pending manual lease is the proof, so a non-pass
    /// reverts even with zero samples - the exact case the old
    /// "wrote or sampled" rule excluded.
    #[test]
    fn a_supervised_zero_sample_non_pass_with_a_pending_lease_reverts() {
        let tuning = FakeTuningSafety::new();
        tuning.hold_manual_lease("gpu-a");
        let log = Arc::new(Mutex::new(Vec::new()));
        // The adapter resolves for the start, then vanishes before the first
        // tick: the window ends "unavailable" with no sample at all.
        let resolutions = Arc::new(Mutex::new(VecDeque::from(vec![Some(target("gpu-a")), None])));
        let h = harness_build(
            Box::new(move |_| resolutions.lock().unwrap().pop_front().flatten()),
            |_| good_sample(), json!({}),
            Some(FakeWorkload::new(log.clone(), json!({"started":true,"adapterLuid":"0:1","artifactChecks":4}))),
            log, json!({"available":true,"checked":true,"errorCount":0,"error":null}), None,
            Value::Null, None, Some(Box::new(fake_tdr(verdict(TdrState::Safe, None, false)))),
            Some(tuning.clone()));
        h.runtime.start(&abort_payload("restore-lkg", true)).unwrap();
        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["outcome"], json!("unavailable"));
        assert_eq!(report["sampleCount"], json!(0.0), "the window observed nothing");
        // No session LKG exists, so the safe end state is stock - and the lease
        // is only completed after the read-back proves it.
        assert_eq!(report["revertState"], json!("reverted"));
        assert_eq!(report["reverted"], json!(true));
        assert_eq!(report["revertTarget"], json!("stock"));
        assert_eq!(tuning.calls(),
            vec!["write_lease", "apply_revert", "verify_revert", "clear_lease"]);
        assert!(!tuning.lease_pending());
        h.runtime.shutdown();
        h.spawner.run_all();
    }

    /// D3: same supervised non-pass, no lease - the tuning owner is never
    /// touched, and an `onAbort:'none'` run never reaches it even when a lease
    /// is pending (Auto-OC and the Stability Lab send `none`).
    #[test]
    fn a_none_abort_never_reverts_even_with_a_pending_lease() {
        for hold in [false, true] {
            let tuning = FakeTuningSafety::new();
            if hold { tuning.hold_manual_lease("gpu-a"); }
            // A supervised (validation) start needs a safe TDR policy source.
            let (h, _source) = harness_with_tdr_source(verdict(TdrState::Safe, None, false), Some(tuning.clone()));
            h.runtime.start(&abort_payload("none", true)).unwrap();
            let report = finish_active(&h, "aborted", "gpu-temperature");
            h.spawner.run_all();
            assert_eq!(report["revertState"], json!("none"), "hold={hold}");
            assert_eq!(report["reverted"], Value::Null, "hold={hold}");
            assert_eq!(tuning.calls(), Vec::<&str>::new(), "hold={hold}");
            if hold {
                assert!(tuning.lease_pending(), "the lease stays for the boot/shutdown owner");
            }
            h.runtime.shutdown();
            h.spawner.run_all();
        }
    }

    /// D3: a supervised revert that cannot complete is loud and keeps the
    /// lease - never "reverted".
    #[test]
    fn a_failed_supervised_revert_is_loud_and_keeps_the_lease() {
        let tuning = FakeTuningSafety::new();
        tuning.hold_manual_lease("gpu-a");
        *tuning.apply_error.lock().unwrap() = Some("the driver refused the reset".into());
        let (h, _source) = harness_with_tdr_source(verdict(TdrState::Safe, None, false), Some(tuning.clone()));
        h.runtime.start(&abort_payload("restore-lkg", true)).unwrap();
        finish_active(&h, "aborted", "gpu-temperature");
        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["revertState"], json!("failed"));
        assert_eq!(report["reverted"], json!(false));
        assert_eq!(report["revertError"], json!("the driver refused the reset"));
        assert_eq!(tuning.calls(), vec!["write_lease", "apply_revert"],
            "the adopted lease is never cleared after a failed write");
        assert!(tuning.lease_pending(), "an unverified revert must keep the lease");
        assert_eq!(tuning.clears(), 0);
    }

    #[test]
    fn restore_lkg_without_a_session_lkg_targets_stock() {
        let tuning = FakeTuningSafety::new();
        let h = harness_with_tuning(tuning.clone());
        h.runtime.start(&abort_payload("restore-lkg", false)).unwrap();
        let report = finish_active(&h, "aborted", "gpu-temperature");
        assert_eq!(report["revertTarget"], json!("stock"));
        h.spawner.run_all();
        assert_eq!(h.reports.reports.lock().unwrap().last().unwrap()["revertTarget"], json!("stock"));
        assert_eq!(tuning.calls(), vec!["write_lease", "apply_revert", "verify_revert", "clear_lease"]);
    }

    #[test]
    fn a_tdr_abort_forces_stock_even_with_a_session_lkg() {
        let tuning = FakeTuningSafety::new();
        *tuning.lkg.lock().unwrap() = Some(json!({"gpuFreqOffsetMhz":150}));
        let h = harness_with_tuning(tuning.clone());
        h.runtime.start(&abort_payload("restore-lkg", false)).unwrap();
        let run = h.runtime.inner.active.lock().unwrap().as_ref().unwrap().clone();
        run.state.lock().unwrap().tdr_count = 1;
        let report = h.runtime.inner.finish(&run, "aborted", Some("tdr".into()));
        assert_eq!(report["revertTarget"], json!("stock"));
        h.spawner.run_all();
        assert_eq!(h.reports.reports.lock().unwrap().last().unwrap()["revertTarget"], json!("stock"));
    }

    // ---- B3: session last-known-good capture and LKG revert -----------------

    #[test]
    fn a_validation_pass_records_the_lkg_before_the_lease_clear() {
        let tuning = FakeTuningSafety::new();
        tuning.hold_manual_lease("gpu-a");
        let (h, _source) = harness_with_tdr_source(verdict(TdrState::Safe, None, false), Some(tuning.clone()));
        let started = h.runtime.start(&abort_payload("reset-default", true)).unwrap();
        let run_id = started["runId"].as_str().unwrap().to_owned();
        h.spawner.run_all();
        let stored = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(stored["outcome"], json!("passed"));
        assert_eq!(tuning.recorded(), vec![("gpu-a".to_owned(), run_id)],
            "exactly one LKG entry for the run's own device");
        assert_eq!(tuning.calls(), vec!["record_lkg", "clear_lease_on_validation_pass"],
            "the tuple is remembered BEFORE the lease it vouches for is completed");
        assert!(stored.get("lkgError").is_none(), "a successful record reports no error");
        h.runtime.shutdown();
        h.spawner.run_all();
    }

    #[test]
    fn an_lkg_write_failure_is_reported_and_never_fails_the_run() {
        let tuning = FakeTuningSafety::new();
        tuning.hold_manual_lease("gpu-a");
        *tuning.record_error.lock().unwrap() = Some("tuning-lkg.json is corrupt".into());
        let (h, _source) = harness_with_tdr_source(verdict(TdrState::Safe, None, false), Some(tuning.clone()));
        h.runtime.start(&abort_payload("reset-default", true)).unwrap();
        h.spawner.run_all();
        let stored = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(stored["outcome"], json!("passed"), "the verdict stands");
        assert_eq!(stored["lkgError"], json!("tuning-lkg.json is corrupt"));
        assert_eq!(tuning.validation_clears(), 1, "the lease is still cleared");
        h.runtime.shutdown();
        h.spawner.run_all();
    }

    #[test]
    fn only_a_validation_pass_records_the_lkg() {
        // warning: a WHEA record found only in the stop-time refresh.
        let tuning = FakeTuningSafety::new();
        let log = Arc::new(Mutex::new(Vec::new()));
        let h = harness_build(static_resolver(Some(target("gpu-a"))), |_| good_sample(), json!({}),
            Some(FakeWorkload::new(log.clone(), json!({"started":true,"adapterLuid":"0:1","artifactChecks":4}))),
            log, json!({"available":true,"checked":true,"errorCount":1,"error":null}), None, Value::Null,
            None, Some(Box::new(fake_tdr(verdict(TdrState::Safe, None, false)))), Some(tuning.clone()));
        h.runtime.start(&abort_payload("none", true)).unwrap();
        h.spawner.run_all();
        assert_eq!(h.reports.reports.lock().unwrap().last().unwrap()["outcome"], json!("warning"));
        assert!(tuning.recorded().is_empty(), "a warning is not a trusted tuple");
        h.runtime.shutdown();
        h.spawner.run_all();

        // no-workload: monitor-only idle telemetry.
        let tuning = FakeTuningSafety::new();
        let log = Arc::new(Mutex::new(Vec::new()));
        let idle = |_: &Value| json!({"sample":{"tempC":50,"powerW":40},"foregroundProcess":Value::Null});
        let h = harness_build(static_resolver(Some(target("gpu-a"))), idle, json!({}), None, log,
            json!({"available":true,"checked":true,"errorCount":0,"error":null}), None, Value::Null,
            None, Some(Box::new(fake_tdr(verdict(TdrState::Safe, None, false)))), Some(tuning.clone()));
        h.runtime.start(&abort_payload("none", true)).unwrap();
        h.spawner.run_all();
        assert_eq!(h.reports.reports.lock().unwrap().last().unwrap()["outcome"], json!("no-workload"));
        assert!(tuning.recorded().is_empty(), "an idle window proves nothing");
        h.runtime.shutdown();
        h.spawner.run_all();

        // unavailable / aborted / cancelled keep their own outcome.
        for (outcome, reason) in [
            ("unavailable", "device changed"),
            ("aborted", "gpu-temperature"),
            ("cancelled", "cancelled by user"),
        ] {
            let tuning = FakeTuningSafety::new();
            let (h, _source) = harness_with_tdr_source(verdict(TdrState::Safe, None, false), Some(tuning.clone()));
            h.runtime.start(&abort_payload("none", true)).unwrap();
            let report = finish_active(&h, outcome, reason);
            h.spawner.run_all();
            assert_ne!(report["outcome"], json!("passed"), "{outcome}");
            assert!(tuning.recorded().is_empty(), "{outcome} must record nothing");
            h.runtime.shutdown();
            h.spawner.run_all();
        }

        // A pass that did not ask for validation is not supervised evidence.
        let tuning = FakeTuningSafety::new();
        let h = harness_with_tuning(tuning.clone());
        h.runtime.start(&abort_payload("none", false)).unwrap();
        h.spawner.run_all();
        assert_eq!(h.reports.reports.lock().unwrap().last().unwrap()["outcome"], json!("passed"));
        assert!(tuning.recorded().is_empty(), "validation:false never records an LKG");
        h.runtime.shutdown();
        h.spawner.run_all();
    }

    #[test]
    fn a_same_session_lkg_is_the_restore_lkg_target() {
        let tuning = FakeTuningSafety::new();
        *tuning.lkg.lock().unwrap() = Some(json!({"coreOffsetMhz":150.0, "outcome":"passed"}));
        let h = harness_with_tuning(tuning.clone());
        h.runtime.start(&abort_payload("restore-lkg", false)).unwrap();
        let report = finish_active(&h, "aborted", "gpu-temperature");
        assert_eq!(report["revertTarget"], json!("lkg"),
            "a same-session tuple is the revert target, not stock");
        assert!(report["revertError"].is_null(), "a real LKG target needs no fallback note");
        h.spawner.run_all();
        let stored = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(stored["revertTarget"], json!("lkg"));
        assert_eq!(stored["revertState"], json!("reverted"));
        assert_eq!(stored["reverted"], json!(true));
        assert_eq!(tuning.calls(),
            vec!["write_lease", "apply_revert", "verify_revert", "clear_lease"]);
    }

    #[test]
    fn a_previous_session_or_corrupt_lkg_reverts_to_stock_with_a_note() {
        for note in [
            "the last-known-good tuning was verified in session 1-1 (run stability-1), not this session",
            "the last-known-good tuning is unavailable: tuning-lkg.json has an invalid format: expected value at line 1 column 1",
        ] {
            let tuning = FakeTuningSafety::new();
            *tuning.lkg_note.lock().unwrap() = Some(note.to_owned());
            let h = harness_with_tuning(tuning.clone());
            h.runtime.start(&abort_payload("restore-lkg", false)).unwrap();
            let report = finish_active(&h, "aborted", "gpu-temperature");
            assert_eq!(report["revertTarget"], json!("stock"), "{note}");
            h.spawner.run_all();
            let stored = h.reports.reports.lock().unwrap().last().cloned().unwrap();
            assert_eq!(stored["revertTarget"], json!("stock"), "the abort still restores stock");
            assert_eq!(stored["revertState"], json!("reverted"));
            assert_eq!(stored["reverted"], json!(true));
            assert_eq!(stored["revertError"], json!(note),
                "the fallback note survives the successful stock revert");
            assert_eq!(tuning.calls(),
                vec!["write_lease", "apply_revert", "verify_revert", "clear_lease"]);
        }
    }

    /// D5: an LKG read-back that misses is escalated ONCE to stock. When the
    /// card is provably at the driver's defaults the revert is a SUCCESS that
    /// names stock plus the owner's note - never "Revert FAILED" for a card that
    /// is verifiably at stock - and the lease is completed.
    #[test]
    fn an_lkg_verify_miss_that_lands_at_stock_is_a_successful_stock_revert() {
        let tuning = FakeTuningSafety::new();
        tuning.hold_manual_lease("gpu-a");
        *tuning.lkg.lock().unwrap() = Some(json!({"coreOffsetMhz":150.0,"outcome":"passed"}));
        // The owner's read-back missed the recorded curve and the stock fallback
        // proved the card at the driver's own defaults.
        *tuning.landed.lock().unwrap() = Some((RevertTarget::Stock,
            Some("the driver re-solved the last verified curve; the card was reset to driver defaults".into())));
        let h = harness_with_tuning(tuning.clone());
        h.runtime.start(&abort_payload("restore-lkg", false)).unwrap();
        let report = finish_active(&h, "aborted", "gpu-temperature");
        assert_eq!(report["revertTarget"], json!("lkg"), "the request named LKG");
        h.spawner.run_all();
        let stored = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(stored["revertState"], json!("reverted"), "{stored}");
        assert_eq!(stored["reverted"], json!(true));
        assert_eq!(stored["revertTarget"], json!("stock"),
            "the report names the end state the card is actually in");
        assert_eq!(stored["revertError"], json!(
            "the driver re-solved the last verified curve; the card was reset to driver defaults"),
            "the fallback note travels on the successful revert");
        assert_eq!(tuning.calls(),
            vec!["write_lease", "apply_revert", "verify_revert", "clear_lease"]);
        assert!(!tuning.lease_pending(), "a verified stock fallback completes the lease");
    }

    /// D5: only a FAILED stock proof is a failed revert. The card must not be
    /// reported failed (or stock) on an unproven fallback, and the lease stays.
    #[test]
    fn an_lkg_verify_miss_without_a_stock_proof_still_fails_and_keeps_the_lease() {
        let tuning = FakeTuningSafety::new();
        tuning.hold_manual_lease("gpu-a");
        *tuning.lkg.lock().unwrap() = Some(json!({"coreOffsetMhz":150.0,"outcome":"passed"}));
        // The owner escalated and then could not prove the card at stock: that
        // is the one case that IS a failed revert.
        *tuning.verify.lock().unwrap() = Err(
            "the last-known-good read-back did not match and the card is not at stock".into());
        let h = harness_with_tuning(tuning.clone());
        h.runtime.start(&abort_payload("restore-lkg", false)).unwrap();
        finish_active(&h, "aborted", "gpu-temperature");
        h.spawner.run_all();
        let stored = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(stored["revertState"], json!("failed"));
        assert_eq!(stored["reverted"], json!(false));
        assert!(stored["revertError"].as_str()
            .is_some_and(|error| error.contains("not at stock")), "{stored}");
        assert!(tuning.lease_pending(), "an unproven fallback keeps the lease");
        assert_eq!(tuning.clears(), 0);
    }
    #[test]
    fn a_failed_revert_is_loud_and_keeps_the_lease() {
        let tuning = FakeTuningSafety::new();
        *tuning.apply_error.lock().unwrap() = Some("the driver refused the reset".into());
        let h = harness_with_tuning(tuning.clone());
        h.runtime.start(&abort_payload("reset-default", false)).unwrap();
        finish_active(&h, "aborted", "whea");
        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["revertState"], json!("failed"));
        assert_eq!(report["reverted"], json!(false));
        assert_eq!(report["revertError"], json!("the driver refused the reset"));
        assert_eq!(tuning.calls(), vec!["write_lease", "apply_revert"]);
        assert!(tuning.lease_pending(), "an unverified revert must keep the lease");
        assert_eq!(tuning.clears(), 0);
    }

    #[test]
    fn an_unverified_revert_is_loud_and_keeps_the_lease() {
        let tuning = FakeTuningSafety::new();
        *tuning.verify.lock().unwrap() = Ok(false);
        let h = harness_with_tuning(tuning.clone());
        h.runtime.start(&abort_payload("reset-default", false)).unwrap();
        finish_active(&h, "aborted", "whea");
        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["revertState"], json!("failed"));
        assert_eq!(report["reverted"], json!(false));
        assert!(report["revertError"].as_str().is_some_and(|error| error.contains("does not match")));
        assert_eq!(tuning.calls(), vec!["write_lease", "apply_revert", "verify_revert"]);
        assert!(tuning.lease_pending());
        assert_eq!(tuning.clears(), 0);
    }

    #[test]
    fn a_host_without_a_tuning_owner_reports_unavailable_and_never_claims_success() {
        let h = default_harness();
        h.runtime.start(&abort_payload("reset-default", false)).unwrap();
        let report = finish_active(&h, "aborted", "gpu-temperature");
        assert_eq!(report["revertState"], json!("unavailable"));
        assert_eq!(report["reverted"], Value::Null);
        assert_eq!(report["revertError"], json!("no tuning-safety owner in this host"));
        assert_eq!(report["revertTarget"], json!("stock"));
        h.spawner.run_all();
        // No in-flight gate was taken, so a new run is accepted immediately.
        assert!(h.runtime.start(&abort_payload("none", false)).is_ok());
        h.runtime.shutdown();
        h.spawner.run_all();
    }

    #[test]
    fn cancel_during_pending_returns_the_stored_report_without_a_second_revert() {
        let tuning = FakeTuningSafety::new();
        let h = harness_with_tuning(tuning.clone());
        let started = h.runtime.start(&abort_payload("reset-default", false)).unwrap();
        let run_id = started["runId"].as_str().unwrap().to_owned();
        finish_active(&h, "aborted", "gpu-temperature");
        let pending = h.runtime.cancel(None);
        assert_eq!(pending["runId"], json!(run_id));
        assert_eq!(pending["revertState"], json!("pending"));
        assert_eq!(pending["revertTarget"], json!("stock"));
        assert_eq!(tuning.calls(), Vec::<&str>::new(), "cancel never reverts inline");
        h.spawner.run_all();
        assert_eq!(tuning.calls(), vec!["write_lease", "apply_revert", "verify_revert", "clear_lease"]);
        // After completion the window is gone: no second report, no second revert.
        assert!(h.runtime.cancel(Some(&run_id)).is_null());
        assert_eq!(tuning.clears(), 1);
    }

    #[test]
    fn the_second_report_append_replaces_the_pending_block_for_the_same_run() {
        let tuning = FakeTuningSafety::new();
        let h = harness_with_tuning(tuning.clone());
        let started = h.runtime.start(&abort_payload("reset-default", false)).unwrap();
        let run_id = started["runId"].as_str().unwrap().to_owned();
        finish_active(&h, "aborted", "whea");
        {
            let reports = h.reports.reports.lock().unwrap();
            assert_eq!(reports.len(), 1);
            assert_eq!(reports[0]["revertState"], json!("pending"));
        }
        h.spawner.run_all();
        let reports = h.reports.reports.lock().unwrap();
        assert_eq!(reports.len(), 2, "the finalize task re-appends the same run id");
        assert_eq!(reports[1]["runId"], json!(run_id));
        assert_eq!(reports[1]["revertState"], json!("reverted"));
        assert_eq!(reports[1]["reverted"], json!(true));
    }

    #[test]
    fn every_status_and_report_carries_the_revert_fields() {
        let tuning = FakeTuningSafety::new();
        let h = harness_with_tuning(tuning.clone());
        let started = h.runtime.start(&abort_payload("reset-default", false)).unwrap();
        assert_eq!(started["revertState"], json!("none"));
        assert_eq!(started["reverted"], Value::Null);
        assert_eq!(started["revertTarget"], Value::Null);
        assert_eq!(started["revertError"], Value::Null);
        let report = finish_active(&h, "aborted", "whea");
        assert_eq!(report["revertState"], json!("pending"));
        h.spawner.run_all();
        let stored = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(stored["revertState"], json!("reverted"));
        assert_eq!(stored["reverted"], json!(true));
        // The persisted report keeps the block through a second append too.
        h.runtime.start(&abort_payload("none", false)).unwrap();
        h.runtime.shutdown();
        h.spawner.run_all();
    }

    // ---- B1 review fixes -----------------------------------------------------

    #[test]
    fn an_immediate_unavailable_start_ignores_the_previous_workload_evidence() {
        let tuning = FakeTuningSafety::new();
        let log = Arc::new(Mutex::new(Vec::new()));
        let workload = FakeWorkload::new(log.clone(), json!({"started":true,"artifactChecks":4}));
        *workload.status.lock().unwrap() = json!({
            "active":false,"tdrCount":1,"artifactErrorCount":0,"artifactChecks":4,
            "workloadError":"D3D11 device hung (TDR) (0x887a0006) during the stability workload"
        });
        let h = harness_build(static_resolver(None), |_| good_sample(), json!({}), Some(workload),
            log, json!({"available":true,"checked":true,"errorCount":0,"error":null}), None,
            Value::Null, None, None, Some(tuning.clone()));
        let report = h.runtime.start(&abort_payload("reset-default", false)).unwrap();
        assert_eq!(report["outcome"], json!("unavailable"));
        assert_eq!(report["reason"], json!(IMMEDIATE_UNAVAILABLE));
        assert_eq!(report["revertState"], json!("none"));
        assert_eq!(report["tdrCount"], json!(0.0), "a previous run's counter is not this run's evidence");
        assert_eq!(tuning.calls(), Vec::<&str>::new());
        assert_eq!(h.workload.as_ref().unwrap().starts.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_device_changed_finish_never_reverts_even_with_late_evidence() {
        let tuning = FakeTuningSafety::new();
        let h = harness_with_tuning(tuning.clone());
        h.runtime.start(&abort_payload("reset-default", false)).unwrap();
        let run = h.runtime.inner.active.lock().unwrap().as_ref().unwrap().clone();
        {
            let mut state = run.state.lock().unwrap();
            state.sample_count = 1;
            state.tdr_count = 1;
        }
        let report = h.runtime.inner.finish(&run, "unavailable", Some(IMMEDIATE_UNAVAILABLE.into()));
        assert_eq!(report["outcome"], json!("aborted"), "late evidence still fails the run");
        assert_eq!(report["reason"], json!("tdr"));
        assert_eq!(report["revertState"], json!("none"),
            "an unavailable/device-changed window performed no write and must not revert");
        assert_eq!(tuning.calls(), Vec::<&str>::new());
    }

    #[test]
    fn a_sysman_fault_forces_stock_even_when_the_run_is_cancelled() {
        let tuning = FakeTuningSafety::new();
        *tuning.lkg.lock().unwrap() = Some(json!({"gpuFreqOffsetMhz":150}));
        let log = Arc::new(Mutex::new(Vec::new()));
        let workload = FakeWorkload::new(log.clone(), json!({"started":true,"artifactChecks":4}));
        let sysman_state = Arc::new(Mutex::new(json!({
            "available":true,"checked":true,"requiresReset":false,"memoryDegraded":false
        })));
        let sysman = FakeSysman { state: sysman_state.clone() };
        let h = harness_build(static_resolver(Some(target("gpu-a"))), |_| good_sample(), json!({}),
            Some(workload), log, json!({"available":true,"checked":true,"errorCount":0,"error":null}),
            None, Value::Null, Some(Box::new(sysman)), None, Some(tuning.clone()));
        h.runtime.start(&abort_payload("restore-lkg", false)).unwrap();
        let run = h.runtime.inner.active.lock().unwrap().as_ref().unwrap().clone();
        run.state.lock().unwrap().sample_count = 1;
        // A fault observed at stop time (the stop snapshot is merged last).
        *sysman_state.lock().unwrap() = json!({"available":true,"checked":true,"requiresReset":true});
        let report = h.runtime.inner.finish(&run, "cancelled", Some("cancelled by user".into()));
        assert_eq!(report["outcome"], json!("cancelled"));
        assert_eq!(report["revertTarget"], json!("stock"),
            "the Sysman flag forces stock independently of the displayed reason");
        h.spawner.run_all();
    }

    #[test]
    fn every_start_reply_echoes_the_abort_target_and_validation() {
        let (h, _source) = harness_with_tdr_source(verdict(TdrState::Safe, None, false),
            Some(FakeTuningSafety::new()));
        let status = h.runtime.start(&abort_payload("restore-lkg", true)).unwrap();
        assert_eq!(status["onAbort"], json!("restore-lkg"));
        assert_eq!(status["validation"], json!(true));
        h.runtime.shutdown();
        h.spawner.run_all();

        let tuning = FakeTuningSafety::new();
        let log = Arc::new(Mutex::new(Vec::new()));
        let workload = FakeWorkload::new(log.clone(), json!({"started":true,"artifactChecks":4}));
        let h = harness_build(static_resolver(None), |_| good_sample(), json!({}), Some(workload),
            log, json!({"available":true,"checked":true,"errorCount":0,"error":null}), None,
            Value::Null, None, None, Some(tuning));
        let report = h.runtime.start(&abort_payload("reset-default", false)).unwrap();
        assert_eq!(report["onAbort"], json!("reset-default"));
        assert_eq!(report["validation"], json!(false));
    }

    #[test]
    fn a_final_report_persistence_failure_is_surfaced_without_repeating_the_gpu_write() {
        let tuning = FakeTuningSafety::new();
        let h = harness_with_tuning(tuning.clone());
        let started = h.runtime.start(&abort_payload("reset-default", false)).unwrap();
        let run_id = started["runId"].as_str().unwrap().to_owned();
        // Pending append (call 1) succeeds; the final append (call 2) fails.
        h.reports.fail_after.store(2, Ordering::SeqCst);
        finish_active(&h, "aborted", "whea");
        h.spawner.run_all();
        assert_eq!(tuning.calls(), vec!["write_lease", "apply_revert", "verify_revert", "clear_lease"]);
        {
            let reports = h.reports.reports.lock().unwrap();
            assert_eq!(reports.len(), 1, "the final append failed");
            assert_eq!(reports[0]["revertState"], json!("pending"));
        }
        let status = h.runtime.status(Some(&run_id)).unwrap();
        assert_eq!(status["revertState"], json!("reverted"), "the GPU outcome stays the truth");
        assert_eq!(status["reverted"], json!(true));
        assert!(status["revertError"].as_str()
            .is_some_and(|error| error.contains("could not be saved")), "{status}");
    }

    #[test]
    fn a_start_is_refused_while_the_native_reset_fence_is_still_set() {
        let tuning = FakeTuningSafety::new();
        let h = harness_with_tuning(tuning.clone());
        h.runtime.start(&abort_payload("reset-default", false)).unwrap();
        finish_active(&h, "aborted", "whea");
        h.spawner.run_all();
        // The finalize finished and released its flight gate, but a timed-out
        // native reset thread may still be writing.
        tuning.write_fence.store(true, Ordering::SeqCst);
        assert_eq!(h.runtime.start(&abort_payload("none", false)).unwrap_err(),
            "a tuning revert is still completing");
        tuning.write_fence.store(false, Ordering::SeqCst);
        assert!(h.runtime.start(&abort_payload("none", false)).is_ok());
        h.runtime.shutdown();
        h.spawner.run_all();
    }

    /// Injects one admission between `start`'s early gate check and its slot
    /// claim. The flight is held here, so a test proves the gate is still owned
    /// after the refusal and that dropping it reopens the gate.
    struct RacingTdrSource {
        inner: Arc<std::sync::OnceLock<std::sync::Weak<RuntimeInner>>>,
        verdict: TdrVerdict,
        reads: AtomicUsize,
        owner: RecoveryOwner,
        flight: Mutex<Option<RecoveryFlight>>,
        /// The admission fires once. `cached()` is also read from inside
        /// `start`'s active critical section (the ordinary path), and taking
        /// `active` again there would deadlock the fixture rather than test it.
        fired: std::sync::atomic::AtomicBool,
    }

    impl RacingTdrSource {
        fn new(owner: RecoveryOwner) -> Arc<Self> {
            Arc::new(Self {
                inner: Arc::new(std::sync::OnceLock::new()),
                verdict: verdict(TdrState::Safe, None, false),
                reads: AtomicUsize::new(0),
                owner,
                flight: Mutex::new(None),
                fired: std::sync::atomic::AtomicBool::new(false),
            })
        }
        fn holds_gate(&self) -> bool { self.flight.lock().unwrap().is_some() }
        fn release(&self) { *self.flight.lock().unwrap() = None; }
    }

    /// `RecoveryFlight` deliberately has no `Debug` (it owns a whole runtime),
    /// so a refused admission is unpacked by hand.
    fn refused(admission: Result<RecoveryFlight, String>) -> String {
        match admission {
            Ok(_) => panic!("the recovery was admitted while the gate was already owned"),
            Err(error) => error,
        }
    }

    #[test]
    fn private_retest_admission_retains_the_exact_flight_and_validates_binding() {
        let h = default_harness();
        let other = default_harness();
        let owner = RecoveryOwner::BootRecovery;
        let mut flight = Some(h.runtime.begin_external_recovery(owner.clone()).unwrap());
        let lease = h.runtime.leases().issue("retest-run").unwrap();
        let _other_lease = other.runtime.leases().issue("retest-run").unwrap();
        let payload = abort_payload("none", false);
        assert!(!StabilityRuntime::should_handle("stability-run-start-private", false));

        assert!(super::super::recovery_transaction::admit_retest_stability(&other.runtime, &payload, &mut flight, &owner,
            "gpu-a", "retest-run", &lease).is_err(), "foreign runtime");
        assert!(super::super::recovery_transaction::admit_retest_stability(&h.runtime, &payload, &mut flight, &RecoveryOwner::InteractiveReset,
            "gpu-a", "retest-run", &lease).is_err(), "wrong owner");
        assert!(super::super::recovery_transaction::admit_retest_stability(&h.runtime, &payload, &mut flight, &owner,
            "gpu-b", "retest-run", &lease).is_err(), "wrong device");
        assert!(super::super::recovery_transaction::admit_retest_stability(&h.runtime, &payload, &mut flight, &owner,
            "gpu-a", "other-run", &lease).is_err(), "wrong run identity");
        let stale = RunnerLease { generation: lease.generation + 1, ..lease.clone() };
        assert!(super::super::recovery_transaction::admit_retest_stability(&h.runtime, &payload, &mut flight, &owner,
            "gpu-a", "retest-run", &stale).is_err(), "wrong generation");
        assert!(flight.is_some(), "every refusal returns the same owned flight");
        assert!(h.runtime.status(None).is_none());
        assert!(h.runtime.start(&payload).is_err(), "ordinary admission cannot bypass the flight");

        let status = super::super::recovery_transaction::admit_retest_stability(&h.runtime, &payload, &mut flight, &owner,
            "gpu-a", "retest-run", &lease).unwrap();
        assert_eq!(status["runId"], json!("retest-run"));
        assert!(flight.is_none(), "the installed run owns the original guard");
        let run = h.runtime.inner.active.lock().unwrap().clone().unwrap();
        assert!(run.retained_flight.lock().unwrap().is_some());
        assert_eq!(*h.runtime.inner.revert_in_flight.lock().unwrap(), Some(owner.clone()));
        assert!(h.runtime.start(&payload).is_err());
        assert!(super::super::recovery_transaction::admit_retest_stability(&h.runtime, &payload, &mut flight, &owner,
            "gpu-a", "retest-run", &lease).is_err(), "no duplicate admission");
        let mut foreign_flight = Some(other.runtime.begin_external_recovery(owner.clone()).unwrap());
        assert!(super::super::recovery_transaction::admit_retest_stability(&h.runtime, &payload,
            &mut foreign_flight, &owner, "gpu-a", "retest-run", &lease).is_err());
        assert!(foreign_flight.is_some(), "duplicate refusal does not consume another flight");
        assert!(h.runtime.begin_external_recovery(RecoveryOwner::InteractiveReset).is_err());
        assert_eq!(h.runtime.cancel(None)["outcome"], json!("cancelled"));
        assert!(h.runtime.inner.active.lock().unwrap().is_some(), "unfinished settlement keeps active");
        assert_eq!(*h.runtime.inner.revert_in_flight.lock().unwrap(), Some(owner));

        // The fake does not implement settlement; explicitly dispose its
        // in-memory fixture without claiming a hardware recovery.
        *h.runtime.inner.active.lock().unwrap() = None;
        run.retained_flight.lock().unwrap().take();
    }

    #[test]
    fn private_retest_refuses_a_changed_device_or_revoked_lease_without_consuming_flight() {
        let h = harness(Some(target("gpu-b")), |_| good_sample(), json!({}), None,
            json!({"available":true,"checked":true,"errorCount":0,"error":null}), None);
        let owner = RecoveryOwner::BootRecovery;
        let mut flight = Some(h.runtime.begin_external_recovery(owner.clone()).unwrap());
        let lease = h.runtime.leases().issue("retest-run").unwrap();
        let payload = abort_payload("none", false);
        assert!(super::super::recovery_transaction::admit_retest_stability(
            &h.runtime, &payload, &mut flight, &owner, "gpu-a", "retest-run", &lease).is_err());
        assert!(flight.is_some());
        assert!(h.runtime.status(None).is_none());
        h.runtime.leases().revoke("retest-run", "takeover", 1).unwrap();
        assert!(super::super::recovery_transaction::admit_retest_stability(
            &h.runtime, &payload, &mut flight, &owner, "gpu-a", "retest-run", &lease).is_err());
        assert!(flight.is_some());
        assert_eq!(*h.runtime.inner.revert_in_flight.lock().unwrap(), Some(owner));
    }

    #[test]
    fn private_retest_cannot_publish_success_before_settlement() {
        let tuning = FakeTuningSafety::new();
        let h = harness_with_tuning(tuning.clone());
        let owner = RecoveryOwner::BootRecovery;
        let mut flight = Some(h.runtime.begin_external_recovery(owner.clone()).unwrap());
        let lease = h.runtime.leases().issue("retest-run").unwrap();
        super::super::recovery_transaction::admit_retest_stability(
            &h.runtime, &abort_payload("none", false), &mut flight, &owner,
            "gpu-a", "retest-run", &lease).unwrap();
        let run = h.runtime.inner.active.lock().unwrap().clone().unwrap();
        let status = h.runtime.inner.finish(&run, "completed", None);
        assert_ne!(status["outcome"], json!("passed"));
        // The window verdict is private evidence: no report is persisted and
        // no retest success is claimed before settlement.
        assert!(tuning.recorded().is_empty());
        assert!(h.reports.reports.lock().unwrap().is_empty());
        assert!(h.runtime.inner.revert_in_flight.lock().unwrap().is_some());
        assert!(h.runtime.start(&abort_payload("none", false)).is_err());
        assert_eq!(*h.runtime.inner.revert_in_flight.lock().unwrap(), Some(owner));
        *h.runtime.inner.active.lock().unwrap() = None;
        run.retained_flight.lock().unwrap().take();
    }

    #[test]
    fn private_retest_waits_for_verified_candidate_before_starting_workload() {
        let h = default_harness();
        let owner = RecoveryOwner::BootRecovery;
        let mut flight = Some(h.runtime.begin_external_recovery(owner.clone()).unwrap());
        let lease = h.runtime.leases().issue("retest-run").unwrap();
        super::super::recovery_transaction::admit_retest_stability(
            &h.runtime, &abort_payload("none", false), &mut flight, &owner,
            "gpu-a", "retest-run", &lease).unwrap();
        assert_eq!(h.workload.as_ref().unwrap().starts.load(Ordering::SeqCst), 0,
            "a reserved retest must not start its workload before candidate read-back");
        let run = h.runtime.inner.active.lock().unwrap().clone().unwrap();
        *h.runtime.inner.active.lock().unwrap() = None;
        run.retained_flight.lock().unwrap().take();
    }

    #[test]
    fn retest_apply_keeps_writer_admission_and_flight_on_failure() {
        let _serial = RETEST_APPLY_TEST_LOCK.lock().unwrap();
        let h = default_harness();
        let owner = RecoveryOwner::BootRecovery;
        let mut flight = Some(h.runtime.begin_external_recovery(owner.clone()).unwrap());
        let lease = h.runtime.leases().issue("retest-run").unwrap();
        super::super::recovery_transaction::admit_retest_stability(
            &h.runtime, &abort_payload("none", false), &mut flight, &owner,
            "gpu-a", "retest-run", &lease).unwrap();
        let result = h.runtime.with_reserved_retest_apply("retest-run", "gpu-a", &owner, &lease, |_permit| {
            assert!(process_tuning_admissions().admit().is_err());
            assert!(h.runtime.start(&abort_payload("none", false)).is_err());
            assert!(h.runtime.begin_external_recovery(RecoveryOwner::InteractiveReset).is_err());
            Err::<(), String>("fake setter failure".into())
        });
        assert!(result.is_err());
        assert!(process_tuning_admissions().draining());
        assert!(h.runtime.inner.active.lock().unwrap().is_some());
        assert!(h.runtime.inner.active.lock().unwrap().as_ref().unwrap()
            .retest_writer_admission.lock().unwrap().is_some());
        assert_eq!(*h.runtime.inner.revert_in_flight.lock().unwrap(), Some(owner.clone()));
        assert!(h.runtime.with_reserved_retest_apply("retest-run", "gpu-a", &owner, &lease,
            |_permit| Ok(())).is_err(), "a failed apply cannot be dispatched twice");
        let run = h.runtime.inner.active.lock().unwrap().take().unwrap();
        run.retained_flight.lock().unwrap().take();
        process_tuning_admissions().cancel_drain().unwrap();
    }

    static RETEST_APPLY_TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn retest_recovery_closes_writer_admission_before_owning_the_flight() {
        let _serial = RETEST_APPLY_TEST_LOCK.lock().unwrap();
        let h = default_harness();
        let admissions = WriteAdmissions::new();
        let flight = h.runtime.begin_retest_recovery_using(RecoveryOwner::BootRecovery, &admissions).unwrap();
        assert!(admissions.admit().is_err());
        assert!(h.runtime.start(&abort_payload("none", false)).is_err());
        assert!(h.runtime.begin_external_recovery(RecoveryOwner::InteractiveReset).is_err());
        drop(flight);
        // The drain stays closed until settlement reopens it; it is never
        // silently reopened by dropping a guard.
        assert!(admissions.draining());
        assert!(admissions.admit().is_err());
        admissions.cancel_drain().unwrap();
        assert!(admissions.admit().is_ok());
    }

    #[test]
    fn retained_retest_fake_apply_refuses_failures_without_a_second_turn() {
        use super::super::{recovery_transaction::{apply_retest_candidate_under_gates, RetestCandidateHardware},
            tuning_checkpoint::{self, Axis, AxisRead, RawTuple}, tuning_recovery::HeldWriteGates};
        use std::{cell::Cell, collections::BTreeMap};
        struct Temp(std::path::PathBuf);
        impl Drop for Temp { fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); } }
        struct Reader(RawTuple);
        impl tuning_checkpoint::TupleReader for Reader {
            fn read_complete_tuple(&mut self) -> Result<RawTuple, String> { Ok(self.0.clone()) }
        }
        struct Windows;
        impl tuning_checkpoint::StabilityWindowRunner for Windows {
            fn run_qualifying_window(&mut self, identity: &tuning_checkpoint::CheckpointIdentity,
                binding: &tuning_checkpoint::CheckpointBinding, axes: &std::collections::BTreeSet<Axis>)
                -> Result<tuning_checkpoint::StabilityWindow, String> {
                let facts = tuning_checkpoint::HostWindowFacts {
                    window_id: "window-1".into(), identity: identity.clone(), binding: binding.clone(),
                    observed_axes: axes.clone(), required_axes: axes.clone(), artifact_checks: 12,
                    required_artifact_checks: 1, whea_available: true, other_coverage_complete: true,
                    duration_ms: 30_000, required_duration_ms: 30_000, started_at_ms: 1000, finished_at_ms: 31_000,
                };
                tuning_checkpoint::qualify_host_window(facts, &json!({"sampleCount":10,"workloadEvidence":true,
                    "artifactChecks":12,"wheaAvailable":true})).map_err(|error| error.to_string())
            }
        }
        struct Fake<'a> {
            store: &'a tuning_checkpoint::TuningCheckpointStore, writes: usize, reads: usize, fail: bool, mismatch: bool,
            values: BTreeMap<Axis, f64>,
        }
        impl RetestCandidateHardware for Fake<'_> {
            fn apply_patch(&mut self, patch: &Value, _held: HeldWriteGates) -> Result<Value, String> {
                let document = self.store.inspect_retest_document()?;
                assert_eq!(document.document.retest.unwrap().transaction.unwrap().phase,
                    tuning_checkpoint::RetestPhase::Applying, "setter preceded durable intent");
                assert!(patch.get("vramFreqOffsetGts").is_none());
                self.writes += 1;
                Ok(json!({"result":{"ok":true,"perControl":{
                    "powerLimitW":{"ok":!self.fail},"gpuFreqOffsetMhz":{"ok":true}}}}))
            }
            fn read_axis(&mut self, axis: Axis) -> Result<AxisRead, String> {
                self.reads += 1;
                let value = if self.mismatch && axis == Axis::Core { Some(-1.0) }
                    else { self.values.get(&axis).copied() };
                Ok(AxisRead::scalar(axis, value))
            }
        }
        let _serial = RETEST_APPLY_TEST_LOCK.lock().unwrap();
        for scenario in ["success", "setter", "readback"] {
            let h = default_harness();
            let owner = RecoveryOwner::BootRecovery;
            let mut flight = Some(h.runtime.begin_external_recovery(owner.clone()).unwrap());
            let lease = h.runtime.leases().issue("retest-run").unwrap();
            super::super::recovery_transaction::admit_retest_stability(
                &h.runtime, &abort_payload("none", false), &mut flight, &owner,
                "gpu-a", "retest-run", &lease).unwrap();
            let before = RawTuple { power_limit_raw: Some(100.0), core_offset_mhz: Some(20.0),
                vram_freq_raw: Some(125.0), retained_axes: [Axis::Power, Axis::Core, Axis::Vram].into(),
                ..RawTuple::default() };
            let candidate = RawTuple { core_offset_mhz: Some(50.0), ..before.clone() };
            let root = std::env::temp_dir().join(format!("arc-retest-{:032x}", rand::random::<u128>()));
            std::fs::create_dir(&root).unwrap();
            let _temp = Temp(root.clone());
            let store = tuning_checkpoint::TuningCheckpointStore::new(root).unwrap();
            let identity = tuning_checkpoint::CheckpointIdentity { device_key: "gpu-a".into(),
                capability_fingerprint: "a".repeat(64), unit_fingerprint: "b".repeat(64) };
            let mut binding = tuning_checkpoint::CheckpointBinding { run_id: "retest-run".into(),
                session_id: "test-session".into(), session_epoch: 1, write_generation: 0 };
            store.capture_pre_sweep(&identity, &binding, &before, 10).unwrap();
            let write = store.begin_write(tuning_checkpoint::BeginWriteRequest {
                axes: candidate.retained_axes.clone(), target: candidate.clone(), reason: "test".into(),
                binding: binding.clone(), at_ms: 100,
            }).unwrap();
            store.complete_write(&write, tuning_checkpoint::WriteOutcome::Completed, Some(&candidate), 200).unwrap();
            binding.write_generation = 1;
            let checkpoint = tuning_checkpoint::run_candidate(&store, &mut Reader(candidate.clone()), &mut Windows,
                &identity, &binding, 1, "checkpoint-1", 1000).unwrap();
            store.publish(&checkpoint).unwrap();
            let migrated = store.migrate_retest_schema(&store.inspect_retest_document().unwrap()).unwrap();
            let recovery = tuning_checkpoint::RetestRecoveryProvenance {
                recovery_kind: tuning_checkpoint::RecoveryKind::Journal,
                recovery_run_id: Some("retest-run".into()),
                recovery_outcome: tuning_checkpoint::RecoveryOutcome::Restored,
                verified_target_digest: before.digest(), device_key: "gpu-a".into(),
                host_session_id: "test-session".into(), host_session_epoch: 1, write_generation: 1,
            };
            let intent = store.begin_retest(&migrated, "txn", "offer", "revision", &binding,
                &recovery, &mut Reader(before.clone()), 32_000).unwrap();
            let fifo_turns = Cell::new(0);
            let mut hardware = Fake { store: &store, writes: 0, reads: 0,
                fail: scenario == "setter", mismatch: scenario == "readback",
                values: [(Axis::Power,100.0),(Axis::Core,50.0),(Axis::Vram,125.0)].into() };
            let result = h.runtime.with_reserved_retest_apply("retest-run", "gpu-a", &owner, &lease, |permit| {
                let applying = store.transition_retest(&intent, tuning_checkpoint::RetestPhase::Applying)?;
                fifo_turns.set(fifo_turns.get() + 1);
                assert!(h.runtime.start(&abort_payload("none", false)).is_err());
                assert!(h.runtime.begin_external_recovery(RecoveryOwner::InteractiveReset).is_err());
                apply_retest_candidate_under_gates(permit, &mut hardware,
                    HeldWriteGates::held_by_gate_owner(), &before, &candidate)?;
                store.transition_retest(&applying, tuning_checkpoint::RetestPhase::Running)?;
                Ok(())
            });
            match scenario {
                "success" => assert!(result.is_ok(), "{result:?}"),
                "setter" => assert!(result.unwrap_err().contains("setter")),
                _ => assert!(result.unwrap_err().contains("mismatch")),
            }
            let persisted = store.inspect_retest_document().unwrap();
            assert_eq!(persisted.document.retest.unwrap().transaction.unwrap().phase,
                if scenario == "success" { tuning_checkpoint::RetestPhase::Running }
                else { tuning_checkpoint::RetestPhase::Applying });
            assert_eq!(fifo_turns.get(), 1);
            assert_eq!(hardware.writes, 1);
            assert_eq!(hardware.reads, if scenario == "success" { 3 } else if scenario == "setter" { 0 } else { 2 });
            assert_eq!(h.workload.as_ref().unwrap().starts.load(Ordering::SeqCst), 0);
            assert!(h.runtime.inner.active.lock().unwrap().is_some());
            assert_eq!(*h.runtime.inner.revert_in_flight.lock().unwrap(), Some(owner));
            assert!(process_tuning_admissions().draining());
            let run = h.runtime.inner.active.lock().unwrap().take().unwrap();
            run.retained_flight.lock().unwrap().take();
            process_tuning_admissions().cancel_drain().unwrap();
        }
    }

    fn reserve_retest(h: &Harness, owner: &RecoveryOwner) -> RunnerLease {
        let mut flight = Some(h.runtime.begin_external_recovery(owner.clone()).unwrap());
        let lease = h.runtime.leases().issue("retest-run").unwrap();
        super::super::recovery_transaction::admit_retest_stability(&h.runtime,
            &abort_payload("none", false), &mut flight, owner, "gpu-a", "retest-run", &lease).unwrap();
        h.runtime.with_reserved_retest_apply("retest-run", "gpu-a", owner, &lease, |_| Ok(())).unwrap();
        lease
    }

    #[test]
    fn reserved_retest_window_requires_a_verified_apply_and_runs_once() {
        let _serial = RETEST_APPLY_TEST_LOCK.lock().unwrap();
        let h = default_harness();
        let owner = RecoveryOwner::BootRecovery;
        let mut flight = Some(h.runtime.begin_external_recovery(owner.clone()).unwrap());
        let lease = h.runtime.leases().issue("retest-run").unwrap();
        super::super::recovery_transaction::admit_retest_stability(&h.runtime,
            &abort_payload("none", false), &mut flight, &owner, "gpu-a", "retest-run", &lease).unwrap();
        assert!(h.runtime.start_reserved_retest_window("retest-run", "gpu-a", &owner, &lease).is_err(),
            "the window cannot start before the candidate was applied and verified");
        h.runtime.with_reserved_retest_apply("retest-run", "gpu-a", &owner, &lease, |_| Ok(())).unwrap();
        assert!(h.runtime.start_reserved_retest_window("retest-run", "gpu-a", &owner, &lease).is_ok());
        assert!(h.runtime.start_reserved_retest_window("retest-run", "gpu-a", &owner, &lease).is_err(),
            "no duplicate window");
        assert!(h.runtime.start(&abort_payload("none", false)).is_err());
        assert!(h.runtime.begin_external_recovery(RecoveryOwner::InteractiveReset).is_err());
        h.spawner.run_all();
        assert_eq!(h.runtime.status(Some("retest-run")).unwrap()["state"], json!("completed"));
        assert!(h.runtime.inner.active.lock().unwrap().is_some(), "the run is retained for settlement");
        let settled = h.runtime.settle_reserved_retest("retest-run", "gpu-a", &owner, &lease,
            |_| Err::<(), String>("fixture cleanup".into()), || Ok(()));
        assert!(settled.is_err());
    }

    #[test]
    fn retest_success_commits_before_releasing_and_never_restores() {
        let _serial = RETEST_APPLY_TEST_LOCK.lock().unwrap();
        let h = default_harness();
        let owner = RecoveryOwner::BootRecovery;
        let lease = reserve_retest(&h, &owner);
        h.runtime.start_reserved_retest_window("retest-run", "gpu-a", &owner, &lease).unwrap();
        h.spawner.run_all();
        let committed = std::cell::Cell::new(false);
        let result = h.runtime.settle_reserved_retest("retest-run", "gpu-a", &owner, &lease,
            |status| {
                assert_eq!(status["state"], json!("completed"));
                assert!(h.runtime.inner.active.lock().unwrap().is_some(), "run not released before commit");
                assert!(h.runtime.inner.revert_in_flight.lock().unwrap().is_some(), "flight not released before commit");
                assert!(h.runtime.leases().validate(Some(&lease)).is_ok(), "lease not released before commit");
                assert!(process_tuning_admissions().admit().is_err());
                assert!(h.runtime.start(&abort_payload("none", false)).is_err());
                assert!(h.runtime.begin_external_recovery(RecoveryOwner::InteractiveReset).is_err());
                committed.set(true);
                Ok("marker")
            },
            || panic!("success must never restore"));
        assert!(matches!(result, Ok(RetestSettlement::Committed("marker"))));
        assert!(committed.get());
        assert!(h.runtime.inner.active.lock().unwrap().is_none());
        assert!(h.runtime.inner.revert_in_flight.lock().unwrap().is_none());
        assert!(h.runtime.leases().validate(Some(&lease)).is_err(), "the settled lease is retired");
        assert!(!process_tuning_admissions().draining(), "writers reopen only after release");
        assert!(h.runtime.settle_reserved_retest("retest-run", "gpu-a", &owner, &lease,
            |_| Ok(()), || panic!("no duplicate restore")).is_err());
    }

    #[test]
    fn retest_failure_restores_only_the_captured_tuple_then_releases() {
        let _serial = RETEST_APPLY_TEST_LOCK.lock().unwrap();
        let h = default_harness();
        let owner = RecoveryOwner::BootRecovery;
        let lease = reserve_retest(&h, &owner);
        h.runtime.start_reserved_retest_window("retest-run", "gpu-a", &owner, &lease).unwrap();
        h.spawner.run_all();
        let captured = json!({"powerLimitW": 100.0, "gpuFreqOffsetMhz": 20.0, "vramFreqOffsetGts": 125.0});
        let restored = std::cell::RefCell::new(Value::Null);
        let result = h.runtime.settle_reserved_retest("retest-run", "gpu-a", &owner, &lease,
            |_| Err::<(), String>("commit write failed".into()),
            || {
                assert!(process_tuning_admissions().admit().is_err());
                assert!(h.runtime.start(&abort_payload("none", false)).is_err());
                assert!(h.runtime.inner.revert_in_flight.lock().unwrap().is_some(),
                    "the finalizer holds the same flight");
                *restored.borrow_mut() = captured.clone();
                Ok(())
            });
        assert!(result.unwrap_err().contains("captured pre-retest tuple was restored"));
        assert_eq!(*restored.borrow(), captured, "only the freshly captured tuple was restored");
        assert!(h.runtime.inner.active.lock().unwrap().is_none());
        assert!(h.runtime.inner.revert_in_flight.lock().unwrap().is_none());
        assert!(h.runtime.leases().validate(Some(&lease)).is_err());
        assert!(!process_tuning_admissions().draining());
    }

    #[test]
    fn an_unverified_retest_restore_keeps_ownership_and_blocks_a_second_settlement() {
        let _serial = RETEST_APPLY_TEST_LOCK.lock().unwrap();
        let h = default_harness();
        let owner = RecoveryOwner::BootRecovery;
        let lease = reserve_retest(&h, &owner);
        h.runtime.start_reserved_retest_window("retest-run", "gpu-a", &owner, &lease).unwrap();
        h.spawner.run_all();
        let result = h.runtime.settle_reserved_retest("retest-run", "gpu-a", &owner, &lease,
            |_| Err::<(), String>("commit uncertain".into()),
            || Err("read-back mismatch on core".into()));
        assert!(result.unwrap_err().contains("restore is unverified"));
        assert!(h.runtime.inner.active.lock().unwrap().is_some(), "evidence stays installed");
        assert_eq!(*h.runtime.inner.revert_in_flight.lock().unwrap(), Some(owner.clone()));
        assert!(h.runtime.leases().validate(Some(&lease)).is_ok(), "lease kept for reconciliation");
        assert!(process_tuning_admissions().draining(), "writers stay blocked");
        assert!(h.runtime.start(&abort_payload("none", false)).is_err());
        assert!(h.runtime.begin_external_recovery(RecoveryOwner::InteractiveReset).is_err());
        assert!(h.runtime.settle_reserved_retest("retest-run", "gpu-a", &owner, &lease,
            |_| Ok(()), || Ok(())).is_err(), "no duplicate settlement");
        let run = h.runtime.inner.active.lock().unwrap().take().unwrap();
        run.retained_flight.lock().unwrap().take();
        process_tuning_admissions().cancel_drain().unwrap();
    }

    #[test]
    fn pre_window_restore_settles_then_releases_and_reopens_writers() {
        let _serial = RETEST_APPLY_TEST_LOCK.lock().unwrap();
        let h = default_harness();
        let owner = RecoveryOwner::BootRecovery;
        let lease = reserve_retest(&h, &owner);
        // The full settlement cannot run before a window exists - the exact
        // gap this pre-window settlement closes.
        assert!(h.runtime.settle_reserved_retest("retest-run", "gpu-a", &owner, &lease,
            |_| Ok(()), || panic!("no window, no full settlement")).is_err());
        let restored = std::cell::Cell::new(false);
        h.runtime.settle_reserved_retest_before_window("retest-run", "gpu-a", &owner, &lease, || {
            // The restore runs while the same flight, run and lease are held.
            assert!(process_tuning_admissions().admit().is_err());
            assert!(h.runtime.begin_external_recovery(RecoveryOwner::InteractiveReset).is_err());
            assert!(h.runtime.inner.revert_in_flight.lock().unwrap().is_some());
            restored.set(true);
            Ok(())
        }).unwrap();
        assert!(restored.get());
        assert!(h.runtime.inner.active.lock().unwrap().is_none());
        assert!(h.runtime.inner.revert_in_flight.lock().unwrap().is_none());
        assert!(h.runtime.leases().validate(Some(&lease)).is_err(), "the settled lease is retired");
        assert!(!process_tuning_admissions().draining(), "writers reopen only after release");
        // The settlement is one-shot: a second restore is refused.
        assert!(h.runtime.settle_reserved_retest_before_window("retest-run", "gpu-a", &owner, &lease,
            || panic!("no second restore")).is_err());
    }

    #[test]
    fn an_unverified_pre_window_restore_keeps_ownership_and_blocks() {
        let _serial = RETEST_APPLY_TEST_LOCK.lock().unwrap();
        let h = default_harness();
        let owner = RecoveryOwner::BootRecovery;
        let lease = reserve_retest(&h, &owner);
        let error = h.runtime.settle_reserved_retest_before_window("retest-run", "gpu-a", &owner, &lease,
            || Err("read-back mismatch on core".into())).unwrap_err();
        assert!(error.contains("restore is unverified"), "{error}");
        assert!(h.runtime.inner.active.lock().unwrap().is_some(), "evidence stays installed");
        assert_eq!(*h.runtime.inner.revert_in_flight.lock().unwrap(), Some(owner.clone()));
        assert!(h.runtime.leases().validate(Some(&lease)).is_ok(), "lease kept for reconciliation");
        assert!(process_tuning_admissions().draining(), "writers stay blocked");
        assert!(h.runtime.start(&abort_payload("none", false)).is_err());
        assert!(h.runtime.settle_reserved_retest_before_window("retest-run", "gpu-a", &owner, &lease,
            || Ok(())).is_err(), "no duplicate settlement");
        let run = h.runtime.inner.active.lock().unwrap().take().unwrap();
        run.retained_flight.lock().unwrap().take();
        process_tuning_admissions().cancel_drain().unwrap();
    }

    #[test]
    fn retest_ownership_is_free_only_without_a_run_or_flight() {
        let h = default_harness();
        assert!(h.runtime.retest_ownership_free());
        let flight = h.runtime.begin_external_recovery(RecoveryOwner::BootRecovery).unwrap();
        assert!(!h.runtime.retest_ownership_free(), "a held flight is not free");
        drop(flight);
        assert!(h.runtime.retest_ownership_free());
        h.runtime.start(&abort_payload("none", false)).unwrap();
        assert!(!h.runtime.retest_ownership_free(), "an active run is not free");
        h.runtime.shutdown();
        h.spawner.run_all();
    }

    #[test]
    fn writer_admission_blocks_dispatch_and_counts_until_return() {
        let admissions = WriteAdmissions::new();
        let mut writes = 0;
        with_tuning_writer(&admissions, || {
            assert_eq!(admissions.admitted(), 1);
            assert!(admissions.begin_drain());
            assert!(with_tuning_writer(&admissions, || { writes += 1; Ok(()) }).is_err());
            assert_eq!(writes, 0);
            Ok(())
        }).unwrap();
        assert_eq!(admissions.admitted(), 0);
        admissions.cancel_drain().unwrap();
        with_tuning_writer(&admissions, || { writes += 1; Ok(()) }).unwrap();
        assert_eq!(writes, 1);
        let _ = std::panic::catch_unwind(|| {
            let _: Result<(), String> = with_tuning_writer(&admissions, || panic!("writer panic"));
        });
        assert_eq!(admissions.admitted(), 0, "a panicking writer cannot strand the drain count");
    }

    impl TdrSource for Arc<RacingTdrSource> {
        fn verdict(&self) -> TdrVerdict { self.reads.fetch_add(1, Ordering::SeqCst); self.verdict.clone() }
        fn invalidate(&self) {}
        fn cached(&self) -> TdrVerdict {
            self.reads.fetch_add(1, Ordering::SeqCst);
            if !self.fired.swap(true, Ordering::SeqCst) {
                if let Some(inner) = self.inner.get().and_then(|weak| weak.upgrade()) {
                    // The production admission path, not a direct slot write.
                    let flight = begin_recovery(&inner, self.owner.clone())
                        .expect("the admission must be granted while no run is active");
                    *self.flight.lock().unwrap() = Some(flight);
                }
            }
            self.verdict.clone()
        }
    }

    /// Builds a host whose TDR assessment admits `owner` mid-start.
    fn racing_harness(source: &Arc<RacingTdrSource>) -> (Harness, Arc<FakeTuningSafety>) {
        let tuning = FakeTuningSafety::new();
        let log = Arc::new(Mutex::new(Vec::new()));
        let workload = FakeWorkload::new(log.clone(), json!({"started":true,"artifactChecks":4}));
        let h = harness_build(static_resolver(Some(target("gpu-a"))), |_| good_sample(), json!({}),
            Some(workload), log, json!({"available":true,"checked":true,"errorCount":0,"error":null}),
            None, Value::Null, None, Some(Box::new(source.clone())), Some(tuning.clone()));
        let _ = source.inner.set(Arc::downgrade(&h.runtime.inner));
        (h, tuning)
    }

    #[test]
    fn a_start_that_pauses_in_validation_cannot_claim_the_slot_after_a_revert_begins() {
        let source = RacingTdrSource::new(RecoveryOwner::RunRevert("another-run".into()));
        let (h, _tuning) = racing_harness(&source);
        // The early check passes; cached() enters a revert window; the atomic
        // active+flight claim must refuse instead of starting a run.
        let error = h.runtime.start(&abort_payload("reset-default", true)).unwrap_err();
        assert_eq!(error, "a tuning revert is still completing");
        assert!(h.runtime.status(None).is_none());
        assert!(h.reports.reports.lock().unwrap().is_empty());
        source.release();
    }

    // ---- P3: ONE admission decision (boot recovery + active slot) -----------

    #[test]
    fn an_external_boot_recovery_refuses_a_start_until_its_flight_is_released() {
        let h = harness_with_tuning(FakeTuningSafety::new());
        let flight = h.runtime.begin_external_recovery(RecoveryOwner::BootRecovery).unwrap();
        // The gate names its owner: a boot recovery is not a tuning revert.
        assert_eq!(h.runtime.start(&abort_payload("none", false)).unwrap_err(),
            "the host is recovering GPU tuning after an unclean exit");
        // No run, no report, no consumed slot, no write.
        assert!(h.runtime.status(None).is_none());
        assert!(h.reports.reports.lock().unwrap().is_empty());
        assert!(h.workload.as_ref().unwrap().starts.load(Ordering::SeqCst) == 0);
        // Dropping the flight reopens the gate: the same host starts.
        drop(flight);
        assert!(h.runtime.inner.revert_in_flight.lock().unwrap().is_none(),
            "the guard Drop releases the gate");
        let status = h.runtime.start(&abort_payload("none", false)).unwrap();
        assert_eq!(status["state"], json!("running"));
        h.runtime.shutdown();
        h.spawner.run_all();
    }

    #[test]
    fn a_boot_admission_between_the_early_check_and_the_slot_claim_still_refuses() {
        let source = RacingTdrSource::new(RecoveryOwner::BootRecovery);
        let (h, _tuning) = racing_harness(&source);
        // The early gate check saw a free host; boot recovery admits itself
        // during the validation assessment; the atomic active+gate claim under
        // the active lock must refuse instead of starting a run.
        let error = h.runtime.start(&abort_payload("reset-default", true)).unwrap_err();
        assert_eq!(error, "the host is recovering GPU tuning after an unclean exit");
        assert!(h.runtime.status(None).is_none());
        assert!(h.reports.reports.lock().unwrap().is_empty());
        assert!(h.workload.as_ref().unwrap().starts.load(Ordering::SeqCst) == 0);
        // The flight the injected recovery took is still held.
        assert!(source.holds_gate(), "the injected recovery still owns the gate");
        assert_eq!(*h.runtime.inner.revert_in_flight.lock().unwrap(),
            Some(RecoveryOwner::BootRecovery));
        assert!(h.runtime.start(&abort_payload("reset-default", false)).unwrap_err()
            .contains("recovering GPU tuning"));
        source.release();
        assert!(h.runtime.start(&abort_payload("none", false)).is_ok());
        h.runtime.shutdown();
        h.spawner.run_all();
    }

    #[test]
    fn an_external_recovery_is_refused_while_a_run_is_active_and_leaves_the_gate_free() {
        let h = harness_with_tuning(FakeTuningSafety::new());
        h.runtime.start(&abort_payload("none", false)).unwrap();
        // The active slot is taken FIRST, so the recovery never claims a gate a
        // live run is sampling behind.
        assert_eq!(refused(h.runtime.begin_external_recovery(RecoveryOwner::BootRecovery)),
            "a Stability test run is active; wait for it to finish before recovery");
        assert!(h.runtime.inner.revert_in_flight.lock().unwrap().is_none(),
            "a refused recovery leaves the gate free");
        // A start still sees the ordinary already-active refusal, not a recovery.
        assert_eq!(h.runtime.start(&abort_payload("none", false)).unwrap_err(), ALREADY_ACTIVE);
        // The refusal is not sticky: once the run leaves the slot recovery works.
        h.runtime.shutdown();
        h.spawner.run_all();
        let flight = h.runtime.begin_external_recovery(RecoveryOwner::ShutdownRecovery).unwrap();
        assert_eq!(h.runtime.start(&abort_payload("none", false)).unwrap_err(),
            "the host is restoring GPU tuning during shutdown");
        drop(flight);
    }

    #[test]
    fn a_finished_run_holds_the_gate_as_its_run_revert_until_the_finalize_task_ends() {
        let tuning = FakeTuningSafety::new();
        let h = harness_with_tuning(tuning.clone());
        let started = h.runtime.start(&abort_payload("reset-default", false)).unwrap();
        let run_id = started["runId"].as_str().unwrap().to_owned();
        finish_active(&h, "aborted", "whea");
        // The gate names the run whose revert is still pending.
        assert_eq!(*h.runtime.inner.revert_in_flight.lock().unwrap(),
            Some(RecoveryOwner::RunRevert(run_id.clone())));
        assert_eq!(h.runtime.start(&abort_payload("none", false)).unwrap_err(),
            "a tuning revert is still completing");
        // A recovery cannot cut into the revert either.
        assert_eq!(refused(h.runtime.begin_external_recovery(RecoveryOwner::InteractiveReset)),
            "a tuning revert is still completing");
        h.spawner.run_all();
        // The finalize task drops the flight, so the gate is free again.
        assert!(h.runtime.inner.revert_in_flight.lock().unwrap().is_none());
        assert!(h.runtime.start(&abort_payload("none", false)).is_ok());
        h.runtime.shutdown();
        h.spawner.run_all();
    }

    #[test]
    fn the_wire_start_reply_echoes_the_normalized_request_on_both_paths() {
        let h = default_harness();
        let args = wire::encode_json(&json!([abort_payload("restore-lkg", false)])).unwrap();
        let running = h.runtime.handle("stability-run-start", &args).unwrap();
        assert_eq!(running["onAbort"], json!("restore-lkg"));
        assert_eq!(running["validation"], json!(false));
        h.runtime.shutdown();
        h.spawner.run_all();

        let log = Arc::new(Mutex::new(Vec::new()));
        let workload = FakeWorkload::new(log.clone(), json!({"started":true,"artifactChecks":4}));
        let h = harness_build(static_resolver(None), |_| good_sample(), json!({}), Some(workload),
            log, json!({"available":true,"checked":true,"errorCount":0,"error":null}), None,
            Value::Null, None, None, None);
        let args = wire::encode_json(&json!([abort_payload("reset-default", false)])).unwrap();
        let immediate = h.runtime.handle("stability-run-start", &args).unwrap();
        assert_eq!(immediate["onAbort"], json!("reset-default"));
        assert_eq!(immediate["validation"], json!(false));
    }

    #[test]
    fn a_long_revert_error_does_not_truncate_the_persistence_warning() {
        let tuning = FakeTuningSafety::new();
        *tuning.apply_error.lock().unwrap() = Some("x".repeat(400));
        let h = harness_with_tuning(tuning.clone());
        let started = h.runtime.start(&abort_payload("reset-default", false)).unwrap();
        let run_id = started["runId"].as_str().unwrap().to_owned();
        h.reports.fail_after.store(2, Ordering::SeqCst);
        finish_active(&h, "aborted", "whea");
        h.spawner.run_all();
        let status = h.runtime.status(Some(&run_id)).unwrap();
        assert_eq!(status["revertState"], json!("failed"));
        assert_eq!(status["reverted"], json!(false));
        let error = status["revertError"].as_str().unwrap();
        assert!(error.starts_with("the revert report could not be saved"), "{error}");
        assert!(error.encode_utf16().count() <= 240, "{}", error.len());
    }

    #[test]
    fn error_limit_truncates_at_a_safe_utf16_boundary() {
        let text = format!("{}😀tail", "a".repeat(239));
        let limited = error_limit(&text);
        assert!(!limited.is_empty(), "a split surrogate must not erase the message");
        assert!(limited.encode_utf16().count() <= 240);
        assert!(limited.starts_with(&"a".repeat(239)));
    }

    #[test]
    fn a_vanished_target_with_current_run_device_loss_does_not_revert() {
        let tuning = FakeTuningSafety::new();
        let resolutions = Arc::new(Mutex::new(VecDeque::from(vec![Some(target("gpu-a")), None])));
        let log = Arc::new(Mutex::new(Vec::new()));
        let workload = FakeWorkload::new(log.clone(), json!({"started":true,"artifactChecks":4}));
        let h = harness_build(
            Box::new(move |_| resolutions.lock().unwrap().pop_front().flatten()),
            |_| good_sample(), json!({}), Some(workload.clone()), log,
            json!({"available":true,"checked":true,"errorCount":0,"error":null}), None,
            Value::Null, None, None, Some(tuning.clone()));
        h.runtime.start(&abort_payload("reset-default", false)).unwrap();
        // This run observes a device-removal workload error. The next tick's
        // target resolution fails, so unavailable_outcome escalates the reason
        // to tdr BEFORE finish runs.
        *workload.status.lock().unwrap() = json!({
            "active":true,"workloadSubmits":2,"artifactChecks":4,
            "tdrCount":0,"artifactErrorCount":0,
            "workloadError":"D3D11 device hung (TDR) (0x887a0006) during the stability workload"
        });
        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["outcome"], json!("aborted"));
        assert_eq!(report["reason"], json!("tdr"), "the displayed reason was rewritten");
        assert_eq!(report["revertState"], json!("none"),
            "the no-revert disposition must survive the tdr rewrite");
        assert_eq!(tuning.calls(), Vec::<&str>::new());
    }

    // ---- Host failure taxonomy (S2) -----------------------------------------

    #[test]
    fn the_verdict_taxonomy_is_emitted_only_when_a_run_carries_it() {
        let h = default_harness();
        let started = h.runtime.start(&start_payload(500, 30)).unwrap();
        for key in ["verdictClass", "verdictReasons", "segmentSummary"] {
            assert!(started.get(key).is_none(), "a fresh status must not gain {key}: {started}");
        }
        h.spawner.run_all();
        let terminal = h.statuses.lock().unwrap().last().cloned().unwrap();
        assert_eq!(terminal["state"], json!("completed"));
        assert_eq!(terminal["verdictClass"], json!("pass"), "{terminal}");
        assert_eq!(terminal["verdictReasons"], json!([]));
        assert!(terminal.get("segmentSummary").is_none(), "no segments, no summary: {terminal}");
        // The persisted report carries the same additive fields, and the
        // retained terminal status is the one the request surface answers.
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["verdictClass"], json!("pass"));
        assert_eq!(report["verdictReasons"], json!([]));
        assert!(report.get("segmentSummary").is_none());
        let run_id = started["runId"].as_str().unwrap().to_owned();
        assert_eq!(h.runtime.status(Some(&run_id)).unwrap(), terminal);
    }

    #[test]
    fn a_copy_engine_evidence_gap_is_benign_in_the_taxonomy() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let workload = FakeWorkload::new(log.clone(), stressing_workload_result());
        let h = harness_build(static_resolver(Some(target("gpu-a"))), |_| good_sample(),
            json!({}), Some(workload.clone()), log,
            json!({"available":true,"checked":true,"errorCount":0,"error":null}),
            None, Value::Null, None, None, None);
        let mut payload = start_payload(500, 30);
        payload["loadProfile"] = json!("autonomous");
        h.runtime.start(&payload).unwrap();
        {
            let mut status = workload.status.lock().unwrap();
            status["currentMode"] = json!("copy-engine");
            status["segmentIndex"] = json!(0);
            status["artifactChecks"] = json!(5);
            status["segmentCopies"] = json!(42);
        }
        let run = h.runtime.inner.active.lock().unwrap().as_ref().unwrap().clone();
        assert!(matches!(h.runtime.inner.tick_body(&run), TickOutcome::Continue));
        let report = h.runtime.inner.finish(&run, "completed", None);
        // The copy engine's own evidence gap is the ONLY finding: benign, never
        // a fabricated pass and never a host-looking inconclusive.
        assert_eq!(report["outcome"], json!("warning"));
        assert_eq!(report["segmentEvidence"][0]["verdict"], json!("inconclusive"));
        assert_eq!(report["verdictClass"], json!("benign"), "{report}");
        assert_eq!(report["verdictReasons"], json!([{"code":"segment-copy-evidence","class":"benign"}]));
        assert_eq!(report["segmentSummary"], json!({"mode":"copy-engine","verdict":"inconclusive",
            "failingGate":"copy-evidence","segmentIndex":0}));
    }

    #[test]
    fn a_not_measured_window_is_inconclusive_in_the_taxonomy() {
        // Missing metrics: the sampler published a sample without temperature
        // or power, so the window has holes, not a pass.
        let missing = harness(Some(target("gpu-a")), |_| json!({
            "sample":{"gpuClockMhz":2400,"gpuUtilPct":95},
            "fpsSample":{"fps":60},"foregroundProcess":{"pid":42}
        }), json!({}), Some(json!({"started":true,"artifactChecks":4})),
            json!({"available":true,"checked":true,"errorCount":0}), None);
        missing.runtime.start(&start_payload(1000, 10)).unwrap();
        missing.spawner.run_all();
        let report = missing.reports.reports.lock().unwrap().last().cloned().unwrap();
        // The legacy outcome is untouched by the taxonomy (the contract keeps
        // the outcome vocabulary and the revert decision); the class is the
        // additive fail-closed signal the renderer gates on.
        assert_eq!(report["outcome"], json!("passed"));
        assert_eq!(report["verdictClass"], json!("inconclusive"), "{report}");
        assert!(report["verdictReasons"].as_array().unwrap().iter()
            .any(|row| row["code"] == json!("missing-metrics")), "{report}");

        // Stale: every sample is older than the freshness window.
        let clock = TestClock::new(1_800_000_000_000.0);
        let stale_clock = clock.clone();
        let stale = harness(Some(target("gpu-a")), move |_| {
            let mut sample = good_sample();
            sample["receivedAtMs"] = json!(stale_clock.now_ms() - 5000.0);
            sample
        }, json!({}), Some(json!({"started":true,"artifactChecks":4})),
            json!({"available":true,"checked":true,"errorCount":0}), None);
        stale.runtime.start(&start_payload(1000, 10)).unwrap();
        stale.spawner.run_all();
        let report = stale.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["verdictClass"], json!("inconclusive"), "{report}");
        assert!(report["verdictReasons"].as_array().unwrap().iter()
            .any(|row| row["code"] == json!("fresh-ratio-low")), "{report}");

        // Allocation incomplete: the render target never reached its size.
        let allocation = harness(Some(target("gpu-a")), |_| good_sample(), json!({}),
            Some(json!({"started":true,"artifactChecks":4,"allocation":{
                "targetBytes":9_600_000_000u64,"allocatedBytes":3_774_873_600u64,"complete":false
            }})),
            json!({"available":true,"checked":true,"errorCount":0}), None);
        allocation.runtime.start(&start_payload(1000, 10)).unwrap();
        allocation.spawner.run_all();
        let report = allocation.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["verdictClass"], json!("inconclusive"), "{report}");
        assert!(report["verdictReasons"].as_array().unwrap().iter()
            .any(|row| row["code"] == json!("allocation-incomplete")), "{report}");
    }

    #[test]
    fn a_threshold_breach_is_setting_in_the_taxonomy() {
        let sample = |_: &Value| json!({"sample":{"gpuClockMhz":2400,"gpuUtilPct":95,
            "tempC":60,"powerW":300},"fpsSample":{"fps":60},"foregroundProcess":{"pid":42}});
        let h = harness(Some(target("gpu-a")), sample, json!({
            "stabilityThresholdInputs":structured_power_inputs(Some(247.38), None)
        }), Some(json!({"started":true,"artifactChecks":4})),
            json!({"available":true,"checked":true,"errorCount":0}), None);
        h.runtime.start(&start_payload(1000, 10)).unwrap();
        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["outcome"], json!("warning"));
        assert_eq!(report["verdictClass"], json!("setting"), "{report}");
        assert!(report["verdictReasons"].as_array().unwrap().iter()
            .any(|row| row["code"] == json!("threshold") && row["class"] == json!("setting")), "{report}");
    }

    #[test]
    fn a_whea_record_is_fatal_in_the_taxonomy() {
        let h = default_harness();
        h.runtime.start(&start_payload(500, 30)).unwrap();
        h.whea.state.lock().unwrap()["errorCount"] = json!(1);
        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["outcome"], json!("aborted"));
        assert_eq!(report["verdictClass"], json!("fatal"), "{report}");
        assert!(report["verdictReasons"].as_array().unwrap().iter()
            .any(|row| row["code"] == json!("whea") && row["class"] == json!("fatal")), "{report}");
    }

    #[test]
    fn a_device_removed_event_is_fatal_in_the_taxonomy() {
        let h = default_harness();
        *h.workload.as_ref().unwrap().status.lock().unwrap() = json!({
            "active":true,"tdrCount":1,"artifactErrorCount":0,
            "workloadError":"D3D11 device hung (TDR) (0x887a0006) during the stability workload"
        });
        h.runtime.start(&start_payload(1000, 10)).unwrap();
        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["outcome"], json!("aborted"));
        assert_eq!(report["verdictClass"], json!("fatal"), "{report}");
        assert!(report["verdictReasons"].as_array().unwrap().iter()
            .any(|row| row["code"] == json!("tdr") && row["class"] == json!("fatal")), "{report}");
    }

    #[test]
    fn a_named_abort_is_classified_by_its_reason_not_unattributed() {
        let h = default_harness();
        *h.workload.as_ref().unwrap().status.lock().unwrap() = json!({
            "active":true,"artifactChecks":4,"workloadHangs":1,
            "workloadError":"the stability workload stopped retiring work"
        });
        h.runtime.start(&start_payload(1000, 10)).unwrap();
        h.spawner.run_all();
        let report = h.reports.reports.lock().unwrap().last().cloned().unwrap();
        assert_eq!(report["abortReason"], json!("workload-hung"));
        assert_eq!(report["verdictClass"], json!("setting"), "{report}");
        let reasons = report["verdictReasons"].as_array().unwrap();
        assert!(reasons.iter().any(|row| row == &json!({"code":"workload-hung","class":"setting"})),
            "the named abort reason classifies the run: {report}");
        assert!(!reasons.iter().any(|row| row["code"] == json!("abort-unattributed")),
            "a named abort is never filed as unattributed: {report}");
    }

    #[test]
    fn a_legacy_report_without_taxonomy_fields_normalizes_byte_identically() {
        let clock = ContractClock { ms: 1000.0, iso: "fixed".into() };
        let legacy = json!({"target":{"deviceKey":"gpu-a"},"outcome":"warning","sampleCount":10,
            "freshSampleCount":9,"thresholdBreaches":1,"driverErrorCount":0,"wheaErrorCount":0,
            "segmentEvidence":[{"mode":"load","segmentIndex":0,"verdict":"pass","artifactChecks":12,
                "meanPowerW":100.0,"meanUtilPct":90.0}]});
        let normalized = normalize_stability_report(&legacy, &clock).unwrap().unwrap();
        for key in ["verdictClass", "verdictReasons", "segmentSummary"] {
            assert!(normalized.get(key).is_none(), "a legacy report must not gain {key}: {normalized}");
        }
        assert_eq!(normalize_stability_report(&normalized, &clock).unwrap().unwrap(), normalized,
            "re-normalization is byte-identical");
    }
}
